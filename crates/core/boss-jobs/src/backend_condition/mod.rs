//! Inert account/backend observations for 2ae53ee2. This module neither
//! authenticates an observer nor grants admission; adapters and activation
//! remain separate obligations of accepted design 2dd0daf0.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::port::JobsError;

pub mod pool;

/// Reader contract for a jobs-side account condition fact (design 2dd0daf0).
pub const BACKEND_CONDITION_OBSERVED: &str = "jobs.backend_condition.observed";

/// Original columns of one selected audit row. The event ID belongs to the
/// audit envelope, and the observation ID remains in its payload.
#[derive(Debug, Clone, Copy)]
pub struct ObservationAuditRow<'a> {
    pub audit_id: i64,
    pub event_id: Uuid,
    pub source: &'a str,
    pub kind: &'a str,
    pub raw_payload: &'a [u8],
}

const OBSERVATION_SCHEMA: u8 = 1;
// The constructor bounds leave room for escaped metadata references and
// fixed fields within 4 KiB. Refuse larger retained records before decoding.
const MAX_RETAINED_OBSERVATION_BYTES: usize = 4 * 1024;

/// A verified registry binding supplied by an eventual trusted adapter.
/// Format validation here is not authentication or registry resolution.
/// The account is an opaque metadata reference, never a login or token.
/// Generation names the adapter's qualified binding, including its current
/// credential/controller witnesses; this kernel cannot establish those witnesses.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Binding {
    actor: String,
    account: String,
    harness: String,
    generation: String,
}

impl Binding {
    pub fn new(
        actor: impl Into<String>,
        account: impl Into<String>,
        harness: impl Into<String>,
        generation: impl Into<String>,
    ) -> Result<Self, &'static str> {
        let binding = Self {
            actor: actor.into(),
            account: account.into(),
            harness: harness.into(),
            generation: generation.into(),
        };
        if !crate::agents::types::is_agent_id(&binding.actor) {
            return Err("backend observation requires a canonical agent id");
        }
        for value in [
            &binding.actor,
            &binding.account,
            &binding.harness,
            &binding.generation,
        ] {
            if value.is_empty() || value.len() > 256 || !value.bytes().all(|b| b.is_ascii_graphic())
            {
                return Err("backend binding requires bounded nonempty metadata references");
            }
        }
        Ok(binding)
    }
}

/// Fixed observation states, not a tenant role or an authorization decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Condition {
    Usable,
    Exhausted,
    Unavailable,
    Unknown,
    AdministrativelyHeld,
}

/// Original sanitized evidence is retained elsewhere. A digest does not
/// establish that a provider was contacted or that a source is trusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    file: Uuid,
    sha256: String,
}

impl Evidence {
    pub fn new(file: Uuid, sha256: impl Into<String>) -> Result<Self, &'static str> {
        let sha256 = sha256.into();
        if file.is_nil()
            || sha256.len() != 64
            || !sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("backend observation requires an original file reference and SHA256");
        }
        Ok(Self { file, sha256 })
    }
}

/// Unvalidated constructor input. The observation has no writer, HTTP
/// route or provider classifier in this source slice.
pub struct ObservationFact {
    pub id: Uuid,
    pub binding: Binding,
    pub revision: u64,
    pub condition: Condition,
    pub reason: String,
    pub evidence: Evidence,
    pub observer: String,
    pub observer_generation: String,
    pub observed_at: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
    pub retry_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Observation {
    schema: u8,
    id: Uuid,
    binding: Binding,
    revision: u64,
    condition: Condition,
    reason: String,
    evidence: Evidence,
    observer: String,
    observer_generation: String,
    observed_at: DateTime<Utc>,
    valid_until: DateTime<Utc>,
    /// A backend-supplied check time; never an inferred recovery or retry grant.
    retry_at: Option<DateTime<Utc>>,
}

// Raw reader shapes stay private. Only the constructors can turn a parsed
// record into an observation that scoped replay can select.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedObservation {
    schema: u8,
    id: Uuid,
    binding: RetainedBinding,
    revision: u64,
    condition: Condition,
    reason: String,
    evidence: RetainedEvidence,
    observer: String,
    observer_generation: String,
    observed_at: DateTime<Utc>,
    valid_until: DateTime<Utc>,
    retry_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedBinding {
    actor: String,
    account: String,
    harness: String,
    generation: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedEvidence {
    file: Uuid,
    sha256: String,
}

fn code(value: &str) -> Result<(), &'static str> {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("backend observation requires a bounded reason or observer code");
    }
    Ok(())
}

impl Observation {
    pub fn new(fact: ObservationFact) -> Result<Self, &'static str> {
        if fact.id.is_nil() || fact.revision == 0 || fact.valid_until <= fact.observed_at {
            return Err(
                "backend observation requires identity, revision and a positive validity window",
            );
        }
        code(&fact.reason)?;
        code(&fact.observer_generation)?;
        if fact.observer.is_empty()
            || fact.observer.len() > 256
            || !fact.observer.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("backend observation requires a bounded observer reference");
        }
        Ok(Self {
            schema: OBSERVATION_SCHEMA,
            id: fact.id,
            binding: fact.binding,
            revision: fact.revision,
            condition: fact.condition,
            reason: fact.reason,
            evidence: fact.evidence,
            observer: fact.observer,
            observer_generation: fact.observer_generation,
            observed_at: fact.observed_at,
            valid_until: fact.valid_until,
            retry_at: fact.retry_at,
        })
    }

    pub fn condition(&self) -> Condition {
        self.condition
    }

    fn decode_retained(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_RETAINED_OBSERVATION_BYTES {
            return Err("retained backend observation exceeds its byte bound");
        }
        let record: RetainedObservation = serde_json::from_slice(bytes)
            .map_err(|_| "retained backend observation has an invalid record shape")?;
        if record.schema != OBSERVATION_SCHEMA {
            return Err("retained backend observation has an unsupported schema");
        }
        let binding = Binding::new(
            record.binding.actor,
            record.binding.account,
            record.binding.harness,
            record.binding.generation,
        )?;
        let evidence = Evidence::new(record.evidence.file, record.evidence.sha256)?;
        Self::new(ObservationFact {
            id: record.id,
            binding,
            revision: record.revision,
            condition: record.condition,
            reason: record.reason,
            evidence,
            observer: record.observer,
            observer_generation: record.observer_generation,
            observed_at: record.observed_at,
            valid_until: record.valid_until,
            retry_at: record.retry_at,
        })
    }
}

/// An explicit, bounded read view over exact full binding identities. It is
/// neither a list of retired generations nor proof that a binding is authorized.
/// The caller selects identities; lexical order and observation time do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingScope(BTreeSet<Binding>);

impl BindingScope {
    pub fn new(bindings: impl IntoIterator<Item = Binding>) -> Result<Self, &'static str> {
        let mut selected = BTreeSet::new();
        for binding in bindings {
            if !selected.contains(&binding) && selected.len() >= 4096 {
                return Err("backend observation scope exceeds its binding bound");
            }
            selected.insert(binding);
        }
        Ok(Self(selected))
    }

    pub fn bindings(&self) -> &BTreeSet<Binding> {
        &self.0
    }
}

/// Rebuildable latest observations for an explicit scope, not all history.
/// Historical generations remain in the immutable log and can be reconstructed
/// with another scope (cefea7ed). Nothing here retires or evicts an identity.
/// It holds no claim, pool quantity, credential or right to spend. A writer must
/// durably enforce the same revision comparison atomically with its event;
/// this module installs no such writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projection {
    scope: BindingScope,
    observations: BTreeMap<Binding, ProjectedBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectedBinding {
    latest: Observation,
    transition: Option<ConditionTransition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConditionTransitionKind {
    Stopped,
    Recovered,
}

/// Historical evidence for the latest material stop or recovery. The
/// original observation identifies the binding, revision and evidence.
/// Use the current reading to judge availability at a particular time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConditionTransition {
    pub kind: ConditionTransitionKind,
    pub observation: Observation,
}

impl Projection {
    pub fn new(scope: BindingScope) -> Self {
        Self {
            scope,
            observations: BTreeMap::new(),
        }
    }

    pub fn scope(&self) -> &BindingScope {
        &self.scope
    }

    pub fn apply(&self, observation: Observation) -> Result<Self, &'static str> {
        if !self.scope.0.contains(&observation.binding) {
            return Err("backend observation binding is outside the projection scope");
        }
        let previous = self.observations.get(&observation.binding);
        match previous.map(|binding| &binding.latest) {
            Some(previous) if previous == &observation => return Ok(self.clone()),
            Some(previous) => {
                if previous.revision.checked_add(1) != Some(observation.revision)
                    || observation.observed_at < previous.observed_at
                    || observation.id == previous.id
                {
                    return Err("backend observation conflicts with its exact predecessor");
                }
            }
            None if observation.revision != 1 => {
                return Err("backend observation is missing its predecessor");
            }
            None => {}
        }

        let previous_transition = previous.and_then(|binding| binding.transition.as_ref());
        let was_stopped =
            previous_transition.is_some_and(|edge| edge.kind == ConditionTransitionKind::Stopped);
        let kind = match (was_stopped, observation.condition) {
            (true, Condition::Usable) => Some(ConditionTransitionKind::Recovered),
            (
                false,
                Condition::Exhausted | Condition::Unavailable | Condition::AdministrativelyHeld,
            ) => Some(ConditionTransitionKind::Stopped),
            _ => None,
        };
        // Unknown and repeated observations preserve the last material
        // transition (2dd0daf0). Time-based qualification belongs to read.
        let transition = match kind {
            Some(kind) => Some(ConditionTransition {
                kind,
                observation: observation.clone(),
            }),
            None => previous_transition.cloned(),
        };
        let mut next = self.clone();
        next.observations.insert(
            observation.binding.clone(),
            ProjectedBinding {
                latest: observation,
                transition,
            },
        );
        Ok(next)
    }

    /// Fold every selected binding's full chain in supplied log order. This is
    /// a scoped view, not validation of excluded chains or a whole-log rebuild.
    /// Inputs are constructor-validated observations. Use `replay_retained`
    /// when the inputs are raw retained records.
    pub fn replay(
        scope: BindingScope,
        observations: impl IntoIterator<Item = Observation>,
    ) -> Result<Self, &'static str> {
        Self::replay_observations(scope, observations.into_iter().map(Ok))
    }

    /// Decode each retained record before scope selection, so a malformed or
    /// unread fact cannot disappear as an excluded binding. The caller must
    /// authenticate provenance and supply the records in log order.
    pub fn replay_retained<'a>(
        scope: BindingScope,
        records: impl IntoIterator<Item = Result<&'a [u8], &'static str>>,
    ) -> Result<Self, &'static str> {
        Self::replay_observations(
            scope,
            records
                .into_iter()
                .map(|record| record.and_then(Observation::decode_retained)),
        )
    }

    /// The caller authenticates the recorder and supplies its complete
    /// account-observation log in audit order. Check each row before scope
    /// selection. Audit IDs may have gaps for unrelated events.
    pub fn replay_audited<'a>(
        scope: BindingScope,
        records: impl IntoIterator<Item = Result<ObservationAuditRow<'a>, &'static str>>,
    ) -> Result<Self, &'static str> {
        let mut previous_audit_id = 0;
        let observations = records.into_iter().map(|record| {
            let record = record?;
            if record.audit_id <= previous_audit_id {
                return Err("backend observation audit sequence did not advance");
            }
            if record.source != "jobs" || record.kind != BACKEND_CONDITION_OBSERVED {
                return Err("backend observation audit source or kind is invalid");
            }
            if record.event_id.is_nil() {
                return Err("backend observation audit identity is missing");
            }
            let observation = Observation::decode_retained(record.raw_payload)?;
            previous_audit_id = record.audit_id;
            Ok(observation)
        });
        Self::replay_observations(scope, observations)
    }

    fn replay_observations(
        scope: BindingScope,
        mut observations: impl Iterator<Item = Result<Observation, &'static str>>,
    ) -> Result<Self, &'static str> {
        observations.try_fold(Self::new(scope), |held, observation| {
            let observation = observation?;
            if held.scope.0.contains(&observation.binding) {
                held.apply(observation)
            } else {
                Ok(held)
            }
        })
    }

    pub fn read(&self, binding: &Binding, now: DateTime<Utc>) -> Reading {
        if !self.scope.0.contains(binding) {
            return Reading {
                condition: Condition::Unknown,
                reason: "binding-outside-scope".into(),
                observation: None,
            };
        }
        let observation = self.observations.get(binding).map(|e| e.latest.clone());
        reading(observation, now)
    }

    /// One edge at most per exact binding. Time alone creates no edge.
    pub fn latest_transition(&self, binding: &Binding) -> Option<&ConditionTransition> {
        self.observations.get(binding)?.transition.as_ref()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Reading {
    pub condition: Condition,
    pub reason: String,
    /// Preserve the original condition even when its availability is unknown.
    pub observation: Option<Observation>,
}

fn reading(observation: Option<Observation>, now: DateTime<Utc>) -> Reading {
    let (condition, reason) = match observation.as_ref() {
        None => (Condition::Unknown, "binding-unobserved"),
        Some(o) if now < o.observed_at => (Condition::Unknown, "observation-from-future"),
        Some(o) if now >= o.valid_until => (Condition::Unknown, "observation-expired"),
        Some(o) => (o.condition, o.reason.as_str()),
    };
    Reading {
        condition,
        reason: reason.into(),
        observation,
    }
}

/// One explicit metadata read port. An unread source remains an error; no
/// empty-pool or expired-lease inference fills it. Implementations must resolve
/// authenticated observer/account provenance before constructing an observation.
#[async_trait::async_trait]
pub trait ObservationPort: Send + Sync {
    async fn latest(
        &self,
        binding: &Binding,
    ) -> Result<Option<Observation>, crate::port::JobsError>;
}

/// Read adapter over a successfully replayed audit snapshot. Callers
/// authenticate the recorder, select exact bindings, and supply the complete
/// audit stream in audit order. Replay checks the records without granting
/// authority or looking up any replacement for an out-of-scope binding.
pub struct AuditedObservationReader(Projection);

impl AuditedObservationReader {
    pub fn replay<'a>(
        scope: BindingScope,
        records: impl IntoIterator<Item = Result<ObservationAuditRow<'a>, &'static str>>,
    ) -> Result<Self, JobsError> {
        Projection::replay_audited(scope, records)
            .map(Self)
            .map_err(|reason| {
                JobsError::Storage(format!("backend observation projection unread: {reason}"))
            })
    }
}

#[async_trait::async_trait]
impl ObservationPort for AuditedObservationReader {
    async fn latest(&self, binding: &Binding) -> Result<Option<Observation>, JobsError> {
        if !self.0.scope.bindings().contains(binding) {
            return Err(JobsError::Storage("binding-outside-scope".into()));
        }
        Ok(self
            .0
            .observations
            .get(binding)
            .map(|entry| entry.latest.clone()))
    }
}

pub async fn read(
    port: &dyn ObservationPort,
    binding: &Binding,
    clock: impl FnOnce() -> DateTime<Utc> + Send,
) -> Result<Reading, crate::port::JobsError> {
    let observation = latest_for_binding(port, binding).await?;
    // The trusted caller supplies its read clock. Sample after the port
    // answers, so time spent reading cannot keep expired evidence usable.
    Ok(reading(observation, clock()))
}

async fn latest_for_binding(
    port: &dyn ObservationPort,
    binding: &Binding,
) -> Result<Option<Observation>, crate::port::JobsError> {
    let observation = port.latest(binding).await?;
    if observation.as_ref().is_some_and(|o| &o.binding != binding) {
        return Err(crate::port::JobsError::Storage(
            "backend observation answered a different binding".into(),
        ));
    }
    Ok(observation)
}

#[cfg(test)]
mod tests;
