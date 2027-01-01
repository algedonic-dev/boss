//! In-memory adapter for the `JobsRepository` port.
//!
//! Used by tests and by dev/demo environments that don't need persistence.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use boss_core::job::{Job, JobId, JobStatus, Step, StepId, StepStatus};
use chrono::{DateTime, Utc};

use crate::port::{
    Admission, JobFilter, JobScope, JobsError, JobsRepository, JudgedOn, StepVersion, While,
    spent_nonce, validate_job_list_request,
};

#[derive(Default)]
pub struct InMemoryJobs {
    selection_identity: std::sync::Arc<()>,
    native_selection:
        Option<std::sync::Arc<crate::memory_selection_store::NativeMemorySelectionStore>>,
    #[cfg(feature = "test-support")]
    selection_fixture: bool,
    inner: Mutex<State>,
    recorded: Mutex<Vec<boss_core::event::Event>>,
    #[cfg(test)]
    before_step_events: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    refusals: Mutex<Vec<crate::refusals::RecordedRefusal>>,
    /// The step-plugin registry a new step's `step_plugin_version` is
    /// stamped from — this adapter's `step_plugins` table. `None` is
    /// an empty registry: no plugin serves any kind, so every step is
    /// written at the version its caller gave, exactly as the Pg
    /// adapter writes against a table with no active row (backlog
    /// 82448947).
    step_plugins: Option<std::sync::Arc<dyn crate::step_plugins::StepPluginRegistry>>,
    workflows: Option<std::sync::Arc<dyn crate::registry::WorkflowRegistry>>,
    resource_pools: std::sync::Arc<crate::pools::InMemoryPools>,
    /// Each robot's recorded `model_class`, by agent id — this adapter's
    /// `agents.model_class` column, read by a from-run bill at the claim
    /// (backlog 7750d37d). Empty is a registry where no one records a
    /// class, so every from-run bill reads the run's declared model.
    agent_classes: std::collections::BTreeMap<String, String>,
    /// The ACTIVE station rows — this adapter's `stations` table, read by
    /// every claim for its claim station's line (backlogs 5608c1a2,
    /// 30c1efe8). Empty is no tree: a pool's capacity bounds a draw by
    /// itself, and a from-run bill billing vCPU is refused
    /// `line-holds-no-host`.
    station_rows: Vec<crate::stations::StationSpec>,
}

#[derive(Default)]
struct State {
    translation_receipts:
        HashMap<(String, String, uuid::Uuid), crate::packet_translation::command::Receipt>,
    conditional_receipts:
        HashMap<(String, String, uuid::Uuid), crate::conditional_metadata::Receipt>,
    jobs: HashMap<String, Job>,
    steps: HashMap<String, Step>,
    station_receipts: HashMap<uuid::Uuid, crate::station_claim::SelectionReceipt>,
    first_records: HashMap<(String, String), crate::first_record::FirstRecord>,
    /// The in-memory mirror of `steps.became_ready_at`: the instant a
    /// step FIRST landed in `Ready`, written once and never moved by a
    /// later write — which is exactly the property the queue-age lens
    /// needs and `updated_at` cannot have (packet 2a0b034e).
    step_ready_at: HashMap<String, DateTime<Utc>>,
    /// The in-memory mirror of `steps.updated_at`: the last write
    /// instant per step. The lens's labelled lower-bound fallback for
    /// steps that never passed through `Ready`.
    step_touched_at: HashMap<String, DateTime<Utc>>,
    /// The in-memory mirror of the Pg row's `xmin`: the version each
    /// step row is at, moved by every write ([`touch_step`]) and by no
    /// read — what a judged write is held to (backlog 6ec22d71).
    step_version: HashMap<String, i64>,
    last_step_version: i64,
    /// The in-memory mirror of `jobs.created_at`: the admission
    /// instant, written once in `create_job_at` from the same `now`
    /// the Pg adapter binds into that column. `list_jobs` breaks
    /// same-day ties on it — `opened_on` is a DATE, so without a
    /// tiebreak every windowed read of a busy day returned an
    /// arbitrary subset.
    job_created_at: HashMap<String, DateTime<Utc>>,
    /// The estate as declared through `declare_estate_nodes` — empty
    /// until a test declares one, exactly as a fresh database is.
    estate: Vec<crate::port::EstateNode>,
    /// Packets whose steps read fails, set by
    /// [`InMemoryJobs::fail_steps_read`].
    unreadable_steps: BTreeSet<String>,
    /// How many times each packet's steps were read, failed reads
    /// included, for [`InMemoryJobs::steps_reads`].
    steps_reads: HashMap<String, usize>,
    /// How many of those reads asked for that packet alone, for
    /// [`InMemoryJobs::steps_reads_alone`].
    steps_reads_alone: HashMap<String, usize>,
    /// The kinds whose list waits, set by
    /// [`InMemoryJobs::hold_jobs_list`].
    held_lists: HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>,
    /// How many times a list answered with each packet's row, for
    /// [`InMemoryJobs::times_listed`].
    times_listed: HashMap<String, usize>,
    /// How many passes over the log the flow cube has made, for
    /// [`InMemoryJobs::flow_cube_passes`].
    flow_cube_passes: usize,
    /// Packets whose close write fails, set by
    /// [`InMemoryJobs::fail_job_close`].
    unclosable_jobs: BTreeSet<String>,
    /// Packets whose own row read fails, set by
    /// [`InMemoryJobs::fail_job_read`].
    unreadable_jobs: BTreeSet<String>,
    /// How many more steps reads of a packet answer before every later
    /// one fails, set by [`InMemoryJobs::fail_steps_read_after`].
    steps_reads_left: HashMap<String, usize>,
    /// How many more row reads of a packet answer before every later
    /// one fails, set by [`InMemoryJobs::fail_job_read_after`].
    job_reads_left: HashMap<String, usize>,
    /// How many times each packet's own row was read, failed reads
    /// included, for [`InMemoryJobs::job_reads`].
    job_reads: HashMap<String, usize>,
    /// Steps whose judged writes fail, and how, set by
    /// [`InMemoryJobs::fault_step_write`].
    step_write_faults: HashMap<String, StepWriteFault>,
    /// Kind/offset list reads that fail, set by
    /// [`InMemoryJobs::fail_jobs_list`].
    unreadable_job_pages: BTreeSet<(String, i64)>,
    /// Whether the queue-age read fails, set by
    /// [`InMemoryJobs::fail_queue_age`].
    unreadable_queue_age: bool,
    /// Packets the next `get_job` does not see yet, set by
    /// [`InMemoryJobs::miss_next_job_read`].
    unseen_once: BTreeSet<String>,
    /// Merges that land the moment a step is next read, set by
    /// [`InMemoryJobs::merge_after_next_read`].
    merge_after_read: HashMap<String, serde_json::Map<String, serde_json::Value>>,
    /// Changes that land just before a step's next judged write, set by
    /// [`InMemoryJobs::change_before_next_judged_write`].
    change_before_write: HashMap<String, std::collections::VecDeque<StepChange>>,
    /// Changes that land on a job row the moment it is next read, set
    /// by [`InMemoryJobs::change_job_after_next_read`].
    job_change_after_read: HashMap<String, JobChange>,
    /// Changes that land on ANOTHER job row the moment a conditional
    /// write of the key's job commits, set by
    /// [`InMemoryJobs::change_job_after_next_conditional_write`].
    job_change_after_conditional_write: HashMap<String, (String, JobChange)>,
    /// Step merges that land the moment a JOB is next read, keyed by
    /// that job, set by [`InMemoryJobs::merge_step_after_next_job_read`].
    step_merge_after_job_read:
        HashMap<String, (String, serde_json::Map<String, serde_json::Value>)>,
    /// The Workflow `(kind, version)` pairs a discard has spent — this
    /// adapter's `workflow_discarded_versions`, kept beside the jobs
    /// because admission reads it under the same lock it inserts under
    /// (backlog ce8b7d66, part 4). Written only by
    /// [`InMemoryJobs::spend_workflow_version_unless_pinned`].
    discarded_versions: std::collections::HashSet<(String, i32)>,
}

fn note_steps_read(state: &mut State, job_key: &str) -> Result<(), JobsError> {
    *state.steps_reads.entry(job_key.to_owned()).or_default() += 1;
    if state.unreadable_steps.contains(job_key) {
        return Err(JobsError::Storage(format!(
            "steps of job {job_key} unreadable (injected by fail_steps_read)"
        )));
    }
    if let Some(left) = state.steps_reads_left.get_mut(job_key) {
        if *left == 0 {
            return Err(JobsError::Storage(format!(
                "steps of job {job_key} unreadable (injected by fail_steps_read_after)"
            )));
        }
        *left -= 1;
    }
    Ok(())
}

/// How a step's judged writes fail, set by
/// [`InMemoryJobs::fault_step_write`] — the three ways the skip a
/// packet's end owes each of its open steps could not land, each of
/// which the skip only logged while its caller closed the packet anyway
/// (backlog 0887d2a9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepWriteFault {
    /// Every judged write of the step is refused with a storage error.
    Refused,
    /// Every judged write answers that another writer moved the row
    /// since it was read, and writes nothing — a row that keeps moving
    /// under every retry the writer has.
    KeepsMoving,
    /// As [`StepWriteFault::KeepsMoving`], and the re-read the writer
    /// then takes of the step fails with a storage error.
    MovedThenUnreadable,
}

/// A change another writer lands on a step row (test hook).
type StepChange = Box<dyn FnOnce(&mut Step) + Send>;
/// A change another writer lands on a job row (test hook).
type JobChange = Box<dyn FnOnce(&mut Job) + Send>;

/// The ingress deadline is read on tokio's clock, as every reader of it is
/// (f10419f9, review a0fd6902).
fn verify_memory_deadline(deadline: tokio::time::Instant) -> Result<(), JobsError> {
    if tokio::time::Instant::now() >= deadline {
        Err(JobsError::SelectionConflict(
            "selection ingress deadline expired before commit dispatch".into(),
        ))
    } else {
        Ok(())
    }
}

async fn retry_memory_owners(deadline: tokio::time::Instant) -> Result<(), JobsError> {
    let remaining = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .ok_or_else(|| {
            JobsError::SelectionConflict(
                "selection ingress deadline expired during owner acquisition".into(),
            )
        })?;
    tokio::time::sleep(remaining.min(std::time::Duration::from_millis(2))).await;
    verify_memory_deadline(deadline)
}

impl InMemoryJobs {
    pub fn with_resource_pools(
        mut self,
        pools: std::sync::Arc<crate::pools::InMemoryPools>,
    ) -> Self {
        self.resource_pools = pools;
        self
    }

    /// The `model_class` each agent id records (backlog 7750d37d).
    pub fn with_agent_classes(
        mut self,
        classes: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        self.agent_classes = classes.into_iter().collect();
        self
    }

    /// The claimant `actor` is on this adapter's agents rows, or none.
    fn claimant<'a>(&'a self, actor: &str) -> Option<crate::flow_resources::Claimant<'a>> {
        self.agent_classes
            .get_key_value(actor)
            .map(|(agent, class)| crate::flow_resources::Claimant { agent, class })
    }

    /// The active station rows a run's host draw reads (backlog 5608c1a2).
    pub fn with_station_rows(
        mut self,
        rows: impl IntoIterator<Item = crate::stations::StationSpec>,
    ) -> Self {
        self.station_rows = rows.into_iter().collect();
        self
    }

    async fn resource_protocol(
        &self,
        id: &StepId,
    ) -> Result<Option<crate::registry::WorkflowSpec>, JobsError> {
        let registry = self
            .workflows
            .as_ref()
            .or_else(|| self.native_selection.as_ref().map(|s| &s.workflows));
        let Some(registry) = registry else {
            return Ok(None);
        };
        let job = {
            let state = self
                .inner
                .lock()
                .map_err(|_| JobsError::Storage("job state unavailable".into()))?;
            let step = state
                .steps
                .get(&step_key(id))
                .ok_or(JobsError::StepNotFound(*id))?;
            state
                .jobs
                .get(&job_key(&step.job_id))
                .cloned()
                .ok_or(JobsError::NotFound(step.job_id))?
        };
        match registry.get_version(&job.kind, job.workflow_version).await {
            Ok(spec) => Ok(Some(spec)),
            Err(crate::registry::WorkflowError::NotFound(_))
                if registry
                    .list_versions(&job.kind)
                    .await
                    .map_err(|e| JobsError::Storage(e.to_string()))?
                    .is_empty() =>
            {
                Ok(None)
            }
            Err(error) => Err(JobsError::Storage(format!(
                "pinned resource protocol unavailable: {error}"
            ))),
        }
    }

    /// What a claim's bay count reads besides the state (backlog
    /// 5a571b1a): the station the claimed step's pinned `protocol`
    /// demands, its bays when `actor` operates it (this adapter's
    /// `stations` rows), and the pinned spec of every hold `actor` has on
    /// an open packet now. Read BEFORE the state lock, because the
    /// registry is async; [`take_bay_in_state`] counts under the lock
    /// the claim writes through. `None` when the claim takes no bay.
    async fn bay_count(
        &self,
        protocol: Option<&crate::registry::WorkflowSpec>,
        step_id: &StepId,
        actor: &str,
    ) -> Result<Option<BayCount>, JobsError> {
        let unavailable = || JobsError::Storage("job state unavailable".into());
        let slug = {
            let state = self.inner.lock().map_err(|_| unavailable())?;
            state
                .steps
                .get(&step_key(step_id))
                .ok_or(JobsError::StepNotFound(*step_id))?
                .spec_slug
                .clone()
        };
        let Some(station) = crate::step_executor::equipment_demanded(protocol, slug.as_deref())
        else {
            return Ok(None);
        };
        let Some(bays) = self
            .station_rows
            .iter()
            .find(|row| row.name == station)
            .and_then(|row| crate::step_executor::bays_for(row, actor))
        else {
            return Ok(None);
        };
        // A pinned protocol was read, so a registry is wired.
        let registry = self
            .workflows
            .as_ref()
            .or_else(|| self.native_selection.as_ref().map(|s| &s.workflows))
            .ok_or_else(|| JobsError::Storage("no workflow registry to count bays".into()))?;
        let keys: BTreeSet<(String, i32)> = {
            let state = self.inner.lock().map_err(|_| unavailable())?;
            state
                .steps
                .values()
                .filter_map(|hold| bay_hold(&state, hold, step_id, actor))
                .map(|(job, _)| (job.kind.clone(), job.workflow_version))
                .collect()
        };
        let mut specs = std::collections::BTreeMap::new();
        for (kind, version) in keys {
            let spec = match registry.get_version(&kind, version).await {
                Ok(spec) => Some(spec),
                Err(crate::registry::WorkflowError::NotFound(_)) => None,
                Err(error) => {
                    return Err(JobsError::Storage(format!(
                        "{kind}@{version}: {error}; {station}'s bays cannot be counted"
                    )));
                }
            };
            specs.insert((kind, version), spec);
        }
        Ok(Some(BayCount {
            station,
            bays,
            specs,
        }))
    }

    async fn feed_workflows_for_claim(
        &self,
        step_id: &StepId,
        station: Option<&str>,
    ) -> Result<crate::station_feed::FeedWorkflows, JobsError> {
        use crate::station_feed::{self, FeedWorkflows};
        let mut workflows = FeedWorkflows::default();
        let Some(constraint) = station_feed::claim_constraints(&self.station_rows, station).next()
        else {
            return Ok(workflows);
        };
        let pins: BTreeSet<_> = {
            let state = self
                .inner
                .lock()
                .map_err(|_| station_feed::unread_claim(constraint, "jobs state is unavailable"))?;
            let Some(step) = state.steps.get(&step_key(step_id)) else {
                return Err(JobsError::StepNotFound(*step_id));
            };
            let job = state
                .jobs
                .get(&job_key(&step.job_id))
                .ok_or(JobsError::NotFound(step.job_id))?;
            if !station_feed::is_new_builder_claim(job, step) {
                return Ok(workflows);
            }
            state
                .jobs
                .values()
                .filter(|job| job.status == JobStatus::Open)
                .map(|job| (job.kind.clone(), job.workflow_version))
                .collect()
        };
        let registry = self.workflows.as_ref().ok_or_else(|| {
            station_feed::unread_claim(constraint, "workflow registry is unavailable")
        })?;
        workflows.active = registry
            .list_active(None)
            .await
            .map_err(|error| station_feed::unread_claim(constraint, error))?
            .into_iter()
            .map(|row| (row.kind.clone(), row))
            .collect();
        for (kind, version) in pins {
            // A missing pin matters only for address membership. A
            // predicate match does not consult the workflow registry.
            match registry.get_version(&kind, version).await {
                Ok(row) => {
                    workflows.pinned.insert((kind, version), row);
                }
                Err(crate::registry::WorkflowError::NotFound(_)) => {}
                Err(error) => return Err(station_feed::unread_claim(constraint, error)),
            }
        }
        Ok(workflows)
    }

    /// `None` when the claim is no new builder claim; else the feed's
    /// verdict, `Some(Some(pass))` for an urgent pass the caller records
    /// on the claimed step ([`crate::station_feed::record_pass`]).
    fn admit_builder_feed_in_state(
        &self,
        state: &State,
        step: &Step,
        station: Option<&str>,
        workflows: &crate::station_feed::FeedWorkflows,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<Option<serde_json::Value>>, JobsError> {
        use crate::station_feed::{self, OpenFeedRun};
        let job = state
            .jobs
            .get(&job_key(&step.job_id))
            .ok_or(JobsError::NotFound(step.job_id))?;
        if !station_feed::is_new_builder_claim(job, step) {
            return Ok(None);
        }
        let constraints: Vec<_> =
            station_feed::claim_constraints(&self.station_rows, station).collect();
        let Some(first) = constraints.first() else {
            return Ok(Some(None));
        };
        if !state.unreadable_job_pages.is_empty() {
            return Err(station_feed::unread_claim(
                first,
                "open packet roster is unavailable",
            ));
        }
        let mut grouped = HashMap::<_, Vec<_>>::new();
        for step in state.steps.values() {
            grouped
                .entry(job_key(&step.job_id))
                .or_default()
                .push(step.clone());
        }
        let mut packets = Vec::new();
        let mut runs = Vec::new();
        for (key, job) in state
            .jobs
            .iter()
            .filter(|(_, job)| job.status == JobStatus::Open)
        {
            if state.unreadable_jobs.contains(key) || state.unreadable_steps.contains(key) {
                return Err(station_feed::unread_claim(
                    first,
                    format!("packet {} is unavailable", job.id),
                ));
            }
            let steps = grouped.remove(key).unwrap_or_default();
            if job.kind == crate::agent_budget::RUN_KIND {
                runs.push(OpenFeedRun::from_rows(job, &steps));
            }
            packets.push((job.clone(), steps));
        }
        station_feed::admit_claim(
            job,
            &constraints,
            &self.station_rows,
            &runs,
            &packets,
            workflows,
            at,
        )
        .map(Some)
    }

    async fn claim_station_native_at(
        &self,
        context: &crate::station_claim::SelectionContext,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<crate::station_claim::SelectionResult, JobsError> {
        use crate::station_claim::SelectionResult;
        let store = self
            .native_selection
            .as_ref()
            .ok_or_else(|| JobsError::Storage("native memory owners unavailable".into()))?;
        let observation = context.native_authority.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("native memory requires authenticated ingress".into())
        })?;
        if !std::sync::Arc::ptr_eq(&self.selection_identity, &observation.store_identity)
            || context.request_id != observation.request_id
            || context.station.name != observation.station_name
            || actor != observation.ingress.actor_id()
            || Some(stamp.actor()) != observation.user.ambient_actor().as_ref()
        {
            return Err(JobsError::SelectionConflict(
                "native memory constructor or authenticated request identity changed".into(),
            ));
        }
        // Current read authority is independent of fresh Update/actor owners.
        // The original record wins before a fresh owner retirement refusal.
        let read = self
            .native_selection_read(
                &observation.ingress,
                context.request_id,
                &context.station.name,
            )
            .await?
            .ok_or_else(|| JobsError::Storage("native memory read owner unavailable".into()))?;
        if let Some(original) = read.original {
            return Ok(SelectionResult::Replayed(original));
        }
        if read.user != observation.user
            || read.scope != observation.scope
            || context.scope != observation.scope
        {
            return Err(JobsError::SelectionConflict(
                "native memory read identity or scope changed".into(),
            ));
        }
        let mut owned = context.clone();
        owned.actor_observation = Some(crate::station_claim::ActorSelectionObservation {
            owner: store.agents.clone(),
            holder: actor.to_owned(),
            row: observation
                .agents
                .iter()
                .find(|row| row.id == actor || row.aliases.iter().any(|alias| alias == actor))
                .cloned(),
            requested_user: serde_json::to_value(&observation.user)
                .map_err(|error| JobsError::Storage(error.to_string()))?,
        });
        owned.definition_fence = Some(std::sync::Arc::new(
            crate::station_claim::RegistrySelectionFence {
                workflows: store.workflows.clone(),
                stations: store.stations.clone(),
                policy: std::sync::Arc::new(
                    crate::station_claim::PolicySelectionObservation::from_native(
                        store.policy.clone(),
                        observation,
                    )?,
                ),
            },
        ));
        let deadline = observation.ingress.deadline();
        let protocol =
            tokio::time::timeout_at(deadline, self.resource_protocol(&context.validated_step.id))
                .await
                .map_err(|_| {
                    JobsError::SelectionConflict(
                        "selection ingress deadline expired reading pinned resources".into(),
                    )
                })??;
        let bay = tokio::time::timeout_at(
            deadline,
            self.bay_count(protocol.as_ref(), &context.validated_step.id, actor),
        )
        .await
        .map_err(|_| {
            JobsError::SelectionConflict(
                "selection ingress deadline expired counting equipment bays".into(),
            )
        })??;
        let feed_workflows = tokio::time::timeout_at(
            deadline,
            self.feed_workflows_for_claim(
                &context.validated_step.id,
                context.claim_station_id().as_deref(),
            ),
        )
        .await
        .map_err(|_| {
            JobsError::SelectionConflict(
                "selection ingress deadline expired reading builder feed workflows".into(),
            )
        })??;
        let mut predicted = context.validated_step.clone();
        predicted.assignee_id = Some(actor.to_owned());
        if crate::calendar_hook::start_request(&predicted, actor)
            .map_err(|error| JobsError::Storage(error.to_string()))?
            .is_some()
            && store.calendar.is_none()
        {
            return Err(JobsError::Storage(
                "native memory calendar owner composition is not implemented".into(),
            ));
        }
        loop {
            match self.claim_station_native_attempt(
                &owned,
                observation,
                actor,
                displaceable,
                stamp,
                events,
                deadline,
                protocol.as_ref(),
                bay.as_ref(),
                &feed_workflows,
            ) {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => retry_memory_owners(deadline).await?,
                Err(error) => {
                    // A competitor may have created the first record while a
                    // writer was changing fresh authority. Re-read through
                    // current read owners, never a bare receipt-map bypass.
                    let read = self
                        .native_selection_read(
                            &observation.ingress,
                            context.request_id,
                            &context.station.name,
                        )
                        .await?;
                    if let Some(original) = read.and_then(|read| read.original) {
                        return Ok(SelectionResult::Replayed(original));
                    }
                    return Err(error);
                }
            }
        }
    }
    fn claim_station_native_attempt(
        &self,
        context: &crate::station_claim::SelectionContext,
        observation: &crate::station_claim::NativeAuthorityObservation,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
        deadline: tokio::time::Instant,
        protocol: Option<&crate::registry::WorkflowSpec>,
        bay: Option<&BayCount>,
        feed_workflows: &crate::station_feed::FeedWorkflows,
    ) -> Result<Option<crate::station_claim::SelectionResult>, JobsError> {
        use crate::station_claim::SelectionResult;
        verify_memory_deadline(deadline)?;
        let fence = context.definition_fence.as_ref().ok_or_else(|| {
            JobsError::Storage("native memory owner composition unavailable".into())
        })?;
        let Some(_owners) = fence.try_lock_verified(context, actor, stamp.timestamp)? else {
            return Ok(None);
        };
        let mut predicted = context.validated_step.clone();
        predicted.assignee_id = Some(actor.to_owned());
        let calendar_request = crate::station_claim::native_calendar_request(
            observation,
            &predicted,
            boss_policy_client::engine::expiry_now(),
        )?;
        let calendar_plan = match &calendar_request {
            Some((request, _)) => {
                let calendar = self
                    .native_selection
                    .as_ref()
                    .and_then(|store| store.calendar.as_ref())
                    .ok_or_else(|| {
                        JobsError::Storage("native memory calendar owner unavailable".into())
                    })?;
                match calendar.try_stage_claim(request.clone(), stamp).map_err(
                    |error| match error {
                        boss_calendar::CalendarError::Conflict { existing } => {
                            JobsError::SelectionCalendarConflict { existing }
                        }
                        other => JobsError::SelectionConflict(other.to_string()),
                    },
                )? {
                    Some(plan) => Some(plan),
                    None => return Ok(None),
                }
            }
            None => None,
        };
        let mut state = match self.inner.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(JobsError::Storage("selection state unavailable".into()));
            }
        };
        if let Some(receipt) = state.station_receipts.get(&context.request_id) {
            crate::station_claim::replay(
                receipt,
                actor,
                &context.station.name,
                context.request_id,
            )?;
            // An Empty original names no packet (design ecc45bb1 Q1).
            if !receipt.is_empty_pull() {
                receipt.require_read_scope(&context.scope)?;
            }
            return Ok(Some(SelectionResult::Replayed(receipt.clone())));
        }
        let mut owner_consumption = _owners.verify_at_commit()?;
        crate::station_claim::require_native_claim_constraints(observation, context)?;
        let at = boss_policy_client::engine::expiry_now();
        owner_consumption["step_authority"] = crate::station_claim::require_native_step_authority(
            observation,
            &context.validated_step,
            at,
        )?;
        owner_consumption["ingress"] = observation.ingress.observation();
        owner_consumption["budget_hour"] = observation.budget_hour_observation(context);
        owner_consumption["prepared_inputs"] = observation.prepared_inputs();
        owner_consumption["credential_executor"] = crate::station_claim::require_native_executor(
            observation,
            &context.validated_step,
            &context.validated_job,
        )?;
        owner_consumption["calendar"] = match (&calendar_request, &calendar_plan) {
            (Some((request, decision)), Some(plan)) => {
                serde_json::json!({"required":true, "request":request,"decision":decision,"evaluated_at":at,"consumed":plan.observation()})
            }
            _ => {
                serde_json::json!({"required":false,"reason":"stored step has no complete scheduling window"})
            }
        };
        let decision = observation.policy_decision(
            boss_policy_client::controls::UPDATE_STEP.action(),
            &boss_policy_client::controls::UPDATE_STEP.resource(),
        );
        let boss_policy_client::Decision::Allow {
            scope: update_scope,
        } = decision
        else {
            return Err(JobsError::SelectionConflict(
                "native step update authority unavailable".into(),
            ));
        };
        if !crate::policy_glue::scope_matches(
            &observation.user,
            &update_scope,
            &context.validated_job,
        ) && !crate::policy_glue::step_is_callers(
            &observation.user,
            context.validated_job.status == JobStatus::Open,
            &context.validated_step,
        ) {
            return Err(JobsError::SelectionConflict(
                "native step update is outside its actual grant scope".into(),
            ));
        }
        // No run population is counted here since backlog 3e927996: the
        // agents row's `max_concurrent_runs` bounds nothing, and a robot
        // is bounded by its `robots:<model>` pool alone (design a3c5e58a Q3).

        let mut packets = Vec::new();
        for job in state
            .jobs
            .values()
            .filter(|job| job.status == JobStatus::Open && context.scope.admits(job))
        {
            let id = job.id.to_string();
            if state.unreadable_jobs.contains(&id) || state.unreadable_steps.contains(&id) {
                return Err(JobsError::Storage(
                    "selection packet or step roster unavailable".into(),
                ));
            }
            let mut steps: Vec<_> = state
                .steps
                .values()
                .filter(|step| step.job_id == job.id)
                .cloned()
                .collect();
            steps.sort_by_key(|step| (step.sort_order, *step.id.inner().as_uuid()));
            packets.push((job.clone(), steps));
        }
        packets.sort_by_key(|(job, _)| *job.id.inner().as_uuid());
        for (key, evidence) in context.revalidated_evidence(&packets, stamp.timestamp)? {
            owner_consumption[key.as_str()] = evidence;
        }
        let mut recorded = match self.recorded.try_lock() {
            Ok(recorded) => recorded,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(JobsError::Storage("event log unavailable".into()));
            }
        };
        let (mut step, mut invalidated) = prepare_claim_in_state(
            &state,
            &context.validated_step.id,
            protocol,
            actor,
            displaceable,
            None,
            Some(context.request_id),
            stamp,
            events,
        )?;
        take_bay_in_state(&state, &context.validated_step.id, actor, bay)?;
        let before = state
            .steps
            .get(&step_key(&step.id))
            .cloned()
            .ok_or(JobsError::StepNotFound(step.id))?;
        let feed_pass = self.admit_builder_feed_in_state(
            &state,
            &before,
            context.claim_station_id().as_deref(),
            feed_workflows,
            stamp.timestamp,
        )?;
        let Some(mut pools) = self.resource_pools.try_resource_lock()? else {
            return Ok(None);
        };
        let resource = match crate::flow_resources_memory::prepare(
            &pools,
            &before,
            protocol,
            actor,
            self.claimant(actor),
            &self.station_rows,
            context.claim_station_id().as_deref(),
            state.jobs.get(&job_key(&before.job_id)),
            &|kept| kept_slot_awaited(&state, kept),
            stamp.timestamp,
        ) {
            Ok(claim) => claim,
            Err(JobsError::ResourceRefused(reason)) => {
                let (refused, facts) =
                    crate::flow_resources::refused_step(&before, &reason, stamp)?;
                let (receipt, receipt_events) = context.record_attempt_consumed(
                    actor,
                    stamp,
                    &refused,
                    owner_consumption,
                    Some(&reason),
                )?;
                _owners.verify_at_commit()?;
                crate::station_claim::require_native_step_authority(
                    observation,
                    &context.validated_step,
                    boss_policy_client::engine::expiry_now(),
                )?;
                verify_memory_deadline(deadline)?;
                state.steps.insert(step_key(&refused.id), refused.clone());
                touch_step(&mut state, step_key(&refused.id), stamp.timestamp);
                state
                    .station_receipts
                    .insert(context.request_id, receipt.clone());
                recorded.extend(facts);
                recorded.extend(receipt_events);
                return Ok(Some(SelectionResult::Refused { receipt }));
            }
            Err(error) => return Err(error),
        };
        let fresh = crate::flow_resources_memory::attach(&mut step, resource.as_ref())?;
        if let Some(pass) = feed_pass {
            crate::station_feed::record_pass(&mut step, pass);
        }
        if resource.is_some() {
            step.sign_offs = before.sign_offs.clone();
            invalidated =
                crate::events::void_stamps_if_moved(stamp, &before.shape_hash(), &mut step);
        }
        let mut resource_events = if resource.is_some() {
            crate::flow_resources::state_events(events, &step, stamp)?
        } else {
            events.to_vec()
        };
        if fresh && let Some(claim) = &resource {
            resource_events.push(crate::flow_resources::reserved_event(claim, &step, stamp));
        }
        let (receipt, event) = context.record_consumed(actor, stamp, &step, owner_consumption)?;
        _owners.verify_at_commit()?;
        crate::station_claim::require_native_executor(observation, &step, &context.validated_job)?;
        crate::station_claim::require_native_step_authority(
            observation,
            &context.validated_step,
            boss_policy_client::engine::expiry_now(),
        )?;
        let final_calendar = crate::station_claim::native_calendar_request(
            observation,
            &step,
            boss_policy_client::engine::expiry_now(),
        )?;
        if final_calendar.as_ref().map(|(request, _)| request)
            != calendar_request.as_ref().map(|(request, _)| request)
        {
            return Err(JobsError::SelectionConflict(
                "calendar plan disagrees with actual stored assignee or window".into(),
            ));
        }
        verify_memory_deadline(deadline)?;
        let calendar_event = calendar_plan
            .as_ref()
            .and_then(|plan| plan.event().cloned());
        // The applied guard retains both actual calendar writers until every
        // joined Job/receipt/event effect is in place. No fallible work follows.
        let _applied_calendar = calendar_plan.map(|plan| plan.apply());
        if let Some(claim) = &resource {
            crate::flow_resources_memory::apply(&mut pools, claim);
        }
        let key = step_key(&step.id);
        state.steps.insert(key.clone(), step.clone());
        touch_step(&mut state, key, stamp.timestamp);
        state
            .station_receipts
            .insert(context.request_id, receipt.clone());
        recorded.extend(resource_events);
        recorded.extend(invalidated);
        recorded.extend(event);
        if let Some(event) = calendar_event {
            recorded.push(event);
        }
        Ok(Some(SelectionResult::Claimed {
            step: Box::new(step),
            receipt,
        }))
    }
    #[cfg(feature = "test-support")]
    fn claim_station_fixture_at(
        &self,
        context: &crate::station_claim::SelectionContext,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
        protocol: Option<&crate::registry::WorkflowSpec>,
        bay: Option<&BayCount>,
        feed_workflows: &crate::station_feed::FeedWorkflows,
    ) -> Result<crate::station_claim::SelectionResult, JobsError> {
        use crate::station_claim::SelectionResult;
        {
            let state = self
                .inner
                .lock()
                .map_err(|_| JobsError::Storage("selection state unavailable".into()))?;
            if let Some(receipt) = state.station_receipts.get(&context.request_id) {
                crate::station_claim::replay(
                    receipt,
                    actor,
                    &context.station.name,
                    context.request_id,
                )?;
                return Ok(SelectionResult::Replayed(receipt.clone()));
            }
        }
        let fence = context
            .definition_fence
            .as_ref()
            .ok_or_else(|| JobsError::Storage("selection definition fence unavailable".into()))?;
        let _owners = match fence.lock_verified(context, actor, stamp.timestamp) {
            Ok(owners) => owners,
            Err(error) => {
                // A competitor can commit the original receipt after our
                // first lookup but before an owner retires. That durable
                // first record is replay, not a fresh acquisition.
                let state = self
                    .inner
                    .lock()
                    .map_err(|_| JobsError::Storage("selection state unavailable".into()))?;
                if let Some(receipt) = state.station_receipts.get(&context.request_id) {
                    crate::station_claim::replay(
                        receipt,
                        actor,
                        &context.station.name,
                        context.request_id,
                    )?;
                    return Ok(SelectionResult::Replayed(receipt.clone()));
                }
                return Err(error);
            }
        };
        (|| {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| JobsError::Storage("selection state unavailable".into()))?;
            if let Some(receipt) = state.station_receipts.get(&context.request_id) {
                crate::station_claim::replay(
                    receipt,
                    actor,
                    &context.station.name,
                    context.request_id,
                )?;
                return Ok(SelectionResult::Replayed(receipt.clone()));
            }
            let owner_consumption = _owners.verify_at_commit()?;
            // No run population is counted here since backlog 3e927996: the
            // agents row's `max_concurrent_runs` bounds nothing, and a robot
            // is bounded by its `robots:<model>` pool alone (design a3c5e58a Q3).

            let mut packets = Vec::new();
            for job in state
                .jobs
                .values()
                .filter(|job| job.status == JobStatus::Open && context.scope.admits(job))
            {
                let id = job.id.to_string();
                if state.unreadable_jobs.contains(&id) || state.unreadable_steps.contains(&id) {
                    return Err(JobsError::Storage(
                        "selection packet or step roster unavailable".into(),
                    ));
                }
                let steps = state
                    .steps
                    .values()
                    .filter(|step| step.job_id == job.id)
                    .cloned()
                    .collect();
                packets.push((job.clone(), steps));
            }
            context.revalidate(&packets, stamp.timestamp)?;
            let mut recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let (mut step, mut invalidated) = prepare_claim_in_state(
                &state,
                &context.validated_step.id,
                protocol,
                actor,
                displaceable,
                None,
                Some(context.request_id),
                stamp,
                events,
            )?;
            take_bay_in_state(&state, &context.validated_step.id, actor, bay)?;
            let before = state
                .steps
                .get(&step_key(&step.id))
                .cloned()
                .ok_or(JobsError::StepNotFound(step.id))?;
            let feed_pass = self.admit_builder_feed_in_state(
                &state,
                &before,
                context.claim_station_id().as_deref(),
                feed_workflows,
                stamp.timestamp,
            )?;
            let mut pools = self.resource_pools.resource_lock()?;
            let resource = match crate::flow_resources_memory::prepare(
                &pools,
                &before,
                protocol,
                actor,
                self.claimant(actor),
                &self.station_rows,
                context.claim_station_id().as_deref(),
                state.jobs.get(&job_key(&before.job_id)),
                &|kept| kept_slot_awaited(&state, kept),
                stamp.timestamp,
            ) {
                Ok(claim) => claim,
                Err(JobsError::ResourceRefused(reason)) => {
                    let (refused, facts) =
                        crate::flow_resources::refused_step(&before, &reason, stamp)?;
                    let (receipt, receipt_events) = context.record_attempt_consumed(
                        actor,
                        stamp,
                        &refused,
                        owner_consumption,
                        Some(&reason),
                    )?;
                    _owners.verify_at_commit()?;
                    state.steps.insert(step_key(&refused.id), refused.clone());
                    touch_step(&mut state, step_key(&refused.id), stamp.timestamp);
                    state
                        .station_receipts
                        .insert(context.request_id, receipt.clone());
                    recorded.extend(facts);
                    recorded.extend(receipt_events);
                    return Ok(SelectionResult::Refused { receipt });
                }
                Err(error) => return Err(error),
            };
            let fresh = crate::flow_resources_memory::attach(&mut step, resource.as_ref())?;
            if let Some(pass) = feed_pass {
                crate::station_feed::record_pass(&mut step, pass);
            }
            if resource.is_some() {
                step.sign_offs = before.sign_offs.clone();
                invalidated =
                    crate::events::void_stamps_if_moved(stamp, &before.shape_hash(), &mut step);
            }
            let mut resource_events = if resource.is_some() {
                crate::flow_resources::state_events(events, &step, stamp)?
            } else {
                events.to_vec()
            };
            if fresh && let Some(claim) = &resource {
                resource_events.push(crate::flow_resources::reserved_event(claim, &step, stamp));
            }
            let (receipt, event) =
                context.record_consumed(actor, stamp, &step, owner_consumption)?;
            _owners.verify_at_commit()?;
            if let Some(claim) = &resource {
                crate::flow_resources_memory::apply(&mut pools, claim);
            }
            let key = step_key(&step.id);
            state.steps.insert(key.clone(), step.clone());
            touch_step(&mut state, key, stamp.timestamp);
            state
                .station_receipts
                .insert(context.request_id, receipt.clone());
            recorded.extend(resource_events);
            recorded.extend(invalidated);
            recorded.extend(event);
            Ok(SelectionResult::Claimed {
                step: Box::new(step),
                receipt,
            })
        })()
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Join actual in-process writer owners. No copied HTTP response or
    /// caller-supplied User becomes authorization through this constructor.
    pub fn for_native_selection(
        store: crate::memory_selection_store::NativeMemorySelectionStore,
    ) -> Self {
        Self {
            native_selection: Some(std::sync::Arc::new(store)),
            ..Self::default()
        }
    }

    #[cfg(feature = "test-support")]
    pub fn for_selection_fixture() -> Self {
        Self {
            selection_fixture: true,
            ..Self::default()
        }
    }

    fn is_selection_fixture(&self) -> bool {
        #[cfg(feature = "test-support")]
        {
            self.selection_fixture
        }
        #[cfg(not(feature = "test-support"))]
        {
            false
        }
    }

    /// Stamp new steps from `registry`, as the Pg adapter stamps from
    /// the `step_plugins` table in its own database — pass the same
    /// registry the test publishes through.
    pub fn with_step_plugins(
        mut self,
        registry: std::sync::Arc<dyn crate::step_plugins::StepPluginRegistry>,
    ) -> Self {
        self.step_plugins = Some(registry);
        self
    }

    /// Use the append-only registry at the persistence boundary for first
    /// immutable/guarded bindings, rather than trusting an HTTP pre-read.
    pub fn with_workflows(
        mut self,
        registry: std::sync::Arc<dyn crate::registry::WorkflowRegistry>,
    ) -> Self {
        self.workflows = Some(registry);
        self
    }

    async fn metadata_declaration(
        &self,
        id: &JobId,
    ) -> Result<Option<(String, i32, serde_json::Value)>, JobsError> {
        let Some(registry) = self.workflows.as_ref() else {
            return Ok(None);
        };
        let job = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("job state unavailable".into()))?
            .jobs
            .get(&job_key(id))
            .cloned()
            .ok_or(JobsError::NotFound(*id))?;
        let spec = registry
            .get_version(&job.kind, job.workflow_version)
            .await
            .map_err(|error| {
                let why = format!("pinned metadata declaration unavailable: {error}");
                // A read that failed judged nothing, as in the Pg adapter.
                match error {
                    crate::registry::WorkflowError::Storage(_) => JobsError::Storage(why),
                    _ => JobsError::ImmutableMetadata(why),
                }
            })?;
        if !spec.status.was_published() {
            return Err(JobsError::ImmutableMetadata(
                "unpublished workflow cannot authorize metadata binding".into(),
            ));
        }
        Ok(Some((job.kind, job.workflow_version, spec.metadata_schema)))
    }

    /// The packets pinned to `(kind, version)`, counted and spending
    /// nothing — what a reject asks (backlog 50ded63d). Called under
    /// the registry's rows hold, as the discard's spend is. `None` is a
    /// poisoned store, which the caller refuses rather than reads as 0.
    pub(crate) fn workflow_version_pins(
        &self,
        kind: &str,
        version: i32,
    ) -> Option<crate::port::PinnedJobs> {
        let state = self.inner.lock().ok()?;
        Some(pinned_to_workflow_locked(&state, kind, version))
    }

    /// The discard's half of the admission/discard ordering (backlog
    /// ce8b7d66, part 4), called by `InMemoryWorkflows::discard_draft`
    /// while it holds its own rows: under THIS store's lock, count the
    /// packets pinned to `(kind, version)` and, when there are none,
    /// spend the pair, so every later admission onto it is refused
    /// `VersionDiscarded`. One lock covers the count, the spend and
    /// every admission's check-and-insert, so an admission is either
    /// counted here or refused — the ordering the Pg adapter gets from
    /// `FOR UPDATE` against `FOR KEY SHARE` on the workflows row.
    pub(crate) fn spend_workflow_version_unless_pinned(
        &self,
        kind: &str,
        version: i32,
    ) -> crate::port::PinnedJobs {
        let mut state = self.inner.lock().expect("poisoned");
        let pinned = pinned_to_workflow_locked(&state, kind, version);
        if pinned.count == 0 {
            state.discarded_versions.insert((kind.to_string(), version));
        }
        pinned
    }

    /// Events the outbox paths recorded — test visibility (the
    /// in-memory analogue of the Pg adapter's in-tx recording).
    pub fn recorded_events(&self) -> Vec<boss_core::event::Event> {
        self.recorded.lock().map(|v| v.clone()).unwrap_or_default()
    }

    /// Store `receipt` as the original for `request_id`, as a writer
    /// the store does not have yet would. It exists so a reader ships
    /// before its writer (builder rule 21.4): the station records no
    /// Empty pull yet, and the receipt door must already serve one
    /// (design ecc45bb1 Q1, item 2ae53ee2).
    pub fn plant_station_receipt(
        &self,
        request_id: uuid::Uuid,
        receipt: crate::station_claim::SelectionReceipt,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state.station_receipts.insert(request_id, receipt);
        }
    }

    /// Make every later `list_steps` of this packet fail with a
    /// storage error — the in-memory stand-in for a steps read the
    /// database could not answer. It exists so a reader's handling of
    /// that failure is testable: until 2026-09-23 the station queue and
    /// load answered it with `unwrap_or_default()`, which read as "this
    /// packet has no steps" and dropped it from every station whose
    /// predicate reads step state (backlog c11e9d3c).
    pub fn fail_steps_read(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_steps.insert(job_key(job_id));
        }
    }

    /// How many times this packet's steps have been read, failed reads
    /// included. It exists so a reader that must NOT read steps is
    /// testable: a cut page of open runs reads as unread whether or not
    /// its steps were fetched first, so only the count tells a reader
    /// that discards the page before reading it from one that reads
    /// every run's steps and then discards them (backlog 1927aca5).
    pub fn steps_reads(&self, job_id: &JobId) -> usize {
        self.inner
            .lock()
            .map(|state| {
                state
                    .steps_reads
                    .get(&job_key(job_id))
                    .copied()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    /// How many of [`Self::steps_reads`] asked for this packet alone,
    /// through [`JobsRepository::list_steps`], and not among others. Each
    /// is a database statement of its own on the live adapter: one map
    /// read sent 1,679 (backlog aad6c5db).
    pub fn steps_reads_alone(&self, job_id: &JobId) -> usize {
        let state = self.inner.lock().expect("poisoned");
        let alone = state.steps_reads_alone.get(&job_key(job_id));
        alone.copied().unwrap_or(0)
    }

    /// Make every list that names `kind` wait until the answer is
    /// dropped: the stand-in for one slow statement, so whether other
    /// reads go on beside it is testable (backlog aad6c5db).
    pub fn hold_jobs_list(&self, kind: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mut state = self.inner.lock().expect("poisoned");
        let held = state.held_lists.entry(kind.into()).or_default().clone();
        held.try_lock_owned()
            .expect("this kind's list is already held")
    }

    /// How many times [`JobsRepository::list_jobs`] answered with this
    /// packet's row. It exists so a reader that fetches rows to drop them
    /// is testable: its answer is the same either way, and only the count
    /// tells it from one that asks for what it keeps (backlog aad6c5db).
    pub fn times_listed(&self, job_id: &JobId) -> usize {
        self.inner
            .lock()
            .map(|state| {
                state
                    .times_listed
                    .get(&job_key(job_id))
                    .copied()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    /// How many passes over the log the step-events flow cube has made —
    /// one per statement the Pg adapter would run. It exists so a
    /// reader's FREQUENCY is testable (backlog 29f7e897): since item
    /// ab09f1af's car 2 it pins that the IT map never reads the cube.
    pub fn flow_cube_passes(&self) -> usize {
        self.inner
            .lock()
            .map(|state| state.flow_cube_passes)
            .unwrap_or(0)
    }

    /// Restore step reads after an injected temporary storage failure.
    /// A retry test must recover the same store, not build a fresh one.
    pub fn restore_steps_read(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_steps.remove(&job_key(job_id));
            state.steps_reads_left.remove(&job_key(job_id));
        }
    }

    /// Let the next `reads` steps reads of this packet answer, and fail
    /// every one after them with a storage error until
    /// [`InMemoryJobs::restore_steps_read`]. The counted twin of
    /// [`InMemoryJobs::fail_steps_read`], which fails the FIRST read: a
    /// step write reads its packet's steps several times — the readiness
    /// pass first, then the declared-terminal close, then the catch-all
    /// — so only a counted failure reaches a read behind the first, and
    /// the terminal close's read answered a failure by closing the
    /// packet with its open steps left open (backlog 140e7984).
    pub fn fail_steps_read_after(&self, job_id: &JobId, reads: usize) {
        if let Ok(mut state) = self.inner.lock() {
            state.steps_reads_left.insert(job_key(job_id), reads);
        }
    }

    /// Let the next `reads` row reads of this packet answer, and fail
    /// every one after them with a storage error until
    /// [`InMemoryJobs::restore_job_read`]. The counted twin of
    /// [`InMemoryJobs::fail_job_read`], for the same reason as
    /// [`InMemoryJobs::fail_steps_read_after`]: the settle's catch-all
    /// reads the packet after the step write has read it already, and
    /// read a failure there as "nothing to close" (backlog 140e7984).
    pub fn fail_job_read_after(&self, job_id: &JobId, reads: usize) {
        if let Ok(mut state) = self.inner.lock() {
            state.job_reads_left.insert(job_key(job_id), reads);
        }
    }

    /// Restore row reads after [`InMemoryJobs::fail_job_read`] or
    /// [`InMemoryJobs::fail_job_read_after`], so a test can send the
    /// retry a failed read's 500 asks for against the same store.
    pub fn restore_job_read(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_jobs.remove(&job_key(job_id));
            state.job_reads_left.remove(&job_key(job_id));
        }
    }

    /// Make every later judged write of this STEP fail as `fault` says,
    /// until [`InMemoryJobs::restore_step_write`]. Judged writes are the
    /// version-checked ones (`update_step_if_unchanged_at`) — the write
    /// a packet's end skips each open step through — so a test can fail
    /// one step's skip while every other write lands: the terminal close
    /// and the job door's end each logged a skip that did not land and
    /// closed the packet around the step anyway (backlog 0887d2a9).
    pub fn fault_step_write(&self, step_id: &StepId, fault: StepWriteFault) {
        if let Ok(mut state) = self.inner.lock() {
            state.step_write_faults.insert(step_key(step_id), fault);
        }
    }

    /// Restore a step's writes after [`InMemoryJobs::fault_step_write`],
    /// so a test can send the retry a refused skip's 500 asks for
    /// against the same store.
    pub fn restore_step_write(&self, step_id: &StepId) {
        if let Ok(mut state) = self.inner.lock() {
            state.step_write_faults.remove(&step_key(step_id));
        }
    }

    /// How many times this packet's own row has been read, failed reads
    /// included — what a sweep over [`InMemoryJobs::fail_job_read_after`]
    /// counts its positions from.
    pub fn job_reads(&self, job_id: &JobId) -> usize {
        self.inner
            .lock()
            .map(|state| state.job_reads.get(&job_key(job_id)).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    /// Make every later `close_job_at` of this packet fail with a
    /// storage error, so a closer's handling of a close it could not
    /// write is testable: until backlog 29a7ea09 the catch-all close
    /// discarded that error with `let _ =` and answered 204, leaving a
    /// packet whose every step was terminal open with nobody told.
    pub fn fail_job_close(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unclosable_jobs.insert(job_key(job_id));
        }
    }

    /// Restore closes after [`InMemoryJobs::fail_job_close`], so a test
    /// can send the retry a failed close's 500 asks for against the same
    /// store (backlog 657c9200).
    pub fn restore_job_close(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unclosable_jobs.remove(&job_key(job_id));
        }
    }

    /// Make every later `get_job` of this packet fail with a storage
    /// error, so a handler's answer to a packet it could not read is
    /// testable: the step PUT read it with `.ok().flatten()`, so a
    /// failed read became "no packet", the protocol gate read no
    /// protocol, and the step was judged as if it had none (backlog
    /// 5186c5e1).
    pub fn fail_job_read(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_jobs.insert(job_key(job_id));
        }
    }

    /// Fail a named kind's list page with a storage error, whether the
    /// read asks for that kind alone or among a set. A later
    /// page can fail after a reader has already received rows; the
    /// yard must refuse that partial cross-reference (d59c4a37).
    pub fn fail_jobs_list(&self, kind: &str, offset: i64) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_job_pages.insert((kind.into(), offset));
        }
    }

    /// Make every later `queue_age` read fail with a storage error, so a
    /// reader's answer to onsets it could not read is testable: the map
    /// read it with `.ok()`, so a failed read told every standing step
    /// its ready instant was not on the record — blaming the record for
    /// a read that failed (backlog 35d29890).
    pub fn fail_queue_age(&self) {
        if let Ok(mut state) = self.inner.lock() {
            state.unreadable_queue_age = true;
        }
    }

    /// Make the NEXT `get_job` of this packet answer `None` although it
    /// exists — the read a writer took a moment before another writer's
    /// admission of the same id committed. The in-memory stand-in for
    /// two first admissions both passing the create handler's
    /// existence check (backlog 9d2af748): the one that reaches the
    /// adapter second must write nothing. One-shot.
    pub fn miss_next_job_read(&self, job_id: &JobId) {
        if let Ok(mut state) = self.inner.lock() {
            state.unseen_once.insert(job_key(job_id));
        }
    }

    /// Let another writer change this job row — through `change` — straight
    /// AFTER its next `get_job` answers: the reader gets the row as it
    /// stood, and the row moves under it. The job-row twin of
    /// [`Self::merge_after_next_read`]: the stand-in for a step-driven
    /// close committing between the job PUT's read and its write (backlog
    /// 29a7ea09). One-shot.
    pub fn change_job_after_next_read(
        &self,
        job_id: &JobId,
        change: impl FnOnce(&mut Job) + Send + 'static,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state
                .job_change_after_read
                .insert(job_key(job_id), Box::new(change));
        }
    }

    /// Let another writer change `other` straight AFTER the next
    /// conditional metadata write of `written` commits: the stand-in for a
    /// train that records its consist between a car stop's write and the
    /// door's second read of the trains (backlog 0c35b081). One-shot.
    pub fn change_job_after_next_conditional_write(
        &self,
        written: &JobId,
        other: &JobId,
        change: impl FnOnce(&mut Job) + Send + 'static,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state
                .job_change_after_conditional_write
                .insert(job_key(written), (job_key(other), Box::new(change)));
        }
    }

    /// Land `patch` on step `step_id`'s metadata (null removes) straight
    /// AFTER the next `get_job` of `job_id` answers, after any
    /// [`Self::change_job_after_next_read`] of that job: one other writer's
    /// two ordered writes, a review verdict on its run and then its mark
    /// on the car's review step, both committing between a step release's
    /// read of that run and its own write (backlog d13c6642, review
    /// b10a6b8c F1). Moves the step's version as the merge door does.
    /// One-shot.
    pub fn merge_step_after_next_job_read(
        &self,
        job_id: &JobId,
        step_id: &StepId,
        patch: serde_json::Map<String, serde_json::Value>,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state
                .step_merge_after_job_read
                .insert(job_key(job_id), (step_key(step_id), patch));
        }
    }

    /// Land `patch` on this step's metadata (null removes, as the merge
    /// door does) straight AFTER its next `get_step` answers — the
    /// reader gets the row as it stood, and the row moves under it. The
    /// in-memory stand-in for a merge committing between a
    /// read-modify-write handler's read and its write, which is how
    /// run 6b6fe011 lost `prompt_bytes` on 2026-09-25 while both writes
    /// answered 204 (backlog e381689d). One-shot.
    pub fn merge_after_next_read(
        &self,
        step_id: &StepId,
        patch: serde_json::Map<String, serde_json::Value>,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state.merge_after_read.insert(step_key(step_id), patch);
        }
    }

    /// Let another writer change this step — ANY column, through `change`
    /// — just before the next judged write of it
    /// (`update_step_if_unchanged_at`) is judged: the row moves between
    /// that writer's read and its write, whichever read it was. The
    /// stand-in for a claim, an assignment or a completion committing
    /// inside a read-modify-write's window without touching metadata,
    /// which a metadata-only compare let through (backlog 6ec22d71).
    /// Unlike [`Self::merge_after_next_read`] it does not care which
    /// read the writer took, so it reaches the re-evaluator and the
    /// terminal close, whose reads are list reads. One-shot.
    pub fn change_before_next_judged_write(
        &self,
        step_id: &StepId,
        change: impl FnOnce(&mut Step) + Send + 'static,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            state
                .change_before_write
                .insert(step_key(step_id), [Box::new(change) as StepChange].into());
        }
    }

    /// A bounded sequence of real competing row writes, each interrupted
    /// before its own settle. Unlike a synthetic `StepChanged`, every
    /// refusal comes from the adapter's actual version comparison.
    pub fn changes_before_judged_writes(&self, step_id: &StepId, changes: Vec<StepChange>) {
        if let Ok(mut state) = self.inner.lock() {
            state
                .change_before_write
                .insert(step_key(step_id), changes.into());
        }
    }

    /// The one whole-row step write behind both `update_step_at` (`read`
    /// = `None`) and `update_step_if_unchanged_at` — the Pg adapter's
    /// `write_step`, judged under this adapter's lock as that one judges
    /// under its row lock (backlogs e381689d, 6ec22d71). `held` is
    /// what else must still read so, judged under the same lock.
    fn write_step(
        &self,
        step: &Step,
        read: Option<StepVersion>,
        held: Option<While<'_>>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
        protocol: Option<&crate::registry::WorkflowSpec>,
    ) -> Result<(), JobsError> {
        let mut state = self.inner.lock().expect("poisoned");
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        let key = step_key(&step.id);
        if read.is_some()
            && let Some(fault) = state.step_write_faults.get(&key)
        {
            return Err(match fault {
                StepWriteFault::Refused => JobsError::Storage(format!(
                    "step {} unwritable (injected by fault_step_write)",
                    step.id
                )),
                StepWriteFault::KeepsMoving | StepWriteFault::MovedThenUnreadable => {
                    JobsError::StepChanged { id: step.id }
                }
            });
        }
        if read.is_some()
            && let Some(change) = state
                .change_before_write
                .get_mut(&key)
                .and_then(|changes| changes.pop_front())
            && let Some(row) = state.steps.get_mut(&key)
        {
            // Another writer's write: it moves the version as any does.
            change(row);
            bump_version(&mut state, &key);
        }
        let Some(existing) = state.steps.get(&key) else {
            return Err(JobsError::StepNotFound(step.id));
        };
        if let Some(protocol) = protocol {
            let job = state
                .jobs
                .get(&job_key(&existing.job_id))
                .ok_or(JobsError::NotFound(existing.job_id))?;
            if job.kind != protocol.kind || job.workflow_version != protocol.version {
                return Err(JobsError::JobChanged { id: job.id });
            }
            if existing.status != StepStatus::Active
                && step.status == StepStatus::Active
                && protocol
                    .steps
                    .iter()
                    .find(|spec| Some(spec.title.as_str()) == existing.spec_slug.as_deref())
                    .and_then(|spec| spec.resources.as_ref())
                    .is_some_and(|bill| {
                        bill.pools().iter().any(|(_, quantity)| {
                            quantity.amount().is_ok_and(|amount| !amount.is_zero())
                        })
                    })
            {
                return Err(JobsError::ResourceRefused(crate::flow_resources::Refusal {
                    pool: "acquisition".into(),
                    reason: "claim-door-required".into(),
                    observed: Vec::new(),
                    kept: None,
                }));
            }
        }
        if !matches!(existing.status, StepStatus::Completed | StepStatus::Skipped)
            && matches!(step.status, StepStatus::Completed | StepStatus::Skipped)
        {
            let job = state
                .jobs
                .get(&job_key(&existing.job_id))
                .ok_or(JobsError::NotFound(existing.job_id))?;
            if let Err(refused) = crate::recovery_hold::admit_completion(&job.metadata, now) {
                let steps: Vec<_> = state
                    .steps
                    .values()
                    .filter(|other| other.job_id == existing.job_id)
                    .cloned()
                    .collect();
                if !crate::recovery_hold::routes_to_open_work(protocol, existing, step, &steps) {
                    return Err(refused);
                }
            }
        }
        if read.is_some() {
            crate::qualified_slice::preserve(&existing.metadata, &step.metadata)?;
        }
        crate::first_record::preserve(
            state
                .first_records
                .iter()
                .filter(|((id, _), _)| id == &key)
                .map(|(_, record)| record),
            &step.metadata,
        )?;
        if let Some(read) = read {
            if version_of(&state, &key) != read {
                return Err(JobsError::StepChanged { id: step.id });
            }
            if matches!(existing.status, StepStatus::Completed | StepStatus::Skipped)
                && crate::port::terminal_write_moves_frozen(existing, step)
            {
                return Err(JobsError::TerminalStep {
                    id: step.id,
                    status: format!("{:?}", existing.status).to_lowercase(),
                });
            }
        }
        // THE WATCHED STEP, UNDER THE SAME LOCK (backlog 130ecb26).
        if let Some(While::Open(open)) = held {
            let watched = state
                .steps
                .get(&step_key(open))
                .filter(|s| s.job_id == existing.job_id)
                .map(|s| s.status);
            crate::while_open::judge(*open, watched)?;
        }
        // The packet keys judged, under the same lock (backlog 4d416279).
        if let Some(While::PacketReads(expect)) = held {
            let packet = state
                .jobs
                .get(&job_key(&existing.job_id))
                .ok_or(JobsError::NotFound(existing.job_id))?;
            if !crate::step_metadata_write::metadata_still_reads(&packet.metadata, expect) {
                return Err(JobsError::JobChanged { id: packet.id });
            }
        }
        // The record copied from, as the Pg adapter reads it again.
        if let Some(While::Judged(judged)) = held {
            let versions = state
                .steps
                .iter()
                .filter(|(_, other)| other.job_id == existing.job_id)
                .map(|(key, other)| (other.id, version_of(&state, key)))
                .collect();
            let packet = state.jobs.get(&job_key(&existing.job_id));
            judged.stands(&step.id, packet, &versions)?;
            crate::port::admit_copy(events, &existing.metadata)?;
        }
        // Mirror the SQL adapter: the generic update never writes the
        // stamp fields — stamps are append-only via append_sign_off,
        // requirements are set at materialization —
        // and terminal statuses are immutable at the row, so a write
        // merged against a stale pre-completion fetch cannot demote.
        let mut next = step.clone();
        next.sign_offs = existing.sign_offs.clone();
        // ...except a VOID, which the write carries onto the row's own
        // stamps (design 87329a13): the PUT that moves a step's shape
        // kills its live stamps on its copy, and the row must record
        // that. `apply_voids` only lands a void, never lifts one, adds
        // or drops a stamp — the Pg adapter's `write_step`, as Rust. A
        // terminal row keeps what it completed with.
        if !matches!(existing.status, StepStatus::Completed | StepStatus::Skipped) {
            next.apply_voids(&step.sign_offs);
        }
        next.sign_offs_required = existing.sign_offs_required.clone();
        // The SQL UPDATE never names `spec_slug`, and writes `fields`
        // on a live row while freezing them on a terminal one (a07cfddd).
        // This adapter did the opposite of both — stored the slug,
        // froze the fields everywhere — so the two answered one write
        // two ways (backlog b433bdf3). Now it says what the SQL says.
        next.spec_slug = existing.spec_slug.clone();
        // Nor does it name `assurance_required` or `step_plugin_version`:
        // this adapter stored a body's, so `null` lowered a Presence
        // step here while Pg kept it (backlog 36352452). A re-pin writes
        // both through its own statement, never through this one.
        next.assurance_required = existing.assurance_required;
        next.step_plugin_version = existing.step_plugin_version;
        if matches!(existing.status, StepStatus::Completed | StepStatus::Skipped) {
            next.fields = existing.fields.clone();
            next.status = existing.status;
            next.completed_on = existing.completed_on;
            next.completed_by = existing.completed_by.clone();
            next.completed_at = existing.completed_at;
            next.metadata = existing.metadata.clone();
            // What was completed stays what was completed — the Pg
            // UPDATE's CASE on the same three (backlog 42e7c6b9).
            next.title = existing.title.clone();
            next.assignee_id = existing.assignee_id.clone();
            next.notes = existing.notes.clone();
            next.embedded_job = existing.embedded_job;
        }
        let mut pools = self.resource_pools.resource_lock()?;
        let release =
            crate::flow_resources_memory::exit_plan(&pools, existing, &next, events, false)?;
        // The ready stamp is written once, at the write that lands the
        // step in Ready, and no later write moves it — the COALESCE in
        // the Pg adapter's UPDATE.
        if next.status == StepStatus::Ready {
            state.step_ready_at.entry(key.clone()).or_insert(now);
        }
        touch_step(&mut state, key.clone(), now);
        state.steps.insert(key, next);
        if let Some((claim, _, obligations)) = &release {
            crate::flow_resources_memory::release(&mut pools, claim, obligations);
        }
        #[cfg(test)]
        if let Some(pause) = self.before_step_events.lock().unwrap().take() {
            pause();
        }
        recorded.extend_from_slice(events);
        if let Some((_, event, _)) = release {
            recorded.push(event);
        }
        Ok(())
    }

    /// `step` as this adapter will write it: a `step_plugin_version`
    /// of 0 takes the active plugin version for its kind, 0 again when
    /// nothing serves the kind, and a non-zero one is kept — the rule
    /// the Pg adapter's `active_plugin_version` lookup applies inside
    /// its step INSERT. Resolved before the state lock, which an await
    /// must not hold.
    async fn stamp_plugin_version(&self, step: &Step) -> Result<Step, JobsError> {
        let mut stamped = step.clone();
        let Some(registry) = self.step_plugins.as_ref() else {
            return Ok(stamped);
        };
        if stamped.step_plugin_version != 0 {
            return Ok(stamped);
        }
        match registry.get_active(&step.kind).await {
            Ok(active) => stamped.step_plugin_version = active.version,
            Err(crate::step_plugins::StepPluginError::NotFound(_)) => {}
            Err(e) => return Err(JobsError::Storage(e.to_string())),
        }
        Ok(stamped)
    }

    fn record_all(&self, events: &[boss_core::event::Event]) {
        if let Ok(mut v) = self.recorded.lock() {
            v.extend_from_slice(events);
        }
    }

    /// Everything admission judges and stamps before its lock: the
    /// pinned protocol's metadata declaration, the first-write keys no
    /// body may carry, the step/event pairing, and each step's plugin
    /// version. Shared by plain admission and guarded admission, so a
    /// guarded child is refused exactly where a plain one would be.
    async fn prepare_admission(
        &self,
        job: &Job,
        steps: &[Step],
        step_events: &[boss_core::event::Event],
    ) -> Result<Vec<Step>, JobsError> {
        crate::block::preserve_deferral(&serde_json::Value::Null, &job.metadata)
            .map_err(JobsError::ImmutableMetadata)?;
        if let Some(registry) = self.workflows.as_ref() {
            let spec = registry
                .get_version(&job.kind, job.workflow_version)
                .await
                .map_err(|error| {
                    JobsError::ImmutableMetadata(format!(
                        "pinned admission declaration unavailable: {error}"
                    ))
                })?;
            crate::metadata_immutability::validate_protocol(
                &spec.metadata_schema,
                &serde_json::json!({}),
                &job.metadata,
                None,
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        if [
            crate::metadata_immutability::KEY,
            crate::metadata_immutability::GUARDED_KEY,
        ]
        .iter()
        .any(|key| job.metadata.get(key).is_some())
        {
            return Err(JobsError::ImmutableMetadata(
                "first-write bindings are created only by the conditional metadata door".into(),
            ));
        }
        // Same refusal as the Pg adapter, before the lock: nothing is
        // written for a graph whose events do not pair with its rows.
        if steps.len() != step_events.len() {
            return Err(JobsError::Storage(format!(
                "create_job_with_steps_at: {} step(s) but {} step event(s) — one \
                 STEP_CREATED per step, index-aligned",
                steps.len(),
                step_events.len()
            )));
        }
        let mut stamped = Vec::with_capacity(steps.len());
        for step in steps {
            stamped.push(self.stamp_plugin_version(step).await?);
        }
        Ok(stamped)
    }
}

/// The admission write under the adapter's one lock. One lock held
/// across the job AND every step is this adapter's one transaction: a
/// reader sees the whole graph or none of it, as the Pg commit
/// guarantees (backlog f2ba226e). Mirror the Pg replay guard per row: an
/// existing id is a no-op that records nothing — and keeps its original
/// admission instant. The events to record are appended to `recorded`.
fn admit_locked(
    state: &mut State,
    job: &Job,
    stamped: &[Step],
    now: DateTime<Utc>,
    job_events: &[boss_core::event::Event],
    step_events: &[boss_core::event::Event],
    recorded: &mut Vec<boss_core::event::Event>,
) -> Result<Admission, JobsError> {
    // A NUMBER A DISCARD SPENT ADMITS NO PACKET (backlog ce8b7d66, part
    // 4), judged under the lock the insert below takes and the discard's
    // spend took — the Pg adapter's `FOR KEY SHARE` on the row, in
    // memory.
    if state
        .discarded_versions
        .contains(&(job.kind.clone(), job.workflow_version))
    {
        return Err(JobsError::VersionDiscarded {
            kind: job.kind.clone(),
            version: job.workflow_version,
        });
    }
    let key = job_key(&job.id);
    // The job row decides for the whole graph BEFORE new birth checks:
    // an existing id takes no step or event and keeps its old instant.
    if state.jobs.contains_key(&key) {
        return Ok(Admission::AlreadyAdmitted);
    }
    if let Some((branch, head)) = crate::gate_admission::request(job) {
        use crate::gate_admission::{KIND, VERDICT_SLUG, VERDICT_TITLE, occupies};
        let open = state
            .jobs
            .values()
            .filter(|j| {
                j.kind == KIND && j.status == JobStatus::Open && j.partition == job.partition
            })
            .filter(|j| {
                j.metadata.get("branch").and_then(serde_json::Value::as_str) == Some(branch)
            })
            .filter(|j| {
                let verdict = state
                    .steps
                    .values()
                    .filter(|s| s.job_id == j.id)
                    .filter(|s| {
                        s.spec_slug.as_deref() == Some(VERDICT_SLUG) || s.title == VERDICT_TITLE
                    })
                    .min_by_key(|s| {
                        (
                            s.spec_slug.as_deref() != Some(VERDICT_SLUG),
                            s.sort_order,
                            s.id.to_string(),
                        )
                    })
                    .map(|s| {
                        (
                            &s.metadata,
                            matches!(s.status, StepStatus::Completed | StepStatus::Skipped),
                        )
                    });
                occupies(&j.metadata, verdict, branch, head)
            })
            .min_by_key(|j| (j.opened_at, j.id.to_string()));
        if let Some(open) = open {
            return Err(JobsError::GateRunAlreadyOpen(open.id));
        }
    }
    let (admitted, events) =
        crate::port::admission_birth(job, stamped, now, job_events, step_events)?;
    link_run_locked(state, &admitted.kind, None, &admitted.metadata)?;
    // Both birth normalization and the complete qualification check
    // precede the envelope: a refused row must not leave a partial graph.
    for step in stamped {
        if !state.steps.contains_key(&step_key(&step.id)) {
            crate::qualified_slice::admit_creation(&step.metadata)?;
        }
    }
    state.jobs.insert(key.clone(), admitted);
    state.job_created_at.insert(key, now);
    recorded.extend(events);
    for (step, event) in stamped.iter().zip(step_events) {
        if insert_step_locked(state, step, now)? {
            recorded.push(event.clone());
        }
    }
    Ok(Admission::Admitted)
}

/// The Pg adapter's link judgement, under the state lock every write here
/// already holds: a car or gate-run that comes to name a run ended on an
/// accepted evidence receipt is refused (backlog dd49f300).
fn link_run_locked(
    state: &State,
    packet_kind: &str,
    before: Option<&serde_json::Value>,
    after: &serde_json::Value,
) -> Result<(), JobsError> {
    use crate::agent_runs::{EDGE_KEY, evidence_only};

    let link = after.get(EDGE_KEY);
    let stood = before.and_then(|metadata| metadata.get(EDGE_KEY));
    let Some(run) = evidence_only::linked_run(link) else {
        return Ok(());
    };
    if state
        .jobs
        .get(&job_key(&run))
        .is_some_and(|run| run.kind == crate::agent_budget::RUN_KIND)
    {
        evidence_only::admit_delivery_link(packet_kind, stood, link, state.steps.values())
            .map_err(Box::new)?;
    }
    Ok(())
}

/// The decided `due` step written over its row, as one step write.
fn write_due_locked(state: &mut State, due: &Step, now: DateTime<Utc>) {
    let key = step_key(&due.id);
    state.steps.insert(key.clone(), due.clone());
    touch_step(state, key, now);
}

/// Steps in id order — the order the Pg adapter reads and locks them in.
fn sorted_steps(steps: impl Iterator<Item = Step>) -> Vec<Step> {
    let mut steps: Vec<Step> = steps.collect();
    steps.sort_by_key(|s| *s.id.inner().as_uuid());
    steps
}

fn job_key(id: &JobId) -> String {
    id.to_string()
}

fn step_key(id: &StepId) -> String {
    id.to_string()
}

/// Every write to a step row lands here: the `updated_at` mirror, and
/// the version the Pg adapter's `xmin` is — moved by every write,
/// whatever column it touched (backlog 6ec22d71).
fn touch_step(state: &mut State, key: String, now: DateTime<Utc>) {
    bump_version(state, &key);
    state.step_touched_at.insert(key, now);
}

/// A fresh version for this row from one counter, so a version is never
/// reused — the `xmin` of a transaction that has already committed.
fn bump_version(state: &mut State, key: &str) {
    state.last_step_version += 1;
    let next = state.last_step_version;
    state.step_version.insert(key.to_string(), next);
}

/// The packets whose recorded state once named `run`, or `None` when the
/// log cannot show that a zero is one — the Pg adapter's builder history.
fn builder_history_in(
    events: &[boss_core::event::Event],
    kind: &str,
    run: &JobId,
    partition: boss_core::partition::Partition,
) -> Option<i64> {
    let run = serde_json::json!(run);
    let ids: HashSet<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                crate::events::JOB_CREATED | crate::events::JOB_UPDATED
            ) && event.payload["kind"].as_str() == Some(kind)
                && event.payload["metadata"][crate::agent_runs::EDGE_KEY] == run
                && boss_core::partition::Partition::from_event_payload(&event.payload) == partition
        })
        .filter_map(|event| event.payload["id"].as_str())
        .collect();
    if ids.is_empty()
        && (partition == boss_core::partition::Partition::Simulated
            || !events.iter().any(|event| {
                event.kind == crate::events::JOB_CREATED && event.payload["id"] == run
            }))
    {
        return None;
    }
    Some(ids.len() as i64)
}

fn version_of(state: &State, key: &str) -> StepVersion {
    StepVersion::new(state.step_version.get(key).copied().unwrap_or(0))
}

fn review_history_filter(job: &Job, car: &str) -> bool {
    job.metadata
        .pointer("/review/car")
        .and_then(serde_json::Value::as_str)
        == Some(car)
        || (job.metadata["packet"] == car && job.metadata["step"] == crate::car::REVIEW_SLUG)
}

fn matches_filter(job: &Job, filter: &JobFilter) -> bool {
    if let Some(ref kind) = filter.kind
        && &job.kind != kind
    {
        return false;
    }
    if let Some(ref prefix) = filter.kind_prefix
        && !job.kind.starts_with(prefix)
    {
        return false;
    }
    // A set of kinds, empty set included: `Some(vec![])` matches no
    // packet, the same as the SQL adapter's `kind = ANY('{}')`.
    if let Some(ref kinds) = filter.kinds
        && !kinds.contains(&job.kind)
    {
        return false;
    }
    if filter
        .excluded_kinds
        .as_ref()
        .is_some_and(|kinds| kinds.contains(&job.kind))
    {
        return false;
    }
    // The packet's own department word, else its kind's declaration —
    // the rule lives on the filter so this adapter and the SQL one's
    // CASE have one statement of it to be pinned against.
    if let Some(ref department) = filter.department
        && !department.keeps(&job.kind, &job.metadata)
    {
        return false;
    }
    // The retention window replaces the status equality when set:
    // "live OR closed on/after this date". Same contract as the SQL
    // adapter, which expresses it as a CASE over the same two columns
    // — two implementations of one rule, so the behaviour is pinned by
    // a test rather than trusted.
    match filter.closed_since {
        Some(since) => {
            let terminal = matches!(job.status, JobStatus::Closed | JobStatus::Cancelled);
            if terminal && job.closed_on.is_none_or(|c| c < since) {
                return false;
            }
        }
        None => {
            if let Some(status) = filter.status
                && job.status != status
            {
                return false;
            }
        }
    }
    // Live or terminal, ANDed with the window above: the SQL adapter
    // spells the same line as `status IN ('closed','cancelled')`.
    if let Some(terminal) = filter.terminal
        && matches!(job.status, JobStatus::Closed | JobStatus::Cancelled) != terminal
    {
        return false;
    }
    if let Some(priority) = filter.priority
        && job.priority != priority
    {
        return false;
    }
    if let Some((floor, ceiling)) = filter.priority_range
        && !(floor..=ceiling).contains(&job.priority.number())
    {
        return false;
    }
    if let Some(partition) = filter.partition
        && job.partition != partition
    {
        return false;
    }
    if let Some(ref owner) = filter.owner_id
        && &job.owner_id != owner
    {
        return false;
    }
    if let Some(ref ref_id) = filter.subject_id
        && boss_core::primitives::Subject::id(&job.subject) != ref_id.as_str()
    {
        return false;
    }
    if let Some(ref blocker) = filter.waiting_on {
        // Same resolution contract as the Pg predicate: the waiter
        // wrote the blocker's full id or a >= 8-char prefix of it.
        let wrote = job
            .metadata
            .get("waiting_on")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let matches = wrote == blocker.as_str() || (wrote.len() >= 8 && blocker.starts_with(wrote));
        if !matches {
            return false;
        }
    }
    if let Some(outcome) = filter.company_outcome.as_deref()
        && crate::company_outcome::effective(
            &job.kind,
            job.metadata.get(crate::company_outcome::KEY),
        ) != Some(outcome)
    {
        return false;
    }
    if let Some(car) = filter.review_car.as_deref()
        && !review_history_filter(job, car)
    {
        return false;
    }
    if let Some(item) = filter.answering_item {
        let item = item.to_string();
        let direct = job
            .metadata
            .get(crate::car::BACKLOG_ITEM)
            .and_then(serde_json::Value::as_str);
        let others = job
            .metadata
            .get(crate::car::ALSO_ANSWERS)
            .and_then(serde_json::Value::as_array);
        if job.kind != "ship-a-change"
            || (direct != Some(item.as_str())
                && !others
                    .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(item.as_str()))))
        {
            return false;
        }
    }
    if let Some(serde_json::Value::Object(wanted)) = &filter.metadata_contains {
        // Top-level value equality mirrors Postgres `metadata @> $1`
        // for the flat string-valued documents used by HTTP and stations.
        for (key, value) in wanted {
            if job.metadata.get(key) != Some(value) {
                return false;
            }
        }
    }
    if let Some(key) = &filter.metadata_has
        && job.metadata.get(key).is_none()
    {
        // The stand-in for Postgres `metadata ? $n`: a top-level key,
        // whatever its value. `Value::get` on null metadata is None, so
        // the seeded default carries nothing — same as `?` on a JSONB
        // null.
        return false;
    }
    if let Some(spent) = &filter.unawaited_gate_runs
        && crate::yard::unawaited_on_its_row(job, spent)
    {
        return false;
    }
    filter.scope.admits(job)
}

/// The ONE in-memory step insert, under a lock the caller holds:
/// `add_step_at` and `create_job_with_steps_at` write a step through
/// this, as the Pg adapter's two paths share one INSERT. Mirrors the
/// Pg replay guard — an existing id is a no-op that records nothing —
/// and reports whether the row was inserted.
fn insert_step_locked(
    state: &mut State,
    step: &Step,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<bool, JobsError> {
    let key = step_key(&step.id);
    let inserted = match state.steps.entry(key.clone()) {
        std::collections::hash_map::Entry::Occupied(_) => false,
        std::collections::hash_map::Entry::Vacant(v) => {
            crate::qualified_slice::admit_creation(&step.metadata)?;
            v.insert(step.clone());
            true
        }
    };
    if inserted {
        // Born ready IS the ready flip — same rule as the
        // INSERT's CASE in the Pg adapter.
        if step.status == StepStatus::Ready {
            state.step_ready_at.insert(key.clone(), now);
        }
        touch_step(state, key, now);
    }
    Ok(inserted)
}

/// Every packet pinned to `(kind, version)`, read under the lock the
/// caller holds — the one count the pin read and the discard's spend
/// share.
fn pinned_to_workflow_locked(state: &State, kind: &str, version: i32) -> crate::port::PinnedJobs {
    let pinned: Vec<JobId> = state
        .jobs
        .values()
        .filter(|j| j.kind == kind && j.workflow_version == version)
        .map(|j| j.id)
        .collect();
    // The lowest UUID, as the Pg adapter's ORDER BY id picks it.
    let first = pinned
        .iter()
        .min_by_key(|id| *id.inner().as_uuid())
        .copied();
    crate::port::PinnedJobs {
        count: pinned.len() as i64,
        first,
    }
}

/// Whether some open packet waits for the slot a bill keeps, read under
/// the lock the caller holds — the PostgreSQL adapter's `kept_slot_awaited`.
fn kept_slot_awaited(state: &State, kept: &[String]) -> bool {
    use boss_core::job::JobStatus;
    state
        .jobs
        .values()
        .filter(|job| !matches!(job.status, JobStatus::Closed | JobStatus::Cancelled))
        .any(|job| {
            let steps: Vec<&Step> = state
                .steps
                .values()
                .filter(|step| step.job_id == job.id)
                .collect();
            let mut packet = serde_json::json!(job);
            packet["steps"] = serde_json::json!(steps);
            let run = crate::car_release::reviewer_of_record(&packet)
                .and_then(|id| state.jobs.get(id))
                .map(|run| serde_json::json!(run));
            let car = job.id.to_string();
            let reviews = |run: &&Job| {
                run.kind == "agent-run"
                    && crate::car_release::review_history_member(&run.metadata, &car)
            };
            let history: Vec<serde_json::Value> = match &run {
                Some(run) if crate::car_release::ended_without_verdict(run) => state
                    .jobs
                    .values()
                    .filter(reviews)
                    .map(|run| serde_json::json!(run))
                    .collect(),
                _ => Vec::new(),
            };
            let standing = run
                .as_ref()
                .map(|run| crate::car_release::standing_run(&car, run, &history));
            crate::flow_resources::waits_for_kept_slot(kept, &packet, standing)
        })
}

#[async_trait]
impl JobsRepository for InMemoryJobs {
    async fn observe_dispatch_demands(
        &self,
        bill: &crate::resources::ResourceBill,
        metadata: &serde_json::Value,
        holder: &str,
        station: Option<&str>,
    ) -> Result<Vec<crate::flow_resources::Demand>, JobsError> {
        // Jobs before pools, the claim writer's lock order.
        let state = self
            .inner
            .try_lock()
            .map_err(|_| JobsError::Storage("jobs owner busy".into()))?;
        let pools = self
            .resource_pools
            .try_resource_lock()?
            .ok_or_else(|| JobsError::Storage("resource-pool owner busy".into()))?;
        crate::flow_resources_memory::plan_bill(
            &pools,
            bill,
            Some(metadata),
            self.claimant(holder),
            &self.station_rows,
            station,
            &|kept| kept_slot_awaited(&state, kept),
        )
        .map(|(_, demands)| demands)
    }

    async fn resource_occupancy(
        &self,
        station: Option<&str>,
    ) -> Result<crate::resource_occupancy::Reading, JobsError> {
        use crate::resource_occupancy::{self as occupancy, storage};
        // Same lock order as the claim writer. Station rows are immutable
        // adapter configuration, also used by prepare; no independent registry
        // lock is pretended to make a cross-registry snapshot.
        let jobs = self.inner.try_lock().map_err(storage)?;
        let pools = self
            .resource_pools
            .try_resource_lock()?
            .ok_or_else(|| storage("resource-pool owner busy"))?;
        occupancy::check_rows(pools.claims.values().filter(|(_, active)| *active).count())?;
        occupancy::check_rows(
            pools
                .obligations
                .values()
                .filter(|o| o.returned_by.is_none())
                .count(),
        )?;
        occupancy::check_rows(
            pools
                .rows
                .values()
                .filter(|p| p.status == crate::registry::WorkflowStatus::Active)
                .count(),
        )?;
        let active: Vec<_> = pools
            .claims
            .values()
            .filter(|(_, active)| *active)
            .map(|(c, _)| c)
            .collect();
        let obligations: Vec<_> = pools
            .obligations
            .values()
            .filter(|o| o.returned_by.is_none())
            .collect();
        let declarations: Vec<_> = pools
            .rows
            .values()
            .filter(|p| p.status == crate::registry::WorkflowStatus::Active)
            .collect();
        occupancy::bounded(&active)?;
        occupancy::bounded(&obligations)?;
        occupancy::bounded(&declarations)?;
        let names: std::collections::BTreeSet<_> = declarations
            .iter()
            .map(|p| p.name.clone())
            .chain(
                active
                    .iter()
                    .flat_map(|c| c.allocations.iter().map(|a| a.pool.clone())),
            )
            .chain(obligations.iter().map(|o| o.allocation.pool.clone()))
            .collect();
        occupancy::check_rows(names.len())?;
        let quantities = names
            .into_iter()
            .map(|name| {
                let held = crate::flow_resources_memory::held(&pools, &name).map_err(storage)?;
                let draws = crate::flow_resources_memory::draws(&pools, &name);
                Ok((name, (held, draws)))
            })
            .collect::<Result<_, JobsError>>()?;
        let claims = active
            .into_iter()
            .map(|c| {
                occupancy::holder(
                    c.clone(),
                    jobs.steps.get(&step_key(&c.step_id)).map(|s| &s.metadata),
                )
            })
            .collect();
        occupancy::assemble(
            "shared-jobs-and-pools-locks; immutable-claim-station-configuration",
            boss_clock_client::wall_now(),
            declarations.into_iter().cloned().collect(),
            &self.station_rows,
            station,
            claims,
            obligations.into_iter().cloned().collect(),
            quantities,
        )
    }
    async fn resource_pool_version(
        &self,
        name: &str,
        version: i32,
    ) -> Result<Option<crate::pools::PoolSpec>, JobsError> {
        crate::pools::PoolRegistry::list_versions(self.resource_pools.as_ref(), name)
            .await
            .map(|rows| rows.into_iter().find(|p| p.version == version))
            .map_err(|e| JobsError::Storage(e.to_string()))
    }
    async fn active_resource_pools(&self) -> Result<Vec<crate::pools::PoolSpec>, JobsError> {
        crate::pools::PoolRegistry::list_active(self.resource_pools.as_ref())
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))
    }
    async fn resource_pool_is_active(&self, name: &str) -> Result<bool, JobsError> {
        crate::pools::PoolRegistry::list_versions(self.resource_pools.as_ref(), name)
            .await
            .map(|rows| {
                rows.iter()
                    .any(|p| p.status == crate::registry::WorkflowStatus::Active)
            })
            .map_err(|e| JobsError::Storage(e.to_string()))
    }
    async fn bind_resource_identity_at(
        &self,
        step: &StepId,
        actor: &str,
        binding: &crate::resource_leases::IdentityBinding,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("jobs unavailable".into()))?;
        let row = state
            .steps
            .get(&step_key(step))
            .ok_or(JobsError::StepNotFound(*step))?;
        let mut pools = self.resource_pools.resource_lock()?;
        let (claim, active) = pools
            .claims
            .get(&step.to_string())
            .ok_or_else(|| crate::resource_leases::error("resource-acquisition-unknown"))?;
        crate::resource_leases::validate_binding(claim, *active, actor, binding, stamp.timestamp)?;
        if row.status != StepStatus::Active || row.assignee_id.as_deref() != Some(actor) {
            return Err(crate::resource_leases::error(
                "resource-binding-holder-mismatch",
            ));
        }
        if pools.identities.contains_key(&claim.id) {
            return Err(crate::resource_leases::error(
                "resource-identity-already-bound",
            ));
        }
        let event=stamp.event(crate::resource_leases::IDENTITY_BOUND,serde_json::json!({"job_id":claim.job_id,"step_id":claim.step_id,"claim":claim,"binding":binding,"observed_at":stamp.timestamp}));
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        pools
            .identities
            .insert(binding.acquisition, binding.clone());
        recorded.push(event);
        Ok(())
    }
    async fn sweep_resource_leases_at(
        &self,
        stamp: &boss_core::publisher::EventStamp,
        limit: usize,
    ) -> Result<crate::resource_leases::SweepResult, JobsError> {
        if limit == 0 || limit > crate::resource_leases::MAX_SWEEP {
            return Err(crate::resource_leases::error(
                "resource-sweep-bound-invalid",
            ));
        }
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("jobs unavailable".into()))?;
        let mut pools = self.resource_pools.resource_lock()?;
        // Mirror the Pg adapter: each expiry is its packet's fact, under
        // the partition the packet was admitted into, read through the
        // step the lease is on (Codex review e7a414ae, R1 P2).
        let partition_of = |claim: &crate::flow_resources::Claim| {
            state
                .steps
                .get(&step_key(&claim.step_id))
                .and_then(|step| state.jobs.get(&job_key(&step.job_id)))
                .map(|job| job.partition)
                .ok_or_else(|| crate::resource_leases::error("resource-expiry-index-inconsistent"))
        };
        let due: Vec<_> = pools
            .lease_expiry
            .iter()
            .take_while(|(until, _)| *until <= stamp.timestamp)
            .take(limit)
            .map(|(_, id)| {
                pools
                    .claims
                    .get(id)
                    .filter(|(_, active)| *active)
                    .map(|(claim, _)| claim.clone())
                    .ok_or_else(|| {
                        crate::resource_leases::error("resource-expiry-index-inconsistent")
                    })
            })
            .collect::<Result<_, _>>()?;
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        // Mirror the Pg adapter's renewal (design 4b7a304d D1): the run's
        // packet and the packets BORN linked to it, judged by the died
        // rule's own predicate, in the shape that rule reads.
        let packet = |id: &JobId| {
            state.jobs.get(&job_key(id)).map(|job| {
                let mut steps: Vec<_> = state
                    .steps
                    .values()
                    .filter(|s| s.job_id == *id)
                    .cloned()
                    .collect();
                steps.sort_by_key(|s| (s.sort_order, *s.id.inner().as_uuid()));
                crate::run_progress::packet_json(job, &steps)
            })
        };
        let guard = crate::run_progress::LinkedProgress::agent_run();
        let mut effects = Vec::new();
        let mut renewals = Vec::new();
        let mut expired = 0;
        for claim in &due {
            let renewal = match packet(&claim.job_id) {
                Some(run) => {
                    let id = claim.job_id.to_string();
                    let mut born: Vec<JobId> = recorded
                        .iter()
                        .filter(|e| {
                            guard.born_with(
                                &serde_json::json!({"kind": e.kind, "payload": e.payload}),
                            ) == Some(id.as_str())
                        })
                        .filter_map(|e| e.payload.get("id").and_then(|v| v.as_str()))
                        .filter_map(|v| v.parse::<uuid::Uuid>().ok())
                        .map(JobId::from_uuid)
                        .collect();
                    born.sort_by_key(|j| *j.inner().as_uuid());
                    born.dedup();
                    let linked: Vec<_> = born.iter().filter_map(&packet).collect();
                    crate::run_progress::judge_renewal(claim, &run, &linked, stamp.timestamp)
                }
                None => crate::run_progress::Renewal::Lapse,
            };
            match renewal {
                crate::run_progress::Renewal::Unknown(_) => continue,
                crate::run_progress::Renewal::Renew {
                    progress_at,
                    lease_until,
                } => {
                    let stamp = stamp.clone().with_partition(partition_of(claim)?);
                    renewals.push((
                        claim.clone(),
                        lease_until,
                        stamp.event(
                            crate::resource_leases::LEASE_RENEWED,
                            crate::resource_leases::renewal_payload(
                                claim,
                                progress_at,
                                lease_until,
                                stamp.timestamp,
                            ),
                        ),
                    ));
                    continue;
                }
                crate::run_progress::Renewal::Lapse => {}
            }
            expired += 1;
            let obligations = crate::resource_leases::obligations_for(
                claim,
                pools.identities.get(&claim.id).map(|b| b.identity.clone()),
                &pools.rows.values().cloned().collect::<Vec<_>>(),
            )?;
            let stamp = stamp.clone().with_partition(partition_of(claim)?);
            effects.push((claim.clone(),stamp.event(crate::resource_leases::LEASE_EXPIRED,serde_json::json!({"job_id":claim.job_id,"step_id":claim.step_id,"claim":claim,"stock_obligations":obligations,"observed_at":stamp.timestamp})),obligations));
        }
        for (claim, until, event) in renewals {
            crate::flow_resources_memory::renew(&mut pools, &claim, until);
            recorded.push(event);
        }
        for (claim, event, obligations) in effects {
            crate::flow_resources_memory::release(&mut pools, &claim, &obligations);
            recorded.push(event);
        }
        Ok(crate::resource_leases::SweepResult {
            observed_at: stamp.timestamp,
            expired,
        })
    }
    async fn stock_obligations(
        &self,
        acquisition: uuid::Uuid,
    ) -> Result<Vec<crate::resource_leases::StockObligation>, JobsError> {
        Ok(self
            .resource_pools
            .resource_lock()?
            .obligations
            .values()
            .filter(|o| o.claim.id == acquisition)
            .cloned()
            .collect())
    }
    async fn resource_waiting_rows(
        &self,
        pool: &str,
    ) -> Result<Vec<crate::flow_resources::WaitingRow>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("jobs unavailable".into()))?;
        Ok(state
            .steps
            .values()
            .filter(|step| step.status == StepStatus::Ready)
            .filter(|step| {
                step.metadata
                    .get(crate::flow_resources::WAITING_KEY)
                    .and_then(|wait| wait.get("resource"))
                    .and_then(serde_json::Value::as_str)
                    == Some(pool)
            })
            .filter(|step| {
                state.jobs.get(&job_key(&step.job_id)).is_some_and(|job| {
                    !matches!(job.status, JobStatus::Closed | JobStatus::Cancelled)
                })
            })
            .map(|step| {
                (
                    step.job_id,
                    step.id,
                    step.assignee_id.clone(),
                    step.metadata[crate::flow_resources::WAITING_KEY].clone(),
                )
            })
            .collect())
    }
    async fn discharge_stock_at(
        &self,
        acquisition: uuid::Uuid,
        pool: &str,
        actor: &str,
        evidence: uuid::Uuid,
        verifier: &dyn crate::resource_leases::ResourceReturnVerifier,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), JobsError> {
        let key = (acquisition, pool.to_owned());
        let before = self
            .resource_pools
            .resource_lock()?
            .obligations
            .get(&key)
            .cloned()
            .ok_or_else(|| crate::resource_leases::error("stock-obligation-unknown"))?;
        if before.reclaimer != actor {
            return Err(crate::resource_leases::error("stock-reclaimer-mismatch"));
        }
        if before.returned_by == Some(evidence) {
            return Ok(());
        }
        let verified = verifier.verify(&before, evidence).await?;
        crate::resource_leases::validate_return(&before, actor, evidence, &verified)?;
        let mut pools = self.resource_pools.resource_lock()?;
        let current = pools
            .obligations
            .get(&key)
            .ok_or_else(|| crate::resource_leases::error("stock-obligation-unknown"))?;
        if current.returned_by == Some(evidence) {
            return Ok(());
        }
        if *current != before
            || current.returned_by.is_some()
            || pools.return_evidence.contains_key(&evidence)
        {
            return Err(crate::resource_leases::error(
                "stock-return-evidence-already-consumed",
            ));
        }
        let mut after = before;
        after.returned_by = Some(evidence);
        let event=stamp.event(crate::resource_leases::STOCK_RETURNED,serde_json::json!({"job_id":after.claim.job_id,"step_id":after.claim.step_id,"obligation":after,"evidence":evidence}));
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        pools.obligations.insert(key.clone(), after);
        pools.return_evidence.insert(evidence, key);
        recorded.push(event);
        Ok(())
    }
    fn native_selection_requires_ingress(&self) -> bool {
        !self.is_selection_fixture()
    }

    async fn native_selection_read(
        &self,
        ingress: &crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeSelectionRead>, JobsError> {
        let store = self
            .native_selection
            .as_ref()
            .ok_or_else(|| JobsError::Storage("native memory owners unavailable".into()))?;
        let deadline = ingress.deadline();
        loop {
            verify_memory_deadline(deadline)?;
            let result = store.try_read(ingress, |user, scope| {
                let state = match self.inner.try_lock() {
                    Ok(state) => state,
                    Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        return Err(JobsError::Storage("selection state unavailable".into()));
                    }
                };
                let original = state.station_receipts.get(&request_id).cloned();
                if let Some(receipt) = &original {
                    crate::station_claim::replay(receipt, ingress.actor_id(), station, request_id)?;
                }
                // An Empty original names no packet: the replay identity is
                // its whole bound (design ecc45bb1 Q1, item 2ae53ee2).
                if let Some(receipt) = original.as_ref().filter(|receipt| !receipt.is_empty_pull())
                {
                    receipt.require_read_scope(&scope)?;
                    let selected = receipt
                        .pointer("/selected/job_id")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|id| state.jobs.get(id));
                    if !selected.is_some_and(|job| scope.admits(job)) {
                        return Err(JobsError::SelectionConflict(
                            "original packet is outside current read scope".into(),
                        ));
                    }
                }
                verify_memory_deadline(deadline)?;
                Ok(Some(crate::station_claim::NativeSelectionRead {
                    user,
                    scope,
                    original,
                }))
            })?;
            if let Some(read) = result {
                return Ok(Some(read));
            }
            retry_memory_owners(deadline).await?;
        }
    }

    async fn prepare_native_selection(
        &self,
        ingress: crate::station_claim::AuthenticatedSelectionIngress,
        request_id: uuid::Uuid,
        station: &str,
    ) -> Result<Option<crate::station_claim::NativeAuthorityObservation>, JobsError> {
        let store = self
            .native_selection
            .as_ref()
            .ok_or_else(|| JobsError::Storage("native memory owners unavailable".into()))?;
        let deadline = ingress.deadline();
        loop {
            verify_memory_deadline(deadline)?;
            if let Some(observation) =
                store.try_observe(&ingress, request_id, station, &self.selection_identity)?
            {
                verify_memory_deadline(deadline)?;
                return Ok(Some(observation));
            }
            retry_memory_owners(deadline).await?;
        }
    }
    async fn create_job_with_steps_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: chrono::DateTime<chrono::Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Admission, JobsError> {
        let stamped = self.prepare_admission(job, steps, step_events).await?;
        let mut recorded = Vec::with_capacity(job_events.len() + step_events.len());
        let (admission, mut event_log) = {
            let mut state = self.inner.lock().expect("poisoned");
            let event_log = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let admission = admit_locked(
                &mut state,
                job,
                &stamped,
                now,
                job_events,
                step_events,
                &mut recorded,
            )?;
            (admission, event_log)
        };
        event_log.extend(recorded);
        Ok(admission)
    }

    async fn create_job_if_no_open_subject_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: DateTime<Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Option<Admission>, JobsError> {
        crate::port::require_open_admission(job)?;
        let stamped = self.prepare_admission(job, steps, step_events).await?;
        let mut recorded = Vec::with_capacity(job_events.len() + step_events.len());
        let (admission, mut event_log) = {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| JobsError::Storage("jobs state unavailable".into()))?;
            if !state.jobs.contains_key(&job_key(&job.id))
                && state.jobs.values().any(|packet| {
                    packet.status == JobStatus::Open
                        && packet.kind == job.kind
                        && packet.subject.id == job.subject.id
                })
            {
                return Ok(None);
            }
            let event_log = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let admission = admit_locked(
                &mut state,
                job,
                &stamped,
                now,
                job_events,
                step_events,
                &mut recorded,
            )?;
            (admission, event_log)
        };
        event_log.extend(recorded);
        Ok(Some(admission))
    }

    /// The whole decision under this adapter's ONE lock, which every
    /// writer of these rows — the step write door, the close door —
    /// also takes: the fence the Pg adapter builds from row locks is the
    /// mutex here, so the guard read and the writes below cannot be
    /// separated by any writer (backlog 84a010cb, car 3).
    async fn guarded_admission_at(
        &self,
        request: &crate::guarded_admission::Request,
        due_events: &(dyn for<'s> Fn(&'s Step) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::guarded_admission::Outcome, JobsError> {
        use crate::guarded_admission::{self as ga, Decision, Outcome};
        // The child graph's lock-free checks and stamps, as admission
        // takes them; refused here, nothing is judged or written.
        let stamped = self
            .prepare_admission(
                &request.child,
                &request.child_steps,
                &request.child_step_events,
            )
            .await?;
        let mut recorded = Vec::new();
        let (outcome, mut event_log) = {
            let mut state = self.inner.lock().expect("poisoned");
            let event_log = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let intent = state.jobs.get(&job_key(&request.intent)).cloned();
            let due_steps: Vec<Step> = sorted_steps(
                state
                    .steps
                    .values()
                    .filter(|s| {
                        s.job_id == request.intent && s.spec_slug.as_deref() == Some(ga::DUE_STEP)
                    })
                    .cloned(),
            );
            let (binding, due) = match ga::preflight(intent.as_ref(), &due_steps, request) {
                Ok(bound) => bound,
                Err(outcome) => return Ok(*outcome),
            };
            // An unreadable guard is an error, never a verdict: the
            // injected faults the plain reads honour, honoured here.
            let source_id = binding.guard.source_job;
            if state.unreadable_jobs.contains(&job_key(&source_id)) {
                return Err(JobsError::Storage(format!(
                    "job {source_id} unreadable (injected by fail_job_read)"
                )));
            }
            if state.unreadable_steps.contains(&job_key(&source_id)) {
                return Err(JobsError::Storage(format!(
                    "steps of {source_id} unreadable (injected by fail_steps_read)"
                )));
            }
            let source = state.jobs.get(&job_key(&source_id)).cloned();
            let named: BTreeSet<&str> = binding
                .guard
                .steps
                .iter()
                .map(|g| g.step.as_str())
                .collect();
            let source_steps = sorted_steps(
                state
                    .steps
                    .values()
                    .filter(|s| {
                        s.job_id == source_id
                            && s.spec_slug
                                .as_deref()
                                .is_some_and(|slug| named.contains(slug))
                    })
                    .cloned(),
            );
            // A packet already under the child id, with its whole step
            // graph: reconciled only when both are the requested child's
            // (review b12f08eb, P1).
            let existing = state.jobs.get(&job_key(&binding.child_id)).cloned();
            let existing_steps = sorted_steps(
                state
                    .steps
                    .values()
                    .filter(|s| s.job_id == binding.child_id)
                    .cloned(),
            );
            let judged = ga::judge(&binding.guard, source.as_ref(), &source_steps);
            let standing = existing.as_ref().map(|job| ga::Existing {
                job,
                steps: &existing_steps,
            });
            let outcome = match ga::decide(judged, &due, &binding, standing, request) {
                Decision::Answer(outcome) => return Ok(outcome),
                Decision::Suppress { reason, due } => {
                    write_due_locked(&mut state, &due, request.now);
                    recorded.extend(due_events(&due));
                    Outcome::Suppressed { reason, due }
                }
                Decision::Admit { reconciled, due } => {
                    if !reconciled {
                        let admission = admit_locked(
                            &mut state,
                            &request.child,
                            &stamped,
                            request.now,
                            &request.child_job_events,
                            &request.child_step_events,
                            &mut recorded,
                        )?;
                        // The existence read above was under this lock.
                        if admission != Admission::Admitted {
                            return Err(JobsError::Storage(format!(
                                "child {} appeared under the admission lock",
                                binding.child_id
                            )));
                        }
                    }
                    write_due_locked(&mut state, &due, request.now);
                    recorded.extend(due_events(&due));
                    Outcome::Admitted {
                        child: binding.child_id,
                        reconciled,
                        due,
                    }
                }
            };
            (outcome, event_log)
        };
        event_log.extend(recorded);
        Ok(outcome)
    }

    /// The whole translation under this adapter's ONE lock, which the
    /// step write door and the close door also take: the read, the
    /// decision and every write below cannot be separated by an
    /// approval (design 429cf74a, backlog f375ae85).
    async fn translate_packet_at(
        &self,
        request: &crate::packet_translation::Request,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::Outcome, crate::packet_translation::Error> {
        self.translate_packet_impl(request, None, stamp, prepare_until, markers)
            .await
            .map(|answer| answer.outcome)
    }

    async fn translate_packet_command_at(
        &self,
        command: &crate::packet_translation::command::Command,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::command::CommandOutcome, crate::packet_translation::Error>
    {
        self.translate_packet_impl(
            &command.request,
            Some(command),
            stamp,
            prepare_until,
            markers,
        )
        .await?
        .into_command()
    }

    async fn packet_translation_receipt(
        &self,
        source: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::packet_translation::command::Receipt>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("translation receipts unavailable".into()))?;
        Ok(state
            .translation_receipts
            .get(&(source.to_string(), actor.to_owned(), command_id))
            .cloned())
    }

    async fn get_job(&self, id: &JobId) -> Result<Option<Job>, JobsError> {
        let mut state = self.inner.lock().expect("poisoned");
        *state.job_reads.entry(job_key(id)).or_default() += 1;
        if state.unreadable_jobs.contains(&job_key(id)) {
            return Err(JobsError::Storage(format!(
                "job {id} unreadable (injected by fail_job_read)"
            )));
        }
        if let Some(left) = state.job_reads_left.get_mut(&job_key(id)) {
            if *left == 0 {
                return Err(JobsError::Storage(format!(
                    "job {id} unreadable (injected by fail_job_read_after)"
                )));
            }
            *left -= 1;
        }
        if state.unseen_once.remove(&job_key(id)) {
            return Ok(None);
        }
        let read = state.jobs.get(&job_key(id)).cloned();
        if let Some(change) = state.job_change_after_read.remove(&job_key(id))
            && let Some(row) = state.jobs.get_mut(&job_key(id))
        {
            change(row);
        }
        if let Some((key, patch)) = state.step_merge_after_job_read.remove(&job_key(id))
            && let Some(row) = state.steps.get_mut(&key)
        {
            let mut md = row.metadata.as_object().cloned().unwrap_or_default();
            for (k, v) in patch {
                if v.is_null() {
                    md.remove(&k);
                } else {
                    md.insert(k, v);
                }
            }
            row.metadata = serde_json::Value::Object(md);
            bump_version(&mut state, &key);
        }
        Ok(read)
    }

    async fn resolve_job_id_prefix(&self, prefix: &str) -> Result<Vec<JobId>, JobsError> {
        // The map is keyed by the canonical id string (`job_key`), so a
        // prefix match on the key is the same match the Pg adapter makes
        // on `id::text`. Capped at two, like the SQL's LIMIT 2.
        let state = self.inner.lock().expect("poisoned");
        Ok(state
            .jobs
            .values()
            .filter(|j| j.id.to_string().starts_with(prefix))
            .take(2)
            .map(|j| j.id)
            .collect())
    }

    async fn update_job_at(
        &self,
        job: &Job,
        read: JobStatus,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.update_job_expecting_at(job, read, None, now, events)
            .await
    }

    async fn update_job_expecting_at(
        &self,
        job: &Job,
        read: JobStatus,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let declaration = self.metadata_declaration(&job.id).await?;
        {
            let mut state = self.inner.lock().expect("poisoned");
            let key = job_key(&job.id);
            let Some(existing) = state.jobs.get(&key) else {
                return Err(JobsError::NotFound(job.id));
            };
            if !matches!(existing.status, JobStatus::Closed | JobStatus::Cancelled)
                && matches!(job.status, JobStatus::Closed | JobStatus::Cancelled)
            {
                crate::recovery_hold::admit_completion(&existing.metadata, now)?;
            }
            // The writer's precondition, judged under the same lock as
            // the write (backlog 87fe090d) — the Pg adapter's FOR UPDATE.
            if let Some(expect) = expect
                && !crate::step_metadata_write::metadata_still_reads(&existing.metadata, expect)
            {
                return Err(JobsError::JobChanged { id: job.id });
            }
            crate::metadata_immutability::preserve(&existing.metadata, &job.metadata, false)
                .map_err(JobsError::ImmutableMetadata)?;
            if let Some((kind, version, schema)) = declaration {
                if existing.kind != kind || existing.workflow_version != version {
                    return Err(JobsError::JobChanged { id: job.id });
                }
                crate::metadata_immutability::validate_protocol(
                    &schema,
                    &existing.metadata,
                    &job.metadata,
                    None,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
            // A finished packet's status does not move, and a finished
            // row is written only by a writer that read it finished —
            // the Pg adapter's WHERE clause, mirrored (backlogs 570e72bd,
            // 29a7ea09).
            if matches!(existing.status, JobStatus::Closed | JobStatus::Cancelled)
                && (job.status != existing.status || read != existing.status)
            {
                return Err(JobsError::TerminalJob {
                    id: job.id,
                    status: format!("{:?}", existing.status).to_lowercase(),
                });
            }
            // The packet budget, the Pg adapter's, under the same lock
            // (backlog 4f8783fb).
            crate::packet_budget::admit_whole_row(events, job.status != read, &existing.metadata)
                .map_err(JobsError::OverBudget)?;
            link_run_locked(
                &state,
                &existing.kind,
                Some(&existing.metadata),
                &job.metadata,
            )?;
            // Mirror the Pg adapter: the partition and the admission
            // instant are decided at admission and immutable — an
            // update carries no authority over either. The storage
            // enforces this rather than trusting every caller to.
            let mut next = job.clone();
            next.partition = existing.partition;
            next.opened_at = existing.opened_at;
            // So are the kind and the version the packet was admitted
            // under (backlog b433bdf3). This adapter stored the body's
            // version while the Pg adapter kept its own — the two
            // disagreed — and both stored the body's kind. A version
            // moves through `repin_workflow_version_at`, never here.
            next.kind = existing.kind.clone();
            next.workflow_version = existing.workflow_version;
            let mut pools = self.resource_pools.resource_lock()?;
            let mut releases = Vec::new();
            if matches!(next.status, JobStatus::Cancelled | JobStatus::Closed) {
                for step in state.steps.values().filter(|step| step.job_id == job.id) {
                    if let Some(release) =
                        crate::flow_resources_memory::exit_plan(&pools, step, step, events, true)?
                    {
                        releases.push(release);
                    }
                }
            }
            let mut recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            for (claim, event, obligations) in releases {
                crate::flow_resources_memory::release(&mut pools, &claim, &obligations);
                recorded.push(event);
            }
            state.jobs.insert(key, next);
            recorded.extend_from_slice(events);
        }
        Ok(())
    }

    async fn conditional_job_metadata_receipt(
        &self,
        id: &JobId,
        actor: &str,
        command_id: uuid::Uuid,
    ) -> Result<Option<crate::conditional_metadata::Receipt>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("conditional state lock poisoned".into()))?;
        Ok(state
            .conditional_receipts
            .get(&(job_key(id), actor.to_owned(), command_id))
            .cloned())
    }

    async fn conditional_job_metadata_receipts(
        &self,
        id: &JobId,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("conditional state lock poisoned".into()))?;
        let job = job_key(id);
        Ok(state
            .conditional_receipts
            .iter()
            .filter(|((packet, _, _), _)| *packet == job)
            .map(|(_, receipt)| receipt.clone())
            .collect())
    }

    async fn conditional_field_receipts(
        &self,
        id: &JobId,
        actor: &str,
        field: &str,
        limit: i64,
    ) -> Result<Vec<crate::conditional_metadata::Receipt>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("conditional state lock poisoned".into()))?;
        let job = job_key(id);
        Ok(state
            .conditional_receipts
            .iter()
            .filter(|((packet, by, _), receipt)| {
                *packet == job && by == actor && receipt.command.patch.contains_key(field)
            })
            .take(limit.max(0) as usize)
            .map(|(_, receipt)| receipt.clone())
            .collect())
    }

    async fn conditional_job_metadata_decision_at(
        &self,
        id: &JobId,
        command: &crate::conditional_metadata::Command,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::conditional_metadata::Outcome, JobsError> {
        command
            .validate()
            .map_err(|e| JobsError::Storage(e.into()))?;
        let actor = stamp.actor().to_string();
        if let Some(prior) = self
            .conditional_job_metadata_receipt(id, &actor, command.idempotency_key)
            .await?
        {
            return if &prior.command == command {
                Ok(crate::conditional_metadata::Outcome {
                    receipt: prior,
                    applied: false,
                })
            } else {
                Err(JobsError::JobChanged { id: *id })
            };
        }
        // Resolve immutable published data before taking the synchronous
        // lock; compare its exact pin again inside that same state lock.
        let declaration = if command.immutable_keys.is_empty() && command.guarded_keys.is_empty() {
            None
        } else {
            let registry = self.workflows.as_ref().ok_or_else(|| {
                JobsError::ImmutableMetadata(
                    "pinned workflow registry is unavailable for first binding".into(),
                )
            })?;
            let observed = self.get_job(id).await?.ok_or(JobsError::NotFound(*id))?;
            let spec = registry
                .get_version(&observed.kind, observed.workflow_version)
                .await
                .map_err(|error| {
                    JobsError::ImmutableMetadata(format!(
                        "pinned first-binding declaration unavailable: {error}"
                    ))
                })?;
            if !spec.status.was_published() {
                return Err(JobsError::ImmutableMetadata(
                    "unpublished workflow cannot authorize first binding".into(),
                ));
            }
            Some((
                observed.kind,
                observed.workflow_version,
                spec.metadata_schema,
            ))
        };
        let key = (job_key(id), actor.clone(), command.idempotency_key);
        let mut state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("conditional state lock poisoned".into()))?;
        let mut recorded_events = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("conditional event lock poisoned".into()))?;
        if let Some(prior) = state.conditional_receipts.get(&key) {
            return if &prior.command == command {
                Ok(crate::conditional_metadata::Outcome {
                    receipt: prior.clone(),
                    applied: false,
                })
            } else {
                Err(JobsError::JobChanged { id: *id })
            };
        }
        let current = state
            .jobs
            .get(&job_key(id))
            .ok_or(JobsError::NotFound(*id))?;
        if !command.matches(current)
            || judged_on.is_some_and(|read| {
                read.status != current.status || read.metadata != current.metadata
            })
        {
            return Err(JobsError::JobChanged { id: *id });
        }
        if let Some(expected) = &command.expected_step
            && !state
                .steps
                .get(&step_key(&expected.id))
                .is_some_and(|step| {
                    step.job_id == *id
                        && step.status == expected.status
                        && expected.matches(&step.metadata)
                })
        {
            return Err(JobsError::JobChanged { id: *id });
        }
        // Freshness judged inside the same state lock as the write, as
        // the transactional adapter judges it under its row lock (backlog
        // 301b9060).
        if command.patch.contains_key(crate::gate_reservation::ATTEMPT) {
            let receipts: Vec<_> = state
                .conditional_receipts
                .iter()
                .filter(|((packet, _, _), _)| *packet == job_key(id))
                .map(|(_, receipt)| receipt.clone())
                .collect();
            crate::gate_reservation::refuse_a_written_attempt_id(
                command,
                &crate::gate_reservation::attempt_ids_written(&receipts),
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        let job = command.apply(current)?;
        link_run_locked(
            &state,
            &current.kind,
            Some(&current.metadata),
            &job.metadata,
        )?;
        if let Some((kind, version, schema)) = declaration {
            if current.kind != kind || current.workflow_version != version {
                return Err(JobsError::JobChanged { id: *id });
            }
            crate::metadata_immutability::validate_protocol(
                &schema,
                &current.metadata,
                &job.metadata,
                Some(command),
            )
            .map_err(JobsError::ImmutableMetadata)?;
        }
        let (receipt, pair) =
            crate::conditional_metadata::recorded_pair(stamp, command, job.clone())?;
        crate::conditional_metadata::admit_events(&pair, &current.metadata)?;
        state.jobs.insert(job_key(id), job);
        state.conditional_receipts.insert(key, receipt.clone());
        // Keep state exclusion until BOTH events are recorded, matching
        // the transactional adapter's order under concurrent commands.
        recorded_events.extend(pair);
        if let Some((other, change)) = state
            .job_change_after_conditional_write
            .remove(&job_key(id))
            && let Some(row) = state.jobs.get_mut(&other)
        {
            change(row);
        }
        Ok(crate::conditional_metadata::Outcome {
            receipt,
            applied: true,
        })
    }

    async fn merge_job_metadata_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.merge_job_metadata_expecting_at(id, patch, judged_on, None, stamp)
            .await
    }

    async fn merge_job_metadata_expecting_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.merge_job_metadata_with_event_at(id, patch, judged_on, expect, stamp, None)
            .await
    }

    async fn merge_job_metadata_with_event_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        stamp: &boss_core::publisher::EventStamp,
        extra_event: Option<&boss_core::event::Event>,
    ) -> Result<Job, JobsError> {
        // Mirror the Pg adapter: merge under the lock against the row
        // as it stands, null removes, no envelope field moves, and the
        // JOB_UPDATED event is built from the post-merge row. A merge
        // judged on a read refuses once the row's status or metadata
        // moved (finding B of the review of car 06973644).
        let declaration = self.metadata_declaration(id).await?;
        let merged = {
            let mut state = self.inner.lock().expect("poisoned");
            let Some(job) = state.jobs.get(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            let effective = crate::rescope::effective_patch(&job.kind, &job.metadata, patch);
            let patch = effective.as_ref();
            crate::metadata_immutability::patch(&job.metadata, patch)
                .map_err(JobsError::ImmutableMetadata)?;
            if let Some((kind, version, schema)) = declaration {
                if job.kind != kind || job.workflow_version != version {
                    return Err(JobsError::JobChanged { id: *id });
                }
                crate::metadata_immutability::validate_protocol_patch(
                    &schema,
                    &job.metadata,
                    patch,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
            if let Some(read) = judged_on
                && (job.status != read.status || job.metadata != read.metadata)
            {
                return Err(JobsError::JobChanged { id: *id });
            }
            // The writer's precondition, under the same lock (87fe090d).
            if let Some(expect) = expect
                && !crate::step_metadata_write::metadata_still_reads(&job.metadata, expect)
            {
                return Err(JobsError::JobChanged { id: *id });
            }
            // A finished packet holds no scratch (backlog 4f8783fb):
            // judged under the lock, so none lands after the close.
            if matches!(job.status, JobStatus::Closed | JobStatus::Cancelled)
                && crate::scratch::writes_scratch(patch)
            {
                return Err(JobsError::TerminalJob {
                    id: *id,
                    status: format!("{:?}", job.status).to_lowercase(),
                });
            }
            let mut md = match &job.metadata {
                serde_json::Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            for (k, v) in patch {
                if v.is_null() {
                    md.remove(k);
                } else {
                    md.insert(k.clone(), v.clone());
                }
            }
            // The packet budget, judged under the lock against the row
            // as found, before the row moves (backlog 4f8783fb).
            let merged = Job {
                metadata: serde_json::Value::Object(md),
                ..job.clone()
            };
            link_run_locked(&state, &job.kind, Some(&job.metadata), &merged.metadata)?;
            let event = stamp.event(
                crate::events::JOB_UPDATED,
                serde_json::to_value(&merged).unwrap_or_default(),
            );
            crate::packet_budget::admit_against(&event, &job.metadata)
                .map_err(JobsError::OverBudget)?;
            if let Some(extra_event) = extra_event {
                crate::packet_budget::admit(extra_event, false).map_err(JobsError::OverBudget)?;
            }
            let mut recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            state.jobs.insert(job_key(id), merged.clone());
            recorded.push(event);
            recorded.extend(extra_event.cloned());
            merged
        };
        Ok(merged)
    }

    async fn externalise_job_evidence_at(
        &self,
        id: &JobId,
        prepared: &std::collections::BTreeMap<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::externalise::Externalised, JobsError> {
        // Mirror the Pg adapter: judged and written under one lock. The
        // pinned workflow is read before it, and held to the row's pin.
        let pin = self.get_job(id).await?.ok_or(JobsError::NotFound(*id))?;
        let spec = match self.workflows.as_ref() {
            Some(registry) => registry
                .get_version(&pin.kind, pin.workflow_version)
                .await
                .ok(),
            None => None,
        };
        let protocol = spec
            .as_ref()
            .and_then(crate::externalise::PinnedProtocol::of);
        let (job, moved, event) = {
            let mut state = self.inner.lock().expect("poisoned");
            let Some(job) = state.jobs.get_mut(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            if job.kind != pin.kind || job.workflow_version != pin.workflow_version {
                return Err(JobsError::JobChanged { id: *id });
            }
            let Some(write) =
                crate::externalise::prepare_for_door(protocol.as_ref(), job, prepared, stamp)
                    .map_err(|refusal| JobsError::Externalisation(Box::new(refusal)))?
            else {
                return Ok(crate::externalise::Externalised {
                    job: job.clone(),
                    moved: Vec::new(),
                });
            };
            let moved = crate::externalise::moved_keys(&write.event.payload)
                .map_err(|e| JobsError::Storage(e.to_string()))?;
            *job = write.job.clone();
            (write.job, moved, write.event)
        };
        self.record_all(&[event]);
        Ok(crate::externalise::Externalised { job, moved })
    }

    async fn set_priority_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        self.set_priority_expecting_at(id, to, why, None, stamp)
            .await
    }

    async fn set_priority_expecting_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        self.set_priority_raising_parent_at(id, to, why, expected, None, None, stamp)
            .await
    }

    async fn set_priority_raising_parent_at(
        &self,
        id: &JobId,
        to: boss_core::job::Priority,
        why: &str,
        expected: Option<&crate::priority::PriorityExpectation>,
        parent: Option<&JobId>,
        over: Option<&crate::priority::OverBound>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::priority::PriorityMove, JobsError> {
        // Mirror the Pg adapter: judged and written under one lock,
        // against the rows as they stand; a finished row refuses, a row
        // already at `to` writes nothing (backlog eb26059d) unless that
        // reaffirms it (fe4a08fc D5), and the bundle parent the member
        // waits on rises with it or the whole move refuses (backlog
        // 227e8b8a). The one state lock is this adapter's fixed lock
        // order.
        let declaration = self.metadata_declaration(id).await?;
        // The parent's declaration is read before the lock, as the
        // member's is, and re-matched to its row under it.
        let candidate = self
            .get_job(id)
            .await?
            .and_then(|job| crate::item_bundle::waiting_parent(&job.metadata));
        let parent_declaration = match candidate {
            Some(parent_id) => match self.metadata_declaration(&parent_id).await {
                Ok(declaration) => declaration,
                Err(JobsError::NotFound(_)) => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        let by = stamp.actor().to_string();
        let applied = |job: &mut Job,
                       declaration: &Option<(String, i32, serde_json::Value)>,
                       why: &str|
         -> Result<(), JobsError> {
            let patch = crate::priority::move_patch(job, to, &by, why, stamp.timestamp, over)
                .map_err(JobsError::ImmutableMetadata)?;
            if let Some((kind, version, schema)) = declaration {
                if job.kind != *kind || job.workflow_version != *version {
                    return Err(JobsError::JobChanged { id: job.id });
                }
                crate::metadata_immutability::validate_protocol_patch(
                    schema,
                    &job.metadata,
                    &patch,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
            let mut md = match &job.metadata {
                serde_json::Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            md.extend(patch);
            job.metadata = serde_json::Value::Object(md);
            job.priority = to;
            Ok(())
        };
        let (moved, from, raised) = {
            let mut state = self.inner.lock().expect("poisoned");
            let Some(job) = state.jobs.get(&job_key(id)).cloned() else {
                return Err(JobsError::NotFound(*id));
            };
            if matches!(job.status, JobStatus::Closed | JobStatus::Cancelled) {
                return Err(JobsError::TerminalJob {
                    id: *id,
                    status: format!("{:?}", job.status).to_lowercase(),
                });
            }
            if expected.is_some_and(|expected| !expected.matches(&job)) {
                return Err(JobsError::JobChanged { id: *id });
            }
            let from = job.priority;
            if from == to && !crate::priority::reaffirms(to).map_err(JobsError::Storage)? {
                return Ok(crate::priority::PriorityMove {
                    job,
                    from,
                    changed: false,
                    parent: None,
                });
            }
            let waits_on = crate::item_bundle::waiting_parent(&job.metadata);
            if crate::priority::more_pressing(to, from) && waits_on != candidate {
                // A raise whose bundle edge moved between the read that
                // chose the parent's declaration and this lock.
                return Err(JobsError::JobChanged { id: *id });
            }
            let rising = waits_on
                .and_then(|parent_id| state.jobs.get(&job_key(&parent_id)).cloned())
                .filter(|parent_row| crate::priority::parent_must_rise(&job, to, parent_row));
            if let Some(parent_row) = &rising
                && parent != Some(&parent_row.id)
            {
                return Err(JobsError::JobChanged { id: *id });
            }
            let mut member = job;
            applied(&mut member, &declaration, why)?;
            let raised = match rising {
                Some(mut parent_row) => {
                    let parent_from = parent_row.priority;
                    applied(
                        &mut parent_row,
                        &parent_declaration,
                        &crate::priority::parent_why(id, to),
                    )?;
                    Some((parent_row, parent_from))
                }
                None => None,
            };
            // Both rows land together, or neither: every check above ran
            // before either insert.
            state.jobs.insert(job_key(id), member.clone());
            if let Some((parent_row, _)) = &raised {
                state
                    .jobs
                    .insert(job_key(&parent_row.id), parent_row.clone());
            }
            (member, from, raised)
        };
        let mut events = vec![stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&moved).unwrap_or_default(),
        )];
        if let Some((parent_row, _)) = &raised {
            events.push(stamp.clone().with_partition(parent_row.partition).event(
                crate::events::JOB_UPDATED,
                serde_json::to_value(parent_row).unwrap_or_default(),
            ));
        }
        self.record_all(&events);
        Ok(crate::priority::PriorityMove {
            job: moved,
            from,
            changed: true,
            parent: raised.map(|(job, from)| crate::priority::ParentRaise { job, from }),
        })
    }

    async fn close_job_at(
        &self,
        id: &JobId,
        closed_on: chrono::NaiveDate,
        owned: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<Option<Job>, JobsError> {
        let declaration = self.metadata_declaration(id).await?;
        // Mirror the Pg adapter's one UPDATE: under the lock, only an
        // open row closes, and only the close's own fields move.
        let (closed, state_event) = {
            let mut state = self.inner.lock().expect("poisoned");
            if state.unclosable_jobs.contains(&job_key(id)) {
                return Err(JobsError::Storage(format!(
                    "close of job {id} failed (injected by fail_job_close)"
                )));
            }
            let Some(job) = state.jobs.get_mut(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            if job.status != JobStatus::Open {
                return Ok(None);
            }
            crate::recovery_hold::admit_completion(&job.metadata, stamp.timestamp)?;
            crate::metadata_immutability::patch(&job.metadata, owned)
                .map_err(JobsError::ImmutableMetadata)?;
            let mut md = match &job.metadata {
                serde_json::Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            md.extend(owned.iter().map(|(k, v)| (k.clone(), v.clone())));
            // The close purges the packet's scratch area, as the Pg
            // adapter's one UPDATE does (backlog 4f8783fb, 2026-11-24).
            let (md, purged) = crate::scratch::purged(md);
            if let Some((kind, version, schema)) = declaration {
                if job.kind != kind || job.workflow_version != version {
                    return Err(JobsError::JobChanged { id: *id });
                }
                crate::metadata_immutability::validate_protocol(
                    &schema,
                    &job.metadata,
                    &serde_json::Value::Object(md.clone()),
                    None,
                )
                .map_err(JobsError::ImmutableMetadata)?;
            }
            let closed = Job {
                metadata: serde_json::Value::Object(md),
                status: JobStatus::Closed,
                closed_on: Some(closed_on),
                ..job.clone()
            };
            // Never refused by the budget (backlog 4f8783fb); over the
            // bound, the bounded delta instead of the whole row, as the
            // Pg adapter stages (backlog b96df4f8).
            let state_event =
                crate::packet_budget::close_event_purging(stamp, &closed, owned, &purged)
                    .map_err(JobsError::OverBudget)?;
            *job = closed.clone();
            (closed, state_event)
        };
        let mut events = vec![state_event];
        events.extend(markers(&closed));
        self.record_all(&events);
        Ok(Some(closed))
    }

    async fn accept_evidence_receipt_at(
        &self,
        request: &crate::agent_runs::evidence_only::AcceptanceRequest,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::agent_runs::evidence_only::Acceptance, JobsError> {
        use crate::agent_runs::evidence_only::{
            Acceptance, AcceptanceWrite, DeliveryCounts, decide_acceptance, recorded_acceptance,
        };

        let unavailable = || JobsError::Storage("job state unavailable".into());
        let registry = self
            .workflows
            .as_ref()
            .or_else(|| self.native_selection.as_ref().map(|s| &s.workflows))
            .ok_or_else(|| JobsError::Storage("pinned workflow registry unavailable".into()))?;
        // The registry is async, so the pin is read before the lock and
        // held to the row under it.
        let seen = self
            .get_job(&request.run)
            .await?
            .ok_or(JobsError::NotFound(request.run))?;
        let workflow = match registry
            .get_version(&seen.kind, seen.workflow_version)
            .await
        {
            Ok(spec) => Some(spec),
            Err(crate::registry::WorkflowError::NotFound(_)) => None,
            Err(error) => return Err(JobsError::Storage(error.to_string())),
        };

        // One state lock is the Pg adapter's whole set of row locks: no
        // writer of the run, the parent or a link lands inside it.
        let mut state = self.inner.lock().map_err(|_| unavailable())?;
        let mut recorded = self.recorded.lock().map_err(|_| unavailable())?;
        let run = state
            .jobs
            .get(&job_key(&request.run))
            .ok_or(JobsError::NotFound(request.run))?;
        let steps: Vec<Step> = state
            .steps
            .values()
            .filter(|step| step.job_id == run.id)
            .cloned()
            .collect();
        if let Some(answer) = recorded_acceptance(request, &steps) {
            return Ok(answer);
        }
        if (&run.kind, run.workflow_version) != (&seen.kind, seen.workflow_version) {
            return Err(JobsError::JobChanged { id: run.id });
        }
        crate::recovery_hold::admit_completion(&run.metadata, stamp.timestamp)?;
        let linked = serde_json::json!(run.id);
        let count = |kind: &str| {
            let links = state.jobs.values().filter(|job| {
                job.kind == kind
                    && job.partition == run.partition
                    && job.metadata[crate::agent_runs::EDGE_KEY] == linked
            });
            Some(links.count() as i64)
        };
        let delivery = DeliveryCounts {
            cars: count(crate::regions::CAR_KIND),
            car_history: builder_history_in(
                &recorded,
                crate::regions::CAR_KIND,
                &run.id,
                run.partition,
            ),
            gate_runs: count(crate::regions::GATE_RUN_KIND),
        }
        .judge(run);
        let parent = state
            .jobs
            .get(&job_key(&request.parent_job))
            .zip(state.steps.get(&step_key(&request.parent_step)));
        let write = match decide_acceptance(
            request,
            run,
            workflow.as_ref(),
            &steps,
            parent,
            delivery.evidence,
            stamp,
        ) {
            Ok(write) => write,
            Err(answer) => return Ok(answer),
        };
        let AcceptanceWrite { receipt, steps } = write;
        let mut pools = self.resource_pools.resource_lock()?;
        // Everything that can fail runs for both steps before either is
        // written: the Pg adapter's rollback, as Rust.
        let mut releases = Vec::new();
        for step in &steps {
            let key = step_key(&step.before.id);
            if state.step_write_faults.contains_key(&key) {
                return Err(JobsError::Storage(format!(
                    "step {} unwritable (injected by fault_step_write)",
                    step.before.id
                )));
            }
            for event in &step.events {
                crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
            }
            crate::first_record::preserve(
                state
                    .first_records
                    .iter()
                    .filter(|((id, _), _)| id == &key)
                    .map(|(_, record)| record),
                &step.after.metadata,
            )?;
            releases.push(crate::flow_resources_memory::exit_plan(
                &pools,
                &step.before,
                &step.after,
                &step.events,
                false,
            )?);
        }
        for (step, release) in steps.into_iter().zip(releases) {
            let key = step_key(&step.after.id);
            state.steps.insert(key.clone(), step.after);
            touch_step(&mut state, key, stamp.timestamp);
            recorded.extend(step.events);
            if let Some((claim, event, obligations)) = release {
                crate::flow_resources_memory::release(&mut pools, &claim, &obligations);
                recorded.push(event);
            }
        }
        Ok(Acceptance::Accepted(receipt))
    }

    async fn transfer_car_review_at(
        &self,
        request: &crate::car_release::transfer_write::Request<'_>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<serde_json::Value, JobsError> {
        use crate::car_release::{
            ORIGINAL_VERDICT_KEY, REVIEW_HISTORY_LIMIT, review_history_building,
            transfer_write::{HistoryRow, prepare_commit, replay},
        };

        let unavailable = || JobsError::Storage("job state unavailable".into());
        let mut state = self.inner.lock().map_err(|_| unavailable())?;
        let load_steps = |id| {
            state
                .steps
                .values()
                .filter(|step| step.job_id == id)
                .cloned()
                .collect::<Vec<_>>()
        };
        let car = state
            .jobs
            .get(&job_key(&request.car))
            .ok_or(JobsError::NotFound(request.car))?;
        let steps = load_steps(request.car);
        if let Some(receipt) = replay(&steps, request.run)? {
            return Ok(receipt);
        }
        let run = state
            .jobs
            .get(&job_key(&request.run))
            .ok_or(JobsError::NotFound(request.run))?;
        let run_steps = load_steps(request.run);
        if state
            .unreadable_job_pages
            .contains(&("agent-run".into(), 0))
        {
            return Err(JobsError::Storage(
                "the car's review history is unreadable".into(),
            ));
        }
        let car_id = car.id.to_string();
        let history = state
            .jobs
            .values()
            .filter(|job| job.kind == "agent-run" && review_history_filter(job, &car_id))
            .take(REVIEW_HISTORY_LIMIT as usize + 1)
            .map(|job| {
                let steps = load_steps(job.id);
                let original = if job.id == request.run {
                    None
                } else {
                    review_history_building(&steps).and_then(|step| {
                        state
                            .first_records
                            .get(&(step_key(&step.id), ORIGINAL_VERDICT_KEY.into()))
                            .cloned()
                    })
                };
                HistoryRow {
                    job: job.clone(),
                    steps,
                    original,
                }
            })
            .collect();
        let write = prepare_commit(request, (car, &steps), (run, &run_steps), history, stamp)?;
        for step in [&write.review, &write.release] {
            let key = step_key(&step.id);
            if state.step_write_faults.contains_key(&key) {
                return Err(JobsError::Storage(format!("step {} unwritable", step.id)));
            }
            crate::first_record::preserve(
                state
                    .first_records
                    .iter()
                    .filter(|((id, _), _)| id == &key)
                    .map(|(_, record)| record),
                &step.metadata,
            )?;
        }
        for event in &write.events {
            crate::packet_budget::admit(event, true).map_err(JobsError::OverBudget)?;
        }
        let mut recorded = self.recorded.lock().map_err(|_| unavailable())?;
        for step in [write.review, write.release] {
            let key = step_key(&step.id);
            if step.status == StepStatus::Ready {
                state
                    .step_ready_at
                    .entry(key.clone())
                    .or_insert(stamp.timestamp);
            }
            state.steps.insert(key.clone(), step);
            touch_step(&mut state, key, stamp.timestamp);
        }
        recorded.extend(write.events);
        Ok(write.receipt)
    }

    async fn append_step_correction_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        // Under the lock, against the row as it stands — the Pg
        // adapter's one UPDATE, as Rust.
        let (job, index, updated) = {
            let mut state = self.inner.lock().expect("poisoned");
            let Some(job) = state.jobs.get_mut(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            let (md, index) = crate::corrections::appended(&job.metadata, entry);
            let appended = Job {
                metadata: md,
                ..job.clone()
            };
            // An append only ever grows the packet (backlog 4f8783fb).
            let updated = stamp.event(
                crate::events::JOB_UPDATED,
                serde_json::to_value(&appended).unwrap_or_default(),
            );
            crate::packet_budget::admit(&updated, true).map_err(JobsError::OverBudget)?;
            *job = appended.clone();
            (appended, index, updated)
        };
        let corrected = stamp.event(
            crate::events::STEP_CORRECTED,
            crate::corrections::corrected_payload(&id.to_string(), entry, index),
        );
        self.record_all(&[updated, corrected]);
        Ok((job, index))
    }

    async fn append_input_classification_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        let (job, index, updated) = {
            let mut state = self.inner.lock().expect("poisoned");
            let Some(job) = state.jobs.get_mut(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            let (md, index) = crate::execution_inputs::appended(&job.metadata, entry);
            let appended = Job {
                metadata: md,
                ..job.clone()
            };
            // An append only ever grows the packet (backlog 4f8783fb).
            let updated = stamp.event(
                crate::events::JOB_UPDATED,
                serde_json::to_value(&appended).unwrap_or_default(),
            );
            crate::packet_budget::admit(&updated, true).map_err(JobsError::OverBudget)?;
            *job = appended.clone();
            (appended, index, updated)
        };
        let classified = stamp.event(
            crate::events::JOB_INPUT_CLASSIFIED,
            crate::execution_inputs::classified_payload(&id.to_string(), entry, index),
        );
        self.record_all(&[updated, classified]);
        Ok((job, index))
    }

    async fn list_estate_nodes(&self) -> Result<Vec<crate::port::EstateNode>, JobsError> {
        // Empty until a declaration lands, exactly as a fresh database
        // is (backlog ee368d0c) — no invented fixtures a test would
        // then assert against. The Pg read orders by (role, id).
        let st = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("lock".into()))?;
        let mut nodes = st.estate.clone();
        nodes.sort_by(|a, b| (&a.role, &a.id).cmp(&(&b.role, &b.id)));
        Ok(nodes)
    }

    async fn declare_estate_nodes(
        &self,
        declared: &[crate::port::EstateNodeInput],
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::port::EstateBatchOutcome, JobsError> {
        declared
            .iter()
            .try_for_each(crate::port::validate_estate_disk_capacity)
            .map_err(JobsError::Storage)?;
        crate::port::validate_estate_node_ids(declared).map_err(JobsError::Storage)?;
        let mut st = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("lock".into()))?;
        let mut inserted = 0;
        let mut updated = 0;
        let mut roles_inserted = 0;
        let mut events = Vec::new();
        for n in declared {
            let node_new = !st.estate.iter().any(|e| e.id == n.id);
            if node_new {
                st.estate.push(crate::port::EstateNode {
                    id: n.id.clone(),
                    label: n.label.clone(),
                    address: n.address.clone(),
                    role: n.role.clone(),
                    roles: Vec::new(),
                    cpu: n.cpu,
                    memory_gb: n.memory_gb,
                    disk_gb: n.disk_gb,
                    notes: n.notes.clone(),
                    retired: false,
                    disks: n.disks.clone().unwrap_or_default(),
                });
                inserted += 1;
            }
            let row = st
                .estate
                .iter_mut()
                .find(|e| e.id == n.id)
                .ok_or_else(|| JobsError::Storage("the node just landed".into()))?;
            let disk = (!node_new)
                .then(|| crate::port::estate_disk_change(row.disk_gb, n.disk_gb))
                .flatten();
            if let Some(change) = &disk {
                row.disk_gb = Some(change.after);
            }
            let disks = (!node_new)
                .then(|| crate::port::estate_disks_change(&row.disks, n.disks.as_ref()))
                .flatten();
            if let Some(change) = &disks {
                row.disks = change.after.clone();
            }
            if disk.is_some() || disks.is_some() {
                updated += 1;
            }
            let landed: Vec<String> = n
                .roles
                .iter()
                .filter(|r| !row.roles.contains(r))
                .cloned()
                .collect();
            row.roles.extend(landed.iter().cloned());
            row.roles.sort();
            roles_inserted += landed.len();
            if node_new || !landed.is_empty() || disk.is_some() || disks.is_some() {
                events.push(crate::port::node_declared_event_with_disk(
                    stamp,
                    n,
                    node_new,
                    &landed,
                    disk.as_ref(),
                    disks.as_ref(),
                )?);
            }
        }
        drop(st);
        self.record_all(&events);
        Ok(crate::port::EstateBatchOutcome {
            received: declared.len(),
            inserted,
            updated,
            roles_inserted,
        })
    }

    async fn recent_events_by_kind(
        &self,
        kind: &str,
        window: &crate::port::EventWindow,
        limit: i64,
    ) -> Result<crate::port::EventPage, JobsError> {
        // `recorded` is append-order, so newest-first is a reverse —
        // the same ordering contract the Pg impl gets from
        // `ORDER BY timestamp DESC`.
        //
        // ORDER MATTERS: every filter runs BEFORE `take`, mirroring a
        // WHERE clause preceding its LIMIT. Taking first and filtering
        // after would reproduce the very defect these arguments exist to
        // fix, and would do it only in this adapter — a divergence the
        // Pg pairing test in estate_readers_pg.rs is there to catch.
        // `total` is counted over the same filtered set, before `take`.
        //
        // A payload value as `->>` reads it: JSON null is SQL NULL.
        let text = |v: &serde_json::Value| match v {
            serde_json::Value::Null => None,
            serde_json::Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        };
        // The row's host as the SQL's ROW_HOST reads it: its `host`
        // stamp, else its first node's id (111996f5) — for the `host`
        // filter AND the `latest_per=host` group (4579f9b5).
        let row_host = |e: &boss_core::event::Event| {
            e.payload
                .get("host")
                .and_then(text)
                .or_else(|| e.payload.pointer("/nodes/0/id").and_then(text))
        };
        let matched: Vec<boss_core::event::Event> = self
            .recorded_events()
            .into_iter()
            .rev()
            .filter(|e| e.kind == kind)
            .filter(|e| {
                window.scope.as_deref().is_none_or(|want| {
                    e.payload.get("scope").and_then(|s| s.as_str()) == Some(want)
                })
            })
            .filter(|e| {
                window
                    .host
                    .as_deref()
                    .is_none_or(|want| row_host(e).as_deref() == Some(want))
            })
            .filter(|e| window.since.is_none_or(|since| e.timestamp >= since))
            .filter(|e| window.until.is_none_or(|until| e.timestamp < until))
            .collect();
        // `latest_per` (backlog 725532ab): the first row of each group
        // is its newest, because `matched` is already newest-first —
        // and it runs before `take`, as `DISTINCT ON` runs before the
        // Pg LIMIT. The group is the key's value as `->>` reads it — a
        // JSON null or an absent key is the one NULL group — except
        // `host`, which is the row's host (4579f9b5: every observation
        // carries none, and fell into that one group).
        let matched: Vec<boss_core::event::Event> = match window.latest_per.as_deref() {
            None => matched,
            Some(key) => {
                let mut seen = std::collections::HashSet::new();
                matched
                    .into_iter()
                    .filter(|e| {
                        let group = match key {
                            "host" => row_host(e),
                            _ => e.payload.get(key).and_then(text),
                        };
                        seen.insert(group)
                    })
                    .collect()
            }
        };
        let total = matched.len() as i64;
        let rows = matched
            .into_iter()
            .take(limit.max(0) as usize)
            .map(|e| {
                serde_json::json!({
                    "event_id": e.id,
                    "timestamp": e.timestamp,
                    "source": e.source,
                    "kind": e.kind,
                    "payload": e.payload,
                })
            })
            .collect();
        Ok(crate::port::EventPage { rows, total })
    }

    async fn step_flow_cube(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<crate::station_flow::FlowCell>, JobsError> {
        // The Pg adapter reads `audit_log.created_at`; here the write
        // instant IS the recorded event's `timestamp`, because nothing
        // in-memory ever stamps an event with a simulated clock. Same
        // contract either way: the window is when the transition was
        // WRITTEN, and it filters before anything is counted.
        //
        // DISTINCT on the step id, matching the SQL: a step re-promoted
        // to ready records a second event and is still one obligation.
        type Cube = HashMap<(String, String, String, String), (BTreeSet<String>, BTreeSet<String>)>;
        let mut state = self.inner.lock().expect("poisoned");
        state.flow_cube_passes += 1;
        let mut cube: Cube = Default::default();
        for event in self.recorded_events() {
            if event.timestamp <= since {
                continue;
            }
            let arrival = match event.kind.split_once('.') {
                Some(("step", rest)) if rest.starts_with("ready.") => true,
                Some(("step", rest)) if rest.starts_with("done.") => false,
                _ => continue,
            };
            let Some(step_id) = event.payload.get("step_id").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(step) = state.steps.get(step_id) else {
                continue;
            };
            let Some(job) = state.jobs.get(&step.job_id.to_string()) else {
                continue;
            };
            let key = (
                job.kind.clone(),
                step.kind.clone(),
                step.spec_slug.clone().unwrap_or_default(),
                step.metadata
                    .get("authority_role")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
            );
            let entry = cube.entry(key).or_default();
            if arrival {
                entry.0.insert(step_id.to_string());
            } else {
                entry.1.insert(step_id.to_string());
            }
        }
        Ok(cube
            .into_iter()
            .map(
                |((job_kind, step_kind, spec_slug, authority_role), (arrived, served))| {
                    crate::station_flow::FlowCell {
                        job_kind,
                        step_kind,
                        spec_slug,
                        authority_role,
                        arrived: arrived.len() as i64,
                        served: served.len() as i64,
                    }
                },
            )
            .collect())
    }

    async fn scope_census(
        &self,
        scope: &JobScope,
        limit: i64,
    ) -> Result<Option<BTreeSet<String>>, JobsError> {
        if *scope == JobScope::All {
            return Ok(None);
        }
        if *scope == JobScope::None || !(1..=1_000_000).contains(&limit) {
            return Err(JobsError::Storage(
                "invalid scope census scope or bound".into(),
            ));
        }
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("in-memory scope census lock poisoned".into()))?;
        let ids: BTreeSet<_> = state
            .jobs
            .values()
            .filter(|job| scope.admits(job))
            .map(|job| job.id.to_string())
            .collect();
        if ids.len() as i64 > limit {
            return Err(JobsError::Storage(
                "the scope's packet census exceeds its bound".into(),
            ));
        }
        Ok(Some(ids))
    }

    async fn events_for_job(
        &self,
        job_id: &JobId,
        limit: i64,
    ) -> Result<Vec<boss_core::event::Event>, JobsError> {
        // Mirror the Pg read: newest `limit` rows of the job's slice,
        // handed back oldest first. `recorded` is append-order, so
        // "newest first" is a reverse, the limit is taken there, and
        // the page is reversed again.
        let want = job_id.to_string();
        let mut rows: Vec<_> = self
            .recorded_events()
            .into_iter()
            .rev()
            .filter(|e| {
                e.payload.get("job_id").and_then(|v| v.as_str()) == Some(want.as_str())
                    || e.payload.get("id").and_then(|v| v.as_str()) == Some(want.as_str())
            })
            .take(limit.max(0) as usize)
            .collect();
        rows.reverse();
        Ok(rows)
    }

    async fn drained_events_for_job(
        &self,
        judged: &Job,
        limit: i64,
    ) -> Result<Option<Vec<boss_core::event::Event>>, JobsError> {
        // Unlike Postgres this adapter has no delivery lag: writers
        // append synchronously under the state and log locks.
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("state lock unavailable".into()))?;
        if state
            .jobs
            .get(&job_key(&judged.id))
            .is_none_or(|job| job.status != judged.status || job.metadata != judged.metadata)
        {
            return Ok(None);
        }
        let recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        let id = judged.id.to_string();
        let mut rows: Vec<_> = recorded
            .iter()
            .rev()
            .filter(|event| event.payload["id"] == id || event.payload["job_id"] == id)
            .take(limit.max(0) as usize)
            .cloned()
            .collect();
        rows.reverse();
        Ok(Some(rows))
    }

    async fn count_builder_history(
        &self,
        kind: &str,
        run: &JobId,
        partition: boss_core::partition::Partition,
        _deadline: tokio::time::Instant,
    ) -> Result<i64, JobsError> {
        let events = self
            .recorded
            .lock()
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        builder_history_in(&events, kind, run, partition)
            .ok_or_else(|| JobsError::Storage("builder history coverage unavailable".into()))
    }

    async fn closure_history(
        &self,
        run: &JobId,
        _deadline: tokio::time::Instant,
    ) -> Result<Option<crate::agent_runs::closure::ClosureHistory>, JobsError> {
        Ok(self.get_job(run).await?.map(|job| {
            crate::agent_runs::closure::ClosureHistory::of(job, &self.recorded_events())
        }))
    }

    async fn recorded_event(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<boss_core::event::Event>, JobsError> {
        let recorded = self
            .recorded
            .lock()
            .map_err(|error| JobsError::Storage(error.to_string()))?;
        Ok(recorded.iter().find(|event| event.id == id).cloned())
    }

    async fn repin_workflow_version_at(
        &self,
        id: &JobId,
        to_version: i32,
        plan: &crate::repin::RepinPlan,
        record: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        // The whole move under one lock — the Pg adapter's transaction,
        // as Rust — and every event built from the rows as they stand
        // afterwards.
        let (repinned, rewritten, inserted, invalidated, mut recorded) = {
            let mut state = self.inner.lock().expect("poisoned");
            let recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            // Validate the entire plan before even its envelope changes.
            // Only the rows the move was judged on, as the Pg adapter asks
            // ([`crate::repin::RepinPlan::stands`]).
            let standing: Vec<_> = state
                .steps
                .iter()
                .filter(|(_, step)| step.job_id == *id)
                .map(|(key, step)| (step.sort_order, step.id, version_of(&state, key)))
                .collect();
            plan.stands(&standing)?;
            for r in &plan.reprojected {
                let key = step_key(&r.step.id);
                let stored = state
                    .steps
                    .get(&key)
                    .ok_or(JobsError::StepNotFound(r.step.id))?;
                if !matches!(stored.status, StepStatus::Completed | StepStatus::Skipped)
                    || r.unskipped
                {
                    crate::qualified_slice::preserve_qualification(
                        &stored.metadata,
                        &r.step.metadata,
                    )?;
                    crate::first_record::preserve(
                        state
                            .first_records
                            .iter()
                            .filter(|((id, _), _)| id == &key)
                            .map(|(_, record)| record),
                        &r.step.metadata,
                    )?;
                }
            }
            for step in &plan.inserted {
                if !state.steps.contains_key(&step_key(&step.id)) {
                    crate::qualified_slice::admit_creation(&step.metadata)?;
                }
            }
            let Some(job) = state.jobs.get_mut(&job_key(id)) else {
                return Err(JobsError::NotFound(*id));
            };
            // A move that writes live rows (un-skipped or inserted) is
            // true only of a packet still walked: one that finished
            // since the move was judged is refused whole, nothing
            // written — the Pg adapter's WHERE, mirrored (review of
            // 28f3f28a, backlog 4c6b4b74).
            if plan.opens_rows() && matches!(job.status, JobStatus::Closed | JobStatus::Cancelled) {
                return Err(JobsError::TerminalJob {
                    id: *id,
                    status: format!("{:?}", job.status).to_lowercase(),
                });
            }
            job.workflow_version = to_version;
            job.metadata = crate::repin::appended(&job.metadata, record);
            let repinned = job.clone();
            let mut rewritten = Vec::new();
            let mut invalidated = Vec::new();
            for r in &plan.reprojected {
                let key = step_key(&r.step.id);
                let Some(stored) = state.steps.get(&key) else {
                    return Err(JobsError::StepNotFound(r.step.id));
                };
                // A row that finished since the plan was read keeps what
                // it ran under; only its place in the list moves. A
                // skipped row the plan re-derived as live is the one
                // exception (backlog 4c6b4b74): it is written pending,
                // with the target's text, like any live row.
                let unskip = r.unskipped && stored.status == StepStatus::Skipped;
                let next = if !unskip
                    && matches!(stored.status, StepStatus::Completed | StepStatus::Skipped)
                {
                    Step {
                        sort_order: r.step.sort_order,
                        ..stored.clone()
                    }
                } else {
                    // A re-projection that moves an open step's text moves
                    // its shape, and kills its live stamps like any edit
                    // (design 87329a13) — or a move to another version
                    // and back would revive them.
                    let mut next = Step {
                        status: if unskip {
                            StepStatus::Pending
                        } else {
                            stored.status
                        },
                        sign_offs: stored.sign_offs.clone(),
                        ..r.step.clone()
                    };
                    let before = stored.shape_hash();
                    invalidated.extend(crate::events::void_stamps_if_moved(
                        stamp, &before, &mut next,
                    ));
                    next
                };
                touch_step(&mut state, key.clone(), stamp.timestamp);
                state.steps.insert(key, next.clone());
                rewritten.push(next);
            }
            let mut inserted = Vec::new();
            for step in &plan.inserted {
                if insert_step_locked(&mut state, step, stamp.timestamp)? {
                    inserted.push(step.clone());
                }
            }
            (repinned, rewritten, inserted, invalidated, recorded)
        };
        let mut events = vec![stamp.event(
            crate::events::JOB_UPDATED,
            serde_json::to_value(&repinned).unwrap_or_default(),
        )];
        events.extend(rewritten.iter().map(|s| {
            stamp.event(
                crate::events::STEP_UPDATED,
                crate::events::step_state_payload(s),
            )
        }));
        events.extend(invalidated);
        events.extend(inserted.iter().map(|s| {
            stamp.event(
                crate::events::STEP_CREATED,
                crate::events::step_state_payload(s),
            )
        }));
        events.push(stamp.event(
            crate::events::JOB_REPINNED,
            crate::repin::repinned_payload(&id.to_string(), record),
        ));
        recorded.extend_from_slice(&events);
        Ok(repinned)
    }

    async fn list_jobs(
        &self,
        filter: &JobFilter,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        validate_job_list_request(filter, limit, offset)?;
        for kind in filter.kind.iter().chain(filter.kinds.iter().flatten()) {
            let held = {
                let state = self.inner.lock().expect("poisoned");
                state.held_lists.get(kind).cloned()
            };
            if let Some(held) = held {
                drop(held.lock().await);
            }
        }
        let mut state = self.inner.lock().expect("poisoned");
        if let Some(kind) = filter
            .kind
            .iter()
            .chain(filter.kinds.iter().flatten())
            .find(|kind| {
                state
                    .unreadable_job_pages
                    .contains(&((*kind).clone(), offset))
            })
        {
            return Err(JobsError::Storage(format!(
                "{kind} list at offset {offset} unreadable (injected by fail_jobs_list)"
            )));
        }
        let ready_jobs = filter.unassigned_ready_step.as_deref().map(|slug| {
            state
                .steps
                .values()
                .filter(|step| {
                    step.spec_slug.as_deref() == Some(slug)
                        && step.status == StepStatus::Ready
                        && step.assignee_id.is_none()
                })
                .map(|step| &step.job_id)
                .collect::<HashSet<_>>()
        });
        let mut jobs: Vec<&Job> = state
            .jobs
            .values()
            .filter(|j| matches_filter(j, filter))
            .filter(|job| ready_jobs.as_ref().is_none_or(|ids| ids.contains(&job.id)))
            .filter(|job| {
                filter.step_completed_since.is_none_or(|cutoff| {
                    state.steps.values().any(|step| {
                        step.job_id == job.id && step.completed_at.is_some_and(|at| at >= cutoff)
                    })
                })
            })
            .collect();
        // Newest first, deterministically. `opened_on` is a DATE, so a
        // busy day is one big tie; break it on the admission instant
        // (desc), then on id (asc) — the same
        // `ORDER BY opened_on DESC, created_at DESC, id` the Pg
        // adapter's list_jobs runs, so a windowed read returns the
        // same page from either store. `Uuid`'s Ord is its byte order,
        // which is how Postgres orders a uuid column.
        jobs.sort_by(|a, b| {
            if filter.oldest_first {
                let admitted = |j: &Job| {
                    j.opened_at
                        .or_else(|| state.job_created_at.get(&job_key(&j.id)).copied())
                };
                return admitted(a)
                    .cmp(&admitted(b))
                    .then_with(|| a.id.inner().as_uuid().cmp(b.id.inner().as_uuid()));
            }
            b.opened_on
                .cmp(&a.opened_on)
                .then_with(|| {
                    let admitted = |j: &Job| state.job_created_at.get(&job_key(&j.id)).copied();
                    admitted(b).cmp(&admitted(a))
                })
                .then_with(|| a.id.inner().as_uuid().cmp(b.id.inner().as_uuid()))
        });
        let total = jobs.len() as i64;
        let page: Vec<Job> = jobs
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .cloned()
            .collect();
        for job in &page {
            *state.times_listed.entry(job_key(&job.id)).or_default() += 1;
        }
        Ok((page, total))
    }

    async fn add_step_at(
        &self,
        step: &Step,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let step = self.stamp_plugin_version(step).await?;
        let (inserted, mut recorded) = {
            let mut state = self.inner.lock().expect("poisoned");
            let recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            (insert_step_locked(&mut state, &step, now)?, recorded)
        };
        if inserted {
            recorded.extend_from_slice(events);
        }
        Ok(())
    }

    async fn get_step(&self, id: &StepId) -> Result<Option<Step>, JobsError> {
        Ok(self.get_step_versioned(id).await?.map(|(step, _)| step))
    }

    async fn get_step_versioned(
        &self,
        id: &StepId,
    ) -> Result<Option<(Step, StepVersion)>, JobsError> {
        let mut state = self.inner.lock().expect("poisoned");
        let key = step_key(id);
        if state.step_write_faults.get(&key) == Some(&StepWriteFault::MovedThenUnreadable) {
            return Err(JobsError::Storage(format!(
                "step {id} unreadable (injected by fault_step_write)"
            )));
        }
        let read = state
            .steps
            .get(&key)
            .cloned()
            .map(|s| (s, version_of(&state, &key)));
        if let Some(patch) = state.merge_after_read.remove(&key)
            && let Some(row) = state.steps.get_mut(&key)
        {
            let mut md = row.metadata.as_object().cloned().unwrap_or_default();
            for (k, v) in patch {
                if v.is_null() {
                    md.remove(&k);
                } else {
                    md.insert(k, v);
                }
            }
            row.metadata = serde_json::Value::Object(md);
            // The merge door's write, so it moves the version as one.
            bump_version(&mut state, &key);
        }
        Ok(read)
    }

    #[cfg(feature = "test-support")]
    async fn update_step_at(
        &self,
        step: &Step,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let protocol = self.resource_protocol(&step.id).await?;
        self.write_step(step, None, None, now, events, protocol.as_ref())
    }

    async fn update_step_if_unchanged_at(
        &self,
        step: &Step,
        read: StepVersion,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let protocol = self.resource_protocol(&step.id).await?;
        self.write_step(step, Some(read), None, now, events, protocol.as_ref())
    }

    async fn update_step_while_open_at(
        &self,
        step: &Step,
        read: StepVersion,
        open: &StepId,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let protocol = self.resource_protocol(&step.id).await?;
        let held = Some(While::Open(open));
        self.write_step(step, Some(read), held, now, events, protocol.as_ref())
    }

    async fn update_step_while_packet_reads_at(
        &self,
        step: &Step,
        read: StepVersion,
        expect: &serde_json::Map<String, serde_json::Value>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let protocol = self.resource_protocol(&step.id).await?;
        let held = Some(While::PacketReads(expect));
        self.write_step(step, Some(read), held, now, events, protocol.as_ref())
    }

    async fn complete_step_from_record_at(
        &self,
        step: &Step,
        judged: JudgedOn<'_>,
        now: chrono::DateTime<chrono::Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let read = judged.steps.get(&step.id).copied();
        let read = read.ok_or(JobsError::StepNotFound(step.id))?;
        let protocol = self.resource_protocol(&step.id).await?;
        let held = Some(While::Judged(judged));
        self.write_step(step, Some(read), held, now, events, protocol.as_ref())
    }

    async fn first_step_record(
        &self,
        id: &StepId,
        key: &str,
    ) -> Result<Option<crate::first_record::FirstRecord>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("state lock unavailable".into()))?;
        Ok(state
            .first_records
            .get(&(step_key(id), key.to_owned()))
            .cloned())
    }

    async fn record_step_metadata_if_unchanged_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        self.record_step_metadata_guarded_at(id, key, value, read, stamp, None)
            .await
    }
    async fn record_step_metadata_guarded_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
    ) -> Result<crate::first_record::FirstRecordResult, JobsError> {
        use crate::first_record::{FirstRecord, FirstRecordResult};
        if !crate::first_record::valid_key(key) {
            return Err(JobsError::Storage("invalid first record key".into()));
        }
        let mut state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("state lock unavailable".into()))?;
        let step_key = step_key(id);
        if let Some(guard) = guard {
            guard.check_job(state.jobs.get(&guard.job().id.to_string()), stamp)?;
        }
        let Some(step) = state.steps.get(&step_key) else {
            return Ok(FirstRecordResult::NotFound);
        };
        if let Some(guard) = guard {
            guard.check_row(version_of(&state, &step_key), id, stamp)?;
        }
        // Checked callers judged authorization on this version, even for replay.
        // Trusted unversioned replay retains its original receipt semantics.
        if read.is_some_and(|read| version_of(&state, &step_key) != read) {
            return Err(JobsError::StepChanged { id: *id });
        }
        let record_key = (step_key.clone(), key.to_owned());
        if let Some(record) = state.first_records.get(&record_key) {
            return Ok(if record.matches(value) {
                FirstRecordResult::Replayed(record.clone())
            } else {
                FirstRecordResult::Conflict {
                    job_id: step.job_id,
                    step_id: *id,
                    key: key.into(),
                }
            });
        }
        if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
            return Ok(FirstRecordResult::Terminal);
        }
        if step.metadata.get(key).is_some() {
            return Ok(FirstRecordResult::Conflict {
                job_id: step.job_id,
                step_id: *id,
                key: key.into(),
            });
        }
        let mut next = step.clone();
        let mut metadata = next.metadata.as_object().cloned().unwrap_or_default();
        metadata.insert(key.into(), value.clone());
        let shape = next.shape_hash();
        crate::qualified_slice::preserve(
            &step.metadata,
            &serde_json::Value::Object(metadata.clone()),
        )?;
        next.metadata = serde_json::Value::Object(metadata);
        let invalidated = crate::events::void_stamps_if_moved(stamp, &shape, &mut next);
        let record = FirstRecord::new(next.job_id, *id, key, value, stamp, uuid::Uuid::new_v4());
        let event = record.event(&next, stamp);
        let state_event = stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&next),
        );
        // Both locks precede mutation: a failed event lock cannot leave an unrecorded row.
        let mut events = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event lock unavailable".into()))?;
        if let Some(guard) = guard {
            guard.check_before_dispatch(stamp)?;
        }
        state.first_records.insert(record_key, record.clone());
        state.steps.insert(step_key.clone(), next);
        touch_step(&mut state, step_key, stamp.timestamp);
        events.push(event);
        events.push(state_event);
        events.extend(invalidated);
        Ok(FirstRecordResult::Recorded(record))
    }

    async fn correct_release_reservation_at(
        &self,
        ask: &crate::release_reservation::Ask,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<crate::release_reservation::Outcome, JobsError> {
        use crate::first_record::FirstRecord;
        use crate::release_reservation::{Decision, Held, Outcome, decide, stated, written};
        let key = crate::car::RELEASER_CORRECTION;
        let mut state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("state lock unavailable".into()))?;
        let approval_id = JobId::from_uuid(ask.approval);
        let Some(packet) = state.jobs.get(&approval_id.to_string()) else {
            return Ok(Outcome::Refused(format!(
                "approval {} names no packet",
                ask.approval
            )));
        };
        let its_steps: Vec<Step> = state
            .steps
            .values()
            .filter(|step| step.job_id == approval_id)
            .cloned()
            .collect();
        let approval = crate::passkey_approval::Approval::of(packet, &its_steps);
        let step_key = step_key(&ask.step);
        let record_key = (step_key.clone(), key.to_owned());
        let (Some(car), Some(step)) = (
            state.jobs.get(&ask.car.to_string()).cloned(),
            state.steps.get(&step_key).cloned(),
        ) else {
            return Err(JobsError::StepNotFound(ask.step));
        };
        let version = version_of(&state, &step_key).scoped_token(&ask.car, &ask.step);
        let held = Held {
            car: &car,
            step: &step,
            version: &version,
            corrected: state.first_records.get(&record_key),
        };
        let value = match decide(ask, &approval, &held) {
            Decision::Answer(outcome) => return Ok(*outcome),
            Decision::Write(value) => value,
        };
        let mut after = written(&step, &value);
        crate::first_record::preserve(
            state
                .first_records
                .iter()
                .filter(|((id, _), _)| id == &step_key)
                .map(|(_, record)| record),
            &after.metadata,
        )?;
        let record = FirstRecord::new(car.id, ask.step, key, &value, stamp, uuid::Uuid::new_v4());
        let events = stated(&step, &mut after, &record, stamp)?;
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event lock unavailable".into()))?;
        state.first_records.insert(record_key, record.clone());
        state.steps.insert(step_key.clone(), after);
        touch_step(&mut state, step_key, stamp.timestamp);
        recorded.extend(events);
        Ok(Outcome::Corrected(record))
    }

    async fn merge_step_metadata_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Step, JobsError> {
        self.merge_step_metadata_guarded_at(id, patch, stamp, None, None)
            .await
    }
    async fn merge_step_metadata_guarded_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Step, JobsError> {
        self.merge_step_metadata_checked_at(id, patch, stamp, guard, expect, None)
            .await
    }
    async fn merge_step_metadata_checked_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        guard: Option<&crate::signer_write::SignerWriteGuard>,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        read: Option<StepVersion>,
    ) -> Result<Step, JobsError> {
        // Mirror the Pg adapter: merge under the lock against the row
        // as it stands, null removes, no other field moves, a terminal
        // row refuses rather than silently freezing, and the
        // STEP_UPDATED event is built from the post-merge row — with
        // the stamps a moved shape killed voided on it, and their
        // invalidation event recorded after it (design 87329a13).
        let (merged, invalidated, mut recorded, event) = {
            let mut state = self
                .inner
                .lock()
                .map_err(|_| JobsError::Storage("state lock unavailable".into()))?;
            let recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let key = step_key(id);
            if read.is_some_and(|read| version_of(&state, &key) != read) {
                return Err(JobsError::StepChanged { id: *id });
            }
            if let Some(guard) = guard {
                guard.check_job(state.jobs.get(&guard.job().id.to_string()), stamp)?;
            }
            if let Some(guard) = guard {
                guard.check_row(version_of(&state, &key), id, stamp)?;
            }
            let records: Vec<_> = state
                .first_records
                .iter()
                .filter(|((id, _), _)| id == &key)
                .map(|(_, record)| record.clone())
                .collect();
            // The claim's original, where a tie over a run must be judged by
            // it (review 1ab829a7 F1).
            let original = state
                .steps
                .get(&key)
                .and_then(|step| {
                    crate::agent_runs::claim_request::original_to_judge(
                        &step.metadata,
                        patch,
                        expect,
                    )
                })
                .and_then(|request| state.station_receipts.get(&request).cloned());
            let Some(step) = state.steps.get_mut(&key) else {
                return Err(JobsError::StepNotFound(*id));
            };
            // The caller's precondition, under the same lock as the
            // write (review 792b871a N1), and before the terminal check,
            // in the Pg adapter's order.
            if let Some(expect) = expect
                && !crate::step_metadata_write::metadata_still_reads(&step.metadata, expect)
            {
                return Err(JobsError::StepChanged { id: *id });
            }
            if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
                return Err(JobsError::TerminalStep {
                    id: *id,
                    status: format!("{:?}", step.status).to_lowercase(),
                });
            }
            let mut md = match &step.metadata {
                serde_json::Value::Object(m) => m.clone(),
                _ => serde_json::Map::new(),
            };
            // The station request goes with the run edge (design 928cb553).
            for (k, v) in crate::agent_runs::claim_request::merge_patch(
                &step.metadata,
                patch,
                expect,
                original.as_deref(),
            ) {
                if v.is_null() {
                    md.remove(&k);
                } else {
                    md.insert(k, v);
                }
            }
            crate::first_record::preserve(records.iter(), &serde_json::Value::Object(md.clone()))?;
            crate::qualified_slice::preserve(
                &step.metadata,
                &serde_json::Value::Object(md.clone()),
            )?;
            crate::flow_resources::preserve_token(
                &step.metadata,
                &serde_json::Value::Object(md.clone()),
            )?;
            if let Some(guard) = guard {
                guard.check_before_dispatch(stamp)?;
            }
            let shape_before = step.shape_hash();
            let mut merged = step.clone();
            merged.metadata = serde_json::Value::Object(md);
            let invalidated =
                crate::events::void_stamps_if_moved(stamp, &shape_before, &mut merged);
            // The packet budget, judged against the metadata as found,
            // before the row moves (backlog 4f8783fb).
            let event = stamp.event(
                crate::events::STEP_UPDATED,
                crate::events::step_state_payload(&merged),
            );
            crate::packet_budget::admit_against(&event, &step.metadata)
                .map_err(JobsError::OverBudget)?;
            *step = merged.clone();
            // Mirrors the SQL's `updated_at = stamp.timestamp`.
            touch_step(&mut state, key, stamp.timestamp);
            (merged, invalidated, recorded, event)
        };
        recorded.push(event);
        recorded.extend(invalidated);
        Ok(merged)
    }

    async fn station_claim_receipt(
        &self,
        request_id: uuid::Uuid,
    ) -> Result<Option<crate::station_claim::SelectionReceipt>, JobsError> {
        let state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("selection state unavailable".into()))?;
        Ok(state.station_receipts.get(&request_id).cloned())
    }

    async fn record_empty_pull(
        &self,
        // Nothing here waits behind another writer, so no budget is spent.
        _ingress: Option<&crate::station_claim::AuthenticatedSelectionIngress>,
        request_id: uuid::Uuid,
        receipt: crate::station_claim::SelectionReceipt,
        event: boss_core::event::Event,
    ) -> Result<crate::station_claim::EmptyPullWrite, JobsError> {
        use crate::station_claim::EmptyPullWrite;

        let mut state = self
            .inner
            .lock()
            .map_err(|_| JobsError::Storage("selection state unavailable".into()))?;
        if let Some(original) = state.station_receipts.get(&request_id) {
            return Ok(EmptyPullWrite::Replayed(original.clone()));
        }
        // Under the state lock, as a claim's receipt and facts are, so no
        // reader sees the receipt without its fact or the fact without it.
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
        state.station_receipts.insert(request_id, receipt.clone());
        recorded.push(event);
        Ok(EmptyPullWrite::Recorded(receipt))
    }

    async fn claim_station_head_at(
        &self,
        context: &crate::station_claim::SelectionContext,
        actor: &str,
        displaceable: &[String],
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<crate::station_claim::SelectionResult, JobsError> {
        #[cfg(feature = "test-support")]
        if self.is_selection_fixture() {
            if let Some(original) = self.station_claim_receipt(context.request_id).await? {
                crate::station_claim::replay(
                    &original,
                    actor,
                    &context.station.name,
                    context.request_id,
                )?;
                return Ok(crate::station_claim::SelectionResult::Replayed(original));
            }
            let protocol = self.resource_protocol(&context.validated_step.id).await?;
            let bay = self
                .bay_count(protocol.as_ref(), &context.validated_step.id, actor)
                .await?;
            let feed_workflows = self
                .feed_workflows_for_claim(
                    &context.validated_step.id,
                    context.claim_station_id().as_deref(),
                )
                .await?;
            return self.claim_station_fixture_at(
                context,
                actor,
                displaceable,
                stamp,
                events,
                protocol.as_ref(),
                bay.as_ref(),
                &feed_workflows,
            );
        }
        self.claim_station_native_at(context, actor, displaceable, stamp, events)
            .await
    }

    async fn claim_step_displacing_with_intent_at(
        &self,
        step_id: &StepId,
        actor: &str,
        displaceable: &[String],
        intent: Option<crate::recovery_hold::ClaimIntent>,
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        let protocol = self.resource_protocol(step_id).await?;
        let bay = self.bay_count(protocol.as_ref(), step_id, actor).await?;
        let station = crate::flow_resources::claim_station_of(events);
        let feed_workflows = self
            .feed_workflows_for_claim(step_id, station.as_deref())
            .await?;
        let (claimed, facts, mut recorded) = {
            let mut state = self.inner.lock().expect("poisoned");
            let mut recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let (mut claimed, mut invalidated) = prepare_claim_in_state(
                &state,
                step_id,
                protocol.as_ref(),
                actor,
                displaceable,
                intent,
                None,
                stamp,
                events,
            )?;
            take_bay_in_state(&state, step_id, actor, bay.as_ref())?;
            let before = state
                .steps
                .get(&step_key(step_id))
                .cloned()
                .ok_or(JobsError::StepNotFound(*step_id))?;
            let feed_pass = self.admit_builder_feed_in_state(
                &state,
                &before,
                station.as_deref(),
                &feed_workflows,
                stamp.timestamp,
            )?;
            let mut pools = self.resource_pools.resource_lock()?;
            let resource = match crate::flow_resources_memory::prepare(
                &pools,
                &before,
                protocol.as_ref(),
                actor,
                self.claimant(actor),
                &self.station_rows,
                station.as_deref(),
                state.jobs.get(&job_key(&before.job_id)),
                &|kept| kept_slot_awaited(&state, kept),
                stamp.timestamp,
            ) {
                Ok(claim) => claim,
                Err(JobsError::ResourceRefused(reason)) => {
                    let (refused, facts) =
                        crate::flow_resources::refused_step(&before, &reason, stamp)?;
                    state.steps.insert(step_key(step_id), refused);
                    touch_step(&mut state, step_key(step_id), stamp.timestamp);
                    recorded.extend(facts);
                    return Err(JobsError::ResourceRefused(reason));
                }
                Err(error) => return Err(error),
            };
            let fresh = crate::flow_resources_memory::attach(&mut claimed, resource.as_ref())?;
            if let Some(pass) = feed_pass {
                crate::station_feed::record_pass(&mut claimed, pass);
            }
            if resource.is_some() {
                claimed.sign_offs = before.sign_offs.clone();
                invalidated =
                    crate::events::void_stamps_if_moved(stamp, &before.shape_hash(), &mut claimed);
            }
            let mut facts = crate::flow_resources::claim_state_events(
                events,
                &claimed,
                stamp,
                resource.is_some(),
                intent,
            )?;
            facts.extend(invalidated);
            if fresh && let Some(claim) = &resource {
                facts.push(crate::flow_resources::reserved_event(
                    claim, &claimed, stamp,
                ));
            }
            if let Some(claim) = &resource {
                crate::flow_resources_memory::apply(&mut pools, claim);
            }
            state.steps.insert(step_key(step_id), claimed.clone());
            touch_step(&mut state, step_key(step_id), stamp.timestamp);
            (claimed, facts, recorded)
        };
        recorded.extend(facts);
        Ok(claimed)
    }

    async fn append_sign_off(
        &self,
        step_id: &StepId,
        stamp: &boss_core::job::SignOffStamp,
        event_stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        let (written, mut recorded) = {
            let mut state = self.inner.lock().expect("poisoned");
            let recorded = self
                .recorded
                .lock()
                .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
            let key = step_key(step_id);
            let Some(existing) = state.steps.get_mut(&key) else {
                return Err(JobsError::StepNotFound(*step_id));
            };
            // The stamp lands only on the shape it signs, judged under
            // the lock the push writes through (backlog 4174c4a9).
            let current = existing.shape_hash();
            if current != stamp.shape_hash {
                return Err(JobsError::StampOffShape {
                    id: *step_id,
                    signed: stamp.shape_hash.clone(),
                    current,
                });
            }
            // A ticket stamps its step once (backlog 3977b3d2): its
            // nonce on any stamp here, live or voided, is a replay.
            if let Some(nonce) = spent_nonce(&existing.sign_offs, stamp) {
                return Err(JobsError::NonceSpent {
                    id: *step_id,
                    nonce,
                });
            }
            existing.sign_offs.push(stamp.clone());
            let written = existing.clone();
            // Mirrors the sign-off UPDATE's `updated_at = $3`.
            touch_step(&mut state, key, event_stamp.timestamp);
            (written, recorded)
        };
        // The row as the append left it, recorded before the caller's
        // marker — the Pg adapter's order (backlog f146a13a).
        recorded.push(event_stamp.event(
            crate::events::STEP_UPDATED,
            crate::events::step_state_payload(&written),
        ));
        recorded.extend_from_slice(events);
        Ok(())
    }

    async fn record_events(&self, events: &[boss_core::event::Event]) -> Result<(), JobsError> {
        self.record_all(events);
        Ok(())
    }

    async fn record_estate_comparison_once(
        &self,
        observation: uuid::Uuid,
        event: &boss_core::event::Event,
    ) -> Result<bool, JobsError> {
        let mut recorded = self
            .recorded
            .lock()
            .map_err(|_| JobsError::Storage("comparison record lock poisoned".into()))?;
        let id = observation.to_string();
        if recorded.iter().any(|e| {
            e.kind == crate::events::ESTATE_COMPARED
                && e.payload
                    .get("observation_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(id.as_str())
        }) {
            return Ok(false);
        }
        recorded.push(event.clone());
        Ok(true)
    }

    /// This adapter holds no step-plugin registry, so no plugin serves
    /// any kind: 0, which is what its step insert stores (backlog
    /// aba364fe).
    async fn active_step_plugin_version(&self, _kind: &str) -> Result<i32, JobsError> {
        Ok(0)
    }

    async fn list_steps(&self, job_id: &JobId) -> Result<Vec<Step>, JobsError> {
        {
            let mut state = self.inner.lock().expect("poisoned");
            let alone = state.steps_reads_alone.entry(job_id.to_string());
            *alone.or_default() += 1;
        }
        let steps = self.list_steps_versioned(job_id).await?;
        Ok(steps.into_iter().map(|(step, _)| step).collect())
    }

    /// The port's own answer, read past [`Self::list_steps`] so that
    /// [`InMemoryJobs::steps_reads_alone`] counts no packet read here.
    async fn list_steps_for_jobs(&self, job_ids: &[JobId]) -> Result<Vec<Step>, JobsError> {
        let mut ids = job_ids.to_vec();
        ids.sort_by_key(|id| *id.inner().as_uuid());
        ids.dedup();
        let mut steps = Vec::new();
        for id in ids {
            let read = self.list_steps_versioned(&id).await?;
            steps.extend(read.into_iter().map(|(step, _)| step));
        }
        Ok(steps)
    }

    async fn open_feed_runs(&self) -> Result<Vec<crate::station_feed::OpenFeedRun>, JobsError> {
        use crate::agent_budget::RUN_KIND;
        use crate::station_feed::OpenFeedRun;

        let mut state = self.inner.lock().expect("poisoned");
        if state
            .unreadable_job_pages
            .contains(&(RUN_KIND.to_owned(), 0))
        {
            return Err(JobsError::Storage("open agent-run list unreadable".into()));
        }
        let ids: BTreeSet<_> = state
            .jobs
            .iter()
            .filter(|(_, job)| job.kind == RUN_KIND && job.status == JobStatus::Open)
            .map(|(key, _)| key.clone())
            .collect();
        for id in &ids {
            note_steps_read(&mut state, id)?;
        }
        let mut building = HashMap::<String, Vec<&Step>>::new();
        let mut steps: Vec<&Step> = state.steps.values().collect();
        steps.sort_by_key(|step| (step.sort_order, step.id.to_string()));
        for step in steps {
            let id = step.job_id.to_string();
            if !ids.contains(&id) {
                continue;
            }
            let rows = building.entry(id).or_default();
            match step.spec_slug.as_deref() {
                Some(crate::car_release::BUILDING_SLUG)
                    if rows
                        .iter()
                        .filter(|row| {
                            row.spec_slug.as_deref() == Some(crate::car_release::BUILDING_SLUG)
                        })
                        .count()
                        < 2 =>
                {
                    rows.push(step)
                }
                // The verdict carries an urgent pass past the building
                // (review a60f68f4 F1), read as the PostgreSQL adapter does.
                Some(crate::station_feed::VERDICT_SLUG) => rows.push(step),
                _ => {}
            }
        }
        Ok(ids
            .iter()
            .map(|id| (id, &state.jobs[id]))
            .map(|(id, job)| OpenFeedRun::from_rows(job, building.remove(id).unwrap_or_default()))
            .collect())
    }

    async fn list_steps_versioned(
        &self,
        job_id: &JobId,
    ) -> Result<Vec<(Step, StepVersion)>, JobsError> {
        let mut state = self.inner.lock().expect("poisoned");
        let job_key = job_id.to_string();
        note_steps_read(&mut state, &job_key)?;
        let mut steps: Vec<(Step, StepVersion)> = state
            .steps
            .iter()
            .filter(|(_, s)| s.job_id.to_string() == job_key)
            .map(|(key, s)| (s.clone(), version_of(&state, key)))
            .collect();
        steps.sort_by_key(|(s, _)| s.sort_order);
        Ok(steps)
    }

    async fn queue_age(
        &self,
        scope: &crate::port::JobScope,
    ) -> Result<Vec<crate::port::QueueAgeRow>, JobsError> {
        // Scope + open-status through `matches_filter`, so the lens
        // and `list_jobs` cannot disagree about whose packets these
        // are (CLAUDE.md §9a — one definition of the scope rule).
        let filter = JobFilter {
            status: Some(JobStatus::Open),
            scope: scope.clone(),
            ..Default::default()
        };
        let state = self.inner.lock().expect("poisoned");
        if state.unreadable_queue_age {
            return Err(JobsError::Storage(
                "queue-age rows unreadable (injected by fail_queue_age)".into(),
            ));
        }
        let mut rows: Vec<crate::port::QueueAgeRow> = state
            .steps
            .values()
            .filter(|s| matches!(s.status, StepStatus::Ready | StepStatus::Active))
            .filter_map(|s| {
                let job = state.jobs.get(&job_key(&s.job_id))?;
                if !matches_filter(job, &filter) {
                    return None;
                }
                let key = step_key(&s.id);
                // Ready flip when recorded; last-write lower bound
                // otherwise — COALESCE(became_ready_at, updated_at).
                let (since, exact) = match (
                    state.step_ready_at.get(&key),
                    state.step_touched_at.get(&key),
                ) {
                    (Some(at), _) => (*at, true),
                    (None, Some(at)) => (*at, false),
                    // Unreachable through the port: every step write
                    // stamps `step_touched_at`. A step with neither
                    // stamp has no honest age, so it has no row.
                    (None, None) => return None,
                };
                Some(crate::port::QueueAgeRow {
                    job_id: s.job_id,
                    job_kind: job.kind.clone(),
                    job_title: job.title.clone(),
                    step_id: s.id,
                    spec_slug: s.spec_slug.clone(),
                    step_title: s.title.clone(),
                    status: s.status,
                    assignee_id: s.assignee_id.clone(),
                    partition: job.partition,
                    since,
                    exact,
                })
            })
            .collect();
        // Longest-waiting first; step id as the deterministic
        // tiebreak, matching the SQL's `ORDER BY since, s.id`.
        rows.sort_by(|a, b| {
            a.since
                .cmp(&b.since)
                .then_with(|| a.step_id.to_string().cmp(&b.step_id.to_string()))
        });
        Ok(rows)
    }

    async fn station_window_packets(
        &self,
        since: DateTime<Utc>,
        scope: &crate::port::JobScope,
    ) -> Result<Vec<std::sync::Arc<crate::station_window::WindowPacket>>, JobsError> {
        // Scope through `matches_filter`, as `queue_age` reads it, and
        // the ready flip from the same mirror of `became_ready_at`.
        let filter = JobFilter {
            scope: scope.clone(),
            ..Default::default()
        };
        let state = self.inner.lock().expect("poisoned");
        let ready = |s: &Step| state.step_ready_at.get(&step_key(&s.id)).copied();
        let touched: std::collections::HashSet<JobId> = state
            .steps
            .values()
            .filter(|s| {
                ready(s).is_some_and(|t| t >= since) || s.completed_at.is_some_and(|t| t >= since)
            })
            .map(|s| s.job_id)
            .collect();
        let jobs: Vec<Job> = touched
            .iter()
            .filter_map(|id| state.jobs.get(&job_key(id)))
            .filter(|job| matches_filter(job, &filter))
            .cloned()
            .collect();
        let mut steps: Vec<Step> = state
            .steps
            .values()
            .filter(|s| touched.contains(&s.job_id))
            .cloned()
            .collect();
        steps.sort_by_key(|s| s.sort_order);
        Ok(crate::station_window::packets_of(jobs, steps, |id| {
            state.step_ready_at.get(&step_key(id)).copied()
        })
        .into_iter()
        .map(std::sync::Arc::new)
        .collect())
    }

    async fn count_in_flight_steps_by_kind(&self, step_kind: &str) -> Result<i64, JobsError> {
        let state = self.inner.lock().expect("poisoned");
        let n = state
            .steps
            .values()
            .filter(|s| s.kind == step_kind)
            .filter(|s| {
                // Non-terminal = occupies the resource. v2 has no
                // Blocked; the pre-execution + in-flight set is
                // Pending | Ready | Active.
                matches!(
                    s.status,
                    StepStatus::Pending | StepStatus::Ready | StepStatus::Active,
                )
            })
            .count();
        Ok(n as i64)
    }

    async fn count_open_jobs_for_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<i64, JobsError> {
        let state = self.inner.lock().expect("poisoned");
        let n = state
            .jobs
            .values()
            .filter(|j| j.kind == kind && j.workflow_version == version)
            // Same predicate as the Pg adapter's
            // `status NOT IN ('closed','cancelled')`.
            .filter(|j| !matches!(j.status, JobStatus::Closed | JobStatus::Cancelled))
            .count();
        Ok(n as i64)
    }

    async fn jobs_pinned_to_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<crate::port::PinnedJobs, JobsError> {
        let state = self.inner.lock().expect("poisoned");
        Ok(pinned_to_workflow_locked(&state, kind, version))
    }

    async fn count_jobs_by_kind(
        &self,
        status: Option<JobStatus>,
        scope: &JobScope,
    ) -> Result<Vec<(String, i64)>, JobsError> {
        // Status + scope through `matches_filter`, so these counts and
        // `list_jobs`'s totals cannot disagree about whose packets they
        // are (CLAUDE.md §9a — one definition of the scope rule).
        let filter = JobFilter {
            status,
            scope: scope.clone(),
            ..Default::default()
        };
        let state = self.inner.lock().expect("poisoned");
        let mut counts: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
        for job in state.jobs.values().filter(|j| matches_filter(j, &filter)) {
            *counts.entry(job.kind.clone()).or_insert(0) += 1;
        }
        Ok(counts.into_iter().collect())
    }

    async fn resolve_blockers(
        &self,
        ids: &[StepId],
    ) -> Result<Vec<(StepId, StepStatus)>, JobsError> {
        let state = self.inner.lock().expect("poisoned");
        let mut results = Vec::new();
        for id in ids {
            if let Some(step) = state.steps.get(&step_key(id)) {
                results.push((step.id, step.status));
            }
        }
        Ok(results)
    }

    async fn record_step_write_refusal_at(
        &self,
        refusal: &crate::refusals::StepWriteRefusal,
        now: DateTime<Utc>,
    ) -> Result<(), JobsError> {
        let mut refusals = self.refusals.lock().expect("poisoned");
        // BIGSERIAL starts at 1, so the in-memory ids match what a
        // caller reading either adapter would see.
        let id = refusals.len() as i64 + 1;
        refusals.push(crate::refusals::RecordedRefusal {
            id,
            refused_at: now,
            refusal: refusal.clone(),
        });
        Ok(())
    }

    async fn step_write_refusals(
        &self,
        limit: i64,
    ) -> Result<Vec<crate::refusals::RecordedRefusal>, JobsError> {
        let refusals = self.refusals.lock().expect("poisoned");
        Ok(refusals
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }
}

/// Check if all blockers for a step are satisfied (done or skipped).
pub fn blockers_satisfied(statuses: &[(StepId, StepStatus)]) -> bool {
    statuses
        .iter()
        .all(|(_, s)| matches!(s, StepStatus::Completed | StepStatus::Skipped))
}

/// Compute the job status from its steps.
///
/// v2 has no per-step Blocked state, so a Job is `Open` until every
/// step reaches a terminal state (`Completed` / `Skipped`) with every
/// sign-off it requires collected, at which point it's `Closed`.
/// External pauses are a dispatcher concern, not a derived status here.
pub use crate::registry::compute_job_status;

/// A claim's bay count, prepared by `InMemoryJobs::bay_count`: the
/// station, its bays, and the pinned spec of each `(kind, version)` the
/// claimant's holds were pinned to when it was read (`None`: a version
/// the registry no longer holds, which declares nothing).
struct BayCount {
    station: String,
    bays: i32,
    specs: std::collections::BTreeMap<(String, i32), Option<crate::registry::WorkflowSpec>>,
}

/// `hold` with its packet when it is one of `actor`'s holds a bay count
/// reads: ACTIVE, held by `actor` by exact spelling, on an open packet,
/// and not the claimed step — the rows the Pg adapter's count and the
/// door's `list_assignments` read.
fn bay_hold<'s>(
    state: &'s State,
    hold: &'s Step,
    claimed: &StepId,
    actor: &str,
) -> Option<(&'s Job, &'s Step)> {
    if hold.status != StepStatus::Active
        || hold.assignee_id.as_deref() != Some(actor)
        || hold.id == *claimed
    {
        return None;
    }
    let job = state.jobs.get(&job_key(&hold.job_id))?;
    (job.status == JobStatus::Open).then_some((job, hold))
}

/// The bay count inside the claim's write (backlog 5a571b1a), under the
/// state lock the claim then writes through, so two concurrent claims
/// cannot both see the last bay free. A hold whose pinned version was
/// not read beforehand began after the count was prepared; it is not
/// counted short — the claim is refused and may be sent again.
fn take_bay_in_state(
    state: &State,
    claimed: &StepId,
    actor: &str,
    count: Option<&BayCount>,
) -> Result<(), JobsError> {
    let Some(count) = count else {
        return Ok(());
    };
    let mut occupied = 0u32;
    for (job, hold) in state
        .steps
        .values()
        .filter_map(|hold| bay_hold(state, hold, claimed, actor))
    {
        let Some(spec) = count.specs.get(&(job.kind.clone(), job.workflow_version)) else {
            return Err(JobsError::Storage(format!(
                "{actor} took a hold on {}@{} after this claim's count of {}'s bays was \
                 prepared; it is not counted short — claim again",
                job.kind, job.workflow_version, count.station
            )));
        };
        if crate::step_executor::occupies_bay(
            spec.as_ref(),
            hold.spec_slug.as_deref(),
            &count.station,
        ) {
            occupied = occupied.saturating_add(1);
        }
    }
    crate::step_executor::take_bay(&count.station, occupied, count.bays)
}

fn prepare_claim_in_state(
    state: &State,
    step_id: &StepId,
    protocol: Option<&crate::registry::WorkflowSpec>,
    actor: &str,
    displaceable: &[String],
    intent: Option<crate::recovery_hold::ClaimIntent>,
    request: Option<uuid::Uuid>,
    stamp: &boss_core::publisher::EventStamp,
    events: &[boss_core::event::Event],
) -> Result<(Step, Option<boss_core::event::Event>), JobsError> {
    let key = step_key(step_id);
    let records: Vec<_> = state
        .first_records
        .iter()
        .filter(|((id, _), _)| id == &key)
        .map(|(_, record)| record.clone())
        .collect();
    for event in events
        .iter()
        .filter(|event| event.kind == crate::events::STEP_UPDATED)
    {
        crate::first_record::preserve(
            records.iter(),
            event
                .payload
                .get("metadata")
                .unwrap_or(&serde_json::Value::Null),
        )?;
    }
    let Some(mut existing) = state.steps.get(&key).cloned() else {
        return Err(JobsError::StepNotFound(*step_id));
    };
    // Exact spelling only: no alias admission here, unlike the
    // Pg adapter — the port doc on `claim_step_at` states the
    // gap (backlog 28dcc735).
    let held_by_actor = existing.assignee_id.as_deref() == Some(actor);
    // A Ready step held by a holder the route named displaceable
    // is free to this claim (backlog 5d1c0b7a) — the same rule
    // as the Pg WHERE clause, by exact spelling in both.
    let displaced = existing
        .assignee_id
        .as_ref()
        .is_some_and(|h| displaceable.contains(h));
    let claimable = existing.status == StepStatus::Ready
        && (existing.assignee_id.is_none() || held_by_actor || displaced);
    let idempotent = existing.status == StepStatus::Active && held_by_actor;
    if !claimable && !idempotent {
        return Err(JobsError::ClaimConflict {
            holder: existing.assignee_id.clone(),
            status: format!("{:?}", existing.status).to_lowercase(),
        });
    }
    let job = state
        .jobs
        .get(&job_key(&existing.job_id))
        .ok_or(JobsError::NotFound(existing.job_id))?;
    if let Some(intent) = intent {
        crate::recovery_hold::admit_claim(&job.metadata, stamp.timestamp, intent)?;
    }
    crate::qualified_slice::admit(job, &existing, protocol)?;
    crate::block::admit_claim(job)?;
    // A new holder does not inherit the previous run's edge
    // (9562f6df). No alias table here, so the holder is `actor`
    // exactly — the Pg adapter admits its aliases too.
    let shape_before = existing.shape_hash();
    let before = existing.clone();
    if crate::agent_runs::claim_changes_holder(existing.assignee_id.as_deref(), actor, &[]) {
        let next = crate::agent_runs::without_edge(&existing.metadata);
        crate::first_record::preserve(records.iter(), &next)?;
        existing.metadata = next;
    }
    // The station request this claim is made under (design 928cb553 D1).
    existing.metadata =
        crate::agent_runs::claim_request::claimed_under(&before, &existing.metadata, request);
    existing.assignee_id = Some(actor.to_string());
    existing.status = StepStatus::Active;
    // A claimed step is no longer held for resources (44e1e770 C3).
    existing.metadata = crate::held_for_resources::without(&existing.metadata);
    // Nor passed over by station pulls (review 487bd417 B2).
    existing.metadata = crate::step_release::without_pull_refusal(&existing.metadata);
    existing.metadata = crate::records_before_claim::closed_by_claim(
        &existing.metadata,
        &serde_json::to_value(stamp.timestamp).unwrap_or_default(),
    );
    // The edge is inside the shape, so dropping it is an edit of
    // the signed content, and it voids like one (backlog
    // 4174c4a9) — or writing the edge back would revive them.
    let invalidated = crate::events::void_stamps_if_moved(stamp, &shape_before, &mut existing);
    let claimed = existing.clone();
    Ok((claimed, invalidated))
}

impl InMemoryJobs {
    async fn translate_packet_impl(
        &self,
        request: &crate::packet_translation::Request,
        command: Option<&crate::packet_translation::command::Command>,
        stamp: &boss_core::publisher::EventStamp,
        prepare_until: tokio::time::Instant,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<crate::packet_translation::command::Execution, crate::packet_translation::Error>
    {
        if let Some(command) = command {
            command
                .validate()
                .map_err(crate::packet_translation::Error::NotWritten)?;
            if let Some(prior) = tokio::time::timeout_at(
                prepare_until,
                self.packet_translation_receipt(
                    &command.request.translation.basis.source,
                    &stamp.actor().to_string(),
                    command.idempotency_key,
                ),
            )
            .await
            .map_err(|_| {
                crate::packet_translation::Error::NotWritten(JobsError::Storage(
                    crate::packet_translation::PREPARATION_EXPIRED.into(),
                ))
            })?
            .map_err(crate::packet_translation::Error::NotWritten)?
            {
                let same = prior
                    .matches(command, &stamp.actor().to_string())
                    .map_err(crate::packet_translation::Error::NotWritten)?;
                return Ok(if same {
                    crate::packet_translation::command::Execution {
                        outcome: crate::packet_translation::Outcome::Replayed,
                        receipt: Some(prior),
                    }
                } else {
                    crate::packet_translation::Outcome::Refused(
                        crate::packet_translation::Refusal::Changed,
                    )
                    .into()
                });
            }
        }
        async {
            use crate::packet_translation::{self as pt, Decision, Outcome};
            let check_deadline = || {
                if tokio::time::Instant::now() >= prepare_until {
                    Err(JobsError::Storage(pt::PREPARATION_EXPIRED.into()))
                } else {
                    Ok(())
                }
            };
            check_deadline()?;
            let t = &request.translation;
            // The successor's lock-free checks and stamps, as admission
            // takes them, and the source's pinned metadata declaration, as
            // the close takes it; refused here, nothing is judged or written.
            let (stamped, declaration) = tokio::time::timeout_at(prepare_until, async {
                let stamped = self
                    .prepare_admission(
                        &t.successor,
                        &t.successor_steps,
                        &request.successor_step_events,
                    )
                    .await?;
                let declaration = self.metadata_declaration(&t.basis.source).await?;
                Ok::<_, JobsError>((stamped, declaration))
            })
            .await
            .map_err(|_| JobsError::Storage(pt::PREPARATION_EXPIRED.into()))??;
            let now = stamp.timestamp;
            let mut recorded = Vec::new();
            let (outcome, mut event_log) = {
                let mut state = self.inner.lock().expect("poisoned");
                let event_log = self
                    .recorded
                    .lock()
                    .map_err(|_| JobsError::Storage("event log unavailable".into()))?;
                let source_key = job_key(&t.basis.source);
                if state.unreadable_jobs.contains(&source_key)
                    || state.unreadable_steps.contains(&source_key)
                {
                    return Err(JobsError::Storage(format!(
                        "packet {} unreadable (injected)",
                        t.basis.source
                    )));
                }
                if let Some(command) = command
                    && let Some(prior) = state.translation_receipts.get(&(
                        source_key.clone(),
                        stamp.actor().to_string(),
                        command.idempotency_key,
                    ))
                {
                    return Ok(if prior.matches(command, &stamp.actor().to_string())? {
                        crate::packet_translation::command::Execution {
                            outcome: Outcome::Replayed,
                            receipt: Some(prior.clone()),
                        }
                    } else {
                        Outcome::Refused(pt::Refusal::Changed).into()
                    });
                }
                let source = state.jobs.get(&source_key).cloned();
                let steps: Vec<(Step, StepVersion)> = sorted_steps(
                    state
                        .steps
                        .values()
                        .filter(|s| s.job_id == t.basis.source)
                        .cloned(),
                )
                .into_iter()
                .map(|s| {
                    let version = version_of(&state, &step_key(&s.id));
                    (s, version)
                })
                .collect();
                let standing = state.jobs.get(&job_key(&t.successor.id)).cloned();
                check_deadline()?;
                let writes = match pt::decide(
                    t,
                    source.as_ref(),
                    &steps,
                    standing.as_ref(),
                    stamp.actor(),
                    now,
                ) {
                    Decision::Translate(writes) => writes,
                    Decision::Replayed => {
                        return Ok(if command.is_some() {
                            Outcome::Refused(pt::Refusal::Changed)
                        } else {
                            Outcome::Replayed
                        }
                        .into());
                    }
                    Decision::Refused(refusal) => return Ok(Outcome::Refused(refusal).into()),
                };
                let merged = writes.merged(t);
                let before = &source
                    .as_ref()
                    .ok_or(JobsError::NotFound(t.basis.source))?
                    .metadata;
                crate::metadata_immutability::patch(before, &merged)
                    .map_err(JobsError::ImmutableMetadata)?;
                if let Some((kind, version, schema)) = declaration {
                    if writes.source.kind != kind || writes.source.workflow_version != version {
                        return Err(JobsError::JobChanged { id: t.basis.source });
                    }
                    crate::metadata_immutability::validate_protocol(
                        &schema,
                        before,
                        &writes.source.metadata,
                        None,
                    )
                    .map_err(JobsError::ImmutableMetadata)?;
                }
                // Every event is built before the first row moves, so a
                // refused one leaves the state as it was read.
                let close = crate::packet_budget::close_event(stamp, &writes.source, &merged)
                    .map_err(JobsError::OverBudget)?;
                if t.successor_steps
                    .iter()
                    .any(|step| state.steps.contains_key(&step_key(&step.id)))
                {
                    return Err(JobsError::Storage(pt::OCCUPIED_SUCCESSOR_STEP.into()));
                }
                let mut source_events: Vec<_> = writes
                    .steps
                    .iter()
                    .map(|step| {
                        stamp.event(
                            crate::events::STEP_UPDATED,
                            crate::events::step_state_payload(step),
                        )
                    })
                    .collect();
                source_events.push(close);
                source_events.extend(markers(&writes.source));
                let receipt = if let Some(command) = command {
                    let (_, mut all) = crate::port::admission_birth(
                        &t.successor,
                        &stamped,
                        now,
                        &request.successor_job_events,
                        &request.successor_step_events,
                    )?;
                    all.extend(request.successor_step_events.clone());
                    all.extend(source_events.clone());
                    Some(pt::command::record(
                        command,
                        stamp,
                        &writes,
                        source.as_ref().ok_or(JobsError::NotFound(t.basis.source))?,
                        &steps,
                        &all,
                    )?)
                } else {
                    None
                };
                check_deadline()?;
                let admission = admit_locked(
                    &mut state,
                    &t.successor,
                    &stamped,
                    now,
                    &request.successor_job_events,
                    &request.successor_step_events,
                    &mut recorded,
                )?;
                // The existence read above was under this lock.
                if admission != Admission::Admitted {
                    return Err(JobsError::Storage(format!(
                        "successor {} appeared under the translation lock",
                        t.successor.id
                    )));
                }
                for step in &writes.steps {
                    let key = step_key(&step.id);
                    state.steps.insert(key.clone(), step.clone());
                    touch_step(&mut state, key, now);
                }
                state.jobs.insert(source_key.clone(), writes.source.clone());
                recorded.extend(source_events);
                let original = receipt.map(|(receipt, marker)| {
                    recorded.extend(marker);
                    state.translation_receipts.insert(
                        (
                            source_key.clone(),
                            receipt.actor.clone(),
                            receipt.command.idempotency_key,
                        ),
                        receipt.clone(),
                    );
                    receipt
                });
                (
                    pt::command::Execution {
                        outcome: Outcome::Translated {
                            source: Box::new(writes.source.clone()),
                            successor: t.successor.id,
                        },
                        receipt: original,
                    },
                    event_log,
                )
            };
            event_log.extend(recorded);
            Ok(outcome)
        }
        .await
        .map_err(crate::packet_translation::Error::NotWritten)
    }
}

#[cfg(test)]
mod tests {
    use boss_core::job::{Priority, Subject};
    use boss_core::partition::Partition;
    use chrono::{NaiveDate, TimeZone};

    use super::*;
    use crate::port::DepartmentFilter;

    /// A MERGE WITH A PRECONDITION LANDS ONLY ON THE ROW IT WAS JUDGED
    /// ON (review 792b871a N1). The release door judges a car, then
    /// writes `{hold: null, release}`; a hold rewritten between that read
    /// and the write must not be lifted. The precondition (`hold`,
    /// `hold_sha` as read) is judged under the same lock as the write: a
    /// row that no longer reads so is refused as `StepChanged`, with
    /// neither row nor event written; an unrelated key written since
    /// does not refuse it. The Pg half:
    /// `tests/a_release_lifts_only_the_hold_it_read_pg.rs`.
    #[tokio::test]
    async fn a_merge_with_a_precondition_lands_only_on_the_row_it_read() {
        let repo = InMemoryJobs::new();
        let job = Job::new(
            "ship-a-change",
            Subject::new("custom", "car"),
            "A held car",
            "automation:test",
            Priority::Standard,
            test_date(),
        );
        repo.create_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Open for review", 0);
        step.metadata = serde_json::json!({"hold": "trust-boundary car", "hold_sha": "h1"});
        repo.add_step(&step).await.unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );
        let obj = |v: serde_json::Value| v.as_object().cloned().unwrap();
        let as_read = obj(serde_json::json!({"hold": "trust-boundary car", "hold_sha": "h1"}));
        let release = obj(serde_json::json!({"hold": null, "release": {"sha": "h1"}}));

        // A person's `boss hold` lands after the read, keeping the head.
        let hand = obj(serde_json::json!({"hold": "David reads it first"}));
        repo.merge_step_metadata_at(&step.id, &hand, &stamp)
            .await
            .unwrap();
        let before = repo.recorded_events().len();
        let refused = repo
            .merge_step_metadata_guarded_at(&step.id, &release, &stamp, None, Some(&as_read))
            .await;
        assert!(
            matches!(refused, Err(JobsError::StepChanged { .. })),
            "{refused:?}"
        );
        let now = repo.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(now.metadata["hold"], "David reads it first", "not lifted");
        assert!(now.metadata.get("release").is_none(), "nothing written");
        assert_eq!(repo.recorded_events().len(), before, "no event");

        // Judged on the row as it stands, with an unrelated key written
        // since, the same write lands.
        let note = obj(serde_json::json!({"note": "unrelated"}));
        repo.merge_step_metadata_at(&step.id, &note, &stamp)
            .await
            .unwrap();
        let as_read_now =
            obj(serde_json::json!({"hold": "David reads it first", "hold_sha": "h1"}));
        let landed = repo
            .merge_step_metadata_guarded_at(&step.id, &release, &stamp, None, Some(&as_read_now))
            .await
            .expect("lands on the row it read");
        assert!(landed.metadata.get("hold").is_none(), "{}", landed.metadata);
        assert_eq!(landed.metadata["release"]["sha"], "h1");
    }

    #[tokio::test]
    async fn first_record_admission_cannot_expose_rows_without_their_events() {
        for graph in [false, true] {
            let repo = std::sync::Arc::new(InMemoryJobs::new());
            let job = Job::new(
                "user-feedback",
                Subject::new("custom", "admit-log"),
                "Atomic admission",
                "automation:test",
                Priority::Standard,
                test_date(),
            );
            let step = Step::new(job.id, "task", "Record", 0);
            if !graph {
                repo.create_job(&job).await.unwrap();
            }
            let poison = repo.clone();
            assert!(
                std::thread::spawn(move || {
                    let _guard = poison.recorded.lock().unwrap();
                    panic!("injected event-log failure");
                })
                .join()
                .is_err()
            );
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("test".into()),
            );
            let step_event = stamp.event(
                crate::events::STEP_CREATED,
                crate::events::step_state_payload(&step),
            );
            let result = if graph {
                repo.create_job_with_steps_at(
                    &job,
                    std::slice::from_ref(&step),
                    stamp.timestamp,
                    &[stamp.event(
                        crate::events::JOB_CREATED,
                        serde_json::to_value(&job).unwrap(),
                    )],
                    &[step_event],
                )
                .await
                .map(|_| ())
            } else {
                repo.add_step_at(&step, stamp.timestamp, &[step_event])
                    .await
            };
            assert!(
                result.is_err(),
                "admission cannot expose rows whose event log is unavailable"
            );
            assert!(repo.get_step(&step.id).await.unwrap().is_none());
            if graph {
                assert!(repo.get_job(&job.id).await.unwrap().is_none());
            }
        }
    }

    /// A move writes only onto the rows it was planned from (backlog
    /// 6fd57e46): a step added since refuses it whole.
    #[tokio::test]
    async fn a_move_is_refused_when_the_packet_holds_a_step_it_did_not_read() {
        let repo = InMemoryJobs::new();
        let job = Job::new(
            "user-feedback",
            Subject::new("custom", "moved"),
            "A moved packet",
            "automation:test",
            Priority::Standard,
            test_date(),
        );
        repo.create_job(&job).await.unwrap();
        let steps = [
            Step::new(job.id, "task", "Read", 0),
            Step::new(job.id, "task", "Admitted since", 1),
            Step::new(job.id, "task", "Admitted last", 2),
        ];
        for step in &steps {
            repo.add_step(step).await.unwrap();
        }
        // A step of another packet is no reason to refuse.
        let other = Job {
            id: JobId::new(),
            ..job.clone()
        };
        repo.create_job(&other).await.unwrap();
        repo.add_step(&Step::new(other.id, "task", "Elsewhere", 0))
            .await
            .unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );
        let record = serde_json::json!({"to": 2});
        let mut read: std::collections::HashMap<_, _> = repo
            .list_steps_versioned(&job.id)
            .await
            .unwrap()
            .into_iter()
            .map(|(step, version)| (step.id, version))
            .collect();
        let mut plan = crate::repin::RepinPlan {
            read: [(steps[0].id, read[&steps[0].id])].into(),
            ..Default::default()
        };
        let refused = repo
            .repin_workflow_version_at(&job.id, 2, &plan, &record, &stamp)
            .await;
        assert!(
            matches!(refused, Err(JobsError::StepChanged { id }) if id == steps[1].id),
            "{refused:?}"
        );
        assert_eq!(repo.get_job(&job.id).await.unwrap(), Some(job.clone()));

        // One it read is held to the version it was read at.
        let first = read.insert(steps[0].id, StepVersion::new(-1)).unwrap();
        plan.read = read;
        let refused = repo
            .repin_workflow_version_at(&job.id, 2, &plan, &record, &stamp)
            .await;
        assert!(
            matches!(refused, Err(JobsError::StepChanged { id }) if id == steps[0].id),
            "{refused:?}"
        );

        plan.read.insert(steps[0].id, first);
        let moved = repo
            .repin_workflow_version_at(&job.id, 2, &plan, &record, &stamp)
            .await
            .unwrap();
        assert_eq!(moved.workflow_version, 2);
    }

    #[tokio::test]
    async fn first_record_related_writers_refuse_unavailable_event_log_before_mutation() {
        for writer in ["merge", "row", "repin", "signoff"] {
            let repo = std::sync::Arc::new(InMemoryJobs::new());
            let job = Job::new(
                "user-feedback",
                Subject::new("custom", "atomic-log"),
                "Conserve state and event",
                "automation:test",
                Priority::Standard,
                test_date(),
            );
            repo.create_job(&job).await.unwrap();
            let step = Step::new(job.id, "task", "Evidence", 0);
            repo.add_step(&step).await.unwrap();
            // The re-pin is handed the row's true version, so what it
            // refuses on is the event log, not a stale read.
            let (_, read) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
            let poison = repo.clone();
            assert!(
                std::thread::spawn(move || {
                    let _guard = poison.recorded.lock().unwrap();
                    panic!("injected event-log failure");
                })
                .join()
                .is_err()
            );
            let stamp = boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::Automation("test".into()),
            );
            let mut changed = step.clone();
            changed.metadata = serde_json::json!({"other":true});
            let result = match writer {
                "merge" => repo
                    .merge_step_metadata_at(&step.id, changed.metadata.as_object().unwrap(), &stamp)
                    .await
                    .map(|_| ()),
                "row" => {
                    repo.update_step_at(
                        &changed,
                        stamp.timestamp,
                        &[stamp.event(
                            crate::events::STEP_UPDATED,
                            crate::events::step_state_payload(&changed),
                        )],
                    )
                    .await
                }
                "signoff" => {
                    repo.append_sign_off(
                        &step.id,
                        &boss_core::job::SignOffStamp {
                            authority_id: "emp-control".into(),
                            role: "platform-admin".into(),
                            stamped_at: stamp.timestamp,
                            shape_hash: step.shape_hash(),
                            assurance: boss_core::job::Assurance::Session,
                            presence_nonce: None,
                            voided_at: None,
                            voided_by_event: None,
                        },
                        &stamp,
                        &[],
                    )
                    .await
                }
                _ => repo
                    .repin_workflow_version_at(
                        &job.id,
                        2,
                        &crate::repin::RepinPlan {
                            reprojected: vec![crate::repin::Reprojected {
                                step: changed,
                                changed: vec!["metadata".into()],
                                kept: vec![],
                                unskipped: false,
                            }],
                            inserted: vec![],
                            read: [(step.id, read)].into(),
                        },
                        &serde_json::json!({"to":2}),
                        &stamp,
                    )
                    .await
                    .map(|_| ()),
            };
            assert!(
                result.is_err(),
                "{writer} must refuse an unavailable event log"
            );
            assert_eq!(repo.get_step(&step.id).await.unwrap().unwrap(), step);
            assert_eq!(repo.get_job(&job.id).await.unwrap().unwrap(), job);
        }
    }

    fn test_date() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 4, 16).unwrap()
    }

    #[tokio::test]
    async fn a_completed_row_is_never_visible_before_its_committed_receipt() {
        let repo = std::sync::Arc::new(InMemoryJobs::new());
        let job = make_job("receipt-race");
        repo.create_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Finish", 0);
        repo.add_step(&step).await.unwrap();
        let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
        step.status = StepStatus::Completed;
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::human("emp-1"),
        );
        let event = stamp.event(
            crate::events::STEP_UPDATED,
            serde_json::to_value(&step).unwrap(),
        );
        let (paused_tx, paused_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *repo.before_step_events.lock().unwrap() = Some(Box::new(move || {
            paused_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
        }));
        let writer_repo = repo.clone();
        let writer_step = step.clone();
        let writer_event = event.clone();
        let writer = std::thread::spawn(move || {
            writer_repo.write_step(
                &writer_step,
                Some(version),
                None,
                stamp.timestamp,
                &[writer_event],
                None,
            )
        });
        paused_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // The writer is paused at the exact row/event seam, not a timed
        // guess about which worker reached it. A competing row read must
        // remain behind the same commit boundary as the receipt.
        let hidden_until_commit = matches!(
            repo.inner.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        );
        resume_tx.send(()).unwrap();
        writer.join().unwrap().unwrap();
        assert!(
            hidden_until_commit,
            "completed row escaped before its receipt committed"
        );
        assert_eq!(
            repo.get_step(&step.id).await.unwrap().unwrap().status,
            StepStatus::Completed
        );
        let recorded = repo.recorded_event(event.id).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(recorded).unwrap(),
            serde_json::to_value(&event).unwrap()
        );
        assert_eq!(
            repo.recorded_events()
                .iter()
                .filter(|e| e.id == event.id)
                .count(),
            1
        );
    }

    /// THE PARTITION HAS TO HAPPEN IN THE QUERY, not on the page.
    ///
    /// Measured on the live system 2026-08-17: 5,201 of 5,964 packets
    /// (87%) are simulated. A surface that fetches a page and then
    /// drops the simulated rows shows a nearly empty list AND a
    /// `total` that disagrees with it — the same failure the retention
    /// window exists to prevent, an order of magnitude worse. So the
    /// filter is asserted through `list_jobs`, including its total.
    #[tokio::test]
    async fn partition_filters_both_the_rows_and_the_total() {
        let repo = InMemoryJobs::default();
        for i in 0..3 {
            let mut j = make_job("wholesale-keg-order");
            j.partition = Partition::Simulated;
            j.title = format!("sim {i}");
            repo.create_job(&j).await.expect("create sim");
        }
        let mut real = make_job("ship-a-change");
        real.title = "real one".into();
        repo.create_job(&real).await.expect("create real");
        // A shadow packet (packet 508cc38c): excluded from the real
        // lane exactly as a simulated one is, AND from the simulated
        // lane — the sim never sees it (Q5). Only its own filter
        // returns it.
        let mut shadow = make_job("wholesale-keg-order");
        shadow.partition = Partition::Shadow;
        shadow.title = "shadow one".into();
        repo.create_job(&shadow).await.expect("create shadow");

        let only_real = JobFilter {
            partition: Some(Partition::Real),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&only_real, 50, 0).await.expect("list");
        assert_eq!(rows.len(), 1, "one real packet");
        assert_eq!(
            total, 1,
            "the total must agree with the rows, not count the sim ones"
        );
        assert_eq!(rows[0].title, "real one");

        let only_sim = JobFilter {
            partition: Some(Partition::Simulated),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&only_sim, 50, 0).await.expect("list");
        assert_eq!(rows.len(), 3);
        assert_eq!(total, 3);

        let only_shadow = JobFilter {
            partition: Some(Partition::Shadow),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&only_shadow, 50, 0).await.expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(total, 1);
        assert_eq!(rows[0].title, "shadow one");

        // Absent means everything — every existing caller keeps its
        // answer, which is what makes this safe to land before any
        // surface opts in.
        let (rows, total) = repo
            .list_jobs(&JobFilter::default(), 50, 0)
            .await
            .expect("list");
        assert_eq!(rows.len(), 5);
        assert_eq!(total, 5);
    }

    fn make_job(kind: &str) -> Job {
        Job::new(
            kind,
            Subject::new("asset", "SN-001"),
            "Test job",
            "emp-1",
            Priority::Standard,
            test_date(),
        )
    }

    /// A packet's metadata is the only place most of what a reader
    /// wants to know lives — the car's branch, the alert's finding,
    /// the train's outcome — and until 2026-09-14 (4d9aa761) the list
    /// could not narrow on any of it, so every probe paged and
    /// filtered afterwards, exact only while the page was bigger than
    /// the world. These two filters are the in-memory half of the
    /// `metadata @> $n` / `metadata ? $n` clauses; the Pg half is
    /// tests/postgres_filter.rs. Both assert the total, because a
    /// total that disagrees with the rows is the failure this exists
    /// to remove.
    /// Backlog ce8b7d66: the pin count the draft-discard route refuses
    /// on counts EVERY status (a closed packet ran under that text) and
    /// names the lowest id — the same packet the Pg adapter names
    /// (`a_workflow_version_number_is_never_reused_pg.rs`).
    #[tokio::test]
    async fn the_pin_count_names_every_packet_on_the_pair() {
        let repo = InMemoryJobs::new();
        let open = make_job("intake-review").with_workflow_version(4);
        let mut closed = make_job("intake-review").with_workflow_version(4);
        closed.status = JobStatus::Closed;
        repo.create_job(&open).await.unwrap();
        repo.create_job(&closed).await.unwrap();
        repo.create_job(&make_job("intake-review").with_workflow_version(3))
            .await
            .unwrap();
        repo.create_job(&make_job("exit-review").with_workflow_version(4))
            .await
            .unwrap();

        let pinned = repo
            .jobs_pinned_to_workflow("intake-review", 4)
            .await
            .unwrap();
        assert_eq!(pinned.count, 2);
        let lowest = if open.id.to_string() < closed.id.to_string() {
            open.id
        } else {
            closed.id
        };
        assert_eq!(pinned.first, Some(lowest));

        let none = repo
            .jobs_pinned_to_workflow("intake-review", 9)
            .await
            .unwrap();
        assert_eq!(none.count, 0);
        assert!(none.first.is_none());
    }

    #[tokio::test]
    async fn ordinary_job_writers_cannot_author_a_deferral() {
        let repo = InMemoryJobs::new();
        let mut job = make_job("backlog-item");
        job.status = JobStatus::Open;
        let patch = serde_json::json!({"waiting_until": {
            "until": "the prerequisite lands", "why": "sequencing the programme",
            "decided_by": "emp-owner", "by": "emp-owner", "at": "2026-01-01T00:00:00Z"
        }});
        job.metadata = patch.clone();
        assert!(matches!(
            repo.create_job(&job).await,
            Err(JobsError::ImmutableMetadata(_))
        ));
        job.metadata = serde_json::json!({});
        repo.create_job(&job).await.unwrap();
        job.metadata = patch.clone();
        assert!(matches!(
            repo.update_job(&job).await,
            Err(JobsError::ImmutableMetadata(_))
        ));

        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::automation("test"),
        );
        let patch = patch.as_object().unwrap();
        assert!(matches!(
            repo.merge_job_metadata_at(&job.id, patch, None, &stamp)
                .await,
            Err(JobsError::ImmutableMetadata(_))
        ));
        let command = crate::conditional_metadata::Command {
            contract_version: 1,
            idempotency_key: uuid::Uuid::new_v4(),
            expected: [(
                "waiting_until".into(),
                crate::conditional_metadata::Expected {
                    present: false,
                    value: serde_json::Value::Null,
                },
            )]
            .into(),
            patch: patch.clone(),
            immutable_keys: vec![],
            guarded_keys: vec![],
            expected_step: None,
        };
        assert!(matches!(
            repo.conditional_job_metadata_at(&job.id, &command, None, &stamp)
                .await,
            Err(JobsError::ImmutableMetadata(_))
        ));
    }

    #[tokio::test]
    async fn deferred_backlog_claim_refuses_before_writes_in_memory() {
        let repo = InMemoryJobs::new();
        let mut job = make_job("backlog-item");
        job.status = JobStatus::Open;
        repo.create_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Build", 0);
        step.status = StepStatus::Ready;
        repo.add_step(&step).await.unwrap();
        let step = repo.get_step(&step.id).await.unwrap().unwrap();

        // Load a stored deferral directly into this isolated fixture.
        let replace = |metadata| {
            repo.inner
                .lock()
                .unwrap()
                .jobs
                .get_mut(&job_key(&job.id))
                .unwrap()
                .metadata = metadata;
        };
        replace(serde_json::json!({"waiting_until": {
            "until": "the prerequisite lands", "why": "sequencing the programme",
            "decided_by": "emp-owner", "by": "emp-owner", "at": "2026-01-01T00:00:00Z"
        }}));
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::automation("test"),
        );
        let before = repo.recorded_events().len();
        let result = repo.claim_step_at(&step.id, "emp-a", &stamp, &[]).await;
        assert!(
            matches!(result, Err(ref error) if error.to_string().contains("the prerequisite lands")),
            "{result:?}"
        );
        let resumed = repo
            .claim_step_displacing_with_intent_at(
                &step.id,
                "emp-a",
                &[],
                Some(crate::recovery_hold::ClaimIntent::ResumeRecovery),
                &stamp,
                &[],
            )
            .await;
        assert!(
            matches!(resumed, Err(ref error) if error.to_string().contains("the prerequisite lands")),
            "{resumed:?}"
        );
        assert_eq!(repo.get_step(&step.id).await.unwrap().unwrap(), step);
        assert_eq!(repo.recorded_events().len(), before);

        replace(serde_json::json!({}));
        assert_eq!(
            repo.claim_step_at(&step.id, "emp-a", &stamp, &[])
                .await
                .unwrap()
                .status,
            StepStatus::Active
        );
    }

    fn make_job_with(kind: &str, metadata: serde_json::Value) -> Job {
        let mut j = make_job(kind);
        j.metadata = metadata;
        j
    }

    #[tokio::test]
    async fn metadata_has_keeps_only_packets_carrying_the_key() {
        let repo = InMemoryJobs::new();
        let mut with_key = make_job_with(
            "estate-alert",
            serde_json::json!({ "estate_finding": "disk-floor" }),
        );
        with_key.title = "carries it".into();
        let mut other_key = make_job_with("estate-alert", serde_json::json!({ "branch": "x" }));
        other_key.title = "other key".into();
        // Null metadata is the seeded default and must not match —
        // `Value::get` on a non-object is None, but say so in a test.
        let mut bare = make_job("estate-alert");
        bare.title = "no metadata".into();
        for j in [&with_key, &other_key, &bare] {
            repo.create_job(j).await.unwrap();
        }

        let filter = JobFilter {
            metadata_has: Some("estate_finding".into()),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!(total, 1, "the total must reflect the key filter");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "carries it");

        // A key nothing carries is an empty answer, not everything.
        let filter = JobFilter {
            metadata_has: Some("outcome".into()),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!((rows.len(), total), (0, 0));
    }

    #[tokio::test]
    async fn metadata_contains_narrows_to_the_matching_document() {
        let repo = InMemoryJobs::new();
        let mut car = make_job_with(
            "ship-a-change",
            serde_json::json!({ "branch": "feat/x", "outcome": "arrived" }),
        );
        car.title = "the car".into();
        let mut twin = make_job_with(
            "ship-a-change",
            serde_json::json!({ "branch": "feat/y", "outcome": "arrived" }),
        );
        twin.title = "another car".into();
        for j in [&car, &twin] {
            repo.create_job(j).await.unwrap();
        }

        let filter = JobFilter {
            metadata_contains: Some(serde_json::json!({ "branch": "feat/x" })),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "the car");

        // Containment is AND across keys: both must hold on one packet.
        let filter = JobFilter {
            metadata_contains: Some(serde_json::json!({ "branch": "feat/y", "outcome": "lost" })),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!((rows.len(), total), (0, 0));
    }

    #[tokio::test]
    async fn create_and_get_job() {
        let repo = InMemoryJobs::new();
        let job = make_job("refurb");
        repo.create_job(&job).await.unwrap();
        let got = repo.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(got.id, job.id);
        assert_eq!(got.kind, "refurb");
    }

    #[tokio::test]
    async fn update_job() {
        let repo = InMemoryJobs::new();
        let mut job = make_job("refurb");
        repo.create_job(&job).await.unwrap();
        job.status = JobStatus::Open;
        repo.update_job(&job).await.unwrap();
        let got = repo.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(got.status, JobStatus::Open);
    }

    #[tokio::test]
    async fn a_finish_line_write_acknowledges_the_rescope_request() {
        use serde_json::json;

        let repo = InMemoryJobs::new();
        let job = make_job_with(
            "backlog-item",
            json!({"rescope_requested": {"ask": "State a finish line."}}),
        );
        repo.create_job(&job).await.unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );
        for (patch, expect_request) in [
            (json!({"finish_line": "  "}), true),
            (json!({"unrelated": "keep"}), true),
            (json!({"finish_line": "One observed result."}), false),
            (
                json!({"rescope_requested": {"ask": "Overtaken tick."}}),
                false,
            ),
        ] {
            let merged = repo
                .merge_job_metadata_at(&job.id, patch.as_object().unwrap(), None, &stamp)
                .await
                .unwrap();
            assert_eq!(
                merged.metadata.get("rescope_requested").is_some(),
                expect_request
            );
        }
        let stored = repo.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(stored.metadata["finish_line"], "One observed result.");
        assert_eq!(stored.metadata["unrelated"], "keep");
    }

    /// The in-memory half of finding B (review of car 06973644): a merge
    /// judged on a read refuses once the row's metadata moved, writing
    /// and recording nothing, and lands when judged on the row as it
    /// stands. The Pg half is in `tests/job_metadata_patch_pg.rs`.
    #[tokio::test]
    async fn a_merge_judged_on_a_read_refuses_once_the_row_moved() {
        let repo = InMemoryJobs::new();
        let mut job = make_job_with(
            "protocol-experiment",
            serde_json::json!({ "candidate_version": 1, "split": 0 }),
        );
        job.status = JobStatus::Open;
        repo.create_job(&job).await.unwrap();
        let read = repo.get_job(&job.id).await.unwrap().unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );
        let obj = |v: serde_json::Value| match v {
            serde_json::Value::Object(m) => m,
            _ => unreachable!("test patches are objects"),
        };
        repo.merge_job_metadata_at(
            &job.id,
            &obj(serde_json::json!({ "candidate_version": 3 })),
            None,
            &stamp,
        )
        .await
        .unwrap();
        let recorded = repo.recorded_events().len();

        let err = repo
            .merge_job_metadata_at(
                &job.id,
                &obj(serde_json::json!({ "split": 100 })),
                Some(&read),
                &stamp,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, JobsError::JobChanged { .. }), "got: {err}");
        let stored = repo.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(stored.metadata["split"], 0, "nothing written");
        assert_eq!(repo.recorded_events().len(), recorded, "nothing recorded");

        let merged = repo
            .merge_job_metadata_at(
                &job.id,
                &obj(serde_json::json!({ "split": 100 })),
                Some(&stored),
                &stamp,
            )
            .await
            .unwrap();
        assert_eq!(merged.metadata["split"], 100);
    }

    /// Backlog 29a7ea09, the shape measured on car 6b23d135: two closers
    /// both read the packet open, a third writer merges a key, the
    /// terminal close lands, and the catch-all close — whose copy of
    /// the row predates both — lands after it. The close writes only
    /// what it owns, so the merged key survives the first close, and
    /// the second close finds the row no longer open and writes
    /// nothing, so the outcome survives the second.
    #[tokio::test]
    async fn a_close_keeps_a_key_merged_after_the_closers_read_the_row() {
        let repo = InMemoryJobs::new();
        let mut job = make_job_with("ship-a-change", serde_json::json!({ "branch": "fix/x" }));
        job.status = JobStatus::Open;
        repo.create_job(&job).await.unwrap();

        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::Automation("test".into()),
        );
        let obj = |v: serde_json::Value| match v {
            serde_json::Value::Object(m) => m,
            _ => unreachable!("test patches are objects"),
        };
        // Between the closers' reads and their writes.
        repo.merge_job_metadata_at(
            &job.id,
            &obj(serde_json::json!({ "merged_sha": "abc123" })),
            None,
            &stamp,
        )
        .await
        .unwrap();

        let marker = |j: &Job| {
            vec![stamp.event(
                crate::events::JOB_CLOSED,
                serde_json::json!({ "id": j.id.to_string(), "outcome": j.metadata.get("outcome") }),
            )]
        };
        let first_day = NaiveDate::from_ymd_opt(2026, 9, 24).unwrap();
        let closed = repo
            .close_job_at(
                &job.id,
                first_day,
                &obj(serde_json::json!({
                    "outcome": "disproved",
                    "closed_at": "2026-09-24T22:18:10.556307Z",
                })),
                &stamp,
                &marker,
            )
            .await
            .unwrap()
            .expect("an open packet closes");
        assert_eq!(closed.status, JobStatus::Closed);
        assert_eq!(closed.closed_on, Some(first_day));
        assert_eq!(closed.metadata["outcome"], "disproved");
        assert_eq!(
            closed.metadata["merged_sha"], "abc123",
            "a key merged after the closer read the row must survive the close: {:#}",
            closed.metadata
        );
        assert_eq!(closed.metadata["branch"], "fix/x");

        let events_before = repo.recorded_events().len();
        let second = repo
            .close_job_at(
                &job.id,
                NaiveDate::from_ymd_opt(2026, 9, 25).unwrap(),
                &obj(serde_json::json!({ "closed_at": "2026-09-24T22:18:10.586476Z" })),
                &stamp,
                &marker,
            )
            .await
            .unwrap();
        assert!(second.is_none(), "a closed packet does not close twice");
        assert_eq!(
            repo.recorded_events().len(),
            events_before,
            "the losing close records nothing"
        );

        let stored = repo.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(stored.closed_on, Some(first_day));
        assert_eq!(stored.metadata["outcome"], "disproved");
        assert_eq!(stored.metadata["merged_sha"], "abc123");
        assert_eq!(stored.metadata["closed_at"], "2026-09-24T22:18:10.556307Z");

        // The state event is the post-close row, the marker is built
        // from it, in that order.
        let recorded = repo.recorded_events();
        let tail: Vec<&str> = recorded[recorded.len() - 2..]
            .iter()
            .map(|e| e.kind.as_str())
            .collect();
        assert_eq!(
            tail,
            [crate::events::JOB_UPDATED, crate::events::JOB_CLOSED]
        );
        let updated = &recorded[recorded.len() - 2].payload;
        assert_eq!(updated["status"], "closed");
        assert_eq!(updated["metadata"]["merged_sha"], "abc123");
        assert_eq!(recorded[recorded.len() - 1].payload["outcome"], "disproved");

        let missing = make_job("ship-a-change");
        let err = repo
            .close_job_at(
                &missing.id,
                first_day,
                &obj(serde_json::json!({})),
                &stamp,
                &marker,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, JobsError::NotFound(_)), "got: {err}");
    }

    #[tokio::test]
    async fn update_unknown_job_errors() {
        let repo = InMemoryJobs::new();
        let job = make_job("refurb");
        let result = repo.update_job(&job).await;
        assert!(matches!(result, Err(JobsError::NotFound(_))));
    }

    #[tokio::test]
    async fn list_jobs_with_filter() {
        let repo = InMemoryJobs::new();
        let j1 = make_job("refurb");
        let j2 = make_job("sale");
        repo.create_job(&j1).await.unwrap();
        repo.create_job(&j2).await.unwrap();

        let filter = JobFilter {
            kind: Some("refurb".into()),
            ..Default::default()
        };
        let (jobs, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!(total, 1);
        assert_eq!(jobs[0].kind, "refurb");
    }

    /// `kinds` is a SET of kinds, and an empty set is an empty answer.
    /// The department listing (cc76f755, 2026-09-18) resolves a
    /// department to the kinds whose workflow declares it and asks for
    /// exactly those; a department nobody declares resolves to no
    /// kinds, and that must answer zero packets rather than fall
    /// through to every packet — the trap the packet was filed on
    /// (`?department=sales` answered the unfiltered 1944).
    #[tokio::test]
    async fn kinds_keeps_only_packets_of_the_named_kinds_and_none_for_no_kinds() {
        let repo = InMemoryJobs::new();
        for kind in ["receive-an-inquiry", "receive-a-sponsorship", "pr-train"] {
            repo.create_job(&make_job(kind)).await.unwrap();
        }

        let sales = JobFilter {
            kinds: Some(vec![
                "receive-an-inquiry".into(),
                "receive-a-sponsorship".into(),
            ]),
            ..Default::default()
        };
        let (jobs, total) = repo.list_jobs(&sales, 100, 0).await.unwrap();
        assert_eq!(total, 2);
        assert!(jobs.iter().all(|j| j.kind.starts_with("receive-")));

        let nobody = JobFilter {
            kinds: Some(vec![]),
            ..Default::default()
        };
        let (jobs, total) = repo.list_jobs(&nobody, 100, 0).await.unwrap();
        assert_eq!(
            (jobs.len(), total),
            (0, 0),
            "no kinds is no packets, not every packet"
        );

        // Composes with `kind` as an intersection, not a union.
        let both = JobFilter {
            kind: Some("pr-train".into()),
            kinds: Some(vec!["receive-an-inquiry".into()]),
            ..Default::default()
        };
        let (_, total) = repo.list_jobs(&both, 100, 0).await.unwrap();
        assert_eq!(total, 0);
    }

    /// `department` keeps the packets IN one department: the packet's
    /// own `metadata.department` when it names one, else its kind's
    /// declaration (backlog 481d7939 — retros and page-audits name
    /// their department and their kinds declare none). The same legs
    /// run against the Postgres adapter in `tests/postgres_filter.rs`.
    #[tokio::test]
    async fn department_keeps_what_a_packet_names_else_what_its_kind_declares() {
        let repo = InMemoryJobs::new();
        let named = |kind: &str, dept: serde_json::Value| {
            let mut j = make_job(kind);
            j.metadata = serde_json::json!({ "department": dept });
            j
        };
        for j in [
            make_job("receive-a-payout"),                    // kind declares finance
            named("department-retro", "finance".into()),     // names finance
            named("page-audit", "warehouse".into()),         // names warehouse
            named("receive-a-payout", "sales".into()),       // its own word wins
            named("receive-a-payout", "".into()),            // "" names nothing
            named("receive-a-payout", serde_json::json!(7)), // a non-string names nothing
            named("backlog-item", serde_json::Value::Null),  // nothing, kind declares nothing
        ] {
            repo.create_job(&j).await.unwrap();
        }
        let dept = |code: &str, kinds: &[&str]| JobFilter {
            department: Some(DepartmentFilter {
                code: code.into(),
                declaring_kinds: kinds.iter().map(|k| k.to_string()).collect(),
            }),
            ..Default::default()
        };

        let (_, total) = repo
            .list_jobs(&dept("finance", &["receive-a-payout"]), 100, 0)
            .await
            .unwrap();
        assert_eq!(
            total, 4,
            "the plain payout, the finance retro, and the two naming no word"
        );

        let (jobs, total) = repo
            .list_jobs(&dept("warehouse", &[]), 100, 0)
            .await
            .unwrap();
        assert_eq!(total, 1, "no kind declares warehouse; one packet names it");
        assert_eq!(jobs[0].kind, "page-audit");

        let (jobs, total) = repo.list_jobs(&dept("sales", &[]), 100, 0).await.unwrap();
        assert_eq!(total, 1, "a packet's own word beats its kind's");
        assert_eq!(jobs[0].kind, "receive-a-payout");

        let (_, total) = repo
            .list_jobs(&dept("no-such-department-zz", &[]), 100, 0)
            .await
            .unwrap();
        assert_eq!(total, 0, "nothing names or declares it: none, not all");
    }

    // `opened_on` is a DATE. On 2026-09-07 one day held 398 closed
    // pr-trains, and every windowed read of it — the yard's recent
    // trains, its stranded-green cross-ref, the page's arrival list —
    // returned an arbitrary subset, because a DATE alone leaves a busy
    // day one big tie. The tiebreak is the admission instant, then id,
    // pinned here against the Pg adapter's
    // `ORDER BY opened_on DESC, created_at DESC, id`; the Pg side of
    // the pin is tests/a_day_of_jobs_lists_newest_first_pg.rs.

    fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 16, h, m, s).unwrap()
    }

    async fn admit(repo: &InMemoryJobs, title: &str, now: DateTime<Utc>) {
        let mut job = make_job("pr-train");
        job.title = title.into();
        repo.create_job_at(&job, now, &[]).await.unwrap();
    }

    fn titles(page: &[Job]) -> Vec<&str> {
        page.iter().map(|j| j.title.as_str()).collect()
    }

    #[tokio::test]
    async fn same_day_jobs_list_the_later_admission_first() {
        let repo = InMemoryJobs::new();
        admit(&repo, "07:39", at(7, 39, 0)).await;
        admit(&repo, "20:07", at(20, 7, 0)).await;

        let (page, total) = repo.list_jobs(&JobFilter::default(), 10, 0).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(titles(&page), ["20:07", "07:39"]);
    }

    #[tokio::test]
    async fn a_day_of_jobs_lists_in_one_order_every_time() {
        let repo = InMemoryJobs::new();
        // Admitted out of clock order, so insertion order is not what
        // the assertion accidentally passes on.
        admit(&repo, "20:07", at(20, 7, 0)).await;
        admit(&repo, "07:39", at(7, 39, 0)).await;
        admit(&repo, "08:15", at(8, 15, 0)).await;

        for _ in 0..10 {
            let (page, total) = repo.list_jobs(&JobFilter::default(), 10, 0).await.unwrap();
            assert_eq!(total, 3);
            assert_eq!(titles(&page), ["20:07", "08:15", "07:39"]);
        }
    }

    #[tokio::test]
    async fn a_window_of_one_on_a_same_day_set_is_the_newest() {
        let repo = InMemoryJobs::new();
        admit(&repo, "08:15", at(8, 15, 0)).await;
        admit(&repo, "20:07", at(20, 7, 0)).await;
        admit(&repo, "07:39", at(7, 39, 0)).await;

        let (page, total) = repo.list_jobs(&JobFilter::default(), 1, 0).await.unwrap();
        assert_eq!(total, 3, "the window narrows the page, not the total");
        assert_eq!(titles(&page), ["20:07"]);

        // And the next window continues where the first left off.
        let (page, _) = repo.list_jobs(&JobFilter::default(), 1, 1).await.unwrap();
        assert_eq!(titles(&page), ["08:15"]);
    }

    #[tokio::test]
    async fn same_instant_ties_break_on_id_like_the_pg_order() {
        let repo = InMemoryJobs::new();
        let same = at(12, 0, 0);
        for (title, id) in [
            ("03", "00000000-0000-0000-0000-000000000003"),
            ("01", "00000000-0000-0000-0000-000000000001"),
            ("02", "00000000-0000-0000-0000-000000000002"),
        ] {
            let mut job = make_job("pr-train");
            job.id = JobId::from_uuid(uuid::Uuid::parse_str(id).unwrap());
            job.title = title.into();
            repo.create_job_at(&job, same, &[]).await.unwrap();
        }

        let (page, _) = repo.list_jobs(&JobFilter::default(), 10, 0).await.unwrap();
        assert_eq!(titles(&page), ["01", "02", "03"]);
    }

    #[tokio::test]
    async fn add_and_list_steps() {
        let repo = InMemoryJobs::new();
        let job = make_job("refurb");
        repo.create_job(&job).await.unwrap();

        let s1 = Step::new(job.id, "generic", "Triage", 0).with_assignee("emp-2");
        let s2 =
            Step::new(job.id, "generic", "QA", 1).with_sign_offs_required(vec!["qa-lead".into()]);
        repo.add_step(&s1).await.unwrap();
        repo.add_step(&s2).await.unwrap();

        let steps = repo.list_steps(&job.id).await.unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].title, "Triage");
        assert_eq!(steps[1].title, "QA");
        assert_eq!(steps[1].sign_offs_required, vec!["qa-lead".to_string()]);
    }

    #[tokio::test]
    async fn list_assigned_workable_returns_only_assigned_open_workable() {
        let repo = InMemoryJobs::new();
        let mut job = make_job("ingredient-restock").with_workflow_version(3);
        job.status = JobStatus::Open;
        repo.create_job(&job).await.unwrap();

        // Assigned + Ready -> included.
        let mut a = Step::new(job.id, "procurement", "Place PO", 0).with_assignee("emp-1");
        a.status = StepStatus::Ready;
        repo.add_step(&a).await.unwrap();
        // Assigned + Active -> included.
        let mut b = Step::new(job.id, "billing", "Send bill", 1).with_assignee("emp-2");
        b.status = StepStatus::Active;
        repo.add_step(&b).await.unwrap();
        // Unassigned + Ready -> excluded (no assignee to attribute to).
        let mut c = Step::new(job.id, "bill-approval", "Approve", 2);
        c.status = StepStatus::Ready;
        repo.add_step(&c).await.unwrap();
        // Assigned + Completed -> excluded (terminal).
        let mut d = Step::new(job.id, "trigger", "Trig", 3).with_assignee("emp-1");
        d.status = StepStatus::Completed;
        repo.add_step(&d).await.unwrap();
        // Assigned + Pending -> excluded (not workable yet).
        let e = Step::new(job.id, "receiving", "Receive", 4).with_assignee("emp-1");
        repo.add_step(&e).await.unwrap();

        // Assigned + Ready but on a CLOSED job -> excluded.
        let mut closed = make_job("ingredient-restock");
        closed.status = JobStatus::Closed;
        repo.create_job(&closed).await.unwrap();
        let mut f = Step::new(closed.id, "billing", "Stale", 0).with_assignee("emp-1");
        f.status = StepStatus::Ready;
        repo.add_step(&f).await.unwrap();

        let rows = repo.list_assigned_workable(100).await.unwrap();
        let titles: Vec<&str> = rows.iter().map(|r| r.step.title.as_str()).collect();
        assert_eq!(titles.len(), 2, "only assigned+open+workable: {titles:?}");
        assert!(titles.contains(&"Place PO"));
        assert!(titles.contains(&"Send bill"));
        // The row names the protocol version the packet is pinned to,
        // so an executor can resolve the step's spec (e.g. its
        // spec-authored duration) against the exact Workflow row the
        // Job was admitted under.
        assert!(rows.iter().all(|r| r.workflow_version == 3));
    }

    #[tokio::test]
    async fn list_assignments_by_assignee_or_role_only_workable_steps() {
        let repo = InMemoryJobs::new();
        let mut job = make_job("ingredient-restock");
        job.status = JobStatus::Open;
        repo.create_job(&job).await.unwrap();

        // Assigned to emp-1, Ready -> included (assignee match).
        let mut s_assigned = Step::new(job.id, "procurement", "Place PO", 0).with_assignee("emp-1");
        s_assigned.status = StepStatus::Ready;
        repo.add_step(&s_assigned).await.unwrap();

        // Unassigned, authority_role=bookkeeper, Ready -> included (role match).
        let mut s_role = Step::new(job.id, "bill-approval", "Approve bill", 1);
        s_role.status = StepStatus::Ready;
        s_role.metadata = serde_json::json!({ "authority_role": "bookkeeper" });
        repo.add_step(&s_role).await.unwrap();

        // Assigned to emp-1, Active -> included (active is workable).
        let mut s_active = Step::new(job.id, "billing", "Send bill", 2).with_assignee("emp-1");
        s_active.status = StepStatus::Active;
        repo.add_step(&s_active).await.unwrap();

        // Active, assigned to ANOTHER bookkeeper -> included: role-match on
        // an Active step ignores assignee, so the role's workforce can
        // finish in-progress work (a worker re-finds its multi-day step).
        let mut s_active_other =
            Step::new(job.id, "bill-approval", "Approve other bill", 6).with_assignee("emp-2");
        s_active_other.status = StepStatus::Active;
        s_active_other.metadata = serde_json::json!({ "authority_role": "bookkeeper" });
        repo.add_step(&s_active_other).await.unwrap();

        // Ready, already assigned to someone else -> excluded: not poachable
        // (role-match on a Ready step requires it to be unassigned).
        let mut s_ready_other =
            Step::new(job.id, "bill-approval", "Their bill", 7).with_assignee("emp-2");
        s_ready_other.status = StepStatus::Ready;
        s_ready_other.metadata = serde_json::json!({ "authority_role": "bookkeeper" });
        repo.add_step(&s_ready_other).await.unwrap();

        // Unassigned, authority_role=brewer (not mine) -> excluded.
        let mut s_other = Step::new(job.id, "production-consume", "Mash in", 3);
        s_other.status = StepStatus::Ready;
        s_other.metadata = serde_json::json!({ "authority_role": "brewer" });
        repo.add_step(&s_other).await.unwrap();

        // Completed -> excluded.
        let mut s_done = Step::new(job.id, "trigger", "Trigger", 4).with_assignee("emp-1");
        s_done.status = StepStatus::Completed;
        repo.add_step(&s_done).await.unwrap();

        // Pending -> excluded (not yet eligible).
        let s_pending = Step::new(job.id, "receiving", "Receive", 5).with_assignee("emp-1");
        repo.add_step(&s_pending).await.unwrap();

        // A Ready step on a CLOSED job -> excluded (job not Open).
        let mut closed = make_job("ingredient-restock");
        closed.status = JobStatus::Closed;
        repo.create_job(&closed).await.unwrap();
        let mut s_closed = Step::new(closed.id, "billing", "Stale bill", 0).with_assignee("emp-1");
        s_closed.status = StepStatus::Ready;
        repo.add_step(&s_closed).await.unwrap();

        let rows = repo
            .list_assignments(Some("emp-1"), &["bookkeeper".to_string()], 100)
            .await
            .unwrap();
        let titles: Vec<&str> = rows.iter().map(|r| r.step.title.as_str()).collect();
        assert!(titles.contains(&"Place PO"), "assignee+ready: {titles:?}");
        assert!(titles.contains(&"Approve bill"), "role+ready: {titles:?}");
        assert!(titles.contains(&"Send bill"), "assignee+active: {titles:?}");
        assert!(
            titles.contains(&"Approve other bill"),
            "active role-match ignores assignee: {titles:?}"
        );
        assert!(!titles.contains(&"Mash in"), "other role excluded");
        assert!(
            !titles.contains(&"Their bill"),
            "ready+assigned-other excluded"
        );
        assert!(!titles.contains(&"Trigger"), "completed excluded");
        assert!(!titles.contains(&"Receive"), "pending excluded");
        assert!(!titles.contains(&"Stale bill"), "closed-job step excluded");
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|r| r.workflow == "ingredient-restock"));
        // The row carries the packet's admission date: a personal queue
        // reads "how long has this waited" off the row alone (65a89769,
        // `boss orient` MY WORK), as it reads the title and priority.
        assert!(rows.iter().all(|r| r.opened_on == job.opened_on));
    }

    #[tokio::test]
    async fn assignment_rows_carry_the_jobs_sim_facts() {
        // A simulated packet must read as simulated in every queue lens,
        // My Day included — the row is the only thing that lens sees.
        let repo = InMemoryJobs::new();
        let mut sim = make_job("ingredient-restock");
        sim.status = JobStatus::Open;
        sim.partition = Partition::Simulated;
        sim.tags = vec!["nightly".to_string()];
        repo.create_job(&sim).await.unwrap();
        let mut s = Step::new(sim.id, "procurement", "Place PO", 0).with_assignee("emp-1");
        s.status = StepStatus::Ready;
        repo.add_step(&s).await.unwrap();

        let mut real = make_job("ingredient-restock");
        real.status = JobStatus::Open;
        repo.create_job(&real).await.unwrap();
        let mut r = Step::new(real.id, "procurement", "Place real PO", 0).with_assignee("emp-1");
        r.status = StepStatus::Ready;
        repo.add_step(&r).await.unwrap();

        let rows = repo
            .list_assignments(Some("emp-1"), &[], 100)
            .await
            .unwrap();
        let sim_row = rows.iter().find(|row| row.job_id == sim.id).unwrap();
        assert_eq!(
            sim_row.partition,
            Partition::Simulated,
            "simulated job's row reports it"
        );
        assert_eq!(sim_row.tags, vec!["nightly".to_string()]);
        let real_row = rows.iter().find(|row| row.job_id == real.id).unwrap();
        assert_eq!(
            real_row.partition,
            Partition::Real,
            "a real job's row stays real"
        );
        assert!(real_row.tags.is_empty());
        // The row's wire shape carries both keys: the sim workforce
        // reads `partition` (Q5: it works the simulated company and
        // nothing else), and an N-1 reader of the bool fails closed.
        let wire = serde_json::to_value(sim_row).unwrap();
        assert_eq!(wire["partition"], "simulated");
        assert_eq!(wire["simulated"], true);

        // The sim workforce's bulk pull reads the same row shape.
        let bulk = repo.list_assigned_workable(100).await.unwrap();
        assert_eq!(
            bulk.iter()
                .find(|row| row.job_id == sim.id)
                .unwrap()
                .partition,
            Partition::Simulated,
            "bulk backlog rows carry the partition too"
        );
    }

    #[tokio::test]
    async fn assignment_rows_carry_the_cars_red_train_count() {
        // A builder's own struck car was invisible on their My Day
        // (d6e53a35, 2026-09-14): the assignments lens builds its card
        // through the yard's one constructor, but the row it feeds in
        // carried no job metadata, so `red_trains` read 0 there while
        // the yard drew the same car struck. The count rides the row.
        let repo = InMemoryJobs::new();
        let mut struck = make_job_with("ship-a-change", serde_json::json!({ "red_trains": 2 }));
        struck.status = JobStatus::Open;
        repo.create_job(&struck).await.unwrap();
        let mut s = Step::new(struck.id, "review", "Review", 0).with_assignee("emp-1");
        s.status = StepStatus::Ready;
        repo.add_step(&s).await.unwrap();

        let mut clean = make_job("ship-a-change");
        clean.status = JobStatus::Open;
        repo.create_job(&clean).await.unwrap();
        let mut c = Step::new(clean.id, "review", "Review", 0).with_assignee("emp-1");
        c.status = StepStatus::Ready;
        repo.add_step(&c).await.unwrap();

        let rows = repo
            .list_assignments(Some("emp-1"), &[], 100)
            .await
            .unwrap();
        let struck_row = rows.iter().find(|row| row.job_id == struck.id).unwrap();
        assert_eq!(struck_row.red_trains, 2, "a twice-struck car's row says so");
        let clean_row = rows.iter().find(|row| row.job_id == clean.id).unwrap();
        assert_eq!(clean_row.red_trains, 0, "no stamp reads as no strikes");

        // The sim workforce's bulk pull reads the same row shape.
        let bulk = repo.list_assigned_workable(100).await.unwrap();
        assert_eq!(
            bulk.iter()
                .find(|row| row.job_id == struck.id)
                .unwrap()
                .red_trains,
            2,
            "bulk backlog rows carry the count too"
        );
    }

    #[tokio::test]
    async fn count_in_flight_steps_by_kind_only_counts_non_terminal() {
        let repo = InMemoryJobs::new();
        let job = make_job("refurb");
        repo.create_job(&job).await.unwrap();

        // Three pending `demo-plugin` steps, one active, one done.
        for i in 0..3 {
            let s = Step::new(job.id, "demo-plugin", "pending step", i);
            repo.add_step(&s).await.unwrap();
        }
        let mut active = Step::new(job.id, "demo-plugin", "in flight", 98);
        active.status = StepStatus::Active;
        repo.add_step(&active).await.unwrap();
        let mut done = Step::new(job.id, "demo-plugin", "finished", 99);
        done.status = StepStatus::Completed;
        repo.add_step(&done).await.unwrap();

        // Pending × 3 + Active × 1 = 4 non-terminal. Done is excluded.
        let n = repo
            .count_in_flight_steps_by_kind("demo-plugin")
            .await
            .unwrap();
        assert_eq!(n, 4);

        // A different kind returns zero.
        let n = repo.count_in_flight_steps_by_kind("other").await.unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn cross_job_resolve_blockers() {
        let repo = InMemoryJobs::new();
        let job_a = make_job("refurb");
        let job_b = make_job("sale");
        repo.create_job(&job_a).await.unwrap();
        repo.create_job(&job_b).await.unwrap();

        let mut step_a = Step::new(job_a.id, "generic", "Finish refurb", 0);
        step_a.status = StepStatus::Completed;
        repo.add_step(&step_a).await.unwrap();

        let step_b =
            Step::new(job_b.id, "generic", "Ship device", 0).with_blocked_by(vec![step_a.id]);
        repo.add_step(&step_b).await.unwrap();

        let statuses = repo.resolve_blockers(&step_b.blocked_by).await.unwrap();
        assert!(blockers_satisfied(&statuses));
    }

    #[tokio::test]
    async fn cross_job_blockers_not_satisfied() {
        let repo = InMemoryJobs::new();
        let job_a = make_job("refurb");
        let job_b = make_job("sale");
        repo.create_job(&job_a).await.unwrap();
        repo.create_job(&job_b).await.unwrap();

        let step_a = Step::new(job_a.id, "generic", "Finish refurb", 0);
        // status is Pending — not done
        repo.add_step(&step_a).await.unwrap();

        let step_b =
            Step::new(job_b.id, "generic", "Ship device", 0).with_blocked_by(vec![step_a.id]);
        repo.add_step(&step_b).await.unwrap();

        let statuses = repo.resolve_blockers(&step_b.blocked_by).await.unwrap();
        assert!(!blockers_satisfied(&statuses));
    }

    #[test]
    fn compute_status_all_done_no_signoff() {
        let job_id = JobId::new();
        let mut s = Step::new(job_id, "generic", "Do it", 0);
        s.status = StepStatus::Completed;
        assert_eq!(compute_job_status(&[s]), JobStatus::Closed);
    }

    #[test]
    fn compute_status_all_done_needs_signoff() {
        let job_id = JobId::new();
        let mut s =
            Step::new(job_id, "generic", "QA", 0).with_sign_offs_required(vec!["qa-lead".into()]);
        s.status = StepStatus::Completed;
        // no stamp collected — sign-off outstanding (defensive state;
        // completion validation normally prevents reaching this). The
        // Job is not done, so it stays open; it read `PendingSignOff`
        // until that status was retired (backlog 3c3dc8f3).
        assert_eq!(compute_job_status(&[s]), JobStatus::Open);
    }

    #[test]
    fn compute_status_completed_plus_skipped_is_closed() {
        // v2: a Skipped branch is terminal. A Job whose steps are all
        // Completed or Skipped (no sign-off pending) is Closed.
        let job_id = JobId::new();
        let mut s1 = Step::new(job_id, "generic", "A", 0);
        s1.status = StepStatus::Completed;
        let mut s2 = Step::new(job_id, "generic", "B", 1);
        s2.status = StepStatus::Skipped;
        assert_eq!(compute_job_status(&[s1, s2]), JobStatus::Closed);
    }

    #[test]
    fn compute_status_mixed_is_open() {
        let job_id = JobId::new();
        let mut s1 = Step::new(job_id, "generic", "A", 0);
        s1.status = StepStatus::Completed;
        let s2 = Step::new(job_id, "generic", "B", 1); // Pending
        assert_eq!(compute_job_status(&[s1, s2]), JobStatus::Open);
    }

    /// The terminal retention window, in-memory half.
    ///
    /// The Postgres adapter expresses this rule as a CASE over
    /// `status` and `closed_on`; this adapter expresses it as Rust.
    /// Two implementations of one contract, so the contract is pinned
    /// here as well as in `tests/postgres_filter.rs` — the sibling
    /// there carries the full reasoning for why the window exists.
    #[tokio::test]
    async fn closed_since_keeps_live_and_recent_and_drops_the_rest() {
        let repo = InMemoryJobs::new();
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();

        let mut live = make_job("user-feedback");
        // Draft, not Open: live is live regardless of age, and this
        // is the half of the rule a bare `closed_on >= x` deletes.
        live.status = JobStatus::Draft;
        let mut recent = make_job("user-feedback");
        recent.status = JobStatus::Closed;
        recent.closed_on = Some(d(8, 14));
        let mut old = make_job("user-feedback");
        old.status = JobStatus::Closed;
        old.closed_on = Some(d(1, 5));
        let mut cancelled = make_job("user-feedback");
        cancelled.status = JobStatus::Cancelled;
        cancelled.closed_on = Some(d(1, 6));
        // Terminal with no close date recorded. Postgres drops it
        // (`NULL >= date` is NULL, not true); this must agree.
        let mut undated = make_job("user-feedback");
        undated.status = JobStatus::Closed;

        for j in [&live, &recent, &old, &cancelled, &undated] {
            repo.create_job(j).await.unwrap();
        }

        let filter = JobFilter {
            kind: Some("user-feedback".into()),
            closed_since: Some(d(8, 1)),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!(total, 2, "count must apply the same window as the page");
        assert!(
            rows.iter().any(|j| j.id == live.id),
            "live packets always survive"
        );
        assert!(rows.iter().any(|j| j.id == recent.id));
        assert!(!rows.iter().any(|j| j.id == old.id));
        assert!(
            !rows.iter().any(|j| j.id == cancelled.id),
            "cancelled is terminal too — an old cancellation is not recent work"
        );
        assert!(
            !rows.iter().any(|j| j.id == undated.id),
            "a terminal packet with no closed_on cannot prove it is recent"
        );
    }

    /// `closed_since` wins over `status` rather than intersecting it.
    ///
    /// If they combined as AND, `status=open&closed_within=14` would
    /// return open packets only and the terminal columns would be
    /// empty again — the exact bug the window exists to fix.
    #[tokio::test]
    async fn closed_since_overrides_status_rather_than_intersecting_it() {
        let repo = InMemoryJobs::new();
        let d = |m, day| NaiveDate::from_ymd_opt(2026, m, day).unwrap();

        // Job::new starts a packet at Draft, so say Open out loud —
        // otherwise the status filter below is testing nothing.
        let mut open = make_job("user-feedback");
        open.status = JobStatus::Open;
        let mut recent = make_job("user-feedback");
        recent.status = JobStatus::Closed;
        recent.closed_on = Some(d(8, 14));
        repo.create_job(&open).await.unwrap();
        repo.create_job(&recent).await.unwrap();

        let filter = JobFilter {
            kind: Some("user-feedback".into()),
            status: Some(JobStatus::Open),
            closed_since: Some(d(8, 1)),
            ..Default::default()
        };
        let (rows, total) = repo.list_jobs(&filter, 100, 0).await.unwrap();
        assert_eq!(
            rows.len(),
            2,
            "the recently-closed packet survives status=open"
        );
        assert_eq!(total, 2);
    }

    /// With no window, `status` behaves exactly as it always has.
    #[tokio::test]
    async fn no_window_means_the_old_status_behaviour() {
        let repo = InMemoryJobs::new();
        let mut open = make_job("user-feedback");
        open.status = JobStatus::Open;
        let mut closed = make_job("user-feedback");
        closed.status = JobStatus::Closed;
        closed.closed_on = NaiveDate::from_ymd_opt(2026, 1, 5);
        repo.create_job(&open).await.unwrap();
        repo.create_job(&closed).await.unwrap();

        let all = JobFilter {
            kind: Some("user-feedback".into()),
            ..Default::default()
        };
        assert_eq!(repo.list_jobs(&all, 100, 0).await.unwrap().1, 2);

        let only_open = JobFilter {
            kind: Some("user-feedback".into()),
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        let (rows, _) = repo.list_jobs(&only_open, 100, 0).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, open.id);
    }

    /// THE IN-MEMORY CLAIM HAS NO ALIAS NOTION, AND SAYS SO (backlog
    /// 28dcc735). The Pg claim admits a holder spelled by any alias of
    /// the claimant (`actor_aliases`, backlog d7fef617); this adapter
    /// has no alias source and compares spellings exactly. Giving it
    /// one would mint a second identity registry to keep in step with
    /// the table, so the port doc states the rule as adapter-scoped
    /// instead, and this test pins the gap the doc names: the day this
    /// adapter learns aliases, this fails and the port doc changes
    /// with it.
    #[tokio::test]
    async fn an_aliased_holder_is_refused_in_memory_because_it_has_no_alias_source() {
        let repo = InMemoryJobs::default();
        let job = make_job("backlog-item");
        repo.create_job(&job).await.unwrap();
        let mut step =
            Step::new(job.id, "task", "Build it", 0).with_assignee("claude@algedonic.dev");
        step.status = StepStatus::Ready;
        repo.add_step(&step).await.unwrap();

        let refused = repo
            .claim_step_at(
                &step.id,
                "agent-claude",
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test"),
                ),
                &[],
            )
            .await;
        match refused {
            Err(JobsError::ClaimConflict { holder, status }) => {
                assert_eq!(holder.as_deref(), Some("claude@algedonic.dev"));
                assert_eq!(status, "ready");
            }
            other => panic!("the in-memory claim must refuse an aliased holder, got {other:?}"),
        }
    }

    /// The port doc is the contract a THIRD adapter is written against,
    /// so the alias rule the Pg adapter enforces must be in it, scoped
    /// to that adapter, with both pins named (backlog 28dcc735: until
    /// then it described neither adapter fully). `include_str!` of the
    /// Pg test makes a renamed or deleted pin a compile error here
    /// rather than a dangling name in prose.
    // crate pin — it reads port.rs and a tests/ file as text and opens no
    // database, so an edit to either can red it (backlog 9cda1e26)
    #[test]
    fn the_port_doc_states_the_alias_rule_and_names_both_pins() {
        const PORT: &str = include_str!("port.rs");
        const PG_PIN: &str = include_str!("../tests/step_claim_admits_an_aliased_holder_pg.rs");
        let end = PORT
            .find("    async fn claim_step_at(")
            .expect("the port declares claim_step_at");
        let doc: Vec<&str> = PORT[..end]
            .lines()
            .rev()
            .take_while(|l| l.trim_start().starts_with("///"))
            .collect();
        let doc = doc.into_iter().rev().collect::<Vec<_>>().join("\n");
        for needle in [
            "actor_aliases",
            "step_claim_admits_an_aliased_holder_pg",
            "an_aliased_holder_is_refused_in_memory_because_it_has_no_alias_source",
        ] {
            assert!(
                doc.contains(needle),
                "the claim_step_at port doc must name {needle}; it reads:\n{doc}"
            );
        }
        assert!(
            PG_PIN.contains("fn a_claim_as_the_registered_id_takes_a_step_held_by_its_alias"),
            "the Pg pin the port doc names must still hold the admission test"
        );
    }

    /// The `///` block directly above `decl` in the port.
    fn port_doc_above(decl: &str) -> String {
        const PORT: &str = include_str!("port.rs");
        let end = PORT
            .find(decl)
            .unwrap_or_else(|| panic!("the port declares {decl}"));
        let doc: Vec<&str> = PORT[..end]
            .lines()
            .rev()
            .take_while(|l| l.trim_start().starts_with("///"))
            .collect();
        doc.into_iter().rev().collect::<Vec<_>>().join("\n")
    }

    /// The two step-and-subject writes the Pg adapter made and the port
    /// never stated (backlog 82448947, found beside 28dcc735's alias
    /// rule): the plugin-version stamp on every step insert, and the
    /// identity row a birth-by-job subject is minted with at
    /// admission. Each doc must state its rule and name the test that
    /// holds it; `include_str!` of each pin makes a renamed or deleted
    /// pin a compile error here rather than a dangling name in prose.
    // crate pin — as the alias rule's check above is.
    #[test]
    fn the_port_doc_states_the_plugin_stamp_and_the_subject_mint_and_names_their_pins() {
        const STAMP_PIN: &str =
            include_str!("../tests/the_adapters_agree_on_a_steps_plugin_version_pg.rs");
        const MINT_PIN: &str = include_str!("../tests/subject_existence_pg.rs");

        let add_step = port_doc_above("    async fn add_step_at(");
        for needle in [
            "step_plugin_version",
            "step_plugins",
            "the_adapters_agree_on_a_steps_plugin_version_pg",
        ] {
            assert!(
                add_step.contains(needle),
                "the add_step_at port doc must name {needle}; it reads:\n{add_step}"
            );
        }

        let admit = port_doc_above("    async fn create_job_with_steps_at(");
        for needle in [
            "add_step_at",
            "subjects",
            "birth",
            "subject_existence_pg",
            "birth_by_workflows_pass_gate_and_create_mints_identity",
            "in-memory adapter",
        ] {
            assert!(
                admit.contains(needle),
                "the create_job_with_steps_at port doc must name {needle}; it reads:\n{admit}"
            );
        }

        for pin in [
            // One test, run on both adapters.
            "boss_testing::adapters_agree! {",
            "async fn a_new_step_is_stamped_with_the_version_that_serves_its_kind",
        ] {
            assert!(
                STAMP_PIN.contains(pin),
                "the stamp pin must still hold {pin}"
            );
        }
        assert!(
            MINT_PIN.contains("fn birth_by_workflows_pass_gate_and_create_mints_identity"),
            "the Pg pin the port doc names must still hold the mint test"
        );
    }

    /// The in-memory half of backlog f146a13a: a sign-off records the
    /// row it wrote as a STEP_UPDATED carrying the stamp, BEFORE the
    /// caller's marker — the Pg adapter's order, pinned there by
    /// `tests/a_sign_off_stamp_survives_a_rebuild_pg.rs`.
    #[tokio::test]
    async fn a_sign_off_records_the_row_it_wrote_before_the_marker() {
        let repo = InMemoryJobs::default();
        let job = make_job("ops-request");
        repo.create_job(&job).await.unwrap();
        let step =
            Step::new(job.id, "sign-off", "Approve", 0).with_sign_offs_required(vec!["qa".into()]);
        repo.add_step(&step).await.unwrap();
        let stamp = boss_core::job::SignOffStamp {
            authority_id: "emp-1".into(),
            role: "qa".into(),
            stamped_at: Utc::now(),
            shape_hash: step.shape_hash(),
            assurance: Default::default(),
            presence_nonce: None,
            voided_at: None,
            voided_by_event: None,
        };
        let es = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::human("emp-1"),
        );
        let marker = es.event(crate::events::STEP_SIGNED_OFF, serde_json::json!({}));
        let before = repo.recorded_events().len();
        repo.append_sign_off(&step.id, &stamp, &es, &[marker])
            .await
            .unwrap();
        let recorded = repo.recorded_events();
        let kinds: Vec<&str> = recorded[before..].iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [crate::events::STEP_UPDATED, crate::events::STEP_SIGNED_OFF]
        );
        let written: Step = serde_json::from_value(recorded[before].payload.clone()).unwrap();
        assert_eq!(written.sign_offs, vec![stamp]);
    }
}
