//! Q's derived stations, through the HTTP surface that serves them.
//!
//! The projection's unit tests prove `constraints_of` and
//! `derived_stations` are right about a slice of `WorkflowSpec`. They
//! cannot prove the thing that matters to an operator: that a station
//! nobody authored shows up in `GET /api/stations` and that asking for
//! its queue returns packets. Both halves have to work, and the second
//! is where the naming defect lived — a name with a `/` in it stores
//! fine, lists fine, and 404s on the queue route.
//!
//! Three claims, all at the consuming layer:
//!
//! - a constrained step in a published protocol produces a station in
//!   the listing that no `stations` row declares;
//! - that station's queue answers, and holds the packets waiting on
//!   the step;
//! - an authored row of the same name wins, and appears once.

use boss_policy_client::types::{AccessTier, User};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::agent_spec::{AgentSpec, Effort};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{StepSpec, WorkflowSpec};
use boss_jobs::station_queue::{StationPredicate, StepMatch};
use boss_jobs::{
    InMemoryJobs, InMemoryStations, InMemoryWorkflows, StationKind, StationRegistry, StationSpec,
    WorkflowRegistry,
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// The name the projection must produce for the protocol below.
/// Written out literally rather than computed, so that a change to
/// `station_name` fails HERE — at the URL an operator's browser asks
/// for — and not only in the unit test that agrees with itself.
const DERIVED: &str = "q.bookkeeper.sign-off";

// SERIALISE THE REAL TYPE, never a copy of its wire shape. A test
// that hand-builds the header is testing a copy: if a field loses its
// serde default or a new required one lands, a hand-built payload keeps
// passing here while production rejects it — the failure surfaces as a
// live 4xx instead of a red test, which is the wrong way round
// (7c3649e2).
fn user_header(id: &str, role: &str) -> String {
    serde_json::to_string(&User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("finance".to_string()),
    })
    .expect("a User always serialises")
}

/// A protocol with a constrained step and an unconstrained one. Only
/// the constrained step declares a queue; `file` is the control.
fn bill_kind() -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        "vendor-bill",
        "Vendor bill",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "file".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                title_template: "File the bill".into(),
                agent: Some(AgentSpec {
                    profile: "analyst".into(),
                    model: "opus-5-5".into(),
                    budget_usd: 2.0,
                    effort: Effort::Medium,
                    executor_provenance: Default::default(),
                }),
                ..Default::default()
            },
            StepSpec {
                title: "approve".into(),
                kind: "sign-off".into(),
                ready_when: "true".into(),
                title_template: "Approve the bill".into(),
                authority_role: Some("bookkeeper".into()),
                ..Default::default()
            },
        ],
    )
}

/// One authored row, so the listing is never trivially all-derived and
/// the merge has something to merge with.
fn authored_dock() -> StationSpec {
    let mut s = StationSpec::draft(
        "loading-dock",
        "Loading dock",
        StationKind::Group,
        StationPredicate {
            kind: Some("vendor-bill".into()),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

fn app(extra: Option<StationSpec>) -> axum::Router {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(bill_kind()).unwrap();
    app_with_registry(extra, Some(kinds))
}

fn app_with_registry(
    extra: Option<StationSpec>,
    kinds: Option<Arc<InMemoryWorkflows>>,
) -> axum::Router {
    let stations = Arc::new(InMemoryStations::new());
    stations.seed(authored_dock()).unwrap();
    if let Some(s) = extra {
        stations.seed(s).unwrap();
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Create, Resource::job(), Scope::All)
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(stations as Arc<dyn StationRegistry>),
        kind_registry: kinds.map(|registry| registry as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    router(state)
}

async fn get_json(app: &axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn post_bill(app: &axum::Router, id: &str) {
    post_bill_with_metadata(app, id, serde_json::json!({})).await;
}

async fn post_bill_with_metadata(app: &axum::Router, id: &str, metadata: serde_json::Value) {
    let body = serde_json::json!({
        "kind": "vendor-bill",
        "subject": { "subject_kind": "custom", "id": id },
        "title": format!("bill {id}"),
        "owner_id": "emp-ceo",
        "status": "open",
        "priority": "standard",
        "opened_on": "2026-08-16",
        "metadata": metadata,
        "tags": [],
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let st = resp.status();
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(st, StatusCode::CREATED, "{}", String::from_utf8_lossy(&b));
}

fn row<'a>(v: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    v["data"].as_array()?.iter().find(|s| s["name"] == name)
}

#[tokio::test]
async fn station_lists_name_the_live_default_without_rewriting_declarations() {
    use boss_jobs::registry::WorkflowStatus;
    use serde_json::json;

    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    let mut default = bill_kind();
    default.kind = "default-station-admission".into();
    default.status = WorkflowStatus::Draft;
    default.version = 2;
    kinds.seed(default.clone()).unwrap();

    let mut explicit = authored_dock();
    explicit.name = "testing".into();
    explicit.id = Some(uuid::Uuid::new_v4().to_string());
    explicit.admits_with = Some("vendor-bill".into());
    let app = app_with_registry(Some(explicit), Some(kinds.clone()));

    let (status, before) = get_json(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(before["default_admission"], json!({"status": "absent"}));

    // A later draft must not hide the earlier live version.
    default.version = 1;
    default.status = WorkflowStatus::Active;
    kinds.seed(default).unwrap();
    let (status, after) = get_json(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        after["default_admission"],
        json!({"status": "active", "kind": "default-station-admission", "version": 1})
    );
    assert_eq!(
        row(&after, "testing").unwrap()["admits_with"],
        "vendor-bill"
    );
    assert!(
        row(&after, "loading-dock")
            .unwrap()
            .get("admits_with")
            .is_none()
    );
    let _: Vec<StationSpec> = serde_json::from_value(after["data"].clone()).unwrap();

    let (status, subtree) = get_json(&app, "/api/stations?under=testing").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(subtree["default_admission"], after["default_admission"]);
}

#[tokio::test]
async fn station_lists_distinguish_an_unwired_workflow_registry() {
    let (status, body) = get_json(&app_with_registry(None, None), "/api/stations").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["default_admission"],
        serde_json::json!({"status": "unavailable"})
    );
}

/// The listing carries a station no `stations` row declares.
#[tokio::test]
async fn the_listing_includes_a_station_nobody_authored() {
    let app = app(None);
    let (status, v) = get_json(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK);

    let derived = row(&v, DERIVED).unwrap_or_else(|| {
        panic!("`{DERIVED}` is declared by a protocol but absent from the listing: {v:#}")
    });
    assert_eq!(derived["kind"], "constraint");
    // The role reaches the claim gate, not just the title — a station
    // that shows a constraint without enforcing it is decoration.
    assert_eq!(
        derived["capability"]["roles"],
        serde_json::json!(["bookkeeper"])
    );
    assert_eq!(derived["predicate"]["step"]["kind"], "sign-off");

    // The unconstrained step declares no queue: `task` steps are not
    // waiting on anybody in particular, so projecting one would invent
    // a queue with no owner.
    assert!(
        row(&v, "q.bookkeeper.task").is_none(),
        "an unconstrained step must not project a station: {v:#}"
    );
    // And the authored row is still there — the projection ADDS.
    assert!(row(&v, "loading-dock").is_some(), "authored row lost");
}

/// Asking for the derived station's queue returns packets.
///
/// This is the half a unit test cannot reach. `GET
/// /api/stations/{name}/queue` routes on ONE path segment, so a name
/// containing `/` would list correctly here and 404 below.
#[tokio::test]
async fn a_derived_station_has_a_queue_that_answers() {
    let app = app(None);
    post_bill(&app, "bill-1").await;
    post_bill(&app, "bill-2").await;

    let (status, v) = get_json(&app, &format!("/api/stations/{DERIVED}/queue")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the listing advertises `{DERIVED}`; its queue must answer: {v:#}"
    );
    assert_eq!(v["station"], DERIVED);
    assert_eq!(v["kind"], "constraint");
    assert_eq!(v["total"], 2, "both open bills wait on the approval step");
}

/// An authored row of the same name wins, and appears once.
#[tokio::test]
async fn an_authored_row_of_the_same_name_wins_and_appears_once() {
    let mut authored = StationSpec::draft(
        DERIVED,
        "Bookkeeping — hand-tuned",
        StationKind::Constraint,
        StationPredicate {
            kind: Some("vendor-bill".into()),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    authored.status = boss_jobs::registry::WorkflowStatus::Active;

    let app = app(Some(authored));
    let (status, v) = get_json(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK);

    let hits = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["name"] == DERIVED)
        .count();
    assert_eq!(hits, 1, "two sources must not yield two rows: {v:#}");

    let only = row(&v, DERIVED).expect("the authored row");
    assert_eq!(only["title"], "Bookkeeping — hand-tuned");
}

/// The load surface agrees with the per-station queue.
///
/// Two ways of computing one number is the drift CLAUDE.md 9a is about.
/// `/api/stations/load` evaluates every predicate against a shared
/// packet set; `/api/stations/{name}/queue` evaluates one against its
/// own fetch. If they disagree, the board and the claimant see
/// different queues and the board is the one nobody trusts again.
#[tokio::test]
async fn load_depth_agrees_with_the_stations_own_queue() {
    let app = app(None);
    post_bill(&app, "bill-1").await;
    post_bill(&app, "bill-2").await;
    post_bill(&app, "bill-3").await;

    let (status, load) = get_json(&app, "/api/stations/load").await;
    assert_eq!(status, StatusCode::OK);
    let row = load["data"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["station"] == DERIVED)
        .unwrap_or_else(|| panic!("`{DERIVED}` missing from the load surface: {load:#}"));

    let (qs, queue) = get_json(&app, &format!("/api/stations/{DERIVED}/queue")).await;
    assert_eq!(qs, StatusCode::OK);
    assert_eq!(
        row["depth"], queue["total"],
        "load and queue must not disagree about the same station"
    );
    assert_eq!(row["depth"], 3);
}

/// Age is reported, and it is the oldest member's.
///
/// flow-board Q2: the board sorts by age, not depth, because depth
/// without a drain rate is close to meaningless — ten role queues read
/// exactly 48 the day this was written and none was a bottleneck.
#[tokio::test]
async fn load_reports_the_age_of_the_oldest_waiting_packet() {
    let app = app(None);
    post_bill(&app, "old-one").await;
    let (_s, load) = get_json(&app, "/api/stations/load").await;
    let row = load["data"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["station"] == DERIVED)
        .expect("the derived station");
    assert_eq!(row["oldest_opened_on"], "2026-08-16");
    assert!(
        row["oldest_age_days"].as_i64().expect("a day count") >= 0,
        "age must be a non-negative day count, got {}",
        row["oldest_age_days"]
    );
}

/// An empty station reports zero depth and no age, not an absence.
///
/// A board that drops idle queues cannot show that a queue which
/// USUALLY holds work is empty today, which is a signal in itself.
#[tokio::test]
async fn an_idle_station_is_reported_with_no_age() {
    let app = app(None);
    let (_s, load) = get_json(&app, "/api/stations/load").await;
    let row = load["data"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["station"] == DERIVED)
        .expect("the derived station is listed even with nothing in it");
    assert_eq!(row["depth"], 0);
    assert!(row["oldest_age_days"].is_null());
    assert!(row.get("over_limit").is_none());
}

#[tokio::test]
async fn station_watch_counts_ready_agent_work_and_excludes_human_and_blocked_work() {
    use boss_core::job::StepStatus;
    let mut drafting = StationSpec::draft(
        "drafting",
        "Drafting",
        StationKind::Group,
        StationPredicate {
            kind: Some("vendor-bill".into()),
            step: Some(StepMatch {
                slug: Some("file".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                ..Default::default()
            }),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    drafting.status = boss_jobs::registry::WorkflowStatus::Active;
    let app = app(Some(drafting));
    post_bill(&app, "available").await;
    post_bill_with_metadata(
        &app,
        "blocked",
        serde_json::json!({"waiting_on": "98feb0b5-9b8f-4180-8050-f1bcf8821c23"}),
    )
    .await;

    let (status, load) = get_json(&app, "/api/stations/load").await;
    assert_eq!(status, StatusCode::OK);
    let rows = load["data"].as_array().unwrap();
    let draft = rows.iter().find(|r| r["station"] == "drafting").unwrap();
    let approve = rows.iter().find(|r| r["station"] == DERIVED).unwrap();
    assert_eq!(draft["ready_steps"], 2);
    assert_eq!(draft["work_watch"]["eligible_ready"], 1);
    assert_eq!(draft["work_watch"]["active"], 0);
    let since = draft["work_watch"]["oldest_eligible_since"]
        .as_str()
        .unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(since).is_ok());
    assert_eq!(approve["ready_steps"], 2);
    assert_eq!(approve["work_watch"]["eligible_ready"], 0);
    assert!(approve["work_watch"]["oldest_eligible_since"].is_null());
}
