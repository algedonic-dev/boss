//! Every native proof has its own derived key; none is a session cookie.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    Pending,
    ElevationStart,
    ElevationFinish,
    CodeGrant,
}

impl Purpose {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "boss native-pending v1",
            Self::ElevationStart => "boss native-elevation-start v1",
            Self::ElevationFinish => "boss native-elevation-finish v1",
            Self::CodeGrant => "boss native-code-grant v1",
        }
    }
}

const MAX_PAYLOAD_BYTES: usize = 16 * 1024;

pub(crate) fn encode<T: Serialize>(
    key: &[u8],
    purpose: Purpose,
    value: &T,
) -> Result<String, String> {
    let payload =
        serde_json::to_vec(value).map_err(|_| "native proof encoding failed".to_string())?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err("native proof exceeds its 16 KiB payload budget".into());
    }
    let derived = boss_core::presence::derived_key(key, purpose.label())
        .ok_or("native key derivation failed")?;
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&derived).map_err(|_| "native key invalid".to_string())?;
    let encoded = URL_SAFE_NO_PAD.encode(payload);
    mac.update(encoded.as_bytes());
    Ok(format!(
        "{encoded}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    ))
}
pub(crate) fn decode<T: DeserializeOwned>(key: &[u8], purpose: Purpose, value: &str) -> Option<T> {
    if value.len() > MAX_PAYLOAD_BYTES * 2 {
        return None;
    }
    let (payload, signature) = value.split_once('.')?;
    let derived = boss_core::presence::derived_key(key, purpose.label())?;
    let mut mac = Hmac::<Sha256>::new_from_slice(&derived).ok()?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&URL_SAFE_NO_PAD.decode(signature).ok()?)
        .ok()?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
pub(crate) fn pkce_challenge(verifier: &str) -> Option<String> {
    ((43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b)))
    .then(|| URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn native_proofs_round_trip_only_under_their_own_purpose_and_current_key() {
        let key = b"native-proof-fixture-key";
        let value = json!({"client":"fixture","nonce":"unpredictable fixture","expiry":900});
        for purpose in [
            Purpose::Pending,
            Purpose::ElevationStart,
            Purpose::ElevationFinish,
            Purpose::CodeGrant,
        ] {
            let signed = encode(key, purpose, &value).unwrap();
            assert_eq!(decode::<Value>(key, purpose, &signed), Some(value.clone()));
            assert_eq!(decode::<Value>(b"rotated-key", purpose, &signed), None);
            let tampered = format!("x{signed}");
            assert_eq!(decode::<Value>(key, purpose, &tampered), None);
            assert!(crate::session::Session::decode(&signed, key).is_err());
            for other in [
                Purpose::Pending,
                Purpose::ElevationStart,
                Purpose::ElevationFinish,
                Purpose::CodeGrant,
            ] {
                if other != purpose {
                    assert_eq!(decode::<Value>(key, other, &signed), None);
                }
            }
        }
        let signed = encode(key, Purpose::Pending, &value).unwrap();
        for other in [
            Purpose::ElevationStart,
            Purpose::ElevationFinish,
            Purpose::CodeGrant,
        ] {
            assert_eq!(decode::<Value>(key, other, &signed), None);
        }
        let browser = crate::session::Session::new("fixture", 60).encode(key);
        assert_eq!(decode::<Value>(key, Purpose::Pending, &browser), None);
    }

    #[test]
    fn native_pkce_uses_the_rfc7636_s256_vector_and_the_verifier_grammar() {
        // RFC7636 Appendix B, independently asserted against the codec.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier).as_deref(),
            Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM")
        );
        for invalid in [
            "x".repeat(42),
            "x".repeat(129),
            format!("{}=", "x".repeat(42)),
            "é".repeat(43),
        ] {
            assert_eq!(pkce_challenge(&invalid), None);
        }
    }
}
