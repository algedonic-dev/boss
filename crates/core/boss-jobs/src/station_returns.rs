//! Return contracts and pop validation for station protocols (ac03ddee, position 2).

use std::collections::{HashMap, HashSet};

use boss_core::job::{Job, JobId, JobStatus, Step, StepField, StepId, StepStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::registry::{StepSpec, WorkflowSpec};
use crate::station_frames::{FramePopped, StationFrame};
use crate::step_registry::StepRegistry;

const MAX_CONTRACT_BYTES: usize = 16_384;
pub(crate) const MAX_NAMES: usize = 64;
const MAX_NAME_BYTES: usize = 128;

/// Stored at `WorkflowSpec.metadata.returns` so existing projections
/// preserve it without adding a column or changing the legacy wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnContract {
    pub version: u32,
    pub outcomes: Vec<ReturnOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnOutcome {
    pub outcome: String,
    #[serde(default)]
    pub required_fields: Vec<String>,
}

impl ReturnContract {
    /// Outcome and field names are unique. The parent routes on those
    /// names independently of declaration order.
    pub(crate) fn same_interface(&self, other: &Self) -> bool {
        self.outcomes.len() == other.outcomes.len()
            && self.outcomes.iter().all(|prior| {
                other.outcomes.iter().any(|next| {
                    next.outcome == prior.outcome
                        && next.required_fields.len() == prior.required_fields.len()
                        && prior
                            .required_fields
                            .iter()
                            .all(|field| next.required_fields.contains(field))
                })
            })
    }

    pub fn read(spec: &WorkflowSpec) -> Result<Option<Self>, String> {
        let Some(value) = spec.metadata.get("returns") else {
            return Ok(None);
        };
        let bytes = serde_json::to_vec(value)
            .map_err(|why| format!("cannot read metadata.returns: {why}"))?;
        if bytes.len() > MAX_CONTRACT_BYTES {
            return Err(format!(
                "metadata.returns exceeds {MAX_CONTRACT_BYTES} bytes"
            ));
        }
        let contract: Self = serde_json::from_slice(&bytes)
            .map_err(|why| format!("invalid metadata.returns: {why}"))?;
        if contract.version == 0
            || contract.outcomes.is_empty()
            || contract.outcomes.len() > MAX_NAMES
        {
            return Err(format!(
                "metadata.returns requires a positive version and 1..={MAX_NAMES} outcomes"
            ));
        }
        let mut outcomes = HashSet::new();
        for outcome in &contract.outcomes {
            if !valid_name(&outcome.outcome) {
                return Err("metadata.returns contains an invalid outcome name".into());
            }
            if !outcomes.insert(outcome.outcome.as_str()) {
                return Err(format!(
                    "metadata.returns repeats outcome `{}`",
                    outcome.outcome
                ));
            }
            if outcome.required_fields.len() > MAX_NAMES {
                return Err(format!(
                    "metadata.returns outcome `{}` exceeds {MAX_NAMES} required fields",
                    outcome.outcome
                ));
            }
            let mut fields = HashSet::new();
            for field in &outcome.required_fields {
                if !valid_name(field) || crate::scratch::is_scratch(field) {
                    return Err(format!(
                        "metadata.returns outcome `{}` requires an invalid or temporary packet field",
                        outcome.outcome
                    ));
                }
                if !fields.insert(field.as_str()) {
                    return Err(format!(
                        "metadata.returns outcome `{}` repeats required field `{field}`",
                        outcome.outcome
                    ));
                }
            }
        }
        Ok(Some(contract))
    }
}

/// One mapping in the pinned workflow's `metadata.packet_outputs` list.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PacketOutputDeclaration {
    step: String,
    field: String,
    packet_field: String,
}

/// One `metadata.packet_outputs` mapping as the writer will honour it:
/// the packet field, and the producer step and required field it is
/// copied from.
pub(crate) struct PacketOutput<'a> {
    pub packet_field: String,
    pub producer: &'a StepSpec,
    pub field: &'a StepField,
}

/// Read and judge the pinned workflow's `metadata.packet_outputs`: the
/// planner below writes only what this returns, and the publish lint
/// credits only what it returns, so the guarantee and the writer read
/// one rule. `Ok(None)` when the workflow declares no outputs.
pub(crate) fn packet_outputs<'a>(
    spec: &'a WorkflowSpec,
    contract: &ReturnContract,
) -> Result<Option<Vec<PacketOutput<'a>>>, String> {
    let Some(raw) = spec.metadata.get("packet_outputs") else {
        return Ok(None);
    };
    let bytes = serde_json::to_vec(raw)
        .map_err(|why| format!("cannot read metadata.packet_outputs: {why}"))?;
    if bytes.len() > MAX_CONTRACT_BYTES {
        return Err(format!(
            "metadata.packet_outputs exceeds {MAX_CONTRACT_BYTES} bytes"
        ));
    }
    let declarations: Vec<PacketOutputDeclaration> = serde_json::from_slice(&bytes)
        .map_err(|why| format!("invalid metadata.packet_outputs: {why}"))?;
    if declarations.is_empty() || declarations.len() > MAX_NAMES {
        return Err(format!(
            "metadata.packet_outputs requires 1..={MAX_NAMES} mappings"
        ));
    }
    let mut destinations = HashSet::new();
    let mut outputs = Vec::with_capacity(declarations.len());
    for output in declarations {
        let destination = output.packet_field;
        // Confine proposals to ordinary output data, away from packet
        // control keys and the scratch area purged at close.
        if !valid_name(&destination)
            || !destination
                .strip_prefix("return_output.")
                .is_some_and(|suffix| {
                    !suffix.is_empty()
                        && suffix
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                })
            || !contract
                .outcomes
                .iter()
                .any(|outcome| outcome.required_fields.contains(&destination))
        {
            return Err(format!(
                "metadata.packet_outputs: `{destination}` is not a declared return output field"
            ));
        }
        if !destinations.insert(destination.clone()) {
            return Err(format!(
                "metadata.packet_outputs: `{destination}` has multiple packet output mappings"
            ));
        }
        let mut producers = spec
            .steps
            .iter()
            .filter(|producer| producer.title == output.step);
        let producer = producers
            .next()
            .filter(|_| producers.next().is_none())
            .ok_or_else(|| {
                format!("metadata.packet_outputs: `{destination}` requires one producer step")
            })?;
        let mut fields = producer
            .fields
            .iter()
            .filter(|field| field.name == output.field);
        let field = fields
            .next()
            .filter(|field| {
                field.required && field.optional_when.is_none() && fields.next().is_none()
            })
            .filter(|field| valid_name(&field.name) && !crate::scratch::is_scratch(&field.name))
            .ok_or_else(|| {
                format!(
                    "metadata.packet_outputs: `{destination}` must name a required producer field"
                )
            })?;
        outputs.push(PacketOutput {
            packet_field: destination,
            producer,
            field,
        });
    }
    Ok(Some(outputs))
}

/// Packet values proposed by the completion of one admitted producer.
#[derive(Debug)]
pub struct PacketOutputPlan {
    pub job_id: JobId,
    pub frame_id: uuid::Uuid,
    pub step_id: StepId,
    pub values: Map<String, Value>,
}

/// Propose output values from a validated completed producer. The
/// writer — the frame return in `return_station_frame_at`, which plans
/// every completed step of the frame — uses the packet, frame and step
/// snapshots it holds locked, and writes the packet with its audit event
/// in the transaction that records the pop, subject to the packet's
/// metadata rules. The publish lint credits a contract field only where
/// a declaration read by [`packet_outputs`] names a producer the terminal
/// cannot be reached without completing (dbcc0fed).
pub fn plan_packet_outputs(
    job: &Job,
    frames: &[StationFrame],
    spec: &WorkflowSpec,
    step: &Step,
) -> Result<Option<PacketOutputPlan>, String> {
    if spec.metadata.get("packet_outputs").is_none() {
        return Ok(None);
    }
    let frame = pinned_frame(job, frames, spec)?;
    if job.status != JobStatus::Open || step.job_id != job.id || !job.metadata.is_object() {
        return Err("packet output requires an open packet and its completing step".into());
    }
    let mut admitted_ids = HashSet::new();
    let mut completing_spec = None;
    for (&id, expected) in frame.admitted.step_ids.iter().zip(&spec.steps) {
        if id.inner().as_uuid().is_nil() || !admitted_ids.insert(id) {
            return Err(format!(
                "station frame repeats or has an invalid step ID {id}"
            ));
        }
        if id == step.id && step.spec_slug.as_deref() == Some(expected.title.as_str()) {
            completing_spec = Some(expected);
        }
    }
    let completing_spec = completing_spec
        .ok_or_else(|| format!("step {} does not match its admitted workflow step", step.id))?;
    let contract = ReturnContract::read(spec)?.ok_or("pinned workflow has no return contract")?;
    let declarations = packet_outputs(spec, &contract)?.unwrap_or_default();
    let mut values = Map::new();
    for output in &declarations {
        let destination = &output.packet_field;
        let (producer, field) = (output.producer, output.field);
        if producer.title != completing_spec.title {
            continue;
        }
        if step.status != StepStatus::Completed {
            return Err(format!(
                "packet output `{destination}` requires producer completion"
            ));
        }
        if job.metadata.get(destination).is_some() {
            return Err(format!(
                "packet output `{destination}` already exists on the packet"
            ));
        }
        let value = step
            .metadata
            .get(&field.name)
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                format!(
                    "packet output `{destination}` requires step evidence `{}`",
                    field.name
                )
            })?;
        StepRegistry::validate_authored_fields(std::slice::from_ref(field), &step.metadata)
            .map_err(|errors| {
                let reasons = errors.iter().map(ToString::to_string).collect::<Vec<_>>();
                format!(
                    "invalid packet output `{destination}`: {}",
                    reasons.join(", ")
                )
            })?;
        values.insert(destination.clone(), value.clone());
    }
    Ok((!values.is_empty()).then_some(PacketOutputPlan {
        job_id: job.id,
        frame_id: frame.id,
        step_id: step.id,
        values,
    }))
}

/// Derive a proposed pop from the packet's complete replayed frame history.
/// The caller supplies the exact pinned workflow and the packet's current
/// steps. A writer must still check the snapshot it uses when committing
/// the event. This function neither writes the pop nor routes the packet.
pub fn plan_frame_return(
    job: &Job,
    frames: &[StationFrame],
    spec: &WorkflowSpec,
    steps: &[Step],
    terminal_step_id: StepId,
) -> Result<FramePopped, String> {
    judge_frame_return(job, frames, spec, steps, terminal_step_id).map_err(|why| why.to_string())
}

/// Why a frame was not returned: the contract's missing packet fields,
/// which the packet then carries as its named wait ([`HELD_FOR_RETURN`]),
/// or any other refusal, in the words the planner always gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReturnRefusal {
    /// Every required field of `outcome` absent or null on the packet, in
    /// the contract's order.
    MissingFields {
        outcome: String,
        fields: Vec<String>,
    },
    Other(String),
}

impl std::fmt::Display for ReturnRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingFields { outcome, fields } if fields.len() == 1 => write!(
                f,
                "station frame outcome `{outcome}` requires packet field `{}`",
                fields[0]
            ),
            Self::MissingFields { outcome, fields } => write!(
                f,
                "station frame outcome `{outcome}` requires packet fields {}",
                fields
                    .iter()
                    .map(|field| format!("`{field}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Other(why) => f.write_str(why),
        }
    }
}

impl From<String> for ReturnRefusal {
    fn from(why: String) -> Self {
        Self::Other(why)
    }
}

impl From<&str> for ReturnRefusal {
    fn from(why: &str) -> Self {
        Self::Other(why.to_owned())
    }
}

/// [`plan_frame_return`] with its refusal typed, so a writer can tell the
/// contract's missing fields — a wait the packet names — from a frame that
/// is not ready or not well-formed.
pub fn judge_frame_return(
    job: &Job,
    frames: &[StationFrame],
    spec: &WorkflowSpec,
    steps: &[Step],
    terminal_step_id: StepId,
) -> Result<FramePopped, ReturnRefusal> {
    let frame = pinned_frame(job, frames, spec)?;
    let admitted = &frame.admitted;

    // Admission records the IDs in workflow order. Packet sort orders may
    // span other frames, so match the recorded IDs and stable spec slugs.
    let mut admitted_rows = HashMap::with_capacity(admitted.step_ids.len());
    for (&id, expected) in admitted.step_ids.iter().zip(&spec.steps) {
        if id.inner().as_uuid().is_nil() || admitted_rows.insert(id, (expected, None)).is_some() {
            return Err(format!("station frame repeats or has an invalid step ID {id}").into());
        }
    }
    for step in steps {
        if let Some((expected, row)) = admitted_rows.get_mut(&step.id)
            && (step.job_id != job.id
                || step.spec_slug.as_deref() != Some(expected.title.as_str())
                || row.replace(step).is_some())
        {
            return Err(format!(
                "station frame step {} is duplicated or does not match its pinned spec",
                step.id
            )
            .into());
        }
    }

    // Use admission order so the same incomplete snapshot always names the
    // same missing prerequisite.
    let mut terminal = None;
    for id in &admitted.step_ids {
        let Some((expected, Some(step))) = admitted_rows.get(id) else {
            return Err(format!("station frame step {id} is missing").into());
        };
        if !matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
            return Err(format!("station frame step {id} is {:?}", step.status).into());
        }
        if *id == terminal_step_id && step.status == StepStatus::Completed {
            terminal = expected.terminal.as_ref();
        }
    }
    let terminal = terminal.ok_or_else(|| {
        format!("step {terminal_step_id} is not a completed terminal of the current station frame")
    })?;
    let contract = ReturnContract::read(spec)?.ok_or("pinned workflow has no return contract")?;
    let outcome = contract
        .outcomes
        .iter()
        .find(|outcome| outcome.outcome == terminal.outcome)
        .ok_or_else(|| {
            format!(
                "return contract v{} does not declare outcome `{}`",
                contract.version, terminal.outcome
            )
        })?;
    // Every missing field, in the contract's order: the packet's named wait
    // is the whole of what it waits for, not the first gap.
    let missing: Vec<String> = outcome
        .required_fields
        .iter()
        .filter(|field| job.metadata.get(field.as_str()).is_none_or(Value::is_null))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(ReturnRefusal::MissingFields {
            outcome: outcome.outcome.clone(),
            fields: missing,
        });
    }
    Ok(FramePopped {
        job_id: job.id,
        frame_id: frame.id,
        terminal_step_id,
        outcome: terminal.outcome.clone(),
        parent_route: None,
    })
}

fn pinned_frame<'a>(
    job: &Job,
    frames: &'a [StationFrame],
    spec: &WorkflowSpec,
) -> Result<&'a StationFrame, String> {
    let frame = frames
        .iter()
        .rfind(|frame| frame.returned.is_none())
        .ok_or("packet has no open station frame")?;
    let admitted = &frame.admitted;
    if admitted.job_id != job.id {
        return Err("station frame is pinned to another packet".into());
    }
    if spec.kind != admitted.workflow_kind || spec.version != admitted.workflow_version {
        return Err(format!(
            "station frame is pinned to {}@v{}",
            admitted.workflow_kind, admitted.workflow_version
        ));
    }
    if admitted.step_ids.is_empty() || admitted.step_ids.len() != spec.steps.len() {
        return Err("station frame must admit exactly the steps of its pinned workflow".into());
    }
    Ok(frame)
}

/// THE PACKET STANDS AT THE STATION WITH A NAMED WAIT (dbcc0fed clause 4,
/// design ac03ddee D4): a completed terminal whose frame the return
/// contract refuses for missing packet fields says so on ITSELF, as a
/// ready step that cannot get its resources does (`held_for_resources`):
/// `{outcome, missing, frame, station, since}`.
pub const HELD_FOR_RETURN: &str = "held_for_return";

/// Evidence written on the returned terminal when its parent's live
/// route set has no destination for that outcome (aae79d4d).
pub const HELD_FOR_PARENT_ROUTE: &str = "held_for_parent_route";

/// PURE: the record a refused return writes on its terminal. A retry
/// refused for the SAME wait (frame, outcome and missing fields) keeps the
/// instant it began, so a re-send writes exactly what is there; any other
/// wait starts at `now`. The pop that finally returns the frame removes it.
pub fn held_for_return(
    frame: uuid::Uuid,
    station: &str,
    outcome: &str,
    missing: &[String],
    before: Option<&Value>,
    now: &str,
) -> Value {
    let mut record = serde_json::json!({
        "outcome": outcome,
        "missing": missing,
        "frame": frame.to_string(),
        "station": station,
        "since": now,
    });
    if let Some(since) = before
        .filter(|before| {
            before.get("frame") == record.get("frame")
                && before.get("outcome") == record.get("outcome")
                && before.get("missing") == record.get("missing")
        })
        .and_then(|before| before.get("since"))
        .and_then(Value::as_str)
        .filter(|since| !since.trim().is_empty())
    {
        record["since"] = Value::from(since);
    }
    record
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && name.len() <= MAX_NAME_BYTES
        && !name.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Priority, Subject};
    use chrono::DateTime;
    use serde_json::json;
    use uuid::Uuid;

    use crate::registry::{StepSpec, Terminal};
    use crate::station_frames::{FramePushed, RecordedReturn};

    /// Clause 4's record names the outcome, every missing field, the frame
    /// and its station; a retry refused for the SAME wait keeps the
    /// instant it began, and a different wait starts again.
    #[test]
    fn held_for_return_names_the_missing_fields_and_keeps_its_since() {
        let frame = Uuid::from_u128(7);
        let missing = vec!["return_output.a".to_string(), "return_output.b".to_string()];
        let first = held_for_return(
            frame,
            "review",
            "done",
            &missing,
            None,
            "2026-12-06T22:00:00Z",
        );
        assert_eq!(
            first,
            json!({
                "outcome": "done",
                "missing": ["return_output.a", "return_output.b"],
                "frame": frame.to_string(),
                "station": "review",
                "since": "2026-12-06T22:00:00Z",
            })
        );
        let again = held_for_return(
            frame,
            "review",
            "done",
            &missing,
            Some(&first),
            "2026-12-06T23:00:00Z",
        );
        assert_eq!(
            again["since"], "2026-12-06T22:00:00Z",
            "the same wait keeps its since"
        );
        let fewer = vec!["return_output.b".to_string()];
        let changed = held_for_return(
            frame,
            "review",
            "done",
            &fewer,
            Some(&first),
            "2026-12-06T23:00:00Z",
        );
        assert_eq!(
            changed["since"], "2026-12-06T23:00:00Z",
            "a different wait starts again"
        );
        assert_eq!(changed["missing"], json!(["return_output.b"]));
    }

    /// The planner names EVERY missing field of the outcome, not only the
    /// first, so the record the packet carries is the whole wait.
    #[test]
    fn a_refused_return_names_every_missing_field() {
        let (mut job, frames, mut spec, steps) = fixture();
        job.metadata = json!({});
        spec.metadata["returns"]["outcomes"][0]["required_fields"] = json!(["artifact", "verdict"]);
        let terminal = steps[1].id;
        match judge_frame_return(&job, &frames, &spec, &steps, terminal) {
            Err(ReturnRefusal::MissingFields { outcome, fields }) => {
                assert_eq!(outcome, "refused");
                assert_eq!(fields, vec!["artifact".to_string(), "verdict".to_string()]);
            }
            other => panic!("expected the missing fields, got {other:?}"),
        }
    }

    fn fixture() -> (Job, Vec<StationFrame>, WorkflowSpec, Vec<Step>) {
        let mut job = Job::new(
            "parent",
            Subject::new("custom", "test-packet"),
            "Test packet",
            "owner",
            Priority::Standard,
            DateTime::UNIX_EPOCH.date_naive(),
        );
        job.metadata = json!({"artifact": 0});
        let mut spec = WorkflowSpec::platform_seed(
            "station-protocol",
            "Station protocol",
            "test",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "prepare".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "finish".into(),
                    terminal: Some(Terminal {
                        outcome: "refused".into(),
                    }),
                    ..Default::default()
                },
            ],
        );
        spec.version = 2;
        spec.metadata["returns"] = json!({
            "version": 1,
            "outcomes": [{"outcome": "refused", "required_fields": ["artifact"]}]
        });
        let mut prepare = Step::new(job.id, "task", "Prepare", 7);
        prepare.spec_slug = Some("prepare".into());
        prepare.status = StepStatus::Skipped;
        let mut finish = Step::new(job.id, "task", "Finish", 8);
        finish.spec_slug = Some("finish".into());
        finish.status = StepStatus::Completed;
        let frame = StationFrame {
            id: Uuid::new_v4(),
            pushed_at: DateTime::UNIX_EPOCH,
            admitted: FramePushed {
                job_id: job.id,
                station: "test-station".into(),
                workflow_kind: spec.kind.clone(),
                workflow_version: spec.version,
                step_ids: vec![prepare.id, finish.id],
            },
            returned: None,
        };
        (job, vec![frame], spec, vec![prepare, finish])
    }

    fn output_fixture() -> (Job, Vec<StationFrame>, WorkflowSpec, Vec<Step>) {
        let (mut job, frames, mut spec, mut steps) = fixture();
        job.status = JobStatus::Open;
        spec.metadata["returns"]["outcomes"][0]["required_fields"] =
            json!(["return_output.artifact"]);
        spec.metadata["packet_outputs"] = json!([
            {"step": "prepare", "field": "artifact", "packet_field": "return_output.artifact"}
        ]);
        spec.steps[0].fields = serde_json::from_value(json!([
            {"name": "artifact", "field_type": "integer", "required": true}
        ]))
        .unwrap();
        steps[0].status = StepStatus::Completed;
        steps[0].metadata = json!({"artifact": 42, "packet_outputs": []});
        (job, frames, spec, steps)
    }

    #[test]
    fn packet_output_plan_copies_only_declared_evidence_from_the_admitted_completion() {
        let (job, frames, spec, steps) = output_fixture();
        let plan = plan_packet_outputs(&job, &frames, &spec, &steps[0])
            .unwrap()
            .unwrap();
        assert_eq!(plan.job_id, job.id);
        assert_eq!(plan.frame_id, frames[0].id);
        assert_eq!(plan.step_id, steps[0].id);
        assert_eq!(
            Value::Object(plan.values),
            json!({"return_output.artifact": 42})
        );
        assert_eq!(job.metadata, json!({"artifact": 0}));
        assert!(
            plan_packet_outputs(&job, &frames, &spec, &steps[1])
                .unwrap()
                .is_none()
        );

        let mut other = steps[0].clone();
        other.id = StepId::new();
        assert!(plan_packet_outputs(&job, &frames, &spec, &other).is_err());
    }

    #[test]
    fn packet_output_plan_refuses_skipped_absent_null_and_wrong_type_evidence() {
        let (job, frames, spec, mut steps) = output_fixture();
        steps[0].status = StepStatus::Skipped;
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());

        steps[0].status = StepStatus::Completed;
        for metadata in [
            json!({}),
            json!({"artifact": null}),
            json!({"artifact": "42"}),
        ] {
            steps[0].metadata = metadata;
            let error = plan_packet_outputs(&job, &frames, &spec, &steps[0]).unwrap_err();
            assert!(error.contains("artifact"), "{error}");
        }
    }

    #[test]
    fn packet_output_plan_does_not_treat_a_step_field_alone_as_a_packet_output() {
        let (job, frames, mut spec, steps) = output_fixture();
        spec.metadata
            .as_object_mut()
            .unwrap()
            .remove("packet_outputs");
        assert!(
            plan_packet_outputs(&job, &frames, &spec, &steps[0])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn packet_output_plan_refuses_unpinned_and_overwriting_proposals() {
        let (mut job, frames, mut spec, steps) = output_fixture();
        spec.version += 1;
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
        spec.version -= 1;
        job.metadata["return_output.artifact"] = json!(42);
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
    }

    #[test]
    fn packet_output_plan_refuses_unscoped_or_optional_declarations() {
        let (job, frames, mut spec, steps) = output_fixture();
        spec.steps[0].fields[0].required = false;
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
        spec.steps[0].fields[0].required = true;
        for target in [
            "scratch.artifact",
            "outcome",
            "return_output.outside-contract",
        ] {
            spec.metadata["packet_outputs"][0]["packet_field"] = json!(target);
            assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
        }
    }

    #[test]
    fn packet_output_plan_enforces_the_pinned_field_shape() {
        let (job, frames, mut spec, mut steps) = output_fixture();
        spec.steps[0].fields[0].field_type = "array".into();
        spec.steps[0].fields[0].item_keys = vec!["id".into()];
        steps[0].metadata = json!({"artifact": [{"label": "omits id"}]});
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
        steps[0].metadata = json!({"artifact": [{"id": "file-123"}]});
        assert!(
            plan_packet_outputs(&job, &frames, &spec, &steps[0])
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn packet_output_plan_refuses_competing_declarations() {
        let (job, frames, mut spec, steps) = output_fixture();
        let outputs = spec.metadata["packet_outputs"].as_array_mut().unwrap();
        outputs.push(outputs[0].clone());
        assert!(plan_packet_outputs(&job, &frames, &spec, &steps[0]).is_err());
    }

    #[test]
    fn packet_output_plan_does_not_credit_a_declaration_at_publication() {
        let (_, _, spec, _) = output_fixture();
        let errors = crate::workflow_lint::validate_workflow(
            &spec,
            &crate::step_registry::StepRegistry::v1(),
        );
        assert!(errors.iter().any(|error| {
            error.step == "finish"
                && error.reason.contains("return_output.artifact")
                && error.reason.contains("without a guaranteed packet output")
        }));
    }

    #[test]
    fn plan_names_the_pinned_terminal_outcome_and_ignores_unadmitted_rows() {
        let (job, frames, spec, mut steps) = fixture();
        let terminal = steps[1].id;
        let mut same_slug = steps[1].clone();
        same_slug.id = StepId::new();
        same_slug.status = StepStatus::Pending;
        steps.push(same_slug);
        steps.reverse();

        let proposal = plan_frame_return(&job, &frames, &spec, &steps, terminal).unwrap();
        assert_eq!(proposal.job_id, job.id);
        assert_eq!(proposal.frame_id, frames[0].id);
        assert_eq!(proposal.terminal_step_id, terminal);
        assert_eq!(proposal.outcome, "refused");
    }

    #[test]
    fn plan_uses_the_top_unreturned_frame() {
        let (job, mut frames, spec, mut steps) = fixture();
        let lower_terminal = steps[1].id;
        let lower = plan_frame_return(&job, &frames, &spec, &steps, lower_terminal).unwrap();
        let upper_steps: Vec<_> = steps
            .iter()
            .cloned()
            .map(|step| Step {
                id: StepId::new(),
                ..step
            })
            .collect();
        let mut upper = frames[0].clone();
        upper.id = Uuid::new_v4();
        upper.admitted.step_ids = upper_steps.iter().map(|step| step.id).collect();
        let upper_terminal = upper.admitted.step_ids[1];
        frames.push(upper);
        steps.extend(upper_steps);

        let refusal = plan_frame_return(&job, &frames, &spec, &steps, lower_terminal).unwrap_err();
        assert!(refusal.contains(&lower_terminal.to_string()), "{refusal}");
        let returned = plan_frame_return(&job, &frames, &spec, &steps, upper_terminal).unwrap();
        assert_eq!(returned.frame_id, frames[1].id);
        frames[1].returned = Some(RecordedReturn {
            event_id: Uuid::new_v4(),
            at: DateTime::UNIX_EPOCH,
            returned,
        });
        assert_eq!(
            plan_frame_return(&job, &frames, &spec, &steps, lower_terminal).unwrap(),
            lower
        );
    }

    #[test]
    fn plan_refuses_unsettled_steps_and_a_skipped_terminal() {
        let (job, frames, spec, mut steps) = fixture();
        let terminal = steps[1].id;
        steps[0].status = StepStatus::Active;
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, terminal).unwrap_err();
        assert!(refusal.contains(&steps[0].id.to_string()), "{refusal}");
        steps[0].status = StepStatus::Completed;
        steps[1].status = StepStatus::Skipped;
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, terminal).unwrap_err();
        assert!(refusal.contains(&terminal.to_string()), "{refusal}");
    }

    #[test]
    fn plan_refuses_missing_duplicate_and_misbound_steps() {
        let (job, frames, spec, mut steps) = fixture();
        let terminal = steps[1].id;
        let prepare = steps[0].id;
        for rows in [
            &steps[1..],
            &[steps[0].clone(), steps[0].clone(), steps[1].clone()],
        ] {
            let refusal = plan_frame_return(&job, &frames, &spec, rows, terminal).unwrap_err();
            assert!(refusal.contains(&prepare.to_string()), "{refusal}");
        }
        steps[0].job_id = JobId::new();
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, terminal).unwrap_err();
        assert!(refusal.contains(&prepare.to_string()), "{refusal}");
        steps[0].job_id = job.id;
        steps[0].spec_slug = Some("finish".into());
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, terminal).unwrap_err();
        assert!(refusal.contains(&prepare.to_string()), "{refusal}");
    }

    #[test]
    fn plan_requires_a_non_null_packet_field() {
        let (mut job, frames, spec, mut steps) = fixture();
        steps[1].metadata = json!({"artifact": 1});
        for metadata in [json!({}), json!({"artifact": null})] {
            job.metadata = metadata;
            let refusal = plan_frame_return(&job, &frames, &spec, &steps, steps[1].id).unwrap_err();
            assert!(refusal.contains("artifact"), "{refusal}");
        }
    }

    #[test]
    fn plan_refuses_a_different_workflow_version_and_undeclared_outcome() {
        let (job, frames, mut spec, steps) = fixture();
        spec.version = 3;
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, steps[1].id).unwrap_err();
        assert!(refusal.contains("station-protocol@v2"), "{refusal}");
        spec.version = 2;
        spec.metadata["returns"]["outcomes"][0]["outcome"] = json!("done");
        let refusal = plan_frame_return(&job, &frames, &spec, &steps, steps[1].id).unwrap_err();
        assert!(refusal.contains("refused"), "{refusal}");
    }
}
