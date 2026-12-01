use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::publisher::DomainPublisher;
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::http::{JobsApiState, router};

fn wording_row() -> Value {
    json!({
        "name": "seat-limit-wordings",
        "version": 1,
        "reader": "factory-loop",
        "kind": "seat-limit-wordings",
        "owner_station": "operations",
        "why": "Cover the provider's observed limit messages",
        "value": {
            "codex": {
                "limit_pattern": "rate limit|usage limit|capacity unavailable|high load",
                "limit_examples": ["rate limit exceeded", "Codex is currently experiencing high load."]
            },
            "claude": {
                "limit_pattern": "usage limit|rate_limit|overloaded|limit reached",
                "limit_examples": ["Claude AI usage limit reached"],
                "reset": {
                    "pattern": "resets (?P<reset>[^·]+)",
                    "examples": [{
                        "message": "Claude AI usage limit reached · resets 6am (UTC)",
                        "expected": "6am (UTC)"
                    }]
                }
            }
        }
    })
}

fn app<R: crate::port::JobsRepository + 'static>(jobs: R) -> axum::Router {
    let policy = FakePolicyClient::builder()
        .allow(
            "platform-admin",
            Action::Create,
            Resource::workflow(),
            Scope::All,
        )
        .allow(
            "platform-admin",
            Action::Publish,
            Resource::workflow(),
            Scope::All,
        )
        .allow(
            "draft-author",
            Action::Create,
            Resource::workflow(),
            Scope::All,
        )
        .build();
    let bus = RecordingEventBus::new();
    router(JobsApiState::minimal(
        Arc::new(jobs),
        bus.clone(),
        DomainPublisher::new(bus, "jobs"),
        Arc::new(policy),
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

async fn post(path: &str, role: &str, body: Value) -> (StatusCode, Value) {
    request(app(crate::InMemoryJobs::new()), path, role, body).await
}

async fn request(app: axum::Router, path: &str, role: &str, body: Value) -> (StatusCode, Value) {
    let user = User {
        id: "test-rule-author".to_string(),
        role: role.to_owned(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("operations".to_string()),
    };
    let response = app
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(&user).unwrap())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

const PATH: &str = "/api/rules/_validate";
const PUBLISH: &str = "/api/rules/seat-limit-wordings/publish";
const REVERT: &str = "/api/rules/seat-limit-wordings/revert";

#[tokio::test]
async fn operating_rule_write_requires_publish_authority() {
    let (status, _) = post(PUBLISH, "draft-author", wording_row()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = post(
        REVERT,
        "draft-author",
        json!({"to": 1, "over": 2, "why": "Restore"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn operating_rule_publish_and_revert_write_one_lineage_and_fact() {
    let db = boss_testing::TestDb::new().await;
    let app = app(crate::PgJobs::new(db.pool.clone()));
    let initial = wording_row();
    let (status, written) = request(app.clone(), PUBLISH, "platform-admin", initial.clone()).await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["version"], 1);
    assert_eq!(written["status"], "active");

    let mut next = initial.clone();
    next["why"] = json!("Cover a new wording");
    next["value"]["codex"]["limit_pattern"] = json!("rate limit|high load|try again later");
    next["version"] = json!(3);
    let (status, body) = request(app.clone(), PUBLISH, "platform-admin", next.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["newest_version"], 1);

    next["version"] = json!(2);
    let (first, second) = tokio::join!(
        request(app.clone(), PUBLISH, "platform-admin", next.clone()),
        request(app.clone(), PUBLISH, "platform-admin", next.clone()),
    );
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);

    let (status, reverted) = request(
        app.clone(),
        REVERT,
        "platform-admin",
        json!({"to": 1, "over": 2, "why": "Restore the previous wording"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reverted}");
    assert_eq!(reverted["version"], 3);
    assert_eq!(reverted["value"], initial["value"]);
    let (status, body) = request(
        app,
        REVERT,
        "platform-admin",
        json!({"to": 1, "over": 2, "why": "Restore the previous wording"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["newest_version"], 3);
    let statuses: Vec<(i32, String)> = sqlx::query_as(
        "SELECT version, status FROM operating_rules WHERE name = $1 ORDER BY version",
    )
    .bind("seat-limit-wordings")
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        statuses,
        vec![
            (1, "retired".into()),
            (2, "retired".into()),
            (3, "active".into())
        ]
    );
    let facts: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE kind = $1 ORDER BY (payload->>'new_version')::int",
    )
    .bind("rules.rule.published")
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(facts.len(), 3);
    assert_eq!(facts[0]["prior_version"], Value::Null);
    assert_eq!(facts[0]["_actor"], "test-rule-author");
    assert_eq!(facts[2]["prior_version"], 2);
    assert_eq!(facts[2]["reverted_from"], 1);
    assert_eq!(facts[2]["why"], "Restore the previous wording");
    assert_eq!(facts[2]["diff"]["value"]["before"], next["value"]);
    assert_eq!(facts[2]["diff"]["value"]["after"], initial["value"]);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn operating_rule_write_refuses_held_and_invalid_values_without_a_fact() {
    let db = boss_testing::TestDb::new().await;
    let app = app(crate::PgJobs::new(db.pool.clone()));
    let mut row = wording_row();
    row["kind"] = json!("seat-standby-roster");
    assert_eq!(
        request(app.clone(), PUBLISH, "platform-admin", row).await.0,
        StatusCode::FORBIDDEN
    );
    let mut row = wording_row();
    row["name"] = json!("seat-standby-roster");
    assert_eq!(
        request(
            app.clone(),
            "/api/rules/seat-standby-roster/publish",
            "platform-admin",
            row
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(
            app.clone(),
            "/api/rules/company-outcomes/revert",
            "platform-admin",
            json!({"to": 1, "over": 2, "why": "Restore"}),
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut row = wording_row();
    row["kind"] = json!("unknown");
    assert_eq!(
        request(app.clone(), PUBLISH, "platform-admin", row).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut row = wording_row();
    row["value"]["codex"]["limit_pattern"] = json!("(");
    assert_eq!(
        request(app, PUBLISH, "platform-admin", row).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind("rules.rule.published")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn operating_rule_revert_revalidates_a_preexisting_published_value() {
    let db = boss_testing::TestDb::new().await;
    sqlx::query(
        "INSERT INTO operating_rules (name, version, status, reader, kind, owner_station, value, why)
         VALUES ('seat-limit-wordings', 1, 'retired', 'factory-loop', 'seat-limit-wordings',
                 'operations', '{}', 'Predates the current validator')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let app = app(crate::PgJobs::new(db.pool.clone()));
    let mut next = wording_row();
    next["version"] = json!(2);
    assert_eq!(
        request(app.clone(), PUBLISH, "platform-admin", next)
            .await
            .0,
        StatusCode::OK
    );
    let (status, body) = request(
        app,
        REVERT,
        "platform-admin",
        json!({"to": 1, "over": 2, "why": "Restore old data"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let active: i32 =
        sqlx::query_scalar("SELECT version FROM operating_rules WHERE status = 'active'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(active, 2);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn operating_rule_outbox_refusal_rolls_back_the_active_version() {
    let db = boss_testing::TestDb::new().await;
    let app = app(crate::PgJobs::new(db.pool.clone()));
    let mut row = wording_row();
    assert_eq!(
        request(app.clone(), PUBLISH, "platform-admin", row.clone())
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query(
        "ALTER TABLE event_outbox ADD CHECK (kind <> 'rules.rule.published' OR payload->>'new_version' = '1')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    row["version"] = json!(2);
    assert_eq!(
        request(app, PUBLISH, "platform-admin", row).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let versions: Vec<(i32, String)> =
        sqlx::query_as("SELECT version, status FROM operating_rules")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(versions, vec![(1, "active".into())]);
}

#[tokio::test]
async fn operating_rule_accepts_a_typed_wording_row_through_the_api() {
    let (status, body) = post(PATH, "platform-admin", wording_row()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"ok": true, "problems": []}));
}

#[tokio::test]
async fn operating_rule_dry_run_requires_authoring_permission() {
    let (status, _) = post(PATH, "reader", wording_row()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn operating_rule_refuses_unregistered_kinds_and_authority_fields() {
    let mut row = wording_row();
    row["kind"] = json!("seat-standby-roster");
    let (status, body) = post(PATH, "platform-admin", row).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    assert!(
        body["problems"][0]
            .as_str()
            .unwrap()
            .contains("unregistered rule kind")
    );
    let mut row = wording_row();
    row["value"]["claude"]["grant"] = json!({"action": "publish", "resource": "workflow"});
    let (status, body) = post(PATH, "platform-admin", row).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    assert!(
        body["problems"][0]
            .as_str()
            .unwrap()
            .contains("unknown field")
    );
}

#[tokio::test]
async fn operating_rule_checks_compilation_and_examples() {
    for (field, value, error) in [
        ("limit_pattern", json!("("), "does not compile"),
        ("limit_pattern", json!(".*"), "matches an empty message"),
        (
            "limit_examples",
            json!(["not a provider failure"]),
            "does not match limit example",
        ),
    ] {
        let mut row = wording_row();
        row["value"]["codex"][field] = value;
        let (status, body) = post(PATH, "platform-admin", row).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], false);
        assert!(
            body["problems"][0].as_str().unwrap().contains(error),
            "{body}"
        );
    }
    let mut row = wording_row();
    row["value"]["claude"]["reset"]["examples"][0]["expected"] = json!("7am (UTC)");
    let (status, body) = post(PATH, "platform-admin", row).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);
    assert!(
        body["problems"][0]
            .as_str()
            .unwrap()
            .contains("does not extract")
    );
}

#[tokio::test]
async fn operating_rule_refuses_invalid_envelopes_and_oversized_requests() {
    let mut row = wording_row();
    row["version"] = json!(0);
    let (status, body) = post(PATH, "platform-admin", row).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], false);

    let mut row = wording_row();
    row["why"] = json!("x".repeat(20_000));
    let (status, _) = post(PATH, "platform-admin", row).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}
