//! A completion names its actor.
//!
//! On 2026-09-08 David approved two design-review steps in the UI. The
//! completed steps carried `answer` and `assignee_id` and nothing
//! else — no who, no when — so the operator session could not tell a
//! human acceptance from a rule copying `proposed` into `answer`, and
//! had to ask. The audit log held the actor on the `step.done` event
//! the whole time, but nothing read it per packet (c17871fe).
//!
//! Two halves, both pinned here:
//!
//!  - every step completion stamps `completed_by` (the actor the API
//!    signed the write with) and `completed_at` (the clock's instant)
//!    on the step, server-side. A body that names its own is refused,
//!    naming the field, as a body's `completed_on` is (6872e458) —
//!    provenance is the first correctness property and a stamp the
//!    writer chooses is not provenance. A proxy completing a step still
//!    names the person whose work it reports;
//!  - `GET /api/jobs/{id}/events` reads the packet's own slice of the
//!    audit log, so the actor the log already holds is one click from
//!    the step.

use std::sync::Arc;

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

#[async_trait::async_trait]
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

/// `with_registry = false` leaves `kind_registry: None`, which skips
/// the append-a-step guard — the only route to POSTing an ad-hoc step
/// straight in as `completed`.
fn app(with_registry: bool) -> axum::Router {
    app_with_guard(with_registry, None)
}

fn app_with_guard(
    with_registry: bool,
    guard: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
) -> axum::Router {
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
    let kind_registry: Option<Arc<dyn WorkflowRegistry>> = if with_registry {
        let kinds = Arc::new(InMemoryWorkflows::for_fixture());
        for spec in seedable_platform_workflows() {
            kinds.seed(spec).expect("seed platform kind");
        }
        Some(kinds as Arc<dyn WorkflowRegistry>)
    } else {
        None
    };
    let state = JobsApiState {
        role_guards: guard,
        kind_registry,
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

/// The session the writes are signed with — a human, by id.
const ADMIN_ID: &str = "emp-bootstrap-admin";
const ADMIN: &str = r#"{"id":"emp-bootstrap-admin","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
    let resp = app.clone().oneshot(req).await.expect("request");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let json = if bytes.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&bytes).to_string())
        })
    };
    (status, json)
}

fn req(method: &str, uri: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", ADMIN)
        .body(Body::from(body.to_string()))
        .expect("request")
}

/// Opens a `ship-a-change` packet and returns `(job_id, scope_step_id)`
/// — `scope` is a `task` step that is ready at admission.
async fn open_packet(app: &axum::Router) -> (String, String) {
    let (status, job) = send(
        app,
        req(
            "POST",
            "/api/jobs",
            serde_json::json!({
                "kind": "ship-a-change",
                "subject": {"subject_kind": "custom", "id": "feat/x"},
                "title": "t", "owner_id": ADMIN_ID,
                "status": "open", "priority": "standard",
                "metadata": {}, "tags": [],
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "job create failed: {job}");
    let job_id = job["id"].as_str().expect("job id").to_string();
    let scope = scope_step(app, &job_id).await;
    assert_eq!(scope["status"], "ready", "precondition: scope is ready");
    assert!(
        scope["completed_by"].is_null() && scope["completed_at"].is_null(),
        "precondition: an open step carries no completion stamp: {scope}"
    );
    (job_id, scope["id"].as_str().expect("step id").to_string())
}

async fn scope_step(app: &axum::Router, job_id: &str) -> serde_json::Value {
    let (status, full) = send(
        app,
        req("GET", &format!("/api/jobs/{job_id}"), serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "job read: {full}");
    full["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|s| s["spec_slug"] == "scope")
        .expect("scope step present")
        .clone()
}

/// Writes the scope step's evidence through its metadata merge door and
/// returns the completion body, which is status alone: the step PUT
/// refuses any metadata body since e39a9d2a, so evidence and status
/// travel as two writes, as every live completer's do.
async fn completion_body(app: &axum::Router, job_id: &str) -> serde_json::Value {
    let scope_id = scope_step(app, job_id).await["id"]
        .as_str()
        .expect("step id")
        .to_string();
    let (status, body) = send(
        app,
        req(
            "PATCH",
            &format!("/api/jobs/{job_id}/steps/{scope_id}/metadata"),
            serde_json::json!({"summary": "s", "excludes": "e"}),
        ),
    )
    .await;
    assert!(status.is_success(), "writing evidence: {status}: {body}");
    serde_json::json!({"status": "completed"})
}

/// A plain completion — no stamp in the body — reads back stamped with
/// the actor the write was signed with and the instant it landed.
#[tokio::test]
async fn a_completion_is_stamped_with_the_signing_actor_and_the_instant() {
    let app = app(true);
    let (job_id, scope_id) = open_packet(&app).await;

    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job_id}/steps/{scope_id}"),
            completion_body(&app, &job_id).await,
        ),
    )
    .await;
    assert!(status.is_success(), "completing scope: {status}: {body}");

    let scope = scope_step(&app, &job_id).await;
    assert_eq!(scope["status"], "completed", "{scope}");
    assert_eq!(
        scope["completed_by"], ADMIN_ID,
        "completed_by is the actor the API signed the write with: {scope}"
    );
    let at = scope["completed_at"]
        .as_str()
        .unwrap_or_else(|| panic!("completed_at is set on completion: {scope}"));
    assert!(
        chrono::DateTime::parse_from_rfc3339(at).is_ok(),
        "completed_at is an RFC 3339 instant, got {at:?}"
    );
}

/// The fields a refusal names.
fn refused(body: &serde_json::Value) -> Vec<&str> {
    body["refused_fields"]
        .as_array()
        .unwrap_or_else(|| panic!("the refusal names its fields: {body}"))
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect()
}

/// A body that supplies its own `completed_by` / `completed_at` does
/// not get to choose them, and is told so: refused naming each field,
/// with nothing completed and nothing stamped. It used to be dropped
/// without a word, while a `completed_on` beside it was refused
/// (6872e458). Provenance the writer picks is not provenance.
#[tokio::test]
async fn a_client_supplied_stamp_is_refused_and_completes_nothing() {
    let app = app(true);
    let (job_id, scope_id) = open_packet(&app).await;
    let uri = format!("/api/jobs/{job_id}/steps/{scope_id}");
    let plain = completion_body(&app, &job_id).await;

    for (stamps, named) in [
        (
            serde_json::json!({"completed_by": "forged"}),
            vec!["completed_by"],
        ),
        (
            serde_json::json!({"completed_at": "1999-01-01T00:00:00Z"}),
            vec!["completed_at"],
        ),
        (
            serde_json::json!({
                "completed_by": "forged",
                "completed_at": "1999-01-01T00:00:00Z",
                "completed_on": "1999-01-01",
            }),
            vec!["completed_by", "completed_at", "completed_on"],
        ),
    ] {
        let mut body = plain.clone();
        for (key, value) in stamps.as_object().expect("object") {
            body[key] = value.clone();
        }
        let (status, resp) = send(&app, req("PUT", &uri, body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{stamps}: {resp}");
        assert_eq!(refused(&resp), named, "{stamps}: {resp}");
        let scope = scope_step(&app, &job_id).await;
        assert_eq!(scope["status"], "ready", "nothing completed: {scope}");
        assert!(
            scope["completed_by"].is_null() && scope["completed_at"].is_null(),
            "nothing stamped: {scope}"
        );
    }

    // A read-merge-write body sends back what it read, and that is no
    // stamp of its own.
    let mut whole = scope_step(&app, &job_id).await;
    whole.as_object_mut().expect("object").remove("metadata");
    whole["completed_by"] = serde_json::Value::Null;
    whole["completed_at"] = serde_json::Value::Null;
    whole["status"] = serde_json::json!("completed");
    let (status, resp) = send(&app, req("PUT", &uri, whole)).await;
    assert!(status.is_success(), "completing scope: {status}: {resp}");
    assert_eq!(scope_step(&app, &job_id).await["completed_by"], ADMIN_ID);
}

/// A stamp is written once, at the flip, and a later write cannot move
/// it: a re-PUT of the completed step carrying a different
/// `completed_by` is neither honoured nor refused — the stamp is
/// server-owned, so the body's copy is simply not read.
#[tokio::test]
async fn a_stamp_survives_a_later_write_unchanged() {
    let app = app(true);
    let (job_id, scope_id) = open_packet(&app).await;

    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job_id}/steps/{scope_id}"),
            completion_body(&app, &job_id).await,
        ),
    )
    .await;
    assert!(status.is_success(), "completing scope: {status}: {body}");
    let first = scope_step(&app, &job_id).await;

    // An idempotent redelivery of the same completion, now also
    // claiming a different actor.
    let mut again = completion_body(&app, &job_id).await;
    again["completed_by"] = serde_json::json!("someone-else");
    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job_id}/steps/{scope_id}"),
            again,
        ),
    )
    .await;
    assert!(
        status.is_success(),
        "a redelivery is a no-op: {status}: {body}"
    );

    let second = scope_step(&app, &job_id).await;
    assert_eq!(second["completed_by"], first["completed_by"], "{second}");
    assert_eq!(second["completed_at"], first["completed_at"], "{second}");
}

/// The packet's own slice of the audit log is one read away: the
/// `step.done.<kind>` event for the completed step lists the actor the
/// step's stamp names.
#[tokio::test]
async fn the_events_read_lists_the_step_done_event_with_its_actor() {
    let app = app(true);
    let (job_id, scope_id) = open_packet(&app).await;

    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job_id}/steps/{scope_id}"),
            completion_body(&app, &job_id).await,
        ),
    )
    .await;
    assert!(status.is_success(), "completing scope: {status}: {body}");

    let (status, events) = send(
        &app,
        req(
            "GET",
            &format!("/api/jobs/{job_id}/events"),
            serde_json::json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "events read: {events}");
    let rows = events["data"].as_array().expect("data is an array");
    assert!(
        rows.iter().all(|r| r["job_id"] == job_id.as_str()),
        "every row belongs to the packet asked about: {events}"
    );
    let done = rows
        .iter()
        .find(|r| r["kind"] == "step.done.task" && r["step_id"] == scope_id.as_str())
        .unwrap_or_else(|| panic!("step.done.task for scope in the packet's events: {events}"));
    assert_eq!(done["actor"], ADMIN_ID, "the event names the actor: {done}");
    assert!(
        done["at"].is_string(),
        "the event names the instant: {done}"
    );
    // Chronological: admission precedes the completion.
    let created = rows
        .iter()
        .position(|r| r["kind"] == "jobs.job.created")
        .expect("the packet's admission is in its own history");
    let done_at = rows
        .iter()
        .position(|r| r["kind"] == "step.done.task")
        .expect("done");
    assert!(created < done_at, "events read oldest first: {events}");
}

/// Another packet's events are not this packet's: the read is scoped
/// by the job id in the WHERE, not by filtering a page.
#[tokio::test]
async fn the_events_read_is_scoped_to_one_packet() {
    let app = app(true);
    let (job_a, scope_a) = open_packet(&app).await;
    let (job_b, _scope_b) = open_packet(&app).await;

    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job_a}/steps/{scope_a}"),
            completion_body(&app, &job_a).await,
        ),
    )
    .await;
    assert!(status.is_success(), "completing scope: {status}: {body}");

    let (status, events) = send(
        &app,
        req(
            "GET",
            &format!("/api/jobs/{job_b}/events"),
            serde_json::json!({}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "events read: {events}");
    let rows = events["data"].as_array().expect("data is an array");
    assert!(!rows.is_empty(), "packet B has its own admission events");
    assert!(
        rows.iter().all(|r| r["kind"] != "step.done.task"),
        "packet A's completion is not in packet B's history: {events}"
    );
}

/// A step POSTed straight in as `completed` is a completion too: it is
/// born with the signing actor's stamps, and a body that names its own
/// is refused the same way the PUT's is.
#[tokio::test]
async fn a_step_born_completed_carries_the_same_stamps() {
    // No kind registry: opens a job under a spec-less kind and skips
    // the append-a-step guard.
    let app = app(false);
    let (status, job) = send(
        &app,
        req(
            "POST",
            "/api/jobs",
            serde_json::json!({
                "kind": "generic",
                "subject": {"subject_kind": "custom", "id": "no-spec"},
                "title": "t", "owner_id": ADMIN_ID,
                "status": "open", "priority": "standard",
                "metadata": {}, "tags": [],
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "job create failed: {job}");
    let job_id = job["id"].as_str().expect("job id").to_string();

    let step_id = uuid::Uuid::new_v4().to_string();
    let uri = format!("/api/jobs/{job_id}/steps");
    let born = serde_json::json!({
        "id": step_id,
        "job_id": job_id,
        "kind": "generic",
        "title": "recorded after the fact",
        "status": "completed",
        "blocked_by": [],
        "sign_offs_required": [],
        "sign_offs": [],
        "metadata": {},
    });
    let mut forged = born.clone();
    forged["completed_by"] = serde_json::json!("forged");
    forged["completed_at"] = serde_json::json!("1999-01-01T00:00:00Z");
    let (status, body) = send(&app, req("POST", &uri, forged)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(refused(&body), vec!["completed_by", "completed_at"]);

    let (status, body) = send(&app, req("POST", &uri, born)).await;
    assert_eq!(status, StatusCode::CREATED, "step create failed: {body}");

    let (status, full) = send(
        &app,
        req("GET", &format!("/api/jobs/{job_id}"), serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "job read: {full}");
    let step = full["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|s| s["id"] == step_id.as_str())
        .expect("the posted step")
        .clone();
    assert_eq!(step["completed_by"], ADMIN_ID, "{step}");
    assert!(step["completed_at"].is_string(), "{step}");
}

#[tokio::test]
async fn completion_proxy_attribution_is_reported_without_changing_who_may_name() {
    use boss_policy_client::role_guard::RoleGuardReporter;
    use boss_policy_client::role_reader::{RegistryRoles, RoleSnapshotClock, SnapshotRoleReader};
    use boss_policy_client::role_reporting::{ReportMode, ReportTally};
    use std::time::{Duration, Instant};
    struct Clock;
    impl RoleSnapshotClock for Clock {
        fn now(&self) -> Instant {
            Instant::now()
        }
    }
    let roles = Arc::new(SnapshotRoleReader::new(
        Duration::from_secs(30),
        Arc::new(Clock),
    ));
    let ticket = roles.begin_refresh();
    assert!(
        roles.finish_refresh(
            ticket,
            Ok(RegistryRoles::from_sources(
                serde_json::json!({"data":[],"total":0}),
                serde_json::json!({"data":[],"total":0}),
                serde_json::json!([{"id":ADMIN_ID,"role":"system","status":"active"}]),
            )
            .unwrap())
        )
    );
    let tally = Arc::new(ReportTally::new(100));
    let app = app_with_guard(
        true,
        Some(Arc::new(RoleGuardReporter::new(
            roles,
            tally.clone(),
            Arc::new(ReportMode::Report),
        ))),
    );
    let (job, scope) = open_packet(&app).await;
    let _ = completion_body(&app, &job).await;
    let (status, body) = send(
        &app,
        req(
            "PUT",
            &format!("/api/jobs/{job}/steps/{scope}"),
            serde_json::json!({"status":"completed","completed_by":"emp-other"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(refused(&body), vec!["completed_by"]);
    let row = scope_step(&app, &job).await;
    assert!(row["completed_by"].is_null(), "{row}");
    let report = tally.snapshot();
    let observations: Vec<_> = report
        .rows
        .iter()
        .filter(|row| row.observation.resource == "step-writer-proxy")
        .collect();
    assert_eq!(
        observations.len(),
        1,
        "actual attribution boundary must report"
    );
    assert_eq!(observations[0].observation.asserted_allowed, Some(false));
    assert_eq!(observations[0].observation.recorded_allowed, Some(true));
    assert_eq!(observations[0].observation.would_deny, None);
}

/// WHO MAY NAME SOMEONE ELSE (backlog f5dbc226). A proxy — the sim, a
/// firing rule, a runner — names the person whose work its write is, and
/// both step doors credit that person. Anyone else who names someone is
/// refused, and credited alone (6872e458). A request with no identity is
/// nobody's proxy: until this, `anonymous` was in the same predicate, so
/// a headerless caller a policy rule let through was credited to whoever
/// its body named. Every caller is listed, so a change to the predicate
/// shows whose credit it moves.
#[tokio::test]
async fn only_a_proxy_credits_the_person_its_body_names() {
    use boss_policy_client::User;
    const NAMED: &str = "emp-named";
    const NOBODY: &str = "automation:platform";
    // (id, role, credited); an id of `None` sends no `x-boss-user`.
    let callers: [(Option<&str>, &str, &str); 14] = [
        (None, User::ANONYMOUS_ROLE, NOBODY),
        (Some(User::ANONYMOUS_ID), User::ANONYMOUS_ROLE, NOBODY),
        (Some(User::ANONYMOUS_ID), "platform-admin", NOBODY),
        (Some("automation:sim"), "system-sim", NAMED),
        (Some("automation:boss-dispatcher"), "platform-admin", NAMED),
        (Some("rule:bill-approve"), "platform-admin", NAMED),
        (Some("brewery-sim"), "platform-admin", NAMED),
        (Some("workforce-runner"), "platform-admin", NAMED),
        (Some("emp-simulated"), "system-sim", NAMED),
        (Some("boss-ops"), "system", NAMED),
        (Some(ADMIN_ID), "platform-admin", ADMIN_ID),
        (Some("agent-claude"), "platform-admin", "agent-claude"),
        (
            Some("claude@algedonic.dev"),
            "platform-admin",
            "claude@algedonic.dev",
        ),
        (Some("claude:opus-5"), "platform-admin", "claude:opus-5"),
    ];

    let mut policy = FakePolicyClient::builder()
        .allow(
            "platform-admin",
            Action::Create,
            Resource::job(),
            Scope::All,
        )
        .allow("platform-admin", Action::Read, Resource::job(), Scope::All);
    let mut granted: Vec<&str> = callers.iter().map(|(_, role, _)| *role).collect();
    granted.sort_unstable();
    granted.dedup();
    for role in granted {
        policy = policy.allow(role, Action::Update, Resource::step(), Scope::All);
    }
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    // No kind registry, as `a_step_born_completed_carries_the_same_stamps`.
    let app = router(JobsApiState::minimal(
        Arc::new(InMemoryJobs::new()),
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        Arc::new(policy.build()) as Arc<dyn PolicyClient>,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let (status, job) = send(
        &app,
        req(
            "POST",
            "/api/jobs",
            serde_json::json!({
                "kind": "generic",
                "subject": {"subject_kind": "custom", "id": "who-is-credited"},
                "title": "t", "owner_id": ADMIN_ID,
                "status": "open", "priority": "standard",
                "metadata": {}, "tags": [],
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "job create failed: {job}");
    let job_id = job["id"].as_str().expect("job id").to_string();

    let as_caller = |id: Option<&str>, role: &str, mut request: Request<Body>| {
        request.headers_mut().remove("x-boss-user");
        if let Some(id) = id {
            let user = User {
                id: id.into(),
                role: role.into(),
                ..User::anonymous()
            };
            let header = serde_json::to_string(&user).expect("user");
            request
                .headers_mut()
                .insert("x-boss-user", header.parse().expect("header"));
        }
        request
    };
    let step = |id: &str, status: &str, assignee: Option<&str>| {
        serde_json::json!({
            "id": id, "job_id": job_id, "kind": "generic", "title": id,
            "status": status, "assignee_id": assignee, "blocked_by": [],
            "sign_offs_required": [], "sign_offs": [], "metadata": {},
        })
    };
    let mut credited = Vec::new();
    for (id, role, who) in callers {
        let posted = uuid::Uuid::new_v4().to_string();
        let put = uuid::Uuid::new_v4().to_string();
        let steps = format!("/api/jobs/{job_id}/steps");
        let one = format!("{steps}/{put}");
        let put_as = |body: serde_json::Value| as_caller(id, role, req("PUT", &one, body));
        for request in [
            as_caller(
                id,
                role,
                req("POST", &steps, step(&posted, "completed", Some(NAMED))),
            ),
            req("POST", &steps, step(&put, "ready", None)),
        ] {
            let (status, body) = send(&app, request).await;
            assert!(status.is_success(), "{id:?} as {role}: {status} {body}");
        }
        // A proxy names whose work it is, never when, and only as it
        // completes the step.
        for (body, named) in [
            (
                serde_json::json!({"status": "completed", "completed_at": "1999-01-01T00:00:00Z"}),
                "completed_at",
            ),
            (serde_json::json!({"completed_by": NAMED}), "completed_by"),
        ] {
            let (status, body) = send(&app, put_as(body)).await;
            assert_eq!(status, StatusCode::CONFLICT, "{id:?} as {role}: {body}");
            assert_eq!(refused(&body), vec![named], "{id:?} as {role}");
        }
        let naming = serde_json::json!({"status": "completed", "completed_by": NAMED});
        let (status, body) = send(&app, put_as(naming)).await;
        if who == NAMED {
            assert!(status.is_success(), "{id:?} as {role}: {status} {body}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{id:?} as {role}: {body}");
            assert_eq!(refused(&body), vec!["completed_by"], "{id:?} as {role}");
            let alone = serde_json::json!({"status": "completed"});
            let (status, body) = send(&app, put_as(alone)).await;
            assert!(status.is_success(), "{id:?} as {role}: {status} {body}");
        }
        let (status, full) = send(
            &app,
            req("GET", &format!("/api/jobs/{job_id}"), serde_json::json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "job read: {full}");
        let by = |step_id: &str| {
            full["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|s| s["id"] == step_id)
                .and_then(|s| s["completed_by"].as_str().map(str::to_string))
                .expect("the step is completed")
        };
        credited.push((id, role, by(&posted), by(&put)));
    }
    let expected: Vec<_> = callers
        .into_iter()
        .map(|(id, role, who)| (id, role, who.to_string(), who.to_string()))
        .collect();
    assert_eq!(
        credited, expected,
        "(caller, role, POST credit, PUT credit)"
    );
}
