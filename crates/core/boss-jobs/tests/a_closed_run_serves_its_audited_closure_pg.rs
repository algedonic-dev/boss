//! `GET /api/agent-runs/{id}/closure`: when a run entered the closed
//! interval it is in now, as the audit log recorded it (backlog 76754cd7,
//! design c70e1f02 Q1, David 2026-12-14).
//!
//! The receipt roll-up judged a run's seven days from
//! `metadata.closed_at`, which any writer of the run can set before the
//! close and which the close then keeps. So every case here goes through
//! the router against the real Postgres adapter, the relay that carries
//! its events into `audit_log`, and the rebuild that replays them; the
//! first one runs against the in-memory adapter too.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{Job, JobStatus, Priority, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository, PgJobs, events};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest};
use serde_json::{Value, json};
use sqlx::PgPool;

const BACKDATED: &str = "2020-01-01T00:00:00+00:00";

fn user(id: &str, role: &str) -> String {
    json!({
        "id": id,
        "role": role,
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

fn admin() -> String {
    user("emp-bootstrap-admin", "platform-admin")
}

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> axum::Router {
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Close, Resource::job(), Scope::All)
            .allow("scoped-reader", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    router(JobsApiState::minimal(
        jobs,
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("test".into()))
}

fn state_event(job: &Job) -> Event {
    stamp().event(events::JOB_UPDATED, serde_json::to_value(job).unwrap())
}

fn moved(job: &Job, from: &str, to: &str) -> Event {
    stamp().event(
        events::JOB_STATUS_CHANGED,
        json!({"id": job.id, "old_status": from, "new_status": to}),
    )
}

/// An admitted open packet, its creation on the record.
async fn admit(jobs: &dyn JobsRepository, kind: &str, metadata: Value) -> Job {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "closure-fixture"),
        "Closure fixture",
        "emp-bootstrap-admin",
        Priority::Standard,
        chrono::Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.opened_at = Some(chrono::Utc::now());
    job.metadata = metadata;
    let created = stamp().event(events::JOB_CREATED, serde_json::to_value(&job).unwrap());
    jobs.create_job_at(&job, chrono::Utc::now(), &[created])
        .await
        .expect("fixture admission");
    jobs.get_job(&job.id).await.unwrap().unwrap()
}

async fn read(app: &axum::Router, job: &Job) -> Value {
    TestRequest::get(format!("/api/agent-runs/{}/closure", job.id))
        .header("x-boss-user", admin())
        .send(app)
        .await
        .assert_status(StatusCode::OK)
        .assert_json()
}

/// The ordinary hand close: the whole packet read, its status flipped,
/// sent back with a descriptive close instant of the caller's choosing.
async fn close_by_hand(app: &axum::Router, job: &Job) {
    let mut body = serde_json::to_value(job).unwrap();
    body["status"] = json!("closed");
    body["metadata"]["closed_at"] = json!(BACKDATED);
    TestRequest::put(format!("/api/jobs/{}", job.id))
        .header("x-boss-user", admin())
        .json(&body)
        .send(app)
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

async fn annotate(app: &axum::Router, job: &Job, value: &str) {
    TestRequest::new(Method::PATCH, format!("/api/jobs/{}/metadata", job.id))
        .header("x-boss-user", admin())
        .json(&json!({"note": value}))
        .send(app)
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

/// Relay the outbox into `audit_log`, as production does.
async fn drain(pool: &PgPool) {
    let bus: Arc<dyn EventBus> = RecordingEventBus::new();
    while boss_events::outbox::drain_outbox_once(pool, &bus, 500)
        .await
        .expect("relay drain")
        .moved()
        > 0
    {}
}

/// Record facts as a writer of the log would, without any door: the
/// histories no supported route can write today.
async fn record(pool: &PgPool, facts: &[Event]) {
    let mut tx = pool.begin().await.unwrap();
    for fact in facts {
        boss_events::outbox::record_event_in_tx(&mut tx, fact)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn set_status(pool: &PgPool, job: &Job, status: &str) {
    sqlx::query("UPDATE jobs SET status = $2 WHERE id = $1")
        .bind(*job.id.inner().as_uuid())
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

fn assert_ineligible(read: &Value, reason: &str) {
    assert_eq!(read["evidence"], "ineligible", "{read}");
    assert_eq!(read["reason"], reason, "{read}");
    assert!(
        read["detail"].as_str().is_some_and(|text| !text.is_empty()),
        "{read}"
    );
    for absent in ["closure", "run_version"] {
        assert!(read.get(absent).is_none(), "{absent} is served: {read}");
    }
}

fn assert_established(read: &Value) {
    assert_eq!(read["evidence"], "established", "{read}");
    assert_eq!(read["run_version"].as_str().map(str::len), Some(64));
    assert!(read.get("reason").is_none(), "{read}");
}

struct World {
    db: boss_testing::TestDb,
    jobs: Arc<PgJobs>,
    app: axum::Router,
}

async fn world() -> World {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(PgJobs::new(db.pool.clone()));
    let app = app(jobs.clone());
    World { db, jobs, app }
}

/// Both adapters: the close a caller backdated reads as the instant the
/// service recorded, by the event that recorded it.
async fn a_backdated_close_reads_as_recorded(
    jobs: &dyn JobsRepository,
    app: &axum::Router,
    pool: Option<&PgPool>,
) {
    let run = admit(jobs, "agent-run", json!({"closed_at": BACKDATED})).await;
    if let Some(pool) = pool {
        drain(pool).await;
    }
    assert_ineligible(&read(app, &run).await, "not_closed");

    let before = chrono::Utc::now();
    close_by_hand(app, &run).await;
    let after = chrono::Utc::now();
    if let Some(pool) = pool {
        drain(pool).await;
    }
    let stored = jobs.get_job(&run.id).await.unwrap().unwrap();
    assert_eq!(stored.metadata["closed_at"], json!(BACKDATED));

    let closure = read(app, &run).await;
    assert_established(&closure);
    assert_eq!(closure["run"], json!(run.id));
    let transition = jobs
        .events_for_job(&run.id, 50)
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.kind == events::JOB_STATUS_CHANGED)
        .expect("the close is on the record");
    assert_eq!(closure["closure"]["closing_event"], json!(transition.id));
    assert_eq!(closure["closure"]["closed_at"], json!(transition.timestamp));
    let closed_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(closure["closure"]["closed_at"].clone()).unwrap();
    // Postgres keeps microseconds.
    let slack = chrono::Duration::microseconds(1);
    assert!(closed_at >= before - slack && closed_at <= after + slack);

    // Read again and nothing moved: the exact comparison a release makes.
    assert_eq!(read(app, &run).await, closure);
    // Annotated, it is another version of the same closed interval.
    annotate(app, &run, "a later note").await;
    if let Some(pool) = pool {
        drain(pool).await;
    }
    let annotated = read(app, &run).await;
    assert_established(&annotated);
    assert_eq!(annotated["closure"], closure["closure"]);
    assert_ne!(annotated["run_version"], closure["run_version"]);
}

#[tokio::test]
async fn memory_reads_a_backdated_close_as_recorded() {
    let jobs = Arc::new(InMemoryJobs::new());
    let app = app(jobs.clone());
    a_backdated_close_reads_as_recorded(jobs.as_ref(), &app, None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_reads_a_backdated_close_as_recorded() {
    let w = world().await;
    a_backdated_close_reads_as_recorded(w.jobs.as_ref(), &w.app, Some(&w.db.pool)).await;
}

/// More events than any page of the per-job audit read, and then a
/// rebuild: the same receipt, to the byte.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_history_and_its_replay_give_the_same_closure() {
    let w = world().await;
    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    close_by_hand(&w.app, &run).await;
    drain(&w.db.pool).await;
    let first = read(&w.app, &run).await;
    assert_established(&first);

    sqlx::query(
        "INSERT INTO audit_log(event_id, timestamp, source, kind, payload) \
         SELECT gen_random_uuid(), now(), 'jobs', 'jobs.job.updated', state.payload \
         FROM generate_series(1, 1200), LATERAL ( \
             SELECT payload FROM audit_log WHERE payload->>'id' = $1 \
                 AND kind = 'jobs.job.updated' ORDER BY id DESC LIMIT 1) AS state",
    )
    .bind(run.id.to_string())
    .execute(&w.db.pool)
    .await
    .unwrap();
    assert_eq!(read(&w.app, &run).await, first);
    annotate(&w.app, &run, "after the page").await;
    drain(&w.db.pool).await;
    let live = read(&w.app, &run).await;
    assert_established(&live);
    assert_eq!(live["closure"], first["closure"]);

    boss_jobs::rebuild::rebuild_jobs_and_steps(&w.db.pool)
        .await
        .expect("the log replays");
    assert_eq!(read(&w.app, &run).await, live);
}

/// A committed change the relay still owes the log may be a reopening
/// and another close. Until the log holds it, nothing is established.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_log_does_not_hold_yet_establishes_nothing() {
    let w = world().await;
    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    drain(&w.db.pool).await;
    close_by_hand(&w.app, &run).await;
    assert_ineligible(&read(&w.app, &run).await, "version_unmatched");
    drain(&w.db.pool).await;
    let first = read(&w.app, &run).await;
    assert_established(&first);

    // Reopened and closed again, the row ending byte for byte as it was:
    // only the facts in flight say the interval is another one.
    let closed = w.jobs.get_job(&run.id).await.unwrap().unwrap();
    let mut reopened = closed.clone();
    reopened.status = JobStatus::Open;
    record(
        &w.db.pool,
        &[
            state_event(&reopened),
            moved(&run, "closed", "open"),
            state_event(&closed),
            moved(&run, "open", "closed"),
        ],
    )
    .await;
    assert_ineligible(&read(&w.app, &run).await, "version_unmatched");

    drain(&w.db.pool).await;
    let second = read(&w.app, &run).await;
    assert_established(&second);
    assert_eq!(second["run_version"], first["run_version"]);
    assert_ne!(
        second["closure"]["closing_event"],
        first["closure"]["closing_event"]
    );
    assert!(
        second["closure"]["closed_at"].as_str().unwrap()
            > first["closure"]["closed_at"].as_str().unwrap()
    );
}

/// A reopened run carries no closure at all, and a reopening that left no
/// transition leaves the next close ambiguous rather than the first one
/// current.
#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_run_does_not_carry_its_earlier_closure() {
    let w = world().await;
    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    close_by_hand(&w.app, &run).await;
    drain(&w.db.pool).await;
    let closed = w.jobs.get_job(&run.id).await.unwrap().unwrap();
    let mut reopened = closed.clone();
    reopened.status = JobStatus::Open;

    // Unmarked: the state rows alone say it opened and closed.
    set_status(&w.db.pool, &run, "open").await;
    record(&w.db.pool, &[state_event(&reopened)]).await;
    drain(&w.db.pool).await;
    assert_ineligible(&read(&w.app, &run).await, "not_closed");
    set_status(&w.db.pool, &run, "closed").await;
    record(&w.db.pool, &[state_event(&closed)]).await;
    drain(&w.db.pool).await;
    assert_ineligible(&read(&w.app, &run).await, "ambiguous");

    // And marked once more as a close: two closes, no reopening between.
    record(&w.db.pool, &[moved(&run, "open", "closed")]).await;
    drain(&w.db.pool).await;
    assert_ineligible(&read(&w.app, &run).await, "ambiguous");
}

/// A close too large for a whole-row event records the digest of the row
/// it left, and that digest is what ties the log to this version.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_over_the_event_bound_is_established_by_its_digest() {
    let w = world().await;
    let bound = boss_jobs::packet_budget::BOUND;
    let run = admit(
        w.jobs.as_ref(),
        "agent-run",
        json!({"evidence": "e".repeat(bound - 2_000)}),
    )
    .await;
    let mut owned = serde_json::Map::new();
    owned.insert("outcome".into(), json!("o".repeat(4_000)));
    let markers = |job: &Job| vec![moved(job, "open", "closed")];
    w.jobs
        .close_job_at(
            &run.id,
            chrono::Utc::now().date_naive(),
            &owned,
            &stamp(),
            &markers,
        )
        .await
        .unwrap()
        .expect("it was open");
    drain(&w.db.pool).await;
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM audit_log WHERE payload->>'id' = $1 ORDER BY id")
            .bind(run.id.to_string())
            .fetch_all(&w.db.pool)
            .await
            .unwrap();
    assert!(
        kinds
            .iter()
            .any(|kind| kind == events::JOB_CLOSED_OVER_BOUND),
        "{kinds:?}"
    );
    let live = read(&w.app, &run).await;
    assert_established(&live);
    boss_jobs::rebuild::rebuild_jobs_and_steps(&w.db.pool)
        .await
        .expect("the log replays");
    assert_eq!(read(&w.app, &run).await, live);
}

/// Absent, disagreeing and unreadable histories each say so.
#[tokio::test(flavor = "multi_thread")]
async fn a_history_that_does_not_establish_the_close_is_ineligible_by_name() {
    let w = world().await;

    let unmarked = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    let mut closed = unmarked.clone();
    closed.status = JobStatus::Closed;
    set_status(&w.db.pool, &unmarked, "closed").await;
    record(&w.db.pool, &[state_event(&closed)]).await;
    drain(&w.db.pool).await;
    assert_ineligible(&read(&w.app, &unmarked).await, "missing");

    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    close_by_hand(&w.app, &run).await;
    drain(&w.db.pool).await;
    assert_established(&read(&w.app, &run).await);
    sqlx::query("UPDATE jobs SET title = 'written around the log' WHERE id = $1")
        .bind(*run.id.inner().as_uuid())
        .execute(&w.db.pool)
        .await
        .unwrap();
    assert_ineligible(&read(&w.app, &run).await, "version_unmatched");

    sqlx::query("ALTER TABLE audit_log RENAME TO audit_log_unreachable")
        .execute(&w.db.pool)
        .await
        .unwrap();
    assert_ineligible(&read(&w.app, &run).await, "unreadable");
}

/// A run admitted before packets carried `opened_at` has events without
/// it and a row back-filled with it (backlog 6c2eba00). Measured live on
/// 2026-12-15: that one column, on eight of the eight oldest closed runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_older_than_the_admission_instant_still_qualifies() {
    let w = world().await;
    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    let mut old = run.clone();
    old.opened_at = None;
    old.status = JobStatus::Closed;
    set_status(&w.db.pool, &run, "closed").await;
    record(
        &w.db.pool,
        &[state_event(&old), moved(&run, "open", "closed")],
    )
    .await;
    drain(&w.db.pool).await;
    assert_established(&read(&w.app, &run).await);
}

/// Who may read the run may read its closure, and nobody else; a packet
/// that is not an agent run has none.
#[tokio::test(flavor = "multi_thread")]
async fn the_closure_is_read_under_the_runs_own_read_scope() {
    let w = world().await;
    let run = admit(w.jobs.as_ref(), "agent-run", json!({})).await;
    let path = format!("/api/agent-runs/{}/closure", run.id);
    for (caller, expected) in [
        (Some(user("emp-x", "unlisted-role")), StatusCode::FORBIDDEN),
        (Some(user("emp-x", "scoped-reader")), StatusCode::NOT_FOUND),
        (
            Some(user("emp-bootstrap-admin", "scoped-reader")),
            StatusCode::OK,
        ),
        (None, StatusCode::FORBIDDEN),
    ] {
        let request = TestRequest::get(path.clone());
        match caller {
            Some(caller) => request.header("x-boss-user", caller),
            None => request,
        }
        .send(&w.app)
        .await
        .assert_status(expected);
    }
    let car = admit(w.jobs.as_ref(), "ship-a-change", json!({})).await;
    TestRequest::get(format!("/api/agent-runs/{}/closure", car.id))
        .header("x-boss-user", admin())
        .send(&w.app)
        .await
        .assert_status(StatusCode::NOT_FOUND);
}
