use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::{Admission, InMemoryJobs, JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::NaiveDate;

fn packet(kind: &str, subject_kind: &str, subject_id: &str) -> Job {
    let mut job = Job::new(
        kind,
        Subject::new(subject_kind, subject_id),
        "Publish admission fixture",
        "test-filer",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
    );
    job.status = JobStatus::Open;
    job
}

async fn attempt(repo: &dyn JobsRepository, actor: &str, job: &Job) -> Option<Admission> {
    let stamp = EventStamp::new("jobs", ActorId::Automation(actor.into()));
    let step = Step::new(job.id, "task", "Measure", 0);
    let job_event = stamp.event(JOB_CREATED, serde_json::to_value(job).unwrap());
    let step_event = stamp.event(STEP_CREATED, step_state_payload(&step));
    repo.create_job_if_no_open_subject_at(
        job,
        &[step],
        stamp.timestamp,
        &[job_event],
        &[step_event],
    )
    .await
    .unwrap()
}

async fn competing_filings(repo: &dyn JobsRepository) -> (Job, Job) {
    let early = packet("publish-to-github", "custom", "github-mirror");
    let daily = packet("publish-to-github", "custom", "github-mirror");

    let (early_result, daily_result) = tokio::join!(
        attempt(repo, "early-filer", &early),
        attempt(repo, "daily-filer", &daily),
    );
    let (winner, loser) = match (early_result, daily_result) {
        (Some(Admission::Admitted), None) => (&early, &daily),
        (None, Some(Admission::Admitted)) => (&daily, &early),
        outcomes => panic!("expected one admission and one suppressed filing, got {outcomes:?}"),
    };

    assert!(repo.get_job(&loser.id).await.unwrap().is_none());
    assert!(repo.list_steps(&loser.id).await.unwrap().is_empty());
    assert_eq!(repo.list_steps(&winner.id).await.unwrap().len(), 1);
    assert_eq!(
        attempt(repo, "retry", winner).await,
        Some(Admission::AlreadyAdmitted)
    );
    (winner.clone(), loser.clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn competing_filings_leave_one_complete_graph_and_outbox() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (winner, loser) = competing_filings(&repo).await;
    let ids = [winner.id.to_string(), loser.id.to_string()];
    let outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
         WHERE (kind = 'jobs.job.created' AND payload->>'id' = ANY($1))
            OR (kind = 'jobs.step.created' AND payload->>'job_id' = ANY($1))",
    )
    .bind(&ids[..])
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(outbox, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_same_open_kind_and_subject_id_suppresses() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    guard_identity(&repo).await;
}

#[tokio::test]
async fn the_memory_adapter_applies_the_same_admission_decision() {
    let repo = InMemoryJobs::new();
    competing_filings(&repo).await;
    guard_identity(&InMemoryJobs::new()).await;
}

async fn guard_identity(repo: &dyn JobsRepository) {
    let mut closed = packet("publish-to-github", "custom", "github-mirror");
    closed.status = JobStatus::Closed;
    repo.create_job(&closed).await.unwrap();
    repo.create_job(&packet("other-work", "custom", "github-mirror"))
        .await
        .unwrap();
    repo.create_job(&packet("publish-to-github", "custom", "another-mirror"))
        .await
        .unwrap();
    let candidate = packet("publish-to-github", "custom", "github-mirror");
    assert_eq!(
        attempt(repo, "filer", &candidate).await,
        Some(Admission::Admitted)
    );

    let same_id_other_subject_kind = packet("publish-to-github", "workflow", "github-mirror");
    assert_eq!(
        attempt(repo, "filer", &same_id_other_subject_kind).await,
        None
    );
}
