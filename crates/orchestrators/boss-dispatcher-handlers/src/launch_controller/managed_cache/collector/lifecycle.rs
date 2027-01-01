//! One private collector's native life: its single CREATE, and the DELETE that
//! ends it. Nothing in production calls this. The broker route that will, and
//! the installation that owns Record and Plan, remain separate (68e53553, S4).
use super::super::{
    CacheError,
    collection::{Captured, Launched},
    scope,
};
use super::{Spec, manifest, stop::StopProof};
use crate::launch_binding::JobBinding;
use crate::launch_controller::{Effect, Journal, Transport};
use crate::launch_controller::{job_observation, object, request, typed_items, workspace_identity};
use boss_jobs::credentials::generation::{GenerationAuthority, no_pods_left, reads_absent};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::Instant;
use uuid::Uuid;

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
    if reads_absent(&compute_absence, "jobs", compute.name()).is_err()
        || reads_absent(&pod_absence, "pods", original.pod_name()).is_err()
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

/// The collector account's own uid, as the native reader answers it now. The
/// run's reader accepts only a caller bearing it, so it is read here beside
/// the other originals and is no caller's to say.
async fn collector_account(metadata: &dyn scope::Metadata) -> Result<Uuid, CacheError> {
    const NAME: &str = "boss-managed-cache-collector";
    let account = metadata
        .native(scope::Resource::CollectorAccount, NAME)
        .await?;
    scope::native_identity(&account, "ServiceAccount", NAME)?;
    account["metadata"]["uid"]
        .as_str()
        .and_then(|uid| Uuid::parse_str(uid).ok())
        .filter(|uid| !uid.is_nil())
        .ok_or(CacheError::InvalidBinding)
}

/// Appended, not recorded: a journal key is written once, and one operation
/// retains several observations under the same name.
async fn retain<J: Journal>(journal: &mut J, kind: &str, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    journal.append(kind, &bytes).await
}

/// Said of a launch that only its `stop` can still settle. Its group ends
/// there, once the collector is proven gone.
const OVER: &str = "no plan can be made for this collector any more, only its stop is left";

/// Create this nonce's collector once and pin its native originals, or finish
/// what an earlier call left. The reservation is durable before CREATE is sent
/// and is never returned, so no later call sends a second one: whatever became
/// of the first is only read back. A CREATE with no observed Job stays
/// unresolved, and an unresolved launch holds the generation's seal. What it
/// answers is the one source of a run's collection plan (`Launched`).
///
/// A broker that stopped after the Pod was pinned and before the plan was
/// written asks this again. It is answered with the pinned originals while
/// that same Pod and container still run, whatever the kubelet wrote on them
/// since. Once they do not, or once a stop was reserved, there is no plan to
/// be had and the answer is `OVER` (68e53553, S4).
pub(in crate::launch_controller::managed_cache) async fn launch<T: Transport, J: Journal>(
    record: &scope::Record,
    proof: Option<&StopProof>,
    metadata: Arc<dyn scope::Metadata>,
    authority: &dyn GenerationAuthority,
    spec: &Spec<'_>,
    transport: &mut T,
    journal: &mut J,
    deadline: Instant,
) -> Result<Launched, String> {
    let captured = Captured::new(metadata);
    let preflight = async {
        stopped_writer(record, proof, &captured, spec).await?;
        let proof = proof.cloned().ok_or(CacheError::Unavailable)?;
        Ok::<_, CacheError>((proof, collector_account(&captured).await?))
    }
    .await;
    retain(
        journal,
        "collector.preflight.originals",
        &captured.originals().await,
    )
    .await?;
    let (proof, account) = preflight
        .map_err(|_| "original compute stop, workspace custody or collector account unproven")?;
    if authority.generation() != spec.trust_generation {
        return Err("collector generation differs".into());
    }
    let intent = manifest(spec).map_err(|_| "collector intent refused")?;
    // The collector is linked to its launch group before anything is sent
    // (68e53553, S4). A group is kept under its run, which `stopped_writer`
    // held equal to the record's own. The nonce is the identity the reader is
    // admitted under, and the generation takes only the one the group was
    // reserved with. A link that is refused, or whose answer is lost, sends
    // nothing; asked again, the same link is the same answer.
    authority
        .register_group_collector(spec.run, spec.nonce, intent.clone())
        .await
        .map_err(|_| "protected link of the collector to its group refused")?;
    let kept = authority
        .collector(spec.nonce)
        .await
        .map_err(|_| "protected collector originals refused")?;
    if kept.as_ref().is_some_and(|kept| kept.deletion.is_some()) {
        return Err(OVER.into());
    }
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
                return Err(match kept {
                    Some(_) => OVER.into(),
                    None => "collector CREATE is unresolved and is never sent again".into(),
                });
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
    let pod = match kept.and_then(|kept| kept.pod) {
        Some(pinned) => {
            // The pinned Pod is the original. The list only has to show that
            // Pod and container still there and running.
            binding
                .observe_running(&job, &scope::named_pod(&pinned))?
                .recheck(&job, &pods)
                .map_err(|why| format!("{OVER}: {why}"))?;
            pinned
        }
        None => {
            binding.observe_running(&job, &pods)?;
            let pod = pods["items"][0].clone();
            authority
                .created(spec.nonce, job.clone(), pod.clone())
                .await
                .map_err(|_| "protected native originals refused")?;
            pod
        }
    };
    Ok(Launched::new(spec, account, proof, job, pod))
}

/// Said when a stop could not see its collector gone. Nothing is ended by it,
/// and the same stop can be asked again.
const UNPROVEN: &str = "original collector absence remains unproven";

/// End this nonce's collector. DELETE is sent at most once, by the call that
/// durably reserved it, and its reply never proves cessation: completion needs
/// the named Job and Pod both read absent, twice. The originals are the ones
/// the generation pinned, so a broker that kept nothing can still end it. A
/// kept Job that is not the declared one, by type, namespace or name, makes no
/// binding, so its deletion is never reserved (review 6f4e7314 F1).
///
/// A collector whose Pod was never pinned has no Pod to read by name. Its
/// Job's Pods are listed instead, after the Job was read absent, and the list
/// must be whole and empty both times (68e53553, S4). Its end does not rest on
/// that absence alone: a reader is admitted only for a pinned Pod, so none
/// ever was, and none can be once the deletion is reserved.
pub(in crate::launch_controller::managed_cache) async fn stop<T: Transport, J: Journal>(
    spec: &Spec<'_>,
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
    let kept = authority
        .collector(spec.nonce)
        .await
        .map_err(|_| "protected collector originals refused")?
        .ok_or("collector Job was never seen, so its CREATE may still land")?;
    let binding = JobBinding::from_collector_created(&kept.job, spec)?;
    let running = kept
        .pod
        .as_ref()
        .map(|pod| binding.observe_running(&kept.job, &scope::named_pod(pod)))
        .transpose()?;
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
        let pod = running
            .as_ref()
            .map(|running| (scope::Resource::StoppedPod, running.pod_name(), "pods"));
        for (resource, name, plural) in
            std::iter::once((scope::Resource::StoppedJob, binding.name(), "jobs")).chain(pod)
        {
            let observed = captured.native(resource, name).await;
            retain(
                journal,
                "collector.delete.originals",
                &captured.originals().await,
            )
            .await?;
            let observed = observed.map_err(|why| {
                format!("{UNPROVEN}: no 404 of {plural} {name} was read, {why:?}")
            })?;
            reads_absent(&observed, plural, name).map_err(|why| format!("{UNPROVEN}: {why}"))?;
            round.push(observed);
        }
        if running.is_none() {
            let listed = Effect::ListPods(binding.uid().into());
            let pods = request(transport, journal, listed, deadline)
                .await
                .and_then(|native| object(&native))
                .map_err(|why| format!("{UNPROVEN}: {why}"))?;
            no_pods_left(&kept.job, &pods).map_err(|why| format!("{UNPROVEN}: {why}"))?;
            round.push(json!({"job_uid":binding.uid(),"pods":pods}));
        }
        rounds.push(round);
    }
    let completion = json!({"schema":1,"invocation":operation.invocation,
        "original_job_uid":binding.uid(),
        "original_pod_uid":running.map(|running| running.identity()["pod_uid"].clone()),
        "absence_rounds":rounds,"native_originals":captured.originals().await});
    authority
        .finish_delete(spec.nonce, operation.invocation, completion.clone())
        .await
        .map_err(|_| "protected collector absence completion refused")?;
    Ok(completion)
}
