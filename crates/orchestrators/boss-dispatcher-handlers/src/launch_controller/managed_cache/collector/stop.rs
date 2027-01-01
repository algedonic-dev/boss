//! The retained native proof that the original writer ended, read before its
//! objects are retired. `capture_stop` writes one under the installation's
//! held serving owner (68e53553, S4); nothing outside tests calls it yet,
//! because the launch driver that retires a launch's objects is not ported.
use super::super::{CacheError, scope};
use crate::launch_binding::JobBinding;
use boss_jobs::credentials::generation::ClockFact;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// Private protected Plan data, never a metadata IPC claim or a terminal bool.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::launch_controller::managed_cache) struct StopProof {
    schema: u32,
    invocation: uuid::Uuid,
    run: uuid::Uuid,
    nonce: uuid::Uuid,
    workspace_uid: String,
    clock: Option<ClockFact>,
    #[serde(with = "RetainedObservation")]
    job: scope::Observation,
    #[serde(with = "RetainedObservation")]
    pod: scope::Observation,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "scope::Observation", deny_unknown_fields)]
struct RetainedObservation {
    result: Result<Value, CacheError>,
    original: Value,
}

/// The name `capture_stop` keeps a proof under: one file to an invocation.
fn proof_file(run: uuid::Uuid, invocation: uuid::Uuid) -> String {
    format!("compute-stop-{run}-{invocation}.json")
}

fn decoded(value: &Value) -> Result<Vec<u8>, CacheError> {
    use base64::Engine;
    let engine = base64::engine::general_purpose::STANDARD;
    let raw = value.as_str().ok_or(CacheError::InvalidBinding)?;
    let bytes = engine.decode(raw).map_err(|_| CacheError::InvalidBinding)?;
    if engine.encode(&bytes) != raw {
        return Err(CacheError::InvalidBinding);
    }
    Ok(bytes)
}

/// Return the judged value only when the retained original has the shape of a
/// complete HTTP 200 response and its decoded body agrees. Provenance depends on
/// the private Plan's custody (review 4aca1959 F1). A port-result original carries
/// only a second copy of the judged value and is refused, in tests too (review
/// 56999fb4 F1, 68e53553 S4).
fn observed(observation: &scope::Observation) -> Result<&Value, CacheError> {
    let value = observation
        .result
        .as_ref()
        .map_err(|_| CacheError::Unavailable)?;
    let original = &observation.original;
    match original["kind"].as_str() {
        Some("http") => {
            if original["status"] != 200
                || original["complete"] != true
                || !original.get("error").is_some_and(Value::is_null)
            {
                return Err(CacheError::Unavailable);
            }
            for header in original["headers"]
                .as_array()
                .ok_or(CacheError::Unavailable)?
            {
                if header.as_object().is_none_or(|fields| fields.len() != 2) {
                    return Err(CacheError::InvalidBinding);
                }
                let name = header["name"].as_str().ok_or(CacheError::InvalidBinding)?;
                reqwest::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|_| CacheError::InvalidBinding)?;
                reqwest::header::HeaderValue::from_bytes(&decoded(&header["value_base64"])?)
                    .map_err(|_| CacheError::InvalidBinding)?;
            }
            let bytes = decoded(&original["body_base64"])?;
            if serde_json::from_slice::<Value>(&bytes).map_err(|_| CacheError::InvalidBinding)?
                != *value
            {
                return Err(CacheError::InvalidBinding);
            }
            Ok(value)
        }
        _ => Err(CacheError::InvalidBinding),
    }
}

impl StopProof {
    /// Whether this is the proof `capture_stop` kept in the records directory,
    /// word for word. A proof is data that can be read back from anywhere;
    /// only the kept one is an original.
    pub(in crate::launch_controller::managed_cache) fn held(
        &self,
        directory: &std::fs::File,
        owner: u32,
    ) -> Result<(), CacheError> {
        let kept: Self =
            scope::read_metadata(directory, &proof_file(self.run, self.invocation), owner)?;
        let value = |proof| serde_json::to_value(proof).map_err(|_| CacheError::Unavailable);
        if value(&kept)? != value(self)? {
            return Err(CacheError::InvalidBinding);
        }
        Ok(())
    }
    pub(in crate::launch_controller::managed_cache) fn validate(
        &self,
        record: &scope::Record,
        nonce: uuid::Uuid,
    ) -> Result<(), CacheError> {
        let clock = self.clock.as_ref().ok_or(CacheError::Unavailable)?;
        let now = ClockFact::authentication_wall().map_err(|_| CacheError::Unavailable)?;
        if self.schema != 1
            || self.invocation.is_nil()
            || self.run.to_string() != record.prepared.run
            || self.nonce.is_nil()
            || self.nonce != nonce
            || clock.monotonic_nanos == 0
            || clock.unix_seconds <= 0
            || !now.follows(clock)
            || record.original_workspace["metadata"]["uid"] != self.workspace_uid
        {
            return Err(CacheError::InvalidBinding);
        }
        scope::protected_record(record)?;
        let p = &record.prepared;
        let spec = crate::launch_job::Spec {
            run_id: &p.run,
            image: &p.image,
            login_secret: &p.login,
            bound: p.bound,
            grace: p.grace,
        };
        let running = JobBinding::from_created(&record.original_job, &spec)
            .and_then(|job| {
                job.observe_running(
                    &record.original_job,
                    &scope::named_pod(&record.original_pod),
                )
            })
            .map_err(|_| CacheError::InvalidBinding)?;
        let at = chrono::DateTime::from_timestamp(clock.unix_seconds, 0)
            .ok_or(CacheError::InvalidBinding)?;
        running
            .observe_stopped(
                observed(&self.job)?,
                &scope::named_pod(observed(&self.pod)?),
                at,
            )
            .map_err(|_| CacheError::InvalidBinding)
    }

    #[cfg(test)]
    pub(in crate::launch_controller::managed_cache) fn fixture(
        record: &scope::Record,
        nonce: uuid::Uuid,
    ) -> Self {
        use serde_json::json;
        let mut job = record.original_job.clone();
        job["status"] =
            json!({"active":0,"succeeded":1,"conditions":[{"type":"Complete","status":"True"}]});
        let mut pod = record.original_pod.clone();
        let container = &record.original_pod["status"]["containerStatuses"][0];
        pod["status"]["phase"] = json!("Succeeded");
        pod["status"]["containerStatuses"][0]["ready"] = json!(false);
        pod["status"]["containerStatuses"][0]["state"] = json!({"terminated":{
            "containerID":container["containerID"],
            "startedAt":container["state"]["running"]["startedAt"],
            "finishedAt":"2026-10-14T18:00:00Z","exitCode":0}});
        // A complete HTTP original, the only kind `observed` accepts.
        let observation = |value: Value| {
            use base64::Engine;
            let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
            let body = serde_json::to_vec(&value).unwrap();
            scope::Observation {
                original: json!({"kind":"http","status":200,"complete":true,"error":null,
                    "headers":[{"name":"content-type","value_base64":encode(b"application/json")}],
                    "body_base64":encode(&body)}),
                result: Ok(value),
            }
        };
        Self {
            schema: 1,
            invocation: uuid::Uuid::new_v4(),
            run: uuid::Uuid::parse_str(&record.prepared.run).unwrap(),
            nonce,
            workspace_uid: record.original_workspace["metadata"]["uid"]
                .as_str()
                .unwrap()
                .into(),
            clock: Some(ClockFact::authentication_wall().unwrap()),
            job: observation(job),
            pod: observation(pod),
        }
    }
}

/// Ported from the saved ref feat/verify-managed-issuer-publication at
/// 4409719770 (68e53553 S4), onto main's reader: it already holds the
/// installation's serving owner and writes through the directory that
/// installation handed back, so no custody is passed in and no path is
/// opened again.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "68e53553 S4: the launch driver that retires a launch's objects captures the proof first, and is not ported yet"
    )
)]
impl scope::FileRecords {
    /// Read the original writer's Job and Pod as the cluster answers them,
    /// keep both whole in the records directory, and only then judge them.
    /// Called while those objects still exist, before they are retired. A
    /// failed read is kept like a good one, and the capture then refuses.
    ///
    /// The capture is a task of its own that owns a clone of this reader, and
    /// with it the installation's serving owner, until the proof is durable:
    /// a dropped waiter neither discards an original already received nor
    /// frees the installation for another broker.
    pub(in crate::launch_controller::managed_cache) async fn capture_stop(
        &self,
        record: &scope::Record,
        nonce: uuid::Uuid,
        metadata: Arc<dyn scope::Metadata>,
    ) -> Result<StopProof, CacheError> {
        use tracing::instrument::WithSubscriber;
        let records = self.clone();
        let record = record.clone();
        // The private capture never inherits access or debug logging.
        tokio::spawn(
            async move {
                records
                    .capture_stop_owned(&record, nonce, metadata.as_ref())
                    .await
            }
            .with_subscriber(tracing::subscriber::NoSubscriber::default()),
        )
        .await
        .map_err(|_| CacheError::Unavailable)?
    }

    async fn capture_stop_owned(
        &self,
        record: &scope::Record,
        nonce: uuid::Uuid,
        metadata: &dyn scope::Metadata,
    ) -> Result<StopProof, CacheError> {
        scope::protected_record(record)?;
        if nonce.is_nil() {
            return Err(CacheError::InvalidBinding);
        }
        let run =
            uuid::Uuid::parse_str(&record.prepared.run).map_err(|_| CacheError::InvalidBinding)?;
        let name = |object: &Value| {
            object["metadata"]["name"]
                .as_str()
                .map(str::to_owned)
                .ok_or(CacheError::InvalidBinding)
        };
        let (job_name, pod_name) = (name(&record.original_job)?, name(&record.original_pod)?);
        let workspace_uid = record.original_workspace["metadata"]["uid"]
            .as_str()
            .ok_or(CacheError::InvalidBinding)?
            .to_owned();
        // Nothing is asked of the cluster for an installation this broker no
        // longer holds.
        let held = self.clone();
        tokio::task::spawn_blocking(move || held.in_directory(|_| Ok(())))
            .await
            .map_err(|_| CacheError::Unavailable)??;
        // Both originals come straight from `observe`: a reader's judged value
        // alone is refused as a proof (review 4aca1959 F2).
        let job = metadata
            .observe(scope::Query::Native(scope::Resource::Job, job_name))
            .await;
        let pod = metadata
            .observe(scope::Query::Native(scope::Resource::Pod, pod_name))
            .await;
        let proof = StopProof {
            schema: 1,
            invocation: uuid::Uuid::new_v4(),
            run,
            nonce,
            workspace_uid,
            // Taken after both reads: the proof says the writer had stopped
            // by then, never earlier.
            clock: ClockFact::authentication_wall().ok(),
            job,
            pod,
        };
        let bytes = serde_json::to_vec(&proof).map_err(|_| CacheError::Unavailable)?;
        let file = proof_file(run, proof.invocation);
        let records = self.clone();
        let owner = self.owner();
        tokio::task::spawn_blocking(move || {
            records.in_directory(|directory| Self::retain_new(directory, &file, &bytes, owner))
        })
        .await
        .map_err(|_| CacheError::Unavailable)??;
        // Doing and proving are separate until the complete original is durable.
        proof.validate(record, nonce)?;
        Ok(proof)
    }

    /// Blocking: create `file` exclusively and private to the owner, write
    /// `bytes`, make the file and its directory durable, and read it back
    /// through the checks every launch record is read with.
    fn retain_new(
        directory: &std::fs::File,
        file: &str,
        bytes: &[u8],
        owner: u32,
    ) -> Result<(), CacheError> {
        use rustix::fs::{Mode, OFlags, openat};
        use std::io::Write;
        let mut created = std::fs::File::from(
            openat(
                directory,
                file,
                OFlags::WRONLY
                    | OFlags::CREATE
                    | OFlags::EXCL
                    | OFlags::CLOEXEC
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK,
                // mode-bits-ok: broker-private native originals, never an executable.
                Mode::from_bits_truncate(0o600),
            )
            .map_err(|_| CacheError::Unavailable)?,
        );
        created
            .write_all(bytes)
            .map_err(|_| CacheError::Unavailable)?;
        created.sync_all().map_err(|_| CacheError::Unavailable)?;
        directory.sync_all().map_err(|_| CacheError::Unavailable)?;
        let retained: StopProof = scope::read_metadata(directory, file, owner)?;
        if serde_json::to_vec(&retained).map_err(|_| CacheError::Unavailable)? != bytes {
            return Err(CacheError::Unavailable);
        }
        Ok(())
    }
}
