//! `POST /api/jobs/{id}/flags` and `GET /api/flags` — a decision a job
//! owes a person is a flag on the job (design 59728673 car 1, backlog
//! 274148b2).
//!
//! These pin the item's decisions 1 and 2 at the HTTP door: a raised
//! flag is durable state on the job carrying who raised it and where the
//! job stood, and it publishes `jobs.flag.raised` (D1); a flag missing
//! its question, context_md or proposal is refused by name and nothing
//! is written (D2). And the other writers that must not forge or erase a
//! flag: the metadata PATCH refuses the key, a create refuses it, and the
//! job PUT carries the stored list forward.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::flags::{FLAGS_KEY, RAISED};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, Resource, Scope, User};
use boss_policy_client::{FakePolicyClient, PolicyClient};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ID: &str = "00000000-0000-4000-8000-0000000f1a90";
const OTHER: &str = "00000000-0000-4000-8000-0000000f1a91";

fn user(id: &str, role: &str) -> User {
    User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: Some("it".into()),
    }
}

fn build_app() -> (Router, Arc<InMemoryJobs>, Arc<RecordingEventBus>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let state = JobsApiState::minimal(
        jobs.clone(),
        bus.clone(),
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    );
    (router(state), jobs, bus)
}

async fn send(
    app: &Router,
    who: &User,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(who).unwrap())
                .body(match body {
                    Some(b) => Body::from(b.to_string()),
                    None => Body::empty(),
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, v)
}

fn job_id(id: &str) -> JobId {
    JobId::from_uuid(Uuid::parse_str(id).unwrap())
}

async fn seed(jobs: &Arc<InMemoryJobs>, id: &str, status: JobStatus, metadata: Value) -> Job {
    let job = Job {
        id: job_id(id),
        status,
        metadata,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "A job that owes a person a decision",
            "emp-1",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    let mut build = Step::new(job.id, "task", "Build the change", 0);
    build.spec_slug = Some("build".into());
    build.status = StepStatus::Active;
    build.metadata = json!({ "at": "build" });
    jobs.add_step(&build).await.unwrap();
    job
}

fn ask() -> Value {
    json!({
        "question": "Keep one w-1 worker slot for reviews?",
        "context_md": "Reviews wait behind a fourth build (e88ca65c).",
        "proposal": "Revisit when w-4 runs builds.",
        "why": "a capacity choice is the operator's",
    })
}

fn uri() -> String {
    format!("/api/jobs/{ID}/flags")
}

// D1: the flag is durable state on the job, signed and placed, and the
// raised event is published beside it.
#[tokio::test]
async fn a_raised_flag_is_recorded_on_the_job_and_published() {
    let (app, jobs, bus) = build_app();
    seed(
        &jobs,
        ID,
        JobStatus::Open,
        json!({ "description": "scope" }),
    )
    .await;
    let admin = user("emp-david", "platform-admin");
    let (status, body) = send(&app, &admin, "POST", &uri(), Some(ask())).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["event_published"], true, "{body}");

    let after = jobs.get_job(&job_id(ID)).await.unwrap().unwrap();
    let list = after.metadata[FLAGS_KEY].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["flagged_by"], "emp-david");
    assert_eq!(
        list[0]["station"], "build",
        "where the job's live step stood"
    );
    assert_eq!(list[0]["proposal"], "Revisit when w-4 runs builds.");
    assert_eq!(list[0]["id"], body["flag"]["id"]);
    assert_eq!(
        after.metadata["description"], "scope",
        "no other key is touched"
    );

    let raised = bus.events_by_kind(RAISED);
    assert_eq!(raised.len(), 1, "one jobs.flag.raised");
    assert_eq!(raised[0].payload["job_id"], ID);
    assert_eq!(raised[0].payload["flag"]["id"], body["flag"]["id"]);
}

// D2: question, context_md and proposal are each required, and a refused
// flag writes and publishes nothing.
#[tokio::test]
async fn a_flag_missing_its_proposal_is_refused_by_name_and_nothing_is_written() {
    let (app, jobs, bus) = build_app();
    seed(&jobs, ID, JobStatus::Open, json!({})).await;
    let admin = user("emp-david", "platform-admin");
    for missing in ["question", "context_md", "proposal"] {
        let mut req = ask();
        req.as_object_mut().unwrap().remove(missing);
        let (status, body) = send(&app, &admin, "POST", &uri(), Some(req)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(body["error"].as_str().unwrap().contains(missing), "{body}");
    }
    let after = jobs.get_job(&job_id(ID)).await.unwrap().unwrap();
    assert!(after.metadata.get(FLAGS_KEY).is_none(), "nothing written");
    assert!(bus.events_by_kind(RAISED).is_empty(), "nothing published");
}

#[tokio::test]
async fn a_finished_job_owes_no_decision() {
    let (app, jobs, _) = build_app();
    seed(&jobs, ID, JobStatus::Closed, json!({})).await;
    let (status, body) = send(
        &app,
        &user("emp-david", "platform-admin"),
        "POST",
        &uri(),
        Some(ask()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

// The list read: open flags by default, oldest first; every flag with
// open=false.
#[tokio::test]
async fn the_open_flags_are_listed_and_a_cleared_one_only_when_asked() {
    let (app, jobs, _) = build_app();
    let cleared = json!({
        "id": "f-old", "question": "Q0", "context_md": "c", "proposal": "p", "why": null,
        "flagged_by": "agent-claude", "at": "2026-12-07T10:00:00+00:00", "station": "build",
        "cleared_by": "emp-david", "cleared_at": "2026-12-07T11:00:00+00:00",
        "answer": {"kind": "approve"},
    });
    seed(
        &jobs,
        OTHER,
        JobStatus::Open,
        json!({ FLAGS_KEY: [cleared] }),
    )
    .await;
    seed(&jobs, ID, JobStatus::Open, json!({})).await;
    let admin = user("emp-david", "platform-admin");
    let (status, _) = send(&app, &admin, "POST", &uri(), Some(ask())).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, open) = send(&app, &admin, "GET", "/api/flags?open=true", None).await;
    assert_eq!(status, StatusCode::OK, "{open}");
    assert_eq!(open["count"], 1, "{open}");
    assert_eq!(open["flags"][0]["job_id"], ID);
    assert_eq!(open["flags"][0]["open"], true);

    let (_, every) = send(&app, &admin, "GET", "/api/flags?open=false", None).await;
    assert_eq!(every["count"], 2, "{every}");
    assert_eq!(every["flags"][0]["flag"]["id"], "f-old", "oldest first");
    assert_eq!(every["flags"][0]["open"], false);
}

// The other writers: PATCH refuses the key, a create refuses it, and the
// job PUT keeps the stored list over whatever its body holds.
#[tokio::test]
async fn no_other_writer_can_forge_or_erase_a_flag() {
    let (app, jobs, _) = build_app();
    seed(&jobs, ID, JobStatus::Open, json!({})).await;
    let admin = user("emp-david", "platform-admin");
    let (status, _) = send(&app, &admin, "POST", &uri(), Some(ask())).await;
    assert_eq!(status, StatusCode::CREATED);
    let stored = jobs.get_job(&job_id(ID)).await.unwrap().unwrap().metadata[FLAGS_KEY].clone();

    let (status, body) = send(
        &app,
        &admin,
        "PATCH",
        &format!("/api/jobs/{ID}/metadata"),
        Some(json!({ FLAGS_KEY: [] })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, mut read) = send(&app, &admin, "GET", &format!("/api/jobs/{ID}"), None).await;
    read["metadata"][FLAGS_KEY] = json!([]);
    let put = json!({
        "id": read["id"], "kind": read["kind"], "subject": read["subject"],
        "title": read["title"], "owner_id": read["owner_id"], "status": read["status"],
        "priority": read["priority"], "opened_on": read["opened_on"],
        "metadata": read["metadata"], "tags": read["tags"],
    });
    let (status, answer) = send(&app, &admin, "PUT", &format!("/api/jobs/{ID}"), Some(put)).await;
    assert!(status.is_success(), "{answer}");
    let after = jobs.get_job(&job_id(ID)).await.unwrap().unwrap();
    assert_eq!(
        after.metadata[FLAGS_KEY], stored,
        "the stored list wins over the body"
    );

    let mut forged = Job::new(
        "backlog-item",
        Subject::new("custom", "/it/backlog"),
        "A job born flagged",
        "emp-1",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 8).unwrap(),
    );
    forged.id = job_id(OTHER);
    forged.metadata = json!({ FLAGS_KEY: [{"id": "x", "flagged_by": "emp-david"}] });
    let (status, body) = send(
        &app,
        &admin,
        "POST",
        "/api/jobs",
        Some(serde_json::to_value(&forged).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        jobs.get_job(&forged.id).await.unwrap().is_none(),
        "refused before admission"
    );
}
