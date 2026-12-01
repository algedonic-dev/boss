//! A `date` field is a calendar date, judged where a step completes
//! (backlog e46bd3e4).
//!
//! Until 2026-11-30 the check was "any ten characters", so a person who
//! typed 11/10/2026 completed the step. The completion is immutable and a
//! fact projection reading that field posted nothing, so the mistype was
//! found by a rebuild rather than by the person who could still fix it.
//! A step stored before the check is READ as it stands: the judgement
//! belongs to the act of completing, never to a finished step.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{
    Job, JobId, JobStatus, Priority, Step, StepField, StepId, StepStatus, Subject,
};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, FakePolicyClient, Resource, Scope, User};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use tower::ServiceExt;
use uuid::Uuid;

fn operator() -> User {
    User {
        id: "emp-op".to_string(),
        role: "platform-admin".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

/// An open packet with one step declaring `received_on` as a required
/// date, stored in `status` holding `received_on`.
async fn seed(status: StepStatus, received_on: &str) -> (Router, Arc<InMemoryJobs>, Step) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy = FakePolicyClient::builder()
        .allow(
            "platform-admin",
            Action::Update,
            Resource::step(),
            Scope::All,
        )
        .allow(
            "platform-admin",
            Action::Update,
            Resource::job(),
            Scope::All,
        )
        .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
        .build();
    let state = JobsApiState::minimal(
        jobs.clone(),
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        Arc::new(policy),
        Arc::new(boss_clock_client::WallClockClient),
    );
    let job = Job {
        id: JobId::from_uuid(Uuid::new_v4()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "incident",
            Subject::new("custom", "bosspipeline"),
            "Money arrived",
            "emp-op",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 30).expect("a real date"),
        )
    };
    jobs.create_job(&job).await.expect("create job");
    let field: StepField = serde_json::from_value(serde_json::json!({
        "name": "received_on", "field_type": "date", "required": true
    }))
    .expect("field");
    let step = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some("record".into()),
        assignee_id: Some("emp-op".into()),
        status,
        completed_on: match status {
            StepStatus::Completed => NaiveDate::from_ymd_opt(2026, 11, 10),
            _ => None,
        },
        fields: vec![field],
        metadata: serde_json::json!({ "received_on": received_on }),
        ..Step::new(job.id, "task", "Record the date", 1)
    };
    jobs.add_step(&step).await.expect("add step");
    // A sibling still open, so the packet does not close under the write.
    jobs.add_step(&Step {
        status: StepStatus::Active,
        assignee_id: Some("emp-op".into()),
        ..Step::new(job.id, "task", "Read it back", 2)
    })
    .await
    .expect("add sibling");
    (router(state), jobs, step)
}

async fn put(app: &Router, step: &Step, body: serde_json::Value) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/jobs/{}/steps/{}", step.job_id, step.id))
                .header("content-type", "application/json")
                .header(
                    "x-boss-user",
                    serde_json::to_string(&operator()).expect("user json"),
                )
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn stored(jobs: &InMemoryJobs, step: &Step) -> Step {
    jobs.get_step(&step.id)
        .await
        .expect("read step")
        .expect("the step is stored")
}

#[tokio::test]
async fn a_mistyped_date_is_refused_by_name_where_the_step_completes() {
    for mistyped in ["11/10/2026", "2026-02-30", "10 Nov '26"] {
        assert_eq!(mistyped.len(), 10, "the old check passed ten bytes");
        let (app, jobs, step) = seed(StepStatus::Active, mistyped).await;
        let (status, body) = put(&app, &step, serde_json::json!({"status": "completed"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{mistyped}: {body}");
        assert!(
            body.contains("received_on") && body.contains(mistyped) && body.contains("YYYY-MM-DD"),
            "the refusal names the field, the value and the form: {body}"
        );
        assert_eq!(stored(&jobs, &step).await.status, StepStatus::Active);
    }
}

#[tokio::test]
async fn a_real_date_completes_the_step() {
    let (app, jobs, step) = seed(StepStatus::Active, "2026-11-10").await;
    let (status, body) = put(&app, &step, serde_json::json!({"status": "completed"})).await;
    assert!(status.is_success(), "{status}: {body}");
    assert_eq!(stored(&jobs, &step).await.status, StepStatus::Completed);
}

/// The re-send a JetStream redelivery makes settles the packet and judges
/// nothing, every other write to a finished step is refused before its
/// metadata is judged, and the packet's later steps go on.
#[tokio::test]
async fn a_step_that_completed_under_the_loose_check_is_read_not_refused() {
    let (app, jobs, step) = seed(StepStatus::Completed, "11/10/2026").await;

    let (status, body) = put(&app, &step, serde_json::json!({"status": "completed"})).await;
    assert!(status.is_success(), "the re-send: {status}: {body}");

    let sibling = jobs
        .list_steps(&step.job_id)
        .await
        .expect("read the packet's steps")
        .into_iter()
        .find(|s| s.id != step.id)
        .expect("the sibling");
    let (status, body) = put(&app, &sibling, serde_json::json!({"status": "completed"})).await;
    assert!(status.is_success(), "the next step: {status}: {body}");

    let after = stored(&jobs, &step).await;
    assert_eq!(after.status, StepStatus::Completed);
    assert_eq!(after.metadata["received_on"], "11/10/2026");
}
