//! A packet is created whole or not at all — the Postgres half
//! (backlog f2ba226e).
//!
//! Measured 2026-09-16 02:32Z on pr-train 06e5610f: the job row
//! committed at :14.872, steps 1–9 each in their own transaction
//! over the next thirty seconds (the database was slow that night —
//! five sqlx "slow statement" warnings in one second at 03:01), and
//! the tenth step — `cancelled`, the terminal — was never written.
//! The client's request had timed out, axum dropped the handler
//! mid-loop, and nothing logged: not the per-step warn (0 in three
//! hours of log), not an error. The train held the track for ninety
//! minutes with no terminal to cancel it with.
//!
//! The port now takes the steps WITH the job —
//! `create_job_with_steps_at` — and the adapter commits the job row,
//! every step row and every STEP_CREATED outbox event once. These
//! tests pin the two halves of "or not at all" against the real
//! adapter: a step insert that FAILS leaves no job, no steps and no
//! events; and a request DROPPED mid-write (the 06e5610f shape: the
//! future cancelled while a statement waits on the database) leaves
//! the same nothing.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::port::JobsError;
use boss_jobs::{Admission, JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::NaiveDate;
use uuid::Uuid;

fn job(id: &str) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "user-feedback",
            Subject::new("custom", "/ux/jobs"),
            "whole or nothing",
            "emp-1",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 16).unwrap(),
        )
    }
}

/// A stamp at Postgres precision (microseconds), so a row's
/// `created_at` reads back equal to the instant that was bound.
fn stamp() -> EventStamp {
    use chrono::SubsecRound;
    let s = EventStamp::new("jobs", ActorId::Automation("test".into()));
    let at = s.timestamp.trunc_subsecs(6);
    s.with_timestamp(at)
}

/// `n` steps of the job, the first one ready — the materialized shape.
fn steps_of(j: &Job, n: usize) -> Vec<Step> {
    (0..n)
        .map(|i| {
            let mut s = Step::new(j.id, "task", format!("step {i}"), i as i32);
            s.spec_slug = Some(format!("s{i}"));
            if i == 0 {
                s.status = StepStatus::Ready;
            }
            s
        })
        .collect()
}

fn events_for(
    stamp: &EventStamp,
    j: &Job,
    steps: &[Step],
) -> (Vec<boss_core::event::Event>, Vec<boss_core::event::Event>) {
    let job_events = vec![stamp.event(JOB_CREATED, serde_json::to_value(j).unwrap())];
    let step_events = steps
        .iter()
        .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
        .collect();
    (job_events, step_events)
}

async fn counts(pool: &sqlx::PgPool, job: &JobId) -> (i64, i64, i64) {
    let jid = *job.inner().as_uuid();
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs WHERE id = $1")
        .bind(jid)
        .fetch_one(pool)
        .await
        .unwrap();
    let steps: i64 = sqlx::query_scalar("SELECT count(*) FROM steps WHERE job_id = $1")
        .bind(jid)
        .fetch_one(pool)
        .await
        .unwrap();
    // Every event about this job names it: JOB_CREATED carries `id`,
    // STEP_CREATED carries `job_id`.
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox \
          WHERE payload->>'id' = $1 OR payload->>'job_id' = $1",
    )
    .bind(jid.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    (jobs, steps, events)
}

/// The whole graph lands in one commit, and the log holds one
/// STEP_CREATED per step — what the rebuilder reproduces the rows
/// from. Every row shares the one admission instant.
#[tokio::test(flavor = "multi_thread")]
async fn the_job_and_every_step_and_every_event_commit_together() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let j = job("00000000-0000-0000-0000-00000000a001");
    let steps = steps_of(&j, 10);
    let stamp = stamp();
    let (job_events, step_events) = events_for(&stamp, &j, &steps);

    let admission = repo
        .create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
        .await
        .expect("a whole packet is admitted");
    assert_eq!(admission, Admission::Admitted);

    assert_eq!(counts(&db.pool, &j.id).await, (1, 10, 11));
    let created: Vec<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT created_at FROM steps WHERE job_id = $1 \
          UNION ALL SELECT created_at FROM jobs WHERE id = $1",
    )
    .bind(*j.id.inner().as_uuid())
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(created.len(), 11);
    assert!(
        created.iter().all(|t| *t == stamp.timestamp),
        "one transaction, one instant: every row's created_at is the stamp's"
    );
    let listed = repo.list_steps(&j.id).await.unwrap();
    assert_eq!(listed.len(), 10);
    assert_eq!(listed[0].status, StepStatus::Ready, "born ready survives");
}

/// The 06e5610f shape with the failure made loud: the Nth step
/// cannot be written (here: its `job_id` names a job that does not
/// exist, a foreign-key refusal). Before, the job row and steps
/// 1..N-1 were already committed and the handler answered 201; now
/// the call errs and NOTHING exists — no job, no steps, no events.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_cannot_be_written_leaves_no_job_no_steps_no_events() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let j = job("00000000-0000-0000-0000-00000000a002");
    let mut steps = steps_of(&j, 10);
    steps[9].job_id =
        JobId::from_uuid(Uuid::parse_str("00000000-0000-0000-0000-00000000dead").unwrap());
    let stamp = stamp();
    let (job_events, step_events) = events_for(&stamp, &j, &steps);

    let err = repo
        .create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
        .await
        .expect_err("the tenth step's insert is refused");
    assert!(matches!(err, JobsError::Storage(_)), "{err}");

    assert_eq!(
        counts(&db.pool, &j.id).await,
        (0, 0, 0),
        "a refused step must take the job, the other steps and every event with it"
    );
}

/// The 06e5610f shape itself: the request is DROPPED while a step
/// insert waits on the database. Another connection holds an
/// uncommitted row under the fifth step's id, so that INSERT blocks
/// on the unique index; a timeout drops the create future mid-
/// transaction, exactly as axum drops a handler whose client went
/// away. A dropped transaction never commits, so the job, the four
/// steps already written and their events all vanish — the residue
/// class this packet was filed on cannot occur.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_dropped_mid_write_leaves_nothing() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());

    // A committed job for the blocker's step to reference (FK).
    let other = job("00000000-0000-0000-0000-00000000a0ff");
    repo.create_job(&other).await.unwrap();

    let j = job("00000000-0000-0000-0000-00000000a003");
    let steps = steps_of(&j, 10);
    let stamp = stamp();
    let (job_events, step_events) = events_for(&stamp, &j, &steps);

    // The blocker: an uncommitted row under step 5's id.
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO steps (id, job_id, title) VALUES ($1, $2, 'blocker')")
        .bind(*steps[4].id.inner().as_uuid())
        .bind(*other.id.inner().as_uuid())
        .execute(&mut *blocker)
        .await
        .unwrap();

    let dropped = tokio::time::timeout(
        std::time::Duration::from_millis(750),
        repo.create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events),
    )
    .await;
    assert!(
        dropped.is_err(),
        "the create must still be waiting on step 5 when the timeout drops it"
    );

    // Release the lock the way the client's departure never would
    // have: the blocked statement is free to proceed — on a
    // connection whose transaction nothing will ever commit.
    blocker.rollback().await.unwrap();

    assert_eq!(
        counts(&db.pool, &j.id).await,
        (0, 0, 0),
        "a dropped request leaves no job, no partial graph and no events"
    );
    // The blocker's own row went with its rollback; the other job is
    // untouched.
    assert_eq!(counts(&db.pool, &other.id).await, (1, 0, 0));
}

/// The caller contract is one STEP_CREATED per step, index-aligned;
/// a mismatch is refused BEFORE anything is written rather than
/// zipped short (which would silently record fewer events than rows
/// — the rebuilder would then reproduce fewer steps than the live
/// projection holds).
#[tokio::test(flavor = "multi_thread")]
async fn a_step_without_its_event_is_refused_before_any_write() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let j = job("00000000-0000-0000-0000-00000000a004");
    let steps = steps_of(&j, 3);
    let stamp = stamp();
    let (job_events, mut step_events) = events_for(&stamp, &j, &steps);
    step_events.pop();

    let err = repo
        .create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
        .await
        .expect_err("3 steps, 2 events");
    assert!(err.to_string().contains("3 step"), "{err}");
    assert_eq!(counts(&db.pool, &j.id).await, (0, 0, 0));
}

/// A second admission under an id the table already holds writes
/// NOTHING (backlog 9d2af748). Its steps carry fresh ids — the
/// handler materializes them anew on every admission — so the per-row
/// guard the steps had could never fire: the job row decides for the
/// whole graph.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_admission_under_one_id_writes_no_step_and_no_event() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let j = job("00000000-0000-0000-0000-00000000a005");
    let stamp = stamp();

    let steps = steps_of(&j, 10);
    let (job_events, step_events) = events_for(&stamp, &j, &steps);
    let first = repo
        .create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
        .await
        .unwrap();
    assert_eq!(first, Admission::Admitted);
    assert_eq!(counts(&db.pool, &j.id).await, (1, 10, 11));

    let again = steps_of(&j, 10);
    let (job_events, step_events) = events_for(&stamp, &j, &again);
    let second = repo
        .create_job_with_steps_at(&j, &again, stamp.timestamp, &job_events, &step_events)
        .await
        .unwrap();
    assert_eq!(second, Admission::AlreadyAdmitted);
    assert_eq!(
        counts(&db.pool, &j.id).await,
        (1, 10, 11),
        "no second copy of the steps, no event for any of them"
    );
}

/// The race itself, on the real index. Another connection holds an
/// UNCOMMITTED admission of the same id — the other first admission,
/// which read "no packet" at the same moment this one did — so this
/// one's job INSERT waits on the unique index. When the other commits,
/// the INSERT does nothing; the adapter must then write nothing either
/// and say it lost. Before 9d2af748 it went on to insert its ten steps
/// and ten STEP_CREATED events onto the packet the other had admitted.
#[tokio::test(flavor = "multi_thread")]
async fn the_admission_that_loses_the_race_writes_nothing_and_says_so() {
    let db = TestDb::new().await;
    let j = job("00000000-0000-0000-0000-00000000a006");
    let steps = steps_of(&j, 10);
    let stamp = stamp();
    let (job_events, step_events) = events_for(&stamp, &j, &steps);

    // The other admission: its job row, not yet committed.
    let mut winner = db.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, priority, opened_on) \
         VALUES ($1, 'user-feedback', 'custom', '/ux/jobs', 'the other admission', 'emp-1', \
                 'standard', '2026-09-16')",
    )
    .bind(*j.id.inner().as_uuid())
    .execute(&mut *winner)
    .await
    .unwrap();

    let racing = {
        let repo = PgJobs::new(db.pool.clone());
        let j = j.clone();
        tokio::spawn(async move {
            repo.create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
                .await
        })
    };
    // Wait until this admission is actually parked on the other's row —
    // a sleep would pass whether or not the two ever met.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
              WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the racing admission never waited on the other's job row"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    winner.commit().await.unwrap();

    let admission = racing.await.unwrap().expect("the loser errs on nothing");
    assert_eq!(admission, Admission::AlreadyAdmitted);
    assert_eq!(
        counts(&db.pool, &j.id).await,
        (1, 0, 0),
        "the packet is the winner's alone: no step and no event of the loser's"
    );
}

/// The raw-port shape measured in 7d1f0662: no translation or HTTP
/// handler runs between admission and replay. The complete row and graph
/// must mean the same thing on both sides of the actual outbox/audit path.
async fn assert_raw_admission_replays(opened_at: Option<chrono::DateTime<chrono::Utc>>) {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut j = job("00000000-0000-0000-0000-00000000a100");
    j.opened_at = opened_at;
    let steps = steps_of(&j, 2);
    let stamp = stamp().with_timestamp("2026-11-22T12:00:00Z".parse().unwrap());
    let (job_events, step_events) = events_for(&stamp, &j, &steps);
    assert_eq!(
        repo.create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
            .await
            .unwrap(),
        Admission::Admitted
    );
    let before = repo.get_job(&j.id).await.unwrap().unwrap();
    let before_steps = repo.list_steps(&j.id).await.unwrap();
    assert_eq!(counts(&db.pool, &j.id).await, (1, 2, 3));
    let bus: std::sync::Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    let drained = boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
        .await
        .unwrap();
    assert_eq!(drained.delivered, 3);
    for _ in 0..2 {
        boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool)
            .await
            .unwrap();
        let after = repo.get_job(&j.id).await.unwrap().unwrap();
        println!(
            "raw admission opened_at: supplied={opened_at:?}, committed={:?}, replayed={:?}",
            before.opened_at, after.opened_at
        );
        assert_eq!(
            after, before,
            "raw admission and audit replay must be identical"
        );
        assert_eq!(repo.list_steps(&j.id).await.unwrap(), before_steps);
    }
}

#[tokio::test]
async fn a_raw_admission_without_an_instant_does_not_change_under_replay() {
    assert_raw_admission_replays(None).await;
}

#[tokio::test]
async fn a_raw_admission_keeps_its_explicit_instant_through_replay() {
    assert_raw_admission_replays(Some("2026-11-22T11:59:55Z".parse().unwrap())).await;
}

#[tokio::test]
async fn a_legacy_unknown_instant_is_not_invented_by_a_duplicate_admission() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let j = job("00000000-0000-0000-0000-00000000a101");
    // A pre-column row without a create fact is genuinely unknown. Plant
    // that historical shape directly; a new-admission rule must not rewrite it.
    sqlx::query("INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, opened_on) VALUES ($1,$2,'custom','/ux/jobs',$3,$4,'open','standard',$5)")
        .bind(*j.id.inner().as_uuid()).bind(&j.kind).bind(&j.title).bind(&j.owner_id).bind(j.opened_on)
        .execute(&db.pool).await.unwrap();
    let before = repo.get_job(&j.id).await.unwrap().unwrap();
    assert_eq!(before.opened_at, None);
    let steps = steps_of(&j, 2);
    let stamp = stamp();
    let (job_events, step_events) = events_for(&stamp, &j, &steps);
    assert_eq!(
        repo.create_job_with_steps_at(&j, &steps, stamp.timestamp, &job_events, &step_events)
            .await
            .unwrap(),
        Admission::AlreadyAdmitted
    );
    assert_eq!(repo.get_job(&j.id).await.unwrap().unwrap(), before);
    assert_eq!(counts(&db.pool, &j.id).await, (1, 0, 0));
}

async fn birth_normalization_contract(repo: &dyn JobsRepository) -> usize {
    let now = "2026-11-22T12:00:00Z"
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();
    let explicit = now - chrono::Duration::seconds(5);
    let mut failures = Vec::new();
    for (label, row_at, fact_value, uppercase) in [
        ("null", None, Some(serde_json::Value::Null), false),
        ("absent", None, None, false),
        ("explicit row", Some(explicit), None, false),
        (
            "matching",
            Some(explicit),
            Some(serde_json::json!("2026-11-22T11:59:55+00:00")),
            false,
        ),
        (
            "matching admission",
            None,
            Some(serde_json::json!("2026-11-22T12:00:00+00:00")),
            false,
        ),
        (
            "alternate identity",
            Some(explicit),
            Some(serde_json::json!(explicit)),
            true,
        ),
    ] {
        let mut j = job("00000000-0000-0000-0000-00000000a200");
        j.id = if uppercase {
            JobId::from_uuid(Uuid::from_u128(0xabcdef00_1234_4234_8234_abcdef000006))
        } else {
            JobId::new()
        };
        j.opened_at = row_at;
        let original_job = serde_json::to_value(&j).unwrap();
        let steps = steps_of(&j, 2);
        let stamp = stamp().with_timestamp(now);
        let (mut job_events, step_events) = events_for(&stamp, &j, &steps);
        let missing = fact_value.as_ref().is_none_or(serde_json::Value::is_null);
        let payload = job_events[0].payload.as_object_mut().unwrap();
        if uppercase {
            let alternate = j.id.to_string().to_uppercase();
            assert_ne!(alternate, j.id.to_string());
            payload.insert("id".into(), serde_json::json!(alternate));
        }
        match fact_value {
            Some(value) => {
                payload.insert("opened_at".into(), value);
            }
            None => {
                payload.remove("opened_at");
            }
        }
        payload.insert(
            "normalization_control".into(),
            serde_json::json!({"kept":true}),
        );
        let original_events = serde_json::to_value(&job_events).unwrap();
        let mut expected_birth = job_events[0].clone();
        if missing {
            expected_birth.payload["opened_at"] = serde_json::json!(row_at.unwrap_or(now));
        }
        let marker = stamp.event(
            boss_jobs::events::JOB_UPDATED,
            serde_json::to_value(&j).unwrap(),
        );
        job_events.push(marker.clone());
        assert_eq!(
            repo.create_job_with_steps_at(&j, &steps, now, &job_events, &step_events)
                .await
                .unwrap(),
            Admission::Admitted
        );
        let row = repo.get_job(&j.id).await.unwrap().unwrap();
        if row.opened_at != Some(row_at.unwrap_or(now)) {
            failures.push(format!("{label}: committed {:?}", row.opened_at));
        }
        assert_eq!(
            row.opened_on, j.opened_on,
            "the business date is not the admission clock"
        );
        let birth = repo
            .recorded_event(expected_birth.id)
            .await
            .unwrap()
            .unwrap();
        if serde_json::to_value(&birth).unwrap() != serde_json::to_value(&expected_birth).unwrap() {
            failures.push(format!(
                "{label}: birth fact was not normalized with its row"
            ));
        }
        for event in step_events.iter().chain(std::iter::once(&marker)) {
            let recorded = repo.recorded_event(event.id).await.unwrap().unwrap();
            assert_eq!(
                serde_json::to_value(recorded).unwrap(),
                serde_json::to_value(event).unwrap()
            );
        }
        assert_eq!(serde_json::to_value(&j).unwrap(), original_job);
        assert_eq!(
            serde_json::to_value(&job_events[..1]).unwrap(),
            original_events
        );
        // An existing id decides for the whole graph, including a legacy
        // request whose new birth input is malformed. It records nothing.
        let mut retry = j.clone();
        retry.opened_at = None;
        let malformed = stamp.event(JOB_CREATED, serde_json::Value::Null);
        assert_eq!(
            repo.create_job_with_steps_at(
                &retry,
                &steps,
                now + chrono::Duration::hours(1),
                std::slice::from_ref(&malformed),
                &step_events
            )
            .await
            .unwrap(),
            Admission::AlreadyAdmitted
        );
        assert!(repo.recorded_event(malformed.id).await.unwrap().is_none());
        assert_eq!(repo.get_job(&j.id).await.unwrap().unwrap(), row);
        assert_eq!(
            serde_json::to_value(repo.recorded_event(birth.id).await.unwrap().unwrap()).unwrap(),
            serde_json::to_value(&birth).unwrap()
        );
    }
    assert!(failures.is_empty(), "new birth normalization: {failures:?}");
    6 * 4
}

#[derive(Clone, Copy, Debug)]
enum BirthProblem {
    Contradictory,
    Foreign,
    Invalid,
    Incomplete,
    Divergent,
    Missing,
    Repeated,
}

async fn birth_refusal_contract(repo: &dyn JobsRepository) -> usize {
    let now = "2026-11-22T12:00:00Z"
        .parse::<chrono::DateTime<chrono::Utc>>()
        .unwrap();
    let mut failures = Vec::new();
    for problem in [
        BirthProblem::Contradictory,
        BirthProblem::Foreign,
        BirthProblem::Invalid,
        BirthProblem::Incomplete,
        BirthProblem::Divergent,
        BirthProblem::Missing,
        BirthProblem::Repeated,
    ] {
        let mut j = job("00000000-0000-0000-0000-00000000a201");
        j.id = JobId::new();
        j.opened_at = Some(now);
        let steps = steps_of(&j, 2);
        let stamp = stamp().with_timestamp(now);
        let (mut events, step_events) = events_for(&stamp, &j, &steps);
        match problem {
            BirthProblem::Contradictory => {
                events[0].payload["opened_at"] =
                    serde_json::json!(now - chrono::Duration::seconds(1))
            }
            BirthProblem::Foreign => events[0].payload["id"] = serde_json::json!(JobId::new()),
            BirthProblem::Invalid => {
                events[0].payload["opened_at"] = serde_json::json!("not an instant")
            }
            BirthProblem::Missing => events.clear(),
            BirthProblem::Incomplete => events[0].payload = serde_json::json!({"id": j.id}),
            BirthProblem::Divergent => {
                events[0].payload["title"] = serde_json::json!("another birth")
            }
            BirthProblem::Repeated => {
                events.push(stamp.event(JOB_CREATED, serde_json::to_value(&j).unwrap()))
            }
        }
        match repo
            .create_job_with_steps_at(&j, &steps, now, &events, &step_events)
            .await
        {
            Err(JobsError::Storage(message)) if message.contains("admission birth") => {
                assert!(repo.get_job(&j.id).await.unwrap().is_none());
                assert!(repo.list_steps(&j.id).await.unwrap().is_empty());
                for event in events.iter().chain(&step_events) {
                    assert!(repo.recorded_event(event.id).await.unwrap().is_none());
                }
            }
            outcome => failures.push(format!("{problem:?}: {outcome:?}")),
        }
    }
    assert!(
        failures.is_empty(),
        "invalid new birth facts were not refused before writes: {failures:?}"
    );
    0
}

async fn bare_admission_contract(repo: &dyn JobsRepository) -> usize {
    let j = job("00000000-0000-0000-0000-00000000a202");
    assert_eq!(
        repo.create_job_with_steps_at(&j, &[], stamp().timestamp, &[], &[])
            .await
            .unwrap(),
        Admission::Admitted
    );
    let before = repo.get_job(&j.id).await.unwrap().unwrap();
    assert_eq!(
        before.opened_at, None,
        "the documented bare zero-event fixture contract is unchanged"
    );
    let mut retry = j.clone();
    retry.opened_at = Some(stamp().timestamp);
    assert_eq!(
        repo.create_job_with_steps_at(&retry, &[], stamp().timestamp, &[], &[])
            .await
            .unwrap(),
        Admission::AlreadyAdmitted
    );
    assert_eq!(repo.get_job(&j.id).await.unwrap().unwrap(), before);
    0
}

macro_rules! admission_contract_on_both_adapters {
    ($memory:ident, $postgres:ident, $contract:ident) => {
        #[tokio::test]
        async fn $memory() {
            let repo = boss_jobs::InMemoryJobs::new();
            let expected = $contract(&repo).await;
            assert_eq!(repo.recorded_events().len(), expected);
        }
        #[tokio::test]
        async fn $postgres() {
            let db = TestDb::new().await;
            let repo = PgJobs::new(db.pool.clone());
            let expected = $contract(&repo).await;
            let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
                .fetch_one(&db.pool)
                .await
                .unwrap();
            assert_eq!(recorded, expected as i64);
        }
    };
}

admission_contract_on_both_adapters!(
    a_memory_birth_normalizes_only_its_opening_instant,
    a_postgres_birth_normalizes_only_its_opening_instant,
    birth_normalization_contract
);
admission_contract_on_both_adapters!(
    a_memory_birth_refuses_inconsistent_facts_before_writes,
    a_postgres_birth_refuses_inconsistent_facts_before_writes,
    birth_refusal_contract
);
admission_contract_on_both_adapters!(
    a_memory_bare_fixture_keeps_its_unknown_instant,
    a_postgres_bare_fixture_keeps_its_unknown_instant,
    bare_admission_contract
);

#[tokio::test]
async fn a_bad_birth_is_refused_before_any_postgres_insert() {
    let db = TestDb::new().await;
    // Statement triggers fire even when INSERT...SELECT would insert zero
    // rows: this distinguishes pre-write refusal from a later rollback.
    sqlx::raw_sql("CREATE FUNCTION birth_write_tripwire() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture first write reached'; END $$; CREATE TRIGGER birth_jobs BEFORE INSERT ON jobs FOR EACH STATEMENT EXECUTE FUNCTION birth_write_tripwire(); CREATE TRIGGER birth_subjects BEFORE INSERT ON subjects FOR EACH STATEMENT EXECUTE FUNCTION birth_write_tripwire(); CREATE TRIGGER birth_steps BEFORE INSERT ON steps FOR EACH STATEMENT EXECUTE FUNCTION birth_write_tripwire(); CREATE TRIGGER birth_outbox BEFORE INSERT ON event_outbox FOR EACH STATEMENT EXECUTE FUNCTION birth_write_tripwire();")
        .execute(&db.pool).await.unwrap();
    assert_eq!(
        birth_refusal_contract(&PgJobs::new(db.pool.clone())).await,
        0
    );
}
