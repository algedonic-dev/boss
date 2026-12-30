//! An evidence externalisation, judged against the originals it replaced
//! (backlog 4f8783fb, design 6ab85352 point 5): the repair door's own
//! judgement ([`prepare_for_door`], behind `/api/jobs/{id}/externalise`)
//! and the replay's ([`judge`]), over one set of rules.
//!
//! WHY IT EXISTS. A packet that grew past its budget before the budget
//! existed — 6cd6c935 refused a short note at 983,662 bytes against the
//! 983,040-byte bound — gets smaller only by moving large values out of
//! its row. The decided door (`boss job externalise`) stores each value
//! in the file store, reads it back, and swaps it for its
//! `{"$evidence": …}` reference ([`boss_core::evidence`]), recording ONE
//! state event, [`crate::events::JOB_EVIDENCE_EXTERNALISED`]: the
//! shrunken row, as `jobs.job.updated` carries it, plus [`MOVED_KEY`],
//! the keys it moved. Deleting a value and calling it an externalisation
//! must be impossible to pass in silence, so the replay judges every such
//! event with [`judge`] against the row the log built before it: each
//! moved key's reference must name EXACTLY the bytes of the value it
//! replaced (`json-v1`: `serde_json::to_vec` of the value as the row held
//! it), and no other key may move. The originals stay byte for byte in
//! the earlier state events; this proves the reference names them.
//!
//! The reader shipped first (builder rule 21.4, readers before writers): a
//! replay that met this kind before this module skipped it as unknown,
//! so the row it describes would silently not be rebuilt.

use std::collections::BTreeMap;

use boss_core::{
    event::Event,
    evidence::{Encoding, EvidenceError, EvidenceRef, EvidenceStore},
    job::Job,
    publisher::EventStamp,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The key of the state event's payload that lists the metadata keys the
/// externalisation moved, beside the row's own fields. In the `_` family
/// with `_actor`: a fact about the write, not a column of the row.
pub const MOVED_KEY: &str = "_externalised";

/// Why an externalisation event does not prove it kept its originals.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Disagreement {
    #[error("the event lists no moved key under {MOVED_KEY}")]
    NoKeys,
    #[error("{MOVED_KEY} is not a list of metadata keys: {0}")]
    Malformed(String),
    #[error("key {0:?} is listed as moved twice")]
    Repeated(String),
    #[error("key {0:?} held no value before the externalisation, so no original was kept")]
    Absent(String),
    #[error("key {0:?} already held an evidence reference before the externalisation")]
    AlreadyReference(String),
    #[error("key {key:?} does not hold an evidence reference after the externalisation: {why}")]
    NotReference { key: String, why: String },
    #[error(
        "key {key:?}'s reference is encoded {encoding:?}, and a metadata value is kept as json-v1"
    )]
    NotJson { key: String, encoding: Encoding },
    #[error("key {key:?}'s reference does not name the value it replaced: {error}")]
    Mismatch { key: String, error: EvidenceError },
    #[error("key {0:?} changed but is not listed as moved")]
    Unlisted(String),
    #[error("the event also changed Job fields outside metadata")]
    JobFieldsChanged,
    #[error("key {0:?} is declared by the job's pinned workflow")]
    DeclaredKey(String),
    #[error("pinned job metadata contract refused the externalisation: {0}")]
    MetadataContract(String),
    #[error("key {key:?}'s reference names an artifact the file store refutes: {error}")]
    Artifact { key: String, error: EvidenceError },
}

/// What reading an externalisation's moved references back from the
/// file store found ([`read_back`], backlog 065b9d3c).
#[derive(Debug, PartialEq, Eq)]
pub enum ReadBack {
    /// Every moved key's file was read and hashes to its reference.
    Read,
    /// The store answered for a key, and the answer refutes its
    /// reference: it holds no such file, or other bytes under it.
    Refuted(Disagreement),
    /// No store was given, or one could not be read: nothing is known
    /// about the artifacts, which is not a pass.
    Unknown(String),
}

/// Read each moved key's reference back from `store` and verify the
/// bytes it returns (backlog 065b9d3c).
///
/// WHY. [`judge`] proves a reference names exactly the bytes of the value
/// it replaced; it never opens the store, so a reference to a file never
/// stored, detached or collected judged kept, and the replay reported it
/// verified. Only a read of the file says the original is still there.
pub async fn read_back(
    store: Option<&dyn EvidenceStore>,
    after: &Value,
    moved: &[String],
) -> ReadBack {
    let Some(store) = store else {
        return ReadBack::Unknown("no file store was given to this replay".into());
    };
    // A refutation of any key outweighs an unread one: it is a finding,
    // and the unread key stays unknown either way.
    let mut unread = Vec::new();
    for key in moved {
        let reference = match json_reference(key, after.get(key)) {
            Ok(reference) => reference,
            Err(disagreement) => return ReadBack::Refuted(disagreement),
        };
        match reference.read(store).await {
            Ok(_) => {}
            Err(EvidenceError::Unreadable { file_id, reason }) => {
                unread.push(format!("key {key:?} (file {file_id}): {reason}"));
            }
            Err(error) => {
                return ReadBack::Refuted(Disagreement::Artifact {
                    key: key.clone(),
                    error,
                });
            }
        }
    }
    if unread.is_empty() {
        ReadBack::Read
    } else {
        ReadBack::Unknown(format!(
            "the file store did not answer for {}",
            unread.join("; ")
        ))
    }
}

/// The keys an externalisation event's payload lists under
/// [`MOVED_KEY`].
pub fn moved_keys(payload: &Value) -> Result<Vec<String>, Disagreement> {
    let list = payload
        .get(MOVED_KEY)
        .ok_or_else(|| Disagreement::Malformed("the payload carries none".into()))?;
    let items = list
        .as_array()
        .ok_or_else(|| Disagreement::Malformed(format!("{list} is not a list")))?;
    items
        .iter()
        .map(|key| {
            key.as_str()
                .map(str::to_owned)
                .ok_or_else(|| Disagreement::Malformed(format!("{key} is not a key")))
        })
        .collect()
}

/// Judge that `after` is `before` with exactly the `moved` keys replaced,
/// each by a reference to the `json-v1` bytes of the value it replaced.
/// `before` and `after` are a Job's `metadata` as the row held it before
/// and after the event; a non-object reads as empty.
///
/// The bytes are the ones a writer hashes: `serde_json::to_vec` of the
/// value as the row holds it, which is what
/// [`boss_core::evidence::externalise_json`] stores.
pub fn judge(before: &Value, after: &Value, moved: &[String]) -> Result<(), Disagreement> {
    if moved.is_empty() {
        return Err(Disagreement::NoKeys);
    }
    let empty = Map::new();
    let before = before.as_object().unwrap_or(&empty);
    let after = after.as_object().unwrap_or(&empty);
    let mut listed = std::collections::BTreeSet::new();
    for key in moved {
        if !listed.insert(key.as_str()) {
            return Err(Disagreement::Repeated(key.clone()));
        }
        let original = before
            .get(key)
            .ok_or_else(|| Disagreement::Absent(key.clone()))?;
        if EvidenceRef::from_value(original).is_some() {
            return Err(Disagreement::AlreadyReference(key.clone()));
        }
        let reference = json_reference(key, after.get(key))?;
        let bytes = serde_json::to_vec(original).map_err(|e| Disagreement::Mismatch {
            key: key.clone(),
            error: EvidenceError::Encode(e.to_string()),
        })?;
        reference
            .verify(&bytes)
            .map_err(|error| Disagreement::Mismatch {
                key: key.clone(),
                error,
            })?;
    }
    // Nothing else moved: an externalisation that also removed, added or
    // rewrote another key would pass that change off as a size repair.
    before
        .keys()
        .chain(after.keys())
        .filter(|key| !listed.contains(key.as_str()))
        .find(|key| before.get(*key) != after.get(*key))
        .map_or(Ok(()), |key| Err(Disagreement::Unlisted(key.clone())))
}

/// Judge the full replay row. Once the replacements have been verified,
/// the expected Job is the previous row with those metadata bytes.
pub(crate) fn judge_replayed_job(
    mut before: Job,
    after: &Job,
    moved: &[String],
) -> Result<(), Disagreement> {
    judge(&before.metadata, &after.metadata, moved)?;
    before.metadata = after.metadata.clone();
    if &before != after {
        return Err(Disagreement::JobFieldsChanged);
    }
    Ok(())
}

fn json_reference(key: &str, value: Option<&Value>) -> Result<EvidenceRef, Disagreement> {
    let reference = value
        .and_then(EvidenceRef::from_value)
        .ok_or_else(|| Disagreement::NotReference {
            key: key.into(),
            why: "it holds no {\"$evidence\": …} object".into(),
        })?
        .map_err(|error| Disagreement::NotReference {
            key: key.into(),
            why: error.to_string(),
        })?;
    if reference.encoding != Encoding::JsonV1 {
        return Err(Disagreement::NotJson {
            key: key.into(),
            encoding: reference.encoding,
        });
    }
    Ok(reference)
}

/// Check a proposed repair against the current Job metadata and its
/// pinned workflow's metadata schema. Declared fields retain their
/// inline representation, even when a reference names an exact original.
/// Reuse the replay judge for the byte proof and the ordinary write checks
/// for required values and guarded or immutable bindings.
///
/// The writer must supply the pinned schema and the row it compares and
/// swaps. Authorization and the verified file read-back and pin are
/// prerequisites outside this pure decision.
pub fn judge_for_write(
    schema: &Value,
    before: &Value,
    after: &Value,
    moved: &[String],
) -> Result<(), Disagreement> {
    if !schema.is_null() && !schema.is_object() {
        return Err(Disagreement::MetadataContract(
            "metadata_schema must be an object or null".into(),
        ));
    }
    let properties = schema
        .get("properties")
        .map(|value| value.as_object().ok_or("properties must be an object"))
        .transpose()
        .map_err(|error| Disagreement::MetadataContract(error.into()))?;
    let required = schema
        .get("required")
        .map(|value| {
            value
                .as_array()
                .filter(|keys| keys.iter().all(Value::is_string))
                .ok_or("required must be an array of field names")
        })
        .transpose()
        .map_err(|error| Disagreement::MetadataContract(error.into()))?;
    for key in moved {
        if properties.is_some_and(|fields| fields.contains_key(key))
            || required.is_some_and(|fields| {
                fields
                    .iter()
                    .any(|field| field.as_str() == Some(key.as_str()))
            })
        {
            return Err(Disagreement::DeclaredKey(key.clone()));
        }
    }
    crate::metadata_immutability::validate_protocol(schema, before, after, None)
        .map_err(Disagreement::MetadataContract)?;
    crate::metadata_immutability::preserve(before, after, false)
        .map_err(Disagreement::MetadataContract)?;
    judge(before, after, moved)
}

/// A candidate metadata row and the keys its state event would record as moved.
#[derive(Debug, PartialEq)]
pub struct WritePlan {
    pub metadata: Value,
    pub moved: Vec<String>,
}

/// Prepare exact replacements against the row a writer will compare and swap.
/// Only inline originals named by the prepared references can move. Keys already
/// holding those exact references are omitted from the move list. When every
/// key already matches, the caller has no state event to stage.
///
/// The transaction must still fence the current row and its pinned workflow
/// before staging the event. Authorization, file read-back, durable pins and
/// the event-size bound are enforced outside this decision.
pub fn plan_for_write(
    schema: &Value,
    current: &Value,
    prepared: &BTreeMap<String, Value>,
) -> Result<Option<WritePlan>, Disagreement> {
    if prepared.is_empty() {
        return Err(Disagreement::NoKeys);
    }
    let mut after = current
        .as_object()
        .ok_or_else(|| Disagreement::MetadataContract("metadata must be an object".into()))?
        .clone();
    let mut moved = Vec::new();
    for (key, replacement) in prepared {
        let existing = current
            .get(key)
            .ok_or_else(|| Disagreement::Absent(key.clone()))?;
        if existing == replacement {
            json_reference(key, Some(existing))?;
        } else {
            after.insert(key.clone(), replacement.clone());
            moved.push(key.clone());
        }
    }
    if moved.is_empty() {
        return Ok(None);
    }
    let metadata = Value::Object(after);
    judge_for_write(schema, current, &metadata, &moved)?;
    Ok(Some(WritePlan { metadata, moved }))
}

/// The replacement row and its single, replayable state event.
#[derive(Debug)]
pub struct PreparedExternalisation {
    pub job: Job,
    pub event: Event,
}

#[derive(Debug, thiserror::Error)]
pub enum PreparationError {
    #[error(transparent)]
    Invalid(#[from] Disagreement),
    #[error("could not encode the externalisation state event: {0}")]
    Encode(#[from] serde_json::Error),
    #[error(
        "evidence externalisation must shrink metadata: the current row encodes to {original_bytes} bytes and the replacement encodes to {replacement_bytes} bytes"
    )]
    DoesNotShrink {
        original_bytes: usize,
        replacement_bytes: usize,
    },
    #[error("{0}")]
    OverBudget(crate::packet_budget::Refusal),
}

/// Build the exact event a repair transaction would stage with its replacement
/// row. The repair must reduce the encoded metadata size. The transaction
/// must take the Job and pinned schema from its own
/// authoritative read and prove authorization and the prepared references'
/// durable pins separately. This function performs no writes.
pub fn prepare_job_externalisation(
    schema: &Value,
    current: &Job,
    prepared: &BTreeMap<String, Value>,
    stamp: &EventStamp,
) -> Result<Option<PreparedExternalisation>, PreparationError> {
    let Some(plan) = plan_for_write(schema, &current.metadata, prepared)? else {
        return Ok(None);
    };
    let original_bytes = crate::packet_budget::metadata_bytes(&current.metadata);
    let replacement_bytes = crate::packet_budget::metadata_bytes(&plan.metadata);
    if replacement_bytes >= original_bytes {
        return Err(PreparationError::DoesNotShrink {
            original_bytes,
            replacement_bytes,
        });
    }
    let mut job = current.clone();
    job.metadata = plan.metadata;
    let mut payload = serde_json::to_value(&job)?;
    payload[MOVED_KEY] = serde_json::to_value(plan.moved)?;
    let event = stamp
        .clone()
        .with_partition(job.partition)
        .event(crate::events::JOB_EVIDENCE_EXTERNALISED, payload);
    crate::packet_budget::admit(&event, false).map_err(PreparationError::OverBudget)?;
    Ok(Some(PreparedExternalisation { job, event }))
}

/// The smallest encoded value the door moves. The flags, shas, dates and
/// numbers readers compare in place — a split's share, a payment mark, a
/// branch — are far below it, and a reference is itself about 230 bytes,
/// so moving one would spend a stored file to save nothing.
pub const MIN_MOVED_BYTES: usize = 1024;

/// Keys the door reserves wherever their writer has authority. Each has ONE writer, and the
/// metadata merge door refuses it or judges it for everyone else; moving
/// one here would be a way around that judgement. The `_` family
/// (bindings, stamps) is refused by prefix in [`held`], and the keys a
/// reader parses in place are [`crate::read_in_place`]'s.
const RESERVED: &[&str] = &[
    crate::corrections::CORRECTIONS_KEY,
    crate::repin::REPINS_KEY,
    crate::opened_by::OPENED_BY_KEY,
    crate::execution_inputs::CLASSIFICATIONS_KEY,
    crate::flags::FLAGS_KEY,
    crate::execution_inputs::RUN_RECORD_KEY,
    crate::priority::PRIORITY_CHANGES_KEY,
    crate::duplicate_fold::FOLDED_KEY,
    crate::resources::RUN_PROFILE_KEY,
    crate::gate_handoff::KEY,
    crate::job_outcome::OUTCOME_KEY,
    crate::car::OWED_PROOF,
    crate::car::PROOF_OWED,
    crate::car::OPERATOR_STOP,
    crate::car::OPERATOR_STOP_LIFTED,
    crate::field_writer::HOST_KEY,
    // A run's review: the merge door marks it on the car's review step
    // (backlog d13c6642, review b10a6b8c F1), and the release door reads
    // it in place.
    crate::car_release::REVIEW_KEY,
];

/// What the door reads off the packet's pinned workflow: the metadata it
/// declares, and its steps as JSON text, whose predicates read metadata
/// in place.
#[derive(Debug, Clone)]
pub struct PinnedProtocol {
    pub schema: Value,
    pub steps: String,
}

impl PinnedProtocol {
    /// Off a registry row, when it was ever published: a draft declares
    /// nothing a packet may be judged by.
    pub fn of(spec: &crate::registry::WorkflowSpec) -> Option<Self> {
        let steps = serde_json::to_string(&spec.steps).ok()?;
        spec.status.was_published().then(|| Self {
            schema: spec.metadata_schema.clone(),
            steps,
        })
    }
}

/// Why the repair door did not move what it was asked to. Nothing was
/// written.
#[derive(Debug, thiserror::Error)]
pub enum DoorRefusal {
    #[error(
        "the packet's pinned workflow could not be read, so what it declares is unknown and nothing is moved"
    )]
    NoProtocol,
    #[error("key {0:?} is reserved: its own writer judges every change to the value")]
    Reserved(String),
    #[error("key {0:?} is read in place: a reader that met a reference there could not resolve it")]
    ReadInPlace(String),
    #[error("key {0:?} is scratch, purged when the packet closes; evidence is kept forever")]
    Scratch(String),
    #[error("key {0:?} is read in place by a step of the packet's pinned workflow")]
    ReadByProtocol(String),
    #[error("key {key:?} encodes to {bytes} bytes, under the {MIN_MOVED_BYTES} the door moves")]
    Small { key: String, bytes: usize },
    #[error(
        "the packet's state event encodes to {event_bytes} bytes, under the {} at which it needs \
         this repair",
        crate::packet_budget::WARN_AT
    )]
    UnderWarning { event_bytes: usize },
    #[error(transparent)]
    Preparation(#[from] PreparationError),
}

impl DoorRefusal {
    /// The row is not the one the references were prepared on: another
    /// writer moved it, and a fresh read is the next step.
    pub fn row_moved(&self) -> bool {
        matches!(
            self,
            Self::Preparation(PreparationError::Invalid(
                Disagreement::Absent(_)
                    | Disagreement::AlreadyReference(_)
                    | Disagreement::Mismatch { .. }
            ))
        )
    }

    pub fn over_budget(&self) -> bool {
        matches!(self, Self::Preparation(PreparationError::OverBudget(_)))
    }
}

/// Why `key` must stay inline on this kind and protocol, whatever its value.
fn held(protocol: &PinnedProtocol, kind: &str, key: &str) -> Option<DoorRefusal> {
    // Job ingress reserves the top-level stop marker on cars only.
    let reserved = RESERVED.contains(&key)
        && (!crate::car::CAR_OPERATOR_STOP_KEYS.contains(&key) || kind == crate::regions::CAR_KIND);
    if reserved || crate::agent_runs::source_keys(kind).contains(&key) || key.starts_with('_') {
        Some(DoorRefusal::Reserved(key.into()))
    } else if crate::scratch::is_scratch(key) {
        Some(DoorRefusal::Scratch(key.into()))
    } else if protocol.steps.contains(&format!("metadata.{key}")) {
        // A substring, so a longer key's mention holds its prefix too:
        // it can only refuse more, and the refusal names the key.
        Some(DoorRefusal::ReadByProtocol(key.into()))
    } else if crate::read_in_place::is_read(key) {
        Some(DoorRefusal::ReadInPlace(key.into()))
    } else {
        None
    }
}

/// `stamp` moved to the last nanosecond of its own second, for MEASURING
/// a packet, never for an event that is stored. A stored stamp's fraction
/// is 0, 3, 6 or 9 digits (chrono's AutoSi drops trailing zeros), so an
/// unchanged packet measured under two live stamps differed by 3 bytes
/// whenever one landed on a whole microsecond — a survey and the answer
/// after a move disagreed, and main's full gate went red at 3a92123c
/// (backlog b20ef71a; the boss-cli twin 2f678bd0). Nine digits is the
/// widest the stamp ever encodes, so the measure is one number for one
/// packet and never under what any stamp would store.
pub(crate) fn at_widest(stamp: &EventStamp) -> EventStamp {
    use chrono::Timelike;
    let mut widest = stamp.clone();
    widest.timestamp = stamp
        .timestamp
        .with_nanosecond(999_999_999)
        .unwrap_or(stamp.timestamp);
    widest
}

/// What the packet's ordinary state event encodes to now, measured at
/// [`at_widest`].
fn event_bytes(current: &Job, stamp: &EventStamp) -> Result<usize, PreparationError> {
    let event = at_widest(stamp)
        .with_partition(current.partition)
        .event(crate::events::JOB_UPDATED, serde_json::to_value(current)?);
    Ok(boss_events::outbox::encoded_len(&event).unwrap_or(usize::MAX))
}

/// [`prepare_job_externalisation`] as the repair door asks it: only on a
/// packet past [`crate::packet_budget::WARN_AT`], and never of a key
/// [`held`] holds. `current` and `protocol` are the transaction's own
/// locked reads; a protocol it could not read refuses. `None` means every
/// reference is already on the row, so a retry stages nothing.
pub fn prepare_for_door(
    protocol: Option<&PinnedProtocol>,
    current: &Job,
    prepared: &BTreeMap<String, Value>,
    stamp: &EventStamp,
) -> Result<Option<PreparedExternalisation>, DoorRefusal> {
    let protocol = protocol.ok_or(DoorRefusal::NoProtocol)?;
    for (key, reference) in prepared {
        if let Some(refusal) = held(protocol, &current.kind, key) {
            return Err(refusal);
        }
        if let Some(value) = current.metadata.get(key).filter(|v| *v != reference) {
            let bytes = crate::packet_budget::metadata_bytes(value);
            if bytes < MIN_MOVED_BYTES && EvidenceRef::from_value(value).is_none() {
                return Err(DoorRefusal::Small {
                    key: key.clone(),
                    bytes,
                });
            }
        }
    }
    let write = prepare_job_externalisation(&protocol.schema, current, prepared, stamp)?;
    if write.is_some() {
        let event_bytes = event_bytes(current, stamp).map_err(DoorRefusal::Preparation)?;
        if event_bytes < crate::packet_budget::WARN_AT {
            return Err(DoorRefusal::UnderWarning { event_bytes });
        }
    }
    Ok(write)
}

/// One value the door would move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Movable {
    pub key: String,
    pub bytes: usize,
    /// The sha256 of the value's `json-v1` bytes: what its reference will
    /// name, and what the log's copy of the original hashes to.
    pub sha256: String,
    /// The bytes the row gives back when a reference stands in its place.
    pub saves: usize,
}

/// One value the door would refuse, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub key: String,
    pub why: String,
}

/// What the door would do to a packet as it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Survey {
    pub event_bytes: usize,
    pub warn_at: usize,
    pub budget: usize,
    pub bound: usize,
    /// Largest first.
    pub movable: Vec<Movable>,
    /// Each inline value of at least [`MIN_MOVED_BYTES`] the door holds.
    pub held: Vec<Held>,
}

/// Survey a packet for the door: which values it would move, largest
/// first, and which large ones it would refuse. The judge is the write's
/// own ([`plan_for_write`]), asked of the candidates together and, where
/// it refuses, of each half — so the preview cannot admit a key the write
/// would not, and one held key among hundreds costs a few asks.
pub fn survey(
    protocol: Option<&PinnedProtocol>,
    current: &Job,
    stamp: &EventStamp,
) -> Result<Survey, DoorRefusal> {
    let protocol = protocol.ok_or(DoorRefusal::NoProtocol)?;
    let mut out = Survey {
        event_bytes: event_bytes(current, stamp).map_err(DoorRefusal::Preparation)?,
        warn_at: crate::packet_budget::WARN_AT,
        budget: crate::packet_budget::BUDGET,
        bound: crate::packet_budget::BOUND,
        movable: Vec::new(),
        held: Vec::new(),
    };
    let mut candidates = Vec::new();
    for (key, value) in current.metadata.as_object().into_iter().flatten() {
        let bytes = serde_json::to_vec(value).map_err(PreparationError::Encode)?;
        if bytes.len() < MIN_MOVED_BYTES || EvidenceRef::from_value(value).is_some() {
            continue;
        }
        if let Some(why) = held(protocol, &current.kind, key) {
            out.held.push(Held {
                key: key.clone(),
                why: why.to_string(),
            });
            continue;
        }
        // The reference a writer would store, under an id of the same
        // length as any the store answers.
        let reference = EvidenceRef {
            file_id: uuid::Uuid::nil(),
            sha256: boss_core::evidence::sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            mime: boss_core::evidence::JSON_MIME.into(),
            encoding: Encoding::JsonV1,
        };
        let stands = reference.to_value();
        candidates.push((
            Movable {
                key: key.clone(),
                bytes: bytes.len(),
                saves: bytes
                    .len()
                    .saturating_sub(crate::packet_budget::metadata_bytes(&stands)),
                sha256: reference.sha256,
            },
            stands,
        ));
    }
    // A row whose own contract cannot be read refuses every key alike;
    // asked once, not once per key.
    let unreadable = crate::metadata_immutability::validate_protocol(
        &protocol.schema,
        &current.metadata,
        &current.metadata,
        None,
    )
    .and_then(|()| {
        crate::metadata_immutability::preserve(&current.metadata, &current.metadata, false)
    });
    if let Err(why) = unreadable {
        out.held.extend(candidates.into_iter().map(|(m, _)| Held {
            key: m.key,
            why: why.clone(),
        }));
        return Ok(out);
    }
    let mut asks = vec![candidates.as_slice()];
    while let Some(ask) = asks.pop() {
        if ask.is_empty() {
            continue;
        }
        let prepared: BTreeMap<String, Value> = ask
            .iter()
            .map(|(m, reference)| (m.key.clone(), reference.clone()))
            .collect();
        match plan_for_write(&protocol.schema, &current.metadata, &prepared) {
            Ok(_) => out.movable.extend(ask.iter().map(|(m, _)| m.clone())),
            Err(why) if ask.len() == 1 => out.held.push(Held {
                key: ask[0].0.key.clone(),
                why: why.to_string(),
            }),
            Err(_) => {
                let (left, right) = ask.split_at(ask.len() / 2);
                asks.extend([left, right]);
            }
        }
    }
    out.movable
        .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
    out.held.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

/// What the door left: the row, and the keys this call moved. Empty when
/// every reference was already there, so nothing was written.
#[derive(Debug, Clone)]
pub struct Externalised {
    pub job: Job,
    pub moved: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::{
        actor::ActorId,
        evidence::{JSON_MIME, sha256_hex},
        job::{Priority, Subject},
        partition::Partition,
    };
    use serde_json::json;

    /// The reference a writer would have stored for `value`.
    fn reference_to(value: &Value) -> Value {
        let bytes = serde_json::to_vec(value).unwrap();
        EvidenceRef {
            file_id: uuid::Uuid::new_v4(),
            sha256: sha256_hex(&bytes),
            size_bytes: bytes.len() as u64,
            mime: JSON_MIME.into(),
            encoding: Encoding::JsonV1,
        }
        .to_value()
    }

    fn before() -> Value {
        json!({
            "checkpoint": {"at": "2026-10-05", "notes": "n".repeat(70_000)},
            "receipt": "r".repeat(80_000),
            "kept": true,
        })
    }

    fn job_with_evidence() -> (Job, EventStamp) {
        let stamp = EventStamp::new("jobs", ActorId::Human("emp-operator".into()));
        let mut job = Job::new(
            "fixture",
            Subject::new("custom", "externalisation"),
            "Evidence-heavy job",
            "emp-owner",
            Priority::Standard,
            stamp.timestamp.date_naive(),
        )
        .with_partition(Partition::Shadow);
        job.metadata = json!({"original": "a".repeat(90_000), "padding": ""});
        (job, stamp)
    }

    /// The metadata merge door's reserved keys live in its own source
    /// and in [`RESERVED`]; a key added there and not here would open
    /// this door around it (CLAUDE.md §9a).
    // crate pin — it reads this crate's own two doors, so a car that adds
    // a key to one learns it in `infra/gate.sh --lint` (backlog 9cda1e26)
    #[test]
    fn the_door_holds_every_key_the_merge_door_judges() {
        let door = include_str!("http/jobs.rs");
        let (_, door) = door
            .split_once("async fn patch_job_metadata_inner")
            .unwrap();
        let (door, _) = door.split_once("\nstruct JudgedMove").unwrap();
        let (here, _) = include_str!("externalise.rs")
            .split_once("\n#[cfg(test)]\nmod tests")
            .unwrap();
        let (_, list) = here.split_once("const RESERVED").unwrap();
        let (list, _) = list.split_once("];").unwrap();
        // The scoped loop and held share one definition. Recognize just
        // that lookup, so a different dynamic lookup still fails the scan.
        let scoped_lookup = concat!(
            "for &key in crate::agent_runs::source_keys(&existing.kind) {\n",
            "        if let Some(sent) = patch.get(key)"
        );
        assert!(door.contains(scoped_lookup));
        assert!(here.contains("crate::agent_runs::source_keys(kind).contains(&key)"));
        let door = door.replacen(scoped_lookup, "", 1);
        let mut judged = std::collections::BTreeSet::new();
        for call in ["patch.contains_key(", "patch.get(", "patch.remove("] {
            for site in door.split(call).skip(1) {
                let argument = site
                    .split(')')
                    .next()
                    .unwrap()
                    .trim_matches(['&', ' ', '\n']);
                judged.insert(argument.to_owned());
            }
        }
        // The wrapped-body check names a shape, not a packet's key.
        assert!(judged.remove("\"metadata\""), "{judged:?}");
        assert!(judged.len() >= 9, "the scan reads the door: {judged:?}");
        for key in &judged {
            assert!(list.contains(key), "{key} is judged there and movable here");
        }
        assert!(
            list.contains("crate::field_writer::HOST_KEY"),
            "the host is judged through refuse_host_move, by no such call"
        );
    }

    #[test]
    fn only_cars_reserve_operator_stop_in_the_survey() {
        let (mut job, stamp) = job_with_evidence();
        let protocol = PinnedProtocol {
            schema: Value::Null,
            steps: String::new(),
        };
        let key = crate::car::OPERATOR_STOP;
        job.metadata[key] = json!("fixture".repeat(MIN_MOVED_BYTES));

        let ordinary = survey(Some(&protocol), &job, &stamp).unwrap();
        assert!(ordinary.movable.iter().any(|entry| entry.key == key));

        job.kind = crate::regions::CAR_KIND.into();
        let car = survey(Some(&protocol), &job, &stamp).unwrap();
        assert!(car.held.iter().any(|entry| entry.key == key));
        assert!(!car.movable.iter().any(|entry| entry.key == key));
    }

    #[test]
    fn the_door_and_survey_keep_an_agent_runs_source_inline() {
        let (mut job, stamp) = job_with_evidence();
        job.metadata["padding"] = json!("a".repeat(crate::packet_budget::WARN_AT));
        let protocol = PinnedProtocol {
            schema: json!({}),
            steps: String::new(),
        };
        for key in ["packet", "step"] {
            job.metadata[key] = json!("historical inline value".repeat(100));
            let prepared = BTreeMap::from([(key.into(), reference_to(&job.metadata[key]))]);

            job.kind = crate::agent_budget::RUN_KIND.into();
            assert!(matches!(
                prepare_for_door(Some(&protocol), &job, &prepared, &stamp),
                Err(DoorRefusal::Reserved(held)) if held == key
            ));
            let preview = survey(Some(&protocol), &job, &stamp).unwrap();
            assert!(preview.held.iter().any(|held| held.key == key));
            assert!(preview.movable.iter().all(|movable| movable.key != key));

            job.kind = "fixture".into();
            assert!(
                prepare_for_door(Some(&protocol), &job, &prepared, &stamp)
                    .unwrap()
                    .is_some()
            );
            let preview = survey(Some(&protocol), &job, &stamp).unwrap();
            assert!(preview.movable.iter().any(|movable| movable.key == key));
        }
    }

    #[test]
    fn externalisation_prepares_one_state_event_and_no_event_on_retry() {
        let (current, stamp) = job_with_evidence();
        let prepared = [(
            "original".into(),
            reference_to(&current.metadata["original"]),
        )]
        .into_iter()
        .collect();
        let write = prepare_job_externalisation(&Value::Null, &current, &prepared, &stamp)
            .unwrap()
            .unwrap();
        assert_eq!(write.event.kind, crate::events::JOB_EVIDENCE_EXTERNALISED);
        assert_eq!(write.event.timestamp, stamp.timestamp);
        let mut payload = write.event.payload;
        assert_eq!(moved_keys(&payload).unwrap(), ["original"]);
        assert_eq!(payload["_actor"], "emp-operator");
        assert_eq!(payload["_partition"], "shadow");
        for key in [MOVED_KEY, "_actor", "_partition", "_simulated"] {
            payload.as_object_mut().unwrap().remove(key);
        }
        let mut expected_row = serde_json::to_value(&current).unwrap();
        expected_row["metadata"]["original"] = prepared["original"].clone();
        assert_eq!(payload, expected_row);
        assert_eq!(payload, serde_json::to_value(&write.job).unwrap());
        assert!(
            prepare_job_externalisation(&Value::Null, &write.job, &prepared, &stamp)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn externalisation_refuses_to_expand_the_row_below_the_ordinary_budget() {
        let (mut current, stamp) = job_with_evidence();
        current.metadata = json!({"checkpoint": true});
        let prepared = [(
            "checkpoint".into(),
            reference_to(&current.metadata["checkpoint"]),
        )]
        .into_iter()
        .collect();

        let plan = plan_for_write(&Value::Null, &current.metadata, &prepared)
            .unwrap()
            .unwrap();
        let original_bytes = serde_json::to_vec(&current.metadata).unwrap().len();
        let replacement_bytes = serde_json::to_vec(&plan.metadata).unwrap().len();
        assert!(replacement_bytes > original_bytes);
        assert!(replacement_bytes < crate::packet_budget::BUDGET);
        let result = prepare_job_externalisation(&Value::Null, &current, &prepared, &stamp);
        assert!(matches!(
            result,
            Err(PreparationError::DoesNotShrink {
                original_bytes: found_original,
                replacement_bytes: found_replacement,
            }) if found_original == original_bytes && found_replacement == replacement_bytes
        ));
    }

    #[test]
    fn externalisation_bounds_the_staged_event_including_its_move_list() {
        use boss_events::outbox::{MAX_STAGED_EVENT_BYTES, encoded_len};

        let (mut current, stamp) = job_with_evidence();
        let prepared = [(
            "original".into(),
            reference_to(&current.metadata["original"]),
        )]
        .into_iter()
        .collect();
        let initial = prepare_job_externalisation(&Value::Null, &current, &prepared, &stamp)
            .unwrap()
            .unwrap();
        let overhead = encoded_len(&initial.event).unwrap();
        current.metadata["padding"] = json!("a".repeat(MAX_STAGED_EVENT_BYTES - overhead));
        let at_bound = prepare_job_externalisation(&Value::Null, &current, &prepared, &stamp)
            .unwrap()
            .unwrap();
        assert_eq!(
            encoded_len(&at_bound.event).unwrap(),
            MAX_STAGED_EVENT_BYTES
        );
        current.metadata["padding"] = json!("a".repeat(MAX_STAGED_EVENT_BYTES - overhead + 1));
        let Err(refusal) = prepare_job_externalisation(&Value::Null, &current, &prepared, &stamp)
        else {
            panic!("a shorter row still cannot cross the actual event bound");
        };
        assert!(matches!(refusal,
            PreparationError::OverBudget(refusal)
                if refusal.over_bound && refusal.event_bytes == MAX_STAGED_EVENT_BYTES + 1
        ));
    }

    /// An unchanged packet measures the same whatever instant it is
    /// measured at. A stored stamp's fraction is 0, 3, 6 or 9 digits
    /// (chrono's AutoSi drops trailing zeros), so two reads of one
    /// packet differed by 3 bytes when one stamp landed on a whole
    /// microsecond: main went red on 307003 against 307006 (backlog
    /// b20ef71a; the boss-cli twin is 2f678bd0). The door measures at
    /// the widest fraction, so its number is never under what any
    /// stamp would store.
    #[test]
    fn an_unchanged_packet_measures_the_same_under_every_stamp() {
        use boss_events::outbox::encoded_len;
        use chrono::TimeZone;

        let (current, stamp) = job_with_evidence();
        let protocol = PinnedProtocol {
            schema: Value::Null,
            steps: String::new(),
        };
        let second = chrono::Utc
            .with_ymd_and_hms(2026, 12, 12, 6, 57, 40)
            .unwrap();
        let stamps = [
            ("a whole second", second),
            (
                "a whole millisecond",
                second + chrono::Duration::milliseconds(156),
            ),
            (
                "a whole microsecond",
                second + chrono::Duration::microseconds(156_545),
            ),
            (
                "an odd nanosecond",
                second + chrono::Duration::nanoseconds(156_545_881),
            ),
        ];
        let stored: Vec<usize> = stamps
            .iter()
            .map(|(_, at)| {
                let event = stamp
                    .clone()
                    .with_timestamp(*at)
                    .with_partition(current.partition)
                    .event(
                        crate::events::JOB_UPDATED,
                        serde_json::to_value(&current).unwrap(),
                    );
                encoded_len(&event).unwrap()
            })
            .collect();
        // The mechanism: what a stamp STORES varies with its digits.
        let widest = stored[3];
        assert_eq!(
            [widest - stored[0], widest - stored[1], widest - stored[2]],
            [10, 6, 3],
            "{stored:?}"
        );
        for (name, at) in stamps {
            let stamp = stamp.clone().with_timestamp(at);
            let measured = survey(Some(&protocol), &current, &stamp)
                .unwrap()
                .event_bytes;
            assert_eq!(measured, widest, "the survey, at {name}");
            assert_eq!(
                event_bytes(&current, &stamp).unwrap(),
                widest,
                "the door's own measure, at {name}"
            );
        }
    }

    #[test]
    fn the_write_plan_replaces_only_selected_values_in_key_order() {
        let current = before();
        let checkpoint = reference_to(&current["checkpoint"]);
        let receipt = reference_to(&current["receipt"]);
        let prepared = [
            ("receipt".into(), receipt.clone()),
            ("checkpoint".into(), checkpoint.clone()),
        ]
        .into_iter()
        .collect();
        let plan = plan_for_write(&Value::Null, &current, &prepared)
            .unwrap()
            .unwrap();
        assert_eq!(plan.moved, ["checkpoint", "receipt"]);
        assert_eq!(
            plan.metadata,
            json!({
                "checkpoint": checkpoint,
                "receipt": receipt,
                "kept": true,
            })
        );
        assert_eq!(judge(&current, &plan.metadata, &plan.moved), Ok(()));
        assert_eq!(
            plan_for_write(&Value::Null, &plan.metadata, &prepared),
            Ok(None),
            "an exact retry stages no second event"
        );
    }

    #[test]
    fn the_write_plan_refuses_stale_originals_and_different_references() {
        let current = before();
        let prepared = [("receipt".into(), reference_to(&current["receipt"]))]
            .into_iter()
            .collect();
        let mut changed = current.clone();
        changed["receipt"] = json!("different bytes");
        assert!(matches!(
            plan_for_write(&Value::Null, &changed, &prepared),
            Err(Disagreement::Mismatch { key, .. }) if key == "receipt"
        ));
        changed["receipt"] = reference_to(&current["receipt"]);
        assert_eq!(
            plan_for_write(&Value::Null, &changed, &prepared),
            Err(Disagreement::AlreadyReference("receipt".into()))
        );
        assert_eq!(
            plan_for_write(&Value::Null, &json!({}), &prepared),
            Err(Disagreement::Absent("receipt".into()))
        );
    }

    #[test]
    fn the_write_plan_uses_the_pinned_metadata_contract() {
        let current = before();
        let prepared = [("receipt".into(), reference_to(&current["receipt"]))]
            .into_iter()
            .collect();
        let schema = json!({"properties": {"receipt": {"type": "string"}}});
        assert_eq!(
            plan_for_write(&schema, &current, &prepared),
            Err(Disagreement::DeclaredKey("receipt".into()))
        );
    }

    #[test]
    fn equal_non_references_are_not_idempotent_retries() {
        let original = json!("still inline");
        let mut wrong_encoding = reference_to(&original);
        wrong_encoding["$evidence"]["encoding"] = json!("bytes");
        let mut malformed = reference_to(&original);
        malformed["$evidence"]["sha256"] = json!("invalid");
        for previous in [original, malformed, wrong_encoding] {
            let current = json!({"receipt": previous});
            let prepared = [("receipt".into(), previous)].into_iter().collect();
            assert!(plan_for_write(&Value::Null, &current, &prepared).is_err());
        }
    }

    #[test]
    fn the_write_plan_rejects_an_empty_request_and_reports_only_new_moves() {
        let current = before();
        let checkpoint = reference_to(&current["checkpoint"]);
        let receipt = reference_to(&current["receipt"]);
        let mut partly_moved = current.clone();
        partly_moved["checkpoint"] = checkpoint.clone();
        partly_moved["kept"] = json!("newer unrelated value");
        let prepared = [
            ("checkpoint".into(), checkpoint),
            ("receipt".into(), receipt.clone()),
        ]
        .into_iter()
        .collect();
        let plan = plan_for_write(&Value::Null, &partly_moved, &prepared)
            .unwrap()
            .unwrap();
        assert_eq!(plan.moved, ["receipt"]);
        assert_eq!(plan.metadata["receipt"], receipt);
        assert_eq!(plan.metadata["checkpoint"], partly_moved["checkpoint"]);
        assert_eq!(plan.metadata["kept"], partly_moved["kept"]);
        assert_eq!(
            plan_for_write(&Value::Null, &current, &Default::default()),
            Err(Disagreement::NoKeys)
        );
    }

    fn moved(keys: &[&str]) -> Vec<String> {
        keys.iter().map(|k| (*k).to_string()).collect()
    }

    /// `before` with each named key swapped for its own reference.
    fn externalised(keys: &[&str]) -> Value {
        let mut after = before();
        for key in keys {
            after[*key] = reference_to(&before()[*key]);
        }
        after
    }

    #[test]
    fn writer_eligibility_refuses_keys_declared_by_the_pinned_workflow() {
        let original = before();
        let replacement = externalised(&["receipt"]);
        let keys = moved(&["receipt"]);
        for schema in [
            json!({"properties": {"receipt": {"type": "string"}}}),
            json!({"required": ["receipt"]}),
            json!({"immutable_fields": ["receipt"]}),
            json!({"guarded_fields": ["receipt"]}),
            json!({"conditional_fields": ["receipt"]}),
            json!({"required_values": {"receipt": original["receipt"]}}),
        ] {
            let error = judge_for_write(&schema, &original, &replacement, &keys)
                .expect_err("an exact original cannot make a declared field eligible");
            assert!(error.to_string().contains("receipt"), "{error}");
        }
        let unrelated = json!({"properties": {"kept": {"type": "boolean"}}, "required": ["kept"]});
        assert_eq!(
            judge_for_write(&unrelated, &original, &replacement, &keys),
            Ok(())
        );
    }

    #[test]
    fn writer_eligibility_preserves_bindings_and_reuses_the_original_byte_check() {
        let mut original = before();
        let mut replacement = externalised(&["receipt"]);
        let bindings = json!({"receipt": original["receipt"]});
        original[crate::metadata_immutability::KEY] = bindings.clone();
        replacement[crate::metadata_immutability::KEY] = bindings;
        let keys = moved(&["receipt"]);
        let error = judge_for_write(&json!({}), &original, &replacement, &keys)
            .expect_err("a binding still protects its original without a declaration");
        assert!(error.to_string().contains("receipt"), "{error}");

        let mut replacement = externalised(&["receipt"]);
        replacement["receipt"] = reference_to(&json!("different original"));
        assert!(matches!(
            judge_for_write(&json!({}), &before(), &replacement, &keys),
            Err(Disagreement::Mismatch { key, .. }) if key == "receipt"
        ));
    }

    #[test]
    fn a_reference_to_each_original_it_replaced_is_judged_kept() {
        let after = externalised(&["checkpoint", "receipt"]);
        assert_eq!(
            judge(&before(), &after, &moved(&["receipt", "checkpoint"])),
            Ok(())
        );
        assert_eq!(
            judge(&before(), &externalised(&["receipt"]), &moved(&["receipt"])),
            Ok(())
        );
    }

    #[test]
    fn a_reference_to_other_bytes_is_a_mismatch_naming_its_key() {
        let mut after = before();
        after["receipt"] = reference_to(&json!("not the original"));
        let got = judge(&before(), &after, &moved(&["receipt"]));
        assert!(
            matches!(&got, Err(Disagreement::Mismatch { key, error: EvidenceError::Mismatch { .. } }) if key == "receipt"),
            "{got:?}"
        );
    }

    #[test]
    fn a_deleted_value_is_not_an_externalisation() {
        let mut after = before();
        after.as_object_mut().unwrap().remove("receipt");
        let got = judge(&before(), &after, &moved(&["receipt"]));
        assert!(
            matches!(&got, Err(Disagreement::NotReference { key, .. }) if key == "receipt"),
            "{got:?}"
        );
        let mut after = before();
        after["receipt"] = json!("short note");
        assert!(matches!(
            judge(&before(), &after, &moved(&["receipt"])),
            Err(Disagreement::NotReference { .. })
        ));
    }

    #[test]
    fn a_broken_reference_shape_is_refused_not_passed() {
        let mut after = externalised(&["receipt"]);
        after["receipt"]["$evidence"]["sha256"] = json!("not-hex");
        let got = judge(&before(), &after, &moved(&["receipt"]));
        assert!(
            matches!(&got, Err(Disagreement::NotReference { .. })),
            "{got:?}"
        );
    }

    #[test]
    fn a_bytes_reference_cannot_stand_for_a_json_value() {
        let mut after = externalised(&["receipt"]);
        after["receipt"]["$evidence"]["encoding"] = json!("bytes");
        let got = judge(&before(), &after, &moved(&["receipt"]));
        assert!(
            matches!(
                &got,
                Err(Disagreement::NotJson {
                    encoding: Encoding::Bytes,
                    ..
                })
            ),
            "{got:?}"
        );
    }

    #[test]
    fn a_key_absent_before_kept_no_original() {
        let mut after = externalised(&["receipt"]);
        after["invented"] = reference_to(&json!("x"));
        let got = judge(&before(), &after, &moved(&["receipt", "invented"]));
        assert_eq!(got, Err(Disagreement::Absent("invented".into())));
    }

    #[test]
    fn a_key_that_was_already_a_reference_is_not_moved_again() {
        let once = externalised(&["receipt"]);
        let got = judge(&once, &once, &moved(&["receipt"]));
        assert_eq!(got, Err(Disagreement::AlreadyReference("receipt".into())));
    }

    #[test]
    fn any_other_key_that_moves_is_named() {
        let mut after = externalised(&["receipt"]);
        after["kept"] = json!(false);
        assert_eq!(
            judge(&before(), &after, &moved(&["receipt"])),
            Err(Disagreement::Unlisted("kept".into()))
        );
        let mut after = externalised(&["receipt"]);
        after.as_object_mut().unwrap().remove("kept");
        assert_eq!(
            judge(&before(), &after, &moved(&["receipt"])),
            Err(Disagreement::Unlisted("kept".into()))
        );
        let mut after = externalised(&["receipt"]);
        after["added"] = json!(1);
        assert_eq!(
            judge(&before(), &after, &moved(&["receipt"])),
            Err(Disagreement::Unlisted("added".into()))
        );
    }

    #[test]
    fn an_empty_or_repeated_list_proves_nothing() {
        let after = externalised(&["receipt"]);
        assert_eq!(judge(&before(), &after, &[]), Err(Disagreement::NoKeys));
        assert_eq!(
            judge(&before(), &after, &moved(&["receipt", "receipt"])),
            Err(Disagreement::Repeated("receipt".into()))
        );
    }

    /// The file store in memory: what it holds, and whether it answers.
    #[derive(Default)]
    struct Files {
        held: std::sync::Mutex<std::collections::HashMap<uuid::Uuid, Vec<u8>>>,
        dark: bool,
    }

    #[async_trait::async_trait]
    impl EvidenceStore for Files {
        async fn put(
            &self,
            bytes: &[u8],
            _: &str,
        ) -> Result<boss_core::evidence::Stored, boss_core::evidence::PutRefusal> {
            let file_id = uuid::Uuid::new_v4();
            self.held.lock().unwrap().insert(file_id, bytes.to_vec());
            Ok(boss_core::evidence::Stored {
                file_id,
                sha256: sha256_hex(bytes),
                size_bytes: bytes.len() as u64,
            })
        }
        async fn get(
            &self,
            file_id: uuid::Uuid,
        ) -> Result<Vec<u8>, boss_core::evidence::GetRefusal> {
            if self.dark {
                return Err(boss_core::evidence::GetRefusal::Unreadable(
                    "GET /api/files -> 503".into(),
                ));
            }
            self.held
                .lock()
                .unwrap()
                .get(&file_id)
                .cloned()
                .ok_or_else(|| {
                    boss_core::evidence::GetRefusal::Absent("GET /api/files -> 404".into())
                })
        }
    }

    /// `before()` with `keys` swapped for references a writer stored in
    /// `files`, read back and verified.
    async fn stored_in(files: &Files, keys: &[&str]) -> Value {
        let mut after = before();
        for key in keys {
            let reference = boss_core::evidence::externalise_json(files, &after[*key])
                .await
                .unwrap();
            after[*key] = reference.to_value();
        }
        after
    }

    #[tokio::test]
    async fn each_moved_file_that_reads_back_equal_is_read() {
        let files = Files::default();
        let after = stored_in(&files, &["receipt", "checkpoint"]).await;
        let keys = moved(&["receipt", "checkpoint"]);
        assert_eq!(judge(&before(), &after, &keys), Ok(()));
        assert_eq!(read_back(Some(&files), &after, &keys).await, ReadBack::Read);
    }

    /// The defect (backlog 065b9d3c): a reference whose hash names the
    /// original exactly but whose file was never stored judged kept, and
    /// nothing read the store to say otherwise.
    #[tokio::test]
    async fn a_reference_to_a_file_the_store_does_not_hold_is_refuted_by_name() {
        let files = Files::default();
        let mut after = stored_in(&files, &["checkpoint"]).await;
        after["receipt"] = reference_to(&before()["receipt"]);
        let keys = moved(&["checkpoint", "receipt"]);
        assert_eq!(
            judge(&before(), &after, &keys),
            Ok(()),
            "the hash alone cannot see it"
        );
        let missing = EvidenceRef::from_value(&after["receipt"])
            .unwrap()
            .unwrap()
            .file_id;
        let found = read_back(Some(&files), &after, &keys).await;
        let ReadBack::Refuted(Disagreement::Artifact { key, error }) = &found else {
            panic!("a file the store does not hold is refuted, not {found:?}");
        };
        assert_eq!(key, "receipt");
        assert_eq!(
            error,
            &EvidenceError::Absent {
                file_id: missing,
                reason: "GET /api/files -> 404".into()
            }
        );
        let ReadBack::Refuted(said) = found else {
            unreachable!()
        };
        assert!(
            said.to_string().contains("\"receipt\"")
                && said.to_string().contains(&missing.to_string()),
            "the refusal names the key and the file: {said}"
        );
    }

    #[tokio::test]
    async fn a_file_that_holds_other_bytes_is_refuted_as_a_mismatch() {
        let files = Files::default();
        let after = stored_in(&files, &["receipt"]).await;
        let file_id = EvidenceRef::from_value(&after["receipt"])
            .unwrap()
            .unwrap()
            .file_id;
        files
            .held
            .lock()
            .unwrap()
            .insert(file_id, b"\"not the original\"".to_vec());
        let found = read_back(Some(&files), &after, &moved(&["receipt"])).await;
        assert!(
            matches!(
                &found,
                ReadBack::Refuted(Disagreement::Artifact {
                    key,
                    error: EvidenceError::Mismatch { file_id: named, .. },
                }) if key == "receipt" && *named == file_id
            ),
            "{found:?}"
        );
    }

    /// An unreadable store, or none at all, says nothing about the
    /// artifacts: UNKNOWN, never read and never refuted.
    #[tokio::test]
    async fn an_unreadable_store_or_none_is_unknown_never_read() {
        let files = Files::default();
        let after = stored_in(&files, &["receipt"]).await;
        let keys = moved(&["receipt"]);
        let dark = Files {
            dark: true,
            ..Files::default()
        };
        for found in [
            read_back(Some(&dark), &after, &keys).await,
            read_back(None, &after, &keys).await,
        ] {
            assert!(matches!(found, ReadBack::Unknown(_)), "{found:?}");
        }
    }

    #[test]
    fn the_moved_keys_are_read_off_the_payload_and_refused_when_malformed() {
        let payload = json!({"id": "j", MOVED_KEY: ["receipt", "checkpoint"]});
        assert_eq!(moved_keys(&payload), Ok(moved(&["receipt", "checkpoint"])));
        for bad in [
            json!({"id": "j"}),
            json!({MOVED_KEY: "receipt"}),
            json!({MOVED_KEY: [1]}),
        ] {
            assert!(
                matches!(moved_keys(&bad), Err(Disagreement::Malformed(_))),
                "{bad}"
            );
        }
    }
}
