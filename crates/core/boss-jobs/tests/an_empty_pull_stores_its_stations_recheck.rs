//! AN EMPTY PULL IS STORED WHERE ITS STATION SERVES A RECHECK (design
//! ecc45bb1 Q1, item 2ae53ee2), through the in-memory adapter.
//!
//! The pool runner settles a pull only on its request's own original. Cars
//! 82ff8819 and 1625cb57 shipped the readers (the receipt door, a replayed
//! Empty answering 204, `PullReceipt::from_native`), but nothing wrote one:
//! a pull that found the build station empty stored nothing, the receipt
//! door answered 404, and the runner would pull, and launch, again on
//! every tick. Now a station that serves `empty_recheck_minutes` stores the
//! Empty original under the request with `check_at` that far ahead, plus
//! one `jobs.station.pull_empty` fact, and still answers 204. A station
//! that serves none stores nothing, as before. The Postgres half is in
//! station_claim_next_pg.rs.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::JobsRepository;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::station_queue::{StationPredicate, StepMatch};
use boss_jobs::{
    InMemoryJobs, InMemoryStations, InMemoryWorkflows, StationKind, StationRegistry, StationSpec,
    WorkflowRegistry,
};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

fn user_header(id: &str) -> String {
    serde_json::to_string(&User {
        id: id.to_string(),
        role: "ceo".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

/// An active station whose predicate no packet here matches, serving
/// `recheck` minutes or none.
fn empty_station(name: &str, recheck: Option<u32>) -> StationSpec {
    let mut s = StationSpec::draft(
        name,
        "An empty station",
        StationKind::Group,
        StationPredicate {
            kind: Some("nothing-is-this-kind".into()),
            step: Some(StepMatch {
                slug: Some("work".into()),
                status_in: vec![boss_core::job::StepStatus::Ready],
                ..Default::default()
            }),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s.empty_recheck_minutes = recheck;
    s
}

fn app() -> (axum::Router, Arc<InMemoryJobs>) {
    let stations = Arc::new(InMemoryStations::new());
    stations
        .seed(empty_station("recheck-dock", Some(5)))
        .unwrap();
    stations.seed(empty_station("silent-dock", None)).unwrap();
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    let jobs = Arc::new(InMemoryJobs::for_selection_fixture());
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(stations as Arc<dyn StationRegistry>),
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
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

async fn pull(app: &axum::Router, station: &str, request_id: uuid::Uuid) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("/api/stations/{station}/claim-next"))
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn receipt_door(app: &axum::Router, request_id: uuid::Uuid) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/api/stations/claims/{request_id}"))
                .header("x-boss-user", user_header("emp-ceo"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn pull_empty_facts(jobs: &InMemoryJobs) -> Vec<boss_core::event::Event> {
    jobs.recorded_events()
        .into_iter()
        .filter(|event| event.kind == boss_jobs::events::STATION_PULL_EMPTY)
        .collect()
}

fn at(receipt: &serde_json::Value, key: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(receipt[key].as_str().unwrap_or_default())
        .unwrap_or_else(|error| panic!("`{key}` is not a time: {error}: {receipt}"))
        .with_timezone(&chrono::Utc)
}

#[tokio::test]
async fn an_empty_pull_stores_an_empty_original_at_the_stations_recheck_and_answers_204() {
    let (app, jobs) = app();
    let request_id = uuid::Uuid::new_v4();
    let (status, body) = pull(&app, "recheck-dock", request_id).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    let stored = jobs
        .station_claim_receipt(request_id)
        .await
        .unwrap()
        .expect("the empty pull stored its original under the request");
    assert!(stored.is_empty_pull(), "{}", stored.json());
    assert_eq!(stored["actor"], "emp-ceo");
    assert_eq!(stored["request_id"], serde_json::json!(request_id));
    assert_eq!(stored["station"]["name"], "recheck-dock");
    assert_eq!(stored["station"]["empty_recheck_minutes"], 5);
    assert_eq!(
        at(&stored, "check_at") - at(&stored, "judged_at"),
        chrono::TimeDelta::minutes(5),
        "check_at is the station's own interval past the pull"
    );

    let facts = pull_empty_facts(&jobs);
    assert_eq!(facts.len(), 1, "one fact conserves the original");
    assert_eq!(facts[0].payload["receipt_json"], stored.json());
    assert_eq!(stored["event_id"], serde_json::json!(facts[0].id));

    let (status, door) = receipt_door(&app, request_id).await;
    assert_eq!(status, StatusCode::OK, "{door}");
    assert_eq!(door, stored.json(), "the door serves the stored bytes");

    // A replay of the same request answers as the pull did and writes
    // nothing more.
    let (status, body) = pull(&app, "recheck-dock", request_id).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(pull_empty_facts(&jobs).len(), 1);
    assert_eq!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .unwrap()
            .json(),
        stored.json()
    );

    // A later pull is a new request with an original of its own.
    let next = uuid::Uuid::new_v4();
    let (status, _) = pull(&app, "recheck-dock", next).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(pull_empty_facts(&jobs).len(), 2);
}

/// A station that serves no interval stores no Empty original: a
/// `check_at` nobody declared would be a number of the store's own that
/// the runner then obeys (rule 33fbff95). Its empty pull answers 204 and
/// writes nothing, exactly as every station did before.
#[tokio::test]
async fn a_station_serving_no_recheck_stores_nothing_for_an_empty_pull() {
    let (app, jobs) = app();
    let before = jobs.recorded_events().len();
    let request_id = uuid::Uuid::new_v4();
    let (status, body) = pull(&app, "silent-dock", request_id).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(jobs.recorded_events().len(), before, "nothing recorded");
    let (status, door) = receipt_door(&app, request_id).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{door}");
}
