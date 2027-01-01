use super::*;
#[tokio::test]
async fn missing_active_slots_refuse_every_later_original_representation() {
    for birth in ["1", "opaque:original-version"] {
        for case in 0..6 {
            let (bound, store, issuer, _, _, request, now) = file_fixture(birth).await;
            let first = prepare(&bound, &issuer, request, now).await.unwrap();
            assert_eq!(prepare(&bound, &issuer, request, now).await.unwrap(), first);
            assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
            {
                let mut native = store.0.lock().unwrap();
                for value in native.data.values_mut() {
                    value.clear();
                }
                match case {
                    0 => native.data.clear(),
                    1 => {}
                    2 => {
                        native.data.insert("tls.current".into(), String::new());
                        native.data.insert("tls.previous".into(), String::new());
                    }
                    3 => {
                        native.data.clear();
                        native.data.insert("tls.effect".into(), "{}".into());
                        native
                            .data
                            .insert("tls.promoted-at".into(), now.to_rfc3339());
                    }
                    4 => {
                        native.data.insert("tls.retired".into(), "[]".into());
                    }
                    _ => {
                        native
                            .data
                            .insert("unknown".into(), "retained metadata".into());
                    }
                }
                native.version.push('1');
            }
            let lost = store.0.lock().unwrap().clone();
            for attempted in [request, uuid::Uuid::new_v4()] {
                let result = prepare(&bound, &issuer, attempted, now).await;
                assert!(result.is_err(), "case {case}, birth {birth}: {result:?}");
                assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
                assert_eq!(*store.0.lock().unwrap(), lost);
            }
        }
    }
}
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn an_empty_replacement_cannot_restart_an_original_request() {
    let (store, issuer, request, now) = fixture();
    prepare(&store, &issuer, request, now).await.unwrap();
    {
        let mut value = store.0.lock().unwrap();
        value.uid = uuid::Uuid::new_v4().to_string();
        value.version = "1".into();
        value.data.clear();
    }
    assert!(prepare(&store, &issuer, request, now).await.is_err());
    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
}
#[derive(Default)]
struct StoreFault {
    lost_ack: bool,
    replacement: bool,
    moved: bool,
    reads: usize,
}
struct Store(Mutex<SecretData>, Mutex<StoreFault>, Mutex<Binding>);
struct Binding {
    uid: String,
    requests: std::collections::BTreeSet<uuid::Uuid>,
}
#[async_trait]
impl BoundStore for Store {
    async fn original_uid(&self) -> Result<String, Refused> {
        Ok(self.2.lock().unwrap().uid.clone())
    }
    async fn reserve(&self, request: uuid::Uuid) -> Result<bool, Refused> {
        Ok(self.2.lock().unwrap().requests.insert(request))
    }
    async fn reserved(&self, request: uuid::Uuid) -> Result<bool, Refused> {
        Ok(self.2.lock().unwrap().requests.contains(&request))
    }
    async fn attest_effect(&self, _: &Effect) -> Result<(), Refused> {
        Ok(())
    }
}
#[async_trait]
impl SecretStore for Store {
    async fn read_key(&self, _: &str, _: &str, _: &str) -> Result<Option<String>, String> {
        panic!("whole object only")
    }
    async fn write_key(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
        panic!("CAS only")
    }
    async fn read_secret(&self, ns: &str, name: &str) -> Result<Option<SecretData>, String> {
        assert_eq!((ns, name), (NAMESPACE, SECRET));
        self.1.lock().unwrap().reads += 1;
        Ok(Some(self.0.lock().unwrap().clone()))
    }
    async fn write_keys_if(
        &self,
        ns: &str,
        name: &str,
        entries: &[(&str, &str)],
        observed: &SecretData,
    ) -> Result<WriteAt, String> {
        assert_eq!((ns, name), (NAMESPACE, SECRET));
        let mut value = self.0.lock().unwrap();
        let mut fault = self.1.lock().unwrap();
        if fault.moved {
            fault.moved = false;
            value.version.push('2');
            return Ok(WriteAt::Moved);
        }
        if value.uid != observed.uid || value.version != observed.version {
            return Ok(WriteAt::Moved);
        }
        for (key, entry) in entries {
            value.data.insert((*key).into(), (*entry).into());
        }
        value.version.push('1');
        if fault.replacement {
            fault.replacement = false;
            value.uid = uuid::Uuid::new_v4().to_string();
        }
        if fault.lost_ack {
            fault.lost_ack = false;
            return Err("synthetic lost acknowledgement".into());
        }
        Ok(WriteAt::Written)
    }
}
struct FakeIssuer(AtomicUsize);
#[async_trait]
impl Issuer for FakeIssuer {
    async fn mint(&self, now: DateTime<Utc>) -> Result<Certificate, Refused> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Certificate {
            key: format!("synthetic-private-key-{n}"),
            pem: format!("synthetic-public-certificate-{n}"),
            trust: format!("synthetic-public-trust-{n}"),
            expires: now + chrono::Duration::seconds(CERTIFICATE_SECONDS),
        })
    }
    fn validate(&self, c: &Certificate, _: DateTime<Utc>) -> Result<(), Refused> {
        if c.key.strip_prefix("synthetic-private-key-")
            == c.pem.strip_prefix("synthetic-public-certificate-")
            && c.key.starts_with("synthetic-private-key-")
        {
            Ok(())
        } else {
            Err(Refused)
        }
    }
}
#[derive(Clone, Copy)]
enum FaultEffect {
    None,
    Trust,
    TrustUid,
    Retired,
    Uid,
    Version,
    Generation,
    Leaf,
    Stale,
    Future,
}
struct Installer {
    ready: bool,
    old_absent: bool,
    last_expiry: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    fault: FaultEffect,
}
#[async_trait]
impl ProtectedInstallation for Installer {
    fn completed_at(&self) -> DateTime<Utc> {
        self.now
    }
    async fn observe(
        &self,
        s: &SecretData,
        generation: uuid::Uuid,
        public: &str,
    ) -> Result<Effect, Refused> {
        use rsa::sha2::{Digest, Sha256};
        if !self.ready {
            return Err(Refused);
        }
        let selected = slot(s, "next")
            .unwrap()
            .or_else(|| slot(s, "current").unwrap())
            .unwrap();
        let mut value = Effect {
            secret_uid: s.uid.clone(),
            secret_version: s.version.clone(),
            generation,
            certificate_sha256: format!("{:x}", Sha256::digest(public.as_bytes())),
            observed_at: self.now,
            installed_trust_generation: generation,
            public_trust_sha256: format!("{:x}", Sha256::digest(selected.trust.as_bytes())),
            public_trust_uid: uuid::Uuid::from_u128(7).to_string(),
            retired_generation: slot(s, "previous").unwrap().map(|p| p.generation),
            old_collectors_absent: self.old_absent,
            last_old_token_expiry: self.last_expiry,
        };
        match self.fault {
            FaultEffect::None => {}
            FaultEffect::Trust => value.public_trust_sha256 = "foreign trust".into(),
            FaultEffect::TrustUid => value.public_trust_uid = uuid::Uuid::new_v4().to_string(),
            FaultEffect::Retired => value.retired_generation = Some(uuid::Uuid::new_v4()),
            FaultEffect::Uid => value.secret_uid = uuid::Uuid::new_v4().to_string(),
            FaultEffect::Version => value.secret_version.push('2'),
            FaultEffect::Generation => value.installed_trust_generation = uuid::Uuid::new_v4(),
            FaultEffect::Leaf => value.certificate_sha256 = "foreign leaf".into(),
            FaultEffect::Stale => value.observed_at -= chrono::Duration::seconds(61),
            FaultEffect::Future => value.observed_at += chrono::Duration::seconds(1),
        }
        Ok(value)
    }
}
#[tokio::test]
async fn rotation_requires_served_trust_and_drained_previous_before_revocation() {
    let (store, issuer, first, now) = fixture();
    prepare(&store, &issuer, first, now).await.unwrap();
    let mut install = Installer {
        ready: false,
        old_absent: false,
        last_expiry: None,
        now,
        fault: FaultEffect::None,
    };
    assert!(
        promote(&store, &issuer, &install, first, now)
            .await
            .is_err()
    );
    install.ready = true;
    assert_eq!(
        promote(&store, &issuer, &install, first, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
    let second = uuid::Uuid::new_v4();
    prepare(&store, &issuer, second, now).await.unwrap();
    assert_eq!(
        promote(&store, &issuer, &install, second, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
    assert!(
        revoke(&store, &issuer, &install, second, now)
            .await
            .is_err()
    );
    let later = now + chrono::Duration::seconds(OVERLAP_SECONDS + 1);
    install.now = later;
    install.old_absent = true;
    assert!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .is_err(),
        "no expiry witness is not a pass"
    );
    install.last_expiry = Some(later + chrono::Duration::seconds(1));
    assert!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .is_err()
    );
    install.last_expiry = Some(now);
    assert_eq!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .unwrap(),
        Progress::Revoked
    );
    assert_eq!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .unwrap(),
        Progress::Revoked
    );
}
#[tokio::test]
async fn promotion_refuses_an_asserted_generation_with_foreign_trust_or_native_identity() {
    let (store, issuer, request, now) = fixture();
    prepare(&store, &issuer, request, now).await.unwrap();
    let mut install = Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    };
    for fault in [
        FaultEffect::Trust,
        FaultEffect::Uid,
        FaultEffect::Version,
        FaultEffect::Generation,
        FaultEffect::Leaf,
        FaultEffect::Stale,
        FaultEffect::Future,
    ] {
        install.fault = fault;
        assert!(
            promote(&store, &issuer, &install, request, now)
                .await
                .is_err()
        );
        assert!(slot(&store.0.lock().unwrap(), "current").unwrap().is_none());
    }
    install.fault = FaultEffect::None;
    assert_eq!(
        promote(&store, &issuer, &install, request, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
}
#[tokio::test]
async fn another_previous_generation_cannot_qualify_revocation() {
    let (store, issuer, request, now) = fixture();
    let mut install = Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    };
    prepare(&store, &issuer, request, now).await.unwrap();
    promote(&store, &issuer, &install, request, now)
        .await
        .unwrap();
    let second = uuid::Uuid::new_v4();
    prepare(&store, &issuer, second, now).await.unwrap();
    promote(&store, &issuer, &install, second, now)
        .await
        .unwrap();
    let later = now + chrono::Duration::seconds(OVERLAP_SECONDS + 1);
    install.now = later;
    install.fault = FaultEffect::Retired;
    assert!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .is_err()
    );
    assert!(
        slot(&store.0.lock().unwrap(), "previous")
            .unwrap()
            .is_some()
    );
    install.fault = FaultEffect::None;
    assert_eq!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .unwrap(),
        Progress::Revoked
    );
}
fn fixture() -> (Store, FakeIssuer, uuid::Uuid, DateTime<Utc>) {
    let uid = uuid::Uuid::new_v4().to_string();
    (
        Store(
            Mutex::new(SecretData {
                uid: uid.clone(),
                version: "1".into(),
                data: Default::default(),
            }),
            Mutex::new(StoreFault::default()),
            Mutex::new(Binding {
                uid,
                requests: Default::default(),
            }),
        ),
        FakeIssuer(AtomicUsize::new(0)),
        uuid::Uuid::new_v4(),
        Utc::now(),
    )
}
#[tokio::test]
async fn lost_staging_acknowledgement_replays_the_committed_original() {
    let (store, issuer, request, now) = fixture();
    store.1.lock().unwrap().lost_ack = true;
    assert!(prepare(&store, &issuer, request, now).await.is_err());
    let original = store.0.lock().unwrap().clone();
    assert!(matches!(
        prepare(&store, &issuer, request, now).await.unwrap(),
        Progress::Staged { .. }
    ));
    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
    assert_eq!(store.0.lock().unwrap().data, original.data);
}
#[tokio::test]
async fn conditional_movement_and_object_replacement_never_return_staged_success() {
    let (store, issuer, request, now) = fixture();
    store.1.lock().unwrap().moved = true;
    assert_eq!(
        prepare(&store, &issuer, request, now).await.unwrap(),
        Progress::Moved
    );
    assert!(store.0.lock().unwrap().data.is_empty());
    store.1.lock().unwrap().replacement = true;
    assert!(prepare(&store, &issuer, request, now).await.is_err());
}
#[tokio::test]
async fn malformed_unknown_and_foreign_slots_refuse_before_minting() {
    for data in [
        std::collections::BTreeMap::from([(
            "tls.next".into(),
            "partial synthetic-private-canary".into(),
        )]),
        std::collections::BTreeMap::from([("unknown".into(), "synthetic-private-canary".into())]),
    ] {
        let (store, issuer, request, now) = fixture();
        store.0.lock().unwrap().data = data;
        assert!(prepare(&store, &issuer, request, now).await.is_err());
        assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
    }
}
#[tokio::test]
async fn a_retired_generation_request_cannot_mint_another_identity() {
    let (store, issuer, first, now) = fixture();
    let mut install = Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    };
    prepare(&store, &issuer, first, now).await.unwrap();
    promote(&store, &issuer, &install, first, now)
        .await
        .unwrap();
    let second = uuid::Uuid::new_v4();
    prepare(&store, &issuer, second, now).await.unwrap();
    promote(&store, &issuer, &install, second, now)
        .await
        .unwrap();
    let later = now + chrono::Duration::seconds(OVERLAP_SECONDS + 1);
    install.now = later;
    revoke(&store, &issuer, &install, second, later)
        .await
        .unwrap();
    assert!(prepare(&store, &issuer, first, later).await.is_err());
    assert_eq!(issuer.0.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn preparation_conserves_one_private_pair_and_replays_without_reminting() {
    let (store, issuer, request, now) = fixture();
    let first = prepare(&store, &issuer, request, now).await.unwrap();
    assert!(matches!(first, Progress::Staged { .. }));
    assert_eq!(prepare(&store, &issuer, request, now).await.unwrap(), first);
    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
    assert!(!format!("{first:?}").contains("synthetic-private-key"));
    assert!(
        prepare(&store, &issuer, uuid::Uuid::new_v4(), now)
            .await
            .is_err()
    );
    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn real_issuer_proves_fixed_hostname_pair_trust_expiry_and_private_redaction() {
    let now = Utc::now();
    let issuer = OpenSslIssuer;
    let first = issuer.mint(now).await.unwrap();
    let second = issuer.mint(now).await.unwrap();
    issuer.validate(&first, now).unwrap();
    assert_ne!(first.pem, second.pem);
    assert_ne!(first.trust, second.trust);
    assert!(!format!("{first:?}").contains(&first.key));
    let wrong_key = Certificate {
        key: second.key.clone(),
        pem: first.pem.clone(),
        trust: first.trust.clone(),
        expires: first.expires,
    };
    assert!(issuer.validate(&wrong_key, now).is_err());
    let wrong_trust = Certificate {
        key: first.key.clone(),
        pem: first.pem.clone(),
        trust: second.trust.clone(),
        expires: first.expires,
    };
    assert!(issuer.validate(&wrong_trust, now).is_err());
    assert!(
        issuer
            .validate(&first, first.expires + chrono::Duration::seconds(1))
            .is_err()
    );
    let malformed = Certificate {
        key: "synthetic-private-canary".into(),
        pem: "malformed".into(),
        trust: first.trust.clone(),
        expires: first.expires,
    };
    assert!(issuer.validate(&malformed, now).is_err());
    let leaf = openssl::x509::X509::from_pem(first.pem.as_bytes()).unwrap();
    let names = leaf.subject_alt_names().unwrap();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].dnsname(), Some(HOST));
}
struct NativeTiming(Installer);
#[async_trait]
impl ProtectedInstallation for NativeTiming {
    fn completed_at(&self) -> DateTime<Utc> {
        Utc::now()
    }
    async fn observe(&self, s: &SecretData, g: uuid::Uuid, p: &str) -> Result<Effect, Refused> {
        let mut effect = self.0.observe(s, g, p).await?;
        effect.observed_at = Utc::now();
        Ok(effect)
    }
}
#[tokio::test]
async fn a_genuine_observation_after_invocation_start_can_qualify_initial_installation() {
    let (store, issuer, request, now) = fixture();
    prepare(&store, &issuer, request, now).await.unwrap();
    let install = NativeTiming(Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    });
    assert_eq!(
        promote(&store, &issuer, &install, request, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
}
/// Catches a hang, never a slow runner: the gate has no per-test bound
/// and its Job deadline is three hours. Measured 2026-10-21 (f357be08):
/// the request takes 1-2 ms idle and 10.7-12.1 s with the test pinned at
/// nice 19 to one CPU beside 24 busy loops (about 0.06% of that CPU), the
/// starvation under which the old 5 s budget failed 4 runs of 4.
const HANG_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(300);
#[tokio::test]
async fn the_issued_pair_serves_real_tls_only_under_its_own_public_trust() {
    use std::io::{Read, Write};
    let issuer = OpenSslIssuer;
    let pair = issuer.mint(Utc::now()).await.unwrap();
    let other = issuer.mint(Utc::now()).await.unwrap();
    for (trust, accepted) in [(&pair.trust, true), (&other.trust, false)] {
        let key = openssl::pkey::PKey::private_key_from_pem(pair.key.as_bytes()).unwrap();
        let certificate = openssl::x509::X509::from_pem(pair.pem.as_bytes()).unwrap();
        let mut builder =
            openssl::ssl::SslAcceptor::mozilla_intermediate_v5(openssl::ssl::SslMethod::tls())
                .unwrap();
        builder.set_private_key(&key).unwrap();
        builder.set_certificate(&certificate).unwrap();
        builder.check_private_key().unwrap();
        let acceptor = builder.build();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        // No clock decides this exchange (backlog f357be08). Every wait
        // below ends on an event the other side always produces: the
        // client's request, its refusal alert, or its socket closing. The
        // 5 s read timeout here and the 5 s client timeout below raced the
        // runner instead: train 2026-10-21 17:43 went red on TimedOut at a
        // loopback request that needs about a millisecond of CPU.
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let Ok(mut stream) = acceptor.accept(socket) else {
                return false;
            };
            let mut request = [0_u8; 4096];
            if stream.read(&mut request).is_err() {
                return false;
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .is_ok()
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(trust.as_bytes()).unwrap())
            .resolve(HOST, address)
            .timeout(HANG_BACKSTOP)
            .build()
            .unwrap();
        let started = std::time::Instant::now();
        let result = client
            .get(format!("https://{HOST}:{}/", address.port()))
            .send()
            .await;
        assert_eq!(
            result.is_ok(),
            accepted,
            "TLS request with expected acceptance {accepted} failed after {:?}: {:?}",
            started.elapsed(),
            result.as_ref().err()
        );
        if let Ok(response) = result {
            assert_eq!(response.status(), reqwest::StatusCode::OK);
        }
        // A client that failed before connecting would leave the server in
        // accept() forever; this connection releases it, and is never
        // accepted when the client already was.
        drop(std::net::TcpStream::connect(address));
        assert_eq!(server.join().unwrap(), accepted);
    }
}
#[test]
fn overlap_outlasts_the_authoritative_collector_token_lifetime() {
    let root = boss_testing::repo_root();
    let contract: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("infra/agent/private-collector-contract.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(OVERLAP_SECONDS, contract["token_seconds"].as_i64().unwrap());
    assert_eq!(HOST, contract["host"].as_str().unwrap());
}

#[tokio::test]
async fn a_copied_slot_keeps_its_original_uid_on_every_retry() {
    let (store, issuer, request, now) = fixture();
    store.1.lock().unwrap().replacement = true;
    assert!(prepare(&store, &issuer, request, now).await.is_err());
    for _ in 0..2 {
        assert!(
            prepare(&store, &issuer, request, now).await.is_err(),
            "a copied slot under a replacement UID is not the original"
        );
    }
    assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn copied_current_and_previous_slots_refuse_all_lifecycle_entries() {
    for phase in 0..2 {
        let (store, issuer, request, now) = fixture();
        let install = Installer {
            ready: true,
            old_absent: true,
            last_expiry: Some(now),
            now,
            fault: FaultEffect::None,
        };
        prepare(&store, &issuer, request, now).await.unwrap();
        promote(&store, &issuer, &install, request, now)
            .await
            .unwrap();
        let selected = if phase == 1 {
            let second = uuid::Uuid::new_v4();
            prepare(&store, &issuer, second, now).await.unwrap();
            promote(&store, &issuer, &install, second, now)
                .await
                .unwrap();
            second
        } else {
            request
        };
        store.0.lock().unwrap().uid = uuid::Uuid::new_v4().to_string();
        let copied = store.0.lock().unwrap().clone();
        assert!(prepare(&store, &issuer, selected, now).await.is_err());
        assert!(
            promote(&store, &issuer, &install, selected, now)
                .await
                .is_err()
        );
        assert!(
            revoke(&store, &issuer, &install, selected, now)
                .await
                .is_err()
        );
        assert_eq!(*store.0.lock().unwrap(), copied);
    }
}

#[tokio::test]
async fn lost_promotion_and_revocation_acknowledgements_keep_the_same_object_identity() {
    let (store, issuer, first, now) = fixture();
    let mut install = Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    };
    prepare(&store, &issuer, first, now).await.unwrap();
    store.1.lock().unwrap().lost_ack = true;
    assert!(
        promote(&store, &issuer, &install, first, now)
            .await
            .is_err()
    );
    assert_eq!(
        promote(&store, &issuer, &install, first, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
    let second = uuid::Uuid::new_v4();
    prepare(&store, &issuer, second, now).await.unwrap();
    promote(&store, &issuer, &install, second, now)
        .await
        .unwrap();
    let later = now + chrono::Duration::seconds(OVERLAP_SECONDS + 1);
    install.now = later;
    store.1.lock().unwrap().lost_ack = true;
    assert!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .is_err()
    );
    assert_eq!(
        revoke(&store, &issuer, &install, second, later)
            .await
            .unwrap(),
        Progress::Revoked
    );
    assert_eq!(issuer.0.load(Ordering::SeqCst), 2);
}

struct NativePod(Mutex<serde_json::Value>);
#[tokio::test]
async fn installer_lost_ack_replays_the_exact_root_after_issuance() {
    let (bound, store, issuer, _, root, request, now) = file_fixture("birth:replay").await;
    let saved = std::fs::read(root.join("tls-installation.json")).unwrap();
    let original: installation::Original = serde_json::from_slice(&saved).unwrap();
    prepare(&bound, &issuer, request, now).await.unwrap();
    assert!(!store.0.lock().unwrap().data.is_empty());
    assert!(
        bound.bind(original.clone()).await.is_ok(),
        "the original installer receipt must replay after the issuer progressed"
    );
    assert_eq!(
        std::fs::read(root.join("tls-installation.json")).unwrap(),
        saved
    );
    let mut replacement = original;
    replacement.installation = uuid::Uuid::new_v4();
    assert!(bound.bind(replacement).await.is_err());
}
#[tokio::test]
async fn a_tls_generation_reservation_owns_one_confined_authority_before_minting() {
    let (bound, _, issuer, _, root, generation, _) = file_fixture("birth:authority").await;
    let installation = bound.original().await.unwrap().installation;
    assert!(bound.reserve(generation).await.unwrap());
    assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
    let authority = bound
        .filesystem(move |directory, owner| {
            boss_jobs::credentials::generation::files::FileAuthority::open_child(
                directory,
                owner,
                installation,
                generation,
            )
            .map_err(|_| Refused)
        })
        .await;
    assert!(
        authority.is_ok(),
        "a reservation must conserve its actual protected generation authority before any mint"
    );
    assert!(!bound.reserve(generation).await.unwrap());
    std::fs::remove_file(root.join(format!("generation-{generation}/state.json"))).unwrap();
    assert!(
        bound.reserved(generation).await.is_err(),
        "a lost authority snapshot cannot become an empty or reusable generation"
    );
    assert!(bound.reserve(generation).await.is_err());
    assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn a_replayed_original_still_refuses_a_replaced_or_emptied_secret() {
    for replace in [false, true] {
        let (bound, store, issuer, _, root, request, now) = file_fixture("birth:replay").await;
        let original: installation::Original =
            serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
                .unwrap();
        prepare(&bound, &issuer, request, now).await.unwrap();
        bound.bind(original.clone()).await.unwrap();
        {
            let mut value = store.0.lock().unwrap();
            if replace {
                value.uid = uuid::Uuid::new_v4().to_string();
            } else {
                value.data.clear();
                value.version.push('1');
            }
        }
        assert!(bound.bind(original).await.is_err(), "replace {replace}");
    }
}
#[tokio::test]
async fn installer_serving_owner_survives_a_cancelled_waiter_and_refuses_a_second_owner() {
    let (bound, _, _, _, _, _, _) = file_fixture("birth:owner").await;
    let owner = bound.serving_owner().await.unwrap();
    let operation_owner = owner.clone();
    assert!(bound.serving_owner().await.is_err());
    let (entered, running) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let operation = tokio::task::spawn_blocking(move || {
        entered.send(()).unwrap();
        released.recv().unwrap();
        drop(operation_owner);
    });
    let waiter = tokio::spawn(operation);
    running.await.unwrap();
    drop(owner);
    waiter.abort();
    assert!(waiter.await.is_err());
    assert!(
        bound.serving_owner().await.is_err(),
        "an in-flight operation still owns installation custody"
    );
    release.send(()).unwrap();
    let replacement = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Ok(owner) = bound.serving_owner().await {
                break owner;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(replacement.original().installation != uuid::Uuid::nil());
}
/// Review 0907ac48 F1 (68e53553): the serving lock was opened with O_CREAT, so
/// once its name was gone the next owner locked a new file beside a held one.
fn lose_serving_lock(root: &std::path::Path, replace: bool) {
    use std::os::unix::fs::PermissionsExt;
    let lock = root.join("installation-serving.lock");
    if !replace {
        return std::fs::remove_file(lock).unwrap();
    }
    let other = root.join("replacement");
    std::fs::write(&other, b"").unwrap();
    // mode-bits-ok: a private lock file exactly like the original, never an executable.
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::rename(other, lock).unwrap();
}
#[tokio::test]
async fn an_unlinked_serving_lock_never_admits_a_second_owner() {
    let (bound, _, _, _, root, _, _) = file_fixture("birth:unlinked-serving").await;
    let _first = bound.serving_owner().await.unwrap();
    assert!(bound.serving_owner().await.is_err());
    lose_serving_lock(&root, false);
    assert!(
        bound.serving_owner().await.is_err(),
        "a second owner was admitted while the first still holds the installation"
    );
    assert!(!root.join("installation-serving.lock").exists());
}
#[tokio::test]
async fn a_replaced_serving_lock_never_admits_a_second_owner() {
    let (bound, _, _, _, root, _, _) = file_fixture("birth:replaced-serving").await;
    let _first = bound.serving_owner().await.unwrap();
    assert!(bound.serving_owner().await.is_err());
    lose_serving_lock(&root, true);
    assert!(
        bound.serving_owner().await.is_err(),
        "a second owner was admitted while the first still holds the installation"
    );
}
#[tokio::test]
async fn an_owner_whose_lock_file_is_gone_is_refused_at_its_next_use() {
    for replace in [false, true] {
        let (bound, store, issuer, _, root, request, now) = file_fixture("birth:owner-told").await;
        let owner = bound.serving_owner().await.unwrap();
        bound.original_uid().await.unwrap();
        lose_serving_lock(&root, replace);
        assert!(bound.original_uid().await.is_err(), "replace {replace}");
        assert!(bound.reserve(request).await.is_err(), "replace {replace}");
        assert!(
            prepare(&bound, &issuer, request, now).await.is_err(),
            "replace {replace}"
        );
        assert!(
            bound.metadata_directory(owner).await.is_err(),
            "replace {replace}"
        );
        assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
        assert!(store.0.lock().unwrap().data.is_empty());
        assert!(!root.join(format!("request-{request}.json")).exists());
    }
}
/// An installation bound to its original, for the CREATE journal's own tests.
pub(super) async fn launch_group_fixture() -> installation::FileBoundStore {
    file_fixture("birth:launch-group").await.0
}
/// An installation bound to its original, and its protected root, so a test
/// of the retained launch admission can see every file it left (68e53553 S4).
pub(super) async fn launch_admission_fixture() -> (installation::FileBoundStore, std::path::PathBuf)
{
    let (bound, _, _, _, root, _, _) = file_fixture("birth:launch-admission").await;
    (bound, root)
}
/// An installation bound to its original, for the TLS Secret's swap journal:
/// the store, its protected root, and the two ports it was opened with, so a
/// test can reopen the root as a restarted broker would (68e53553 S4).
pub(super) async fn mutation_fixture() -> (
    installation::FileBoundStore,
    std::path::PathBuf,
    std::sync::Arc<dyn SecretStore>,
    std::sync::Arc<dyn installation::PodReader>,
) {
    let (bound, store, _, reader, root, _, _) = file_fixture("birth:mutation").await;
    (bound, root, store, reader)
}
async fn serving_owner_fixture() -> installation::ServingOwner {
    let (bound, _, _, _, _, _, _) = file_fixture("birth:collection-owner").await;
    bound.serving_owner().await.unwrap()
}
#[tokio::test]
async fn metadata_custody_requires_the_actual_selected_installation_owner() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (bound, store, _, reader, root, _, _) = file_fixture("birth:metadata-owner").await;
    let owner = bound.serving_owner().await.unwrap();
    let foreign = serving_owner_fixture().await;
    assert!(bound.metadata_directory(foreign).await.is_err());
    let copied = boss_testing::scratch_dir("copied-installation-metadata-owner");
    // mode-bits-ok: synthetic copy of the protected root for a foreign-lock control.
    std::fs::set_permissions(&copied, std::fs::Permissions::from_mode(0o700)).unwrap();
    for entry in std::fs::read_dir(&root).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file());
        std::fs::copy(entry.path(), copied.join(entry.file_name())).unwrap();
    }
    let copied_store = installation::FileBoundStore::open(
        &copied,
        std::fs::metadata(&copied).unwrap().uid(),
        store,
        reader,
    )
    .unwrap();
    let copied_owner = copied_store.serving_owner().await.unwrap();
    assert_eq!(
        copied_owner.original().installation,
        owner.original().installation
    );
    assert!(
        bound.metadata_directory(copied_owner).await.is_err(),
        "copied UUID/head/native originals do not supply the original OS lock"
    );
    let directory = bound.metadata_directory(owner.clone()).await.unwrap();
    let metadata = directory.read(|d| d.metadata().unwrap()).unwrap();
    assert!(metadata.is_dir());
    assert_eq!(metadata.uid(), directory.owner());
    assert_eq!(metadata.mode() & 0o777, 0o700);
    assert_eq!(
        directory.serving_owner().original().installation,
        owner.original().installation
    );
    let replacement = boss_testing::scratch_dir("metadata-path-replacement");
    let selected = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path();
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .eq("managed-metadata")
                .then_some(path)
        })
        .collect::<Vec<_>>();
    assert_eq!(selected.len(), 1);
    let moved = replacement.join("original");
    std::fs::rename(&selected[0], &moved).unwrap();
    // mode-bits-ok: deliberate synthetic private-directory replacement.
    std::fs::create_dir(&selected[0]).unwrap();
    // mode-bits-ok: this is a private fixture directory, never an executable.
    std::fs::set_permissions(&selected[0], std::fs::Permissions::from_mode(0o700)).unwrap();
    let old = directory.read(|d| d.metadata().unwrap()).unwrap();
    assert_eq!(
        (old.dev(), old.ino()),
        (
            std::fs::metadata(&moved).unwrap().dev(),
            std::fs::metadata(&moved).unwrap().ino()
        )
    );
    let head = root.join("custody-head.json");
    let moved_head = replacement.join("custody-head.json");
    std::fs::rename(&head, &moved_head).unwrap();
    assert!(
        bound.metadata_directory(owner.clone()).await.is_err(),
        "a held lock does not stand in for lost custody"
    );
    assert!(
        directory.read(|_| ()).is_err(),
        "a directory already handed back is not read under lost custody"
    );
    std::fs::rename(&moved_head, &head).unwrap();
    directory.read(|_| ()).unwrap();
    drop(owner);
    assert!(
        bound.serving_owner().await.is_err(),
        "the owner handed back with the directory still holds the installation"
    );
    drop(directory);
    bound.serving_owner().await.unwrap();
}
/// Ported from the saved ref feat/verify-managed-issuer-publication at
/// 4409719770 (68e53553 S4), without its installed_inputs and quiescence,
/// which are not on main. The launch records are read through the directory
/// the held installation handed back, never by a path: a directory put in
/// its place afterwards is not read, and the reader keeps the installation
/// held for as long as it lives.
#[tokio::test]
async fn installed_metadata_reader_holds_selected_custody_and_original_descriptor() {
    use crate::launch_controller::managed_cache::scope::{self, BrokerRecords};
    use std::os::unix::fs::PermissionsExt;
    let (bound, _, _, _, root, _, _) = file_fixture("birth:installed-metadata").await;
    let owner = bound.serving_owner().await.unwrap();
    let foreign = serving_owner_fixture().await;
    assert!(
        scope::FileRecords::from_installation(&bound, foreign)
            .await
            .is_err(),
        "another installation's owner opens no launch records here"
    );
    let records = scope::FileRecords::from_installation(&bound, owner.clone())
        .await
        .unwrap();
    let (record, _, _, _, request) = scope::tests::fixture();
    assert!(
        records.read(request.run).await.is_err(),
        "metadata custody cannot invent issuer installation"
    );
    let metadata_root = root.join("managed-metadata");
    write_launch_records(&root, request.run);
    let read = records.read(request.run).await.unwrap();
    assert_eq!(read.prepared.run, request.run.to_string());
    assert_eq!(read.installed, record.installed);
    assert_eq!(read.store_root, root.join("existing-qualified-cache"));
    // An empty private directory put where the records were is never read:
    // the reader keeps the descriptor it was handed.
    let moved = root.join("moved-private-metadata");
    std::fs::rename(&metadata_root, &moved).unwrap();
    // mode-bits-ok: deliberate synthetic directory replacement.
    std::fs::create_dir(&metadata_root).unwrap();
    // mode-bits-ok: this is a private fixture directory, never an executable.
    std::fs::set_permissions(&metadata_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        records.read(request.run).await.unwrap().prepared.run,
        request.run.to_string()
    );
    drop(owner);
    assert!(
        bound.serving_owner().await.is_err(),
        "a live reader of the launch records still holds the installation"
    );
    drop(records);
    bound.serving_owner().await.unwrap();
}
/// One run's launch records, its collection plan and the installation they
/// name, written privately into the installation's records directory.
fn write_launch_records(root: &std::path::Path, run: uuid::Uuid) {
    use crate::launch_controller::managed_cache::scope;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (mut record, _, _, _, request) = scope::tests::fixture();
    assert_eq!(request.run, run);
    let uid = std::fs::metadata(root).unwrap().uid();
    record.store_root = root.join("existing-qualified-cache");
    record.owner = uid;
    let installation = serde_json::json!({"schema":1,"bindings":record.installed,"store_root":root.join("existing-qualified-cache"),"owner":uid});
    for (name, value) in [
        ("installation.json".to_owned(), installation),
        (
            format!("{run}.json"),
            serde_json::to_value(&record).unwrap(),
        ),
        (
            format!("collection-{run}.json"),
            serde_json::json!({"plan": run}),
        ),
    ] {
        let path = root.join("managed-metadata").join(name);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        // mode-bits-ok: a private record of the fixture, never an executable.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
/// A held installation's launch-record reader, for the managed cache's own
/// tests: the installation (to ask whether it is still served), the reader,
/// which holds its serving owner, and the records directory's path
/// (68e53553 S4, the stop proof's capture).
pub(crate) async fn installed_records(
    birth: &str,
) -> (
    installation::FileBoundStore,
    crate::launch_controller::managed_cache::scope::FileRecords,
    std::path::PathBuf,
) {
    let (bound, _, _, _, root, _, _) = file_fixture(birth).await;
    let owner = bound.serving_owner().await.unwrap();
    let records = crate::launch_controller::managed_cache::scope::FileRecords::from_installation(
        &bound, owner,
    )
    .await
    .unwrap();
    (bound, records, root.join("managed-metadata"))
}
/// Review 87168992 F1 (68e53553): a reader of the launch records re-checked
/// only its own directory, never whether the owner it held was still the
/// installation's. After the serving lock was unlinked or replaced, or the
/// custody head was lost, it went on reading; after a replacement a second
/// broker took the installation and both read one run's record. A read is a
/// use of the root like any other, and is refused like one.
#[tokio::test]
async fn a_launch_record_reader_is_refused_once_its_installation_is_lost() {
    use crate::launch_controller::managed_cache::scope::{self, BrokerRecords};
    use std::os::unix::fs::MetadataExt;
    for loss in ["unlinked", "replaced", "custody-head"] {
        let (bound, store, _, reader, root, _, _) = file_fixture("birth:lost-reader").await;
        let owner = bound.serving_owner().await.unwrap();
        let records = scope::FileRecords::from_installation(&bound, owner)
            .await
            .unwrap();
        let (_, _, _, _, request) = scope::tests::fixture();
        write_launch_records(&root, request.run);
        records.read(request.run).await.unwrap();
        records
            .read_collection::<serde_json::Value>(request.run)
            .await
            .unwrap();
        match loss {
            "unlinked" => lose_serving_lock(&root, false),
            "replaced" => lose_serving_lock(&root, true),
            _ => std::fs::remove_file(root.join("custody-head.json")).unwrap(),
        }
        assert!(records.read(request.run).await.is_err(), "{loss}");
        assert!(
            records
                .read_collection::<serde_json::Value>(request.run)
                .await
                .is_err(),
            "{loss}"
        );
        if loss != "replaced" {
            continue;
        }
        // A broker that opens the root now pins the replacement and serves
        // the installation. Only one of the two may read the run's record.
        let uid = std::fs::metadata(&root).unwrap().uid();
        let second = installation::FileBoundStore::open(&root, uid, store, reader).unwrap();
        let second_owner = second.serving_owner().await.unwrap();
        let second_records = scope::FileRecords::from_installation(&second, second_owner)
            .await
            .unwrap();
        assert_eq!(
            second_records.read(request.run).await.unwrap().prepared.run,
            request.run.to_string()
        );
        assert!(
            records.read(request.run).await.is_err(),
            "two brokers read one run's launch record"
        );
    }
}
/// Review 87168992 F3 (68e53553): two guards of the held reader had no test.
/// The records directory is judged again at each read, so one opened to
/// others after the reader took it is refused; and a nil run is refused
/// before any file is opened.
#[tokio::test]
async fn a_held_launch_record_reader_refuses_an_opened_directory_and_a_nil_run() {
    use crate::launch_controller::managed_cache::scope::{self, BrokerRecords};
    use crate::launch_metadata::CacheError;
    use std::os::unix::fs::PermissionsExt;
    let (bound, _, _, _, root, _, _) = file_fixture("birth:opened-records").await;
    let owner = bound.serving_owner().await.unwrap();
    let records = scope::FileRecords::from_installation(&bound, owner)
        .await
        .unwrap();
    let (_, _, _, _, request) = scope::tests::fixture();
    write_launch_records(&root, request.run);
    let (record, plan) = records
        .read_collection::<serde_json::Value>(request.run)
        .await
        .unwrap();
    assert_eq!(record.prepared.run, request.run.to_string());
    assert_eq!(plan, serde_json::json!({"plan": request.run}));
    assert_eq!(
        records
            .read_collection::<serde_json::Value>(uuid::Uuid::nil())
            .await
            .err(),
        Some(CacheError::InvalidBinding)
    );
    assert_eq!(
        records.read(uuid::Uuid::nil()).await.err(),
        Some(CacheError::InvalidBinding)
    );
    let directory = root.join("managed-metadata");
    // mode-bits-ok: deliberate permission drift of a private directory, never an executable.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(records.read(request.run).await.is_err());
    assert!(
        records
            .read_collection::<serde_json::Value>(request.run)
            .await
            .is_err()
    );
    // mode-bits-ok: the private mode restored, never an executable.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    records.read(request.run).await.unwrap();
}
#[tokio::test]
async fn missing_current_custody_never_falls_back_to_the_genesis_owner() {
    let (bound, _, _, _, root, request, _) = file_fixture("birth:missing-head").await;
    let original = std::fs::read(root.join("tls-installation.json")).unwrap();
    assert!(bound.original_uid().await.is_ok());
    match std::fs::remove_file(root.join("custody-head.json")) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => panic!("could not construct missing custody fixture: {error}"),
    }
    assert!(
        bound.original_uid().await.is_err(),
        "missing selected custody is UNKNOWN, never permission to fall back to genesis"
    );
    assert!(bound.serving_owner().await.is_err());
    assert!(bound.reserve(request).await.is_err());
    let replay: installation::Original = serde_json::from_slice(&original).unwrap();
    assert!(
        bound.bind(replay).await.is_err(),
        "replaying genesis cannot reconstruct a lost current-custody pointer"
    );
    assert_eq!(
        std::fs::read(root.join("tls-installation.json")).unwrap(),
        original
    );
}
#[tokio::test]
async fn a_surviving_custody_head_cannot_recreate_a_lost_genesis_original() {
    let (bound, _, _, _, root, _, _) = file_fixture("birth:lost-genesis").await;
    let mut original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    let head = std::fs::read(root.join("custody-head.json")).unwrap();
    std::fs::remove_file(root.join("tls-installation.json")).unwrap();
    original.installation = uuid::Uuid::new_v4();
    assert!(bound.bind(original).await.is_err());
    assert!(
        !root.join("tls-installation.json").exists(),
        "a refused recovery must not leave a fabricated replacement genesis"
    );
    assert_eq!(std::fs::read(root.join("custody-head.json")).unwrap(), head);
}
#[tokio::test]
async fn a_custody_head_naming_a_successor_is_refused_until_the_handoff_is_ported() {
    let (bound, _, issuer, _, root, request, now) = file_fixture("birth:successor-head").await;
    let path = root.join("custody-head.json");
    let saved = std::fs::read(&path).unwrap();
    for field in ["schema", "original_sha256", "current_sha256"] {
        let mut head: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        head[field] = match field {
            "schema" => serde_json::json!(3),
            _ => serde_json::json!("a".repeat(64)),
        };
        std::fs::write(&path, serde_json::to_vec(&head).unwrap()).unwrap();
        assert!(bound.original_uid().await.is_err(), "{field}");
        assert!(bound.serving_owner().await.is_err(), "{field}");
        assert!(
            prepare(&bound, &issuer, request, now).await.is_err(),
            "{field}"
        );
    }
    assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
    std::fs::write(&path, &saved).unwrap();
    bound.serving_owner().await.unwrap();
}
#[tokio::test]
async fn a_request_recorded_by_a_custody_this_installation_never_had_is_refused() {
    let (bound, _, _, _, root, request, _) = file_fixture("birth:foreign-producer").await;
    assert!(bound.reserve(request).await.unwrap());
    let path = root.join(format!("request-{request}.json"));
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record["producer_custody_sha256"] = serde_json::json!("a".repeat(64));
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(bound.reserved(request).await.is_err());
    assert!(bound.reserve(request).await.is_err());
}
#[tokio::test]
async fn a_same_pod_successor_requires_the_exact_previous_container_termination() {
    let (_, _, _, _, root, _, now) = file_fixture("birth:successor").await;
    let original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    let previous = installation::Incarnation::from_root(&original).unwrap();
    let mut next = original.pod.clone();
    next["status"]["containerStatuses"][0]["restartCount"] = serde_json::json!(1);
    next["status"]["containerStatuses"][0]["containerID"] =
        serde_json::json!("synthetic://successor");
    let ended = (now + chrono::Duration::seconds(1)).to_rfc3339();
    let started = (now + chrono::Duration::seconds(2)).to_rfc3339();
    next["status"]["containerStatuses"][0]["state"]["running"]["startedAt"] =
        serde_json::json!(started);
    next["status"]["containerStatuses"][0]["lastState"] = serde_json::json!({"terminated":{"containerID":"synthetic://original","startedAt":now.to_rfc3339(),"finishedAt":ended,"exitCode":0}});
    let successor = previous.successor(next.clone()).unwrap();
    assert!(successor.identity().unwrap() != previous.identity().unwrap());
    assert!(
        installation::pod_identity(&next, "boss").is_err(),
        "ordinary original binding must still refuse restarted containers"
    );
    for mutation in 0..5 {
        let mut invalid = next.clone();
        match mutation {
            0 => {
                invalid["status"]["containerStatuses"][0]["lastState"]["terminated"]["containerID"] =
                    serde_json::json!("synthetic://foreign")
            }
            1 => invalid["status"]["containerStatuses"][0]["restartCount"] = serde_json::json!(2),
            2 => {
                invalid["spec"]["containers"][0]["image"] =
                    serde_json::json!("synthetic-foreign-image")
            }
            3 => {
                invalid["status"]["containerStatuses"][0]["state"]["running"]["startedAt"] =
                    serde_json::json!((now - chrono::Duration::seconds(1)).to_rfc3339())
            }
            _ => invalid["status"]["containerStatuses"][0]["lastState"] = serde_json::json!({}),
        }
        assert!(
            previous.successor(invalid).is_err(),
            "successor mutation {mutation} bypassed original termination"
        );
    }
}
#[async_trait]
impl installation::PodReader for NativePod {
    async fn read(&self, name: &str) -> Result<serde_json::Value, Refused> {
        let pod = self.0.lock().unwrap().clone();
        assert_eq!(pod["metadata"]["name"], name);
        Ok(pod)
    }
}
async fn file_fixture(
    initial_version: &str,
) -> (
    installation::FileBoundStore,
    std::sync::Arc<Store>,
    FakeIssuer,
    std::sync::Arc<NativePod>,
    std::path::PathBuf,
    uuid::Uuid,
    DateTime<Utc>,
) {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (store, issuer, request, now) = fixture();
    store.0.lock().unwrap().version = initial_version.into();
    let store = std::sync::Arc::new(store);
    let pod = serde_json::json!({
        "kind":"Pod", "metadata":{"namespace":NAMESPACE,"name":"broker-fixture","uid":uuid::Uuid::new_v4().to_string()},
        "spec":{"serviceAccountName":"boss","volumes":[{"name":"tls","secret":{"secretName":SECRET}}],
            "containers":[{"name":"boss","image":"synthetic@sha256:abc","volumeMounts":[{"name":"tls","mountPath":"/private-tls","readOnly":true}]}]},
        "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"containerStatuses":[{"name":"boss","ready":true,"restartCount":0,"containerID":"synthetic://original",
            "imageID":"synthetic@sha256:abc","state":{"running":{"startedAt":now.to_rfc3339()}}}]}
    });
    let reader = std::sync::Arc::new(NativePod(Mutex::new(pod.clone())));
    let root = boss_testing::scratch_dir("private-tls-original-binding");
    // mode-bits-ok: search permissions on the confined fixture directory, never an executable file.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let owner = std::fs::metadata(&root).unwrap().uid();
    let bound =
        installation::FileBoundStore::open(&root, owner, store.clone(), reader.clone()).unwrap();
    let original = installation::Original {
        installation: uuid::Uuid::new_v4(),
        secret_creation: serde_json::json!({"kind":"Secret","metadata":{"namespace":NAMESPACE,"name":SECRET,"uid":store.0.lock().unwrap().uid,"resourceVersion":initial_version},"data":{}}),
        pod,
        container: "boss".into(),
    };
    bound.bind(original).await.unwrap();
    (bound, store, issuer, reader, root, request, now)
}
/// The observer owns its behavior tests; reuse the original-bound store fixture.
pub(super) async fn observer_fixture(
    rotation: bool,
) -> (
    std::sync::Arc<installation::FileBoundStore>,
    SecretData,
    serde_json::Value,
    std::path::PathBuf,
    uuid::Uuid,
    DateTime<Utc>,
) {
    let (bound, store, _, pod, root, request, now) = file_fixture("birth:original").await;
    let mint_at = if rotation {
        now - chrono::Duration::seconds(701)
    } else {
        now
    };
    prepare(&bound, &OpenSslIssuer, request, mint_at)
        .await
        .unwrap();
    let request = if rotation {
        {
            let mut value = store.0.lock().unwrap();
            let first = value.data["tls.next"].clone();
            value.data.insert("tls.current".into(), first);
            value.data.insert("tls.next".into(), String::new());
            value.version = "rotation:current".into();
        }
        let next = uuid::Uuid::new_v4();
        prepare(&bound, &OpenSslIssuer, next, mint_at)
            .await
            .unwrap();
        {
            let mut value = store.0.lock().unwrap();
            let old = value.data["tls.current"].clone();
            let new = value.data["tls.next"].clone();
            value.data.insert("tls.previous".into(), old);
            value.data.insert("tls.current".into(), new);
            value.data.insert("tls.next".into(), String::new());
            value
                .data
                .insert("tls.promoted-at".into(), mint_at.to_rfc3339());
            value.version = "rotation:promoted".into();
        }
        next
    } else {
        request
    };
    let observed = store.0.lock().unwrap().clone();
    let native_pod = pod.0.lock().unwrap().clone();
    (
        std::sync::Arc::new(bound),
        observed,
        native_pod,
        root,
        request,
        now,
    )
}
#[tokio::test]
async fn file_binding_refuses_empty_replacement_and_same_uid_state_loss() {
    for replace in [false, true] {
        let (bound, store, issuer, _, _, request, now) = file_fixture("1").await;
        let first = prepare(&bound, &issuer, request, now).await.unwrap();
        assert_eq!(prepare(&bound, &issuer, request, now).await.unwrap(), first);
        {
            let mut value = store.0.lock().unwrap();
            value.data.clear();
            if replace {
                value.uid = uuid::Uuid::new_v4().to_string();
            }
        }
        assert!(prepare(&bound, &issuer, request, now).await.is_err());
        assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
    }
}
#[tokio::test]
async fn native_workload_and_projection_changes_refuse_before_secret_read() {
    for case in 0..8 {
        let (bound, store, issuer, reader, _, request, now) = file_fixture("1").await;
        let reads = store.1.lock().unwrap().reads;
        {
            let mut pod = reader.0.lock().unwrap();
            match case {
                0 => pod["metadata"]["uid"] = serde_json::json!(uuid::Uuid::new_v4()),
                1 => {
                    pod["status"]["containerStatuses"][0]["containerID"] =
                        serde_json::json!("synthetic://replacement")
                }
                2 => pod["status"]["containerStatuses"][0]["restartCount"] = serde_json::json!(1),
                3 => {
                    pod["spec"]["containers"][0]["volumeMounts"][0]["readOnly"] =
                        serde_json::json!(false)
                }
                4 => {
                    pod["spec"]["containers"][0]["volumeMounts"][0]["subPath"] =
                        serde_json::json!("tls.current")
                }
                5 => {
                    pod["spec"]["volumes"][0]["secret"]["secretName"] = serde_json::json!("foreign")
                }
                6 => pod["metadata"]["deletionTimestamp"] = serde_json::json!(now.to_rfc3339()),
                _ => {
                    pod["status"]["containerStatuses"][0]["imageID"] =
                        serde_json::json!("synthetic@sha256:replacement")
                }
            }
        }
        assert!(
            prepare(&bound, &issuer, request, now).await.is_err(),
            "case {case}"
        );
        assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
        assert_eq!(store.1.lock().unwrap().reads, reads);
    }
}
#[tokio::test]
async fn arbitrary_trust_prose_is_not_an_installed_plan_original() {
    use rsa::sha2::{Digest, Sha256};
    let (bound, _, issuer, _, root, request, now) = file_fixture("1").await;
    prepare(&bound, &issuer, request, now).await.unwrap();
    let original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    assert!(
        bound
            .retain_trust(installation::TrustPlan {
                installation: original.installation,
                generation: request,
                public_trust_sha256: format!("{:x}", Sha256::digest(b"synthetic public trust")),
                original: serde_json::json!({"ready":true}),
            })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_durable_request_survives_reopen_and_never_restarts_missing_state() {
    use std::os::unix::fs::MetadataExt;
    let (bound, store, issuer, reader, root, request, now) = file_fixture("1").await;
    assert!(bound.reserve(request).await.unwrap());
    let reopened = installation::FileBoundStore::open(
        &root,
        std::fs::metadata(&root).unwrap().uid(),
        store,
        reader,
    )
    .unwrap();
    assert!(prepare(&reopened, &issuer, request, now).await.is_err());
    assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
    assert!(reopened.reserved(request).await.unwrap());
}

#[tokio::test]
async fn promotion_joins_original_trust_uid_hash_generation_and_workload() {
    use rsa::sha2::{Digest, Sha256};
    let (bound, store, issuer, _, root, request, now) = file_fixture("1").await;
    prepare(&bound, &issuer, request, now).await.unwrap();
    let selected = slot(&store.0.lock().unwrap(), "next").unwrap().unwrap();
    let original: installation::Original =
        serde_json::from_slice(&std::fs::read(root.join("tls-installation.json")).unwrap())
            .unwrap();
    let config = serde_json::json!({"kind":"ConfigMap","metadata":{"name":"boss-managed-cache-public-trust","namespace":"boss-dev","uid":uuid::Uuid::from_u128(7).to_string(),"resourceVersion":"4"},"data":{"ca.crt":selected.trust}});
    let mut install = Installer {
        ready: true,
        old_absent: true,
        last_expiry: Some(now),
        now,
        fault: FaultEffect::None,
    };
    assert!(
        promote(&bound, &issuer, &install, request, now)
            .await
            .is_err(),
        "missing installed trust original is not a pass"
    );
    for bad in [
        serde_json::json!({"ready":true}),
        {
            let mut v = config.clone();
            v["data"]["ca.crt"] = serde_json::json!("another trust");
            v
        },
        {
            let mut v = config.clone();
            v["metadata"]["name"] = serde_json::json!("another-plan");
            v
        },
        {
            let mut v = config.clone();
            v["metadata"]["namespace"] = serde_json::json!("boss-playground");
            v
        },
    ] {
        assert!(
            bound
                .retain_trust(installation::TrustPlan {
                    installation: original.installation,
                    generation: request,
                    public_trust_sha256: format!("{:x}", Sha256::digest(selected.trust.as_bytes())),
                    original: bad
                })
                .await
                .is_err()
        );
    }
    bound
        .retain_trust(installation::TrustPlan {
            installation: original.installation,
            generation: request,
            public_trust_sha256: format!("{:x}", Sha256::digest(selected.trust.as_bytes())),
            original: config,
        })
        .await
        .unwrap();
    install.fault = FaultEffect::TrustUid;
    assert!(
        promote(&bound, &issuer, &install, request, now)
            .await
            .is_err()
    );
    install.fault = FaultEffect::None;
    assert_eq!(
        promote(&bound, &issuer, &install, request, now)
            .await
            .unwrap(),
        Progress::Promoted
    );
    let rotation = uuid::Uuid::new_v4();
    let staged = prepare(&bound, &issuer, rotation, now).await.unwrap();
    assert!(matches!(staged, Progress::Staged { .. }));
    assert_eq!(
        prepare(&bound, &issuer, rotation, now).await.unwrap(),
        staged
    );
    assert_eq!(issuer.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn protected_files_refuse_symlink_hardlink_permissions_and_partial_records() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for case in 0..5 {
        let (bound, _, issuer, _, root, request, now) = file_fixture("1").await;
        let path = root.join("tls-installation.json");
        let bytes = std::fs::read(&path).unwrap();
        match case {
            0 => {
                std::fs::rename(&path, root.join("original.saved")).unwrap();
                symlink(root.join("original.saved"), &path).unwrap();
            }
            1 => std::fs::hard_link(&path, root.join("second-link")).unwrap(),
            2 => std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap(),
            3 => std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap(),
            // mode-bits-ok: deliberate permission drift of the fixture directory, never an executable file.
            _ => std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap(),
        }
        assert!(
            prepare(&bound, &issuer, request, now).await.is_err(),
            "case {case}"
        );
        assert_eq!(issuer.0.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn an_original_cannot_name_a_relative_native_api_target() {
    let (bound, _, _, reader, root, _, _) = file_fixture("1").await;
    let path = root.join("tls-installation.json");
    let mut original: installation::Original =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    original.pod["metadata"]["name"] = serde_json::json!("..");
    reader.0.lock().unwrap()["metadata"]["name"] = serde_json::json!("..");
    assert!(bound.bind(original).await.is_err());
}

#[tokio::test]
async fn fresh_requests_cannot_restart_lost_state_or_replace_the_original() {
    for birth in ["1", "opaque:original-version"] {
        let (bound, store, issuer, _, root, request, now) = file_fixture(birth).await;
        let path = root.join("tls-installation.json");
        let saved = std::fs::read(&path).unwrap();
        let original: installation::Original = serde_json::from_slice(&saved).unwrap();
        let first = prepare(&bound, &issuer, request, now).await.unwrap();
        assert_eq!(prepare(&bound, &issuer, request, now).await.unwrap(), first);
        assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
        let later_version = {
            let mut native = store.0.lock().unwrap();
            native.data.clear();
            native.version.push('1');
            native.version.clone()
        };
        for attempted in [request, uuid::Uuid::new_v4()] {
            assert!(prepare(&bound, &issuer, attempted, now).await.is_err());
            assert_eq!(issuer.0.load(Ordering::SeqCst), 1);
        }
        let mut recaptured = original;
        recaptured.secret_creation["metadata"]["resourceVersion"] =
            serde_json::json!(later_version);
        assert!(bound.bind(recaptured).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        let mut missing: installation::Original = serde_json::from_slice(&saved).unwrap();
        missing.secret_creation["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("resourceVersion");
        let reads = store.1.lock().unwrap().reads;
        assert!(bound.bind(missing).await.is_err());
        assert_eq!(store.1.lock().unwrap().reads, reads);
    }
}
