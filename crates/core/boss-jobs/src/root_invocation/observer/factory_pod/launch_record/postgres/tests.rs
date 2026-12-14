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
