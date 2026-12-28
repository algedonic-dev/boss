//! WHICH PROTOCOL A STEP BELONGS TO (backlog 71bfc9f7, for 4d416279).
//!
//! A packet's steps come from the version it is pinned to, and each
//! station frame it stands in appends the steps of a protocol of its own,
//! pinned when the frame was admitted. A door that judges a step by the
//! packet's protocol finds nothing about a frame's step and lets the write
//! through, or finds the packet's own step of the same name and holds the
//! frame's to that. [`of_step`] is the one reader every door asks.
//!
//! A step of the packet's own protocol pays one registry read and no more.
//! Only a step that is not where that protocol puts it is looked for in
//! the packet's frame history.

use boss_core::job::{Job, Step, StepId, StepStatus};

use crate::port::JobsRepository;
use crate::registry::{
    FrameReadinessError, ProtocolReading, WorkflowError, WorkflowRegistry, WorkflowSpec,
    predicate_step_refs, read_frame_step, read_step,
};
use crate::station_frames::StationFrame;

/// The protocol a step belongs to, and the frame that admitted the step
/// when that is not the packet's own.
#[derive(Debug, Clone)]
pub struct StepProtocol {
    pub spec: WorkflowSpec,
    pub frame: Option<StationFrame>,
}

/// Why the protocol of a step cannot be read. A frame's names the frame:
/// no door falls back to the packet's protocol for it.
#[derive(Debug, thiserror::Error)]
pub enum Unreadable {
    #[error(transparent)]
    Packet(WorkflowError),
    #[error("reading the packet's station frames failed: {0}")]
    Frames(String),
    #[error("station frame {frame} is pinned to {kind}@v{version}, which is not resolvable: {why}")]
    Frame {
        frame: uuid::Uuid,
        kind: String,
        version: i32,
        why: String,
    },
}

impl Unreadable {
    /// The registry answered that it holds no such protocol, for a step no
    /// frame admitted: nothing describes the step, and nothing failed.
    pub fn is_no_protocol(&self) -> bool {
        matches!(self, Self::Packet(WorkflowError::NotFound(_)))
    }
}

impl From<Unreadable> for WorkflowError {
    /// A frame's is never `NotFound`, which a door reads as "declares
    /// nothing": the frame was admitted under it.
    fn from(why: Unreadable) -> Self {
        match why {
            Unreadable::Packet(why) => why,
            named => Self::Storage(named.to_string()),
        }
    }
}

/// The version `frame` was admitted under, retired or not.
pub async fn of_frame(
    registry: &dyn WorkflowRegistry,
    frame: &StationFrame,
) -> Result<WorkflowSpec, Unreadable> {
    let admitted = &frame.admitted;
    registry
        .get_version(&admitted.workflow_kind, admitted.workflow_version)
        .await
        .map_err(|why| Unreadable::Frame {
            frame: frame.id,
            kind: admitted.workflow_kind.clone(),
            version: admitted.workflow_version,
            why: why.to_string(),
        })
}

/// The protocol `step` belongs to: the one pinned by the frame that
/// admitted it, else the packet's. A step neither describes answers the
/// packet's, as it always did.
pub async fn of_step<R: JobsRepository + ?Sized>(
    jobs: &R,
    registry: &dyn WorkflowRegistry,
    job: &Job,
    step: &Step,
) -> Result<StepProtocol, Unreadable> {
    let own = match registry.get_version(&job.kind, job.workflow_version).await {
        Err(why) if !matches!(why, WorkflowError::NotFound(_)) => {
            return Err(Unreadable::Packet(why));
        }
        read => read,
    };
    // By its place AND its name: a packet moved to a longer version keeps
    // its frames' steps where they were, so a place alone could be both.
    let places_it = own.as_ref().is_ok_and(|spec| {
        usize::try_from(step.sort_order)
            .ok()
            .and_then(|at| spec.steps.get(at))
            .is_some_and(|placed| {
                step.spec_slug
                    .as_deref()
                    .is_none_or(|slug| slug == placed.title)
            })
    });
    if !places_it {
        let frames = jobs
            .station_frames(&job.id)
            .await
            .map_err(|why| Unreadable::Frames(why.to_string()))?;
        if let Some(frame) = frames
            .into_iter()
            .find(|frame| frame.admitted.step_ids.contains(&step.id))
        {
            return Ok(StepProtocol {
                spec: of_frame(registry, &frame).await?,
                frame: Some(frame),
            });
        }
    }
    own.map(|spec| StepProtocol { spec, frame: None })
        .map_err(Unreadable::Packet)
}

impl StepProtocol {
    /// What this protocol says about step `id`, read against the packet
    /// and its steps as stored, by the predicate the engine opens it by.
    pub fn read(
        &self,
        job: &Job,
        steps: &[Step],
        id: &StepId,
    ) -> Result<ProtocolReading, FrameReadinessError> {
        match &self.frame {
            Some(frame) => read_frame_step(job, frame, &self.spec, steps, id),
            None => Ok(read_step(
                &self.spec,
                steps,
                &job.subject,
                &job.metadata,
                id,
            )),
        }
    }

    /// The unfinished steps `ready_when` names, by name, in packet order.
    pub fn unfinished(&self, steps: &[Step], ready_when: &str) -> Vec<String> {
        let named = predicate_step_refs(ready_when);
        steps
            .iter()
            .filter(|step| {
                self.frame
                    .as_ref()
                    .is_none_or(|frame| frame.admitted.step_ids.contains(&step.id))
            })
            .filter(|step| !matches!(step.status, StepStatus::Completed | StepStatus::Skipped))
            .filter_map(|step| step.spec_slug.clone())
            .filter(|slug| named.contains(slug))
            .collect()
    }
}
