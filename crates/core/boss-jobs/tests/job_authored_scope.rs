//! The opt-in car detail can resolve authored evidence without widening job reads.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_clock_client::{ClockClient, ClockNow, FixedClockClient};
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::conditional_metadata::Command;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::regions::{CAR_KIND, GATE_RUN_KIND};
use boss_jobs::registry::{InMemoryWorkflows, StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{InMemoryJobs, JobsRepository, protocol_scope};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn store() -> InMemoryJobs {
    let workflows = Arc::new(InMemoryWorkflows::new());
    for (kind, schema) in [
        (
            GATE_RUN_KIND,
            json!({"type": "object", "immutable_fields": ["gate_submission"]}),
        ),
        (CAR_KIND, json!({"type": "object"})),
    ] {
        let mut spec = WorkflowSpec::platform_seed(
            kind,
            "Fixture",
            "platform",
            vec!["custom".into()],
            vec![StepSpec {
                title: "Done".into(),
                kind: "outcome".into(),
                ready_when: "false".into(),
                terminal: Some(Terminal {
                    outcome: "completed".into(),
                }),
                metadata_defaults: json!({"outcome_kind": "completed"}),
                ..Default::default()
            }],
        );
        spec.metadata_schema = schema;
        workflows.seed(spec).unwrap();
    }
    InMemoryJobs::new().with_workflows(workflows)
}

#[tokio::test]
async fn car_detail_resolves_authored_scope_only_with_access_to_the_gate() {
    let now = "2026-12-10T11:00:00Z"
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();
    let jobs = Arc::new(store());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy = FakePolicyClient::builder()
        .allow("operator", Action::Read, Resource::job(), Scope::All)
        .allow("owner", Action::Read, Resource::job(), Scope::Self_)
        .build();
    let clock: Arc<dyn ClockClient> = Arc::new(FixedClockClient::new(ClockNow {
        now,
        simulated: true,
        epoch_start: None,
        epoch_end: None,
        paused: false,
        restart_in_progress: false,
        warp_factor: None,
    }));
    let app = router(JobsApiState::minimal(
        jobs.clone(),
        bus,
        publisher,
        Arc::new(policy),
        clock,
    ));

    let head = "a".repeat(40);
    let base = "b".repeat(40);
    let branch = "feat/scope";
    let receipt = json!({"head": head, "verdict": "green"});
    let mut gate = Job::new(
        GATE_RUN_KIND,
        Subject::new("custom", "gate"),
        "Gate",
        "emp-gate",
        Priority::Standard,
        now.date_naive(),
    );
    let submission = json!({
        "contract_version": 1,
        "command": "86cd8800-3ef4-4a71-9965-127433573d08",
        "submitted_by": "emp-gate",
        "supervisor": "automation:train-conductor",
        "intent": {
            "contract_version": 1, "packet": gate.id.to_string(), "namespace": "fixture",
            "name": "fixture", "head": head, "mode": "full", "file_id": "fixture",
            "sha256": "c".repeat(64), "size_bytes": 1
        },
        "source": {"branch": branch, "sha": head, (protocol_scope::OBSERVATION): {
            "version": 1, "basis": "authored-platform-workflow-diff",
            "state": "observed", "base": base, "head": head,
            "changes": [{"before": null, "after": {
                "path": "infra/platform/workflows/secret-gate-fixture.toml",
                "kind": "secret-gate-fixture", "owner": "engineering",
                "content_sha256": "d".repeat(64)
            }}]
        }}
    });
    gate.status = JobStatus::Open;
    gate.metadata = json!({"branch": branch, "sha": head});
    jobs.create_job_at(&gate, now, &[]).await.unwrap();
    let command: Command = serde_json::from_value(json!({
        "contract_version": 2,
        "idempotency_key": submission["command"],
        "expected": {"gate_submission": {"present": false}},
        "patch": {"gate_submission": submission},
        "immutable_keys": ["gate_submission"]
    }))
    .unwrap();
    let stamp = EventStamp::new("jobs", ActorId::human("emp-gate"));
    jobs.conditional_job_metadata_at(&gate.id, &command, None, &stamp)
        .await
        .unwrap();
    let mut verdict = Step::new(gate.id, "task", "Record verdict", 0);
    verdict.spec_slug = Some("record-verdict".into());
    verdict.status = StepStatus::Completed;
    verdict.metadata = json!({"verdict": "green", "receipt": receipt});
    jobs.add_step_at(&verdict, now, &[]).await.unwrap();
    let gate = jobs
        .close_job_at(
            &gate.id,
            now.date_naive(),
            &Default::default(),
            &stamp,
            &|_| Vec::new(),
        )
        .await
        .unwrap()
        .unwrap();

    let mut car = Job::new(
        CAR_KIND,
        Subject::new("custom", "car"),
        "Car",
        "emp-car",
        Priority::Standard,
        now.date_naive(),
    );
    car.status = JobStatus::Open;
    car.metadata = json!({
        "branch": branch, "regate_receipt": receipt,
        (protocol_scope::SOURCE): protocol_scope::source(&gate.id.to_string(), &gate.metadata, &head),
    });
    jobs.create_job_at(&car, now, &[]).await.unwrap();

    for (role, suffix, expected) in [
        ("operator", "", Value::Null),
        (
            "operator",
            "?include_authored_workflow_scope=true",
            json!("observed"),
        ),
        (
            "owner",
            "?include_authored_workflow_scope=true",
            json!("unknown"),
        ),
    ] {
        let user = json!({
            "id": "emp-car", "role": role, "access_tier": "user",
            "territory_account_ids": [], "direct_report_ids": [], "department": null,
        });
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/api/jobs/{}{suffix}", car.id))
                    .header("x-boss-user", user.to_string())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let scope = &body["authored_workflow_scope"];
        assert_eq!(scope["state"], expected, "{body}");
        if suffix.is_empty() {
            assert!(body.get("authored_workflow_scope").is_none(), "{body}");
        } else if expected == "observed" {
            assert_eq!(scope["changes"][0]["after"]["kind"], "secret-gate-fixture");
        } else {
            assert!(scope.get("changes").is_none(), "{body}");
        }
    }
}
