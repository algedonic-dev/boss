//! Both events of a conditional write must fit the outbox.
use boss_core::{
    actor::ActorId,
    job::{Job, JobStatus, Priority, Step, StepStatus, Subject},
    publisher::EventStamp,
};
use boss_jobs::{
    JobsRepository,
    conditional_metadata::{Command, EVENT, StepExpectation, recorded_pair},
    packet_budget::{BOUND, BUDGET},
    port::JobsError,
};
use serde_json::json;

fn revision(bytes: usize) -> Command {
    serde_json::from_value(json!({
        "contract_version": 2,
        "idempotency_key": uuid::Uuid::new_v4(),
        "expected": {"revision": {"present": true, "value": 1}},
        "patch": {"revision": 2, "description": "a".repeat(bytes)}
    }))
    .unwrap()
}

async fn step_expectation_contract(jobs: &dyn JobsRepository) {
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into()));
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "step precondition fixture"),
        "Conditional write",
        "agent-test",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = json!({"revision": 1});
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Review", 0);
    step.status = StepStatus::Active;
    step.metadata = json!({"review": "current"});
    jobs.add_step(&step).await.unwrap();

    let command = |review: &str| -> Command {
        serde_json::from_value(json!({
            "contract_version": 2,
            "idempotency_key": uuid::Uuid::new_v4(),
            "expected": {"revision": {"present": true, "value": 1}},
            "expected_step": {
                "id": step.id,
                "status": "active",
                "metadata": {"review": {"present": true, "value": review}}
            },
            "patch": {"revision": 2}
        }))
        .unwrap()
    };
    assert!(matches!(
        jobs.conditional_job_metadata_at(&job.id, &command("previous"), None, &stamp)
            .await,
        Err(JobsError::JobChanged { .. })
    ));
    assert_eq!(
        jobs.get_job(&job.id).await.unwrap().unwrap().metadata,
        job.metadata
    );
    assert!(
        jobs.conditional_job_metadata_receipts(&job.id)
            .await
            .unwrap()
            .is_empty()
    );
    let accepted = jobs
        .conditional_job_metadata_at(&job.id, &command("current"), None, &stamp)
        .await
        .unwrap();
    assert_eq!(accepted.job.metadata["revision"], 2);
    assert_eq!(
        jobs.get_step(&step.id).await.unwrap().unwrap().metadata,
        step.metadata
    );

    // The same read as one digest: every key the step holds, and no other.
    let digest = |metadata: &serde_json::Value| -> Command {
        serde_json::from_value(json!({
            "contract_version": 2,
            "idempotency_key": uuid::Uuid::new_v4(),
            "expected": {"revision": {"present": true, "value": 2}},
            "expected_step": {
                "id": step.id,
                "status": "active",
                "metadata_sha256": StepExpectation::digest(metadata)
            },
            "patch": {"revision": 3}
        }))
        .unwrap()
    };
    let as_read = step.metadata.clone();
    step.metadata["hold"] = json!("recorded since");
    jobs.update_step(&step).await.unwrap();
    assert!(matches!(
        jobs.conditional_job_metadata_at(&job.id, &digest(&as_read), None, &stamp)
            .await,
        Err(JobsError::JobChanged { .. })
    ));
    let accepted = jobs
        .conditional_job_metadata_at(&job.id, &digest(&step.metadata), None, &stamp)
        .await
        .unwrap();
    assert_eq!(accepted.job.metadata["revision"], 3);
}

/// A step read that names neither a key nor a digest judges nothing, and a
/// digest that is not one would refuse every write; both are refused.
#[test]
fn a_step_read_judges_something() {
    let command = |step: serde_json::Value| -> Command {
        let mut step = step;
        step["id"] = json!(uuid::Uuid::new_v4());
        step["status"] = json!("active");
        let mut command = serde_json::to_value(revision(1)).unwrap();
        command["expected_step"] = step;
        serde_json::from_value(command).unwrap()
    };
    let digest = StepExpectation::digest(&json!({"hold": "x"}));
    assert!(
        command(json!({"metadata_sha256": digest}))
            .validate()
            .is_ok()
    );
    for refused in [
        json!({}),
        json!({"metadata": {}}),
        json!({"metadata_sha256": ""}),
        json!({"metadata_sha256": digest.to_uppercase()}),
        json!({"metadata_sha256": &digest[1..]}),
    ] {
        assert!(command(refused.clone()).validate().is_err(), "{refused}");
    }
}

#[tokio::test]
async fn memory_guards_a_job_write_with_a_step_read() {
    step_expectation_contract(&boss_jobs::InMemoryJobs::new()).await;
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn postgres_guards_a_job_write_with_a_step_read() {
    let db = boss_testing::TestDb::new().await;
    step_expectation_contract(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}

async fn marker_budget_contract(jobs: &dyn JobsRepository) {
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into()));
    let mut job = Job::new(
        "user-feedback",
        Subject::new("custom", "fixture"),
        "Conditional event budget",
        "agent-test",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = json!({"revision": 1});
    jobs.create_job(&job).await.unwrap();
    let original = jobs.get_job(&job.id).await.unwrap().unwrap();

    // The post-state is below even the growth budget. The receipt also
    // carries the command, so only the marker exceeds the hard bound.
    let oversized = revision(BOUND / 2);
    let (_, [state, marker]) =
        recorded_pair(&stamp, &oversized, oversized.apply(&original).unwrap()).unwrap();
    let marker_bytes = boss_events::outbox::encoded_len(&marker).unwrap();
    assert!(boss_events::outbox::encoded_len(&state).unwrap() < BUDGET);
    assert!(marker_bytes > BOUND);
    let result = jobs
        .conditional_job_metadata_decision_at(&job.id, &oversized, None, &stamp)
        .await;
    assert!(
        matches!(
            result.as_ref(),
            Err(JobsError::OverBudget(refusal))
                if refusal.packet == job.id.to_string()
                    && refusal.kind == EVENT
                    && refusal.over_bound
                    && refusal.event_bytes == marker_bytes
        ),
        "only the marker should have a typed budget refusal, got {:?}",
        result.err()
    );
    assert_eq!(jobs.get_job(&job.id).await.unwrap().unwrap(), original);
    assert!(
        jobs.conditional_job_metadata_receipts(&job.id)
            .await
            .unwrap()
            .is_empty()
    );

    // A marker above the growth budget still lands when it fits the outbox.
    let accepted = revision(BOUND * 2 / 5);
    let (_, [_, marker]) =
        recorded_pair(&stamp, &accepted, accepted.apply(&original).unwrap()).unwrap();
    let marker_bytes = boss_events::outbox::encoded_len(&marker).unwrap();
    assert!((BUDGET..=BOUND).contains(&marker_bytes));
    let result = jobs
        .conditional_job_metadata_decision_at(&job.id, &accepted, None, &stamp)
        .await
        .unwrap();
    assert!(result.applied);
    let replay = jobs
        .conditional_job_metadata_decision_at(&job.id, &accepted, None, &stamp)
        .await
        .unwrap();
    assert!(!replay.applied);
    assert_eq!(result.receipt, replay.receipt);
    assert_eq!(
        jobs.conditional_job_metadata_receipts(&job.id)
            .await
            .unwrap(),
        vec![result.receipt]
    );
}

#[tokio::test]
async fn memory_enforces_the_conditional_marker_bound() {
    let jobs = boss_jobs::InMemoryJobs::new();
    marker_budget_contract(&jobs).await;
    let events = jobs
        .recorded_events()
        .iter()
        .filter(|event| matches!(event.kind.as_str(), boss_jobs::events::JOB_UPDATED | EVENT))
        .count();
    assert_eq!(events, 2, "only the accepted write may record its pair");
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn postgres_enforces_the_conditional_marker_bound() {
    let db = boss_testing::TestDb::new().await;
    let jobs = boss_jobs::PgJobs::new(db.pool.clone());
    marker_budget_contract(&jobs).await;
    let events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind IN ($1, $2)")
            .bind(boss_jobs::events::JOB_UPDATED)
            .bind(EVENT)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(events, 2, "only the accepted write may stage its pair");
}
