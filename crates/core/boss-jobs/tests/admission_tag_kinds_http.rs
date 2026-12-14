use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::publisher::DomainPublisher;
use boss_jobs::InMemoryJobs;
use boss_jobs::http::{JobsApiState, router};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn app() -> Router {
    let bus = RecordingEventBus::new();
    let policy = FakePolicyClient::builder()
        .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
        .allow(
            "platform-admin",
            Action::Create,
            Resource::job(),
            Scope::All,
        )
        .build();
    router(JobsApiState::minimal(
        Arc::new(InMemoryJobs::new()),
        bus.clone(),
        DomainPublisher::new(bus, "jobs"),
        Arc::new(policy),
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

async fn call(app: &Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .header(
                    "x-boss-user",
                    json!({
                        "id": "emp-bootstrap-admin", "role": "platform-admin",
                        "access_tier": "operator", "territory_account_ids": [],
                        "direct_report_ids": [], "department": "platform",
                    })
                    .to_string(),
                )
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

fn packet(metadata: Value) -> Value {
    json!({
        "id": uuid::Uuid::new_v4(),
        "kind": "backlog-item",
        "subject": { "subject_kind": "custom", "id": "/system/policy" },
        "title": "Compare admission tag reads",
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        "metadata": metadata,
        "tags": [],
    })
}

#[tokio::test]
async fn filing_and_reading_use_the_declared_tag_kinds() {
    let app = app();
    let (status, registry) = call(&app, "GET", "/api/jobs/tag-kinds", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{registry}");
    let rows = registry["data"].as_array().expect("tag kinds");
    // The finish line's first clause: the six kinds, each with the key
    // it is recorded under (and the trust area's member of that key).
    let declared: Vec<_> = rows
        .iter()
        .map(|row| {
            (
                row["kind"].as_str().expect("kind"),
                row["metadata_key"].as_str().expect("metadata_key"),
                row["metadata_member"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        declared,
        [
            ("area", "area", None),
            ("company-outcome", "company_outcome", None),
            ("defect-class", "defect_class", None),
            ("trust-area", "trust_boundary", Some("area")),
            ("size", "size", None),
            ("source-lane", "input_channel", None),
        ]
    );
    // The trust area's values are the one trust-area list, read through
    // the one parser boss-cli's marks use (6986138a, design a1ccfebb D1).
    let trust = rows
        .iter()
        .find(|row| row["kind"] == "trust-area")
        .expect("the trust-area kind");
    let compiled: Vec<_> = boss_jobs::trust_areas::compiled()
        .expect("the compiled trust-area list")
        .into_iter()
        .map(|area| area.name)
        .collect();
    assert_eq!(trust["values"], json!(compiled));
    assert_eq!(trust["authority"], "infra/platform/trust-areas.toml");
    // A paused company outcome stays an accepted tag and the read names it
    // as paused, after the active ones (backlog 4cefcaad).
    let outcome = rows
        .iter()
        .find(|row| row["kind"] == "company-outcome")
        .expect("the company-outcome kind");
    assert_eq!(
        outcome["paused"],
        json!([
            "public-front-door",
            "marketing-owns-www",
            "product-owns-catalog",
            "wired-and-measured"
        ])
    );
    assert_eq!(
        outcome["values"],
        json!([
            "development-station",
            "build-runner",
            "non-code-change-path",
            "public-front-door",
            "marketing-owns-www",
            "product-owns-catalog",
            "wired-and-measured",
            "upkeep"
        ])
    );

    let metadata = json!({
        "area": "jobs",
        "company_outcome": "public-front-door",
        "defect_class": "missing-admission-tags",
        "trust_boundary": {"area": "policy", "reason": "The policy changed"},
        "size": "small",
        "input_channel": "design-resolution"
    });
    let (status, created) = call(&app, "POST", "/api/jobs", packet(metadata.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let path = format!("/api/jobs/{}", created["id"].as_str().expect("job id"));
    let (status, job) = call(&app, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(
        job["metadata"]["trust_boundary"],
        metadata["trust_boundary"]
    );
    let tags = json!({
        "area": "jobs", "company-outcome": "public-front-door",
        "defect-class": "missing-admission-tags", "trust-area": "policy",
        "size": "small", "source-lane": "design-resolution"
    });
    assert_eq!(job["tag_values"], tags);
    let (status, list) = call(&app, "GET", "/api/jobs?kind=backlog-item", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["data"][0]["tag_values"], tags);

    let (status, refused) = call(
        &app,
        "POST",
        "/api/jobs",
        packet(json!({"area":"unlisted-admission-area"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["kind"], "area");
    assert_eq!(refused["authority"], "infra/platform/admission-areas.toml");
    // A machine filer's dead letter names the value it sent, not only the
    // dimension that refused it (review b7479adf F5).
    assert_eq!(refused["value"], "unlisted-admission-area");

    let (status, refused) = call(
        &app,
        "POST",
        "/api/jobs",
        packet(json!({"trust_boundary": {"area": "vibes", "reason": "unlisted"}})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    assert_eq!(refused["kind"], "trust-area");
    assert_eq!(refused["authority"], "infra/platform/trust-areas.toml");
    assert_eq!(refused["value"], "vibes");
}

/// The current-truth record is where a filer refused above goes to read
/// why, so it must say that the registry refuses, and where: it said "the
/// registry sorts and admits or refuses nothing" while create_job answered
/// 422 (review b7479adf F1). Whitespace is flattened because the record
/// wraps its prose at any word.
#[test]
fn the_decision_record_says_the_registry_refuses_at_filing() {
    let path = boss_testing::repo_root().join("docs/architecture-decisions.md");
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !flat.contains("admits or refuses nothing"),
        "{} still says the tag registry refuses nothing",
        path.display()
    );
    assert!(
        flat.contains("The registry admits nothing and refuses at filing only"),
        "{} does not say where the tag registry refuses",
        path.display()
    );
}

#[tokio::test]
async fn missing_tag_dimensions_are_explicit_on_old_jobs() {
    let app = app();
    let (status, created) = call(
        &app,
        "POST",
        "/api/jobs",
        packet(json!({"trust_boundary":true})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let path = format!("/api/jobs/{}", created["id"].as_str().expect("job id"));
    let (status, job) = call(&app, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["metadata"]["trust_boundary"], true);
    assert_eq!(
        job["tag_values"],
        json!({"area": null, "company-outcome": "upkeep", "defect-class": null,
               "trust-area": null, "size": null, "source-lane": null})
    );
}
