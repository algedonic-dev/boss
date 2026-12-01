//! The readiness sweep judges a packet as the engine does, on both
//! adapters (backlogs 7d75ba8f, 236cc51b, 86c5e295).
//!
//! Three ways it did not. It looked only for a lost PROMOTION, so a
//! pending step the engine would SKIP stayed pending and the audit
//! answered a clean global zero (7d75ba8f). It answered 503 for the whole
//! estate on a kind with no protocol row, or a pending step its protocol
//! does not describe, both of which the engine passes over (236cc51b).
//! And it PUT every marker that was ready when it read the packet, so a
//! terminal completed first — whose close skips its siblings — turned the
//! next one into an error, and the report dropped the completion it had
//! just made (86c5e295).
//!
//! Packets are planted straight into the store: what is under test is a
//! writer that committed its rows and died before its readiness pass.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::job::{FilledBy, Job, JobId, JobStatus, Priority, Step, StepField, StepId};
use boss_core::job::{StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::in_memory::StepWriteFault;
use boss_jobs::registry::{PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::{NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The sweep's own rule, as the dispatcher names it on every write.
const SWEEP: &str = "rule:pending-readiness-every-five-minutes";
const KIND: &str = "readiness-fixture";

/// The store failing under one write, in each adapter's own terms.
enum Adapter {
    Memory(Arc<InMemoryJobs>),
    Postgres(TestDb),
}

struct World {
    app: axum::Router,
    jobs: Arc<dyn JobsRepository>,
    registry: Arc<dyn WorkflowRegistry>,
    adapter: Adapter,
}

fn app<R: JobsRepository + 'static>(
    jobs: Arc<R>,
    registry: Arc<dyn WorkflowRegistry>,
) -> axum::Router {
    let policy: Arc<dyn PolicyClient> = Arc::new(
        [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ]
        .into_iter()
        .fold(FakePolicyClient::builder(), |policy, (action, on)| {
            policy.allow("platform-admin", action, on, Scope::All)
        })
        .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    router(JobsApiState {
        kind_registry: Some(registry),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

fn memory() -> World {
    let jobs = Arc::new(InMemoryJobs::new());
    let registry: Arc<dyn WorkflowRegistry> = Arc::new(InMemoryWorkflows::for_fixture());
    World {
        app: app(jobs.clone(), registry.clone()),
        jobs: jobs.clone(),
        registry,
        adapter: Adapter::Memory(jobs),
    }
}

async fn postgres() -> World {
    let db = TestDb::new().await;
    let jobs = Arc::new(PgJobs::new(db.pool.clone()));
    let registry: Arc<dyn WorkflowRegistry> = Arc::new(PgWorkflows::for_fixture(db.pool.clone()));
    World {
        app: app(jobs.clone(), registry.clone()),
        jobs,
        registry,
        adapter: Adapter::Postgres(db),
    }
}

/// `steps`: kind, slug, predicate, terminal.
fn step_spec(kind: &str, slug: &str, ready_when: &str, terminal: bool) -> StepSpec {
    StepSpec {
        title: slug.into(),
        kind: kind.into(),
        ready_when: ready_when.into(),
        title_template: slug.into(),
        terminal: terminal.then(|| Terminal {
            outcome: slug.into(),
        }),
        ..Default::default()
    }
}

/// The step row a spec step materializes, in the state `status` says.
fn row(job: &Job, spec: &StepSpec, at: usize, status: StepStatus) -> Step {
    let mut step = Step::new(job.id, &spec.kind, &spec.title, at as i32);
    step.spec_slug = Some(spec.title.clone());
    step.status = status;
    step
}

impl World {
    /// An open packet whose rows stand as a dead writer left them, under
    /// the test's one protocol: its first call drafts it, and the next
    /// plants a second packet of it.
    async fn plant(&self, steps: &[(StepSpec, StepStatus)]) -> (Job, Vec<Step>) {
        if self.registry.get_version(KIND, 1).await.is_err() {
            let spec = WorkflowSpec::platform_seed(
                KIND,
                KIND,
                "platform",
                vec!["custom".into()],
                steps.iter().map(|(spec, _)| spec.clone()).collect(),
            );
            let author = ActorId::Human("emp-fixture".into());
            let drafted = self.registry.create_draft(spec, &author, Utc::now());
            assert_eq!(drafted.await.expect("the protocol drafts").version, 1);
        }
        let job = self.open(KIND, 1).await;
        let mut rows = Vec::new();
        for (at, (spec, status)) in steps.iter().enumerate() {
            rows.push(row(&job, spec, at, *status));
        }
        for step in &rows {
            self.jobs.add_step(step).await.expect("the step plants");
        }
        (job, rows)
    }

    async fn open(&self, kind: &str, version: i32) -> Job {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "readiness"),
            "A packet a writer died on",
            "emp-owner",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        job.status = JobStatus::Open;
        job.workflow_version = version;
        self.jobs.create_job(&job).await.expect("the job plants");
        job
    }

    async fn pass(&self, method: &str) -> (StatusCode, Value) {
        let caller = json!({ "id": SWEEP, "role": "platform-admin", "access_tier": "operator" });
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/api/jobs/readiness")
                    .header("x-boss-user", caller.to_string())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .expect("router responds");
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("{status}: {}", String::from_utf8_lossy(&bytes)));
        (status, body)
    }

    /// A pass that certified what it read.
    async fn certified(&self, method: &str) -> Value {
        let (status, report) = self.pass(method).await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(
            report["jobs_scanned"], report["jobs_discovered"],
            "{report}"
        );
        report
    }

    async fn now(&self, step: &Step) -> Step {
        self.jobs.get_step(&step.id).await.unwrap().unwrap()
    }

    async fn job(&self, job: &Job) -> Job {
        self.jobs.get_job(&job.id).await.unwrap().unwrap()
    }

    async fn sql(&self, sql: String) {
        if let Adapter::Postgres(db) = &self.adapter {
            sqlx::raw_sql(&sql)
                .execute(&db.pool)
                .await
                .expect("fixture sql");
        }
    }

    async fn refuse_update(&self, table: &str, when: String) {
        self.sql(format!(
            "CREATE FUNCTION refuse_fixture() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'refused by the fixture'; END $$; \
             CREATE TRIGGER refuse_fixture BEFORE UPDATE ON {table} FOR EACH ROW \
             WHEN ({when}) EXECUTE FUNCTION refuse_fixture()"
        ))
        .await;
    }

    async fn refuse_step(&self, id: &StepId) {
        match &self.adapter {
            Adapter::Memory(jobs) => jobs.fault_step_write(id, StepWriteFault::Refused),
            Adapter::Postgres(_) => {
                let when = format!("OLD.id = '{}'", id.inner().as_uuid());
                self.refuse_update("steps", when).await
            }
        }
    }

    async fn refuse_close(&self, id: &JobId) {
        match &self.adapter {
            Adapter::Memory(jobs) => jobs.fail_job_close(id),
            Adapter::Postgres(_) => {
                let when = format!(
                    "OLD.id = '{}' AND NEW.status = 'closed'",
                    id.inner().as_uuid()
                );
                self.refuse_update("jobs", when).await
            }
        }
    }

    async fn close_again(&self, id: &JobId) {
        match &self.adapter {
            Adapter::Memory(jobs) => jobs.restore_job_close(id),
            Adapter::Postgres(_) => self.sql("DROP TRIGGER refuse_fixture ON jobs".into()).await,
        }
    }
}

fn outcome_of(report: &Value, step: &Step) -> Option<String> {
    report["ready_markers"]
        .as_array()
        .expect("ready_markers")
        .iter()
        .find(|row| row["step_id"] == step.id.to_string())
        .map(|row| row["outcome"].as_str().expect("outcome").to_string())
}

/// The report's owed moves, as (step, what the engine makes of it).
fn owed(report: &Value) -> Vec<(String, String)> {
    report["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|row| {
            (
                row["step_id"].as_str().unwrap().to_string(),
                row["moves_to"].as_str().unwrap_or("?").to_string(),
            )
        })
        .collect()
}

fn errors(report: &Value) -> Vec<String> {
    report["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .map(|e| e.as_str().unwrap().to_string())
        .collect()
}

/// A required field only its executor can fill.
fn owes_a_reason(mut step: Step) -> Step {
    let mut reason = StepField::new("reason", "string");
    reason.required = true;
    reason.filled_by = FilledBy::Executor;
    step.fields = vec![reason];
    step
}

mod scenario {
    use super::*;
    use StepStatus::{Completed, Pending, Ready, Skipped};

    /// 7d75ba8f: `a` was skipped and its writer died. `b` can never run,
    /// nor can `c` behind it, and the engine would skip both. `gated`
    /// waits on a key a later write may still set, so it is owed nothing.
    pub async fn a_lost_skip_is_found_and_made(w: World) {
        let (job, steps) = w
            .plant(&[
                (step_spec("task", "a", "true", false), Skipped),
                (step_spec("task", "b", "steps.a.done", false), Pending),
                (step_spec("task", "c", "steps.b.done", false), Pending),
                (
                    step_spec(
                        "task",
                        "gated",
                        "steps.a.done AND job.metadata.go = \"yes\"",
                        false,
                    ),
                    Pending,
                ),
                (step_spec("task", "open", "true", false), Ready),
            ])
            .await;

        let audit = w.certified("GET").await;
        let skipped = |step: &Step| (step.id.to_string(), "skipped".to_string());
        assert_eq!(
            owed(&audit),
            vec![skipped(&steps[1]), skipped(&steps[2])],
            "{audit}"
        );
        assert_eq!(audit["satisfied_pending"], 2, "{audit}");
        assert_eq!(audit["data"][0]["ready_when"], "steps.a.done", "{audit}");
        assert_eq!(
            w.now(&steps[1]).await.status,
            Pending,
            "an audit never writes"
        );

        let repair = w.certified("POST").await;
        assert_eq!(repair["satisfied_pending"], 0, "{repair}");
        for (step, status) in steps
            .iter()
            .zip([Skipped, Skipped, Skipped, Pending, Ready])
        {
            assert_eq!(w.now(step).await.status, status, "{}", step.title);
        }
        assert_eq!(
            w.job(&job).await.status,
            JobStatus::Open,
            "`open` is not done"
        );
        let again = w.certified("GET").await;
        assert_eq!(owed(&again), vec![], "{again}");
    }

    /// A lost promotion is still found, and says which move it is.
    pub async fn a_lost_promotion_is_still_found(w: World) {
        let (_, steps) = w
            .plant(&[
                (step_spec("task", "a", "true", false), Completed),
                (step_spec("task", "b", "steps.a.done", false), Pending),
            ])
            .await;
        let audit = w.certified("GET").await;
        assert_eq!(
            owed(&audit),
            vec![(steps[1].id.to_string(), "ready".to_string())],
            "{audit}"
        );
        w.certified("POST").await;
        assert_eq!(w.now(&steps[1]).await.status, Ready);
    }

    /// 7d75ba8f's own sequence: the lost skip is the packet's last open
    /// step, so the pass that makes it owes the close as well. A close
    /// the store refuses fails the pass, and the NEXT pass makes it —
    /// no pending step is left to find the packet by.
    pub async fn the_last_lost_skip_closes_its_packet(w: World) {
        let (job, steps) = w
            .plant(&[
                (step_spec("task", "a", "true", false), Skipped),
                (step_spec("task", "b", "steps.a.done", false), Pending),
            ])
            .await;
        w.refuse_close(&job.id).await;
        let (status, failed) = w.pass("POST").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{failed}");
        assert_eq!(failed["unclosed"], json!([job.id.to_string()]), "{failed}");
        let said = errors(&failed);
        assert!(said[0].contains("closing the finished packet"), "{failed}");
        assert_eq!(w.now(&steps[1]).await.status, Skipped, "the skip landed");
        assert_eq!(w.job(&job).await.status, JobStatus::Open);

        w.close_again(&job.id).await;
        let audit = w.certified("GET").await;
        assert_eq!(audit["unclosed"], json!([job.id.to_string()]), "{audit}");
        assert_eq!(
            w.job(&job).await.status,
            JobStatus::Open,
            "an audit never writes"
        );

        let repair = w.certified("POST").await;
        assert_eq!(repair["unclosed"], json!([]), "{repair}");
        let closed = w.job(&job).await;
        assert_eq!(closed.status, JobStatus::Closed);
        assert!(
            closed.closed_on.is_some(),
            "dated by the pass that closed it"
        );
    }

    /// In one pass when nothing refuses it.
    pub async fn the_last_lost_skip_closes_its_packet_in_one_pass(w: World) {
        let (job, _) = w
            .plant(&[
                (step_spec("task", "a", "true", false), Skipped),
                (step_spec("task", "b", "steps.a.done", false), Pending),
            ])
            .await;
        let repair = w.certified("POST").await;
        assert_eq!(repair["unclosed"], json!([]), "{repair}");
        assert_eq!(w.job(&job).await.status, JobStatus::Closed);
    }

    /// 236cc51b, 1: a kind with no protocol row is normal to the engine.
    /// The packet beside it is judged as if it were not there.
    pub async fn a_kind_with_no_protocol_row_fails_nothing(w: World) {
        let adhoc = w.open("readiness-adhoc", 1).await;
        let step = Step::new(adhoc.id, "task", "by hand", 0);
        w.jobs.add_step(&step).await.unwrap();
        let (_, steps) = w
            .plant(&[
                (step_spec("task", "a", "true", false), Completed),
                (step_spec("task", "b", "steps.a.done", false), Pending),
            ])
            .await;
        let audit = w.certified("GET").await;
        assert_eq!(audit["ungoverned_pending"], 1, "{audit}");
        assert_eq!(audit["satisfied_pending"], 1, "{audit}");
        let repair = w.certified("POST").await;
        assert_eq!(repair["satisfied_pending"], 0, "{repair}");
        assert_eq!(w.now(&step).await.status, Pending, "nothing moves it");
        assert_eq!(w.now(&steps[1]).await.status, Ready);
        assert_eq!(w.job(&adhoc).await.status, JobStatus::Open);
    }

    /// 236cc51b, 2: a pending step the protocol does not describe is one
    /// the engine ignores, whether or not it carries a slug.
    pub async fn an_unpaired_pending_step_fails_nothing(w: World) {
        let mut extras = Vec::new();
        let mut promoted = Vec::new();
        for slug in [Some("extra"), None] {
            let (job, steps) = w
                .plant(&[
                    (step_spec("task", "a", "true", false), Completed),
                    (step_spec("task", "b", "steps.a.done", false), Pending),
                    (step_spec("task", "c", "steps.b.done", false), Pending),
                ])
                .await;
            let mut extra = Step::new(job.id, "task", "extra", 3);
            extra.spec_slug = slug.map(str::to_string);
            w.jobs.add_step(&extra).await.unwrap();
            extras.push(extra);
            promoted.push(steps[1].clone());
        }
        let audit = w.certified("GET").await;
        assert_eq!(audit["ungoverned_pending"], 2, "{audit}");
        assert_eq!(audit["satisfied_pending"], 2, "{audit}");
        w.certified("POST").await;
        for (extra, step) in extras.iter().zip(&promoted) {
            assert_eq!(w.now(extra).await.status, Pending);
            assert_eq!(w.now(step).await.status, Ready);
        }
    }

    /// 86c5e295: two markers ready together, the first a terminal whose
    /// close skips the second.
    pub async fn a_sibling_the_terminals_close_skipped_is_raced(w: World) {
        let (job, steps) = w
            .plant(&[
                (step_spec("task", "verdict", "true", false), Completed),
                (
                    step_spec("outcome", "green", "steps.verdict.done", true),
                    Ready,
                ),
                (
                    step_spec("milestone", "noted", "steps.verdict.done", false),
                    Ready,
                ),
                (
                    step_spec("outcome", "amber", "steps.verdict.done", true),
                    Ready,
                ),
            ])
            .await;
        let report = w.certified("POST").await;
        let outcome = |i: usize| outcome_of(&report, &steps[i]);
        assert_eq!(outcome(1).as_deref(), Some("completed"), "{report}");
        assert_eq!(outcome(2).as_deref(), Some("raced"), "{report}");
        assert_eq!(outcome(3).as_deref(), Some("raced"), "{report}");
        let green = w.now(&steps[1]).await;
        assert_eq!(green.status, Completed);
        assert_eq!(green.completed_by, Some(ActorId::Automation(SWEEP.into())));
        for sibling in &steps[2..] {
            assert_eq!(w.now(sibling).await.status, Skipped);
        }
        assert_eq!(w.job(&job).await.status, JobStatus::Closed);
    }

    /// 86c5e295, quieter: the skipped sibling owes a required field, so
    /// its PUT is refused 400 before the backwards check. A step that is
    /// over asks nobody for anything; one still open does.
    pub async fn a_skipped_sibling_owing_a_field_needs_no_person(w: World) {
        let green = step_spec("outcome", "green", "steps.verdict.done", true);
        let aborted = step_spec("outcome", "aborted", "steps.verdict.done", true);
        let verdict = step_spec("task", "verdict", "true", false);
        let (job, steps) = w.plant(&[(verdict, Completed), (green, Ready)]).await;
        let aborted_row = owes_a_reason(row(&job, &aborted, 2, Ready));
        w.jobs.add_step(&aborted_row).await.unwrap();
        // The control: the same row on a packet nothing closes.
        let alone = w.open(KIND, job.workflow_version).await;
        let mut held = owes_a_reason(row(&alone, &aborted, 0, Ready));
        held.spec_slug = None;
        w.jobs.add_step(&held).await.unwrap();

        let report = w.certified("POST").await;
        assert_eq!(outcome_of(&report, &steps[1]).as_deref(), Some("completed"));
        assert_eq!(
            outcome_of(&report, &aborted_row).as_deref(),
            Some("raced"),
            "{report}"
        );
        assert_eq!(
            outcome_of(&report, &held).as_deref(),
            Some("needs-a-person"),
            "{report}"
        );
        assert_eq!(w.now(&aborted_row).await.status, Skipped);
        assert_eq!(w.now(&held).await.status, Ready);
    }

    /// 86c5e295: a marker that errors leaves the report naming the one
    /// completed before it.
    pub async fn a_report_keeps_the_completion_made_before_an_error(w: World) {
        let (_, steps) = w
            .plant(&[
                (step_spec("milestone", "first", "true", false), Ready),
                (step_spec("milestone", "second", "true", false), Ready),
                (step_spec("task", "open", "true", false), Ready),
            ])
            .await;
        w.refuse_step(&steps[1].id).await;
        let (status, report) = w.pass("POST").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{report}");
        assert_eq!(report["complete"], false, "{report}");
        let said = errors(&report);
        assert_eq!(said.len(), 1, "{report}");
        assert!(said[0].contains(&steps[1].id.to_string()), "{report}");
        assert_eq!(
            outcome_of(&report, &steps[0]).as_deref(),
            Some("completed"),
            "{report}"
        );
        assert_eq!(w.now(&steps[0]).await.status, Completed);
    }

    /// Reading the row back excuses a refusal that came too late, never a
    /// write that landed and left its packet unsettled: the terminal's
    /// row is completed, and its 500 is still the pass's error.
    pub async fn a_completion_whose_packet_did_not_settle_is_still_an_error(w: World) {
        let (job, steps) = w
            .plant(&[
                (step_spec("task", "verdict", "true", false), Completed),
                (
                    step_spec("outcome", "green", "steps.verdict.done", true),
                    Ready,
                ),
            ])
            .await;
        w.refuse_close(&job.id).await;
        let (status, report) = w.pass("POST").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{report}");
        let said = errors(&report);
        assert!(said[0].contains("refused completion 500"), "{report}");
        assert!(said[0].contains(&steps[1].id.to_string()), "{report}");
        assert_eq!(w.now(&steps[1]).await.status, Completed);
        assert_eq!(w.job(&job).await.status, JobStatus::Open);

        // And the next pass closes it with the outcome it reached.
        w.close_again(&job.id).await;
        w.certified("POST").await;
        let closed = w.job(&job).await;
        assert_eq!(closed.status, JobStatus::Closed);
        assert_eq!(closed.metadata["outcome"], "green");
    }
}

macro_rules! on_both_adapters {
    ($($name:ident),+ $(,)?) => {
        mod in_memory {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $name() { super::scenario::$name(super::memory()).await })+
        }
        mod in_postgres {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $name() { super::scenario::$name(super::postgres().await).await })+
        }
    };
}

on_both_adapters!(
    a_lost_skip_is_found_and_made,
    a_lost_promotion_is_still_found,
    the_last_lost_skip_closes_its_packet,
    the_last_lost_skip_closes_its_packet_in_one_pass,
    a_kind_with_no_protocol_row_fails_nothing,
    an_unpaired_pending_step_fails_nothing,
    a_sibling_the_terminals_close_skipped_is_raced,
    a_skipped_sibling_owing_a_field_needs_no_person,
    a_report_keeps_the_completion_made_before_an_error,
    a_completion_whose_packet_did_not_settle_is_still_an_error,
);

/// Only the row's ABSENCE is the engine's "nothing to judge". A registry
/// that could not answer is still an error: it did not say there is none.
#[tokio::test]
async fn an_unreadable_protocol_is_still_an_error() {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    let jobs = Arc::new(InMemoryJobs::new());
    let w = World {
        app: app(jobs.clone(), kinds.clone()),
        jobs: jobs.clone(),
        registry: kinds.clone(),
        adapter: Adapter::Memory(jobs),
    };
    let (job, _) = w
        .plant(&[
            (step_spec("task", "a", "true", false), StepStatus::Completed),
            (
                step_spec("task", "b", "steps.a.done", false),
                StepStatus::Pending,
            ),
        ])
        .await;
    kinds.fail_version_read_after(KIND, 0);
    for method in ["GET", "POST"] {
        let (status, report) = w.pass(method).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{report}");
        assert!(errors(&report)[0].contains(&job.id.to_string()), "{report}");
    }
}

/// A marker another writer moved is read again before the rest of its
/// packet is judged: that writer may have died on the same write, and
/// rows read before it would call the step it opened not yet owed. The
/// window is the in-memory adapter's hook; what is judged is not its own.
#[tokio::test]
async fn a_raced_markers_packet_is_judged_from_the_rows_after_it() {
    let w = memory();
    let (_, steps) = w
        .plant(&[
            (
                step_spec("milestone", "mark", "true", false),
                StepStatus::Ready,
            ),
            (
                step_spec("task", "tail", "steps.mark.done", false),
                StepStatus::Pending,
            ),
        ])
        .await;
    let Adapter::Memory(jobs) = &w.adapter else {
        panic!("the in-memory world")
    };
    jobs.change_before_next_judged_write(&steps[0].id, |row| {
        row.status = StepStatus::Completed;
        row.completed_by = Some(ActorId::Human("emp-meanwhile".into()));
    });
    let report = w.certified("POST").await;
    assert_eq!(outcome_of(&report, &steps[0]).as_deref(), Some("raced"));
    assert_eq!(w.now(&steps[1]).await.status, StepStatus::Ready, "{report}");
}
