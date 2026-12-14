//! The launch record's judgement, pure (design b1a57de0, Q1 answered by
//! David 2026-12-13 14:54Z: option A).

use super::*;
use crate::root_invocation::observer::factory_pod::launch::factory_pod_name;
use boss_core::job::JobId;

fn binding() -> RootBinding {
    RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(20),
        adapter: FACTORY_LOOP_ADAPTER.into(),
    }
}

fn launcher() -> ActorId {
    launcher_of(FACTORY_LOOP_ADAPTER)
}

fn record() -> LaunchRecord {
    let binding = binding();
    LaunchRecord {
        launcher: launcher(),
        pod_name: factory_pod_name(&binding),
        binding,
        pod_uid: Uuid::from_u128(30),
    }
}

#[test]
fn the_factory_loop_launcher_is_its_own_automation_actor() {
    assert_eq!(launcher().to_string(), "automation:launcher:factory-loop");
    // Never the observer of the same adapter: Q1 kept the two apart.
    assert_ne!(
        launcher(),
        crate::observer_credential::actor_of(FACTORY_LOOP_ADAPTER)
    );
}

#[test]
fn a_launch_filed_by_its_launcher_is_new() {
    assert_eq!(
        judge_launch(&launcher(), &record(), &[]),
        Ok(LaunchFiling::New)
    );
}

#[test]
fn a_launch_filed_by_anyone_but_its_launcher_is_refused() {
    let record = record();
    for filer in [
        // The seat the record describes, through the machine-token door.
        record.binding.actor.clone(),
        crate::observer_credential::actor_of(FACTORY_LOOP_ADAPTER),
        launcher_of("app-conversation"),
        ActorId::automation("platform"),
    ] {
        assert_eq!(
            judge_launch(&filer, &record, &[]),
            Err(LaunchRefusal::NotTheLauncher),
            "{filer}"
        );
    }
}

#[test]
fn a_record_naming_another_launcher_than_its_filer_is_refused() {
    let mut other = record();
    other.launcher = launcher_of("app-conversation");
    assert_eq!(
        judge_launch(&launcher(), &other, &[]),
        Err(LaunchRefusal::NotTheLauncher)
    );
}

#[test]
fn a_launch_names_the_pod_its_invocation_is_launched_as() {
    let mut renamed = record();
    renamed.pod_name = "factory-seat-someone-else".into();
    assert_eq!(
        judge_launch(&launcher(), &renamed, &[]),
        Err(LaunchRefusal::WrongPodName)
    );
}

#[test]
fn a_nil_pod_uid_is_refused() {
    let mut nil = record();
    nil.pod_uid = Uuid::nil();
    assert_eq!(
        judge_launch(&launcher(), &nil, &[]),
        Err(LaunchRefusal::NilPodUid)
    );
}

#[test]
fn only_a_valid_factory_loop_binding_is_launched() {
    let mut alias = record();
    alias.binding.actor = ActorId::automation("platform");
    assert_eq!(
        judge_launch(&launcher(), &alias, &[]),
        Err(LaunchRefusal::InvalidBinding)
    );
    let mut nil = record();
    nil.binding.invocation = Uuid::nil();
    assert_eq!(
        judge_launch(&launcher(), &nil, &[]),
        Err(LaunchRefusal::InvalidBinding)
    );
    let mut app = record();
    app.binding.adapter = "app-conversation".into();
    app.launcher = launcher_of("app-conversation");
    assert_eq!(
        judge_launch(&launcher_of("app-conversation"), &app, &[]),
        Err(LaunchRefusal::UnsupportedAdapter)
    );
}

#[test]
fn the_same_launch_filed_again_is_already_recorded() {
    let record = record();
    assert_eq!(
        judge_launch(&launcher(), &record, std::slice::from_ref(&record)),
        Ok(LaunchFiling::AlreadyRecorded)
    );
}

#[test]
fn a_launch_record_never_changes() {
    let kept = record();
    let mut other_pod = kept.clone();
    other_pod.pod_uid = Uuid::from_u128(31);
    assert_eq!(
        judge_launch(&launcher(), &other_pod, std::slice::from_ref(&kept)),
        Err(LaunchRefusal::Conflicts)
    );
    let mut other_session = kept.clone();
    other_session.binding.work_session = JobId::from_uuid(Uuid::from_u128(11));
    assert_eq!(
        judge_launch(&launcher(), &other_session, std::slice::from_ref(&kept)),
        Err(LaunchRefusal::Conflicts)
    );
    // One pod is never two seats: its UID kept for another invocation.
    let mut other_invocation = kept.clone();
    other_invocation.binding.invocation = Uuid::from_u128(21);
    other_invocation.pod_name = factory_pod_name(&other_invocation.binding);
    assert_eq!(
        judge_launch(&launcher(), &other_invocation, std::slice::from_ref(&kept)),
        Err(LaunchRefusal::Conflicts)
    );
    // Identical to one kept row and different from another is still a
    // conflict: the record would answer for two launches.
    assert_eq!(
        judge_launch(&launcher(), &kept, &[kept.clone(), other_invocation]),
        Err(LaunchRefusal::Conflicts)
    );
}

#[test]
fn a_record_is_the_expected_pod_the_observer_cycle_takes() {
    let record = record();
    let expected = record.expected();
    assert_eq!(expected.binding, record.binding);
    assert_eq!(expected.pod_uid, record.pod_uid);
}

#[test]
fn a_record_refuses_a_field_it_does_not_know() {
    let mut json = serde_json::to_value(record()).unwrap();
    assert_eq!(
        serde_json::from_value::<LaunchRecord>(json.clone()).unwrap(),
        record()
    );
    json["adopted"] = serde_json::json!(true);
    assert!(serde_json::from_value::<LaunchRecord>(json).is_err());
}
