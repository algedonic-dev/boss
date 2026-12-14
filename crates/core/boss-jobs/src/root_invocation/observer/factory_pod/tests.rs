use boss_core::job::JobId;

use super::*;
use crate::root_invocation::Lifecycle;

mod json;

fn witnessed_pod() -> FactoryPodObservation {
    FactoryPodObservation {
        binding: RootBinding {
            actor: "agent-codex".parse().unwrap(),
            work_session: JobId::from_uuid(Uuid::from_u128(1)),
            invocation: Uuid::from_u128(2),
            adapter: "factory-loop".into(),
        },
        pod_uid: Uuid::from_u128(3),
        restart_policy_never: true,
        executor: Some(FactoryExecutorStatus {
            state: FactoryExecutorState::Running,
            restart_count: 0,
        }),
        observed_at: DateTime::UNIX_EPOCH,
        evidence: Uuid::from_u128(4),
    }
}

#[test]
fn matching_pod_evidence_preserves_binding_time_and_evidence_id() {
    let mut pod = witnessed_pod();
    for (state, lifecycle) in [
        (FactoryExecutorState::Running, Lifecycle::Running),
        (FactoryExecutorState::Terminated, Lifecycle::Stopped),
    ] {
        pod.executor.as_mut().unwrap().state = state;
        let observation = interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)).unwrap();
        assert_eq!(
            observation,
            LifecycleObservation {
                binding: pod.binding.clone(),
                state: lifecycle,
                observed_at: pod.observed_at,
                evidence: pod.evidence,
            }
        );
    }
}

#[test]
fn missing_or_ambiguous_executor_evidence_cannot_supply_a_stop() {
    let mut pod = witnessed_pod();
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, None),
        Err(OwnershipError::LifecycleUnproved)
    ));

    pod.executor = None;
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
}

#[test]
fn replaced_executor_cannot_speak_for_the_pod_incarnation() {
    let mut pod = witnessed_pod();
    pod.executor.as_mut().unwrap().state = FactoryExecutorState::Terminated;
    assert!(matches!(
        interpret_factory_pod(&pod.binding, Uuid::from_u128(5), Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
    pod.restart_policy_never = false;
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
    pod.restart_policy_never = true;
    pod.executor.as_mut().unwrap().restart_count = 1;
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
}

#[test]
fn the_launcher_binding_must_match_the_exact_factory_invocation() {
    let pod = witnessed_pod();
    let different_bindings = [
        RootBinding {
            actor: "agent-claude-b".parse().unwrap(),
            ..pod.binding.clone()
        },
        RootBinding {
            work_session: JobId::from_uuid(Uuid::from_u128(5)),
            ..pod.binding.clone()
        },
        RootBinding {
            invocation: Uuid::from_u128(5),
            ..pod.binding.clone()
        },
    ];
    for binding in different_bindings {
        assert!(matches!(
            interpret_factory_pod(&binding, pod.pod_uid, Some(&pod)),
            Err(OwnershipError::LifecycleUnproved)
        ));
    }
}

#[test]
fn an_app_conversation_cannot_borrow_factory_pod_evidence() {
    let mut pod = witnessed_pod();
    pod.binding.adapter = "app-conversation".into();
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::LifecycleUnproved)
    ));
}

#[test]
fn nil_native_evidence_and_pod_ids_are_invalid() {
    let mut pod = witnessed_pod();
    pod.evidence = Uuid::nil();
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::Invalid)
    ));

    pod.evidence = Uuid::from_u128(4);
    pod.pod_uid = Uuid::nil();
    assert!(matches!(
        interpret_factory_pod(&pod.binding, pod.pod_uid, Some(&pod)),
        Err(OwnershipError::Invalid)
    ));
}
