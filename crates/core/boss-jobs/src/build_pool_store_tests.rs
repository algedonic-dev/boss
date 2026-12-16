//! [`FileJournalStore`] over a real directory, two pools on one record.

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::*;
use crate::build_pool_plan::Pool;
use crate::build_pool_supervisor::Admission;
use crate::role_standby::Availability;
use crate::station_feed::FeedReading;

const INSTANCE: &str = "http://jobs.example.invalid";
const A: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-a@example.invalid",
    agent: "fixture-agent-a",
    pool: "fixture-pool-a",
};
const B: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-b@example.invalid",
    agent: "fixture-agent-b",
    pool: "fixture-pool-b",
};

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

fn started() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    FileJournalStore::create(dir.path(), INSTANCE).unwrap();
    dir
}

fn door(dir: &tempfile::TempDir, owner: PoolIdentity<'_>) -> FileJournalStore {
    FileJournalStore::new(dir.path(), INSTANCE, owner)
}

/// `owner`'s journal with one pull reserved under `request`.
fn reserved(owner: PoolIdentity<'_>, request: u128) -> PullJournal {
    let feed = FeedReading {
        limit: 6,
        count: Some(0),
        room: Some(6),
        may_start: Some(true),
        fed_by: vec!["build".into()],
        runs: Some(vec![]),
        depth: Some(0),
        depth_read: "fixture".into(),
        owed_repairs: Some(vec![]),
        trains_and_main: Some(0),
        urgent_pass: None,
        unread: vec![],
        read_at: now(),
    };
    let pool = Pool {
        owner,
        capacity: 1,
        occupied: 0,
        availability: Availability::Available,
    };
    let admission = Admission {
        max_workers: 1,
        pool: Some(&pool),
        feed: Some(&feed),
        uncounted_reservations: Some(0),
        now: now() + TimeDelta::seconds(1),
    };
    PullJournal::new(owner)
        .reserve_for_request(owner, admission, Uuid::from_u128(request))
        .unwrap()
}

#[test]
fn a_reservation_outlives_the_process_that_committed_it() {
    let dir = started();
    let mut store = door(&dir, A);
    assert_eq!(store.load(), Ok(None));
    let next = reserved(A, 1);
    assert_eq!(store.compare_and_set(None, &next), Ok(true));

    let mut restarted = door(&dir, A);
    assert_eq!(restarted.load(), Ok(Some(next.clone())));
    assert_eq!(restarted.uncounted_reservations(), Some(1));
    // The other pool holds no journal, and counts this one's pull: they
    // share the feed.
    let mut other = door(&dir, B);
    assert_eq!(other.load(), Ok(None));
    assert_eq!(other.uncounted_reservations(), Some(1));
}

/// The feed's last place: both pools read no reservation, and whichever
/// commits second decided on a record that has moved.
#[test]
fn a_reservation_by_either_pool_since_the_load_refuses_the_other() {
    let dir = started();
    let (mut a, mut b) = (door(&dir, A), door(&dir, B));
    a.load().unwrap();
    b.load().unwrap();
    assert_eq!(b.uncounted_reservations(), Some(0));
    assert_eq!(a.compare_and_set(None, &reserved(A, 1)), Ok(true));
    assert_eq!(b.compare_and_set(None, &reserved(B, 2)), Ok(false));

    assert_eq!(b.load(), Ok(None), "the refused write left nothing");
    assert_eq!(b.uncounted_reservations(), Some(1));
    assert_eq!(b.compare_and_set(None, &reserved(B, 2)), Ok(true));
    assert_eq!(a.load(), Ok(Some(reserved(A, 1))), "and moved nothing else");
    assert_eq!(a.uncounted_reservations(), Some(2));
}

#[test]
fn a_write_takes_only_on_the_journal_it_expected_and_a_load_of_its_own() {
    let dir = started();
    let mut store = door(&dir, A);
    let (first, second) = (reserved(A, 1), reserved(A, 2));
    assert_eq!(store.uncounted_reservations(), None, "nothing is loaded");
    assert!(store.compare_and_set(None, &first).is_err());

    store.load().unwrap();
    assert_eq!(store.compare_and_set(Some(&second), &first), Ok(false));
    store.load().unwrap();
    assert_eq!(store.compare_and_set(None, &first), Ok(true));
    assert_eq!(store.uncounted_reservations(), None, "the write spent it");
    assert!(store.compare_and_set(Some(&first), &second).is_err());
    store.load().unwrap();
    assert_eq!(store.compare_and_set(None, &second), Ok(false));
    store.load().unwrap();
    assert_eq!(store.compare_and_set(Some(&first), &second), Ok(true));
    assert_eq!(store.load(), Ok(Some(second)));
}

/// None of these says "no journal", which would let a pull be reserved
/// over one outstanding.
#[test]
fn a_record_that_is_absent_unreadable_or_anothers_is_an_error() {
    let never = tempfile::tempdir().unwrap();
    assert!(door(&never, A).load().is_err(), "never started");
    assert_eq!(
        std::fs::read_dir(never.path()).unwrap().count(),
        0,
        "and a load starts none"
    );

    let dir = started();
    let mut other = FileJournalStore::new(dir.path(), "http://other.example.invalid", A);
    assert!(other.load().unwrap_err().0.contains("not http://other"));

    let record = dir.path().join(RECORD);
    let whole = std::fs::read_to_string(&record).unwrap();
    for bad in ["", "null", "{\"journals\":[]}", &whole[..whole.len() - 1]] {
        std::fs::write(&record, bad).unwrap();
        let mut store = door(&dir, A);
        assert!(store.load().is_err(), "{bad:?}");
        assert_eq!(store.uncounted_reservations(), None, "{bad:?}");
    }
    std::fs::remove_file(&record).unwrap();
    assert!(door(&dir, A).load().is_err(), "lost");
}

#[test]
fn a_started_record_is_never_started_again() {
    let dir = started();
    let mut store = door(&dir, A);
    store.load().unwrap();
    store.compare_and_set(None, &reserved(A, 1)).unwrap();
    assert!(FileJournalStore::create(dir.path(), INSTANCE).is_err());
    assert_eq!(store.load(), Ok(Some(reserved(A, 1))));
}

/// A row given another account, agent or pool: its old journal may still
/// hold a pull, and only that journal's whole owner may say otherwise.
#[test]
fn a_journal_sharing_part_of_an_identity_is_never_read_as_absent() {
    let dir = started();
    let mut store = door(&dir, A);
    store.load().unwrap();
    assert!(store.compare_and_set(None, &reserved(B, 1)).is_err());
    store.load().unwrap();
    store.compare_and_set(None, &reserved(A, 1)).unwrap();
    for moved in [
        PoolIdentity { pool: B.pool, ..A },
        PoolIdentity {
            agent: B.agent,
            ..A
        },
        PoolIdentity {
            account: B.account,
            ..A
        },
        PoolIdentity { pool: A.pool, ..B },
        PoolIdentity {
            agent: A.agent,
            ..B
        },
        PoolIdentity {
            account: A.account,
            ..B
        },
    ] {
        let error = door(&dir, moved).load().unwrap_err();
        assert!(error.0.contains("cannot take over"), "{moved:?}: {error:?}");
    }
}

#[test]
fn a_held_lock_refuses_a_read_and_a_write_and_changes_nothing() {
    let dir = started();
    let mut store = door(&dir, A);
    store.load().unwrap();
    let held = Lock::take(dir.path(), false).unwrap();
    assert!(store.compare_and_set(None, &reserved(A, 1)).is_err());
    assert!(store.load().is_err());
    drop(held);
    assert_eq!(store.load(), Ok(None));
}

/// A write that cannot be finished leaves the record as it was.
#[test]
fn a_write_that_fails_before_it_replaces_the_record_leaves_it() {
    let dir = started();
    let mut store = door(&dir, A);
    store.load().unwrap();
    std::fs::create_dir(dir.path().join(NEXT)).unwrap();
    assert!(store.compare_and_set(None, &reserved(A, 1)).is_err());
    assert_eq!(store.load(), Ok(None));
}
