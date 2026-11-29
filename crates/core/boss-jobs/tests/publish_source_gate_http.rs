//! Exact-source publish evidence uses the same bounded list for the
//! measured SHA and the positive control (design 9370a31d).

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_clock_client::{ClockClient, ClockNow, FixedClockClient};
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::partition::Partition;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::publish_source_gate::{
    SameDoorControl, SourceGateState, SourceMainGate, observe_source_gate,
};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, FakePolicyClient, Resource, Scope, User};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const HEAD: &str = "1d371be53b8cccb1a001d07b8b376dadfcb6a1c9";
const OTHER_HEAD: &str = "1111111111111111111111111111111111111111";
const FAILURE: &str =
    "test: routing_tests::a_readings_template_keeps_its_literal_suffix_in_the_route_probe";

fn observed_at() -> DateTime<Utc> {
    "2026-11-19T15:00:00Z".parse().unwrap()
}

async fn add_gate(
    jobs: &InMemoryJobs,
    sha: &str,
    kind: &str,
    branch: &str,
    partition: Partition,
) -> (Job, Step, String) {
    let verdict = if sha == HEAD && partition == Partition::Real {
        "failed"
    } else {
        "green"
    };
    let job = Job {
        status: JobStatus::Closed,
        opened_at: Some("2026-11-19T04:11:21Z".parse().unwrap()),
        partition,
        metadata: json!({"branch": branch, "sha": sha, "main_gate": true}),
        ..Job::new(
            kind,
            Subject::new("system", "main"),
            "Source gate",
            "emp-owner",
            Priority::Standard,
            observed_at().date_naive(),
        )
    };
    let receipt = json!({
        "head": sha, "mode": "full", "scope": "", "data_only": false, "dirty": false,
        "verdict": verdict, "checks": [{"name": "test", "result": "fail"}], "fails": [FAILURE]
    })
    .to_string();
    let step = Step {
        spec_slug: Some("record-verdict".into()),
        status: StepStatus::Completed,
        metadata: json!({"verdict": verdict, "receipt": receipt}),
        ..Step::new(job.id, "task", "Record the receipt", 1)
    };
    jobs.create_job_at(&job, job.opened_at.unwrap(), &[])
        .await
        .unwrap();
    jobs.add_step(&step).await.unwrap();
    (job, step, receipt)
}

fn app(jobs: Arc<InMemoryJobs>) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone(), "jobs");
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("reader", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let clock: Arc<dyn ClockClient> = Arc::new(FixedClockClient::new(ClockNow {
        now: observed_at(),
        simulated: false,
        epoch_start: None,
        epoch_end: None,
        paused: false,
        restart_in_progress: false,
        warp_factor: None,
    }));
    router(JobsApiState::minimal(jobs, bus, publisher, policy, clock))
}

async fn list(app: &Router, source: &SourceMainGate, role: &str) -> Value {
    let user = User {
        id: "emp-reader".into(),
        role: role.into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    };
    let url = reqwest::Client::new()
        .get("http://localhost/api/jobs")
        .query(&source.list_query())
        .build()
        .unwrap()
        .url()
        .to_owned();
    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/api/jobs?{}", url.query().unwrap()))
                .header("x-boss-user", serde_json::to_string(&user).unwrap())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn exact_source_query_delivers_the_authoritative_verdict_step() {
    let jobs = Arc::new(InMemoryJobs::new());
    let (gate, step, receipt) = add_gate(&jobs, HEAD, "gate-run", "main", Partition::Real).await;
    add_gate(&jobs, OTHER_HEAD, "gate-run", "main", Partition::Real).await;
    add_gate(&jobs, HEAD, "gate-run", "main", Partition::Simulated).await;
    add_gate(&jobs, HEAD, "gate-run", "train/other", Partition::Real).await;
    add_gate(&jobs, HEAD, "other-kind", "main", Partition::Real).await;
    let source = SourceMainGate::new("origin/main", HEAD).unwrap();
    let page = list(&app(jobs), &source, "reader").await;
    assert_eq!(page["total"], 1);
    let observation = observe_source_gate(&source, Ok(&page), None, observed_at());
    assert_eq!(observation.state(), SourceGateState::Failed);
    let observation = serde_json::to_value(observation).unwrap();
    assert_eq!(observation["gate_run"], json!(gate.id));
    assert_eq!(observation["verdict_step"], json!(step.id));
    assert_eq!(
        observation["receipt_sha256"],
        boss_core::evidence::sha256_hex(receipt.as_bytes())
    );
    assert_eq!(observation["named_failures"], json!([FAILURE, "test"]));
}

#[tokio::test]
async fn an_empty_query_requires_a_known_gate_read_by_the_same_identity() {
    let jobs = Arc::new(InMemoryJobs::new());
    let (gate, _, _) = add_gate(&jobs, HEAD, "gate-run", "main", Partition::Real).await;
    let app = app(jobs);
    let source = SourceMainGate::new("origin/main", OTHER_HEAD).unwrap();
    let control = SourceMainGate::new("origin/main", HEAD).unwrap();

    for (role, expected) in [
        ("reader", SourceGateState::Missing),
        ("denied", SourceGateState::Unreadable),
    ] {
        let page = list(&app, &source, role).await;
        let control_page = list(&app, &control, role).await;
        assert_eq!(page["total"], 0);
        let observed = observe_source_gate(
            &source,
            Ok(&page),
            Some(SameDoorControl {
                source: &control,
                page: &control_page,
                known_gate: *gate.id.inner().as_uuid(),
            }),
            observed_at(),
        );
        assert_eq!(observed.state(), expected, "reading as {role}");
    }
}

#[tokio::test]
async fn a_capped_exact_source_cohort_is_unreadable() {
    let jobs = Arc::new(InMemoryJobs::new());
    let bound = boss_jobs::publish_source_gate::COHORT_LIMIT;
    for _ in 0..=bound {
        add_gate(&jobs, HEAD, "gate-run", "main", Partition::Real).await;
    }
    let source = SourceMainGate::new("origin/main", HEAD).unwrap();
    let page = list(&app(jobs), &source, "reader").await;
    assert_eq!(page["total"], bound + 1);
    assert_eq!(page["data"].as_array().unwrap().len(), bound);
    let observed = observe_source_gate(&source, Ok(&page), None, observed_at());
    assert_eq!(observed.state(), SourceGateState::Unreadable);
}

#[tokio::test]
async fn the_wire_reader_observes_an_exact_failure_and_controls_absence_as_the_same_viewer() {
    use boss_core::machine_token::Client;
    use boss_jobs::publish_source_gate::read_source_gate;

    let jobs = Arc::new(InMemoryJobs::new());
    let (gate, step, receipt) = add_gate(&jobs, HEAD, "gate-run", "main", Partition::Real).await;
    add_gate(&jobs, OTHER_HEAD, "gate-run", "main", Partition::Simulated).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app(jobs)).await.unwrap() });
    let http = Client::unstamped(reqwest::Client::builder()).unwrap();
    let mut viewer = User {
        id: "emp-reader".into(),
        role: "reader".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    };
    let known = SourceMainGate::new("origin/main", HEAD).unwrap();
    let missing = SourceMainGate::new("origin/main", OTHER_HEAD).unwrap();
    let control = Some((&known, *gate.id.inner().as_uuid()));

    let observed = read_source_gate(&http, &base, &viewer, &known, None, observed_at()).await;
    assert_eq!(observed.state(), SourceGateState::Failed);
    let qualification = serde_json::to_value(observed.into_approval_evidence()).unwrap();
    assert_eq!(qualification["source_gate_check"], "known_failure");
    let observed = &qualification["source_gate"];
    assert_eq!(observed["verdict_step"], json!(step.id));
    assert_eq!(
        observed["receipt_sha256"],
        boss_core::evidence::sha256_hex(receipt.as_bytes())
    );
    assert_eq!(observed["named_failures"], json!([FAILURE, "test"]));

    let observed = read_source_gate(&http, &base, &viewer, &missing, control, observed_at()).await;
    assert_eq!(observed.state(), SourceGateState::Missing);
    let qualification = serde_json::to_value(observed.into_approval_evidence()).unwrap();
    assert_eq!(qualification["source_gate_check"], "no_known_failure");
    assert_eq!(qualification["source_gate"]["state"], "missing");
    viewer.role = "denied".into();
    let observed = read_source_gate(&http, &base, &viewer, &missing, control, observed_at()).await;
    assert_eq!(observed.state(), SourceGateState::Unreadable);
    let qualification = serde_json::to_value(observed.into_approval_evidence()).unwrap();
    assert_eq!(qualification["source_gate_check"], "unavailable");
    assert_eq!(qualification["source_gate"]["state"], "unreadable");
    server.abort();
}

#[tokio::test]
async fn unavailable_http_evidence_is_not_an_empty_cohort() {
    use boss_core::machine_token::Client;
    use boss_jobs::publish_source_gate::read_source_gate;

    for (status, body, error) in [
        (
            StatusCode::FORBIDDEN,
            "denial body".into(),
            "HTTP 403 Forbidden",
        ),
        (
            StatusCode::OK,
            "not JSON".into(),
            "gate list response is not JSON",
        ),
        (
            StatusCode::OK,
            "x".repeat(4 * 1024 * 1024 + 1),
            "gate list response exceeds byte bound",
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/api/jobs",
            axum::routing::get(move || async move { (status, body) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Client::unstamped(reqwest::Client::builder()).unwrap();
        let viewer = User {
            id: "emp-reader".into(),
            role: "reader".into(),
            access_tier: AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        };
        let known = SourceMainGate::new("origin/main", HEAD).unwrap();
        let observed = read_source_gate(&http, &base, &viewer, &known, None, observed_at()).await;
        assert_eq!(observed.state(), SourceGateState::Unreadable);
        assert_eq!(serde_json::to_value(observed).unwrap()["read_error"], error);
        server.abort();
    }
}
