//! Every case runs against a private TestDb, never production.

use super::*;
use crate::root_invocation::observer::factory_pod::launch::factory_pod_name;
use boss_core::job::JobId;
use boss_testing::TestDb;
use chrono::{DateTime, Utc};

fn time() -> DateTime<Utc> {
    "2026-12-13T15:00:00Z".parse().unwrap()
}

fn launcher() -> ActorId {
    launcher_of(FACTORY_LOOP_ADAPTER)
}

fn launch(invocation: u128, pod_uid: u128) -> LaunchRecord {
    let binding = RootBinding {
        actor: ActorId::RegisteredAgent("agent-fixture".into()),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(invocation),
        adapter: FACTORY_LOOP_ADAPTER.into(),
    };
    LaunchRecord {
        launcher: launcher(),
        pod_name: factory_pod_name(&binding),
        binding,
        pod_uid: Uuid::from_u128(pod_uid),
    }
}

fn stamp_by(by: ActorId) -> EventStamp {
    EventStamp::new("jobs", by).with_timestamp(time())
}

fn stamp() -> EventStamp {
    stamp_by(launcher())
}

/// (rows, facts) as PostgreSQL holds them, read independently of anything
/// the store returned.
async fn counts(db: &TestDb) -> (i64, i64) {
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM root_factory_pod_launches")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let facts: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(LAUNCH_RECORDED_KIND)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    (rows, facts)
}

#[tokio::test]
async fn a_launch_is_recorded_with_one_fact_and_read_back_whole() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    let record = launch(20, 30);
    assert_eq!(store.record(&record, &stamp()).await, Ok(LaunchFiling::New));
    assert_eq!(counts(&db).await, (1, 1));
    assert_eq!(
        store.launch(record.binding.invocation).await,
        Ok(Some(record.clone()))
    );
    // The fact carries the whole record under the derived id, at the
    // stamp's time.
    let (at, payload): (DateTime<Utc>, serde_json::Value) =
        sqlx::query_as("SELECT timestamp, payload FROM event_outbox WHERE event_id = $1")
            .bind(fact_id(record.binding.invocation))
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(at, time());
    assert_eq!(payload["launch"], serde_json::to_value(&record).unwrap());
    let recorded_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT recorded_at FROM root_factory_pod_launches")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(recorded_at, time());
}

#[tokio::test]
async fn an_unrecorded_invocation_reads_as_none() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    store.record(&launch(20, 30), &stamp()).await.unwrap();
    assert_eq!(store.launch(Uuid::from_u128(21)).await, Ok(None));
}

#[tokio::test]
async fn the_same_launch_filed_again_writes_nothing_more() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    let record = launch(20, 30);
    store.record(&record, &stamp()).await.unwrap();
    assert_eq!(
        store.record(&record, &stamp()).await,
        Ok(LaunchFiling::AlreadyRecorded)
    );
    assert_eq!(counts(&db).await, (1, 1));
}

#[tokio::test]
async fn a_second_launch_for_one_invocation_is_refused_and_the_first_stands() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    let first = launch(20, 30);
    store.record(&first, &stamp()).await.unwrap();
    assert_eq!(
        store.record(&launch(20, 31), &stamp()).await,
        Err(LaunchRefusal::Conflicts)
    );
    assert_eq!(counts(&db).await, (1, 1));
    assert_eq!(
        store.launch(first.binding.invocation).await,
        Ok(Some(first))
    );
}

#[tokio::test]
async fn a_pod_kept_for_one_invocation_is_never_another_seat() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    store.record(&launch(20, 30), &stamp()).await.unwrap();
    assert_eq!(
        store.record(&launch(21, 30), &stamp()).await,
        Err(LaunchRefusal::Conflicts)
    );
    assert_eq!(counts(&db).await, (1, 1));
    assert_eq!(store.launch(Uuid::from_u128(21)).await, Ok(None));
}

#[tokio::test]
async fn a_launch_filed_by_the_seat_it_describes_writes_nothing() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    let record = launch(20, 30);
    for by in [
        record.binding.actor.clone(),
        crate::observer_credential::actor_of(FACTORY_LOOP_ADAPTER),
    ] {
        assert_eq!(
            store.record(&record, &stamp_by(by)).await,
            Err(LaunchRefusal::NotTheLauncher)
        );
    }
    assert_eq!(counts(&db).await, (0, 0));
}

#[tokio::test]
async fn racing_launches_of_one_invocation_record_exactly_one() {
    let db = TestDb::new().await;
    for round in 0..5u128 {
        let invocation = 100 + round;
        let a = PgLaunchRecords::new(db.pool.clone());
        let b = PgLaunchRecords::new(db.pool.clone());
        let (first, second) = (
            launch(invocation, 1000 + round),
            launch(invocation, 2000 + round),
        );
        let stamp = stamp();
        let (ra, rb) = tokio::join!(a.record(&first, &stamp), b.record(&second, &stamp));
        let mut outcomes = [ra, rb];
        outcomes.sort_by_key(|r| r.is_err());
        assert_eq!(
            outcomes,
            [Ok(LaunchFiling::New), Err(LaunchRefusal::Conflicts)],
            "round {round}"
        );
    }
    assert_eq!(counts(&db).await, (5, 5));
}

/// A row the store would never write, put there directly to show the
/// schema refuses it even past the store.
#[cfg(test)]
async fn insert_raw(db: &TestDb, record: &LaunchRecord) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO root_factory_pod_launches (invocation, pod_uid, launcher, record) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(record.binding.invocation)
    .bind(record.pod_uid)
    .bind(record.launcher.to_string())
    .bind(Json(record))
    .execute(&db.pool)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn the_schema_refuses_a_row_that_disagrees_with_its_record() {
    let db = TestDb::new().await;
    let mut renamed = launch(20, 30);
    renamed.pod_name = "factory-seat-another".into();
    assert!(insert_raw(&db, &renamed).await.is_err());
    // Control: the same direct write of a true record is accepted.
    assert!(insert_raw(&db, &launch(20, 30)).await.is_ok());
    // A second row for the pod, under another invocation, is refused.
    assert!(insert_raw(&db, &launch(21, 30)).await.is_err());
}

/// Only a table that lost its own keys can hold a third row for one filing.
/// That is stored state, and a launcher told the store is down would file
/// over it for ever (review c5b3b0b2 F2).
#[tokio::test]
async fn more_rows_than_the_keys_allow_are_not_answered_as_an_outage() {
    let db = TestDb::new().await;
    let store = PgLaunchRecords::new(db.pool.clone());
    insert_raw(&db, &launch(20, 31)).await.unwrap();
    insert_raw(&db, &launch(21, 30)).await.unwrap();
    // Control: the two rows the keys do allow are read and judged.
    assert_eq!(
        store.record(&launch(20, 30), &stamp()).await,
        Err(LaunchRefusal::Conflicts)
    );
    sqlx::query(
        "ALTER TABLE root_factory_pod_launches DROP CONSTRAINT root_factory_pod_launches_pkey",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    insert_raw(&db, &launch(20, 32)).await.unwrap();
    assert_eq!(
        store.record(&launch(20, 30), &stamp()).await,
        Err(LaunchRefusal::Malformed)
    );
    assert_eq!(counts(&db).await, (3, 0));
}

// UNFINISHED LAUNCHES (design 3c174524 D1). Attestations and owners are
// written as their stores serialize them; what those stores admit is tested
// beside them.

use crate::root_invocation::observer::Attestation;
use crate::root_invocation::{
    Lifecycle, LifecycleObservation, ObservationWindow, OwnershipChange, OwnershipRequest,
    OwnershipState,
};
use chrono::Duration;

/// Recorded `seconds` after [`time`], by the store.
async fn recorded_at(db: &TestDb, record: &LaunchRecord, seconds: i64) {
    let stamp = stamp().with_timestamp(time() + Duration::seconds(seconds));
    assert_eq!(
        PgLaunchRecords::new(db.pool.clone())
            .record(record, &stamp)
            .await,
        Ok(LaunchFiling::New)
    );
}

fn observed(binding: &RootBinding, state: Lifecycle) -> LifecycleObservation {
    LifecycleObservation {
        binding: binding.clone(),
        state,
        observed_at: time(),
        evidence: Uuid::new_v4(),
    }
}

#[cfg(test)]
async fn attested(db: &TestDb, binding: &RootBinding, pod: Uuid, state: Lifecycle) {
    let observation = observed(binding, state);
    let evidence = observation.evidence;
    let attestation = Attestation {
        observer: crate::observer_credential::actor_of(&binding.adapter),
        harness_incarnation: pod,
        observation,
    };
    sqlx::query(
        "INSERT INTO root_lifecycle_attestation_pins \
         (actor, work_session, invocation, adapter, harness_incarnation) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(binding.actor.to_string())
    .bind(binding.work_session.inner().as_uuid())
    .bind(binding.invocation)
    .bind(&binding.adapter)
    .bind(pod)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO root_lifecycle_attestations \
         (actor, work_session, invocation, adapter, harness_incarnation, evidence, attestation) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(binding.actor.to_string())
    .bind(binding.work_session.inner().as_uuid())
    .bind(binding.invocation)
    .bind(&binding.adapter)
    .bind(pod)
    .bind(evidence)
    .bind(Json(attestation))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// `actor` owns through `record`'s invocation, or has been released from it.
#[cfg(test)]
async fn owning(db: &TestDb, actor: &str, record: &LaunchRecord, state: Lifecycle) {
    let mut binding = record.binding.clone();
    binding.actor = ActorId::RegisteredAgent(actor.into());
    let held = OwnershipState {
        generation: 1,
        latest: OwnershipChange {
            request: OwnershipRequest {
                id: Uuid::new_v4(),
                expected_generation: 0,
                binding: binding.clone(),
                renew_before: time() + Duration::seconds(60),
            },
            observation: observed(&binding, state),
            recorded_at: time(),
            window: ObservationWindow {
                max_age_seconds: 30,
                max_lease_seconds: 60,
            },
        },
    };
    sqlx::query(
        "INSERT INTO root_invocation_ownership (actor, state) VALUES ($1, $2) \
         ON CONFLICT (actor) DO UPDATE SET state = EXCLUDED.state",
    )
    .bind(actor)
    .bind(Json(held))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// A record put there past the store.
#[cfg(test)]
async fn insert_at(db: &TestDb, row: Value, at: DateTime<Utc>) {
    sqlx::query(
        "INSERT INTO root_factory_pod_launches \
         (invocation, pod_uid, launcher, record, recorded_at) \
         SELECT ($1 #>> '{binding,invocation}')::uuid, ($1 ->> 'pod_uid')::uuid, \
                $1 ->> 'launcher', $1, $2",
    )
    .bind(row)
    .bind(at)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn unfinished(db: &TestDb) -> Vec<u128> {
    match PgLaunchRecords::new(db.pool.clone())
        .unfinished(FACTORY_LOOP_ADAPTER, None)
        .await
    {
        Ok(UnfinishedLaunches::Listed {
            invocations,
            cut: false,
        }) => invocations.iter().map(Uuid::as_u128).collect(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_launch_is_unfinished_until_its_stop_is_kept_and_its_owner_released() {
    let db = TestDb::new().await;
    assert_eq!(unfinished(&db).await, Vec::<u128>::new());
    // Recorded out of order and listed oldest first. Nothing was ever filed
    // about 20, as when its pod was never created; 21 runs; 22 stopped.
    for (invocation, seconds) in [(22, 2), (20, 0), (21, 1)] {
        recorded_at(&db, &launch(invocation, invocation + 10), seconds).await;
    }
    let (ran, stopped) = (launch(21, 31), launch(22, 32));
    attested(&db, &ran.binding, ran.pod_uid, Lifecycle::Running).await;
    attested(&db, &stopped.binding, stopped.pod_uid, Lifecycle::Stopped).await;
    assert_eq!(unfinished(&db).await, [20, 21]);

    // An owner through the stopped one needs a fresh stop for its release,
    // so it is watched until that release is recorded.
    owning(&db, "agent-fixture", &stopped, Lifecycle::Running).await;
    assert_eq!(unfinished(&db).await, [20, 21, 22]);
    owning(&db, "agent-fixture", &stopped, Lifecycle::Stopped).await;
    assert_eq!(unfinished(&db).await, [20, 21]);
    // A release alone is no kept stop: 21 is still to be seen stopping. One
    // listed for both reasons is listed once.
    owning(&db, "agent-other", &ran, Lifecycle::Stopped).await;
    assert_eq!(unfinished(&db).await, [20, 21]);
    owning(&db, "agent-other", &ran, Lifecycle::Running).await;
    assert_eq!(unfinished(&db).await, [20, 21]);
}

/// A stop kept for another pod, or for another binding of the invocation,
/// is not this launch's.
#[tokio::test]
async fn another_pods_or_another_bindings_stop_finishes_no_launch() {
    let db = TestDb::new().await;
    let (pod, session) = (launch(20, 30), launch(21, 31));
    recorded_at(&db, &pod, 0).await;
    recorded_at(&db, &session, 1).await;
    attested(&db, &pod.binding, Uuid::from_u128(99), Lifecycle::Stopped).await;
    let mut other = session.binding.clone();
    other.work_session = JobId::from_uuid(Uuid::from_u128(11));
    attested(&db, &other, session.pod_uid, Lifecycle::Stopped).await;
    assert_eq!(unfinished(&db).await, [20, 21]);
}

/// A record that is no launch, and one whose binding holds no uuid where one
/// belongs, as no launcher could file them.
#[tokio::test]
async fn a_malformed_record_is_listed_and_hides_no_other() {
    let db = TestDb::new().await;
    for (invocation, key, value) in [
        (20, "extra", serde_json::json!(1)),
        (21, "work_session", serde_json::json!("no uuid")),
    ] {
        let mut row = serde_json::to_value(launch(invocation, invocation + 10)).unwrap();
        row["binding"][key] = value;
        insert_at(&db, row, time() + Duration::seconds(invocation as i64)).await;
    }
    recorded_at(&db, &launch(22, 32), 60).await;
    assert_eq!(unfinished(&db).await, [20, 21, 22]);
}

/// Two pages and a half, none of it ever to finish, many recorded in one
/// instant. Every launch is met once, in order.
#[tokio::test]
async fn a_cut_list_goes_on_past_launches_that_never_finish() {
    let db = TestDb::new().await;
    let all = MOST_UNFINISHED_LISTED as u128 * 5 / 2;
    for n in 0..all {
        let row = serde_json::to_value(launch(1_000 + n, 5_000 + n)).unwrap();
        insert_at(&db, row, time() + Duration::seconds(n as i64 / 40)).await;
    }
    let store = PgLaunchRecords::new(db.pool.clone());
    let (mut met, mut after, mut sizes) = (Vec::new(), None, Vec::new());
    for _ in 0..5 {
        let page = store.unfinished(FACTORY_LOOP_ADAPTER, after).await;
        let Ok(UnfinishedLaunches::Listed { invocations, cut }) = page else {
            panic!("{page:?}")
        };
        sizes.push((invocations.len(), cut));
        after = invocations.last().copied();
        met.extend(invocations.iter().map(Uuid::as_u128));
        if !cut {
            break;
        }
    }
    let page = MOST_UNFINISHED_LISTED;
    assert_eq!(sizes, [(page, true), (page, true), (page / 2, false)]);
    assert_eq!(met, (1_000..1_000 + all).collect::<Vec<_>>());

    // Exactly a page left is whole, and after the last there is nothing. The
    // last has finished by then, and is still a place to go on from.
    let last = launch(1_000 + all - 1, 5_000 + all - 1);
    attested(&db, &last.binding, last.pod_uid, Lifecycle::Stopped).await;
    for (after, left) in [(all - 2 - page as u128, page), (all - 1, 0)] {
        let after = Some(Uuid::from_u128(1_000 + after));
        match store.unfinished(FACTORY_LOOP_ADAPTER, after).await {
            Ok(UnfinishedLaunches::Listed { invocations, cut }) => {
                assert_eq!((invocations.len(), cut), (left, false));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// No record of another adapter can be filed today (`judge_launch`), so one
/// is put there past the store.
#[tokio::test]
async fn another_adapters_launch_is_neither_listed_nor_a_place_to_go_on_from() {
    let db = TestDb::new().await;
    recorded_at(&db, &launch(20, 30), 0).await;
    let mut other = serde_json::to_value(launch(21, 31)).unwrap();
    other["binding"]["adapter"] = serde_json::json!("app-conversation");
    insert_at(&db, other, time()).await;
    owning(&db, "agent-other", &launch(21, 31), Lifecycle::Running).await;
    assert_eq!(unfinished(&db).await, [20]);
    let store = PgLaunchRecords::new(db.pool.clone());
    assert_eq!(
        store.unfinished("app-conversation", None).await,
        Ok(UnfinishedLaunches::Listed {
            invocations: vec![Uuid::from_u128(21)],
            cut: false
        })
    );
    for after in [21, 404] {
        assert_eq!(
            store
                .unfinished(FACTORY_LOOP_ADAPTER, Some(Uuid::from_u128(after)))
                .await,
            Ok(UnfinishedLaunches::NoSuchLaunch)
        );
    }
    db.pool.close().await;
    for after in [None, Some(Uuid::from_u128(20))] {
        assert_eq!(
            store.unfinished(FACTORY_LOOP_ADAPTER, after).await,
            Err(LaunchRefusal::Unavailable)
        );
    }
}
