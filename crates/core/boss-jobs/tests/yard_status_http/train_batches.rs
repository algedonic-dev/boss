//! Count actual port reads around the real yard HTTP handler; data and failures
//! are supplied by the existing InMemoryJobs adapter, not a copied yard model.
use super::*;
use boss_jobs::port::*;
use std::sync::Mutex;

pub(super) struct CountedJobs {
    pub(super) inner: Arc<InMemoryJobs>,
    calls: Mutex<Vec<&'static str>>,
    batches: Mutex<Vec<Vec<JobId>>>,
    close_on_recent: Option<JobId>,
    /// Answer a read of named metadata keys with the whole rows, as the
    /// yard read its cars before backlog aad6c5db.
    whole_cars: bool,
    /// The keys each such read named, `None` for a list of every car whole.
    car_reads: Mutex<Vec<Option<Vec<String>>>>,
    pub(super) flight: super::lanes::Flight,
}
#[async_trait::async_trait]
impl JobsRepository for CountedJobs {
    async fn create_job_with_steps_at(
        &self,
        job: &Job,
        steps: &[Step],
        now: DateTime<Utc>,
        job_events: &[boss_core::event::Event],
        step_events: &[boss_core::event::Event],
    ) -> Result<Admission, JobsError> {
        self.inner
            .create_job_with_steps_at(job, steps, now, job_events, step_events)
            .await
    }
    async fn get_job(&self, id: &JobId) -> Result<Option<Job>, JobsError> {
        self.inner.get_job(id).await
    }
    async fn resolve_job_id_prefix(&self, prefix: &str) -> Result<Vec<JobId>, JobsError> {
        self.inner.resolve_job_id_prefix(prefix).await
    }
    async fn update_job_at(
        &self,
        job: &Job,
        read: JobStatus,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner.update_job_at(job, read, now, events).await
    }
    async fn update_job_expecting_at(
        &self,
        job: &Job,
        read: JobStatus,
        expect: Option<&serde_json::Map<String, serde_json::Value>>,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner
            .update_job_expecting_at(job, read, expect, now, events)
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
        self.inner
            .merge_job_metadata_expecting_at(id, patch, judged_on, expect, stamp)
            .await
    }
    async fn merge_job_metadata_at(
        &self,
        id: &JobId,
        patch: &serde_json::Map<String, serde_json::Value>,
        judged_on: Option<&Job>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.inner
            .merge_job_metadata_at(id, patch, judged_on, stamp)
            .await
    }
    async fn close_job_at(
        &self,
        id: &JobId,
        closed_on: chrono::NaiveDate,
        owned: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
        markers: &(dyn for<'j> Fn(&'j Job) -> Vec<boss_core::event::Event> + Send + Sync),
    ) -> Result<Option<Job>, JobsError> {
        self.inner
            .close_job_at(id, closed_on, owned, stamp, markers)
            .await
    }
    async fn append_step_correction_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        self.inner.append_step_correction_at(id, entry, stamp).await
    }
    async fn append_input_classification_at(
        &self,
        id: &JobId,
        entry: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(Job, usize), JobsError> {
        self.inner
            .append_input_classification_at(id, entry, stamp)
            .await
    }
    async fn list_estate_nodes(&self) -> Result<Vec<EstateNode>, JobsError> {
        self.inner.list_estate_nodes().await
    }
    async fn declare_estate_nodes(
        &self,
        declared: &[EstateNodeInput],
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<EstateBatchOutcome, JobsError> {
        self.inner.declare_estate_nodes(declared, stamp).await
    }
    async fn recent_events_by_kind(
        &self,
        kind: &str,
        window: &EventWindow,
        limit: i64,
    ) -> Result<EventPage, JobsError> {
        self.inner.recent_events_by_kind(kind, window, limit).await
    }
    async fn step_flow_cube(
        &self,
        since: DateTime<Utc>,
    ) -> Result<Vec<boss_jobs::station_flow::FlowCell>, JobsError> {
        self.inner.step_flow_cube(since).await
    }
    async fn events_for_job(
        &self,
        job_id: &JobId,
        limit: i64,
    ) -> Result<Vec<boss_core::event::Event>, JobsError> {
        self.inner.events_for_job(job_id, limit).await
    }
    async fn repin_workflow_version_at(
        &self,
        id: &JobId,
        to_version: i32,
        plan: &boss_jobs::repin::RepinPlan,
        record: &serde_json::Value,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Job, JobsError> {
        self.inner
            .repin_workflow_version_at(id, to_version, plan, record, stamp)
            .await
    }
    async fn list_jobs(
        &self,
        filter: &JobFilter,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        let _out = self.flight.read(filter).await?;
        if filter.kind.as_deref() == Some("pr-train")
            && filter.closed_since.is_some()
            && let Some(id) = self.close_on_recent
            && let Some(mut train) = self.inner.get_job(&id).await?
            && train.status == JobStatus::Open
        {
            train.status = JobStatus::Closed;
            train.closed_on = Some(t(NOW).date_naive());
            train.metadata = json!({"outcome":"arrived", "closed_at":"2026-09-03T05:30:00Z"});
            self.inner
                .update_job_at(&train, JobStatus::Open, t(NOW), &[])
                .await?;
        }
        self.inner.list_jobs(filter, limit, offset).await
    }
    async fn list_jobs_keeping(
        &self,
        filter: &JobFilter,
        keys: Option<&[&str]>,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<Job>, i64), JobsError> {
        let _out = self.flight.read(filter).await?;
        if filter.kind.as_deref() == Some("ship-a-change") && filter.status.is_none() {
            let named = keys.map(|keys| keys.iter().map(|k| k.to_string()).collect());
            self.car_reads.lock().unwrap().push(named);
        }
        let keys = keys.filter(|_| !self.whole_cars);
        self.inner
            .list_jobs_keeping(filter, keys, limit, offset)
            .await
    }
    async fn add_step_at(
        &self,
        step: &Step,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner.add_step_at(step, now, events).await
    }
    async fn get_step(&self, id: &StepId) -> Result<Option<Step>, JobsError> {
        self.inner.get_step(id).await
    }
    async fn get_step_versioned(
        &self,
        id: &StepId,
    ) -> Result<Option<(Step, StepVersion)>, JobsError> {
        self.inner.get_step_versioned(id).await
    }
    async fn list_steps_versioned(
        &self,
        job_id: &JobId,
    ) -> Result<Vec<(Step, StepVersion)>, JobsError> {
        self.inner.list_steps_versioned(job_id).await
    }
    #[cfg(feature = "test-support")]
    async fn update_step_at(
        &self,
        step: &Step,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner.update_step_at(step, now, events).await
    }
    async fn update_step_if_unchanged_at(
        &self,
        step: &Step,
        read: StepVersion,
        now: DateTime<Utc>,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner
            .update_step_if_unchanged_at(step, read, now, events)
            .await
    }
    async fn merge_step_metadata_at(
        &self,
        id: &StepId,
        patch: &serde_json::Map<String, serde_json::Value>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<Step, JobsError> {
        self.inner.merge_step_metadata_at(id, patch, stamp).await
    }
    async fn record_step_metadata_if_unchanged_at(
        &self,
        id: &StepId,
        key: &str,
        value: &serde_json::Value,
        read: Option<StepVersion>,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<boss_jobs::first_record::FirstRecordResult, JobsError> {
        self.inner
            .record_step_metadata_if_unchanged_at(id, key, value, read, stamp)
            .await
    }
    async fn claim_step_displacing_with_intent_at(
        &self,
        step_id: &StepId,
        actor: &str,
        displaceable: &[String],
        intent: Option<boss_jobs::recovery_hold::ClaimIntent>,
        stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<Step, JobsError> {
        self.inner
            .claim_step_displacing_with_intent_at(
                step_id,
                actor,
                displaceable,
                intent,
                stamp,
                events,
            )
            .await
    }
    async fn append_sign_off(
        &self,
        step_id: &StepId,
        stamp: &boss_core::job::SignOffStamp,
        event_stamp: &boss_core::publisher::EventStamp,
        events: &[boss_core::event::Event],
    ) -> Result<(), JobsError> {
        self.inner
            .append_sign_off(step_id, stamp, event_stamp, events)
            .await
    }
    async fn record_events(&self, events: &[boss_core::event::Event]) -> Result<(), JobsError> {
        self.inner.record_events(events).await
    }
    async fn active_step_plugin_version(&self, kind: &str) -> Result<i32, JobsError> {
        self.inner.active_step_plugin_version(kind).await
    }
    async fn list_steps(&self, job_id: &JobId) -> Result<Vec<Step>, JobsError> {
        self.calls.lock().unwrap().push("single");

        self.inner.list_steps(job_id).await
    }
    async fn queue_age(&self, scope: &JobScope) -> Result<Vec<QueueAgeRow>, JobsError> {
        self.inner.queue_age(scope).await
    }
    async fn count_in_flight_steps_by_kind(&self, step_kind: &str) -> Result<i64, JobsError> {
        self.inner.count_in_flight_steps_by_kind(step_kind).await
    }
    async fn count_open_jobs_for_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<i64, JobsError> {
        self.inner.count_open_jobs_for_workflow(kind, version).await
    }
    async fn jobs_pinned_to_workflow(
        &self,
        kind: &str,
        version: i32,
    ) -> Result<PinnedJobs, JobsError> {
        self.inner.jobs_pinned_to_workflow(kind, version).await
    }
    async fn count_jobs_by_kind(
        &self,
        status: Option<JobStatus>,
        scope: &JobScope,
    ) -> Result<Vec<(String, i64)>, JobsError> {
        self.inner.count_jobs_by_kind(status, scope).await
    }
    async fn resolve_blockers(
        &self,
        ids: &[StepId],
    ) -> Result<Vec<(StepId, StepStatus)>, JobsError> {
        self.inner.resolve_blockers(ids).await
    }
    async fn record_step_write_refusal_at(
        &self,
        refusal: &boss_jobs::refusals::StepWriteRefusal,
        now: DateTime<Utc>,
    ) -> Result<(), JobsError> {
        self.inner.record_step_write_refusal_at(refusal, now).await
    }
    async fn step_write_refusals(
        &self,
        limit: i64,
    ) -> Result<Vec<boss_jobs::refusals::RecordedRefusal>, JobsError> {
        self.inner.step_write_refusals(limit).await
    }
    async fn list_steps_for_jobs(&self, ids: &[JobId]) -> Result<Vec<Step>, JobsError> {
        self.calls.lock().unwrap().push("batch");
        self.batches.lock().unwrap().push(ids.to_vec());
        self.flight.steps(ids)?;
        self.inner.list_steps_for_jobs(ids).await
    }
}

pub(super) fn counted_app(jobs: Arc<CountedJobs>) -> axum::Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations.seed(dock_station_row()).unwrap();
    let mut state = JobsApiState::minimal(
        jobs,
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        Arc::new(
            FakePolicyClient::builder()
                .allow("operator", Action::Read, Resource::job(), Scope::All)
                .allow("builder", Action::Read, Resource::job(), Scope::Self_)
                .build(),
        ),
        Arc::new(boss_clock_client::FixedClockClient::new(
            boss_clock_client::ClockNow {
                now: t(NOW),
                simulated: false,
                epoch_start: None,
                epoch_end: None,
                paused: false,
                restart_in_progress: false,
                warp_factor: None,
            },
        )),
    );
    state.stations = Some(stations);
    router(state)
}

pub(super) async fn population() -> (Arc<CountedJobs>, Vec<Job>) {
    let inner = Arc::new(InMemoryJobs::new());
    let mut rows = Vec::new();
    for n in 0..5 {
        let status = if n < 2 {
            JobStatus::Open
        } else {
            JobStatus::Closed
        };
        let mut train = job(
            "pr-train",
            &Uuid::from_u128(0x7700 + n).to_string(),
            &format!("train #{n}"),
            status,
            json!({}),
        );
        train.owner_id = "emp-another".into();
        inner.create_job_at(&train, t(NOW), &[]).await.unwrap();
        for order in [1, 0] {
            let mut s = step(
                &train.id,
                &format!("phase-{order}"),
                "Actual train phase",
                StepStatus::Ready,
                json!({}),
            );
            s.sort_order = order;
            inner.add_step_at(&s, t(NOW), &[]).await.unwrap();
        }
        rows.push(train);
    }
    (
        Arc::new(CountedJobs {
            inner,
            calls: Mutex::new(Vec::new()),
            batches: Mutex::new(Vec::new()),
            close_on_recent: None,
            whole_cars: false,
            car_reads: Mutex::default(),
            flight: Default::default(),
        }),
        rows,
    )
}

/// A train's gate whose submission the server accepted says so in the
/// bound source, which the held read's query does not judge
/// (`yard::unawaited_on_its_row`), so its row comes back. No car carries
/// its branch, so no settled rule drops it either: only the yard's own
/// train rule keeps its steps, the gate's whole receipt, from being read
/// (backlog aad6c5db; nothing held that rule until this).
#[tokio::test]
async fn a_trains_accepted_gate_is_listed_and_its_steps_are_not_read() {
    use boss_jobs::registry::{InMemoryWorkflows, WorkflowSpec};
    let kinds = Arc::new(InMemoryWorkflows::new());
    let mut spec = WorkflowSpec::platform_seed(
        "gate-run",
        "Fixture",
        "platform",
        vec!["custom".into()],
        vec![],
    );
    spec.version = 16;
    spec.metadata_schema = json!({"type":"object", "immutable_fields":["gate_submission"]});
    kinds.seed(spec).unwrap();
    let inner = Arc::new(InMemoryJobs::new().with_workflows(kinds));

    let mut ids = Vec::new();
    for (n, branch, train) in [(1_u128, "train/one", true), (2, "feat/owed", false)] {
        let mut gate = job(
            "gate-run",
            &Uuid::from_u128(0xc000 + n).to_string(),
            "An accepted gate",
            JobStatus::Open,
            json!({"branch":branch, "sha":"abc123", "train_gate":train, "hold":"waits"}),
        );
        gate.opened_on = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
        inner.create_job_at(&gate, t(NOW), &[]).await.unwrap();
        let command = serde_json::from_value(json!({
            "contract_version": 2,
            "idempotency_key": Uuid::from_u128(n),
            "expected": {"gate_submission": {"present": false}},
            "patch": {"gate_submission": {
                "contract_version": 1,
                "command": Uuid::from_u128(n),
                "submitted_by": "automation:train-conductor",
                "supervisor": "automation:train-conductor",
                "intent": {
                    "contract_version": 1,
                    "packet": gate.id,
                    "namespace": "boss-gates",
                    "name": "gate-x",
                    "head": "abc123",
                    "mode": "full",
                    "file_id": "file",
                    "sha256": "0".repeat(64),
                    "size_bytes": 1
                },
                "source": gate.metadata
            }},
            "immutable_keys": ["gate_submission"]
        }))
        .unwrap();
        let stamp = boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::automation("train-conductor"),
        );
        inner
            .conditional_job_metadata_at(&gate.id, &command, None, &stamp)
            .await
            .unwrap();
        // Only an open packet takes a submission; the verdict closes it.
        let mut accepted = inner.get_job(&gate.id).await.unwrap().unwrap();
        accepted.status = JobStatus::Closed;
        accepted.closed_on = Some(gate.opened_on);
        inner
            .update_job_at(&accepted, JobStatus::Open, t(NOW), &[])
            .await
            .unwrap();
        assert_eq!(
            boss_jobs::stranded::is_train_gate(&accepted.metadata),
            train,
            "case error: the word is read off a readable source"
        );
        assert!(!boss_jobs::yard::unawaited_on_its_row(&accepted, &[]));
        ids.push(gate.id);
    }
    // Push both past the recency window, which reads whatever it holds.
    for n in 0..boss_jobs::yard::GATE_RUN_WINDOW {
        let newer = job(
            "gate-run",
            &Uuid::from_u128(0xe000 + u128::from(n.unsigned_abs())).to_string(),
            "A newer gate",
            JobStatus::Closed,
            json!({"branch":"main", "main_gate": true}),
        );
        inner.create_job_at(&newer, t(NOW), &[]).await.unwrap();
    }
    let jobs = Arc::new(CountedJobs {
        inner: inner.clone(),
        calls: Mutex::new(Vec::new()),
        batches: Mutex::new(Vec::new()),
        close_on_recent: None,
        whole_cars: false,
        car_reads: Mutex::default(),
        flight: Default::default(),
    });
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let batches = jobs.batches.lock().unwrap();
    let read = |id| batches.iter().any(|batch| batch.contains(id));
    let seen: Vec<_> = ids
        .iter()
        .map(|id| (inner.times_listed(id), read(id)))
        .collect();
    assert_eq!(
        seen,
        [(1, false), (1, true)],
        "both rows come back; only the one no train owns has its steps read"
    );
}

#[tokio::test]
async fn train_steps_use_one_storage_batch_for_the_complete_population() {
    let (jobs, rows) = population().await;
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trains"].as_array().unwrap().len(), 2);
    assert_eq!(body["recent"].as_array().unwrap().len(), 3);
    {
        let calls = jobs.calls.lock().unwrap();
        eprintln!("actual yard step port calls: {calls:?}");
        assert_eq!(
            calls.iter().filter(|c| **c == "single").count(),
            0,
            "train count must not multiply storage round trips"
        );
        assert_eq!(calls.iter().filter(|c| **c == "batch").count(), 1);
        let batches = jobs.batches.lock().unwrap();
        let requested: std::collections::BTreeSet<_> =
            batches[0].iter().map(ToString::to_string).collect();
        assert_eq!(requested, rows.iter().map(|r| r.id.to_string()).collect());
    }
    for row in &rows {
        let ordered = jobs.inner.list_steps(&row.id).await.unwrap();
        assert_eq!(
            ordered.iter().map(|s| s.sort_order).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }
}

#[tokio::test]
async fn failed_open_or_recent_train_batch_never_clears_the_track() {
    for failed_index in [0, 4] {
        let (jobs, rows) = population().await;
        jobs.inner.fail_steps_read(&rows[failed_index].id);
        let (status, _) = get(&counted_app(jobs), "operator").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }
}

#[tokio::test]
async fn an_empty_or_withheld_population_does_not_issue_a_step_batch() {
    let (jobs, _) = population().await;
    let (status, body) = get(&counted_app(jobs.clone()), "builder").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trains"].as_array().unwrap().len(), 0);
    assert!(jobs.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_train_closing_between_the_two_lists_keeps_its_steps_in_both() {
    let inner = Arc::new(InMemoryJobs::new());
    let train = job(
        "pr-train",
        &Uuid::from_u128(0x9900).to_string(),
        "A closing train",
        JobStatus::Open,
        json!({}),
    );
    inner.create_job_at(&train, t(NOW), &[]).await.unwrap();
    let boarded = step(
        &train.id,
        "collect",
        "Boarded",
        StepStatus::Completed,
        json!({"completed_at":"2026-09-03T05:00:00Z"}),
    );
    inner.add_step_at(&boarded, t(NOW), &[]).await.unwrap();
    let jobs = Arc::new(CountedJobs {
        inner,
        calls: Mutex::new(Vec::new()),
        batches: Mutex::new(Vec::new()),
        close_on_recent: Some(train.id),
        whole_cars: false,
        car_reads: Mutex::default(),
        flight: Default::default(),
    });
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trains"][0]["id"], train.id.to_string());
    assert_eq!(body["trains"][0]["boarded_at"], "2026-09-03T05:00:00Z");
    assert_eq!(body["recent"][0]["id"], train.id.to_string());
    assert_eq!(
        body["recent"][0]["journey_seconds"], 1800,
        "the same train's later terminal row must retain its actual boarding step: {body}"
    );
    assert_eq!(jobs.batches.lock().unwrap()[0], vec![train.id, train.id]);
}

async fn remaining_population(jobs: &CountedJobs) -> Vec<Vec<JobId>> {
    let mut populations = Vec::new();
    for (group, kind) in [
        "gate-run",
        "maintenance-cluster-converge",
        "maintenance-forge-converge",
        "maintenance-boss-gcp-converge",
        "ship-a-change",
    ]
    .into_iter()
    .enumerate()
    {
        let mut ids = Vec::new();
        for n in 0..3 {
            let mut row = job(
                kind,
                &Uuid::from_u128(0xd000 + group as u128 * 16 + n).to_string(),
                "A retained yard packet",
                JobStatus::Open,
                json!({"branch":format!("fix/retained-{group}-{n}")}),
            );
            row.owner_id = "emp-another".into();
            jobs.inner.create_job_at(&row, t(NOW), &[]).await.unwrap();
            for order in [1, 0] {
                let mut s = step(
                    &row.id,
                    if order == 0 { "review" } else { "run" },
                    "Original ordered step",
                    StepStatus::Ready,
                    json!({}),
                );
                s.sort_order = order;
                jobs.inner.add_step_at(&s, t(NOW), &[]).await.unwrap();
            }
            ids.push(row.id);
        }
        populations.push(ids);
    }
    populations
}

#[tokio::test]
async fn gates_converges_and_dock_each_use_one_complete_storage_batch() {
    let (jobs, _) = population().await;
    let selected = remaining_population(&jobs).await;
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let calls = jobs.calls.lock().unwrap();
    eprintln!("actual mixed yard step port calls: {calls:?}");
    assert_eq!(
        calls.iter().filter(|c| **c == "single").count(),
        0,
        "gate/converge/dock packet counts must not multiply round trips"
    );
    let batches = jobs.batches.lock().unwrap();
    assert_eq!(batches.len(), 4, "train, gates, all converge kinds, dock");
    assert_eq!(
        batches.iter().map(Vec::len).sum::<usize>(),
        20,
        "recent/open gate overlap is read once, without losing any selected packet"
    );
    let sets: Vec<std::collections::BTreeSet<_>> = batches
        .iter()
        .map(|ids| ids.iter().map(ToString::to_string).collect())
        .collect();
    assert!(sets.contains(&selected[0].iter().map(ToString::to_string).collect()));
    assert!(
        sets.contains(
            &selected[1..4]
                .iter()
                .flatten()
                .map(ToString::to_string)
                .collect()
        )
    );
    assert!(sets.contains(&selected[4].iter().map(ToString::to_string).collect()));
    assert_eq!(body["dock_source"], "station", "{body}");
    assert_eq!(
        body["dock"].as_array().unwrap().len(),
        3,
        "all original review steps remain attached: {body}"
    );
}

#[tokio::test]
async fn all_remaining_batches_keep_narrow_and_unreadable_scopes_empty() {
    for user in ["builder", "no-grant"] {
        let (jobs, _) = population().await;
        remaining_population(&jobs).await;
        let (status, body) = get(&counted_app(jobs.clone()), user).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            jobs.calls.lock().unwrap().is_empty(),
            "an empty or withheld selection must not read other callers' steps"
        );
    }
}

#[tokio::test]
async fn gate_and_dock_batch_failures_keep_the_original_refusal_posture() {
    for group in [0, 4] {
        let (jobs, _) = population().await;
        let selected = remaining_population(&jobs).await;
        jobs.inner.fail_steps_read(&selected[group][1]);
        let (status, body) = get(&counted_app(jobs), "operator").await;
        if group == 0 {
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        } else {
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["dock_source"], "unavailable", "{body}");
            assert!(body["dock"].as_array().unwrap().is_empty(), "{body}");
        }
    }
}

#[tokio::test]
async fn dock_batch_keeps_candidates_without_steps_until_the_registry_predicate() {
    let (jobs, _) = population().await;
    let mut selected = remaining_population(&jobs).await;
    let empty = job(
        "ship-a-change",
        &Uuid::from_u128(0xef00).to_string(),
        "A candidate without a review",
        JobStatus::Open,
        json!({"branch":"fix/no-review"}),
    );
    jobs.inner.create_job_at(&empty, t(NOW), &[]).await.unwrap();
    selected[4].push(empty.id);
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["dock"].as_array().unwrap().len(),
        3,
        "missing review excludes only that candidate: {body}"
    );
    let expected: std::collections::BTreeSet<_> =
        selected[4].iter().map(ToString::to_string).collect();
    assert!(
        jobs.batches.lock().unwrap().iter().any(|ids| ids
            .iter()
            .map(ToString::to_string)
            .collect::<std::collections::BTreeSet<_>>()
            == expected),
        "membership is judged after all scoped candidates' steps are read"
    );
}

#[tokio::test]
async fn station_queue_and_summary_read_one_batch_of_scoped_candidate_steps() {
    let (jobs, _) = population().await;
    let selected = remaining_population(&jobs).await;
    let app = counted_app(jobs.clone());
    let base = "/api/stations/loading-dock/queue";
    for path in [base.to_string(), format!("{base}/summary?head=1")] {
        for (role, expected) in [("operator", 3), ("builder", 0)] {
            jobs.calls.lock().unwrap().clear();
            jobs.batches.lock().unwrap().clear();
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path.as_str())
                        .header("x-boss-user", user_header(role))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{role} at {path}");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["total"], expected, "{role} at {path}");
            let calls = jobs.calls.lock().unwrap();
            let batches = jobs.batches.lock().unwrap();
            if role == "operator" {
                assert_eq!(*calls, ["batch"], "{path} step read calls");
                let requested: std::collections::BTreeSet<_> =
                    batches[0].iter().map(ToString::to_string).collect();
                assert_eq!(
                    requested,
                    selected[4].iter().map(ToString::to_string).collect()
                );
            } else {
                assert!(calls.is_empty(), "an empty scope reads no steps at {path}");
            }
        }
    }
}

/// The yard asks for the three keys it reads of every car, and answers
/// what it answered when it read the cars whole (backlog aad6c5db): the
/// same body, over cars that settle a lane by their branch, by a name
/// they were re-railed off, and that stand on a siding.
#[tokio::test]
async fn the_yard_answers_the_same_from_the_cars_it_reads_and_the_whole_cars() {
    let mut bodies = Vec::new();
    for whole_cars in [true, false] {
        let inner = Arc::new(InMemoryJobs::new());
        seed_full(&inner).await;
        let car = |n: u128, status, metadata: Value| {
            let mut metadata = metadata;
            // What a car carries that the yard reads nothing of.
            metadata["regate_receipt"] = json!("{\"verdict\":\"green\"}");
            metadata["summary"] = json!("why");
            metadata["train"] = json!("11111111-1111-1111-1111-111111111111");
            job(
                "ship-a-change",
                &Uuid::from_u128(0xf000 + n).to_string(),
                "A car",
                status,
                metadata,
            )
        };
        let origins = json!([{"branch": "fix/old-name", "head": "a"}, {"head": "b"}, 7]);
        let cars = [
            car(
                0,
                JobStatus::Closed,
                json!({"branch": "fix/landed", "delivery_channel": "config"}),
            ),
            car(
                1,
                JobStatus::Open,
                json!({"branch": "fix/new-name", "rerail_origins": origins}),
            ),
            car(
                2,
                JobStatus::Open,
                json!({"branch": "fix/reworked", "delivery_channel": "infra"}),
            ),
            car(3, JobStatus::Cancelled, json!({"branch": "fix/dropped"})),
            car(4, JobStatus::Closed, json!({"branch": null})),
            car(5, JobStatus::Closed, json!({})),
        ];
        for car in &cars {
            inner.create_job_at(car, t(NOW), &[]).await.unwrap();
        }
        let train = JobId::from_uuid(Uuid::from_u128(0x11111111111111111111111111111111));
        let mut train = inner.get_job(&train).await.unwrap().unwrap();
        train.metadata["boarded_jobs"] = json!([0, 1, 2, 5].map(|n: usize| cars[n].id.to_string()));
        inner
            .update_job_at(&train, JobStatus::Open, t(NOW), &[])
            .await
            .unwrap();
        for (n, branch, verdict, held) in [
            (0, "fix/landed", "failed", false),
            (1, "fix/old-name", "failed", false),
            (2, "fix/new-name", "green", true),
            (3, "fix/reworked", "failed", false),
            (4, "fix/dropped", "green", false),
            (5, "fix/nobody", "green", true),
            (6, "fix/adrift", "green", false),
        ] {
            history_gate(&inner, n, branch, verdict, held).await;
        }
        let jobs = Arc::new(CountedJobs {
            inner,
            calls: Mutex::new(Vec::new()),
            batches: Mutex::new(Vec::new()),
            close_on_recent: None,
            whole_cars,
            car_reads: Mutex::default(),
            flight: Default::default(),
        });
        let (status, mut body) = get(&counted_app(jobs.clone()), "operator").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            *jobs.car_reads.lock().unwrap(),
            [Some(boss_jobs::yard::CAR_KEYS.map(String::from).to_vec())],
            "one page of cars, and of each the named keys alone"
        );
        body.as_object_mut().unwrap().remove("read_ms");
        bodies.push(body);
    }
    let [whole, named] = &bodies[..] else {
        unreachable!("two reads")
    };
    // The case's own honesty: each key a car is read for moves a lane.
    let siding: Vec<_> = whole["sidings"].as_array().unwrap().iter().collect();
    assert_eq!(
        siding.iter().map(|c| &c["channel"]).collect::<Vec<_>>(),
        ["config", "software", "infra", "software"],
        "{whole}"
    );
    assert_eq!(siding[0]["branch"], "fix/landed", "{whole}");
    assert_eq!(
        lane_branches(whole, "garage"),
        ["feat/broken", "fix/reworked"],
        "landed by its own name, or by the one a car moved off: {whole}"
    );
    assert_eq!(lane_branches(whole, "held"), ["fix/nobody"], "{whole}");
    assert_eq!(named, whole);
}

/// Every car ever built is one question, not one a thousand (backlog
/// aad6c5db): each page of the list sorts and counts all of them again,
/// so 4,531 cars were asked for five times over on each read of the yard.
#[tokio::test]
async fn the_yard_asks_once_for_more_cars_than_a_page_of_a_list_holds() {
    let inner = Arc::new(InMemoryJobs::new());
    let cars: Vec<String> = (0..1001_u128)
        .map(|n| Uuid::from_u128(0xf0000 + n).to_string())
        .collect();
    for (n, id) in cars.iter().enumerate() {
        let landed = json!({"branch": format!("fix/landed-{n}")});
        let car = job("ship-a-change", id, "A car", JobStatus::Closed, landed);
        inner.create_job_at(&car, t(NOW), &[]).await.unwrap();
        // A red gate-run of the first and of the last: a car left out of
        // the read would leave its branch in the garage as work owed.
        if n == 0 || n == cars.len() - 1 {
            let branch = format!("fix/landed-{n}");
            history_gate(&inner, n as u128, &branch, "failed", false).await;
        }
    }
    let jobs = Arc::new(CountedJobs {
        inner,
        calls: Mutex::new(Vec::new()),
        batches: Mutex::new(Vec::new()),
        close_on_recent: None,
        whole_cars: false,
        car_reads: Mutex::default(),
        flight: Default::default(),
    });
    let (status, body) = get(&counted_app(jobs.clone()), "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(jobs.car_reads.lock().unwrap().len(), 1, "one question");
    assert!(lane_branches(&body, "garage").is_empty(), "{body}");
}
