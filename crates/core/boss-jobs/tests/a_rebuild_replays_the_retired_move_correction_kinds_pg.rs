//! A rebuild replays a log that carries the retired move-correction
//! kinds, with no table for them (backlog a9c424ee).
//!
//! The yard-move correction ledger — diagnoses, corrections,
//! withdrawals and admission observations under one recorded move —
//! served the replay scrubber, whose UI was deleted in 7381cde96
//! (2026-11-08). Its routes, code and two projection tables are
//! deleted. Its events are not: three of them are in the live
//! `audit_log` (two `jobs.yard.move.diagnosed`, one
//! `jobs.yard.move.admission-observed`, measured 2026-11-21), and the
//! log is immutable. So the jobs rebuild must still READ a log that
//! carries all four kinds and succeed, rebuilding nothing from them,
//! and the kinds must stay declared so the integrity sweep never sees
//! them as emitted-but-undeclared.

use std::sync::Arc;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::EventStamp;
use boss_jobs::PgJobs;
use boss_jobs::port::JobsRepository;
use boss_jobs::rebuild_jobs_and_steps;
use boss_testing::{RecordingEventBus, TestDb};
use chrono::{NaiveDate, Utc};
use uuid::Uuid;

/// The four kinds the ledger emitted, spelled as the log holds them.
const RETIRED: [&str; 4] = [
    "jobs.yard.move.diagnosed",
    "jobs.yard.move.corrected",
    "jobs.yard.move.withdrawn",
    "jobs.yard.move.admission-observed",
];

#[tokio::test(flavor = "multi_thread")]
async fn a_log_carrying_the_retired_move_correction_kinds_rebuilds_with_no_table_for_them() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());

    for table in ["yard_move_corrections", "yard_move_admission_observations"] {
        let found: Option<String> = sqlx::query_scalar("SELECT to_regclass($1)::text")
            .bind(table)
            .fetch_one(&db.pool)
            .await
            .expect("ask the catalog");
        assert_eq!(found, None, "{table} is dropped by the schema");
    }
    let declared: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_kinds WHERE kind_pattern = ANY($1)")
            .bind(&RETIRED[..])
            .fetch_one(&db.pool)
            .await
            .expect("read the declarations");
    assert_eq!(declared, 4, "every retired kind stays declared");

    // The control: one packet the rebuild must reproduce, so a replay
    // that read nothing could not pass.
    let id = JobId::from_uuid(Uuid::from_u128(0xa9c4_24ee));
    let job = Job {
        id,
        status: JobStatus::Open,
        ..Job::new(
            "keg-return".to_string(),
            Subject::new("account", "acct-1"),
            "t",
            "emp-1",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 21).expect("valid date"),
        )
    };
    let stamp = EventStamp::new("jobs", ActorId::Human("emp-1".into()));
    repo.create_job_at(
        &job,
        Utc::now(),
        &[stamp.event(
            boss_jobs::events::JOB_CREATED,
            serde_json::to_value(&job).expect("serialize"),
        )],
    )
    .await
    .expect("create");
    let bus = RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &(bus as Arc<dyn EventBus>), 200)
        .await
        .expect("relay drain");

    // One event of each retired kind, in the shape the ledger wrote:
    // bound to an original seq, carrying a body nothing reads now.
    for kind in RETIRED {
        sqlx::query(
            "INSERT INTO audit_log (event_id, kind, source, timestamp, payload)
             VALUES (gen_random_uuid(), $1, 'jobs', now(), $2)",
        )
        .bind(kind)
        .bind(serde_json::json!({"original_seq": 13538, "entry": {"kind": kind}}))
        .execute(&db.pool)
        .await
        .expect("write a retired event");
    }

    sqlx::query("DELETE FROM steps")
        .execute(&db.pool)
        .await
        .expect("clear steps");
    sqlx::query("DELETE FROM jobs")
        .execute(&db.pool)
        .await
        .expect("clear jobs");

    let report = rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("a log carrying the retired kinds rebuilds");
    assert_eq!(report.jobs_inserted, 1, "the control packet is rebuilt");
    assert_eq!(
        report.events_skipped, 4,
        "each retired event is read and skipped, not applied: {report:?}"
    );
    assert!(
        repo.get_job(&id).await.expect("read").is_some(),
        "the control packet is back"
    );

    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_log WHERE kind = ANY($1)")
        .bind(&RETIRED[..])
        .fetch_one(&db.pool)
        .await
        .expect("count the retired events");
    assert_eq!(kept, 4, "the log keeps every retired event");
}
