//! An evidence externalisation, judged against the originals it replaced
//! (backlog 4f8783fb, design 6ab85352 point 5 — the reader half of the
//! repair door, shipped before its writer).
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
//! The reader ships first (builder rule 21.4, readers before writers): a
//! replay that met this kind before this module skipped it as unknown,
//! so the row it describes would silently not be rebuilt.

use std::collections::BTreeMap;

use boss_core::{
    event::Event,
    evidence::{Encoding, EvidenceError, EvidenceRef},
    job::Job,
    publisher::EventStamp,
};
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
    #[error("key {0:?} is declared by the job's pinned workflow")]
    DeclaredKey(String),
    #[error("pinned job metadata contract refused the externalisation: {0}")]
    MetadataContract(String),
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
