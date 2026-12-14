use boss_core::actor::ActorId;
use boss_core::job::JobId;
use chrono::DateTime;
use serde_json::json;
use uuid::Uuid;

use super::*;
use crate::root_invocation::observer::factory_pod::{
    FACTORY_ACTOR_ANNOTATION, interpret_factory_pod_json,
};
use crate::root_invocation::{Lifecycle, OwnershipError};

fn binding() -> RootBinding {
    RootBinding {
        actor: ActorId::RegisteredAgent("agent-codex".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(1)),
        invocation: Uuid::from_u128(2),
        adapter: "factory-loop".into(),
    }
}

fn template() -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "any-seat",
            "namespace": "seats",
            "labels": {"app": "factory-seat"},
            "annotations": {"boss.dev/purpose": "a factory seat"}
        },
        "spec": {
            "restartPolicy": "Never",
            "automountServiceAccountToken": false,
            "containers": [{"name": "executor", "image": "seat"}, {"name": "helper"}]
        }
    })
}

/// The pod as the API server would answer it once the kubelet reports.
fn reported(mut pod: Value, uid: Uuid, state: Value) -> Value {
    pod["metadata"]["uid"] = json!(uid.to_string());
    pod["status"] = json!({"containerStatuses": [
        {"name": "helper", "restartCount": 0, "state": {"running": {}}},
        {"name": "executor", "restartCount": 0, "state": state},
    ]});
    pod
}

#[test]
fn the_observer_reads_the_lifecycle_of_exactly_the_invocation_that_was_bound() {
    let bound = bind_factory_pod(&template(), &binding()).unwrap();
    let uid = Uuid::from_u128(3);
    let read = |expected: &RootBinding, state: Value| {
        interpret_factory_pod_json(
            expected,
            uid,
            FACTORY_EXECUTOR_CONTAINER,
            Some(&reported(bound.clone(), uid, state)),
            DateTime::UNIX_EPOCH,
            Uuid::from_u128(4),
        )
    };
    for (state, lifecycle) in [
        (json!({"running": {}}), Lifecycle::Running),
        (json!({"terminated": {"exitCode": 0}}), Lifecycle::Stopped),
    ] {
        let observation = read(&binding(), state).unwrap();
        assert_eq!(observation.state, lifecycle);
        assert_eq!(observation.binding, binding());
    }
    let another = RootBinding {
        invocation: Uuid::from_u128(9),
        ..binding()
    };
    assert_eq!(
        read(&another, json!({"running": {}})),
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[test]
fn a_bound_pod_is_named_for_its_invocation_and_selected_by_one_label() {
    let bound = bind_factory_pod(&template(), &binding()).unwrap();
    let mut expected = template();
    expected["metadata"]["name"] = json!("factory-seat-00000000-0000-0000-0000-000000000002");
    expected["metadata"]["labels"][FACTORY_SEAT_LABEL] = json!("true");
    let annotations = &mut expected["metadata"]["annotations"];
    annotations["boss.dev/factory-actor"] = json!("agent-codex");
    annotations["boss.dev/factory-work-session"] = json!("00000000-0000-0000-0000-000000000001");
    annotations["boss.dev/factory-invocation"] = json!("00000000-0000-0000-0000-000000000002");
    // Everything the template said and the binding did not name stays.
    assert_eq!(bound, expected);

    // A DNS label, as a pod's hostname must be.
    let name = bound["metadata"]["name"].as_str().unwrap();
    assert!(name.len() <= 63, "{name}");
}

#[test]
fn a_binding_already_in_the_template_never_survives() {
    let mut copied = template();
    let stale = RootBinding {
        actor: ActorId::RegisteredAgent("agent-claude-b".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(7)),
        invocation: Uuid::from_u128(8),
        ..binding()
    };
    copied["metadata"] = bind_factory_pod(&template(), &stale).unwrap()["metadata"].clone();
    assert_eq!(
        bind_factory_pod(&copied, &binding()).unwrap(),
        bind_factory_pod(&template(), &binding()).unwrap()
    );
}

#[test]
fn a_template_without_labels_or_annotations_is_bound() {
    let mut bare = template();
    let metadata = bare["metadata"].as_object_mut().unwrap();
    metadata.remove("labels");
    metadata.remove("annotations");
    let bound = bind_factory_pod(&bare, &binding()).unwrap();
    assert_eq!(
        bound["metadata"]["labels"],
        json!({FACTORY_SEAT_LABEL: "true"})
    );
    assert_eq!(
        bound["metadata"]["annotations"][FACTORY_ACTOR_ANNOTATION],
        "agent-codex"
    );
}

#[test]
fn only_a_factory_loop_run_by_a_registered_agent_is_bound() {
    let conversation = RootBinding {
        adapter: "app-conversation".into(),
        ..binding()
    };
    assert_eq!(
        bind_factory_pod(&template(), &conversation),
        Err(FactoryPodRefusal::UnsupportedAdapter)
    );
    for invalid in [
        RootBinding {
            actor: "emp-david".parse().unwrap(),
            ..binding()
        },
        RootBinding {
            invocation: Uuid::nil(),
            ..binding()
        },
        RootBinding {
            work_session: JobId::from_uuid(Uuid::nil()),
            ..binding()
        },
    ] {
        assert_eq!(
            bind_factory_pod(&template(), &invalid),
            Err(FactoryPodRefusal::InvalidBinding)
        );
    }
}

/// `template()` with the value at `pointer`'s parent key replaced.
fn template_with(parent: &str, key: &str, value: Value) -> Value {
    let mut changed = template();
    changed.pointer_mut(parent).unwrap()[key] = value;
    changed
}

#[test]
fn a_template_whose_lifecycle_could_never_be_proved_is_refused_before_launch() {
    for (parent, key, value, refusal) in [
        ("", "kind", json!("Deployment"), FactoryPodRefusal::NotAPod),
        ("", "apiVersion", json!("v2"), FactoryPodRefusal::NotAPod),
        ("", "metadata", json!(null), FactoryPodRefusal::NotAPod),
        ("/metadata", "labels", json!([]), FactoryPodRefusal::NotAPod),
        (
            "/metadata",
            "annotations",
            json!("x"),
            FactoryPodRefusal::NotAPod,
        ),
        (
            "/spec",
            "containers",
            json!([{"name": "helper"}]),
            FactoryPodRefusal::NoSingleExecutor,
        ),
        (
            "/spec",
            "containers",
            json!([{"name": "executor"}, {"name": "executor"}]),
            FactoryPodRefusal::NoSingleExecutor,
        ),
        (
            "/spec",
            "restartPolicy",
            json!("OnFailure"),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec",
            "restartPolicy",
            json!(null),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec/containers/0",
            "restartPolicy",
            json!("Always"),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
        (
            "/spec/containers/0",
            "restartPolicyRules",
            json!([{"action": "Restart"}]),
            FactoryPodRefusal::ExecutorMayRestart,
        ),
    ] {
        let changed = template_with(parent, key, value);
        assert_eq!(
            bind_factory_pod(&changed, &binding()),
            Err(refusal),
            "{parent}/{key}: {changed}"
        );
    }
}

#[test]
fn a_template_that_hands_the_pod_an_api_token_is_refused() {
    let mut defaulted = template();
    defaulted["spec"]
        .as_object_mut()
        .unwrap()
        .remove("automountServiceAccountToken");
    for tokened in [
        // Absent, the pod takes its ServiceAccount's own default: a mount.
        defaulted,
        template_with("/spec", "automountServiceAccountToken", json!(true)),
        template_with(
            "/spec",
            "volumes",
            json!([
                {"name": "work", "emptyDir": {}},
                {"name": "token", "projected": {"sources": [
                    {"configMap": {"name": "ca"}},
                    {"serviceAccountToken": {"path": "token"}}
                ]}}
            ]),
        ),
    ] {
        assert_eq!(
            bind_factory_pod(&tokened, &binding()),
            Err(FactoryPodRefusal::ApiToken),
            "{tokened}"
        );
    }
    let projected_ca = template_with(
        "/spec",
        "volumes",
        json!([{"name": "ca", "projected": {"sources": [{"configMap": {"name": "ca"}}]}}]),
    );
    assert!(bind_factory_pod(&projected_ca, &binding()).is_ok());
}
