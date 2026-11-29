//! Inert account/backend observations for 2ae53ee2. This module neither
//! authenticates an observer nor grants admission; adapters and activation
//! remain separate obligations of accepted design 2dd0daf0.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

pub mod pool;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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

/// Unvalidated constructor input. There is no deserializer, writer, HTTP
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
            schema: 1,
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
    observations: BTreeMap<Binding, Observation>,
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
        match self.observations.get(&observation.binding) {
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
        let mut next = self.clone();
        next.observations
            .insert(observation.binding.clone(), observation);
        Ok(next)
    }

    /// Fold every selected binding's full chain in supplied log order. This is
    /// a scoped view, not validation of excluded chains or a whole-log rebuild.
    /// Inputs are constructor-validated observations, not raw records. An
    /// eventual adapter must decode/validate raw facts before selection: an
    /// unread, malformed or unbound fact is an error, never an excluded fact.
    pub fn replay(
        scope: BindingScope,
        observations: impl IntoIterator<Item = Observation>,
    ) -> Result<Self, &'static str> {
        observations
            .into_iter()
            .filter(|observation| scope.0.contains(&observation.binding))
            .try_fold(Self::new(scope.clone()), |held, observation| {
                held.apply(observation)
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
        reading(self.observations.get(binding).cloned(), now)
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

pub async fn read(
    port: &dyn ObservationPort,
    binding: &Binding,
    clock: impl FnOnce() -> DateTime<Utc> + Send,
) -> Result<Reading, crate::port::JobsError> {
    let observation = port.latest(binding).await?;
    if observation.as_ref().is_some_and(|o| &o.binding != binding) {
        return Err(crate::port::JobsError::Storage(
            "backend observation answered a different binding".into(),
        ));
    }
    // The trusted caller supplies its read clock. Sample after the port
    // answers, so time spent reading cannot keep expired evidence usable.
    Ok(reading(observation, clock()))
}

#[cfg(test)]
mod tests;
