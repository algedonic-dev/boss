//! The retire door, `POST /api/credentials/{id}/retire` (backlog
//! eb88a82a): an operator-tier write that stamps `retired_at` and leaves
//! one `credential.retired` fact, refused to every other tier, and to a
//! body that is not `{reason}` with a bounded, non-empty reason, before
//! anything is written.

use super::*;
use crate::credentials::types::RETIRE_REASON_MAX;
use crate::credentials::{CredentialRow, InMemoryCredentials};
use axum::body::Body;
use axum::http::Request;
use boss_policy_client::{AccessTier, User};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const ID: &str = "dauld-github-token";

fn row(id: &str) -> CredentialRow {
    CredentialRow {
        id: id.into(),
        kind: "github-fine-grained-pat".into(),
        issuer: "github".into(),
        principal: "a person's account".into(),
        scopes: json!([]),
        storage_location: "a file on the forge host".into(),
        consumers: json!([]),
        rotation_policy: "on-demand".into(),
        rotated_at: None,
        notes: "RETIRED 2026-09-30".into(),
        retired_at: None,
    }
}

fn header(id: &str, role: &str, tier: AccessTier) -> String {
    serde_json::to_string(&User {
        id: id.into(),
        role: role.into(),
        access_tier: tier,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".into()),
    })
    .unwrap()
}

fn operator() -> String {
    header("emp-ops", "platform-admin", AccessTier::Operator)
}

fn world() -> (Router, Arc<InMemoryCredentials>) {
    let registry = Arc::new(InMemoryCredentials::new(vec![row(ID)]));
    let app = router(CredentialsApiState::new(registry.clone()));
    (app, registry)
}

fn retire(id: &str, body: &str, who: &str) -> Request<Body> {
    Request::post(format!("/api/credentials/{id}/retire"))
        .header("x-boss-user", who)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn json_of(resp: Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn an_operator_retires_a_row_and_the_log_says_so() {
    let (app, registry) = world();
    let resp = app
        .clone()
        .oneshot(retire(ID, r#"{"reason":"nothing reads it"}"#, &operator()))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_of(resp).await;
    assert_eq!(body["recorded"], true);
    assert_eq!(body["kind"], "credential.retired");
    assert!(body["row"]["retired_at"].is_string(), "{body}");
    let events = registry.recorded_events().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "credential.retired");
    assert_eq!(events[0].payload["credential_id"], ID);
    assert_eq!(events[0].payload["retired_by"], events[0].payload["_actor"]);
    assert!(
        events[0].payload["retired_by"]
            .as_str()
            .is_some_and(|a| a.contains("emp-ops")),
        "the actor the request signed with: {}",
        events[0].payload
    );

    // The read door shows it, and a second retire records nothing.
    let read = app
        .clone()
        .oneshot(
            Request::get(format!("/api/credentials/{ID}"))
                .header("x-boss-user", operator())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_of(read).await["retired_at"], body["row"]["retired_at"]);
    let again = app
        .oneshot(retire(ID, r#"{"reason":"again"}"#, &operator()))
        .await
        .unwrap();
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(json_of(again).await["recorded"], false);
    assert_eq!(registry.recorded_events().unwrap().len(), 1);
}

/// The door is operator tier only, like the batch and rotation doors:
/// the probe reader reads the registry and retires nothing, and so does
/// a session of any role, and a caller with no identity at all.
#[tokio::test]
async fn no_tier_but_operator_retires_anything() {
    for (who, h) in [
        (
            "the probe reader",
            Some(header(
                "automation:run-car-probe-reader",
                "audit-readonly",
                AccessTier::Auditor,
            )),
        ),
        (
            "an unelevated platform-admin",
            Some(header("emp-ops", "platform-admin", AccessTier::User)),
        ),
        ("a headerless caller", None),
    ] {
        let (app, registry) = world();
        let mut req = Request::post(format!("/api/credentials/{ID}/retire"))
            .header("content-type", "application/json");
        if let Some(h) = h {
            req = req.header("x-boss-user", h);
        }
        let resp = app
            .oneshot(req.body(Body::from(r#"{"reason":"x"}"#)).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{who}");
        assert!(registry.recorded_events().unwrap().is_empty(), "{who}");
        assert_eq!(
            registry.get(ID).await.unwrap().unwrap().retired_at,
            None,
            "{who}"
        );
    }
}

#[tokio::test]
async fn an_unknown_id_is_a_404_naming_it() {
    let (app, registry) = world();
    let resp = app
        .oneshot(retire(
            "no-such-credential",
            r#"{"reason":"x"}"#,
            &operator(),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&bytes).contains("no-such-credential"));
    assert!(registry.recorded_events().unwrap().is_empty());
}

/// A reason is required, bounded (it rides on a fact the log keeps for
/// ever), and the body names nothing else: a key the shape does not
/// name — a value under any spelling — is refused without being echoed.
#[tokio::test]
async fn a_body_that_is_not_a_bounded_reason_is_refused_before_any_write() {
    let long = format!(r#"{{"reason":"{}"}}"#, "x".repeat(RETIRE_REASON_MAX + 1));
    for body in [
        "{}",
        r#"{"reason":""}"#,
        r#"{"reason":"   "}"#,
        long.as_str(),
        r#"{"reason":"x","token":"fake-value-that-must-not-echo"}"#,
        "not json",
    ] {
        let (app, registry) = world();
        let resp = app.oneshot(retire(ID, body, &operator())).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            &body[..body.len().min(40)]
        );
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(!String::from_utf8_lossy(&bytes).contains("fake-value"));
        assert!(registry.recorded_events().unwrap().is_empty());
        assert_eq!(registry.get(ID).await.unwrap().unwrap().retired_at, None);
    }
}
