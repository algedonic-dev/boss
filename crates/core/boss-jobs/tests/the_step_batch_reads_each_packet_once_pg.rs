#![cfg(feature = "postgres")]

use boss_core::job::{Job, JobId, Priority, Step, Subject};
use boss_jobs::{InMemoryJobs, JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::NaiveDate;
use uuid::Uuid;

async fn seed(repo: &impl JobsRepository) -> (Vec<JobId>, Vec<Step>) {
    let mut ids = Vec::new();
    let mut expected = Vec::new();
    for n in [2, 1, 3] {
        let job = Job {
            id: JobId::from_uuid(Uuid::from_u128(n)),
            ..Job::new(
                "ship-a-change",
                Subject::new("custom", "batch"),
                "car",
                "emp-1",
                Priority::Standard,
                NaiveDate::from_ymd_opt(2026, 10, 23).unwrap(),
            )
        };
        repo.create_job_at(&job, chrono::Utc::now(), &[])
            .await
            .unwrap();
        ids.push(job.id);
        for order in [7, 1, 4] {
            let mut step = Step::new(job.id, "task", format!("step {order}"), order);
            step.spec_slug = Some(format!("step-{order}"));
            step.metadata = serde_json::json!({"original": n, "order": order});
            repo.add_step_at(&step, chrono::Utc::now(), &[])
                .await
                .unwrap();
            expected.push(step);
        }
    }
    ids.push(ids[0]);
    ids.push(JobId::from_uuid(Uuid::from_u128(99)));
    expected.sort_by_key(|s| (*s.job_id.inner().as_uuid(), s.sort_order));
    (ids, expected)
}

#[tokio::test]
async fn default_batch_preserves_all_rows_and_order_without_duplicate_jobs() {
    let repo = InMemoryJobs::new();
    let (ids, expected) = seed(&repo).await;
    assert_eq!(repo.list_steps_for_jobs(&ids).await.unwrap(), expected);
    assert!(repo.list_steps_for_jobs(&[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn postgres_batch_is_one_statement_and_preserves_the_port_rows() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (ids, expected) = seed(&repo).await;
    // An initplan in a test-owned view records one evaluation per SELECT,
    // independently of row count. A per-job loop reads it three times.
    sqlx::raw_sql("CREATE SEQUENCE step_read_statements; ALTER TABLE steps RENAME TO batch_steps; CREATE VIEW steps AS SELECT batch_steps.*, xmin FROM batch_steps WHERE (SELECT nextval('step_read_statements')) > 0")
        .execute(&db.pool).await.unwrap();
    assert_eq!(repo.list_steps_for_jobs(&ids).await.unwrap(), expected);
    let count: i64 = sqlx::query_scalar("SELECT last_value FROM step_read_statements")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        count, 1,
        "all car steps must be read in one statement, not one per car"
    );
    assert!(repo.list_steps_for_jobs(&[]).await.unwrap().is_empty());
    // Storage failure is an error, never an empty car-step population.
    sqlx::raw_sql("DROP VIEW steps")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(repo.list_steps_for_jobs(&ids).await.is_err());
}

#[tokio::test]
async fn postgres_batch_reads_a_full_backlog_without_a_disk_sort() {
    let db = TestDb::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            (*db.pool.connect_options())
                .clone()
                .options([("work_mem", "4MB")]),
        )
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, opened_on)
           SELECT md5(g::text)::uuid, 'ship-a-change', 'custom', g::text, 'car', 'emp-1', 'open',
                  'standard', DATE '2026-10-23' FROM generate_series(1, 1800) g;
         INSERT INTO steps (id, job_id, kind, title, sort_order, metadata)
           SELECT md5(j.id::text || n::text)::uuid, j.id, 'task', 'step', n / 2,
                  jsonb_build_object('procedure', (
                      SELECT string_agg(md5(j.id::text || n::text || k::text), '')
                      FROM generate_series(1, 45) k))
           FROM jobs j CROSS JOIN generate_series(0, 9) n;
         ANALYZE steps;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM jobs ORDER BY id DESC")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(ids.len(), 1800);
    let ids: Vec<JobId> = ids.into_iter().map(JobId::from_uuid).collect();
    let temp_bytes = "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()";
    let before: i64 = sqlx::query_scalar(temp_bytes)
        .fetch_one(&pool)
        .await
        .unwrap();

    let repo = PgJobs::new(pool.clone());
    let start = std::time::Instant::now();
    let got = repo.list_steps_for_jobs(&ids).await.unwrap();
    let elapsed = start.elapsed();
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(&pool)
        .await
        .unwrap();
    let after: i64 = sqlx::query_scalar(temp_bytes)
        .fetch_one(&pool)
        .await
        .unwrap();
    eprintln!(
        "1800 packets: {elapsed:?}, {} temporary bytes",
        after - before
    );

    let expected: Vec<(Uuid, i32, Uuid)> =
        sqlx::query_as("SELECT job_id, sort_order, id FROM steps ORDER BY job_id, sort_order, id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let order: Vec<_> = got
        .iter()
        .map(|step| {
            (
                *step.job_id.inner().as_uuid(),
                step.sort_order,
                *step.id.inner().as_uuid(),
            )
        })
        .collect();
    assert_eq!(order.len(), 18_000);
    assert_eq!(order, expected);
    assert_eq!(after - before, 0, "the batch spilled to disk");
}

#[tokio::test]
async fn postgres_batch_names_the_packet_and_step_when_a_row_is_unreadable() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (ids, steps) = seed(&repo).await;
    let bad = &steps[0];
    sqlx::raw_sql(
        "ALTER TABLE steps DROP CONSTRAINT steps_status_check;
         ALTER TABLE steps ALTER COLUMN title DROP NOT NULL",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    for (mutation, reason) in [
        ("UPDATE steps SET status = 'bogus' WHERE id = $1", "bogus"),
        (
            "UPDATE steps SET status = 'pending', title = NULL WHERE id = $1",
            "title",
        ),
    ] {
        sqlx::query(mutation)
            .bind(*bad.id.inner().as_uuid())
            .execute(&db.pool)
            .await
            .unwrap();
        let error = repo
            .list_steps_for_jobs(&ids)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(reason), "{error}");
        assert!(error.contains(&bad.job_id.to_string()), "{error}");
        assert!(error.contains(&bad.id.to_string()), "{error}");
    }
}
