//! Conditional metadata writes and their immutable, actor-bound receipts.
//! The row, receipt and events commit together (design 2bd4a54e).
use boss_core::{
    event::Event,
    job::{Job, JobId, JobStatus},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{packet_budget, port::JobsError};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub present: bool,
    #[serde(default)]
    pub value: Value,
}

/// A read of one step on the packet whose metadata is being changed.
/// The adapter compares it under its write lock as part of the command.
///
/// The step is named by the keys the writer judged, by one digest of all
/// its metadata, or by both. The command is kept whole in its receipt, so
/// a writer that judged every key names the digest: a copy of a large step
/// beside the packet can pass the event bound though each fits its own
/// (review 22136d3f F2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepExpectation {
    pub id: boss_core::job::StepId,
    pub status: boss_core::job::StepStatus,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: std::collections::BTreeMap<String, Expected>,
    /// [`StepExpectation::digest`] of the metadata as it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_sha256: Option<String>,
}

impl StepExpectation {
    /// PURE: what `metadata_sha256` holds for a step reading `metadata`.
    pub fn digest(metadata: &Value) -> String {
        boss_core::evidence::sha256_hex(&boss_core::job::canonical_json_bytes(metadata))
    }

    /// PURE: does the step, as the write finds it, still read so?
    pub(crate) fn matches(&self, metadata: &Value) -> bool {
        expectations_match(&self.metadata, metadata)
            && self
                .metadata_sha256
                .as_ref()
                .is_none_or(|read| *read == Self::digest(metadata))
    }

    fn judges_something(&self) -> bool {
        match &self.metadata_sha256 {
            None => !self.metadata.is_empty(),
            Some(digest) => {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            }
        }
    }
}

/// One presence/value contract for conditional writes and translation
/// source guards (f375ae85). Absence is distinct from explicit null.
pub(crate) fn validate_expectations(
    expected: &std::collections::BTreeMap<String, Expected>,
) -> Result<(), &'static str> {
    if expected
        .iter()
        .any(|(key, expected)| key.is_empty() || (!expected.present && !expected.value.is_null()))
    {
        return Err("an absent expected key has no value");
    }
    Ok(())
}

pub(crate) fn expectations_match(
    expected: &std::collections::BTreeMap<String, Expected>,
    metadata: &Value,
) -> bool {
    expected.iter().all(
        |(key, expected)| match (metadata.get(key), expected.present) {
            (None, false) => true,
            (Some(value), true) => value == &expected.value,
            _ => false,
        },
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub contract_version: u32,
    pub idempotency_key: Uuid,
    pub expected: std::collections::BTreeMap<String, Expected>,
    pub patch: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub immutable_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guarded_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_step: Option<StepExpectation>,
}

impl Command {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !matches!(self.contract_version, 1 | 2) || self.idempotency_key.is_nil() {
            return Err(
                "conditional metadata requires supported contract_version and a non-nil idempotency_key",
            );
        }
        if self.expected.is_empty() || self.patch.is_empty() {
            return Err("conditional metadata requires nonempty expected and patch objects");
        }
        if let Some(step) = &self.expected_step {
            if self.contract_version != 2
                || step.id.inner().as_uuid().is_nil()
                || !step.judges_something()
            {
                return Err(
                    "a conditional step read requires version 2, a step id, and metadata expectations or a sha256 of its metadata",
                );
            }
            validate_expectations(&step.metadata)?;
        }
        if (self.contract_version == 1 && !self.guarded_keys.is_empty())
            || self
                .patch
                .contains_key(crate::metadata_immutability::GUARDED_KEY)
            || self.guarded_keys.iter().enumerate().any(|(index, key)| {
                key.is_empty()
                    || key == crate::metadata_immutability::KEY
                    || key == crate::metadata_immutability::GUARDED_KEY
                    || self.guarded_keys[..index].contains(key)
                    || self.immutable_keys.contains(key)
                    || self
                        .expected
                        .get(key)
                        .is_none_or(|expected| expected.present)
                    || self.patch.get(key).is_none_or(Value::is_null)
            })
        {
            return Err(
                "guarded first bindings require version2, unique non-reserved absent guards and non-null patches",
            );
        }
        if self.patch.contains_key(crate::metadata_immutability::KEY)
            || self.immutable_keys.iter().any(|key| {
                !self.patch.contains_key(key)
                    || !self.expected.contains_key(key)
                    || key == crate::metadata_immutability::KEY
            })
        {
            return Err(
                "immutable fields must be patched and guarded; the binding record is server-owned",
            );
        }
        validate_expectations(&self.expected)
    }

    pub fn matches(&self, job: &Job) -> bool {
        job.status == JobStatus::Open && expectations_match(&self.expected, &job.metadata)
    }

    pub fn apply(&self, job: &Job) -> Result<Job, crate::port::JobsError> {
        let mut metadata = job.metadata.as_object().cloned().unwrap_or_default();
        let effective = crate::rescope::effective_patch(&job.kind, &job.metadata, &self.patch);
        for (key, value) in effective.iter() {
            if value.is_null() {
                metadata.remove(key);
            } else {
                metadata.insert(key.clone(), value.clone());
            }
        }
        let mut next = Job {
            metadata: Value::Object(metadata),
            ..job.clone()
        };
        crate::block::judge_deferral_write(job, &next.metadata, self)
            .map_err(crate::port::JobsError::ImmutableMetadata)?;
        crate::metadata_immutability::apply_guarded(&job.metadata, &mut next.metadata, self)
            .map_err(crate::port::JobsError::ImmutableMetadata)?;
        crate::metadata_immutability::bind(&job.metadata, &mut next.metadata, &self.immutable_keys)
            .map_err(crate::port::JobsError::ImmutableMetadata)?;
        Ok(next)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub contract_version: u32,
    pub job_id: JobId,
    pub actor: String,
    pub command: Command,
    pub applied_at: chrono::DateTime<chrono::Utc>,
    pub event_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_event_id: Option<Uuid>,
    pub job: Job,
}

/// An adapter decision, not part of the immutable receipt. Replaying a
/// transaction must not wake readiness against its historical post-state.
pub struct Outcome {
    pub receipt: Receipt,
    pub applied: bool,
}

pub const EVENT: &str = "jobs.metadata.conditionally_merged";
pub const RECEIPT_LINK: &str = "_conditional_receipt_event_id";

#[cfg(feature = "postgres")]
pub(crate) mod replay;

/// Judge the state against the current row and the receipt against the
/// hard event bound. Only the state can grow the packet.
pub(crate) fn admit_events(
    [state, marker]: &[Event; 2],
    current_metadata: &Value,
) -> Result<(), JobsError> {
    packet_budget::admit_against(state, current_metadata).map_err(JobsError::OverBudget)?;
    packet_budget::admit(marker, false).map_err(JobsError::OverBudget)
}

/// Would `command`, landing on `job` as read, stage events the outbox
/// carries? For a writer with a write to make before it: a refusal here
/// is one the command would meet after that write.
pub(crate) fn fits(
    stamp: &boss_core::publisher::EventStamp,
    command: &Command,
    job: &Job,
) -> Result<(), JobsError> {
    let (_, pair) = recorded_pair(stamp, command, command.apply(job)?)?;
    admit_events(&pair, &job.metadata)
}

/// The existing state fact and original receipt form one transaction record.
/// Version1 keeps its historical serialized receipt shape.
pub fn recorded_pair(
    stamp: &boss_core::publisher::EventStamp,
    command: &Command,
    job: Job,
) -> Result<(Receipt, [boss_core::event::Event; 2]), crate::port::JobsError> {
    crate::block::signed_by(command, &stamp.actor().to_string())
        .map_err(crate::port::JobsError::ImmutableMetadata)?;
    let mut state = stamp.event(
        crate::events::JOB_UPDATED,
        serde_json::to_value(&job)
            .map_err(|error| crate::port::JobsError::Storage(error.to_string()))?,
    );
    let marker_id = (command.contract_version == 2).then(Uuid::new_v4);
    if let Some(id) = marker_id {
        state
            .payload
            .as_object_mut()
            .ok_or_else(|| {
                crate::port::JobsError::Storage("conditional post-state is not an object".into())
            })?
            .insert(RECEIPT_LINK.into(), serde_json::json!(id));
    }
    let receipt = Receipt {
        contract_version: command.contract_version,
        job_id: job.id,
        actor: stamp.actor().to_string(),
        command: command.clone(),
        applied_at: stamp.timestamp,
        event_id: state.id,
        receipt_event_id: marker_id,
        job,
    };
    let mut marker = stamp.event(
        EVENT,
        serde_json::to_value(&receipt)
            .map_err(|error| crate::port::JobsError::Storage(error.to_string()))?,
    );
    if let Some(id) = marker_id {
        marker.id = id;
    }
    Ok((receipt, [state, marker]))
}
