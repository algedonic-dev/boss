//! The additive loopback credential verifier (design 556ed190).

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State, rejection::JsonRejection};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use boss_core::gateway_verifier::GatewaySessionClaims;
use boss_core::presence::{PresenceTicket, now_epoch};
use serde::Deserialize;

use crate::session::Session;

pub use boss_core::gateway_verifier::VERIFY_PATH;

// A request carries one token. Allow headroom for signed session scopes
// while keeping credential parsing and claims serialization bounded.
const MAX_VERIFY_BODY: usize = 64 * 1024;

pub fn loopback_addr() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, boss_ports::GATEWAY_VERIFIER_PORT)
}

/// This router belongs only to the verifier's dedicated listener.
pub fn router(session_key: Arc<[u8]>) -> Router {
    Router::new()
        .route(VERIFY_PATH, post(verify))
        .layer(DefaultBodyLimit::max(MAX_VERIFY_BODY))
        .with_state(session_key)
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
enum Credential {
    Session(String),
    PresenceTicket(String),
}

async fn verify(
    State(session_key): State<Arc<[u8]>>,
    request: Result<Json<Credential>, JsonRejection>,
) -> Result<Response, StatusCode> {
    // Reject malformed envelopes without reflecting input or parser text.
    let Json(credential) = request.map_err(|reason| reason.status())?;
    let at = now_epoch();
    let mut reply = match credential {
        Credential::Session(value) => {
            let session = Session::decode_at(&value, &session_key, at)
                .map_err(|_| StatusCode::UNAUTHORIZED)?;
            Json(GatewaySessionClaims {
                policy_id: session.policy_id().into(),
                role: session.effective_role().into(),
                access_tier: session.access_tier(at).into(),
                department: session.department.clone(),
                territory_account_ids: session.territory_account_ids.clone(),
                direct_report_ids: session.direct_report_ids.clone(),
                expiry: session.expiry,
                native_client: session.native_client().map(str::to_owned),
            })
            .into_response()
        }
        Credential::PresenceTicket(value) => {
            let claims =
                PresenceTicket::decode(&value, &session_key, at).ok_or(StatusCode::UNAUTHORIZED)?;
            Json(claims).into_response()
        }
    };
    reply
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(reply)
}

#[cfg(test)]
mod tests;
