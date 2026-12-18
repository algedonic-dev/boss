//! A claim an ended run left goes back to its station in ONE commit, under
//! the run and the claim it was held by (backlog ea0b576b; design a0951d90
//! Q2 and Q3, David).
//!
//! Until this door the return was two writes: the merge that takes the run
//! edge off, then the status PUT. A writer stopped between them left the
//! step ACTIVE, still held, and naming no run, and every rule that returns
//! a step finds it BY the run it names, so nothing ever offered it again.
//!
//! Every case runs on both adapters, through the real router.
#![cfg(feature = "postgres")]

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use boss_core::{
    event::Event,
    job::{Job, Priority, Step, StepStatus, Subject},
    port::EventBus,
    publisher::DomainPublisher,
};
use boss_jobs::{
    InMemoryJobs, JobsRepository, PgJobs,
    http::{JobsApiState, router},
};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const RUN: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const NEWER_RUN: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const KEY: &str = "released_on_run_close";

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    );
    router(JobsApiState::minimal(
        jobs,
        bus,
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

/// The item's build as an ended run leaves it, carrying a declared wait.
async fn seed<R: JobsRepository>(jobs: &R, run: &str) -> (Job, Step) {
    let job = Job::new(
        "backlog-item",
        Subject::new("custom", "bosspipeline"),
        "An item whose run ended",
        "emp-owner",
        Priority::Urgent,
        NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(),
    );
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Build the change", 0);
    step.spec_slug = Some("build".into());
    step.status = StepStatus::Active;
    step.assignee_id = Some("agent-claude".into());
    step.metadata = json!({
        "agent_run": run, "agent_model": "opus-5-5",
        "claim_request": "dddddddd-4444-4444-8444-444444444444",
        "waiting_on": "another packet", "waiting_why": "its part lands first",
    });
    jobs.add_step(&step).await.unwrap();
    (job, step)
}

fn returned(run: &str) -> Value {
    json!({
        "run": run, "record_key": KEY,
        "record": { "from_run": run, "ended": "evidence-recorded",
                    "at": "2026-12-17T11:00:00Z", "report": "nothing to build" },
    })
}

async fn send(app: &Router, method: &str, uri: String, body: &Value) -> (StatusCode, Value) {
    let user = User {
        id: "automation:rule:a-closed-run-releases-its-unfinished-claims".into(),
        role: "platform-admin".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    };
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(&user).unwrap())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"text": String::from_utf8_lossy(&bytes)})),
    )
}

async fn give_back(app: &Router, job: &Job, step: &Step, body: &Value) -> (StatusCode, Value) {
    let uri = format!("/api/jobs/{}/steps/{}/return-claim", job.id, step.id);
    send(app, "POST", uri, body).await
}

/// The job's recorded events. Postgres serves them from the audit log, so
/// what its outbox holds is delivered there first.
async fn events<R: JobsRepository>(jobs: &R, pool: Option<&sqlx::PgPool>, job: &Job) -> Vec<Event> {
    if let Some(pool) = pool {
        let bus: Arc<dyn EventBus> = RecordingEventBus::new();
        boss_events::outbox::drain_outbox_once(pool, &bus, 100)
            .await
            .unwrap();
    }
    jobs.events_for_job(&job.id, 100).await.unwrap()
}

/// Ready, nobody's, the edge gone and with it the station request the claim
/// was made under, as every release leaves them; why on the step, the wait kept, and one
/// state event holding all of it. The same return again writes nothing and
/// answers the record that stands.
async fn once<R: JobsRepository + 'static>(jobs: Arc<R>, pool: Option<&sqlx::PgPool>) {
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    let app = app(jobs.clone());
    let before = events(jobs.as_ref(), pool, &job).await.len();
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");

    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
    assert_eq!(stored.assignee_id, None);
    assert!(stored.metadata.get("agent_run").is_none());
    assert!(stored.metadata.get("claim_request").is_none());
    assert_eq!(stored.metadata[KEY], returned(RUN)["record"]);
    assert_eq!(stored.metadata["waiting_on"], "another packet");
    assert_eq!(stored.metadata["waiting_why"], "its part lands first");

    let log = events(jobs.as_ref(), pool, &job).await;
    let moved: Vec<_> = log[before..]
        .iter()
        .filter(|event| event.kind == "jobs.step.updated")
        .collect();
    assert_eq!(moved.len(), 1, "one commit: {moved:?}");
    assert_eq!(moved[0].payload["status"], "ready");
    assert_eq!(moved[0].payload["metadata"][KEY]["from_run"], RUN);

    let after = log.len();
    let mut again = returned(RUN);
    again["record"]["at"] = json!("2026-12-17T11:15:00Z");
    let (status, answer) = give_back(&app, &job, &step, &again).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "already_returned");
    assert_eq!(answer["record"], returned(RUN)["record"]);
    assert_eq!(events(jobs.as_ref(), pool, &job).await.len(), after);
}

/// The old run's return arriving after a newer claim moves nothing: the
/// newer run keeps the step. It is answered as a replay only when the
/// record that stands is this run's own, not another's.
async fn late<R: JobsRepository + 'static>(jobs: Arc<R>, pool: Option<&sqlx::PgPool>) {
    let app = app(jobs.clone());
    const ANOTHER_RUN: &str = "cccccccc-3333-4333-8333-333333333333";
    for recorded in [ANOTHER_RUN, RUN] {
        let given_back_before = recorded == RUN;
        let (job, step) = seed(jobs.as_ref(), NEWER_RUN).await;
        let uri = format!("/api/jobs/{}/steps/{}/metadata", job.id, step.id);
        let first = json!({ KEY: returned(recorded)["record"] });
        let (status, answer) = send(&app, "PATCH", uri, &first).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let step = jobs.get_step(&step.id).await.unwrap().unwrap();
        let before = events(jobs.as_ref(), pool, &job).await.len();
        let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
        if given_back_before {
            assert_eq!(status, StatusCode::OK, "{answer}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{answer}");
            assert_eq!(answer["code"], "step_changed", "{answer}");
        }
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Active);
        assert_eq!(stored.assignee_id.as_deref(), Some("agent-claude"));
        assert_eq!(stored.metadata, step.metadata);
        assert_eq!(events(jobs.as_ref(), pool, &job).await.len(), before);
    }
}

/// A step that still names the run but is nobody's claim (a run filed and
/// not yet claimed) keeps the holder it is waiting for.
async fn unclaimed<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let (job, _) = seed(jobs.as_ref(), RUN).await;
    let mut step = Step::new(job.id, "task", "Build the change", 1);
    step.status = StepStatus::Ready;
    step.assignee_id = Some("agent-codex".into());
    step.metadata = json!({ "agent_run": RUN });
    jobs.add_step(&step).await.unwrap();
    let app = app(jobs.clone());
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.assignee_id.as_deref(), Some("agent-codex"));
    assert_eq!(stored.metadata, step.metadata);
}

/// A return that names no run of its own, a key no reader of an ended
/// claim looks under, or a record of another run is refused unread.
async fn malformed<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    let app = app(jobs.clone());
    for (field, value) in [
        ("run", json!(" ")),
        ("record_key", json!("agent_model")),
        ("record", json!({ "from_run": NEWER_RUN })),
        ("record", json!("freed")),
        (
            "record",
            json!({ "from_run": RUN, "report": "x".repeat(33 * 1024) }),
        ),
    ] {
        let mut body = returned(RUN);
        body[field] = value;
        let (status, answer) = give_back(&app, &job, &step, &body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}: {answer}"
        );
    }
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
    assert_eq!(stored.metadata, step.metadata);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_runs_step_goes_back_once_in_one_commit() {
    let db = TestDb::new().await;
    once(Arc::new(InMemoryJobs::new()), None).await;
    once(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Some(&db.pool),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_return_from_the_old_run_moves_nothing() {
    let db = TestDb::new().await;
    late(Arc::new(InMemoryJobs::new()), None).await;
    late(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Some(&db.pool),
    )
    .await;
    unclaimed(Arc::new(InMemoryJobs::new())).await;
    unclaimed(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_return_that_names_no_claim_is_refused() {
    let db = TestDb::new().await;
    malformed(Arc::new(InMemoryJobs::new())).await;
    malformed(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}

/// Nothing of the return stands when its event cannot be recorded: the
/// step is still the claim it was, its edge on it, for the next firing.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_whose_event_is_not_recorded_leaves_the_whole_claim() {
    let db = TestDb::new().await;
    let jobs = Arc::new(PgJobs::for_fixture(db.pool.clone()));
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    sqlx::query("CREATE FUNCTION refuse_return_outbox() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'isolated outbox failure'; END $$")
        .execute(&db.pool).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_return_outbox BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION refuse_return_outbox()")
        .execute(&db.pool).await.unwrap();
    let app = app(jobs.clone());
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
    assert_eq!(stored.metadata, step.metadata);

    sqlx::query("DROP TRIGGER refuse_return_outbox ON event_outbox")
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
}
