//! Read a presence claim only when it was presented. The gateway verifies
//! the ticket, and this service still judges the step, actor and shape it names.

use axum::http::HeaderMap;
use boss_core::gateway_verifier::{GatewayVerifier, VerifyError};
use boss_core::presence::{HEADER, PresenceTicket, now_epoch};

pub(super) async fn claim(
    verifier: Option<&dyn GatewayVerifier>,
    headers: &HeaderMap,
) -> Option<Result<PresenceTicket, VerifyError>> {
    let header = headers.get(HEADER)?;
    Some(verify(verifier, header).await)
}

async fn verify(
    verifier: Option<&dyn GatewayVerifier>,
    header: &axum::http::HeaderValue,
) -> Result<PresenceTicket, VerifyError> {
    let value = header
        .to_str()
        .map_err(|_| VerifyError::InvalidCredential)?;
    let verifier = verifier.ok_or(VerifyError::Unavailable)?;
    let ticket = verifier.presence(value, now_epoch()).await?;
    if ticket.e <= now_epoch() {
        return Err(VerifyError::InvalidCredential);
    }
    Ok(ticket)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[tokio::test]
    async fn a_claim_requires_a_verifier_but_an_ordinary_write_does_not() {
        let mut headers = HeaderMap::new();
        assert_eq!(claim(None, &headers).await, None);
        headers.insert(HEADER, axum::http::HeaderValue::from_static("fixture"));
        assert_eq!(
            claim(None, &headers).await,
            Some(Err(VerifyError::Unavailable))
        );
    }

    #[test]
    fn jobs_source_does_not_load_or_verify_with_the_gateway_key() {
        fn check(dir: &Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for private_key_operation in [
                        concat!("SESSION_", "KEY_ENV"),
                        concat!("session_key", "_path"),
                        concat!("parse_session", "_key"),
                        concat!("session_claims", "::verify"),
                        concat!("PresenceTicket", "::decode"),
                    ] {
                        assert!(
                            !source.contains(private_key_operation),
                            "{} refers to gateway-only operation {private_key_operation}",
                            path.display()
                        );
                    }
                }
            }
        }
        check(&boss_testing::repo_root().join("crates/core/boss-jobs/src"));
    }
}
