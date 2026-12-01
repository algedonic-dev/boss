//! ONLY AN OPERATOR-TIER PASSKEY ELEVATES (backlog 3c92c5b8, the
//! adversarial review of car 0bde9b99, finding H1).
//!
//! Enrolment is self-service: any session with an employee id can
//! register a passkey through `register_begin`/`register_finish`, with
//! no step-up. So a passkey the owner's user-tier cookie could enrol for
//! itself — a software P-256 key with attestation `none` — must never be
//! what raises that cookie to operator. The people table already carries
//! the distinction (`webauthn_credentials.access_tier`, `user` by
//! default); the elevation offers and verifies ONLY the owner's
//! `operator` rows, and a key reaches that tier by a separate recorded
//! act, never by enrolling it.
//!
//! These drive the finish with REAL assertions from a software
//! authenticator ([`SoftKey`]): a P-256 key the test holds, a stored
//! passkey written through webauthn-rs's own serde, and a signature over
//! `authenticatorData || sha256(clientDataJSON)` — so the refusals below
//! are reached PAST the signature check, not before it (the review's L3:
//! the earlier "unverified assertion" test stubbed no credentials and
//! never reached the signature at all). One positive run proves the
//! fixture is strong enough to pass; the wrong-key run proves the
//! verifier is really checking it.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, Uri, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use boss_core::event::Event;
use boss_core::port::EventRecorder;
use boss_gateway::audit::AuthAudit;
use boss_gateway::elevation::{
    BEGIN_PATH, ELEVATE_FLOW, ElevationState, FINISH_PATH, RosterPlatformOwner, elevation_router,
};
use boss_gateway::passkey::PasskeyState;
use boss_gateway::session::{COOKIE_NAME, Session};
use openssl::bn::{BigNum, BigNumContext};
use openssl::ec::{EcGroup, EcKey};
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::{PKey, Private};
use openssl::sign::Signer;
use serde_json::{Value, json};
use tower::ServiceExt;
use webauthn_rs::prelude::{Url, WebauthnBuilder};
use webauthn_rs_core::proto::{
    AttestationFormat, AttestationMetadata, COSEAlgorithm, COSEEC2Key, COSEKey, COSEKeyType,
    Credential, ECDSACurve, ParsedAttestation, ParsedAttestationData, RegisteredExtensions,
    UserVerificationPolicy,
};

const KEY: &[u8] = b"operator-tier-passkey-test-key!!";
const RP_ID: &str = "boss.test";
const ORIGIN: &str = "https://boss.test";
const OWNER: &str = "emp-first-hire";
const CHALLENGE: [u8; 32] = [9u8; 32];

/// A software authenticator: one P-256 key and the credential id it
/// answers to.
struct SoftKey {
    key: PKey<Private>,
    cred_id: Vec<u8>,
}

impl SoftKey {
    fn new(id: &[u8]) -> Self {
        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let ec = EcKey::generate(&group).unwrap();
        Self {
            key: PKey::from_ec_key(ec).unwrap(),
            cred_id: id.to_vec(),
        }
    }

    fn credential_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.cred_id)
    }

    /// The row's `public_key`: b64url(serde_json(Passkey)), the shape
    /// `register_finish` stores — built through webauthn-rs's own types.
    fn stored_public_key(&self) -> String {
        let ec = self.key.ec_key().unwrap();
        let mut ctx = BigNumContext::new().unwrap();
        let (mut x, mut y) = (BigNum::new().unwrap(), BigNum::new().unwrap());
        ec.public_key()
            .affine_coordinates(ec.group(), &mut x, &mut y, &mut ctx)
            .unwrap();
        let cred = Credential {
            cred_id: self.cred_id.clone().into(),
            cred: COSEKey {
                type_: COSEAlgorithm::ES256,
                key: COSEKeyType::EC_EC2(COSEEC2Key {
                    curve: ECDSACurve::SECP256R1,
                    x: x.to_vec_padded(32).unwrap().into(),
                    y: y.to_vec_padded(32).unwrap().into(),
                }),
            },
            counter: 0,
            transports: None,
            user_verified: true,
            backup_eligible: false,
            backup_state: false,
            registration_policy: UserVerificationPolicy::Required,
            extensions: RegisteredExtensions::none(),
            attestation: ParsedAttestation {
                data: ParsedAttestationData::None,
                metadata: AttestationMetadata::None,
            },
            attestation_format: AttestationFormat::None,
        };
        // A stored Passkey serialises as `{"cred": <Credential>}` — the
        // shape `passkey_jsons` reads back. Written through serde rather
        // than `Passkey::from`, which webauthn-rs keeps behind its
        // `danger-credential-internals` feature.
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({ "cred": cred })).unwrap())
    }

    /// A people row for this key at `tier`.
    fn row(&self, tier: &str, label: &str) -> Value {
        json!({
            "credential_id": self.credential_id(),
            "public_key": self.stored_public_key(),
            "sign_count": 0,
            "label": label,
            "access_tier": tier,
            "registered_at": "2026-09-01T12:00:00Z",
            "last_used_at": null,
        })
    }

    /// A user-verified assertion over `challenge` for this origin,
    /// signed by `signer` (this key, or another for the wrong-key run)
    /// under THIS key's credential id.
    fn assertion_signed_by(&self, signer: &SoftKey, challenge: &[u8]) -> Value {
        let client_data = json!({
            "type": "webauthn.get",
            "challenge": URL_SAFE_NO_PAD.encode(challenge),
            "origin": ORIGIN,
            "crossOrigin": false,
        })
        .to_string();
        let mut auth_data = openssl::sha::sha256(RP_ID.as_bytes()).to_vec();
        auth_data.push(0x05); // UP | UV
        auth_data.extend_from_slice(&1u32.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&openssl::sha::sha256(client_data.as_bytes()));
        let mut signer_ctx = Signer::new(MessageDigest::sha256(), &signer.key).unwrap();
        let signature = signer_ctx.sign_oneshot_to_vec(&signed).unwrap();
        json!({
            "id": self.credential_id(),
            "rawId": self.credential_id(),
            "type": "public-key",
            "response": {
                "authenticatorData": URL_SAFE_NO_PAD.encode(&auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data.as_bytes()),
                "signature": URL_SAFE_NO_PAD.encode(&signature),
                "userHandle": null,
            },
            "extensions": {},
        })
    }

    fn assertion(&self, challenge: &[u8]) -> Value {
        self.assertion_signed_by(self, challenge)
    }
}

/// The event recorder, in memory — the port's test adapter.
#[derive(Default)]
struct Captured(Mutex<Vec<Event>>);

#[async_trait::async_trait]
impl EventRecorder for Captured {
    async fn record(&self, event: &Event) -> Result<(), String> {
        self.0.lock().unwrap().push(event.clone());
        Ok(())
    }
}

/// The people service: the owner first in the roster, `creds` as his
/// stored passkeys, and a consumed `authenticate` challenge minted for
/// him over [`CHALLENGE`].
async fn people(creds: Value) -> String {
    let consumed = json!({
        "id": "c1", "employee_id": OWNER, "flow": ELEVATE_FLOW,
        "challenge": URL_SAFE_NO_PAD.encode(CHALLENGE),
    });
    let app = Router::new().fallback(move |_m: Method, uri: Uri| {
        let creds = creds.clone();
        let consumed = consumed.clone();
        async move {
            let path = uri.path();
            let reply = if path == "/api/people" {
                json!([{"id": OWNER, "hire_date": "2026-01-05"}])
            } else if path.ends_with("/webauthn-credentials") {
                creds
            } else if path.ends_with("/consume") {
                consumed
            } else {
                json!({})
            };
            axum::Json(reply)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn router(base: String, events: Arc<Captured>) -> Router {
    let origin = Url::parse(ORIGIN).unwrap();
    let audit = AuthAudit::spawn(events);
    let passkey = Arc::new(PasskeyState {
        session_key: KEY.to_vec(),
        http: boss_gateway::machine_client::MachineClient::unstamped(reqwest::Client::builder())
            .unwrap(),
        people_base: base.clone(),
        jobs_base: base.clone(),
        webauthn: WebauthnBuilder::new(RP_ID, &origin)
            .unwrap()
            .build()
            .unwrap(),
        audit,
    });
    let owner = RosterPlatformOwner::new(
        boss_gateway::machine_client::MachineClient::unstamped(reqwest::Client::builder()).unwrap(),
        base,
    );
    elevation_router(Arc::new(ElevationState {
        passkey,
        owner: Arc::new(owner),
    }))
}

fn owners_session() -> Session {
    let mut s = Session::new("owner@example.com", 600);
    s.employee_id = Some(OWNER.to_string());
    s.role = Some("platform-admin".to_string());
    s
}

async fn post(router: &Router, path: &str, body: Value) -> (StatusCode, Option<String>, String) {
    let req = Request::post(path)
        .header("content-type", "application/json")
        .header(
            "cookie",
            format!("{COOKIE_NAME}={}", owners_session().encode(KEY)),
        )
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, cookie, String::from_utf8_lossy(&bytes).into_owned())
}

async fn finish(router: &Router, assertion: Value) -> (StatusCode, Option<String>, String) {
    post(
        router,
        FINISH_PATH,
        json!({ "challenge_id": "c1", "credential": assertion }),
    )
    .await
}

fn elevated_events(events: &Captured) -> Vec<Event> {
    events
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.kind == "auth.session.elevated")
        .cloned()
        .collect()
}

/// The positive run: the owner's operator-tier key, a real signature,
/// and the session comes back operator — on the record, naming the key.
#[tokio::test]
async fn the_owners_operator_tier_key_elevates_his_session() {
    let operator_key = SoftKey::new(b"operator-key");
    let events = Arc::new(Captured::default());
    let r = router(
        people(json!([operator_key.row("operator", "yubikey")])).await,
        events.clone(),
    );
    let (status, cookie, body) = finish(&r, operator_key.assertion(&CHALLENGE)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cookie = cookie.expect("the elevated cookie is set");
    let value = cookie
        .split(';')
        .next()
        .and_then(|kv| kv.split_once('='))
        .map(|(_, v)| v)
        .unwrap();
    let back = Session::decode(value, KEY).unwrap();
    assert_eq!(
        back.access_tier(boss_core::presence::now_epoch()),
        "operator"
    );
    assert!(back.elevated_at().is_some());
    let recorded = elevated_events(&events);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].payload["credential_label"], "yubikey");
    assert_eq!(
        recorded[0].payload["credential_registered_at"],
        "2026-09-01T12:00:00Z"
    );
}

/// H1: a key the owner could enrol for himself from a user-tier cookie
/// — a valid assertion, signature and all — never elevates, even with
/// an operator-tier key enrolled beside it.
#[tokio::test]
async fn a_valid_assertion_from_a_user_tier_passkey_is_refused() {
    let self_enrolled = SoftKey::new(b"self-enrolled-key");
    let operator_key = SoftKey::new(b"operator-key");
    let events = Arc::new(Captured::default());
    let r = router(
        people(json!([
            self_enrolled.row("user", "software key"),
            operator_key.row("operator", "yubikey"),
        ]))
        .await,
        events.clone(),
    );
    let (status, cookie, body) = finish(&r, self_enrolled.assertion(&CHALLENGE)).await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "a user-tier passkey elevated the session: {status} {body}"
    );
    assert!(cookie.is_none(), "a user-tier passkey set a cookie");
    assert!(elevated_events(&events).is_empty());
}

/// The verifier is really checking the signature: the operator key's
/// credential id, signed by a different private key, is refused.
#[tokio::test]
async fn an_assertion_signed_by_the_wrong_key_is_refused() {
    let operator_key = SoftKey::new(b"operator-key");
    let impostor = SoftKey::new(b"operator-key");
    let events = Arc::new(Captured::default());
    let r = router(
        people(json!([operator_key.row("operator", "yubikey")])).await,
        events.clone(),
    );
    let (status, cookie, body) =
        finish(&r, operator_key.assertion_signed_by(&impostor, &CHALLENGE)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(cookie.is_none());
    assert!(elevated_events(&events).is_empty());
}

/// An owner with only user-tier keys is told so at begin, before any
/// challenge is minted: 409, naming why.
#[tokio::test]
async fn an_owner_with_no_operator_tier_key_cannot_begin() {
    let self_enrolled = SoftKey::new(b"self-enrolled-key");
    let r = router(
        people(json!([self_enrolled.row("user", "software key")])).await,
        Arc::new(Captured::default()),
    );
    let (status, _, body) = post(&r, BEGIN_PATH, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("operator-tier"), "{body}");
}

/// Native transfer must follow THIS handoff's real begin/finish, not
/// merely an operator cookie or a challenge consumed for another run.
/// This fixture keeps the exact rows the real begin minted, consumes
/// each once, and uses the same P-256 authenticator as the controls above.
async fn native_people(creds: Value) -> String {
    let challenges = Arc::new(Mutex::new(
        std::collections::BTreeMap::<String, Value>::new(),
    ));
    let app = Router::new().fallback(move |method: Method, uri: Uri, bytes: axum::body::Bytes| {
        let creds = creds.clone();
        let challenges = challenges.clone();
        async move {
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let path = uri.path();
            let reply = if path == "/api/people" {
                json!([{"id":OWNER,"hire_date":"2026-01-05"}])
            } else if path.ends_with("/webauthn-credentials") {
                creds
            } else if path == "/api/people/presence-challenges" && method == Method::POST {
                let id = body["id"].as_str().unwrap().to_string();
                assert!(
                    challenges
                        .lock()
                        .unwrap()
                        .insert(id, body.clone())
                        .is_none()
                );
                body
            } else if let Some(id) = path
                .strip_prefix("/api/people/presence-challenges/")
                .and_then(|p| p.strip_suffix("/consume"))
            {
                challenges.lock().unwrap().remove(id).unwrap_or(Value::Null)
            } else {
                json!({})
            };
            axum::Json(reply)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn native_request(
    router: &Router,
    method: Method,
    path: &str,
    cookies: &str,
    body: Value,
) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, cookies)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn native_body(response: axum::response::Response) -> Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap(),
    )
    .unwrap()
}
fn cookie_pairs(response: &axum::response::Response) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect()
}
async fn native_pending(router: &Router) -> String {
    let r = native_request(router,Method::GET,"/api/auth/native/begin?client=fixture&challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&state=s", "",Value::Null).await;
    assert_eq!(r.status(), StatusCode::FOUND);
    cookie_pairs(&r)
        .into_iter()
        .find(|c| c.starts_with("boss_native_pending="))
        .unwrap()
}

#[tokio::test]
async fn native_operator_transfer_requires_the_same_handoffs_verified_ceremony() {
    use boss_gateway::native_auth::{NativeAuthState, native_router, registry::ClientDeclarations};
    let db = boss_testing::TestDb::new().await;
    let operator = SoftKey::new(b"native-operator-key");
    let events = Arc::new(Captured::default());
    let registry = Arc::new(
        ClientDeclarations::parse(
            r#"format_version=1
[[client]]
client="fixture"
version=1
redirect="fixture-client://auth"
display_name="Fixture app"
"#,
        )
        .unwrap(),
    );
    let r = router(
        native_people(json!([operator.row("operator", "operator key")])).await,
        events.clone(),
    )
    .merge(native_router(Arc::new(NativeAuthState::new(
        KEY.to_vec(),
        registry.clone(),
        Some(db.pool.clone()),
        AuthAudit::spawn(events.clone()),
    ))));
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    for scenario in [
        "positive",
        "other-handoff",
        "other-challenge",
        "missing-start",
        "different-session",
        "wrong-signature",
    ] {
        let pending = native_pending(&r).await;
        let browser = owners_session();
        let browser_cookie = format!("boss_session={}", browser.encode(KEY));
        let begin_cookie = format!("{pending}; {browser_cookie}");
        let started = native_request(&r, Method::POST, BEGIN_PATH, &begin_cookie, json!({})).await;
        assert_eq!(started.status(), StatusCode::OK);
        let starts = cookie_pairs(&started);
        let mut data = native_body(started).await;
        if scenario == "other-challenge" {
            let other =
                native_request(&r, Method::POST, BEGIN_PATH, &begin_cookie, json!({})).await;
            assert_eq!(other.status(), StatusCode::OK);
            data = native_body(other).await;
        }
        let challenge = URL_SAFE_NO_PAD
            .decode(data["publicKey"]["challenge"].as_str().unwrap())
            .unwrap();
        let mut finish_cookies = vec![pending.clone(), browser_cookie];
        if scenario != "missing-start" {
            finish_cookies.extend(starts);
        }
        if scenario == "different-session" {
            let mut changed = browser.clone();
            changed.expiry -= 1;
            finish_cookies[1] = format!("boss_session={}", changed.encode(KEY));
        }
        let assertion = if scenario == "wrong-signature" {
            operator.assertion_signed_by(&SoftKey::new(b"wrong-key"), &challenge)
        } else {
            operator.assertion(&challenge)
        };
        let finished = native_request(
            &r,
            Method::POST,
            FINISH_PATH,
            &finish_cookies.join("; "),
            json!({"challenge_id":data["challenge_id"],"credential":assertion}),
        )
        .await;
        if scenario == "wrong-signature" {
            assert_eq!(finished.status(), StatusCode::UNAUTHORIZED);
            assert!(cookie_pairs(&finished).is_empty());
            continue;
        }
        assert_eq!(finished.status(), StatusCode::OK);
        let finished_cookies = cookie_pairs(&finished);
        let elevated_value = finished_cookies
            .iter()
            .find_map(|p| p.strip_prefix("boss_session="))
            .unwrap();
        let elevated = Session::decode(elevated_value, KEY).unwrap();
        let now = boss_core::presence::now_epoch();
        assert_eq!(elevated.access_tier(now), "operator");
        let handoff = if scenario == "other-handoff" {
            native_pending(&r).await
        } else {
            pending
        };
        let mut consent_cookies = vec![handoff];
        consent_cookies.extend(finished_cookies);
        let completed = native_request(
            &r,
            Method::POST,
            "/api/auth/native/complete",
            &consent_cookies.join("; "),
            json!({}),
        )
        .await;
        if scenario != "positive" {
            assert_eq!(
                completed.status(),
                StatusCode::FORBIDDEN,
                "scenario {scenario}"
            );
            continue;
        }
        assert_eq!(completed.status(), StatusCode::FOUND);
        let url = Url::parse(completed.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let code = url
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        let redeemed = native_request(
            &r,
            Method::POST,
            "/api/auth/native/redeem",
            "",
            json!({"code":code,"verifier":verifier}),
        )
        .await;
        assert_eq!(redeemed.status(), StatusCode::OK);
        let result = native_body(redeemed).await;
        let native = Session::decode(result["session"].as_str().unwrap(), KEY).unwrap();
        assert_eq!(native.native_client(), Some("fixture"));
        assert_eq!(native.user_json(now), elevated.user_json(now));
        assert_eq!(native.expiry, elevated.expiry);
        assert_eq!(native.elevated_at(), elevated.elevated_at());
        // The returned session uses the existing current session key.
        assert!(
            Session::decode(
                result["session"].as_str().unwrap(),
                b"rotated-native-test-key"
            )
            .is_err()
        );
    }
    let issued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE kind='auth.native.code_issued'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        issued, 1,
        "only the same-handoff real assertion may issue a code"
    );
    let recorded = events.0.lock().unwrap();
    assert_eq!(
        recorded
            .iter()
            .filter(|e| e.kind == "auth.native.session_redeemed")
            .count(),
        1
    );
}
