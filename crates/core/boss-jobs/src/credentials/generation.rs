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
    async fn register(&self, launch: Uuid, intent: Value) -> Result<(), Refused>;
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
    CollectionEnded { permit: Uuid },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Collector {
    #[serde(default, skip_serializing_if = "Uuid::is_nil")]
    pub id: Uuid,
    pub intent: Value,
    pub job: Value,
    pub pod: Value,
    #[serde(default)]
    pub deletion: Option<Deletion>,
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
                })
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
    pub fn register_group_collector(
        &mut self,
        group: Uuid,
        launch: Uuid,
        intent: Value,
    ) -> Result<(), Refused> {
        self.valid()?;
        let known = self.compute_groups.get(&group).ok_or(Refused)?;
        if let Some(original) = known.collector {
            return if original == launch {
                self.register_inner(launch, intent, true)
            } else {
                Err(Refused)
            };
        }
        if known.resolution.is_some()
            || !known.attempt_started
            || self.launches.contains_key(&launch)
            || self
                .compute_groups
                .values()
                .any(|group| group.collector == Some(launch))
        {
            return Err(Refused);
        }
        self.register_inner(launch, intent, true)?;
        self.compute_groups
            .get_mut(&group)
            .ok_or(Refused)?
            .collector = Some(launch);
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
            Some(GroupResolution::CollectionEnded { .. }) => Ok(()),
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
    pub fn register(&mut self, id: Uuid, intent: Value) -> Result<(), Refused> {
        self.register_inner(id, intent, false)
    }
    fn register_inner(
        &mut self,
        id: Uuid,
        intent: Value,
        admitted_group: bool,
    ) -> Result<(), Refused> {
        self.valid()?;
        if id.is_nil() {
            return Err(Refused);
        }
        if let Some(known) = self.launches.get(&id) {
            return if known.intent == intent {
                Ok(())
            } else {
                Err(Refused)
            };
        }
        if self.closing
            || (self.compute_groups_closing && !admitted_group)
            || self.launches.len() >= 64
        {
            return Err(Refused);
        }
        self.launches.insert(
            id,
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
            None if self.closure.is_some() => Err(Refused),
            None => {
                launch.originals = Some(original);
                Ok(())
            }
        }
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
        let (job, _) = launch.originals.as_ref().ok_or(Refused)?;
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
        let deletion = self
            .launches
            .get_mut(&id)
            .and_then(|launch| launch.deletion.as_mut())
            .ok_or(Refused)?;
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
        if self.launches.values().any(|l| l.originals.is_none())
            || self.launches.values().any(|launch| {
                launch
                    .deletion
                    .as_ref()
                    .is_some_and(|deletion| deletion.completion.is_none())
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
                .map(|(id, l)| {
                    let (job, pod) = l.originals.clone().unwrap_or_default();
                    Collector {
                        id: *id,
                        intent: l.intent.clone(),
                        job,
                        pod,
                        deletion: l.deletion.clone(),
                    }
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

    #[test]
    fn legacy_group_free_closure_retains_its_original_serialized_shape() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let launch = Uuid::new_v4();
        state
            .register(launch, json!({"legacy":"original intent"}))
            .unwrap();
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
        state
            .register_compute_group(group, json!({"original":"group"}))
            .unwrap();
        state.start_compute_group(group).unwrap();
        assert!(state.completed_compute_group(group).is_err());
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        assert!(
            state
                .register(Uuid::new_v4(), json!({"new":"unlinked collector"}))
                .is_err()
        );
        let mut state: Generation =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(
            state.cancel_compute_group(group).is_err(),
            "an unknown native attempt cannot disappear through cancellation"
        );
        let launch = Uuid::new_v4();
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
        assert_eq!(completed.intent(), &json!({"original":"group"}));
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
        state.register(run, json!({"kind":"Job"})).unwrap();
        state
            .created(
                run,
                json!({"metadata":{"uid":"original-job"}}),
                json!({"metadata":{"uid":"original-pod"}}),
            )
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
        state.register(run, intent.clone()).unwrap();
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
        reopened.register(run, intent).unwrap();
        assert!(reopened.reserve_create(run).is_err());
        assert!(reopened.seal(&policy(), &clock(1000)).is_err());
    }

    #[test]
    fn original_job_receipt_is_pinned_before_its_pod_exists() {
        let mut state = Generation::new(Uuid::new_v4(), Uuid::new_v4());
        let run = Uuid::new_v4();
        state.register(run, json!({"kind":"Job"})).unwrap();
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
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
        assert!(state.register(uuid::Uuid::new_v4(), json!({})).is_err());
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
        assert!(state.seal(&policy(), &clock(1000)).is_err());
        assert!(state.register(uuid::Uuid::new_v4(), json!({})).is_err());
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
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
                .register_compute_group(group, json!({"group":second}))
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
        state
            .register(launch, json!({"intent":"original"}))
            .unwrap();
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
