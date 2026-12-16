//! The HTTP filing door against loopback doubles of the intake, and, with
//! the `postgres` feature, against the REAL intake behind the REAL observer
//! credential door on a private TestDb (never production).

use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use boss_core::actor::ActorId;
use boss_core::job::JobId;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::root_invocation::{Lifecycle, LifecycleObservation, RootBinding};

const ADAPTER: &str = "fixture-factory-loop";
const CREDENTIAL: &str = "fixture-observer-credential-0123456789abcdef0123456789abcdef";

/// Long enough that a loaded gate drive is never read as an intake that did
/// not answer (backlog ec131700): only the timeout test wants one to lapse.
const PATIENT: StdDuration = StdDuration::from_secs(60);

fn attested(evidence: u128) -> Attestation {
    Attestation {
        observer: crate::observer_credential::actor_of(ADAPTER),
        harness_incarnation: Uuid::from_u128(30),
        observation: LifecycleObservation {
            binding: RootBinding {
                actor: ActorId::RegisteredAgent("agent-fixture-root".into()),
                work_session: JobId::from_uuid(Uuid::from_u128(10)),
                invocation: Uuid::from_u128(20),
                adapter: ADAPTER.into(),
            },
            state: Lifecycle::Running,
            observed_at: Utc::now() - Duration::seconds(1),
            evidence: Uuid::from_u128(evidence),
        },
    }
}

/// One request a double received.
#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
}

/// An intake double: every request, whatever its path, is remembered and
/// answered `status` with `body`. A fallback, not a `.route(`, so the
/// request-latency inventory (which reads every `.route(` in the tree,
/// test files included) never counts it.
async fn double(
    status: StatusCode,
    headers: Vec<(&'static str, String)>,
    body: Value,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, req_headers: HeaderMap, req_body: Bytes| {
            let log = log.clone();
            let headers = headers.clone();
            let body = body.clone();
            async move {
                log.lock().unwrap().push(Seen {
                    method,
                    path: uri.path().to_owned(),
                    headers: req_headers,
                    body: req_body,
                });
                let mut resp = (status, axum::Json(body)).into_response();
                for (name, value) in headers {
                    resp.headers_mut().insert(name, value.parse().unwrap());
                }
                resp
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

fn door(base: &str, timeout: StdDuration) -> HttpAttestationDoor {
    HttpAttestationDoor::new(base, CREDENTIAL, timeout).expect("a door")
}

fn retained_answer(status: StatusCode, outcome: &str, a: &Attestation) -> (StatusCode, Value) {
    (
        status,
        json!({
            "outcome": outcome,
            "observer": a.observer.to_string(),
            "adapter": a.observation.binding.adapter,
            "evidence": a.observation.evidence,
        }),
    )
}

fn texts(filing: &Filing) -> String {
    match filing {
        Filing::Retained => String::new(),
        Filing::Refused(why) | Filing::AlreadyStopped(why) | Filing::Unknown(why) => why.clone(),
    }
}

#[tokio::test]
async fn it_posts_the_attestation_to_the_intake_presenting_only_the_observer_credential() {
    let a = attested(40);
    let (status, body) = retained_answer(StatusCode::CREATED, "attested", &a);
    let (base, seen) = double(status, vec![], body).await;
    // A trailing slash on the base is the caller's spelling, not a new path.
    let filing = door(&format!("{base}/"), PATIENT).file(&a).await;
    assert_eq!(filing, Filing::Retained);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one request: {seen:?}");
    let req = &seen[0];
    assert_eq!(req.method, Method::POST);
    assert_eq!(req.path, ATTESTATIONS_PATH);
    assert_eq!(
        req.headers
            .get(crate::observer_credential::HEADER)
            .and_then(|v| v.to_str().ok()),
        Some(CREDENTIAL)
    );
    // The observer is isolated from every root it attests (89530c55): it
    // carries no other x-boss-* identity, the estate machine token every
    // agent door holds among them, and asserts no user.
    let others: Vec<&str> = req
        .headers
        .keys()
        .map(|k| k.as_str())
        .filter(|k| k.starts_with("x-boss-") && *k != crate::observer_credential::HEADER)
        .collect();
    assert!(others.is_empty(), "other identities rode along: {others:?}");
    assert!(req.headers.get("authorization").is_none());
    // The body is exactly the attestation, as the intake's strict reader takes it.
    let sent: Attestation = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(sent, a);
}

#[tokio::test]
async fn already_attested_for_this_evidence_is_retained() {
    let a = attested(41);
    let (status, body) = retained_answer(StatusCode::OK, "already-attested", &a);
    let (base, _) = double(status, vec![], body).await;
    assert_eq!(door(&base, PATIENT).file(&a).await, Filing::Retained);
}

#[tokio::test]
async fn a_retained_answer_about_another_attestation_is_unknown() {
    let a = attested(42);
    let other = attested(43);
    let (status, body) = retained_answer(StatusCode::CREATED, "attested", &other);
    let (base, _) = double(status, vec![], body).await;
    assert!(
        matches!(door(&base, PATIENT).file(&a).await, Filing::Unknown(_)),
        "an answer naming another evidence id says nothing of this one"
    );
    // Nor is a success status without the intake's word for it.
    let (base, _) = double(StatusCode::OK, vec![], json!({"ok": true})).await;
    assert!(matches!(
        door(&base, PATIENT).file(&a).await,
        Filing::Unknown(_)
    ));
    // Nor the intake's word on a status that is not a success.
    let (status, body) = retained_answer(StatusCode::SERVICE_UNAVAILABLE, "attested", &a);
    let (base, _) = double(status, vec![], body).await;
    assert!(matches!(
        door(&base, PATIENT).file(&a).await,
        Filing::Unknown(_)
    ));
}

#[tokio::test]
async fn the_intakes_refusal_is_refused_in_its_own_words() {
    let a = attested(44);
    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::CONFLICT,
        StatusCode::UNPROCESSABLE_ENTITY,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let (base, _) = double(
            status,
            vec![],
            json!({"outcome": "refused", "why": "this observer holds no grant for the adapter; nothing was retained"}),
        )
        .await;
        match door(&base, PATIENT).file(&a).await {
            Filing::Refused(why) => {
                assert!(why.contains("holds no grant"), "{why}");
                assert!(why.contains(status.as_str()), "{why}");
            }
            other => panic!("{status}: {other:?}"),
        }
    }
}

/// Design 3c174524 D4: the one refusal that says something about the root is
/// told apart by its name, never by its prose, and only about this filing.
#[tokio::test]
async fn already_stopped_is_told_apart_from_every_other_refusal() {
    let running = attested(60);
    let mut stopped = attested(60);
    stopped.observation.state = Lifecycle::Stopped;
    let why = "this root's stop is already attested";
    let named = |evidence: u128| {
        json!({
            "outcome": "refused",
            "refusal": ALREADY_STOPPED,
            "why": why,
            "evidence": Uuid::from_u128(evidence),
        })
    };
    let told = |a: Attestation, status, body| async move {
        let (base, _) = double(status, vec![], body).await;
        door(&base, PATIENT).file(&a).await
    };
    let conflict = StatusCode::CONFLICT;
    let filing = told(running.clone(), conflict, named(60)).await;
    assert!(
        matches!(&filing, Filing::AlreadyStopped(said) if said.contains(why)),
        "{filing:?}"
    );
    let prose = json!({"outcome": "refused", "why": why, "evidence": Uuid::from_u128(60)});
    let filing = told(running.clone(), conflict, prose).await;
    assert!(matches!(filing, Filing::Refused(_)), "{filing:?}");
    for (case, a, status, body) in [
        ("another filing's", running.clone(), conflict, named(61)),
        ("a stop's own", stopped, conflict, named(60)),
        ("on a success", running, StatusCode::OK, named(60)),
    ] {
        let filing = told(a, status, body).await;
        assert!(matches!(filing, Filing::Unknown(_)), "{case}: {filing:?}");
    }
}

/// Read no further than the bound, whether or not the length is declared,
/// though what arrives first says the attestation was retained.
#[tokio::test]
async fn an_answer_larger_than_any_of_the_intakes_is_unknown_however_it_is_sent() {
    let a = attested(62);
    let (_, mut padded) = retained_answer(StatusCode::CREATED, "attested", &a);
    padded["zz"] = json!("x".repeat(MAX_ANSWER_BYTES));
    let (declared, _) = double(StatusCode::CREATED, vec![], padded.clone()).await;
    let padded = Bytes::from(padded.to_string());
    let app = Router::new().fallback(move || {
        let padded = padded.clone();
        let chunks: Vec<_> = (0..padded.len())
            .step_by(1024)
            .map(|at| Ok::<_, std::io::Error>(padded.slice(at..padded.len().min(at + 1024))))
            .collect();
        let body = axum::body::Body::from_stream(futures::stream::iter(chunks));
        async move { (StatusCode::CREATED, body) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let streamed = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (case, base) in [("declared", declared), ("streamed", streamed)] {
        match door(&base, PATIENT).file(&a).await {
            Filing::Unknown(why) => assert!(why.contains("larger than"), "{case}: {why}"),
            other => panic!("{case}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn the_intakes_unknown_is_unknown() {
    let a = attested(45);
    let (base, _) = double(
        StatusCode::SERVICE_UNAVAILABLE,
        vec![],
        json!({"outcome": "unknown", "why": "whether the attestation was retained is unknown", "evidence": a.observation.evidence}),
    )
    .await;
    match door(&base, PATIENT).file(&a).await {
        Filing::Unknown(why) => assert!(why.contains("is unknown"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_answer_that_is_not_the_intakes_is_unknown_and_not_quoted() {
    let a = attested(46);
    // A gate or proxy in front of the intake: its body is not the intake's
    // vocabulary, so it decides nothing, and nothing of it is echoed.
    let (base, _) = double(
        StatusCode::UNAUTHORIZED,
        vec![],
        json!({"error": "FOREIGN-BODY-TEXT"}),
    )
    .await;
    match door(&base, PATIENT).file(&a).await {
        Filing::Unknown(why) => {
            assert!(why.contains("401"), "{why}");
            assert!(!why.contains("FOREIGN-BODY-TEXT"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_credential_goes_nowhere_else() {
    let a = attested(47);
    let (elsewhere, elsewhere_seen) = double(StatusCode::CREATED, vec![], json!({})).await;
    let (base, _) = double(
        StatusCode::TEMPORARY_REDIRECT,
        vec![("location", format!("{elsewhere}{ATTESTATIONS_PATH}"))],
        json!({}),
    )
    .await;
    let filing = door(&base, PATIENT).file(&a).await;
    assert!(matches!(filing, Filing::Unknown(_)), "{filing:?}");
    assert!(
        elsewhere_seen.lock().unwrap().is_empty(),
        "the redirect's target received the credential"
    );
}

#[tokio::test]
async fn an_intake_that_does_not_answer_in_time_is_unknown() {
    // Accepts the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (conn, _) = listener.accept().await.unwrap();
            open.push(conn);
        }
    });
    let filing = door(&base, StdDuration::from_millis(200))
        .file(&attested(48))
        .await;
    held.abort();
    assert!(matches!(filing, Filing::Unknown(_)), "{filing:?}");
    assert!(!texts(&filing).contains(CREDENTIAL));
}

#[tokio::test]
async fn an_unreachable_intake_is_unknown_and_never_names_the_credential() {
    // Held, not released, so no other bind(0) can be handed it meanwhile.
    let dark = boss_testing::dark_port();
    let d = door(&dark.base, PATIENT);
    let filing = d.file(&attested(49)).await;
    assert!(matches!(filing, Filing::Unknown(_)), "{filing:?}");
    assert!(!texts(&filing).contains(CREDENTIAL));
    assert!(!format!("{d:?}").contains(CREDENTIAL), "{d:?}");
}

#[test]
fn a_door_is_not_built_on_a_credential_it_could_not_present_or_without_a_deadline() {
    let base = "http://127.0.0.1:1";
    assert!(HttpAttestationDoor::new(base, "", PATIENT).is_err());
    assert!(HttpAttestationDoor::new(base, "line\nbreak", PATIENT).is_err());
    assert!(HttpAttestationDoor::new(base, CREDENTIAL, StdDuration::ZERO).is_err());
    assert!(HttpAttestationDoor::new(base, CREDENTIAL, PATIENT).is_ok());
    // The refusal never names the value either.
    let err = HttpAttestationDoor::new(base, "secret\nvalue", PATIENT).unwrap_err();
    assert!(!err.to_string().contains("secret"), "{err}");
}

/// The real route, the real door, a real PostgreSQL (TestDb): the wire this
/// door speaks is the one the intake reads.
#[cfg(feature = "postgres")]
mod against_the_intake {
    use super::*;
    use crate::root_invocation::observer::intake::{AttestationIntakeState, router};
    use boss_testing::TestDb;

    #[test]
    fn the_path_is_the_intakes_own() {
        assert_eq!(
            ATTESTATIONS_PATH,
            crate::root_invocation::observer::intake::ATTESTATIONS_PATH
        );
    }

    async fn intake(db: &TestDb) -> String {
        let dir = boss_testing::scratch_dir("http-attestation-door");
        boss_testing::write_file(&dir.join(format!("{ADAPTER}.current")), CREDENTIAL);
        let app = crate::observer_credential::mount(
            router(AttestationIntakeState {
                pool: db.pool.clone(),
            }),
            dir,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    /// `#[cfg(test)]` states for the write-fact pin what the parent's
    /// `mod tests;` already makes true.
    #[cfg(test)]
    async fn grant(db: &TestDb) {
        sqlx::query(
            "INSERT INTO root_lifecycle_observer_grants (observer, adapters) VALUES ($1, $2)",
        )
        .bind(crate::observer_credential::actor_of(ADAPTER).to_string())
        .bind(vec![ADAPTER.to_string()])
        .execute(&db.pool)
        .await
        .unwrap();
    }

    async fn rows(db: &TestDb) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM root_lifecycle_attestations")
            .fetch_one(&db.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_granted_observer_is_retained_and_a_refiling_reconciles() {
        let db = TestDb::new().await;
        grant(&db).await;
        let d = door(&intake(&db).await, PATIENT);
        let a = attested(50);
        assert_eq!(d.file(&a).await, Filing::Retained);
        // The filer of an unanswered commit files the same one again.
        assert_eq!(d.file(&a).await, Filing::Retained);
        assert_eq!(rows(&db).await, 1);
    }

    #[tokio::test]
    async fn an_ungranted_observer_is_refused_by_the_intake_and_nothing_is_retained() {
        let db = TestDb::new().await;
        let d = door(&intake(&db).await, PATIENT);
        match d.file(&attested(51)).await {
            Filing::Refused(why) => assert!(why.contains("no grant"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(rows(&db).await, 0);
    }

    #[tokio::test]
    async fn a_credential_no_slot_holds_is_refused_by_the_intake() {
        let db = TestDb::new().await;
        grant(&db).await;
        let d = HttpAttestationDoor::new(&intake(&db).await, "not-the-credential", PATIENT)
            .expect("a door");
        assert!(matches!(d.file(&attested(52)).await, Filing::Refused(_)));
        assert_eq!(rows(&db).await, 0);
    }

    /// Read as unknown, the cycle would file the same Running again; as any
    /// other refusal, a fresh one every round.
    #[tokio::test]
    async fn a_running_after_the_stop_is_read_as_already_stopped() {
        let db = TestDb::new().await;
        grant(&db).await;
        let d = door(&intake(&db).await, PATIENT);
        let mut stopped = attested(53);
        stopped.observation.state = Lifecycle::Stopped;
        assert_eq!(d.file(&stopped).await, Filing::Retained);
        match d.file(&attested(54)).await {
            Filing::AlreadyStopped(why) => assert!(why.contains("already attested"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(rows(&db).await, 1);
    }
}
