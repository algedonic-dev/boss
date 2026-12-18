//! One private collector's native life: its single CREATE, and the DELETE that
//! ends it. Nothing in production calls this. The broker route that will, and
//! the installation that owns Record and Plan, remain separate (68e53553, S4).
use super::super::{CacheError, collection::Captured, scope};
use super::{Spec, manifest, stop::StopProof};
use crate::launch_binding::JobBinding;
use crate::launch_controller::{Effect, Journal, Transport};
use crate::launch_controller::{job_observation, object, request, typed_items, workspace_identity};
use boss_jobs::credentials::generation::GenerationAuthority;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

/// The native reader's own 404 for this exact object, and nothing else.
fn absent(observed: &Value, name: &str, plural: &str) -> bool {
    observed["apiVersion"] == "v1"
        && observed["kind"] == "Status"
        && observed["reason"] == "NotFound"
        && observed["code"].as_u64() == Some(404)
        && observed["details"]["name"] == name
        && observed["details"]["kind"] == plural
}

/// The original writer ended and only its workspace is left. Absence alone
/// never proves that a process exited, so the retained terminal originals are
/// required first. The facts are short-lived: every call reads the original
/// compute names and the current PVC again.
pub(in crate::launch_controller::managed_cache) async fn stopped_writer(
    record: &scope::Record,
    proof: Option<&StopProof>,
    metadata: &dyn scope::Metadata,
    spec: &Spec<'_>,
) -> Result<Value, CacheError> {
    scope::protected_record(record)?;
    proof
        .ok_or(CacheError::Unavailable)?
        .validate(record, spec.nonce)?;
    let prepared = &record.prepared;
    if prepared.run != spec.run.to_string()
        || record.original_workspace["metadata"]["uid"] != spec.workspace_uid
    {
        return Err(CacheError::InvalidBinding);
    }
    let compute_spec = crate::launch_job::Spec {
        run_id: &prepared.run,
        image: &prepared.image,
        login_secret: &prepared.login,
        bound: prepared.bound,
        grace: prepared.grace,
    };
    let compute = JobBinding::from_created(&record.original_job, &compute_spec)
        .map_err(|_| CacheError::InvalidBinding)?;
    let original = compute
        .observe_running(
            &record.original_job,
            &scope::named_pod(&record.original_pod),
        )
        .map_err(|_| CacheError::InvalidBinding)?;
    let compute_absence = metadata
        .native(scope::Resource::StoppedJob, compute.name())
        .await?;
    let pod_absence = metadata
        .native(scope::Resource::StoppedPod, original.pod_name())
        .await?;
    if !absent(&compute_absence, compute.name(), "jobs")
        || !absent(&pod_absence, original.pod_name(), "pods")
    {
        return Err(CacheError::InvalidBinding);
    }
    let intent = crate::launch_job::workspace_manifest(&compute_spec);
    workspace_identity(&record.original_workspace, &intent)
        .map_err(|_| CacheError::InvalidBinding)?;
    let name = intent["metadata"]["name"]
        .as_str()
        .ok_or(CacheError::InvalidBinding)?;
    let workspace = metadata.native(scope::Resource::Workspace, name).await?;
    workspace_identity(&workspace, &intent).map_err(|_| CacheError::InvalidBinding)?;
    if workspace["metadata"]["uid"] != spec.workspace_uid {
        return Err(CacheError::InvalidBinding);
    }
    Ok(json!({"original_compute_binding":original.identity(),
        "compute_absence":compute_absence,"pod_absence":pod_absence,"workspace":workspace}))
}

/// Appended, not recorded: a journal key is written once, and one operation
/// retains several observations under the same name.
async fn retain<J: Journal>(journal: &mut J, kind: &str, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    journal.append(kind, &bytes).await
}

/// Create this nonce's collector once and pin its native originals, or finish
/// what an earlier call left. The reservation is durable before CREATE is sent
/// and is never returned, so no later call sends a second one: whatever became
/// of the first is only read back. A CREATE with no observed Job stays
/// unresolved, and an unresolved launch holds the generation's seal.
pub(in crate::launch_controller::managed_cache) async fn launch<T: Transport, J: Journal>(
    record: &scope::Record,
    proof: Option<&StopProof>,
    metadata: Arc<dyn scope::Metadata>,
    authority: &dyn GenerationAuthority,
    spec: &Spec<'_>,
    transport: &mut T,
    journal: &mut J,
    deadline: Instant,
) -> Result<(Value, Value), String> {
    let captured = Captured::new(metadata);
    let stopped = stopped_writer(record, proof, &captured, spec).await;
    retain(
        journal,
        "collector.preflight.originals",
        &captured.originals().await,
    )
    .await?;
    stopped.map_err(|_| "original compute stop or workspace custody unproven")?;
    if authority.generation() != spec.trust_generation {
        return Err("collector generation differs".into());
    }
    let intent = manifest(spec).map_err(|_| "collector intent refused")?;
    // A run can have distinct collection attempts. The nonce is the launch
    // identity used by actual authenticated admission, not the run UUID.
    authority
        .register(spec.nonce, intent.clone())
        .await
        .map_err(|_| "protected launch registration refused")?;
    // A spent deadline sends nothing, so it must not spend the one CREATE.
    if Instant::now() >= deadline {
        return Err("controller deadline before any collector CREATE".into());
    }
    // A refused reservation is never permission to send: it was taken before,
    // or the generation closed, or its own reply was lost.
    let created = if authority.reserve_create(spec.nonce).await.is_ok() {
        request(
            transport,
            journal,
            Effect::CreateJob(intent.clone()),
            deadline,
        )
        .await
        .and_then(|native| object(&native))
    } else {
        Err("native create already reserved or generation closed".into())
    };
    let job = match created {
        Ok(job) => job,
        Err(why) => {
            journal
                .append("collector.create.unresolved", why.as_bytes())
                .await?;
            let name = intent["metadata"]["name"]
                .as_str()
                .ok_or("collector name absent")?;
            let native =
                request(transport, journal, Effect::ReadJob(name.into()), deadline).await?;
            let observed = job_observation(typed_items(&native)?)?;
            if observed["kind"] == "Status" {
                return Err("collector CREATE is unresolved and is never sent again".into());
            }
            observed
        }
    };
    // The name holds the run, not the nonce, so a Job read by name can be
    // another attempt's. Only this attempt's complete intent binds.
    let binding = JobBinding::from_collector_created(&job, spec)?;
    let job = authority
        .job_created(spec.nonce, job)
        .await
        .map_err(|_| "protected original Job refused")?;
    let pods = typed_items(
        &request(
            transport,
            journal,
            Effect::ListPods(binding.uid().into()),
            deadline,
        )
        .await?,
    )?;
    binding.observe_running(&job, &pods)?;
    let pod = pods["items"][0].clone();
    authority
        .created(spec.nonce, job.clone(), pod.clone())
        .await
        .map_err(|_| "protected native originals refused")?;
    Ok((job, pod))
}

/// End this nonce's collector. DELETE is sent at most once, by the call that
/// durably reserved it, and its reply never proves cessation: completion needs
/// the named Job and Pod both read absent, twice.
pub(in crate::launch_controller::managed_cache) async fn stop<T: Transport, J: Journal>(
    spec: &Spec<'_>,
    job: &Value,
    pod: &Value,
    metadata: Arc<dyn scope::Metadata>,
    authority: &dyn GenerationAuthority,
    transport: &mut T,
    journal: &mut J,
    deadline: Instant,
) -> Result<Value, String> {
    use base64::Engine;
    use scope::Metadata;
    if authority.generation() != spec.trust_generation {
        return Err("collector generation differs".into());
    }
    let binding = JobBinding::from_collector_created(job, spec)?;
    let running = binding.observe_running(job, &scope::named_pod(pod))?;
    let pinned = authority
        .job_created(spec.nonce, job.clone())
        .await
        .map_err(|_| "original collector Job differs")?;
    authority
        .created(spec.nonce, pinned, pod.clone())
        .await
        .map_err(|_| "original collector Pod differs")?;
    let invocation = Uuid::new_v4();
    let operation = authority
        .start_delete(spec.nonce, invocation, binding.delete_options())
        .await
        .map_err(|_| "protected collector deletion refused")?;
    if let Some(completion) = operation.completion {
        return Ok(completion);
    }
    if operation.invocation == invocation {
        let sent = request(
            transport,
            journal,
            Effect::DeleteJob {
                name: binding.name().into(),
                options: operation.request,
            },
            deadline,
        )
        .await;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let reply = match sent {
            Ok(native) => json!({"stdout_base64":encode(&native.stdout),
                "stderr_base64":encode(&native.stderr),"exit":native.exit}),
            Err(error) => json!({"transport":"unknown","original_error":error}),
        };
        authority
            .delete_reply(spec.nonce, invocation, reply)
            .await
            .map_err(|_| "protected native delete reply refused")?;
    }
    let captured = Captured::new(metadata);
    let mut rounds = Vec::new();
    for _ in 0..2 {
        let mut round = Vec::new();
        for (resource, name, plural) in [
            (scope::Resource::StoppedJob, binding.name(), "jobs"),
            (scope::Resource::StoppedPod, running.pod_name(), "pods"),
        ] {
            let observed = captured.native(resource, name).await;
            retain(
                journal,
                "collector.delete.originals",
                &captured.originals().await,
            )
            .await?;
            let observed = observed.map_err(|_| "original collector absence remains unproven")?;
            if !absent(&observed, name, plural) {
                return Err("original collector absence remains unproven".into());
            }
            round.push(observed);
        }
        rounds.push(round);
    }
    let completion = json!({"schema":1,"invocation":operation.invocation,
        "original_job_uid":binding.uid(),"original_pod_uid":running.identity()["pod_uid"],
        "absence_rounds":rounds,"native_originals":captured.originals().await});
    authority
        .finish_delete(spec.nonce, operation.invocation, completion.clone())
        .await
        .map_err(|_| "protected collector absence completion refused")?;
    Ok(completion)
}
