use serde_json::json;

use super::*;

fn api_pod() -> serde_json::Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "uid": Uuid::from_u128(3).to_string(),
            "annotations": {
                "boss.dev/factory-actor": "agent-codex",
                "boss.dev/factory-work-session": Uuid::from_u128(1).to_string(),
                "boss.dev/factory-invocation": Uuid::from_u128(2).to_string()
            }
        },
        "spec": {
            "restartPolicy": "Never",
            "containers": [{"name": "executor"}, {"name": "helper"}]
        },
        "status": {
            "containerStatuses": [
                {"name": "helper", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}},
                {"name": "executor", "restartCount": 0, "state": {"running": {}}}
            ]
        }
    })
}

fn read_api_pod(pod: Option<&serde_json::Value>) -> Result<LifecycleObservation, OwnershipError> {
    let expected = witnessed_pod();
    interpret_factory_pod_json(
        &expected.binding,
        expected.pod_uid,
        "executor",
        pod,
        expected.observed_at,
        expected.evidence,
    )
}

#[test]
fn only_the_named_current_container_supplies_lifecycle_evidence() {
    let mut pod = api_pod();
    let expected = witnessed_pod();
    for (state, lifecycle) in [
        (json!({"running": {}}), Lifecycle::Running),
        (json!({"terminated": {"exitCode": 1}}), Lifecycle::Stopped),
    ] {
        pod["status"]["containerStatuses"][1]["state"] = state;
        assert_eq!(
            read_api_pod(Some(&pod)).unwrap(),
            LifecycleObservation {
                binding: expected.binding.clone(),
                state: lifecycle,
                observed_at: expected.observed_at,
                evidence: expected.evidence,
            }
        );
    }

    pod["spec"]["restartPolicy"] = json!("Always");
    pod["spec"]["containers"][0]["restartPolicy"] = json!("Never");
    assert_eq!(read_api_pod(Some(&pod)).unwrap().state, Lifecycle::Stopped);
}

#[test]
fn shared_unbound_and_misbound_pods_cannot_supply_lifecycle_evidence() {
    for path in [
        "/metadata/annotations/boss.dev~1factory-actor",
        "/metadata/annotations/boss.dev~1factory-work-session",
        "/metadata/annotations/boss.dev~1factory-invocation",
        "/metadata/uid",
    ] {
        let mut pod = api_pod();
        *pod.pointer_mut(path).unwrap() = json!(Uuid::from_u128(12).to_string());
        assert!(
            matches!(
                read_api_pod(Some(&pod)),
                Err(OwnershipError::LifecycleUnproved)
            ),
            "{path}"
        );
    }
    let mut pod = api_pod();
    pod["metadata"]["name"] = json!("boss-dev");
    pod["metadata"]["annotations"] = json!({});
    assert!(matches!(
        read_api_pod(Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
}

#[test]
fn disappearance_deletion_pending_and_historical_stop_do_not_attest_stop() {
    let mut pod = api_pod();
    pod["metadata"]["deletionTimestamp"] = json!("2026-12-12T13:31:14Z");
    pod["status"]["phase"] = json!("Failed");
    pod["status"]["containerStatuses"][1]["state"] = json!({"waiting": {}});
    pod["status"]["containerStatuses"][1]["lastState"] = json!({"terminated": {"exitCode": 0}});
    for read in [Some(&pod), None] {
        assert!(matches!(
            read_api_pod(read),
            Err(OwnershipError::LifecycleUnproved)
        ));
    }
}

/// The kubelet writes this termination when it can no longer find the
/// container at all. It reports that nobody saw the exit, not an exit
/// (backlog 942c0bd8).
#[test]
fn a_termination_the_kubelet_did_not_see_is_not_a_stop() {
    let mut pod = api_pod();
    pod["status"]["phase"] = json!("Failed");
    pod["status"]["containerStatuses"][1]["state"] = json!({"terminated": {
        "exitCode": 137,
        "reason": "ContainerStatusUnknown",
        "message": "The container could not be located when the pod was terminated",
        "startedAt": null,
        "finishedAt": null
    }});
    assert_eq!(
        read_api_pod(Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    );
    // The same exit code with the kubelet's own account of it is a stop.
    for reason in ["OOMKilled", "Error"] {
        pod["status"]["containerStatuses"][1]["state"]["terminated"]["reason"] = json!(reason);
        assert_eq!(
            read_api_pod(Some(&pod)).unwrap().state,
            Lifecycle::Stopped,
            "{reason}"
        );
    }
}

#[test]
fn contradictory_incomplete_or_duplicate_status_does_not_supply_evidence() {
    for status in [
        json!({"name": "executor", "restartCount": 0, "state": {"terminated": {}}}),
        json!({"name": "executor", "state": {"running": {}}}),
        json!({"name": "executor", "restartCount": 0, "state": {"running": {}, "waiting": {}}}),
        json!({"name": "executor", "restartCount": 0, "state": {"running": {}},
            "lastState": {"terminated": {"exitCode": 0}}}),
    ] {
        let mut pod = api_pod();
        pod["status"]["containerStatuses"][1] = status;
        assert!(matches!(
            read_api_pod(Some(&pod)),
            Err(OwnershipError::LifecycleUnproved)
        ));
    }
    let mut pod = api_pod();
    pod["status"]["containerStatuses"][0]["name"] = json!("executor");
    assert!(matches!(
        read_api_pod(Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
}

#[test]
fn restart_overrides_and_restarts_refuse_the_pod_uid_as_incarnation() {
    for (path, value) in [
        ("/spec/restartPolicy", json!("OnFailure")),
        ("/spec/containers/0/restartPolicy", json!("Always")),
        (
            "/spec/containers/0/restartPolicyRules",
            json!([{"action": "Restart"}]),
        ),
        ("/status/containerStatuses/1/restartCount", json!(1)),
    ] {
        let mut pod = api_pod();
        if let Some(field) = pod.pointer_mut(path) {
            *field = value;
        } else {
            let (parent, key) = path.rsplit_once('/').unwrap();
            pod.pointer_mut(parent).unwrap()[key] = value;
        }
        assert!(
            matches!(
                read_api_pod(Some(&pod)),
                Err(OwnershipError::LifecycleUnproved)
            ),
            "{path}"
        );
    }
}
