//! Layer 4: a `backlog-item` waiting at `draft-design` can close as
//! STALE or DECLINED, and nothing else gives up its `design_id`.
//!
//! The defect (backlog 7c0fd1e3, measured 2026-11-09 by the
//! retired-surface pass): b1c03f14, c396d6ed and e2798490 sat at
//! draft-design after the surface each was about had been retired, and
//! the step had no honest exit. Its `design_id` was required for every
//! completion and its `disposition` was `duplicate|filed|recorded`, so a
//! claim that died while waiting for its design could only be closed by
//! filing a design for nothing or by naming a design that did not answer
//! it. 128 items waited there on 2026-11-26, so the design-queue sweep's
//! stale verdicts had nowhere to land.
//!
//! THE FIX IS DESIGN 5415496a's Q1, AS DATA (David, 2026-11-27): a
//! required field may be optional for EXPLICITLY DECLARED values of a
//! sibling enum on the same step — `optional_when` — checked before any
//! completion event. `design_id` names `stale` and `decline`; `filed`,
//! `recorded`, `duplicate` and an absent disposition (what `boss design
//! --answers` writes) still require it, and so does every older
//! version, whose rows carry no exception. The two new values route to
//! the EXISTING `stale` and `declined` terminals, and `design-review`
//! reads the negative of both, so no empty decision reaches David.
//!
//! These tests drive the REAL router against the REAL platform bundle,
//! for the reason `backlog_item_design_routes_onward` gives: a fixture
//! copy of the spec would keep passing while the shipped kind stayed
//! broken. The generic contract is pinned beside its code, in
//! step_registry.rs and workflow_lint.rs.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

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
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    router(state)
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

async fn open_item(app: &axum::Router) -> String {
    let body = serde_json::json!({
        "kind": "backlog-item",
        "subject": { "subject_kind": "custom", "id": "bosspipeline" },
        "title": "An item whose surface was retired while it waited for a design",
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        "metadata": { "area": "platform" },
        "tags": ["protocol"],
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

fn status_of(job: &serde_json::Value, slug: &str) -> String {
    step_of(job, slug)["status"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn actionable(job: &serde_json::Value, slug: &str) -> bool {
    matches!(status_of(job, slug).as_str(), "ready" | "active")
}

/// Complete a step: `extra`'s keys through the step's merge door, then
/// the status alone through the PUT (the PUT writes no metadata since
/// backlog e39a9d2a) — the same two writes `boss step complete` makes.
async fn try_complete(
    app: &axum::Router,
    job_id: &str,
    job: &serde_json::Value,
    slug: &str,
    extra: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let step = step_of(job, slug);
    let step_id = step["id"].as_str().expect("step id");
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

async fn complete(
    app: &axum::Router,
    job_id: &str,
    job: &serde_json::Value,
    slug: &str,
    extra: serde_json::Value,
) {
    assert!(
        actionable(job, slug),
        "step `{slug}` is `{}`, not actionable",
        status_of(job, slug)
    );
    let (status, body) = try_complete(app, job_id, job, slug, extra).await;
    assert!(
        status.is_success(),
        "completing `{slug}` failed {status}: {body}"
    );
}

/// Route a fresh packet to `design`, returning it as read after triage.
async fn routed_to_design(app: &axum::Router) -> (String, serde_json::Value) {
    let job_id = open_item(app).await;
    let job = read(app, &job_id).await;
    complete(
        app,
        &job_id,
        &job,
        "triage",
        serde_json::json!({
            "disposition": "design",
            "evidence": "Measured: the question is a design decision, not a fix.",
        }),
    )
    .await;
    let after = read(app, &job_id).await;
    assert!(
        actionable(&after, "draft-design"),
        "the design route opens the draft"
    );
    (job_id, after)
}

/// THE DEFECT ITSELF, for both new exits. A draft that finds the claim
/// dead (`stale`) or not worth a design (`decline`) completes WITHOUT a
/// design_id — there is no design to name — and the item reaches the
/// EXISTING terminal for that outcome. No review opens, nothing is
/// built, and `closed` does not race the terminal.
#[tokio::test]
async fn a_draft_closes_stale_or_declined_without_a_design() {
    for (disposition, terminal, outcome) in [
        ("stale", "stale", "stale"),
        ("decline", "declined", "declined"),
    ] {
        let app = app();
        let (job_id, after) = routed_to_design(&app).await;

        complete(
            &app,
            &job_id,
            &after,
            "draft-design",
            serde_json::json!({
                "disposition": disposition,
                "evidence": "Measured on origin/main: the surface this item was about was deleted.",
            }),
        )
        .await;
        let after = read(&app, &job_id).await;

        assert_eq!(
            status_of(&after, "design-review"),
            "skipped",
            "{disposition}: no empty decision for David — there is no design. Steps: {:#?}",
            after["steps"]
        );
        assert_eq!(
            status_of(&after, "build"),
            "skipped",
            "{disposition}: nothing was decided, so nothing is built"
        );
        for other in ["closed", "duplicate", "stale", "declined"]
            .into_iter()
            .filter(|t| *t != terminal)
        {
            assert!(
                !actionable(&after, other),
                "{disposition}: `{other}` must not race `{terminal}` — it is `{}`",
                status_of(&after, other)
            );
        }
        assert!(
            actionable(&after, terminal) || after["status"] == "closed",
            "{disposition}: the draft must reach `{terminal}` — it is `{}`. Steps: {:#?}",
            status_of(&after, terminal),
            after["steps"]
        );

        if actionable(&after, terminal) {
            complete(&app, &job_id, &after, terminal, serde_json::json!({})).await;
        }
        let done = read(&app, &job_id).await;
        assert_eq!(done["status"], "closed", "{disposition}: the item closes");
        assert_eq!(
            done["metadata"]["outcome"], outcome,
            "{disposition}: the closed item carries its own outcome: {:#?}",
            done["metadata"]
        );
        assert!(
            step_of(&done, "draft-design")["metadata"]["evidence"]
                .as_str()
                .is_some_and(|e| e.contains("origin/main")),
            "{disposition}: the judgment's evidence rides on the step that made it"
        );
    }
}

/// EVERYTHING ELSE STILL OWES ITS DESIGN. `filed`, `recorded` and
/// `duplicate` each name a design, and an ABSENT disposition is what
/// `boss design --answers` writes for an ordinary draft: each is refused
/// without a design_id, before the step completes, so nothing reaches
/// the audit log or opens a successor.
#[tokio::test]
async fn every_other_draft_still_requires_its_design_id() {
    for extra in [
        serde_json::json!({}),
        serde_json::json!({ "disposition": "filed" }),
        serde_json::json!({ "disposition": "recorded" }),
        serde_json::json!({ "disposition": "duplicate" }),
    ] {
        let app = app();
        let (job_id, after) = routed_to_design(&app).await;

        let (status, body) =
            try_complete(&app, &job_id, &after, "draft-design", extra.clone()).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{extra}: a draft with no design_id must be refused: {body}"
        );
        assert!(
            body.to_string().contains("design_id"),
            "{extra}: the refusal names the missing field: {body}"
        );
        let unchanged = read(&app, &job_id).await;
        assert!(
            actionable(&unchanged, "draft-design"),
            "{extra}: the refused draft stays open — it is `{}`",
            status_of(&unchanged, "draft-design")
        );
        assert_eq!(
            status_of(&unchanged, "design-review"),
            "pending",
            "{extra}: the refusal opened nothing"
        );
    }
}

/// THE EXIT IS NAMED WHERE THE ANALYST READS — the f5c1e556 lesson the
/// duplicate exit already paid for: an exit the procedure does not name
/// is an exit nobody takes.
#[test]
fn the_draft_procedure_names_the_stale_and_decline_exits() {
    let spec = seedable_platform_workflows()
        .into_iter()
        .find(|s| s.kind == "backlog-item")
        .expect("backlog-item is in the platform bundle");
    let procedure = spec
        .steps
        .iter()
        .find(|s| s.title == "draft-design")
        .expect("backlog-item has a draft-design step")
        .metadata_defaults["procedure"]
        .as_str()
        .expect("draft-design carries a procedure")
        .to_string();
    for needle in [
        "--field disposition=stale",
        "--field disposition=decline",
        "--field-file evidence=",
        "7c0fd1e3",
    ] {
        assert!(
            procedure.contains(needle),
            "the draft-design procedure must name `{needle}`: {procedure}"
        );
    }
}
