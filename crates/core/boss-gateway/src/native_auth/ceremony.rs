//! Evidence of the existing elevation ceremony, not another elevation.
//! A nonce and challenge bind its begin; only the verified finish binds
//! the resulting exact browser cookie. A timestamp alone proves neither.
use super::{
    crypto::{self, Purpose},
    http::{cookie, digest, pending},
};
use crate::session::{self, Session};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use serde::{Deserialize, Serialize};

const START_COOKIE: &str = "boss_native_elevation_start";
const FINISH_COOKIE: &str = "boss_native_elevation_finish";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    nonce: String,
    challenge: String,
    browser: String,
    expiry: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Finished {
    nonce: String,
    browser: String,
    expiry: u64,
}

fn append(response: &mut Response, name: &str, value: &str, expiry: u64, at: u64, path: &str) {
    if let Ok(header) = HeaderValue::from_str(&session::set_cookie(
        name,
        value,
        expiry.saturating_sub(at),
        path,
    )) {
        response.headers_mut().append(header::SET_COOKIE, header);
    }
}

/// Called only after the existing elevation begin has minted its actual
/// people-ledger challenge. Without a native pending cookie it does nothing.
pub(crate) fn started(
    response: &mut Response,
    headers: &HeaderMap,
    key: &[u8],
    challenge: &str,
    at: u64,
) {
    let Some(p) = pending(headers, key, at) else {
        return;
    };
    let Some(browser) = cookie(headers, session::COOKIE_NAME) else {
        return;
    };
    let proof = Started {
        nonce: p.nonce,
        challenge: challenge.into(),
        browser: digest(browser),
        expiry: p.expiry,
    };
    if let Ok(value) = crypto::encode(key, Purpose::ElevationStart, &proof) {
        append(
            response,
            START_COOKIE,
            &value,
            proof.expiry,
            at,
            "/api/auth/passkey/elevate",
        );
    }
}

/// Called only after real assertion verification and the existing audited
/// grant. It copies evidence from that grant's actual cookie, never mints
/// a tier or treats a failed/unrecorded grant as successful.
pub(crate) fn finished(
    response: &mut Response,
    headers: &HeaderMap,
    key: &[u8],
    challenge: &str,
    at: u64,
) {
    if response.status() != StatusCode::OK {
        return;
    }
    let Some(p) = pending(headers, key, at) else {
        return;
    };
    let Some(start) = cookie(headers, START_COOKIE)
        .and_then(|v| crypto::decode::<Started>(key, Purpose::ElevationStart, v))
    else {
        return;
    };
    let Some(original) = cookie(headers, session::COOKIE_NAME) else {
        return;
    };
    if start.expiry <= at
        || start.nonce != p.nonce
        || start.challenge != challenge
        || start.browser != digest(original)
    {
        return;
    }
    let Some(value) = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|v| {
            v.split(';')
                .next()
                .and_then(|v| v.strip_prefix("boss_session="))
        })
    else {
        return;
    };
    let Ok(elevated) = Session::decode_at(value, key, at) else {
        return;
    };
    let Ok(original) = Session::decode_at(original, key, at) else {
        return;
    };
    if elevated.access_tier(at) != session::OPERATOR_TIER
        || elevated.native_client().is_some()
        || elevated.employee_id != original.employee_id
        || elevated.expiry != original.expiry
    {
        return;
    }
    let proof = Finished {
        nonce: p.nonce,
        browser: digest(value),
        expiry: p.expiry.min(elevated.expiry),
    };
    if let Ok(value) = crypto::encode(key, Purpose::ElevationFinish, &proof) {
        append(
            response,
            FINISH_COOKIE,
            &value,
            proof.expiry,
            at,
            "/api/auth/native",
        );
        append(
            response,
            START_COOKIE,
            "",
            at,
            at,
            "/api/auth/passkey/elevate",
        );
    }
}

pub(super) fn permits(headers: &HeaderMap, key: &[u8], nonce: &str, at: u64) -> bool {
    let Some(proof) = cookie(headers, FINISH_COOKIE)
        .and_then(|v| crypto::decode::<Finished>(key, Purpose::ElevationFinish, v))
    else {
        return false;
    };
    proof.expiry > at
        && proof.nonce == nonce
        && cookie(headers, session::COOKIE_NAME).is_some_and(|v| proof.browser == digest(v))
}
