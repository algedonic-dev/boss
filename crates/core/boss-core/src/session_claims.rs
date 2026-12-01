//! The gateway session's shared wire and verifier (f623e425, oldest6c).
//! A wire value is untrusted data. Only HMAC verification creates verified
//! claims; issuance and operator elevation remain private to the gateway.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

pub const COOKIE_NAME: &str = "boss_session";

/// Serialization data, never evidence that a session was authenticated.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionWire {
    #[serde(rename = "u")]
    pub username: String,
    #[serde(rename = "e")]
    pub expiry: u64,
    #[serde(rename = "r", default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(rename = "i", default, skip_serializing_if = "Option::is_none")]
    pub employee_id: Option<String>,
    #[serde(rename = "t", default = "user_tier")]
    pub access_tier: String,
    #[serde(
        rename = "ea",
        default,
        deserialize_with = "readable_instant",
        skip_serializing_if = "Option::is_none"
    )]
    pub elevated_at: Option<u64>,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(rename = "tp", default, skip_serializing_if = "Vec::is_empty")]
    pub territory_account_ids: Vec<String>,
    #[serde(rename = "dr", default, skip_serializing_if = "Vec::is_empty")]
    pub direct_report_ids: Vec<String>,
    /// The registered native client; absent on legacy/browser sessions.
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}
fn user_tier() -> String {
    "user".into()
}
/// An instant that is not a whole number of seconds is no instant: the
/// session still decodes, at the user tier, and stays signed in.
fn readable_instant<'de, D: Deserializer<'de>>(value: D) -> Result<Option<u64>, D::Error> {
    Ok(serde_json::Value::deserialize(value)?.as_u64())
}

/// How long an elevation lasts, from its assertion (design 2cb6256f Q3,
/// David 2026-09-28). There is no revocation list: this bound is the
/// revocation, so it holds for every copy of the cookie.
pub const ELEVATION_SECONDS: u64 = 60 * 60;

/// THE TIER A SESSION ACTS AT, at `at`: "operator" through the hour after
/// its elevation and "user" at every other instant. A missing instant and
/// one ahead of the clock are no elevation, so a clock that cannot be read
/// (epoch 0) answers "user" as well. The one rule; the gateway's `Session`
/// and [`VerifiedSession`] both ask it (2a228d0c).
pub fn tier_at(stored: &str, elevated_at: Option<u64>, at: u64) -> &'static str {
    let elevated = elevated_at
        .and_then(|since| at.checked_sub(since))
        .is_some_and(|age| age <= ELEVATION_SECONDS);
    if stored == "operator" && elevated {
        "operator"
    } else {
        "user"
    }
}

/// When an elevation made at `elevated_at` ends: the hour, or the
/// session's own expiry where that comes first.
pub fn elevation_ends_at(elevated_at: u64, expiry: u64) -> u64 {
    elevated_at.saturating_add(ELEVATION_SECONDS).min(expiry)
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("malformed cookie")]
    Malformed,
    #[error("signature mismatch")]
    BadSignature,
    #[error("session expired")]
    Expired,
}

/// No Deserialize, public field, or constructor from a wire payload.
#[derive(Debug, Clone)]
pub struct VerifiedSession(SessionWire);
impl VerifiedSession {
    pub fn claims(&self) -> &SessionWire {
        &self.0
    }
    pub fn policy_id(&self) -> &str {
        self.0.employee_id.as_deref().unwrap_or(&self.0.username)
    }
    pub fn effective_role(&self) -> &str {
        crate::roles::effective_role(self.0.role.as_deref())
    }
    /// The tier at `at` ([`tier_at`]), which a reader must name.
    pub fn access_tier(&self, at: u64) -> &'static str {
        tier_at(&self.0.access_tier, self.0.elevated_at, at)
    }
}

/// Preserve the deployed gateway signature: HMAC covers base64url payload.
pub fn verify(value: &str, key: &[u8], at: u64) -> Result<VerifiedSession, SessionError> {
    let (payload, signature) = value.split_once('.').ok_or(SessionError::Malformed)?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| SessionError::Malformed)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| SessionError::Malformed)?;
    mac.update(payload.as_bytes());
    if mac.finalize().into_bytes().ct_eq(&signature).unwrap_u8() != 1 {
        return Err(SessionError::BadSignature);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| SessionError::Malformed)?;
    let wire: SessionWire = serde_json::from_slice(&bytes).map_err(|_| SessionError::Malformed)?;
    if wire.expiry <= at {
        return Err(SessionError::Expired);
    }
    Ok(VerifiedSession(wire))
}

/// A signer request names exactly one session across all Cookie headers.
/// Selecting the first of duplicate cookies makes identity order-dependent.
pub fn unique_cookie<'a>(
    headers: impl IntoIterator<Item = &'a str>,
) -> Result<Option<&'a str>, SessionError> {
    let mut value = None;
    for header in headers {
        for pair in header.split(';') {
            if pair.trim() == COOKIE_NAME {
                return Err(SessionError::Malformed);
            }
            if let Some((name, candidate)) = pair.trim().split_once('=')
                && name == COOKIE_NAME
            {
                if value.is_some() || candidate.is_empty() {
                    return Err(SessionError::Malformed);
                }
                value = Some(candidate);
            }
        }
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// The bound itself (design 2cb6256f Q3): operator through second
    /// 3,600, user from second 3,601, and user for every elevation that
    /// is missing, ahead of the clock, or beyond counting.
    #[test]
    fn operator_tier_ends_one_hour_after_its_elevation() {
        const T: u64 = 1_700_000_000;
        assert_eq!(ELEVATION_SECONDS, 3600);
        for (stored, elevated_at, at, tier) in [
            ("operator", Some(T), T, "operator"),
            ("operator", Some(T), T + 3600, "operator"),
            ("operator", Some(T), T + 3601, "user"),
            ("operator", Some(T), u64::MAX, "user"),
            ("operator", Some(T), T - 1, "user"),
            ("operator", Some(u64::MAX), T, "user"),
            ("operator", Some(T), 0, "user"),
            ("operator", None, T, "user"),
            ("user", Some(T), T, "user"),
            ("Operator", Some(T), T, "user"),
            ("", Some(T), T, "user"),
        ] {
            assert_eq!(
                tier_at(stored, elevated_at, at),
                tier,
                "{stored:?} elevated {elevated_at:?} read at {at}"
            );
        }
        assert_eq!(elevation_ends_at(T, T + 86_400), T + 3600);
        assert_eq!(elevation_ends_at(T, T + 600), T + 600);
        assert_eq!(elevation_ends_at(u64::MAX, 7), 7);
    }
    /// A signed session whose instant cannot be read is a user-tier
    /// session, not a refused one: nobody is signed out by it.
    #[test]
    fn an_unreadable_elevation_is_a_user_tier_session() {
        for ea in [
            serde_json::json!("1700000000"),
            serde_json::json!(-1),
            serde_json::json!(1_700_000_000.5),
            serde_json::json!(true),
            serde_json::json!([1]),
            serde_json::json!({}),
            serde_json::Value::Null,
        ] {
            let wire: SessionWire = serde_json::from_value(
                serde_json::json!({"u":"fixture","e":900,"t":"operator","ea":ea}),
            )
            .unwrap();
            assert_eq!(wire.elevated_at, None, "{ea}");
            assert_eq!(VerifiedSession(wire).access_tier(1), "user", "{ea}");
        }
    }
    #[test]
    fn a_native_client_marker_round_trips_without_changing_legacy_sessions() {
        let native = serde_json::json!({"u":"fixture","e":900,"t":"user","c":"fixture-client"});
        let wire: SessionWire = serde_json::from_value(native).unwrap();
        assert_eq!(serde_json::to_value(&wire).unwrap()["c"], "fixture-client");
        let legacy: SessionWire =
            serde_json::from_value(serde_json::json!({"u":"fixture","e":900,"t":"user"})).unwrap();
        assert!(serde_json::to_value(legacy).unwrap().get("c").is_none());
    }
    #[test]
    fn a_bare_named_session_never_selects_another_cookie() {
        for headers in [
            vec!["boss_session; boss_session=valid"],
            vec!["boss_session=valid; boss_session"],
            vec!["boss_session", "boss_session=valid"],
            vec!["boss_session=valid", "boss_session"],
        ] {
            assert_eq!(unique_cookie(headers), Err(SessionError::Malformed));
        }
        assert_eq!(
            unique_cookie(["unrelated; boss_session=valid"]),
            Ok(Some("valid"))
        );
    }

    #[tokio::test]
    async fn a_loopback_verifier_refusal_is_not_a_verified_session() {
        use crate::gateway_verifier::{GatewayVerifier, HttpGatewayVerifier, VerifyError};

        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().route(
            crate::gateway_verifier::VERIFY_PATH,
            axum::routing::post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
        let verifier = HttpGatewayVerifier::for_test_port(port).unwrap();
        let (result, ()) = tokio::join!(verifier.session("fixture", 0), async {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                })
                .await
                .unwrap();
        });
        assert_eq!(result.unwrap_err(), VerifyError::Unavailable);
    }
}
