//! The jobs service accepts an evidence-only run's receipt in one
//! transaction (backlog dd49f300; design a0951d90 Q1 to Q3, David; review
//! a4bd0c01 F2): `building` and the `evidence-recorded` terminal commit
//! together with the receipt, or nothing is written.
//!
//! Run on the SHIPPED agent-run row, against both adapters, so neither can
//! accept what the other refuses. The Postgres races follow at the end:
//! each is observed WAITING on the acceptance's lock, or the acceptance on
//! its own, rather than left to a schedule.
//!
//! Once the receipt stands, a car or gate-run may not come to name that run
//! (dd49f300, `decided_2026_12_16`): every writer of the link refuses it,
//! and a link and a receipt that race never both stand.
//!
//! Its one production caller is `POST /api/agent-runs/{id}/evidence-receipt`
//! (`the_runs_own_agent_ends_it_on_recorded_evidence`).

use std::sync::Arc;

use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::agent_runs::EDGE_KEY;
use boss_jobs::agent_runs::evidence_only::{
    Acceptance, AcceptanceConflict, AcceptanceRequest, EVIDENCE_RESULT, EVIDENCE_TERMINAL,
    PrepareReceiptError, RECEIPT_FIELD, receipt_matches,
};
use boss_jobs::conditional_metadata::Command;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::execution_inputs::sha256_hex;
use boss_jobs::flow_resources::{RELEASED, RESERVED, held_claim_id};
use boss_jobs::pools::{InMemoryPools, PgPools, PoolRegistry};
use boss_jobs::registry::{WorkflowSpec, seedable_platform_workflows};
use boss_jobs::{
    Admission, InMemoryJobs, InMemoryWorkflows, JobsError, JobsRepository, PgJobs, PgWorkflows,
    WorkflowRegistry,
};
use boss_testing::TestDb;
use chrono::Utc;
use serde_json::{Map, Value, json};

const HOLDER: &str = "agent-claude";
const REPORT: &str = "Measured on main; no source slice remains.\n";
const REASON: &str = "evidence only: the fix is already on main";

struct Fixture<J> {
    jobs: J,
    workflows: Arc<dyn WorkflowRegistry>,
    pools: Arc<dyn PoolRegistry>,
    db: Option<sqlx::PgPool>,
}

fn memory() -> Fixture<InMemoryJobs> {
    let workflows = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        if spec.kind != "agent-run" {
            workflows.seed(spec).expect("seed the other kinds");
        }
    }
    let pools = Arc::new(InMemoryPools::default());
    Fixture {
        jobs: InMemoryJobs::new()
            .with_workflows(workflows.clone())
            .with_resource_pools(pools.clone()),
        workflows,
        pools,
        db: None,
    }
}

fn on_postgres(db: &TestDb) -> Fixture<PgJobs> {
    Fixture {
        jobs: PgJobs::for_fixture(db.pool.clone()),
        workflows: Arc::new(PgWorkflows::for_fixture(db.pool.clone())),
        pools: Arc::new(PgPools::new(db.pool.clone())),
        db: Some(db.pool.clone()),
    }
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("receipt-test".into()))
}

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn shipped_row() -> WorkflowSpec {
    seedable_platform_workflows()
        .into_iter()
        .find(|spec| spec.kind == "agent-run")
        .expect("the bundle ships agent-run")
}

/// An open builder run standing at an active `building`, and the parent
/// step it claimed.
struct Scene {
    run: JobId,
    parent: JobId,
    parent_step: StepId,
    request: AcceptanceRequest,
}

/// Everything the acceptance may move, and everything it may not.
#[derive(Debug, PartialEq)]
struct Standing {
    run: Job,
    steps: Vec<Step>,
    parent: Job,
    parent_step: Step,
    recorded: usize,
}

impl<J: JobsRepository> Fixture<J> {
    async fn publish(&self, spec: WorkflowSpec) -> WorkflowSpec {
        self.workflows
            .publish_authored(spec, JobId::new(), stamp().actor(), Utc::now())
            .await
            .expect("publish the run's protocol")
    }

    async fn scene(&self) -> Scene {
        let spec = self.publish(shipped_row()).await;
        self.scene_on(&spec, StepStatus::Active, true).await
    }

    async fn scene_on(&self, spec: &WorkflowSpec, building: StepStatus, born: bool) -> Scene {
        let mut parent = packet("backlog-item", json!({}));
        parent.title = "The parent".into();
        let mut source = Step::new(parent.id, "task", "Build the change", 0);
        source.spec_slug = Some("build".into());
        source.assignee_id = Some(HOLDER.into());
        source.status = StepStatus::Active;
        let mut run = packet("agent-run", json!({}));
        run.workflow_version = spec.version;
        run.metadata = json!({
            "packet": parent.id,
            "step": "build",
            "agent": HOLDER,
            "model": "opus-5-5",
            "budget_usd": 5.0,
            "effort": "high",
            "profile": "builder",
            "claim_receipt": source,
            "report": REPORT,
        });
        source.metadata = json!({ (EDGE_KEY): run.id });
        self.jobs.create_job(&parent).await.expect("the parent");
        self.jobs.add_step(&source).await.expect("the parent step");

        let mut steps = boss_jobs::registry::materialize_steps(
            spec,
            &run.subject,
            run.id,
            &run.metadata,
            StepId::new,
        );
        for step in &mut steps {
            match step.spec_slug.as_deref() {
                Some("claimed" | "briefed") => step.status = StepStatus::Completed,
                Some("building") => {
                    step.status = building;
                    step.assignee_id = Some(HOLDER.into());
                }
                _ => {}
            }
        }
        if born {
            self.admit(&run, &steps).await;
        } else {
            // No admission on the record: history cannot show a zero is one.
            self.jobs.create_job(&run).await.expect("the run");
            for step in &steps {
                self.jobs.add_step(step).await.expect("the run's step");
            }
        }
        Scene {
            run: run.id,
            parent: parent.id,
            parent_step: source.id,
            request: AcceptanceRequest {
                run: run.id,
                parent_job: parent.id,
                parent_step: source.id,
                reason: REASON.into(),
                report_sha256: sha256_hex(REPORT.as_bytes()),
                resource_claim: None,
            },
        }
    }

    /// Admit a packet with its birth on the record.
    async fn admit(&self, job: &Job, steps: &[Step]) {
        let born = stamp();
        let events: Vec<Event> = steps
            .iter()
            .map(|step| born.event(STEP_CREATED, step_state_payload(step)))
            .collect();
        let admission = self
            .jobs
            .create_job_with_steps_at(
                job,
                steps,
                born.timestamp,
                &[born.event(JOB_CREATED, json!(job))],
                &events,
            )
            .await
            .expect("admit the packet");
        assert_eq!(admission, Admission::Admitted);
    }

    /// Admit a packet, read back as it stands.
    async fn standing_packet(&self, kind: &str, metadata: Value) -> Job {
        let packet = packet(kind, metadata);
        self.admit(&packet, &[]).await;
        let stored = self.jobs.get_job(&packet.id).await.expect("read");
        stored.expect("the packet stands")
    }

    /// `packet` is the row it was, with its birth alone on the record.
    async fn is_unmoved(&self, packet: &Job, why: &str) {
        let now = self.jobs.get_job(&packet.id).await.expect("read");
        assert_eq!(now.as_ref(), Some(packet), "{why}: nothing written");
        let recorded = self.events(packet.id).await;
        assert_eq!(recorded.len(), 1, "{why}: nothing recorded: {recorded:?}");
    }

    async fn events(&self, run: JobId) -> Vec<(String, Value)> {
        match &self.db {
            Some(pool) => sqlx::query_as(
                "SELECT kind, payload FROM event_outbox
                  WHERE payload->>'job_id' = $1 OR payload->>'id' = $1 ORDER BY id",
            )
            .bind(run.to_string())
            .fetch_all(pool)
            .await
            .expect("read the outbox"),
            None => self
                .jobs
                .events_for_job(&run, 1000)
                .await
                .expect("read the log")
                .into_iter()
                .map(|event| (event.kind, event.payload))
                .collect(),
        }
    }

    async fn standing(&self, scene: &Scene) -> Standing {
        let job = |id: JobId| async move {
            let job = self.jobs.get_job(&id).await.expect("read a packet");
            job.expect("the packet stands")
        };
        Standing {
            run: job(scene.run).await,
            steps: self.jobs.list_steps(&scene.run).await.expect("the steps"),
            parent: job(scene.parent).await,
            parent_step: self
                .jobs
                .get_step(&scene.parent_step)
                .await
                .expect("read the parent step")
                .expect("the parent step stands"),
            recorded: self.events(scene.run).await.len(),
        }
    }

    async fn step(&self, scene: &Scene, slug: &str) -> Step {
        self.jobs
            .list_steps(&scene.run)
            .await
            .expect("the steps")
            .into_iter()
            .find(|step| step.spec_slug.as_deref() == Some(slug))
            .unwrap_or_else(|| panic!("no step `{slug}`"))
    }

    async fn accept(&self, request: &AcceptanceRequest) -> Acceptance {
        self.jobs
            .accept_evidence_receipt_at(request, &stamp())
            .await
            .expect("the store answers")
    }

    /// `request` is answered `expected` and writes nothing at all.
    async fn answers(
        &self,
        scene: &Scene,
        request: &AcceptanceRequest,
        expected: Acceptance,
        why: &str,
    ) {
        let before = self.standing(scene).await;
        assert_eq!(self.accept(request).await, expected, "{why}");
        assert_eq!(self.standing(scene).await, before, "{why}: nothing written");
    }

    async fn refuses(&self, scene: &Scene, error: PrepareReceiptError, why: &str) {
        self.answers(scene, &scene.request, Acceptance::Refused(error), why)
            .await;
    }

    async fn accepted(&self, scene: &Scene) -> Value {
        match self.accept(&scene.request).await {
            Acceptance::Accepted(receipt) => receipt,
            other => panic!("expected an acceptance, got {other:?}"),
        }
    }

    async fn patch_run(&self, scene: &Scene, patch: Value) {
        self.jobs
            .merge_job_metadata_at(&scene.run, &obj(patch), None, &stamp())
            .await
            .expect("patch the run");
    }
}

fn packet(kind: &str, metadata: Value) -> Job {
    Job {
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "receipt-fixture"),
            "A packet beside an evidence receipt",
            "emp-bootstrap-admin",
            Priority::Standard,
            Utc::now().date_naive(),
        )
    }
}

boss_testing::adapters_agree! {
    adapters {
        in_memory => { (memory(), ()) },
        postgres => {
            let db = TestDb::new().await;
            (on_postgres(&db), db)
        },
    }
    cases {
        both_steps_commit_with_the_receipt,
        an_exact_retry_reads_its_receipt_back,
        another_request_for_an_accepted_run_conflicts,
        a_recorded_delivery_refuses,
        an_unread_source_refuses,
        a_parent_that_moved_refuses,
        a_wait_on_the_parent_stands,
        a_run_that_is_not_ready_for_a_receipt_refuses,
        a_protocol_without_the_terminal_refuses,
        what_building_held_is_released_in_the_same_commit,
        no_writer_links_a_delivery_to_an_accepted_run,
        a_link_that_already_stands_saves_as_before,
        a_run_not_ended_on_evidence_is_linked_as_before,
    }
}

async fn both_steps_commit_with_the_receipt<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    let before = f.standing(&scene).await;
    let receipt = f.accepted(&scene).await;

    let building = f.step(&scene, "building").await;
    let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
    assert_eq!(building.metadata["result"], EVIDENCE_RESULT);
    assert_eq!(terminal.metadata[RECEIPT_FIELD], receipt);
    assert!(receipt_matches(
        &receipt,
        &scene.run.to_string(),
        &scene.parent.to_string(),
        &scene.parent_step.to_string(),
        REPORT,
    ));
    for step in [&building, &terminal] {
        assert_eq!(step.status, StepStatus::Completed);
        assert_eq!(step.completed_by.as_ref(), Some(stamp().actor()));
        assert!(step.completed_at.is_some() && step.completed_on.is_some());
    }

    // Each step's state event is the row as stored, with its markers.
    let recorded = f.events(scene.run).await.split_off(before.recorded);
    let kinds: Vec<&str> = recorded.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "jobs.step.updated",
            "jobs.step.completed",
            "step.done.task",
            "jobs.step.updated",
            "jobs.step.completed",
            "step.done.outcome",
        ]
    );
    for (index, step) in [(0, &building), (3, &terminal)] {
        let state: Step = serde_json::from_value(recorded[index].1.clone()).expect("a step");
        assert_eq!(&state, step);
    }

    // Nothing else moved: the run stays open for its caller to settle,
    // its other endings are undecided, and the parent is untouched.
    let after = f.standing(&scene).await;
    assert_eq!(after.run, before.run);
    assert_eq!(after.parent, before.parent);
    assert_eq!(after.parent_step, before.parent_step);
    for (was, is) in before.steps.iter().zip(&after.steps) {
        if ![building.id, terminal.id].contains(&is.id) {
            assert_eq!(was, is);
        }
    }
}

async fn an_exact_retry_reads_its_receipt_back<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    let receipt = f.accepted(&scene).await;
    let replayed = Acceptance::Replayed(receipt);
    f.answers(&scene, &scene.request, replayed.clone(), "at once")
        .await;

    // The receipt outlives what it was judged on.
    let mut released = f.standing(&scene).await.parent_step;
    released.status = StepStatus::Ready;
    released.assignee_id = None;
    f.jobs.update_step(&released).await.expect("release");
    f.patch_run(&scene, json!({ "report": "rewritten later" }))
        .await;
    f.answers(&scene, &scene.request, replayed.clone(), "parent returned")
        .await;

    let mut closed = f.standing(&scene).await.run;
    closed.status = JobStatus::Closed;
    f.jobs.update_job(&closed).await.expect("close the run");
    f.answers(&scene, &scene.request, replayed, "run closed")
        .await;
}

async fn another_request_for_an_accepted_run_conflicts<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    let stale = AcceptanceRequest {
        report_sha256: sha256_hex(b"another report"),
        ..scene.request.clone()
    };
    f.answers(
        &scene,
        &stale,
        Acceptance::Conflict(AcceptanceConflict::ReportChanged),
        "a report the run does not store",
    )
    .await;

    f.accepted(&scene).await;
    let other = scene.request.clone();
    for (why, request) in [
        ("the report", stale),
        (
            "the reason",
            AcceptanceRequest {
                reason: "another reason".into(),
                ..other.clone()
            },
        ),
        (
            "the parent step",
            AcceptanceRequest {
                parent_step: StepId::new(),
                ..other.clone()
            },
        ),
        (
            "the parent",
            AcceptanceRequest {
                parent_job: JobId::new(),
                ..other
            },
        ),
    ] {
        f.answers(
            &scene,
            &request,
            Acceptance::Conflict(AcceptanceConflict::AlreadyRecorded),
            why,
        )
        .await;
    }
}

async fn a_recorded_delivery_refuses<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let spec = f.publish(shipped_row()).await;
    for kind in ["ship-a-change", "gate-run"] {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        let mut link = packet(kind, json!({ (EDGE_KEY): scene.run }));
        f.admit(&link, &[]).await;
        f.refuses(&scene, PrepareReceiptError::DeliveryConflict, kind)
            .await;
        link.status = JobStatus::Closed;
        f.jobs.update_job(&link).await.expect("close the link");
        f.refuses(&scene, PrepareReceiptError::DeliveryConflict, kind)
            .await;
    }

    // A car a repair has since moved to another run is still this run's.
    let scene = f.scene_on(&spec, StepStatus::Active, true).await;
    let mut car = packet("ship-a-change", json!({ (EDGE_KEY): scene.run }));
    f.admit(&car, &[]).await;
    car.metadata[EDGE_KEY] = json!(JobId::new());
    f.jobs.update_job(&car).await.expect("repair moves the car");
    f.refuses(&scene, PrepareReceiptError::DeliveryConflict, "history")
        .await;

    // And one another run built is not.
    let scene = f.scene_on(&spec, StepStatus::Active, true).await;
    let car = packet("ship-a-change", json!({ (EDGE_KEY): JobId::new() }));
    f.admit(&car, &[]).await;
    f.accepted(&scene).await;
}

/// No admission on the record, so a zero in the history proves nothing.
async fn an_unread_source_refuses<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let spec = f.publish(shipped_row()).await;
    let scene = f.scene_on(&spec, StepStatus::Active, false).await;
    f.refuses(&scene, PrepareReceiptError::DeliveryUnread, "no admission")
        .await;
}

async fn a_parent_that_moved_refuses<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    let claimed = f.standing(&scene).await.parent_step;
    let moved = PrepareReceiptError::ParentClaimMismatch;
    type Change = fn(&mut Step);
    let changes: [(&str, Change); 3] = [
        ("reassigned", |step| {
            step.assignee_id = Some("agent-codex".into());
        }),
        ("returned", |step| step.status = StepStatus::Ready),
        ("held by a newer run", |step| {
            step.metadata[EDGE_KEY] = json!(JobId::new());
        }),
    ];
    for (why, change) in changes {
        let mut step = claimed.clone();
        change(&mut step);
        f.jobs.update_step(&step).await.expect("move the parent");
        f.refuses(&scene, moved.clone(), why).await;
    }
    f.jobs.update_step(&claimed).await.expect("stand it back");
    for request in [
        AcceptanceRequest {
            parent_step: StepId::new(),
            ..scene.request.clone()
        },
        AcceptanceRequest {
            parent_job: scene.run,
            ..scene.request.clone()
        },
    ] {
        f.answers(
            &scene,
            &request,
            Acceptance::Refused(moved.clone()),
            "a parent this run never claimed",
        )
        .await;
    }
    f.accepted(&scene).await;
}

/// Design a0951d90 Q2: the wait keeps its reason. The receipt speaks of
/// the run alone, so a wait neither stops it nor is touched by it.
async fn a_wait_on_the_parent_stands<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    f.jobs
        .merge_job_metadata_at(
            &scene.parent,
            &obj(json!({ "waiting_on": JobId::new(), "waiting_on_why": "a decision" })),
            None,
            &stamp(),
        )
        .await
        .expect("declare the wait");
    f.jobs
        .merge_step_metadata_at(
            &scene.parent_step,
            &obj(json!({ "waiting_on": "a decision" })),
            &stamp(),
        )
        .await
        .expect("declare the step's wait");
    let before = f.standing(&scene).await;
    f.accepted(&scene).await;
    let after = f.standing(&scene).await;
    assert_eq!(after.parent, before.parent);
    assert_eq!(after.parent_step, before.parent_step);
}

async fn a_run_that_is_not_ready_for_a_receipt_refuses<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let spec = f.publish(shipped_row()).await;
    for (result, error) in [
        ("delivered", PrepareReceiptError::DeliveryConflict),
        ("refused", PrepareReceiptError::InvalidBuildingStep),
    ] {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        let mut building = f.step(&scene, "building").await;
        building.metadata["result"] = json!(result);
        f.jobs.update_step(&building).await.expect("decide it");
        f.refuses(&scene, error, result).await;
        building.status = StepStatus::Completed;
        f.jobs.update_step(&building).await.expect("complete it");
        f.refuses(&scene, PrepareReceiptError::InvalidBuildingStep, result)
            .await;
    }
    let scene = f.scene_on(&spec, StepStatus::Ready, true).await;
    f.refuses(
        &scene,
        PrepareReceiptError::InvalidBuildingStep,
        "unclaimed",
    )
    .await;

    let scene = f.scene_on(&spec, StepStatus::Active, true).await;
    f.patch_run(&scene, json!({ "report": "  " })).await;
    f.refuses(&scene, PrepareReceiptError::InvalidReport, "blank report")
        .await;
    f.patch_run(&scene, json!({ "report": REPORT, "gate_run": "g" }))
        .await;
    f.refuses(&scene, PrepareReceiptError::DeliveryConflict, "a gate")
        .await;
    let absent = f
        .jobs
        .accept_evidence_receipt_at(
            &AcceptanceRequest {
                run: JobId::new(),
                ..scene.request
            },
            &stamp(),
        )
        .await;
    assert!(
        matches!(absent, Err(boss_jobs::JobsError::NotFound(_))),
        "{absent:?}"
    );
}

/// The roads by which a standing packet comes to name a run.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Road {
    Patch,
    Conditional,
    WholeRow,
}

const ROADS: [Road; 3] = [Road::Patch, Road::Conditional, Road::WholeRow];

/// Name `run` on `packet`, as it stands, by `road`.
async fn link_by<J: JobsRepository>(
    jobs: &J,
    road: Road,
    packet: &Job,
    run: JobId,
) -> Result<(), JobsError> {
    let edge = obj(json!({ (EDGE_KEY): run }));
    match road {
        Road::Patch => jobs
            .merge_job_metadata_at(&packet.id, &edge, None, &stamp())
            .await
            .map(drop),
        Road::Conditional => {
            let stood = packet.metadata.get(EDGE_KEY);
            let command = Command {
                contract_version: 2,
                idempotency_key: uuid::Uuid::new_v4(),
                expected: serde_json::from_value(json!({
                    (EDGE_KEY): { "present": stood.is_some(), "value": stood }
                }))
                .expect("a guard on the link"),
                patch: edge,
                immutable_keys: vec![],
                guarded_keys: vec![],
                expected_step: None,
            };
            jobs.conditional_job_metadata_at(&packet.id, &command, None, &stamp())
                .await
                .map(drop)
        }
        Road::WholeRow => {
            let mut named = packet.clone();
            named.metadata[EDGE_KEY] = json!(run);
            jobs.update_job(&named).await
        }
    }
}

/// The refusal names the run, its receipt and the way on.
fn refused_by_the_receipt<T: std::fmt::Debug>(
    answer: Result<T, JobsError>,
    scene: &Scene,
    terminal: &Step,
    why: &str,
) {
    let said = answer.expect_err(why).to_string();
    for part in [
        "evidence link refused:".to_string(),
        scene.run.to_string(),
        terminal.id.to_string(),
        scene.request.report_sha256.clone(),
        "Dispatch a new run".into(),
    ] {
        assert!(said.contains(&part), "{why}: {part:?} in {said}");
    }
}

/// A run that ended on an accepted receipt said it delivered nothing, and
/// its parent step is offered again on that word. No road names it on a
/// car or a gate-run afterwards, and nothing is written.
async fn no_writer_links_a_delivery_to_an_accepted_run<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let spec = f.publish(shipped_row()).await;
    let another = f.scene_on(&spec, StepStatus::Active, true).await;
    let scene = f.scene_on(&spec, StepStatus::Active, true).await;
    f.accepted(&scene).await;
    let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;

    // Before its caller has closed the run, and after.
    for status in [JobStatus::Open, JobStatus::Closed] {
        let mut run = f.standing(&scene).await.run;
        run.status = status;
        f.jobs.update_job(&run).await.expect("settle the run");
        let before = f.standing(&scene).await;
        for kind in ["ship-a-change", "gate-run"] {
            let why = format!("{kind} on a run standing {status:?}");
            let born = packet(kind, json!({ (EDGE_KEY): scene.run }));
            refused_by_the_receipt(f.jobs.create_job(&born).await, &scene, &terminal, &why);
            let mut fenced = packet(kind, json!({ (EDGE_KEY): scene.run }));
            fenced.subject = Subject::new("custom", format!("fenced-{}", fenced.id));
            let event = stamp().event(JOB_CREATED, json!(fenced));
            let answer = f
                .jobs
                .create_job_if_no_open_subject_at(&fenced, &[], Utc::now(), &[event], &[])
                .await;
            refused_by_the_receipt(answer, &scene, &terminal, &why);
            for id in [born.id, fenced.id] {
                let absent = f.jobs.get_job(&id).await.expect("read").is_none();
                assert!(absent, "{why}: not admitted");
            }

            // A packet that names no run, and one another run delivered.
            for metadata in [
                json!({ "branch": "fix/x" }),
                json!({ (EDGE_KEY): another.run }),
            ] {
                let standing = f.standing_packet(kind, metadata).await;
                for road in ROADS {
                    let why = format!("{why}, by {road:?}");
                    let answer = link_by(&f.jobs, road, &standing, scene.run).await;
                    refused_by_the_receipt(answer, &scene, &terminal, &why);
                    f.is_unmoved(&standing, &why).await;
                }
            }
        }
        assert_eq!(f.standing(&scene).await, before, "the run did not move");
    }

    // Only a car or a gate-run is a delivery: any other packet may still
    // say which run it is about.
    let note = packet("backlog-item", json!({ (EDGE_KEY): scene.run }));
    f.jobs.create_job(&note).await.expect("an item names it");
    let note = packet("backlog-item", json!({}));
    f.jobs.create_job(&note).await.expect("another item");
    for road in ROADS {
        let note = f.jobs.get_job(&note.id).await.expect("read").expect("it");
        link_by(&f.jobs, road, &note, scene.run)
            .await
            .unwrap_or_else(|error| panic!("{road:?}: {error}"));
    }
}

/// A save or a retry that carries a link which already stands makes no new
/// one. The receipt counts the links of the run's own partition, so a
/// simulated car is the fixture for both standing at once.
async fn a_link_that_already_stands_saves_as_before<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let scene = f.scene().await;
    let mut car = packet("ship-a-change", json!({ (EDGE_KEY): scene.run }));
    car.partition = boss_core::partition::Partition::Simulated;
    f.jobs.create_job(&car).await.expect("a simulated car");
    f.accepted(&scene).await;

    for road in ROADS {
        link_by(&f.jobs, road, &car, scene.run)
            .await
            .unwrap_or_else(|error| panic!("the same link by {road:?}: {error}"));
    }
    f.jobs
        .create_job(&car)
        .await
        .expect("the admission re-sent");
    car.metadata["note"] = json!("kept");
    f.jobs.update_job(&car).await.expect("a save beside it");
    let stored = f.jobs.get_job(&car.id).await.expect("read").expect("it");
    assert_eq!(stored.metadata, car.metadata);

    // Taken away it is gone, and naming the run again is a new link.
    f.jobs
        .merge_job_metadata_at(&car.id, &obj(json!({ (EDGE_KEY): null })), None, &stamp())
        .await
        .expect("a link may always be taken away");
    let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
    let unlinked = f.jobs.get_job(&car.id).await.expect("read").expect("it");
    let again = link_by(&f.jobs, Road::Patch, &unlinked, scene.run).await;
    refused_by_the_receipt(again, &scene, &terminal, "named again");
}

/// No other run is judged: one that is open, one at each other ending, one
/// closed with nothing decided, and a run no packet here knows.
async fn a_run_not_ended_on_evidence_is_linked_as_before<J: JobsRepository>(
    f: &Fixture<J>,
    _: &str,
) {
    let spec = f.publish(shipped_row()).await;
    let endings: Vec<&str> = spec
        .steps
        .iter()
        .filter(|step| step.terminal.is_some() && step.title != EVIDENCE_TERMINAL)
        .map(|step| step.title.as_str())
        .collect();
    assert!(endings.contains(&"landed") && endings.contains(&"refused"));
    let mut runs = vec![("absent".to_string(), JobId::new())];
    for ending in [None, Some("no ending")]
        .into_iter()
        .chain(endings.into_iter().map(Some))
    {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        if let Some(ending) = ending {
            for mut step in f.standing(&scene).await.steps {
                if step.spec_slug.as_deref() == Some(ending) {
                    step.status = StepStatus::Completed;
                } else if step.status != StepStatus::Completed {
                    step.status = StepStatus::Skipped;
                }
                f.jobs.update_step(&step).await.expect("end a step");
            }
            let mut run = f.standing(&scene).await.run;
            run.status = JobStatus::Closed;
            f.jobs.update_job(&run).await.expect("close the run");
        }
        runs.push((ending.unwrap_or("open").into(), scene.run));
    }
    for (ending, run) in runs {
        for kind in ["ship-a-change", "gate-run"] {
            let born = packet(kind, json!({ (EDGE_KEY): run }));
            f.jobs
                .create_job(&born)
                .await
                .unwrap_or_else(|error| panic!("{kind} born for {ending}: {error}"));
            for road in ROADS {
                let standing = packet(kind, json!({ "branch": "fix/x" }));
                f.admit(&standing, &[]).await;
                link_by(&f.jobs, road, &standing, run)
                    .await
                    .unwrap_or_else(|error| panic!("{kind} for {ending} by {road:?}: {error}"));
                let now = f.jobs.get_job(&standing.id).await.expect("read");
                assert_eq!(now.expect("it").metadata[EDGE_KEY], json!(run));
            }
        }
    }
}

/// A run pinned to agent-run v16 or older, from before the terminal.
async fn a_protocol_without_the_terminal_refuses<J: JobsRepository>(f: &Fixture<J>, _: &str) {
    let mut older = shipped_row();
    older.steps.retain(|step| step.title != EVIDENCE_TERMINAL);
    for field in older.steps.iter_mut().flat_map(|step| &mut step.fields) {
        field.field_type = field.field_type.replace("|evidence-only", "");
    }
    let scene = {
        let spec = f.publish(older).await;
        f.scene_on(&spec, StepStatus::Active, true).await
    };
    f.refuses(&scene, PrepareReceiptError::ProtocolIneligible, "older row")
        .await;
}

async fn what_building_held_is_released_in_the_same_commit<J: JobsRepository>(
    f: &Fixture<J>,
    adapter: &str,
) {
    let stamp = stamp();
    f.pools
        .publish_declared(
            serde_json::from_value(json!({
                "name": "vcpu", "version": 1, "status": "active", "unit": "vCPU",
                "kind": "flow", "created_at": stamp.timestamp,
                "capacity": { "state": "configured", "amount": "4" },
            }))
            .expect("a pool"),
            stamp.actor(),
            stamp.timestamp,
        )
        .await
        .expect("publish the pool");
    let mut spec = shipped_row();
    let building = spec
        .steps
        .iter_mut()
        .find(|step| step.title == "building")
        .expect("the row's building step");
    building.resources = Some(serde_json::from_value(json!({ "vcpu": "1" })).expect("a bill"));
    let spec = f.publish(spec).await;
    let mut scene = f.scene_on(&spec, StepStatus::Ready, true).await;
    let building = f.step(&scene, "building").await.id;
    let claimed = f
        .jobs
        .claim_step_at(&building, HOLDER, &stamp, &[])
        .await
        .expect("claim building");
    // An exit names the claim it ends; a request that names none, or
    // another, is not that executor's.
    for other in [None, Some(StepId::new().to_string())] {
        scene.request.resource_claim = other;
        f.answers(
            &scene,
            &scene.request,
            Acceptance::Conflict(AcceptanceConflict::ClaimNotNamed),
            adapter,
        )
        .await;
    }
    scene.request.resource_claim = held_claim_id(&claimed.metadata).map(str::to_owned);
    assert_eq!(f.holdings(&building).await, 1, "{adapter}: held");
    f.accepted(&scene).await;
    assert_eq!(f.holdings(&building).await, 0, "{adapter}: released");
}

impl<J: JobsRepository> Fixture<J> {
    /// Claims less releases on `step`'s own record, and in Postgres the
    /// live ledger row, which must agree.
    async fn holdings(&self, step: &StepId) -> i64 {
        let run = self
            .jobs
            .get_step(step)
            .await
            .expect("read")
            .expect("stands")
            .job_id;
        let events = self.events(run).await;
        let count = |kind: &str| events.iter().filter(|(k, _)| k == kind).count() as i64;
        let held = count(RESERVED) - count(RELEASED);
        if let Some(pool) = &self.db {
            let active: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM step_resource_claims WHERE step_id = $1 AND active",
            )
            .bind(*step.inner().as_uuid())
            .fetch_one(pool)
            .await
            .expect("read the ledger");
            assert_eq!(active, held, "the ledger and the record agree");
        }
        held
    }
}

// ---------------------------------------------------------------------
// A failed second write leaves neither step
// ---------------------------------------------------------------------

#[tokio::test]
async fn memory_a_terminal_that_cannot_be_written_leaves_building_open() {
    let f = memory();
    let scene = f.scene().await;
    let terminal = f.step(&scene, EVIDENCE_TERMINAL).await.id;
    f.jobs
        .fault_step_write(&terminal, boss_jobs::in_memory::StepWriteFault::Refused);
    let before = f.standing(&scene).await;
    let failed = f
        .jobs
        .accept_evidence_receipt_at(&scene.request, &stamp())
        .await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(f.standing(&scene).await, before);
    f.jobs.restore_step_write(&terminal);
    f.accepted(&scene).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_a_terminal_that_cannot_be_written_leaves_building_open() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let scene = f.scene().await;
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_terminal() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'the terminal is unwritable'; END $$;
         CREATE TRIGGER refuse_terminal BEFORE UPDATE ON steps FOR EACH ROW
         WHEN (NEW.spec_slug = 'evidence-recorded') EXECUTE FUNCTION refuse_terminal();",
    )
    .execute(&db.pool)
    .await
    .expect("make the terminal unwritable");
    let before = f.standing(&scene).await;
    let failed = f
        .jobs
        .accept_evidence_receipt_at(&scene.request, &stamp())
        .await;
    assert!(
        failed
            .as_ref()
            .is_err_and(|error| error.to_string().contains("the terminal is unwritable")),
        "{failed:?}"
    );
    assert_eq!(f.standing(&scene).await, before);
    sqlx::raw_sql("DROP TRIGGER refuse_terminal ON steps")
        .execute(&db.pool)
        .await
        .expect("restore the terminal");
    f.accepted(&scene).await;
}

// ---------------------------------------------------------------------
// Postgres: a source that fails, and the races
// ---------------------------------------------------------------------

/// A query that errors is unread, whatever the other sources say.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_failed_history_read_refuses_and_writes_nothing() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let scene = f.scene().await;
    sqlx::raw_sql("ALTER TABLE audit_log RENAME TO audit_log_gone")
        .execute(&db.pool)
        .await
        .expect("lose a source");
    f.refuses(&scene, PrepareReceiptError::DeliveryUnread, "lost history")
        .await;
    sqlx::raw_sql("ALTER TABLE audit_log_gone RENAME TO audit_log")
        .execute(&db.pool)
        .await
        .expect("restore the source");
    f.accepted(&scene).await;
}

async fn backend(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut **tx)
        .await
        .expect("backend")
}

/// The backend `blocker` is seen to block while it runs `fragment`.
async fn blocked_by<T>(
    pool: &sqlx::PgPool,
    blocker: i32,
    fragment: &str,
    racer: &tokio::task::JoinHandle<T>,
) -> i32 {
    for _ in 0..500 {
        let pid: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database()
             AND $1 = ANY(pg_blocking_pids(pid)) AND position($2 in query) > 0",
        )
        .bind(blocker)
        .bind(fragment)
        .fetch_optional(pool)
        .await
        .expect("read the blocking edge");
        if let Some(pid) = pid {
            return pid;
        }
        assert!(!racer.is_finished(), "finished without waiting");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no backend running {fragment:?} is blocked by {blocker}");
}

fn accepting(
    db: &TestDb,
    request: &AcceptanceRequest,
) -> tokio::task::JoinHandle<Result<Acceptance, boss_jobs::JobsError>> {
    let (jobs, request) = (PgJobs::for_fixture(db.pool.clone()), request.clone());
    tokio::spawn(async move { jobs.accept_evidence_receipt_at(&request, &stamp()).await })
}

/// A link written while the acceptance holds the run waits for the receipt,
/// and is then refused by it: by admission and by every road a standing
/// car comes to name a run.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_link_that_comes_second_waits_for_the_receipt_and_is_refused() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let spec = f.publish(shipped_row()).await;
    for road in [None].into_iter().chain(ROADS.map(Some)) {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        let standing = f
            .standing_packet("ship-a-change", json!({ "branch": "fix/x" }))
            .await;
        // Held at its last lock, the acceptance already holds the run's row.
        let mut hold = db.pool.begin().await.expect("hold");
        let holder = backend(&mut hold).await;
        sqlx::query("SELECT id FROM steps WHERE job_id = $1 FOR SHARE")
            .bind(*scene.run.inner().as_uuid())
            .execute(&mut *hold)
            .await
            .expect("hold the run's steps");
        let acceptance = accepting(&db, &scene.request);
        let acceptor = blocked_by(&db.pool, holder, "FOR UPDATE", &acceptance).await;

        let car = packet("ship-a-change", json!({ (EDGE_KEY): scene.run }));
        let (car_id, run) = (car.id, scene.run);
        let (linking, before) = (PgJobs::for_fixture(db.pool.clone()), standing.clone());
        let link = tokio::spawn(async move {
            match road {
                None => linking.create_job(&car).await.map(drop),
                Some(road) => link_by(&linking, road, &before, run).await,
            }
        });
        blocked_by(&db.pool, acceptor, "FOR SHARE", &link).await;

        hold.rollback().await.expect("release the steps");
        let answer = acceptance.await.expect("task").expect("answers");
        assert!(matches!(answer, Acceptance::Accepted(_)), "{answer:?}");
        let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
        let why = format!("second, by {road:?}");
        refused_by_the_receipt(link.await.expect("task"), &scene, &terminal, &why);
        assert!(f.jobs.get_job(&car_id).await.expect("read").is_none());
        f.is_unmoved(&standing, &why).await;
    }
}

/// Left to the schedule, one of the two stands and never both.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_link_and_a_receipt_that_race_never_both_stand() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let spec = f.publish(shipped_row()).await;
    for round in 0..24 {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        let car = packet("ship-a-change", json!({ "branch": "fix/x" }));
        f.admit(&car, &[]).await;
        let (linking, run) = (PgJobs::for_fixture(db.pool.clone()), scene.run);
        let road = ROADS[round % ROADS.len()];
        let link = tokio::spawn(async move { link_by(&linking, road, &car, run).await });
        let (link, answer) = tokio::join!(link, accepting(&db, &scene.request));
        let (link, answer) = (link.expect("task"), answer.expect("task").expect("answers"));
        match answer {
            Acceptance::Accepted(_) => {
                let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
                refused_by_the_receipt(link, &scene, &terminal, "the receipt stood first");
            }
            Acceptance::Refused(PrepareReceiptError::DeliveryConflict) => {
                link.expect("the link stood first");
            }
            other => panic!("round {round}: {other:?}"),
        }
    }
}

/// A link that holds the run's fence first is counted: the acceptance
/// waits for it, and reads it on the snapshot after its lock.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_link_that_comes_first_is_counted() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let scene = f.scene().await;
    let car = packet("ship-a-change", json!({ "branch": "fix/x" }));
    f.admit(&car, &[]).await;
    let mut link = db.pool.begin().await.expect("link");
    let linker = backend(&mut link).await;
    sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR SHARE")
        .bind(*scene.run.inner().as_uuid())
        .execute(&mut *link)
        .await
        .expect("take the fence as a link does");
    sqlx::query("UPDATE jobs SET metadata = metadata || $2 WHERE id = $1")
        .bind(*car.id.inner().as_uuid())
        .bind(json!({ (EDGE_KEY): scene.run }))
        .execute(&mut *link)
        .await
        .expect("link the car");
    let before = f.standing(&scene).await;
    let acceptance = accepting(&db, &scene.request);
    blocked_by(&db.pool, linker, "FOR UPDATE", &acceptance).await;
    link.commit().await.expect("the link lands first");
    assert_eq!(
        acceptance.await.expect("task").expect("answers"),
        Acceptance::Refused(PrepareReceiptError::DeliveryConflict)
    );
    assert_eq!(f.standing(&scene).await, before);
}

/// A reassignment in flight is waited for and then judged.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_reassignment_that_comes_first_is_judged() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let scene = f.scene().await;
    let mut moving = db.pool.begin().await.expect("move");
    let reassigner = backend(&mut moving).await;
    sqlx::query("UPDATE steps SET assignee_id = 'agent-codex' WHERE id = $1")
        .bind(*scene.parent_step.inner().as_uuid())
        .execute(&mut *moving)
        .await
        .expect("reassign the parent step");
    let acceptance = accepting(&db, &scene.request);
    blocked_by(&db.pool, reassigner, "FOR SHARE", &acceptance).await;
    moving.commit().await.expect("the reassignment lands first");
    assert_eq!(
        acceptance.await.expect("task").expect("answers"),
        Acceptance::Refused(PrepareReceiptError::ParentClaimMismatch)
    );
    assert_eq!(
        f.step(&scene, "building").await.status,
        StepStatus::Active,
        "nothing written"
    );
}

/// Two requests at once: one commits, and the other reads what it wrote.
#[tokio::test(flavor = "multi_thread")]
async fn pg_concurrent_requests_accept_once() {
    let db = TestDb::new().await;
    let f = on_postgres(&db);
    let spec = f.publish(shipped_row()).await;
    for same in [true, false] {
        let scene = f.scene_on(&spec, StepStatus::Active, true).await;
        let mut second = scene.request.clone();
        if !same {
            second.reason = "another reason".into();
        }
        let (one, two) = tokio::join!(accepting(&db, &scene.request), accepting(&db, &second));
        let answers = [one, two].map(|task| task.expect("task").expect("answers"));
        let accepted: Vec<&Value> = answers
            .iter()
            .filter_map(|answer| match answer {
                Acceptance::Accepted(receipt) => Some(receipt),
                _ => None,
            })
            .collect();
        assert_eq!(accepted.len(), 1, "{answers:?}");
        let other = if same {
            Acceptance::Replayed(accepted[0].clone())
        } else {
            Acceptance::Conflict(AcceptanceConflict::AlreadyRecorded)
        };
        assert!(answers.contains(&other), "{answers:?}");
    }
}
