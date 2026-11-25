//! A Job's scratch area is in-process working state, and its close
//! purges it (backlog 4f8783fb; David's direction of 2026-11-24 17:10Z,
//! extending design 6ab85352).
//!
//! Measured that day: most of what grows job metadata is temporary
//! working cache — dated checkpoints, handoffs, inline receipts — that
//! costs the row's size, every whole-row state event and, near the
//! bound, the packet's writability for the life of the record. So a
//! Job gets a designated area: every top-level metadata key spelled
//! `scratch.<name>`. It is written through the ordinary merge door like
//! any key, and the close drops it from the row. What must last goes
//! in a structured key, which the close keeps.
//!
//! What both adapters must do, under the row lock:
//!
//!   1. A close drops every `scratch.` key and nothing else — not a key
//!      that merely begins `scratch_`, which is ordinary metadata (this
//!      item's own `scratch_direction_…` is one) — and its state event
//!      carries the row without them, so the replay reproduces it.
//!   2. The original stays retrievable: the earlier state event that
//!      wrote a scratch value still carries it byte for byte.
//!   3. Over the bound, the bounded close names the keys it purged, and
//!      the digest it records is of the purged row, which a rebuild
//!      from the log reproduces.
//!   4. A finished packet holds no scratch: a write of one to it is
//!      refused and writes nothing.
//!
//! And through the doors: the job PUT's hand close and its cancel purge
//! the same way, and a PUT onto a finished packet carrying a scratch key
//! is refused.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_core::{
    actor::ActorId,
    event::Event,
    job::{Job, JobStatus, Priority, Subject},
    publisher::EventStamp,
};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::packet_budget::BOUND;
use boss_jobs::port::JobsError;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Map, Value, json};
use tower::ServiceExt;

const CHECKPOINT: &str = "scratch.checkpoint";
const HANDOFF: &str = "scratch.handoff";
/// Ordinary metadata that only looks like scratch: the close keeps it.
const LOOKALIKE: &str = "scratch_direction_20261124T171058Z";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("test".into()))
}

fn day() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 11, 24).unwrap()
}

fn patch(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

fn open_shape(metadata: Value) -> Job {
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "fixture"),
        "A packet with working state",
        "agent-test",
        Priority::Standard,
        day(),
    );
    job.status = JobStatus::Open;
    job.metadata = metadata;
    job
}

async fn open(jobs: &dyn JobsRepository, metadata: Value) -> Job {
    let job = open_shape(metadata);
    jobs.create_job(&job).await.unwrap();
    job
}

async fn stored(jobs: &dyn JobsRepository, job: &Job) -> Job {
    jobs.get_job(&job.id).await.unwrap().unwrap()
}

async fn close(jobs: &dyn JobsRepository, job: &Job) -> Result<Option<Job>, JobsError> {
    let markers = |_: &Job| -> Vec<Event> { Vec::new() };
    jobs.close_job_at(
        &job.id,
        day(),
        &patch(&[("outcome", json!("done"))]),
        &stamp(),
        &markers,
    )
    .await
}

fn keys(job: &Job) -> Vec<String> {
    let mut keys: Vec<String> = job
        .metadata
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// The contract, at the port, on whichever adapter answers it.
async fn scratch_contract(jobs: &dyn JobsRepository) {
    let job = open(jobs, json!({ "durable": "kept", LOOKALIKE: "kept too" })).await;
    jobs.merge_job_metadata_at(
        &job.id,
        &patch(&[
            (CHECKPOINT, json!("2026-11-24 working state")),
            (HANDOFF, json!({ "to": "next shift" })),
        ]),
        None,
        &stamp(),
    )
    .await
    .expect("scratch is written through the ordinary merge door while open");
    assert!(
        keys(&stored(jobs, &job).await).contains(&CHECKPOINT.to_string()),
        "an open packet holds its scratch"
    );

    let closed = close(jobs, &job)
        .await
        .expect("the close lands")
        .expect("the packet was open");
    assert_eq!(closed.status, JobStatus::Closed);
    assert_eq!(
        keys(&closed),
        ["durable", "outcome", LOOKALIKE],
        "the close dropped every scratch. key and nothing else: {}",
        closed.metadata
    );
    for key in [CHECKPOINT, HANDOFF] {
        assert!(closed.metadata.get(key).is_none(), "{key} was purged");
    }
    assert_eq!(closed.metadata["durable"], "kept");
    assert_eq!(
        closed.metadata[LOOKALIKE], "kept too",
        "a key that merely begins scratch_ is ordinary metadata"
    );
    assert_eq!(
        closed.metadata["outcome"], "done",
        "the close's own keys land"
    );
    assert_eq!(
        stored(jobs, &job).await,
        closed,
        "the row is what the close returned"
    );

    // A finished packet holds no scratch: a write of one is refused and
    // writes nothing; an ordinary annotation still lands.
    let refused = jobs
        .merge_job_metadata_at(
            &job.id,
            &patch(&[(CHECKPOINT, json!("late"))]),
            None,
            &stamp(),
        )
        .await;
    assert!(
        matches!(refused, Err(JobsError::TerminalJob { .. })),
        "a scratch write to a finished packet is refused: {refused:?}"
    );
    assert_eq!(stored(jobs, &job).await, closed, "nothing was written");
    jobs.merge_job_metadata_at(
        &job.id,
        &patch(&[("late_note", json!("an annotation after the close"))]),
        None,
        &stamp(),
    )
    .await
    .expect("an ordinary annotation still lands on a closed packet");
}

#[tokio::test]
async fn memory_purges_a_jobs_scratch_at_its_close() {
    let jobs = InMemoryJobs::new();
    scratch_contract(&jobs).await;

    // The original stays retrievable: the merge's state event carries
    // the scratch value byte for byte, and only the close's row lacks it.
    let events = jobs.recorded_events();
    let updates: Vec<&Event> = events
        .iter()
        .filter(|e| e.kind == boss_jobs::events::JOB_UPDATED)
        .collect();
    assert!(
        updates
            .iter()
            .any(|e| e.payload["metadata"][CHECKPOINT] == "2026-11-24 working state"),
        "the write that set the scratch value is on the record"
    );
    let close = updates
        .iter()
        .find(|e| e.payload["status"] == "closed")
        .expect("the close staged its whole row");
    assert!(
        close.payload["metadata"].get(CHECKPOINT).is_none(),
        "the close's state event carries the purged row: {}",
        close.payload["metadata"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_purges_a_jobs_scratch_at_its_close() {
    let db = boss_testing::TestDb::new().await;
    scratch_contract(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}

/// A packet whose BULK is working state closes on its whole row: the
/// purge happens before the close event is built, so a row the bound
/// would have forced onto the bounded delta rides whole once its scratch
/// is gone.
#[tokio::test]
async fn a_packet_whose_bulk_is_scratch_closes_on_its_whole_row() {
    let jobs = InMemoryJobs::new();
    let job = open(
        &jobs,
        json!({ "durable": "kept", "scratch.bulk": "s".repeat(BOUND) }),
    )
    .await;

    let closed = close(&jobs, &job).await.expect("closes").expect("was open");

    assert!(closed.metadata.get("scratch.bulk").is_none());
    let events = jobs.recorded_events();
    assert!(
        events
            .iter()
            .any(|e| e.kind == boss_jobs::events::JOB_UPDATED && e.payload["status"] == "closed"),
        "the purged row rides whole"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.kind == boss_jobs::events::JOB_CLOSED_OVER_BOUND),
        "no bounded delta was needed"
    );
}

/// Over the bound even after the purge, the bounded close names the
/// keys it purged, and its digest is of the purged row.
#[tokio::test]
async fn a_bounded_close_names_the_scratch_it_purged() {
    let jobs = InMemoryJobs::new();
    let job = open(
        &jobs,
        json!({ "evidence": "e".repeat(BOUND), CHECKPOINT: "working" }),
    )
    .await;

    let closed = close(&jobs, &job).await.expect("closes").expect("was open");

    assert!(closed.metadata.get(CHECKPOINT).is_none());
    let events = jobs.recorded_events();
    let delta = events
        .iter()
        .find(|e| e.kind == boss_jobs::events::JOB_CLOSED_OVER_BOUND)
        .expect("the close rode as the bounded delta");
    assert_eq!(
        delta.payload["purged"],
        json!([CHECKPOINT]),
        "{}",
        delta.payload
    );
    let (sha, size) = boss_jobs::packet_budget::row_digest(&closed);
    assert_eq!(delta.payload["row_sha256"], json!(sha));
    assert_eq!(delta.payload["row_bytes"], json!(size));
}

/// Relay the outbox into audit_log, as production does.
async fn drain(pool: &sqlx::PgPool) {
    let bus: Arc<dyn EventBus> = RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(pool, &bus, 500)
        .await
        .expect("relay drain");
}

/// THE PURGE IS ON THE RECORD. A whole-row close carries the purged row
/// itself, which the replay applies as any `jobs.job.updated`; the
/// bounded delta carries only the close's fields, so it names the keys it
/// purged, and a rebuild from the log must remove them to reach the row
/// its digest names.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_reproduces_the_row_a_bounded_close_purged() {
    let db = boss_testing::TestDb::new().await;
    let jobs = boss_jobs::PgJobs::new(db.pool.clone());

    // Recorded in 044b189b's shape: its create, the last full-row event,
    // within 40 bytes of the bound, so its close rides the delta.
    let s = stamp();
    let mut heavy = Job {
        opened_at: Some(chrono::Utc::now()),
        ..open_shape(json!({ "evidence": "", CHECKPOINT: "working" }))
    };
    let created = |job: &Job| {
        s.event(
            boss_jobs::events::JOB_CREATED,
            serde_json::to_value(job).unwrap(),
        )
    };
    let measured = boss_events::outbox::encoded_len(&created(&heavy)).unwrap();
    heavy.metadata["evidence"] = json!("e".repeat(BOUND - 40 - measured));
    jobs.create_job_at(&heavy, chrono::Utc::now(), &[created(&heavy)])
        .await
        .expect("the create rides under the bound");
    let markers = |_: &Job| -> Vec<Event> { Vec::new() };
    jobs.close_job_at(
        &heavy.id,
        day(),
        &patch(&[("outcome", json!("o".repeat(200)))]),
        &stamp(),
        &markers,
    )
    .await
    .expect("a packet over the bound closes")
    .expect("it was open");

    let live_heavy = stored(&jobs, &heavy).await;
    assert!(live_heavy.metadata.get(CHECKPOINT).is_none());

    drain(&db.pool).await;
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM audit_log WHERE payload->>'id' = $1 ORDER BY id")
            .bind(heavy.id.to_string())
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(kinds, ["jobs.job.created", "jobs.job.closed_over_bound"]);

    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    assert_eq!(report.bounded_closes_unreproduced, 0, "{report}");
    assert_eq!(
        stored(&jobs, &heavy).await,
        live_heavy,
        "the bounded close replays to the purged row its digest names"
    );
}

// ---- the doors -----------------------------------------------------

const KIND: &str = "scratch-holder";

fn spec() -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        KIND,
        KIND,
        "platform",
        vec!["custom".into()],
        vec![StepSpec {
            title: "work".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: "The only work".into(),
            authority_role: Some("platform-admin".into()),
            terminal: Some(Terminal {
                outcome: "done".into(),
            }),
            ..Default::default()
        }],
    );
    spec.metadata = json!({ "owner_role": "platform-admin" });
    spec
}

struct AdminRoster;

#[async_trait]
impl RosterLookup for AdminRoster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(match role {
            "platform-admin" => vec!["emp-bootstrap-admin".to_string()],
            _ => Vec::new(),
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-bootstrap-admin")
    }
}

fn admin_header() -> String {
    json!({
        "id": "emp-bootstrap-admin",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

fn app() -> axum::Router {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(spec()).expect("seed the kind");
    let jobs = Arc::new(InMemoryJobs::new());
    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Create, Resource::job()),
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Close, Resource::job()),
        (Action::Update, Resource::step()),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    router(state)
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", admin_header())
        .body(match body {
            Some(body) => Body::from(body.to_string()),
            None => Body::empty(),
        })
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("router responds");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn get_job(app: &axum::Router, id: &str) -> Value {
    let (status, body) = send(app, "GET", &format!("/api/jobs/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "read failed: {body}");
    serde_json::from_str(&body).expect("job json")
}

async fn open_packet(app: &axum::Router) -> String {
    let (status, body) = send(
        app,
        "POST",
        "/api/jobs",
        Some(json!({
            "kind": KIND,
            "subject": { "subject_kind": "custom", "id": "/system/scratch" },
            "title": "A packet with working state",
            "owner_id": "emp-bootstrap-admin",
            "priority": "standard",
            "status": "open",
            "metadata": { "durable": "kept" },
            "tags": ["test"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create: {body}");
    let id = serde_json::from_str::<Value>(&body).expect("job json")["id"]
        .as_str()
        .expect("job id")
        .to_string();
    let (status, body) = send(
        app,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        Some(json!({ CHECKPOINT: "working state" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "scratch write: {body}");
    id
}

async fn put_status(app: &axum::Router, id: &str, status: &str) -> (StatusCode, String) {
    let mut job = get_job(app, id).await;
    job["status"] = json!(status);
    send(app, "PUT", &format!("/api/jobs/{id}"), Some(job)).await
}

#[tokio::test]
async fn the_job_puts_hand_close_and_cancel_purge_the_scratch() {
    let app = app();
    for (to, outcome) in [("closed", Some("done")), ("cancelled", None)] {
        let id = open_packet(&app).await;
        let mut job = get_job(&app, &id).await;
        job["status"] = json!(to);
        if let Some(outcome) = outcome {
            job["metadata"]["outcome"] = json!(outcome);
        }
        let (status, body) = send(&app, "PUT", &format!("/api/jobs/{id}"), Some(job)).await;
        assert!(status.is_success(), "the PUT {to}: {status} {body}");

        let job = get_job(&app, &id).await;
        assert_eq!(job["status"], to);
        assert!(
            job["metadata"].get(CHECKPOINT).is_none(),
            "the PUT {to} purged the scratch: {}",
            job["metadata"]
        );
        assert_eq!(job["metadata"]["durable"], "kept");
    }
}

#[tokio::test]
async fn a_scratch_write_to_a_finished_packet_is_refused_at_both_doors() {
    let app = app();
    let id = open_packet(&app).await;
    let (status, body) = put_status(&app, &id, "cancelled").await;
    assert!(status.is_success(), "cancel: {status} {body}");

    let (status, body) = send(
        &app,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        Some(json!({ HANDOFF: "late" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "the merge door: {body}");
    assert!(
        body.contains("scratch."),
        "the refusal names the area: {body}"
    );

    let mut job = get_job(&app, &id).await;
    job["metadata"][HANDOFF] = json!("late");
    let (status, body) = send(&app, "PUT", &format!("/api/jobs/{id}"), Some(job)).await;
    assert_eq!(status, StatusCode::CONFLICT, "the PUT: {body}");
    assert!(
        body.contains("scratch."),
        "the refusal names the area: {body}"
    );

    let job = get_job(&app, &id).await;
    assert!(
        job["metadata"].get(HANDOFF).is_none(),
        "nothing was written"
    );
}
