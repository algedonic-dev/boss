//! Layer 4: the jobs API's completion door judges `agent-run`'s
//! evidence-only contract on the SHIPPED row, through the real router
//! (backlog dd49f300, design a0951d90 Q1; review a4bd0c01 finding F1).
//!
//! THE GAP. Car a4bd0c01 declared `completion_contract =
//! "agent-run-evidence-acceptance-v1"` on the agent-run row's `building`
//! step and its `evidence-recorded` terminal, and the API registers the
//! adapter for that name in `JobsApiState::contracts_in_force`. Its review
//! (run 3744ef94) measured that deleting the registration left every
//! evidence test green, because the only tests read the row's TOML. Lost,
//! it fails in the worst place: `completion_contract::validate` refuses a
//! declared contract it has no adapter for, so on the publish of the held
//! agent-run version EVERY `building` completion would be refused
//! ("completion contract adapter unavailable") — every agent run stopped
//! at the door, the evidence-only refusal included only by accident.
//!
//! THE PIN, as the review asked for it: on the bundled row, an ordinary
//! delivered completion succeeds, while an evidence-only result and a
//! hand completion of the terminal are each refused by THIS contract,
//! named by its own refusal text rather than by any 409. The terminal is
//! reached here the way only the future jobs-service acceptance
//! transaction may reach it (a write straight into the repository), so the
//! test shows a caller presenting a receipt-shaped object is still refused.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{JobId, StepStatus};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::agent_runs::evidence_only::{EVIDENCE_RESULT, EVIDENCE_TERMINAL};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// The contract's own refusal, as `EvidenceAcceptance::validate` words
/// it. A refusal that does not carry it is some other door's 409 — the
/// "adapter unavailable" one above all — and pins nothing.
const CONTRACT_REFUSAL: &str =
    "evidence-only completion requires the jobs-service receipt acceptance transaction";

#[path = "support/delivery_evidence_fixture.rs"]
mod delivery_evidence_fixture;
use delivery_evidence_fixture::{admit_delivery_fixture, delivery_job};

async fn delivery_read(app: &axum::Router, run_id: JobId) -> serde_json::Value {
    boss_testing::TestRequest::get(format!("/api/agent-runs/{run_id}/delivery-evidence"))
        .header("x-boss-user", admin_header())
        .send(app)
        .await
        .assert_status(StatusCode::OK)
        .assert_json()
}

#[tokio::test]
async fn delivery_evidence_is_absent_only_after_the_sources_answer() {
    use serde_json::json;

    let (app, jobs) = app();
    let run = delivery_job(
        "agent-run",
        json!({"profile": "builder", "report": "measured"}),
    );
    admit_delivery_fixture(jobs.as_ref(), &run).await;

    let read = delivery_read(&app, run.id).await;
    assert_eq!(read["evidence"], "absent");
    assert_eq!(read["sources"]["cars"]["count"], 0);
    assert_eq!(read["sources"]["car_history"]["count"], 0);
    assert_eq!(read["sources"]["gate_runs"]["count"], 0);
    assert_eq!(read["sources"]["run_receipt"]["count"], 0);
    assert_eq!(read["unread"], json!([]));
    assert_eq!(
        jobs.get_job(&run.id).await.unwrap().unwrap().metadata,
        run.metadata
    );
}

#[tokio::test]
async fn delivery_evidence_names_the_exact_run_in_open_and_closed_delivery_records() {
    use boss_core::job::JobStatus;
    use serde_json::json;

    let (app, jobs) = app();
    let run = delivery_job("agent-run", json!({"profile": "builder"}));
    jobs.create_job(&run).await.expect("open builder run");
    let mut car = delivery_job("ship-a-change", json!({"agent_run": run.id.to_string()}));
    car.status = JobStatus::Closed;
    jobs.create_job(&car).await.expect("closed car");
    let gate = delivery_job("gate-run", json!({"agent_run": run.id.to_string()}));
    jobs.create_job(&gate).await.expect("open gate");
    let unrelated = delivery_job("gate-run", json!({"agent_run": run.id.to_string()[..8]}));
    jobs.create_job(&unrelated).await.expect("unrelated gate");

    let read = delivery_read(&app, run.id).await;
    assert_eq!(read["evidence"], "present");
    assert_eq!(read["sources"]["cars"]["count"], 1);
    assert_eq!(read["sources"]["gate_runs"]["count"], 1);
}

#[tokio::test]
async fn delivery_evidence_survives_a_repair_changing_the_current_builder() {
    use serde_json::json;

    let (app, jobs) = app();
    let run = delivery_job("agent-run", json!({"profile": "builder"}));
    admit_delivery_fixture(jobs.as_ref(), &run).await;
    let mut car = delivery_job("ship-a-change", json!({"agent_run": run.id.to_string()}));
    admit_delivery_fixture(jobs.as_ref(), &car).await;
    car.metadata["agent_run"] = json!(uuid::Uuid::new_v4());
    jobs.update_job(&car)
        .await
        .expect("current builder changed");

    let read = delivery_read(&app, run.id).await;
    assert_eq!(read["evidence"], "present");
    assert_eq!(read["sources"]["cars"]["count"], 0);
    assert_eq!(read["sources"]["car_history"]["count"], 1);
}

#[tokio::test]
async fn delivery_evidence_reports_an_unread_source_even_when_another_source_matches() {
    use serde_json::json;

    let (app, jobs) = app();
    let run = delivery_job("agent-run", json!({"profile": "builder"}));
    admit_delivery_fixture(jobs.as_ref(), &run).await;
    jobs.fail_jobs_list("gate-run", 0);

    let unread = delivery_read(&app, run.id).await;
    assert_eq!(unread["evidence"], "unread");
    assert_eq!(unread["unread"], json!(["gate_runs"]));
    assert_eq!(
        unread["sources"]["gate_runs"]["count"],
        serde_json::Value::Null
    );

    let car = delivery_job("ship-a-change", json!({"agent_run": run.id.to_string()}));
    jobs.create_job(&car).await.expect("matching car");
    let present = delivery_read(&app, run.id).await;
    assert_eq!(present["evidence"], "present");
    assert_eq!(present["unread"], unread["unread"]);
}

#[tokio::test]
async fn delivery_evidence_requires_an_authenticated_global_packet_reader() {
    use serde_json::json;

    let (app, jobs) = app();
    let run = delivery_job("agent-run", json!({"profile": "builder"}));
    jobs.create_job(&run).await.expect("open builder run");
    let path = format!("/api/agent-runs/{}/delivery-evidence", run.id);
    boss_testing::TestRequest::get(path.clone())
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
    for role in ["unlisted-role", "scoped-reader"] {
        boss_testing::TestRequest::get(path.clone())
            .header(
                "x-boss-user",
                admin_header().replace("platform-admin", role),
            )
            .send(&app)
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn delivery_evidence_requires_retained_history_and_a_verified_head() {
    use serde_json::json;

    let (app, jobs) = app();
    let mut run = delivery_job(
        "agent-run",
        json!({"profile": "builder", "branch": "fix/example"}),
    );
    jobs.create_job(&run)
        .await
        .expect("open builder without retained admission");
    let read = delivery_read(&app, run.id).await;
    assert_eq!(read["evidence"], "unread");
    assert_eq!(read["unread"], json!(["car_history"]));
    assert_eq!(read["sources"]["run_receipt"]["count"], 0);

    run.metadata["tenant_receipt"] = json!({"branch": "fix/example", "sha": "e".repeat(40)});
    jobs.update_job(&run)
        .await
        .expect("retain the tenant check");
    let read = delivery_read(&app, run.id).await;
    assert_eq!(read["evidence"], "unread");
    assert_eq!(read["unread"], json!(["car_history", "run_receipt"]));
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
    serde_json::json!({
        "id": "emp-bootstrap-admin",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

/// The router over the REAL platform bundle, and the repository behind
/// it: a fixture copy of the row would keep passing while the shipped
/// row's declaration and the API's registration drifted apart.
fn app() -> (axum::Router, Arc<InMemoryJobs>) {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let jobs = Arc::new(InMemoryJobs::new());
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow("scoped-reader", Action::Read, Resource::job(), Scope::Self_)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs)
}

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let resp = app.clone().oneshot(req).await.expect("router responds");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, json)
}

async fn read(app: &axum::Router, job_id: &str) -> serde_json::Value {
    let (status, body) = send(
        app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/jobs/{job_id}"))
            .header("x-boss-user", admin_header())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "read failed: {body}");
    body
}

fn step_of<'a>(job: &'a serde_json::Value, slug: &str) -> &'a serde_json::Value {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["spec_slug"] == slug)
        .unwrap_or_else(|| panic!("no step `{slug}` on the packet: {job:#?}"))
}

/// Complete a step: `extra`'s keys through the merge door, then the
/// status alone through the PUT (backlog e39a9d2a).
async fn try_complete(
    app: &axum::Router,
    job_id: &str,
    slug: &str,
    extra: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let job = read(app, job_id).await;
    let step_id = step_of(&job, slug)["id"]
        .as_str()
        .expect("step id")
        .to_owned();
    if extra.as_object().is_some_and(|keys| !keys.is_empty()) {
        let (status, body) = send(
            app,
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/jobs/{job_id}/steps/{step_id}/metadata"))
                .header("content-type", "application/json")
                .header("x-boss-user", admin_header())
                .body(Body::from(extra.to_string()))
                .unwrap(),
        )
        .await;
        if !status.is_success() {
            return (status, body);
        }
    }
    send(
        app,
        Request::builder()
            .method("PUT")
            .uri(format!("/api/jobs/{job_id}/steps/{step_id}"))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({ "status": "completed" }).to_string(),
            ))
            .unwrap(),
    )
    .await
}

/// A run on the bundled row, through the create door, with `claimed`
/// and `briefed` done as `boss dispatch` leaves them: `building` ready.
async fn a_run_at_building(app: &axum::Router) -> String {
    let body = serde_json::json!({
        "kind": "agent-run",
        "subject": { "subject_kind": "custom", "id": "bosspipeline" },
        "title": "A run whose building step is judged at the door",
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        "metadata": {
            "packet": "dd49f300-04b9-4a5f-8a88-4aec78cd726e",
            "step": "build",
            "agent": "agent-claude-b",
            "model": "opus-5-5",
            "budget_usd": 5.0,
            "effort": "high",
        },
        "tags": [],
    })
    .to_string();
    let (status, job) = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/jobs")
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    let id = job["id"].as_str().expect("job id").to_string();
    for (slug, extra) in [
        ("claimed", serde_json::json!({})),
        ("briefed", serde_json::json!({ "prompt_bytes": "1024" })),
    ] {
        let (status, body) = try_complete(app, &id, slug, extra).await;
        assert!(status.is_success(), "`{slug}` failed {status}: {body}");
    }
    let run = read(app, &id).await;
    assert_eq!(step_of(&run, "building")["status"], "ready", "{run:#?}");
    id
}

/// THE CONTROL THAT CATCHES A LOST REGISTRATION. A run that ships no car
/// delivers through the ordinary door. Without the adapter registered,
/// this is the completion that is refused — and with it every one.
#[tokio::test]
async fn an_ordinary_delivered_building_completes_on_the_bundled_row() {
    let (app, _) = app();
    let id = a_run_at_building(&app).await;

    let (status, body) = try_complete(
        &app,
        &id,
        "building",
        serde_json::json!({ "result": "delivered" }),
    )
    .await;
    assert!(
        status.is_success(),
        "a delivered building must pass the contract the row declares: {status} {body}"
    );
    let run = read(&app, &id).await;
    assert_eq!(step_of(&run, "building")["status"], "completed");
    assert_eq!(step_of(&run, "reported")["status"], "ready", "{run:#?}");
}

/// An evidence-only result is refused by the contract itself: only the
/// jobs-service acceptance transaction may write it, and nothing moves.
#[tokio::test]
async fn an_evidence_only_building_is_refused_by_its_contract() {
    let (app, _) = app();
    let id = a_run_at_building(&app).await;

    let (status, body) = try_complete(
        &app,
        &id,
        "building",
        serde_json::json!({ "result": EVIDENCE_RESULT }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains(CONTRACT_REFUSAL),
        "refused by the evidence-only contract, not by another door: {body}"
    );
    let run = read(&app, &id).await;
    assert_ne!(step_of(&run, "building")["status"], "completed", "{run:#?}");
    assert_eq!(run["status"], "open");
}

/// The terminal is refused at the public door even when it stands ready
/// and the caller presents a receipt-shaped object: reaching it is the
/// acceptance transaction's write, never a hand's.
#[tokio::test]
async fn the_evidence_terminal_is_refused_to_a_receipt_shaped_hand_completion() {
    let (app, jobs) = app();
    let id = a_run_at_building(&app).await;
    let run_id = JobId::from_uuid(id.parse().expect("uuid"));
    // Stand the run where only the service commit could have put it.
    for mut step in jobs.list_steps(&run_id).await.expect("steps") {
        let slug = step.spec_slug.clone().unwrap_or_default();
        if slug == "building" {
            step.status = StepStatus::Completed;
            step.metadata["result"] = serde_json::json!(EVIDENCE_RESULT);
        } else if slug == EVIDENCE_TERMINAL {
            step.status = StepStatus::Ready;
        } else {
            continue;
        }
        jobs.update_step(&step).await.expect("stand the step");
    }
    let run = read(&app, &id).await;
    assert_eq!(step_of(&run, EVIDENCE_TERMINAL)["status"], "ready");

    let receipt = serde_json::json!({
        "schema": 1,
        "run": id,
        "parent_job": "dd49f300-04b9-4a5f-8a88-4aec78cd726e",
        "parent_step": "124c935f-4caf-4d2e-b499-07e342bb5815",
        "reason": "evidence only: no source slice remains",
        "report_sha256": "0".repeat(64),
    });
    let (status, body) = try_complete(
        &app,
        &id,
        EVIDENCE_TERMINAL,
        serde_json::json!({ "evidence_receipt": receipt }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.to_string().contains(CONTRACT_REFUSAL),
        "refused by the evidence-only contract, not by another door: {body}"
    );
    let run = read(&app, &id).await;
    assert_eq!(step_of(&run, EVIDENCE_TERMINAL)["status"], "ready");
    assert_eq!(run["status"], "open");
}
