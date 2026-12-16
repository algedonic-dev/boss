//! Immutable first step evidence; ordinary metadata remains replaceable.
use boss_core::{
    job::{JobId, StepId},
    publisher::EventStamp,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The full server record, returned unchanged on replay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FirstRecord {
    pub job_id: JobId,
    pub step_id: StepId,
    pub key: String,
    pub value: Value,
    pub actor: boss_core::actor::ActorId,
    pub recorded_at: DateTime<Utc>,
    pub event_id: uuid::Uuid,
    /// Authoritative scalar spelling survives a JSONB projection round trip.
    pub value_json: String,
    /// The bytes `digest` hashes. The receipt and the HTTP door keep them, as
    /// the number array every reader parses; the event leaves them out.
    pub canonical: Vec<u8>,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "result", content = "record", rename_all = "snake_case")]
pub enum FirstRecordResult {
    Recorded(FirstRecord),
    Replayed(FirstRecord),
    Conflict {
        job_id: JobId,
        step_id: StepId,
        key: String,
    },
    Terminal,
    NotFound,
}

impl FirstRecord {
    /// The complete immutable fact, shared by repositories and callers
    /// choosing whether an original must ride as an attachment. The value
    /// is in it three times (the step's state, `value` and `value_json`),
    /// so measuring the original JSON alone misses those copies.
    ///
    /// `canonical` stays out: as a JSON number array it was over half of
    /// the event, and it put car 7e0a5c09's source attestation past the
    /// staging bound, so no verdict on that car could be recorded (backlog
    /// a00e812b). [`Self::from_event`] derives it and `digest` proves it.
    pub fn event(
        &self,
        step: &boss_core::job::Step,
        stamp: &EventStamp,
    ) -> boss_core::event::Event {
        let mut payload = serde_json::json!({"step":step,"record":self});
        if let Some(record) = payload["record"].as_object_mut() {
            record.remove("canonical");
        }
        let mut event = stamp.event(crate::events::STEP_FIRST_RECORDED, payload);
        event.id = self.event_id;
        event
    }

    /// The record an event carries, in either stored shape. An event staged
    /// before backlog a00e812b holds `canonical`, and it is read as written;
    /// only its absence is answered from the authoritative scalar spelling.
    /// The caller checks `digest` over whichever it was.
    pub(crate) fn from_event(record: &Value) -> Result<Self, serde_json::Error> {
        let mut record = record.clone();
        if record.get("canonical").is_none()
            && let Some(spelling) = record.get("value_json").and_then(Value::as_str)
        {
            let value: Value = serde_json::from_str(spelling)?;
            record["canonical"] = boss_core::job::canonical_json_bytes(&value).into();
        }
        serde_json::from_value(record)
    }

    pub fn new(
        job_id: JobId,
        step_id: StepId,
        key: &str,
        value: &Value,
        stamp: &EventStamp,
        event_id: uuid::Uuid,
    ) -> Self {
        use sha2::{Digest, Sha256};
        let canonical = boss_core::job::canonical_json_bytes(value);
        Self {
            job_id,
            step_id,
            key: key.into(),
            value: value.clone(),
            actor: stamp.actor().clone(),
            recorded_at: stamp.timestamp,
            event_id,
            value_json: value.to_string(),
            digest: hex::encode(Sha256::digest(&canonical)),
            canonical,
        }
    }
    pub fn matches(&self, value: &Value) -> bool {
        self.canonical == boss_core::job::canonical_json_bytes(value)
    }
}

pub(crate) fn valid_key(key: &str) -> bool {
    !key.trim().is_empty() && key.len() <= 256 && key != crate::flow_resources::TOKEN_KEY
}

pub(crate) fn preserve<'a>(
    records: impl Iterator<Item = &'a FirstRecord>,
    metadata: &Value,
) -> Result<(), crate::port::JobsError> {
    for record in records {
        if !metadata
            .get(&record.key)
            .is_some_and(|value| record.matches(value))
        {
            return Err(crate::port::JobsError::FirstRecordImmutable {
                id: record.step_id,
                key: record.key.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receipt as stored before backlog a00e812b. The log holds these and
    /// is never rewritten.
    const STORED: &str = concat!(
        r#"{"job_id":"7e0a5c09-7265-4452-bd62-45a07c97a7f4","#,
        r#""step_id":"094518e8-083f-4758-a350-bdc9aaafef1b","key":"evidence","#,
        r#""value":{"a":1.0},"actor":"automation:test","#,
        r#""recorded_at":"2026-12-15T17:29:00.123456Z","#,
        r#""event_id":"b4a036b2-9fd0-4841-8ff0-b9ae0e7392a2","value_json":"{\"a\":1.0}","#,
        r#""canonical":[123,34,97,34,58,49,46,48,44,125],"#,
        r#""digest":"aaaf13135e293874b57298c5ceff63fbbb78decdb1ab826e8ccbcee2df2b705d"}"#
    );

    #[test]
    fn first_record_reads_both_event_shapes_as_the_same_receipt() {
        let stored: Value = serde_json::from_str(STORED).unwrap();
        let record = FirstRecord::from_event(&stored).unwrap();
        assert_eq!(serde_json::to_string(&record).unwrap(), STORED);
        assert!(record.matches(&serde_json::json!({"a":1.0})));
        assert!(!record.matches(&serde_json::json!({"a":1})));
        let stamp = EventStamp::new("jobs", record.actor.clone());
        let again = FirstRecord::new(
            record.job_id,
            record.step_id,
            &record.key,
            &record.value,
            &stamp,
            record.event_id,
        );
        assert_eq!(again.digest, record.digest, "the digest is unchanged");

        let step = boss_core::job::Step::new(record.job_id, "task", "Record", 0);
        let event = record.event(&step, &stamp);
        assert!(event.payload["record"].get("canonical").is_none());
        assert_eq!(
            FirstRecord::from_event(&event.payload["record"]).unwrap(),
            record
        );

        // Only absence is derived: a present value is read as written.
        let mut wrong = stored.clone();
        wrong["canonical"] = serde_json::json!([0]);
        assert_eq!(FirstRecord::from_event(&wrong).unwrap().canonical, [0]);
        wrong["canonical"] = Value::Null;
        assert!(FirstRecord::from_event(&wrong).is_err());
    }
}
