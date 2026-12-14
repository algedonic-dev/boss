use boss_jobs::JobsRepository;

pub fn delivery_job(kind: &str, metadata: serde_json::Value) -> boss_core::job::Job {
    use boss_core::job::{Job, JobStatus, Priority, Subject};

    let mut job = Job::new(
        kind,
        Subject::new("custom", "delivery-lookup-fixture"),
        "Delivery lookup fixture",
        "emp-bootstrap-admin",
        Priority::Standard,
        chrono::Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = metadata;
    job
}

pub async fn admit_delivery_fixture(
    jobs: &impl JobsRepository,
    job: &boss_core::job::Job,
) -> uuid::Uuid {
    let now = chrono::Utc::now();
    let birth_id = uuid::Uuid::new_v4();
    let birth = boss_core::event::Event {
        id: birth_id,
        timestamp: now,
        source: "jobs".into(),
        kind: boss_jobs::events::JOB_CREATED.into(),
        payload: serde_json::to_value(job).unwrap(),
    };
    jobs.create_job_at(job, now, &[birth])
        .await
        .expect("fixture admission");
    birth_id
}
