//! Bind a factory pod at launch, so the isolated observer can read it
//! (design a9365399 Q1, David 2026-12-11; backlog 7bfa8db1).
//!
//! WHY. The design has a launcher, never the executor, write the binding
//! (canonical actor, work-session, invocation) as pod annotations, and the
//! observer read pods under one label selector. The reader
//! ([`super::interpret_factory_pod_json`]) landed first and nothing wrote
//! what it reads. This is the write half, beside the reader so the keys, the
//! executor's name and the restart rule are one definition each.
//!
//! WHAT IT DOES. [`bind_factory_pod`] takes a v1 Pod template and one
//! [`RootBinding`] and answers the exact manifest a launcher would create.
//! It refuses a template whose pod the reader could never answer Running or
//! Stopped for: the launch is the last moment that is cheap to learn.
//!
//! WHAT IT DOES NOT DO. It is pure: it creates no pod, reads no cluster and
//! nothing calls it as of 2026-12-12. It resolves no alias (a caller passes
//! the canonical actor its own boundary resolved) and grants nothing. That
//! only the launcher may write the annotations on a LIVE pod is the cluster
//! Role's to hold; here the pod is only kept from carrying a ServiceAccount
//! token of its own. A kubeconfig inside a Secret the template mounts is not
//! visible in a manifest, so the seat pod's own car owes that check.

use serde_json::{Map, Value, json};

use super::{RootBinding, binding_annotations, never_restarts, unique_container};

/// The one adapter whose lifecycle a pod's status is evidence for, and whose
/// launches are recorded (`super::launch_record`).
pub const FACTORY_LOOP_ADAPTER: &str = "factory-loop";
/// The one label the observer selects factory pods by; its value is `true`.
pub const FACTORY_SEAT_LABEL: &str = "boss.dev/factory-seat";
/// The container whose lifecycle is the root's. Any other container in the
/// pod is a helper and says nothing about the root.
pub const FACTORY_EXECUTOR_CONTAINER: &str = "executor";

/// Why a pod was not bound. Each names the one thing to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FactoryPodRefusal {
    #[error("the root binding is invalid: a registered agent and non-nil ids are required")]
    InvalidBinding,
    #[error("pod status is lifecycle evidence for the factory-loop adapter alone")]
    UnsupportedAdapter,
    #[error("the template is not a v1 Pod with object metadata, labels and annotations")]
    NotAPod,
    #[error("the template must have exactly one container named `executor`")]
    NoSingleExecutor,
    #[error("the executor may restart; its effective restartPolicy must be Never, with no rules")]
    ExecutorMayRestart,
    #[error(
        "the pod would carry a ServiceAccount token; set automountServiceAccountToken: false and \
         project none, so the executor cannot rewrite its own binding"
    )]
    ApiToken,
}

/// The name of the pod `binding` is launched as: the launcher gives it and
/// the observer asks for it. It is the invocation's, so launching one
/// invocation twice asks the API server for a name already taken rather than
/// starting a second root.
pub fn factory_pod_name(binding: &RootBinding) -> String {
    format!("factory-seat-{}", binding.invocation)
}

/// The manifest that launches `template` as the factory pod of `binding`:
/// the template with its name, the observer's label and the binding's
/// annotations set. Whatever the template said for those is replaced, so a
/// manifest copied from a live seat cannot carry that seat's binding.
pub fn bind_factory_pod(
    template: &Value,
    binding: &RootBinding,
) -> Result<Value, FactoryPodRefusal> {
    crate::root_invocation::validate_binding(binding)
        .map_err(|_| FactoryPodRefusal::InvalidBinding)?;
    if binding.adapter != FACTORY_LOOP_ADAPTER {
        return Err(FactoryPodRefusal::UnsupportedAdapter);
    }
    if template["apiVersion"].as_str() != Some("v1") || template["kind"].as_str() != Some("Pod") {
        return Err(FactoryPodRefusal::NotAPod);
    }
    let spec = &template["spec"];
    let executor = unique_container(&spec["containers"], FACTORY_EXECUTOR_CONTAINER)
        .ok_or(FactoryPodRefusal::NoSingleExecutor)?;
    if !never_restarts(spec, executor) {
        return Err(FactoryPodRefusal::ExecutorMayRestart);
    }
    if carries_api_token(spec) {
        return Err(FactoryPodRefusal::ApiToken);
    }

    let mut pod = template.clone();
    let metadata = pod["metadata"]
        .as_object_mut()
        .ok_or(FactoryPodRefusal::NotAPod)?;
    metadata.insert("name".into(), json!(factory_pod_name(binding)));
    object_under(metadata, "labels")?.insert(FACTORY_SEAT_LABEL.into(), json!("true"));
    let annotations = object_under(metadata, "annotations")?;
    for (key, value) in binding_annotations(binding) {
        annotations.insert(key.into(), json!(value));
    }
    Ok(pod)
}

/// Absent, `automountServiceAccountToken` is the ServiceAccount's choice, and
/// its default is to mount: only an explicit false carries none.
fn carries_api_token(spec: &Value) -> bool {
    let projected = |volume: &Value| {
        volume["projected"]["sources"]
            .as_array()
            .is_some_and(|sources| {
                sources
                    .iter()
                    .any(|source| source.get("serviceAccountToken").is_some())
            })
    };
    spec["automountServiceAccountToken"].as_bool() != Some(false)
        || spec["volumes"]
            .as_array()
            .is_some_and(|volumes| volumes.iter().any(projected))
}

fn object_under<'a>(
    metadata: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>, FactoryPodRefusal> {
    metadata
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(FactoryPodRefusal::NotAPod)
}

#[cfg(test)]
mod tests;
