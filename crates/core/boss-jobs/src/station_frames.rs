//! Station protocol frames on one packet (ac03ddee, migration position 1).
//!
//! The push event ID identifies the frame. Audit order gives the stack
//! order even when wall times tie. The steps themselves stay on the
//! same job and are rebuilt from their ordinary step events.

use std::collections::{BTreeMap, HashSet};

use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Step, StepField, StepId};
use boss_core::publisher::EventStamp;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::events::{STATION_FRAME_POPPED, STATION_FRAME_PUSHED};
use crate::registry::{WorkflowSpec, WorkflowStatus, materialize_steps_at, missing_filer_fields};
use crate::station_tree::protocol_owner;
use crate::stations::{StationSpec, validate_admission_protocol};

/// THE HAND-OFF STEP (074cb7c8, approved by David 2026-12-05): a step of
/// this kind names only a station (`metadata.station`, its stable id).
/// The station's frame is admitted when the step is handed off, and the
/// frame's return completes the step with the outcome in
/// `metadata.returned`; nothing else completes it.
pub const AT_STATION: &str = "at-station";

pub(crate) const HAND_OFF_RETURNED: &str = "returned";
pub(crate) const HAND_OFF_FRAME_ID: &str = "frame_id";
pub(crate) const HAND_OFF_RETURNED_AT: &str = "returned_at";

/// A nested return writes these fixed strings without validating authored
/// fields. Only compatible declarations can guarantee packet output (fb468ccb).
pub(crate) fn hand_off_guarantees_return_field(field: &StepField) -> bool {
    match field.name.as_str() {
        HAND_OFF_RETURNED | HAND_OFF_FRAME_ID | HAND_OFF_RETURNED_AT => {
            matches!(
                field.field_type.as_str(),
                "string" | "non-empty-string" | "uri"
            ) || (field.name == HAND_OFF_RETURNED_AT && field.field_type == "date-time")
        }
        _ => false,
    }
}

/// The push id of a hand-off step's admission: derived from the step, so
/// every retry of one hand-off is the same admission.
pub fn hand_off_push_id(step: StepId) -> Uuid {
    const HAND_OFF: Uuid = Uuid::from_u128(0x6a0f_5d1e_7c2b_4f3a_9e81_1b2c_3d4e_5f60);
    Uuid::new_v5(&HAND_OFF, step.inner().as_uuid().as_bytes())
}

/// What a hand-off answered: the frame its station admitted, or why the
/// station would not take it (recorded on the step, which stays ready).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandOff {
    Admitted(FramePushed),
    Refused(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePushed {
    pub job_id: JobId,
    pub station: String,
    pub workflow_kind: String,
    pub workflow_version: i32,
    pub step_ids: Vec<StepId>,
    /// Digests of what the duties' answers depend on, as the packet stood
    /// when this frame was admitted ([`crate::admission_record`]). Empty,
    /// and absent from the event, for a protocol that declares none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packet: BTreeMap<String, String>,
}

impl FramePushed {
    pub fn event(&self, stamp: &EventStamp) -> serde_json::Result<Event> {
        Ok(stamp.event(STATION_FRAME_PUSHED, serde_json::to_value(self)?))
    }
}

#[derive(Clone, Debug)]
pub struct AdmissionPlan {
    pub frame: FramePushed,
    pub steps: Vec<Step>,
}

pub const DEFAULT_ADMISSION_WORKFLOW: &str = "default-station-admission";

/// The default protocol's third duty (design 187ab077 D4), by the step
/// name `stations::validate_bundled_admission_protocols` already holds an
/// extension to.
pub(crate) const PRIORITY_AND_TAGS_DUTY: &str = "check-priority-and-tags";

/// Where that duty's step carries what BOSS read of the packet when the
/// station admitted it.
pub(crate) const MEASURED_AT_ADMISSION: &str = "measured_at_admission";

/// Freeze the tag read and the pinned protocol's opt-in requirement
/// judgment on the duty. The protocol still waits for the duty to finish
/// before advancing; a row without a required set keeps its old read.
fn measured_at_admission(
    workflow: &WorkflowSpec,
    job: &Job,
    at: DateTime<Utc>,
) -> Result<serde_json::Value, AdmissionError> {
    let (finding, requirements) = crate::tag_kinds::Finding::measure(
        job,
        workflow
            .metadata
            .get(crate::tag_kinds::REQUIRED_ADMISSION_TAG_KINDS),
    )
    .map_err(AdmissionError::TagRequirements)?;
    let mut measured = serde_json::json!({
        "at": at,
        "priority": job.priority,
        "tag_kinds": finding,
    });
    if let Some(requirements) = requirements {
        measured["tag_requirements"] = serde_json::json!(requirements);
    }
    Ok(measured)
}

/// An opted-in frame uses the measurement made at hand-off, even if the
/// packet's tags or the active version of the protocol have since changed.
/// Legacy frames with no requirements still take the executor's decision.
pub(crate) fn validate_admission_tag_completion(step: &Step, required: bool) -> Result<(), String> {
    if !required {
        return Ok(());
    }
    if step.status != boss_core::job::StepStatus::Completed {
        return Err("a configured admission tag duty must be completed with its finding".into());
    }
    let finding = &step.metadata[MEASURED_AT_ADMISSION];
    let requirements = &finding["tag_requirements"];
    let expected = match (
        finding["tag_kinds"]["read"].as_str(),
        requirements["outcome"].as_str(),
        requirements["blocking"].as_array().map(Vec::is_empty),
    ) {
        (Some("judged"), Some("present"), Some(true))
        | (Some("not-declared-for-kind"), Some("not-applicable"), Some(true)) => "present",
        (Some("judged"), Some("missing"), Some(false)) => "missing",
        _ => return Err("the configured admission tag finding is missing or unreadable".into()),
    };
    if step.metadata["disposition"].as_str() != Some(expected) {
        return Err(format!(
            "the recorded admission tag finding requires disposition `{expected}`"
        ));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("station admission requires an open packet")]
    ClosedPacket,
    #[error("station admission requires an active station")]
    InactiveStation,
    #[error("station admission has no stable station id")]
    MissingStationId,
    #[error("no active version of admission workflow `{0}`")]
    NoActiveWorkflow(String),
    #[error("{0}")]
    Declaration(crate::station_lint::StationLintError),
    #[error("the admission workflow does not handle subject kind `{0}`")]
    SubjectKind(String),
    #[error("the admission workflow has no frame steps")]
    EmptyFrame,
    #[error("the supplied step rows do not all belong to this packet")]
    ForeignStep,
    #[error("a frame step id is empty or already in use: {0}")]
    StepId(StepId),
    #[error("frame steps do not fit after the packet's existing step order")]
    StepOrder,
    #[error("the frame is missing filer fields: {0:?}")]
    MissingFilerFields(Vec<(String, String)>),
    /// Fields and shapes only, never the text (backlog e9e1bdcb).
    #[error("a frame step would hold a value its kind refuses: {0}")]
    RefusedValue(String),
    #[error("cannot judge the pinned protocol's admission tags: {0}")]
    TagRequirements(String),
}

/// Prepare one frame and its new rows from an acceptance snapshot.
///
/// The station's protocol is [`StationSpec::admission_kind`]'s answer, and
/// a station that has none gets no frame. An undeclared station plans the
/// default when the caller has read that workflow. An absent selection
/// keeps the station on its existing path during rollout. The writer must
/// read the station, active workflow and packet in its transaction, then
/// record the rows with the push.
/// These rows are evaluated against the frame's pinned version and step
/// IDs, independently of the packet's workflow.
pub fn plan_admission(
    station: &StationSpec,
    active_workflow: Option<&WorkflowSpec>,
    job: &Job,
    existing_steps: &[Step],
    admitted_at: DateTime<Utc>,
    next_step_id: impl FnMut() -> StepId,
) -> Result<Option<AdmissionPlan>, AdmissionError> {
    let Some(kind) = station.admission_kind() else {
        return Ok(None);
    };
    if station.admits_with.is_none() && active_workflow.is_none() {
        return Ok(None);
    }
    // Judged by the protocol, not by whether the row spells it out: the
    // one station that owns the default, the root, may also declare it
    // (backlog 6f709551).
    let shared = kind == DEFAULT_ADMISSION_WORKFLOW;
    if job.status != JobStatus::Open {
        return Err(AdmissionError::ClosedPacket);
    }
    if station.status != WorkflowStatus::Active {
        return Err(AdmissionError::InactiveStation);
    }
    let station_id = station
        .id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .ok_or(AdmissionError::MissingStationId)?;
    let workflow = active_workflow
        .filter(|row| row.kind == kind && row.status == WorkflowStatus::Active && row.version > 0)
        .ok_or_else(|| AdmissionError::NoActiveWorkflow(kind.to_owned()))?;
    validate_admission_protocol(station, protocol_owner(workflow))
        .map_err(AdmissionError::Declaration)?;
    // The shared default may admit tenant-defined subject kinds. A
    // station's own workflow and any explicit list still constrain the
    // subject kind.
    let admits_subject = (shared && workflow.subject_kinds.is_empty())
        || workflow.subject_kinds.contains(&job.subject.kind);
    if !admits_subject {
        return Err(AdmissionError::SubjectKind(job.subject.kind.clone()));
    }
    if workflow.steps.is_empty() {
        return Err(AdmissionError::EmptyFrame);
    }
    if existing_steps.iter().any(|step| step.job_id != job.id) {
        return Err(AdmissionError::ForeignStep);
    }
    let last_order = existing_steps
        .iter()
        .map(|step| step.sort_order)
        .fold(-1, i32::max);
    let count = i32::try_from(workflow.steps.len()).map_err(|_| AdmissionError::StepOrder)?;
    last_order
        .checked_add(count)
        .ok_or(AdmissionError::StepOrder)?;

    let mut steps = materialize_steps_at(
        workflow,
        &job.subject,
        job.id,
        &job.metadata,
        next_step_id,
        Some(admitted_at.date_naive()),
        None,
    );
    let mut ids: HashSet<_> = existing_steps.iter().map(|step| step.id).collect();
    for (spec_step, step) in workflow.steps.iter().zip(&mut steps) {
        if step.id.inner().as_uuid().is_nil() || !ids.insert(step.id) {
            return Err(AdmissionError::StepId(step.id));
        }
        step.sort_order += last_order + 1;
        // The shared protocol's owner is not the station doing the work.
        // Stamp the admitting station where the frame's duties have no
        // declared address or hand-off of their own.
        if shared
            && spec_step.terminal.is_none()
            && let Some(metadata) = step.metadata.as_object_mut()
            && !metadata.contains_key(crate::station_tree::AT_KEY)
            && !metadata.contains_key(crate::station_tree::FULFILLED_BY_KEY)
        {
            metadata.insert(crate::station_tree::AT_KEY.into(), station_id.into());
        }
        if step.spec_slug.as_deref() == Some(PRIORITY_AND_TAGS_DUTY)
            && let Some(metadata) = step.metadata.as_object_mut()
        {
            metadata.insert(
                MEASURED_AT_ADMISSION.into(),
                measured_at_admission(workflow, job, admitted_at)?,
            );
        }
    }
    let missing = missing_filer_fields(&steps);
    if !missing.is_empty() {
        return Err(AdmissionError::MissingFilerFields(missing));
    }
    let registry = crate::step_registry::StepRegistry::v1();
    if let Some(error) = steps
        .iter()
        .flat_map(|step| registry.refused_values(&step.kind, &step.metadata, |_| true))
        .next()
    {
        return Err(AdmissionError::RefusedValue(error.to_string()));
    }
    let frame = FramePushed {
        job_id: job.id,
        station: station_id.to_owned(),
        workflow_kind: workflow.kind.clone(),
        workflow_version: workflow.version,
        step_ids: steps.iter().map(|step| step.id).collect(),
        packet: crate::admission_record::as_admitted(workflow, job),
    };
    Ok(Some(AdmissionPlan { frame, steps }))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FramePopped {
    pub job_id: JobId,
    pub frame_id: Uuid,
    pub terminal_step_id: StepId,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_route: Option<FrameParentRoute>,
}

/// The live parent route read when a nested frame returned. The receipt
/// records the choice, including an unmatched outcome. Admission to a
/// selected child is recorded by its separate frame push event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameParentRoute {
    pub parent: String,
    pub publication: Uuid,
    pub version: i32,
    pub destination: crate::station_routes::ReturnRoute,
}

impl FramePopped {
    pub fn event(&self, stamp: &EventStamp) -> serde_json::Result<Event> {
        Ok(stamp.event(STATION_FRAME_POPPED, serde_json::to_value(self)?))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedReturn {
    pub event_id: Uuid,
    pub at: DateTime<Utc>,
    pub returned: FramePopped,
}

/// The return a frame's steps may wait on (backlog 4d416279), read by
/// their `ready_when` as `job.returned.station`, the id of the station
/// that returned, and `job.returned.outcome`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastReturn {
    pub station: String,
    pub outcome: String,
}

/// The push a parent's live route makes when the frame `pop` returned.
/// Derived from the pop, so every retry is the same admission, and a
/// replay can tell a routed arrival from any other.
pub(crate) fn routed_push_id(pop: Uuid) -> Uuid {
    Uuid::new_v5(&pop, b"routed-station-frame")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StationFrame {
    pub id: Uuid,
    pub pushed_at: DateTime<Utc>,
    pub admitted: FramePushed,
    pub returned: Option<RecordedReturn>,
    /// The last station to return INTO this frame, or, before any has, the
    /// return its parent routed here. `None` for a frame admitted by a
    /// hand-off: an older return on the packet did not send it.
    pub last_return: Option<LastReturn>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplayError {
    #[error("invalid push event {0}")]
    InvalidPush(Uuid),
    #[error("invalid pop event {0}")]
    InvalidPop(Uuid),
    #[error("duplicate frame event {0}")]
    DuplicateEvent(Uuid),
}

/// Rebuild one packet's frames from its complete event history, in
/// increasing audit ID order. A bounded events tail cannot prove the
/// stack: it may lack both the push and pop of an earlier frame.
/// Returned frames remain in admission order alongside active frames.
pub fn replay(job_id: JobId, events: &[Event]) -> Result<Vec<StationFrame>, ReplayError> {
    let mut history = Vec::<StationFrame>::new();
    let mut stack = Vec::<usize>::new();
    let mut event_ids = HashSet::new();
    let mut admitted_steps = HashSet::new();
    let mut last: Option<(Uuid, LastReturn)> = None;

    for event in events {
        let bad_event = match event.kind.as_str() {
            STATION_FRAME_PUSHED => ReplayError::InvalidPush(event.id),
            STATION_FRAME_POPPED => ReplayError::InvalidPop(event.id),
            _ => continue,
        };
        let packet = event
            .payload
            .get("job_id")
            .and_then(|id| JobId::deserialize(id).ok());
        match packet {
            Some(id) if id != job_id => continue,
            None => return Err(bad_event),
            _ => {}
        }
        if event.source != "jobs" {
            return Err(bad_event);
        }
        if !event_ids.insert(event.id) {
            return Err(ReplayError::DuplicateEvent(event.id));
        }

        if event.kind == STATION_FRAME_PUSHED {
            let pushed = FramePushed::deserialize(&event.payload).map_err(|_| bad_event)?;
            if pushed.station.trim().is_empty()
                || pushed.workflow_kind.trim().is_empty()
                || pushed.workflow_version < 1
                || pushed.step_ids.is_empty()
                || !pushed.step_ids.iter().all(|id| admitted_steps.insert(*id))
            {
                return Err(ReplayError::InvalidPush(event.id));
            }
            stack.push(history.len());
            history.push(StationFrame {
                id: event.id,
                pushed_at: event.timestamp,
                admitted: pushed,
                returned: None,
                last_return: last
                    .as_ref()
                    .filter(|(pop, _)| routed_push_id(*pop) == event.id)
                    .map(|(_, sent_by)| sent_by.clone()),
            });
        } else {
            let popped = FramePopped::deserialize(&event.payload).map_err(|_| bad_event)?;
            let frame = stack
                .pop()
                .and_then(|index| history.get_mut(index))
                .filter(|frame| {
                    frame.id == popped.frame_id
                        && frame.admitted.step_ids.contains(&popped.terminal_step_id)
                })
                .ok_or(ReplayError::InvalidPop(event.id))?;
            if popped.outcome.trim().is_empty() {
                return Err(ReplayError::InvalidPop(event.id));
            }
            let returned = LastReturn {
                station: frame.admitted.station.clone(),
                outcome: popped.outcome.clone(),
            };
            frame.returned = Some(RecordedReturn {
                event_id: event.id,
                at: event.timestamp,
                returned: popped,
            });
            if let Some(parent) = stack.last().and_then(|index| history.get_mut(*index)) {
                parent.last_return = Some(returned.clone());
            }
            last = Some((event.id, returned));
        }
    }
    Ok(history)
}

/// How many standing packets one read judges, longest wait first. Each
/// costs its whole step and frame history inside the publish's answer,
/// and a person reads the list, so it stops at a hundred; `total` still
/// counts every one, and the wait on each packet's own terminal is the
/// lasting record. Past it the answer says it did not read them all.
pub const STANDING_READ_BOUND: usize = 100;

/// A packet standing at a parent station with no route on (design
/// a46cd727 points 3 and 4): a child's frame returned into the parent's
/// open frame, and nothing has been admitted or returned since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StandingWithoutRoute {
    pub job_id: JobId,
    /// The child station whose frame returned.
    pub child: String,
    /// That frame (its push event id).
    pub frame: Uuid,
    pub outcome: String,
    pub pop_event: Uuid,
    pub since: DateTime<Utc>,
    /// The live publication the pop read, when the parent had one and it
    /// has no row for the outcome; absent when it had none at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
}

/// The answer a route publication carries about its parent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StandingAtParent {
    pub packets: Vec<StandingWithoutRoute>,
    /// How many open packets stand there, listed or not.
    pub total: usize,
    /// Packets that stand there and whose own record did not read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<UnreadPacket>,
    /// False when more stand there than one read judges
    /// (`STANDING_READ_BOUND`) or one did not read: the list is then not
    /// every packet.
    pub read_whole: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UnreadPacket {
    pub job_id: JobId,
    pub why: String,
}

/// PURE: whether one packet stands at `parent` with no route on, judged
/// from its frame events in audit order, the frames they replay to and
/// its steps. It stands when its LAST frame event is a pop, the frame
/// open beneath it is `parent`'s, and that pop recorded no live route
/// for the parent or one that routed nothing. A frame whose return
/// resumed its hand-off step is not standing while that step's own
/// protocol has a step open to go on with (074cb7c8). One whose hand-off
/// had been skipped resumed nothing, so it is (e8ff389d); so is one whose
/// resumed hand-off opened nothing, as Engineering's `enter` opens
/// nothing for a red gate (89723c2c). A
/// `return` row the parent could not take yet names its own wait
/// (`held_for_parent_route`), so it is not a packet without a route.
pub fn standing_without_route(
    events: &[Event],
    frames: &[StationFrame],
    steps: &[Step],
    parent: &str,
) -> Option<StandingWithoutRoute> {
    use boss_core::job::StepStatus;
    let last = events
        .iter()
        .rfind(|event| event.kind == STATION_FRAME_PUSHED || event.kind == STATION_FRAME_POPPED)
        .filter(|event| event.kind == STATION_FRAME_POPPED)?;
    let frame = frames.iter().find(|frame| {
        frame
            .returned
            .as_ref()
            .is_some_and(|recorded| recorded.event_id == last.id)
    })?;
    let recorded = frame.returned.as_ref()?;
    let open = frames
        .iter()
        .rfind(|open| open.returned.is_none())
        .filter(|open| open.admitted.station == parent)?;
    let (publication, version) = match &recorded.returned.parent_route {
        None => (None, None),
        Some(route)
            if route.parent == parent
                && route.destination == crate::station_routes::ReturnRoute::Unrouted =>
        {
            (Some(route.publication), Some(route.version))
        }
        Some(_) => return None,
    };
    let resumed = steps.iter().find(|step| {
        step.kind == AT_STATION
            && step.status != StepStatus::Skipped
            && hand_off_push_id(step.id) == frame.id
    });
    if let Some(hand_off) = resumed {
        // The protocol the hand-off belongs to: the parent's, or the
        // packet's own when the hand-off is not a step of that frame.
        let the_parents = |step: &Step| open.admitted.step_ids.contains(&step.id);
        let goes_on = steps.iter().any(|step| {
            matches!(step.status, StepStatus::Ready | StepStatus::Active)
                && the_parents(step) == the_parents(hand_off)
        });
        if goes_on {
            return None;
        }
    }
    Some(StandingWithoutRoute {
        job_id: frame.admitted.job_id,
        child: frame.admitted.station.clone(),
        frame: frame.id,
        outcome: recorded.returned.outcome.clone(),
        pop_event: recorded.event_id,
        since: recorded.at,
        publication,
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::actor::ActorId;
    use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
    use serde_json::json;

    use crate::registry::{
        InMemoryWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, WorkflowStatus,
    };
    use crate::station_queue::StationPredicate;
    use crate::stations::{StationKind, StationMode, StationSpec};

    fn admission_fixture() -> (StationSpec, WorkflowSpec, Job) {
        let at = DateTime::UNIX_EPOCH;
        let station = StationSpec {
            status: WorkflowStatus::Active,
            id: Some("marshalling-id".into()),
            admits_with: Some("marshal-a-car".into()),
            mode: Some(StationMode::Standing),
            ..StationSpec::draft(
                "marshalling-renamed",
                "Marshalling",
                StationKind::Group,
                StationPredicate::default(),
                at,
            )
        };
        let mut protocol = WorkflowSpec::platform_seed(
            "marshal-a-car",
            "Marshal",
            "test",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "inspect".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..StepSpec::default()
                },
                StepSpec {
                    title: "assemble".into(),
                    kind: "task".into(),
                    ready_when: "steps.inspect.done".into(),
                    metadata_defaults: json!({ "day": "{day}" }),
                    terminal: Some(Terminal {
                        outcome: "assembled".into(),
                    }),
                    ..StepSpec::default()
                },
            ],
        );
        protocol.metadata = json!({ "owner": "marshalling-id" });
        let job = Job {
            id: JobId::new(),
            kind: "car".into(),
            workflow_version: 4,
            subject: Subject::new("custom", "a-car"),
            title: "Build a car".into(),
            owner_id: "emp-reviewer".into(),
            status: JobStatus::Open,
            priority: Priority::Standard,
            opened_on: at.date_naive(),
            opened_at: Some(at),
            due_on: None,
            closed_on: None,
            metadata: json!({}),
            tags: vec![],
            partition: boss_core::partition::Partition::Real,
        };
        (station, protocol, job)
    }

    /// Backlog e9e1bdcb: a frame's step may copy the packet's metadata, and
    /// a kind that refuses a credential value refuses it here too.
    #[test]
    fn a_frame_step_is_not_planned_holding_a_value_its_kind_refuses() {
        let (station, mut protocol, mut job) = admission_fixture();
        protocol.steps[0].kind = "credential-rotation".into();
        protocol.steps[0].metadata_defaults = json!({ "old_token": "{metadata.old_token}" });
        let plan = |job: &Job| {
            plan_admission(
                &station,
                Some(&protocol),
                job,
                &[],
                DateTime::UNIX_EPOCH,
                StepId::new,
            )
        };
        let typed = ["Wq8ZtRk5NvXj", "2HsLy9MpGu4T"].concat();
        job.metadata = json!({ "old_token": typed });
        let said = plan(&job).unwrap_err().to_string();
        assert!(said.contains("old_token"), "{said}");
        assert!(boss_testing::credential_runs(&typed, &said).is_empty());

        job.metadata = json!({ "old_token": "boss-gcp" });
        assert!(plan(&job).unwrap().is_some(), "a name is planned");
    }

    #[tokio::test]
    async fn station_admission_pins_the_active_version_and_projects_frame_local_steps() {
        let (station, mut protocol, job) = admission_fixture();
        let registry = InMemoryWorkflows::for_fixture();
        registry.seed(protocol.clone()).unwrap();
        let actor = ActorId::Human("emp-reviewer".into());
        let mut parent = Step::new(job.id, "task", "Inspect parent", 7);
        parent.spec_slug = Some("inspect".into());
        parent.status = StepStatus::Completed;
        let at = DateTime::UNIX_EPOCH + chrono::Duration::days(1);
        let selected = registry.get_active(&protocol.kind).await.unwrap();
        let first = plan_admission(
            &station,
            Some(&selected),
            &job,
            std::slice::from_ref(&parent),
            at,
            StepId::new,
        )
        .unwrap()
        .unwrap();

        protocol.steps[1].title_template = "Assemble at marshalling".into();
        registry
            .create_draft(protocol.clone(), &actor, at)
            .await
            .unwrap();
        registry.publish(&protocol.kind, &actor, at).await.unwrap();
        let later = Job {
            id: JobId::new(),
            ..job.clone()
        };
        let selected = registry.get_active(&protocol.kind).await.unwrap();
        let second = plan_admission(&station, Some(&selected), &later, &[], at, StepId::new)
            .unwrap()
            .unwrap();

        assert_eq!(first.frame.job_id, job.id);
        assert_eq!(first.frame.station, "marshalling-id");
        assert_eq!(first.frame.workflow_kind, "marshal-a-car");
        assert_eq!(first.frame.workflow_version, 1);
        assert_eq!(second.frame.job_id, later.id);
        assert_eq!(second.frame.workflow_version, 2);
        assert_eq!(job.workflow_version, 4);
        assert_eq!(parent.status, StepStatus::Completed);
        let [inspect, assemble] = first.steps.as_slice() else {
            panic!("expected two frame steps");
        };
        assert_eq!(inspect.job_id, job.id);
        assert_eq!(assemble.job_id, job.id);
        assert!(inspect.embedded_job.is_none() && assemble.embedded_job.is_none());
        assert_eq!((inspect.sort_order, assemble.sort_order), (8, 9));
        assert_eq!(first.frame.step_ids, [inspect.id, assemble.id]);
        assert_eq!(inspect.status, StepStatus::Ready);
        assert_eq!(assemble.status, StepStatus::Pending);
        assert_eq!(assemble.blocked_by, [inspect.id]);
        assert_eq!(assemble.metadata["day"], "1970-01-02");
        assert_ne!(assemble.title, second.steps[1].title);
        let stamp = EventStamp::new("jobs", actor).with_timestamp(at);
        let events = [
            first.frame.event(&stamp).unwrap(),
            second.frame.event(&stamp).unwrap(),
        ];
        assert_eq!(replay(job.id, &events).unwrap()[0].admitted, first.frame);
        assert_eq!(replay(later.id, &events).unwrap()[0].admitted, second.frame);
    }

    #[test]
    fn station_admission_refuses_wrong_inputs_without_returning_a_plan() {
        let (station, protocol, job) = admission_fixture();
        let at = DateTime::UNIX_EPOCH;
        let mut foreign = protocol.clone();
        foreign.metadata = json!({ "owner": station.name });
        let mut draft = protocol.clone();
        draft.status = WorkflowStatus::Draft;
        let mut wrong_kind = protocol.clone();
        wrong_kind.kind = "other".into();
        let mut wrong_subject = protocol.clone();
        wrong_subject.subject_kinds = vec!["account".into()];
        let mut empty = protocol.clone();
        empty.steps.clear();
        for mismatched in [
            None,
            Some(&foreign),
            Some(&draft),
            Some(&wrong_kind),
            Some(&wrong_subject),
            Some(&empty),
        ] {
            assert!(plan_admission(&station, mismatched, &job, &[], at, StepId::new).is_err());
        }
        let parent = Step::new(job.id, "task", "Unchanged parent", 0);
        assert!(
            plan_admission(
                &station,
                Some(&protocol),
                &job,
                std::slice::from_ref(&parent),
                at,
                || parent.id
            )
            .is_err()
        );

        let mut legacy = station.clone();
        legacy.admits_with = None;
        assert!(
            plan_admission(&legacy, None, &job, &[], at, StepId::new)
                .unwrap()
                .is_none()
        );
        legacy = station;
        legacy.status = WorkflowStatus::Retired;
        assert!(plan_admission(&legacy, Some(&protocol), &job, &[], at, StepId::new).is_err());
    }

    #[test]
    fn undeclared_station_plans_the_default_frame_when_supplied() {
        let (mut station, mut default, mut job) = admission_fixture();
        station.admits_with = None;
        default.kind = DEFAULT_ADMISSION_WORKFLOW.into();
        default.subject_kinds.clear();
        job.subject = Subject::new("fixture-extension-kind", "a-packet");
        let admitted = plan_admission(
            &station,
            Some(&default),
            &job,
            &[],
            DateTime::UNIX_EPOCH,
            StepId::new,
        )
        .unwrap()
        .unwrap();

        assert_eq!(admitted.frame.station, "marshalling-id");
        assert_eq!(admitted.frame.workflow_kind, default.kind);
        assert_eq!(admitted.frame.workflow_version, default.version);
        assert_eq!(admitted.steps.len(), default.steps.len());
        assert_eq!(admitted.steps[0].status, StepStatus::Ready);
    }

    /// Backlog 6f709551 F2: the default is the shared protocol whether the
    /// station names it or not. Only the station that owns it can name it
    /// (`validate_admission_protocol`), and that is the root.
    #[test]
    fn a_station_that_declares_the_default_admits_as_one_that_declares_nothing() {
        let (mut station, own, mut job) = admission_fixture();
        let mut default = staged_default();
        station.id = protocol_owner(&default).map(str::to_owned);
        job.subject = Subject::new("fixture-extension-kind", "a-packet");
        let plan = |station: &StationSpec, workflow: &WorkflowSpec| {
            plan_admission(
                station,
                Some(workflow),
                &job,
                &[],
                DateTime::UNIX_EPOCH,
                StepId::new,
            )
        };
        for declared in [None, Some(DEFAULT_ADMISSION_WORKFLOW.to_owned())] {
            station.admits_with = declared.clone();
            let admitted = plan(&station, &default).unwrap().unwrap();
            assert_eq!(admitted.frame.workflow_kind, DEFAULT_ADMISSION_WORKFLOW);
            for duty in &admitted.steps[..5] {
                assert_eq!(
                    duty.metadata.get(crate::station_tree::AT_KEY),
                    Some(&json!(station.id)),
                    "{declared:?}: {:?}",
                    duty.spec_slug
                );
            }
        }

        // Another station cannot name it, and a list it states still binds.
        let mut other = station.clone();
        other.id = Some("another-station".into());
        assert!(matches!(
            plan(&other, &default),
            Err(AdmissionError::Declaration(_))
        ));
        default.subject_kinds = vec!["custom".into()];
        assert!(matches!(
            plan(&station, &default),
            Err(AdmissionError::SubjectKind(_))
        ));

        // A station's own protocol keeps its subject check, empty or not.
        let (station, ..) = admission_fixture();
        for subject_kinds in [vec![], own.subject_kinds.clone()] {
            let own = WorkflowSpec {
                subject_kinds,
                ..own.clone()
            };
            assert!(matches!(
                plan(&station, &own),
                Err(AdmissionError::SubjectKind(_))
            ));
        }
    }

    /// Backlog 6f709551 F3: the default is for a standing station with an
    /// id. Any other row that declares nothing gets no frame and is not
    /// refused, live default or not; one that declares a protocol is.
    #[test]
    fn a_station_that_is_not_standing_or_has_no_id_gets_no_default_frame() {
        let (standing, own, job) = admission_fixture();
        let default = staged_default();
        let plan = |station: &StationSpec, workflow: &WorkflowSpec| {
            plan_admission(
                station,
                Some(workflow),
                &job,
                &[],
                DateTime::UNIX_EPOCH,
                StepId::new,
            )
        };
        let id = standing.id.clone();
        for (why, mode, id) in [
            ("ad-hoc", Some(StationMode::AdHoc), id.clone()),
            ("no mode", None, id),
            ("no id", Some(StationMode::Standing), None),
            ("blank id", Some(StationMode::Standing), Some(" ".into())),
        ] {
            let declaring = StationSpec {
                mode,
                id,
                ..standing.clone()
            };
            assert!(plan(&declaring, &own).is_err(), "{why} declares its own");
            let bare = StationSpec {
                admits_with: None,
                ..declaring
            };
            let planned = plan(&bare, &default);
            assert!(matches!(planned, Ok(None)), "{why}: {planned:?}");
        }
    }

    #[test]
    fn the_default_is_viable_and_in_the_live_seed() {
        use crate::registry::{platform_bundle_path, reevaluate_station_frame};
        use crate::seed_loader::load_workflows;

        let (mut station, _, job) = admission_fixture();
        station.admits_with = None;
        let path = boss_testing::repo_root()
            .join("infra/platform/workflows/default-station-admission.toml");
        let rows = load_workflows(path).unwrap();
        let [default] = rows.as_slice() else {
            panic!("expected one default station protocol");
        };
        crate::workflow_lint::gate_active(default).unwrap();
        assert!(
            load_workflows(platform_bundle_path())
                .unwrap()
                .iter()
                .any(|workflow| workflow.kind == default.kind)
        );

        let at = DateTime::UNIX_EPOCH;
        let plan = plan_admission(&station, Some(default), &job, &[], at, StepId::new)
            .unwrap()
            .unwrap();
        let [
            belongs,
            duplicate,
            priority,
            bundle,
            decision,
            terminals @ ..,
        ] = plan.steps.as_slice()
        else {
            panic!("expected five admission duties followed by their terminal steps");
        };
        assert_eq!(
            [belongs, duplicate, priority, bundle, decision].map(|step| step.spec_slug.as_deref()),
            [
                Some("belongs-here"),
                Some("find-duplicate"),
                Some("check-priority-and-tags"),
                Some("consider-bundle"),
                Some("record-return"),
            ]
        );
        assert_eq!(belongs.status, StepStatus::Ready);
        assert_eq!(duplicate.status, StepStatus::Pending);
        for duty in &default.steps[..5] {
            assert_eq!(duty.authority_role.as_deref(), Some("platform-admin"));
            assert_eq!(
                duty.agent.as_ref().map(|agent| agent.profile.as_str()),
                Some("analyst"),
                "{}",
                duty.title
            );
            assert!(duty.metadata_defaults.get("at").is_none(), "{}", duty.title);
        }
        let admitting_station = station.id.as_deref().unwrap();
        let inside = [admitting_station.to_owned()].into_iter().collect();
        let root = [crate::station_tree::protocol_owner(default)
            .unwrap()
            .to_owned()]
        .into_iter()
        .collect();
        for duty in &plan.steps[..5] {
            assert_eq!(duty.metadata["at"], admitting_station);
            assert!(crate::station_queue::step_addressed_in(
                &inside,
                Some(default),
                duty
            ));
            assert!(!crate::station_queue::step_addressed_in(
                &root,
                Some(default),
                duty
            ));
        }
        assert_eq!(
            terminals
                .iter()
                .filter_map(|step| step.spec_slug.as_deref())
                .collect::<Vec<_>>(),
            [
                "admitted",
                "return-not-here",
                "return-duplicate",
                "return-missing",
                "returned",
            ]
        );
        assert!(
            terminals
                .iter()
                .all(|step| step.status == StepStatus::Pending)
        );
        let frame = StationFrame {
            id: Uuid::new_v4(),
            pushed_at: at,
            admitted: plan.frame,
            returned: None,
            last_return: None,
        };
        // Every path: each way the duties can end, under either decision.
        for (duties, disposition, expected) in [
            (&["not-here"][..], "admit", "not-here"),
            (&["not-here"][..], "return", "not-here"),
            (&["here", "duplicate"][..], "admit", "duplicate"),
            (&["here", "duplicate"][..], "return", "duplicate"),
            (&["here", "unique", "missing"][..], "admit", "missing"),
            (&["here", "unique", "missing"][..], "return", "missing"),
            (
                &["here", "unique", "present", "single"][..],
                "admit",
                "admitted",
            ),
            (
                &["here", "unique", "present", "single"][..],
                "return",
                "returned",
            ),
            (
                &["here", "unique", "present", "bundle"][..],
                "admit",
                "admitted",
            ),
            (
                &["here", "unique", "present", "bundle"][..],
                "return",
                "returned",
            ),
        ] {
            let mut steps = plan.steps.clone();
            for (index, result) in duties.iter().enumerate() {
                assert_eq!(steps[index].status, StepStatus::Ready);
                steps[index].status = StepStatus::Completed;
                steps[index].metadata["disposition"] = json!(result);
                reevaluate_station_frame(&job, &frame, default, &mut steps).unwrap();
            }
            assert!(
                steps[duties.len()..4]
                    .iter()
                    .all(|step| step.status == StepStatus::Skipped)
            );
            assert_eq!(steps[4].status, StepStatus::Ready);
            steps[4].status = StepStatus::Completed;
            steps[4].metadata["disposition"] = json!(disposition);
            reevaluate_station_frame(&job, &frame, default, &mut steps).unwrap();
            assert_eq!(
                told(default, &steps),
                [Some(expected)],
                "{duties:?}, {disposition}"
            );
        }
    }

    /// The staged default row, as the platform would seed it.
    fn staged_default() -> WorkflowSpec {
        let path = boss_testing::repo_root()
            .join("infra/platform/workflows/default-station-admission.toml");
        crate::seed_loader::load_workflows(path).unwrap().remove(0)
    }

    /// The outcome each open step tells the parent; `None` is an open duty.
    /// Read off `terminal`, never the step's title: with the titles right,
    /// a wrong outcome name on `admitted` or `returned` passed every test
    /// (item bc47a52b).
    fn told<'a>(protocol: &'a WorkflowSpec, steps: &[Step]) -> Vec<Option<&'a str>> {
        assert_eq!(protocol.steps.len(), steps.len());
        protocol
            .steps
            .iter()
            .zip(steps)
            .filter(|(_, step)| step.status == StepStatus::Ready)
            .map(|(spec, _)| spec.terminal.as_ref().map(|end| end.outcome.as_str()))
            .collect()
    }

    /// ONE FRAME RETURNS ONE OUTCOME (item 1575de95). An answer written
    /// early on a duty that is then skipped stays on it, so an outcome that
    /// asks only for the answer opened beside the true one, and the parent
    /// was told whichever completed first.
    #[test]
    fn an_early_answer_on_a_skipped_duty_opens_no_second_outcome() {
        use crate::registry::reevaluate_station_frame;

        let (mut station, _, job) = admission_fixture();
        station.admits_with = None;
        let default = staged_default();
        let at = DateTime::UNIX_EPOCH;
        let plan = plan_admission(&station, Some(&default), &job, &[], at, StepId::new)
            .unwrap()
            .unwrap();
        let frame = StationFrame {
            id: Uuid::new_v4(),
            pushed_at: at,
            admitted: plan.frame,
            returned: None,
            last_return: None,
        };
        for (duties, early, expected) in [
            (&["not-here"][..], &[(1, "duplicate")][..], "not-here"),
            (&["not-here"][..], &[(2, "missing")][..], "not-here"),
            (
                &["not-here"][..],
                &[(1, "duplicate"), (2, "missing")][..],
                "not-here",
            ),
            (
                &["here", "duplicate"][..],
                &[(2, "missing")][..],
                "duplicate",
            ),
        ] {
            let mut steps = plan.steps.clone();
            for (index, answer) in early {
                assert_eq!(steps[*index].status, StepStatus::Pending);
                steps[*index].metadata["disposition"] = json!(answer);
            }
            for (index, answer) in duties.iter().enumerate() {
                steps[index].status = StepStatus::Completed;
                steps[index].metadata["disposition"] = json!(answer);
                reevaluate_station_frame(&job, &frame, &default, &mut steps).unwrap();
            }
            assert_eq!(steps[4].status, StepStatus::Ready, "{duties:?}, {early:?}");
            steps[4].status = StepStatus::Completed;
            steps[4].metadata["disposition"] = json!("return");
            reevaluate_station_frame(&job, &frame, &default, &mut steps).unwrap();
            assert_eq!(
                told(&default, &steps),
                [Some(expected)],
                "{duties:?}, {early:?}"
            );
        }
    }

    /// The admitting station is written on the shared default's duties and
    /// nowhere else: not on its outcomes, not over a duty that names its
    /// own address or hand-off, and never on a station's own protocol.
    #[test]
    fn only_an_unaddressed_duty_of_the_default_is_given_the_admitting_station() {
        use crate::station_tree::{AT_KEY, FULFILLED_BY_KEY};

        let (declaring, own, job) = admission_fixture();
        let plan = |station: &StationSpec, workflow: &WorkflowSpec| {
            let at = DateTime::UNIX_EPOCH;
            plan_admission(station, Some(workflow), &job, &[], at, StepId::new)
                .unwrap()
                .unwrap()
                .steps
        };
        for step in plan(&declaring, &own) {
            assert_eq!(step.metadata.get(AT_KEY), None, "{:?}", step.spec_slug);
        }

        let mut station = declaring.clone();
        station.admits_with = None;
        let mut default = staged_default();
        default.steps[1].metadata_defaults[AT_KEY] = json!("elsewhere");
        default.steps[3].metadata_defaults[FULFILLED_BY_KEY] = json!("another-kind");
        let steps = plan(&station, &default);
        let written: Vec<_> = steps
            .iter()
            .map(|step| step.metadata.get(AT_KEY).and_then(|at| at.as_str()))
            .collect();
        let here = station.id.as_deref();
        assert_eq!(
            written[..5],
            [here, Some("elsewhere"), here, None, here],
            "the five duties"
        );
        assert!(
            written[5..].iter().all(Option::is_none),
            "the outcomes are no one's work: {written:?}"
        );
    }

    /// Duty 3 of the default admission protocol (187ab077 D4, 631e65d8):
    /// the frame names which tag kinds the packet lacks, read when the
    /// station admitted it. The finding decides nothing: every step stands
    /// as it would without one.
    #[test]
    fn an_admission_frame_names_the_tag_kinds_its_packet_lacks() {
        let (mut station, _, mut job) = admission_fixture();
        station.admits_with = None;
        let default = staged_default();
        job.kind = "backlog-item".into();
        job.priority = Priority::Urgent;
        let plan = |job: &Job| {
            plan_admission(
                &station,
                Some(&default),
                job,
                &[],
                DateTime::UNIX_EPOCH,
                StepId::new,
            )
            .unwrap()
            .unwrap()
            .steps
        };

        job.metadata =
            json!({ "area": "jobs", "input_channel": "design-resolution", "size": "vast" });
        let steps = plan(&job);
        assert_eq!(
            steps[2].metadata[MEASURED_AT_ADMISSION],
            json!({
                "at": "1970-01-01T00:00:00Z",
                // The number, as every read serves it (design 67f17da0 D5).
                "priority": 800,
                "tag_kinds": {
                    "read": "judged",
                    "authority": "infra/platform/admission-tag-kinds.toml",
                    "absent": ["defect-class", "trust-area"],
                    "unregistered": ["size"],
                },
                "tag_requirements": {
                    "outcome": "present",
                    "blocking": [],
                    "advisory": ["defect-class", "trust-area", "size"],
                },
            }),
            "an untagged outcome reads as upkeep, as every job read serves it"
        );
        for (index, step) in steps.iter().enumerate() {
            assert_eq!(
                step.metadata.get(MEASURED_AT_ADMISSION).is_some(),
                index == 2,
                "only the duty that asks carries the finding: {:?}",
                step.spec_slug
            );
        }

        job.metadata = json!({
            "area": "jobs", "input_channel": "design-resolution", "size": "small",
            "defect_class": "missing-tags", "trust_boundary": { "area": "policy" },
        });
        let full = plan(&job);
        assert_eq!(
            full[2].metadata[MEASURED_AT_ADMISSION]["tag_kinds"]["absent"],
            json!([])
        );
        let shape = |steps: &[Step]| {
            steps
                .iter()
                .map(|step| (step.spec_slug.clone(), step.status))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&steps), shape(&full), "a lack moves no step");

        // The registry declares tag kinds for backlog items only, so any
        // other packet is said to be unjudged and never to lack them all.
        job.kind = "ship-a-change".into();
        assert_eq!(
            plan(&job)[2].metadata[MEASURED_AT_ADMISSION]["tag_kinds"],
            json!({ "read": "not-declared-for-kind", "kind": "ship-a-change" })
        );
    }

    /// A station's own protocol gets the finding where it carries the
    /// duty, and a protocol that carries no such duty is admitted exactly
    /// as before.
    #[test]
    fn a_declared_protocol_gets_the_finding_only_on_the_duty_it_carries() {
        let (station, mut protocol, mut job) = admission_fixture();
        job.kind = "backlog-item".into();
        let plan = |protocol: &WorkflowSpec| {
            plan_admission(
                &station,
                Some(protocol),
                &job,
                &[],
                DateTime::UNIX_EPOCH,
                StepId::new,
            )
            .unwrap()
            .unwrap()
            .steps
        };
        assert!(
            plan(&protocol)
                .iter()
                .all(|step| step.metadata.get(MEASURED_AT_ADMISSION).is_none())
        );

        protocol.steps[0].title = PRIORITY_AND_TAGS_DUTY.into();
        protocol.steps[1].ready_when = format!("steps.{PRIORITY_AND_TAGS_DUTY}.done");
        let steps = plan(&protocol);
        assert_eq!(
            steps[0].metadata[MEASURED_AT_ADMISSION]["tag_kinds"]["read"],
            "judged"
        );
        assert!(
            steps[0].metadata[MEASURED_AT_ADMISSION]
                .get("tag_requirements")
                .is_none()
        );
        assert!(steps[1].metadata.get(MEASURED_AT_ADMISSION).is_none());
    }

    #[test]
    fn admission_tag_completion_accepts_the_recorded_disposition() {
        let mut step = Step::new(JobId::new(), "task", "Check intake", 0);
        step.status = StepStatus::Completed;
        for (read, outcome, disposition, blocking) in [
            ("judged", "present", "present", json!([])),
            ("judged", "missing", "missing", json!(["source-lane"])),
            (
                "not-declared-for-kind",
                "not-applicable",
                "present",
                json!([]),
            ),
        ] {
            step.metadata = json!({
                "disposition": disposition,
                MEASURED_AT_ADMISSION: {
                    "tag_kinds": { "read": read },
                    "tag_requirements": { "outcome": outcome, "blocking": blocking }
                }
            });
            assert_eq!(validate_admission_tag_completion(&step, true), Ok(()));
        }
    }

    #[test]
    fn configured_admission_tag_completion_requires_a_readable_finding() {
        let mut step = Step::new(JobId::new(), "task", "Check intake", 0);
        step.status = StepStatus::Completed;
        assert!(validate_admission_tag_completion(&step, true).is_err());
        assert_eq!(validate_admission_tag_completion(&step, false), Ok(()));

        step.metadata = json!({
            MEASURED_AT_ADMISSION: { "tag_kinds": { "read": "unread" } }
        });
        assert!(validate_admission_tag_completion(&step, true).is_err());
    }

    #[test]
    fn the_staged_admission_records_tag_findings_and_routes_on_the_duty_answer() {
        use crate::registry::reevaluate_station_frame;

        let (mut station, _, mut job) = admission_fixture();
        station.admits_with = None;
        let default = staged_default();
        let at = DateTime::UNIX_EPOCH;
        job.kind = "backlog-item".into();
        assert_eq!(
            default.metadata["required_admission_tag_kinds"],
            json!(["area", "company-outcome", "source-lane"])
        );

        for (metadata, blocking, advisory, bundle_status) in [
            (
                json!({ "area": "jobs", "input_channel": "design-resolution", "size": "vast" }),
                json!([]),
                json!(["defect-class", "trust-area", "size"]),
                StepStatus::Ready,
            ),
            (
                json!({ "company_outcome": "unknown-outcome", "input_channel": "unknown-lane", "size": "small" }),
                json!(["area", "company-outcome", "source-lane"]),
                json!(["defect-class", "trust-area"]),
                StepStatus::Skipped,
            ),
        ] {
            job.metadata = metadata;
            let plan = plan_admission(&station, Some(&default), &job, &[], at, StepId::new)
                .unwrap()
                .unwrap();
            let frame = StationFrame {
                id: Uuid::new_v4(),
                pushed_at: at,
                admitted: plan.frame,
                returned: None,
                last_return: None,
            };
            let mut steps = plan.steps;
            let requirements = &steps[2].metadata[MEASURED_AT_ADMISSION]["tag_requirements"];
            assert_eq!(requirements["blocking"], blocking);
            assert_eq!(requirements["advisory"], advisory);
            let is_missing = bundle_status == StepStatus::Skipped;
            for (index, result) in [
                "here",
                "unique",
                if is_missing { "missing" } else { "present" },
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(steps[index].status, StepStatus::Ready);
                steps[index].status = StepStatus::Completed;
                steps[index].metadata["disposition"] = json!(result);
                reevaluate_station_frame(&job, &frame, &default, &mut steps).unwrap();
            }
            assert_eq!(steps[3].status, bundle_status);
            assert_eq!(
                steps[4].status,
                if is_missing {
                    StepStatus::Ready
                } else {
                    StepStatus::Pending
                }
            );
            if !is_missing {
                steps[3].status = StepStatus::Completed;
                steps[3].metadata["disposition"] = json!("single");
                reevaluate_station_frame(&job, &frame, &default, &mut steps).unwrap();
            }
            assert_eq!(steps[4].status, StepStatus::Ready);
            steps[4].status = StepStatus::Completed;
            steps[4].metadata["disposition"] = json!(if is_missing { "return" } else { "admit" });
            reevaluate_station_frame(&job, &frame, &default, &mut steps).unwrap();
            assert_eq!(
                told(&default, &steps),
                [Some(if is_missing { "missing" } else { "admitted" })]
            );
        }
    }

    #[test]
    fn an_unregistered_requirement_in_a_pinned_protocol_refuses_the_plan() {
        let (mut station, _, mut job) = admission_fixture();
        station.admits_with = None;
        job.kind = "backlog-item".into();
        let mut default = staged_default();
        default.metadata["required_admission_tag_kinds"] = json!(["not-in-the-registry"]);
        let result = plan_admission(
            &station,
            Some(&default),
            &job,
            &[],
            DateTime::UNIX_EPOCH,
            StepId::new,
        );
        assert!(
            result.is_err(),
            "an unknown tag must never pass a required check"
        );
    }

    fn push(job: JobId, version: i32, step: StepId) -> Event {
        Event::new(
            "jobs",
            STATION_FRAME_PUSHED,
            json!({
                "job_id": job,
                "station": "marshalling",
                "workflow_kind": "marshal-a-car",
                "workflow_version": version,
                "step_ids": [step],
            }),
            DateTime::UNIX_EPOCH,
        )
    }

    fn pop(job: JobId, frame: &Event, terminal: StepId) -> Event {
        Event::new(
            "jobs",
            STATION_FRAME_POPPED,
            json!({
                "job_id": job,
                "frame_id": frame.id,
                "terminal_step_id": terminal,
                "outcome": "refused",
            }),
            DateTime::UNIX_EPOCH,
        )
    }

    #[test]
    fn same_packet_frames_replay_in_log_order_with_pinned_versions_and_return_history() {
        let first_job = JobId::new();
        let second_job = JobId::new();
        let first_step = StepId::new();
        let nested_step = StepId::new();
        let first_push = push(first_job, 1, first_step);
        let second_push = push(second_job, 2, StepId::new());
        let nested_push = push(first_job, 2, nested_step);
        let nested_pop = pop(first_job, &nested_push, nested_step);
        let events = [first_push, second_push, nested_push, nested_pop];

        let first = replay(first_job, &events).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].id, events[0].id);
        assert_eq!(first[0].pushed_at, events[0].timestamp);
        assert_eq!(first[0].admitted.workflow_version, 1);
        assert_eq!(first[0].admitted.step_ids, vec![first_step]);
        assert!(first[0].returned.is_none());
        let returned = first[1].returned.as_ref().unwrap();
        assert_eq!(returned.event_id, events[3].id);
        assert_eq!(returned.at, events[3].timestamp);
        assert_eq!(returned.returned.outcome, "refused");
        assert_eq!(returned.returned.terminal_step_id, nested_step);
        assert_eq!(first, replay(first_job, &events).unwrap());
        let second = replay(second_job, &events).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].admitted.workflow_version, 2);
    }

    #[test]
    fn same_packet_frames_refuse_a_pop_of_the_wrong_frame_or_step() {
        let job = JobId::new();
        let outer_step = StepId::new();
        let outer = push(job, 1, outer_step);
        let inner = push(job, 2, StepId::new());
        for invalid in [pop(job, &outer, outer_step), pop(job, &inner, outer_step)] {
            let id = invalid.id;
            assert_eq!(
                replay(job, &[outer.clone(), inner.clone(), invalid]),
                Err(ReplayError::InvalidPop(id))
            );
        }
    }

    #[test]
    fn same_packet_frames_keep_legacy_events_and_use_the_stamped_event_identity() {
        let job = JobId::new();
        let step = StepId::new();
        let admitted = FramePushed {
            job_id: job,
            station: "marshalling".into(),
            workflow_kind: "marshal-a-car".into(),
            workflow_version: 2,
            step_ids: vec![step],
            packet: BTreeMap::new(),
        };
        let stamp = EventStamp::new("jobs", ActorId::Automation("station".into()))
            .with_timestamp(DateTime::UNIX_EPOCH);
        let ordinary = stamp.event(crate::events::JOB_UPDATED, json!({ "id": job }));
        assert!(
            replay(job, std::slice::from_ref(&ordinary))
                .unwrap()
                .is_empty()
        );

        let pushed = admitted.event(&stamp).unwrap();
        assert_eq!(pushed.payload["_actor"], "automation:station");
        let popped = FramePopped {
            job_id: job,
            frame_id: pushed.id,
            terminal_step_id: step,
            outcome: "marshalled".into(),
            parent_route: None,
        }
        .event(&stamp)
        .unwrap();
        let repeated_step = push(job, 3, step);
        assert_eq!(
            replay(
                job,
                &[pushed.clone(), popped.clone(), repeated_step.clone()]
            ),
            Err(ReplayError::InvalidPush(repeated_step.id))
        );
        let frames = replay(job, &[ordinary, pushed.clone(), popped]).unwrap();
        assert_eq!(frames[0].id, pushed.id);
        assert_eq!(frames[0].admitted, admitted);
        assert_eq!(
            frames[0].returned.as_ref().unwrap().returned.outcome,
            "marshalled"
        );
    }

    /// Who stands at a parent with no route on (design a46cd727 points 3
    /// and 4), judged from frame events alone.
    mod standing {
        use super::*;

        fn push(job: JobId, id: Uuid, station: &str) -> (Event, StepId) {
            let step = StepId::new();
            let payload = json!({
                "job_id": job, "station": station, "workflow_kind": "intake",
                "workflow_version": 1, "step_ids": [step],
            });
            let mut event = Event::new("jobs", STATION_FRAME_PUSHED, payload, Utc::now());
            event.id = id;
            (event, step)
        }

        fn pop(job: JobId, frame: &(Event, StepId), route: Option<serde_json::Value>) -> Event {
            let mut payload = json!({
                "job_id": job, "frame_id": frame.0.id, "terminal_step_id": frame.1,
                "outcome": "refused",
            });
            if let Some(route) = route {
                payload["parent_route"] = route;
            }
            Event::new("jobs", STATION_FRAME_POPPED, payload, Utc::now())
        }

        fn judge(job: JobId, events: &[Event], steps: &[Step]) -> Option<StandingWithoutRoute> {
            let frames = replay(job, events).unwrap();
            standing_without_route(events, &frames, steps, "parent")
        }

        #[test]
        fn a_return_with_no_route_at_the_parent_stands_there() {
            let job = JobId::new();
            let parent = push(job, Uuid::new_v4(), "parent");
            let child = push(job, Uuid::new_v4(), "child");
            let popped = pop(job, &child, None);
            let events = [parent.0.clone(), child.0.clone(), popped.clone()];
            let standing = judge(job, &events, &[]).unwrap();
            assert_eq!(
                (standing.child.as_str(), standing.frame, standing.pop_event),
                ("child", child.0.id, popped.id)
            );
            assert_eq!((standing.publication, standing.version), (None, None));
            let frames = replay(job, &events).unwrap();
            assert_eq!(
                standing_without_route(&events, &frames, &[], "child"),
                None,
                "the read is the parent's"
            );

            // The same pop under a live set that routes nothing.
            let publication = Uuid::new_v4();
            let unrouted = pop(
                job,
                &child,
                Some(
                    json!({"parent": "parent", "publication": publication, "version": 3,
                    "destination": {"kind": "unrouted"}}),
                ),
            );
            let standing = judge(job, &[parent.0, child.0, unrouted], &[]).unwrap();
            assert_eq!(
                (standing.publication, standing.version),
                (Some(publication), Some(3))
            );
        }

        #[test]
        fn a_routed_held_or_resumed_return_does_not_stand_without_a_route() {
            let job = JobId::new();
            let parent = push(job, Uuid::new_v4(), "parent");
            let child = push(job, Uuid::new_v4(), "child");
            let route = |destination: serde_json::Value| {
                json!({"parent": "parent", "publication": Uuid::new_v4(), "version": 1,
                    "destination": destination})
            };

            // Routed on: the next frame was admitted after the pop.
            let routed = pop(
                job,
                &child,
                Some(route(json!({"kind": "child", "station": "x"}))),
            );
            let next = push(job, Uuid::new_v4(), "x");
            let events = [parent.0.clone(), child.0.clone(), routed, next.0];
            assert_eq!(judge(job, &events, &[]), None);

            // A `return` row the parent could not take yet names its own wait.
            let held = pop(
                job,
                &child,
                Some(route(
                    json!({"kind": "return_to_enclosing_station", "as": "done"}),
                )),
            );
            assert_eq!(
                judge(job, &[parent.0.clone(), child.0.clone(), held], &[]),
                None
            );

            // A hand-off step admitted the frame: its return resumed it,
            // and a step of the same protocol is open to go on with.
            let hand_off = Step::new(job, AT_STATION, "Hand off", 1);
            let handed = push(job, hand_off_push_id(hand_off.id), "child");
            let resumed = pop(job, &handed, None);
            let events = [parent.0.clone(), handed.0.clone(), resumed];
            let mut after = Step::new(job, "task", "After the hand-off", 2);
            for (status, stands) in [
                (StepStatus::Ready, false),
                (StepStatus::Active, false),
                // Nothing opened, so nothing takes the packet on (89723c2c).
                (StepStatus::Pending, true),
                (StepStatus::Completed, true),
            ] {
                after.status = status;
                let steps = [hand_off.clone(), after.clone()];
                let standing = judge(job, &events, &steps);
                assert_eq!(standing.is_some(), stands, "{status:?}");
            }
            // An open step of the parent's own protocol is not the
            // packet's hand-off going on.
            after.id = parent.1;
            after.status = StepStatus::Ready;
            let standing = judge(job, &events, &[hand_off, after]).unwrap();
            assert_eq!(standing.frame, handed.0.id);

            // No frame of the parent's is open beneath the return.
            let alone = push(job, Uuid::new_v4(), "child");
            let returned = pop(job, &alone, None);
            assert_eq!(judge(job, &[alone.0, returned], &[]), None);
        }

        /// What each frame's steps may wait on (backlog 4d416279).
        #[test]
        fn a_frame_knows_who_returned_into_it_or_whose_return_was_routed_to_it() {
            let sent = |station: &str| {
                Some(LastReturn {
                    station: station.into(),
                    outcome: "refused".into(),
                })
            };
            let job = JobId::new();
            let parent = push(job, Uuid::new_v4(), "parent");
            let first = push(job, Uuid::new_v4(), "first");
            let first_pop = pop(job, &first, None);
            let routed = push(job, routed_push_id(first_pop.id), "second");
            let grandchild = push(job, Uuid::new_v4(), "grandchild");
            let grandchild_pop = pop(job, &grandchild, None);
            let second_pop = pop(job, &routed, None);
            // Handed here by a step after that return, which did not send it.
            let handed = push(job, Uuid::new_v4(), "third");
            let events = [
                parent.0,
                first.0,
                first_pop,
                routed.0,
                grandchild.0,
                grandchild_pop,
                second_pop,
                handed.0,
            ];
            let known = |upto: usize| -> Vec<Option<LastReturn>> {
                let frames = replay(job, &events[..upto]).unwrap();
                frames.into_iter().map(|frame| frame.last_return).collect()
            };
            assert_eq!(known(2), [None, None], "nothing has returned");
            assert_eq!(known(4), [sent("first"), None, sent("first")]);
            assert_eq!(
                known(6),
                [sent("first"), None, sent("grandchild"), None],
                "a return is its own parent's, and no station's above it"
            );
            let all = known(8);
            assert_eq!(all[0], sent("second"));
            assert_eq!(all[4], None);
        }
    }
}
