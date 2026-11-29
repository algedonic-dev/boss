//! Immutable identity for the INTERNAL materialized translation request.
//!
//! This is not an HTTP admission contract. A future HTTP door must retain
//! and reconcile its original wire command BEFORE generating fresh server
//! materialization. Equivalence between that wire command and this request
//! is not established here. No caller, protocol or authority is activated.
use super::{Outcome, Refusal, Request, Writes};
use boss_core::{
    event::Event,
    job::{Job, Step},
    publisher::EventStamp,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub const EVENT: &str = "jobs.job.translation_recorded";
pub const LINK_EVENT: &str = "jobs.job.translation_linked";

/// Equality with the existing replay interpretation, not admission
/// authority. A row and its event cannot describe different partitions;
/// when both current and legacy flags are present, both must agree.
fn validate_partition(
    payload: &Value,
    expected: boss_core::partition::Partition,
) -> Result<(), crate::port::JobsError> {
    use boss_core::partition::Partition;
    if payload.get("_partition").is_some_and(|value| {
        value.as_str().and_then(|v| v.parse::<Partition>().ok()) != Some(expected)
    }) || payload
        .get("_simulated")
        .is_some_and(|value| value.as_bool() != Some(expected.fails_closed()))
        || Partition::from_event_payload(payload) != expected
    {
        return Err(crate::port::JobsError::Storage(
            "translation fact partition contradicts its materialized row".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub contract_version: u32,
    pub idempotency_key: Uuid,
    pub request: Request,
}

impl Command {
    pub fn validate(&self) -> Result<(), crate::port::JobsError> {
        self.validate_with_admission(|request, at| {
            let t = &request.translation;
            crate::port::admission_birth(
                &t.successor,
                &t.successor_steps,
                at,
                &request.successor_job_events,
                &request.successor_step_events,
            )?;
            Ok(())
        })
    }

    fn validate_with_admission<T>(
        &self,
        admission: impl FnOnce(
            &Request,
            chrono::DateTime<chrono::Utc>,
        ) -> Result<T, crate::port::JobsError>,
    ) -> Result<T, crate::port::JobsError> {
        let invalid =
            |why: &str| crate::port::JobsError::Storage(format!("translation command: {why}"));
        if self.contract_version != 1 || self.idempotency_key.is_nil() {
            return Err(invalid("requires version1 and non-nil command identity"));
        }
        self.request.translation.validate().map_err(invalid)?;
        let t = &self.request.translation;
        if self.request.successor_job_events.len() != 1
            || self.request.successor_job_events[0].kind != crate::events::JOB_CREATED
            || self.request.successor_step_events.len() != t.successor_steps.len()
        {
            return Err(invalid(
                "requires one birth and the complete index-aligned step facts",
            ));
        }
        let at = t
            .successor
            .opened_at
            .ok_or_else(|| invalid("successor has no recorded admission instant"))?;
        let admitted = admission(&self.request, at)?;
        for (row, fact) in t
            .successor_steps
            .iter()
            .zip(&self.request.successor_step_events)
        {
            if fact.kind != crate::events::STEP_CREATED
                || serde_json::from_value::<Step>(fact.payload.clone())
                    .ok()
                    .as_ref()
                    != Some(row)
            {
                return Err(invalid("step fact contradicts its materialized row"));
            }
        }
        let mut ids = std::collections::HashSet::new();
        for fact in self
            .request
            .successor_job_events
            .iter()
            .chain(&self.request.successor_step_events)
        {
            if fact.id.is_nil() || !ids.insert(fact.id) || fact.source.is_empty() {
                return Err(invalid(
                    "facts require distinct non-nil identities and sources",
                ));
            }
            validate_partition(&fact.payload, t.successor.partition)?;
        }
        let bytes = serde_json::to_vec(self).map_err(|e| invalid(&e.to_string()))?;
        if bytes.len() > crate::packet_budget::BUDGET {
            return Err(invalid(
                "complete materialized command exceeds the packet budget",
            ));
        }
        Ok(admitted)
    }

    /// Only generated admission event IDs and envelope timestamps are
    /// nonsemantic. Source, kind and the ENTIRE payload remain meaningful,
    /// including provenance. Successor opened_at, every row field and the
    /// complete graph remain meaningful. Execution stamp and preparation
    /// deadline are separate arguments, never command identity.
    pub fn same_content(&self, other: &Self) -> Result<bool, crate::port::JobsError> {
        fn logical(command: &Command) -> Result<Value, crate::port::JobsError> {
            let mut value = serde_json::to_value(command)
                .map_err(|e| crate::port::JobsError::Storage(e.to_string()))?;
            for key in ["successor_job_events", "successor_step_events"] {
                if let Some(events) = value["request"][key].as_array_mut() {
                    for event in events {
                        if let Some(event) = event.as_object_mut() {
                            event.remove("id");
                            event.remove("timestamp");
                        }
                    }
                }
            }
            Ok(value)
        }
        Ok(logical(self)? == logical(other)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub contract_version: u32,
    pub actor: String,
    pub command: Command,
    pub applied_at: chrono::DateTime<chrono::Utc>,
    pub event_id: Uuid,
    pub link_event_id: Uuid,
    pub source_before: Job,
    pub steps_before: Vec<HistoricalStep>,
    /// Historical result, never a statement of current ownership/state.
    pub source: Job,
    pub moved_steps: Vec<Step>,
    /// Ordered immutable state siblings, including successor admission.
    pub state_events: Vec<Uuid>,
}

/// A dedicated versioned fact, not a field reserved on historical
/// Job metadata or ordinary state payloads. All duplicated identities
/// and positions are derived from the receipt and checked for equality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    contract_version: u32,
    receipt_event_id: Uuid,
    source_id: boss_core::job::JobId,
    actor: String,
    command_id: Uuid,
    state_events: Vec<Uuid>,
}

/// Original fenced rows and their recorded comparison tokens. These
/// tokens validate historical causality only; rebuild never installs
/// them as present row versions or offers them as current ownership.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalStep {
    pub step: Step,
    pub token: String,
}

impl Receipt {
    fn link(&self) -> Link {
        Link {
            contract_version: self.contract_version,
            receipt_event_id: self.event_id,
            source_id: self.source.id,
            actor: self.actor.clone(),
            command_id: self.command.idempotency_key,
            state_events: self.state_events.clone(),
        }
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn first_source_event(&self) -> Option<Uuid> {
        self.state_events
            .get(
                self.command.request.successor_job_events.len()
                    + self.command.request.successor_step_events.len(),
            )
            .copied()
    }

    pub(crate) fn validate_history(&self) -> Result<(), crate::port::JobsError> {
        let invalid = |why: &str| {
            crate::port::JobsError::Storage(format!("translation historical witness: {why}"))
        };
        let mut ids = std::collections::HashSet::new();
        let steps = self
            .steps_before
            .iter()
            .map(|row| {
                let prefix = format!("{}/{}/", row.step.job_id, row.step.id);
                let raw = row
                    .token
                    .strip_prefix(&prefix)
                    .and_then(|raw| u64::from_str_radix(raw, 16).ok())
                    .ok_or_else(|| invalid("unreadable original scoped token"))?;
                let version = crate::port::StepVersion::new(raw as i64);
                if row.step.job_id != self.source_before.id
                    || !ids.insert(row.step.id)
                    || version.scoped_token(&row.step.job_id, &row.step.id) != row.token
                {
                    return Err(invalid(
                        "foreign, duplicate or noncanonical historical step witness",
                    ));
                }
                Ok((row.step.clone(), version))
            })
            .collect::<Result<Vec<_>, crate::port::JobsError>>()?;
        let actor = self
            .actor
            .parse::<boss_core::actor::ActorId>()
            .map_err(|e| invalid(&e.to_string()))?;
        match super::decide(
            &self.command.request.translation,
            Some(&self.source_before),
            &steps,
            None,
            &actor,
            self.applied_at,
        ) {
            super::Decision::Translate(expected)
                if expected.source == self.source && expected.steps == self.moved_steps =>
            {
                Ok(())
            }
            _ => Err(invalid(
                "complete result is not the decision of the retained original command and fenced preimage",
            )),
        }
    }
    pub fn matches(&self, command: &Command, actor: &str) -> Result<bool, crate::port::JobsError> {
        Ok(self.contract_version == 1
            && self.actor == actor
            && self.source.id == command.request.translation.basis.source
            && self.command.same_content(command)?)
    }
}

#[derive(Debug, Clone)]
pub enum CommandOutcome {
    Recorded(Box<Receipt>),
    Reconciled(Box<Receipt>),
    Refused(Refusal),
}

pub(crate) struct Execution {
    pub outcome: Outcome,
    pub receipt: Option<Receipt>,
}

impl From<Outcome> for Execution {
    fn from(outcome: Outcome) -> Self {
        Self {
            outcome,
            receipt: None,
        }
    }
}

impl Execution {
    pub fn into_command(self) -> Result<CommandOutcome, super::Error> {
        match (self.outcome, self.receipt) {
            (Outcome::Refused(why), _) => Ok(CommandOutcome::Refused(why)),
            (Outcome::Translated { .. }, Some(receipt)) => Ok(CommandOutcome::Recorded(Box::new(receipt))),
            (Outcome::Replayed, Some(receipt)) => Ok(CommandOutcome::Reconciled(Box::new(receipt))),
            // An invalid post-commit answer cannot claim no write. This
            // invariant failure still owes original-command reconciliation.
            _ => Err(super::Error::CommitUnknown(crate::port::JobsError::Storage(
                "translation answer lacks its original command receipt; reconcile the original identity".into()))),
        }
    }
}

pub(crate) fn is_state(kind: &str) -> bool {
    matches!(
        kind,
        crate::events::JOB_CREATED
            | crate::events::STEP_CREATED
            | crate::events::STEP_UPDATED
            | crate::events::JOB_UPDATED
            | crate::events::JOB_CLOSED_OVER_BOUND
    )
}

pub(crate) fn record(
    command: &Command,
    stamp: &EventStamp,
    writes: &Writes,
    source_before: &Job,
    steps_before: &[(Step, crate::port::StepVersion)],
    events: &[Event],
) -> Result<(Receipt, [Event; 2]), crate::port::JobsError> {
    command.validate()?;
    let invalid = |why: &str| crate::port::JobsError::Storage(format!("translation facts: {why}"));
    let mut ids = std::collections::HashSet::new();
    let actor = stamp.actor().to_string();
    let admissions =
        command.request.successor_job_events.len() + command.request.successor_step_events.len();
    for (index, event) in events.iter().enumerate() {
        if event.id.is_nil()
            || !ids.insert(event.id)
            || event.payload.get("_actor").and_then(Value::as_str) != Some(actor.as_str())
        {
            return Err(invalid(
                "duplicate identity or actor disagrees with execution",
            ));
        }
        if matches!(event.kind.as_str(), EVENT | LINK_EVENT) {
            return Err(invalid(
                "markers cannot manufacture another translation receipt/link",
            ));
        }
        validate_partition(
            &event.payload,
            if index < admissions {
                command.request.translation.successor.partition
            } else {
                source_before.partition
            },
        )?;
        crate::packet_budget::admit(event, false).map_err(crate::port::JobsError::OverBudget)?;
    }
    let state_events: Vec<_> = events
        .iter()
        .filter(|event| is_state(&event.kind))
        .map(|event| event.id)
        .collect();
    let expected = command.request.successor_job_events.len()
        + command.request.successor_step_events.len()
        + writes.steps.len()
        + 1;
    if state_events.len() != expected {
        return Err(invalid(
            "markers must be informational, never additional state facts",
        ));
    }
    let receipt = Receipt {
        contract_version: 1,
        actor,
        command: command.clone(),
        applied_at: stamp.timestamp,
        event_id: Uuid::new_v4(),
        link_event_id: Uuid::new_v4(),
        source_before: source_before.clone(),
        steps_before: steps_before
            .iter()
            .map(|(step, version)| HistoricalStep {
                step: step.clone(),
                token: version.scoped_token(&step.job_id, &step.id),
            })
            .collect(),
        source: writes.source.clone(),
        moved_steps: writes.steps.clone(),
        state_events,
    };
    receipt.validate_history()?;
    if !ids.insert(receipt.link_event_id) || !ids.insert(receipt.event_id) {
        return Err(invalid(
            "new provenance identities collide with transaction facts",
        ));
    }
    let mut link = stamp.event(
        LINK_EVENT,
        serde_json::to_value(receipt.link()).map_err(|e| invalid(&e.to_string()))?,
    );
    link.id = receipt.link_event_id;
    let mut marker = stamp.event(
        EVENT,
        serde_json::to_value(&receipt).map_err(|e| invalid(&e.to_string()))?,
    );
    marker.id = receipt.event_id;
    // Canonical state/close facts remain byte-for-byte unchanged. Both
    // new facts and the complete stored receipt meet the original bound
    // before admission or any other row moves, on both adapters.
    if serde_json::to_vec(&receipt)
        .map_err(|e| invalid(&e.to_string()))?
        .len()
        > crate::packet_budget::BOUND
    {
        return Err(invalid("complete receipt exceeds event bound"));
    }
    for event in [&link, &marker] {
        validate_partition(&event.payload, source_before.partition)?;
        crate::packet_budget::admit(event, false).map_err(crate::port::JobsError::OverBudget)?;
    }
    Ok((receipt, [link, marker]))
}

#[cfg(feature = "postgres")]
pub(crate) mod replay;
