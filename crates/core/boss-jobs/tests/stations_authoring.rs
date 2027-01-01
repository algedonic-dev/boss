//! The station authoring path — stations editable at RUN TIME.
//!
//! David, 2026-08-13: "stations need to be editable at run time. They
//! should be data in a registry." The registry and the port already
//! existed; until these routes landed, redrawing a queue meant a SQL
//! seed and a deploy — the exact leak the three-layer reading names,
//! a protocol that cannot be replaced without a deploy having sunk
//! into the substrate.
//!
//! What is asserted here, in the order it matters:
//!
//!  1. A draft can be authored, published, and immediately serves its
//!     queue — no deploy, no restart.
//!  2. **Publish refuses an unviable draft** (422 + the problem list),
//!     and the incumbent keeps serving. This is the whole reason the
//!     lint exists: an always-empty queue and a quiet day render
//!     identically, so nothing downstream can notice the mistake.
//!  3. `_validate` and publish agree — the dry run's problem list is
//!     byte-identical to the refusal's, which is precisely what the
//!     2026-08-13 workflow outage got wrong (`_validate` could name
//!     the problem the whole time; publish never asked it).
//!  4. A draft may be saved unviable. Drafts are work in progress.
//!  5. Authoring is privilege-gated on `workflow`, not `job`: a
//!     caller who may READ every queue still may not redraw one.

use boss_policy_client::types::{AccessTier, User};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::agents::{AgentsRegistry, AutomationActor, InMemoryAgents};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{InMemoryPools, PoolRegistry};
use boss_jobs::registry::WorkflowStatus;
use boss_jobs::resources::Quantity;
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::stations::StationMode;
use boss_jobs::{
    InMemoryJobs, InMemoryStations, StationKind, StationRegistry, StationSpec, WorkflowRegistry,
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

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
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

fn now() -> chrono::DateTime<chrono::Utc> {
    use chrono::TimeZone;
    chrono::Utc.with_ymd_and_hms(2026, 8, 13, 12, 0, 0).unwrap()
}

#[tokio::test]
async fn factory_seat_authoring_uses_workflow_controls() {
    let (app, _) = app();
    let exact = format!("/api/factory-seats/drafts/1/{}", "0".repeat(64));
    for (method, path, actor, role, expected) in [
        (
            "POST",
            "/api/factory-seats/drafts".to_string(),
            "reader",
            "reader",
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            format!("{exact}/publish"),
            "ceo",
            "ceo",
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            format!("{exact}/publish"),
            "publisher",
            "publisher",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "GET",
            exact.clone(),
            "reporter",
            "reporter",
            StatusCode::FORBIDDEN,
        ),
        (
            "GET",
            exact,
            "publisher",
            "publisher",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "POST",
            "/api/factory-seats/drafts".to_string(),
            "ceo",
            "ceo",
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            "GET",
            "/api/factory-seats/drafts/1/typo".to_string(),
            "ceo",
            "ceo",
            StatusCode::BAD_REQUEST,
        ),
        (
            "GET",
            "/api/factory-seats/drafts/invalid/typo".to_string(),
            "reporter",
            "reporter",
            StatusCode::FORBIDDEN,
        ),
        (
            "GET",
            "/api/factory-seats/drafts/0/typo".to_string(),
            "ceo",
            "ceo",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let case = format!("{method} {path} as {role}");
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("x-boss-user", user_header(actor, role))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{case}");
    }
}

/// A published revision names live executor bindings, so workflow Read, which
/// a guest holds, is not enough: who may read a seat draft may read it (review
/// d6bcbb64 F1). A malformed revision is answered only behind that.
#[tokio::test]
async fn a_published_factory_seat_revision_is_read_by_who_may_read_a_draft() {
    let (app, _) = app();
    for (path, role, expected) in [
        ("published", "reporter", StatusCode::FORBIDDEN),
        ("published/1", "reporter", StatusCode::FORBIDDEN),
        ("published/typo", "reporter", StatusCode::FORBIDDEN),
        ("published", "publisher", StatusCode::SERVICE_UNAVAILABLE),
        ("published/1", "publisher", StatusCode::SERVICE_UNAVAILABLE),
        ("published/0", "publisher", StatusCode::BAD_REQUEST),
        ("published/typo", "publisher", StatusCode::BAD_REQUEST),
    ] {
        let request = Request::builder()
            .uri(format!("/api/factory-seats/{path}"))
            .header("x-boss-user", user_header(role, role))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "GET {path} as {role}");
        if expected == StatusCode::FORBIDDEN {
            let said = response.into_body().collect().await.unwrap().to_bytes();
            let said = String::from_utf8_lossy(&said);
            assert!(
                said.contains("live executor bindings") && !said.contains("unpublished"),
                "{said}"
            );
        }
    }
}

/// The publish body names an approval or nothing, and is read only once the
/// caller holds publish (1bd241ef Q1, 37e71bb1).
#[tokio::test]
async fn a_factory_seat_publish_names_an_approval_or_nothing() {
    let (app, _) = app();
    let path = format!("/api/factory-seats/drafts/1/{}/publish", "0".repeat(64));
    let approval = r#"{"approval":"00000000-0000-0000-0000-000000000001"}"#;
    for (role, body, expected) in [
        ("publisher", "", StatusCode::SERVICE_UNAVAILABLE),
        ("publisher", approval, StatusCode::SERVICE_UNAVAILABLE),
        (
            "publisher",
            r#"{"approval":"typo"}"#,
            StatusCode::BAD_REQUEST,
        ),
        ("publisher", r#"{"aproval":null}"#, StatusCode::BAD_REQUEST),
        ("ceo", r#"{"approval":"typo"}"#, StatusCode::FORBIDDEN),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(&path)
            .header("x-boss-user", user_header(role, role))
            .body(Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected, "{role}: {body}");
    }
}

/// A viable draft: an ordinary shared batch queue.
fn viable_draft(name: &str) -> StationSpec {
    StationSpec::draft(
        name,
        "Authored at run time",
        StationKind::Group,
        StationPredicate {
            kind: Some("car-kind".into()),
            ..Default::default()
        },
        now(),
    )
}

/// An unviable draft: `actor` kind that never binds `@me`, so every
/// executor would see the same queue while the row claims it is
/// personal. Exactly the shape that made the census read a per-actor
/// station as depth 0.
fn unviable_draft(name: &str) -> StationSpec {
    StationSpec::draft(
        name,
        "Claims to be personal, is not",
        StationKind::Actor,
        StationPredicate {
            kind: Some("car-kind".into()),
            ..Default::default()
        },
        now(),
    )
}

fn app() -> (axum::Router, Arc<InMemoryStations>) {
    let (app, stations, _) = app_with_registries(InMemoryJobs::new());
    (app, stations)
}

/// The app, with the automations registry the publish door reads an
/// equipment station's automaton against (backlog d0cf2cdc) handed back,
/// so a test can declare the rows it holds. Empty until a test does.
fn app_with_registries(
    jobs: InMemoryJobs,
) -> (axum::Router, Arc<InMemoryStations>, Arc<InMemoryAgents>) {
    app_over(jobs, Arc::new(InMemoryPools::default()))
}

/// The same app over the pools the station writes are judged by.
fn app_over(
    jobs: InMemoryJobs,
    pools: Arc<InMemoryPools>,
) -> (axum::Router, Arc<InMemoryStations>, Arc<InMemoryAgents>) {
    let agents = Arc::new(InMemoryAgents::new());
    let stations = Arc::new(
        InMemoryStations::new()
            .with_automations(agents.clone())
            .with_pools(&pools),
    );
    let jobs = Arc::new(jobs.with_resource_pools(pools));
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            // The author: may redraw the network.
            .allow("ceo", Action::Create, Resource::workflow(), Scope::All)
            .allow("ceo", Action::Read, Resource::workflow(), Scope::All)
            .allow("ceo", Action::Update, Resource::workflow(), Scope::All)
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Read, Resource::pool(), Scope::All)
            .allow(
                "station-author",
                Action::Create,
                Resource::workflow(),
                Scope::All,
            )
            .allow(
                "station-author",
                Action::Read,
                Resource::workflow(),
                Scope::All,
            )
            .allow(
                "publisher",
                Action::Publish,
                Resource::workflow(),
                Scope::All,
            )
            // The reader: may see every queue, may redraw none.
            .allow("reporter", Action::Read, Resource::job(), Scope::All)
            .allow("reporter", Action::Read, Resource::workflow(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(stations.clone() as Arc<dyn StationRegistry>),
        kind_registry: None::<Arc<dyn WorkflowRegistry>>,
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), stations, agents)
}

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned().into())
    };
    (status, body)
}

/// The answer as words: a conflict's body is prose, not JSON.
async fn send_text(app: &axum::Router, req: Request<Body>) -> (StatusCode, String) {
    let (status, body) = send(app, req).await;
    (status, body.to_string())
}

fn post(path: &str, role: &str, body: Option<&StationSpec>) -> Request<Body> {
    let b = match body {
        Some(spec) => Body::from(serde_json::to_vec(spec).unwrap()),
        None => Body::empty(),
    };
    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", user_header("emp-1", role))
        .body(b)
        .unwrap()
}

/// Publish `version` of `name`, the draft `post` saved as the same author.
fn publish(name: &str, version: i32) -> Request<Body> {
    let path = format!("/api/stations/{name}/versions/{version}/publish");
    post(&path, "ceo", None)
}

fn get(path: &str, role: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("x-boss-user", user_header("emp-1", role))
        .body(Body::empty())
        .unwrap()
}

// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_retired_department_floor_routes_are_absent() {
    let (app, _) = app();
    let (status, _) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(status, StatusCode::OK, "the station registry still serves");
    for path in ["/api/floor", "/api/floor/finance"] {
        let (status, _) = send(&app, get(path, "ceo")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "retired route: {path}");
    }
}

#[test]
fn a_historical_station_department_label_is_not_written_back() {
    let mut input = serde_json::to_value(viable_draft("old-department")).unwrap();
    input["department"] = serde_json::json!("it");
    let spec: StationSpec = serde_json::from_value(input).unwrap();
    assert!(
        serde_json::to_value(spec)
            .unwrap()
            .get("department")
            .is_none()
    );
}

#[tokio::test]
async fn a_station_authored_at_run_time_serves_its_queue_without_a_deploy() {
    let (app, _) = app();

    let (status, _) = send(
        &app,
        post("/api/stations", "ceo", Some(&viable_draft("new-desk"))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // Not live yet — a draft is staged, not serving.
    let (status, body) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 0, "a draft must not serve traffic");

    let (status, published) = send(&app, publish("new-desk", 1)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(published["status"], "active");
    assert_eq!(published["version"], 1);

    // Live, in the same process, with no restart in between.
    let (status, body) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["data"][0]["name"], "new-desk");

    let (status, queue) = send(&app, get("/api/stations/new-desk/queue", "ceo")).await;
    assert_eq!(status, StatusCode::OK, "the new station evaluates: {queue}");
}

#[tokio::test]
async fn the_versioned_publish_route_binds_the_actor_and_keeps_station_write_policy() {
    let (app, stations) = app();
    let name = "versioned-desk";
    let owner = boss_core::actor::ActorId::human("emp-other");
    stations
        .create_draft(viable_draft(name), &owner, now())
        .await
        .unwrap();
    let live = stations.publish(name, &owner, now()).await.unwrap();
    let foreign = stations
        .create_draft(viable_draft(name), &owner, now())
        .await
        .unwrap();
    let foreign_path = format!("/api/stations/{name}/versions/{}/publish", foreign.version);
    let (status, _) = send(&app, post(&foreign_path, "ceo", None)).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, saved) = send(
        &app,
        post("/api/stations", "ceo", Some(&viable_draft(name))),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let version = saved["version"].as_i64().unwrap();
    let path = format!("/api/stations/{name}/versions/{version}/publish");
    let (status, _) = send(&app, post(&path, "reporter", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(stations.get_active(name).await.unwrap(), live);

    let (status, row) = send(&app, post(&path, "ceo", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["version"], version);
    assert_eq!(row["status"], "active");
}

#[tokio::test]
async fn publish_refuses_an_unviable_draft_and_the_incumbent_keeps_serving() {
    let (app, stations) = app();

    // An incumbent, live.
    let mut desk = viable_draft("desk");
    desk.status = WorkflowStatus::Active;
    stations.seed(desk).unwrap();

    // A bad v2 staged over it, in a field a publish may change: the
    // protected ones are refused before the row's own lint is asked.
    let mut bad = viable_draft("desk");
    bad.edges = vec!["nowhere".into()];
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&bad))).await;
    assert_eq!(status, StatusCode::CREATED, "a draft may be saved unviable");

    let (status, body) = send(&app, publish("desk", 2)).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "an unviable draft must not reach the ACTIVE slot: {body}"
    );
    assert_eq!(body["ok"], false);
    let problems = body["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0]["field"], "edges");
    assert!(
        problems[0]["message"].as_str().unwrap().contains("nowhere"),
        "the refusal must name the station it could not find: {}",
        problems[0]["message"]
    );

    // The incumbent is untouched — a refused publish is not an outage.
    let (status, body) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["data"][0]["version"], 1, "v1 still serves");
    assert_eq!(body["data"][0]["status"], "active");
}

#[tokio::test]
async fn the_dry_run_and_the_publish_refusal_report_the_same_problems() {
    // The 2026-08-13 outage in one assertion: an editor that shows
    // "no problems" must publish cleanly, and a refused publish must
    // show what the editor would have shown.
    let (app, _) = app();

    let (status, dry) = send(
        &app,
        post(
            "/api/stations/_validate",
            "ceo",
            Some(&unviable_draft("desk")),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "lint failures are data, not an error"
    );
    assert_eq!(dry["ok"], false);
    assert_eq!(dry["problems"][0]["field"], "predicate");
    let named = dry["problems"][0]["message"].as_str().unwrap();
    assert!(
        named.contains("@me"),
        "the refusal must name the fix: {named}"
    );

    let unviable = unviable_draft("desk");
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&unviable))).await;
    assert_eq!(status, StatusCode::CREATED, "a draft may be saved unviable");
    let (status, refused) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    assert_eq!(
        dry, refused,
        "the dry run and the refusal must be the same body"
    );
}

/// Codex R1 P2 on car 3eb6ecca (backlog 1bb8c479): the live authoring
/// door. A draft naming one edge twice may be SAVED — drafts are work in
/// progress — but the dry run reports it and publish refuses it 422,
/// naming the repeated target, so the floor never serves it.
#[tokio::test]
async fn publish_refuses_a_draft_naming_one_edge_twice_and_the_dry_run_agrees() {
    let (app, stations) = app();
    // The target is live, so the repeat is the only problem: an edge to
    // no active station is a refusal of its own (backlog 5b80b9f4).
    let mut dock = viable_draft("loading-dock");
    dock.status = boss_jobs::registry::WorkflowStatus::Active;
    stations.seed(dock).unwrap();
    let mut twice = viable_draft("desk");
    twice.edges = vec!["loading-dock".into(), "loading-dock".into()];

    let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&twice))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], false, "{dry}");

    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&twice))).await;
    assert_eq!(status, StatusCode::CREATED, "a draft may be saved unviable");
    let (status, refused) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let problems = refused["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{refused}");
    assert_eq!(problems[0]["field"], "edges");
    assert!(
        problems[0]["message"]
            .as_str()
            .unwrap()
            .contains("`loading-dock`"),
        "the refusal names the repeated target: {}",
        problems[0]["message"]
    );
    assert_eq!(dry, refused, "the dry run and the refusal are one body");
}

/// Backlog 5b80b9f4: the live door asks the seed's question. An edge
/// must name a station some ACTIVE row declares; the seed refused any
/// other before it published a row, while this door ran only the
/// row-alone lint, so a hand-authored row could route packets to a
/// station that does not exist. Publish now refuses it 422, naming the
/// station and the edge, and writes nothing; the dry run says the same;
/// and once the target is live the same draft publishes as before.
#[tokio::test]
async fn publish_refuses_an_edge_to_no_active_station_naming_both_and_writes_nothing() {
    let (app, stations) = app();
    let mut lost = viable_draft("desk");
    lost.edges = vec!["nowhere".into()];

    let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&lost))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], false, "the dry run names it too: {dry}");

    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&lost))).await;
    assert_eq!(status, StatusCode::CREATED, "a draft may name any edge");
    let (status, refused) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let problems = refused["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{refused}");
    assert_eq!(problems[0]["field"], "edges");
    let message = problems[0]["message"].as_str().unwrap();
    assert!(
        message.contains("[desk]") && message.contains("`nowhere`"),
        "the refusal names the station and the edge: {message}"
    );
    assert_eq!(dry, refused, "the dry run and the refusal are one body");

    // Nothing written: the draft is still a draft and nothing serves.
    let versions = stations.list_versions("desk").await.unwrap();
    assert_eq!(
        versions.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![boss_jobs::registry::WorkflowStatus::Draft]
    );
    let (_, listed) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(listed["total"], 0, "{listed}");

    // A valid edge publishes as before.
    let mut target = viable_draft("nowhere");
    target.status = boss_jobs::registry::WorkflowStatus::Active;
    stations.seed(target).unwrap();
    let (status, published) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["edges"], serde_json::json!(["nowhere"]));
}

/// Backlog 277df300: the live door asks the seed's question of a feed. One
/// that names a station with no limit is refused 422 naming both and writes
/// nothing, the dry run says the same, and once the limit is live the same
/// draft publishes and is served with its feed.
#[tokio::test]
async fn publish_refuses_a_feed_into_a_station_with_no_limit_and_writes_nothing() {
    let (app, stations) = app();
    let placed = |name: &str| StationSpec {
        id: Some(format!("id-{name}")),
        mode: Some(boss_jobs::stations::StationMode::Standing),
        ..viable_draft(name)
    };
    let mut constraint = placed("constraint");
    constraint.status = boss_jobs::registry::WorkflowStatus::Active;
    stations.seed(constraint.clone()).unwrap();
    // Under the constraint: a second parentless station is a second root,
    // which this door refuses since backlog 2e49ef93.
    let desk = StationSpec {
        feeds: vec!["constraint".into()],
        parent: constraint.id.clone(),
        ..placed("desk")
    };

    let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&desk))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&desk))).await;
    assert_eq!(status, StatusCode::CREATED, "a draft may name any feed");
    let (status, refused) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(dry, refused, "the dry run and the refusal are one body");
    let problems = refused["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{refused}");
    assert_eq!(problems[0]["field"], "feeds");
    let message = problems[0]["message"].as_str().unwrap();
    assert!(
        message.contains("[desk]") && message.contains("`constraint`"),
        "{message}"
    );
    let versions = stations.list_versions("desk").await.unwrap();
    assert_eq!(
        versions.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![boss_jobs::registry::WorkflowStatus::Draft]
    );

    // The limit live, as the seed declares one.
    stations
        .publish_declared(
            StationSpec {
                version: 2,
                feed_limit: Some(6),
                ..constraint
            },
            &boss_core::actor::ActorId::Automation("platform-workflow-seed".into()),
            now(),
        )
        .await
        .unwrap();
    let (status, published) = send(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["feeds"], serde_json::json!(["constraint"]));
    let (_, listed) = send(&app, get("/api/stations/constraint/versions", "ceo")).await;
    assert_eq!(listed[1]["feed_limit"], 6, "{listed}");
}

/// An equipment station named for `automaton`, with one bay.
fn equipment_draft(name: &str, automaton: &str) -> StationSpec {
    StationSpec {
        automaton: Some(automaton.into()),
        bays: Some(1),
        ..StationSpec::draft(
            name,
            "Operated by an automaton",
            StationKind::Equipment,
            StationPredicate {
                kind: Some("car-kind".into()),
                ..Default::default()
            },
            now(),
        )
    }
}

/// Backlog d0cf2cdc: the automaton an equipment station names decides
/// which actor may operate its bays, so the door asks the question the
/// bundle test asked of the tree alone — is it a REGISTERED automation,
/// a row of the automations registry? The lint checked only that it
/// parsed, so a row published here could name `automation:anything`.
/// Publish now refuses it 422, naming the field and the automaton, and
/// writes nothing; the dry run says the same; and a registered one
/// publishes as before.
#[tokio::test]
async fn publish_refuses_an_equipment_automaton_that_is_not_a_registered_automation() {
    let (app, stations, agents) = app_with_registries(InMemoryJobs::new());
    let actor = boss_core::actor::ActorId::Automation("platform-workflow-seed".into());
    agents
        .declare_automations(
            &[AutomationActor {
                id: "automation:gate-runner".into(),
                role: "platform-admin".into(),
                description: "Runs the gates".into(),
                signs_for: None,
                access_tier: None,
                station: None,
            }],
            &boss_core::publisher::EventStamp::new("jobs", actor),
        )
        .await
        .expect("declare the one registered automation");

    // Spelled as an automation id, so the row-alone lint passes it: only
    // the registry can say nothing answers to it.
    let stray = equipment_draft("kettle", "automation:anything");
    let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&stray))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], false, "the dry run names it too: {dry}");

    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&stray))).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "a draft may name any automaton"
    );
    let (status, refused) = send(&app, publish("kettle", 1)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let problems = refused["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{refused}");
    assert_eq!(problems[0]["field"], "automaton");
    let message = problems[0]["message"].as_str().unwrap();
    assert!(
        message.contains("[kettle]") && message.contains("`automation:anything`"),
        "the refusal names the station and the automaton: {message}"
    );
    assert_eq!(dry, refused, "the dry run and the refusal are one body");

    // Nothing written: the draft is still a draft and nothing serves.
    let versions = stations.list_versions("kettle").await.unwrap();
    assert_eq!(
        versions.iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![boss_jobs::registry::WorkflowStatus::Draft]
    );
    let (_, listed) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(listed["total"], 0, "{listed}");

    // A registered automaton dry-runs clean and publishes.
    let registered = equipment_draft("kettle", "automation:gate-runner");
    let (status, dry) = send(
        &app,
        post("/api/stations/_validate", "ceo", Some(&registered)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], true, "{dry}");
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&registered))).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, published) = send(&app, publish("kettle", 2)).await;
    assert_eq!(status, StatusCode::OK, "{published}");
    assert_eq!(published["automaton"], "automation:gate-runner");
}

#[tokio::test]
async fn a_viable_spec_dry_runs_clean() {
    let (app, _) = app();
    let (status, dry) = send(
        &app,
        post(
            "/api/stations/_validate",
            "ceo",
            Some(&viable_draft("desk")),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], true);
    assert_eq!(dry["problems"].as_array().unwrap().len(), 0);
    assert!(dry.get("tree_preview").is_none(), "{dry}");
}

/// A company of two desks, each holding 2 of a pool of 5, and one pool
/// that is a provider's credit. Hands back the live `desk` row.
async fn two_desks_sharing_a_pool() -> (axum::Router, Arc<InMemoryStations>, StationSpec) {
    let pools = Arc::new(InMemoryPools::default());
    pools
        .publish_declared(
            serde_json::from_value(serde_json::json!({
                "name": "robots:fixture", "version": 1, "status": "active",
                "unit": "slot", "kind": "flow", "station": "sibling",
                "capacity": {"state": "configured", "amount": "5"},
                "created_at": now(),
            }))
            .unwrap(),
            &boss_core::actor::ActorId::automation("station-preview-fixture"),
            now(),
        )
        .await
        .unwrap();

    pools
        .publish_declared(
            serde_json::from_value(serde_json::json!({
                "name": "credits:fixture", "version": 1, "status": "active",
                "unit": "USD", "kind": "stock", "shape": "stock",
                "capacity": {"state": "configured", "amount": "200"},
                "provider_grant": {
                    "account": "account:example:api", "basis": "one billing cycle",
                    "granted_at": "2026-08-01T00:00:00Z",
                    "expires_at": "2026-09-01T00:00:00Z",
                    "evidence": "the provider's billing page",
                },
            }))
            .unwrap(),
            &boss_core::actor::ActorId::automation("station-preview-fixture"),
            now(),
        )
        .await
        .unwrap();

    let (app, stations, _) = app_over(InMemoryJobs::new(), pools);
    let root_id = "4e708191-8909-4ceb-863f-16a891b67695";
    let mut root = viable_draft("company");
    root.id = Some(root_id.into());
    root.mode = Some(StationMode::Standing);
    root.status = WorkflowStatus::Active;
    stations.seed(root).unwrap();

    let mut desk = viable_draft("desk");
    desk.id = Some("ff3884b7-0192-42b3-a8ff-9b74eb855b96".into());
    desk.mode = Some(StationMode::Standing);
    desk.parent = Some(root_id.into());
    desk.status = WorkflowStatus::Active;
    desk.allocation
        .insert("robots:fixture".into(), Quantity::parse("2").unwrap());
    stations.seed(desk.clone()).unwrap();
    let mut sibling = desk.clone();
    sibling.name = "sibling".into();
    sibling.id = Some("095645c3-4d41-4237-b8ab-ee5297836cca".into());
    stations.seed(sibling).unwrap();
    (app, stations, desk)
}

/// Backlog 2e49ef93; review 808d9201 F2. The preview said `ok: false` and
/// a publish landed the row anyway: it ran the row's own lint and never
/// the tree check the seed runs. A new station is where a publish can break
/// the tree, since a live one keeps what it holds.
#[tokio::test]
async fn publish_refuses_a_new_station_that_breaks_the_station_tree() {
    let (app, stations, live) = two_desks_sharing_a_pool().await;
    let third = |pool: &str, amount: &str| {
        let mut row = live.clone();
        row.name = "third".into();
        row.id = Some("0b1d8a36-1f5c-4a36-9c5e-6d8f0f3f2a11".into());
        row.status = WorkflowStatus::Draft;
        row.allocation.clear();
        row.allocation
            .insert(pool.into(), Quantity::parse(amount).unwrap());
        row
    };
    let standing = stations.list_active().await.unwrap();
    for (version, pool, amount, says) in [
        (
            1,
            "robots:fixture",
            "2",
            "hold 6 of `robots:fixture` together",
        ),
        (2, "credits:fixture", "1", "reserves pool `credits:fixture`"),
        (3, "robots:undeclared", "1", "no active pool row declares"),
    ] {
        let draft = third(pool, amount);
        let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&draft))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(dry["tree_preview"]["ok"], false, "{pool}: {dry}");
        let (status, _) = send(&app, post("/api/stations", "ceo", Some(&draft))).await;
        assert_eq!(status, StatusCode::CREATED, "a draft may be saved unviable");
        let facts = stations.recorded_events().len();
        let (status, said) = send_text(&app, publish("third", version)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{pool}: {said}");
        assert!(said.contains(says), "{pool}: {said}");
        assert_eq!(stations.list_active().await.unwrap(), standing, "{pool}");
        assert_eq!(stations.recorded_events().len(), facts, "{pool}: no fact");
    }

    let draft = third("robots:fixture", "1");
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&draft))).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, row) = send(&app, publish("third", 4)).await;
    assert_eq!(status, StatusCode::OK, "a share the pool can hold: {row}");
    assert_eq!(row["allocation"]["robots:fixture"], "1");
}

/// A failure the live tree already holds is not this publish's to answer
/// for: refusing on it would make every station unpublishable, the one
/// that repairs it included. The dry run says so too (review aee80c64,
/// A1): `boss station publish` stops on `ok: false`, so one broken row
/// anywhere stopped a feed limit being lowered.
#[tokio::test]
async fn publish_and_its_preview_answer_only_for_the_tree_failures_they_add() {
    let (app, stations, live) = two_desks_sharing_a_pool().await;
    let mut orphan = live.clone();
    orphan.name = "orphan".into();
    orphan.id = Some("0b1d8a36-1f5c-4a36-9c5e-6d8f0f3f2a11".into());
    orphan.parent = Some("6b1b3a52-93b2-4d57-8a94-0d6f8c3a7b22".into());
    orphan.allocation.clear();
    stations.seed(orphan).unwrap();

    let mut draft = live.clone();
    draft.feed_limit = Some(2);
    let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&draft))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        dry["tree_preview"],
        serde_json::json!({"ok": true, "problems": []}),
        "{dry}"
    );
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&draft))).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, row) = send(&app, publish("desk", 2)).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    assert_eq!(row["feed_limit"], 2);

    // What it adds beside the broken row is still named, and only that.
    draft
        .allocation
        .insert("robots:fixture".into(), Quantity::parse("4").unwrap());
    let (_, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&draft))).await;
    let tree = &dry["tree_preview"];
    assert_eq!(tree["ok"], false, "{dry}");
    let problems = tree["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{dry}");
    assert!(problems[0].as_str().unwrap().contains("hold 6 of"), "{dry}");
}

/// Backlog 2e49ef93: one publish door. The latest-draft route beside it
/// promoted the newest draft whoever wrote it and let its protected fields
/// change; it is gone, and what it was still for, a station's first
/// version, goes through the door that names the version and its author.
#[tokio::test]
async fn a_station_is_published_by_version_and_no_route_promotes_the_newest_draft() {
    let (app, stations) = app();
    let mut first = viable_draft("desk");
    first.id = Some("ff3884b7-0192-42b3-a8ff-9b74eb855b96".into());
    first.mode = Some(StationMode::Standing);
    first.capacity = Some(3);
    let other = boss_core::actor::ActorId::human("emp-other");
    stations
        .create_draft(first.clone(), &other, now())
        .await
        .unwrap();
    let (status, said) = send_text(&app, post("/api/stations/desk/publish", "ceo", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{said}");
    let (status, said) = send_text(&app, publish("desk", 1)).await;
    assert_eq!(status, StatusCode::CONFLICT, "another author's: {said}");
    assert!(said.contains("your own actor"), "{said}");
    assert!(stations.list_active().await.unwrap().is_empty());

    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&first))).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, row) = send(&app, publish("desk", 2)).await;
    assert_eq!(status, StatusCode::OK, "{row}");
    assert_eq!(row["capacity"], 3, "a first version declares what it holds");

    // Live, its protected fields hold; retired, it does not come back here.
    first.capacity = Some(4);
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&first))).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, refused) = send(&app, publish("desk", 3)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["problems"][0]["field"], "capacity", "{refused}");
    let (status, _) = send(&app, post("/api/stations/desk/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, said) = send_text(&app, publish("desk", 3)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(said.contains("no active version"), "{said}");
    assert!(stations.list_active().await.unwrap().is_empty());
}

#[tokio::test]
async fn preview_checks_sibling_allocations_with_the_candidate_in_place_of_its_incumbent() {
    let (app, stations, mut desk) = two_desks_sharing_a_pool().await;

    desk.status = WorkflowStatus::Draft;
    desk.version += 1;
    for (amount, ok) in [("3", true), ("4", false)] {
        desk.allocation
            .insert("robots:fixture".into(), Quantity::parse(amount).unwrap());
        let (status, dry) = send(&app, post("/api/stations/_validate", "ceo", Some(&desk))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(dry["ok"], true, "{dry}");
        let tree = &dry["tree_preview"];
        assert_eq!(tree["ok"], ok, "{dry}");
        let problems = tree["problems"].as_array().unwrap();
        if ok {
            assert!(problems.is_empty(), "{dry}");
        } else {
            let [problem] = problems.as_slice() else {
                panic!("expected one allocation problem: {dry}");
            };
            let message = problem.as_str().unwrap();
            assert!(
                message.contains("`desk`")
                    && message.contains("`sibling`")
                    && message.contains("hold 6 of `robots:fixture` together")
                    && message.contains("more than the 5 capacity"),
                "{message}"
            );
        }
    }
    let versions = stations.list_versions("desk").await.unwrap();
    assert_eq!(versions.len(), 1, "a preview writes no draft or version");
    assert_eq!(
        versions[0].allocation["robots:fixture"],
        Quantity::parse("2").unwrap()
    );

    let (status, dry) = send(
        &app,
        post("/api/stations/_validate", "station-author", Some(&desk)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(
        dry["tree_preview"],
        serde_json::json!({
            "ok": null,
            "unavailable": "station tree preview requires read access to the active station and pool registries",
        }),
        "{dry}"
    );
}

#[tokio::test]
async fn versions_are_append_only_and_readable() {
    let (app, _) = app();

    send(
        &app,
        post("/api/stations", "ceo", Some(&viable_draft("desk"))),
    )
    .await;
    send(&app, publish("desk", 1)).await;

    let mut v2 = viable_draft("desk");
    v2.version = 2;
    v2.title = "Second cut".into();
    send(&app, post("/api/stations", "ceo", Some(&v2))).await;
    send(&app, publish("desk", 2)).await;

    let (status, versions) = send(&app, get("/api/stations/desk/versions", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    let rows = versions.as_array().unwrap();
    assert_eq!(rows.len(), 2, "history is kept, not overwritten");
    assert_eq!(rows[0]["version"], 1);
    assert_eq!(rows[0]["status"], "retired");
    assert_eq!(rows[1]["version"], 2);
    assert_eq!(rows[1]["status"], "active");

    // The retired row is still readable — what this queue used to be.
    let (status, v1) = send(&app, get("/api/stations/desk/versions/1", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v1["title"], "Authored at run time");
}

#[tokio::test]
async fn retire_closes_the_station_and_is_idempotent() {
    let (app, _) = app();
    send(
        &app,
        post("/api/stations", "ceo", Some(&viable_draft("desk"))),
    )
    .await;
    send(&app, publish("desk", 1)).await;

    let (status, _) = send(&app, post("/api/stations/desk/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (_, body) = send(&app, get("/api/stations", "ceo")).await;
    assert_eq!(body["total"], 0, "a retired station serves nothing");

    let (status, _) = send(&app, post("/api/stations/desk/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "retire is idempotent");
}

/// Backlog 2e49ef93: retirement ran no tree check, so a parent could be
/// closed over its children, and a pool's own station over the pool. Each
/// is refused naming who still needs it, and a leaf nothing names retires.
#[tokio::test]
async fn a_station_the_tree_stands_on_does_not_retire() {
    let (app, stations, _) = two_desks_sharing_a_pool().await;
    let standing = stations.list_active().await.unwrap();
    let (status, said) = send_text(&app, post("/api/stations/company/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(
        said.contains("station `desk` names parent") && said.contains("station `sibling`"),
        "{said}"
    );
    let (status, said) = send_text(&app, post("/api/stations/sibling/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(
        said.contains("pool `robots:fixture` names station `sibling`"),
        "{said}"
    );
    assert_eq!(stations.list_active().await.unwrap(), standing);
    assert!(stations.recorded_events().is_empty(), "no fact");

    let (status, _) = send(&app, post("/api/stations/desk/retire", "ceo", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn reading_every_queue_does_not_confer_redrawing_one() {
    let (app, stations) = app();
    stations.seed(viable_draft("desk")).unwrap();

    // The reader sees the registry.
    let (status, _) = send(&app, get("/api/stations", "reporter")).await;
    assert_eq!(status, StatusCode::OK);

    // And may not author, publish, or retire.
    for req in [
        post("/api/stations", "reporter", Some(&viable_draft("mine"))),
        post("/api/stations/desk/versions/1/publish", "reporter", None),
        post("/api/stations/desk/retire", "reporter", None),
    ] {
        let uri = req.uri().to_string();
        let (status, _) = send(&app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri} must be gated");
    }
}

/// AN UNPUBLISHED STATION VERSION IS ITS AUTHORS' (backlog 1a4a4d03,
/// second finding). The version reads asked only workflow Read — the
/// basic guest's shipped grant — and served drafts, whose predicates
/// can name an assignee before anyone has decided to route that way. A
/// version that was published is the record of how a queue was drawn,
/// and stays readable; a draft needs an authoring verb on `workflow`.
#[tokio::test]
async fn a_staged_station_is_read_only_by_who_may_author_it() {
    let (app, _) = app();
    send(
        &app,
        post("/api/stations", "ceo", Some(&viable_draft("desk"))),
    )
    .await;
    send(&app, publish("desk", 1)).await;
    let mut v2 = viable_draft("desk");
    v2.version = 2;
    v2.title = "Staged, never published".into();
    let (status, _) = send(&app, post("/api/stations", "ceo", Some(&v2))).await;
    assert_eq!(status, StatusCode::CREATED);

    let statuses = |body: &Value| -> Vec<(i64, String)> {
        body.as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["version"].as_i64().unwrap(),
                    r["status"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let (status, rows) = send(&app, get("/api/stations/desk/versions", "ceo")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        statuses(&rows),
        vec![(1, "active".to_string()), (2, "draft".to_string())],
        "the author reads every row"
    );
    let (status, rows) = send(&app, get("/api/stations/desk/versions", "reporter")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        statuses(&rows),
        vec![(1, "active".to_string())],
        "a reader reads what was published, and no draft"
    );

    let (status, v1) = send(&app, get("/api/stations/desk/versions/1", "reporter")).await;
    assert_eq!(status, StatusCode::OK, "{v1}");
    let (status, body) = send(&app, get("/api/stations/desk/versions/2", "reporter")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, _) = send(&app, get("/api/stations/desk/versions/2", "ceo")).await;
    assert_eq!(status, StatusCode::OK, "the author reads its draft");
}
