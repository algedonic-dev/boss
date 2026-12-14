//! A priority between the four legacy words — a High 500, a 650, a
//! Critical 750 — is admitted at every door, stored as its NUMBER and
//! served as itself, the same on both `JobsRepository` adapters
//! (backlog 9ca42fe5, design 67f17da0 D1/D4/D6, the writers car).
//!
//! HISTORY. Car 2b-2b-2b let the wire READ any number 0..1000 while
//! `jobs.priority` stored only the four words, and review 958f7987 F1
//! measured 650 admitted 201 in memory and refused 500 on Postgres; so
//! the doors refused such a number 422 ("cannot be stored yet"). Review
//! 9af22dac F2 held that refusal after car 2b-2b-2c stored
//! `jobs.priority_number`, because readers still ordered by the four-step
//! rank (a 650 tied a 200, a Critical 750 failed `urgent_first`'s filter,
//! a 200 to 650 raise was not `more_pressing`). Those readers order by
//! the number since cars b1a0a277, fbf58ac3 and 1616f91b
//! (note_rank_readers_left), and every image a deploy can roll back to
//! reads `priority_number` since 0dab1d3d; so the refusal goes, and the
//! adapter writes the number itself beside a CHECK-admitted word.
//!
//! What still fails closed: a number above 1000, and (on Postgres) the
//! column CHECK on `priority_number`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, Priority, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository, PgJobs};
use boss_policy_client::User;
use boss_policy_client::{AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn ceo() -> String {
    serde_json::to_string(&User {
        id: "emp-cto".into(),
        role: "ceo".into(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    })
    .unwrap()
}

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let mut policy = FakePolicyClient::builder();
    for action in [Action::Create, Action::Read, Action::Update, Action::Close] {
        policy = policy.allow("ceo", action, Resource::job(), Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    router(JobsApiState::minimal(
        jobs,
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

async fn send(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", ceo())
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn packet(title: &str) -> Job {
    Job::new(
        "ad-hoc",
        Subject::new("custom", "priority-door"),
        title,
        "emp-cto",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap(),
    )
}

async fn read(app: &Router, id: &JobId) -> Value {
    let (status, body) = send(app, "GET", &format!("/api/jobs/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "read back: {body}");
    serde_json::from_str(&body).unwrap()
}

/// The packet reads back at `number`, in band `band`.
fn holds(job: &Value, number: u64, band: &str) {
    assert_eq!(job["priority"], json!(number), "{job}");
    assert_eq!(job["priority_band"]["name"], band, "{job}");
}

/// Drives every door with priorities between the words; answers the ids
/// of the created packet (now at 750) and the moved one (now at 800).
async fn the_doors_take_a_priority_between_the_words<R: JobsRepository + 'static>(
    jobs: Arc<R>,
) -> (JobId, JobId) {
    let app = app(jobs);

    // CREATE at 650: admitted and served as the number, in band High.
    let created = packet("created between the words");
    let mut body = serde_json::to_value(&created).unwrap();
    body["priority"] = json!(650);
    let (status, text) = send(&app, "POST", "/api/jobs", Some(body.clone())).await;
    assert!(status.is_success(), "create at 650: {status} {text}");
    holds(&read(&app, &created.id).await, 650, "high");

    // Above the range: still the parser's own 422, and nothing admitted.
    let over = packet("above the range");
    let mut body = serde_json::to_value(&over).unwrap();
    body["priority"] = json!(1001);
    let (status, text) = send(&app, "POST", "/api/jobs", Some(body)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    let (status, _) = send(&app, "GET", &format!("/api/jobs/{}", over.id), None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a refused create admits nothing"
    );

    // THE FULL-BODY PUT moves the created packet to a Critical 750.
    let mut whole = serde_json::to_value(&created).unwrap();
    whole["priority"] = json!(750);
    let (status, text) = send(
        &app,
        "PUT",
        &format!("/api/jobs/{}", created.id),
        Some(whole),
    )
    .await;
    assert!(
        status.is_success(),
        "full-body update to 750: {status} {text}"
    );
    holds(&read(&app, &created.id).await, 750, "critical");

    // THE NARROW MOVE: standard 200 -> High 500, recorded as numbers.
    let moved = packet("moved between the words");
    let (status, text) = send(
        &app,
        "POST",
        "/api/jobs",
        Some(serde_json::to_value(&moved).unwrap()),
    )
    .await;
    assert!(status.is_success(), "{status} {text}");
    let uri = format!("/api/jobs/{}/priority", moved.id);
    let (status, text) = send(
        &app,
        "PUT",
        &uri,
        Some(json!({"priority": 500, "why": "w"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "move to 500: {text}");
    let after = read(&app, &moved.id).await;
    holds(&after, 500, "high");
    let record = after
        .pointer("/metadata/priority_changes/0")
        .cloned()
        .unwrap_or_default();
    assert_eq!(record["from"], "standard", "{after}");
    assert_eq!(record["to"], json!(500), "{after}");

    // And back onto a legacy number, which is served as its word again.
    let (status, text) = send(
        &app,
        "PUT",
        &uri,
        Some(json!({"priority": 800, "why": "w"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(read(&app, &moved.id).await["priority"], "urgent");

    (created.id, moved.id)
}

#[tokio::test]
async fn memory_stores_and_serves_a_priority_between_the_words() {
    the_doors_take_a_priority_between_the_words(Arc::new(InMemoryJobs::new())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_stores_and_serves_a_priority_between_the_words() {
    let db = TestDb::new().await;
    let (created, moved) =
        the_doors_take_a_priority_between_the_words(Arc::new(PgJobs::new(db.pool.clone()))).await;
    // THE ROWS: the number is the adapter's own write, and the word beside
    // it is the legacy word at or below it, so the word's CHECK admits it
    // and the trigger (which renumbers only a word that changed alone)
    // leaves the number as written.
    let row = |id: JobId| {
        let pool = db.pool.clone();
        async move {
            let (word, number): (String, i16) =
                sqlx::query_as("SELECT priority, priority_number FROM jobs WHERE id = $1")
                    .bind(*id.inner().as_uuid())
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            (word, number)
        }
    };
    assert_eq!(row(created).await, ("standard".to_string(), 750));
    assert_eq!(row(moved).await, ("urgent".to_string(), 800));
}
