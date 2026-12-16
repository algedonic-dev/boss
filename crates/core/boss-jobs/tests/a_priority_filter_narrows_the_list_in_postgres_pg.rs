//! `JobFilter::priority` against Postgres: a listing asked for one
//! priority answers that priority's packets, and its `total` counts
//! the same set.
//!
//! WHY IT EXISTS (backlog 74569e94, design ea906603 Q1, 2026-09-27).
//! The filter field was on the port and the in-memory adapter honoured
//! it, but the Postgres query bound no parameter for it — so a caller
//! asking for `urgent` got every packet back, and no caller had asked
//! yet, which is why nothing had noticed. The top board's `outranks`
//! read is the first caller: measured that morning, 17 of 460 open
//! packets were urgent, and an ignored filter would have drawn all 460
//! as outranking regular order. A filter the store ignores answers
//! instead of erroring; this pins the Postgres adapter to the
//! in-memory one's answer.

use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_jobs::port::{JobFilter, JobsRepository};
use boss_testing::TestDb;
use chrono::NaiveDate;

fn job(title: &str, priority: Priority) -> Job {
    Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "backlog-item".to_string(),
            Subject::new("custom", "s"),
            title.to_string(),
            "emp-a",
            priority,
            NaiveDate::from_ymd_opt(2026, 9, 27).expect("day"),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_priority_filter_narrows_the_list_and_its_total_in_postgres() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    for (title, p) in [
        ("routine", Priority::Standard),
        ("also routine", Priority::Standard),
        ("hurry", Priority::Urgent),
        ("fire", Priority::Emergency),
    ] {
        repo.create_job(&job(title, p)).await.expect("create");
    }

    let urgent = JobFilter {
        status: Some(JobStatus::Open),
        priority: Some(Priority::Urgent),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&urgent, 100, 0).await.expect("list");
    let titles: Vec<&str> = rows.iter().map(|j| j.title.as_str()).collect();
    assert_eq!(titles, ["hurry"], "{rows:?}");
    assert_eq!(total, 1, "the total counts the same set the rows are");

    // No priority asked for is no filter: every open packet.
    let all = JobFilter {
        status: Some(JobStatus::Open),
        ..Default::default()
    };
    let (_, total) = repo.list_jobs(&all, 100, 0).await.expect("list");
    assert_eq!(total, 4);
}

/// `JobFilter::priority_range` against Postgres, on the numbers the
/// four-step rank could not see (backlog 9ca42fe5; review 7014e0c5 of
/// car b1a0a277, note_rank_readers_left). The top board asks for the
/// Critical band's floor..=ceiling, so a 750 is on it beside urgent and
/// emergency, and a 650 (High) and a standard are not; `total` counts
/// the same set. The adapter refuses to WRITE a number between the
/// legacy four until the writers car (readers before writers), so the
/// 750 and the 650 are set on `priority_number` directly in this test's
/// own database, the shape the writers car will store: the column's
/// trigger renumbers only on a change of the word.
#[tokio::test(flavor = "multi_thread")]
async fn a_priority_range_reads_the_number_between_the_words_in_postgres() {
    let db = TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    for (title, p, number) in [
        ("routine", Priority::Standard, None),
        ("critical by number", Priority::Urgent, Some(750_i16)),
        ("high by number", Priority::Standard, Some(650)),
        ("hurry", Priority::Urgent, None),
        ("fire", Priority::Emergency, None),
    ] {
        let j = job(title, p);
        repo.create_job(&j).await.expect("create");
        if let Some(n) = number {
            sqlx::query("UPDATE jobs SET priority_number = $1 WHERE id = $2")
                .bind(n)
                .bind(uuid::Uuid::parse_str(&j.id.to_string()).expect("a job id is a uuid"))
                .execute(&db.pool)
                .await
                .expect("set the number below the door");
        }
    }

    let critical = JobFilter {
        status: Some(JobStatus::Open),
        priority_range: Some((700, 1000)),
        ..Default::default()
    };
    let (rows, total) = repo.list_jobs(&critical, 100, 0).await.expect("list");
    let mut titles: Vec<&str> = rows.iter().map(|j| j.title.as_str()).collect();
    titles.sort_unstable();
    assert_eq!(titles, ["critical by number", "fire", "hurry"], "{rows:?}");
    assert_eq!(total, 3, "the total counts the same set the rows are");
    let read: Vec<u16> = rows
        .iter()
        .filter(|j| j.title == "critical by number")
        .map(|j| j.priority.number())
        .collect();
    assert_eq!(read, [750], "the row reads back its number");
}
