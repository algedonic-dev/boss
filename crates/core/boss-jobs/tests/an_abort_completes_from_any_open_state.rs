//! An aborted terminal completes from any open state.
//!
//! The blocker gate in the step PUT refuses `status=completed` while
//! any step in `blocked_by` is still open — invariant I-4, the rule
//! that keeps a machine's steps in order. The gate is right for every
//! step whose meaning is "the work up to here is done". It is wrong
//! for exactly one: a terminal whose materialised `outcome_kind` is
//! `aborted`, whose meaning is "stop here, wherever here is".
//!
//! Measured 2026-09-15 (backlog fd0f92ae): all 37 aborted terminals
//! in `infra/platform/workflows/*.toml` carry a `ready_when` that
//! references an upstream step (`steps.scope.done AND
//! job.metadata.abandoned = "true"`, `steps.triage.done AND … =
//! "decline"`), so every one of them is Pending with a live blocker
//! for most of its Job's life, and the step API answered 409 "step
//! has unresolved blockers" to the abort the accepted design allows
//! whenever the Job is open. Abandonment is not forward progress; a
//! surface that offers the control while its server refuses it is the
//! defect.
//!
//! What stays: the required fields (`reason`), the actor's authority,
//! the frozen-terminal refusals, and the gate for every OTHER step.
//! The terminal's `ready_when` stays as data too — it still describes
//! the machine's own path to the terminal.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

const KIND: &str = "aborts-from-anywhere";
const ABORT_READY_WHEN: &str = "steps.work.done AND job.metadata.abandoned = \"true\"";

/// One trigger, one completed terminal behind it, one aborted terminal
/// behind it — the shape every one of the 37 measured rows has.
fn spec() -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        KIND,
        "Aborts from anywhere",
        "platform",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "work".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                title_template: "The work".into(),
                authority_role: Some("platform-admin".into()),
                ..Default::default()
            },
            StepSpec {
                title: "done".into(),
                kind: "outcome".into(),
                ready_when: "steps.work.done".into(),
                title_template: "Done".into(),
                authority_role: Some("platform-admin".into()),
                metadata_defaults: serde_json::json!({ "outcome_kind": "completed" }),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
            StepSpec {
                title: "aborted".into(),
                kind: "outcome".into(),
                ready_when: ABORT_READY_WHEN.into(),
                title_template: "Aborted".into(),
                authority_role: Some("platform-admin".into()),
                metadata_defaults: serde_json::json!({ "outcome_kind": "aborted" }),
                terminal: Some(Terminal {
                    outcome: "aborted".into(),
                }),
                fields: vec![boss_core::job::StepField {
                    required: true,
                    filled_by: Default::default(),
                    ..boss_core::job::StepField::new("reason", "string")
                }],
                ..Default::default()
            },
        ],
    );
    spec.metadata = serde_json::json!({ "owner_role": "platform-admin" });
    spec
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

struct Harness {
    app: axum::Router,
    jobs: Arc<InMemoryJobs>,
    kinds: Arc<InMemoryWorkflows>,
}

fn harness() -> Harness {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(spec()).expect("seed the kind");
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
        kind_registry: Some(kinds.clone() as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    Harness {
        app: router(state),
        jobs,
        kinds,
    }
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

async fn get_job(app: &axum::Router, job_id: &str) -> serde_json::Value {
    let (status, job) = send(
        app,
        Request::builder()
            .method("GET")
            .uri(format!("/api/jobs/{job_id}"))
            .header("x-boss-user", admin_header())
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "read failed: {job}");
    job
}

async fn open_job(app: &axum::Router) -> String {
    let (status, job) = send(
        app,
        Request::builder()
            .method("POST")
            .uri("/api/jobs")
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({
                    "kind": KIND,
                    "subject": { "subject_kind": "custom", "id": "/system/flow" },
                    "title": "A packet that will be abandoned",
                    "owner_id": "emp-bootstrap-admin",
                    "priority": "standard",
                    "status": "open",
                    "metadata": {},
                    "tags": ["test"],
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rejected: {job}");
    job["id"].as_str().expect("job id").to_string()
}

fn step_by_slug(job: &serde_json::Value, slug: &str) -> serde_json::Value {
    job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["spec_slug"] == slug)
        .cloned()
        .unwrap_or_else(|| panic!("no step with slug `{slug}` on {job:#}"))
}

/// Complete one step: `extra` through the step merge door first (never
/// replacing: `outcome_kind` shares the object), then `status=completed`
/// alone through the PUT, which writes no metadata (e39a9d2a). A merge
/// the door refuses is the answer, and the PUT is not sent.
async fn complete(
    app: &axum::Router,
    job_id: &str,
    step: &serde_json::Value,
    extra: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let step_id = step["id"].as_str().expect("step id");
    if extra.as_object().is_some_and(|o| !o.is_empty()) {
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

/// The claim itself: a Pending aborted terminal, its blocker still
/// open, completes with its reason — and the Job closes on it, with
/// every other open step skipped and the record saying where the abort
/// fired from.
#[tokio::test]
async fn a_pending_aborted_terminal_completes_with_a_reason_and_closes_the_job() {
    let h = harness();
    let job_id = open_job(&h.app).await;

    let job = get_job(&h.app, &job_id).await;
    let aborted = step_by_slug(&job, "aborted");
    assert_eq!(
        aborted["status"], "pending",
        "precondition: the abort is behind its blocker at open: {aborted:#}"
    );
    assert_eq!(step_by_slug(&job, "work")["status"], "ready");

    let (status, body) = complete(
        &h.app,
        &job_id,
        &aborted,
        serde_json::json!({ "reason": "the customer withdrew the order" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "a pending aborted terminal with its reason must complete: {body}"
    );

    let closed = get_job(&h.app, &job_id).await;
    assert_eq!(
        closed["status"], "closed",
        "the abort closes the Job: {closed:#}"
    );
    assert_eq!(
        closed["metadata"]["outcome"], "aborted",
        "the Job's outcome records the abort: {closed:#}"
    );
    // Closure holds: no step is left dangling, and none is skipped
    // silently — each skip is its own STEP_UPDATED, and the terminal
    // names the steps it fired past.
    assert_eq!(step_by_slug(&closed, "work")["status"], "skipped");
    assert_eq!(step_by_slug(&closed, "done")["status"], "skipped");
    let fired = step_by_slug(&closed, "aborted");
    assert_eq!(fired["status"], "completed");
    assert_eq!(
        fired["metadata"]["aborted_from"],
        serde_json::json!(["work", "done"]),
        "the abort records which steps were still open when it fired: {fired:#}"
    );
    assert_eq!(
        fired["metadata"]["reason"],
        "the customer withdrew the order"
    );

    // Provenance: the completion is evented as any other — the step's
    // done marker and the Job's close marker both name the outcome.
    let events = h.jobs.recorded_events();
    let done_marker = events
        .iter()
        .find(|e| e.kind == "step.done.outcome")
        .unwrap_or_else(|| panic!("no step.done.outcome marker among {events:#?}"));
    assert_eq!(done_marker.payload["spec_slug"], "aborted");
    assert_eq!(
        done_marker.payload["metadata"]["aborted_from"],
        serde_json::json!(["work", "done"])
    );
    let close_marker = events
        .iter()
        .find(|e| e.kind == "jobs.job.closed")
        .expect("a close marker was recorded");
    assert_eq!(close_marker.payload["outcome"], "aborted");

    // The terminal's ready_when is untouched: it still describes the
    // machine's own path to the abort, as data.
    let pinned = h.kinds.get_active(KIND).await.expect("the kind is active");
    assert_eq!(pinned.steps[2].ready_when, ABORT_READY_WHEN);
}

/// Every OTHER step keeps the gate: the completed-kind terminal behind
/// the same blocker still answers 409.
#[tokio::test]
async fn a_pending_non_aborted_step_still_answers_409() {
    let h = harness();
    let job_id = open_job(&h.app).await;
    let job = get_job(&h.app, &job_id).await;
    let done = step_by_slug(&job, "done");
    assert_eq!(done["status"], "pending");

    let (status, body) = complete(&h.app, &job_id, &done, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "the gate must hold: {body}");
    assert_eq!(body["error"], "step has unresolved blockers");
    assert_eq!(get_job(&h.app, &job_id).await["status"], "open");
}

/// The exemption reads the MATERIALISED `outcome_kind`, not the body's:
/// a caller cannot claim `aborted` on the way in to slip past the gate.
#[tokio::test]
async fn a_body_cannot_claim_aborted_to_pass_the_gate() {
    let h = harness();
    let job_id = open_job(&h.app).await;
    let job = get_job(&h.app, &job_id).await;
    let done = step_by_slug(&job, "done");

    let (status, body) = complete(
        &h.app,
        &job_id,
        &done,
        serde_json::json!({ "outcome_kind": "aborted", "reason": "smuggled" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a body-claimed outcome_kind must not open the gate: {body}"
    );
    // Refused before the gate is reached since b433bdf3: the key is the
    // protocol's, and a body that changes it is told so by name. The
    // claim now rides the merge door (the PUT writes no metadata since
    // e39a9d2a), which carries the same protocol-key refusal.
    assert_eq!(body["refused_keys"], serde_json::json!(["outcome_kind"]));
    assert_eq!(
        step_by_slug(&get_job(&h.app, &job_id).await, "done")["metadata"]["reason"],
        serde_json::Value::Null,
        "the refused merge wrote none of its keys"
    );
    assert_eq!(get_job(&h.app, &job_id).await["status"], "open");
}

/// The abort's own contract is still enforced: no reason, no abort.
#[tokio::test]
async fn an_aborted_terminal_without_its_reason_still_answers_400() {
    let h = harness();
    let job_id = open_job(&h.app).await;
    let job = get_job(&h.app, &job_id).await;
    let aborted = step_by_slug(&job, "aborted");

    let (status, body) = complete(&h.app, &job_id, &aborted, serde_json::json!({})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an abort without its required reason must be refused: {body}"
    );
    assert!(
        body.as_str().is_some_and(|s| s.contains("reason")),
        "the refusal names the missing field: {body}"
    );
    let still_open = get_job(&h.app, &job_id).await;
    assert_eq!(still_open["status"], "open");
    assert_eq!(step_by_slug(&still_open, "aborted")["status"], "pending");
}

/// The abort's flip, judged on ANOTHER step of the packet being open
/// (backlog 130ecb26, the review of car 3cf75d5b): the status alone,
/// carrying [`boss_jobs::while_open::HEADER`] naming `watched`.
async fn flip_while_open(
    app: &axum::Router,
    job_id: &str,
    step: &serde_json::Value,
    watched: &str,
) -> (StatusCode, serde_json::Value) {
    let step_id = step["id"].as_str().expect("step id");
    send(
        app,
        Request::builder()
            .method("PUT")
            .uri(format!("/api/jobs/{job_id}/steps/{step_id}"))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .header(boss_jobs::while_open::HEADER, watched)
            .body(Body::from(
                serde_json::json!({ "status": "completed" }).to_string(),
            ))
            .unwrap(),
    )
    .await
}

/// The same flip judged on the PACKET (backlog 4d416279, review cacf4b3c
/// F2): it lands while the keys it names read so, is refused by name once
/// they do not, and a header nobody can honour is refused, not dropped.
#[tokio::test]
async fn a_flip_judged_on_its_packet_is_refused_once_the_packet_reads_otherwise() {
    use boss_jobs::while_packet_reads::{HEADER, is_refusal};
    let h = harness();
    let job_id = open_job(&h.app).await;
    let work = step_by_slug(&get_job(&h.app, &job_id).await, "work");
    let work_id = work["id"].as_str().unwrap().to_string();
    let put = |headers: Vec<(&'static str, String)>| {
        let mut request = Request::builder()
            .method("PUT")
            .uri(format!("/api/jobs/{job_id}/steps/{work_id}"))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header());
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let body = Body::from(serde_json::json!({ "status": "completed" }).to_string());
        send(&h.app, request.body(body).unwrap())
    };

    let (status, body) = put(vec![(HEADER, r#"{"mark":"true"}"#.into())]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(is_refusal(&body), "{body}");
    for headers in [
        vec![(HEADER, "{}".to_string())],
        vec![(HEADER, "mark".to_string())],
        vec![
            (HEADER, r#"{"mark":null}"#.to_string()),
            (boss_jobs::while_open::HEADER, work_id.clone()),
        ],
    ] {
        let (status, body) = put(headers.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{headers:?}: {body}");
    }
    let still = get_job(&h.app, &job_id).await;
    assert_eq!(step_by_slug(&still, "work")["status"], work["status"]);

    let (status, body) = put(vec![(HEADER, r#"{"mark":null}"#.into())]).await;
    assert!(status.is_success(), "{status}: {body}");
    let done = get_job(&h.app, &job_id).await;
    assert_eq!(step_by_slug(&done, "work")["status"], "completed");
}

/// THE CLOCK'S RACE, AT THE SERVER (backlog 130ecb26; reviewer run
/// 64f7d624's counterexample). A clock read the packet with `work` open
/// and decided to abort it; before its flip lands, `work` completes —
/// the executor moved on. The abort judged on `work` being open is
/// refused by name and writes nothing: the packet stays open, the
/// terminal stays pending, and no done marker is recorded. While `work`
/// IS open the same flip lands and closes the packet, as any abort does.
#[tokio::test]
async fn an_abort_judged_on_an_open_step_is_refused_once_that_step_completed() {
    let h = harness();

    // The control: `work` still open, the judged abort lands.
    let open_id = open_job(&h.app).await;
    let open = get_job(&h.app, &open_id).await;
    let work = step_by_slug(&open, "work");
    let aborted = step_by_slug(&open, "aborted");
    let (status, body) = send(
        &h.app,
        Request::builder()
            .method("PATCH")
            .uri(format!(
                "/api/jobs/{open_id}/steps/{}/metadata",
                aborted["id"].as_str().unwrap()
            ))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({ "reason": "silent past its bound" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(status.is_success(), "{body}");
    let (status, body) =
        flip_while_open(&h.app, &open_id, &aborted, work["id"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "control: {body}");
    assert_eq!(get_job(&h.app, &open_id).await["status"], "closed");

    // The race: the clock read `work` open, then `work` completed.
    let job_id = open_job(&h.app).await;
    let job = get_job(&h.app, &job_id).await;
    let work = step_by_slug(&job, "work");
    let aborted = step_by_slug(&job, "aborted");
    let watched = work["id"].as_str().expect("work id").to_string();
    let (status, body) = complete(&h.app, &job_id, &work, serde_json::json!({})).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "the executor moves on: {body}"
    );
    let (status, body) = send(
        &h.app,
        Request::builder()
            .method("PATCH")
            .uri(format!(
                "/api/jobs/{job_id}/steps/{}/metadata",
                aborted["id"].as_str().unwrap()
            ))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({ "reason": "silent past its bound" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(status.is_success(), "the clock's evidence lands: {body}");
    let markers_before = h
        .jobs
        .recorded_events()
        .iter()
        .filter(|e| e.kind == "step.done.outcome")
        .count();

    let (status, body) = flip_while_open(&h.app, &job_id, &aborted, &watched).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "an abort judged on a step that has since completed must be refused: {body}"
    );
    assert!(
        boss_jobs::while_open::is_refusal(&body),
        "refused by its code: {body}"
    );
    assert_eq!(body["watched_step_id"], watched.as_str());
    assert_eq!(body["watched_status"], "completed");
    let after = get_job(&h.app, &job_id).await;
    assert_eq!(
        after["status"], "open",
        "the packet is not closed: {after:#}"
    );
    assert_eq!(step_by_slug(&after, "aborted")["status"], "pending");
    assert_eq!(
        h.jobs
            .recorded_events()
            .iter()
            .filter(|e| e.kind == "step.done.outcome")
            .count(),
        markers_before,
        "no done marker for an abort that did not land"
    );

    // The same flip naming a step that IS open lands: `done`, readied
    // by `work`'s completion, is open.
    let done = step_by_slug(&after, "done");
    let (status, body) =
        flip_while_open(&h.app, &job_id, &aborted, done["id"].as_str().unwrap()).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "judged open, it lands: {body}"
    );
    assert_eq!(get_job(&h.app, &job_id).await["status"], "closed");
}

/// A watched step that is not on this packet is not an open step of it:
/// refused the same way, and a header that is not a step id is refused
/// before anything is judged.
#[tokio::test]
async fn an_abort_judged_on_a_step_not_on_the_packet_is_refused() {
    let h = harness();
    let other = open_job(&h.app).await;
    let foreign = step_by_slug(&get_job(&h.app, &other).await, "work");
    let job_id = open_job(&h.app).await;
    let aborted = step_by_slug(&get_job(&h.app, &job_id).await, "aborted");
    let (status, body) = send(
        &h.app,
        Request::builder()
            .method("PATCH")
            .uri(format!(
                "/api/jobs/{job_id}/steps/{}/metadata",
                aborted["id"].as_str().unwrap()
            ))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(
                serde_json::json!({ "reason": "silent past its bound" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(status.is_success(), "{body}");

    let (status, body) =
        flip_while_open(&h.app, &job_id, &aborted, foreign["id"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(boss_jobs::while_open::is_refusal(&body), "{body}");
    assert_eq!(body["watched_status"], "absent");

    let (status, body) = flip_while_open(&h.app, &job_id, &aborted, "not-a-step-id").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(get_job(&h.app, &job_id).await["status"], "open");
}
