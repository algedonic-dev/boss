//! HMAC-signed session cookies.
//!
//! Wire format: `base64url(payload_json).base64url(hmac_sha256(payload_base64url, key))`
//!
//! Payload carries the authenticated username and an absolute expiry.
//! Verification is constant-time and rejects expired tokens.
//! The session key is a random 32-byte value loaded from disk at startup.
//!
//! The SAME construction signs presence tickets, so the two are told apart
//! by KEY, never by field names (backlog 19f00800): a ticket is MAC'd under
//! a key derived from this one (`boss_core::presence::derived_key`), as is
//! the OIDC state cookie, and a cookie stays on the root key so a deploy
//! signs nobody out. The cross-decode tests below pin both directions.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use boss_core::session_claims::SessionWire;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub use boss_core::session_claims::{COOKIE_NAME, SessionError};
// 24 hours (David, 2026-08-13, filed from the front door itself:
// "TTL on sign-in auth is too short... I think it should be 24 hrs
// for now"). Scope staleness (territory/reports baked at login)
// is now bounded by a day instead of a workday.
pub const DEFAULT_TTL_SECONDS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Authenticated username.
    pub username: String,
    /// Absolute expiry, seconds since epoch.
    pub expiry: u64,
    /// Boss role (e.g., "cto", "service-tech"). None for unknown users.
    pub role: Option<String>,
    /// Boss employee ID. None for unknown users.
    pub employee_id: Option<String>,
    /// Access tier: "operator" (full system) or "user" (frontend only).
    /// Every login mints "user" — OIDC, password, guest and break-glass
    /// alike. PRIVATE, with the one writer of "operator" beside it
    /// ([`Session::into_operator`]), whose one caller is
    /// `crate::elevation::elevate`, reached only after a verified
    /// WebAuthn assertion from the platform owner's operator-tier
    /// passkey (backlog 3c92c5b8; until then this comment promised an
    /// elevation nothing did). Read it through [`Session::access_tier`],
    /// which says "operator" only through the hour after `elevated_at`.
    access_tier: String,
    /// When the passkey assertion that elevated this session was
    /// verified, seconds since epoch. `None` on every session that was
    /// never elevated; serialised only when set. The elevation lives no
    /// longer than the cookie it rides: `expiry` is not extended.
    elevated_at: Option<u64>,
    /// Department for the authenticated employee (e.g. "executive").
    /// None for unknown users; serialised only when populated. Fed into
    /// `x-boss-user` so Department-scoped policy rules can match.
    pub department: Option<String>,
    /// Accounts the employee is accountable for — union of territory
    /// rep + account-team membership. Captured at login from
    /// `GET /api/people/{id}/scope`; serialised only when non-empty
    /// (empty covers every unrecognized user without cookie bloat).
    /// Staleness bounded by the 24h session TTL — a newly-assigned rep
    /// picks up their territory at next login.
    pub territory_account_ids: Vec<String>,
    /// Employees who report directly to this session's user. Captured
    /// alongside territory; same staleness bound.
    pub direct_report_ids: Vec<String>,
    client: Option<String>,
}

/// The two tiers a session can carry.
pub const USER_TIER: &str = "user";
pub const OPERATOR_TIER: &str = "operator";

// The gateway keeps its private issuance/elevation state. The shared wire
// owns serialization and verification; converting it never elevates a session.
impl Serialize for Session {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.wire().serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Session {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        SessionWire::deserialize(deserializer).map(Self::from_wire)
    }
}

impl Session {
    fn wire(&self) -> SessionWire {
        SessionWire {
            username: self.username.clone(),
            expiry: self.expiry,
            role: self.role.clone(),
            employee_id: self.employee_id.clone(),
            access_tier: self.access_tier.clone(),
            elevated_at: self.elevated_at,
            department: self.department.clone(),
            territory_account_ids: self.territory_account_ids.clone(),
            direct_report_ids: self.direct_report_ids.clone(),
            client: self.client.clone(),
        }
    }
    fn from_wire(wire: SessionWire) -> Self {
        Self {
            username: wire.username,
            expiry: wire.expiry,
            role: wire.role,
            employee_id: wire.employee_id,
            access_tier: wire.access_tier,
            elevated_at: wire.elevated_at,
            department: wire.department,
            territory_account_ids: wire.territory_account_ids,
            direct_report_ids: wire.direct_report_ids,
            client: wire.client,
        }
    }
    pub fn new(username: impl Into<String>, ttl_seconds: u64) -> Self {
        Self {
            username: username.into(),
            expiry: now() + ttl_seconds,
            role: None,
            employee_id: None,
            access_tier: USER_TIER.to_string(),
            elevated_at: None,
            department: None,
            territory_account_ids: Vec::new(),
            direct_report_ids: Vec::new(),
            client: None,
        }
    }

    /// The role this session acts as. A session with no role acts as a
    /// `visitor` — the least access, and on the read-only floor —
    /// through `boss_core::roles::effective_role`, the one fallback,
    /// because two readers here must agree on it: the role-header layer
    /// that tells every service who is calling, and the proxy that
    /// refuses a read-only session's writes before any service is
    /// called (backlog 07e797b4). Were they to disagree, a roleless
    /// session would be read-only downstream and a writer at the edge.
    /// It was `audit-readonly`, the widest read, until design 2830b6b7.
    pub fn effective_role(&self) -> &str {
        boss_core::roles::effective_role(self.role.as_deref())
    }

    /// The id this session acts as downstream: the signed `employee_id`
    /// when it has one, otherwise the username — a guest or break-glass
    /// session has no employee id by design. ONE definition, because two
    /// readers must agree on it: the role-header layer that writes it into
    /// `x-boss-user`, and `/api/session`, which hands it to the SPA so the
    /// web can ask policy about itself (`POST /api/policy/check`, whose
    /// self-arm admits only this id with this role — backlog 9dad102c).
    pub fn policy_id(&self) -> &str {
        self.employee_id.as_deref().unwrap_or(&self.username)
    }

    /// The downstream `x-boss-user` shape, shared by proxy headers and
    /// presence reads (cebf1588). Scope stays as captured at login;
    /// identity, role and tier use the Session's existing resolution,
    /// the tier at the instant `at` this is forwarded.
    pub fn user_json(&self, at: u64) -> String {
        serde_json::json!({
            "id": self.policy_id(),
            "role": self.effective_role(),
            "access_tier": self.access_tier(at),
            "territory_account_ids": self.territory_account_ids,
            "direct_report_ids": self.direct_report_ids,
            "department": self.department,
        })
        .to_string()
    }

    /// The tier every reader forwards, at `at`: "operator" ONLY within
    /// the hour after this session was elevated, and "user" for everything
    /// else, whatever a cookie's `t` says (`session_claims::tier_at`, the
    /// one rule). The instant is an argument because the answer changes
    /// while the cookie does not: a reader that could leave it out is how
    /// an elevation lasted the cookie's 24 hours (2a228d0c).
    pub fn access_tier(&self, at: u64) -> &'static str {
        boss_core::session_claims::tier_at(&self.access_tier, self.elevated_at, at)
    }

    /// When this session was elevated, if it was.
    pub fn elevated_at(&self) -> Option<u64> {
        self.elevated_at
    }

    pub fn native_client(&self) -> Option<&str> {
        self.client.as_deref()
    }

    /// Copy an already verified browser session, never grant a tier.
    /// The native handoff verifies its ceremony proof before calling.
    pub(crate) fn for_native(&self, client: &str, at: u64) -> Self {
        Self {
            expiry: self.expiry.min(at.saturating_add(DEFAULT_TTL_SECONDS)),
            client: Some(client.to_string()),
            ..self.clone()
        }
    }

    /// THE ONE WRITER OF THE OPERATOR TIER: this session, elevated by an
    /// assertion verified at `asserted_at`, its expiry unchanged. Crate-
    /// private, and its one caller is `crate::elevation::elevate`, which
    /// decides whether it may be called — pinned there by a source scan
    /// of this function's call sites.
    pub(crate) fn into_operator(self, asserted_at: u64) -> Session {
        Session {
            access_tier: OPERATOR_TIER.to_string(),
            elevated_at: Some(asserted_at),
            ..self
        }
    }

    /// Encode and sign into a cookie value.
    pub fn encode(&self, key: &[u8]) -> String {
        let payload = serde_json::to_vec(self).expect("serialize Session");
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload);
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(payload_b64.as_bytes());
        let sig = mac.finalize().into_bytes();
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        format!("{payload_b64}.{sig_b64}")
    }

    /// Verify signature and expiry, returning the decoded session.
    pub fn decode(cookie_value: &str, key: &[u8]) -> Result<Self, SessionError> {
        Self::decode_at(cookie_value, key, now())
    }
    pub(crate) fn decode_at(cookie_value: &str, key: &[u8], at: u64) -> Result<Self, SessionError> {
        boss_core::session_claims::verify(cookie_value, key, at)
            .map(|verified| Self::from_wire(verified.claims().clone()))
    }
}

/// Build a `Set-Cookie` header value with hardened flags.
///
/// `max_age` is the cookie's Max-Age in seconds. `path` scopes the cookie
/// (e.g., "/" for full-site).
pub fn set_cookie(name: &str, value: &str, max_age: u64, path: &str) -> String {
    format!("{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; Secure; SameSite=Lax")
}

/// Extract a cookie value by name from a `Cookie:` header.
pub fn find_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    cookie_header.split(';').find_map(|pair| {
        let (k, v) = pair.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn gateway_verifier_projects_verified_claims() {
        use axum::{body::Body, http::Request};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let mut fixture = Session::new("fixture-user", 3600);
        fixture.employee_id = Some("fixture-employee".into());
        fixture.role = Some("fixture-role".into());
        fixture.access_tier = "operator".into();
        fixture.department = Some("fixture-department".into());
        fixture.territory_account_ids = vec!["fixture-account".into()];
        fixture.direct_report_ids = vec!["fixture-report".into()];
        fixture.client = Some("fixture-native".into());
        let response = crate::session_verifier::router(KEY.to_vec().into())
            .oneshot(
                Request::post(crate::session_verifier::VERIFY_PATH)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "kind": "session",
                            "value": fixture.encode(KEY),
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let claims: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({
                "policy_id": "fixture-employee",
                "role": "fixture-role",
                "access_tier": "user",
                "department": "fixture-department",
                "territory_account_ids": ["fixture-account"],
                "direct_report_ids": ["fixture-report"],
                "expiry": fixture.expiry,
                "native_client": "fixture-native",
            }),
        );
    }

    use super::*;

    const KEY: &[u8; 32] = b"test-key-0123456789abcdef0123456";

    #[test]
    fn downstream_user_json_preserves_the_session_fields_and_escaping() {
        let mut session = Session::new("guest\"@example.com", 600);
        let guest: serde_json::Value = serde_json::from_str(&session.user_json(now())).unwrap();
        assert_eq!(
            guest,
            serde_json::json!({
                "id": "guest\"@example.com", "role": boss_core::roles::VISITOR_ROLE,
                "access_tier": "user", "department": null,
                "territory_account_ids": [], "direct_report_ids": []
            })
        );
        session.employee_id = Some("employee-fixture".into());
        session.role = Some("fixture-role".into());
        session.department = Some("fixture-department".into());
        session.territory_account_ids = vec!["account-a".into(), "account-b".into()];
        session.direct_report_ids = vec!["employee-a".into()];
        let user: serde_json::Value = serde_json::from_str(&session.user_json(now())).unwrap();
        assert_eq!(
            user,
            serde_json::json!({
                "id": "employee-fixture", "role": "fixture-role", "access_tier": "user",
                "department": "fixture-department", "territory_account_ids": ["account-a", "account-b"],
                "direct_report_ids": ["employee-a"]
            })
        );
    }

    #[test]
    fn shared_verified_wire_preserves_every_gateway_claim_and_private_elevation() {
        let mut session = Session::new("david", 3600);
        session.employee_id = Some("emp-david".into());
        session.role = Some("platform-admin".into());
        session.department = Some("executive".into());
        session.territory_account_ids = vec!["account-a".into()];
        session.direct_report_ids = vec!["employee-b".into()];
        // Construct the signed-wire fixture inside its owning test module;
        // production elevation remains the sole caller of its private mutator.
        session.access_tier = "operator".into();
        session.elevated_at = Some(42);
        let encoded = session.encode(KEY);
        let verified = boss_core::session_claims::verify(&encoded, KEY, now()).unwrap();
        assert_eq!(verified.claims(), &session.wire());
        assert_eq!(verified.policy_id(), session.policy_id());
        assert_eq!(verified.effective_role(), session.effective_role());
        // One rule, two readers: they agree on both sides of the bound.
        for (at, tier) in [(42, "operator"), (3642, "operator"), (3643, "user")] {
            assert_eq!(verified.access_tier(at), tier, "read at {at}");
            assert_eq!(session.access_tier(at), tier, "read at {at}");
        }
        assert_eq!(Session::decode(&encoded, KEY).unwrap(), session);
        assert_eq!(
            serde_json::to_value(&session).unwrap(),
            serde_json::json!({
                "u":"david","e":session.expiry,"r":"platform-admin","i":"emp-david", "t":"operator","ea":42,
                "d":"executive","tp":["account-a"],"dr":["employee-b"]
            })
        );
        let mut wire = session.wire();
        wire.elevated_at = None;
        let not_elevated = Session::from_wire(wire);
        let claims =
            boss_core::session_claims::verify(&not_elevated.encode(KEY), KEY, now()).unwrap();
        assert_eq!(claims.access_tier(42), "user");
        assert_eq!(not_elevated.access_tier(42), "user");
        let roleless = Session::new("guest", 3600);
        let claims = boss_core::session_claims::verify(&roleless.encode(KEY), KEY, now()).unwrap();
        assert_eq!(claims.effective_role(), roleless.effective_role());
        assert_eq!(claims.policy_id(), roleless.policy_id());
    }

    #[test]
    fn round_trip_encode_decode() {
        let s = Session::new("alice", 3600);
        let cookie = s.encode(KEY);
        let decoded = Session::decode(&cookie, KEY).unwrap();
        assert_eq!(decoded.username, "alice");
        assert_eq!(decoded.expiry, s.expiry);
    }

    /// Review M2: the tier every reader forwards is "operator" only for
    /// a session carrying the elevation's instant as well — a payload
    /// that says `t: operator` alone (none is minted so, and the HMAC
    /// guards the cookie, so this is belt and braces) reads as "user".
    #[test]
    fn a_stored_operator_tier_without_an_elevation_reads_user() {
        let bare: Session =
            serde_json::from_str(r#"{"u":"x","e":9999999999,"t":"operator"}"#).unwrap();
        assert_eq!(bare.access_tier(1), USER_TIER);
        let elevated: Session =
            serde_json::from_str(r#"{"u":"x","e":9999999999,"t":"operator","ea":1}"#).unwrap();
        assert_eq!(elevated.access_tier(1), OPERATOR_TIER);
        assert_eq!(Session::new("alice", 60).access_tier(1), USER_TIER);
    }

    /// The header every service reads carries the tier at the instant it
    /// is written: operator at 3,600 seconds, user at 3,601 (2a228d0c),
    /// with the identity and role beside it unchanged.
    #[test]
    fn the_forwarded_user_is_operator_for_one_hour() {
        let mut session = Session::new("owner@example.com", 24 * 3600);
        session.employee_id = Some("emp-owner".into());
        session.role = Some("platform-admin".into());
        let since = now();
        let session = crate::elevation::elevate(&session, "emp-owner", since).unwrap();
        let user = |at: u64| -> serde_json::Value {
            serde_json::from_str(&session.user_json(at)).unwrap()
        };
        assert_eq!(user(since + 3600)["access_tier"], OPERATOR_TIER);
        assert_eq!(user(since + 3601)["access_tier"], USER_TIER);
        assert_eq!(user(since - 1)["access_tier"], USER_TIER);
        assert_eq!(user(since + 3601)["id"], "emp-owner");
        assert_eq!(user(since + 3601)["role"], "platform-admin");
        let cookie = session.encode(KEY);
        assert!(
            Session::decode_at(&cookie, KEY, since + 3601).is_ok(),
            "past the hour the session is still signed in"
        );
    }

    /// A native copy carries the browser's own elevation instant, so its
    /// tier ends when the browser's does: the copy starts no new hour.
    #[test]
    fn a_native_copy_starts_no_new_hour() {
        let since = now();
        let mut browser = Session::new("owner@example.com", 24 * 3600);
        browser.employee_id = Some("emp-owner".into());
        browser.role = Some("platform-admin".into());
        let native = crate::elevation::elevate(&browser, "emp-owner", since)
            .unwrap()
            .for_native("fixture", since + 3000);
        assert_eq!(native.access_tier(since + 3600), OPERATOR_TIER);
        assert_eq!(native.access_tier(since + 3601), USER_TIER);
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let s = Session::new("alice", 3600);
        let cookie = s.encode(KEY);
        let (_, sig) = cookie.split_once('.').unwrap();
        let bad_payload = URL_SAFE_NO_PAD.encode(br#"{"u":"attacker","e":9999999999}"#);
        let forged = format!("{bad_payload}.{sig}");
        assert_eq!(
            Session::decode(&forged, KEY),
            Err(SessionError::BadSignature)
        );
    }

    #[test]
    fn wrong_key_is_rejected() {
        let s = Session::new("alice", 3600);
        let cookie = s.encode(KEY);
        assert_eq!(
            Session::decode(&cookie, b"different-key-0123456789abcdef01"),
            Err(SessionError::BadSignature)
        );
    }

    #[test]
    fn expired_session_is_rejected() {
        // TTL of zero: expiry == now, so the <= now check fails.
        let s = Session::new("alice", 0);
        let cookie = s.encode(KEY);
        assert_eq!(Session::decode(&cookie, KEY), Err(SessionError::Expired));
    }

    #[test]
    fn malformed_cookie_is_rejected() {
        assert_eq!(Session::decode("no-dot", KEY), Err(SessionError::Malformed));
        assert_eq!(
            Session::decode("bad_b64.bad_b64", KEY),
            Err(SessionError::BadSignature)
        );
    }

    /// Signs `payload` exactly the way [`Session::encode`] does, so a
    /// test can put fields in a session cookie that no `Session` carries.
    fn signed_as_a_session(payload: &serde_json::Value) -> String {
        let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(payload).unwrap());
        let mut mac = HmacSha256::new_from_slice(KEY).unwrap();
        mac.update(payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        format!("{payload_b64}.{sig_b64}")
    }

    /// THE HOSTILE CASE (backlog 19f00800, design c22f36c6 item 1). A
    /// session cookie and a presence ticket had one wire format under one
    /// key, so the only thing keeping a cookie from passing as a ticket
    /// was that its JSON lacked the ticket's `s h n`. A session payload
    /// that ALSO carries them — still a valid session, signed by the
    /// session codec — must not decode as a ticket. Only a key that
    /// differs by purpose can refuse it; field names cannot, and on the
    /// old codec this verified as presence for `emp-david` on `step-1`.
    #[test]
    fn a_session_cookie_is_not_a_presence_ticket_even_carrying_its_fields() {
        use boss_core::presence::{PresenceTicket, now_epoch};
        let hostile = signed_as_a_session(&serde_json::json!({
            "u": "david", "e": now() + 600, "i": "emp-david",
            "s": "step-1", "h": "hash", "n": "nonce",
        }));
        assert!(
            boss_core::session_claims::verify(&hostile, KEY, now()).is_ok(),
            "the fixture is a genuine session cookie"
        );
        assert_eq!(
            PresenceTicket::decode(&hostile, KEY, now_epoch()),
            None,
            "a session cookie decoded as a presence ticket"
        );
        // And the plain cookie the gateway mints, for completeness.
        let mut ordinary = Session::new("david", 600);
        ordinary.employee_id = Some("emp-david".into());
        assert_eq!(
            PresenceTicket::decode(&ordinary.encode(KEY), KEY, now_epoch()),
            None
        );
    }

    /// The other direction: a ticket the gateway mints under this same
    /// key is refused as a session cookie — on its SIGNATURE, which is
    /// the separation, and not merely on its missing `u` (the old codec
    /// verified the MAC and refused only at the parse, `Malformed`).
    #[test]
    fn a_presence_ticket_is_not_a_session_cookie() {
        use boss_core::presence::{PresenceTicket, now_epoch};
        let ticket = PresenceTicket {
            i: "emp-david".into(),
            s: "step-1".into(),
            h: "hash".into(),
            n: "nonce".into(),
            e: now_epoch() + 60,
        }
        .encode(KEY)
        .unwrap();
        assert!(PresenceTicket::decode(&ticket, KEY, now_epoch()).is_some());
        assert_eq!(
            Session::decode(&ticket, KEY),
            Err(SessionError::BadSignature)
        );
    }

    #[test]
    fn find_cookie_extracts_single_value() {
        assert_eq!(find_cookie("boss_session=abc", "boss_session"), Some("abc"));
    }

    #[test]
    fn find_cookie_extracts_from_multiple() {
        assert_eq!(
            find_cookie("foo=bar; boss_session=abc; baz=qux", "boss_session"),
            Some("abc")
        );
    }

    #[test]
    fn find_cookie_returns_none_when_absent() {
        assert_eq!(find_cookie("foo=bar; baz=qux", "boss_session"), None);
    }

    #[test]
    fn set_cookie_has_security_flags() {
        let c = set_cookie("boss_session", "value", 3600, "/");
        assert!(c.contains("HttpOnly"));
        assert!(c.contains("Secure"));
        assert!(c.contains("SameSite=Lax"));
        assert!(c.contains("Path=/"));
        assert!(c.contains("Max-Age=3600"));
    }
}
