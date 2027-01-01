//! A step write judged on its PACKET lands only while the packet still
//! reads so, under the write's own lock (backlog 4d416279, review cacf4b3c
//! F2). The Pg half is
//! `a_step_write_lands_only_while_its_packet_reads_as_judged_pg.rs`.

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

#[tokio::test]
async fn it_lands_while_the_packet_reads_so_and_writes_nothing_once_it_does_not() {
    let repo = boss_jobs::InMemoryJobs::new();
    let gate = packet(&repo, json!({"mark": "true", "other": 1})).await;
    for expect in [marked(json!("false")), marked(Value::Null)] {
        let before = repo.recorded_events().len();
        let answer = complete(&repo, &gate, &expect).await;
        assert!(
            matches!(&answer, Err(JobsError::JobChanged { id }) if *id == gate.job_id),
            "{answer:?}"
        );
        assert_eq!(status(&repo, &gate).await, StepStatus::Ready);
        assert_eq!(repo.recorded_events().len(), before, "nothing recorded");
    }
    complete(&repo, &gate, &marked(json!("true")))
        .await
        .unwrap();
    assert_eq!(status(&repo, &gate).await, StepStatus::Completed);

    let bare = packet(&repo, json!({})).await;
    complete(&repo, &bare, &marked(Value::Null))
        .await
        .expect("null is absent");
}
