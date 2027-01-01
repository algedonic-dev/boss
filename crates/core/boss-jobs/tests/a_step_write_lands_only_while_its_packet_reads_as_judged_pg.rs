//! Postgres half of the packet-judged step write (backlog 4d416279, review
//! cacf4b3c F2): the packet's row is held for the write's transaction, so a
//! change of its metadata either committed before the judgement and refuses
//! the write, or waits for it.
//! `a_step_write_lands_only_while_its_packet_reads_as_judged.rs` pins the
//! same rules on the in-memory adapter.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::JobsRepository;
use boss_jobs::port::JobsError;
use serde_json::{Map, Value, json};

/// A packet whose metadata is `metadata`, with one ready `gate` step.
async fn packet(repo: &dyn JobsRepository, metadata: Value) -> Step {
    let job = Job {
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            "ship-a-change",
            Subject::new("custom", "a change"),
            "A marked change",
            "emp-1",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap(),
        )
    };
    repo.create_job(&job).await.unwrap();
    let mut gate = Step::new(job.id, "task", "gate", 1);
    gate.status = StepStatus::Ready;
    repo.add_step(&gate).await.unwrap();
    gate
}

fn marked(mark: Value) -> Map<String, Value> {
    Map::from_iter([("mark".to_string(), mark)])
}

/// Complete `gate` while its packet reads `expect`.
async fn complete(
    repo: &dyn JobsRepository,
    gate: &Step,
    expect: &Map<String, Value>,
) -> Result<(), JobsError> {
    let (mut done, read) = repo.get_step_versioned(&gate.id).await.unwrap().unwrap();
    done.status = StepStatus::Completed;
    let event = EventStamp::new("jobs", ActorId::Automation("test".into())).event(
        boss_jobs::events::STEP_UPDATED,
        boss_jobs::events::step_state_payload(&done),
    );
    repo.update_step_while_packet_reads_at(&done, read, expect, chrono::Utc::now(), &[event])
        .await
}

async fn status(repo: &dyn JobsRepository, gate: &Step) -> StepStatus {
    repo.get_step(&gate.id).await.unwrap().unwrap().status
}

#[tokio::test(flavor = "multi_thread")]
async fn it_lands_while_the_packet_reads_so_and_writes_nothing_once_it_does_not() {
    let db = boss_testing::TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let gate = packet(&repo, json!({"mark": "true", "other": 1})).await;
    let updates = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM event_outbox \
             WHERE kind = 'jobs.step.updated' AND payload->>'step_id' = $1",
        )
        .bind(gate.id.to_string())
        .fetch_one(&db.pool)
        .await
        .unwrap()
    };
    let before = updates().await;
    for expect in [marked(json!("false")), marked(Value::Null)] {
        let answer = complete(&repo, &gate, &expect).await;
        assert!(
            matches!(&answer, Err(JobsError::JobChanged { id }) if *id == gate.job_id),
            "{answer:?}"
        );
        assert_eq!(status(&repo, &gate).await, StepStatus::Ready);
        assert_eq!(updates().await, before, "no event recorded");
    }
    complete(&repo, &gate, &marked(json!("true")))
        .await
        .unwrap();
    assert_eq!(status(&repo, &gate).await, StepStatus::Completed);
    assert_eq!(updates().await, before + 1);

    let bare = packet(&repo, json!({})).await;
    complete(&repo, &bare, &marked(Value::Null))
        .await
        .expect("null is absent");
}

/// THE RACE ITSELF. The mark's removal is written and not yet committed
/// when the judged write arrives: it waits, then reads what was committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_packet_change_in_flight_when_the_write_arrives_refuses_it() {
    let db = boss_testing::TestDb::new().await;
    let repo = std::sync::Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let gate = packet(&*repo, json!({"mark": "true"})).await;

    let mut operator = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE jobs SET metadata = metadata - 'mark' WHERE id = $1")
        .bind(*gate.job_id.inner().as_uuid())
        .execute(&mut *operator)
        .await
        .unwrap();
    let write = {
        let (repo, gate) = (repo.clone(), gate.clone());
        tokio::spawn(async move { complete(&*repo, &gate, &marked(json!("true"))).await })
    };
    // Long enough for the write to reach the packet's lock.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!write.is_finished(), "the write waits on the packet");
    operator.commit().await.unwrap();

    let answer = write.await.unwrap();
    assert!(
        matches!(&answer, Err(JobsError::JobChanged { .. })),
        "{answer:?}"
    );
    assert_eq!(status(&*repo, &gate).await, StepStatus::Ready);
}
