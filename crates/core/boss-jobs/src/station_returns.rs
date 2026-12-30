//! Return contracts and pop validation for station protocols (ac03ddee, position 2).

use std::collections::{HashMap, HashSet};

use boss_core::event::Event;
use boss_core::evidence::{Encoding, EvidenceRef};
use boss_core::job::{Job, JobId, JobStatus, Step, StepField, StepId, StepStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::registry::{StepSpec, WorkflowSpec};
use crate::station_frames::{FramePopped, LastReturn, StationFrame};
use crate::station_routes::ReturnRoute;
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

    /// PURE: the first field this contract withdraws from an outcome name,
    /// as `(outcome, field)`. Each name is judged by the newest of
    /// `published`, the versions of one protocol that went live, which
    /// returns it, not by the last version alone: one version could drop
    /// the outcome and the next bring it back without the field, under the
    /// same live routes of the parent (backlog c9627c3a).
    pub(crate) fn withdrawn_field(
        &self,
        published: &[WorkflowSpec],
    ) -> Result<Option<(String, String)>, String> {
        let mut newest_first: Vec<&WorkflowSpec> = published.iter().collect();
        newest_first.sort_by_key(|row| std::cmp::Reverse(row.version));
        let mut returned = std::collections::BTreeMap::new();
        for row in newest_first {
            let contract = Self::read(row)
                .map_err(|why| format!("published version {}: {why}", row.version))?;
            for prior in contract.into_iter().flat_map(|contract| contract.outcomes) {
                returned
                    .entry(prior.outcome)
                    .or_insert(prior.required_fields);
            }
        }
        Ok(self.outcomes.iter().find_map(|own| {
            let lost = returned
                .get(&own.outcome)?
                .iter()
                .find(|field| !own.required_fields.contains(field))?;
            Some((own.outcome.clone(), lost.clone()))
        }))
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
/// metadata rules. The writer takes off what the station's own last visit
/// left first ([`outputs_of_the_last_visit`]), so an output that exists
/// here is somebody else's and is never written over. The publish lint credits a contract field only where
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

/// The key on a protocol step, in its `metadata_defaults`, naming the
/// intake step and field its own required field is copied from when the
/// intake returned the packet before the station's work began:
/// `{step, field}`. The field has the same name on both.
pub const INTAKE_RETURN: &str = "intake_return";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntakeReturn {
    step: String,
    field: String,
}

/// PURE: THE STATION SAYS WHY ITS INTAKE RETURNED A PACKET (design
/// 79a93644 Q1, David 2026-12-16; backlog 631e65d8). A station's own
/// machine fills the step a refusal's reason is read from, and a packet
/// its admission duties stopped never reached that machine. This answers
/// that step, where the pinned row declares [`INTAKE_RETURN`], with what
/// the intake recorded, so the packet's reason keeps its one producer.
///
/// The answer is the step's index in `steps` and the metadata it is
/// completed with: the field, and under [`INTAKE_RETURN`] the step it was
/// copied from, who completed that one and when. `None` when no step is
/// owed one, which is what a second call reads.
///
/// ONLY BEFORE THE STATION'S WORK BEGINS. The protocol's `ready_when`
/// opens the step, and a frame the same machine has been launched on, or
/// has answered a step of, is refused here as well: from then on only its
/// own result supplies the reason. A version that declares nothing is
/// never answered, so an admitted frame keeps the rules it is pinned to.
pub(crate) fn intake_answer(
    frame: &StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Result<Option<(usize, Map<String, Value>)>, String> {
    let rows: Vec<(&StepSpec, usize)> = frame
        .admitted
        .step_ids
        .iter()
        .zip(&spec.steps)
        .filter_map(|(id, expected)| Some((expected, steps.iter().position(|s| s.id == *id)?)))
        .collect();
    for (expected, at) in &rows {
        let Some(declared) = expected.metadata_defaults.get(INTAKE_RETURN) else {
            continue;
        };
        if steps[*at].status != StepStatus::Ready {
            continue;
        }
        let from: IntakeReturn = serde_json::from_value(declared.clone())
            .map_err(|why| format!("step `{}`: invalid {INTAKE_RETURN}: {why}", expected.title))?;
        let Some((_, intake)) = rows.iter().find(|(s, _)| s.title == from.step) else {
            return Err(format!(
                "step `{}`: {INTAKE_RETURN} names no step `{}`",
                expected.title, from.step
            ));
        };
        let intake = &steps[*intake];
        let machine = expected.metadata_defaults.get("fulfilled_by");
        let began = rows.iter().any(|(s, i)| {
            let step = &steps[*i];
            s.metadata_defaults.get("fulfilled_by") == machine
                && (step.status == StepStatus::Completed
                    || step
                        .metadata
                        .get(crate::car::GATE_RUN)
                        .is_some_and(|run| !run.is_null()))
        });
        if intake.status != StepStatus::Completed || began {
            continue;
        }
        // A field typed `string` may be recorded blank, and the packet
        // still goes back: what it says then is that nobody said why.
        let said = intake
            .metadata
            .get(&from.field)
            .and_then(Value::as_str)
            .filter(|said| !said.trim().is_empty())
            .map_or_else(
                || {
                    format!(
                        "`{}` returned this and recorded no {}",
                        from.step, from.field
                    )
                },
                str::to_string,
            );
        let mut answer = Map::new();
        answer.insert(from.field, said.into());
        answer.insert(
            INTAKE_RETURN.into(),
            serde_json::json!({
                "step": from.step,
                "step_id": intake.id,
                "decided_by": intake.completed_by,
                "decided_at": intake.completed_at,
            }),
        );
        return Ok(Some((*at, answer)));
    }
    Ok(None)
}

/// The last return of `station` and every return after it, in the order
/// they popped, which is the log's and not the order of admission. Empty
/// before the station's first return.
pub(crate) fn returned_since_last_visit<'a>(
    events: &[Event],
    frames: &'a [StationFrame],
    station: &str,
) -> Vec<&'a StationFrame> {
    let popped: Vec<_> = events
        .iter()
        .filter_map(|event| {
            frames.iter().find(|frame| {
                frame
                    .returned
                    .as_ref()
                    .is_some_and(|returned| returned.event_id == event.id)
            })
        })
        .collect();
    popped
        .iter()
        .rposition(|frame| frame.admitted.station == station)
        .map_or_else(Vec::new, |last| popped[last..].to_vec())
}

/// WHAT A STATION'S NEXT RETURN CLEARS (4d416279, review 5ac22fdd F3): the
/// outputs its last visit wrote that still stand as it wrote them. An
/// outcome writes only its own fields, so allowing the overwrite would
/// leave a red's failed checks beside a later green. Clearing with the pop
/// keeps the packet at the station's latest outcome, and the earlier
/// values stay on that visit's steps and in the states the log recorded.
///
/// `since` is [`returned_since_last_visit`], each frame beside the version
/// it was pinned to, because the visit may have run on an older contract.
/// A key another station has returned since is that station's. It is left
/// alone, and a return that needs it is refused by [`plan_packet_outputs`].
///
/// AN EDITED KEY REFUSES THE RETURN, whether or not this outcome writes it
/// (d3893154, F1 of review 64ca0f99). Left alone, an edited red's
/// `failed-checks` stood beside the green that followed, and every reader
/// would have had to know that a green's are not its own. Cleared, the
/// edit would be lost without a word. So the packet stays at the station
/// and the refusal names the keys for whoever changed them.
pub(crate) fn outputs_of_the_last_visit(
    job: &Job,
    since: &[(&StationFrame, WorkflowSpec)],
    steps: &[Step],
) -> Result<Vec<String>, String> {
    let Some(((visit, spec), later)) = since.split_first() else {
        return Ok(Vec::new());
    };
    let mut wrote = returned_outputs(visit, spec, steps)?;
    for (frame, spec) in later {
        for field in returned_outputs(frame, spec, steps)?.keys() {
            wrote.remove(field);
        }
    }
    let (mut clears, mut edited) = (Vec::new(), Vec::new());
    for (field, value) in wrote {
        match job.metadata.get(&field).filter(|stands| !stands.is_null()) {
            Some(stands) if stands_as_written(stands, &value) => clears.push(field),
            Some(_) => edited.push(format!("`{field}`")),
            None => {}
        }
    }
    if edited.is_empty() {
        return Ok(clears);
    }
    Err(format!(
        "packet output {} was changed on the packet after this station's last visit returned \
         it, and a new outcome does not stand beside it: take it off the packet, then complete \
         the terminal again",
        edited.join(", ")
    ))
}

/// The packet fields one returned frame wrote: its protocol's declared
/// outputs, read off the producers it completed, as its pop read them.
fn returned_outputs(
    frame: &StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Result<Map<String, Value>, String> {
    let Some(contract) = ReturnContract::read(spec)? else {
        return Ok(Map::new());
    };
    let mut wrote = Map::new();
    for output in packet_outputs(spec, &contract)?.unwrap_or_default() {
        let evidence = frame
            .admitted
            .step_ids
            .iter()
            .zip(&spec.steps)
            .find(|(_, expected)| expected.title == output.producer.title)
            .and_then(|(id, _)| steps.iter().find(|step| step.id == *id))
            .filter(|step| step.status == StepStatus::Completed)
            .and_then(|step| step.metadata.get(&output.field.name));
        if let Some(value) = evidence {
            wrote.insert(output.packet_field, value.clone());
        }
    }
    Ok(wrote)
}

/// The value itself, or the reference `boss job externalise` left in its
/// place: the same bytes moved to the file store are not a new author's.
fn stands_as_written(stands: &Value, wrote: &Value) -> bool {
    stands == wrote
        || matches!(
            EvidenceRef::from_value(stands),
            Some(Ok(reference)) if reference.encoding == Encoding::JsonV1
                && serde_json::to_vec(wrote).is_ok_and(|bytes| reference.verify(&bytes).is_ok())
        )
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
/// `{outcome, missing, frame, station, since}`. A return held because it
/// would leave the packet in two places misses no field and says `why`
/// instead ([`moved_by_resuming`], design 5ecfe669).
pub const HELD_FOR_RETURN: &str = "held_for_return";

/// Evidence written on the returned terminal when the packet stands at
/// the parent: its live route set has no destination for that outcome,
/// or its `return` row was applied and the parent's own terminal asks for
/// more than a route may give (aae79d4d). The second names the parent's
/// `frame`, its `terminal` and what is `missing`, and goes when that
/// frame returns.
pub const HELD_FOR_PARENT_ROUTE: &str = "held_for_parent_route";

/// PURE: the steps of the parent's open `frame` that move once `hand_off`
/// is completed and `returned` is the frame's last return, by the readiness
/// the engine runs, each as it moves to. `steps` are the packet's as the
/// return leaves them. The ready ones are the work this return would start
/// besides its route (design 5ecfe669), but for the ending the route itself
/// takes ([`Resumed::ending_taken`]), and a return that is not held writes
/// them all, so its hold and the parent's readiness are one judgement
/// (backlog e5c22ea7).
pub(crate) fn moved_by_resuming(
    job: &Job,
    frame: &StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
    hand_off: &Step,
    returned: LastReturn,
) -> Result<Resumed, String> {
    let frame = StationFrame {
        last_return: Some(returned),
        ..frame.clone()
    };
    let mut steps = steps.to_vec();
    if let Some(step) = steps.iter_mut().find(|step| step.id == hand_off.id) {
        *step = hand_off.clone();
    }
    let moved = crate::registry::reevaluate_station_frame(job, &frame, spec, &mut steps)
        .map_err(|error| error.to_string())?;
    Ok(Resumed {
        moved: moved.into_iter().map(|at| steps[at].clone()).collect(),
        frame,
        steps,
    })
}

/// The parent's frame and the packet's steps as a completed hand-off leaves
/// them, and the steps that moved to get there.
pub(crate) struct Resumed {
    pub(crate) moved: Vec<Step>,
    frame: StationFrame,
    steps: Vec<Step>,
}

impl Resumed {
    /// PURE: THE ENDING THE ROUTE TAKES IS NOT OTHER WORK (backlog
    /// 4d416279). The parent's terminal a `return` route goes through is
    /// where the packet is sent and no second place. It is the one the
    /// route's own judge selects here ([`judge_return_route`]), never one
    /// that only carries the outcome's name: a terminal that asks someone
    /// for a sign-off, or one of two for the same outcome, is work the
    /// hand-off would start. A route to a child takes none.
    pub(crate) fn ending_taken(
        &self,
        job: &Job,
        spec: &WorkflowSpec,
        route: &ReturnRoute,
    ) -> Result<Option<StepId>, String> {
        let ReturnRoute::ReturnToEnclosingStation { returns_as } = route else {
            return Ok(None);
        };
        Ok(
            match judge_return_route(job, &self.frame, spec, &self.steps, returns_as)? {
                RouteReturn::Through { terminal, .. } => Some(terminal),
                RouteReturn::Held(_) => None,
            },
        )
    }
}

/// What a `return` route may do with the parent's own frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouteReturn {
    /// Return the frame through this terminal, completing it first unless
    /// the step door already has.
    Through { terminal: StepId, completed: bool },
    /// Nothing is completed: the packet stands at the parent.
    Held(RouteHold),
}

/// Why a `return` route left the parent's frame standing. Names of steps,
/// fields and roles only, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteHold {
    /// The one terminal that returns the outcome, when the pinned
    /// protocol has exactly one.
    pub terminal: Option<(StepId, String)>,
    pub missing: Vec<String>,
}

/// PURE: THE ROUTE READIES THE PARENT'S OWN TERMINAL AND COMPLETES IT ONLY
/// IF NOTHING ELSE IS ASKED FOR (design a46cd727 point 2). Judges the
/// parent's open `frame` against its pinned `spec`, with readiness run as
/// the engine runs it, on a copy. The route is no evidence: it supplies no
/// condition, field, sign-off, person or role, and no working step is
/// finished by it.
pub(crate) fn judge_return_route(
    job: &Job,
    frame: &StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
    returns_as: &str,
) -> Result<RouteReturn, String> {
    let mut steps = steps.to_vec();
    crate::registry::reevaluate_station_frame(job, frame, spec, &mut steps)
        .map_err(|error| error.to_string())?;
    let rows: Vec<(&StepSpec, &Step)> = frame
        .admitted
        .step_ids
        .iter()
        .zip(&spec.steps)
        .filter_map(|(id, expected)| Some((expected, steps.iter().find(|step| step.id == *id)?)))
        .collect();
    let returning: Vec<_> = rows
        .iter()
        .filter(|(expected, _)| {
            expected
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.outcome == returns_as)
        })
        .collect();

    let mut missing = Vec::new();
    for (expected, step) in &rows {
        match (&expected.terminal, step.status) {
            (None, StepStatus::Completed | StepStatus::Skipped) => {}
            (None, status) => missing.push(format!("step `{}` is {status:?}", expected.title)),
            (Some(terminal), StepStatus::Completed) if terminal.outcome != returns_as => missing
                .push(format!(
                    "terminal `{}` already completed with outcome `{}`",
                    expected.title, terminal.outcome
                )),
            _ => {}
        }
    }
    let [(expected, step)] = returning.as_slice() else {
        let pinned = format!("{}@v{}", spec.kind, spec.version);
        missing.push(if returning.is_empty() {
            format!("{pinned} has no terminal returning `{returns_as}`")
        } else {
            let titles: Vec<_> = returning
                .iter()
                .map(|(expected, _)| format!("`{}`", expected.title))
                .collect();
            format!(
                "{pinned} returns `{returns_as}` through {}, and a route picks none of them",
                titles.join(", ")
            )
        });
        return Ok(RouteReturn::Held(RouteHold {
            terminal: None,
            missing,
        }));
    };
    let completed = step.status == StepStatus::Completed;
    if !completed {
        if step.status != StepStatus::Ready {
            missing.push(format!(
                "terminal `{}` is {:?}{}",
                expected.title,
                step.status,
                if step.status == StepStatus::Active {
                    ": someone holds it"
                } else {
                    ": its ready_when does not hold"
                }
            ));
        }
        missing.extend(asked_of_someone(expected, step));
    }
    Ok(if missing.is_empty() {
        RouteReturn::Through {
            terminal: step.id,
            completed,
        }
    } else {
        RouteReturn::Held(RouteHold {
            terminal: Some((step.id, expected.title.clone())),
            missing,
        })
    })
}

/// PURE: what completing this terminal asks of anyone, beyond its
/// `ready_when`. A route completes only a step the system completes by
/// itself ([`crate::step_registry::StepType::completes_itself_when_ready`]:
/// a marker that records a state), so a kind that is work, a decision or
/// unknown is always somebody's.
fn asked_of_someone(expected: &StepSpec, step: &Step) -> Vec<String> {
    let types = StepRegistry::v1();
    let kind = types.get(&step.kind);
    let mut asks = Vec::new();
    if !kind.is_some_and(|kind| kind.completes_itself_when_ready()) {
        asks.push(format!("kind `{}` is work for someone", step.kind));
    }
    let roles: Vec<&str> = step
        .sign_offs_required
        .iter()
        .map(String::as_str)
        .chain(
            kind.into_iter()
                .flat_map(|kind| kind.sign_offs_required.iter().copied()),
        )
        .collect();
    if !roles.is_empty() {
        asks.push(format!("a sign-off by {}", roles.join(", ")));
    }
    if step.assurance_required.is_some()
        || kind.is_some_and(|kind| kind.assurance_floor != Default::default())
    {
        asks.push("an assurance of who completes it".into());
    }
    if let Some(role) = expected.selectors().authority_role {
        asks.push(format!("authority role `{role}`"));
    }
    if step.assignee_id.is_some() {
        asks.push("the person it is assigned to".into());
    }
    let declared = |key: &str| step.metadata.get(key).is_some();
    for (asked, what) in [
        (expected.audience.is_some(), "audience"),
        (expected.executor.is_some(), "executor"),
        (expected.agent.is_some(), "agent"),
        (expected.resources.is_some(), "resources"),
        (!expected.eligibility.is_empty(), "eligibility"),
        (
            matches!(
                expected.executor_class,
                Some(crate::registry::ExecutorClass::Agent | crate::registry::ExecutorClass::Human)
            ),
            "executor_class",
        ),
        (
            crate::human_only::declared(&step.metadata),
            crate::human_only::KEY,
        ),
        (declared(crate::written_by::KEY), crate::written_by::KEY),
        (declared("completion_contract"), "completion_contract"),
    ] {
        if asked {
            asks.push(format!("its declared `{what}`"));
        }
    }
    // Field names only: a validator's message can repeat the value.
    let refused = [
        types.validate_metadata(&step.kind, &step.metadata),
        StepRegistry::validate_authored_fields(&step.fields, &step.metadata),
    ];
    for error in refused.into_iter().filter_map(Result::err).flatten() {
        asks.push(format!("field `{}`", error.field));
    }
    asks
}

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

    /// A REASON IS COPIED ONLY WHERE THE PINNED ROW SAYS, AND ONLY BEFORE
    /// THE STATION'S WORK BEGAN (79a93644, 631e65d8), over test-a-change
    /// as it ships. Each refusal below is this function's own, not the
    /// protocol's `ready_when`: the step is READY in every one.
    #[test]
    fn the_intake_answers_only_a_declared_step_before_the_gate_starts() {
        let spec = crate::seed_loader::load_workflows(crate::registry::platform_bundle_path())
            .expect("the platform bundle parses")
            .into_iter()
            .find(|spec| spec.kind == "test-a-change")
            .expect("it ships");
        let job = JobId::new();
        let mut steps: Vec<Step> = (0_i32..)
            .zip(&spec.steps)
            .map(|(order, s)| Step::new(job, &s.kind, &s.title, order))
            .collect();
        let frame = StationFrame {
            id: Uuid::from_u128(7),
            pushed_at: DateTime::UNIX_EPOCH,
            admitted: FramePushed {
                job_id: job,
                station: "gates".into(),
                workflow_kind: spec.kind.clone(),
                workflow_version: spec.version,
                step_ids: steps.iter().map(|s| s.id).collect(),
                packet: Default::default(),
            },
            returned: None,
            last_return: None,
        };
        let at = |title: &str| spec.steps.iter().position(|s| s.title == title).unwrap();
        let (intake, test, unjudged) = (at("record-return"), at("test"), at("unjudged"));
        steps[intake].status = StepStatus::Completed;
        steps[intake].metadata = json!({"disposition": "return", "reason": "a twin"});
        steps[unjudged].status = StepStatus::Ready;
        let said = |spec: &WorkflowSpec, steps: &[Step]| {
            intake_answer(&frame, spec, steps)
                .unwrap()
                .map(|(step, answer)| (step, answer["reason"].clone()))
        };
        assert_eq!(said(&spec, &steps), Some((unjudged, json!("a twin"))));

        let mut blank = steps.clone();
        blank[intake].metadata["reason"] = json!(" ");
        let (_, why) = said(&spec, &blank).expect("the packet still goes back");
        assert_eq!(why, "`record-return` returned this and recorded no reason");

        let mut stamped = steps.clone();
        stamped[test].metadata = json!({crate::car::GATE_RUN: "run"});
        assert_eq!(said(&spec, &stamped), None, "a gate holds the test");
        let mut answered = steps.clone();
        answered[test].status = StepStatus::Completed;
        assert_eq!(said(&spec, &answered), None, "a gate answered it");
        let mut undecided = steps.clone();
        undecided[intake].status = StepStatus::Active;
        assert_eq!(said(&spec, &undecided), None, "nothing is recorded yet");
        let mut done = steps.clone();
        done[unjudged].status = StepStatus::Completed;
        assert_eq!(said(&spec, &done), None, "answered once");

        // The version live before this one declares no copy.
        let mut undeclared = spec.clone();
        let defaults = undeclared.steps[unjudged].metadata_defaults.as_object_mut();
        defaults.unwrap().remove(INTAKE_RETURN);
        assert_eq!(said(&undeclared, &steps), None);
        let mut astray = spec.clone();
        astray.steps[unjudged].metadata_defaults[INTAKE_RETURN]["step"] = json!("nowhere");
        let why = intake_answer(&frame, &astray, &steps).expect_err("it names no step");
        assert!(why.contains("`nowhere`"), "{why}");
    }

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
                packet: Default::default(),
            },
            returned: None,
            last_return: None,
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

    /// `output_fixture`'s frame, returned: one visit that wrote 42.
    fn returned_visit() -> (Job, StationFrame, WorkflowSpec, Vec<Step>) {
        let (mut job, mut frames, spec, steps) = output_fixture();
        let mut frame = frames.remove(0);
        frame.returned = Some(RecordedReturn {
            event_id: Uuid::new_v4(),
            at: DateTime::UNIX_EPOCH,
            returned: FramePopped {
                job_id: job.id,
                frame_id: frame.id,
                terminal_step_id: steps[1].id,
                outcome: "refused".into(),
                parent_route: None,
            },
        });
        job.metadata["return_output.artifact"] = json!(42);
        (job, frame, spec, steps)
    }

    #[test]
    fn the_last_visit_owns_only_what_still_stands_as_it_wrote_it() {
        let (mut job, frame, spec, mut steps) = returned_visit();
        let cleared = |job: &Job, steps: &[Step]| {
            outputs_of_the_last_visit(job, &[(&frame, spec.clone())], steps).unwrap()
        };
        assert_eq!(cleared(&job, &steps), ["return_output.artifact"]);

        // Moved to the file store, it is the same value (4f8783fb).
        let moved = |bytes: &[u8]| {
            EvidenceRef {
                file_id: Uuid::new_v4(),
                sha256: boss_core::evidence::sha256_hex(bytes),
                size_bytes: bytes.len() as u64,
                mime: "application/json".into(),
                encoding: Encoding::JsonV1,
            }
            .to_value()
        };
        job.metadata["return_output.artifact"] = moved(b"42");
        assert_eq!(cleared(&job, &steps), ["return_output.artifact"]);

        // Changed, it is nobody's to clear and the return is refused
        // (d3893154). Taken off, there is nothing left to clear.
        for edited in [json!(43), moved(b"43")] {
            job.metadata["return_output.artifact"] = edited;
            let since = [(&frame, spec.clone())];
            let why = outputs_of_the_last_visit(&job, &since, &steps).unwrap_err();
            assert!(
                why.contains("`return_output.artifact` was changed"),
                "{why}"
            );
        }
        job.metadata["return_output.artifact"] = json!(null);
        assert!(cleared(&job, &steps).is_empty());

        // A producer that did not complete wrote nothing.
        job.metadata["return_output.artifact"] = json!(42);
        steps[0].status = StepStatus::Skipped;
        assert!(cleared(&job, &steps).is_empty());
    }

    /// The same key holding the same value is another station's when that
    /// station returned it last, in the order the frames popped.
    #[test]
    fn a_key_another_station_returned_since_is_not_the_last_visits() {
        let (job, visit, spec, steps) = returned_visit();
        let mut other = visit.clone();
        other.id = Uuid::new_v4();
        other.admitted.station = "another-station".into();
        other.returned.as_mut().unwrap().event_id = Uuid::new_v4();
        let pop = |frame: &StationFrame| {
            let recorded = frame.returned.as_ref().unwrap();
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Human("emp-test".into()),
            );
            let mut event = recorded.returned.event(&stamp).unwrap();
            event.id = recorded.event_id;
            event
        };
        let frames = [visit.clone(), other.clone()];
        for (log, stands, owned) in [
            ([pop(&visit), pop(&other)], vec![visit.id, other.id], false),
            ([pop(&other), pop(&visit)], vec![visit.id], true),
        ] {
            let since = returned_since_last_visit(&log, &frames, "test-station");
            assert_eq!(since.iter().map(|f| f.id).collect::<Vec<_>>(), stands);
            let since: Vec<_> = since.into_iter().map(|f| (f, spec.clone())).collect();
            let cleared = outputs_of_the_last_visit(&job, &since, &steps).unwrap();
            assert_eq!(!cleared.is_empty(), owned, "{cleared:?}");

            // Nor is a value the other station left an edit of this one's.
            let mut theirs = job.clone();
            theirs.metadata["return_output.artifact"] = json!(43);
            let judged = outputs_of_the_last_visit(&theirs, &since, &steps);
            assert_eq!(judged.is_err(), owned, "{judged:?}");
        }
        assert!(returned_since_last_visit(&[], &frames, "test-station").is_empty());
        assert!(
            returned_since_last_visit(&[pop(&other)], &frames, "test-station").is_empty(),
            "the station has not returned"
        );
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
