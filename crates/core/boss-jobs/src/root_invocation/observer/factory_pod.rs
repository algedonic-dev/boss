//! Interpret factory-loop pod facts for design a9365399.
//!
//! The isolated observer supplies the expected launcher binding and reads the
//! pod from the API server. The existing intake still judges grants, freshness,
//! replay and order.

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::{Lifecycle, LifecycleObservation, OwnershipError, RootBinding};

/// Binding annotations written by the dedicated factory pod's launcher.
pub const FACTORY_ACTOR_ANNOTATION: &str = "boss.dev/factory-actor";
pub const FACTORY_WORK_SESSION_ANNOTATION: &str = "boss.dev/factory-work-session";
pub const FACTORY_INVOCATION_ANNOTATION: &str = "boss.dev/factory-invocation";

/// How a binding is spelled on a factory pod: what the launcher writes and the
/// reader compares.
fn binding_annotations(binding: &RootBinding) -> [(&'static str, String); 3] {
    [
        (FACTORY_ACTOR_ANNOTATION, binding.actor.to_string()),
        (
            FACTORY_WORK_SESSION_ANNOTATION,
            binding.work_session.to_string(),
        ),
        (
            FACTORY_INVOCATION_ANNOTATION,
            binding.invocation.to_string(),
        ),
    ]
}

/// The reason a kubelet gives a termination it did not observe.
const STATUS_UNKNOWN: &str = "ContainerStatusUnknown";

/// A uniquely identified executor container's current state as seen by the
/// observer. A historical termination is not its current state.
#[derive(Debug, Clone, Copy)]
pub enum FactoryExecutorState {
    Running,
    Terminated,
}

#[derive(Debug, Clone, Copy)]
pub struct FactoryExecutorStatus {
    pub state: FactoryExecutorState,
    pub restart_count: u32,
}

#[derive(Debug, Clone)]
pub struct FactoryPodObservation {
    /// The binding established by the trusted launcher, including the adapter.
    pub binding: RootBinding,
    pub pod_uid: Uuid,
    /// True only when the observer has established that the executor's
    /// effective restart policy is Never, including any container overrides.
    pub restart_policy_never: bool,
    /// None for an absent, unreadable, ambiguous or waiting executor status.
    pub executor: Option<FactoryExecutorStatus>,
    pub observed_at: DateTime<Utc>,
    /// The observer's id for the original native evidence.
    pub evidence: Uuid,
}

/// Project a native v1 Pod returned by the authenticated API reader. The
/// expected binding, UID and designated executor name come from the trusted
/// launcher record independently of this response. A JSON read alone cannot
/// prove a deletion or authorize an attestation.
pub fn interpret_factory_pod_json(
    expected: &RootBinding,
    expected_pod_uid: Uuid,
    executor_name: &str,
    read: Option<&Value>,
    observed_at: DateTime<Utc>,
    evidence: Uuid,
) -> Result<LifecycleObservation, OwnershipError> {
    let pod =
        read.and_then(|pod| read_factory_pod(pod, expected, executor_name, observed_at, evidence));
    interpret_factory_pod(expected, expected_pod_uid, pod.as_ref())
}

fn read_factory_pod(
    pod: &Value,
    expected: &RootBinding,
    executor_name: &str,
    observed_at: DateTime<Utc>,
    evidence: Uuid,
) -> Option<FactoryPodObservation> {
    if pod["apiVersion"].as_str() != Some("v1")
        || pod["kind"].as_str() != Some("Pod")
        || executor_name.is_empty()
    {
        return None;
    }
    let metadata = &pod["metadata"];
    let pod_uid = metadata["uid"].as_str()?.parse().ok()?;
    if !carries_binding(pod, expected) {
        return None;
    }

    let spec = &pod["spec"];
    let executor = unique_container(&spec["containers"], executor_name)?;
    let status = unique_container(&pod["status"]["containerStatuses"], executor_name)?;
    Some(FactoryPodObservation {
        binding: expected.clone(),
        pod_uid,
        restart_policy_never: never_restarts(spec, executor),
        executor: current_executor_status(status),
        observed_at,
        evidence,
    })
}

/// Whether the pod's annotations spell exactly this binding.
fn carries_binding(pod: &Value, expected: &RootBinding) -> bool {
    let annotations = &pod["metadata"]["annotations"];
    binding_annotations(expected)
        .iter()
        .all(|(key, value)| annotations[*key].as_str() == Some(value.as_str()))
}

/// Whether the executor's effective restart policy is Never, its own override
/// included. The launcher (`launch`) refuses a template by this same rule.
fn never_restarts(spec: &Value, executor: &Value) -> bool {
    let policy = executor
        .get("restartPolicy")
        .unwrap_or(&spec["restartPolicy"]);
    let no_restart_rules = executor
        .get("restartPolicyRules")
        .is_none_or(|rules| rules.as_array().is_some_and(Vec::is_empty));
    policy.as_str() == Some("Never") && no_restart_rules
}

fn unique_container<'a>(containers: &'a Value, name: &str) -> Option<&'a Value> {
    let mut matching = containers
        .as_array()?
        .iter()
        .filter(|entry| entry["name"].as_str() == Some(name));
    let container = matching.next()?;
    matching.next().is_none().then_some(container)
}

fn current_executor_status(status: &Value) -> Option<FactoryExecutorStatus> {
    // The kubelet can lose the restart count. A retained previous state still
    // disqualifies the pod UID as the original executor's incarnation.
    if status
        .get("lastState")
        .is_some_and(|last| !last.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return None;
    }
    let restart_count = status["restartCount"].as_u64()?.try_into().ok()?;
    let state = status["state"].as_object()?;
    if state.len() != 1 {
        return None;
    }
    let state = if state.get("running").is_some_and(Value::is_object) {
        FactoryExecutorState::Running
    } else {
        let terminated = state.get("terminated")?;
        // The kubelet's own word that it lost the container: it invents the
        // exit code (137) and saw no exit, so this is an unseen stop, which
        // 89530c55 leaves unresolved (backlog 942c0bd8).
        if terminated["reason"].as_str() == Some(STATUS_UNKNOWN) {
            return None;
        }
        i32::try_from(terminated["exitCode"].as_i64()?).ok()?;
        FactoryExecutorState::Terminated
    };
    Some(FactoryExecutorStatus {
        state,
        restart_count,
    })
}

/// Interpret a read for one independently expected binding and pod UID. The
/// caller can use that same UID as the incarnation in an attestation. An absent
/// pod or an unsupported harness supplies no lifecycle evidence in this slice.
pub fn interpret_factory_pod(
    expected: &RootBinding,
    expected_pod_uid: Uuid,
    read: Option<&FactoryPodObservation>,
) -> Result<LifecycleObservation, OwnershipError> {
    super::super::validate_binding(expected)?;
    let pod = read.ok_or(OwnershipError::LifecycleUnproved)?;
    if expected_pod_uid.is_nil() || pod.pod_uid.is_nil() || pod.evidence.is_nil() {
        return Err(OwnershipError::Invalid);
    }
    if expected.adapter != launch::FACTORY_LOOP_ADAPTER
        || pod.binding != *expected
        || pod.pod_uid != expected_pod_uid
        || !pod.restart_policy_never
    {
        return Err(OwnershipError::LifecycleUnproved);
    }
    let executor = pod.executor.ok_or(OwnershipError::LifecycleUnproved)?;
    if executor.restart_count != 0 {
        return Err(OwnershipError::LifecycleUnproved);
    }
    let state = match executor.state {
        FactoryExecutorState::Running => Lifecycle::Running,
        FactoryExecutorState::Terminated => Lifecycle::Stopped,
    };
    Ok(LifecycleObservation {
        binding: expected.clone(),
        state,
        observed_at: pod.observed_at,
        evidence: pod.evidence,
    })
}

pub mod api_server;
pub mod cycle;
pub mod filing;
pub mod launch;
pub mod launch_record;

#[cfg(test)]
mod tests;
