use boss_jobs::build_pool_plan::{Hold, Pool, PoolIdentity};
use boss_jobs::build_pool_supervisor::{
    AccountedClaim, Admission, Block, PullJournal, PullOutcome, PullReceipt,
};
use boss_jobs::role_standby::Availability;
use boss_jobs::station_claim::SelectionReceipt;
use boss_jobs::station_feed::FeedReading;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

const OWNER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-a",
    agent: "fixture-agent-a",
    pool: "fixture-pool-a",
};
const OTHER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-b",
    agent: "fixture-agent-b",
    pool: "fixture-pool-b",
};

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

fn feed() -> FeedReading {
    FeedReading {
        limit: 6,
        count: Some(5),
        room: Some(1),
        may_start: Some(true),
        fed_by: vec!["build".into()],
        runs: Some(vec![]),
        depth: Some(5),
        depth_read: "fixture".into(),
        owed_repairs: Some(vec![]),
        trains_and_main: Some(0),
        unread: vec![],
        read_at: now(),
    }
}

fn observe<'a>(pool: &'a Pool<'a>, feed: &'a FeedReading) -> Admission<'a> {
    Admission {
        max_workers: 2,
        pool: Some(pool),
        feed: Some(feed),
        uncounted_reservations: Some(0),
        now: now(),
    }
}

fn pool(owner: PoolIdentity<'static>) -> Pool<'static> {
    Pool {
        owner,
        capacity: 2,
        occupied: 0,
        availability: Availability::Available,
    }
}

fn selection(request: Uuid, job: Uuid, step: Uuid) -> SelectionReceipt {
    SelectionReceipt::from_value(serde_json::json!({
        "version": 2,
        "event_id": Uuid::from_u128(400),
        "request_id": request,
        "actor": OWNER.agent,
        "station": {"name": "build"},
        "selected": {"job_id": job, "step_id": step},
        "claimed_step": {
            "id": step, "job_id": job, "status": "active", "assignee_id": OWNER.agent,
        },
    }))
    .unwrap()
}

fn accounted_claim(run: u128) -> AccountedClaim {
    AccountedClaim {
        run: Uuid::from_u128(run),
        job: Uuid::from_u128(403),
        step: Uuid::from_u128(404),
    }
}

#[test]
fn native_reconciliation_reads_the_request_from_the_station_answer() {
    let feed = feed();
    let pool = pool(OWNER);
    let request = Uuid::from_u128(401);
    let pending = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observe(&pool, &feed), request)
        .unwrap();
    let claim = accounted_claim(402);
    let other = selection(Uuid::from_u128(405), claim.job, claim.step);
    let receipt = PullReceipt::from_native(OWNER, pending.attempt(), &other, Some(claim)).unwrap();
    assert_eq!(pending.reconcile(OWNER, receipt), Err(Block::WrongRequest));

    let matched = selection(request, claim.job, claim.step);
    assert!(matches!(
        PullReceipt::from_native(OWNER, pending.attempt(), &matched, None),
        Err(Block::MissingRun)
    ));
    let wrong_claim = AccountedClaim {
        step: Uuid::from_u128(406),
        ..claim
    };
    assert!(matches!(
        PullReceipt::from_native(OWNER, pending.attempt(), &matched, Some(wrong_claim)),
        Err(Block::WrongClaim)
    ));
    let receipt =
        PullReceipt::from_native(OWNER, pending.attempt(), &matched, Some(claim)).unwrap();
    assert!(!pending.reconcile(OWNER, receipt).unwrap().is_pending());
}

#[test]
fn native_reconciliation_refuses_incomplete_or_unrelated_station_answers() {
    let claim = accounted_claim(410);
    let receipt = selection(Uuid::from_u128(411), claim.job, claim.step);
    for (field, value, expected) in [
        ("/actor", serde_json::json!(OTHER.agent), Block::WrongOwner),
        (
            "/station/name",
            serde_json::json!("review"),
            Block::InvalidSelection,
        ),
        (
            "/claimed_step/id",
            serde_json::json!(Uuid::from_u128(412)),
            Block::WrongClaim,
        ),
        (
            "/event_id",
            serde_json::json!(Uuid::nil()),
            Block::InvalidSelection,
        ),
    ] {
        let mut changed = receipt.value().clone();
        *changed.pointer_mut(field).unwrap() = value;
        let changed = SelectionReceipt::from_value(changed).unwrap();
        assert_eq!(
            PullReceipt::from_native(OWNER, 1, &changed, Some(claim)).unwrap_err(),
            expected,
            "{field}"
        );
    }
}

#[test]
fn a_durable_native_resource_refusal_remains_held() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let claim = accounted_claim(415);
    let request = Uuid::from_u128(416);
    let pending = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observed, request)
        .unwrap();
    let mut refusal = selection(request, claim.job, claim.step).value().clone();
    refusal.as_object_mut().unwrap().remove("claimed_step");
    refusal["outcome"] = serde_json::json!("resource-refused");
    refusal["refusal"] = serde_json::json!({"reason": "fixture"});
    refusal["refused_step"] = serde_json::json!({
        "id": claim.step, "job_id": claim.job, "status": "ready",
    });
    let refusal = SelectionReceipt::from_value(refusal).unwrap();
    let receipt = PullReceipt::from_native(OWNER, pending.attempt(), &refusal, None).unwrap();
    let settled = pending.reconcile(OWNER, receipt).unwrap();
    assert!(!settled.is_pending());
    assert_eq!(
        settled.reserve(OWNER, observed),
        Err(Block::Plan(Hold::PriorPullRefused))
    );
}

#[test]
fn restored_pending_attempt_requires_a_matching_durable_receipt() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let pending = PullJournal::new(OWNER).reserve(OWNER, observed).unwrap();
    let saved = serde_json::to_vec(&pending).unwrap();
    let restored: PullJournal = serde_json::from_slice(&saved).unwrap();

    assert_eq!(
        restored.reserve(OWNER, observed),
        Err(Block::Plan(Hold::PriorPullUnread))
    );
    let outcome = PullOutcome::ClaimAccounted {
        run: Uuid::from_u128(9),
    };
    let receipt = PullReceipt::legacy(OWNER, restored.attempt(), outcome);
    assert_eq!(
        restored.reconcile(
            OWNER,
            PullReceipt::legacy(OTHER, restored.attempt(), outcome),
        ),
        Err(Block::WrongOwner)
    );
    assert_eq!(restored.reconcile(OTHER, receipt), Err(Block::WrongOwner));
    assert_eq!(
        restored.reconcile(OWNER, PullReceipt::legacy(OWNER, 0, outcome),),
        Err(Block::WrongAttempt)
    );
    assert_eq!(
        restored.reconcile(
            OWNER,
            PullReceipt::legacy(
                OWNER,
                restored.attempt(),
                PullOutcome::ClaimAccounted { run: Uuid::nil() },
            ),
        ),
        Err(Block::MissingRun)
    );

    let settled = restored.reconcile(OWNER, receipt).unwrap();
    let next = settled.reserve(OWNER, observed).unwrap();
    assert_eq!(next.attempt(), pending.attempt() + 1);
    assert_eq!(next.reconcile(OWNER, receipt), Err(Block::WrongAttempt));
}

#[test]
fn a_native_pending_pull_requires_its_saved_request_after_restart() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let request = Uuid::from_u128(101);
    let other_request = Uuid::from_u128(102);
    let journal = PullJournal::new(OWNER);
    assert_eq!(
        journal.reserve_for_request(OWNER, observed, Uuid::nil()),
        Err(Block::WrongRequest)
    );
    let pending = journal
        .reserve_for_request(OWNER, observed, request)
        .unwrap();
    let saved = serde_json::to_vec(&pending).unwrap();
    let restored: PullJournal = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.pending_request_id(), Some(request));
    assert_eq!(
        restored.reserve_for_request(OWNER, observed, other_request),
        Err(Block::Plan(Hold::PriorPullUnread))
    );

    let claim = accounted_claim(103);
    let matched = selection(request, claim.job, claim.step);
    let other = selection(other_request, claim.job, claim.step);
    let receipt =
        PullReceipt::from_native(OWNER, restored.attempt(), &matched, Some(claim)).unwrap();
    assert_eq!(
        restored.reconcile(
            OWNER,
            PullReceipt::from_native(OWNER, restored.attempt(), &other, Some(claim)).unwrap(),
        ),
        Err(Block::WrongRequest)
    );
    assert_eq!(restored.reconcile(OTHER, receipt), Err(Block::WrongOwner));
    assert_eq!(
        restored.reconcile(
            OWNER,
            PullReceipt::from_native(OWNER, 0, &matched, Some(claim)).unwrap(),
        ),
        Err(Block::WrongAttempt)
    );
    assert_eq!(serde_json::to_vec(&restored).unwrap(), saved);

    let settled = restored.reconcile(OWNER, receipt).unwrap();
    assert_eq!(settled.pending_request_id(), None);
    let next = settled
        .reserve_for_request(OWNER, observed, other_request)
        .unwrap();
    assert_eq!(next.attempt(), restored.attempt() + 1);
    assert_eq!(next.pending_request_id(), Some(other_request));
    assert_eq!(
        next.reconcile(
            OWNER,
            PullReceipt::from_native(OWNER, next.attempt(), &matched, Some(claim)).unwrap(),
        ),
        Err(Block::WrongRequest)
    );
}

// Landed review of car 0aa70260 (run 442560f2, finding F1): the request
// rode beside the receipt, so a caller that passed the journal's own
// pending_request_id() settled a native reservation on owner and attempt
// alone. The follow-up review 490c6c68 found that the public struct fields
// still permitted the same substitution. Only the station answer now
// supplies the native request.
#[test]
fn a_receipt_that_does_not_name_the_saved_request_leaves_the_pull_held() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let request = Uuid::from_u128(201);
    let pending = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observed, request)
        .unwrap();
    let receipt = PullReceipt::legacy(OWNER, pending.attempt(), PullOutcome::Refused);
    assert_eq!(pending.reconcile(OWNER, receipt), Err(Block::WrongRequest));
    let claim = accounted_claim(206);
    assert!(matches!(
        PullReceipt::from_native(
            OWNER,
            pending.attempt(),
            &selection(Uuid::nil(), claim.job, claim.step),
            Some(claim),
        ),
        Err(Block::WrongRequest)
    ));
    let other = selection(Uuid::from_u128(202), claim.job, claim.step);
    assert_eq!(
        pending.reconcile(
            OWNER,
            PullReceipt::from_native(OWNER, pending.attempt(), &other, Some(claim)).unwrap(),
        ),
        Err(Block::WrongRequest)
    );
    assert!(pending.is_pending());
}

// Finding F2 of the same review: a saved NativePending with the nil
// request deserialized, and no receipt could ever release it. Both
// constructors already refuse nil, so the record refuses it too.
#[test]
fn a_saved_native_pull_with_the_nil_request_does_not_load() {
    let nil = br#"{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":{"NativePending":{"request_id":"00000000-0000-0000-0000-000000000000"}}}"#;
    assert!(serde_json::from_slice::<PullJournal>(nil).is_err());
    let named = br#"{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":{"NativePending":{"request_id":"00000000-0000-0000-0000-0000000000c9"}}}"#;
    let loaded: PullJournal = serde_json::from_slice(named).unwrap();
    assert_eq!(loaded.pending_request_id(), Some(Uuid::from_u128(201)));
    assert_eq!(serde_json::to_vec(&loaded).unwrap(), named);
}

#[test]
fn a_legacy_pending_record_retains_its_old_reconciliation_path() {
    let wire = br#"{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":"Pending"}"#;
    let pending: PullJournal = serde_json::from_slice(wire).unwrap();
    assert_eq!(serde_json::to_vec(&pending).unwrap(), wire);
    assert!(pending.is_pending());
    assert_eq!(pending.pending_request_id(), None);
    let receipt = PullReceipt::legacy(
        OWNER,
        pending.attempt(),
        PullOutcome::Empty { check_at: now() },
    );
    let claim = accounted_claim(208);
    let native = selection(Uuid::from_u128(101), claim.job, claim.step);
    assert_eq!(
        pending.reconcile(
            OWNER,
            PullReceipt::from_native(OWNER, pending.attempt(), &native, Some(claim)).unwrap(),
        ),
        Err(Block::WrongRequest)
    );
    assert!(!pending.reconcile(OWNER, receipt).unwrap().is_pending());
}

#[test]
fn shared_reservation_consumes_the_last_feed_slot_for_both_pools() {
    let feed = feed();
    let first_pool = pool(OWNER);
    let second_pool = pool(OTHER);
    let first = PullJournal::new(OWNER)
        .reserve(OWNER, observe(&first_pool, &feed))
        .unwrap();
    let second = PullJournal::new(OTHER);
    let observed = observe(&second_pool, &feed);
    assert_eq!(first.attempt(), 1);
    assert_eq!(
        second.reserve(
            OTHER,
            Admission {
                uncounted_reservations: Some(1),
                ..observed
            }
        ),
        Err(Block::Plan(Hold::FeedFull))
    );
    assert_eq!(
        second.reserve(
            OTHER,
            Admission {
                uncounted_reservations: None,
                ..observed
            }
        ),
        Err(Block::Plan(Hold::FeedUnread))
    );
    assert!(second.reserve(OTHER, observed).is_ok());
}

/// The station's Empty original for `request` (design ecc45bb1 Q1): the
/// request, actor, station and event, the station's own `check_at`, and
/// no packet. Read through `from_json`, as the receipt door's bytes are.
fn empty_selection(request: Uuid, check_at: DateTime<Utc>) -> SelectionReceipt {
    SelectionReceipt::from_json(
        serde_json::json!({
            "version": 2,
            "event_id": Uuid::from_u128(420),
            "request_id": request,
            "actor": OWNER.agent,
            "station": {"name": "build"},
            "outcome": "empty",
            "check_at": check_at,
        })
        .to_string(),
    )
    .unwrap()
}

/// AN EMPTY PULL SETTLES ON ITS RECORDED RECEIPT (design ecc45bb1 Q1,
/// item 2ae53ee2). Before it, `from_native` refused an Empty original, so
/// a native reservation at an empty station stayed pending and the runner
/// pulled again on every tick. The receipt settles the pull to Empty at
/// the station's own `check_at`, and the next pull waits for it.
#[test]
fn a_recorded_empty_pull_settles_to_empty_at_the_stations_check_at() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let request = Uuid::from_u128(421);
    let pending = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observed, request)
        .unwrap();
    let check_at = now() + TimeDelta::seconds(90);
    let empty = empty_selection(request, check_at);
    let receipt = PullReceipt::from_native(OWNER, pending.attempt(), &empty, None).unwrap();
    let settled = pending.reconcile(OWNER, receipt).unwrap();
    assert!(!settled.is_pending());
    assert_eq!(
        settled.reserve(OWNER, observed),
        Err(Block::Plan(Hold::Empty { check_at })),
        "no resend before the station's check_at"
    );
    assert!(
        settled
            .reserve(
                OWNER,
                Admission {
                    now: check_at,
                    ..observed
                }
            )
            .is_ok()
    );

    let other = empty_selection(Uuid::from_u128(422), check_at);
    let receipt = PullReceipt::from_native(OWNER, pending.attempt(), &other, None).unwrap();
    assert_eq!(
        pending.reconcile(OWNER, receipt),
        Err(Block::WrongRequest),
        "another request's Empty settles nothing"
    );
}

/// THE STATION WRITES WHAT THE RUNNER SETTLES ON (design ecc45bb1 Q1, item
/// 2ae53ee2). Until this car no writer stored an Empty original, so the
/// readers above were exercised only by planted bytes. The build station
/// row the platform bundle publishes serves its own interval, and the
/// writer's receipt for an empty pull there settles the runner's pending
/// pull to Empty at the pull's instant plus that interval: the number is
/// the row's, never the runner's or the store's.
#[test]
fn the_build_stations_own_empty_receipt_settles_at_its_served_interval() {
    let build =
        boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
            .expect("the platform station bundle parses")
            .into_iter()
            .find(|row| row.name == "build")
            .expect("the bundle declares build");
    let minutes = build
        .empty_recheck_minutes
        .expect("the build station serves an Empty recheck");
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("fixture"),
    );
    let request = Uuid::from_u128(430);
    let (written, event) = boss_jobs::station_claim::empty_pull(
        &build,
        OWNER.agent,
        request,
        &Default::default(),
        &stamp,
    )
    .unwrap()
    .expect("a station serving an interval stores an Empty original");
    assert_eq!(event.kind, boss_jobs::events::STATION_PULL_EMPTY);
    assert_eq!(event.payload["receipt_json"], written.json());
    assert_eq!(written["event_id"], serde_json::json!(event.id));
    let served = SelectionReceipt::from_json(written.json().to_owned()).unwrap();
    assert!(served.is_empty_pull());

    let feed = feed();
    let pool = pool(OWNER);
    let observed = Admission {
        now: stamp.timestamp,
        ..observe(&pool, &feed)
    };
    let pending = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observed, request)
        .unwrap();
    let receipt = PullReceipt::from_native(OWNER, pending.attempt(), &served, None).unwrap();
    let settled = pending.reconcile(OWNER, receipt).unwrap();
    let check_at = stamp.timestamp + TimeDelta::minutes(i64::from(minutes));
    assert_eq!(
        settled.reserve(OWNER, observed),
        Err(Block::Plan(Hold::Empty { check_at })),
        "the next pull waits for the row's interval"
    );

    let mut silent = build.clone();
    silent.empty_recheck_minutes = None;
    assert!(
        boss_jobs::station_claim::empty_pull(
            &silent,
            OWNER.agent,
            request,
            &Default::default(),
            &stamp
        )
        .unwrap()
        .is_none(),
        "a station that serves no interval stores nothing"
    );
}

/// An Empty original is believed only in its own words: one that names a
/// packet, a claimed or refused step, an accounted claim, no `check_at`,
/// another actor or another station settles nothing.
#[test]
fn an_empty_receipt_settles_only_in_its_own_words() {
    let check_at = now() + TimeDelta::seconds(90);
    let empty = empty_selection(Uuid::from_u128(423), check_at);
    assert!(PullReceipt::from_native(OWNER, 1, &empty, None).is_ok());
    assert_eq!(
        PullReceipt::from_native(OWNER, 1, &empty, Some(accounted_claim(424))).unwrap_err(),
        Block::InvalidSelection,
        "an Empty pull accounts no claim"
    );
    let ids = serde_json::json!({"job_id": Uuid::from_u128(425), "step_id": Uuid::from_u128(426)});
    let step = serde_json::json!({
        "id": Uuid::from_u128(426), "job_id": Uuid::from_u128(425), "status": "ready",
    });
    for (field, value, expected) in [
        ("/actor", serde_json::json!(OTHER.agent), Block::WrongOwner),
        (
            "/request_id",
            serde_json::json!(Uuid::nil()),
            Block::WrongRequest,
        ),
        (
            "/station",
            serde_json::json!({"name": "review"}),
            Block::InvalidSelection,
        ),
        ("/version", serde_json::json!(1), Block::InvalidSelection),
        (
            "/event_id",
            serde_json::json!(null),
            Block::InvalidSelection,
        ),
        (
            "/check_at",
            serde_json::json!(null),
            Block::InvalidSelection,
        ),
        (
            "/check_at",
            serde_json::json!("in a minute"),
            Block::InvalidSelection,
        ),
        ("/selected", ids, Block::InvalidSelection),
        ("/claimed_step", step.clone(), Block::InvalidSelection),
        ("/refused_step", step, Block::InvalidSelection),
        (
            "/refusal",
            serde_json::json!({"reason": "fixture"}),
            Block::InvalidSelection,
        ),
    ] {
        let mut changed = empty.value().clone();
        changed[&field[1..]] = value;
        let changed = SelectionReceipt::from_value(changed).unwrap();
        assert_eq!(
            PullReceipt::from_native(OWNER, 1, &changed, None).unwrap_err(),
            expected,
            "{field}"
        );
    }
}

#[test]
fn a_definitive_empty_delays_and_a_refusal_stays_held() {
    let feed = feed();
    let pool = pool(OWNER);
    let observed = observe(&pool, &feed);
    let pending = PullJournal::new(OWNER).reserve(OWNER, observed).unwrap();
    let check_at = now() + TimeDelta::seconds(30);
    let receipt = PullReceipt::legacy(OWNER, pending.attempt(), PullOutcome::Empty { check_at });
    let empty = pending.reconcile(OWNER, receipt).unwrap();
    assert_eq!(
        empty.reserve(OWNER, observed),
        Err(Block::Plan(Hold::Empty { check_at }))
    );
    assert!(
        empty
            .reserve(
                OWNER,
                Admission {
                    now: check_at,
                    ..observed
                }
            )
            .is_ok()
    );

    let refused = pending
        .reconcile(
            OWNER,
            PullReceipt::legacy(OWNER, pending.attempt(), PullOutcome::Refused),
        )
        .unwrap();
    assert_eq!(
        refused.reserve(
            OWNER,
            Admission {
                now: check_at,
                ..observed
            }
        ),
        Err(Block::Plan(Hold::PriorPullRefused))
    );
}

#[test]
fn each_attempt_still_needs_the_assigned_pool_and_fresh_available_capacity() {
    let feed = feed();
    let mut own_pool = pool(OWNER);
    own_pool.occupied = 2;
    let journal = PullJournal::new(OWNER);
    let observed = observe(&own_pool, &feed);
    assert_eq!(journal.reserve(OTHER, observed), Err(Block::WrongOwner));
    assert_eq!(
        journal.reserve(OWNER, observed),
        Err(Block::Plan(Hold::AccountFull))
    );
    assert_eq!(
        journal.reserve(
            OWNER,
            Admission {
                pool: None,
                ..observed
            }
        ),
        Err(Block::Plan(Hold::AccountUnread))
    );

    own_pool.occupied = 0;
    let until = now() - TimeDelta::seconds(1);
    own_pool.availability = Availability::Resting { until };
    assert_eq!(
        journal.reserve(OWNER, observe(&own_pool, &feed)),
        Err(Block::Plan(Hold::AccountResting { until }))
    );
}
