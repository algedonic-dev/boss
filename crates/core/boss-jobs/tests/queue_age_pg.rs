//! Postgres contract for `queue_age` — the storage half of the
//! queue-age lens (packet 2a0b034e).
//!
//! Two implementations of one rule (the in-memory HTTP test carries
//! the other), so what is pinned here is the SQL's arithmetic and the
//! projection's stamping:
//!
//! 1. **`became_ready_at` is written once, at the write that first
//!    lands the step in `ready`**, whether that write is the INSERT
//!    (born ready at materialization) or an UPDATE (pending → ready
//!    promotion) — and no later write moves it. `updated_at` keeps
//!    being bumped by every write; that divergence is the whole point
//!    of the dedicated column (2a77e5fc: annotating bumped every age).
//! 2. **The fallback is `updated_at`, labelled inexact** — rows that
//!    predate the column (simulated here by nulling the stamp) still
//!    answer, as a lower bound.
//! 3. **Scope reaches the SQL**: an `OwnerIs` caller's lens holds only
//!    their packets — same rule `list_jobs` enforces.

use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_jobs::port::{JobScope, JobsRepository};
use boss_testing::TestDb;
use chrono::{DateTime, NaiveDate, Utc};
use uuid::Uuid;

fn t(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().into()
}

fn packet(id: &str, owner: &str, title: &str) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            title,
            owner,
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 8, 29).unwrap(),
        )
    }
}

fn step(id: &str, job_id: &str, status: StepStatus, title: &str) -> Step {
    Step {
        id: StepId::from_uuid(Uuid::parse_str(id).unwrap()),
        spec_slug: Some(title.to_lowercase().replace(' ', "-")),
        status,
        metadata: serde_json::json!({}),
        ..Step::new(
            JobId::from_uuid(Uuid::parse_str(job_id).unwrap()),
            "generic",
            title,
            0,
        )
    }
}

const JOB_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const JOB_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";
const STEP_PROMOTED: &str = "11111111-0000-4000-8000-000000000001";
const STEP_BORN_READY: &str = "22222222-0000-4000-8000-000000000002";
const STEP_THEIRS: &str = "33333333-0000-4000-8000-000000000003";

#[tokio::test(flavor = "multi_thread")]
async fn the_stamp_is_written_once_and_survives_annotation_and_claim() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());

    repo.create_job_at(
        &packet(JOB_A, "emp-david", "packet a"),
        t("2026-08-29T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();

    // Born pending; promoted; annotated; claimed. Three later writes,
    // none of which may move the stamp.
    repo.add_step_at(
        &step(STEP_PROMOTED, JOB_A, StepStatus::Pending, "triage"),
        t("2026-08-29T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();
    let promoted = step(STEP_PROMOTED, JOB_A, StepStatus::Ready, "triage");
    repo.update_step_at(&promoted, t("2026-08-30T10:00:00Z"), &[])
        .await
        .unwrap();
    let mut annotated = promoted.clone();
    annotated.metadata = serde_json::json!({"note": "bump"});
    repo.update_step_at(&annotated, t("2026-09-01T18:00:00Z"), &[])
        .await
        .unwrap();
    repo.claim_step_at(
        &StepId::from_uuid(Uuid::parse_str(STEP_PROMOTED).unwrap()),
        "claude@algedonic.dev",
        &boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::automation("test"),
        )
        .with_timestamp(t("2026-09-02T08:00:00Z")),
        &[],
    )
    .await
    .unwrap();

    let rows = repo.queue_age(&JobScope::All).await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(
        row.since,
        t("2026-08-30T10:00:00Z"),
        "the promotion instant"
    );
    assert!(row.exact);
    assert_eq!(row.status, StepStatus::Active, "claimed, still outstanding");
    assert_eq!(row.assignee_id.as_deref(), Some("claude@algedonic.dev"));
    assert_eq!(row.job_kind, "backlog-item");
    assert_eq!(row.job_title, "packet a");

    // Meanwhile updated_at DID move — the divergence the column exists
    // for. Without the stamp this obligation would look 3 days younger.
    let updated_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT updated_at FROM steps WHERE id = $1")
            .bind(Uuid::parse_str(STEP_PROMOTED).unwrap())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(updated_at, t("2026-09-02T08:00:00Z"));
}

#[tokio::test(flavor = "multi_thread")]
async fn born_ready_stamps_at_insert_and_legacy_rows_fall_back_labelled() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());

    repo.create_job_at(
        &packet(JOB_A, "emp-david", "packet a"),
        t("2026-08-29T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();
    repo.add_step_at(
        &step(STEP_BORN_READY, JOB_A, StepStatus::Ready, "filed"),
        t("2026-08-29T09:30:00Z"),
        &[],
    )
    .await
    .unwrap();

    let rows = repo.queue_age(&JobScope::All).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].since, t("2026-08-29T09:30:00Z"));
    assert!(rows[0].exact, "materialized ready IS the ready flip");

    // A row from before the column existed: stamp NULL, only
    // updated_at to go on. The lens answers — lower bound, labelled.
    sqlx::query("UPDATE steps SET became_ready_at = NULL, updated_at = $2 WHERE id = $1")
        .bind(Uuid::parse_str(STEP_BORN_READY).unwrap())
        .bind(t("2026-08-31T00:00:00Z"))
        .execute(&db.pool)
        .await
        .unwrap();
    let rows = repo.queue_age(&JobScope::All).await.unwrap();
    assert_eq!(rows[0].since, t("2026-08-31T00:00:00Z"));
    assert!(!rows[0].exact, "a lower bound must say it is one");
}

#[tokio::test(flavor = "multi_thread")]
async fn scope_reaches_the_sql() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());

    repo.create_job_at(
        &packet(JOB_A, "emp-david", "mine"),
        t("2026-08-29T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();
    repo.create_job_at(
        &packet(JOB_B, "emp-other", "theirs"),
        t("2026-08-29T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();
    repo.add_step_at(
        &step(STEP_BORN_READY, JOB_A, StepStatus::Ready, "mine"),
        t("2026-08-30T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();
    repo.add_step_at(
        &step(STEP_THEIRS, JOB_B, StepStatus::Ready, "theirs"),
        t("2026-08-30T09:00:00Z"),
        &[],
    )
    .await
    .unwrap();

    let all = repo.queue_age(&JobScope::All).await.unwrap();
    assert_eq!(all.len(), 2);

    let mine = repo
        .queue_age(&JobScope::OwnerIs("emp-david".into()))
        .await
        .unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].job_title, "mine");

    let none = repo.queue_age(&JobScope::None).await.unwrap();
    assert!(none.is_empty());
}

/// Pages a plan touched; Postgres counts a child's into its parent's.
fn pages(plan: &serde_json::Value) -> i64 {
    ["Shared Hit Blocks", "Shared Read Blocks"]
        .iter()
        .map(|key| plan[key].as_i64().unwrap_or(0))
        .sum()
}

/// The read costs the same however often a connection has asked it
/// (backlog aad6c5db). Postgres plans a prepared statement for its values
/// five times and may then keep one plan that knows none of them. While
/// this statement carried three `$n IS NULL OR …` conditions for the
/// caller's scope, that plan expected one packet and joined by a loop for
/// each open one: twelve live reads took either 0.4 s or 8.4 to 10.6 s.
#[tokio::test]
async fn a_plan_that_knows_no_values_reads_no_more_pages() {
    let db = TestDb::new().await;
    // 1,000 open packets among 30,000, one outstanding step each, the
    // proportions of the live tables at a tenth of their size.
    sqlx::raw_sql(
        r#"INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status,
                          priority, priority_number, opened_on, created_at)
         SELECT md5('packet-' || i)::uuid, 'task',
                CASE WHEN i % 60 = 0 THEN 'account' ELSE 'custom' END, i::text, 'fixture',
                'owner-' || i % 12, CASE WHEN i % 30 = 0 THEN 'open' ELSE 'closed' END,
                'standard', 200, DATE '2026-12-27', TIMESTAMPTZ '2026-12-27 00:00:00Z'
         FROM generate_series(1, 30000) AS i;
         INSERT INTO steps (id, job_id, title, status, sort_order)
         SELECT md5('step-' || i || '-' || n)::uuid, md5('packet-' || i)::uuid, 'fixture',
                CASE WHEN i % 30 = 0 AND n = 2 THEN 'ready' ELSE 'completed' END, n
         FROM generate_series(1, 30000) AS i, generate_series(1, 4) AS n;
         ANALYZE jobs; ANALYZE steps;"#,
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let some = vec!["owner-0".to_string(), "owner-6".to_string()];
    for (scope, want, args) in [
        (JobScope::All, 1000, "NULL, NULL, NULL"),
        (
            JobScope::OwnerIs("owner-0".into()),
            500,
            "'owner-0', NULL, NULL",
        ),
        (
            JobScope::OwnerIn(some),
            1000,
            "NULL, ARRAY['owner-0', 'owner-6'], NULL",
        ),
        // 60 is an account; 90 is a packet about something else that
        // happens to carry an account's id, and stays out.
        (
            JobScope::AccountIn(vec!["60".into(), "90".into()]),
            1,
            "NULL, NULL, ARRAY['60', '90']",
        ),
    ] {
        // A fresh connection has prepared nothing yet.
        let one = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*db.pool.connect_options()).clone())
            .await
            .unwrap();
        let rows = boss_jobs::PgJobs::new(one.clone())
            .queue_age(&scope)
            .await
            .unwrap();
        assert_eq!(rows.len(), want, "{scope:?}");
        let name: String = sqlx::query_scalar(
            "SELECT name FROM pg_prepared_statements WHERE statement LIKE '%became_ready_at%'",
        )
        .fetch_one(&one)
        .await
        .unwrap();
        let mut read = Vec::new();
        for mode in ["force_custom_plan", "force_generic_plan"] {
            sqlx::raw_sql(&format!("SET plan_cache_mode = {mode}"))
                .execute(&one)
                .await
                .unwrap();
            let plan: serde_json::Value = sqlx::query_scalar(&format!(
                "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) EXECUTE \"{name}\"({args})"
            ))
            .fetch_one(&one)
            .await
            .unwrap();
            eprintln!("queue_age {scope:?} {mode}: {plan}");
            read.push(pages(&plan[0]["Plan"]));
        }
        assert!(
            read[1] <= read[0] * 3 / 2,
            "{scope:?}: {} pages when the values are known, {} when they are not",
            read[0],
            read[1]
        );
    }
}
