use super::*;
use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

const KEY: &[u8] = b"fixture-only verifier key";

async fn post(kind: &str, value: &str) -> Response {
    router(KEY.to_vec().into())
        .oneshot(
            Request::post(VERIFY_PATH)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"kind": kind, "value": value}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn gateway_verifier_refuses_tampered_and_expired_sessions() {
    let session = Session::new("fixture", 3600);
    let mut tampered = session.encode(KEY);
    tampered.insert(0, 'A');
    assert_eq!(
        post("session", &tampered).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let mut expired = session;
    expired.expiry = 0;
    assert_eq!(
        post("session", &expired.encode(KEY)).await.status(),
        StatusCode::UNAUTHORIZED,
    );
}

#[tokio::test]
async fn gateway_verifier_returns_ticket_claims_and_refuses_cross_kind_inputs() {
    let ticket = PresenceTicket {
        i: "fixture-employee".into(),
        s: "fixture-step".into(),
        h: "fixture-shape".into(),
        n: "fixture-nonce".into(),
        e: now_epoch() + 3600,
    };
    let encoded_ticket = ticket.encode(KEY).unwrap();
    let response = post("presence-ticket", &encoded_ticket).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<PresenceTicket>(&body).unwrap(),
        ticket
    );
    assert_eq!(
        post("session", &encoded_ticket).await.status(),
        StatusCode::UNAUTHORIZED,
    );
    let cookie = Session::new("fixture", 3600).encode(KEY);
    assert_eq!(
        post("presence-ticket", &cookie).await.status(),
        StatusCode::UNAUTHORIZED,
    );
}

#[tokio::test]
async fn gateway_verifier_bounds_the_request_body() {
    assert_eq!(
        post("session", &"x".repeat(MAX_VERIFY_BODY)).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE,
    );
}

#[test]
fn gateway_verifier_binds_to_ipv4_loopback_on_its_registered_port() {
    assert_eq!(
        loopback_addr(),
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, boss_ports::GATEWAY_VERIFIER_PORT),
    );
}
