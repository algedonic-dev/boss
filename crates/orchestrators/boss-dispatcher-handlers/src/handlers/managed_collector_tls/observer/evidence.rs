//! Protected ports carry whole originals. Nothing installs or grants these readers.
use super::*;
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
#[path = "retirement.rs"]
mod retirement;

/// The most of a native body capture keeps. A retained reply read back from
/// disk is held to the same bound, so a file can never hand a reader more
/// than the capture that wrote it could have kept (68e53553).
pub(crate) const NATIVE_BODY_LIMIT: usize = 128 * 1024;

/// The most of a native reply's header list a capture keeps, measured as
/// the JSON the retained record holds it in. A header byte is written as a
/// decimal number, up to four characters, so the headers, not the body,
/// decided whether a reply fit its store: a full body plus about 21 KB of
/// header values made a record its own reader refused (review ce0c9155 B1,
/// 68e53553). With this bound and the body's, the largest reply a capture
/// keeps fits RETAINED_RECORD_LIMIT; a test pins that sum.
pub(crate) const NATIVE_HEADERS_LIMIT: usize = 64 * 1024;

/// The most a retained observation file may hold when the protected store
/// reads it back.
pub(crate) const RETAINED_RECORD_LIMIT: usize = 256 * 1024;

#[derive(Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
pub enum Target {
    Secret,
    BrokerPod(String),
    PublicTrust,
    CollectorJob(String),
    CollectorPod(String),
    /// A launch group's compute Job and its workspace claim, the two objects
    /// the CREATE journal may POST (68e53553 S4). Each names the object the
    /// fixed run label derives; a reply naming another is never its creation.
    ComputeJob(String),
    Workspace(String),
    /// The Pods the Job with this uid controls, read by the label its
    /// controller sets (68e53553 S4). A Job's uid is never used again, so
    /// a Job made again under the same name answers for none of them.
    ComputePods(String),
}

/// Private evidence: deliberately no value-bearing Debug implementation.
/// It reads back (68e53553) because the native mutation journal judges a
/// swap from the reply it retained, never from a verdict written beside it;
/// an unknown field, an oversize body or oversize headers refuse rather
/// than read.
///
/// `status` and `error` must be present, null or not: serde reads an absent
/// Option key as None, so a kept 200 whose `error` key was lost read back as
/// a clean reply although its body may have been cut short (review 0ca84c28
/// A2). The writer always writes both keys.
#[derive(Clone, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeReply {
    pub target: Target,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    pub status: Option<u16>,
    #[serde(deserialize_with = "headers_within_bound")]
    pub headers: Vec<(String, Vec<u8>)>,
    #[serde(
        serialize_with = "bytes_base64",
        deserialize_with = "bytes_from_base64"
    )]
    pub body: Vec<u8>,
    #[serde(deserialize_with = "serde::Deserialize::deserialize")]
    pub error: Option<String>,
}
impl NativeReply {
    /// The object a reply carries, only from a whole 200 for `target` whose
    /// body parses. Status and error alone are never the verdict: a 200
    /// closed early reads with no error (review ce0c9155 B3, 68e53553).
    pub(crate) fn object_for(&self, target: &Target) -> Result<Value, Refused> {
        if &self.target != target {
            return Err(Refused);
        }
        native_value(self)
    }
    /// The Pods this reply lists for the Job with uid `job`, each carrying
    /// the type its list names once for them all.
    /// Whether the list is complete and holds exactly the Job's one Pod is
    /// `JobBinding`'s to judge.
    pub(crate) fn pods_of(&self, job: &str) -> Result<Value, Refused> {
        let list = self.object_for(&Target::ComputePods(job.to_owned()))?;
        if list["apiVersion"] != "v1" || list["kind"] != "PodList" || !list["items"].is_array() {
            return Err(Refused);
        }
        Ok(crate::launch_controller::typed_by_list(list))
    }
    /// Whether the reply is exactly this Secret: uid, version and data.
    pub(crate) fn matches_secret(&self, observed: &SecretData) -> Result<(), Refused> {
        same_secret(self, observed)
    }
}
pub(crate) fn bytes_base64<S: serde::Serializer>(
    value: &[u8],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use base64::Engine;
    serializer.serialize_str(&base64::engine::general_purpose::STANDARD.encode(value))
}
/// A retained header list is held to the bound its capture kept, measured
/// as the capture measured it: the length of the list's own JSON (review
/// ce0c9155 B1). The file it came from is already bounded by the store's
/// read, so this decode never holds more than that.
fn headers_within_bound<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, Vec<u8>)>, D::Error> {
    use serde::Deserialize;
    let headers = Vec::<(String, Vec<u8>)>::deserialize(deserializer)?;
    if !serde_json::to_vec(&headers).is_ok_and(|json| json.len() <= NATIVE_HEADERS_LIMIT) {
        return Err(serde::de::Error::custom(
            "native original headers exceed their bound",
        ));
    }
    Ok(headers)
}
pub(crate) fn bytes_from_base64<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<u8>, D::Error> {
    use base64::Engine;
    use serde::Deserialize;
    let encoded = String::deserialize(deserializer)?;
    // Refuse on the encoded length first, so an oversize body is never
    // decoded into memory just to be refused.
    if encoded.len() > NATIVE_BODY_LIMIT.div_ceil(3) * 4 {
        return Err(serde::de::Error::custom(
            "native original body exceeds its bound",
        ));
    }
    let body = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| serde::de::Error::custom("native original body is not canonical base64"))?;
    if body.len() > NATIVE_BODY_LIMIT {
        return Err(serde::de::Error::custom(
            "native original body exceeds its bound",
        ));
    }
    Ok(body)
}
#[async_trait]
pub trait NativeReads: Send + Sync {
    async fn read(&self, target: Target) -> Result<NativeReply, Refused>;
}
/// The one native write the managed cache makes: a compare-and-swap of the
/// fixed TLS Secret's data at the exact uid and resourceVersion it observed
/// (68e53553). No namespace, resource, URL or method is the caller's. The
/// reply comes back whole whatever it says, so a lost or refused swap is
/// kept as the cluster answered it and judged later, never here.
#[async_trait]
pub trait TlsNative: NativeReads {
    async fn compare_exchange(
        &self,
        observed: &SecretData,
        entries: &[(String, String)],
    ) -> Result<NativeReply, Refused>;
    /// Move the Secret off exactly the version it was observed at, changing
    /// no slot: a mark in its metadata, new each time. Any other write that
    /// was conditional on that version can no longer land, whenever it
    /// arrives, so an unknown swap can be settled (backlog ea577ba0 F2).
    async fn fence(&self, observed: &SecretData, mark: uuid::Uuid) -> Result<NativeReply, Refused>;
}

#[derive(Serialize)]
pub struct CurrentTrustObservation {
    pub invocation: uuid::Uuid,
    pub observation: uuid::Uuid,
    pub observed_at: DateTime<Utc>,
    pub native: NativeReply,
}
#[async_trait]
pub trait CurrentTrustReader: Send + Sync {
    /// A fresh protected producer read, not a retained desired TrustPlan.
    async fn observe(&self, invocation: uuid::Uuid) -> Result<CurrentTrustObservation, Refused>;
}

#[derive(Serialize)]
pub struct CensusObservation {
    pub invocation: uuid::Uuid,
    pub observed_at: DateTime<Utc>,
    /// Complete immutable generation-closure record from the protected
    /// registered-launch producer, never a label query or caller boolean.
    pub original: Value,
}
#[async_trait]
pub trait RegisteredCensus: Send + Sync {
    async fn observe(
        &self,
        invocation: uuid::Uuid,
        generation: uuid::Uuid,
    ) -> Result<CensusObservation, Refused>;
}

#[derive(Serialize)]
pub struct TlsObservation {
    pub started_at: DateTime<Utc>,
    pub completed_at: DateTime<Utc>,
    pub peer_der: Vec<u8>,
    pub peer_pem: Vec<u8>,
    pub error: Option<String>,
}
impl TlsObservation {
    pub(super) fn from_peer(started_at: DateTime<Utc>, result: Result<Vec<u8>, String>) -> Self {
        match result {
            Ok(peer_pem) => {
                let decoded =
                    openssl::x509::X509::from_pem(&peer_pem).and_then(|cert| cert.to_der());
                match decoded {
                    Ok(peer_der) => Self {
                        started_at,
                        completed_at: wall_time(),
                        peer_der,
                        peer_pem,
                        error: None,
                    },
                    Err(error) => Self {
                        started_at,
                        completed_at: wall_time(),
                        peer_der: Vec::new(),
                        peer_pem,
                        error: Some(error.to_string()),
                    },
                }
            }
            Err(error) => Self {
                started_at,
                completed_at: wall_time(),
                peer_der: Vec::new(),
                peer_pem: Vec::new(),
                error: Some(error),
            },
        }
    }
}
#[async_trait]
pub(super) trait LeafReader: Send + Sync {
    async fn observe(&self, trust: &str) -> TlsObservation;
}
#[async_trait]
impl LeafReader for ServedLeaf {
    async fn observe(&self, trust: &str) -> TlsObservation {
        let started_at = wall_time();
        TlsObservation::from_peer(started_at, self.original(trust).await)
    }
}

pub(super) trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}
struct LocalClock;
// These private observations judge a live certificate/token and the actual
// adapter invocation, never a firing's historical time or an audit row stamp.
pub(super) fn wall_time() -> DateTime<Utc> {
    boss_clock_client::wall_now()
}
impl Clock for LocalClock {
    fn now(&self) -> DateTime<Utc> {
        wall_time()
    }
}

pub struct ProtectedObserver {
    pub(super) store: Arc<installation::FileBoundStore>,
    pub(super) native: Arc<dyn NativeReads>,
    pub(super) trust: Option<Arc<dyn CurrentTrustReader>>,
    pub(super) census: Option<Arc<dyn RegisteredCensus>>,
    pub(super) leaf: Arc<dyn LeafReader>,
    pub(super) clock: Arc<dyn Clock>,
}
fn hash(bytes: &[u8]) -> String {
    use rsa::sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
fn native_value(reply: &NativeReply) -> Result<Value, Refused> {
    if reply.status != Some(200) || reply.error.is_some() {
        return Err(Refused);
    }
    serde_json::from_slice(&reply.body).map_err(|_| Refused)
}
fn same_secret(reply: &NativeReply, observed: &SecretData) -> Result<(), Refused> {
    use base64::Engine;
    let value = native_value(reply)?;
    let expected = observed
        .data
        .iter()
        .map(|(key, value)| {
            (
                key.clone(),
                Value::String(base64::engine::general_purpose::STANDARD.encode(value)),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    if !matches!(reply.target, Target::Secret)
        || value["kind"] != "Secret"
        || value["metadata"]["namespace"] != NAMESPACE
        || value["metadata"]["name"] != SECRET
        || value["metadata"]["uid"] != observed.uid
        || value["metadata"]["resourceVersion"] != observed.version
        || value
            .pointer("/metadata/deletionTimestamp")
            .is_some_and(|v| !v.is_null())
        || value.get("stringData").is_some()
        || value["data"] != Value::Object(expected)
    {
        return Err(Refused);
    }
    Ok(())
}
struct Capture<'a> {
    observer: &'a ProtectedObserver,
    invocation: uuid::Uuid,
    started: DateTime<Utc>,
    originals: Vec<Value>,
    installation: Option<uuid::Uuid>,
    stage: &'static str,
}
impl Capture<'_> {
    async fn retain(&mut self, kind: &str, value: &impl Serialize) -> Result<(), Refused> {
        let bytes = serde_json::to_vec(value).map_err(|_| Refused)?;
        let name = format!(
            "tls-observation-{}-{}.json",
            self.invocation,
            self.originals.len()
        );
        let reference =
            serde_json::json!({"kind":kind,"file":name,"bytes":bytes.len(),"sha256":hash(&bytes)});
        self.observer
            .store
            .filesystem(move |root, owner| {
                installation::retain(root, &name, &bytes, owner)?;
                if installation::read(root, &name, owner, RETAINED_RECORD_LIMIT as u64)? != bytes {
                    return Err(Refused);
                }
                Ok(())
            })
            .await?;
        self.originals.push(reference);
        Ok(())
    }
    async fn native(&mut self, target: Target) -> Result<NativeReply, Refused> {
        let reply = self.observer.native.read(target.clone()).await?;
        self.retain("native-http", &reply).await?;
        if reply.target != target {
            return Err(Refused);
        }
        Ok(reply)
    }
    async fn current_trust(
        &mut self,
        plan: &installation::TrustPlan,
    ) -> Result<CurrentTrustObservation, Refused> {
        let current = self
            .observer
            .trust
            .as_ref()
            .ok_or(Refused)?
            .observe(self.invocation)
            .await?;
        self.retain("current-trust", &current).await?;
        if current.invocation != self.invocation
            || current.observation.is_nil()
            || current.observed_at < self.started
            || current.observed_at > self.observer.clock.now()
            || !matches!(current.native.target, Target::PublicTrust)
            || native_value(&current.native)? != plan.original
        {
            return Err(Refused);
        }
        Ok(current)
    }
    async fn measure(
        &mut self,
        observed: &SecretData,
        generation: uuid::Uuid,
        certificate: &str,
    ) -> Result<Effect, Refused> {
        let original = self.observer.store.original().await?;
        self.installation = Some(original.installation);
        let uid = original.uid()?;
        if uid != observed.uid
            || generation.is_nil()
            || !self.observer.store.reserved(generation).await?
        {
            return Err(Refused);
        }
        let selected = slot(observed, "next")?
            .or(slot(observed, "current")?.filter(|s| s.generation == generation))
            .ok_or(Refused)?;
        if selected.generation != generation || selected.pem != certificate {
            return Err(Refused);
        }
        validate(&OpenSslIssuer, &selected, self.started)?;
        self.stage = "original-pod-before";
        let name = installation::field(&original.pod, "/metadata/name")?;
        let pod = self.native(Target::BrokerPod(name.into())).await?;
        if installation::pod_identity(&native_value(&pod)?, &original.container)?
            != installation::pod_identity(&original.pod, &original.container)?
        {
            return Err(Refused);
        }
        self.stage = "original-secret-before";
        same_secret(&self.native(Target::Secret).await?, observed)?;
        if self
            .observer
            .store
            .read_secret(NAMESPACE, SECRET)
            .await
            .map_err(|_| Refused)?
            .as_ref()
            != Some(observed)
        {
            return Err(Refused);
        }
        self.stage = "desired-trust-plan";
        let plan = self.observer.store.trust_plan(generation).await?;
        if plan.installation != original.installation
            || plan.generation != generation
            || plan.public_trust_sha256 != hash(selected.trust.as_bytes())
        {
            return Err(Refused);
        }
        self.stage = "current-trust-before";
        let before = self.current_trust(&plan).await?;
        self.stage = "served-leaf";
        let leaf = self.observer.leaf.observe(&selected.trust).await;
        self.retain("tls", &leaf).await?;
        if leaf.error.is_some()
            || leaf.started_at < self.started
            || leaf.completed_at < leaf.started_at
            || leaf.completed_at > self.observer.clock.now()
            || leaf.peer_pem != selected.pem.as_bytes()
            || leaf.peer_der
                != openssl::x509::X509::from_pem(&leaf.peer_pem)
                    .map_err(|_| Refused)?
                    .to_der()
                    .map_err(|_| Refused)?
        {
            return Err(Refused);
        }
        self.stage = "previous-generation-closure";
        let previous = slot(observed, "previous")?;
        let expiry = if let Some(previous) = &previous {
            Some(self.retirement(&original, previous.generation).await?)
        } else {
            None
        };
        self.stage = "current-trust-after";
        let after = self.current_trust(&plan).await?;
        if before.observation == after.observation || after.observed_at < before.observed_at {
            return Err(Refused);
        }
        self.stage = "original-pod-after";
        let again = self.native(Target::BrokerPod(name.into())).await?;
        if installation::pod_identity(&native_value(&again)?, &original.container)?
            != installation::pod_identity(&original.pod, &original.container)?
        {
            return Err(Refused);
        }
        self.stage = "original-secret-after";
        same_secret(&self.native(Target::Secret).await?, observed)?;
        if self
            .observer
            .store
            .read_secret(NAMESPACE, SECRET)
            .await
            .map_err(|_| Refused)?
            .as_ref()
            != Some(observed)
        {
            return Err(Refused);
        }
        Ok(Effect {
            secret_uid: uid,
            secret_version: observed.version.clone(),
            generation,
            certificate_sha256: hash(&leaf.peer_pem),
            observed_at: self.observer.clock.now(),
            installed_trust_generation: generation,
            public_trust_sha256: plan.public_trust_sha256,
            public_trust_uid: installation::field(&plan.original, "/metadata/uid")?.into(),
            retired_generation: previous.map(|p| p.generation),
            old_collectors_absent: expiry.is_some(),
            last_old_token_expiry: expiry,
        })
    }
}
impl ProtectedObserver {
    pub fn new(
        store: Arc<installation::FileBoundStore>,
        native: Arc<dyn NativeReads>,
        trust: Option<Arc<dyn CurrentTrustReader>>,
        census: Option<Arc<dyn RegisteredCensus>>,
    ) -> Self {
        Self {
            store,
            native,
            trust,
            census,
            leaf: Arc::new(ServedLeaf),
            clock: Arc::new(LocalClock),
        }
    }
}
#[async_trait]
impl ProtectedInstallation for ProtectedObserver {
    fn completed_at(&self) -> DateTime<Utc> {
        self.clock.now()
    }
    async fn observe(
        &self,
        observed: &SecretData,
        generation: uuid::Uuid,
        public_certificate: &str,
    ) -> Result<Effect, Refused> {
        let mut capture = Capture {
            observer: self,
            invocation: uuid::Uuid::new_v4(),
            started: self.clock.now(),
            originals: Vec::new(),
            installation: None,
            stage: "original-binding",
        };
        let mut result = match tokio::time::timeout(
            std::time::Duration::from_secs(60),
            capture.measure(observed, generation, public_certificate),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                capture.stage = "observation-deadline";
                Err(Refused)
            }
        };
        let completed = self.clock.now();
        if completed < capture.started
            || completed - capture.started > chrono::Duration::seconds(60)
        {
            capture.stage = "observation-clock-window";
            result = Err(Refused);
        }
        let manifest = serde_json::json!({"schema":1,"invocation":capture.invocation,"installation":capture.installation,"original_binding":"tls-installation.json","started_at":capture.started,"completed_at":completed,"originals":capture.originals,"qualified":result.is_ok(),"failure_stage":if result.is_err(){Some(capture.stage)}else{None},"effect":result.as_ref().ok()});
        let bytes = serde_json::to_vec(&manifest).map_err(|_| Refused)?;
        let name = format!("tls-observation-{}.json", capture.invocation);
        self.store
            .filesystem(move |root, owner| {
                installation::retain(root, &name, &bytes, owner)?;
                if installation::read(root, &name, owner, RETAINED_RECORD_LIMIT as u64)? != bytes {
                    return Err(Refused);
                }
                Ok(())
            })
            .await?;
        result
    }
}
