use super::*;
use std::io::{Read, Write};

/// What OpenSSL says when it refuses the peer's certificate: a foreign
/// root, a wrong hostname and an expired leaf all read this way.
const VERIFY_REFUSAL: &str = "certificate verify failed";

/// Release a `serve` thread still waiting in accept() for a client that
/// never came. Never accepted when the client already was.
fn release(address: std::net::SocketAddr) {
    drop(std::net::TcpStream::connect(address));
}

/// What the observer did, asserted on its Result rather than on
/// `is_ok()` (backlog d17da356). An expected accept that failed panics
/// WITH the observer's error, so a deadline reads as a deadline in a gate
/// receipt; an expected refusal must be the TLS verification refusing the
/// peer, because a socket that never answered is not a refusal.
fn assert_observed(result: &Result<Vec<u8>, String>, accepted: bool, case: &str) {
    match (result, accepted) {
        (Ok(_), true) => {}
        (Err(error), true) => {
            panic!("{case}: the TLS observer was expected to accept and failed: {error}")
        }
        (Ok(_), false) => panic!("{case}: the TLS observer was expected to refuse and accepted"),
        (Err(error), false) => assert!(
            error.contains(VERIFY_REFUSAL),
            "{case}: the TLS observer was expected to refuse with {VERIFY_REFUSAL:?} and failed otherwise: {error}"
        ),
    }
}

async fn synthetic_leaf(trust_override: bool) {
    let pair = OpenSslIssuer.mint(Utc::now()).await.unwrap();
    let trust = if trust_override {
        OpenSslIssuer.mint(Utc::now()).await.unwrap().trust
    } else {
        pair.trust.clone()
    };
    let (address, server) = serve(&pair);
    // The injection is test-only. Production has only the fixed cluster target.
    let result = ServedLeaf.observe_test(&trust, address).await;
    release(address);
    server.join().unwrap();
    assert_observed(&result, !trust_override, "synthetic leaf");
    if let Ok(pem) = &result {
        assert_eq!(pem, pair.pem.as_bytes());
    }
}
// No clock decides this exchange (d17da356, the f357be08 rule). The
// server waited 4 s for its client, from BEFORE the parent spawned the
// isolated child, so a fresh process's start under a loaded bay ran out
// the window, the listener closed and the child's connect was refused:
// "isolated synthetic child failed" on train ed012255 and gate c916002b.
// Every wait now ends on an event the other side always produces — the
// client's connect or `release`, its handshake or its refusal, its close.
fn serve(pair: &Certificate) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let mut builder =
        openssl::ssl::SslAcceptor::mozilla_intermediate_v5(openssl::ssl::SslMethod::tls()).unwrap();
    builder
        .set_private_key(&openssl::pkey::PKey::private_key_from_pem(pair.key.as_bytes()).unwrap())
        .unwrap();
    builder
        .set_certificate(&openssl::x509::X509::from_pem(pair.pem.as_bytes()).unwrap())
        .unwrap();
    let acceptor = builder.build();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        if let Ok(mut stream) = acceptor.accept(socket) {
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            let _=stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (address, server)
}

#[tokio::test]
async fn a_real_tls_peer_returns_its_canonical_leaf_with_only_selected_trust() {
    synthetic_leaf(false).await;
}

#[tokio::test]
async fn a_foreign_public_root_cannot_qualify_a_served_leaf() {
    synthetic_leaf(true).await;
}

#[tokio::test]
async fn a_trusted_peer_still_requires_the_fixed_hostname_and_current_certificate() {
    use openssl::{
        asn1::Asn1Time,
        hash::MessageDigest,
        pkey::PKey,
        x509::{X509, X509NameBuilder, extension::SubjectAlternativeName},
    };
    for (host, expired, accepted) in [
        (HOST, false, true),
        ("other.invalid", false, false),
        (HOST, true, false),
    ] {
        let mut pair = OpenSslIssuer.mint(Utc::now()).await.unwrap();
        let key = PKey::private_key_from_pem(pair.key.as_bytes()).unwrap();
        let mut name = X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", host).unwrap();
        let name = name.build();
        let mut certificate = X509::builder().unwrap();
        certificate.set_version(2).unwrap();
        certificate
            .set_serial_number(
                &openssl::bn::BigNum::from_u32(17)
                    .unwrap()
                    .to_asn1_integer()
                    .unwrap(),
            )
            .unwrap();
        certificate.set_subject_name(&name).unwrap();
        certificate.set_issuer_name(&name).unwrap();
        certificate.set_pubkey(&key).unwrap();
        certificate
            .set_not_before(&Asn1Time::from_unix(Utc::now().timestamp() - 86400).unwrap())
            .unwrap();
        certificate
            .set_not_after(
                &Asn1Time::from_unix(Utc::now().timestamp() + if expired { -1 } else { 86400 })
                    .unwrap(),
            )
            .unwrap();
        let san = SubjectAlternativeName::new()
            .dns(host)
            .build(&certificate.x509v3_context(None, None))
            .unwrap();
        certificate.append_extension(san).unwrap();
        certificate.sign(&key, MessageDigest::sha256()).unwrap();
        pair.pem = String::from_utf8(certificate.build().to_pem().unwrap()).unwrap();
        pair.trust = pair.pem.clone();
        let (address, server) = serve(&pair);
        let result = ServedLeaf.observe_test(&pair.trust, address).await;
        release(address);
        server.join().unwrap();
        assert_observed(
            &result,
            accepted,
            &format!("host {host}, expired {expired}"),
        );
    }
}

#[tokio::test]
#[ignore = "invoked in an isolated environment by the owning subprocess test"]
async fn isolated_tls_environment_child() {
    let trust =
        std::fs::read_to_string(std::env::var_os("BOSS_TLS_TEST_SELECTED_PUBLIC_CA").unwrap())
            .unwrap();
    let address = std::env::var("BOSS_TLS_TEST_ADDRESS")
        .unwrap()
        .parse()
        .unwrap();
    let expected = std::env::var("BOSS_TLS_TEST_EXPECT").unwrap() == "accepted";
    let result = ServedLeaf.observe_test(&trust, address).await;
    assert_observed(&result, expected, &format!("isolated child at {address}"));
}

#[tokio::test]
async fn inherited_keylogging_ambient_ca_and_proxy_settings_cannot_change_the_tls_observer() {
    for foreign in [false, true] {
        let pair = OpenSslIssuer.mint(Utc::now()).await.unwrap();
        let selected = if foreign {
            OpenSslIssuer.mint(Utc::now()).await.unwrap().trust
        } else {
            pair.trust.clone()
        };
        let root = boss_testing::scratch_dir("tls-observer-isolated-environment");
        let ambient = root.join("ambient-public-ca.pem");
        let selected_path = root.join("selected-public-ca.pem");
        let keylog = root.join("must-not-write-session-keys");
        std::fs::write(&ambient, pair.trust.as_bytes()).unwrap();
        std::fs::write(&selected_path, selected.as_bytes()).unwrap();
        let (address, server) = serve(&pair);
        let output = isolated_child(
            &selected_path,
            address,
            if foreign { "refused" } else { "accepted" },
        )
        .env("SSLKEYLOGFILE", &keylog)
        .env("SSL_CERT_FILE", &ambient)
        .env("SSL_CERT_DIR", &root)
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .output()
        .unwrap();
        release(address);
        server.join().unwrap();
        std::fs::write(root.join("child.stdout"), &output.stdout).unwrap();
        std::fs::write(root.join("child.stderr"), &output.stderr).unwrap();
        assert!(
            output.status.success(),
            "isolated synthetic child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !keylog.exists() || std::fs::metadata(keylog).unwrap().len() == 0,
            "the observer must not export session keys"
        );
    }
}

/// `isolated_tls_environment_child` in a fresh process of this test
/// binary, observing `address` with the trust at `selected`.
fn isolated_child(
    selected: &std::path::Path,
    address: std::net::SocketAddr,
    expect: &str,
) -> std::process::Command {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "handlers::managed_collector_tls::observer::tests::isolated_tls_environment_child",
            "--ignored",
            "--nocapture",
        ])
        .env("BOSS_TLS_TEST_SELECTED_PUBLIC_CA", selected)
        .env("BOSS_TLS_TEST_ADDRESS", address.to_string())
        .env("BOSS_TLS_TEST_EXPECT", expect);
    child
}

/// A loopback port nothing listens on, HELD so no other bind(0) can be
/// handed it while the child connects, and the error a connect to it
/// reads — the text the observer itself would carry.
fn a_dead_address() -> (boss_testing::DarkPort, String) {
    let dark = boss_testing::dark_port();
    let error = std::net::TcpStream::connect(dark.addr)
        .unwrap_err()
        .to_string();
    (dark, error)
}

// Backlog d17da356: the child asserted `observe_test(..).is_ok() ==
// expected`, so on train ed012255 and gate c916002b a failed observation
// reached the receipt as "left: false, right: true" and nothing else —
// assertion-shaped, so the equipment classifier read it as the branch's.
// An expected accept that fails must carry the observer's own error.
#[tokio::test]
async fn an_isolated_child_that_cannot_observe_names_the_observers_error() {
    let root = boss_testing::scratch_dir("tls-observer-child-names-its-error");
    let selected = root.join("selected-public-ca.pem");
    std::fs::write(
        &selected,
        OpenSslIssuer.mint(Utc::now()).await.unwrap().trust,
    )
    .unwrap();
    let (dark, error) = a_dead_address();
    let output = isolated_child(&selected, dark.addr, "accepted")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "the child observed a dead socket");
    assert!(
        stderr.contains(&error),
        "the child's failure must name the observer's error {error:?}: {stderr}"
    );
}

// The same child expecting a refusal passed on ANY error, so a socket
// that never answered counted as the observer refusing a foreign root.
// A refusal is the TLS verification refusing the peer, or it is a failure.
#[tokio::test]
async fn an_isolated_child_expecting_refusal_does_not_count_a_dead_socket() {
    let root = boss_testing::scratch_dir("tls-observer-child-refusal-kind");
    let selected = root.join("selected-public-ca.pem");
    std::fs::write(
        &selected,
        OpenSslIssuer.mint(Utc::now()).await.unwrap().trust,
    )
    .unwrap();
    let (dark, error) = a_dead_address();
    let output = isolated_child(&selected, dark.addr, "refused")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a dead socket passed as a TLS refusal"
    );
    assert!(
        stderr.contains(VERIFY_REFUSAL) && stderr.contains(&error),
        "the child must say it wanted a verification refusal and got {error:?}: {stderr}"
    );
}

// The true cause of the two reds. `serve` gave its client a 4 s accept
// window that started BEFORE the parent spawned the child, so the whole
// of a fresh test process's start under a loaded bay ran inside it; past
// it the listener was gone and the child's connect was refused. The
// server now waits for the event its client always produces (f357be08).
#[tokio::test]
async fn a_child_that_starts_after_its_server_is_still_served() {
    let pair = OpenSslIssuer.mint(Utc::now()).await.unwrap();
    let root = boss_testing::scratch_dir("tls-observer-late-child");
    let selected = root.join("selected-public-ca.pem");
    std::fs::write(&selected, pair.trust.as_bytes()).unwrap();
    let (address, server) = serve(&pair);
    // Past the old window, standing in for a slow process start.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    let output = isolated_child(&selected, address, "accepted")
        .output()
        .unwrap();
    release(address);
    server.join().unwrap();
    assert!(
        output.status.success(),
        "a late child was not served: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

use super::evidence::LeafReader;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The wait every loopback stub read below holds: the test's own, not the
/// production 15 s a loaded gate drive outlived (backlog edca7e41: red
/// train 1b2ef0e0 recorded no status from a stub that was there).
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

struct Native {
    secret: Value,
    pod: Value,
    trust: Value,
}
#[async_trait]
impl NativeReads for Native {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let value = match &target {
            Target::Secret => &self.secret,
            Target::BrokerPod(name) if self.pod["metadata"]["name"] == *name => &self.pod,
            Target::PublicTrust => &self.trust,
            _ => return Err(Refused),
        };
        Ok(NativeReply {
            target,
            status: Some(200),
            headers: vec![("synthetic-original".into(), vec![255, 0, 1])],
            body: serde_json::to_vec(value).unwrap(),
            error: None,
        })
    }
}
struct FreshTrust(Arc<Native>);
#[async_trait]
impl CurrentTrustReader for FreshTrust {
    async fn observe(&self, invocation: uuid::Uuid) -> Result<CurrentTrustObservation, Refused> {
        Ok(CurrentTrustObservation {
            invocation,
            observation: uuid::Uuid::new_v4(),
            observed_at: Utc::now(),
            native: self.0.read(Target::PublicTrust).await?,
        })
    }
}
struct Leaf(Vec<u8>);
#[async_trait]
impl LeafReader for Leaf {
    async fn observe(&self, _: &str) -> TlsObservation {
        TlsObservation {
            started_at: Utc::now(),
            completed_at: Utc::now(),
            peer_der: openssl::x509::X509::from_pem(&self.0)
                .unwrap()
                .to_der()
                .unwrap(),
            peer_pem: self.0.clone(),
            error: None,
        }
    }
}
async fn observed_fixture() -> (
    ProtectedObserver,
    SecretData,
    uuid::Uuid,
    std::path::PathBuf,
) {
    observed_rotation_fixture(false).await
}
async fn observed_rotation_fixture(
    rotation: bool,
) -> (
    ProtectedObserver,
    SecretData,
    uuid::Uuid,
    std::path::PathBuf,
) {
    use base64::Engine;
    use rsa::sha2::{Digest, Sha256};
    let (store, observed, pod, root, generation, _) =
        super::super::tests::observer_fixture(rotation).await;
    let selected = slot(&observed, "next")
        .unwrap()
        .or(slot(&observed, "current").unwrap())
        .unwrap();
    let original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    let trust = json!({"kind":"ConfigMap","metadata":{"namespace":"boss-dev","name":"boss-managed-cache-public-trust","uid":uuid::Uuid::new_v4(),"resourceVersion":"trust:1"},"data":{"ca.crt":selected.trust}});
    store
        .retain_trust(installation::TrustPlan {
            installation: original.installation,
            generation,
            public_trust_sha256: format!("{:x}", Sha256::digest(selected.trust.as_bytes())),
            original: trust.clone(),
        })
        .await
        .unwrap();
    let data = observed
        .data
        .iter()
        .map(|(key, value)| {
            (
                key.clone(),
                json!(base64::engine::general_purpose::STANDARD.encode(value)),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let native = Arc::new(Native {
        secret: json!({"kind":"Secret","metadata":{"namespace":NAMESPACE,"name":SECRET,"uid":observed.uid,"resourceVersion":observed.version},"data":data}),
        pod,
        trust,
    });
    let mut observer = ProtectedObserver::new(
        store,
        native.clone(),
        Some(Arc::new(FreshTrust(native))),
        None,
    );
    observer.leaf = Arc::new(Leaf(selected.pem.into_bytes()));
    (observer, observed, generation, root)
}

#[tokio::test]
async fn fresh_independent_native_trust_and_tls_observations_can_qualify_initial_promotion() {
    let (observer, observed, generation, root) = observed_fixture().await;
    let selected = slot(&observed, "next").unwrap().unwrap();
    let effect = observer
        .observe(&observed, generation, &selected.pem)
        .await
        .unwrap();
    assert_eq!(effect.secret_uid, observed.uid);
    assert_eq!(effect.secret_version, observed.version);
    assert_eq!(effect.installed_trust_generation, generation);
    assert!(!effect.old_collectors_absent);
    assert!(effect.retired_generation.is_none());
    let records = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("tls-observation-")
        })
        .count();
    assert!(
        records >= 7,
        "whole originals and final manifest must be retained"
    );
}

#[tokio::test]
async fn the_production_peer_adapter_conserves_actual_der_and_full_error() {
    let pair = OpenSslIssuer.mint(Utc::now()).await.unwrap();
    let pem = pair.pem.into_bytes();
    let wanted = openssl::x509::X509::from_pem(&pem)
        .unwrap()
        .to_der()
        .unwrap();
    let observation = TlsObservation::from_peer(Utc::now(), Ok(pem.clone()));
    assert_eq!(observation.peer_der, wanted);
    assert_eq!(observation.peer_pem, pem);
    let diagnostic =
        "the whole synthetic TLS diagnostic, including the first failure and final error";
    assert_eq!(
        TlsObservation::from_peer(Utc::now(), Err(diagnostic.into()))
            .error
            .as_deref(),
        Some(diagnostic)
    );
}

#[tokio::test]
async fn a_current_trust_producer_performs_a_fresh_named_read_instead_of_replaying_a_plan() {
    let (observer, _, _, _) = observed_fixture().await;
    let reader = HttpCurrentTrust::new(observer.native.clone());
    let invocation = uuid::Uuid::new_v4();
    let first = reader.observe(invocation).await.unwrap();
    let second = reader.observe(invocation).await.unwrap();
    assert_eq!(first.invocation, invocation);
    assert_ne!(first.observation, second.observation);
    assert_eq!(first.native.body, second.native.body);
    assert!(matches!(first.native.target, Target::PublicTrust));
}

#[tokio::test]
async fn native_http_retains_raw_body_status_and_headers_without_following_redirects() {
    use axum::{Router, response::IntoResponse};
    let raw = vec![0, 255, 1, 2, 3, 10];
    for status in [200_u16, 302, 403, 404] {
        let response = raw.clone();
        let app = Router::new().fallback(move |request: axum::extract::Request| {
            let response = response.clone();
            async move {
                assert_eq!(request.method(), axum::http::Method::GET);
                assert_eq!(
                    request.uri().path(),
                    "/api/v1/namespaces/boss/secrets/boss-managed-cache-server-tls"
                );
                assert_eq!(
                    request.headers()["authorization"],
                    "Bearer synthetic-observer"
                );
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [("location", "/must-not-follow"), ("x-original", "whole")],
                    response,
                )
                    .into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
        let reader = installation::HttpPodReader::with_timeout(
            reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
            "synthetic-observer".into(),
            TEST_WAIT,
        )
        .unwrap();
        let original = reader.read_at(Target::Secret, &base).await.unwrap();
        assert_eq!(original.status, Some(status), "{:?}", original.error);
        assert_eq!(original.body, raw);
        assert!(original.error.is_none());
        assert!(
            original
                .headers
                .iter()
                .any(|(name, value)| name == "x-original" && value == b"whole")
        );
        server.abort();
    }
}

// 68e53553, the native mutation journal's first piece, ported from the saved
// ref feat/verify-managed-issuer-publication at 4409719770. The journal sends
// the TLS Secret's compare-and-swap and must keep what the cluster answered,
// whatever it answered: a 409 is the swap losing, anything else is judged
// later from these bytes. So the adapter hands back the whole reply, never a
// verdict, and the precondition it sends is exactly the observed uid and
// resourceVersion.
#[tokio::test]
async fn fixed_tls_cas_preserves_the_complete_native_reply_and_exact_precondition() {
    use axum::{Router, response::IntoResponse};
    use base64::Engine;
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: Default::default(),
    };
    let calls = Arc::new(AtomicUsize::new(0));
    for status in [200_u16, 302, 403, 409] {
        let counted = calls.clone();
        let expected_uid = observed.uid.clone();
        let app = Router::new().fallback(move |request: axum::extract::Request| {
            let expected_uid = expected_uid.clone();
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                assert_eq!(request.method(), axum::http::Method::PATCH);
                assert_eq!(
                    request.uri().path(),
                    "/api/v1/namespaces/boss/secrets/boss-managed-cache-server-tls"
                );
                assert_eq!(
                    request.headers()["authorization"],
                    "Bearer synthetic-tls-writer"
                );
                assert_eq!(
                    request.headers()["content-type"],
                    "application/merge-patch+json"
                );
                let bytes = axum::body::to_bytes(request.into_body(), 4096)
                    .await
                    .unwrap();
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(value["metadata"]["uid"], expected_uid);
                assert_eq!(value["metadata"]["resourceVersion"], "opaque:original-rv");
                assert_eq!(value["metadata"].as_object().unwrap().len(), 2);
                assert_eq!(
                    value["data"]["tls.next"],
                    base64::engine::general_purpose::STANDARD.encode("synthetic-private-slot")
                );
                (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [("location", "/must-not-follow"), ("x-original", "whole")],
                    vec![0, 255, 1, 2, 10],
                )
                    .into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
        let reader = installation::HttpPodReader::with_timeout(
            reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
            "synthetic-tls-writer".into(),
            TEST_WAIT,
        )
        .unwrap();
        let entries = [("tls.next".to_owned(), "synthetic-private-slot".to_owned())];
        let reply = reader.write_at(&observed, &entries, &base).await.unwrap();
        assert!(reply.target == Target::Secret);
        assert_eq!(reply.status, Some(status), "{:?}", reply.error);
        assert_eq!(reply.body, vec![0, 255, 1, 2, 10]);
        assert!(reply.error.is_none());
        assert!(
            reply
                .headers
                .iter()
                .any(|(name, value)| name == "x-original" && value == b"whole")
        );
        // Each precondition is refused on its own, before anything is sent:
        // a swap without the exact uid and version is no compare-and-swap.
        let with = |uid: &str, version: &str| SecretData {
            uid: uid.into(),
            version: version.into(),
            data: Default::default(),
        };
        // Review 0ca84c28 A5: the lifecycle's reader refuses the whole
        // Secret if it holds any key but its six, so a swap that wrote
        // another would stop the lifecycle. One key sent twice reached the
        // patch as whichever came last.
        let foreign = [("anything.else".to_owned(), "synthetic".to_owned())];
        let twice = [
            ("tls.next".to_owned(), "synthetic-first".to_owned()),
            ("tls.next".to_owned(), "synthetic-second".to_owned()),
        ];
        for (case, invalid, entries) in [
            ("empty uid", with("", &observed.version), &entries[..]),
            (
                "nil uid",
                with(&uuid::Uuid::nil().to_string(), &observed.version),
                &entries[..],
            ),
            (
                "unparsed uid",
                with("not-a-uid", &observed.version),
                &entries[..],
            ),
            ("empty version", with(&observed.uid, ""), &entries[..]),
            // Review 0ca84c28 A4: the API server reads resourceVersion "0"
            // as no precondition at all, so the version half of the swap
            // would be lost. A real GET never answers 0.
            ("version zero", with(&observed.uid, "0"), &entries[..]),
            // Review ce0c9155 B2: the server parses the version as a
            // number, so "00" and "000" are zero too.
            ("version 00", with(&observed.uid, "00"), &entries[..]),
            ("version 000", with(&observed.uid, "000"), &entries[..]),
            (
                "no entries",
                with(&observed.uid, &observed.version),
                &[][..],
            ),
            (
                "a key the lifecycle never reads",
                with(&observed.uid, &observed.version),
                &foreign[..],
            ),
            (
                "one key twice",
                with(&observed.uid, &observed.version),
                &twice[..],
            ),
        ] {
            assert!(
                reader.write_at(&invalid, entries, &base).await.is_err(),
                "{case} must refuse before any HTTP dispatch"
            );
        }
        server.abort();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

// A lost reply is an outcome the journal has to keep, not an error that
// erases it: the swap may have landed. The adapter answers Ok with no status
// and the transport's own error, causes included (backlog edca7e41).
#[tokio::test]
async fn a_lost_tls_cas_reply_is_kept_as_an_unknown_outcome_with_its_cause() {
    let (dark, error) = a_dead_address();
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-tls-writer".into(),
        TEST_WAIT,
    )
    .unwrap();
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: Default::default(),
    };
    let reply = reader
        .write_at(
            &observed,
            &[("tls.next".into(), "synthetic-private-slot".into())],
            &format!("http://{}", dark.addr),
        )
        .await
        .expect("a lost reply is an outcome, not a refusal");
    assert!(reply.target == Target::Secret);
    assert_eq!(reply.status, None);
    assert!(reply.body.is_empty());
    let carried = reply.error.expect("the transport error is kept");
    assert!(
        carried.contains(&error),
        "the kept error must name its cause {error:?}: {carried}"
    );
}

// The journal reads its retained replies back from disk, so a reply must
// read back byte for byte, and a retained file can never hand the reader a
// body larger than the one capture would have kept, nor a field the writer
// never wrote.
#[test]
fn a_retained_native_reply_reads_back_exactly_within_its_bound() {
    use base64::Engine;
    let reply = NativeReply {
        target: Target::BrokerPod("boss-managed-cache-0".into()),
        status: Some(409),
        headers: vec![("x-original".into(), vec![0, 255, 10])],
        body: vec![0, 255, 1, 2, 10],
        error: Some("synthetic transport cause".into()),
    };
    let bytes = serde_json::to_vec(&reply).unwrap();
    let read: NativeReply = serde_json::from_slice(&bytes).unwrap();
    assert!(read.target == reply.target);
    assert_eq!(read.status, reply.status);
    assert_eq!(read.headers, reply.headers);
    assert_eq!(read.body, reply.body);
    assert_eq!(read.error, reply.error);
    assert_eq!(serde_json::to_vec(&read).unwrap(), bytes);

    let with_body = |body: Value| {
        let mut value: Value = serde_json::from_slice(&bytes).unwrap();
        value["body"] = body;
        serde_json::from_value::<NativeReply>(value)
    };
    let encode = |len: usize| {
        Value::String(base64::engine::general_purpose::STANDARD.encode(vec![7_u8; len]))
    };
    assert_eq!(
        with_body(encode(NATIVE_BODY_LIMIT)).unwrap().body.len(),
        NATIVE_BODY_LIMIT
    );
    assert!(with_body(encode(NATIVE_BODY_LIMIT + 1)).is_err());
    assert!(with_body(Value::String("not base64!".into())).is_err());
    // Review 0ca84c28 A7: an encoded body past the bound refuses on its
    // length, before anything is decoded into memory. Only text that is
    // not base64 tells that refusal from the decoded-length one behind it.
    let oversize = "!".repeat(NATIVE_BODY_LIMIT.div_ceil(3) * 4 + 4);
    let refused = with_body(Value::String(oversize))
        .err()
        .expect("an oversize encoded body refuses")
        .to_string();
    assert!(
        refused.contains("exceeds its bound"),
        "an oversize body must refuse on its encoded length, not after decoding: {refused}"
    );
    let mut unknown: Value = serde_json::from_slice(&bytes).unwrap();
    unknown["verdict"] = json!("written");
    assert!(serde_json::from_value::<NativeReply>(unknown).is_err());
}

// Review 0ca84c28 A1: a reply that overflowed its bound was kept at one
// byte past the bound, and the reader refuses anything past it, so the
// journal would hold a 200 for a swap that may have landed and could never
// read it again after a restart. The capture keeps exactly the bound and
// its error says the rest is missing; the kept reply reads back with it.
#[tokio::test]
async fn an_overflowed_tls_swap_reply_reads_back_and_still_says_it_is_incomplete() {
    use axum::{Router, response::IntoResponse};
    let app = Router::new().fallback(|| async {
        (
            axum::http::StatusCode::OK,
            vec![b'7'; NATIVE_BODY_LIMIT + 5000],
        )
            .into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-tls-writer".into(),
        TEST_WAIT,
    )
    .unwrap();
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: Default::default(),
    };
    let reply = reader
        .write_at(
            &observed,
            &[("tls.next".into(), "synthetic-private-slot".into())],
            &base,
        )
        .await
        .unwrap();
    server.abort();
    assert_eq!(reply.status, Some(200), "{:?}", reply.error);
    assert_eq!(reply.body.len(), NATIVE_BODY_LIMIT);
    let error = reply
        .error
        .clone()
        .expect("an overflowed body says it is incomplete");
    assert!(error.contains("incomplete"), "{error}");
    let read: NativeReply = serde_json::from_slice(&serde_json::to_vec(&reply).unwrap())
        .expect("the reply the capture kept reads back");
    assert_eq!(read.status, Some(200));
    assert_eq!(read.body, reply.body);
    assert_eq!(read.error, Some(error));
}

// Review ce0c9155 B1: the body was bounded and the headers were not. A
// header byte is kept as a decimal number, so a full body plus about 21 KB
// of header values made a record over the bound the protected store reads
// back at: the reply to a swap that may have landed was kept in a form its
// own reader refused. The capture keeps whole headers up to their bound,
// says the reply is incomplete, and the record reads back.
#[tokio::test]
async fn a_tls_swap_reply_with_oversize_headers_is_kept_within_its_store_bound() {
    use axum::{Router, response::IntoResponse};
    let app = Router::new().fallback(|| async {
        let large = axum::http::HeaderValue::from_str(&"a".repeat(20_000)).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        for name in ["x-one", "x-two", "x-three", "x-four"] {
            headers.insert(name, large.clone());
        }
        (
            axum::http::StatusCode::OK,
            headers,
            vec![b'7'; NATIVE_BODY_LIMIT],
        )
            .into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-tls-writer".into(),
        TEST_WAIT,
    )
    .unwrap();
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: Default::default(),
    };
    let reply = reader
        .write_at(
            &observed,
            &[("tls.next".into(), "synthetic-private-slot".into())],
            &base,
        )
        .await
        .unwrap();
    server.abort();
    assert_eq!(reply.status, Some(200), "{:?}", reply.error);
    let error = reply
        .error
        .clone()
        .expect("headers cut at their bound say the reply is incomplete");
    assert!(error.contains("incomplete"), "{error}");
    let large = reply
        .headers
        .iter()
        .filter(|(_, value)| value.len() == 20_000)
        .count();
    assert!(
        (1..4).contains(&large),
        "whole headers are kept up to the bound, and no further: {large}"
    );
    assert!(serde_json::to_vec(&reply.headers).unwrap().len() <= NATIVE_HEADERS_LIMIT);
    let bytes = serde_json::to_vec(&reply).unwrap();
    assert!(
        bytes.len() <= RETAINED_RECORD_LIMIT,
        "the kept reply must fit the store's read bound: {} > {RETAINED_RECORD_LIMIT}",
        bytes.len()
    );
    let read: NativeReply = serde_json::from_slice(&bytes).expect("the kept reply reads back");
    assert_eq!(read.headers, reply.headers);
    assert_eq!(read.error, Some(error));
}

// The two capture bounds and the store's read bound are three numbers, and
// the reply a capture can keep is only readable while the first two fit the
// third. This pins the sum with the largest reply a capture can keep: a
// full body, headers at their bound, the longest name a pod can have and an
// error. A retained file can never hand a reader more headers than the
// capture could have kept, as with the body.
#[test]
fn the_largest_kept_reply_fits_the_bound_the_store_reads_it_back_at() {
    let one = serde_json::to_vec(&vec![("x-largest".to_owned(), vec![255_u8])])
        .unwrap()
        .len();
    // Each further byte of 255 costs four characters, "255,".
    let headers = vec![(
        "x-largest".to_owned(),
        vec![255_u8; 1 + (NATIVE_HEADERS_LIMIT - one) / 4],
    )];
    let kept = serde_json::to_vec(&headers).unwrap().len();
    assert!(kept <= NATIVE_HEADERS_LIMIT && kept + 4 > NATIVE_HEADERS_LIMIT);
    let largest = NativeReply {
        target: Target::BrokerPod("p".repeat(253)),
        status: Some(200),
        headers,
        body: vec![255; NATIVE_BODY_LIMIT],
        error: Some("native headers exceeded their bound; original is incomplete".into()),
    };
    let bytes = serde_json::to_vec(&largest).unwrap();
    assert!(
        bytes.len() <= RETAINED_RECORD_LIMIT,
        "{} > {RETAINED_RECORD_LIMIT}",
        bytes.len()
    );
    let read: NativeReply =
        serde_json::from_slice(&bytes).expect("the largest kept reply reads back");
    assert_eq!(read.headers, largest.headers);

    let mut over: Value = serde_json::from_slice(&bytes).unwrap();
    over["headers"][0][1]
        .as_array_mut()
        .unwrap()
        .push(json!(255));
    assert!(
        serde_json::from_value::<NativeReply>(over).is_err(),
        "headers past their bound must refuse on read"
    );
}

// Review 0ca84c28 A2: serde reads an absent Option key as None, so a kept
// reply whose `error` key was lost read back as a clean 200 although its
// body may have been cut short. The writer always writes every key, null
// included, so a reply missing one is damaged and refuses; it never reads
// as a cleaner answer than the one that was kept.
#[test]
fn a_retained_reply_missing_any_key_refuses_rather_than_reading_cleaner() {
    let reply = NativeReply {
        target: Target::Secret,
        status: Some(200),
        headers: Vec::new(),
        body: vec![1, 2, 3],
        error: Some("native body exceeded its bound; original is incomplete".into()),
    };
    let whole = serde_json::to_value(&reply).unwrap();
    assert!(serde_json::from_value::<NativeReply>(whole.clone()).is_ok());
    for key in ["error", "status", "target", "headers", "body"] {
        let mut damaged = whole.clone();
        damaged.as_object_mut().unwrap().remove(key);
        assert!(
            serde_json::from_value::<NativeReply>(damaged).is_err(),
            "a kept reply missing `{key}` must refuse"
        );
    }
    // Null is the writer's own spelling of no status and no error, and
    // still reads: a lost reply is an outcome the journal keeps.
    let lost = NativeReply {
        target: Target::Secret,
        status: None,
        headers: Vec::new(),
        body: Vec::new(),
        error: None,
    };
    let read: NativeReply = serde_json::from_slice(&serde_json::to_vec(&lost).unwrap()).unwrap();
    assert_eq!((read.status, read.error), (None, None));
}

// Review 0ca84c28 A3: the production swap carries private slot values and
// the bearer token, and nothing pinned its log silencer: removing the
// NoSubscriber wrapper left every test green. Its fixed https origin was
// unpinned too. This drives compare_exchange itself, with only the
// client's name resolution pointed at a loopback port nothing listens on,
// under the shared TRACE capture (boss_testing::log_capture, the one
// thread-scoped install the tree allows). The control is write_at to the
// same port under the same capture, which the HTTP stack does log to.
#[test]
fn the_production_swap_logs_nothing_and_goes_only_to_the_fixed_cluster_origin() {
    let (dark, _) = a_dead_address();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .tls_built_in_root_certs(false)
        .resolve("kubernetes.default.svc", dark.addr)
        .timeout(TEST_WAIT)
        .build()
        .unwrap();
    let reader = installation::HttpPodReader {
        client,
        token: "synthetic-tls-writer".into(),
    };
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: Default::default(),
    };
    let entries = [("tls.next".to_owned(), "synthetic-private-slot".to_owned())];
    let (reply, silenced) = boss_testing::log_capture::capture(tracing::Level::TRACE, || {
        runtime.block_on(reader.compare_exchange(&observed, &entries))
    });
    let reply = reply.expect("a lost reply is an outcome, not a refusal");
    assert!(silenced.is_empty(), "the swap logged:\n{silenced}");
    assert_eq!(reply.status, None);
    let error = reply.error.unwrap_or_default();
    assert!(
        error.contains(
            "https://kubernetes.default.svc/api/v1/namespaces/boss/secrets/boss-managed-cache-server-tls"
        ),
        "the swap goes only to the fixed cluster origin: {error}"
    );
    let (_, control) = boss_testing::log_capture::capture(tracing::Level::TRACE, || {
        runtime.block_on(reader.write_at(&observed, &entries, &format!("http://{}", dark.addr)))
    });
    assert!(
        !control.is_empty(),
        "control: the capture saw nothing of an unsilenced request"
    );
}

struct CorruptNative {
    inner: Arc<dyn NativeReads>,
    fault: usize,
    calls: AtomicUsize,
}
#[async_trait]
impl NativeReads for CorruptNative {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut reply = self.inner.read(target.clone()).await?;
        let mut body: Value = serde_json::from_slice(&reply.body).unwrap();
        match self.fault {
            0 if matches!(target, Target::Secret) => {
                body["metadata"]["uid"] = json!(uuid::Uuid::new_v4())
            }
            1 if matches!(target, Target::Secret) => {
                body["metadata"]["resourceVersion"] = json!("changed")
            }
            2 if matches!(target, Target::Secret) => body["kind"] = json!("Status"),
            3 if matches!(target, Target::Secret) => {
                reply.body.clear();
                return Ok(reply);
            }
            4 => reply.status = Some(403),
            5 => reply.status = Some(302),
            6 if matches!(target, Target::Secret) => body["data"] = json!({"tls.next":"foreign"}),
            7 if matches!(target, Target::BrokerPod(_)) => {
                body["metadata"]["uid"] = json!(uuid::Uuid::new_v4())
            }
            8 if matches!(target, Target::BrokerPod(_)) => {
                body["status"]["containerStatuses"][0]["restartCount"] = json!(1)
            }
            9 if matches!(target, Target::BrokerPod(_)) => {
                body["spec"]["containers"][0]["volumeMounts"][0]["readOnly"] = json!(false)
            }
            10 if matches!(target, Target::BrokerPod(_)) => {
                body["spec"]["containers"][0]["volumeMounts"][0]["subPath"] = json!("part")
            }
            11 if matches!(target, Target::BrokerPod(_)) => reply.target = Target::Secret,
            12 if call >= 3 && matches!(target, Target::Secret) => {
                body["metadata"]["resourceVersion"] = json!("changed-after-tls")
            }
            13 if call >= 2 && matches!(target, Target::BrokerPod(_)) => {
                body["status"]["containerStatuses"][0]["containerID"] =
                    json!("replacement-after-tls")
            }
            _ => {}
        }
        reply.body = serde_json::to_vec(&body).unwrap();
        Ok(reply)
    }
}

#[tokio::test]
async fn every_native_identity_target_permission_and_recheck_control_refuses() {
    for fault in 0..14 {
        let (mut observer, observed, generation, root) = observed_fixture().await;
        observer.native = Arc::new(CorruptNative {
            inner: observer.native.clone(),
            fault,
            calls: AtomicUsize::new(0),
        });
        let selected = slot(&observed, "next").unwrap().unwrap();
        assert!(
            observer
                .observe(&observed, generation, &selected.pem)
                .await
                .is_err(),
            "fault {fault}"
        );
        let manifests = std::fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok()
            })
            .filter(|value| value.get("qualified").is_some())
            .collect::<Vec<_>>();
        assert_eq!(manifests.len(), 1);
        assert_eq!(manifests[0]["qualified"], false);
    }
}

struct CorruptTrust {
    inner: Arc<dyn CurrentTrustReader>,
    fault: usize,
}
#[async_trait]
impl CurrentTrustReader for CorruptTrust {
    async fn observe(&self, invocation: uuid::Uuid) -> Result<CurrentTrustObservation, Refused> {
        let mut current = self.inner.observe(invocation).await?;
        match self.fault {
            0 => current.invocation = uuid::Uuid::new_v4(),
            1 => current.observed_at -= chrono::Duration::seconds(61),
            2 => current.observed_at += chrono::Duration::seconds(61),
            3 => current.observation = uuid::Uuid::nil(),
            4 => current.observation = uuid::Uuid::from_u128(33),
            5 => current.native.status = Some(403),
            6 => current.native.body.clear(),
            7 => current.native.target = Target::Secret,
            8 | 9 => {
                let mut value: Value = serde_json::from_slice(&current.native.body).unwrap();
                if self.fault == 8 {
                    value["metadata"]["uid"] = json!(uuid::Uuid::new_v4());
                } else {
                    value["data"]["ca.crt"] = json!("replaced trust");
                }
                current.native.body = serde_json::to_vec(&value).unwrap();
            }
            _ => return Err(Refused),
        }
        Ok(current)
    }
}

#[tokio::test]
async fn desired_trust_originals_missing_authority_and_replayed_current_observations_are_not_proof()
{
    for fault in 0..11 {
        let (mut observer, observed, generation, _) = observed_fixture().await;
        observer.trust = if fault == 10 {
            None
        } else {
            Some(Arc::new(CorruptTrust {
                inner: observer.trust.clone().unwrap(),
                fault,
            }))
        };
        let selected = slot(&observed, "next").unwrap().unwrap();
        assert!(
            observer
                .observe(&observed, generation, &selected.pem)
                .await
                .is_err(),
            "trust fault {fault}"
        );
    }
}

#[tokio::test]
async fn matching_reobservations_retain_new_originals_without_mutating_lifecycle_state() {
    let (observer, observed, generation, root) = observed_fixture().await;
    let installation = std::fs::read(root.join("tls-installation.json")).unwrap();
    let selected = slot(&observed, "next").unwrap().unwrap();
    for _ in 0..2 {
        assert!(
            observer
                .observe(&observed, generation, &selected.pem)
                .await
                .is_ok()
        );
    }
    assert_eq!(
        std::fs::read(root.join("tls-installation.json")).unwrap(),
        installation
    );
    assert_eq!(
        observer.store.read_secret(NAMESPACE, SECRET).await.unwrap(),
        Some(observed)
    );
    let manifests = std::fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok()
        })
        .filter(|value| value.get("qualified").is_some())
        .collect::<Vec<_>>();
    assert_eq!(manifests.len(), 2);
    assert_ne!(manifests[0]["invocation"], manifests[1]["invocation"]);
}

struct Census {
    original: Value,
}
#[async_trait]
impl RegisteredCensus for Census {
    async fn observe(
        &self,
        invocation: uuid::Uuid,
        _: uuid::Uuid,
    ) -> Result<CensusObservation, Refused> {
        Ok(CensusObservation {
            invocation,
            observed_at: Utc::now(),
            original: self.original.clone(),
        })
    }
}
struct AbsentCollectors {
    inner: Arc<dyn NativeReads>,
}
#[async_trait]
impl NativeReads for AbsentCollectors {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let (name, resource, group) = match &target {
            Target::CollectorJob(name) => (name, "jobs", "batch"),
            Target::CollectorPod(name) => (name, "pods", ""),
            _ => return self.inner.read(target).await,
        };
        let mut original = json!({"kind":"Status","apiVersion":"v1","status":"Failure","reason":"NotFound","code":404,"details":{"name":name,"kind":resource,"group":group}});
        // Kubernetes omits an empty core API group in StatusDetails.
        if group.is_empty() {
            original["details"].as_object_mut().unwrap().remove("group");
        }
        let body = serde_json::to_vec(&original).unwrap();
        Ok(NativeReply {
            target,
            status: Some(404),
            headers: vec![],
            body,
            error: None,
        })
    }
}
async fn retirement_fixture() -> (
    ProtectedObserver,
    SecretData,
    uuid::Uuid,
    std::path::PathBuf,
    Value,
) {
    let (mut observer, observed, generation, root) = observed_rotation_fixture(true).await;
    let original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    let previous = slot(&observed, "previous").unwrap().unwrap();
    let closed = Utc::now() - chrono::Duration::seconds(650);
    let job_uid = uuid::Uuid::new_v4();
    let pod_uid = uuid::Uuid::new_v4();
    let spec = json!({"audiences":["boss-managed-cache-collection"],"expirationSeconds":600,"boundObjectRef":{"apiVersion":"v1","kind":"Pod","name":"collector-original-pod","uid":pod_uid}});
    let request = json!({"apiVersion":"authentication.k8s.io/v1","kind":"TokenRequest","metadata":{"namespace":"boss-dev","name":"boss-managed-cache-collector"},"spec":spec});
    let mut response = request.clone();
    response["status"] = json!({"token":"synthetic-retained-token","expirationTimestamp":(closed+chrono::Duration::seconds(590)).to_rfc3339()});
    let census = json!({"schema":1,"installation":original.installation,"generation":previous.generation,"producer_pod_uid":original.pod["metadata"]["uid"],"revision":uuid::Uuid::new_v4(),"closed_at":closed,"unresolved_operations":[],"collectors":[{
        "job":{"apiVersion":"batch/v1","kind":"Job","metadata":{"namespace":"boss-dev","name":"collector-original-job","uid":job_uid}},
        "pod":{"apiVersion":"v1","kind":"Pod","metadata":{"namespace":"boss-dev","name":"collector-original-pod","uid":pod_uid,"ownerReferences":[{"apiVersion":"batch/v1","kind":"Job","name":"collector-original-job","uid":job_uid,"controller":true}]},"spec":{"serviceAccountName":"boss-managed-cache-collector"}},
        "tokens":[{"issued_at":closed,"request":request,"response":response}]
    }]});
    observer.native = Arc::new(AbsentCollectors {
        inner: observer.native.clone(),
    });
    observer.census = Some(Arc::new(Census {
        original: census.clone(),
    }));
    (observer, observed, generation, root, census)
}

#[tokio::test]
async fn a_sealed_protected_generation_census_and_exact_original_absences_can_qualify_retirement() {
    let (observer, observed, generation, _, census) = retirement_fixture().await;
    let current = slot(&observed, "current").unwrap().unwrap();
    let previous = slot(&observed, "previous").unwrap().unwrap();
    let effect = observer
        .observe(&observed, generation, &current.pem)
        .await
        .unwrap();
    assert_eq!(effect.retired_generation, Some(previous.generation));
    assert!(effect.old_collectors_absent);
    let closed = DateTime::parse_from_rfc3339(census["closed_at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(
        effect.last_old_token_expiry,
        Some(closed + chrono::Duration::seconds(600))
    );
    assert!(effect.last_old_token_expiry.unwrap() < Utc::now());
}

struct FaultyCensus {
    original: Value,
    fault: usize,
    calls: AtomicUsize,
}
#[async_trait]
impl RegisteredCensus for FaultyCensus {
    async fn observe(
        &self,
        invocation: uuid::Uuid,
        generation: uuid::Uuid,
    ) -> Result<CensusObservation, Refused> {
        let mut observation = Census {
            original: self.original.clone(),
        }
        .observe(invocation, generation)
        .await?;
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let value = &mut observation.original;
        match self.fault {
            0 => value["installation"] = json!(uuid::Uuid::new_v4()),
            1 => value["generation"] = json!(uuid::Uuid::new_v4()),
            2 => value["producer_pod_uid"] = json!(uuid::Uuid::new_v4()),
            3 => value["revision"] = json!(uuid::Uuid::nil()),
            4 => value["closed_at"] = json!(Utc::now() + chrono::Duration::seconds(1)),
            5 => value["unresolved_operations"] = json!([{"create":"unacknowledged"}]),
            6 => value["caller_complete"] = json!(true),
            7 => {
                value["collectors"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("pod");
            }
            8 => value["collectors"][0]["pod"]["metadata"]["uid"] = json!(uuid::Uuid::new_v4()),
            9 => {
                value["collectors"][0]["pod"]["metadata"]["ownerReferences"][0]["uid"] =
                    json!(uuid::Uuid::new_v4())
            }
            10 => value["collectors"][0]["pod"]["spec"]["serviceAccountName"] = json!("unrelated"),
            11 => {
                value["collectors"][0]["tokens"][0]["response"]["status"]
                    .as_object_mut()
                    .unwrap()
                    .remove("expirationTimestamp");
            }
            12 => {
                value["collectors"][0]["tokens"][0]["response"]["status"]["expirationTimestamp"] =
                    json!(Utc::now() + chrono::Duration::seconds(900))
            }
            13 => value["collectors"][0]["tokens"][0]["issued_at"] = json!(Utc::now()),
            14 => {
                value["collectors"][0]["tokens"][0]["request"]["spec"]["audiences"] =
                    json!(["foreign"])
            }
            15 => {
                value["collectors"][0]["tokens"][0]["request"]["spec"]["boundObjectRef"]["kind"] =
                    json!("Job")
            }
            16 => {
                value["collectors"][0]["tokens"][0]["response"]["spec"]["expirationSeconds"] =
                    json!(3600)
            }
            17 => value["collectors"][0]["tokens"] = json!([]),
            18 => {
                let duplicate = value["collectors"][0].clone();
                value["collectors"].as_array_mut().unwrap().push(duplicate);
            }
            19 if call > 0 => value["revision"] = json!(uuid::Uuid::new_v4()),
            20 => observation.invocation = uuid::Uuid::new_v4(),
            21 => observation.observed_at -= chrono::Duration::seconds(61),
            22 => observation.observed_at += chrono::Duration::seconds(61),
            23 => return Err(Refused),
            24 => value["schema"] = json!(0),
            25 => value["collectors"][0]["job"]["metadata"]["name"] = json!("../outside"),
            26 => value["collectors"][0]["tokens"][0]["response"]["status"]["token"] = json!(""),
            27 => {
                value["collectors"][0]["tokens"][0]["response"]["status"]["expirationTimestamp"] =
                    json!(Utc::now() - chrono::Duration::seconds(900))
            }
            28 => value["closed_at"] = json!(Utc::now() - chrono::Duration::seconds(1)),
            _ => {}
        }
        Ok(observation)
    }
}

#[tokio::test]
async fn generation_closure_identity_completeness_replay_and_every_token_binding_are_required() {
    for fault in 0..30 {
        let (mut observer, observed, generation, _, original) = retirement_fixture().await;
        observer.census = if fault == 29 {
            None
        } else {
            Some(Arc::new(FaultyCensus {
                original,
                fault,
                calls: AtomicUsize::new(0),
            }))
        };
        let current = slot(&observed, "current").unwrap().unwrap();
        assert!(
            observer
                .observe(&observed, generation, &current.pem)
                .await
                .is_err(),
            "census fault {fault}"
        );
    }
}

struct FaultyAbsence {
    inner: Arc<dyn NativeReads>,
    fault: usize,
    calls: AtomicUsize,
}
#[async_trait]
impl NativeReads for FaultyAbsence {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let mut reply = self.inner.read(target.clone()).await?;
        if !matches!(target, Target::CollectorJob(_) | Target::CollectorPod(_)) {
            return Ok(reply);
        }
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let mut value: Value = serde_json::from_slice(&reply.body).unwrap();
        match self.fault {
            0 => reply.status = Some(403),
            1 => reply.status = Some(200),
            2 => value["reason"] = json!("Forbidden"),
            3 => value["details"]["name"] = json!("wrong-original"),
            4 => value["details"]["kind"] = json!("namespaces"),
            5 => value["details"]["group"] = json!("foreign"),
            6 => value["code"] = json!(403),
            7 => {
                reply.body.clear();
                return Ok(reply);
            }
            8 => reply.error = Some("whole transport failure after partial input".into()),
            9 => reply.target = Target::Secret,
            10 if call >= 2 => reply.status = Some(200),
            11 => value["kind"] = json!("Pod"),
            _ => {}
        }
        reply.body = serde_json::to_vec(&value).unwrap();
        Ok(reply)
    }
}
#[tokio::test]
async fn only_two_exact_original_not_found_reads_are_absence_never_forbidden_empty_or_replacement()
{
    for fault in 0..12 {
        let (mut observer, observed, generation, _, _) = retirement_fixture().await;
        observer.native = Arc::new(FaultyAbsence {
            inner: observer.native.clone(),
            fault,
            calls: AtomicUsize::new(0),
        });
        let current = slot(&observed, "current").unwrap().unwrap();
        assert!(
            observer
                .observe(&observed, generation, &current.pem)
                .await
                .is_err(),
            "absence fault {fault}"
        );
    }
}

struct ChangesDuringCensus {
    inner: Arc<dyn NativeReads>,
    collector_reads: AtomicUsize,
}
#[async_trait]
impl NativeReads for ChangesDuringCensus {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused> {
        let mut reply = self.inner.read(target.clone()).await?;
        if matches!(target, Target::CollectorJob(_) | Target::CollectorPod(_)) {
            self.collector_reads.fetch_add(1, Ordering::SeqCst);
        }
        if matches!(target, Target::Secret) && self.collector_reads.load(Ordering::SeqCst) > 0 {
            let mut value: Value = serde_json::from_slice(&reply.body).unwrap();
            value["metadata"]["resourceVersion"] = json!("changed-during-census");
            reply.body = serde_json::to_vec(&value).unwrap();
        }
        Ok(reply)
    }
}
#[tokio::test]
async fn lifecycle_state_is_rechecked_after_the_retirement_census() {
    let (mut observer, observed, generation, _, _) = retirement_fixture().await;
    observer.native = Arc::new(ChangesDuringCensus {
        inner: observer.native.clone(),
        collector_reads: AtomicUsize::new(0),
    });
    let current = slot(&observed, "current").unwrap().unwrap();
    assert!(
        observer
            .observe(&observed, generation, &current.pem)
            .await
            .is_err(),
        "a census cannot extend an earlier Secret read indefinitely"
    );
}

#[tokio::test]
async fn a_protected_sealed_empty_generation_has_a_conservative_expiry_bound() {
    let (mut observer, observed, generation, _, mut original) = retirement_fixture().await;
    original["collectors"] = json!([]);
    observer.census = Some(Arc::new(Census { original }));
    let current = slot(&observed, "current").unwrap().unwrap();
    assert!(
        observer
            .observe(&observed, generation, &current.pem)
            .await
            .unwrap()
            .old_collectors_absent
    );
}

#[tokio::test]
async fn a_refusal_manifest_names_the_measured_stage_and_original_installation() {
    let (mut observer, observed, generation, root) = observed_fixture().await;
    observer.trust = None;
    let selected = slot(&observed, "next").unwrap().unwrap();
    assert!(
        observer
            .observe(&observed, generation, &selected.pem)
            .await
            .is_err()
    );
    let manifest = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok()
        })
        .find(|value| value.get("qualified").is_some())
        .unwrap();
    let original: Value =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["installation"], original["installation"]);
    assert_eq!(manifest["failure_stage"], "current-trust-before");
    assert_eq!(manifest["qualified"], false);
}

struct FaultyLeaf {
    pem: Vec<u8>,
    fault: usize,
}
#[async_trait]
impl LeafReader for FaultyLeaf {
    async fn observe(&self, trust: &str) -> TlsObservation {
        let mut leaf = Leaf(self.pem.clone()).observe(trust).await;
        match self.fault {
            0 => leaf.error = Some("whole synthetic TLS refusal".into()),
            1 => leaf.peer_pem = b"foreign served leaf".to_vec(),
            2 => leaf.peer_der = vec![1, 2, 3],
            3 => leaf.started_at -= chrono::Duration::seconds(61),
            4 => leaf.completed_at += chrono::Duration::seconds(61),
            5 => leaf.completed_at = leaf.started_at - chrono::Duration::seconds(1),
            _ => {}
        }
        leaf
    }
}
#[tokio::test]
async fn actual_leaf_bytes_der_errors_and_own_time_window_are_all_required() {
    for fault in 0..6 {
        let (mut observer, observed, generation, _) = observed_fixture().await;
        let selected = slot(&observed, "next").unwrap().unwrap();
        observer.leaf = Arc::new(FaultyLeaf {
            pem: selected.pem.as_bytes().to_vec(),
            fault,
        });
        assert!(
            observer
                .observe(&observed, generation, &selected.pem)
                .await
                .is_err(),
            "leaf fault {fault}"
        );
    }
}

struct JumpingClock {
    delta: i64,
    calls: AtomicUsize,
}
impl evidence::Clock for JumpingClock {
    fn now(&self) -> DateTime<Utc> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        Utc::now() + chrono::Duration::seconds(if call == 0 { 0 } else { self.delta })
    }
}
#[tokio::test]
async fn the_observers_own_clock_refuses_backwards_or_overlong_windows() {
    for delta in [-61, 61] {
        let (mut observer, observed, generation, root) = observed_fixture().await;
        observer.clock = Arc::new(JumpingClock {
            delta,
            calls: AtomicUsize::new(0),
        });
        let selected = slot(&observed, "next").unwrap().unwrap();
        assert!(
            observer
                .observe(&observed, generation, &selected.pem)
                .await
                .is_err()
        );
        let manifest = std::fs::read_dir(root)
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| {
                serde_json::from_slice::<Value>(&std::fs::read(entry.path()).ok()?).ok()
            })
            .find(|value| value.get("qualified").is_some())
            .unwrap();
        assert_eq!(manifest["failure_stage"], "observation-clock-window");
    }
}

#[tokio::test]
async fn fixed_native_paths_refuse_traversal_and_conserve_bounded_incomplete_originals() {
    use axum::{Router, response::IntoResponse};
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        counted.fetch_add(1, Ordering::SeqCst);
        async move {
            let path = request.uri().path();
            assert!(matches!(
                path,
                "/api/v1/namespaces/boss/pods/original-broker"
                    | "/api/v1/namespaces/boss-dev/configmaps/boss-managed-cache-public-trust"
                    | "/apis/batch/v1/namespaces/boss-dev/jobs/original-job"
                    | "/api/v1/namespaces/boss-dev/pods/original-pod"
            ));
            (axum::http::StatusCode::OK, vec![b'x'; 128 * 1024 + 10]).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-observer".into(),
        TEST_WAIT,
    )
    .unwrap();
    for target in [
        Target::BrokerPod("original-broker".into()),
        Target::PublicTrust,
        Target::CollectorJob("original-job".into()),
        Target::CollectorPod("original-pod".into()),
    ] {
        let original = reader.read_at(target, &base).await.unwrap();
        assert_eq!(original.status, Some(200), "{:?}", original.error);
        // Kept to the bound itself, so the reply reads back (review
        // 0ca84c28 A1); the error is what says it is incomplete.
        assert_eq!(original.body.len(), NATIVE_BODY_LIMIT);
        assert!(original.error.as_ref().unwrap().contains("incomplete"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    for target in [
        Target::BrokerPod("../outside".into()),
        Target::CollectorJob("a?b".into()),
        Target::CollectorPod("a/b".into()),
    ] {
        assert!(reader.read_at(target, &base).await.is_err());
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "invalid names must refuse before any HTTP request"
    );
    server.abort();
}

/// A native read that outlives its client's wait records no status, and
/// the error it records must say it timed out. Red train 1b2ef0e0 failed
/// `left: None` on a loopback stub read under the production 15 s wait,
/// and nothing in the record said why (backlog edca7e41).
#[tokio::test]
async fn a_native_read_that_outlives_its_wait_records_that_it_timed_out() {
    use axum::{Router, response::IntoResponse};
    let app = Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        (axum::http::StatusCode::OK, "late").into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-observer".into(),
        std::time::Duration::from_millis(50),
    )
    .unwrap();
    let original = reader.read_at(Target::PublicTrust, &base).await.unwrap();
    assert_eq!(original.status, None, "{:?}", original.error);
    let error = original.error.unwrap_or_default();
    assert!(error.contains("timed out"), "{error}");
    server.abort();
}

/// The Pods of a Job, as this cluster lists them (68e53553 S4): asked for by
/// the Job's uid and no name, and each item untyped, because a list names its
/// items' type once.
#[tokio::test]
async fn a_jobs_pods_are_listed_by_its_own_uid_and_typed_from_their_list() {
    use axum::{Router, response::IntoResponse};
    let job = uuid::Uuid::from_u128(41).to_string();
    let listed = json!({"apiVersion":"v1","kind":"PodList",
        "metadata":{"resourceVersion":"7"},
        "items":[{"metadata":{"name":"agent-pod"}},
            {"kind":"Other","metadata":{"name":"typed-itself"}}]});
    let raw = serde_json::to_vec(&listed).unwrap();
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (seen, body) = (asked.clone(), raw.clone());
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let line = format!("{} {}", request.method(), request.uri());
        seen.lock().unwrap().push(line);
        let body = body.clone();
        async move { (axum::http::StatusCode::OK, body).into_response() }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-observer".into(),
        TEST_WAIT,
    )
    .unwrap();

    // Only a Job's own uid, spelled as the cluster spells it, is asked for.
    for refused in [
        String::new(),
        uuid::Uuid::nil().to_string(),
        "agent-job".into(),
        format!("{job}&limit=500"),
        format!("{{{job}}}"),
        uuid::Uuid::from_u128(0xabc).to_string().to_uppercase(),
    ] {
        let target = Target::ComputePods(refused.clone());
        assert!(reader.read_at(target, &base).await.is_err(), "{refused}");
    }
    assert!(asked.lock().unwrap().is_empty(), "nothing was sent");

    let target = Target::ComputePods(job.clone());
    let Ok(reply) = reader.read_at(target.clone(), &base).await else {
        panic!("a Job's uid is asked for");
    };
    server.abort();
    assert_eq!(
        *asked.lock().unwrap(),
        [format!(
            "GET /api/v1/namespaces/boss-dev/pods\
             ?labelSelector=batch.kubernetes.io%2Fcontroller-uid%3D{job}&limit=2"
        )]
    );
    assert_eq!(reply.body, raw, "the reply is kept as it was sent");
    // A list is no creation: the CREATE journal has nowhere to send it.
    assert!(target.create_path().is_err());

    // A kept reply reads back and answers the same.
    let kept = serde_json::to_vec(&reply).unwrap();
    let reply: NativeReply = serde_json::from_slice(&kept).unwrap();
    let mut typed = listed.clone();
    typed["items"][0]["apiVersion"] = json!("v1");
    typed["items"][0]["kind"] = json!("Pod");
    // An item that names any type keeps it, for its reader to refuse.
    assert_eq!(reply.pods_of(&job).ok(), Some(typed));

    let another = uuid::Uuid::from_u128(42).to_string();
    assert!(reply.pods_of(&another).is_err(), "another Job's Pods");
    let refuses = |change: &dyn Fn(&mut NativeReply)| {
        let mut changed = reply.clone();
        change(&mut changed);
        changed.pods_of(&job).is_err()
    };
    let says = |pointer: &str, value: serde_json::Value| {
        let mut changed = listed.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        serde_json::to_vec(&changed).unwrap()
    };
    assert!(refuses(&|r| r.status = Some(403)), "a refused read");
    assert!(refuses(&|r| r.error = Some("cut short".into())), "a part");
    assert!(refuses(&|r| r.body.truncate(40)), "a body cut short");
    assert!(refuses(&|r| r.target = Target::ComputeJob(job.clone())));
    assert!(refuses(&|r| r.body = says("/kind", json!("JobList"))));
    assert!(refuses(&|r| r.body = says("/apiVersion", json!("v2"))));
    assert!(refuses(&|r| r.body = says("/items", json!(null))));
}

// A fence is conditional as the swap is and carries no slot (backlog ea577ba0
// F2), so nothing it sends can change the Secret's data.
#[tokio::test]
async fn a_fence_is_one_conditional_patch_that_carries_no_slot() {
    use axum::response::IntoResponse;
    let observed = SecretData {
        uid: uuid::Uuid::new_v4().to_string(),
        version: "opaque:original-rv".into(),
        data: [("tls.next".to_owned(), "synthetic-private-slot".to_owned())].into(),
    };
    let mark = uuid::Uuid::new_v4();
    let sent = Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let seen = sent.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let seen = seen.clone();
        async move {
            let line = format!("{} {}", request.method(), request.uri().path());
            let bytes = axum::body::to_bytes(request.into_body(), 4096)
                .await
                .unwrap();
            let body = serde_json::from_slice(&bytes).unwrap();
            seen.lock().unwrap().push((line, body));
            (axum::http::StatusCode::CONFLICT, "moved").into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let public = OpenSslIssuer.mint(Utc::now()).await.unwrap().trust;
    let reader = installation::HttpPodReader::with_timeout(
        reqwest::Certificate::from_pem(public.as_bytes()).unwrap(),
        "synthetic-tls-writer".into(),
        TEST_WAIT,
    )
    .unwrap();
    let reply = reader
        .fence_at(&observed, mark, &base)
        .await
        .expect("a refused fence is an answer");
    assert_eq!(reply.status, Some(409));
    // Without an exact uid and version it would be no fence, and a mark that
    // is always the same would move nothing the second time.
    for (uid, version, mark) in [
        ("not-a-uid", observed.version.as_str(), mark),
        (&observed.uid, "00", mark),
        (&observed.uid, &observed.version, uuid::Uuid::nil()),
    ] {
        let invalid = SecretData {
            uid: uid.into(),
            version: version.into(),
            data: Default::default(),
        };
        assert!(reader.fence_at(&invalid, mark, &base).await.is_err());
    }
    server.abort();
    assert_eq!(
        *sent.lock().unwrap(),
        [(
            "PATCH /api/v1/namespaces/boss/secrets/boss-managed-cache-server-tls".to_owned(),
            serde_json::json!({"metadata": {
                "uid": observed.uid,
                "resourceVersion": observed.version,
                "annotations": {"boss.algedonic.dev/swap-fence": mark},
            }})
        )]
    );
}
