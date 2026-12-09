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
