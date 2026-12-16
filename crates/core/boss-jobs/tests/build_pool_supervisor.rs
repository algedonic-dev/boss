use boss_jobs::build_pool_plan::{Hold, Pool, PoolIdentity};
use boss_jobs::build_pool_supervisor::{
    AccountedClaim, Admission, Block, PullJournal, PullReceipt,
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
        urgent_pass: None,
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
    let nil_run = AccountedClaim {
        run: Uuid::nil(),
        ..claim
    };
    assert!(matches!(
        PullReceipt::from_native(OWNER, pending.attempt(), &matched, Some(nil_run)),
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

/// The station's refusal of `request` for want of `resource`, as
/// `record_attempt_consumed` writes it: the refused step still READY, the
/// station row it was judged by, and the instant it was judged.
fn refused(request: Uuid, event: u128, resource: &str, at: DateTime<Utc>) -> SelectionReceipt {
    let claim = accounted_claim(415);
    let mut refusal = selection(request, claim.job, claim.step).value().clone();
    refusal.as_object_mut().unwrap().remove("claimed_step");
    refusal["event_id"] = serde_json::json!(Uuid::from_u128(event));
    refusal["station"]["empty_recheck_minutes"] = serde_json::json!(5);
    refusal["selected_at"] = serde_json::json!(at);
    refusal["outcome"] = serde_json::json!("resource-refused");
    refusal["refusal"] = serde_json::json!({"pool": resource, "reason": "capacity-exhausted"});
    refusal["refused_step"] = serde_json::json!({
        "id": claim.step, "job_id": claim.job, "status": "ready",
    });
    SelectionReceipt::from_value(refusal).unwrap()
}

/// `journal`'s next pull, reserved at `at` under `request`.
fn pull(journal: &PullJournal, request: Uuid, at: DateTime<Utc>) -> Result<PullJournal, Block> {
    let (feed, pool) = (feed(), pool(OWNER));
    let observed = Admission {
        now: at,
        ..observe(&pool, &feed)
    };
    journal.reserve_for_request(OWNER, observed, request)
}

fn settle(journal: &PullJournal, answer: &SelectionReceipt) -> PullJournal {
    let claim = answer.get("claimed_step").map(|_| accounted_claim(402));
    let receipt = PullReceipt::from_native(OWNER, journal.attempt(), answer, claim).unwrap();
    journal.reconcile(OWNER, receipt).unwrap()
}

/// D1 of design cccd9440: a refusal is the station judging a resource at
/// one instant, so it ends at the recheck the station's own row serves,
/// and the next pull is judged by the station again. Until then it held
/// its pool for good, and only an edit of the stored JSON ended it.
#[test]
fn a_refused_pull_asks_again_at_the_stations_own_recheck() {
    let request = Uuid::from_u128(416);
    let pending = pull(&PullJournal::new(OWNER), request, now()).unwrap();
    let settled = settle(&pending, &refused(request, 417, "host:w-1", now()));
    assert!(!settled.is_pending(), "a refusal claimed nothing");
    let check_at = now() + TimeDelta::minutes(5);

    let saved = serde_json::to_vec(&settled).unwrap();
    let restored: PullJournal = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored, settled, "its end survives a restart");
    let next = Uuid::from_u128(418);
    for at in [now(), check_at - TimeDelta::seconds(1)] {
        assert_eq!(
            pull(&restored, next, at),
            Err(Block::Plan(Hold::PriorPullRefused { check_at }))
        );
    }
    let again = pull(&restored, next, check_at).unwrap();
    assert_eq!(again.attempt(), settled.attempt() + 1);
    assert_eq!(again.pending_request_id(), Some(next));
}

/// The recheck ends the hold, not the admission: the account, the pool and
/// the feed are judged again as for any pull.
#[test]
fn a_refused_pull_past_its_recheck_still_needs_room() {
    let request = Uuid::from_u128(416);
    let pending = pull(&PullJournal::new(OWNER), request, now()).unwrap();
    let settled = settle(&pending, &refused(request, 417, "host:w-1", now()));
    let (feed, mut full) = (feed(), pool(OWNER));
    full.occupied = full.capacity;
    let observed = Admission {
        now: now() + TimeDelta::minutes(5),
        ..observe(&full, &feed)
    };
    assert_eq!(
        settled.reserve_for_request(OWNER, observed, Uuid::from_u128(418)),
        Err(Block::Plan(Hold::AccountFull))
    );
}

/// A refusal that does not say when to ask again, or what refused it,
/// settles nothing: the runner has no number of its own to use instead,
/// and a recheck of zero would pull again on every tick.
#[test]
fn a_refusal_settles_only_with_the_stations_interval_and_its_resource() {
    let request = Uuid::from_u128(416);
    let whole = refused(request, 417, "host:w-1", now());
    assert!(PullReceipt::from_native(OWNER, 1, &whole, None).is_ok());
    for (field, value) in [
        ("/station", serde_json::json!({"name": "build"})),
        ("/station/empty_recheck_minutes", serde_json::json!(null)),
        ("/station/empty_recheck_minutes", serde_json::json!(0)),
        ("/station/empty_recheck_minutes", serde_json::json!(-5)),
        ("/station/empty_recheck_minutes", serde_json::json!("5")),
        (
            "/station/empty_recheck_minutes",
            serde_json::json!(i64::MAX),
        ),
        ("/selected_at", serde_json::json!(null)),
        ("/selected_at", serde_json::json!("just now")),
        ("/refusal", serde_json::json!({"reason": "fixture"})),
        ("/refusal/pool", serde_json::json!(" ")),
    ] {
        let mut changed = whole.value().clone();
        *changed.pointer_mut(field).unwrap() = value;
        let expected = match changed["station"]["empty_recheck_minutes"] {
            serde_json::Value::Null => Block::NoRecheckInterval,
            _ => Block::InvalidSelection,
        };
        let changed = SelectionReceipt::from_value(changed).unwrap();
        assert_eq!(
            PullReceipt::from_native(OWNER, 1, &changed, None).unwrap_err(),
            expected,
            "{field}"
        );
    }
}

/// `journal` after one more pull that the station refused for `resource`.
fn refuse_again(journal: &PullJournal, n: u128, resource: &str) -> PullJournal {
    let at = now() + TimeDelta::hours(i64::try_from(n).unwrap());
    let request = Uuid::from_u128(600 + n);
    let pending = pull(journal, request, at).unwrap();
    settle(&pending, &refused(request, 700 + n, resource, at))
}

/// D1: the third refusal in a row of one resource is an alarm's reason,
/// naming the resource and the three refusals. It is read off the journal,
/// so a runner that died before filing it reads the same reason again, and
/// a fourth refusal moves neither the reason nor its three events.
#[test]
fn three_refusals_of_one_resource_in_a_row_are_an_alarms_reason() {
    let one = refuse_again(&PullJournal::new(OWNER), 1, "host:w-1");
    let two = refuse_again(&one, 2, "host:w-1");
    assert_eq!((one.refusal_alarm(), two.refusal_alarm()), (None, None));

    let three = refuse_again(&two, 3, "host:w-1");
    let saved = serde_json::to_vec(&three).unwrap();
    let three: PullJournal = serde_json::from_slice(&saved).unwrap();
    let events = [701, 702, 703].map(Uuid::from_u128);
    let alarm = three.refusal_alarm().expect("a third refusal alarms");
    assert_eq!(alarm.resource, "host:w-1");
    assert_eq!(alarm.consecutive, 3);
    assert_eq!(alarm.events, events);

    let pending = pull(&three, Uuid::from_u128(650), now() + TimeDelta::hours(4)).unwrap();
    assert!(
        pending.refusal_alarm().is_some(),
        "asking again does not end the streak"
    );
    let four = refuse_again(&three, 4, "host:w-1");
    let alarm = four.refusal_alarm().unwrap();
    assert_eq!(alarm.consecutive, 4);
    assert_eq!(alarm.events, events, "the record does not grow");
}

#[test]
fn another_outcome_or_another_resource_starts_the_count_again() {
    let two = refuse_again(
        &refuse_again(&PullJournal::new(OWNER), 1, "host:w-1"),
        2,
        "host:w-1",
    );
    let other = refuse_again(&two, 3, "robots:sol");
    assert_eq!(other.refusal_alarm(), None);
    assert_eq!(
        refuse_again(&other, 4, "robots:sol").refusal_alarm(),
        None,
        "two of the second resource, not four refusals"
    );

    let at = now() + TimeDelta::hours(3);
    let request = Uuid::from_u128(660);
    let claim = accounted_claim(402);
    for answer in [
        empty_selection(request, at),
        selection(request, claim.job, claim.step),
    ] {
        let ended = settle(&pull(&two, request, at).unwrap(), &answer);
        assert_eq!(
            refuse_again(&ended, 4, "host:w-1").refusal_alarm(),
            None,
            "{}",
            answer.json()
        );
    }
}

/// D3: the receipt that settled a pull settles it again to the same
/// journal, so a store that replays a write needs no reading of an error,
/// and a refusal read twice is counted once. Any other receipt for the
/// settled attempt, or that receipt for another attempt, is refused.
#[test]
fn replaying_the_settling_receipt_changes_nothing_and_no_other_receipt_does() {
    let request = Uuid::from_u128(430);
    let claim = accounted_claim(402);
    let claimed = selection(request, claim.job, claim.step);
    let empty = empty_selection(request, now());
    let refusal = refused(request, 431, "host:w-1", now());
    let answers = [&claimed, &empty, &refusal];
    let read = |attempt, answer: &SelectionReceipt, run: AccountedClaim| {
        let run = answer.get("claimed_step").map(|_| run);
        PullReceipt::from_native(OWNER, attempt, answer, run).unwrap()
    };
    let pending = pull(&PullJournal::new(OWNER), request, now()).unwrap();
    for settling in answers {
        let settled = settle(&pending, settling);
        let saved = serde_json::to_vec(&settled).unwrap();
        let settled: PullJournal = serde_json::from_slice(&saved).unwrap();
        assert_eq!(settled.pending_request_id(), None);
        for answer in answers {
            let replayed = settled.reconcile(OWNER, read(settled.attempt(), answer, claim));
            if answer == settling {
                assert_eq!(replayed, Ok(settled.clone()), "{}", answer.json());
            } else {
                assert_eq!(replayed, Err(Block::WrongAttempt), "{}", answer.json());
            }
        }
        let mut another = settling.value().clone();
        another["request_id"] = serde_json::json!(Uuid::from_u128(432));
        let another = SelectionReceipt::from_value(another).unwrap();
        for receipt in [
            read(settled.attempt(), &another, claim),
            read(settled.attempt() + 1, settling, claim),
            read(0, settling, claim),
        ] {
            assert_eq!(settled.reconcile(OWNER, receipt), Err(Block::WrongAttempt));
        }
        assert_eq!(
            settled.reconcile(OTHER, read(settled.attempt(), settling, claim)),
            Err(Block::WrongOwner)
        );
    }
    let settled = settle(&pending, &claimed);
    let run = AccountedClaim {
        run: Uuid::from_u128(433),
        ..claim
    };
    assert_eq!(
        settled.reconcile(OWNER, read(settled.attempt(), &claimed, run)),
        Err(Block::WrongAttempt),
        "the same request accounted to another run"
    );
}

/// A journal no pull has touched has nothing to replay.
#[test]
fn a_new_journal_settles_on_no_receipt() {
    let empty = empty_selection(Uuid::from_u128(430), now());
    for attempt in [0, 1] {
        let receipt = PullReceipt::from_native(OWNER, attempt, &empty, None).unwrap();
        assert_eq!(
            PullJournal::new(OWNER).reconcile(OWNER, receipt),
            Err(Block::WrongAttempt)
        );
    }
}

/// D2c: the hold says which request has no answer and how long it has had
/// none. The age is read, never acted on: a year of it frees nothing.
#[test]
fn an_unread_pull_names_its_request_and_its_age_and_no_age_ends_it() {
    let request = Uuid::from_u128(440);
    let pending = pull(&PullJournal::new(OWNER), request, now()).unwrap();
    let saved = serde_json::to_vec(&pending).unwrap();
    let restored: PullJournal = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored.reserved_at(), Some(now()));
    for age in [
        TimeDelta::zero(),
        TimeDelta::minutes(20),
        TimeDelta::days(365),
    ] {
        assert_eq!(
            pull(&restored, Uuid::from_u128(441), now() + age),
            Err(Block::Plan(Hold::PriorPullUnread {
                request_id: request,
                age
            }))
        );
        assert!(restored.is_pending());
    }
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
        Err(Block::Plan(Hold::PriorPullUnread {
            request_id: request,
            age: TimeDelta::zero(),
        }))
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
    assert_eq!(
        restored.reconcile(OTHER, receipt.clone()),
        Err(Block::WrongOwner)
    );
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
    assert_eq!(settled.reserved_at(), None);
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
    let nil = br#"{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":{"NativePending":{"request_id":"00000000-0000-0000-0000-000000000000","reserved_at":"2023-11-14T22:13:20Z"}},"refusals":null}"#;
    assert!(serde_json::from_slice::<PullJournal>(nil).is_err());
    let named = br#"{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":{"NativePending":{"request_id":"00000000-0000-0000-0000-0000000000c9","reserved_at":"2023-11-14T22:13:20Z"}},"refusals":null}"#;
    let loaded: PullJournal = serde_json::from_slice(named).unwrap();
    assert_eq!(loaded.pending_request_id(), Some(Uuid::from_u128(201)));
    assert_eq!(serde_json::to_vec(&loaded).unwrap(), named);
}

/// D4 of design cccd9440: no store ever held a pull that names no
/// request, so one is not a record this journal reads. Nor is a pull that
/// does not say when it was reserved, whose age nobody could then read.
#[test]
fn a_pending_pull_that_names_no_request_or_no_time_does_not_load() {
    for state in [
        r#""Pending""#,
        r#"{"NativePending":{"request_id":"00000000-0000-0000-0000-0000000000c9"}}"#,
    ] {
        let wire = format!(
            r#"{{"account":"fixture-a","agent":"fixture-agent-a","pool":"fixture-pool-a","attempt":1,"state":{state},"refusals":null}}"#
        );
        assert!(
            serde_json::from_str::<PullJournal>(&wire).is_err(),
            "{wire}"
        );
    }
}

#[test]
fn shared_reservation_consumes_the_last_feed_slot_for_both_pools() {
    let feed = feed();
    let first_pool = pool(OWNER);
    let second_pool = pool(OTHER);
    let first = PullJournal::new(OWNER)
        .reserve_for_request(OWNER, observe(&first_pool, &feed), Uuid::from_u128(900))
        .unwrap();
    let second = PullJournal::new(OTHER);
    let observed = observe(&second_pool, &feed);
    assert_eq!(first.attempt(), 1);
    assert_eq!(
        second.reserve_for_request(
            OTHER,
            Admission {
                uncounted_reservations: Some(1),
                ..observed
            },
            Uuid::from_u128(900)
        ),
        Err(Block::Plan(Hold::FeedFull))
    );
    assert_eq!(
        second.reserve_for_request(
            OTHER,
            Admission {
                uncounted_reservations: None,
                ..observed
            },
            Uuid::from_u128(900)
        ),
        Err(Block::Plan(Hold::FeedUnread))
    );
    assert!(
        second
            .reserve_for_request(OTHER, observed, Uuid::from_u128(900))
            .is_ok()
    );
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
        settled.reserve_for_request(OWNER, observed, Uuid::from_u128(900)),
        Err(Block::Plan(Hold::Empty { check_at })),
        "no resend before the station's check_at"
    );
    assert!(
        settled
            .reserve_for_request(
                OWNER,
                Admission {
                    now: check_at,
                    ..observed
                },
                Uuid::from_u128(900)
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
        settled.reserve_for_request(OWNER, observed, Uuid::from_u128(900)),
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
fn each_attempt_still_needs_the_assigned_pool_and_fresh_available_capacity() {
    let feed = feed();
    let mut own_pool = pool(OWNER);
    own_pool.occupied = 2;
    let journal = PullJournal::new(OWNER);
    let observed = observe(&own_pool, &feed);
    assert_eq!(
        journal.reserve_for_request(OTHER, observed, Uuid::from_u128(900)),
        Err(Block::WrongOwner)
    );
    assert_eq!(
        journal.reserve_for_request(OWNER, observed, Uuid::from_u128(900)),
        Err(Block::Plan(Hold::AccountFull))
    );
    assert_eq!(
        journal.reserve_for_request(
            OWNER,
            Admission {
                pool: None,
                ..observed
            },
            Uuid::from_u128(900)
        ),
        Err(Block::Plan(Hold::AccountUnread))
    );

    own_pool.occupied = 0;
    let until = now() - TimeDelta::seconds(1);
    own_pool.availability = Availability::Resting { until };
    assert_eq!(
        journal.reserve_for_request(OWNER, observe(&own_pool, &feed), Uuid::from_u128(900)),
        Err(Block::Plan(Hold::AccountResting { until }))
    );
}
