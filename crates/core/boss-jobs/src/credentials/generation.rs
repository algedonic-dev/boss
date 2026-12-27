//! Broker-private generation authority (accepted bb59ee3d). This is not an
//! issuance ledger. Its seal closes launch and body-read authority together.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

pub mod files;

/// Implemented by the existing broker's private descriptor adapter. Controllers
/// receive this port, never its directory or the ability to replace its state.
#[async_trait::async_trait]
pub trait GenerationAuthority: Send + Sync {
    fn installation(&self) -> Uuid;
    fn generation(&self) -> Uuid;
    fn policy(&self) -> Policy;
    async fn register_compute_group(&self, group: Uuid, intent: Value) -> Result<(), Refused>;
    async fn start_compute_group(&self, group: Uuid) -> Result<(), Refused>;
    async fn cancel_compute_group(&self, group: Uuid) -> Result<(), Refused>;
    async fn register_group_collector(
        &self,
        group: Uuid,
        launch: Uuid,
        intent: Value,
    ) -> Result<(), Refused>;
    async fn reserve_create(&self, launch: Uuid) -> Result<(), Refused>;
    async fn job_created(&self, launch: Uuid, job: Value) -> Result<Value, Refused>;
    async fn start_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        request: Value,
    ) -> Result<Deletion, Refused>;
    async fn finish_delete(
        &self,
        launch: Uuid,
        invocation: Uuid,
        completion: Value,
    ) -> Result<(), Refused>;
    async fn delete_reply(
        &self,
        launch: Uuid,
        invocation: Uuid,
        reply: Value,
    ) -> Result<(), Refused>;
    async fn created(&self, launch: Uuid, job: Value, pod: Value) -> Result<(), Refused>;
    /// The launch's collector as this authority keeps it, for a caller that no
    /// longer holds the originals. None until its Job is pinned; it holds no
    /// Pod until that is pinned too.
    async fn collector(&self, launch: Uuid) -> Result<Option<Collector>, Refused>;
    async fn admit(
        &self,
        launch: Uuid,
        permit: Uuid,
        authentication_original: Value,
    ) -> Result<(), Refused>;
    async fn begin(&self, launch: Uuid, permit: Uuid, invocation: Uuid) -> Result<(), Refused>;
    async fn finish(&self, permit: Uuid, completion: Value) -> Result<(), Refused>;
    async fn seal(&self) -> Result<(), Refused>;
    async fn completed_compute_group(&self, _group: Uuid) -> Result<CompletedGroup, Refused> {
        Err(Refused)
    }
    async fn closure(&self) -> Result<Closure, Refused>;
}

/// Evidence that the group's owned collection readers ended, including refusal.
/// It does not establish successful verification or authorize publication.
/// Read only from a protected serving or retained historical descriptor;
/// no deserializer or public constructor. Historical proof grants no new body
/// or native authority and must be bound separately to current custody.
#[derive(Clone)]
pub struct CompletedGroup {
    installation: Uuid,
    generation: Uuid,
    group: Uuid,
    collector: Uuid,
    permit: Uuid,
    intent: Value,
    completion: Value,
}
impl CompletedGroup {
    pub fn installation(&self) -> Uuid {
        self.installation
    }
    pub fn generation(&self) -> Uuid {
        self.generation
    }
    pub fn group(&self) -> Uuid {
        self.group
    }
    pub fn collector(&self) -> Uuid {
        self.collector
    }
    pub fn permit(&self) -> Uuid {
        self.permit
    }
    pub fn intent(&self) -> &Value {
        &self.intent
    }
    pub fn completion(&self) -> &Value {
        &self.completion
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("protected generation authority refused")]
pub struct Refused;

/// Resolved by the serving process from its actual executable and verifier,
/// never supplied by a collection client or a registry intention.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub artifact_sha256: String,
    pub verifier_sha256: String,
    pub issuer: String,
    pub audience: String,
    pub namespace: String,
    pub service_account: String,
    pub max_lifetime_seconds: i64,
    pub future_tolerance_seconds: i64,
    pub expiry_grace_seconds: i64,
}
impl Policy {
    pub fn validate(&self) -> Result<(), Refused> {
        let digest = |text: &str| {
            text.len() == 64
                && text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !digest(&self.artifact_sha256)
            || !digest(&self.verifier_sha256)
            || self.issuer.is_empty()
            || self.audience.is_empty()
            || self.namespace.is_empty()
            || self.service_account.is_empty()
            || self.max_lifetime_seconds != super::broker_stage::MAX_LIFETIME_SECS
            || self.future_tolerance_seconds != super::broker_stage::NOT_BEFORE_LEEWAY_SECS
            || self.expiry_grace_seconds != super::broker_stage::EXPIRY_GRACE_SECS
        {
            return Err(Refused);
        }
        Ok(())
    }
}

/// The broker authentication clock and monotonic provenance sampled inside
/// the same durable transition as the seal. A reboot requires fresh proof.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockFact {
    pub unix_seconds: i64,
    pub source: String,
    pub boot_id: String,
    pub monotonic_nanos: u64,
}
impl ClockFact {
    pub fn follows(&self, previous: &Self) -> bool {
        self.source == previous.source
            && self.boot_id == previous.boot_id
            && self.unix_seconds >= previous.unix_seconds
            && self.monotonic_nanos >= previous.monotonic_nanos
    }
    fn validate(&self) -> Result<(), Refused> {
        if self.unix_seconds <= 0
            || self.source != "CLOCK_REALTIME"
            || self.boot_id.is_empty()
            || self.monotonic_nanos == 0
        {
            return Err(Refused);
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    intent: Value,
    creation_started: bool,
    #[serde(default)]
    original_job: Option<Value>,
    originals: Option<(Value, Value)>,
    #[serde(default)]
    deletion: Option<Deletion>,
}
impl Launch {
    fn job(&self) -> Option<&Value> {
        let pinned = self.originals.as_ref().map(|(job, _)| job);
        pinned.or(self.original_job.as_ref())
    }
    fn pod(&self) -> Option<&Value> {
        self.originals.as_ref().map(|(_, pod)| pod)
    }
}
/// Private native operation custody, never a token issuance assertion.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deletion {
    pub invocation: Uuid,
    pub request: Value,
    pub reply: Option<Value>,
    pub completion: Option<Value>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admission {
    launch: Uuid,
    /// What the caller authenticated with, its raw token replaced by
    /// `token_sha256` (`fingerprint_tokens`).
    authentication_original: Value,
    authorization_invocation: Uuid,
    reader: Option<Uuid>,
    completion: Option<Value>,
}

/// Private data deliberately implements neither Debug nor public response
/// conversion. Only the broker's descriptor store serializes this state.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Generation {
    installation: Uuid,
    generation: Uuid,
    closing: bool,
    #[serde(default)]
    compute_groups_closing: bool,
    #[serde(default)]
    compute_groups: BTreeMap<Uuid, ComputeGroup>,
    accepted_policy: Option<Policy>,
    last_authentication_clock: Option<ClockFact>,
    launches: BTreeMap<Uuid, Launch>,
    admissions: BTreeMap<Uuid, Admission>,
    closure: Option<Closure>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeGroup {
    intent: Value,
    #[serde(default)]
    attempt_started: bool,
    #[serde(default)]
    collector: Option<Uuid>,
    #[serde(default)]
    resolution: Option<GroupResolution>,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum GroupResolution {
    CancelledWithoutAttempt,
    CollectionEnded {
        permit: Uuid,
    },
    /// The collector was proven gone, by the recorded completion of this
    /// deletion, and no read of it had finished. This says only that nothing
    /// can read for the group any more. It is no collection and no verdict on
    /// the login, whose lease or quarantine is the private store's and is
    /// ended only there (David, 2026-12-25, 68e53553).
    CollectorGone {
        deletion: Uuid,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collector {
    #[serde(default, skip_serializing_if = "Uuid::is_nil")]
    pub id: Uuid,
    pub intent: Value,
    pub job: Value,
    /// None when the broker lost its collector before that Pod was seen to
    /// run. No reader is ever admitted for such a launch.
    pub pod: Option<Value>,
    #[serde(default)]
    pub deletion: Option<Deletion>,
}

impl Collector {
    /// Whether what was kept of its deletion says that its own Job, and its
    /// Pod where one was pinned, are gone.
    fn proven_gone(&self) -> bool {
        let deletion = self.deletion.as_ref();
        deletion
            .and_then(|deletion| Some((deletion.invocation, deletion.completion.as_ref()?)))
            .is_some_and(|(invocation, completion)| {
                proves_gone(completion, invocation, &self.job, self.pod.as_ref())
            })
    }
}

/// This proves the end of accepted endpoint authority. It intentionally has
/// no token issuance/expiry field: kubelet issuance was never enumerated.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closure {
    pub schema: u32,
    pub installation: Uuid,
    pub generation: Uuid,
    pub revision: Uuid,
    pub seal: ClockFact,
    pub policy: Policy,
    pub collectors: Vec<Collector>,
    pub completed_admissions: BTreeMap<Uuid, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub compute_groups: BTreeMap<Uuid, ComputeGroup>,
    pub accepted_authority_expires_at: i64,
}
impl Closure {
    /// Validate the sealed predecessor's own accepted policy and bound. This
    /// can retain a shutdown handoff before the bound elapses; it never grants
    /// retirement clearance or establishes native collector absence.
    pub fn validate_bound(&self, serving: &Policy) -> Result<i64, Refused> {
        serving.validate()?;
        self.seal.validate()?;
        let bound = self
            .seal
            .unix_seconds
            .checked_add(serving.max_lifetime_seconds)
            .and_then(|n| n.checked_add(serving.future_tolerance_seconds))
            .ok_or(Refused)?;
        let collector_ids = self
            .collectors
            .iter()
            .map(|collector| collector.id)
            .collect::<std::collections::BTreeSet<_>>();
        let mut group_collectors = std::collections::BTreeSet::new();
        let mut group_permits = std::collections::BTreeSet::new();
        if !matches!(
            (self.schema, self.compute_groups.is_empty()),
            (2, true) | (3, false)
        ) || self.installation.is_nil()
            || self.generation.is_nil()
            || self.revision.is_nil()
            || self.policy != *serving
            || self.accepted_authority_expires_at != bound
            || self.collectors.len() > 64
            || (self.schema == 3
                && (collector_ids.len() != self.collectors.len()
                    || collector_ids.contains(&Uuid::nil())))
            || self.collectors.iter().any(|collector| {
                collector.deletion.as_ref().is_some_and(|deletion| {
                    deletion.invocation.is_nil()
                        || deletion.completion.as_ref().is_none_or(Value::is_null)
                        || deletion.request["preconditions"]["uid"]
                            != collector.job["metadata"]["uid"]
                }) || collector.pod.is_none()
                    && !(is_declared_job(&collector.intent, &collector.job)
                        && collector.proven_gone())
            })
            || self.completed_admissions.len() > 128
            || self.compute_groups.len() > 64
            || self.compute_groups.iter().any(|(id, group)| {
                id.is_nil()
                    || !group.intent.is_object()
                    || match &group.resolution {
                        Some(GroupResolution::CancelledWithoutAttempt) => {
                            group.attempt_started || group.collector.is_some()
                        }
                        Some(GroupResolution::CollectionEnded { permit }) => {
                            !group.attempt_started
                                || group.collector.is_none_or(|id| id.is_nil())
                                || permit.is_nil()
                                || !group_permits.insert(*permit)
                                || group.collector.is_none_or(|id| {
                                    !collector_ids.contains(&id)
                                        || !group_collectors.insert(id)
                                        || self.completed_admissions.get(permit).is_none_or(
                                            |completed| {
                                                completed["launch"] != id.to_string()
                                                    || completed
                                                        .get("completion")
                                                        .is_none_or(Value::is_null)
                                            },
                                        )
                                })
                        }
                        // Cleared by its own collector's recorded end, judged
                        // here again as it was when it was recorded.
                        Some(GroupResolution::CollectorGone { deletion }) => {
                            !group.attempt_started
                                || group.collector.is_none_or(|id| {
                                    !group_collectors.insert(id)
                                        || !self.collectors.iter().any(|collector| {
                                            collector.id == id
                                                && collector.deletion.as_ref().is_some_and(
                                                    |known| known.invocation == *deletion,
                                                )
                                                && collector.proven_gone()
                                        })
                                })
                        }
                        None => true,
                    }
            })
        {
            return Err(Refused);
        }
        Ok(bound)
    }
    pub fn qualify(&self, serving: &Policy, now: &ClockFact) -> Result<(), Refused> {
        let bound = self.validate_bound(serving)?;
        now.validate()?;
        if now.unix_seconds < bound
            || now.boot_id != self.seal.boot_id
            || now.monotonic_nanos < self.seal.monotonic_nanos
            || (now.monotonic_nanos - self.seal.monotonic_nanos) / 1_000_000_000
                < (bound - self.seal.unix_seconds) as u64
        {
            return Err(Refused);
        }
        Ok(())
    }
}
/// The authentication original as the broker may keep it: each `token` field
/// becomes `token_sha256`, and everything beside it stays. A raw
/// service-account token is never kept, only its fingerprint (David,
/// 2026-12-16, 68e53553; review d7de930e F3). Every change retains one more
/// whole snapshot and nothing prunes them, so a token admitted once would
/// otherwise stay on disk in each.
///
/// Refused rather than guessed at: a token that is not text, one with
/// whitespace around it, a fingerprint the caller states itself, an original
/// that repeats the token, or the signature that makes it usable, anywhere
/// else, and one that holds any other signed token under another name. An empty
/// signature is found in every text, so a token without one is refused too.
fn fingerprint_tokens(mut original: Value) -> Result<Value, Refused> {
    let mut tokens = Vec::new();
    take_tokens(&mut original, &mut tokens)?;
    if holds_text(&original, &|text| {
        is_jws_shaped(text)
            || tokens
                .iter()
                .any(|token| text.contains(token.rsplit('.').next().unwrap_or(token)))
    }) {
        return Err(Refused);
    }
    Ok(original)
}
fn take_tokens(value: &mut Value, tokens: &mut Vec<String>) -> Result<(), Refused> {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .try_for_each(|item| take_tokens(item, tokens)),
        Value::Object(fields) => {
            if fields.contains_key("token_sha256") {
                return Err(Refused);
            }
            match fields.remove("token") {
                None => {}
                // Verification trims, so a padded token is accepted there, but
                // neither its fingerprint nor the search for its signature
                // would be the issued token's (review 381bee12 F1).
                Some(Value::String(token)) if token.trim() == token => {
                    fields.insert("token_sha256".into(), files::hash(token.as_bytes()).into());
                    tokens.push(token);
                }
                Some(_) => return Err(Refused),
            }
            fields
                .values_mut()
                .try_for_each(|field| take_tokens(field, tokens))
        }
        _ => Ok(()),
    }
}
/// Whether `is` holds of any text in `value`, a field's name included.
fn holds_text(value: &Value, is: &impl Fn(&str) -> bool) -> bool {
    match value {
        Value::String(known) => is(known),
        Value::Array(items) => items.iter().any(|item| holds_text(item, is)),
        Value::Object(fields) => fields
            .iter()
            .any(|(name, field)| is(name) || holds_text(field, is)),
        _ => false,
    }
}
/// A compact JWS anywhere in `text`: three base64url parts joined by dots, the
/// first opening with `eyJ`, base64url of `{"`, as every token Kubernetes
/// issues does (review 381bee12 F2). The opening alone is no token: a JSON body
/// in base64 has it too, and an original keeps those. Not
/// `credential_shape`, which also refuses the hashes an original is made of.
fn is_jws_shaped(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c)))
        .any(|word| {
            word.match_indices("eyJ").any(|(at, _)| {
                let mut parts = word[at..].split('.');
                (0..3).all(|_| parts.next().is_some_and(|part| !part.is_empty()))
            })
        })
}
/// Whether `job` is the Job that `intent` declares: the same type, namespace
/// and name. The one rule for that, for the controller that would delete the
/// Job and for the generation that keeps it (review 6f4e7314 F1). A uid alone
/// does not say it: the name and namespace a stop reads are the declared ones.
pub fn is_declared_job(intent: &Value, job: &Value) -> bool {
    [
        "/apiVersion",
        "/kind",
        "/metadata/namespace",
        "/metadata/name",
    ]
    .iter()
    .all(|field| {
        let known = job.pointer(field).and_then(Value::as_str);
        known.is_some() && intent.pointer(field).and_then(Value::as_str) == known
    })
}
/// Whether `read` is the cluster's own 404 for the one Job or Pod of this
/// name, or why it is not. The one rule for that, for the broker that reads it
/// and for the generation that keeps it (review 6f4e7314 F2).
///
/// Read from boss-dev for names that do not exist (v1.36.2, 2026-12-27): the
/// `details` of a Job's are its name, `batch` and `jobs`, those of a Pod's its
/// name and `pods` with no group. It names no namespace and no uid. Those are
/// the kept Job's to say, which is why that is `is_declared_job` first.
pub fn reads_absent(read: &Value, plural: &str, name: &str) -> Result<(), &'static str> {
    if read["apiVersion"] != "v1"
        || read["kind"] != "Status"
        || read["status"] != "Failure"
        || read["reason"] != "NotFound"
        || read["code"] != 404
    {
        return Err("the answer is not the cluster's 404");
    }
    let details = &read["details"];
    let group = match plural {
        "jobs" => details["group"] == "batch",
        _ => details["group"].is_null(),
    };
    if details["name"] != name || details["kind"] != plural || !group {
        return Err("the 404 does not name the object that was asked for");
    }
    Ok(())
}
/// Whether `list` is the cluster's whole answer that `job` has no Pod left, or
/// why it is not.
///
/// The cluster answers a list for any uid at all with a whole empty one (read
/// from boss-dev, v1.36.2, 2026-12-26), so an empty list is evidence only when
/// the Job itself says that its Pods carry the label they were listed by. A
/// list that is refused, cut short, or one page of several is not an empty one.
pub fn no_pods_left(job: &Value, list: &Value) -> Result<(), &'static str> {
    let uid = &job["metadata"]["uid"];
    let label = &job["spec"]["selector"]["matchLabels"]["batch.kubernetes.io/controller-uid"];
    let metadata = &list["metadata"];
    if uid.as_str().is_none_or(str::is_empty) || label != uid {
        return Err("the Job does not say that its Pods are listed by its uid");
    }
    if list["apiVersion"] != "v1"
        || list["kind"] != "PodList"
        || metadata["resourceVersion"]
            .as_str()
            .is_none_or(str::is_empty)
        || metadata.get("continue").is_some_and(|more| more != "")
        || metadata
            .get("remainingItemCount")
            .is_some_and(|more| more != 0)
    {
        return Err("the answer is not a whole list of the Job's Pods");
    }
    match list["items"].as_array().map(Vec::len) {
        Some(0) => Ok(()),
        Some(_) => Err("a Pod of the Job is still listed"),
        None => Err("the answer is not a whole list of the Job's Pods"),
    }
}
/// Whether `completion` says that these originals are gone: named by their own
/// uids, the Job read as the cluster's 404 for its own name and then its Pod
/// too, twice.
///
/// A launch lost before its Pod was pinned has no Pod to name. In its place
/// the Job's Pods are listed whole and empty, each time after the Job was read
/// absent (68e53553, S4). A finished Pod is not pinned instead: a collector's
/// own `ttlSecondsAfterFinished` has the cluster remove its Job and Pod 300 s
/// after it ended, and a broker away for longer would find neither.
fn proves_gone(completion: &Value, invocation: Uuid, job: &Value, pod: Option<&Value>) -> bool {
    let own = |field: &str, original: &Value| {
        let uid = &original["metadata"]["uid"];
        uid.as_str().is_some_and(|uid| !uid.is_empty()) && completion[field] == *uid
    };
    let absent = |read: &Value, plural: &str, original: &Value| {
        let name = original["metadata"]["name"].as_str();
        name.is_some_and(|name| reads_absent(read, plural, name).is_ok())
    };
    completion["invocation"] == invocation.to_string()
        && own("original_job_uid", job)
        && match pod {
            Some(pod) => own("original_pod_uid", pod),
            None => completion["original_pod_uid"].is_null(),
        }
        && completion["absence_rounds"]
            .as_array()
            .is_some_and(|rounds| {
                rounds.len() == 2
                    && rounds.iter().all(|round| {
                        let Some([job_read, pod_read]) = round.as_array().map(Vec::as_slice) else {
                            return false;
                        };
                        absent(job_read, "jobs", job)
                            && match pod {
                                Some(pod) => absent(pod_read, "pods", pod),
                                None => {
                                    pod_read["job_uid"] == job["metadata"]["uid"]
                                        && no_pods_left(job, &pod_read["pods"]).is_ok()
                                }
                            }
                    })
            })
}
impl Generation {
    /// Marks that this already admitted group has reached its native effect
    /// boundary. This is not permission to retry POST; the per-object journal
    /// reserves each actual attempt separately and refuses a second dispatch.
    pub fn start_compute_group(&mut self, group: Uuid) -> Result<(), Refused> {
        self.valid()?;
        if self.closing {
            return Err(Refused);
        }
        let group = self.compute_groups.get_mut(&group).ok_or(Refused)?;
        if group.resolution.is_some() {
            return Err(Refused);
        }
        group.attempt_started = true;
        Ok(())
    }
    pub fn cancel_compute_group(&mut self, group: Uuid) -> Result<(), Refused> {
        self.valid()?;
        let group = self.compute_groups.get_mut(&group).ok_or(Refused)?;
        if group.attempt_started || group.collector.is_some() {
            return Err(Refused);
        }
        match &group.resolution {
            None | Some(GroupResolution::CancelledWithoutAttempt) => {
                group.resolution = Some(GroupResolution::CancelledWithoutAttempt);
                Ok(())
            }
            _ => Err(Refused),
        }
    }
    /// Link a launch group to the one collector that reads its login back, and
    /// keep that collector's intent: one transition, and the only way a launch
    /// enters a generation (68e53553, S4). A group whose collector is not
    /// linked never ends, so its generation could never close.
    ///
    /// The group says which launch it takes: its intent, kept before any of
    /// its creates was sent, names the nonce, and no other is linked. The same
    /// link asked for again is answered and changes nothing.
    pub fn register_group_collector(
        &mut self,
        group: Uuid,
        launch: Uuid,
        intent: Value,
    ) -> Result<(), Refused> {
        self.valid()?;
        let known = self.compute_groups.get(&group).ok_or(Refused)?;
        if launch.is_nil() || known.intent["nonce"] != launch.to_string() {
            return Err(Refused);
        }
        if known.collector == Some(launch) {
            return match self.launches.get(&launch) {
                Some(kept) if kept.intent == intent => Ok(()),
                _ => Err(Refused),
            };
        }
        // A generation asked to close still takes the collector of a group it
        // already admitted (`compute_groups_closing`); a closing one does not.
        if known.collector.is_some()
            || known.resolution.is_some()
            || !known.attempt_started
            || self.closing
            || self.launches.contains_key(&launch)
            || self
                .compute_groups
                .values()
                .any(|group| group.collector == Some(launch))
            || self.launches.len() >= 64
        {
            return Err(Refused);
        }
        self.compute_groups
            .get_mut(&group)
            .ok_or(Refused)?
            .collector = Some(launch);
        self.launches.insert(
            launch,
            Launch {
                intent,
                creation_started: false,
                original_job: None,
                originals: None,
                deletion: None,
            },
        );
        Ok(())
    }
    fn completed_compute_group(&self, group: Uuid) -> Result<CompletedGroup, Refused> {
        self.valid()?;
        let known = self.compute_groups.get(&group).ok_or(Refused)?;
        let Some(GroupResolution::CollectionEnded { permit }) = known.resolution else {
            return Err(Refused);
        };
        let collector = known.collector.ok_or(Refused)?;
        let launch = self.launches.get(&collector).ok_or(Refused)?;
        let admission = self.admissions.get(&permit).ok_or(Refused)?;
        let reader = admission.reader.ok_or(Refused)?;
        let completion = admission.completion.as_ref().ok_or(Refused)?;
        let invocation: Uuid =
            serde_json::from_value(completion["invocation"].clone()).map_err(|_| Refused)?;
        if group.is_nil()
            || collector.is_nil()
            || permit.is_nil()
            || reader.is_nil()
            || !known.attempt_started
            || !launch.creation_started
            || launch.originals.is_none()
            || admission.launch != collector
            || invocation != reader
            || self
                .admissions
                .values()
                .any(|other| other.launch == collector && other.completion.is_none())
            || self.compute_groups.iter().any(|(id, other)| {
                *id != group
                    && (other.collector == Some(collector)
                        || other.resolution == Some(GroupResolution::CollectionEnded { permit }))
            })
        {
            return Err(Refused);
        }
        Ok(CompletedGroup {
            installation: self.installation,
            generation: self.generation,
            group,
            collector,
            permit,
            intent: known.intent.clone(),
            completion: completion.clone(),
        })
    }
    fn finish_compute_group(&mut self, group: Uuid, permit: Uuid) -> Result<(), Refused> {
        self.valid()?;
        let known = self.compute_groups.get(&group).ok_or(Refused)?;
        let launch = known.collector.ok_or(Refused)?;
        let admission = self.admissions.get(&permit).ok_or(Refused)?;
        if !known.attempt_started
            || admission.launch != launch
            || admission.reader.is_none()
            || admission.completion.is_none()
        {
            return Err(Refused);
        }
        self.launches
            .get(&launch)
            .and_then(|launch| launch.originals.as_ref())
            .ok_or(Refused)?;
        let resolution = GroupResolution::CollectionEnded { permit };
        let known = self.compute_groups.get_mut(&group).ok_or(Refused)?;
        match &known.resolution {
            None => {
                known.resolution = Some(resolution);
                Ok(())
            }
            // Ended already, by this reader or by another one a store saved
            // before `admit` allowed one at a time. The first end stands, and
            // this reader's own completion is recorded: that is its answer.
            Some(
                GroupResolution::CollectionEnded { .. } | GroupResolution::CollectorGone { .. },
            ) => Ok(()),
            Some(GroupResolution::CancelledWithoutAttempt) => Err(Refused),
        }
    }
    pub fn register_compute_group(&mut self, group: Uuid, intent: Value) -> Result<(), Refused> {
        self.valid()?;
        if group.is_nil() || !intent.is_object() {
            return Err(Refused);
        }
        if let Some(known) = self.compute_groups.get(&group) {
            return if known.intent == intent {
                Ok(())
            } else {
                Err(Refused)
            };
        }
        if self.closing || self.compute_groups_closing || self.compute_groups.len() >= 64 {
            return Err(Refused);
        }
        self.compute_groups.insert(
            group,
            ComputeGroup {
                intent,
                attempt_started: false,
                collector: None,
                resolution: None,
            },
        );
        Ok(())
    }
    pub fn new(installation: Uuid, generation: Uuid) -> Self {
        Self {
            installation,
            generation,
            closing: false,
            compute_groups_closing: false,
            compute_groups: BTreeMap::new(),
            accepted_policy: None,
            last_authentication_clock: None,
            launches: BTreeMap::new(),
            admissions: BTreeMap::new(),
            closure: None,
        }
    }
    fn valid(&self) -> Result<(), Refused> {
        if self.installation.is_nil() || self.generation.is_nil() {
            return Err(Refused);
        }
        Ok(())
    }
    /// A lost native reply does not restore permission to POST. Only exact
    /// native reconciliation may fill the already registered originals.
    pub fn reserve_create(&mut self, id: Uuid) -> Result<(), Refused> {
        self.valid()?;
        if self.closing {
            return Err(Refused);
        }
        let launch = self.launches.get_mut(&id).ok_or(Refused)?;
        if launch.creation_started || launch.originals.is_some() {
            return Err(Refused);
        }
        launch.creation_started = true;
        Ok(())
    }
    pub fn job_created(&mut self, id: Uuid, job: Value) -> Result<Value, Refused> {
        self.valid()?;
        let launch = self.launches.get_mut(&id).ok_or(Refused)?;
        let stable = |original: &Value| {
            let mut copy = original.clone();
            if let Some(object) = copy.as_object_mut() {
                object.remove("status");
            }
            if let Some(metadata) = copy.get_mut("metadata").and_then(Value::as_object_mut) {
                metadata.remove("resourceVersion");
                metadata.remove("managedFields");
            }
            copy
        };
        let known = launch
            .original_job
            .as_ref()
            .or_else(|| launch.originals.as_ref().map(|(job, _)| job));
        if let Some(known) = known {
            return if stable(known) == stable(&job) {
                Ok(known.clone())
            } else {
                Err(Refused)
            };
        }
        if self.closure.is_some() {
            return Err(Refused);
        }
        launch.original_job = Some(job.clone());
        Ok(job)
    }
    pub fn created(&mut self, id: Uuid, job: Value, pod: Value) -> Result<(), Refused> {
        self.valid()?;
        let launch = self.launches.get_mut(&id).ok_or(Refused)?;
        if launch
            .original_job
            .as_ref()
            .is_some_and(|known| *known != job)
        {
            return Err(Refused);
        }
        let original = (job, pod);
        match &launch.originals {
            Some(known) if *known == original => Ok(()),
            Some(_) => Err(Refused),
            // Once its stop began, a launch with no Pod pinned is proven gone
            // by its Job alone. A Pod pinned behind that is one no proof names.
            None if self.closure.is_some() || launch.deletion.is_some() => Err(Refused),
            None => {
                launch.originals = Some(original);
                Ok(())
            }
        }
    }
    pub fn collector(&self, id: Uuid) -> Result<Option<Collector>, Refused> {
        self.valid()?;
        let launch = self.launches.get(&id).ok_or(Refused)?;
        Ok(launch.job().map(|job| Collector {
            id,
            intent: launch.intent.clone(),
            job: job.clone(),
            pod: launch.pod().cloned(),
            deletion: launch.deletion.clone(),
        }))
    }
    pub fn start_delete(
        &mut self,
        id: Uuid,
        invocation: Uuid,
        request: Value,
    ) -> Result<Deletion, Refused> {
        self.valid()?;
        if invocation.is_nil() {
            return Err(Refused);
        }
        let launch = self.launches.get_mut(&id).ok_or(Refused)?;
        let job = launch.job().ok_or(Refused)?;
        if !is_declared_job(&launch.intent, job) {
            return Err(Refused);
        }
        let uid = job["metadata"]["uid"]
            .as_str()
            .filter(|uid| !uid.is_empty())
            .ok_or(Refused)?;
        if request
            != serde_json::json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":uid},"propagationPolicy":"Foreground"})
        {
            return Err(Refused);
        }
        if let Some(known) = &launch.deletion {
            return if known.request == request {
                Ok(known.clone())
            } else {
                Err(Refused)
            };
        }
        if self.closure.is_some()
            || self
                .admissions
                .values()
                .any(|admission| admission.launch == id && admission.completion.is_none())
        {
            return Err(Refused);
        }
        let deletion = Deletion {
            invocation,
            request,
            reply: None,
            completion: None,
        };
        launch.deletion = Some(deletion.clone());
        Ok(deletion)
    }
    pub fn delete_reply(
        &mut self,
        id: Uuid,
        invocation: Uuid,
        reply: Value,
    ) -> Result<(), Refused> {
        self.valid()?;
        let deletion = self
            .launches
            .get_mut(&id)
            .and_then(|launch| launch.deletion.as_mut())
            .ok_or(Refused)?;
        if deletion.invocation != invocation || reply.is_null() {
            return Err(Refused);
        }
        if let Some(known) = &deletion.reply {
            return if *known == reply {
                Ok(())
            } else {
                Err(Refused)
            };
        }
        if deletion.completion.is_some() {
            return Err(Refused);
        }
        deletion.reply = Some(reply);
        Ok(())
    }
    pub fn finish_delete(
        &mut self,
        id: Uuid,
        invocation: Uuid,
        completion: Value,
    ) -> Result<(), Refused> {
        self.valid()?;
        let launch = self.launches.get_mut(&id).ok_or(Refused)?;
        let unpinned = launch.pod().is_none();
        let proven = launch
            .job()
            .is_some_and(|job| proves_gone(&completion, invocation, job, launch.pod()));
        let deletion = launch.deletion.as_mut().ok_or(Refused)?;
        if deletion.invocation != invocation || completion.is_null() {
            return Err(Refused);
        }
        if let Some(known) = &deletion.completion {
            return if *known == completion {
                Ok(())
            } else {
                Err(Refused)
            };
        }
        // With no Pod pinned, this proof is all that lets the launch close.
        if unpinned && !proven {
            return Err(Refused);
        }
        // A group no finished read has ended is over with its collector, in
        // this one transition: without it the generation could never close
        // (68e53553, S4). It takes the proof itself, and no reader still out.
        let open = self
            .compute_groups
            .values_mut()
            .find(|group| group.collector == Some(id) && group.resolution.is_none());
        if let Some(group) = open {
            if !proven
                || self
                    .admissions
                    .values()
                    .any(|admission| admission.launch == id && admission.completion.is_none())
            {
                return Err(Refused);
            }
            group.resolution = Some(GroupResolution::CollectorGone {
                deletion: invocation,
            });
        }
        deletion.completion = Some(completion);
        Ok(())
    }
    pub fn admit(
        &mut self,
        launch: Uuid,
        permit: Uuid,
        authentication_original: Value,
    ) -> Result<(), Refused> {
        self.valid()?;
        let invocation: Uuid =
            serde_json::from_value(authentication_original["invocation"].clone())
                .map_err(|_| Refused)?;
        let policy: Policy =
            serde_json::from_value(authentication_original["serving_policy"].clone())
                .map_err(|_| Refused)?;
        let clock: ClockFact =
            serde_json::from_value(authentication_original["authentication_clock"].clone())
                .map_err(|_| Refused)?;
        policy.validate()?;
        clock.validate()?;
        if invocation.is_nil()
            || self.closing
            || self
                .compute_groups
                .values()
                .any(|group| group.collector == Some(launch) && group.resolution.is_some())
            || permit.is_nil()
            || self
                .launches
                .get(&launch)
                .is_some_and(|launch| launch.deletion.is_some())
            || self.admissions.len() >= 128
            || self
                .launches
                .get(&launch)
                .and_then(|l| l.originals.as_ref())
                .is_none()
            || self.accepted_policy.as_ref().is_some_and(|p| *p != policy)
            || self
                .last_authentication_clock
                .as_ref()
                .is_some_and(|previous| !clock.follows(previous))
        {
            return Err(Refused);
        }
        if self.admissions.contains_key(&permit) {
            return Err(Refused);
        }
        // One reader at a time in a launch. A second one's finish was recorded
        // and answered Refused for ever, because the first had already ended the
        // group (review d7de930e F1, 68e53553).
        if self
            .admissions
            .values()
            .any(|known| known.launch == launch && known.completion.is_none())
        {
            return Err(Refused);
        }
        let authentication_original = fingerprint_tokens(authentication_original)?;
        self.accepted_policy = Some(policy);
        self.last_authentication_clock = Some(clock);
        self.admissions.insert(
            permit,
            Admission {
                launch,
                authentication_original,
                authorization_invocation: invocation,
                reader: None,
                completion: None,
            },
        );
        Ok(())
    }
    pub fn begin(&mut self, launch: Uuid, permit: Uuid, invocation: Uuid) -> Result<(), Refused> {
        self.valid()?;
        if self
            .compute_groups
            .values()
            .any(|group| group.collector == Some(launch) && group.resolution.is_some())
        {
            return Err(Refused);
        }
        let admission = self.admissions.get_mut(&permit).ok_or(Refused)?;
        if invocation.is_nil()
            || admission.launch != launch
            || admission.reader.is_some()
            || admission.completion.is_some()
            || self.closure.is_some()
        {
            return Err(Refused);
        }
        admission.reader = Some(invocation);
        Ok(())
    }
    pub fn finish(&mut self, permit: Uuid, completion: Value) -> Result<(), Refused> {
        self.valid()?;
        let admission = self.admissions.get_mut(&permit).ok_or(Refused)?;
        let invocation: Uuid =
            serde_json::from_value(completion["invocation"].clone()).map_err(|_| Refused)?;
        if invocation.is_nil()
            || Some(invocation)
                != admission
                    .reader
                    .or(Some(admission.authorization_invocation))
        {
            return Err(Refused);
        }
        match &admission.completion {
            Some(known) if *known == completion => Ok(()),
            Some(_) => Err(Refused),
            None => {
                admission.completion = Some(completion);
                Ok(())
            }
        }?;
        let launch = admission.launch;
        if admission.reader.is_some() {
            let groups = self
                .compute_groups
                .iter()
                .filter_map(|(id, group)| (group.collector == Some(launch)).then_some(*id))
                .collect::<Vec<_>>();
            for group in groups {
                self.finish_compute_group(group, permit)?;
            }
        }
        Ok(())
    }
    /// A refused drain is still a durable transition to closing. The adapter
    /// must persist it; it may never discard the transition on Err.
    pub fn seal(&mut self, policy: &Policy, clock: &ClockFact) -> Result<(), Refused> {
        self.valid()?;
        policy.validate()?;
        clock.validate()?;
        if self.accepted_policy.as_ref().is_some_and(|p| p != policy) {
            return Err(Refused);
        }
        if self
            .last_authentication_clock
            .as_ref()
            .is_some_and(|previous| !clock.follows(previous))
        {
            return Err(Refused);
        }
        if let Some(closure) = &self.closure {
            return if closure.policy == *policy {
                Ok(())
            } else {
                Err(Refused)
            };
        }
        // Stop new compute admissions durably, but do not close the existing
        // collector/body route while a pre-admitted compute group still owes
        // collection. Native attempts and originals survive process restart.
        self.compute_groups_closing = true;
        if self
            .compute_groups
            .values()
            .any(|group| group.resolution.is_none())
        {
            return Err(Refused);
        }
        self.closing = true;
        // A launch is unresolved until its Pod was pinned, or it was proven
        // gone without one, and while its deletion is not known to be over.
        if self
            .launches
            .values()
            .any(|launch| match (&launch.deletion, launch.pod()) {
                (Some(deletion), _) => deletion.completion.is_none(),
                (None, pod) => pod.is_none(),
            })
            || self.admissions.values().any(|a| a.completion.is_none())
        {
            return Err(Refused);
        }
        let expiry = clock
            .unix_seconds
            .checked_add(policy.max_lifetime_seconds)
            .and_then(|n| n.checked_add(policy.future_tolerance_seconds))
            .ok_or(Refused)?;
        self.closure = Some(Closure {
            schema: if self.compute_groups.is_empty() { 2 } else { 3 },
            installation: self.installation,
            generation: self.generation,
            revision: Uuid::new_v4(),
            seal: clock.clone(),
            policy: policy.clone(),
            collectors: self
                .launches
                .iter()
                .map(|(id, l)| Collector {
                    id: *id,
                    intent: l.intent.clone(),
                    job: l.job().cloned().unwrap_or_default(),
                    pod: l.pod().cloned(),
                    deletion: l.deletion.clone(),
                })
                .collect(),
            completed_admissions: self
                .admissions
                .iter()
                .filter_map(|(id, a)| {
                    a.completion.clone().map(|v| {
                        (
                            *id,
                            if self.compute_groups.is_empty() {
                                v
                            } else {
                                serde_json::json!({"launch":a.launch,"completion":v})
                            },
                        )
                    })
                })
                .collect(),
            compute_groups: self.compute_groups.clone(),
            accepted_authority_expires_at: expiry,
        });
        Ok(())
    }
    pub fn closure(&self) -> Result<&Closure, Refused> {
        self.closure.as_ref().ok_or(Refused)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    impl Generation {
        /// A launch with no group, as a store could keep one before every
        /// launch was linked to its group (68e53553). Nothing but a test makes
        /// one now. A test that judges a launch alone starts from one, because
        /// an unfinished group would hold each seal before the launch does.
        pub(super) fn unlinked(&mut self, launch: Uuid, intent: Value) {
            self.launches.insert(
                launch,
                Launch {
                    intent,
                    creation_started: false,
                    original_job: None,
                    originals: None,
                    deletion: None,
                },
            );
        }
    }
    /// A group admitted for `launch`'s nonce and sent.
    fn started_group(state: &mut Generation, launch: Uuid) -> Uuid {
        let group = Uuid::new_v4();
        state
            .register_compute_group(group, json!({"run":group,"nonce":launch}))
            .unwrap();
        state.start_compute_group(group).unwrap();
        group
    }

    /// One group, one collector (68e53553, S4). Every refusal leaves the
    /// generation as it was.
    #[test]
    fn a_group_is_linked_once_to_the_collector_its_own_intent_names() {
        let launch = Uuid::new_v4();
        let job = || json!({"kind":"Job"});
        let refused = |what: &str, change: &dyn Fn(&mut Generation, Uuid)| {
            let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
            let group = started_group(&mut state, launch);
            change(&mut state, group);
            let before = serde_json::to_value(&state).unwrap();
            assert_eq!(
                state.register_group_collector(group, launch, job()),
                Err(Refused),
                "{what}"
            );
            assert_eq!(serde_json::to_value(&state).unwrap(), before, "{what}");
        };
        type Change = fn(&mut ComputeGroup);
        for (what, change) in [
            ("not sent", (|g| g.attempt_started = false) as Change),
            ("no nonce", |g| g.intent = json!({})),
            ("another nonce", |g| {
                g.intent["nonce"] = json!(Uuid::from_u128(1))
            }),
            ("another collector", |g| {
                g.collector = Some(Uuid::from_u128(1))
            }),
            ("ended", |g| {
                let permit = Uuid::from_u128(1);
                g.resolution = Some(GroupResolution::CollectionEnded { permit })
            }),
            ("linked, its launch lost", |g| {
                g.collector = serde_json::from_value(g.intent["nonce"].clone()).unwrap()
            }),
        ] {
            refused(what, &|state, group| {
                change(state.compute_groups.get_mut(&group).unwrap())
            });
        }
        refused("no such group", &|state, _| state.compute_groups.clear());
        refused("closing", &|state, _| state.closing = true);
        refused("linked to another group", &|state, group| {
            let mut other = state.compute_groups[&group].clone();
            other.collector = Some(launch);
            state.compute_groups.insert(Uuid::from_u128(2), other);
        });
        refused("a launch already kept", &|state, _| {
            state.unlinked(launch, job())
        });
        refused("full", &|state, _| {
            (1..=64).for_each(|n| state.unlinked(Uuid::from_u128(n), job()))
        });

        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = started_group(&mut state, launch);
        let other = started_group(&mut state, launch);
        let nil = started_group(&mut state, Uuid::nil());
        assert_eq!(
            state.register_group_collector(nil, Uuid::nil(), job()),
            Err(Refused)
        );
        // Asked to close, it takes no new group and still this collector.
        assert_eq!(state.seal(&policy(), &clock(1000)), Err(Refused));
        state
            .register_group_collector(group, launch, job())
            .unwrap();
        assert_eq!(state.compute_groups[&group].collector, Some(launch));
        let linked = serde_json::to_value(&state).unwrap();
        // Again is the same link; another intent, or another group reserved
        // under the same nonce, is refused.
        state
            .register_group_collector(group, launch, job())
            .unwrap();
        for (group, intent) in [(group, json!({"kind":"Pod"})), (other, job())] {
            assert_eq!(
                state.register_group_collector(group, launch, intent),
                Err(Refused)
            );
        }
        assert_eq!(serde_json::to_value(&state).unwrap(), linked);
    }

    #[test]
    fn legacy_group_free_closure_retains_its_original_serialized_shape() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let launch = Uuid::new_v4();
        state.unlinked(launch, json!({"legacy":"original intent"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        state.seal(&policy(), &clock(1000)).unwrap();
        let mut legacy = serde_json::to_value(state.closure().unwrap()).unwrap();
        legacy["collectors"][0]
            .as_object_mut()
            .unwrap()
            .remove("id");
        assert!(legacy.get("compute_groups").is_none());
        let decoded: Closure = serde_json::from_value(legacy.clone()).unwrap();
        decoded.validate_bound(&policy()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
    }

    #[test]
    fn an_authentication_original_keeps_a_fingerprint_and_never_a_token() {
        let kept = fingerprint_tokens(json!({"original":{"token":"a.b.sig","expires":600,
            "before":[{"token":"c.d.other"},null]}}));
        let expected = json!({"original":{"token_sha256":files::hash(b"a.b.sig"),"expires":600,
            "before":[{"token_sha256":files::hash(b"c.d.other")},null]}});
        assert_eq!(kept, Ok(expected));
        let plain = json!({"invocation":"one","path":"token","host":"a.b.c","cut":"eyJ...",
            "body_base64":"eyJhIjoxfQ=="});
        assert_eq!(fingerprint_tokens(plain.clone()), Ok(plain));
        for refused in [
            json!({"token":""}),
            json!({"token":"a.b."}),
            json!({"token":null}),
            json!({"token":{"raw":"a.b.sig"}}),
            json!({"token":"a.b.sig","deep":[{"sig":1}]}),
            json!({"token":"a.b.sig\n"}),
            json!({"token":" a.b.sig"}),
            json!({"authorization":"Bearer eyJh.b.sig"}),
            json!([{"eyJh.b.sig":1}]),
        ] {
            assert_eq!(
                fingerprint_tokens(refused.clone()),
                Err(Refused),
                "{refused}"
            );
        }
    }

    #[test]
    fn pending_compute_drains_through_its_original_collection_route_before_seal() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let launch = Uuid::new_v4();
        let intent = json!({"original":"group","nonce":launch});
        state.register_compute_group(group, intent.clone()).unwrap();
        state.start_compute_group(group).unwrap();
        assert!(state.completed_compute_group(group).is_err());
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        let mut state: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(
            state.cancel_compute_group(group).is_err(),
            "an unknown native attempt cannot disappear through cancellation"
        );
        state
            .register_group_collector(group, launch, json!({"collector":"original"}))
            .unwrap();
        assert!(
            state
                .register_group_collector(group, Uuid::new_v4(), json!({"collector":"replacement"}))
                .is_err()
        );
        state.reserve_create(launch).unwrap();
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(1001),"token":"synthetic original"})).unwrap();
        assert!(state.finish_compute_group(group, permit).is_err());
        assert!(state.finish_compute_group(group, Uuid::new_v4()).is_err());
        state.begin(launch, permit, permit).unwrap();
        assert!(state.completed_compute_group(group).is_err());
        assert!(state.seal(&policy(), &clock(1002)).is_err());
        state
            .finish(
                permit,
                json!({"invocation":permit,"authority_end":"actual collection callback joined"}),
            )
            .unwrap();
        // A publication may observe this one completed group without sealing
        // unrelated groups or retiring the whole serving TLS generation.
        let completed = state.completed_compute_group(group).unwrap();
        assert_eq!(completed.installation(), state.installation);
        assert_eq!(completed.generation(), state.generation);
        assert_eq!(completed.group(), group);
        assert_eq!(completed.collector(), launch);
        assert_eq!(completed.permit(), permit);
        assert_eq!(completed.intent(), &intent);
        assert_eq!(completed.completion()["invocation"], json!(permit));
        assert!(state.completed_compute_group(Uuid::new_v4()).is_err());
        let mut corrupt = state.clone();
        let mut pending = corrupt.admissions[&permit].clone();
        pending.completion = None;
        corrupt.admissions.insert(Uuid::new_v4(), pending);
        assert!(corrupt.completed_compute_group(group).is_err());
        let mut corrupt = state.clone();
        corrupt.admissions.get_mut(&permit).unwrap().reader = None;
        assert!(corrupt.completed_compute_group(group).is_err());
        let mut corrupt = state.clone();
        corrupt.admissions.get_mut(&permit).unwrap().completion =
            Some(json!({"invocation":Uuid::new_v4()}));
        assert!(corrupt.completed_compute_group(group).is_err());
        let mut corrupt = state.clone();
        corrupt
            .compute_groups
            .insert(Uuid::new_v4(), corrupt.compute_groups[&group].clone());
        assert!(corrupt.completed_compute_group(group).is_err());

        // Finishing the actual owned reader must discharge its linked group
        // in the same durable transition, without another caller round trip.
        state.seal(&policy(), &clock(1003)).unwrap();
        state.finish_compute_group(group, permit).unwrap();
        assert_eq!(
            state.closure().unwrap().validate_bound(&policy()).unwrap(),
            1633
        );
        let mut forged = state.closure().unwrap().clone();
        forged.completed_admissions.insert(
            permit,
            json!({"launch":Uuid::new_v4(),"completion":{"authority_end":"different collector"}}),
        );
        assert!(
            forged.validate_bound(&policy()).is_err(),
            "a callback for a different collector cannot clear this compute group"
        );
        let mut duplicated = state.closure().unwrap().clone();
        duplicated
            .compute_groups
            .insert(Uuid::new_v4(), duplicated.compute_groups[&group].clone());
        assert!(
            duplicated.validate_bound(&policy()).is_err(),
            "one callback cannot discharge two groups"
        );
        assert!(state.start_compute_group(group).is_err());
        assert!(state.cancel_compute_group(group).is_err());
    }

    /// What a launch declares of its collector's Job, and that Job as the
    /// cluster keeps it: under its own uid, with the label it lists its Pods by.
    pub(in crate::credentials) fn declared() -> Value {
        json!({"apiVersion":"batch/v1","kind":"Job",
            "metadata":{"name":"the-collector","namespace":"boss-dev"}})
    }
    pub(in crate::credentials) fn native_job(uid: &str) -> Value {
        let mut job = declared();
        job["metadata"]["uid"] = json!(uid);
        job["spec"] =
            json!({"selector":{"matchLabels":{"batch.kubernetes.io/controller-uid":uid}}});
        job
    }
    pub(in crate::credentials) fn native_pod(uid: &str) -> Value {
        json!({"metadata":{"name":"the-collector-x7k2p","uid":uid}})
    }
    /// The cluster's 404 for each of the two, as boss-dev answered a name that
    /// does not exist (v1.36.2, read 2026-12-27). A core Pod has no group.
    fn job_404() -> Value {
        json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure",
            "message":"jobs.batch \"the-collector\" not found","reason":"NotFound",
            "details":{"name":"the-collector","group":"batch","kind":"jobs"},"code":404})
    }
    fn pod_404() -> Value {
        json!({"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure",
            "message":"pods \"the-collector-x7k2p\" not found","reason":"NotFound",
            "details":{"name":"the-collector-x7k2p","kind":"pods"},"code":404})
    }
    /// The completion `stop` records: each original, and both names read
    /// absent twice.
    pub(super) fn gone(invocation: Uuid, job: &str, pod: &str) -> Value {
        let round = json!([job_404(), pod_404()]);
        json!({"schema":1,"invocation":invocation,"original_job_uid":job,"original_pod_uid":pod,
            "absence_rounds":[round,round]})
    }
    /// A 404 that is not the cluster's own for the one object it was asked
    /// for: each field of it wrong, or not there.
    const FOREIGN_404: [(&str, &str); 7] = [
        ("details/name", "another"),
        ("details/kind", "secrets"),
        ("details/group", "apps"),
        ("apiVersion", "v2"),
        ("kind", "Job"),
        ("status", "Success"),
        ("reason", "Forbidden"),
    ];
    /// `proof` with each of those in place of the 404 at `read`. No group is
    /// what a Pod's 404 has, so there only another one is wrong.
    fn with_foreign_404(proof: &Value, read: &str) -> Vec<(String, Value)> {
        let mut proofs = Vec::new();
        for (field, wrong) in FOREIGN_404 {
            for word in [json!(wrong), Value::Null] {
                let mut less = proof.clone();
                let status = less.pointer_mut(read).unwrap();
                let pod = status["details"]["kind"] == "pods";
                let (at, last) = field.rsplit_once('/').map_or(("", field), |(a, b)| (a, b));
                let at = if at.is_empty() {
                    status
                } else {
                    &mut status[at]
                };
                match (&word, pod && last == "group") {
                    (Value::Null, true) => continue,
                    (Value::Null, false) => {
                        at.as_object_mut().unwrap().remove(last).unwrap();
                    }
                    _ => at[last] = word.clone(),
                }
                proofs.push((format!("{read}/{field} {word}"), less));
            }
        }
        proofs
    }
    pub(super) fn delete_of(job: &str) -> Value {
        json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":job},"propagationPolicy":"Foreground"})
    }

    /// A collector that ended without a finished read ends its group once it
    /// is proven gone, in the transition that keeps the proof (68e53553, S4).
    /// Nothing less ends it, and it is never read as a collection.
    #[test]
    fn a_collector_proven_gone_ends_its_group_without_a_collection() {
        let launch = Uuid::new_v4();
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = started_group(&mut state, launch);
        state
            .register_group_collector(group, launch, declared())
            .unwrap();
        state.reserve_create(launch).unwrap();
        assert!(state.collector(launch).unwrap().is_none());
        assert!(state.collector(Uuid::new_v4()).is_err());
        let (job, pod) = (native_job("job"), native_pod("pod"));
        state.created(launch, job.clone(), pod.clone()).unwrap();
        let kept = state.collector(launch).unwrap().unwrap();
        assert_eq!((kept.id, kept.job, kept.pod), (launch, job, Some(pod)));
        assert!(kept.deletion.is_none());

        let invocation = Uuid::new_v4();
        let refused = |state: &mut Generation, completion: Value, what: &str| {
            let before = serde_json::to_value(&*state).unwrap();
            assert_eq!(
                state.finish_delete(launch, invocation, completion),
                Err(Refused),
                "{what}"
            );
            assert_eq!(serde_json::to_value(&*state).unwrap(), before, "{what}");
        };
        let proof = gone(invocation, "job", "pod");
        refused(&mut state, proof.clone(), "no DELETE was reserved");
        state
            .start_delete(launch, invocation, delete_of("job"))
            .unwrap();
        assert_eq!(state.seal(&policy(), &clock(1000)), Err(Refused));
        for (pointer, word) in [
            ("/invocation", json!(Uuid::from_u128(1))),
            ("/original_job_uid", json!("another")),
            ("/original_pod_uid", json!("another")),
            ("/absence_rounds", json!([])),
            // One whole round is one look, and nothing says it stayed so
            // (review b374044a N4).
            ("/absence_rounds", json!([proof["absence_rounds"][0]])),
            ("/absence_rounds/1", json!([])),
            ("/absence_rounds/0/0/code", json!(200)),
            ("/absence_rounds/1/1/code", json!(503)),
            ("/absence_rounds/1/1/reason", json!("Forbidden")),
            ("/absence_rounds/0/1/details/kind", json!("jobs")),
        ] {
            let mut less = proof.clone();
            *less.pointer_mut(pointer).unwrap() = word;
            refused(&mut state, less, pointer);
        }
        for read in ["/absence_rounds/0/0", "/absence_rounds/1/1"] {
            for (what, less) in with_foreign_404(&proof, read) {
                refused(&mut state, less, &what);
            }
        }
        // A reader still holding the login's route is no end, whoever kept it.
        let mut read = state.clone();
        read.admissions.insert(
            Uuid::new_v4(),
            Admission {
                launch,
                authentication_original: json!({}),
                authorization_invocation: Uuid::from_u128(1),
                reader: None,
                completion: None,
            },
        );
        refused(&mut read, proof.clone(), "a reader is outstanding");

        for _ in 0..2 {
            state
                .finish_delete(launch, invocation, proof.clone())
                .unwrap();
        }
        let kept = serde_json::to_value(&state.compute_groups[&group]).unwrap();
        assert_eq!(
            kept["resolution"],
            json!({"CollectorGone":{"deletion":invocation}})
        );
        assert!(state.completed_compute_group(group).is_err());
        assert!(state.start_compute_group(group).is_err());
        assert!(state.cancel_compute_group(group).is_err());
        state.seal(&policy(), &clock(1001)).unwrap();
        let closure = state.closure().unwrap();
        closure.validate_bound(&policy()).unwrap();

        // A closure read back clears the group only by that collector's own
        // recorded end.
        let forged = |what: &str, change: &dyn Fn(&mut Closure)| {
            let mut forged = closure.clone();
            change(&mut forged);
            assert!(forged.validate_bound(&policy()).is_err(), "{what}");
        };
        forged("no recorded end", &|c| c.collectors[0].deletion = None);
        forged("another end", &|c| {
            c.collectors[0].deletion.as_mut().unwrap().invocation = Uuid::from_u128(1)
        });
        for read in ["/absence_rounds/1/0", "/absence_rounds/0/1"] {
            for (what, less) in with_foreign_404(&proof, read) {
                forged(&what, &|c| {
                    c.collectors[0].deletion.as_mut().unwrap().completion = Some(less.clone())
                });
            }
        }
        forged("not sent", &|c| {
            c.compute_groups.get_mut(&group).unwrap().attempt_started = false
        });
        forged("no collector", &|c| {
            c.compute_groups.get_mut(&group).unwrap().collector = None
        });
        forged("one end for two groups", &|c| {
            let twice = c.compute_groups[&group].clone();
            c.compute_groups.insert(Uuid::from_u128(2), twice);
        });
    }

    /// The completion `stop` records for a collector whose broker was lost
    /// before its Pod was pinned: the Job read absent and its Pods listed whole
    /// and empty, twice.
    pub(super) fn unpinned_gone(invocation: Uuid, job: &str) -> Value {
        let round = json!([job_404(),
            {"job_uid":job,"pods":{"kind":"PodList","apiVersion":"v1","metadata":{"resourceVersion":"9"},"items":[]}}]);
        json!({"schema":1,"invocation":invocation,"original_job_uid":job,"original_pod_uid":null,
            "absence_rounds":[round,round]})
    }

    /// A Job whose Pod was never pinned names no Pod to prove gone, and its
    /// group stayed open for ever (68e53553, S4). It ends on two whole empty
    /// lists of that Job's Pods, each read after the Job was read absent, and
    /// on nothing less. No reader was admitted for it, and none is after.
    #[test]
    fn a_collector_whose_pod_was_never_pinned_ends_its_group_on_two_empty_lists() {
        let launch = Uuid::new_v4();
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = started_group(&mut state, launch);
        state
            .register_group_collector(group, launch, declared())
            .unwrap();
        state.reserve_create(launch).unwrap();
        let invocation = Uuid::new_v4();
        assert!(
            state.collector(launch).unwrap().is_none()
                && state
                    .start_delete(launch, invocation, delete_of("job"))
                    .is_err(),
            "a CREATE whose Job was never seen may still land"
        );
        state.job_created(launch, native_job("job")).unwrap();
        let kept = state.collector(launch).unwrap().unwrap();
        assert_eq!((kept.job, kept.pod), (native_job("job"), None));
        assert!(
            state
                .start_delete(launch, invocation, delete_of("another"))
                .is_err()
        );

        // The Pod pinned after the stop read that there was none: that Pod is
        // the one to prove gone, and an empty list says nothing of it.
        let mut raced = state.clone();
        raced
            .created(launch, native_job("job"), native_pod("pod"))
            .unwrap();
        raced
            .start_delete(launch, invocation, delete_of("job"))
            .unwrap();
        let proof = unpinned_gone(invocation, "job");
        assert!(
            raced
                .finish_delete(launch, invocation, proof.clone())
                .is_err()
        );
        raced
            .finish_delete(launch, invocation, gone(invocation, "job", "pod"))
            .unwrap();

        state
            .start_delete(launch, invocation, delete_of("job"))
            .unwrap();
        let refused = |state: &mut Generation, completion: Value, what: &str| {
            let before = serde_json::to_value(&*state).unwrap();
            assert_eq!(
                state.finish_delete(launch, invocation, completion),
                Err(Refused),
                "{what}"
            );
            assert_eq!(state.seal(&policy(), &clock(1000)), Err(Refused), "{what}");
            let mut after = serde_json::to_value(&*state).unwrap();
            after["compute_groups_closing"] = before["compute_groups_closing"].clone();
            assert_eq!(after, before, "{what}");
        };
        let less = |pointer: &str, word: Value| {
            let mut less = proof.clone();
            match pointer.rsplit_once('/') {
                Some((parent, field)) if less.pointer(pointer).is_none() => {
                    less.pointer_mut(parent).unwrap()[field] = word
                }
                _ => *less.pointer_mut(pointer).unwrap() = word,
            }
            less
        };
        let pod = native_pod("pod");
        for (pointer, word) in [
            ("/invocation", json!(Uuid::from_u128(1))),
            ("/original_job_uid", json!("another")),
            ("/original_pod_uid", json!("pod")),
            ("/absence_rounds", json!([])),
            ("/absence_rounds", json!([proof["absence_rounds"][0]])),
            ("/absence_rounds/0/0/code", json!(200)),
            ("/absence_rounds/1/0/details/kind", json!("pods")),
            ("/absence_rounds/0/1/job_uid", json!("another")),
            ("/absence_rounds/1/1/job_uid", json!(null)),
            ("/absence_rounds/0/1/pods/items", json!([pod])),
            ("/absence_rounds/1/1/pods/items", json!([pod, pod])),
            ("/absence_rounds/1/1/pods/items", json!(null)),
            ("/absence_rounds/1/1/pods", json!({"items":[]})),
            ("/absence_rounds/1/1/pods/kind", json!("JobList")),
            ("/absence_rounds/1/1/pods/apiVersion", json!("v2")),
            (
                "/absence_rounds/1/1/pods/metadata/resourceVersion",
                json!(""),
            ),
            ("/absence_rounds/1/1/pods/metadata/continue", json!("more")),
            (
                "/absence_rounds/1/1/pods/metadata/remainingItemCount",
                json!(1),
            ),
        ] {
            refused(&mut state, less(pointer, word), pointer);
        }
        // Nor is it gone by a 404 that is of something else, or that does not
        // say of what it is (review 6f4e7314 F2).
        for read in ["/absence_rounds/0/0", "/absence_rounds/1/0"] {
            for (what, less) in with_foreign_404(&proof, read) {
                refused(&mut state, less, &what);
            }
        }
        refused(
            &mut state,
            gone(invocation, "job", "pod"),
            "a Pod nothing pinned",
        );
        // An empty list says nothing of a Job whose Pods carry another label.
        for selector in [json!(null), json!({"matchLabels":{"job-name":"job"}})] {
            let mut other = state.clone();
            other
                .launches
                .get_mut(&launch)
                .unwrap()
                .original_job
                .as_mut()
                .unwrap()["spec"]["selector"] = selector;
            refused(&mut other, proof.clone(), "listed by another label");
        }
        // Its stop began, so no Pod is pinned any more, and no reader enters.
        assert!(
            state
                .created(launch, native_job("job"), native_pod("pod"))
                .is_err()
        );
        let admit = |state: &mut Generation| {
            let permit = Uuid::new_v4();
            state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900)}))
        };
        assert_eq!(admit(&mut state), Err(Refused));

        for _ in 0..2 {
            state
                .finish_delete(launch, invocation, proof.clone())
                .unwrap();
        }
        let kept = serde_json::to_value(&state.compute_groups[&group]).unwrap();
        assert_eq!(
            kept["resolution"],
            json!({"CollectorGone":{"deletion":invocation}})
        );
        assert_eq!(admit(&mut state), Err(Refused));
        assert!(state.completed_compute_group(group).is_err());
        state.seal(&policy(), &clock(1001)).unwrap();
        let closure = state.closure().unwrap();
        closure.validate_bound(&policy()).unwrap();
        let collector = &closure.collectors[0];
        assert_eq!(
            (&collector.job, &collector.pod),
            (&native_job("job"), &None)
        );
        // A closure read back holds such a collector only by its whole proof.
        for pointer in ["/absence_rounds/1", "/absence_rounds/1/1/pods/items"] {
            let mut forged = closure.clone();
            let deletion = forged.collectors[0].deletion.as_mut().unwrap();
            deletion.completion = Some(less(pointer, json!(null)));
            assert!(forged.validate_bound(&policy()).is_err(), "{pointer}");
        }
        for (what, less) in with_foreign_404(&proof, "/absence_rounds/1/0") {
            let mut forged = closure.clone();
            let deletion = forged.collectors[0].deletion.as_mut().unwrap();
            deletion.completion = Some(less);
            assert!(forged.validate_bound(&policy()).is_err(), "{what}");
        }
        for (field, wrong) in OTHER_JOB {
            let mut forged = closure.clone();
            *forged.collectors[0].job.pointer_mut(field).unwrap() = json!(wrong);
            assert!(forged.validate_bound(&policy()).is_err(), "{field}");
        }

        // A launch no group holds, as an older store could keep one, is not
        // taken as gone on less either.
        let mut alone = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        alone.unlinked(launch, declared());
        alone.job_created(launch, native_job("job")).unwrap();
        alone
            .start_delete(launch, invocation, delete_of("job"))
            .unwrap();
        assert_eq!(
            alone.finish_delete(launch, invocation, json!({"original":"proof"})),
            Err(Refused)
        );
        alone
            .finish_delete(launch, invocation, proof.clone())
            .unwrap();
        alone.seal(&policy(), &clock(1000)).unwrap();
        // Nor is it read back as gone on less, with no group to say so.
        let closure = alone.closure().unwrap();
        closure.validate_bound(&policy()).unwrap();
        for (what, less) in with_foreign_404(&proof, "/absence_rounds/0/0") {
            let mut forged = closure.clone();
            let deletion = forged.collectors[0].deletion.as_mut().unwrap();
            deletion.completion = Some(less);
            assert!(forged.validate_bound(&policy()).is_err(), "{what}");
        }
    }

    /// What makes a Job another one than the launch declared.
    const OTHER_JOB: [(&str, &str); 4] = [
        ("/metadata/namespace", "elsewhere"),
        ("/metadata/name", "another"),
        ("/apiVersion", "batch/v2"),
        ("/kind", "CronJob"),
    ];

    /// A 404 names no namespace, so nothing read later can tell a kept Job of
    /// another one. Its deletion is not reserved, with a Pod pinned or without
    /// (review 6f4e7314 F1).
    #[test]
    fn a_kept_job_its_launch_did_not_declare_reserves_no_deletion() {
        for pinned in [false, true] {
            for (field, wrong) in OTHER_JOB {
                for word in [json!(wrong), Value::Null] {
                    let what = format!("{field} {word}, Pod pinned: {pinned}");
                    let mut job = native_job("job");
                    *job.pointer_mut(field).unwrap() = word;
                    let launch = Uuid::new_v4();
                    let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
                    state.unlinked(launch, declared());
                    if pinned {
                        state.created(launch, job, native_pod("pod")).unwrap();
                    } else {
                        state.job_created(launch, job).unwrap();
                    }
                    let before = serde_json::to_value(&state).unwrap();
                    let asked = state.start_delete(launch, Uuid::new_v4(), delete_of("job"));
                    assert!(asked.is_err(), "{what}");
                    assert_eq!(serde_json::to_value(&state).unwrap(), before, "{what}");
                }
            }
        }
        // Two that say nothing of a name are not the same one.
        let launch = Uuid::new_v4();
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        state.unlinked(launch, json!({"kind":"Job"}));
        let nameless = json!({"kind":"Job","metadata":{"uid":"job"}});
        state.job_created(launch, nameless).unwrap();
        let asked = state.start_delete(launch, Uuid::new_v4(), delete_of("job"));
        assert!(asked.is_err());
    }

    /// The end of a collection stands. The collector's later removal is kept
    /// beside it and does not take its place.
    #[test]
    fn a_collector_gone_after_its_read_leaves_the_collection_as_the_end() {
        let launch = Uuid::new_v4();
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = started_group(&mut state, launch);
        state
            .register_group_collector(group, launch, declared())
            .unwrap();
        state.reserve_create(launch).unwrap();
        state
            .created(launch, native_job("job"), native_pod("pod"))
            .unwrap();
        let permit = Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900)})).unwrap();
        state.begin(launch, permit, permit).unwrap();
        state.finish(permit, json!({"invocation":permit})).unwrap();
        let ended = state.compute_groups[&group].clone();
        let invocation = Uuid::new_v4();
        state
            .start_delete(launch, invocation, delete_of("job"))
            .unwrap();
        state
            .finish_delete(launch, invocation, gone(invocation, "job", "pod"))
            .unwrap();
        assert!(state.compute_groups[&group] == ended);
        assert_eq!(
            state.completed_compute_group(group).unwrap().permit(),
            permit
        );
        state.seal(&policy(), &clock(1000)).unwrap();
        state.closure().unwrap().validate_bound(&policy()).unwrap();
    }

    #[test]
    fn only_cancellation_before_any_compute_attempt_can_resolve_without_collection() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        state
            .register_compute_group(group, json!({"original":"never attempted"}))
            .unwrap();
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        state.cancel_compute_group(group).unwrap();
        state.cancel_compute_group(group).unwrap();
        assert!(state.start_compute_group(group).is_err());
        state.seal(&policy(), &clock(1001)).unwrap();
        assert!(state.closure().unwrap().validate_bound(&policy()).is_ok());
    }

    #[test]
    fn an_admitted_compute_group_holds_seal_after_restart_and_stops_new_admissions() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let group = Uuid::new_v4();
        let intent =
            json!({"run":Uuid::new_v4(),"nonce":group,"original":"protected compute group"});
        state.register_compute_group(group, intent.clone()).unwrap();
        let mut recovered: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(
            recovered.seal(&policy(), &clock(1000)).is_err(),
            "seal lost the admitted compute group's future collection route"
        );
        assert!(recovered.closure().is_err());
        assert!(
            recovered
                .register_compute_group(Uuid::new_v4(), json!({"new":"group"}))
                .is_err()
        );
        recovered.register_compute_group(group, intent).unwrap();
        assert!(
            recovered
                .register_compute_group(group, json!({"changed":"intent"}))
                .is_err()
        );
    }

    #[test]
    fn handoff_retains_a_real_future_bound_without_claiming_retirement_clearance() {
        let mut generation = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        generation.seal(&policy(), &clock(1000)).unwrap();
        let closure = generation.closure().unwrap();
        assert_eq!(closure.validate_bound(&policy()).unwrap(), 1630);
        assert!(closure.qualify(&policy(), &clock(1000)).is_err());
        assert!(closure.qualify(&policy(), &clock(1629)).is_err());
        assert!(closure.qualify(&policy(), &clock(1630)).is_ok());
        let mut successor_policy = policy();
        successor_policy.artifact_sha256 = "b".repeat(64);
        assert!(closure.validate_bound(&successor_policy).is_err());
        let mut forged = closure.clone();
        forged.accepted_authority_expires_at -= 1;
        assert!(forged.validate_bound(&policy()).is_err());
    }

    #[test]
    fn an_unknown_native_delete_holds_the_seal_and_preserves_its_original_owner() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let run = Uuid::new_v4();
        state.unlinked(run, declared());
        state
            .created(run, native_job("original-job"), native_pod("original-pod"))
            .unwrap();
        let invocation = Uuid::new_v4();
        let request = json!({"apiVersion":"v1","kind":"DeleteOptions","preconditions":{"uid":"original-job"},"propagationPolicy":"Foreground"});
        let operation = state
            .start_delete(run, invocation, request.clone())
            .unwrap();
        assert_eq!(operation.invocation, invocation);
        let reply = json!({"transport":"unknown","original":"whole native failure"});
        state.delete_reply(run, invocation, reply.clone()).unwrap();
        let mut reopened: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            reopened
                .start_delete(run, Uuid::new_v4(), request)
                .unwrap()
                .invocation,
            invocation
        );
        assert!(reopened.seal(&policy(), &clock(1000)).is_err());
        assert_eq!(
            reopened
                .start_delete(run, Uuid::new_v4(), operation.request)
                .unwrap()
                .reply,
            Some(reply)
        );
        assert!(
            reopened
                .finish_delete(run, Uuid::new_v4(), json!({"original":"proof"}))
                .is_err()
        );
        let completion = json!({"original":"whole native completion"});
        reopened
            .finish_delete(run, invocation, completion.clone())
            .unwrap();
        reopened.seal(&policy(), &clock(1000)).unwrap();
        let mut invalid = reopened.closure().unwrap().clone();
        assert!(invalid.qualify(&policy(), &clock(1630)).is_ok());
        invalid.collectors[0].deletion.as_mut().unwrap().completion = None;
        assert!(
            invalid.qualify(&policy(), &clock(1630)).is_err(),
            "a serialized pending delete must never qualify as closed"
        );
        assert_eq!(
            reopened.closure().unwrap().collectors[0]
                .deletion
                .as_ref()
                .unwrap()
                .completion,
            Some(completion)
        );
    }

    #[test]
    fn native_creation_is_reserved_once_even_after_a_lost_reply_and_reopen() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let run = Uuid::new_v4();
        let intent = json!({"kind":"Job"});
        let group = started_group(&mut state, run);
        let link =
            |state: &mut Generation| state.register_group_collector(group, run, intent.clone());
        link(&mut state).unwrap();
        state.reserve_create(run).unwrap();
        let mut missing = serde_json::to_value(&state).unwrap();
        missing["launches"][run.to_string()]
            .as_object_mut()
            .unwrap()
            .remove("creation_started");
        assert!(
            serde_json::from_value::<Generation>(missing).is_err(),
            "missing CREATE custody must not become permission to POST again"
        );
        let mut reopened: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        link(&mut reopened).unwrap();
        assert!(reopened.reserve_create(run).is_err());
        assert!(reopened.seal(&policy(), &clock(1000)).is_err());
    }

    #[test]
    fn original_job_receipt_is_pinned_before_its_pod_exists() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let run = Uuid::new_v4();
        state.unlinked(run, json!({"kind":"Job"}));
        state.reserve_create(run).unwrap();
        let original = json!({"kind":"Job","metadata":{"uid":"original"}});
        state.job_created(run, original.clone()).unwrap();
        let mut reopened: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(reopened.seal(&policy(), &clock(1000)).is_err());
        let mut current = original.clone();
        current["metadata"]["resourceVersion"] = json!("new-version");
        current["status"] = json!({"active":1});
        assert_eq!(reopened.job_created(run, current).unwrap(), original);
        let replacement = json!({"kind":"Job","metadata":{"uid":"replacement"}});
        assert!(reopened.job_created(run, replacement.clone()).is_err());
        assert!(
            reopened
                .created(run, replacement, json!({"pod":"replacement"}))
                .is_err()
        );
        reopened
            .created(run, original, json!({"pod":"original"}))
            .unwrap();
        reopened.seal(&policy(), &clock(1000)).unwrap();
    }

    #[test]
    fn a_seal_cannot_lose_granted_body_authority_or_an_unacknowledged_create() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900),"authenticated":"original"})).unwrap();
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        assert!(
            state
                .admit(launch, uuid::Uuid::new_v4(), json!({}))
                .is_err()
        );
        state
            .finish(permit, json!({"invocation":permit,"retained":true}))
            .unwrap();
        state.seal(&policy(), &clock(1000)).unwrap();
        assert!(
            state
                .register_compute_group(uuid::Uuid::new_v4(), json!({}))
                .is_err()
        );
        assert!(
            state
                .admit(launch, uuid::Uuid::new_v4(), json!({}))
                .is_err()
        );
        let restored: Generation =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert!(restored.closure().unwrap() == state.closure().unwrap());
        assert!(
            restored
                .closure()
                .unwrap()
                .qualify(&policy(), &clock(1629))
                .is_err()
        );
        assert!(
            restored
                .closure()
                .unwrap()
                .qualify(&policy(), &clock(1630))
                .is_ok()
        );
    }

    #[test]
    fn lost_create_acknowledgement_blocks_closure_and_sealing_never_reopens() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        assert!(
            state
                .register_compute_group(uuid::Uuid::new_v4(), json!({}))
                .is_err()
        );
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        state.seal(&policy(), &clock(1001)).unwrap();
        assert!(
            state
                .created(
                    launch,
                    json!({"job":"replacement"}),
                    json!({"pod":"original"})
                )
                .is_err()
        );
        let closure = state.closure().unwrap();
        let mut changed = policy();
        changed.artifact_sha256 = "c".repeat(64);
        assert!(closure.qualify(&changed, &clock(2000)).is_err());
        let mut reversed = clock(2000);
        reversed.monotonic_nanos = 1;
        assert!(closure.qualify(&policy(), &reversed).is_err());
        let mut rebooted = clock(2000);
        rebooted.boot_id = "other-boot".into();
        assert!(closure.qualify(&policy(), &rebooted).is_err());
    }

    #[test]
    fn a_policy_change_cannot_rebind_previously_granted_body_authority() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900),"token":"synthetic-original"})).unwrap();
        state
            .finish(permit, json!({"invocation":permit,"retained":true}))
            .unwrap();
        let mut other = policy();
        other.artifact_sha256 = "e".repeat(64);
        assert!(state.seal(&other, &clock(1000)).is_err());
    }

    #[test]
    fn a_reversed_authentication_clock_cannot_shorten_the_seal_bound() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(1100),"token":"synthetic-original"})).unwrap();
        state
            .finish(permit, json!({"invocation":permit,"retained":true}))
            .unwrap();
        assert!(state.seal(&policy(), &clock(1000)).is_err());
    }

    #[test]
    fn an_authorized_body_slot_can_be_started_once_while_the_generation_drains() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900),"token":"synthetic-original"})).unwrap();
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        state.begin(launch, permit, permit).unwrap();
        let mut reopened: Generation =
            serde_json::from_value(serde_json::to_value(&state).unwrap()).unwrap();
        assert!(reopened.begin(launch, permit, permit).is_err());
        assert!(reopened.closure().is_err());
        reopened
            .finish(permit, json!({"invocation":permit,"body_finished":true}))
            .unwrap();
        reopened.seal(&policy(), &clock(1001)).unwrap();
        assert!(reopened.begin(launch, permit, permit).is_err());
    }

    /// Review f368e818 F1 (68e53553): admission is judged inside one launch. One
    /// abandoned reader must not refuse every other collector's reader.
    #[test]
    fn an_outstanding_reader_in_one_launch_does_not_refuse_another_launchs_reader() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for second in [900, 901] {
            let (group, launch) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            state
                .register_compute_group(group, json!({"group":second,"nonce":launch}))
                .unwrap();
            state.start_compute_group(group).unwrap();
            state
                .register_group_collector(group, launch, json!({"collector":second}))
                .unwrap();
            state
                .created(launch, json!({"job":second}), json!({"pod":second}))
                .unwrap();
            let permit = uuid::Uuid::new_v4();
            state.admit(launch, permit, json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(second),"token":"synthetic-original"})).unwrap();
            state.begin(launch, permit, permit).unwrap();
        }
    }

    #[test]
    fn an_old_authorization_future_cannot_finish_a_different_active_body_reader() {
        let mut state = Generation::new(uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let launch = uuid::Uuid::new_v4();
        state.unlinked(launch, json!({"intent":"original"}));
        state
            .created(launch, json!({"job":"original"}), json!({"pod":"original"}))
            .unwrap();
        let permit = uuid::Uuid::new_v4();
        state.admit(launch,permit,json!({"invocation":permit,"serving_policy":policy(),"authentication_clock":clock(900),"token":"synthetic-original"})).unwrap();
        let reader = uuid::Uuid::new_v4();
        state.begin(launch, permit, reader).unwrap();
        assert!(
            state
                .finish(
                    permit,
                    json!({"invocation":permit,"authority_end":"old-authorization-future-ended"})
                )
                .is_err()
        );
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        state
            .finish(
                permit,
                json!({"invocation":reader,"authority_end":"actual-reader-future-joined"}),
            )
            .unwrap();
        state.seal(&policy(), &clock(1001)).unwrap();
    }

    pub(super) fn clock(seconds: i64) -> ClockFact {
        ClockFact {
            unix_seconds: seconds,
            source: "CLOCK_REALTIME".into(),
            boot_id: "synthetic-boot".into(),
            monotonic_nanos: seconds as u64 * 1_000_000_000,
        }
    }
    pub(super) fn policy() -> Policy {
        Policy {
            artifact_sha256: "a".repeat(64),
            verifier_sha256: "b".repeat(64),
            issuer: "https://issuer.invalid".into(),
            audience: "private".into(),
            namespace: "boss-dev".into(),
            service_account: "collector".into(),
            max_lifetime_seconds: 600,
            future_tolerance_seconds: 30,
            expiry_grace_seconds: 0,
        }
    }
}
