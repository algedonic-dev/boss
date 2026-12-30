//! Shared router and flag setup for both answer-door adapters.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::JobsRepository;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_policy_client::{AccessTier, Action, Resource, Scope, User};
use boss_policy_client::{FakePolicyClient, PolicyClient};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

pub(crate) const ID: &str = "00000000-0000-4000-8000-0000000f1a3a";

/// The people roster: David is the one active employee.
struct Roster;

#[async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(if role == "platform-admin" {
            vec!["emp-david".into()]
        } else {
            Vec::new()
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-david")
    }
}

pub(crate) fn user(id: &str) -> User {
    User {
        id: id.to_string(),
        role: "platform-admin".to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: Some("it".into()),
    }
}

pub(crate) fn app_with<R: JobsRepository + 'static>(
    jobs: Arc<R>,
    bus: Arc<RecordingEventBus>,
) -> Router {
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
    let mut state = JobsApiState::minimal(
        jobs,
        bus,
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    );
    state.roster = Some(Arc::new(Roster));
    router(state)
}

pub(crate) async fn send(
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

pub(crate) fn job_id() -> JobId {
    JobId::from_uuid(Uuid::parse_str(ID).unwrap())
}

/// An open job with a live build step, flagged by the agent that holds
/// it. Answers the flag's id.
pub(crate) async fn flagged<R: JobsRepository>(app: &Router, jobs: &Arc<R>) -> String {
    let job = Job {
        id: job_id(),
        status: JobStatus::Open,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "A job that owes a person a decision",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    let mut build = Step::new(job.id, "task", "Build the change", 0);
    build.spec_slug = Some("build".into());
    build.status = StepStatus::Active;
    build.assignee_id = Some("agent-claude".into());
    build.metadata = json!({ "at": "build" });
    jobs.add_step(&build).await.unwrap();
    let (status, body) = send(
        app,
        &user("agent-claude"),
        "POST",
        &format!("/api/jobs/{ID}/flags"),
        Some(json!({
            "question": "Prune audit_log past 90 days?",
            "context_md": "28.2 GiB, never pruned since 2026-09-16.",
            "proposal": "Keep 90 days, archive the rest to the forge.",
            "why": "a retention policy is the operator's",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["flag"]["id"].as_str().unwrap().to_string()
}

pub(crate) fn answer_uri(flag: &str) -> String {
    format!("/api/jobs/{ID}/flags/{flag}/answer")
}
