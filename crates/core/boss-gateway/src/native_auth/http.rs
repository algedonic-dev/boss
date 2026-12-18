//! Browser consent and a one-use PKCE exchange, with no second session transport.
use super::crypto::{self, Purpose};
use super::{registry::NativeClientRegistry, store::NativeCodes};
use crate::session::{self, Session};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(crate) const PENDING_COOKIE: &str = "boss_native_pending";
const PENDING_SECONDS: u64 = 300;
const CODE_SECONDS: u64 = 60;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pending {
    pub client: String,
    pub version: u32,
    /// Equality with the complete retained row, even if a publisher
    /// incorrectly rewrites a version rather than appending one.
    pub registration_digest: String,
    pub challenge: String,
    pub state: String,
    pub nonce: String,
    pub expiry: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    pending: Pending,
    browser: Session,
    expiry: u64,
}

pub struct NativeAuthState {
    pub(crate) key: Vec<u8>,
    pub(crate) registry: Arc<dyn NativeClientRegistry>,
    pub(crate) codes: Option<Arc<dyn NativeCodes>>,
    pub(crate) audit: crate::audit::AuthAudit,
    pub(crate) now: Arc<dyn Fn() -> u64 + Send + Sync>,
}
impl NativeAuthState {
    /// Shares the gateway's existing bounded audit pool. Missing storage
    /// leaves the routes mounted but refuses issuance; never an in-memory fallback.
    pub fn new(
        key: Vec<u8>,
        registry: Arc<dyn NativeClientRegistry>,
        pool: Option<sqlx::PgPool>,
        audit: crate::audit::AuthAudit,
    ) -> Self {
        Self {
            key,
            registry,
            codes: pool.map(|p| Arc::new(super::store::PgCodes::new(p)) as Arc<dyn NativeCodes>),
            audit,
            now: Arc::new(boss_core::presence::now_epoch),
        }
    }
}
pub fn native_router<S>(state: Arc<NativeAuthState>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/auth/native/begin", axum::routing::get(begin))
        .route("/api/auth/native/info", axum::routing::get(info))
        .route("/api/auth/native/complete", axum::routing::post(complete))
        .route("/api/auth/native/redeem", axum::routing::post(redeem))
        .layer(DefaultBodyLimit::max(crate::local_auth::AUTH_BODY_LIMIT))
        .with_state(state)
}
fn response(status: StatusCode, body: Value) -> Response {
    let mut r = (status, Json(body)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}
fn refused() -> Response {
    response(
        StatusCode::BAD_REQUEST,
        json!({"error":"native sign-in refused; restart sign-in"}),
    )
}
fn unavailable() -> Response {
    response(
        StatusCode::SERVICE_UNAVAILABLE,
        json!({"error":"native sign-in outcome unconfirmed; restart sign-in"}),
    )
}
fn random() -> String {
    use rand::RngExt;
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes[..]);
    URL_SAFE_NO_PAD.encode(bytes)
}
fn registration_digest(registration: &super::registry::ClientRegistration) -> Option<String> {
    serde_json::to_string(registration)
        .ok()
        .map(|value| digest(&value))
}
pub(crate) fn digest(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    session::find_cookie(headers.get(header::COOKIE)?.to_str().ok()?, name)
}
pub(crate) fn pending(headers: &HeaderMap, key: &[u8], at: u64) -> Option<Pending> {
    let p: Pending = crypto::decode(key, Purpose::Pending, cookie(headers, PENDING_COOKIE)?)?;
    (p.expiry > at).then_some(p)
}
fn browser(headers: &HeaderMap, key: &[u8], at: u64) -> Option<Session> {
    Session::decode_at(cookie(headers, session::COOKIE_NAME)?, key, at)
        .ok()
        .filter(|s| {
            s.employee_id
                .as_ref()
                .is_some_and(|id| !id.trim().is_empty())
        })
}
fn set_cookie(r: &mut Response, name: &str, value: &str, ttl: u64, path: &str) -> Result<(), ()> {
    let value =
        HeaderValue::from_str(&session::set_cookie(name, value, ttl, path)).map_err(|_| ())?;
    r.headers_mut().append(header::SET_COOKIE, value);
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Begin {
    client: String,
    challenge: String,
    state: String,
}
async fn begin(
    State(state): State<Arc<NativeAuthState>>,
    query: Result<Query<Begin>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(q)) = query else {
        return refused();
    };
    let challenge = URL_SAFE_NO_PAD.decode(&q.challenge);
    if !matches!(&challenge, Ok(v) if v.len()==32 && URL_SAFE_NO_PAD.encode(v)==q.challenge)
        || q.state.is_empty()
        || q.state.len() > 512
        || q.state.chars().any(char::is_control)
    {
        return refused();
    }
    let registration = match state.registry.get(&q.client, None).await {
        Ok(Some(r)) => r,
        Ok(None) => return refused(),
        Err(_) => return unavailable(),
    };
    let at = (state.now)();
    let Some(registration_digest) = registration_digest(&registration) else {
        return unavailable();
    };
    let p = Pending {
        client: registration.client,
        version: registration.version,
        registration_digest,
        challenge: q.challenge,
        state: q.state,
        nonce: random(),
        expiry: at.saturating_add(PENDING_SECONDS),
    };
    let Ok(value) = crypto::encode(&state.key, Purpose::Pending, &p) else {
        return unavailable();
    };
    let mut r = response(StatusCode::FOUND, json!({}));
    r.headers_mut().insert(
        header::LOCATION,
        HeaderValue::from_static("/api/auth/oidc/login?next=%2Fnative%2Fhandoff"),
    );
    if set_cookie(&mut r, PENDING_COOKIE, &value, PENDING_SECONDS, "/api/auth").is_err() {
        return unavailable();
    }
    r
}
async fn info(State(state): State<Arc<NativeAuthState>>, headers: HeaderMap) -> Response {
    let at = (state.now)();
    let Some(s) = browser(&headers, &state.key, at) else {
        return response(
            StatusCode::UNAUTHORIZED,
            json!({"error":"sign in required"}),
        );
    };
    let Some(p) = pending(&headers, &state.key, at) else {
        return refused();
    };
    match state.registry.get(&p.client, Some(p.version)).await {
        Ok(Some(r))
            if registration_digest(&r).as_deref() == Some(p.registration_digest.as_str()) =>
        {
            response(
                StatusCode::OK,
                json!({"client":r.client,"display_name":r.display_name,"employee_id":s.employee_id,"username":s.username,"access_tier":s.access_tier(at),"operator_transfer_ready":s.native_client().is_none() && (s.access_tier(at)!=session::OPERATOR_TIER || super::ceremony::permits(&headers,&state.key,&p.nonce,at))}),
            )
        }
        Ok(_) => refused(),
        Err(_) => unavailable(),
    }
}
async fn complete(State(state): State<Arc<NativeAuthState>>, headers: HeaderMap) -> Response {
    let at = (state.now)();
    let Some(s) = browser(&headers, &state.key, at) else {
        return response(
            StatusCode::UNAUTHORIZED,
            json!({"error":"sign in required"}),
        );
    };
    let Some(p) = pending(&headers, &state.key, at) else {
        return refused();
    };
    if s.native_client().is_some()
        || (s.access_tier(at) == session::OPERATOR_TIER
            && !super::ceremony::permits(&headers, &state.key, &p.nonce, at))
    {
        return response(
            StatusCode::FORBIDDEN,
            json!({"error":"a fresh browser handoff is required"}),
        );
    }
    let registration = match state.registry.get(&p.client, Some(p.version)).await {
        Ok(Some(r))
            if registration_digest(&r).as_deref() == Some(p.registration_digest.as_str()) =>
        {
            r
        }
        Ok(_) => return refused(),
        Err(_) => return unavailable(),
    };
    let Some(codes) = &state.codes else {
        return unavailable();
    };
    let code = random();
    let expiry = at.saturating_add(CODE_SECONDS).min(s.expiry).min(p.expiry);
    let grant = Grant {
        pending: p.clone(),
        browser: s.clone(),
        expiry,
    };
    let Ok(payload) = crypto::encode(&state.key, Purpose::CodeGrant, &grant) else {
        return unavailable();
    };
    let issued = boss_core::event::Event::new(
        "gateway",
        "auth.native.code_issued",
        json!({"employee_id":s.employee_id,"client":p.client,"client_version":p.version,"access_tier":s.access_tier(at),"expires_at":expiry}),
        boss_clock_client::wall_now(),
    );
    let row = super::store::CodeRow {
        digest: digest(&code),
        handoff: p.nonce,
        payload,
        retain_until: p.expiry,
    };
    match codes.issue(row, issued, at).await {
        Ok(true) => (),
        Ok(false) => return refused(),
        Err(_) => return unavailable(),
    }
    let Ok(mut url) = reqwest::Url::parse(&registration.redirect) else {
        return unavailable();
    };
    url.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &p.state);
    let Ok(location) = HeaderValue::from_str(url.as_str()) else {
        return unavailable();
    };
    let mut r = response(StatusCode::FOUND, json!({}));
    r.headers_mut().insert(header::LOCATION, location);
    if set_cookie(&mut r, PENDING_COOKIE, "", 0, "/api/auth").is_err() {
        return unavailable();
    }
    r
}
#[derive(Deserialize)]
struct Redeem {
    code: String,
    #[serde(default)]
    verifier: Value,
    #[serde(flatten)]
    extra: std::collections::BTreeMap<String, Value>,
}
async fn redeem(State(state): State<Arc<NativeAuthState>>, bytes: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Redeem>(&bytes) else {
        return refused();
    };
    let code = &body.code;
    if code.len() > 256 {
        return refused();
    }
    let Some(codes) = &state.codes else {
        return unavailable();
    };
    // Consume before even parsing the verifier. A malformed verifier cannot
    // preserve a code for a later, different attempt.
    let payload = match codes.take(&digest(code)).await {
        Ok(Some(v)) => v,
        Ok(None) => return refused(),
        Err(_) => return unavailable(),
    };
    let Some(grant) = crypto::decode::<Grant>(&state.key, Purpose::CodeGrant, &payload) else {
        return refused();
    };
    let at = (state.now)();
    let verifier = body.verifier.as_str().and_then(crypto::pkce_challenge);
    if grant.expiry <= at
        || grant.browser.expiry <= at
        || verifier.as_deref() != Some(grant.pending.challenge.as_str())
        || !body.extra.is_empty()
    {
        return refused();
    }
    match state
        .registry
        .get(&grant.pending.client, Some(grant.pending.version))
        .await
    {
        Ok(Some(r))
            if registration_digest(&r).as_deref()
                == Some(grant.pending.registration_digest.as_str()) => {}
        Ok(_) => return refused(),
        Err(_) => return unavailable(),
    }
    let native = grant.browser.for_native(&grant.pending.client, at);
    if state
        .audit
        .native_session_redeemed(&native, &grant.pending.client, grant.pending.version, at)
        .await
        .is_err()
    {
        return unavailable();
    }
    response(
        StatusCode::OK,
        json!({"session":native.encode(&state.key),"expires_at":native.expiry,"access_tier":native.access_tier(at),"employee_id":native.employee_id}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, header},
    };
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tower::ServiceExt;
    const KEY: &[u8] = b"native-http-fixture-session-key";
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    fn fixture() -> (
        Arc<NativeAuthState>,
        Arc<AtomicU64>,
        Arc<crate::audit::testing::Captured>,
    ) {
        let time = Arc::new(AtomicU64::new(boss_core::presence::now_epoch()));
        let clock = time.clone();
        let captured = Arc::new(crate::audit::testing::Captured::default());
        let state = NativeAuthState {
            key: KEY.to_vec(),
            registry: Arc::new(
                super::super::registry::ClientDeclarations::parse(
                    r#"format_version=1
[[client]]
client="fixture"
version=1
redirect="fixture-client://auth"
display_name="Fixture app"
"#,
                )
                .unwrap(),
            ),
            codes: Some(Arc::new(super::super::store::MemoryCodes::default())),
            audit: crate::audit::AuthAudit::spawn(captured.clone()),
            now: Arc::new(move || clock.load(Ordering::SeqCst)),
        };
        (Arc::new(state), time, captured)
    }
    async fn request(
        state: Arc<NativeAuthState>,
        method: &str,
        path: &str,
        cookie: &str,
        body: Value,
    ) -> Response {
        native_router::<()>(state)
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, cookie)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    async fn json_body(response: Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
    }
    async fn begin(state: Arc<NativeAuthState>) -> String {
        let r = request(
            state,
            "GET",
            &format!(
                "/api/auth/native/begin?client=fixture&challenge={CHALLENGE}&state=caller-state"
            ),
            "",
            Value::Null,
        )
        .await;
        assert_eq!(r.status(), StatusCode::FOUND);
        assert_eq!(
            r.headers()[header::LOCATION],
            "/api/auth/oidc/login?next=%2Fnative%2Fhandoff"
        );
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        r.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .into()
    }
    fn browser() -> Session {
        let mut s = Session::new("fixture@example.com", 1800);
        s.employee_id = Some("employee-fixture".into());
        s.role = Some("fixture-role".into());
        s.department = Some("fixture-department".into());
        s.territory_account_ids = vec!["account-fixture".into()];
        s.direct_report_ids = vec!["report-fixture".into()];
        s
    }
    async fn complete(state: Arc<NativeAuthState>, pending: &str, browser: &Session) -> String {
        let cookie = format!("{pending}; boss_session={}", browser.encode(KEY));
        let r = request(
            state,
            "POST",
            "/api/auth/native/complete",
            &cookie,
            json!({}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FOUND);
        let url = reqwest::Url::parse(r.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        assert_eq!(url.scheme(), "fixture-client");
        assert!(
            url.query_pairs()
                .any(|(k, v)| k == "state" && v == "caller-state")
        );
        url.query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned()
    }
    #[tokio::test]
    async fn native_http_browser_consent_redeems_exact_claims_once_with_both_facts() {
        let (state, _, captured) = fixture();
        let pending = begin(state.clone()).await;
        let browser = browser();
        let code = complete(state.clone(), &pending, &browser).await;
        let r = request(
            state.clone(),
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        let body = json_body(r).await;
        let native = Session::decode(body["session"].as_str().unwrap(), KEY).unwrap();
        assert_eq!(native.native_client(), Some("fixture"));
        assert_eq!(native.user_json(1), browser.user_json(1));
        assert_eq!(native.expiry, browser.expiry);
        assert_eq!(body["employee_id"], "employee-fixture");
        assert_eq!(body["access_tier"], "user");
        let replay = request(
            state.clone(),
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        let unknown = request(
            state,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":"unknown","verifier":VERIFIER}),
        )
        .await;
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(replay).await, json_body(unknown).await);
        let events = captured.0.lock().unwrap();
        assert_eq!(
            events.len(),
            1,
            "redemption records directly before returning; issuance belongs to atomic code store"
        );
        assert_eq!(events[0].kind, "auth.native.session_redeemed");
        assert_eq!(events[0].payload["client"], "fixture");
        assert_eq!(events[0].payload["employee_id"], "employee-fixture");
        assert_eq!(
            events[0].payload,
            json!({"employee_id":"employee-fixture","client":"fixture","client_version":1,"access_tier":"user","elevated_at":null,"expires_at":native.expiry})
        );
        assert!(!events[0].payload.to_string().contains(&code));
        assert!(!events[0].payload.to_string().contains(VERIFIER));
    }
    #[tokio::test]
    async fn native_http_begin_refuses_redirect_unknown_bad_challenge_and_extra_fields() {
        let (state, _, _) = fixture();
        for suffix in [
            format!("client=fixture&challenge={CHALLENGE}&state=s&redirect=attacker://auth"),
            format!("client=unknown&challenge={CHALLENGE}&state=s"),
            "client=fixture&challenge=bad&state=s".into(),
            format!("client=fixture&challenge={CHALLENGE}&state=s&client=fixture"),
        ] {
            let r = request(
                state.clone(),
                "GET",
                &format!("/api/auth/native/begin?{suffix}"),
                "",
                Value::Null,
            )
            .await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST);
            assert!(!r.headers().contains_key(header::LOCATION));
            assert!(!r.headers().contains_key(header::SET_COOKIE));
        }
        let r = request(state, "POST", "/api/auth/native/complete", "", json!({})).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    #[tokio::test]
    async fn native_http_wrong_or_malformed_verifier_burns_and_expiry_is_uniform() {
        let (state, time, _) = fixture();
        for verifier in [json!("x".repeat(43)), Value::Null, json!(123), json!("!")] {
            let pending = begin(state.clone()).await;
            let code = complete(state.clone(), &pending, &browser()).await;
            let bad = request(
                state.clone(),
                "POST",
                "/api/auth/native/redeem",
                "",
                json!({"code":code,"verifier":verifier}),
            )
            .await;
            let later = request(
                state.clone(),
                "POST",
                "/api/auth/native/redeem",
                "",
                json!({"code":code,"verifier":VERIFIER}),
            )
            .await;
            assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
            assert_eq!(json_body(bad).await, json_body(later).await);
        }
        let pending = begin(state.clone()).await;
        let code = complete(state.clone(), &pending, &browser()).await;
        time.fetch_add(60, Ordering::SeqCst);
        let expired = request(
            state.clone(),
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(expired.status(), StatusCode::BAD_REQUEST);
        let unknown = request(
            state,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":"unknown","verifier":VERIFIER}),
        )
        .await;
        assert_eq!(json_body(expired).await, json_body(unknown).await);
    }
    #[tokio::test]
    async fn native_http_preexisting_operator_and_native_sessions_cannot_be_copied() {
        let (state, _, _) = fixture();
        let pending = begin(state.clone()).await;
        let mut operator = serde_json::to_value(browser()).unwrap();
        operator["t"] = json!("operator");
        // The clock the door reads: a real second passing after `fixture` put
        // the elevation ahead of it, which is user tier, and 302 (815e36d8).
        operator["ea"] = json!((state.now)());
        let operator: Session = serde_json::from_value(operator).unwrap();
        let cookie = format!("{pending}; boss_session={}", operator.encode(KEY));
        assert_eq!(
            request(
                state.clone(),
                "POST",
                "/api/auth/native/complete",
                &cookie,
                json!({})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        let native = browser().for_native("fixture", (state.now)());
        let cookie = format!("{pending}; boss_session={}", native.encode(KEY));
        assert_eq!(
            request(
                state,
                "POST",
                "/api/auth/native/complete",
                &cookie,
                json!({})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
    }

    /// The hour bounds the handoff at the handoff's own clock (design
    /// 2cb6256f Q3). At 3,600 seconds the browser is operator, so it hands
    /// off only with this handoff's own elevation; at 3,601 it is a user
    /// session, hands off as one, and the app receives user tier.
    #[tokio::test]
    async fn native_http_an_elevation_past_its_hour_hands_off_user_tier_only() {
        let (state, time, captured) = fixture();
        let since = (state.now)();
        let mut elevated = serde_json::to_value(browser()).unwrap();
        elevated["t"] = json!("operator");
        elevated["ea"] = json!(since);
        elevated["e"] = json!(since + 24 * 3600);
        let elevated: Session = serde_json::from_value(elevated).unwrap();
        time.store(since + 3600, Ordering::SeqCst);
        let pending = begin(state.clone()).await;
        let cookies = format!("{pending}; boss_session={}", elevated.encode(KEY));
        for (at, tier, status) in [
            (since + 3600, "operator", StatusCode::FORBIDDEN),
            (since + 3601, "user", StatusCode::FOUND),
        ] {
            time.store(at, Ordering::SeqCst);
            let info = request(
                state.clone(),
                "GET",
                "/api/auth/native/info",
                &cookies,
                Value::Null,
            )
            .await;
            assert_eq!(info.status(), StatusCode::OK);
            let info = json_body(info).await;
            assert_eq!(info["access_tier"], tier, "read at {at}");
            assert_eq!(info["operator_transfer_ready"], json!(tier == "user"));
            let done = request(
                state.clone(),
                "POST",
                "/api/auth/native/complete",
                &cookies,
                json!({}),
            )
            .await;
            assert_eq!(done.status(), status, "read at {at}");
            if status != StatusCode::FOUND {
                continue;
            }
            let url = reqwest::Url::parse(done.headers()[header::LOCATION].to_str().unwrap());
            let code = url
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "code")
                .unwrap()
                .1
                .into_owned();
            let redeemed = request(
                state.clone(),
                "POST",
                "/api/auth/native/redeem",
                "",
                json!({"code":code,"verifier":VERIFIER}),
            )
            .await;
            assert_eq!(redeemed.status(), StatusCode::OK);
            let redeemed = json_body(redeemed).await;
            assert_eq!(redeemed["access_tier"], "user");
            let native =
                Session::decode_at(redeemed["session"].as_str().unwrap(), KEY, at).unwrap();
            assert_eq!(native.access_tier(at), "user");
            assert_eq!(native.elevated_at(), Some(since), "no new hour");
        }
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].payload["access_tier"], "user");
    }

    #[tokio::test]
    async fn native_http_rotation_invalidates_an_inflight_grant_and_burns_it() {
        let (state, _, _) = fixture();
        let pending = begin(state.clone()).await;
        let code = complete(state.clone(), &pending, &browser()).await;
        let rotated = Arc::new(NativeAuthState {
            key: b"rotated-http-fixture-key".to_vec(),
            registry: state.registry.clone(),
            codes: state.codes.clone(),
            audit: state.audit.clone(),
            now: state.now.clone(),
        });
        let r = request(
            rotated,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let retry = request(
            state,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn native_http_concurrent_complete_and_redeem_emit_only_once() {
        let (state, _, captured) = fixture();
        let pending = begin(state.clone()).await;
        let cookies = format!("{pending}; boss_session={}", browser().encode(KEY));
        let (a, b) = tokio::join!(
            request(
                state.clone(),
                "POST",
                "/api/auth/native/complete",
                &cookies,
                json!({})
            ),
            request(
                state.clone(),
                "POST",
                "/api/auth/native/complete",
                &cookies,
                json!({})
            )
        );
        assert_eq!(
            usize::from(a.status() == StatusCode::FOUND)
                + usize::from(b.status() == StatusCode::FOUND),
            1
        );
        let issued = if a.status() == StatusCode::FOUND {
            a
        } else {
            b
        };
        let url =
            reqwest::Url::parse(issued.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let code = url
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let body = json!({"code":code,"verifier":VERIFIER});
        let (a, b) = tokio::join!(
            request(
                state.clone(),
                "POST",
                "/api/auth/native/redeem",
                "",
                body.clone()
            ),
            request(state, "POST", "/api/auth/native/redeem", "", body)
        );
        assert_eq!(
            usize::from(a.status() == StatusCode::OK) + usize::from(b.status() == StatusCode::OK),
            1
        );
        assert_eq!(captured.0.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn native_http_duplicate_redeem_fields_are_ambiguous_and_refused() {
        let (state, _, _) = fixture();
        let pending = begin(state.clone()).await;
        let code = complete(state.clone(), &pending, &browser()).await;
        let body = format!(r#"{{"code":"unknown","code":"{code}","verifier":"{VERIFIER}"}}"#);
        let r = native_router::<()>(state)
            .oneshot(
                Request::post("/api/auth/native/redeem")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::BAD_REQUEST,
            "duplicate JSON fields cannot select a different code"
        );
    }

    #[tokio::test]
    async fn native_http_failed_redemption_audit_returns_no_session_and_keeps_the_code_spent() {
        let (state, _, _) = fixture();
        let pending = begin(state.clone()).await;
        let code = complete(state.clone(), &pending, &browser()).await;
        let no_audit = Arc::new(NativeAuthState {
            key: state.key.clone(),
            registry: state.registry.clone(),
            codes: state.codes.clone(),
            audit: crate::audit::AuthAudit::disabled(),
            now: state.now.clone(),
        });
        let r = request(
            no_audit,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(json_body(r).await.get("session").is_none());
        let retry = request(
            state,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn native_http_browser_expiry_and_pending_expiry_are_separate_bounds() {
        let (state, time, _) = fixture();
        let pending = begin(state.clone()).await;
        let mut long = browser();
        long.expiry = (state.now)() + 2 * crate::session::DEFAULT_TTL_SECONDS;
        let code = complete(state.clone(), &pending, &long).await;
        let r = request(
            state.clone(),
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        let native = json_body(r).await;
        assert_eq!(
            native["expires_at"],
            json!((state.now)() + crate::session::DEFAULT_TTL_SECONDS)
        );
        let pending = begin(state.clone()).await;
        time.fetch_add(300, Ordering::SeqCst);
        let cookies = format!("{pending}; boss_session={}", long.encode(KEY));
        assert_eq!(
            request(
                state,
                "POST",
                "/api/auth/native/complete",
                &cookies,
                json!({})
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn native_http_pending_registration_cannot_change_redirect_or_hide_an_unread_registry() {
        use super::super::registry::FileClientRegistry;
        let declaration = "format_version=1\n[[client]]\nclient='fixture'\nversion=1\nredirect='fixture-client://auth'\ndisplay_name='Fixture app'\n";
        let root = boss_testing::scratch_dir("native-http-registry");
        let path = root.join("clients.toml");
        std::fs::write(&path, declaration).unwrap();
        let (original, _, _) = fixture();
        let state = Arc::new(NativeAuthState {
            key: original.key.clone(),
            registry: Arc::new(FileClientRegistry::new(&path)),
            codes: original.codes.clone(),
            audit: original.audit.clone(),
            now: original.now.clone(),
        });
        let pending = begin(state.clone()).await;
        let v2 = "\n[[client]]\nclient='fixture'\nversion=2\nredirect='fixture-client://new-auth'\ndisplay_name='Fixture app v2'\n";
        std::fs::write(&path, format!("{declaration}{v2}")).unwrap();
        let cookies = format!("{pending}; boss_session={}", browser().encode(KEY));
        let r = request(
            state.clone(),
            "POST",
            "/api/auth/native/complete",
            &cookies,
            json!({}),
        )
        .await;
        assert_eq!(
            r.status(),
            StatusCode::FOUND,
            "new versions retain the pending row"
        );
        assert!(
            r.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .starts_with("fixture-client://auth?")
        );
        for change in [
            "same-version-rewritten",
            "missing",
            "duplicate",
            "malformed",
            "unread",
        ] {
            std::fs::write(&path, declaration).unwrap();
            let pending = begin(state.clone()).await;
            match change {
                "same-version-rewritten" => std::fs::write(
                    &path,
                    declaration.replace("fixture-client://auth", "fixture-client://changed"),
                )
                .unwrap(),
                "missing" => std::fs::write(&path, format!("format_version=1{v2}")).unwrap(),
                "duplicate" => std::fs::write(
                    &path,
                    format!("{declaration}{}", v2.replace("version=2", "version=1")),
                )
                .unwrap(),
                "malformed" => std::fs::write(&path, "malformed [").unwrap(),
                "unread" => std::fs::remove_file(&path).unwrap(),
                _ => unreachable!(),
            }
            let cookies = format!("{pending}; boss_session={}", browser().encode(KEY));
            let r = request(
                state.clone(),
                "POST",
                "/api/auth/native/complete",
                &cookies,
                json!({}),
            )
            .await;
            let expected = if matches!(change, "same-version-rewritten" | "missing") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            assert_eq!(r.status(), expected, "registry change {change}");
            assert!(!r.headers().contains_key(header::LOCATION));
        }
    }

    #[tokio::test]
    async fn native_http_postgres_consume_refusal_returns_no_session_or_redemption_fact() {
        let db = boss_testing::TestDb::new().await;
        let (original, _, _) = fixture();
        let audit = crate::audit::AuthAudit::spawn(Arc::new(
            boss_events::outbox::PgOutboxRecorder::new(db.pool.clone()),
        ));
        let state = Arc::new(NativeAuthState {
            key: original.key.clone(),
            registry: original.registry.clone(),
            codes: Some(Arc::new(super::super::store::PgCodes::new(db.pool.clone()))),
            audit,
            now: original.now.clone(),
        });
        let pending = begin(state.clone()).await;
        let code = complete(state.clone(), &pending, &browser()).await;
        sqlx::query("ALTER TABLE native_auth_codes ADD CONSTRAINT fixture_http_consumption_refused CHECK (NOT consumed)")
            .execute(&db.pool).await.unwrap();
        let r = request(
            state.clone(),
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = json_body(r).await;
        assert!(body.get("session").is_none());
        assert!(body["error"].as_str().unwrap().contains("unconfirmed"));
        let consumed: bool =
            sqlx::query_scalar("SELECT consumed FROM native_auth_codes WHERE code_hash=$1")
                .bind(digest(&code))
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(!consumed);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM event_outbox WHERE kind='auth.native.session_redeemed'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            count, 0,
            "a refused consumption is not a successful authentication fact"
        );
        sqlx::query(
            "ALTER TABLE native_auth_codes DROP CONSTRAINT fixture_http_consumption_refused",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let r = request(
            state,
            "POST",
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":VERIFIER}),
        )
        .await;
        assert_eq!(
            r.status(),
            StatusCode::OK,
            "the same real protocol works after the private refusal is removed"
        );
        assert_eq!(json_body(r).await["employee_id"], "employee-fixture");
        let facts: Vec<String> = sqlx::query_scalar("SELECT kind FROM event_outbox ORDER BY kind")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            facts,
            ["auth.native.code_issued", "auth.native.session_redeemed"]
        );
    }
}
