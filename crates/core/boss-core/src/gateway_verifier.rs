//! The gateway answers verification requests on its dedicated loopback listener.
//! Jobs API callers hold the claims returned for this request and no key bytes.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::presence::PresenceTicket;

pub const VERIFY_PATH: &str = "/api/gateway/verify-credential";

// The server's request bound limits the size of any accepted credential.
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// Wire data only. Only a successful listener response builds the verified type.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewaySessionClaims {
    pub policy_id: String,
    pub role: String,
    pub access_tier: String,
    pub department: Option<String>,
    pub territory_account_ids: Vec<String>,
    pub direct_report_ids: Vec<String>,
    pub expiry: u64,
    pub native_client: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VerifiedGatewaySession(std::sync::Arc<GatewaySessionClaims>);

impl VerifiedGatewaySession {
    pub fn claims(&self) -> &GatewaySessionClaims {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    #[error("credential did not verify")]
    InvalidCredential,
    #[error("session verifier unavailable")]
    Unavailable,
}

#[async_trait::async_trait]
pub trait GatewayVerifier: Send + Sync {
    async fn session(&self, cookie: &str, at: u64) -> Result<VerifiedGatewaySession, VerifyError>;
    async fn presence(&self, ticket: &str, at: u64) -> Result<PresenceTicket, VerifyError>;
}

pub struct HttpGatewayVerifier {
    client: reqwest::Client,
    url: String,
}

impl HttpGatewayVerifier {
    pub fn local() -> Result<Self, reqwest::Error> {
        Self::for_port(boss_ports::GATEWAY_VERIFIER_PORT)
    }

    fn for_port(port: u16) -> Result<Self, reqwest::Error> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()?;
        Ok(Self {
            client,
            url: format!("http://{}:{port}{VERIFY_PATH}", Ipv4Addr::LOCALHOST),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test_port(port: u16) -> Result<Self, reqwest::Error> {
        Self::for_port(port)
    }

    async fn verify<T: DeserializeOwned>(&self, kind: &str, value: &str) -> Result<T, VerifyError> {
        let mut reply = self
            .client
            .post(&self.url)
            .json(&serde_json::json!({ "kind": kind, "value": value }))
            .send()
            .await
            .map_err(|_| VerifyError::Unavailable)?;
        match reply.status() {
            reqwest::StatusCode::OK => {}
            reqwest::StatusCode::UNAUTHORIZED => return Err(VerifyError::InvalidCredential),
            _ => return Err(VerifyError::Unavailable),
        }
        let mut body = Vec::new();
        while let Some(chunk) = reply.chunk().await.map_err(|_| VerifyError::Unavailable)? {
            if chunk.len() > MAX_REPLY_BYTES - body.len() {
                return Err(VerifyError::Unavailable);
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| VerifyError::Unavailable)
    }
}

#[async_trait::async_trait]
impl GatewayVerifier for HttpGatewayVerifier {
    async fn session(&self, cookie: &str, at: u64) -> Result<VerifiedGatewaySession, VerifyError> {
        let claims: GatewaySessionClaims = self.verify("session", cookie).await?;
        if claims.expiry <= at {
            return Err(VerifyError::InvalidCredential);
        }
        if claims.policy_id.is_empty()
            || !matches!(claims.access_tier.as_str(), "user" | "operator")
        {
            return Err(VerifyError::Unavailable);
        }
        Ok(VerifiedGatewaySession(std::sync::Arc::new(claims)))
    }

    async fn presence(&self, ticket: &str, at: u64) -> Result<PresenceTicket, VerifyError> {
        let claims: PresenceTicket = self.verify("presence-ticket", ticket).await?;
        if claims.e <= at {
            return Err(VerifyError::InvalidCredential);
        }
        Ok(claims)
    }
}

/// Lets existing integration fixtures exercise authenticating and rejecting
/// their synthetic inputs through the port, with no listener or key file.
#[cfg(feature = "test-support")]
pub struct FixtureGatewayVerifier(Vec<u8>);

#[cfg(feature = "test-support")]
impl FixtureGatewayVerifier {
    pub fn new(key: Vec<u8>) -> Self {
        Self(key)
    }
}

#[cfg(feature = "test-support")]
#[async_trait::async_trait]
impl GatewayVerifier for FixtureGatewayVerifier {
    async fn session(&self, cookie: &str, at: u64) -> Result<VerifiedGatewaySession, VerifyError> {
        let session = crate::session_claims::verify(cookie, &self.0, at)
            .map_err(|_| VerifyError::InvalidCredential)?;
        let wire = session.claims();
        Ok(VerifiedGatewaySession(std::sync::Arc::new(
            GatewaySessionClaims {
                policy_id: session.policy_id().into(),
                role: session.effective_role().into(),
                access_tier: session.access_tier(at).into(),
                department: wire.department.clone(),
                territory_account_ids: wire.territory_account_ids.clone(),
                direct_report_ids: wire.direct_report_ids.clone(),
                expiry: wire.expiry,
                native_client: wire.client.clone(),
            },
        )))
    }

    async fn presence(&self, ticket: &str, at: u64) -> Result<PresenceTicket, VerifyError> {
        PresenceTicket::decode(ticket, &self.0, at).ok_or(VerifyError::InvalidCredential)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, routing::post};
    use serde_json::{Value, json};

    #[tokio::test]
    async fn session_and_presence_use_the_deployed_loopback_envelopes() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let verifier =
            HttpGatewayVerifier::for_test_port(listener.local_addr().unwrap().port()).unwrap();
        let router = Router::new().route(
            VERIFY_PATH,
            post(|Json(request): Json<Value>| async move {
                match request {
                    value if value == json!({"kind":"session","value":"session-fixture"}) => {
                        Json(json!({
                            "policy_id": "emp-fixture",
                            "role": "platform-admin",
                            "access_tier": "user",
                            "department": "platform",
                            "territory_account_ids": ["acct-fixture"],
                            "direct_report_ids": [],
                            "expiry": 20,
                            "native_client": null
                        }))
                    }
                    value if value == json!({"kind":"presence-ticket","value":"ticket-fixture"}) => {
                        Json(json!({"i":"emp-fixture","s":"step-fixture","h":"shape-fixture","n":"nonce-fixture","e":20}))
                    }
                    _ => Json(Value::Null),
                }
            }),
        );
        tokio::select! {
            result = axum::serve(listener, router) => panic!("verifier stopped: {result:?}"),
            () = async {
                let session = verifier.session("session-fixture", 19).await.unwrap();
                assert_eq!(session.claims().policy_id, "emp-fixture");
                assert_eq!(session.claims().access_tier, "user");
                assert_eq!(session.claims().territory_account_ids, ["acct-fixture"]);
                assert_eq!(
                    verifier.presence("ticket-fixture", 19).await.unwrap().s,
                    "step-fixture"
                );
                assert_eq!(
                    verifier.presence("ticket-fixture", 20).await.unwrap_err(),
                    VerifyError::InvalidCredential
                );
                assert_eq!(
                    verifier.session("malformed-reply-fixture", 0).await.unwrap_err(),
                    VerifyError::Unavailable
                );
            } => {}
        }
    }
}
