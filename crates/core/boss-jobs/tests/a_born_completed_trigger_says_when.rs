//! A trigger born `Completed` at admission records when and who.
//!
//! Measured 2026-09-28 on gate-run 6d5d85fb (backlog 4d088a7e): its
//! `launched` trigger step read `status completed` with `completed_on`
//! set and `completed_at` null. Every other completion path stamps both
//! (c17871fe); the admission path resolved the firing trigger in
//! `registry::resolve_triggers`, which only has the day, and nothing
//! stamped the instant — so a reader asking "when did this packet's
//! first step finish" got a date, and the yard fell back to guessing.
//!
//! Run through the create handler with the REAL platform bundle's
//! `gate-run` row, the shape the incident had.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::job::StepStatus;
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{WorkflowRegistry, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope, SimBypassPolicyClient};
use boss_testing::RecordingEventBus;
use serde_json::json;
use tower::ServiceExt;

fn admitting_header(id: &str, role: &str) -> String {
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

#[tokio::test]
async fn the_opening_trigger_records_the_operator() {
    assert_opening_trigger(
        "emp-operator",
        "platform-admin",
        ActorId::Human("emp-operator".into()),
        false,
    )
    .await;
}

#[tokio::test]
async fn the_opening_trigger_records_the_dispatch_rule() {
    assert_opening_trigger(
        "rule:launch-gate",
        "platform-admin",
        ActorId::Automation("rule:launch-gate".into()),
        false,
    )
    .await;
}

#[tokio::test]
async fn the_opening_trigger_records_the_simulation_signer() {
    assert_opening_trigger(
        "automation:sim",
        "system-sim",
        ActorId::Automation("sim".into()),
        true,
    )
    .await;
}

async fn assert_opening_trigger(id: &str, role: &str, expected: ActorId, simulated: bool) {
    let spec = load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "gate-run")
        .expect("the bundle ships gate-run");
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(spec).expect("spec seeds");
    let jobs = Arc::new(InMemoryJobs::new());
    let kind_registry: Arc<dyn WorkflowRegistry> = kinds;
    let policy = SimBypassPolicyClient::wrap(
        Arc::new(
            FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    Action::Create,
                    Resource::job(),
                    Scope::All,
                )
                .build(),
        ),
        simulated,
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kind_registry),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    let app = router(state);

    let body = json!({
        "kind": "gate-run",
        "status": "open",
        "title": "Gate fix/x",
        "owner_id": "emp-david",
        "priority": "standard",
        "opened_on": "2026-09-28",
        "tags": [],
        "subject": { "subject_kind": "custom", "id": "boss-platform" },
        "metadata": { "branch": "fix/x" },
    });
    let resp = boss_core::sim_origin::with_sim_chain(
        simulated,
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", admitting_header(id, role))
                .body(Body::from(body.to_string()))
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        status,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&bytes)
    );

    let (stored, _) = jobs.list_jobs(&Default::default(), 10, 0).await.unwrap();
    let job = stored.first().expect("job stored");
    let steps = jobs.list_steps(&job.id).await.unwrap();
    let launched = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("launched"))
        .expect("the launched trigger materialized");
    assert_eq!(launched.status, StepStatus::Completed);
    assert!(
        launched.completed_on.is_some(),
        "the day was always stamped"
    );
    let at = launched
        .completed_at
        .expect("a trigger born completed carries the instant it completed");
    assert_eq!(
        Some(at.date_naive()),
        launched.completed_on,
        "the instant and the day are one reading of one clock"
    );
    assert_eq!(launched.completed_by.as_ref(), Some(&expected));

    let events = jobs.recorded_events();
    let job_event = events
        .iter()
        .find(|e| e.kind == JOB_CREATED)
        .expect("admission recorded");
    let trigger_event = events
        .iter()
        .find(|e| e.kind == STEP_CREATED && e.payload["spec_slug"] == "launched")
        .expect("the launched trigger recorded");
    assert_eq!(trigger_event.payload["completed_by"], json!(expected));
    assert_eq!(trigger_event.payload["completed_at"], json!(at));
    assert_eq!(
        trigger_event.payload["completed_on"],
        json!(launched.completed_on)
    );
    assert_eq!(trigger_event.payload["_actor"], json!(expected));
    assert_eq!(job_event.payload["_actor"], json!(expected));
    assert_eq!(trigger_event.payload["_simulated"], simulated);

    // A step that is NOT born completed gains no stamp.
    let verdict = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("record-verdict"))
        .expect("the verdict step materialized");
    assert_eq!(verdict.completed_at, None);
    assert_eq!(verdict.completed_by, None);
}
