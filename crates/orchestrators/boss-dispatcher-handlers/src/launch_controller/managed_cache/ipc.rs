//! Metadata-only adapter for the EXISTING private broker, not another launcher.
//! It is not mounted or configured natively. Signature membership is followed
//! by independent registered-run/credential/native scope checks in the broker.
//! No actor assertion, filesystem path, cache bytes or release verb exists here.
use super::CacheError;
use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use boss_jobs::credentials::broker_stage::{StageKeys, Terms, TrustedKey};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(crate) const HEADER: &str = "x-boss-managed-cache-workload";
const LIMIT: usize = 32 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub schema: u64,
    pub run: uuid::Uuid,
    pub credential: String,
    pub nonce: uuid::Uuid,
    pub phase: Phase,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(crate) enum Phase {
    Acquire {
        generation: String,
        /// The command a launch asks for. Only the owning launch producer
        /// judges one (installation/launch_group/inputs.rs); this metadata
        /// broker refuses an Acquire that carries it (68e53553). Absent, the
        /// message is the one older callers send, and it is written as they
        /// write it: a null would be refused there (review 0a90b3ca A5).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution: Option<Execution>,
    },
    // Empty braces, not unit variants: serde's `deny_unknown_fields` does not
    // reach a unit variant of a tagged enum, so a Bind that named a command
    // was read as a bare Bind and the command dropped (review 0a90b3ca A6).
    Bind {},
    Collect {},
    Reconcile {},
    /// Publish the collection this lease holds. It names the launch group
    /// the owning broker must prove for itself; it carries no proof.
    Publish {
        group: uuid::Uuid,
    },
    /// Acknowledge one publication by its receipt. The receipt is the
    /// caller's copy, to be compared with the retained original.
    Acknowledge {
        group: uuid::Uuid,
        receipt: super::files::publication::Receipt,
    },
    /// Make the proof of this group's renewed login again, for a broker that
    /// restarted before the login was in use. It is sent twice: the provider
    /// is asked on the first, and the second proves the caller once more
    /// after it answered (56b30631).
    Recover {
        group: uuid::Uuid,
    },
}
impl Phase {
    /// Whether the command needs authority that no metadata scope holds. No
    /// wildcard: a new command must choose before it compiles (68e53553).
    pub(super) fn needs_publication_authority(&self) -> bool {
        match self {
            Self::Publish { .. } | Self::Acknowledge { .. } | Self::Recover { .. } => true,
            Self::Acquire { .. } | Self::Bind {} | Self::Collect {} | Self::Reconcile {} => false,
        }
    }
    /// Shape only, judged before a broker sees the command. It proves neither
    /// the group nor the publication.
    fn well_formed(&self, run: uuid::Uuid, nonce: uuid::Uuid) -> bool {
        match self {
            Self::Publish { group } | Self::Recover { group } => !group.is_nil(),
            Self::Acknowledge { group, receipt } => {
                !group.is_nil() && receipt.well_formed(run, nonce)
            }
            Self::Acquire { .. } | Self::Bind {} | Self::Collect {} | Self::Reconcile {} => true,
        }
    }
}
/// A launch's command and the public identities of its inputs, ported from
/// the saved ref feat/verify-managed-issuer-publication at 4409719770. It
/// states no installed or native authority: the owning producer takes the
/// image, credential, principal and store from its protected installation,
/// and judges this against the registered run before anything is leased.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Execution {
    pub bound_seconds: u64,
    pub grace_seconds: u64,
    pub snapshot: super::super::Snapshot,
    pub prompt_sha256: String,
    pub argv: Vec<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(crate) enum Reply {
    LeaseHeld {
        nonce: uuid::Uuid,
    },
    CollectedUnavailable {
        nonce: uuid::Uuid,
        generation: String,
    },
    ReconciledUnavailable {
        nonce: uuid::Uuid,
        generation: String,
    },
    /// The login a launch group collected is kept as a publication. No run
    /// is given it until this receipt is acknowledged.
    PublishedUnavailable {
        receipt: super::files::publication::Receipt,
    },
    /// The published login is the one in use.
    Acknowledged {
        nonce: uuid::Uuid,
        generation: String,
    },
    /// The provider confirmed the login. The same Recover once more, with a
    /// proof of its sender made since, finishes it.
    RecoveryConfirmed {
        nonce: uuid::Uuid,
    },
    /// The broker holds the login's proof again. A receipt is there when the
    /// login was published already, and is what an Acknowledge must bring.
    Recovered {
        nonce: uuid::Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<super::files::publication::Receipt>,
    },
    Refused {
        reason: CacheError,
    },
}

pub(crate) struct Caller {
    /// The signed token's pod name, copied only after its signature and
    /// terms verified. A locator, not proof that the Pod exists now or owns
    /// a run: the launch admission reads the Pod by it and compares uids.
    pub pod_name: Option<String>,
    pub pod_uid: uuid::Uuid,
    pub service_account_uid: uuid::Uuid,
    pub expires_at: i64,
}

/// A caller whose signed token verified, beside the original of that
/// judgement. Only `authenticate` makes one: the fields are private, nothing
/// deserialises it, and it has no Debug. It proves who signed in, never what
/// they may launch or publish (68e53553 S4; ported from the saved ref
/// feat/verify-managed-issuer-publication at 4409719770).
///
/// The saved ref kept the token itself here. The original keeps only its
/// SHA-256: a raw service-account token is never kept (David, 2026-12-16,
/// 68e53553). So a kept original says what was judged, by which keys and
/// terms and when; nobody can verify the signature again from it, and a later
/// judgement needs the caller to present a token again.
pub(crate) struct AuthenticatedCaller {
    caller: Caller,
    original: serde_json::Value,
}
impl AuthenticatedCaller {
    pub(crate) fn caller(&self) -> &Caller {
        &self.caller
    }
    pub(crate) fn original(&self) -> &serde_json::Value {
        &self.original
    }
}

/// The broker must independently resolve the registered active run, its real
/// observer, installed issuer/principal/consumer and current native bindings.
/// Bind/collect use its own native reader; no caller terminal boolean is taken.
/// Missing registry, scope, mount or account verifier refuses BEFORE bytes.
/// Neither an opaque enrollment receipt nor a verified token supplies scope.
#[async_trait]
pub(crate) trait ScopedBroker: Send + Sync {
    async fn apply(
        &self,
        caller: AuthenticatedCaller,
        request: Request,
    ) -> Result<Reply, CacheError>;
}
/// Resolved exclusively by the broker's registered-run/native observer port.
/// Paths and verifier come from trusted broker installation, never from IPC.
/// The native port remains uninstalled; no receipt UUID constructs this value.
pub(crate) struct Scope<V: super::files::PrivateVerifier> {
    pub prepared: super::super::Prepared,
    pub bindings: crate::launch_installation::Bindings,
    pub running: Option<crate::launch_binding::RunningBinding>,
    pub terminal: Option<super::super::Outcome>,
    pub store_root: std::path::PathBuf,
    pub owner: u32,
    pub verifier: V,
    pub retained: Option<super::files::RetainedCache>,
    pub controller_pod_uid: uuid::Uuid,
    pub controller_service_account_uid: uuid::Uuid,
}
#[async_trait]
pub(crate) trait ScopePort<V: super::files::PrivateVerifier>: Send + Sync {
    async fn resolve(&self, caller: &Caller, request: &Request) -> Result<Scope<V>, CacheError>;
}
/// Same one-store kernel, reached through metadata IPC. Each operation opens
/// the private OS lock and reads durable owner state; no in-memory lease table.
pub(crate) struct FileBroker<V: super::files::PrivateVerifier> {
    pub scope: Arc<dyn ScopePort<V>>,
}
#[async_trait]
impl<V: super::files::PrivateVerifier + 'static> ScopedBroker for FileBroker<V> {
    async fn apply(
        &self,
        caller: AuthenticatedCaller,
        request: Request,
    ) -> Result<Reply, CacheError> {
        let caller = caller.caller();
        // The scope port proves a registered run and its native objects. That
        // is not authority to publish, so these are refused before it is asked.
        if request.phase.needs_publication_authority() {
            return Err(CacheError::Unavailable);
        }
        // Nor can it judge a launch's command. Until 68e53553 S4 an Acquire
        // carrying one failed to parse; it is refused here before the scope
        // is asked, never leased as if the command were absent.
        if matches!(
            request.phase,
            Phase::Acquire {
                execution: Some(_),
                ..
            }
        ) {
            return Err(CacheError::Unavailable);
        }
        let scope = self.scope.resolve(caller, &request).await?;
        if scope.prepared.run != request.run.to_string()
            || scope.bindings.credential != request.credential
            || scope.controller_pod_uid != caller.pod_uid
            || scope.controller_service_account_uid != caller.service_account_uid
            || caller.expires_at <= boss_clock_client::wall_now().timestamp()
        {
            return Err(CacheError::InvalidBinding);
        }
        tokio::task::spawn_blocking(move || {
            let mut store =
                super::files::FileStore::open(&scope.store_root, scope.owner, scope.verifier)?;
            match request.phase {
                Phase::Acquire { generation, .. } => {
                    if generation != scope.bindings.storage_generation {
                        return Err(CacheError::InvalidBinding);
                    }
                    // The request names the storage generation it saw; which
                    // login that is, the store alone says.
                    let lease =
                        store.acquire_enrolled(&scope.prepared, &scope.bindings, request.nonce)?;
                    Ok(Reply::LeaseHeld { nonce: lease.nonce })
                }
                phase => {
                    let lease = match store.state()? {
                        super::State::Leased(lease) | super::State::Collected(lease, _) => lease,
                        _ => return Err(CacheError::Conflict),
                    };
                    if lease.run != scope.prepared.run
                        || lease.nonce != request.nonce
                        || lease.installed != store.installed_under(&scope.bindings)?
                    {
                        return Err(CacheError::InvalidBinding);
                    }
                    match phase {
                        Phase::Bind {} => {
                            let running = scope.running.ok_or(CacheError::Unavailable)?;
                            let bound = super::bind(&lease, &running, &mut store)?;
                            Ok(Reply::LeaseHeld { nonce: bound.nonce })
                        }
                        Phase::Collect {} => {
                            let terminal = scope.terminal.ok_or(CacheError::Unavailable)?;
                            let running = scope.running.ok_or(CacheError::Unavailable)?;
                            if lease.binding.as_ref() != Some(&running.identity())
                                || !terminal.workspace_retained
                            {
                                return Err(CacheError::InvalidBinding);
                            }
                            store.attach_retained(scope.retained.ok_or(CacheError::Unavailable)?);
                            let next = super::finish(&lease, &terminal, &mut store)?;
                            Ok(Reply::CollectedUnavailable {
                                nonce: lease.nonce,
                                generation: next.generation,
                            })
                        }
                        Phase::Reconcile {} => {
                            let generation = store.reconcile_collected(&lease)?;
                            Ok(Reply::ReconciledUnavailable {
                                nonce: lease.nonce,
                                generation,
                            })
                        }
                        Phase::Acquire { .. } => Err(CacheError::InvalidBinding),
                        Phase::Publish { .. }
                        | Phase::Acknowledge { .. }
                        | Phase::Recover { .. } => Err(CacheError::Unavailable),
                    }
                }
            }
        })
        .await
        .map_err(|_| CacheError::Unavailable)?
    }
}

pub(crate) struct Authentication {
    pub terms: Terms,
    pub service_account_uid: uuid::Uuid,
    pub keys: Arc<dyn StageKeys>,
}
/// The trusted keys, with each answer the verifier was given kept as public
/// JWKs. It is what the key port said, not the cluster's own HTTP reply, and
/// a refusal's text is replaced by a fixed one.
struct ObservedKeys {
    inner: Arc<dyn StageKeys>,
    reads: std::sync::Mutex<Vec<serde_json::Value>>,
}
impl StageKeys for ObservedKeys {
    fn trusted(&self) -> Result<Vec<TrustedKey>, String> {
        use base64::Engine;
        use rsa::traits::PublicKeyParts;
        let unavailable = || "private broker trusted keys unavailable".to_string();
        let keys = self.inner.trusted().map_err(|_| unavailable())?;
        let number = |n: &rsa::BigUint| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(n.to_bytes_be())
        };
        self.reads
            .lock()
            .map_err(|_| unavailable())?
            .push(serde_json::json!(
                keys.iter()
                    .map(|key| serde_json::json!({"kid":key.kid,"kty":"RSA",
                        "n":number(key.key.n()),"e":number(key.key.e())}))
                    .collect::<Vec<_>>()
            ));
        Ok(keys)
    }
}
pub(crate) struct Context {
    pub authentication: Option<Arc<Authentication>>,
    pub broker: Arc<dyn ScopedBroker>,
}

pub(super) fn authenticate(
    token: &str,
    configured: &Authentication,
    now: i64,
) -> Result<AuthenticatedCaller, CacheError> {
    use base64::Engine;
    // The verifier trims, so a padded token would verify under a fingerprint
    // that is not the issued token's. Refused, as the generation authority
    // refuses one (review 381bee12 F1).
    if token.trim() != token {
        return Err(CacheError::Unavailable);
    }
    let keys = ObservedKeys {
        inner: configured.keys.clone(),
        reads: Default::default(),
    };
    let verified =
        boss_jobs::credentials::broker_stage::verify(token, &configured.terms, &keys, now)
            .map_err(|_| CacheError::Unavailable)?;
    let reads = keys
        .reads
        .into_inner()
        .map_err(|_| CacheError::Unavailable)?;
    let payload = token.split('.').nth(1).ok_or(CacheError::Unavailable)?;
    let claims: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| CacheError::Unavailable)?,
    )
    .map_err(|_| CacheError::Unavailable)?;
    let identity = |value: &serde_json::Value| -> Result<uuid::Uuid, CacheError> {
        value
            .as_str()
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
            .filter(|id| !id.is_nil())
            .ok_or(CacheError::Unavailable)
    };
    let service_account_uid = identity(&claims["kubernetes.io"]["serviceaccount"]["uid"])?;
    if service_account_uid != configured.service_account_uid {
        return Err(CacheError::Unavailable);
    }
    // Copied only after the signature and terms verified above. A name that
    // is present but not a plain string refuses the caller; an absent one is
    // None, which the launch admission refuses on its own.
    let pod_name = claims["kubernetes.io"]["pod"]
        .get("name")
        .map(|name| {
            name.as_str()
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 253
                        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
                })
                .map(str::to_owned)
                .ok_or(CacheError::Unavailable)
        })
        .transpose()?;
    let caller = Caller {
        pod_name,
        service_account_uid,
        pod_uid: identity(&claims["kubernetes.io"]["pod"]["uid"])?,
        expires_at: verified.expires_at,
    };
    let terms = &configured.terms;
    let original = serde_json::json!({"schema":1,
        "workload_token_sha256":crate::launch_controller::hash(token.as_bytes()),
        "authenticated_at":now,
        "terms":{"issuer":terms.issuer,"audience":terms.audience,
            "namespace":terms.namespace,"service_account":terms.service_account},
        "service_account_uid":configured.service_account_uid,
        "trusted_key_reads":reads,
        "caller":{"pod_name":caller.pod_name,"pod_uid":caller.pod_uid,
            "service_account_uid":caller.service_account_uid,"expires_at":caller.expires_at}});
    Ok(AuthenticatedCaller { caller, original })
}

async fn handle(
    State(context): State<Arc<Context>>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let refused = |reason| (StatusCode::FORBIDDEN, axum::Json(Reply::Refused { reason }));
    let Some(authentication) = context.authentication.clone() else {
        return refused(CacheError::Unavailable);
    };
    let values = headers.get_all(HEADER).iter().collect::<Vec<_>>();
    let [header] = values.as_slice() else {
        return refused(CacheError::Unavailable);
    };
    let Ok(token) = header.to_str().map(str::to_owned) else {
        return refused(CacheError::Unavailable);
    };
    let now = boss_clock_client::wall_now().timestamp();
    let caller =
        tokio::task::spawn_blocking(move || authenticate(&token, &authentication, now)).await;
    let Ok(Ok(caller)) = caller else {
        return refused(CacheError::Unavailable);
    };
    if body.len() > LIMIT {
        return refused(CacheError::InvalidBinding);
    }
    // Deserializer errors may quote a private unknown field. Never expose them.
    let Ok(request) = serde_json::from_slice::<Request>(&body) else {
        return refused(CacheError::InvalidBinding);
    };
    if request.schema != 1
        || request.run.is_nil()
        || request.nonce.is_nil()
        || !crate::launch_job::is_name(&request.credential)
        || !request.phase.well_formed(request.run, request.nonce)
    {
        return refused(CacheError::InvalidBinding);
    }
    match context.broker.apply(caller, request).await {
        Ok(reply) => (StatusCode::OK, axum::Json(reply)),
        Err(reason) => refused(reason),
    }
}

/// Source router only. No listener or manifest mounts it; unconfigured is
/// always a refusal, unlike the older runner-stage door's compatibility mode.
pub(crate) fn router(context: Context) -> axum::Router {
    axum::Router::new()
        .route("/private/managed-cache", post(handle))
        .layer(axum::extract::DefaultBodyLimit::max(LIMIT))
        .with_state(Arc::new(context))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::Engine;
    use rsa::signature::{SignatureEncoding, Signer};
    struct Keys(rsa::RsaPublicKey);
    impl StageKeys for Keys {
        fn trusted(&self) -> Result<Vec<TrustedKey>, String> {
            Ok(vec![TrustedKey {
                kid: "fixture".into(),
                key: self.0.clone(),
            }])
        }
    }
    /// One key for every `signed` caller: making one takes seconds.
    static SIGNER: std::sync::LazyLock<rsa::RsaPrivateKey> = std::sync::LazyLock::new(|| {
        rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap()
    });
    /// The keys that trust what `signed_claims` signs.
    pub(crate) fn trusted() -> Arc<dyn StageKeys> {
        Arc::new(Keys(SIGNER.to_public_key()))
    }
    pub(crate) fn signed_claims(claims: &serde_json::Value) -> String {
        sign(&SIGNER, claims)
    }
    fn sign(key: &rsa::RsaPrivateKey, claims: &serde_json::Value) -> String {
        let encode = |raw: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let body = format!(
            "{}.{}",
            encode(br#"{"alg":"RS256","kid":"fixture"}"#),
            encode(&serde_json::to_vec(claims).unwrap())
        );
        let signature =
            rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(key.clone()).sign(body.as_bytes());
        format!("{body}.{}", encode(&signature.to_vec()))
    }
    /// `caller` as a real token says it: signed, then authenticated by the
    /// production door while the token was valid. There is no other way to
    /// an `AuthenticatedCaller`, in a test either.
    pub(crate) fn signed(caller: &Caller) -> AuthenticatedCaller {
        signed_with_token(caller).0
    }
    pub(crate) fn signed_with_token(caller: &Caller) -> (AuthenticatedCaller, String) {
        let terms = Terms {
            issuer: "https://fixture.invalid".into(),
            audience: "private-cache-fixture".into(),
            namespace: "boss-dev".into(),
            service_account: "dev-session".into(),
        };
        let issued = caller.expires_at - 60;
        let mut claims = serde_json::json!({"iss":terms.issuer,"aud":[terms.audience],
            "sub":"system:serviceaccount:boss-dev:dev-session","iat":issued,"exp":caller.expires_at,
            "kubernetes.io":{"namespace":terms.namespace,
                "serviceaccount":{"name":terms.service_account,"uid":caller.service_account_uid},
                "pod":{"uid":caller.pod_uid}}});
        if let Some(name) = &caller.pod_name {
            claims["kubernetes.io"]["pod"]["name"] = serde_json::json!(name);
        }
        let token = sign(&SIGNER, &claims);
        let configured = Authentication {
            terms,
            service_account_uid: caller.service_account_uid,
            keys: Arc::new(Keys(SIGNER.to_public_key())),
        };
        (authenticate(&token, &configured, issued).unwrap(), token)
    }
    fn fixture() -> (Authentication, String, uuid::Uuid) {
        fixture_with_pod_name(Some(serde_json::json!("signed-controller")))
    }
    /// A token whose pod claim carries `name` as given, or no name at all.
    fn fixture_with_pod_name(
        name: Option<serde_json::Value>,
    ) -> (Authentication, String, uuid::Uuid) {
        let key = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let uid = uuid::Uuid::new_v4();
        let pod = uuid::Uuid::new_v4();
        let terms = Terms {
            issuer: "https://fixture.invalid".into(),
            audience: "private-cache-fixture".into(),
            namespace: "fixture-namespace".into(),
            service_account: "fixture-controller".into(),
        };
        let now = chrono::Utc::now().timestamp();
        let mut claims = serde_json::json!({"iss":terms.issuer,"aud":[terms.audience],
            "sub":"system:serviceaccount:fixture-namespace:fixture-controller", "iat":now,"exp":now+60,
            "kubernetes.io":{"namespace":terms.namespace,"serviceaccount":{"name":terms.service_account,"uid":uid},"pod":{"uid":pod}}});
        if let Some(name) = name {
            claims["kubernetes.io"]["pod"]["name"] = name;
        }
        let token = sign(&key, &claims);
        (
            Authentication {
                terms,
                service_account_uid: uid,
                keys: Arc::new(Keys(key.to_public_key())),
            },
            token,
            pod,
        )
    }
    #[test]
    fn an_authenticated_scoped_metadata_request_has_a_broker_ipc_adapter() {
        let (configured, token, pod) = fixture();
        let proof = authenticate(&token, &configured, chrono::Utc::now().timestamp()).unwrap();
        let caller = proof.caller();
        assert_eq!(caller.pod_uid, pod);
        assert_eq!(caller.service_account_uid, configured.service_account_uid);
        assert!(caller.expires_at > chrono::Utc::now().timestamp());
    }
    /// 68e53553 S4: the original of a judgement names the token by its
    /// SHA-256, the keys and terms it was judged by and when, and holds no
    /// part of the token that could be presented again (David, 2026-12-16).
    #[test]
    fn a_signed_callers_original_names_its_token_and_never_holds_it() {
        let (configured, token, pod) = fixture();
        let now = chrono::Utc::now().timestamp();
        let proof = authenticate(&token, &configured, now).unwrap();
        let original = proof.original();
        let public = configured.keys.trusted().unwrap().remove(0).key;
        let number = |n: &rsa::BigUint| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(n.to_bytes_be())
        };
        use rsa::traits::PublicKeyParts;
        assert_eq!(
            original,
            &serde_json::json!({"schema":1,
                "workload_token_sha256":crate::launch_controller::hash(token.as_bytes()),
                "authenticated_at":now,
                "terms":{"issuer":"https://fixture.invalid","audience":"private-cache-fixture",
                    "namespace":"fixture-namespace","service_account":"fixture-controller"},
                "service_account_uid":configured.service_account_uid,
                "trusted_key_reads":[[{"kid":"fixture","kty":"RSA",
                    "n":number(public.n()),"e":number(public.e())}]],
                "caller":{"pod_name":"signed-controller","pod_uid":pod,
                    "service_account_uid":configured.service_account_uid,
                    "expires_at":proof.caller().expires_at}})
        );
        let written = original.to_string();
        for part in token.split('.') {
            assert!(!written.contains(part), "a part of the token was kept");
        }
        // The verifier trims, so each of these would verify under another
        // fingerprint than the issued token's.
        for padded in [format!(" {token}"), format!("{token}\n")] {
            assert!(authenticate(&padded, &configured, now).is_err());
        }
    }
    /// The launch admission reads the caller's Pod by this name (68e53553
    /// S4), so it is taken from the verified token or not at all.
    #[test]
    fn a_signed_pod_name_is_copied_only_when_it_is_a_plain_name() {
        let now = chrono::Utc::now().timestamp();
        let (configured, token, _) = fixture();
        let proof = authenticate(&token, &configured, now).unwrap();
        assert_eq!(
            proof.caller().pod_name.as_deref(),
            Some("signed-controller")
        );
        let (configured, token, pod) = fixture_with_pod_name(None);
        let proof = authenticate(&token, &configured, now).unwrap();
        assert_eq!(
            (&proof.caller().pod_name, proof.caller().pod_uid),
            (&None, pod),
            "an absent name is None, never invented"
        );
        for name in [
            serde_json::json!(""),
            serde_json::json!("two words"),
            serde_json::json!("line\nbreak"),
            serde_json::json!("x".repeat(254)),
            serde_json::json!(7),
            serde_json::Value::Null,
        ] {
            let (configured, token, _) = fixture_with_pod_name(Some(name.clone()));
            assert!(
                authenticate(&token, &configured, now).is_err(),
                "signed pod name {name} was accepted"
            );
        }
    }
    #[test]
    fn forged_wrong_uid_wrong_audience_and_expired_workload_tokens_refuse() {
        let (mut configured, token, _) = fixture();
        let now = chrono::Utc::now().timestamp();
        assert!(authenticate("synthetic-private-material", &configured, now).is_err());
        assert!(authenticate(&token, &configured, now + 600).is_err());
        configured.service_account_uid = uuid::Uuid::new_v4();
        assert!(authenticate(&token, &configured, now).is_err());
        let (mut configured, token, _) = fixture();
        configured.terms.audience = "wrong".into();
        assert!(authenticate(&token, &configured, now).is_err());
    }
    struct RefusingBroker;
    #[async_trait]
    impl ScopedBroker for RefusingBroker {
        async fn apply(&self, _: AuthenticatedCaller, _: Request) -> Result<Reply, CacheError> {
            Err(CacheError::InvalidBinding)
        }
    }
    #[tokio::test]
    async fn uninstalled_router_refuses_at_the_http_boundary() {
        use tower::ServiceExt;
        let service = router(Context {
            authentication: None,
            broker: Arc::new(RefusingBroker),
        });
        let response = service
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/private/managed-cache")
                    .body(axum::body::Body::from("synthetic private body"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), LIMIT)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"kind":"Refused","reason":"Unavailable"})
        );
    }
    #[tokio::test]
    async fn authenticated_membership_never_supplies_run_scope_and_diagnostics_are_fixed() {
        let (authentication, token, _) = fixture();
        let context = Arc::new(Context {
            authentication: Some(Arc::new(authentication)),
            broker: Arc::new(RefusingBroker),
        });
        let body = serde_json::to_vec(&Request {
            schema: 1,
            run: uuid::Uuid::new_v4(),
            credential: "fixture-login".into(),
            nonce: uuid::Uuid::new_v4(),
            phase: Phase::Bind {},
        })
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(HEADER, token.parse().unwrap());
        let response = handle(
            State(context.clone()),
            headers.clone(),
            Bytes::from(body.clone()),
        )
        .await
        .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = axum::body::to_bytes(response.into_body(), LIMIT)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"kind":"Refused","reason":"InvalidBinding"})
        );
        let mut private = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        private["synthetic-private-unknown-field"] = serde_json::json!("synthetic-private-value");
        let response = handle(
            State(context.clone()),
            headers.clone(),
            Bytes::from(serde_json::to_vec(&private).unwrap()),
        )
        .await
        .into_response();
        let bytes = axum::body::to_bytes(response.into_body(), LIMIT)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-private"));
        headers.append(HEADER, token.parse().unwrap());
        assert_eq!(
            handle(State(context), headers, Bytes::from(body))
                .await
                .into_response()
                .status(),
            StatusCode::FORBIDDEN
        );
        let unavailable = Arc::new(Context {
            authentication: None,
            broker: Arc::new(RefusingBroker),
        });
        assert_eq!(
            handle(State(unavailable), HeaderMap::new(), Bytes::new())
                .await
                .into_response()
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    struct ScopeVerifier;
    impl super::super::files::PrivateVerifier for ScopeVerifier {
        fn verify(&mut self, bytes: &[u8], principal: &str) -> Result<Vec<u8>, CacheError> {
            if bytes == b"synthetic private cache" && principal == "authorized-fixture-principal" {
                Ok(bytes.to_vec())
            } else {
                Err(CacheError::InvalidBinding)
            }
        }
    }
    struct FixtureScope {
        root: std::path::PathBuf,
        pod: uuid::Uuid,
        account: uuid::Uuid,
    }
    #[async_trait]
    impl ScopePort<ScopeVerifier> for FixtureScope {
        async fn resolve(
            &self,
            _: &Caller,
            _: &Request,
        ) -> Result<Scope<ScopeVerifier>, CacheError> {
            let (prepared, bindings, running, _) = super::super::tests::fixture();
            Ok(Scope {
                prepared,
                bindings,
                running: Some(running),
                terminal: None,
                store_root: self.root.clone(),
                owner: rustix::process::geteuid().as_raw(),
                verifier: ScopeVerifier,
                retained: None,
                controller_pod_uid: self.pod,
                controller_service_account_uid: self.account,
            })
        }
    }
    #[tokio::test]
    async fn file_broker_checks_scope_before_files_and_preserves_one_durable_owner() {
        use std::os::unix::fs::PermissionsExt;
        let root = boss_testing::scratch_dir("managed-ipc-store");
        // mode-bits-ok: private broker fixture directory, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (prepared, bindings, _, _) = super::super::tests::fixture();
        plant(&root, &bindings);
        let pod = uuid::Uuid::new_v4();
        let account = uuid::Uuid::new_v4();
        let broker = FileBroker {
            scope: Arc::new(FixtureScope { root, pod, account }),
        };
        let caller = || Caller {
            pod_name: None,
            pod_uid: pod,
            service_account_uid: account,
            expires_at: chrono::Utc::now().timestamp() + 60,
        };
        let request = Request {
            schema: 1,
            run: uuid::Uuid::parse_str(&prepared.run).unwrap(),
            credential: bindings.credential.clone(),
            nonce: uuid::Uuid::new_v4(),
            phase: Phase::Acquire {
                generation: bindings.storage_generation.clone(),
                execution: None,
            },
        };
        let mut foreign = caller();
        foreign.pod_uid = uuid::Uuid::new_v4();
        assert!(
            broker
                .apply(signed(&foreign), request.clone())
                .await
                .is_err()
        );
        let mut foreign_account = caller();
        foreign_account.service_account_uid = uuid::Uuid::new_v4();
        assert!(
            broker
                .apply(signed(&foreign_account), request.clone())
                .await
                .is_err()
        );
        assert!(
            matches!(broker.apply(signed(&caller()), request.clone()).await.unwrap(), Reply::LeaseHeld{nonce} if nonce==request.nonce)
        );
        let mut competing = request.clone();
        competing.nonce = uuid::Uuid::new_v4();
        assert!(broker.apply(signed(&caller()), competing).await.is_err());
        let mut bound = request;
        bound.phase = Phase::Bind {};
        assert!(matches!(
            broker
                .apply(signed(&caller()), bound.clone())
                .await
                .unwrap(),
            Reply::LeaseHeld { .. }
        ));
        bound.phase = Phase::Collect {};
        assert!(
            broker.apply(signed(&caller()), bound).await.is_err(),
            "no native terminal/mount proof is not collection"
        );
    }
    /// Until 68e53553 S4 an Acquire naming an execution did not parse. It
    /// parses now, and this broker, which cannot judge one, refuses it before
    /// its scope is asked or a file changes. The same Acquire without one is
    /// still leased, so the refusal is the command's own.
    #[tokio::test]
    async fn the_metadata_broker_refuses_a_launch_command_it_cannot_judge() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(FixtureScope, AtomicUsize);
        #[async_trait]
        impl ScopePort<ScopeVerifier> for Counting {
            async fn resolve(
                &self,
                caller: &Caller,
                request: &Request,
            ) -> Result<Scope<ScopeVerifier>, CacheError> {
                self.1.fetch_add(1, Ordering::SeqCst);
                self.0.resolve(caller, request).await
            }
        }
        let (prepared, bindings, _, _) = super::super::tests::fixture();
        let root = private_fixture("managed-ipc-execution", &[]);
        plant(&root, &bindings);
        let (authentication, token, pod) = fixture();
        let scope = Arc::new(Counting(
            FixtureScope {
                root: root.clone(),
                pod,
                account: authentication.service_account_uid,
            },
            AtomicUsize::new(0),
        ));
        let context = Arc::new(Context {
            authentication: Some(Arc::new(authentication)),
            broker: Arc::new(FileBroker {
                scope: scope.clone(),
            }),
        });
        let nonce = uuid::Uuid::new_v4();
        let acquire = |execution: Option<serde_json::Value>| {
            let mut phase =
                serde_json::json!({"kind":"Acquire","generation":bindings.storage_generation});
            if let Some(execution) = execution {
                phase["execution"] = execution;
            }
            serde_json::to_vec(&serde_json::json!({"schema":1,"run":prepared.run,
                "credential":bindings.credential,"nonce":nonce,"phase":phase}))
            .unwrap()
        };
        let execution = serde_json::json!({"bound_seconds":60,"grace_seconds":0,
            "snapshot":prepared.snapshot,"prompt_sha256":"a".repeat(64),
            "argv":[bindings.binary, "exec", "-"]});
        let before = contents(&root);
        // The second is the first replayed.
        for _ in 0..2 {
            let (status, reply, _) = send(&context, &token, acquire(Some(execution.clone()))).await;
            assert_eq!(
                (status, reply),
                (
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"kind":"Refused","reason":"Unavailable"})
                ),
                "a message that fails to parse answers InvalidBinding; this must be the broker's refusal"
            );
            assert_eq!(contents(&root), before, "a refused launch command wrote");
        }
        assert_eq!(
            scope.1.load(Ordering::SeqCst),
            0,
            "the metadata scope was asked about a launch command"
        );
        // Control: the same caller, scope and store lease the older message.
        let (status, reply, _) = send(&context, &token, acquire(None)).await;
        assert_eq!(
            (status, reply),
            (
                StatusCode::OK,
                serde_json::json!({"kind":"LeaseHeld","nonce":nonce})
            )
        );
        assert_eq!(scope.1.load(Ordering::SeqCst), 1);
    }
    /// Review 0a90b3ca A5: an Acquire with no command was written with
    /// `"execution":null`, a key a build from before the command existed
    /// refuses. It is now written exactly as those builds write it.
    #[test]
    fn an_acquire_without_a_command_is_written_as_older_builds_write_it() {
        let phase = Phase::Acquire {
            generation: "one".into(),
            execution: None,
        };
        let written = serde_json::to_value(&phase).unwrap();
        assert_eq!(
            written,
            serde_json::json!({"kind":"Acquire","generation":"one"})
        );
        assert!(matches!(
            serde_json::from_value(written).unwrap(),
            Phase::Acquire {
                execution: None,
                ..
            }
        ));
    }
    /// Review 0a90b3ca A6: `deny_unknown_fields` does not reach a unit
    /// variant, so a Bind that named a command was read as a bare Bind and
    /// the command dropped in silence. A command a phase cannot carry is
    /// refused before any broker sees it.
    #[tokio::test]
    async fn a_phase_that_takes_nothing_refuses_anything_it_is_sent() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Arrivals(AtomicUsize);
        #[async_trait]
        impl ScopedBroker for Arrivals {
            async fn apply(&self, _: AuthenticatedCaller, _: Request) -> Result<Reply, CacheError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(CacheError::Conflict)
            }
        }
        let (authentication, token, _) = fixture();
        let broker = Arc::new(Arrivals(AtomicUsize::new(0)));
        let context = Arc::new(Context {
            authentication: Some(Arc::new(authentication)),
            broker: broker.clone(),
        });
        let message = |phase: serde_json::Value| {
            serde_json::json!({"schema":1,"run":uuid::Uuid::from_u128(1),
                "credential":"fixture-login","nonce":uuid::Uuid::from_u128(2),"phase":phase})
            .to_string()
            .into_bytes()
        };
        for (at, kind) in ["Bind", "Collect", "Reconcile"].into_iter().enumerate() {
            let bare = serde_json::json!({ "kind": kind });
            let (_, reply, _) = send(&context, &token, message(bare.clone())).await;
            assert_eq!(reply["reason"], "Conflict", "the control never arrived");
            for field in ["execution", "group", "generation"] {
                let mut phase = bare.clone();
                phase[field] = serde_json::json!("synthetic-private-value");
                let (status, reply, text) = send(&context, &token, message(phase)).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(reply["reason"], "InvalidBinding", "{kind} took {field}");
                assert!(!text.contains("synthetic-private"), "{kind} {field}");
            }
            assert_eq!(broker.0.load(Ordering::SeqCst), at + 1, "{kind}");
        }
    }
    /// A scope this broker would answer, so a refusal is the command's own.
    struct CollectedScope {
        store: std::path::PathBuf,
        cache: std::path::PathBuf,
        lease: super::super::Lease,
        pod: uuid::Uuid,
        account: uuid::Uuid,
        resolved: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl ScopePort<ScopeVerifier> for CollectedScope {
        async fn resolve(
            &self,
            _: &Caller,
            _: &Request,
        ) -> Result<Scope<ScopeVerifier>, CacheError> {
            self.resolved
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (prepared, bindings, running, _) = super::super::tests::fixture();
            let owner = rustix::process::geteuid().as_raw();
            let terminal = exited();
            let retained = super::super::files::RetainedCache::open(
                &self.cache,
                owner,
                &self.lease,
                &running,
                &terminal,
            )?;
            Ok(Scope {
                prepared,
                bindings,
                running: Some(running),
                terminal: Some(terminal),
                store_root: self.store.clone(),
                owner,
                verifier: ScopeVerifier,
                retained: Some(retained),
                controller_pod_uid: self.pod,
                controller_service_account_uid: self.account,
            })
        }
    }
    fn exited() -> super::super::super::Outcome {
        super::super::super::Outcome {
            ending: "native_exited".into(),
            job_uid: Some("job-uid".into()),
            stop_observed: true,
            evidence_complete: true,
            workspace_retained: true,
            observations: vec![],
        }
    }
    fn private_fixture(name: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let root = boss_testing::scratch_dir(name);
        // mode-bits-ok: private broker fixture directory, never an executable file
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (name, bytes) in files {
            std::fs::write(root.join(name), bytes).unwrap();
            std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        root
    }
    fn plant(root: &std::path::Path, bindings: &crate::launch_installation::Bindings) {
        let owner = rustix::process::geteuid().as_raw();
        super::super::files::FileStore::open(root, owner, ScopeVerifier)
            .unwrap()
            .plant(bindings, b"synthetic private cache");
    }
    fn contents(root: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect()
    }
    /// One message through the production router, authentication included.
    async fn send(
        context: &Arc<Context>,
        token: &str,
        body: Vec<u8>,
    ) -> (StatusCode, serde_json::Value, String) {
        use tower::ServiceExt;
        let response = router(Context {
            authentication: context.authentication.clone(),
            broker: context.broker.clone(),
        })
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/private/managed-cache")
                .header(HEADER, token)
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), LIMIT)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or_default(),
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    /// Backlog 4a80270d: bindings do not say which login a lease is of. Here
    /// the same login was enrolled again under the same bindings, so every
    /// phase refuses the lease of the first enrollment, and a state that
    /// still names the first leases nothing.
    #[tokio::test]
    async fn a_lease_of_another_enrollment_is_refused_at_every_phase() {
        let (prepared, bindings, running, _) = super::super::tests::fixture();
        let owner = rustix::process::geteuid().as_raw();
        let cache = private_fixture(
            "managed-ipc-other-retained",
            &[("auth.json", b"synthetic private cache")],
        );
        let store = private_fixture("managed-ipc-other-enrollment", &[]);
        plant(&store, &bindings);
        let ready = std::fs::read(store.join("state.json")).unwrap();
        let mut files = super::super::files::FileStore::open(&store, owner, ScopeVerifier).unwrap();
        let nonce = uuid::Uuid::new_v4();
        let lease = files.acquire_enrolled(&prepared, &bindings, nonce).unwrap();
        let lease = super::super::bind(&lease, &running, &mut files).unwrap();
        drop(files);
        let again = private_fixture("managed-ipc-enrolled-again", &[]);
        plant(&again, &bindings);
        for (name, bytes) in contents(&again) {
            if matches!(name.as_str(), "state.json" | "lease.lock") {
                continue;
            }
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(store.join(&name), bytes).unwrap();
            // mode-bits-ok: private broker fixture file, never an executable file
            std::fs::set_permissions(store.join(&name), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
        let (authentication, token, pod) = fixture();
        let context = Arc::new(Context {
            broker: Arc::new(FileBroker {
                scope: Arc::new(CollectedScope {
                    store: store.clone(),
                    cache,
                    lease,
                    pod,
                    account: authentication.service_account_uid,
                    resolved: Default::default(),
                }),
            }),
            authentication: Some(Arc::new(authentication)),
        });
        let refused = async |phase: serde_json::Value, reason: &str| {
            let before = contents(&store);
            let body = serde_json::to_vec(&serde_json::json!({"schema":1,"run":prepared.run,
                "credential":bindings.credential,"nonce":nonce,"phase":phase}))
            .unwrap();
            let (status, reply, _) = send(&context, &token, body).await;
            assert_eq!(
                (status, reply),
                (
                    StatusCode::FORBIDDEN,
                    serde_json::json!({"kind":"Refused","reason":reason})
                ),
                "{phase}"
            );
            assert_eq!(contents(&store), before, "{phase} wrote");
        };
        for kind in ["Bind", "Collect", "Reconcile"] {
            refused(serde_json::json!({"kind":kind}), "InvalidBinding").await;
        }
        std::fs::write(store.join("state.json"), ready).unwrap();
        let acquire =
            serde_json::json!({"kind":"Acquire","generation":bindings.storage_generation});
        refused(acquire, "Conflict").await;
    }

    /// The caller, the scope and the receipt are all genuine here, and the
    /// store holds exactly what Publish and Acknowledge would act on.
    #[tokio::test]
    async fn publication_commands_cannot_get_authority_from_the_legacy_metadata_scope() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (prepared, bindings, running, _) = super::super::tests::fixture();
        let owner = rustix::process::geteuid().as_raw();
        let cache = private_fixture(
            "managed-ipc-retained",
            &[("auth.json", b"synthetic private cache")],
        );
        let store = private_fixture("managed-ipc-collected", &[]);
        plant(&store, &bindings);
        let open = || super::super::files::FileStore::open(&store, owner, ScopeVerifier).unwrap();
        let mut files = open();
        let nonce = uuid::Uuid::new_v4();
        let lease = files.acquire_enrolled(&prepared, &bindings, nonce).unwrap();
        let lease = super::super::bind(&lease, &running, &mut files).unwrap();
        drop(files);

        let (authentication, token, pod) = fixture();
        let scope = Arc::new(CollectedScope {
            store: store.clone(),
            cache,
            lease: lease.clone(),
            pod,
            account: authentication.service_account_uid,
            resolved: AtomicUsize::new(0),
        });
        let context = Arc::new(Context {
            authentication: Some(Arc::new(authentication)),
            broker: Arc::new(FileBroker {
                scope: scope.clone(),
            }),
        });
        let message = |phase: serde_json::Value| {
            serde_json::to_vec(&serde_json::json!({"schema":1,"run":prepared.run,
                "credential":bindings.credential,"nonce":nonce,"phase":phase}))
            .unwrap()
        };

        // Control: this caller and scope get the older commands answered.
        for (kind, answer) in [
            ("Collect", "CollectedUnavailable"),
            ("Reconcile", "ReconciledUnavailable"),
        ] {
            let body = message(serde_json::json!({"kind":kind}));
            let (status, reply, _) = send(&context, &token, body).await;
            assert_eq!(status, StatusCode::OK, "{kind}");
            assert_eq!(
                reply,
                serde_json::json!({"kind":answer,"nonce":nonce,"generation":nonce.to_string()})
            );
        }
        assert_eq!(scope.resolved.load(Ordering::SeqCst), 2);

        let group = uuid::Uuid::new_v4();
        let refused = serde_json::json!({"kind":"Refused","reason":"Unavailable"});
        let publish = message(serde_json::json!({"kind":"Publish","group":group}));
        let collected = contents(&store);
        // The second is the first replayed.
        for _ in 0..2 {
            let (status, reply, _) = send(&context, &token, publish.clone()).await;
            assert_eq!((status, &reply), (StatusCode::FORBIDDEN, &refused));
            assert_eq!(contents(&store), collected, "a refused Publish wrote");
        }

        let mut files = open();
        let receipt = files.publish(&lease).unwrap();
        drop(files);
        let acknowledge = message(
            serde_json::json!({"kind":"Acknowledge","group":group,"receipt":receipt.clone()}),
        );
        let published = contents(&store);
        assert_ne!(published, collected);
        let recover = message(serde_json::json!({"kind":"Recover","group":group}));
        for body in [&acknowledge, &acknowledge, &publish, &recover, &recover] {
            let (status, reply, _) = send(&context, &token, body.clone()).await;
            assert_eq!((status, &reply), (StatusCode::FORBIDDEN, &refused));
            assert_eq!(contents(&store), published, "a refused command wrote");
        }
        assert_eq!(
            scope.resolved.load(Ordering::SeqCst),
            2,
            "a publication command asked the metadata scope for authority"
        );
        let mut files = open();
        assert!(matches!(
            files.state().unwrap(),
            super::super::State::Collected(held, _) if held == lease
        ));
        assert_eq!(files.publish(&lease).unwrap(), receipt);
    }

    #[tokio::test]
    async fn a_malformed_or_borrowed_publication_command_never_reaches_a_broker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountingBroker(AtomicUsize);
        #[async_trait]
        impl ScopedBroker for CountingBroker {
            async fn apply(&self, _: AuthenticatedCaller, _: Request) -> Result<Reply, CacheError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(CacheError::Conflict)
            }
        }
        let (authentication, token, _) = fixture();
        let broker = Arc::new(CountingBroker(AtomicUsize::new(0)));
        let context = Arc::new(Context {
            authentication: Some(Arc::new(authentication)),
            broker: broker.clone(),
        });
        let nonce = uuid::Uuid::new_v4();
        let run = uuid::Uuid::new_v4();
        let group = uuid::Uuid::new_v4();
        let message = |phase: serde_json::Value| {
            serde_json::json!({"schema":1,"run":run,"credential":"fixture-login",
                "nonce":nonce,"phase":phase})
        };
        let publish = message(serde_json::json!({"kind":"Publish","group":group}));
        let acknowledge = message(serde_json::json!({"kind":"Acknowledge","group":group,
            "receipt":{"schema":1,"run":run,"nonce":nonce,"previous_generation":"installed-one",
                "generation":nonce,"intent_sha256":"a".repeat(64),"effect_sha256":"b".repeat(64)}}));
        let recover = message(serde_json::json!({"kind":"Recover","group":group}));
        for good in [&publish, &acknowledge, &recover] {
            let (status, reply, _) = send(&context, &token, good.to_string().into()).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(reply["reason"], "Conflict", "the control never arrived");
        }
        assert_eq!(broker.0.load(Ordering::SeqCst), 3);

        let foreign = uuid::Uuid::new_v4();
        let secret = "synthetic-private-value";
        let mut bad = Vec::new();
        for (base, field, value) in [
            (
                &publish,
                "/phase/group",
                serde_json::json!(uuid::Uuid::nil()),
            ),
            (&publish, "/phase/group", serde_json::json!(secret)),
            (&publish, "/phase/group", serde_json::Value::Null),
            (&publish, "/phase/kind", serde_json::json!("Select")),
            (&publish, "/phase/kind", serde_json::json!("Acknowledge")),
            (&publish, "/schema", serde_json::json!(2)),
            (
                &recover,
                "/phase/group",
                serde_json::json!(uuid::Uuid::nil()),
            ),
            (&recover, "/phase/group", serde_json::Value::Null),
            (&acknowledge, "/phase/kind", serde_json::json!("Publish")),
            (
                &acknowledge,
                "/phase/group",
                serde_json::json!(uuid::Uuid::nil()),
            ),
            (&acknowledge, "/phase/receipt", serde_json::json!(secret)),
            (&acknowledge, "/phase/receipt/schema", serde_json::json!(2)),
            (
                &acknowledge,
                "/phase/receipt/run",
                serde_json::json!(foreign),
            ),
            (
                &acknowledge,
                "/phase/receipt/nonce",
                serde_json::json!(foreign),
            ),
            (
                &acknowledge,
                "/phase/receipt/generation",
                serde_json::json!(foreign),
            ),
            (
                &acknowledge,
                "/phase/receipt/previous_generation",
                serde_json::json!(" "),
            ),
            (
                &acknowledge,
                "/phase/receipt/previous_generation",
                serde_json::json!(nonce),
            ),
            (
                &acknowledge,
                "/phase/receipt/intent_sha256",
                serde_json::json!(secret),
            ),
            (
                &acknowledge,
                "/phase/receipt/effect_sha256",
                serde_json::json!("B".repeat(64)),
            ),
            // Another command's receipt is not this one's, whoever sends it.
            (&acknowledge, "/run", serde_json::json!(foreign)),
            (&acknowledge, "/nonce", serde_json::json!(foreign)),
        ] {
            let mut message = base.clone();
            *message.pointer_mut(field).unwrap() = value;
            bad.push((field.to_owned(), message.to_string()));
        }
        // No field lets a caller nominate what the owning broker must derive.
        for field in ["principal", "store_root", "ready", "scope", "lease"] {
            for (base, inside) in [
                (&publish, "/phase"),
                (&acknowledge, "/phase"),
                (&acknowledge, "/phase/receipt"),
            ] {
                let mut message = base.clone();
                message.pointer_mut(inside).unwrap()[field] = serde_json::json!(secret);
                bad.push((format!("{inside}/{field}"), message.to_string()));
            }
        }
        let twice = publish
            .to_string()
            .replace("\"kind\"", &format!("\"group\":\"{foreign}\",\"kind\""));
        assert_ne!(twice, publish.to_string());
        bad.push(("a repeated group".into(), twice));
        bad.push(("cut short".into(), publish.to_string()[1..].into()));
        for (case, body) in bad {
            let (status, reply, text) = send(&context, &token, body.into()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{case}");
            assert_eq!(
                reply,
                serde_json::json!({"kind":"Refused","reason":"InvalidBinding"}),
                "{case}"
            );
            assert!(!text.contains("synthetic-private"), "{case}");
        }

        // Otherwise well-formed, and past the bound: the router's own limit
        // refuses it, and the handler does too where no router stands before it.
        let mut oversized = publish.to_string().into_bytes();
        oversized.resize(LIMIT + 1, b' ');
        let (status, _, _) = send(&context, &token, oversized.clone()).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        let mut headers = HeaderMap::new();
        headers.insert(HEADER, token.parse().unwrap());
        let direct = handle(State(context.clone()), headers, Bytes::from(oversized))
            .await
            .into_response();
        assert_eq!(direct.status(), StatusCode::FORBIDDEN);
        let (status, reply, _) =
            send(&context, "unsigned", acknowledge.to_string().into_bytes()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(reply["reason"], "Unavailable");
        assert_eq!(
            broker.0.load(Ordering::SeqCst),
            3,
            "a refused message reached the broker"
        );
    }
}
