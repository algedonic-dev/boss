//! A log written while a packet's priority was a WORD rebuilds exactly
//! now that every read serves the number (backlog 9ca42fe5, design
//! 67f17da0 D5/D6, 2026-12-13).
//!
//! WHY. The log is immutable: its `jobs.job.created` and
//! `jobs.job.updated` rows spell `"urgent"`, and a close over the event
//! bound records a sha256 taken over a row that spelt it too. Serving
//! the number changes what `serde_json::to_value(&job)` answers, so a
//! replay that compared or hashed what it serves TODAY would lose every
//! one of them. The payloads here are built as the log holds them, words
//! typed by hand and the digest taken by this file over those bytes,
//! never by the code under test.
//!
//! The same log also carries a packet that moved ACROSS the change: an
//! event with the word, then one with the number. A log is read whole,
//! so both spellings have to rebuild in one pass.

use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_jobs::port::JobsRepository;
use boss_jobs::{PgJobs, rebuild_jobs_and_steps};
use boss_testing::TestDb;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

/// The four words the log holds, and the number each migrated to (D6).
const RECORDED: [(&str, u16); 4] = [
    ("emergency", 900),
    ("urgent", 800),
    ("standard", 200),
    ("scheduled", 100),
];

fn at(second: u32) -> DateTime<Utc> {
    day()
        .and_hms_opt(9, 0, second)
        .expect("an instant")
        .and_utc()
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 18).expect("a date")
}

/// A packet's row as the log recorded it: every field as it serialises,
/// with the priority spelt `priority`.
fn recorded(job: &Job, priority: Value) -> Value {
    let mut row = serde_json::to_value(job).expect("a job serialises");
    row["priority"] = priority;
    row
}

async fn log(db: &TestDb, kind: &str, when: DateTime<Utc>, mut payload: Value) {
    payload["_actor"] = json!("agent-test");
    sqlx::query(
        "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
         VALUES ($1, $2, 'jobs', $3, $4)",
    )
    .bind(Uuid::new_v4())
    .bind(kind)
    .bind(when)
    .bind(payload)
    .execute(&db.pool)
    .await
    .expect("the log takes the recorded event");
}

fn packet(n: u128) -> Job {
    let mut job = Job::new(
        "keg-return",
        Subject::new("account", "acct-1"),
        format!("recorded packet {n}"),
        "emp-1",
        Priority::Standard,
        day(),
    );
    job.id = JobId::from_uuid(Uuid::from_u128(0x9ca4_2fe5_0000 + n));
    job.status = JobStatus::Open;
    job.opened_at = Some(at(0));
    job.metadata = json!({"kept": "evidence"});
    job
}

#[tokio::test(flavor = "multi_thread")]
async fn a_log_of_recorded_words_rebuilds_every_row_and_every_digest() {
    let db = TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());

    // One packet per word: opened under it, then closed over the bound
    // on a digest of the row that spelt it.
    for (n, (word, _)) in (1_u128..).zip(RECORDED) {
        let open = packet(n);
        log(&db, "jobs.job.created", at(1), recorded(&open, json!(word))).await;
        let mut closed = open.clone();
        closed.status = JobStatus::Closed;
        closed.closed_on = Some(day());
        closed.metadata = json!({"kept": "evidence", "outcome": "completed"});
        let row = serde_json::to_vec(&recorded(&closed, json!(word))).expect("bytes");
        let close = json!({
            "id": closed.id, "status": "closed", "closed_on": day(),
            "merged": {"outcome": "completed"},
            "row_sha256": boss_core::evidence::sha256_hex(&row), "row_bytes": row.len(),
            "whole_row_event_bytes": 983_041, "bound": 983_040,
        });
        log(&db, "jobs.job.closed_over_bound", at(2), close).await;
    }
    // A packet whose log crosses the change: the word, then the number.
    let across = packet(9);
    log(
        &db,
        "jobs.job.created",
        at(1),
        recorded(&across, json!("standard")),
    )
    .await;
    log(
        &db,
        "jobs.job.updated",
        at(3),
        recorded(&across, json!(800)),
    )
    .await;

    for pass in ["first", "second"] {
        let report = rebuild_jobs_and_steps(&db.pool).await.expect("rebuild");
        assert_eq!(
            report.bounded_closes_unreproduced, 0,
            "{pass}: every recorded digest is reproduced: {report}"
        );
        for (n, (word, number)) in (1_u128..).zip(RECORDED).chain([(9, ("urgent", 800))]) {
            let row = jobs
                .get_job(&packet(n).id)
                .await
                .expect("read")
                .expect("the packet is rebuilt");
            assert_eq!(row.priority.number(), number, "{pass}: {word}");
            assert_eq!(
                serde_json::to_value(&row).expect("serialises")["priority"],
                json!(number),
                "{pass}: a row recorded as {word} is served as its number"
            );
            assert_eq!(row.metadata["kept"], "evidence", "{pass}: {word}");
        }
    }
}
