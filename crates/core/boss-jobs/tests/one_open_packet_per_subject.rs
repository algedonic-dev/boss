//! ONE OPEN PACKET PER SUBJECT, held at the create route (backlog
//! 66304b06, `boss_jobs::open_subject`).
//!
//! The repository's open-subject fence protects only its callers, so
//! every road that can put an open `publish-to-github` packet on the
//! mirror subject must go through it or be shown unable to. The roads,
//! each pinned here or beside it:
//!
//!  - a caller asking `?if_no_open_subject=true` (the dispatcher's
//!    `jobs.spawn`, `boss job early`): fenced, 201 says so, an occupied
//!    subject is 409 naming the open packet;
//!  - a plain create of a kind whose Workflow row declares
//!    `open_per_subject = "one"` (a hand `boss job file`): fenced too;
//!  - a draft: does not occupy (the live guard counts open only), may
//!    not ask the fence, and does not promote to open by the job PUT;
//!  - a closed packet: does not reopen (backlog 36352452), pinned by the
//!    reopen refusal's own tests.
//!
//! The race itself is pinned in Postgres by `open_subject_admission_pg`
//! and through the real router by boss-cli's `file_early` tests.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobFilter, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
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

fn app() -> (axum::Router, Arc<InMemoryJobs>) {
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
                Resource::job(),
                Scope::All,
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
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

const ADMIN: &str = r#"{"id":"emp-bootstrap-admin","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

async fn send(app: &axum::Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", ADMIN)
        .body(Body::from(body.to_string()))
        .expect("request");
    let resp = app.clone().oneshot(req).await.expect("request");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
    (status, json)
}

fn packet(kind: &str, subject: &str, status: &str) -> Value {
    json!({
        "kind": kind,
        "subject": {"subject_kind": "custom", "id": subject},
        "title": "Publish to the public GitHub mirror",
        "owner_id": "emp-bootstrap-admin",
        "status": status, "priority": "standard",
        "metadata": {"target": "origin/main", "area": "platform"}, "tags": [],
    })
}

fn fenced() -> String {
    format!("/api/jobs?{}=true", boss_jobs::open_subject::QUERY_PARAM)
}

async fn open_publishes(jobs: &InMemoryJobs) -> Vec<boss_core::job::Job> {
    let filter = JobFilter {
        kind: Some("publish-to-github".into()),
        status: Some(boss_core::job::JobStatus::Open),
        ..JobFilter::default()
    };
    jobs.list_jobs(&filter, 50, 0).await.unwrap().0
}

/// The shipped protocol row declares the fence: this is what makes a
/// plain create of it fenced, so it is pinned to the row as shipped.
#[test]
fn the_shipped_publish_protocol_declares_one_open_packet_per_subject() {
    let spec = seedable_platform_workflows()
        .into_iter()
        .find(|s| s.kind == "publish-to-github")
        .expect("publish-to-github ships");
    assert!(
        boss_jobs::open_subject::declared(&spec.metadata),
        "{}",
        spec.metadata
    );
}

#[tokio::test]
async fn a_fenced_create_admits_once_and_refuses_the_second_naming_the_first() {
    let (app, jobs) = app();
    let (status, first) = send(
        &app,
        "POST",
        &fenced(),
        packet("publish-to-github", "github-mirror", "open"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["admission"], boss_jobs::open_subject::ADMITTED);

    let (status, refused) = send(
        &app,
        "POST",
        &fenced(),
        packet("publish-to-github", "github-mirror", "open"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], boss_jobs::open_subject::OCCUPIED);
    assert_eq!(refused["open"], json!([first["id"]]));
    assert_eq!(open_publishes(&jobs).await.len(), 1);

    // Another subject is another identity.
    let (status, other) = send(
        &app,
        "POST",
        &fenced(),
        packet("publish-to-github", "another-mirror", "open"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{other}");
}

/// The declared protocol fences a create that did not ask: the HTTP
/// create route itself is not a way around the fence.
#[tokio::test]
async fn a_plain_create_of_a_declared_protocol_is_fenced() {
    let (app, jobs) = app();
    let (status, first) = send(
        &app,
        "POST",
        "/api/jobs",
        packet("publish-to-github", "github-mirror", "open"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{first}");
    assert_eq!(first["admission"], boss_jobs::open_subject::ADMITTED);
    let (status, refused) = send(
        &app,
        "POST",
        "/api/jobs",
        packet("publish-to-github", "github-mirror", "open"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], boss_jobs::open_subject::OCCUPIED);
    assert_eq!(open_publishes(&jobs).await.len(), 1);
}

/// A draft does not occupy its subject (the live guard counts open
/// only), may not ask the fence, and does not promote to open by the
/// job PUT — that would be an admission the fence never saw.
#[tokio::test]
async fn a_draft_does_not_occupy_and_does_not_promote_past_the_fence() {
    let (app, jobs) = app();
    let (status, refused) = send(
        &app,
        "POST",
        &fenced(),
        packet("publish-to-github", "github-mirror", "draft"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");

    let (status, draft) = send(
        &app,
        "POST",
        "/api/jobs",
        packet("publish-to-github", "github-mirror", "draft"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{draft}");
    assert!(draft.get("admission").is_none(), "a draft is not fenced");

    let (status, open) = send(
        &app,
        "POST",
        &fenced(),
        packet("publish-to-github", "github-mirror", "open"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "the draft occupies nothing: {open}"
    );

    let draft_id = draft["id"].as_str().expect("id");
    let (status, row) = send(&app, "GET", &format!("/api/jobs/{draft_id}"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    let mut promoted = row.clone();
    promoted["status"] = json!("open");
    if let Some(map) = promoted.as_object_mut() {
        map.remove("steps");
    }
    let (status, refused) = send(&app, "PUT", &format!("/api/jobs/{draft_id}"), promoted).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(open_publishes(&jobs).await.len(), 1);
}

/// A kind that declares nothing is admitted as it always was: two open
/// packets about one subject are an ordinary thing for most protocols.
#[tokio::test]
async fn an_undeclared_kind_is_not_fenced_unless_asked() {
    let (app, _) = app();
    for _ in 0..2 {
        let (status, body) = send(
            &app,
            "POST",
            "/api/jobs",
            json!({
                "kind": "ship-a-change",
                "subject": {"subject_kind": "custom", "id": "feat/x"},
                "title": "t", "owner_id": "emp-bootstrap-admin",
                "status": "open", "priority": "standard",
                "metadata": {}, "tags": [],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(body.get("admission").is_none(), "{body}");
    }
}
