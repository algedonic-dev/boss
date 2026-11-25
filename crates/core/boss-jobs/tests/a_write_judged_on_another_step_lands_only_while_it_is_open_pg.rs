//! Postgres half of the watched-step write (backlog 130ecb26, the review
//! of car 3cf75d5b): the write holds the watched row `FOR SHARE` in its
//! own transaction, so a completion of that row either committed before
//! the judgement and refuses the write, or waits for the write to commit.
//! `a_write_judged_on_another_step_lands_only_while_it_is_open.rs` pins
//! the same rules on the in-memory adapter.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::JobsRepository;
use boss_jobs::port::JobsError;
use boss_testing::TestDb;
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

async fn stuck(repo: &boss_jobs::PgJobs, id: &str) -> (Step, Step) {
    let j = run(id);
    repo.create_job(&j).await.unwrap();
    let mut briefed = Step::new(j.id, "task", "briefed", 1);
    briefed.status = StepStatus::Ready;
    repo.add_step(&briefed).await.unwrap();
    let died = Step::new(j.id, "outcome", "died", 2);
    repo.add_step(&died).await.unwrap();
    (briefed, died)
}

async fn died_updates(db: &TestDb, died: &Step) -> i64 {
    let (n,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM event_outbox \
         WHERE kind = 'jobs.step.updated' AND payload->>'step_id' = $1",
    )
    .bind(died.id.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    n
}

#[tokio::test(flavor = "multi_thread")]
async fn the_write_lands_while_open_and_is_refused_once_the_watched_step_completed() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());

    // Open: lands.
    let (briefed, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec11").await;
    let (read, version) = repo.get_step_versioned(&died.id).await.unwrap().unwrap();
    let mut done = read;
    done.status = StepStatus::Completed;
    repo.update_step_while_open_at(
        &done,
        version,
        &briefed.id,
        chrono::Utc::now(),
        &[updated(&done)],
    )
    .await
    .expect("briefed is open");

    // Completed after the read: refused, nothing written or recorded.
    let (briefed, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec12").await;
    let (read, version) = repo.get_step_versioned(&died.id).await.unwrap().unwrap();
    sqlx::query("UPDATE steps SET status = 'completed' WHERE id = $1")
        .bind(*briefed.id.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();
    let before = died_updates(&db, &died).await;
    let mut done = read;
    done.status = StepStatus::Completed;
    let answer = repo
        .update_step_while_open_at(
            &done,
            version,
            &briefed.id,
            chrono::Utc::now(),
            &[updated(&done)],
        )
        .await;
    assert!(
        matches!(&answer, Err(JobsError::WatchedStepClosed { watched, status })
            if *watched == briefed.id && status == "completed"),
        "{answer:?}"
    );
    assert_eq!(
        repo.get_step(&died.id).await.unwrap().unwrap().status,
        StepStatus::Pending
    );
    assert_eq!(died_updates(&db, &died).await, before, "no event recorded");

    // A step of another packet is not open here.
    let (_, other_died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec13").await;
    let (fresh, _) = stuck(&repo, "00000000-0000-0000-0000-00000130ec14").await;
    let (read, version) = repo
        .get_step_versioned(&other_died.id)
        .await
        .unwrap()
        .unwrap();
    let mut done = read;
    done.status = StepStatus::Completed;
    let answer = repo
        .update_step_while_open_at(&done, version, &fresh.id, chrono::Utc::now(), &[])
        .await;
    assert!(
        matches!(&answer, Err(JobsError::WatchedStepClosed { status, .. }) if status == "absent"),
        "{answer:?}"
    );
}

/// THE RACE ITSELF. A completion of `briefed` is in flight — its UPDATE
/// done, its transaction not yet committed — when the guarded write of
/// `died` arrives. The write must wait for it and then see it: judged on
/// the row as committed, it is refused. A judgement that read `briefed`
/// without holding it would see the old `ready` and land.
#[tokio::test(flavor = "multi_thread")]
async fn a_completion_in_flight_when_the_write_arrives_refuses_it() {
    let db = TestDb::new().await;
    let repo = std::sync::Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let (briefed, died) = stuck(&repo, "00000000-0000-0000-0000-00000130ec21").await;
    let (read, version) = repo.get_step_versioned(&died.id).await.unwrap().unwrap();

    let mut executor = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE steps SET status = 'completed' WHERE id = $1")
        .bind(*briefed.id.inner().as_uuid())
        .execute(&mut *executor)
        .await
        .unwrap();

    let clock = {
        let repo = repo.clone();
        let watched = briefed.id;
        let mut done = read;
        done.status = StepStatus::Completed;
        tokio::spawn(async move {
            repo.update_step_while_open_at(&done, version, &watched, chrono::Utc::now(), &[])
                .await
        })
    };
    // Long enough for the write to reach the watched row's lock.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!clock.is_finished(), "the write waits on the watched row");
    executor.commit().await.unwrap();

    let answer = clock.await.unwrap();
    assert!(
        matches!(&answer, Err(JobsError::WatchedStepClosed { status, .. }) if status == "completed"),
        "judged on the completion that committed while it waited: {answer:?}"
    );
    assert_eq!(
        repo.get_step(&died.id).await.unwrap().unwrap().status,
        StepStatus::Pending
    );
}
