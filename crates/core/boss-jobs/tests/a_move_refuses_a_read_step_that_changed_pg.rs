//! A MOVE IS WRITTEN ONLY ONTO THE STEPS IT WAS JUDGED ON (backlog
//! 5359f5a5, found by the landed review of car dbb73fed).
//!
//! `POST /api/jobs/{id}/convert` reads the packet, judges the move and
//! writes it a moment later. The write compared only the rows the move
//! rewrites. The verdict rests on the others too: a step nobody rewrites
//! can finish in between and open the next one under the old version. The
//! move was written over that, and the packet closed on the new version
//! with the condition the new version adds never met.
//!
//! The same order against both stores, and on Postgres the writers that
//! are still open when the move reaches the packet.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{
    PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, materialize_steps,
};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsError, JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::Utc;
use serde_json::{Value, json};
use tower::ServiceExt;

const KIND: &str = "a-weighed-packet";
const USER: &str = r#"{"id":"emp-cto","role":"ceo","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#;

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

/// An open packet on the version whose `weigh` asks only that `inspect` is
/// done, and the later version, which also asks what `inspect` found.
struct Floor<R> {
    repo: Arc<R>,
    app: Router,
    job: JobId,
    from: WorkflowSpec,
    to: WorkflowSpec,
}

impl<R: JobsRepository + 'static> Floor<R> {
    async fn open(repo: R, kinds: Arc<dyn WorkflowRegistry>) -> Self {
        let from = publish(&*kinds, "steps.inspect.done").await;
        let mut job = Job::new(
            KIND,
            Subject::new("custom", "a-change"),
            "A change",
            "emp-test",
            Priority::Standard,
            Utc::now().date_naive(),
        );
        job.status = JobStatus::Open;
        job.workflow_version = from.version;
        job.metadata = json!({});
        repo.create_job(&job).await.unwrap();
        for step in materialize_steps(&from, &job.subject, job.id, &job.metadata, StepId::new) {
            repo.add_step(&step).await.unwrap();
        }
        let to = publish(
            &*kinds,
            "steps.inspect.done AND steps.inspect.metadata.route = \"current\"",
        )
        .await;

        let repo = Arc::new(repo);
        let bus = RecordingEventBus::new();
        let bus_dyn: Arc<dyn EventBus> = bus.clone();
        let policy: Arc<dyn PolicyClient> = Arc::new(
            FakePolicyClient::builder()
                .allow("ceo", Action::Read, Resource::job(), Scope::All)
                .allow("ceo", Action::Update, Resource::job(), Scope::All)
                .allow("ceo", Action::Update, Resource::step(), Scope::All)
                .allow("ceo", Action::Publish, Resource::workflow(), Scope::All)
                .build(),
        );
        let app = router(JobsApiState {
            kind_registry: Some(kinds),
            ..JobsApiState::minimal(
                repo.clone(),
                bus,
                DomainPublisher::new(bus_dyn, "jobs"),
                policy,
                Arc::new(boss_clock_client::WallClockClient),
            )
        });
        Self {
            repo,
            app,
            job: job.id,
            from,
            to,
        }
    }

    async fn job(&self) -> Job {
        self.repo.get_job(&self.job).await.unwrap().unwrap()
    }

    async fn step(&self, slug: &str) -> Step {
        let steps = self.repo.list_steps(&self.job).await.unwrap();
        steps
            .into_iter()
            .find(|step| step.spec_slug.as_deref() == Some(slug))
            .unwrap_or_else(|| panic!("a `{slug}` step"))
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        let path = format!("/api/jobs/{}{path}", self.job);
        send(self.app.clone(), method, path, body).await
    }

    async fn dry_run(&self) -> Value {
        let path = format!("/convert?to_version={}", self.to.version);
        let (status, said) = self.send("GET", &path, json!({})).await;
        assert_eq!(status, 200, "{said}");
        said
    }

    async fn convert(&self) -> (u16, Value) {
        let to = json!({"to_version": self.to.version});
        self.send("POST", "/convert", to).await
    }

    async fn finish_inspect(&self) {
        let path = format!("/steps/{}", self.step("inspect").await.id);
        let (status, said) = self
            .send("PUT", &path, json!({"status": "completed"}))
            .await;
        assert!((200..300).contains(&status), "{status}: {said}");
        assert_eq!(self.step("weigh").await.status, StepStatus::Ready);
    }

    /// Refused naming `weigh`, which stands open under the old version and
    /// would not be under the new one.
    async fn is_not_moved(&self) {
        assert_eq!(self.dry_run().await["convertible"], false);
        let (status, said) = self.convert().await;
        assert_eq!(status, 409, "{said}");
        let obstacles = said["obstacles"].as_array().unwrap();
        assert!(obstacles.iter().any(|o| o["step"] == "weigh"), "{said}");
    }
}

/// The next version of the protocol, `weigh` waiting for `gate`.
async fn publish(kinds: &dyn WorkflowRegistry, gate: &str) -> WorkflowSpec {
    let step = |title: &str, ready_when: &str| StepSpec {
        title: title.into(),
        kind: "task".into(),
        ready_when: ready_when.into(),
        ..Default::default()
    };
    let spec = WorkflowSpec::platform_seed(
        KIND,
        "A weighed packet",
        "test",
        vec!["custom".into()],
        vec![
            step("inspect", "true"),
            step("weigh", gate),
            StepSpec {
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..step("finish", "steps.weigh.done")
            },
        ],
    );
    let at = stamp();
    kinds
        .create_draft(spec, at.actor(), at.timestamp)
        .await
        .unwrap();
    kinds.publish(KIND, at.actor(), at.timestamp).await.unwrap()
}

async fn send(app: Router, method: &str, path: String, body: Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", USER)
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = app.oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(answer.into_body())
        .await
        .unwrap()
        .to_bytes();
    let said = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, said)
}

async fn on_postgres() -> (TestDb, Floor<PgJobs>) {
    let db = TestDb::new().await;
    let kinds = Arc::new(PgWorkflows::for_fixture(db.pool.clone()));
    let floor = Floor::open(PgJobs::new(db.pool.clone()), kinds).await;
    (db, floor)
}

async fn in_memory() -> Floor<InMemoryJobs> {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    Floor::open(InMemoryJobs::new(), kinds).await
}

async fn outbox(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// THE FINDING. The move is read while `weigh` waits. `inspect` then
/// finishes, which opens `weigh` under the old version. The move read
/// before that is refused with nothing written, and a fresh read refuses it
/// by name. `facts` counts the events the store has recorded.
async fn a_step_that_finished_since_refuses_the_move<R, F>(floor: Floor<R>, facts: F)
where
    R: JobsRepository + 'static,
    F: AsyncFn() -> i64,
{
    assert_eq!(floor.dry_run().await["convertible"], true);
    let job = floor.job().await;
    let read = floor.repo.list_steps_versioned(&floor.job).await.unwrap();
    let plan = boss_jobs::repin::plan_read(&floor.from, &floor.to, &job, &read)
        .unwrap()
        .past_frames(&floor.to, &[]);
    assert!(plan.reprojected.is_empty(), "no row is rewritten: {plan:?}");

    floor.finish_inspect().await;
    let stood = floor.repo.list_steps_versioned(&floor.job).await.unwrap();
    let before = facts().await;

    let at = stamp();
    let record = boss_jobs::repin::record(
        &plan,
        floor.from.version,
        floor.to.version,
        "emp-cto",
        at.timestamp,
    );
    let refused = floor
        .repo
        .repin_workflow_version_at(&floor.job, floor.to.version, &plan, &record, &at)
        .await;
    let inspect = floor.step("inspect").await.id;
    assert!(
        matches!(refused, Err(JobsError::StepChanged { id }) if id == inspect),
        "{refused:?}"
    );
    assert_eq!(floor.job().await, job);
    assert_eq!(
        floor.repo.list_steps_versioned(&floor.job).await.unwrap(),
        stood
    );
    assert_eq!(facts().await, before, "a refusal records nothing");

    floor.is_not_moved().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_finished_since_refuses_the_move_on_postgres() {
    let (db, floor) = on_postgres().await;
    a_step_that_finished_since_refuses_the_move(floor, async || outbox(&db).await).await;
}

#[tokio::test]
async fn a_step_that_finished_since_refuses_the_move_in_memory() {
    let floor = in_memory().await;
    let repo = floor.repo.clone();
    let facts = async || repo.recorded_events().len() as i64;
    a_step_that_finished_since_refuses_the_move(floor, facts).await;
}

/// THE CONTROL: nothing written in between, the same move lands.
async fn an_unchanged_packet_moves<R: JobsRepository + 'static>(floor: Floor<R>) {
    let (status, said) = floor.convert().await;
    assert_eq!((status, &said["converted"]), (200, &json!(true)), "{said}");
    assert_eq!(floor.job().await.workflow_version, floor.to.version);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_packet_moves_on_both_stores() {
    let (_db, floor) = on_postgres().await;
    an_unchanged_packet_moves(floor).await;
    an_unchanged_packet_moves(in_memory().await).await;
}

/// The door's move meets a writer that has not committed: it waits for the
/// writer, then answers 409 with nothing of the move written.
async fn a_writer_still_open_refuses_the_move(writes: &[&str]) -> (TestDb, Floor<PgJobs>) {
    let (db, floor) = on_postgres().await;
    let job = floor.job().await;
    let mut writer = db.pool.begin().await.unwrap();
    for write in writes {
        sqlx::query(write)
            .bind(*floor.job.inner().as_uuid())
            .execute(&mut *writer)
            .await
            .unwrap();
    }
    let before = outbox(&db).await;

    let path = format!("/api/jobs/{}/convert", floor.job);
    let to = json!({"to_version": floor.to.version});
    let moving = tokio::spawn(send(floor.app.clone(), "POST", path, to));
    let waits = "SELECT EXISTS(SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock')";
    while !moving.is_finished()
        && !sqlx::query_scalar::<_, bool>(waits)
            .fetch_one(&db.pool)
            .await
            .unwrap()
    {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    writer.commit().await.unwrap();

    let (status, said) = moving.await.unwrap();
    assert_eq!(status, 409, "{said}");
    assert_eq!(said["converted"], false);
    assert_eq!(floor.job().await, job);
    assert_eq!(outbox(&db).await, before, "a refusal records nothing");
    (db, floor)
}

const HOLD_THE_PACKET: &str = "SELECT id FROM jobs WHERE id = $1 FOR UPDATE";

/// A completion holds the packet, as the step door's write does.
#[tokio::test(flavor = "multi_thread")]
async fn a_completion_still_open_refuses_the_move() {
    let (_db, floor) = a_writer_still_open_refuses_the_move(&[
        HOLD_THE_PACKET,
        "UPDATE steps SET status = 'completed' WHERE job_id = $1 AND spec_slug = 'inspect'",
        "UPDATE steps SET status = 'ready' WHERE job_id = $1 AND spec_slug = 'weigh'",
    ])
    .await;
    floor.is_not_moved().await;
}

/// A metadata write holds its own step and not the packet, so the move has
/// to wait on the step. It changed nothing the move turns on: sent again,
/// the move lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_still_open_on_a_step_the_move_only_reads_refuses_it() {
    let (_db, floor) = a_writer_still_open_refuses_the_move(&[
        "UPDATE steps SET metadata = metadata || '{\"note\": \"weighed twice\"}' \
         WHERE job_id = $1 AND spec_slug = 'inspect'",
    ])
    .await;
    an_unchanged_packet_moves(floor).await;
}

/// A step added by a writer that holds the packet, as a station's admission
/// does (backlog 6fd57e46). It is seen only by a read made once the packet
/// is the move's: the landed test committed the admission first, so nothing
/// held that order.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_whose_adding_is_still_open_refuses_the_move() {
    a_writer_still_open_refuses_the_move(&[
        HOLD_THE_PACKET,
        "INSERT INTO steps (id, job_id, kind, title, spec_slug, status, sort_order) \
         VALUES (gen_random_uuid(), $1, 'task', 'Late', 'late', 'pending', 3)",
    ])
    .await;
}
