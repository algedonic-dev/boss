use super::*;
use chrono::Duration;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{Barrier, Mutex, Notify};

async fn record(
    store: &dyn RootOwnershipRepository,
    native: &dyn NativeRootLifecycle,
    caller: &ActorId,
    request: &OwnershipRequest,
    now: DateTime<Utc>,
    window: ObservationWindow,
) -> Result<OwnershipReceipt, RecordError> {
    record_outcome(store, native, caller, request, window, || {
        EventStamp::new("fixture-root-owner", caller.clone()).with_timestamp(now)
    })
    .await
    .map(RecordOutcome::into_receipt)
}

async fn record_using_factory<F: FnOnce() -> EventStamp + Send>(
    store: &dyn RootOwnershipRepository,
    native: &dyn NativeRootLifecycle,
    caller: &ActorId,
    request: &OwnershipRequest,
    window: ObservationWindow,
    factory: F,
) -> Result<OwnershipReceipt, RecordError> {
    record_outcome(store, native, caller, request, window, factory)
        .await
        .map(RecordOutcome::into_receipt)
}

async fn record_outcome<F: FnOnce() -> EventStamp + Send>(
    store: &dyn RootOwnershipRepository,
    native: &dyn NativeRootLifecycle,
    caller: &ActorId,
    request: &OwnershipRequest,
    window: ObservationWindow,
    factory: F,
) -> Result<RecordOutcome, RecordError> {
    super::record(
        store,
        native,
        &CanonicalRootActor(caller.clone()),
        request,
        window,
        factory,
    )
    .await
}

fn time() -> DateTime<Utc> {
    "2026-11-23T00:00:00Z".parse().unwrap()
}

fn binding(invocation: u128) -> RootBinding {
    RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(invocation),
        adapter: "fixture-app-conversation".into(),
    }
}

fn request(id: u128, invocation: u128, generation: u64) -> OwnershipRequest {
    OwnershipRequest {
        id: Uuid::from_u128(id),
        expected_generation: generation,
        binding: binding(invocation),
        renew_before: time() + Duration::seconds(60),
    }
}

fn window() -> ObservationWindow {
    ObservationWindow {
        max_age_seconds: 30,
        max_lease_seconds: 120,
    }
}

fn fixture_agent(id: &str, aliases: &[&str]) -> crate::agents::AgentRow {
    crate::agents::AgentRow {
        id: id.into(),
        display_name: id.into(),
        default_model: "fixture".into(),
        model_class: None,
        role: None,
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        aliases: aliases.iter().map(|alias| (*alias).into()).collect(),
        stations: Vec::new(),
        factory_rotation: false,
    }
}

#[test]
fn root_actor_resolution_requires_one_valid_registry_owner() {
    let rows = [
        fixture_agent("agent-fixture", &["fixture@example.test", "agent-shared"]),
        fixture_agent("agent-shared", &["fixture@example.test"]),
    ];
    assert_eq!(
        CanonicalRootActor::from_registry(&rows, "agent-shared"),
        Err(OwnershipError::AmbiguousActor)
    );
    assert_eq!(
        CanonicalRootActor::from_registry(&rows, "fixture@example.test"),
        Err(OwnershipError::AmbiguousActor)
    );
    assert_eq!(
        CanonicalRootActor::from_registry(&rows, "agent-unregistered"),
        Err(OwnershipError::UnregisteredActor)
    );
    assert_eq!(
        CanonicalRootActor::from_registry(
            &[fixture_agent("emp-invalid", &["fixture@example.test"])],
            "fixture@example.test"
        ),
        Err(OwnershipError::Invalid)
    );
}

#[tokio::test]
async fn a_registry_alias_cannot_be_a_second_root_ownership_key() {
    let store = Memory::default();
    let native = Native { barrier: None };
    let rows = [fixture_agent("agent-fixture", &["agent-fixture-alias"])];
    let canonical = CanonicalRootActor::from_registry(&rows, "agent-fixture").unwrap();
    let alias = CanonicalRootActor::from_registry(&rows, "agent-fixture-alias").unwrap();
    assert_eq!(canonical, alias);

    let owner = request(100, 1, 0);
    let fresh = |caller: &CanonicalRootActor| {
        let actor = caller.actor_id().clone();
        move || EventStamp::new("fixture-root-owner", actor).with_timestamp(time())
    };
    super::record(
        &store,
        &native,
        &canonical,
        &owner,
        window(),
        fresh(&canonical),
    )
    .await
    .unwrap();
    let mut contender = request(101, 2, 0);
    let uncanonical = ActorId::RegisteredAgent("agent-fixture-alias".into());
    contender.binding.actor = uncanonical.clone();
    assert_eq!(
        super::record(&store, &native, &alias, &contender, window(), fresh(&alias)).await,
        Err(OwnershipError::ActorMismatch.into())
    );
    contender.binding.actor = canonical.actor_id().clone();
    contender.expected_generation = 1;
    assert_eq!(
        super::record(&store, &native, &alias, &contender, window(), fresh(&alias)).await,
        Err(OwnershipError::Occupied {
            work_session: owner.binding.work_session,
            invocation: owner.binding.invocation,
            generation: 1,
        }
        .into())
    );
    assert!(store.read(&uncanonical).await.unwrap().is_none());
    let state = store.state.lock().await;
    assert_eq!(
        (state.rows.len(), state.receipts.len(), state.changes.len()),
        (1, 1, 1)
    );
}

fn observation(root: &RootBinding) -> LifecycleObservation {
    LifecycleObservation {
        binding: root.clone(),
        state: Lifecycle::Running,
        observed_at: time(),
        evidence: Uuid::from_u128(20),
    }
}

fn change(id: u128, invocation: u128, generation: u64) -> OwnershipChange {
    let request = request(id, invocation, generation);
    OwnershipChange {
        observation: observation(&request.binding),
        request,
        recorded_at: time(),
        window: window(),
    }
}

fn work_session(id: JobId, actor: &str, opened_at: DateTime<Utc>) -> boss_core::job::Job {
    use boss_core::job::{Job, JobStatus, Priority, Subject};

    let mut job = Job::new(
        "work-session",
        Subject::new("custom", "fixture-session"),
        "Fixture work session",
        "emp-fixture",
        Priority::Standard,
        opened_at.date_naive(),
    )
    .with_id(id);
    job.status = JobStatus::Open;
    job.opened_at = Some(opened_at);
    job.metadata = serde_json::json!({"actor": actor});
    job
}

#[tokio::test]
async fn a_resumed_root_reads_its_bound_session_even_with_a_newer_session_for_its_actor() {
    use crate::{InMemoryJobs, port::JobsRepository};

    let roots = Memory::default();
    let jobs = InMemoryJobs::new();
    let initial = request(100, 1, 0);
    let root = &initial.binding;
    let agents = [fixture_agent("agent-fixture", &["fixture@example.test"])];
    let caller = CanonicalRootActor::from_registry(&agents, "agent-fixture").unwrap();
    let bound = work_session(root.work_session, "fixture@example.test", time());
    let newer_at = time() + Duration::seconds(1);
    let now = newer_at + Duration::seconds(1);
    let newer = work_session(
        JobId::from_uuid(Uuid::from_u128(11)),
        "agent-fixture",
        newer_at,
    );
    jobs.create_job_at(&bound, time(), &[]).await.unwrap();
    jobs.create_job_at(&newer, newer_at, &[]).await.unwrap();
    record(
        &roots,
        &Native { barrier: None },
        &root.actor,
        &initial,
        time(),
        window(),
    )
    .await
    .unwrap();

    let session = read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, now)
        .await
        .unwrap();
    assert_eq!(session.id, bound.id);
    assert_eq!(jobs.job_reads(&newer.id), 0);

    let mut other_binding = root.clone();
    other_binding.work_session = newer.id;
    assert_eq!(
        read_bound_work_session(&roots, &jobs, &agents, &caller, &other_binding, 1, now).await,
        Err(OwnershipError::Occupied {
            work_session: bound.id,
            invocation: root.invocation,
            generation: 1,
        })
    );
    assert_eq!(jobs.job_reads(&newer.id), 0);

    let renewal = request(101, 1, 1);
    record(
        &roots,
        &Native { barrier: None },
        &root.actor,
        &renewal,
        time(),
        window(),
    )
    .await
    .unwrap();
    let bound_reads = jobs.job_reads(&bound.id);
    assert_eq!(
        read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, now).await,
        Err(OwnershipError::GenerationChanged)
    );
    assert_eq!(jobs.job_reads(&bound.id), bound_reads);
}

#[tokio::test]
async fn a_bound_session_read_distinguishes_absence_invalid_packets_and_storage_failure() {
    use crate::{InMemoryJobs, port::JobsRepository};
    use boss_core::{job::JobStatus, partition::Partition};

    let roots = Memory::default();
    let jobs = InMemoryJobs::new();
    let initial = request(100, 1, 0);
    let root = &initial.binding;
    let agents = [
        fixture_agent("agent-fixture", &[]),
        fixture_agent("agent-other", &[]),
    ];
    let caller = CanonicalRootActor::from_registry(&agents, "agent-fixture").unwrap();
    assert_eq!(
        read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, time()).await,
        Err(OwnershipError::OwnershipMissing)
    );
    assert_eq!(jobs.job_reads(&root.work_session), 0);
    record(
        &roots,
        &Native { barrier: None },
        &root.actor,
        &initial,
        time(),
        window(),
    )
    .await
    .unwrap();
    assert_eq!(
        read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, time()).await,
        Err(OwnershipError::WorkSessionMissing)
    );

    let valid = work_session(root.work_session, "agent-fixture", time());
    let mut wrong_kind = valid.clone();
    wrong_kind.kind = "agent-run".into();
    let mut closed = valid.clone();
    closed.status = JobStatus::Closed;
    let mut shadow = valid.clone();
    shadow.partition = Partition::Shadow;
    let wrong_actor = work_session(root.work_session, "agent-other", time());
    for invalid in [wrong_kind, closed, shadow, wrong_actor] {
        let jobs = InMemoryJobs::new();
        jobs.create_job(&invalid).await.unwrap();
        assert_eq!(
            read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, time()).await,
            Err(OwnershipError::WorkSessionMismatch)
        );
    }

    jobs.create_job(&valid).await.unwrap();
    jobs.fail_job_read(&root.work_session);
    assert_eq!(
        read_bound_work_session(&roots, &jobs, &agents, &caller, root, 1, time()).await,
        Err(OwnershipError::Unavailable)
    );
}

#[test]
fn initial_admission_renews_one_explicit_conversation_and_replays_identically() {
    let first = change(100, 1, 0);
    let one = apply(None, &first).unwrap();
    assert_eq!(one.generation, 1);
    let second = change(101, 1, 1);
    let two = apply(Some(&one), &second).unwrap();
    assert_eq!(two.generation, 2);
    assert_eq!(apply(Some(&two), &second).unwrap(), two);
    assert_eq!(
        apply(Some(&apply(None, &first).unwrap()), &second).unwrap(),
        two
    );
    check_current(&two, &binding(1), 2, time()).unwrap();
}

#[test]
fn same_daemon_or_same_actor_does_not_make_another_conversation_the_owner() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    assert_eq!(apply(Some(&one), &change(101, 2, 1)), Err(occupied(&one)));
    let mut different_session = change(102, 1, 1);
    different_session.request.binding.work_session = JobId::from_uuid(Uuid::from_u128(11));
    different_session.observation.binding = different_session.request.binding.clone();
    assert_eq!(apply(Some(&one), &different_session), Err(occupied(&one)));
    assert_eq!(
        check_current(&one, &binding(2), 1, time()),
        Err(occupied(&one))
    );
}

#[test]
fn generation_and_request_identity_are_fences_not_hints() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    assert_eq!(
        apply(Some(&one), &change(101, 1, 0)),
        Err(OwnershipError::GenerationChanged)
    );
    assert_eq!(
        check_current(&one, &binding(1), 0, time()),
        Err(OwnershipError::GenerationChanged)
    );
    let mut modified = change(100, 1, 0);
    modified.request.renew_before += Duration::seconds(1);
    assert_eq!(
        apply(Some(&one), &modified),
        Err(OwnershipError::RequestChanged)
    );
    let mut overflow = one;
    overflow.generation = u64::MAX;
    overflow.latest.request.expected_generation = u64::MAX - 1;
    assert_eq!(
        apply(Some(&overflow), &change(101, 1, u64::MAX)),
        Err(OwnershipError::Invalid)
    );
}

#[test]
fn delayed_observations_and_old_callbacks_cannot_roll_the_owner_back() {
    let first = apply(None, &change(100, 1, 0)).unwrap();
    let mut renewal = change(101, 1, 1);
    renewal.recorded_at += Duration::seconds(10);
    renewal.observation.observed_at = renewal.recorded_at;
    renewal.request.renew_before += Duration::seconds(10);
    let renewed = apply(Some(&first), &renewal).unwrap();
    let mut delayed = change(102, 1, 2);
    delayed.recorded_at = renewal.recorded_at;
    delayed.request.renew_before = renewal.request.renew_before;
    assert_eq!(
        apply(Some(&renewed), &delayed),
        Err(OwnershipError::ObservationRegressed)
    );
    assert_eq!(
        apply(Some(&renewed), &change(100, 1, 0)),
        Err(OwnershipError::GenerationChanged)
    );
    assert_eq!(
        check_current(&first, &binding(1), 1, time() + Duration::seconds(31)),
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[test]
fn a_fresh_observation_cannot_shorten_the_existing_renewal() {
    let current = apply(None, &change(100, 1, 0)).unwrap();
    let mut renewal = change(101, 1, 1);
    renewal.recorded_at += Duration::seconds(5);
    renewal.observation.observed_at = renewal.recorded_at;
    let accepted = apply(Some(&current), &renewal).unwrap();
    assert_eq!(accepted.generation, 2);
    assert_eq!(
        accepted.latest.request.renew_before,
        current.latest.request.renew_before
    );

    // Recording and observation both advance; only the lease moves backwards.
    renewal.request.renew_before -= Duration::seconds(1);
    assert_eq!(
        apply(Some(&current), &renewal),
        Err(OwnershipError::ObservationRegressed)
    );
}

#[test]
fn an_equal_observation_and_lease_cannot_hide_a_regressed_recording_time() {
    let mut first = change(100, 1, 0);
    first.recorded_at += Duration::seconds(10);
    let current = apply(None, &first).unwrap();
    let mut renewal = change(101, 1, 1);
    renewal.recorded_at = first.recorded_at;
    assert_eq!(apply(Some(&current), &renewal).unwrap().generation, 2);

    // Observation and lease are unchanged and valid at both recording instants.
    renewal.recorded_at -= Duration::seconds(1);
    assert_eq!(
        apply(Some(&current), &renewal),
        Err(OwnershipError::ObservationRegressed)
    );
}

#[test]
fn expiry_unknown_and_stopped_never_become_a_transfer_permission() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    assert_eq!(
        check_current(&one, &binding(1), 1, time() + Duration::seconds(60)),
        Err(OwnershipError::Expired)
    );
    let mut later = change(101, 1, 1);
    later.recorded_at += Duration::seconds(60);
    later.observation.observed_at = later.recorded_at;
    later.request.renew_before = later.recorded_at + Duration::seconds(60);
    assert_eq!(apply(Some(&one), &later), Err(OwnershipError::Expired));
    let mut unknown = change(102, 1, 1);
    unknown.observation.state = Lifecycle::Unknown;
    assert_eq!(
        apply(Some(&one), &unknown),
        Err(OwnershipError::LifecycleUnproved)
    );
    // A stop observed for some OTHER root transfers nothing: only the
    // owner's own observed stop closes its lease (N5, below).
    let mut another_stopped = change(103, 2, 1);
    another_stopped.observation.state = Lifecycle::Stopped;
    assert_eq!(apply(Some(&one), &another_stopped), Err(occupied(&one)));
}

fn stopped(id: u128, invocation: u128, generation: u64) -> OwnershipChange {
    let mut stop = change(id, invocation, generation);
    stop.observation.state = Lifecycle::Stopped;
    stop
}

fn later(mut change: OwnershipChange, seconds: i64) -> OwnershipChange {
    change.recorded_at += Duration::seconds(seconds);
    change.observation.observed_at = change.recorded_at;
    change.request.renew_before = change.recorded_at + Duration::seconds(60);
    change
}

// N5 (review 575d67cf of car 3a1cd747): an Expired, Stopped or Unknown
// owner was absorbing, so the first root to stop would hold its actor
// forever and every later root, the same loop restarted included, read
// Occupied. The owner's OWN observed stop is the one way out: native
// evidence that its commands stopped, which expiry never is (design
// 14b6efdf), fenced by generation like every other transition.
#[test]
fn the_owners_observed_stop_releases_and_a_fresh_root_then_admits() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    let released = apply(Some(&one), &later(stopped(101, 1, 1), 5)).unwrap();
    assert_eq!(released.generation, 2);
    assert_eq!(
        check_current(&released, &binding(1), 2, time() + Duration::seconds(5)),
        Err(OwnershipError::LifecycleUnproved),
        "a released root is nobody's current owner, its own included"
    );
    let two = apply(Some(&released), &later(change(102, 2, 2), 6)).unwrap();
    assert_eq!(two.generation, 3);
    check_current(&two, &binding(2), 3, time() + Duration::seconds(6)).unwrap();
    assert_eq!(
        check_current(&two, &binding(1), 3, time() + Duration::seconds(6)),
        Err(occupied(&two))
    );
    // Replay folds the same three facts to the same projection.
    let replayed = [
        change(100, 1, 0),
        later(stopped(101, 1, 1), 5),
        later(change(102, 2, 2), 6),
    ]
    .iter()
    .try_fold(None, |current: Option<OwnershipState>, change| {
        apply(current.as_ref(), change).map(Some)
    })
    .unwrap();
    assert_eq!(replayed, Some(two));
}

#[test]
fn a_stop_releases_only_the_current_owner_at_its_current_generation() {
    assert_eq!(
        apply(None, &stopped(100, 1, 0)),
        Err(OwnershipError::LifecycleUnproved),
        "nothing is owned, so nothing is released"
    );
    let one = apply(None, &change(100, 1, 0)).unwrap();
    assert_eq!(
        apply(Some(&one), &later(stopped(101, 1, 0), 5)),
        Err(OwnershipError::GenerationChanged)
    );
    let mut other_session = later(stopped(101, 1, 1), 5);
    other_session.request.binding.work_session = JobId::from_uuid(Uuid::from_u128(11));
    other_session.observation.binding = other_session.request.binding.clone();
    assert_eq!(apply(Some(&one), &other_session), Err(occupied(&one)));
    let released = apply(Some(&one), &later(stopped(101, 1, 1), 5)).unwrap();
    assert_eq!(
        apply(Some(&released), &later(stopped(102, 1, 2), 6)),
        Err(OwnershipError::LifecycleUnproved),
        "a released root is not released twice"
    );
    let mut unknown = later(change(102, 2, 2), 6);
    unknown.observation.state = Lifecycle::Unknown;
    assert_eq!(
        apply(Some(&released), &unknown),
        Err(OwnershipError::LifecycleUnproved),
        "a vacancy is not admission for an unproved root"
    );
}

#[test]
fn the_released_invocation_cannot_return_as_the_owner() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    let released = apply(Some(&one), &later(stopped(101, 1, 1), 5)).unwrap();
    assert_eq!(
        apply(Some(&released), &later(change(102, 1, 2), 6)),
        Err(OwnershipError::LifecycleUnproved),
        "its stop is on the record; a new root brings a new invocation"
    );
}

// Review 798ff595: the row keeps only its latest change, so after a second
// owner stops it names only that owner's stop. The first invocation's own
// retained stop is the evidence `admit` refuses its return from.
#[test]
fn admit_refuses_an_invocation_released_before_successive_owners() {
    let changes = [
        change(100, 1, 0),
        later(stopped(101, 1, 1), 5),
        later(change(102, 2, 2), 6),
        later(stopped(103, 2, 3), 7),
    ];
    let mut current = None;
    let mut receipts = Vec::new();
    for change in &changes {
        let state = admit(current.as_ref(), None, change).unwrap();
        receipts.push(OwnershipReceipt {
            change: change.clone(),
            state: state.clone(),
        });
        current = Some(state);
    }
    let state = current.unwrap();
    let returning = later(change(104, 1, 4), 8);
    assert!(
        apply(Some(&state), &returning).is_ok(),
        "the row alone cannot see the first release; that is why admit exists"
    );
    assert_eq!(
        admit(Some(&state), Some(&receipts[1]), &returning),
        Err(OwnershipError::LifecycleUnproved)
    );
    let second_stop = later(stopped(104, 1, 4), 8);
    assert_eq!(
        admit(Some(&state), Some(&receipts[1]), &second_stop),
        Err(OwnershipError::LifecycleUnproved),
        "a released invocation is not released twice either"
    );
    // The evidence must be THIS invocation's own observed stop.
    for wrong in [&receipts[0], &receipts[3]] {
        assert_eq!(
            admit(Some(&state), Some(wrong), &returning),
            Err(OwnershipError::Invalid)
        );
    }
    let mut elsewhere = receipts[1].clone();
    let other = ActorId::RegisteredAgent("agent-other".into());
    elsewhere.change.request.binding.actor = other.clone();
    elsewhere.change.observation.binding.actor = other;
    elsewhere.state.latest = elsewhere.change.clone();
    assert_eq!(
        admit(Some(&state), Some(&elsewhere), &returning),
        Err(OwnershipError::Invalid),
        "another actor's stop says nothing about this actor"
    );
    // The stop's own replay stays apply's idempotence.
    let released = admit(Some(&receipts[0].state), None, &changes[1]).unwrap();
    assert_eq!(
        admit(Some(&released), Some(&receipts[1]), &changes[1]),
        Ok(released)
    );
    let fresh = admit(Some(&state), None, &later(change(105, 3, 4), 9)).unwrap();
    assert_eq!(fresh.generation, 5);
}

#[test]
fn an_observed_stop_closes_an_expired_lease_that_expiry_alone_never_transfers() {
    let one = apply(None, &change(100, 1, 0)).unwrap();
    // Past renew_before: expiry still refuses both the owner and another root.
    assert_eq!(
        apply(Some(&one), &later(change(101, 2, 1), 90)),
        Err(occupied(&one))
    );
    assert_eq!(
        apply(Some(&one), &later(change(101, 1, 1), 90)),
        Err(OwnershipError::Expired)
    );
    let released = apply(Some(&one), &later(stopped(102, 1, 1), 90)).unwrap();
    let two = apply(Some(&released), &later(change(103, 2, 2), 91)).unwrap();
    assert_eq!(two.latest.request.binding, binding(2));
}

#[test]
fn a_release_cannot_move_time_backwards_but_need_not_keep_the_lease() {
    let mut first = change(100, 1, 0);
    first.recorded_at += Duration::seconds(10);
    first.observation.observed_at = first.recorded_at;
    let one = apply(None, &first).unwrap();
    assert_eq!(
        apply(Some(&one), &later(stopped(101, 1, 1), 9)),
        Err(OwnershipError::ObservationRegressed)
    );
    let mut early_observation = later(stopped(101, 1, 1), 11);
    early_observation.observation.observed_at = time() + Duration::seconds(9);
    assert_eq!(
        apply(Some(&one), &early_observation),
        Err(OwnershipError::ObservationRegressed)
    );
    // A stop ends the lease, so a shorter renew_before is not a regression.
    let mut short = later(stopped(101, 1, 1), 11);
    short.request.renew_before = short.recorded_at + Duration::seconds(1);
    let released = apply(Some(&one), &short).unwrap();
    // The next root's own lease is judged from its own recording, not the
    // released root's.
    let mut next = later(change(102, 2, 2), 12);
    next.request.renew_before = next.recorded_at + Duration::seconds(1);
    apply(Some(&released), &next).unwrap();
}

#[test]
fn observations_bind_all_identity_and_time_fields_and_are_bounded() {
    let mut bad = change(100, 1, 0);
    bad.observation.binding.invocation = Uuid::from_u128(2);
    assert_eq!(apply(None, &bad), Err(OwnershipError::LifecycleUnproved));
    for seconds in [-31, 1] {
        let mut bad = change(100, 1, 0);
        bad.observation.observed_at += Duration::seconds(seconds);
        assert_eq!(apply(None, &bad), Err(OwnershipError::LifecycleUnproved));
    }
    let mut bad = change(100, 1, 0);
    bad.request.binding.adapter = "x".repeat(257);
    assert_eq!(apply(None, &bad), Err(OwnershipError::Invalid));
    for bad_id in [0, 1] {
        let mut bad = change(100, 1, 0);
        if bad_id == 0 {
            bad.request.id = Uuid::nil();
        } else {
            bad.observation.evidence = Uuid::nil();
        }
        assert_eq!(apply(None, &bad), Err(OwnershipError::Invalid));
    }
    let mut bad = change(100, 1, 0);
    bad.request.renew_before = time() + Duration::seconds(121);
    assert_eq!(apply(None, &bad), Err(OwnershipError::Invalid));
}

#[test]
fn a_child_checks_the_existing_binding_without_another_transition() {
    let state = apply(None, &change(100, 1, 0)).unwrap();
    let before = state.clone();
    for _ in 0..10 {
        check_current(&state, &binding(1), 1, time()).unwrap();
    }
    assert_eq!(state, before);
    let wire = serde_json::to_vec(&state).unwrap();
    assert_eq!(
        serde_json::from_slice::<OwnershipState>(&wire).unwrap(),
        state
    );
    let mut unknown = serde_json::to_value(&state).unwrap();
    unknown["authority"] = serde_json::json!("release-cars");
    assert!(serde_json::from_value::<OwnershipState>(unknown).is_err());
}

#[derive(Default)]
struct Memory {
    // One aggregate guard: there is no await between any of the three writes.
    state: Mutex<MemoryState>,
    pause: Option<Arc<CommitPause>>,
}

#[derive(Default)]
struct MemoryState {
    rows: HashMap<ActorId, OwnershipState>,
    receipts: HashMap<Uuid, OwnershipReceipt>,
    changes: Vec<OwnershipChange>,
}

#[derive(Default)]
struct CommitPause {
    entered: Notify,
    proceed: Notify,
}

#[async_trait]
impl RootOwnershipRepository for Memory {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        Ok(self.state.lock().await.rows.get(actor).cloned())
    }
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        Ok(self.state.lock().await.receipts.get(&id).cloned())
    }
    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        assert_eq!(stamp.actor(), &change.request.binding.actor);
        assert_eq!(stamp.timestamp, change.recorded_at);
        let mut state = self.state.lock().await;
        if let Some(receipt) = state.receipts.get(&change.request.id) {
            return if receipt.change.request == change.request {
                Ok(RecordOutcome::Reconciled(receipt.clone()))
            } else {
                Err(OwnershipError::RequestChanged)
            };
        }
        let binding = &change.request.binding;
        let released = state.receipts.values().find(|r| {
            r.change.observation.state == Lifecycle::Stopped
                && r.change.request.binding.actor == binding.actor
                && r.change.request.binding.invocation == binding.invocation
        });
        let next = admit(state.rows.get(&binding.actor), released, change)?;
        let receipt = OwnershipReceipt {
            change: change.clone(),
            state: next.clone(),
        };
        if let Some(pause) = &self.pause {
            pause.entered.notify_one();
            pause.proceed.notified().await;
        }
        state
            .rows
            .insert(change.request.binding.actor.clone(), next);
        state.receipts.insert(change.request.id, receipt.clone());
        state.changes.push(change.clone());
        Ok(RecordOutcome::Recorded(receipt))
    }
}

#[tokio::test]
async fn cancelling_a_transaction_before_commit_keeps_all_three_records_absent() {
    let pause = Arc::new(CommitPause::default());
    let store = Arc::new(Memory {
        pause: Some(pause.clone()),
        ..Memory::default()
    });
    let writing = store.clone();
    let mut task = tokio::spawn(async move {
        let request = request(100, 1, 0);
        record(
            writing.as_ref(),
            &Native { barrier: None },
            &request.binding.actor,
            &request,
            time(),
            window(),
        )
        .await
    });
    tokio::select! {
        _ = pause.entered.notified() => {},
        result = &mut task => panic!("writer ended before the observed commit phase: {result:?}"),
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let state = store.state.lock().await;
    assert!(
        state.rows.is_empty(),
        "a cancelled transaction left the actor row"
    );
    assert!(
        state.receipts.is_empty(),
        "a cancelled transaction left a receipt"
    );
    assert!(
        state.changes.is_empty(),
        "a cancelled transaction left a history fact"
    );
}

struct Native {
    barrier: Option<Arc<Barrier>>,
}
#[async_trait]
impl NativeRootLifecycle for Native {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        if let Some(barrier) = &self.barrier {
            barrier.wait().await;
        }
        Ok(observation(binding))
    }
}
struct Dark;
#[async_trait]
impl NativeRootLifecycle for Dark {
    async fn observe(&self, _: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        Err(OwnershipError::Unavailable)
    }
}

struct AdvancingNative {
    clock: Arc<AtomicI64>,
}
#[async_trait]
impl NativeRootLifecycle for AdvancingNative {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        self.clock.store(2, Ordering::SeqCst);
        Ok(LifecycleObservation {
            observed_at: time() + Duration::seconds(1),
            ..observation(binding)
        })
    }
}

#[tokio::test]
async fn stamp_is_minted_after_the_native_observation() {
    let store = Memory::default();
    let clock = Arc::new(AtomicI64::new(0));
    let native = AdvancingNative {
        clock: clock.clone(),
    };
    let request = request(100, 1, 0);
    let receipt = record_using_factory(
        &store,
        &native,
        &request.binding.actor,
        &request,
        window(),
        || {
            EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                .with_timestamp(time() + Duration::seconds(clock.load(Ordering::SeqCst)))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        receipt.change.observation.observed_at,
        time() + Duration::seconds(1)
    );
    assert_eq!(receipt.change.recorded_at, time() + Duration::seconds(2));
}

#[tokio::test]
async fn stamp_actor_mismatch_records_nothing() {
    let store = Memory::default();
    let request = request(100, 1, 0);
    let result = record_using_factory(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        window(),
        || {
            EventStamp::new(
                "fixture-root-owner",
                ActorId::RegisteredAgent("agent-other".into()),
            )
            .with_timestamp(time())
        },
    )
    .await;
    assert_eq!(
        result,
        Err(RecordError::Rejected(OwnershipError::ActorMismatch))
    );
    assert!(store.state.lock().await.changes.is_empty());
}

#[tokio::test]
async fn stamp_factory_is_not_called_when_reconciling_an_original() {
    let store = Memory::default();
    let request = request(100, 1, 0);
    let original = record(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        time(),
        window(),
    )
    .await
    .unwrap();
    let replay = record_using_factory(
        &store,
        &Dark,
        &request.binding.actor,
        &request,
        window(),
        || panic!("an original receipt does not need a fresh record clock"),
    )
    .await
    .unwrap();
    assert_eq!(replay, original);
    assert_eq!(store.state.lock().await.changes.len(), 1);
}

struct DarkRepository;
#[async_trait]
impl RootOwnershipRepository for DarkRepository {
    async fn read(&self, _: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        Err(OwnershipError::Unavailable)
    }
    async fn receipt(&self, _: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        Err(OwnershipError::Unavailable)
    }
    async fn compare_and_record(
        &self,
        _: &OwnershipChange,
        _: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        panic!("a dark read must not reach a writer")
    }
}

#[tokio::test]
async fn a_dark_repository_is_not_an_empty_actor_queue() {
    let request = request(100, 1, 0);
    assert_eq!(
        record(
            &DarkRepository,
            &Native { barrier: None },
            &request.binding.actor,
            &request,
            time(),
            window()
        )
        .await,
        Err(RecordError::Rejected(OwnershipError::Unavailable))
    );
}

#[tokio::test]
async fn concurrent_roots_have_one_recorded_winner_and_replay_matches() {
    let store = Memory::default();
    let native = Native {
        barrier: Some(Arc::new(Barrier::new(2))),
    };
    let a = request(100, 1, 0);
    let b = request(101, 2, 0);
    let (a_result, b_result) = tokio::join!(
        record(&store, &native, &a.binding.actor, &a, time(), window()),
        record(&store, &native, &b.binding.actor, &b, time(), window())
    );
    assert_eq!(
        usize::from(a_result.is_ok()) + usize::from(b_result.is_ok()),
        1
    );
    assert_eq!(store.state.lock().await.changes.len(), 1);
    let loser = a_result
        .as_ref()
        .err()
        .or_else(|| b_result.as_ref().err())
        .unwrap();
    assert_eq!(
        loser,
        &RecordError::Rejected(OwnershipError::GenerationChanged)
    );
    let winner = a_result.or(b_result).unwrap();
    let replayed = apply(None, &store.state.lock().await.changes[0]).unwrap();
    assert_eq!(replayed, winner.state);
}

#[tokio::test]
async fn lost_response_retry_keeps_original_even_after_later_renewal() {
    let store = Memory::default();
    let native = Native { barrier: None };
    let a = request(100, 1, 0);
    let one = record(&store, &native, &a.binding.actor, &a, time(), window())
        .await
        .unwrap();
    let b = request(101, 1, 1);
    record(&store, &native, &b.binding.actor, &b, time(), window())
        .await
        .unwrap();
    let retry = record(
        &store,
        &Dark,
        &a.binding.actor,
        &a,
        time() + Duration::hours(1),
        window(),
    )
    .await
    .unwrap();
    assert_eq!(retry, one);
    assert_eq!(store.state.lock().await.changes.len(), 2);
    let mut changed = a.clone();
    changed.binding.invocation = Uuid::from_u128(2);
    assert_eq!(
        record(
            &store,
            &native,
            &a.binding.actor,
            &changed,
            time(),
            window()
        )
        .await,
        Err(RecordError::Rejected(OwnershipError::RequestChanged))
    );
}

#[derive(Clone, Copy)]
enum ReceiptFault {
    AnotherRequest,
    DifferentState,
    InvalidGeneration,
    UnjudgedChange,
}

struct WrongCommitReceipt {
    store: Memory,
    fault: ReceiptFault,
}

#[async_trait]
impl RootOwnershipRepository for WrongCommitReceipt {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        self.store.read(actor).await
    }

    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        self.store.receipt(id).await
    }

    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        let mut receipt = self
            .store
            .compare_and_record(change, stamp)
            .await?
            .into_receipt();
        match self.fault {
            ReceiptFault::AnotherRequest => {
                receipt.change.request.id = Uuid::from_u128(999);
                receipt.state.latest = receipt.change.clone();
            }
            ReceiptFault::DifferentState => {
                receipt.state.latest.observation.evidence = Uuid::from_u128(999);
            }
            ReceiptFault::InvalidGeneration => receipt.state.generation += 1,
            ReceiptFault::UnjudgedChange => {
                receipt.change.observation.evidence = Uuid::from_u128(999);
                receipt.state.latest = receipt.change.clone();
            }
        }
        Ok(RecordOutcome::Recorded(receipt))
    }
}

#[tokio::test]
async fn a_wrong_post_write_receipt_is_refused_and_the_original_write_remains_reconcilable() {
    for fault in [
        ReceiptFault::AnotherRequest,
        ReceiptFault::DifferentState,
        ReceiptFault::InvalidGeneration,
    ] {
        let store = WrongCommitReceipt {
            store: Memory::default(),
            fault,
        };
        let request = request(100, 1, 0);
        let result = record(
            &store,
            &Native { barrier: None },
            &request.binding.actor,
            &request,
            time(),
            window(),
        )
        .await;
        let expected = match fault {
            ReceiptFault::AnotherRequest | ReceiptFault::DifferentState => {
                OwnershipError::RequestChanged
            }
            ReceiptFault::UnjudgedChange => OwnershipError::UnjudgedChange,
            ReceiptFault::InvalidGeneration => OwnershipError::Invalid,
        };
        assert_eq!(
            result,
            Err(RecordError::Reconcile {
                request_id: request.id,
                cause: expected
            })
        );

        let original = store.store.receipt(request.id).await.unwrap().unwrap();
        let state = store.store.state.lock().await;
        assert_eq!(
            state.rows.get(&request.binding.actor),
            Some(&original.state)
        );
        assert_eq!(state.receipts.len(), 1);
        assert_eq!(
            state.changes.as_slice(),
            std::slice::from_ref(&original.change)
        );
        drop(state);
        assert_eq!(
            record(
                &store,
                &Dark,
                &request.binding.actor,
                &request,
                time(),
                window()
            )
            .await,
            Ok(original)
        );
        assert_eq!(store.store.state.lock().await.changes.len(), 1);
    }
}

struct LostReply {
    store: Memory,
    drop_reply: AtomicBool,
}
#[async_trait]
impl RootOwnershipRepository for LostReply {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        self.store.read(actor).await
    }
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        self.store.receipt(id).await
    }
    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        let result = self.store.compare_and_record(change, stamp).await?;
        if self.drop_reply.swap(false, Ordering::SeqCst) {
            Err(OwnershipError::CommitUnknown(change.request.id))
        } else {
            Ok(result)
        }
    }
}

#[tokio::test]
async fn an_actual_post_commit_error_stays_unknown_until_its_original_receipt_is_read() {
    let store = LostReply {
        store: Memory::default(),
        drop_reply: AtomicBool::new(true),
    };
    let request = request(100, 1, 0);
    let first = record(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        time(),
        window(),
    )
    .await;
    assert_eq!(
        first,
        Err(RecordError::Reconcile {
            request_id: request.id,
            cause: OwnershipError::CommitUnknown(request.id)
        })
    );
    assert_eq!(store.store.state.lock().await.changes.len(), 1);
    let retry = record(
        &store,
        &Dark,
        &request.binding.actor,
        &request,
        time(),
        window(),
    )
    .await
    .unwrap();
    assert_eq!(retry.state.generation, 1);
    assert_eq!(store.store.state.lock().await.changes.len(), 1);
}

#[tokio::test]
async fn unknown_lifecycle_or_wrong_actor_records_nothing_and_another_actor_is_independent() {
    let store = Memory::default();
    let native = Native { barrier: None };
    let a = request(100, 1, 0);
    assert_eq!(
        record(&store, &Dark, &a.binding.actor, &a, time(), window()).await,
        Err(RecordError::Rejected(OwnershipError::Unavailable))
    );
    let other = ActorId::RegisteredAgent("agent-other".into());
    assert_eq!(
        record(&store, &native, &other, &a, time(), window()).await,
        Err(RecordError::Rejected(OwnershipError::ActorMismatch))
    );
    assert!(store.state.lock().await.changes.is_empty());
    record(&store, &native, &a.binding.actor, &a, time(), window())
        .await
        .unwrap();
    let mut b = request(101, 2, 0);
    b.binding.actor = other.clone();
    record(&store, &native, &other, &b, time(), window())
        .await
        .unwrap();
    assert_eq!(store.state.lock().await.changes.len(), 2);
}

#[tokio::test]
async fn a_new_record_and_its_historical_reconciliation_are_distinct_outcomes() {
    let store = Memory::default();
    let request = request(100, 1, 0);
    let fresh = record_outcome(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        window(),
        || {
            EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                .with_timestamp(time())
        },
    )
    .await
    .unwrap();
    let replay = record_outcome(
        &store,
        &Dark,
        &request.binding.actor,
        &request,
        window(),
        || panic!("historical reconciliation must not mint a stamp"),
    )
    .await
    .unwrap();
    let current = store.read(&request.binding.actor).await.unwrap().unwrap();
    assert_eq!(
        check_current(
            &current,
            &request.binding,
            1,
            time() + Duration::seconds(120)
        ),
        Err(OwnershipError::Expired)
    );
    assert_ne!(
        fresh, replay,
        "a historical receipt must not look like this call recorded ownership"
    );
    assert!(matches!(&fresh, RecordOutcome::Recorded(_)));
    assert!(matches!(&replay, RecordOutcome::Reconciled(_)));
    assert_eq!(
        fresh.receipt(),
        replay.receipt(),
        "copy the original, not a fresh observation"
    );
}

#[tokio::test]
async fn a_fresh_receipt_cannot_substitute_an_unjudged_lifecycle_change() {
    let store = WrongCommitReceipt {
        store: Memory::default(),
        fault: ReceiptFault::UnjudgedChange,
    };
    let request = request(100, 1, 0);
    let result = record(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        time(),
        window(),
    )
    .await;
    assert_eq!(
        result,
        Err(RecordError::Reconcile {
            request_id: request.id,
            cause: OwnershipError::UnjudgedChange,
        })
    );
    let original = store.receipt(request.id).await.unwrap().unwrap();
    assert_eq!(original.change.observation.evidence, Uuid::from_u128(20));
}

#[tokio::test]
async fn invalid_acknowledgment_names_the_unknown_write_outcome() {
    let store = WrongCommitReceipt {
        store: Memory::default(),
        fault: ReceiptFault::AnotherRequest,
    };
    let request = request(100, 1, 0);
    let result = record(
        &store,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        time(),
        window(),
    )
    .await;
    let error = result.unwrap_err();
    assert_eq!(
        error,
        RecordError::Reconcile {
            request_id: request.id,
            cause: OwnershipError::RequestChanged,
        }
    );
    assert!(
        error.to_string().contains("write outcome"),
        "a committed write was reported as an ordinary refusal: {error}"
    );
    assert!(store.receipt(request.id).await.unwrap().is_some());
}

struct DistinctNative {
    barrier: Barrier,
    evidence: AtomicU64,
}

#[async_trait]
impl NativeRootLifecycle for DistinctNative {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        let evidence = Uuid::from_u128(u128::from(self.evidence.fetch_add(1, Ordering::SeqCst)));
        self.barrier.wait().await;
        Ok(LifecycleObservation {
            evidence,
            ..observation(binding)
        })
    }
}

#[tokio::test]
async fn concurrent_duplicates_reconcile_the_actual_original_despite_different_observations() {
    let store = Memory::default();
    let native = DistinctNative {
        barrier: Barrier::new(2),
        evidence: AtomicU64::new(20),
    };
    let request = request(100, 1, 0);
    let factory = || {
        EventStamp::new("fixture-root-owner", request.binding.actor.clone()).with_timestamp(time())
    };
    let (one, two) = tokio::join!(
        record_outcome(
            &store,
            &native,
            &request.binding.actor,
            &request,
            window(),
            factory
        ),
        record_outcome(
            &store,
            &native,
            &request.binding.actor,
            &request,
            window(),
            factory
        )
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(
        usize::from(matches!(&one, RecordOutcome::Recorded(_)))
            + usize::from(matches!(&two, RecordOutcome::Recorded(_))),
        1
    );
    assert_eq!(
        usize::from(matches!(&one, RecordOutcome::Reconciled(_)))
            + usize::from(matches!(&two, RecordOutcome::Reconciled(_))),
        1
    );
    assert_eq!(
        native.evidence.load(Ordering::SeqCst),
        22,
        "two distinct observations really occurred"
    );
    assert_eq!(one.receipt(), two.receipt());
    let state = store.state.lock().await;
    assert_eq!(state.changes.len(), 1);
    assert_eq!(state.receipts.len(), 1);
    assert_eq!(state.rows[&request.binding.actor].generation, 1);
}

#[derive(Clone, Copy)]
enum DuplicateFault {
    Missing,
    Changed,
    Unavailable,
    Pause,
}

struct DuplicateReply {
    store: Memory,
    fault: DuplicateFault,
    after_commit: AtomicBool,
    pause: Arc<CommitPause>,
}

impl DuplicateReply {
    fn new(fault: DuplicateFault) -> Self {
        Self {
            store: Memory::default(),
            fault,
            after_commit: AtomicBool::new(false),
            pause: Arc::new(CommitPause::default()),
        }
    }
}

#[async_trait]
impl RootOwnershipRepository for DuplicateReply {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        self.store.read(actor).await
    }
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        if self.after_commit.swap(false, Ordering::SeqCst) {
            match self.fault {
                DuplicateFault::Unavailable => return Err(OwnershipError::Unavailable),
                DuplicateFault::Pause => {
                    self.pause.entered.notify_one();
                    self.pause.proceed.notified().await;
                }
                _ => {}
            }
        }
        self.store.receipt(id).await
    }
    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        let mut receipt = if matches!(self.fault, DuplicateFault::Missing) {
            OwnershipReceipt {
                change: change.clone(),
                state: apply(None, change)?,
            }
        } else {
            self.store
                .compare_and_record(change, stamp)
                .await?
                .into_receipt()
        };
        if matches!(self.fault, DuplicateFault::Changed) {
            receipt.change.observation.evidence = Uuid::from_u128(999);
            receipt.state.latest = receipt.change.clone();
        }
        self.after_commit.store(true, Ordering::SeqCst);
        Ok(RecordOutcome::Reconciled(receipt))
    }
}

#[tokio::test]
async fn a_duplicate_label_cannot_substitute_for_its_retained_original() {
    for (fault, cause) in [
        (
            DuplicateFault::Missing,
            OwnershipError::OriginalReceiptMissing,
        ),
        (
            DuplicateFault::Changed,
            OwnershipError::OriginalReceiptChanged,
        ),
        (DuplicateFault::Unavailable, OwnershipError::Unavailable),
    ] {
        let store = DuplicateReply::new(fault);
        let request = request(100, 1, 0);
        let result = record_outcome(
            &store,
            &Native { barrier: None },
            &request.binding.actor,
            &request,
            window(),
            || {
                EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                    .with_timestamp(time())
            },
        )
        .await;
        assert_eq!(
            result,
            Err(RecordError::Reconcile {
                request_id: request.id,
                cause
            })
        );
        if !matches!(fault, DuplicateFault::Missing) {
            let original = store.store.receipt(request.id).await.unwrap().unwrap();
            let retry = record_outcome(
                &store,
                &Dark,
                &request.binding.actor,
                &request,
                window(),
                || panic!("reconcile without a stamp"),
            )
            .await
            .unwrap();
            assert_eq!(retry, RecordOutcome::Reconciled(original));
            assert_eq!(store.store.state.lock().await.changes.len(), 1);
        }
    }
}

#[tokio::test]
async fn cancellation_after_a_write_does_not_erase_the_original_fact() {
    let store = Arc::new(DuplicateReply::new(DuplicateFault::Pause));
    let writing = store.clone();
    let mut task = tokio::spawn(async move {
        let request = request(100, 1, 0);
        record_outcome(
            writing.as_ref(),
            &Native { barrier: None },
            &request.binding.actor,
            &request,
            window(),
            || {
                EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                    .with_timestamp(time())
            },
        )
        .await
    });
    tokio::select! {
        _ = store.pause.entered.notified() => {},
        result = &mut task => panic!("writer ended before the observed post-write receipt read: {result:?}"),
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let request = request(100, 1, 0);
    let original = store.store.receipt(request.id).await.unwrap().unwrap();
    let state = store.store.state.lock().await;
    assert_eq!(state.rows[&request.binding.actor], original.state);
    assert_eq!(state.receipts.len(), 1);
    assert_eq!(
        state.changes.as_slice(),
        std::slice::from_ref(&original.change)
    );
    drop(state);
    let retry = record_outcome(
        store.as_ref(),
        &Dark,
        &request.binding.actor,
        &request,
        window(),
        || panic!("reconcile without a stamp"),
    )
    .await
    .unwrap();
    assert_eq!(retry, RecordOutcome::Reconciled(original));
}

struct CommitBeforeRead {
    store: Memory,
    first_receipt: AtomicBool,
    original: OwnershipChange,
    receipt_fault: Option<OwnershipError>,
    hide_original: bool,
    corrupt_original: bool,
}

struct LaterEvidence;

#[async_trait]
impl NativeRootLifecycle for LaterEvidence {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        Ok(LifecycleObservation {
            evidence: Uuid::from_u128(99),
            ..observation(binding)
        })
    }
}

impl CommitBeforeRead {
    fn new() -> Self {
        Self {
            store: Memory::default(),
            first_receipt: AtomicBool::new(true),
            original: change(100, 1, 0),
            receipt_fault: None,
            hide_original: false,
            corrupt_original: false,
        }
    }
}

#[async_trait]
impl RootOwnershipRepository for CommitBeforeRead {
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        if self.first_receipt.swap(false, Ordering::SeqCst) {
            return Ok(None);
        }
        if let Some(error) = &self.receipt_fault {
            return Err(error.clone());
        }
        if self.hide_original {
            return Ok(None);
        }
        let mut original = self.store.receipt(id).await?;
        if self.corrupt_original {
            original.as_mut().unwrap().change.request.renew_before += Duration::seconds(1);
        }
        Ok(original)
    }

    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        let stamp = EventStamp::new("fixture-root-owner", actor.clone()).with_timestamp(time());
        self.store
            .compare_and_record(&self.original, &stamp)
            .await?;
        self.store.read(actor).await
    }

    async fn compare_and_record(
        &self,
        _: &OwnershipChange,
        _: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        panic!("the late duplicate must reconcile, never attempt a second write")
    }
}

#[tokio::test]
async fn a_same_request_committed_between_receipt_and_read_reconciles_its_trusted_original() {
    let store = CommitBeforeRead::new();
    let request = request(100, 1, 0);
    let outcome = record_outcome(
        &store,
        &LaterEvidence,
        &request.binding.actor,
        &request,
        window(),
        || {
            EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                .with_timestamp(time())
        },
    )
    .await
    .expect("same input committed after the first receipt read is reconciliation");
    let original = store.store.receipt(request.id).await.unwrap().unwrap();
    assert_eq!(outcome, RecordOutcome::Reconciled(original));
    assert_eq!(store.store.state.lock().await.changes.len(), 1);
}

#[tokio::test]
async fn a_late_original_read_failure_is_named_without_a_second_write() {
    for (fault, missing, corrupt, expected) in [
        (
            Some(OwnershipError::Unavailable),
            false,
            false,
            OwnershipError::Unavailable,
        ),
        (None, true, false, OwnershipError::OriginalReceiptMissing),
        (None, false, true, OwnershipError::RequestChanged),
    ] {
        let store = CommitBeforeRead {
            receipt_fault: fault,
            hide_original: missing,
            corrupt_original: corrupt,
            ..CommitBeforeRead::new()
        };
        let request = request(100, 1, 0);
        let result = record_outcome(
            &store,
            &Dark,
            &request.binding.actor,
            &request,
            window(),
            || panic!("the late original needs no new stamp"),
        )
        .await;
        assert_eq!(result, Err(RecordError::Rejected(expected)));
        assert_eq!(store.store.state.lock().await.changes.len(), 1);
    }
}

#[tokio::test]
async fn changed_input_cannot_use_the_late_duplicate_reconciliation() {
    let store = CommitBeforeRead::new();
    let mut changed = request(100, 1, 0);
    changed.renew_before += Duration::seconds(1);
    let result = record_outcome(
        &store,
        &Native { barrier: None },
        &changed.binding.actor,
        &changed,
        window(),
        || {
            EventStamp::new("fixture-root-owner", changed.binding.actor.clone())
                .with_timestamp(time())
        },
    )
    .await;
    assert_eq!(
        result,
        Err(RecordError::Rejected(OwnershipError::RequestChanged))
    );
    assert_eq!(store.store.state.lock().await.changes.len(), 1);
}

struct WrongUnknownId;

#[async_trait]
impl RootOwnershipRepository for WrongUnknownId {
    async fn read(&self, _: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        Ok(None)
    }
    async fn receipt(&self, _: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        Ok(None)
    }
    async fn compare_and_record(
        &self,
        _: &OwnershipChange,
        _: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        Err(OwnershipError::CommitUnknown(Uuid::from_u128(999)))
    }
}

#[tokio::test]
async fn an_unknown_commit_for_another_id_is_a_contract_fault_not_an_alternate_retry() {
    let request = request(100, 1, 0);
    let error = record_outcome(
        &WrongUnknownId,
        &Native { barrier: None },
        &request.binding.actor,
        &request,
        window(),
        || {
            EventStamp::new("fixture-root-owner", request.binding.actor.clone())
                .with_timestamp(time())
        },
    )
    .await
    .unwrap_err();
    let RecordError::Reconcile { request_id, cause } = error else {
        panic!("crossing a write boundary must not claim no write")
    };
    assert_eq!(request_id, request.id);
    assert!(
        !matches!(cause, OwnershipError::CommitUnknown(_)),
        "a wrong adapter id is not a valid commit-unknown answer"
    );
    assert!(
        cause
            .to_string()
            .contains(&Uuid::from_u128(999).to_string()),
        "retain the actual wrong id as evidence"
    );
    assert!(
        !cause.to_string().contains("reconcile its original receipt"),
        "the wrong id must not suggest another reconciliation target"
    );
}

struct StoppedNative;
#[async_trait]
impl NativeRootLifecycle for StoppedNative {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        Ok(LifecycleObservation {
            state: Lifecycle::Stopped,
            ..observation(binding)
        })
    }
}

// The request names no lifecycle: whether a recording renews or releases
// is the lifecycle adapter's observation of the actual root, never the
// caller's word (N5).
#[tokio::test]
async fn the_lifecycle_adapter_not_the_request_decides_a_release() {
    let store = Memory::default();
    let first = request(100, 1, 0);
    let actor = first.binding.actor.clone();
    let native = Native { barrier: None };
    record(&store, &native, &actor, &first, time(), window())
        .await
        .unwrap();
    let renewal = request(101, 1, 1);
    let renewed = record(&store, &native, &actor, &renewal, time(), window())
        .await
        .unwrap();
    assert_eq!(renewed.change.observation.state, Lifecycle::Running);
    let stop = request(102, 1, 2);
    let released = record(&store, &StoppedNative, &actor, &stop, time(), window())
        .await
        .unwrap();
    assert_eq!(released.state.generation, 3);
    assert_eq!(released.change.observation.state, Lifecycle::Stopped);
    let next = request(103, 2, 3);
    let admitted = record(&store, &native, &actor, &next, time(), window())
        .await
        .unwrap();
    assert_eq!(admitted.state.latest.request.binding, binding(2));
    assert_eq!(store.state.lock().await.changes.len(), 4);
}

// Review 798ff595 of car c4ceb7a8: the actor row keeps only its latest
// change, so after a second owner came and stopped, the row no longer named
// the FIRST released invocation and that invocation was admitted again. The
// no-return invariant is judged from the retained stop, across any number
// of successive owners, and the refused return writes nothing.
#[tokio::test]
async fn a_released_invocation_never_returns_after_successive_owners() {
    let store = Memory::default();
    let native = Native { barrier: None };
    let actor = binding(1).actor;
    for (request, lifecycle) in [
        (request(100, 1, 0), &native as &dyn NativeRootLifecycle),
        (request(101, 1, 1), &StoppedNative),
        (request(102, 2, 2), &native),
        (request(103, 2, 3), &StoppedNative),
    ] {
        record(&store, lifecycle, &actor, &request, time(), window())
            .await
            .unwrap();
    }
    let returning = request(104, 1, 4);
    assert_eq!(
        record(&store, &native, &actor, &returning, time(), window()).await,
        Err(RecordError::Rejected(OwnershipError::LifecycleUnproved)),
        "its stop is retained; a new root brings a new invocation"
    );
    assert_eq!(store.state.lock().await.changes.len(), 4);
    assert_eq!(store.receipt(returning.id).await, Ok(None));
    let fresh = record(
        &store,
        &native,
        &actor,
        &request(105, 3, 4),
        time(),
        window(),
    )
    .await
    .unwrap();
    assert_eq!(fresh.state.latest.request.binding, binding(3));
}
