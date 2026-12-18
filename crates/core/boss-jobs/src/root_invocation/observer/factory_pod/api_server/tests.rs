//! The API-server pod reader against loopback doubles of the API server, and
//! the production constructor against a peer that cannot complete a TLS
//! handshake. No test reaches a cluster.

use std::io::{Read as _, Write as _};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use boss_core::job::JobId;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::cycle::{
    AttestationDoor, CycleOutcome, ExpectedFactoryPod, FactoryPodObserver, Filing, LastFiling,
};
use super::super::launch::{SeatLogin, bind_factory_pod, factory_pod_name};
use super::*;
use crate::root_invocation::observer::Attestation;
use crate::root_invocation::{Lifecycle, RootBinding};

const NAMESPACE: &str = "boss-dev";
/// What the token file holds. No error, Debug output or byte before a
/// verified handshake may carry it.
const TOKEN: &str = "observer-pod-token-SENTINEL-never-in-an-error";
/// Long enough that a loaded gate drive is never read as an API server that
/// did not answer (backlog ec131700): only the timeout test wants one to lapse.
const PATIENT: StdDuration = StdDuration::from_secs(60);

fn launched() -> ExpectedFactoryPod {
    ExpectedFactoryPod {
        binding: RootBinding {
            actor: "agent-codex".parse().unwrap(),
            work_session: JobId::from_uuid(Uuid::from_u128(1)),
            invocation: Uuid::from_u128(2),
            adapter: "factory-loop".into(),
        },
        pod_uid: Uuid::from_u128(3),
    }
}

fn name() -> String {
    factory_pod_name(&launched().binding)
}

/// The launched pod as the API server answers it, its executor running.
fn pod() -> Value {
    let template = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {},
        "spec": {
            "restartPolicy": "Never",
            "automountServiceAccountToken": false,
            "securityContext": {"seccompProfile": {"type": "RuntimeDefault"}},
            "containers": [{"name": "executor", "image": "seat", "securityContext": {
                "allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}
            }}]
        }
    });
    let login = SeatLogin {
        actor: "agent-codex",
        home: ".codex",
    };
    let mut pod = bind_factory_pod(&template, &launched().binding, &[login]).unwrap();
    pod["metadata"]["uid"] = json!(launched().pod_uid.to_string());
    pod["metadata"]["namespace"] = json!(NAMESPACE);
    pod["status"] = json!({"containerStatuses": [{
        "name": "executor",
        "restartCount": 0,
        "state": {"running": {"startedAt": "2026-12-14T03:00:00Z"}},
    }]});
    pod
}

/// The API server's own answer for a pod it does not have.
fn not_found(name: &str) -> Value {
    json!({
        "kind": "Status",
        "apiVersion": "v1",
        "metadata": {},
        "status": "Failure",
        "message": format!("pods \"{name}\" not found"),
        "reason": "NotFound",
        "details": {"name": name, "kind": "pods"},
        "code": 404,
    })
}

fn token_file(token: &str) -> std::path::PathBuf {
    let file = boss_testing::scratch_dir("api-server-pods").join("token");
    boss_testing::write_file(&file, token);
    file
}

/// One request a double received.
#[derive(Debug, Clone)]
struct Seen {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
}

type Answer = Arc<dyn Fn() -> Response + Send + Sync>;

/// An API-server double: every request, whatever its path, is remembered
/// and answered by `answer`. A fallback, not a `.route(`, so the
/// request-latency inventory (which reads every `.route(` in the tree, test
/// files included) never counts it.
async fn double(answer: Answer) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let log = seen.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap| {
        let log = log.clone();
        let answer = answer.clone();
        async move {
            log.lock().unwrap().push(Seen {
                method,
                uri,
                headers,
            });
            answer()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

async fn answering(status: StatusCode, body: Value) -> (String, Arc<Mutex<Vec<Seen>>>) {
    double(Arc::new(move || {
        (status, axum::Json(body.clone())).into_response()
    }))
    .await
}

fn reader(base: &str, token_file: &Path, timeout: StdDuration) -> ApiServerPods {
    ApiServerPods::plain(base, NAMESPACE, token_file, timeout).expect("a reader")
}

fn seen(log: &Arc<Mutex<Vec<Seen>>>) -> Vec<Seen> {
    log.lock().unwrap().clone()
}

#[tokio::test]
async fn it_asks_the_api_server_for_that_pod_presenting_only_the_pod_token() {
    let (base, log) = answering(StatusCode::OK, pod()).await;
    let tokens = token_file(&format!("{TOKEN}\n"));
    // A trailing slash on the base is the caller's spelling, not a new path.
    let read = reader(&format!("{base}/"), &tokens, PATIENT)
        .read(&name())
        .await;
    assert_eq!(read, Ok(Some(pod())));
    let seen = seen(&log);
    assert_eq!(seen.len(), 1, "exactly one request: {seen:?}");
    let req = &seen[0];
    assert_eq!(req.method, Method::GET);
    assert_eq!(
        req.uri.path(),
        format!("/api/v1/namespaces/{NAMESPACE}/pods/{}", name())
    );
    // No resourceVersion, nor any other query: a quorum read, never the
    // watch cache, which is the port's contract.
    assert_eq!(req.uri.query(), None);
    assert_eq!(
        req.headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {TOKEN}").as_str()),
        "the token as the file holds it, its line end trimmed"
    );
    // The estate machine token every agent door holds, the executor's own
    // among them, is not this reader's to send (89530c55), nor any other
    // BOSS identity.
    let boss: Vec<&str> = req
        .headers
        .keys()
        .map(|k| k.as_str())
        .filter(|k| k.starts_with("x-boss"))
        .collect();
    assert!(boss.is_empty(), "no BOSS identity is presented: {boss:?}");
}

#[tokio::test]
async fn the_token_is_read_afresh_for_every_request() {
    let (base, log) = answering(StatusCode::OK, pod()).await;
    let tokens = token_file("first-token");
    let pods = reader(&base, &tokens, PATIENT);
    assert!(pods.read(&name()).await.is_ok());
    // The kubelet rotates a bound token in place.
    boss_testing::write_file(&tokens, "rotated-token");
    assert!(pods.read(&name()).await.is_ok());
    let bearers: Vec<String> = seen(&log)
        .iter()
        .map(|s| s.headers[AUTHORIZATION].to_str().unwrap().to_owned())
        .collect();
    assert_eq!(bearers, ["Bearer first-token", "Bearer rotated-token"]);
}

#[tokio::test]
async fn only_the_api_servers_own_not_found_for_that_pod_is_absent() {
    let (base, _) = answering(StatusCode::NOT_FOUND, not_found(&name())).await;
    let tokens = token_file(TOKEN);
    assert_eq!(
        reader(&base, &tokens, PATIENT).read(&name()).await,
        Ok(None)
    );

    // A 404 is not the API server saying the pod is gone unless its body is
    // that Status, for that pod: a proxy's 404, a wrong path, another pod.
    let mut another = not_found("factory-seat-another");
    another["details"]["name"] = json!("factory-seat-another");
    let mut not_pods = not_found(&name());
    not_pods["details"]["kind"] = json!("namespaces");
    for body in [
        json!({}),
        json!("404 page not found"),
        another,
        not_pods,
        json!({"kind": "Pod", "apiVersion": "v1"}),
    ] {
        let (base, _) = answering(StatusCode::NOT_FOUND, body.clone()).await;
        let read = reader(&base, &tokens, PATIENT).read(&name()).await;
        let why = read.expect_err(&format!("{body} is not absence"));
        assert!(why.contains("404"), "{why}");
    }
    // Nor is the Status with any other code.
    let (base, _) = answering(StatusCode::GONE, not_found(&name())).await;
    assert!(reader(&base, &tokens, PATIENT).read(&name()).await.is_err());
}

#[tokio::test]
async fn an_answer_that_is_not_that_pod_is_an_error() {
    let tokens = token_file(TOKEN);
    let mut renamed = pod();
    renamed["metadata"]["name"] = json!("factory-seat-another");
    let mut elsewhere = pod();
    elsewhere["metadata"]["namespace"] = json!("boss");
    let mut list = pod();
    list["kind"] = json!("PodList");
    let mut beta = pod();
    beta["apiVersion"] = json!("v1beta1");
    for body in [renamed, elsewhere, list, beta, json!({}), json!([pod()])] {
        let (base, _) = answering(StatusCode::OK, body.clone()).await;
        let read = reader(&base, &tokens, PATIENT).read(&name()).await;
        let why = read.expect_err(&format!("{body} is not the pod asked for"));
        assert!(why.contains("something other than pod"), "{why}");
    }
    // A body that is not JSON at all.
    let (base, _) = double(Arc::new(|| (StatusCode::OK, "<html>").into_response())).await;
    assert!(reader(&base, &tokens, PATIENT).read(&name()).await.is_err());
}

#[tokio::test]
async fn a_refusal_names_its_status_and_reason_and_quotes_no_body() {
    let tokens = token_file(TOKEN);
    let forbidden = json!({
        "kind": "Status",
        "apiVersion": "v1",
        "status": "Failure",
        "message": "pods is forbidden: QUOTED-MESSAGE-never-in-an-error",
        "reason": "Forbidden",
        "code": 403,
    });
    let (base, _) = answering(StatusCode::FORBIDDEN, forbidden).await;
    let why = reader(&base, &tokens, PATIENT)
        .read(&name())
        .await
        .unwrap_err();
    assert!(why.contains("403") && why.contains("(Forbidden)"), "{why}");
    assert!(
        !why.contains("QUOTED-MESSAGE") && !why.contains(TOKEN),
        "{why}"
    );

    // A reason that is not one word is not quoted either.
    let mut odd = not_found(&name());
    odd["reason"] = json!("Not Found: QUOTED-REASON");
    let (base, _) = answering(StatusCode::INTERNAL_SERVER_ERROR, odd).await;
    let why = reader(&base, &tokens, PATIENT)
        .read(&name())
        .await
        .unwrap_err();
    assert!(
        why.contains("500") && !why.contains("QUOTED-REASON"),
        "{why}"
    );
}

#[tokio::test]
async fn a_body_larger_than_a_pod_can_be_is_refused_however_it_is_sent() {
    let tokens = token_file(TOKEN);
    // Declared: the length alone refuses it.
    let declared = double(Arc::new(|| {
        (StatusCode::OK, vec![b' '; MAX_POD_BYTES + 1]).into_response()
    }))
    .await
    .0;
    // Undeclared: chunks with no length, read no further than the bound.
    let streamed = double(Arc::new(|| {
        let chunk = Bytes::from(vec![b' '; 64 * 1024]);
        let chunks =
            (0..=MAX_POD_BYTES / chunk.len()).map(move |_| Ok::<_, std::io::Error>(chunk.clone()));
        Response::new(Body::from_stream(futures::stream::iter(chunks)))
    }))
    .await
    .0;
    for base in [declared, streamed] {
        let why = reader(&base, &tokens, PATIENT)
            .read(&name())
            .await
            .unwrap_err();
        assert!(why.contains("larger than"), "{why}");
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let tokens = token_file(TOKEN);
    let (elsewhere, elsewhere_log) = answering(StatusCode::OK, pod()).await;
    let target = format!("{elsewhere}/api/v1/namespaces/{NAMESPACE}/pods/{}", name());
    let (base, _) = double(Arc::new(move || {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [(axum::http::header::LOCATION, target.clone())],
        )
            .into_response()
    }))
    .await;
    let why = reader(&base, &tokens, PATIENT)
        .read(&name())
        .await
        .unwrap_err();
    assert!(why.contains("307"), "{why}");
    assert!(
        seen(&elsewhere_log).is_empty(),
        "the token went nowhere else"
    );
}

#[tokio::test]
async fn an_unanswered_read_is_an_error_within_its_deadline() {
    let tokens = token_file(TOKEN);
    // Its own double: the answer waits without holding the test's one thread.
    let app = Router::new().fallback(|| async {
        tokio::time::sleep(StdDuration::from_secs(2)).await;
        (StatusCode::OK, axum::Json(pod())).into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let started = std::time::Instant::now();
    let why = reader(&base, &tokens, StdDuration::from_millis(200))
        .read(&name())
        .await
        .unwrap_err();
    assert!(why.contains("did not answer"), "{why}");
    assert!(started.elapsed() < StdDuration::from_secs(2), "{why}");
}

#[tokio::test]
async fn nothing_is_asked_for_a_name_that_is_not_an_object_name_or_without_a_token() {
    let (base, log) = answering(StatusCode::OK, pod()).await;
    let tokens = token_file(TOKEN);
    let pods = reader(&base, &tokens, PATIENT);
    for name in [
        "",
        "../../secrets/boss-observer",
        "factory-seat-x/status",
        "Factory-Seat",
        "-leading",
        "trailing-",
        "seat?resourceVersion=0",
        &"a".repeat(254),
    ] {
        assert!(pods.read(name).await.is_err(), "{name:?} was refused");
    }
    // A name at Kubernetes' own limit is asked for.
    let longest = "a".repeat(253);
    let _ = pods.read(&longest).await;
    assert_eq!(seen(&log).len(), 1, "only the valid name was asked for");

    // No token, an empty one, one that is not a header line: not asked.
    let missing = boss_testing::scratch_dir("api-server-pods-none").join("token");
    for file in [missing, token_file(" \n"), token_file("two\nlines")] {
        let why = reader(&base, &file, PATIENT)
            .read(&name())
            .await
            .unwrap_err();
        assert!(why.contains("not asked"), "{why}");
        assert!(why.contains(&file.display().to_string()), "{why}");
    }
    assert_eq!(
        seen(&log).len(),
        1,
        "no request went without a usable token"
    );
}

#[test]
fn a_reader_is_built_only_over_https_trusting_a_readable_ca() {
    let dir = boss_testing::scratch_dir("api-server-pods-ca");
    let ca = dir.join("ca.crt");
    boss_testing::write_file(
        &ca,
        include_str!("../../../../credentials/broker_stage/test-root.pem"),
    );
    let tokens = token_file(TOKEN);
    let build = |url: &str, namespace: &str, ca: &PathBuf, timeout: StdDuration| {
        ApiServerPods::new(url, namespace, ca, &tokens, timeout).map(|_| ())
    };
    assert_eq!(
        build("https://kubernetes.default.svc", NAMESPACE, &ca, PATIENT),
        Ok(())
    );
    assert_eq!(
        build("http://kubernetes.default.svc", NAMESPACE, &ca, PATIENT),
        Err(ReaderUnbuilt::NotHttps)
    );
    for namespace in ["", "Boss-Dev", "boss.dev", "boss/dev", &"a".repeat(64)] {
        assert_eq!(
            build("https://kubernetes.default.svc", namespace, &ca, PATIENT),
            Err(ReaderUnbuilt::NotANamespace),
            "{namespace:?}"
        );
    }
    assert_eq!(
        build(
            "https://kubernetes.default.svc",
            NAMESPACE,
            &ca,
            StdDuration::ZERO
        ),
        Err(ReaderUnbuilt::NoDeadline)
    );
    let not_pem = dir.join("not-pem");
    boss_testing::write_file(&not_pem, "not a certificate");
    for file in [not_pem, dir.join("absent")] {
        assert!(matches!(
            build("https://kubernetes.default.svc", NAMESPACE, &file, PATIENT),
            Err(ReaderUnbuilt::ClusterCa(_))
        ));
    }
    // Nothing the reader shows carries the token.
    let shown = format!(
        "{:?}",
        ApiServerPods::new(
            "https://kubernetes.default.svc",
            NAMESPACE,
            &ca,
            &tokens,
            PATIENT
        )
    );
    assert!(!shown.contains(TOKEN), "{shown}");
}

/// The production reader against a peer that answers plain HTTP: it hears a
/// TLS handshake and never the token, and the read is an error.
#[tokio::test]
async fn the_token_is_never_sent_before_a_handshake_the_cluster_ca_verified() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(StdDuration::from_secs(5)))
            .unwrap();
        let mut heard = vec![0; 16 * 1024];
        let n = socket.read(&mut heard).unwrap_or(0);
        heard.truncate(n);
        let body = serde_json::to_string(&pod()).unwrap();
        let _ = socket.write_all(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        heard
    });
    let dir = boss_testing::scratch_dir("api-server-pods-tls");
    let ca = dir.join("ca.crt");
    boss_testing::write_file(
        &ca,
        include_str!("../../../../credentials/broker_stage/test-root.pem"),
    );
    let tokens = token_file(TOKEN);
    let pods = ApiServerPods::new(
        &format!("https://127.0.0.1:{port}"),
        NAMESPACE,
        &ca,
        &tokens,
        PATIENT,
    )
    .unwrap();
    let why = pods.read(&name()).await.unwrap_err();
    let heard = peer.join().unwrap();
    assert_eq!(&heard[..2], &[22, 3], "a TLS handshake record came first");
    let visible = String::from_utf8_lossy(&heard).to_ascii_lowercase();
    assert!(!visible.contains(&TOKEN.to_ascii_lowercase()) && !visible.contains("authorization"));
    assert!(!why.contains(TOKEN), "{why}");
}

/// A door that retains whatever it is handed.
#[derive(Default)]
struct Kept(Mutex<Vec<Attestation>>);

#[async_trait]
impl AttestationDoor for &Kept {
    async fn file(&self, attested: &Attestation) -> Filing {
        self.0.lock().unwrap().push(attested.clone());
        Filing::Retained
    }
}

#[tokio::test]
async fn the_cycle_files_what_this_reader_reads() {
    let (base, _) = answering(StatusCode::OK, pod()).await;
    let tokens = token_file(TOKEN);
    let kept = Kept::default();
    let observer = FactoryPodObserver::new(
        reader(&base, &tokens, PATIENT),
        &kept,
        chrono::Duration::minutes(10),
    )
    .unwrap();
    let at = DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(20_000);
    let outcome = observer
        .cycle(&launched(), &LastFiling::Unmade, at, Uuid::from_u128(7))
        .await;
    let CycleOutcome::Filed(attested) = outcome else {
        panic!("nothing was filed: {outcome:?}");
    };
    assert_eq!(attested.observation.state, Lifecycle::Running);
    assert_eq!(attested.harness_incarnation, launched().pod_uid);
    assert_eq!(*kept.0.lock().unwrap(), [attested]);

    // And what it cannot vouch for is no evidence, never a stop.
    let (base, _) = answering(StatusCode::FORBIDDEN, json!({})).await;
    let observer = FactoryPodObserver::new(
        reader(&base, &tokens, PATIENT),
        &kept,
        chrono::Duration::minutes(10),
    )
    .unwrap();
    let outcome = observer
        .cycle(&launched(), &LastFiling::Unmade, at, Uuid::from_u128(8))
        .await;
    assert!(
        matches!(outcome, CycleOutcome::NoEvidence(_)),
        "{outcome:?}"
    );
    assert_eq!(kept.0.lock().unwrap().len(), 1);
}
