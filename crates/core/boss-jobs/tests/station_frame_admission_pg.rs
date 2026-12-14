//! A station's admission writes the frame and its step rows together.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{STATION_FRAME_POPPED, STATION_FRAME_PUSHED, STEP_CREATED};
use boss_jobs::registry::{PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec};
use boss_jobs::station_frames::FramePopped;
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::stations::StationMode;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationKind, StationRegistry, StationSpec};
use boss_testing::TestDb;
use serde_json::{Value, json};
use uuid::Uuid;

const STATION: &str = "frame-test-stable-id";

fn workflow() -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        "frame-test-intake",
        "Frame test intake",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "inspect".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "finish".into(),
                kind: "outcome".into(),
                ready_when: "steps.inspect.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
        ],
    );
    spec.metadata = json!({"owner": STATION});
    spec
}

async fn publish_station(db: &TestDb, stamp: &EventStamp) {
    let stations = PgStations::new(db.pool.clone());
    let station = StationSpec {
        id: Some(STATION.into()),
        admits_with: Some(workflow().kind),
        mode: Some(StationMode::Standing),
        ..StationSpec::draft(
            "frame-test-display-name",
            "Frame test station",
            StationKind::Group,
            StationPredicate {
                kind: Some("ship-a-change".into()),
                ..Default::default()
            },
            stamp.timestamp,
        )
    };
    stations
        .create_draft(station.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    stations
        .publish(&station.name, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
}

async fn packet(repo: &dyn JobsRepository, stamp: &EventStamp) -> JobId {
    let mut job = Job::new(
        "ship-a-change",
        Subject::new("custom", "frame-admission"),
        "Frame admission",
        "emp-test",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    job.status = JobStatus::Open;
    repo.create_job(&job).await.unwrap();
    let mut parent = Step::new(job.id, "task", "Inspect parent", 7);
    parent.spec_slug = Some("inspect".into());
    parent.status = StepStatus::Completed;
    repo.add_step(&parent).await.unwrap();
    job.id
}

async fn outbox(db: &TestDb, job: JobId) -> Vec<(Uuid, String, Value)> {
    sqlx::query_as(
        "SELECT event_id, kind, payload FROM event_outbox
         WHERE payload->>'job_id' = $1 AND kind IN ($2, $3) ORDER BY id",
    )
    .bind(job.to_string())
    .bind(STEP_CREATED)
    .bind(STATION_FRAME_PUSHED)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn admission_pins_the_current_version_and_replays_the_same_push() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    let stamp = EventStamp::new("jobs", ActorId::Human("emp-cto".into()));
    let mut spec = workflow();
    workflows
        .bootstrap_reconcile(&[spec.clone()], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    publish_station(&db, &stamp).await;

    let first = packet(&repo, &stamp).await;
    let push = Uuid::new_v4();
    let (first_write, concurrent_retry) = tokio::join!(
        repo.admit_station_frame_at(&first, STATION, push, &stamp),
        repo.admit_station_frame_at(&first, STATION, push, &stamp),
    );
    let frame = first_write.unwrap().unwrap();
    assert_eq!(concurrent_retry.unwrap().unwrap(), frame);
    assert_eq!(frame.station, STATION);
    assert_eq!(frame.workflow_version, 1);
    let rows = repo.list_steps(&first).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].sort_order, 8);
    assert_eq!(rows[2].blocked_by, vec![rows[1].id]);
    assert_eq!(rows[2].status, StepStatus::Pending);
    assert_eq!(frame.step_ids, vec![rows[1].id, rows[2].id]);
    let events = outbox(&db, first).await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].1, STEP_CREATED);
    assert_eq!(events[1].1, STEP_CREATED);
    assert_eq!(events[2].0, push);
    assert_eq!(events[2].1, STATION_FRAME_PUSHED);
    assert_eq!(events[2].2["step_ids"], json!(frame.step_ids));

    spec.steps[0].title_template = "Inspect from version two".into();
    workflows
        .create_draft(spec.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    workflows
        .publish(&spec.kind, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    let replay = repo
        .admit_station_frame_at(&first, STATION, push, &stamp)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(frame, replay);
    assert_eq!(outbox(&db, first).await, events);

    let later = packet(&repo, &stamp).await;
    assert!(
        repo.admit_station_frame_at(&later, STATION, push, &stamp)
            .await
            .is_err()
    );
    let second = repo
        .admit_station_frame_at(&later, STATION, Uuid::new_v4(), &stamp)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.workflow_version, 2);
    assert_eq!(
        repo.list_steps(&later).await.unwrap()[1].title,
        "Inspect from version two"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failure_to_stage_the_push_rolls_back_every_step() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", ActorId::Human("emp-cto".into()));
    PgWorkflows::new(db.pool.clone())
        .bootstrap_reconcile(&[workflow()], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    publish_station(&db, &stamp).await;
    let job = packet(&repo, &stamp).await;

    sqlx::query(
        "ALTER TABLE event_outbox ADD CONSTRAINT refuse_test_frame_push
         CHECK (kind <> 'jobs.job.station_frame_pushed')",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let error = repo
        .admit_station_frame_at(&job, STATION, Uuid::new_v4(), &stamp)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("refuse_test_frame_push"),
        "{error}"
    );
    assert_eq!(repo.list_steps(&job).await.unwrap().len(), 1);
    assert!(outbox(&db, job).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn admission_replays_audited_and_pending_frames_without_counting_overlap_twice() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", ActorId::Human("emp-cto".into()));
    PgWorkflows::new(db.pool.clone())
        .bootstrap_reconcile(&[workflow()], stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    publish_station(&db, &stamp).await;
    let job = packet(&repo, &stamp).await;
    let first_push = Uuid::new_v4();
    let first = repo
        .admit_station_frame_at(&job, STATION, first_push, &stamp)
        .await
        .unwrap()
        .unwrap();
    // The relay commits the audit copy before acknowledging the outbox.
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload FROM event_outbox WHERE event_id = $1",
    )
    .bind(first_push)
    .execute(&db.pool)
    .await
    .unwrap();

    // A staged return follows that audited push, even with an earlier
    // stamp. The reader uses record order, not wall time, for nesting.
    let returned = FramePopped {
        job_id: job,
        frame_id: first_push,
        terminal_step_id: first.step_ids[1],
        outcome: "done".into(),
        parent_route: None,
    };
    sqlx::query(
        "INSERT INTO event_outbox (event_id, timestamp, source, kind, payload)
         VALUES ($1, $2, 'jobs', $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(stamp.timestamp - chrono::Duration::seconds(1))
    .bind(STATION_FRAME_POPPED)
    .bind(json!(returned))
    .execute(&db.pool)
    .await
    .unwrap();
    let second_push = Uuid::new_v4();
    let second = repo
        .admit_station_frame_at(&job, STATION, second_push, &stamp)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(second.step_ids, first.step_ids);
    assert_eq!(
        repo.admit_station_frame_at(&job, STATION, first_push, &stamp)
            .await
            .unwrap(),
        Some(first),
    );

    // An outbox/audit identity with different facts is never corroboration.
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp + INTERVAL '1 second', source, kind, payload
           FROM event_outbox WHERE event_id = $1",
    )
    .bind(second_push)
    .execute(&db.pool)
    .await
    .unwrap();
    let before = outbox(&db, job).await;
    assert!(
        repo.admit_station_frame_at(&job, STATION, second_push, &stamp)
            .await
            .is_err()
    );
    let error = repo
        .admit_station_frame_at(&job, STATION, Uuid::new_v4(), &stamp)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(&second_push.to_string()),
        "{error}"
    );
    assert_eq!(repo.list_steps(&job).await.unwrap().len(), 5);
    assert_eq!(outbox(&db, job).await, before);
}
