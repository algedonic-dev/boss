use boss_jobs::build_pool_plan::{Decision, Hold, Pool, PoolIdentity, PreviousPull, decide};
use boss_jobs::role_standby::Availability;
use boss_jobs::station_feed::{FeedReading, FeedRun, OwedRepair};
use chrono::{DateTime, TimeDelta, Utc};

const OWNER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-account-a",
    agent: "fixture-agent-a",
    pool: "fixture-pool-a",
};
const OTHER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-account-b",
    agent: "fixture-agent-b",
    pool: "fixture-pool-b",
};

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

fn observed(occupied: usize, capacity: usize, availability: Availability) -> Pool<'static> {
    Pool {
        owner: OWNER,
        occupied,
        capacity,
        availability,
    }
}

fn feed(count: usize, limit: i32) -> FeedReading {
    FeedReading {
        limit,
        count: Some(count),
        room: Some((limit as usize).saturating_sub(count)),
        may_start: Some(count < limit as usize),
        fed_by: vec!["build".into()],
        runs: Some(vec![]),
        depth: Some(count),
        depth_read: "fixture".into(),
        owed_repairs: Some(vec![]),
        trains_and_main: Some(0),
        urgent_pass: None,
        unread: vec![],
        read_at: now(),
    }
}

#[test]
fn frees_a_slot_on_the_first_reconciled_observation() {
    let open = feed(4, 6);
    let full = observed(2, 4, Availability::Available);
    let freed = observed(1, 4, Availability::Available);
    assert_eq!(
        decide(
            OWNER,
            2,
            Some(&full),
            Some(&open),
            PreviousPull::Reconciled,
            now()
        ),
        Decision::Hold(Hold::AccountFull)
    );
    assert_eq!(
        decide(
            OWNER,
            2,
            Some(&freed),
            Some(&open),
            PreviousPull::Reconciled,
            now()
        ),
        Decision::PullOne
    );
    let one_slot_pool = observed(1, 1, Availability::Available);
    assert_eq!(
        decide(
            OWNER,
            2,
            Some(&one_slot_pool),
            Some(&open),
            PreviousPull::Reconciled,
            now()
        ),
        Decision::Hold(Hold::AccountFull)
    );
}

#[test]
fn ownership_and_availability_must_be_observed_for_the_same_account() {
    let open = feed(4, 6);
    let available = observed(0, 2, Availability::Available);
    assert_eq!(
        decide(OWNER, 2, None, Some(&open), PreviousPull::Reconciled, now()),
        Decision::Hold(Hold::AccountUnread)
    );
    for owner in [
        PoolIdentity {
            account: OTHER.account,
            ..OWNER
        },
        PoolIdentity {
            agent: OTHER.agent,
            ..OWNER
        },
        PoolIdentity {
            pool: OTHER.pool,
            ..OWNER
        },
    ] {
        assert_eq!(
            decide(
                owner,
                2,
                Some(&available),
                Some(&open),
                PreviousPull::Reconciled,
                now()
            ),
            Decision::Hold(Hold::WrongAccount)
        );
    }
    let until = now() + TimeDelta::minutes(5);
    let resting = observed(0, 2, Availability::Resting { until });
    for instant in [now(), until, until + TimeDelta::seconds(1)] {
        assert_eq!(
            decide(
                OWNER,
                2,
                Some(&resting),
                Some(&open),
                PreviousPull::Reconciled,
                instant
            ),
            Decision::Hold(Hold::AccountResting { until })
        );
    }
    assert_eq!(
        decide(
            OWNER,
            2,
            Some(&observed(0, 2, Availability::Off)),
            Some(&open),
            PreviousPull::Reconciled,
            now(),
        ),
        Decision::Hold(Hold::AccountOff)
    );
    assert_eq!(
        decide(
            OWNER,
            2,
            Some(&available),
            Some(&open),
            PreviousPull::Reconciled,
            until
        ),
        Decision::PullOne
    );
}

#[test]
fn back_pressure_uses_the_served_limit_and_fails_closed_on_unread() {
    let pool = observed(0, 2, Availability::Available);
    for view in [feed(6, 6), feed(7, 6), feed(2, 2)] {
        assert_eq!(
            decide(
                OWNER,
                2,
                Some(&pool),
                Some(&view),
                PreviousPull::Reconciled,
                now()
            ),
            Decision::Hold(Hold::FeedFull)
        );
    }
    let mut missing = feed(0, 6);
    missing.unread.push("build read unavailable".into());
    let mut wrong_source = feed(0, 6);
    wrong_source.fed_by = vec!["review".into()];
    let mut inconsistent = feed(6, 6);
    inconsistent.may_start = Some(true);
    for view in [
        None,
        Some(&missing),
        Some(&wrong_source),
        Some(&inconsistent),
    ] {
        assert_eq!(
            decide(OWNER, 2, Some(&pool), view, PreviousPull::Reconciled, now()),
            Decision::Hold(Hold::FeedUnread)
        );
    }
}

#[test]
fn inconsistent_feed_components_cannot_admit_a_pull() {
    let pool = observed(0, 2, Availability::Available);
    let run = FeedRun {
        run: uuid::Uuid::from_u128(1).to_string(),
        station: "build".into(),
    };
    let valid = FeedReading {
        runs: Some(vec![run.clone()]),
        depth: Some(3),
        ..feed(4, 6)
    };
    let decide_for = |view: &FeedReading| {
        decide(
            OWNER,
            2,
            Some(&pool),
            Some(view),
            PreviousPull::Reconciled,
            now(),
        )
    };
    assert_eq!(decide_for(&valid), Decision::PullOne);
    // A car owed a repair is named, never counted (6e5570d0, David's
    // decision_20261207T1805Z): one run and three at the gates are the
    // four the count says, whatever cars are owed a repair, and a payload
    // that names none (a server older than f70c4726) counts the same.
    let owed = OwedRepair {
        car: uuid::Uuid::from_u128(2).to_string(),
        item: None,
        branch: None,
    };
    let with_owed = FeedReading {
        owed_repairs: Some(vec![owed.clone()]),
        ..valid.clone()
    };
    assert_eq!(decide_for(&with_owed), Decision::PullOne);
    let naming_none = FeedReading {
        owed_repairs: None,
        ..valid.clone()
    };
    assert_eq!(decide_for(&naming_none), Decision::PullOne);
    // Trains and main are named beside the count, never in it (David on
    // design dbe69786, 2026-12-08; 6e5570d0): a reading that names two
    // counts the same four, and one from an older server naming none too.
    for trains_and_main in [Some(2), None] {
        let beside = FeedReading {
            trains_and_main,
            ..valid.clone()
        };
        assert_eq!(decide_for(&beside), Decision::PullOne);
    }
    for view in [
        // The parts say three while the count says four: an owed car
        // read as a part of the count is a payload this reader refuses.
        FeedReading {
            depth: Some(2),
            owed_repairs: Some(vec![owed]),
            ..valid.clone()
        },
        FeedReading {
            runs: None,
            ..valid.clone()
        },
        FeedReading {
            depth: None,
            ..valid.clone()
        },
        FeedReading {
            depth: Some(5),
            ..valid.clone()
        },
        FeedReading {
            room: Some(3),
            ..valid.clone()
        },
        FeedReading {
            runs: Some(vec![run.clone(), run.clone()]),
            depth: Some(2),
            ..valid.clone()
        },
        FeedReading {
            runs: Some(vec![FeedRun {
                station: "unrelated".into(),
                ..run.clone()
            }]),
            ..valid.clone()
        },
        FeedReading {
            runs: Some(vec![FeedRun {
                run: String::new(),
                ..run
            }]),
            ..valid.clone()
        },
    ] {
        assert_eq!(decide_for(&view), Decision::Hold(Hold::FeedUnread));
    }
}

#[test]
fn served_feed_wire_shape_accepts_added_fields_and_holds_missing_components() {
    // The station-load gates row, with fixture run IDs, as served at
    // 05:00 UTC on 2026-12-04. Accept an additive field from a newer reader.
    let mut wire = serde_json::json!({
        "limit": 6,
        "count": 4,
        "room": 2,
        "may_start": true,
        "fed_by": ["build"],
        "runs": [
            {"run": uuid::Uuid::from_u128(1), "station": "build"},
            {"run": uuid::Uuid::from_u128(2), "station": "build"},
            {"run": uuid::Uuid::from_u128(3), "station": "build"}
        ],
        "depth": 1,
        "depth_read": "GET /api/stations/gates/queue",
        "owed_repairs": [],
        "unread": [],
        "read_at": now(),
        "future_reader_field": "ignored"
    });
    let pool = observed(0, 2, Availability::Available);
    let decide_wire = |value| {
        let view: FeedReading = serde_json::from_value(value).unwrap();
        decide(
            OWNER,
            2,
            Some(&pool),
            Some(&view),
            PreviousPull::Reconciled,
            now(),
        )
    };
    assert_eq!(decide_wire(wire.clone()), Decision::PullOne);
    // A server older than f70c4726 serves no held cars owed a repair: its
    // count is the runs and the depth, which is the count again since
    // 6e5570d0 (owed cars named, never counted), so it reads.
    let mut older = wire.clone();
    older.as_object_mut().unwrap().remove("owed_repairs");
    assert_eq!(decide_wire(older), Decision::PullOne);
    // A server between f70c4726 and 6e5570d0 counted an owed car: its
    // count says one more than its parts, which this reader refuses.
    let mut counted_owed = wire.clone();
    counted_owed["count"] = serde_json::json!(5);
    counted_owed["room"] = serde_json::json!(1);
    counted_owed["owed_repairs"] =
        serde_json::json!([{ "car": uuid::Uuid::from_u128(9), "item": null, "branch": null }]);
    assert_eq!(decide_wire(counted_owed), Decision::Hold(Hold::FeedUnread));
    wire.as_object_mut().unwrap().remove("runs");
    assert_eq!(decide_wire(wire), Decision::Hold(Hold::FeedUnread));
}

#[test]
fn an_empty_or_refused_pull_waits_for_its_check_and_an_unread_one_holds() {
    let pool = observed(0, 2, Availability::Available);
    let open = feed(4, 6);
    let check_at = now() + TimeDelta::seconds(15);
    for (previous, hold) in [
        (PreviousPull::Empty { check_at }, Hold::Empty { check_at }),
        (
            PreviousPull::Refused { check_at },
            Hold::PriorPullRefused { check_at },
        ),
    ] {
        assert_eq!(
            decide(OWNER, 2, Some(&pool), Some(&open), previous, now()),
            Decision::Hold(hold)
        );
        assert_eq!(
            decide(OWNER, 2, Some(&pool), Some(&open), previous, check_at),
            Decision::PullOne
        );
    }
    let request_id = uuid::Uuid::from_u128(1);
    let unread = PreviousPull::Unread {
        request_id,
        reserved_at: now(),
    };
    assert_eq!(
        decide(OWNER, 2, Some(&pool), Some(&open), unread, check_at),
        Decision::Hold(Hold::PriorPullUnread {
            request_id,
            age: TimeDelta::seconds(15),
        })
    );
}
