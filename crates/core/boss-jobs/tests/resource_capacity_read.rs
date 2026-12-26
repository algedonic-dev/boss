//! The read uses reservations, not open-run counts or native-worker guesses.
use axum::http::StatusCode;
use boss_core::{actor::ActorId, port::EventBus, publisher::DomainPublisher};
use boss_jobs::{
    InMemoryJobs,
    http::{JobsApiState, router},
    pools::{InMemoryPools, PoolRegistry},
};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn current_capacity_is_known_empty_and_unknown_is_not_zero() {
    let pools = Arc::new(InMemoryPools::default());
    let now = chrono::Utc::now();
    for (name, capacity) in [
        ("robots:sol", json!({"state":"configured","amount":"4"})),
        ("budget:robots", json!({"state":"unknown"})),
    ] {
        pools.publish_declared(serde_json::from_value(json!({"name":name,"version":1,"status":"active","unit":"slot","kind":"flow","capacity":capacity,"created_at":now})).unwrap(),&ActorId::automation("capacity-fixture"),now).await.unwrap();
    }
    let root = "00b04483-90c6-46b9-b911-8e19d2a0b410";
    let station = serde_json::from_value(json!({
        "name":"algedonic","version":1,"status":"active","title":"Algedonic",
        "kind":"group","predicate":{"tags_any":["station:algedonic"]},
        "id":root,"mode":"standing","created_at":now
    }))
    .unwrap();
    let jobs = Arc::new(
        InMemoryJobs::new()
            .with_resource_pools(pools)
            .with_station_rows(vec![station]),
    );
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("narrow", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let app = router(JobsApiState::minimal(
        jobs,
        bus,
        DomainPublisher::new(events, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let narrow = TestRequest::get("/api/claims/capacity?station=no-such-capacity-station")
        .as_user("emp-reader", "narrow")
        .send(&app)
        .await;
    narrow.assert_status(StatusCode::FORBIDDEN);
    for suffix in ["?as_of=1", "?limit=1", "?window=1h"] {
        TestRequest::get(format!("/api/claims/capacity{suffix}"))
            .as_user("emp-reader", "operator")
            .send(&app)
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    let invalid = TestRequest::get("/api/claims/capacity?station=no-such-capacity-station")
        .as_user("emp-reader", "operator")
        .send(&app)
        .await;
    invalid.assert_status(StatusCode::BAD_REQUEST);
    assert!(invalid.body_text().contains("no-such-capacity-station"));
    for selector in ["algedonic", root] {
        let selected = TestRequest::get(format!("/api/claims/capacity?station={selector}"))
            .as_user("emp-reader", "operator")
            .send(&app)
            .await;
        selected.assert_status(StatusCode::OK);
        let selected: serde_json::Value = selected.assert_json();
        assert_eq!(selected["complete"], true);
        assert_eq!(selected["station"], "algedonic");
    }
    let response = TestRequest::get("/api/claims/capacity")
        .as_user("emp-reader", "operator")
        .send(&app)
        .await;
    response.assert_status(StatusCode::OK);
    let body: serde_json::Value = response.assert_json();
    assert_eq!(body["complete"], true, "{body}");
    assert_eq!(body["total_claims"], 0);
    let rows = body["pools"].as_array().unwrap();
    let sol = rows
        .iter()
        .find(|p| p["pool"]["name"] == "robots:sol")
        .unwrap();
    assert_eq!(sol["held"], "0");
    assert_eq!(sol["unreserved"], "4");
    let unknown = rows
        .iter()
        .find(|p| p["pool"]["name"] == "budget:robots")
        .unwrap();
    assert!(unknown["unreserved"].is_null());
    assert_eq!(unknown["unavailable"], "capacity-unknown");
    assert!(body["physical_use"].is_null());
}

#[tokio::test]
async fn current_capacity_refuses_an_overfull_snapshot_instead_of_summing_a_page() {
    let pools = Arc::new(InMemoryPools::default());
    let now = chrono::Utc::now();
    for i in 0..4097 {
        pools.publish_declared(serde_json::from_value(json!({"name":format!("meter-{i}"),"version":1,"status":"active","unit":"slot","kind":"flow","capacity":{"state":"configured","amount":"1"},"created_at":now})).unwrap(),&ActorId::automation("capacity-fixture"),now).await.unwrap();
    }
    let jobs = Arc::new(InMemoryJobs::new().with_resource_pools(pools));
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let app = router(JobsApiState::minimal(
        jobs,
        bus,
        DomainPublisher::new(events, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let response = TestRequest::get("/api/claims/capacity")
        .as_user("emp-reader", "operator")
        .send(&app)
        .await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.body_text().contains("no partial total"));
}
