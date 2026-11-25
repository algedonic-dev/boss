//! Explicit slice readiness (approved design c519f736), never car provenance.
//!
//! This reader ships before its reserved writer and trusted source observer.
//! Production claims pass no source witness and refuse bound work as UNKNOWN.
//! An asserted car head or caller header cannot stand in for that observer.
use boss_core::job::{Job, Step};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{port::JobsError, registry::WorkflowSpec};

pub const CONTRACT_KEY: &str = "claim_contract";
pub const RECORD_KEY: &str = "slice_qualification";
pub const CONTRACT: &str = "qualified-slice-v1";

pub fn preserve(before: &Value, after: &Value) -> Result<(), JobsError> {
    preserve_keys(before, after, &[CONTRACT_KEY, RECORD_KEY])
}

/// A protocol move may change its declaration, never its source qualification.
pub(crate) fn preserve_qualification(before: &Value, after: &Value) -> Result<(), JobsError> {
    preserve_keys(before, after, &[RECORD_KEY])
}

pub(crate) fn admit_creation(metadata: &Value) -> Result<(), JobsError> {
    preserve_qualification(&Value::Null, metadata)
}

fn preserve_keys(before: &Value, after: &Value, keys: &[&str]) -> Result<(), JobsError> {
    for &key in keys {
        if before.get(key) != after.get(key) {
            return Err(JobsError::SelectionConflict(format!(
                "{key} is reserved for its pinned protocol/source writer"
            )));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Qualification {
    pub schema: u8,
    pub job: Uuid,
    pub step: Uuid,
    pub car: Uuid,
    pub head: String,
    pub gate: Uuid,
    pub generation: u64,
    pub command: Uuid,
    pub event: Uuid,
}

impl Qualification {
    fn validate(&self, job: &Job, step: &Step) -> Result<(), String> {
        if self.schema != 1
            || self.generation == 0
            || self.job != *job.id.inner().as_uuid()
            || self.step != *step.id.inner().as_uuid()
            || step.job_id != job.id
            || [
                self.job,
                self.step,
                self.car,
                self.gate,
                self.command,
                self.event,
            ]
            .iter()
            .any(Uuid::is_nil)
            || self.head.len() != 40
            || !self
                .head
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(
                "qualification identity, generation, schema or exact source head is invalid".into(),
            );
        }
        Ok(())
    }
}

/// Data supplied by the source-binding owner, never decoded from request JSON.
/// Constructing this value alone authenticates nothing: the caller owns the
/// trusted observation and must retain its native read-set fence through commit.
/// No production adapter supplies this observation in the reader-first car.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub qualification: Qualification,
    pub complete: bool,
    pub current_head: String,
    pub current_generation: u64,
    pub gate_head: String,
    pub gate_success: bool,
    pub state: CarState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CarState {
    Waiting,
    /// The existing repair owner identifies this exact car/generation route.
    Repair {
        car: Uuid,
        head: String,
        generation: u64,
    },
    /// Completion remains the protocol's separate responsibility.
    Complete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Judgment {
    Legacy,
    Unbound,
    Waiting { car: Uuid, generation: u64 },
    Repair { car: Uuid, generation: u64 },
}

/// A protocol explicitly declares the contract in this step's defaults.
/// An absent declaration preserves legacy behavior; null/unknown is malformed.
pub fn validate_declaration(defaults: &Value) -> Result<(), String> {
    if let Some(raw) = defaults.get(CONTRACT_KEY)
        && raw.as_str() != Some(CONTRACT)
    {
        return Err("claim_contract must name qualified-slice-v1".into());
    }
    if defaults.get(RECORD_KEY).is_some() {
        return Err(
            "slice_qualification is reserved for its source/gate writer, never protocol defaults"
                .into(),
        );
    }
    Ok(())
}

pub fn judge(
    job: &Job,
    step: &Step,
    protocol: Option<&WorkflowSpec>,
    observation: Option<&Observation>,
) -> Result<Judgment, String> {
    let projected = step.metadata.get(CONTRACT_KEY);
    let record = step.metadata.get(RECORD_KEY);
    let matches: Vec<_> = protocol
        .into_iter()
        .flat_map(|p| &p.steps)
        .filter(|s| step.spec_slug.as_deref() == Some(s.title.as_str()))
        .collect();
    let authored = matches
        .first()
        .and_then(|s| s.metadata_defaults.get(CONTRACT_KEY));
    let declared = matches
        .iter()
        .any(|s| s.metadata_defaults.get(CONTRACT_KEY).is_some());
    if !declared && projected.is_none() && record.is_none() {
        return Ok(Judgment::Legacy);
    }
    let protocol = protocol.ok_or("pinned slice protocol unavailable")?;
    if protocol.kind != job.kind || protocol.version != job.workflow_version {
        return Err("slice protocol disagrees with the packet's immutable pin".into());
    }
    if !declared && projected.is_none() {
        return Ok(Judgment::Legacy);
    }
    if matches.len() != 1 || matches[0].kind != step.kind || step.job_id != job.id {
        return Err(
            "slice step is missing, ambiguous or disagrees with its pinned identity".into(),
        );
    }
    if authored.and_then(Value::as_str) != Some(CONTRACT) || authored != projected {
        return Err(
            "slice claim declaration is missing, malformed or disagrees with its pinned protocol"
                .into(),
        );
    }
    let Some(raw) = record else {
        return Ok(Judgment::Unbound);
    };
    if boss_core::job::canonical_json_bytes(raw).len() > 2048 {
        return Err("slice qualification exceeds its 2048-byte record bound".into());
    }
    let qualification: Qualification = serde_json::from_value(raw.clone())
        .map_err(|e| format!("slice qualification unreadable: {e}"))?;
    qualification.validate(job, step)?;
    let observed = observation.ok_or("trusted current source-binding observation unavailable")?;
    if !observed.complete
        || !observed.gate_success
        || observed.qualification != qualification
        || observed.current_head != qualification.head
        || observed.gate_head != qualification.head
        || observed.current_generation != qualification.generation
    {
        return Err(
            "slice relation population, source head or generation changed or is incomplete".into(),
        );
    }
    match &observed.state {
        CarState::Repair {
            car,
            head,
            generation,
        } if *car == qualification.car
            && head == &qualification.head
            && *generation == qualification.generation =>
        {
            Ok(Judgment::Repair {
                car: *car,
                generation: *generation,
            })
        }
        CarState::Waiting | CarState::Complete => Ok(Judgment::Waiting {
            car: qualification.car,
            generation: qualification.generation,
        }),
        _ => {
            Err("current qualifying gate or exact existing-car repair route is unavailable".into())
        }
    }
}

/// Called inside each authoritative claim's write boundary. Missing witnesses
/// are deliberately UNKNOWN until a later qualified observer adapter ships.
pub fn admit(job: &Job, step: &Step, protocol: Option<&WorkflowSpec>) -> Result<(), JobsError> {
    match judge(job, step, protocol, None) {
        Ok(Judgment::Legacy | Judgment::Unbound) => Ok(()),
        Ok(other) => Err(JobsError::SelectionConflict(format!(
            "slice is carried: {other:?}"
        ))),
        Err(cause) => Err(JobsError::SelectionConflict(format!(
            "slice readiness UNKNOWN: {cause}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::StepSpec;
    use boss_core::job::{Priority, Subject};
    use serde_json::json;

    fn fixture() -> (Job, Step, WorkflowSpec, Observation) {
        let job = Job::new(
            "slice-fixture",
            Subject::new("custom", "fixture"),
            "Source",
            "owner",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
        );
        let mut step = Step::new(job.id, "task", "Build", 0);
        step.spec_slug = Some("build".into());
        step.metadata = json!({CONTRACT_KEY: CONTRACT});
        let mut protocol = WorkflowSpec::platform_seed(
            "slice-fixture",
            "Fixture",
            "test",
            vec!["custom".into()],
            vec![StepSpec {
                title: "build".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                metadata_defaults: json!({CONTRACT_KEY: CONTRACT}),
                ..Default::default()
            }],
        );
        protocol.version = job.workflow_version;
        let qualification = Qualification {
            schema: 1,
            job: *job.id.inner().as_uuid(),
            step: *step.id.inner().as_uuid(),
            car: Uuid::new_v4(),
            head: "a".repeat(40),
            gate: Uuid::new_v4(),
            generation: 1,
            command: Uuid::new_v4(),
            event: Uuid::new_v4(),
        };
        step.metadata[RECORD_KEY] = serde_json::to_value(&qualification).unwrap();
        let observation = Observation {
            current_head: qualification.head.clone(),
            gate_head: qualification.head.clone(),
            current_generation: 1,
            qualification,
            complete: true,
            gate_success: true,
            state: CarState::Waiting,
        };
        (job, step, protocol, observation)
    }

    #[test]
    fn exact_waiting_and_exact_repair_are_different_readiness_answers() {
        let (job, step, protocol, mut observed) = fixture();
        let car = observed.qualification.car;
        assert_eq!(
            judge(&job, &step, Some(&protocol), Some(&observed)),
            Ok(Judgment::Waiting { car, generation: 1 })
        );
        observed.state = CarState::Repair {
            car,
            head: observed.current_head.clone(),
            generation: 1,
        };
        assert_eq!(
            judge(&job, &step, Some(&protocol), Some(&observed)),
            Ok(Judgment::Repair { car, generation: 1 })
        );
        observed.state = CarState::Repair {
            car: Uuid::new_v4(),
            head: observed.current_head.clone(),
            generation: 1,
        };
        assert!(judge(&job, &step, Some(&protocol), Some(&observed)).is_err());
        assert!(
            admit(&job, &step, Some(&protocol))
                .unwrap_err()
                .to_string()
                .contains("UNKNOWN")
        );
    }

    #[test]
    fn another_slice_and_legacy_provenance_are_not_suppressed() {
        let (mut job, mut step, protocol, observed) = fixture();
        job.metadata =
            json!({"partial_item": Uuid::new_v4(), "superseded_by_item": Uuid::new_v4()});
        step.metadata.as_object_mut().unwrap().remove(RECORD_KEY);
        assert_eq!(
            judge(&job, &step, Some(&protocol), Some(&observed)),
            Ok(Judgment::Unbound)
        );
        step.metadata = json!({});
        let mut legacy = protocol;
        legacy.steps[0].metadata_defaults = json!({});
        assert_eq!(
            judge(&job, &step, Some(&legacy), None),
            Ok(Judgment::Legacy)
        );
        assert!(admit(&job, &step, Some(&legacy)).is_ok());
    }

    #[test]
    fn every_missing_stale_moved_or_incomplete_observation_is_unknown() {
        let (job, step, protocol, observed) = fixture();
        assert!(judge(&job, &step, None, Some(&observed)).is_err());
        assert!(judge(&job, &step, Some(&protocol), None).is_err());
        for case in 0..8 {
            let mut changed = observed.clone();
            match case {
                0 => changed.complete = false,
                1 => changed.current_head = "b".repeat(40),
                2 => changed.gate_head = "b".repeat(40),
                3 => changed.current_generation = 2,
                4 => changed.qualification.gate = Uuid::new_v4(),
                5 => changed.qualification.step = Uuid::new_v4(),
                6 => changed.qualification.command = Uuid::new_v4(),
                _ => changed.gate_success = false,
            }
            assert!(
                judge(&job, &step, Some(&protocol), Some(&changed)).is_err(),
                "case {case}"
            );
        }
    }

    #[test]
    fn explicit_malformed_records_and_declarations_never_become_unbound() {
        let (job, step, protocol, observed) = fixture();
        for raw in [
            Value::Null,
            json!({}),
            json!({"generation":1}),
            json!("x"),
            json!({"extra":"x".repeat(3000)}),
        ] {
            let mut changed = step.clone();
            changed.metadata[RECORD_KEY] = raw;
            assert!(judge(&job, &changed, Some(&protocol), Some(&observed)).is_err());
        }
        for raw in [Value::Null, json!(false), json!("other")] {
            assert!(validate_declaration(&json!({CONTRACT_KEY:raw})).is_err());
        }
        assert!(validate_declaration(&json!({CONTRACT_KEY:CONTRACT})).is_ok());
        assert!(validate_declaration(&json!({RECORD_KEY:{}})).is_err());
        assert!(validate_declaration(&json!({})).is_ok());
        let mut stale = protocol;
        stale.version += 1;
        assert!(judge(&job, &step, Some(&stale), Some(&observed)).is_err());
    }

    #[test]
    fn a_repair_return_does_not_make_a_failed_qualification_gate_successful() {
        let (job, step, protocol, mut observed) = fixture();
        observed.state = CarState::Repair {
            car: observed.qualification.car,
            head: observed.current_head.clone(),
            generation: 1,
        };
        observed.gate_success = false;
        assert!(
            judge(&job, &step, Some(&protocol), Some(&observed)).is_err(),
            "the immutable qualifying gate must be successful even when a later return permits repair"
        );
        observed.gate_success = true;
        assert!(matches!(
            judge(&job, &step, Some(&protocol), Some(&observed)),
            Ok(Judgment::Repair { .. })
        ));
    }

    #[test]
    fn ambiguous_or_wrong_step_and_generation_records_never_fall_back_to_legacy() {
        let (job, step, protocol, observed) = fixture();
        let mut duplicate = protocol.clone();
        duplicate.steps[0].metadata_defaults = json!({});
        duplicate.steps.push(protocol.steps[0].clone());
        let mut unmarked = step.clone();
        unmarked.metadata = json!({});
        assert!(judge(&job, &unmarked, Some(&duplicate), None).is_err());
        for field in ["job", "step", "car", "gate", "command", "event"] {
            let mut changed = step.clone();
            changed.metadata[RECORD_KEY][field] = json!(Uuid::nil());
            assert!(
                judge(&job, &changed, Some(&protocol), Some(&observed)).is_err(),
                "{field}"
            );
        }
        let mut changed = step.clone();
        changed.metadata[RECORD_KEY]["generation"] = json!(0);
        assert!(judge(&job, &changed, Some(&protocol), Some(&observed)).is_err());
        changed = step.clone();
        changed.metadata[RECORD_KEY]["unrecognized"] = json!(true);
        assert!(judge(&job, &changed, Some(&protocol), Some(&observed)).is_err());
        changed = step.clone();
        changed.metadata[RECORD_KEY]["step"] = json!(Uuid::new_v4());
        assert!(judge(&job, &changed, Some(&protocol), Some(&observed)).is_err());
    }

    #[test]
    fn a_record_without_a_contract_cannot_opt_legacy_work_into_suppression() {
        let (job, mut step, mut protocol, _) = fixture();
        protocol.steps[0].metadata_defaults = json!({});
        step.metadata = json!({RECORD_KEY: {"untrusted": "provenance only"}});
        assert_eq!(
            judge(&job, &step, Some(&protocol), None),
            Ok(Judgment::Legacy)
        );
    }
}
