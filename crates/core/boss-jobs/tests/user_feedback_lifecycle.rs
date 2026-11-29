//! Layer 4: the feedback flow can actually be driven from open to
//! closed through the real HTTP surface.
//!
//! `boss-jobs` had fifteen integration tests and not one of them
//! opened a Job and closed it. That hole shipped a `user-feedback`
//! Workflow whose triage step could never complete: it used the
//! `acknowledgment` kind, whose schema requires `document_title`, and
//! metadata validators run at `completed` rather than at create. So
//! the Job materialized cleanly, sat in the triage board's waiting
//! column looking healthy, and returned
//! `400 … required field 'document_title' is missing` the first time
//! a human tried to act on it. The bug reached an operator because
//! every layer below this one was satisfied.
//!
//! The lib test `user_feedback_steps_close_without_operator_supplied_fields`
//! covers the same defect at the spec, which is cheaper and names the
//! offending kind directly. This one is deliberately not redundant
//! with it: it drives the real router, so it also covers a wrong
//! `ready_when`, a blocker gate that never opens, and a terminal that
//! never fires — none of which the spec test can see.
//!
//! Scoped to `user-feedback` on purpose. The invariant worth having
//! is "every platform Workflow can be driven from open to closed using
//! only what its own surfaces supply", but the other two kinds are
//! driven by authoring UIs that DO supply fields (`workflow-design`'s
//! publish step takes a `workflow_spec`), so generalizing needs a
//! per-kind fixture describing what each surface posts. Feedback is
//! the one flow where the answer is "nothing", which is exactly why
//! it is the one that broke.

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

/// The triage step's `authority_role` is `platform-admin`, and the
/// Workflow's `owner_role` is too — so the roster must hold one or the
/// create handler rejects the Job for having no human owner.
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
    // Seeded from the real platform registry, not a hand-built spec —
    // a fixture copy would have kept passing while the shipped kind
    // was broken.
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

/// Complete a step the way every surface does since e39a9d2a: `keys`
/// through the step merge door (only the keys the completion writes —
/// the door keeps the rest, `authority_role` among them), then the
/// status alone through the PUT, which refuses any body carrying
/// metadata. Answers the first refusal, or the PUT's answer.
async fn complete_step(
    app: &axum::Router,
    job_id: &str,
    step_id: &str,
    keys: serde_json::Map<String, serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let path = format!("/api/jobs/{job_id}/steps/{step_id}");
    if !keys.is_empty() {
        let (status, body) = send(
            app,
            Request::builder()
                .method("PATCH")
                .uri(format!("{path}/metadata"))
                .header("content-type", "application/json")
                .header("x-boss-user", admin_header())
                .body(Body::from(serde_json::Value::Object(keys).to_string()))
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
            .uri(path)
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({ "status": "completed" }).to_string(),
            ))
            .unwrap(),
    )
    .await
}

/// Exactly the body `FeedbackControl.svelte` posts from the chrome bar.
fn submit_feedback_body() -> String {
    serde_json::json!({
        "kind": "user-feedback",
        "subject": { "subject_kind": "custom", "id": "/ux/jobs" },
        "title": "Feedback on /ux/jobs",
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        "metadata": {
            "message": "The column picker forgets my choice.",
            "route": "/ux/jobs",
            "submitted_by": "emp-bootstrap-admin",
        },
        "tags": ["feedback"],
    })
    .to_string()
}

/// Every disposition a triager can choose must drive the Job to
/// closed. That is the property a fork actually needs: the viability
/// lint proves each enum value HAS a successor, and this proves the
/// successor is reachable, completable, and terminates.
///
/// Fields are read from the step's own `fields` array rather than
/// hardcoded, which is what a real UI does — so a new required field
/// on any step is exercised here instead of surfacing as a 400 the
/// first time someone triages.
#[tokio::test]
async fn every_disposition_drives_the_job_to_closed() {
    for disposition in [
        "reproduce",
        "design",
        "build",
        "needs-info",
        "duplicate",
        "decline",
    ] {
        let app = app();

        let (status, job) = send(
            &app,
            Request::builder()
                .method("POST")
                .uri("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", admin_header())
                .body(Body::from(submit_feedback_body()))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
        let job_id = job["id"].as_str().expect("job id").to_string();

        let mut closed = false;
        for round in 0..8 {
            let (status, current) = send(
                &app,
                Request::builder()
                    .method("GET")
                    .uri(format!("/api/jobs/{job_id}"))
                    .header("x-boss-user", admin_header())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "read failed: {current}");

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
                "`{disposition}` round {round}: Job is neither closed nor actionable — \
                 nothing is ready and nothing can become ready, so an item routed here \
                 would sit on the board forever. Steps: {steps:#?}"
            );

            for step in actionable {
                let step_id = step["id"].as_str().expect("step id");

                // Only the keys the completion writes; the merge door
                // keeps `authority_role`, which is what keeps the step
                // gated.
                let mut keys = serde_json::Map::new();
                for f in step["fields"].as_array().into_iter().flatten() {
                    if f["required"].as_bool() != Some(true) {
                        continue;
                    }
                    let name = f["name"].as_str().unwrap_or_default();
                    let declared = f["field_type"].as_str().unwrap_or_default();
                    // The disposition under test where the step asks
                    // for it; otherwise the first legal enum value.
                    let value = if declared.split('|').any(|v| v == disposition) {
                        disposition
                    } else {
                        declared.split('|').next().unwrap_or("x")
                    };
                    keys.insert(
                        name.to_string(),
                        serde_json::Value::String(value.to_string()),
                    );
                }
                // …and the KIND's own required fields, exactly as the
                // kind's surface collects them (v11's design-review is
                // `answer-question`: its plugin's form is what asks
                // for verdict + answer, so the operator's completion
                // carries them). Filled from the StepType registry —
                // the same union the API validates against.
                if let Some(st) = boss_jobs::step_registry::StepRegistry::v1()
                    .get(step["kind"].as_str().unwrap_or_default())
                {
                    for f in st.fields.iter().filter(|f| f.required) {
                        if step["metadata"].get(f.name).is_none() && !keys.contains_key(f.name) {
                            let sample = f.field_type.split('|').next().unwrap_or("x");
                            keys.insert(
                                f.name.to_string(),
                                serde_json::Value::String(sample.to_string()),
                            );
                        }
                    }
                }

                let (status, body) = complete_step(&app, &job_id, step_id, keys).await;
                assert!(
                    status.is_success(),
                    "`{disposition}`: completing step `{}` (kind `{}`) failed with \
                     {status}: {body}",
                    step["title"].as_str().unwrap_or("?"),
                    step["kind"].as_str().unwrap_or("?"),
                );
            }
        }

        assert!(
            closed,
            "`{disposition}` did not reach `closed` after 8 rounds of completing every \
             ready step"
        );
    }
}

/// An investigation that finds the item needs a DESIGN DECISION routes
/// it there, and the packet stays open until that decision is made.
///
/// This is the defect a001c78a reported, driven through the real
/// router. In v9 every branch predicate read
/// `steps.triage.metadata.disposition` and nothing else, so the packet
/// was routed once — before the investigation that produces the
/// evidence — and `closed` fired on `steps.investigate.done`. An
/// investigator who discovered a design question had no move:
/// recording it on the investigate step was decorative, and completing
/// the step ended the item. Observed live on `3f5f7f63`, whose
/// recommendation is stranded on a closed packet.
///
/// The two assertions are the two halves of the fix, and BOTH failed
/// before it: `design-review` must become actionable, and the Job must
/// NOT be closed.
#[tokio::test]
async fn an_investigation_can_route_the_packet_onward_instead_of_ending_it() {
    let app = app();

    let (status, job) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/jobs")
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(submit_feedback_body()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    let job_id = job["id"].as_str().expect("job id").to_string();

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

    async fn complete(
        app: &axum::Router,
        job_id: &str,
        current: &serde_json::Value,
        slug: &str,
        disposition: &str,
    ) {
        let step = current["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["spec_slug"] == slug)
            .unwrap_or_else(|| panic!("no step `{slug}` on the packet: {current:#?}"));
        assert!(
            step["status"] == "ready" || step["status"] == "active",
            "step `{slug}` is `{}`, not actionable",
            step["status"]
        );
        let mut keys = serde_json::Map::new();
        keys.insert(
            "disposition".into(),
            serde_json::Value::String(disposition.to_string()),
        );
        let (status, body) =
            complete_step(app, job_id, step["id"].as_str().expect("step id"), keys).await;
        assert!(
            status.is_success(),
            "completing `{slug}` failed {status}: {body}"
        );
    }

    // Triage can only see a bug report, so it asks for a reproduction.
    let current = read(&app, &job_id).await;
    complete(&app, &job_id, &current, "triage", "reproduce").await;

    // The investigation finds the real answer is a design decision.
    let current = read(&app, &job_id).await;
    complete(&app, &job_id, &current, "investigate", "design").await;

    let after = read(&app, &job_id).await;
    let by_slug: std::collections::HashMap<&str, &serde_json::Value> = after["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["spec_slug"].as_str().map(|slug| (slug, s)))
        .collect();

    // Since f90ca046 the design route opens the DRAFT first: the
    // investigation's `design` reaches the executor's draft-design
    // task, and the founder's design-review waits on the design that
    // answers it (`routing_to_design_opens_the_draft_first…` below).
    let draft = by_slug["draft-design"];
    assert!(
        draft["status"] == "ready" || draft["status"] == "active",
        "the investigation routed to `design`, so draft-design must be actionable — \
         it is `{}`. Steps: {:#?}",
        draft["status"],
        after["steps"]
    );
    assert_eq!(
        by_slug["design-review"]["status"], "pending",
        "the review waits on the draft. Steps: {:#?}",
        after["steps"]
    );
    assert_ne!(
        after["status"], "closed",
        "finishing an investigation that routed onward must NOT close the packet — \
         that is how 3f5f7f63's recommendation was lost"
    );
}

/// A feedback triaged to `design` reaches the founder only once there
/// is a design to decide (backlog f90ca046).
///
/// Measured 2026-09-18 on 54f0ab33 (Feedback on /it/estate): David
/// completed triage with `disposition = design` and the v1 Workflow
/// made `design-review` READY — an `answer-question` with an empty
/// verdict, audience platform-admin — before any design existed, so
/// the founder got a decision with nothing to decide (his bug
/// 4f6019d7 again: "There is no question, just a statement"). The
/// rule `complete-feedback-design-review-on-design-doc-published`
/// only closes it once a design with an `answers` edge publishes.
///
/// So the route is two steps now. `draft-design` is a task for the
/// executor — the dispatcher's DECIDES-vs-EXECUTES rule nominates the
/// configured executor for a platform-admin TASK, the lane `build`
/// already rides (measured on 54f0ab33: its build step is assigned to
/// the executor) — and `design-review` is `ready_when =
/// steps.draft-design.done`, so the founder decides on the design's
/// questions, once, and the rule completes the review on publish
/// exactly as before. The draft records `design_id` at done: `boss
/// design --answers <packet>` writes it.
#[tokio::test]
async fn routing_to_design_opens_the_draft_first_and_the_review_waits_on_it() {
    check_feedback_draft_route(None).await;
}

#[tokio::test]
async fn an_answered_feedback_draft_closes_as_duplicate() {
    check_feedback_draft_route(Some("duplicate")).await;
}

#[tokio::test]
async fn a_recorded_feedback_draft_opens_build_without_a_review() {
    check_feedback_draft_route(Some("recorded")).await;
}

async fn check_feedback_draft_route(disposition: Option<&str>) {
    let app = app();

    let (status, job) = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/jobs")
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(submit_feedback_body()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    let job_id = job["id"].as_str().expect("job id").to_string();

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

    /// A completion writing `extra` through the merge door, which keeps
    /// every other key (`authority_role` among them), then the status.
    /// Returns the response so a refusal can be asserted.
    async fn put_done(
        app: &axum::Router,
        job_id: &str,
        step: &serde_json::Value,
        extra: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let keys = extra.as_object().cloned().unwrap_or_default();
        complete_step(app, job_id, step["id"].as_str().expect("step id"), keys).await
    }

    async fn complete(
        app: &axum::Router,
        job_id: &str,
        current: &serde_json::Value,
        slug: &str,
        extra: serde_json::Value,
    ) {
        let step = step_of(current, slug);
        assert!(
            step["status"] == "ready" || step["status"] == "active",
            "step `{slug}` is `{}`, not actionable",
            step["status"]
        );
        let (status, body) = put_done(app, job_id, step, extra).await;
        assert!(
            status.is_success(),
            "completing `{slug}` failed {status}: {body}"
        );
    }

    let current = read(&app, &job_id).await;
    complete(
        &app,
        &job_id,
        &current,
        "triage",
        serde_json::json!({ "disposition": "design" }),
    )
    .await;

    // The draft is the executor's, and it is the only thing open.
    let after = read(&app, &job_id).await;
    let draft = step_of(&after, "draft-design");
    assert!(
        draft["status"] == "ready" || draft["status"] == "active",
        "triage routed to `design`, so draft-design must be actionable — it is `{}`. \
         Steps: {:#?}",
        draft["status"],
        after["steps"]
    );
    assert_eq!(draft["kind"], "task", "a draft is work, not a verdict");
    assert_eq!(
        draft["metadata"]["authority_role"], "platform-admin",
        "the executor lane: a platform-admin TASK is what the dispatcher nominates the \
         configured executor for (the lane `build` rides)"
    );
    assert!(
        draft["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|f| f["name"] == "design_id" && f["required"] == true),
        "the draft records the design it filed: {:#?}",
        draft["fields"]
    );
    assert_eq!(
        step_of(&after, "design-review")["status"],
        "pending",
        "the founder's review waits on the design — a ready review with no design is \
         the measured defect. Steps: {:#?}",
        after["steps"]
    );
    assert_eq!(
        step_of(&after, "build")["status"],
        "pending",
        "build stays alive across the route"
    );
    assert_ne!(after["status"], "closed");

    // The draft cannot complete without naming the design…
    let (status, body) = put_done(&app, &job_id, draft, serde_json::json!({})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a draft done without design_id must be refused: {body}"
    );

    const DESIGN_ID: &str = "5fc71f03-db4f-4be2-9839-484ccf29781a";
    let mut draft_fields = serde_json::json!({ "design_id": DESIGN_ID });
    if let Some(disposition) = disposition {
        draft_fields["disposition"] = disposition.into();
    }
    let current = read(&app, &job_id).await;
    complete(&app, &job_id, &current, "draft-design", draft_fields).await;
    let after = read(&app, &job_id).await;
    let review = step_of(&after, "design-review");
    if disposition == Some("duplicate") {
        assert_eq!(review["status"], "skipped");
        assert_eq!(step_of(&after, "build")["status"], "skipped");
        // The in-memory router exposes the ready outcome for completion.
        complete(&app, &job_id, &after, "duplicate", serde_json::json!({})).await;
        let closed = read(&app, &job_id).await;
        assert_eq!(closed["status"], "closed");
        assert_eq!(closed["metadata"]["outcome"], "duplicate");
        assert_eq!(
            step_of(&closed, "draft-design")["metadata"]["design_id"],
            DESIGN_ID
        );
        return;
    }
    if disposition == Some("recorded") {
        assert_eq!(review["status"], "skipped");
        assert_eq!(step_of(&after, "build")["status"], "ready");
        assert_eq!(after["status"], "open");
        return;
    }
    assert!(
        review["status"] == "ready" || review["status"] == "active",
        "the draft is done, so design-review must be actionable — it is `{}`. Steps: {:#?}",
        review["status"],
        after["steps"]
    );
    assert_eq!(step_of(&after, "build")["status"], "pending");
    assert_ne!(after["status"], "closed");

    // The verdict the publish rule writes still opens the build.
    complete(
        &app,
        &job_id,
        &after,
        "design-review",
        serde_json::json!({ "verdict": "approved", "answer": "design decided" }),
    )
    .await;
    let after = read(&app, &job_id).await;
    let build = step_of(&after, "build");
    assert!(
        build["status"] == "ready" || build["status"] == "active",
        "an approved review is a decision to build — `build` is `{}`",
        build["status"]
    );
}
