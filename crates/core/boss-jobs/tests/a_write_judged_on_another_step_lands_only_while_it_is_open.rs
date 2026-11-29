//! A step write judged on ANOTHER step being open lands only while that
//! step still is, judged under the write's own lock (backlog 130ecb26,
//! the review of car 3cf75d5b).
//!
//! The briefed clock reads a run with `briefed` open and ends it by
//! completing `died` — a different row. A compare on `died` cannot see
//! `briefed` complete, and the jobs API aborts from any open state, so
//! the run would be ended while it works. The in-memory adapter judges
//! the watched step under its state lock; the Pg half is
//! `a_write_judged_on_another_step_lands_only_while_it_is_open_pg.rs`.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::port::JobsError;
use boss_jobs::{InMemoryJobs, JobsRepository};
use chrono::NaiveDate;
use uuid::Uuid;

fn run(id: &str) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "agent-run",
            Subject::new("custom", "run"),
            "A run left at briefed",
            "emp-1",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 15).unwrap(),
        )
    }
}

fn updated(step: &Step) -> boss_core::event::Event {
    EventStamp::new("jobs", ActorId::Automation("test".into())).event(
        boss_jobs::events::STEP_UPDATED,
        boss_jobs::events::step_state_payload(step),
    )
}

/// `briefed` READY and `died` PENDING on one run.
async fn stuck(repo: &InMemoryJobs, id: &str) -> (Step, Step) {
    let j = run(id);
    repo.create_job(&j).await.unwrap();
    let mut briefed = Step::new(j.id, "task", "briefed", 1);
    briefed.status = StepStatus::Ready;
    repo.add_step(&briefed).await.unwrap();
    let died = Step::new(j.id, "outcome", "died", 2);
    repo.add_step(&died).await.unwrap();
    (briefed, died)
}

async fn flip(repo: &InMemoryJobs, died: &Step, watched: &StepId) -> Result<(), JobsError> {
    let (read, version) = repo.get_step_versioned(&died.id).await.unwrap().unwrap();
    let mut done = read;
    done.status = StepStatus::Completed;
    repo.update_step_while_open_at(
        &done,
        version,
        watched,
        chrono::Utc::now(),
        &[updated(&done)],
    )
    .await
}

#[tokio::test]
async fn the_write_lands_while_the_watched_step_is_open() {
    let repo = InMemoryJobs::new();
    let (briefed, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec01").await;
    flip(&repo, &died, &briefed.id)
        .await
        .expect("briefed is open");
    assert_eq!(
        repo.get_step(&died.id).await.unwrap().unwrap().status,
        StepStatus::Completed
    );
}

#[tokio::test]
async fn the_write_is_refused_once_the_watched_step_completed_and_records_nothing() {
    let repo = InMemoryJobs::new();
    let (briefed, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec02").await;
    // The executor completes `briefed` after the clock's read.
    let (read, version) = repo.get_step_versioned(&briefed.id).await.unwrap().unwrap();
    let mut done = read;
    done.status = StepStatus::Completed;
    repo.update_step_if_unchanged_at(&done, version, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let events_before = repo.recorded_events().len();

    let answer = flip(&repo, &died, &briefed.id).await;
    assert!(
        matches!(&answer, Err(JobsError::WatchedStepClosed { watched, status })
            if *watched == briefed.id && status == "completed"),
        "refused by name: {answer:?}"
    );
    assert_eq!(
        repo.get_step(&died.id).await.unwrap().unwrap().status,
        StepStatus::Pending,
        "nothing written"
    );
    assert_eq!(
        repo.recorded_events().len(),
        events_before,
        "nothing recorded"
    );
}

#[tokio::test]
async fn a_watched_step_of_another_packet_is_not_open_here() {
    let repo = InMemoryJobs::new();
    let (foreign, _) = stuck(&repo, "00000000-0000-0000-0000-00000130ec03").await;
    let (_, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec04").await;
    let answer = flip(&repo, &died, &foreign.id).await;
    assert!(
        matches!(&answer, Err(JobsError::WatchedStepClosed { status, .. }) if status == "absent"),
        "{answer:?}"
    );
}
