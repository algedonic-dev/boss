//! A readiness pass judges the packet as it stands, not the copy its
//! caller read before its own write (backlog e5c22ea7).
//!
//! The step door reads the packet once, writes the step, and then runs the
//! pass. It handed the pass that first copy, and the pass read the packet
//! again only to notice a move to another protocol version: a packet field
//! another writer changed in between was judged as it had been. A step
//! that waited on the field opened after its condition was gone, or stayed
//! pending although it held, because the other writer's own pass had run
//! before the completion landed.
//!
//! One scenario, held to on both adapters. The station half, where the
//! same copy contradicted a return's route, is in
//! `station_frame_return_pg.rs`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{StepSpec, WorkflowRegistry, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use serde_json::{Value, json};
use tower::ServiceExt;

const KIND: &str = "waits-on-a-field";

/// `work`, then `follow`, which also waits for the packet to be marked.
fn protocol() -> WorkflowSpec {
    let task = |title: &str, ready_when: &str| StepSpec {
        title: title.into(),
        kind: "task".into(),
        ready_when: ready_when.into(),
        ..Default::default()
    };
    WorkflowSpec::platform_seed(
        KIND,
        KIND,
        "test",
        vec!["custom".into()],
        vec![
            task("work", "true"),
            task(
                "follow",
                "steps.work.done AND job.metadata.marked = \"yes\"",
            ),
        ],
    )
}

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> Router {
    let kinds = InMemoryWorkflows::for_fixture();
    kinds.seed(protocol()).expect("seed the protocol");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    router(JobsApiState {
        kind_registry: Some(Arc::new(kinds) as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

/// A packet marked `marked`, with `work` ready and `follow` waiting.
async fn packet(repo: &dyn JobsRepository, marked: &str) -> (Job, Step, Step) {
    let mut job = Job::new(
        KIND,
        Subject::new("custom", "as-it-stands"),
        "As it stands",
        "emp-test",
        Priority::Standard,
        chrono::Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.workflow_version = protocol().version;
    job.metadata = json!({"marked": marked});
    repo.create_job(&job).await.unwrap();
    let mut steps = Vec::new();
    for (at, title) in ["work", "follow"].into_iter().enumerate() {
        let mut step = Step::new(job.id, "task", title, i32::try_from(at).unwrap());
        step.spec_slug = Some(title.into());
        if at == 0 {
            step.status = StepStatus::Ready;
        }
        repo.add_step(&step).await.unwrap();
        steps.push(step);
    }
    let follow = steps.pop().unwrap();
    (job, steps.pop().unwrap(), follow)
}

async fn complete(app: Router, job: JobId, step: &Step) {
    let answer = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/jobs/{job}/steps/{}", step.id))
                .header("content-type", "application/json")
                .header(
                    "x-boss-user",
                    json!({"id": "emp-cto", "role": "ceo", "access_tier": "operator",
                           "territory_account_ids": [], "direct_report_ids": []})
                    .to_string(),
                )
                .body(Body::from(json!({"status": "completed"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(answer.status().is_success(), "{}", answer.status());
}

/// What the field read when the door read the packet, what another writer
/// left there before the pass, and what the pass owes `follow`.
const MOVES: [(&str, &str, StepStatus); 2] = [
    ("yes", "no", StepStatus::Pending),
    ("no", "yes", StepStatus::Ready),
];

#[tokio::test]
async fn in_memory_a_field_that_moved_under_the_door_is_judged_as_it_stands() {
    let mut judged = Vec::new();
    for (read, now, owed) in MOVES {
        let jobs = Arc::new(InMemoryJobs::new());
        let (job, work, follow) = packet(jobs.as_ref(), read).await;
        jobs.change_job_after_next_read(&job.id, move |row| row.metadata["marked"] = json!(now));
        complete(app(jobs.clone()), job.id, &work).await;
        let stands = jobs.get_job(&job.id).await.unwrap().unwrap();
        assert_eq!(stands.metadata["marked"], now);
        let follow = jobs.get_step(&follow.id).await.unwrap().unwrap();
        judged.push((read, now, follow.status, owed));
    }
    assert!(judged.iter().all(|(.., is, owed)| is == owed), "{judged:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_a_field_that_moved_under_the_door_is_judged_as_it_stands() {
    let mut judged = Vec::new();
    for (read, now, owed) in MOVES {
        let db = TestDb::new().await;
        let jobs = Arc::new(PgJobs::new(db.pool.clone()));
        let (job, work, follow) = packet(jobs.as_ref(), read).await;
        // Another writer has changed the packet and not committed when the
        // door reads it, so the door's own write waits for that commit.
        let mut edits = db.pool.begin().await.unwrap();
        let editor: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *edits)
            .await
            .unwrap();
        sqlx::query("UPDATE jobs SET metadata = metadata || $2 WHERE id = $1")
            .bind(*job.id.inner().as_uuid())
            .bind(json!({"marked": now}))
            .execute(&mut *edits)
            .await
            .unwrap();
        let door = tokio::spawn({
            let app = app(jobs.clone());
            async move { complete(app, job.id, &work).await }
        });
        someone_waits_on(&db, editor).await;
        edits.commit().await.unwrap();
        door.await.unwrap();
        let stands: Value = jobs.get_job(&job.id).await.unwrap().unwrap().metadata;
        assert_eq!(stands["marked"], now);
        let follow = jobs.get_step(&follow.id).await.unwrap().unwrap();
        judged.push((read, now, follow.status, owed));
    }
    assert!(judged.iter().all(|(.., is, owed)| is == owed), "{judged:?}");
}

/// Wait until some backend is blocked by the one `holder` runs on.
async fn someone_waits_on(db: &TestDb, holder: i32) {
    for _ in 0..1_000 {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nobody came to wait on backend {holder}");
}
