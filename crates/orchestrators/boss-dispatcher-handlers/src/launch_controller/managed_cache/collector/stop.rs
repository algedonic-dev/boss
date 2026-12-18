//! The retained native proof that the original writer ended, read before its
//! objects are retired. The capture that writes one needs the installation's
//! serving owner (68e53553, S4), so nothing outside tests makes a proof yet.
use super::super::{CacheError, scope};
use crate::launch_binding::JobBinding;
use boss_jobs::credentials::generation::ClockFact;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// The judged value, only when its retained original is the complete HTTP
/// response the cluster sent and still says the same. A port-result original
/// is the judged value written down twice, with no byte from the cluster, so
/// it proves nothing about the writer and is refused, in tests too (review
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
