//! Every station has an admission queue by default, and it answers.
//!
//! WHY (backlog 72912818; design 689d1f7f; David 2026-11-08 ~23:35Z:
//! "Every station has an admission priority queue by default, so that is
//! where any other stations can send a completed job step when the next
//! address is that station"). The rule is folded into
//! docs/design/factory-taxonomy-v2.md as R13. Its first half is true on
//! main and this file pins it, at the consuming layer — the URL a sender,
//! a claimant and the station page all ask:
//!
//! - every station `GET /api/stations` lists — the platform bundle's rows
//!   AND the stations the protocols project — answers
//!   `GET /api/stations/{name}/queue` with 200, names itself, and echoes a
//!   non-empty discipline, the one its row declares;
//! - a row that declares no discipline is ordered `priority, then age`, so
//!   no row has to declare a queue to have one;
//! - a name nothing lists is refused 404, so the 200s above are not a route
//!   that answers every name.
//!
//! Its second half — completing a step SENDS the packet to the next
//! station's admission queue and releases what the sender allocated, in
//! one recorded act — is decided and not built as one mechanism; the doc
//! says so, and nothing here claims it.
//!
//! No database: the bundle is read from `infra/platform/stations/`, the
//! protocols from the platform workflow seed, both into in-memory
//! registries behind the real router.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::seed_loader::{load_stations, parse_stations};
use boss_jobs::station_queue::{DisciplineKey, default_discipline};
use boss_jobs::station_seed::platform_stations_path;
use boss_jobs::{
    InMemoryJobs, InMemoryStations, InMemoryWorkflows, StationRegistry, StationSpec,
    WorkflowRegistry,
};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

fn bundle() -> Vec<StationSpec> {
    load_stations(platform_stations_path()).expect("the platform station bundle parses")
}

// The real type, serialised — never a hand-built copy of its wire shape
// (7c3649e2).
fn user_header() -> String {
    serde_json::to_string(&User {
        id: "emp-ceo".to_string(),
        role: "ceo".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: None,
    })
    .expect("a User always serialises")
}

/// The real router over the platform bundle and the platform protocols,
/// with a caller allowed to read every packet: a refusal below is the
/// station's, never the caller's scope.
fn app() -> axum::Router {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in boss_jobs::registry::seedable_platform_workflows() {
        kinds.seed(spec).expect("a platform protocol seeds");
    }
    let stations = Arc::new(InMemoryStations::new());
    for spec in bundle() {
        stations.seed(spec).expect("a bundle row seeds");
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(stations as Arc<dyn StationRegistry>),
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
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

async fn get(app: &axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("x-boss-user", user_header())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// Every listed station answers its admission queue, ordered by the
/// discipline its row declares. One failure list, naming every offender,
/// rather than stopping at the first.
#[tokio::test]
async fn every_listed_station_answers_its_admission_queue() {
    let app = app();
    let (status, listing) = get(&app, "/api/stations").await;
    assert_eq!(status, StatusCode::OK, "the listing answers: {listing:#}");
    let listed: Vec<&serde_json::Value> = listing["data"]
        .as_array()
        .expect("the listing carries data")
        .iter()
        .collect();

    // CONTROL, before any queue counts: the listing holds every bundle row
    // and at least one projected station. An empty or partial listing
    // would make the loop below pass over nothing (rule 21.2: an empty
    // read is not a fact).
    let names: Vec<&str> = listed.iter().filter_map(|s| s["name"].as_str()).collect();
    let bundle = bundle();
    assert!(!bundle.is_empty(), "the bundle holds stations");
    for row in &bundle {
        assert!(
            names.contains(&row.name.as_str()),
            "bundle row `{}` is absent from the listing: {names:?}",
            row.name
        );
    }
    assert!(
        listed.iter().any(|s| s["kind"] == "constraint"),
        "no projected station is listed, so the projection half is unexercised: {names:?}"
    );

    let mut failures = Vec::new();
    for station in &listed {
        let name = station["name"]
            .as_str()
            .expect("a listed station has a name");
        let (status, queue) = get(&app, &format!("/api/stations/{name}/queue")).await;
        if status != StatusCode::OK {
            failures.push(format!("{name}: queue answered {status}: {queue}"));
            continue;
        }
        if queue["station"] != name {
            failures.push(format!("{name}: queue names `{}`", queue["station"]));
        }
        let discipline = queue["discipline"].as_array().cloned().unwrap_or_default();
        if discipline.is_empty() {
            failures.push(format!("{name}: queue declares no discipline: {queue}"));
        }
        if queue["discipline"] != station["discipline"] {
            failures.push(format!(
                "{name}: queue orders by {} but its row declares {}",
                queue["discipline"], station["discipline"]
            ));
        }
        if queue["total"].as_u64().is_none() {
            failures.push(format!("{name}: queue carries no total: {queue}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} listed stations do not answer an admission queue:\n{}",
        failures.len(),
        listed.len(),
        failures.join("\n")
    );

    // CONTROL: the route does not answer every name.
    let (status, _) = get(&app, "/api/stations/no-such-station-72912818/queue").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a name nothing lists has no queue"
    );
}

/// A row that declares no discipline still has a queue, ordered
/// `priority, then age`: no row needs to declare one, and a row that
/// declares one overrides it.
#[test]
fn a_row_that_declares_no_discipline_is_ordered_priority_then_age() {
    let undeclared = "\
[[station]]
name = \"x\"
version = 1
status = \"active\"
title = \"X\"
kind = \"group\"
[station.predicate]
kind = \"ship-a-change\"
";
    let rows = parse_stations(undeclared, "x.toml").expect("a row without a discipline parses");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].discipline,
        vec![DisciplineKey::Priority, DisciplineKey::Age],
        "the default admission order is priority, then age"
    );
    assert_eq!(rows[0].discipline, default_discipline());

    let declared = undeclared.replace(
        "kind = \"group\"\n",
        "kind = \"group\"\ndiscipline = [\"recency\"]\n",
    );
    let rows = parse_stations(&declared, "x.toml").expect("a row declaring one parses");
    assert_eq!(
        rows[0].discipline,
        vec![DisciplineKey::Recency],
        "a row's own discipline overrides the default"
    );
}
