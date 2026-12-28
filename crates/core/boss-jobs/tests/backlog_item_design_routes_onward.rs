//! Layer 4: a `backlog-item` routed to DESIGN can still be built.
//!
//! The defect (af28e250, measured 2026-09-09 against the live
//! registry, backlog-item v4). `build` read
//! `steps.triage.done AND steps.triage.metadata.disposition = "build"`
//! and referenced `design-review` nowhere, so the moment triage
//! resolved to `design` every non-matching branch became provably
//! unsatisfiable — every step it references terminal, predicate still
//! false — and `build` was SKIPPED. Hours later the reviewer answered,
//! `closed` fired on a bare `steps.design-review.done`, and the packet
//! terminated on the decision with nothing built. Measured on three
//! items: 2d4a5a8b and 9e82ee62 both closed with build skipped and the
//! decision made; e67cdd56 open, its decide step ready and its build
//! step ALREADY skipped.
//!
//! The fix is a new authored version whose `build` also references
//! `design-review`. A step stays Pending while ANY step it references
//! is non-terminal, so naming `design-review` is what keeps `build`
//! alive across the review instead of skipped at triage time.
//!
//! These tests drive the REAL router against the REAL platform bundle,
//! for the reason `user_feedback_lifecycle` gives: a fixture copy of
//! the spec would keep passing while the shipped kind stayed broken.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{JobId, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{materialize_steps, reevaluate, seedable_platform_workflows};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::backlog_item_build_waits_for_its_cars_proof::park_proven_car_for_item;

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

fn app() -> axum::Router {
    app_with_jobs().0
}

fn app_with_jobs() -> (axum::Router, Arc<InMemoryJobs>) {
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

fn file_item_body() -> String {
    serde_json::json!({
        "kind": "backlog-item",
        "subject": { "subject_kind": "custom", "id": "bosspipeline" },
        "title": "A design review that is answered CLOSES the item",
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        "metadata": { "area": "protocol/backlog-item" },
        "tags": ["protocol"],
    })
    .to_string()
}

async fn open_item(app: &axum::Router) -> String {
    let (status, job) = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/jobs")
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(file_item_body()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    job["id"].as_str().expect("job id").to_string()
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

/// Complete a step: `extra`'s keys go through the step's merge door
/// (`PATCH …/steps/{id}/metadata`, which keeps every unsent key, so
/// `authority_role` survives), then the status alone through the PUT —
/// the PUT writes no metadata since backlog e39a9d2a.
async fn complete(
    app: &axum::Router,
    job_id: &str,
    job: &serde_json::Value,
    slug: &str,
    extra: serde_json::Value,
) {
    let step = step_of(job, slug);
    assert!(
        step["status"] == "ready" || step["status"] == "active",
        "step `{slug}` is `{}`, not actionable",
        step["status"]
    );
    let (status, body) = complete_with(app, job_id, step, &extra).await;
    assert!(
        status.is_success(),
        "completing `{slug}` failed {status}: {body}"
    );
}

/// The two writes behind `complete`: the keys through the merge door
/// (skipped when there are none), then `{"status":"completed"}` alone.
async fn complete_with(
    app: &axum::Router,
    job_id: &str,
    step: &serde_json::Value,
    keys: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let step_id = step["id"].as_str().expect("step id");
    if keys.as_object().is_some_and(|keys| !keys.is_empty()) {
        let (status, body) = send(
            app,
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/jobs/{job_id}/steps/{step_id}/metadata"))
                .header("content-type", "application/json")
                .header("x-boss-user", admin_header())
                .body(Body::from(keys.to_string()))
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

fn triage_design() -> serde_json::Value {
    serde_json::json!({
        "disposition": "design",
        "evidence": "Measured in the live registry: build never references design-review.",
        "context_md": "The predicates, as filed.",
        "proposed": "Give build an edge from the review.",
    })
}

fn review(verdict: &str) -> serde_json::Value {
    serde_json::json!({ "verdict": verdict, "answer": "The route the answer carries." })
}

/// What `boss design --answers <item>` records on the draft step: the
/// design it filed.
fn drafted() -> serde_json::Value {
    serde_json::json!({ "design_id": "5fc71f03-db4f-4be2-9839-484ccf29781a" })
}

/// HALF ONE of the fix. Routing to design must leave `build` PENDING.
///
/// This is where the work was lost, and it was lost at TRIAGE time —
/// not when the review was answered. Under v4 `build` referenced only
/// `triage`; with `triage` terminal and the predicate false, the
/// skip rule (registry.rs, `refs_all_terminal`) had every right to
/// mark it Skipped, and did. A skipped step never comes back.
///
/// AND THE REVIEW WAITS ON THE DRAFT (backlog f90ca046, 2026-09-18).
/// Until then routing to design made `design-review` ready at once —
/// an `answer-question` for the founder with no design filed, so a
/// decision with nothing to decide (David's bug 4f6019d7 again,
/// measured on user-feedback 54f0ab33). The route now opens the
/// executor's `draft-design` task, and the review is `ready_when =
/// steps.draft-design.done`; the same shape as user-feedback's.
#[tokio::test]
async fn routing_to_design_leaves_build_pending_not_skipped() {
    let app = app();
    let job_id = open_item(&app).await;

    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "triage", triage_design()).await;

    let after = read(&app, &job_id).await;
    assert_eq!(
        step_of(&after, "build")["status"],
        "pending",
        "an item routed to design must keep `build` alive across the review — it is `{}`. \
         Steps: {:#?}",
        step_of(&after, "build")["status"],
        after["steps"]
    );
    let draft = step_of(&after, "draft-design");
    assert!(
        draft["status"] == "ready" || draft["status"] == "active",
        "the draft must be actionable — it is `{}`. Steps: {:#?}",
        draft["status"],
        after["steps"]
    );
    assert_eq!(draft["kind"], "task", "a draft is work, not a verdict");
    assert_eq!(
        draft["metadata"]["authority_role"], "platform-admin",
        "the executor lane — a platform-admin TASK is what the dispatcher nominates \
         the configured executor for"
    );
    assert_eq!(
        step_of(&after, "design-review")["status"],
        "pending",
        "the review waits on the design that answers it — ready with none filed is the \
         measured defect. Steps: {:#?}",
        after["steps"]
    );
    assert_ne!(
        after["status"], "closed",
        "routing to design must not close"
    );

    // The draft done — naming the design — is what opens the review.
    complete(&app, &job_id, &after, "draft-design", drafted()).await;
    let after = read(&app, &job_id).await;
    let review_status = step_of(&after, "design-review")["status"].clone();
    assert!(
        review_status == "ready" || review_status == "active",
        "the review must be actionable once the draft is done — it is `{review_status}`"
    );
    assert_eq!(step_of(&after, "build")["status"], "pending");
}

/// HALF TWO. An APPROVED review is a decision to build, so `build`
/// becomes Ready — and `closed` must NOT fire alongside it. Under v4
/// `closed` read `steps.measure.done OR steps.design-review.done OR
/// steps.build.done`, so a bare answered review terminated the packet.
#[tokio::test]
async fn an_approved_review_makes_build_ready_and_does_not_close() {
    let (app, jobs) = app_with_jobs();
    let job_id = open_item(&app).await;

    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "triage", triage_design()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "draft-design", drafted()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "design-review", review("approved")).await;

    let after = read(&app, &job_id).await;
    let build_status = step_of(&after, "build")["status"].clone();
    assert!(
        build_status == "ready" || build_status == "active",
        "an approved design review is a decision to build — `build` is `{build_status}`. \
         Steps: {:#?}",
        after["steps"]
    );
    assert_ne!(
        after["status"], "closed",
        "the item must stay open until the build it authorized is done"
    );
    assert_eq!(
        step_of(&after, "closed")["status"],
        "pending",
        "`closed` must not race the build it just authorized"
    );

    // …and the build, once done, still closes the item.
    park_proven_car_for_item(&jobs, &job_id).await;
    complete(&app, &job_id, &after, "build", serde_json::json!({})).await;
    let done = read(&app, &job_id).await;
    let closed_status = step_of(&done, "closed")["status"].clone();
    if closed_status == "ready" || closed_status == "active" {
        complete(&app, &job_id, &done, "closed", serde_json::json!({})).await;
    }
    assert_eq!(
        read(&app, &job_id).await["status"],
        "closed",
        "a built item still reaches closed"
    );
}

/// A review that ANSWERS the question routes nowhere further: `build`
/// is skipped and the item closes. This is v4's only correct path and
/// it must survive the fix.
#[tokio::test]
async fn an_answered_review_skips_build_and_closes_the_item() {
    let app = app();
    let job_id = open_item(&app).await;

    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "triage", triage_design()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "draft-design", drafted()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "design-review", review("answered")).await;

    let after = read(&app, &job_id).await;
    assert_eq!(
        step_of(&after, "build")["status"],
        "skipped",
        "an answered review authorizes no build"
    );
    let closed_status = step_of(&after, "closed")["status"].clone();
    assert!(
        closed_status == "ready" || closed_status == "active" || after["status"] == "closed",
        "an answered review closes the item — `closed` is `{closed_status}`. Steps: {:#?}",
        after["steps"]
    );
}

/// A DECLINED review closes without action, through the `declined`
/// outcome rather than the completed one — and `closed` must not fire
/// beside it. Two terminals ready at once is the same race the
/// approved path must not have, in the other direction.
#[tokio::test]
async fn a_declined_review_closes_without_action_and_does_not_race_closed() {
    let app = app();
    let job_id = open_item(&app).await;

    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "triage", triage_design()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "draft-design", drafted()).await;
    let job = read(&app, &job_id).await;
    complete(&app, &job_id, &job, "design-review", review("declined")).await;

    let after = read(&app, &job_id).await;
    let declined_status = step_of(&after, "declined")["status"].clone();
    assert!(
        declined_status == "ready" || declined_status == "active" || after["status"] == "closed",
        "a declined review must reach the `declined` outcome — it is `{declined_status}`. \
         Steps: {:#?}",
        after["steps"]
    );
    assert_ne!(
        step_of(&after, "closed")["status"],
        "ready",
        "`closed` must not race the `declined` terminal — one answer, one terminal"
    );
    assert_eq!(step_of(&after, "build")["status"], "skipped");
}

/// Every triage disposition still drives the item to a terminal. The
/// viability lint proves each enum value HAS a successor; this proves
/// the successor is reachable and terminates. The new edge widened
/// three predicates, so the whole fork is re-exercised.
#[tokio::test]
async fn every_disposition_still_reaches_a_terminal() {
    for disposition in ["verify", "design", "build", "duplicate", "stale", "decline"] {
        let (app, jobs) = app_with_jobs();
        let job_id = open_item(&app).await;

        let mut closed = false;
        for round in 0..8 {
            let current = read(&app, &job_id).await;
            if current["status"] == "closed" {
                closed = true;
                break;
            }
            let steps = current["steps"].as_array().cloned().unwrap_or_default();
            let actionable: Vec<&serde_json::Value> = steps
                .iter()
                .filter(|s| s["status"] == "ready" || s["status"] == "active")
                .collect();
            assert!(
                !actionable.is_empty(),
                "`{disposition}` round {round}: neither closed nor actionable — an item \
                 routed here would sit on the board forever. Steps: {steps:#?}"
            );
            for step in actionable {
                // Only the filled keys are sent — through the merge
                // door, since the PUT writes no metadata (e39a9d2a).
                let stored = &step["metadata"];
                let mut metadata = serde_json::json!({});
                let fill = |name: &str, declared: &str, metadata: &mut serde_json::Value| {
                    let value = if declared.split('|').any(|v| v == disposition) {
                        disposition.to_string()
                    } else {
                        declared.split('|').next().unwrap_or("x").to_string()
                    };
                    metadata[name] = serde_json::Value::String(value);
                };
                for f in step["fields"].as_array().into_iter().flatten() {
                    if f["required"].as_bool() != Some(true) {
                        continue;
                    }
                    fill(
                        f["name"].as_str().unwrap_or_default(),
                        f["field_type"].as_str().unwrap_or_default(),
                        &mut metadata,
                    );
                }
                if let Some(st) = StepRegistry::v1().get(step["kind"].as_str().unwrap_or_default())
                {
                    for f in st.fields.iter().filter(|f| f.required) {
                        if stored.get(f.name).is_none() && metadata.get(f.name).is_none() {
                            fill(f.name, f.field_type, &mut metadata);
                        }
                    }
                }
                if step["spec_slug"] == "build" {
                    park_proven_car_for_item(&jobs, &job_id).await;
                }
                let (status, body) = complete_with(&app, &job_id, step, &metadata).await;
                assert!(
                    status.is_success(),
                    "`{disposition}`: completing `{}` failed {status}: {body}",
                    step["spec_slug"].as_str().unwrap_or("?")
                );
            }
        }
        assert!(closed, "`{disposition}` never reached a terminal");
    }
}

/// A review whose verdict is ABSENT must not error and must not wedge.
///
/// The API cannot produce this — `verdict` is required at completion
/// and enum-checked on the step — so it is asserted at the spec, where
/// `reevaluate` can be handed the state directly. boss-expr resolves a
/// missing identifier to Absent (7b756357), which is false against
/// every literal and false in boolean position, so `build` and
/// `declined` read false and are skipped. `closed`'s design-review
/// disjunct is deliberately the NEGATIVE of the two routed verdicts,
/// so Absent lands there: the item CLOSES rather than sitting with
/// every successor skipped and no terminal reachable.
#[test]
fn an_absent_verdict_closes_the_item_rather_than_wedging_it() {
    let spec = seedable_platform_workflows()
        .into_iter()
        .find(|s| s.kind == "backlog-item")
        .expect("backlog-item is in the platform bundle");
    let subject = Subject::new("custom", "bosspipeline");
    let job_metadata = serde_json::json!({});
    let mut steps = materialize_steps(&spec, &subject, JobId::new(), &job_metadata, StepId::new);

    let idx = |slug: &str| {
        spec.steps
            .iter()
            .position(|s| s.title == slug)
            .unwrap_or_else(|| panic!("no spec step `{slug}`"))
    };

    steps[idx("filed")].status = StepStatus::Completed;
    steps[idx("triage")].status = StepStatus::Completed;
    steps[idx("triage")].metadata = serde_json::json!({ "disposition": "design" });
    reevaluate(&spec, &mut steps, &subject, &job_metadata);
    assert_eq!(
        steps[idx("build")].status,
        StepStatus::Pending,
        "the design route keeps build alive"
    );

    // The draft is filed, which is what opens the review (f90ca046)…
    steps[idx("draft-design")].status = StepStatus::Completed;
    steps[idx("draft-design")].metadata = drafted();
    reevaluate(&spec, &mut steps, &subject, &job_metadata);
    assert_eq!(steps[idx("design-review")].status, StepStatus::Ready);

    // …and the review completes carrying no verdict at all.
    steps[idx("design-review")].status = StepStatus::Completed;
    steps[idx("design-review")].metadata = serde_json::json!({});
    reevaluate(&spec, &mut steps, &subject, &job_metadata);

    assert_eq!(
        steps[idx("build")].status,
        StepStatus::Skipped,
        "an unreadable answer authorizes nothing"
    );
    assert_eq!(
        steps[idx("closed")].status,
        StepStatus::Ready,
        "an unreadable answer must still reach a terminal, not wedge the packet open"
    );
}
