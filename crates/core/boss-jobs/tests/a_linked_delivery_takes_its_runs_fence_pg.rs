//! A LINKED DELIVERY TAKES ITS RUN'S FENCE — the first car of backlog
//! ea0b576b (design a0951d90 Q3, David), which dd49f300's evidence-only
//! issuer waits on (run 3ab0321b, 2026-12-13T23:20Z).
//!
//! The evidence-only acceptance will judge "no delivery" for a run and
//! commit its receipt in ONE transaction. A car or gate-run naming the
//! run under `agent_run` is that delivery. Until this car the write that
//! links one never touched the run's row: admission inserted the packet
//! in a transaction of its own, and an adoption PATCH wrote the link on
//! the car's row only. So an acceptance that had counted no links could
//! commit a receipt while a link committed beside it, and the run would
//! read evidence-only with a car standing on it.
//!
//! Every write that links a packet to a run now takes `FOR SHARE` on the
//! run's row in its own transaction, before it writes. The acceptance
//! takes `FOR UPDATE` on that row (it does not exist yet: the holder
//! below stands in for it, and does exactly what it will do). The locks
//! conflict, so the two writers are ORDERED. A link observed WAITING on
//! the holder is not seen by the holder's count, and lands after it.
//! A write that links nothing never waits.
//!
//! That car fenced admission and the metadata PATCH. Two writers still
//! linked without it (backlog 27de9e96): the whole-row update, which
//! replaces the metadata object, and the conditional metadata command,
//! whose patch may name any key. Both are held to the fence below.

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::agent_runs::EDGE_KEY;
use boss_jobs::conditional_metadata::Command;
use boss_jobs::{JobsError, JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::NaiveDate;
use serde_json::{Map, Value, json};

fn packet(kind: &str, subject: &str, metadata: Value) -> Job {
    Job {
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", subject),
            "A packet beside a run's fence",
            "automation:filer",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        )
    }
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("test".into()))
}

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

/// A run, admitted and committed.
async fn run(repo: &PgJobs, subject: &str) -> JobId {
    let run = packet("agent-run", subject, json!({ "profile": "builder" }));
    repo.create_job(&run).await.expect("admit the run");
    run.id
}

/// The acceptance's half of the fence, as it will take it: the run's
/// row `FOR UPDATE`, held open. Returns the holder's backend pid.
async fn hold_the_run(
    db: &TestDb,
    run: &JobId,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut hold = db.pool.begin().await.expect("hold tx");
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *hold)
        .await
        .expect("holder backend");
    sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(*run.inner().as_uuid())
        .execute(&mut *hold)
        .await
        .expect("lock the run's row");
    (hold, holder)
}

/// The packets that name `run` as their run, read on `conn`.
async fn links(conn: &mut sqlx::PgConnection, run: &JobId) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE metadata @> jsonb_build_object($1::text, $2::text)",
    )
    .bind(EDGE_KEY)
    .bind(run.to_string())
    .fetch_one(conn)
    .await
    .expect("count the run's links")
}

/// Observe the specific blocked backend and its blocker, not an anonymous
/// count that could describe a different phase of the transaction. On a
/// tree without the fence the racer finishes first, and this says so.
async fn until_blocked_by<T>(
    pool: &sqlx::PgPool,
    blocker: i32,
    query_fragment: &str,
    racer: &tokio::task::JoinHandle<T>,
) {
    for _ in 0..500 {
        let pid: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE datname = current_database()
             AND $1 = ANY(pg_blocking_pids(pid)) AND position($2 in query) > 0",
        )
        .bind(blocker)
        .bind(query_fragment)
        .fetch_optional(pool)
        .await
        .expect("read exact blocking edge");
        if let Some(pid) = pid {
            println!("backend {pid} executing {query_fragment:?} blocked by {blocker}");
            return;
        }
        assert!(
            !racer.is_finished(),
            "the link finished without waiting on its run's fence"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no backend executing {query_fragment:?} blocked by {blocker}");
}

/// ADMISSION. A car admitted naming the run while the acceptance holds
/// the run must wait for it: the holder still counts no link, and the
/// car lands only after the holder commits.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_linked_admission_waits_for_its_runs_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let run = run(&repo, "run-admitted-beside").await;
    let (mut hold, holder) = hold_the_run(&db, &run).await;

    let admitting = PgJobs::new(db.pool.clone());
    let car = packet(
        "ship-a-change",
        "car-admitted-beside",
        json!({ EDGE_KEY: run.to_string() }),
    );
    let admitted = car.clone();
    let admission = tokio::spawn(async move { admitting.create_job(&admitted).await });
    until_blocked_by(&db.pool, holder, "FOR SHARE", &admission).await;

    assert_eq!(
        links(&mut hold, &run).await,
        0,
        "the holder judges absence on a count no waiting link can join"
    );
    hold.commit().await.expect("the acceptance commits");
    admission
        .await
        .expect("admission task")
        .expect("the link is admitted after the fence");
    let mut conn = db.pool.acquire().await.expect("connection");
    assert_eq!(links(&mut conn, &run).await, 1, "and lands after it");
}

/// ADOPTION. `boss dispatch --started` adopts a standing car by a
/// metadata PATCH writing `agent_run`; that link waits on the fence too.
#[tokio::test(flavor = "multi_thread")]
async fn pg_an_adoption_patch_naming_the_run_waits_for_its_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let run = run(&repo, "run-adopting").await;
    let car = packet("ship-a-change", "car-adopted", json!({ "branch": "fix/x" }));
    repo.create_job(&car).await.expect("admit the unlinked car");
    let (mut hold, holder) = hold_the_run(&db, &run).await;

    let adopting = PgJobs::new(db.pool.clone());
    let (car_id, link) = (car.id, obj(json!({ EDGE_KEY: run.to_string() })));
    let adoption = tokio::spawn(async move {
        adopting
            .merge_job_metadata_at(&car_id, &link, None, &stamp())
            .await
    });
    until_blocked_by(&db.pool, holder, "FOR SHARE", &adoption).await;

    assert_eq!(links(&mut hold, &run).await, 0);
    hold.commit().await.expect("the acceptance commits");
    let adopted = adoption
        .await
        .expect("adoption task")
        .expect("the link is written after the fence");
    assert_eq!(adopted.metadata[EDGE_KEY], json!(run.to_string()));
    assert_eq!(
        adopted.metadata["branch"], "fix/x",
        "a merge, not a replace"
    );
}

/// THE WHOLE ROW. The job PUT replaces the metadata object, so it can
/// name a run on a packet that named none, or move a packet from one run
/// to another. Either is a new link to the run it names, and waits for
/// that run; the run it leaves is not held and is not asked.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_whole_row_update_naming_the_run_waits_for_its_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let former = run(&repo, "run-former").await;
    for (subject, before) in [
        ("car-unlinked", json!({ "branch": "fix/x" })),
        (
            "car-of-another-run",
            json!({ "branch": "fix/x", EDGE_KEY: former.to_string() }),
        ),
    ] {
        let run = run(&repo, &format!("run-for-{subject}")).await;
        let mut car = packet("ship-a-change", subject, before.clone());
        repo.create_job(&car).await.expect("admit the car");
        let (mut hold, holder) = hold_the_run(&db, &run).await;

        car.metadata[EDGE_KEY] = json!(run.to_string());
        let (id, updating) = (car.id, PgJobs::new(db.pool.clone()));
        let update = tokio::spawn(async move {
            updating
                .update_job_at(&car, JobStatus::Open, stamp().timestamp, &[])
                .await
        });
        until_blocked_by(&db.pool, holder, "FOR SHARE", &update).await;

        assert_eq!(links(&mut hold, &run).await, 0, "{subject}");
        let standing = repo.get_job(&id).await.expect("read").expect("the car");
        assert_eq!(standing.metadata, before, "{subject}: nothing written yet");
        hold.commit().await.expect("the acceptance commits");
        update
            .await
            .expect("update task")
            .expect("the link is written after the fence");
        let mut conn = db.pool.acquire().await.expect("connection");
        assert_eq!(links(&mut conn, &run).await, 1, "{subject}");
    }
}

/// CONTROL. A whole-row update that adds no link to the held run never
/// waits: one that keeps the link it found, one whose precondition is
/// already lost, and one that takes the link away. Removing a link can
/// only leave the acceptance counting a delivery that has since gone,
/// which refuses a receipt and never grants one.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_whole_row_update_that_adds_no_link_takes_no_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let held = run(&repo, "run-held").await;
    let mut linked = packet(
        "ship-a-change",
        "car-already-linked",
        json!({ EDGE_KEY: held.to_string() }),
    );
    let mut unlinked = packet("ship-a-change", "car-moved-on", json!({ "note": "new" }));
    repo.create_job(&linked).await.expect("admit a linked car");
    repo.create_job(&unlinked).await.expect("admit another car");
    let (hold, _) = hold_the_run(&db, &held).await;
    let within = std::time::Duration::from_secs(10);

    linked.title = "Retitled beside its run's fence".into();
    linked.metadata["note"] = json!("kept");
    for metadata in [linked.metadata.clone(), json!({ "note": "kept" })] {
        linked.metadata = metadata;
        tokio::time::timeout(
            within,
            repo.update_job_at(&linked, JobStatus::Open, stamp().timestamp, &[]),
        )
        .await
        .expect("an update adding no link does not wait")
        .expect("the update lands");
        let stored = repo.get_job(&linked.id).await.unwrap().unwrap();
        assert_eq!(stored.title, linked.title);
        assert_eq!(stored.metadata, linked.metadata);
    }

    unlinked.metadata[EDGE_KEY] = json!(held.to_string());
    let lost = tokio::time::timeout(
        within,
        repo.update_job_expecting_at(
            &unlinked,
            JobStatus::Open,
            Some(&obj(json!({ "note": "old" }))),
            stamp().timestamp,
            &[],
        ),
    )
    .await
    .expect("a lost precondition refuses before the fence");
    assert!(
        matches!(lost, Err(JobsError::JobChanged { .. })),
        "{lost:?}"
    );
    hold.rollback().await.expect("release");
}

/// THE CONDITIONAL COMMAND. `POST /api/jobs/{id}/metadata/conditional`
/// writes the patch it is given, the link included. One that names the
/// run waits for it; one that names another key does not.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_conditional_command_naming_the_run_waits_for_its_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let run = run(&repo, "run-named-conditionally").await;
    let car = packet("ship-a-change", "car-conditional", json!({ "note": "a" }));
    repo.create_job(&car).await.expect("admit the unlinked car");
    let command = |patch: Value| Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: serde_json::from_value(json!({ EDGE_KEY: { "present": false } }))
            .expect("an absence guard"),
        patch: obj(patch),
        immutable_keys: vec![],
        guarded_keys: vec![],
        expected_step: None,
    };
    let (mut hold, holder) = hold_the_run(&db, &run).await;

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        repo.conditional_job_metadata_at(&car.id, &command(json!({ "note": "b" })), None, &stamp()),
    )
    .await
    .expect("a command leaving the link alone does not wait")
    .expect("the command lands");

    let naming = PgJobs::new(db.pool.clone());
    let (id, link) = (car.id, command(json!({ EDGE_KEY: run.to_string() })));
    let linking = tokio::spawn(async move {
        naming
            .conditional_job_metadata_at(&id, &link, None, &stamp())
            .await
    });
    until_blocked_by(&db.pool, holder, "FOR SHARE", &linking).await;

    assert_eq!(links(&mut hold, &run).await, 0);
    hold.commit().await.expect("the acceptance commits");
    linking
        .await
        .expect("command task")
        .expect("the link is written after the fence");
    let mut conn = db.pool.acquire().await.expect("connection");
    assert_eq!(links(&mut conn, &run).await, 1, "and lands after it");
}

/// CONTROL. A write that links nothing to the held run never waits: an
/// unlinked admission, a value that is no run id, an id with no row, a
/// link to another run, and a merge on a linked car that leaves its
/// link alone all land while the fence is held.
#[tokio::test(flavor = "multi_thread")]
async fn pg_a_write_that_links_nothing_takes_no_fence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let held = run(&repo, "run-held").await;
    let other = run(&repo, "run-other").await;
    let linked = packet(
        "ship-a-change",
        "car-already-linked",
        json!({ EDGE_KEY: held.to_string() }),
    );
    repo.create_job(&linked).await.expect("admit a linked car");
    let (hold, _) = hold_the_run(&db, &held).await;

    let within = std::time::Duration::from_secs(10);
    for (subject, metadata) in [
        ("car-unlinked", json!({ "branch": "fix/y" })),
        ("car-named-by-role", json!({ EDGE_KEY: "builder" })),
        (
            "car-of-no-run",
            json!({ EDGE_KEY: "00000000-0000-4000-8000-00000000ea0b" }),
        ),
        ("car-of-another-run", json!({ EDGE_KEY: other.to_string() })),
    ] {
        tokio::time::timeout(
            within,
            repo.create_job(&packet("ship-a-change", subject, metadata)),
        )
        .await
        .unwrap_or_else(|_| panic!("{subject} waited on a fence it does not link to"))
        .unwrap_or_else(|error| panic!("{subject} admitted: {error}"));
    }
    tokio::time::timeout(
        within,
        repo.merge_job_metadata_at(&linked.id, &obj(json!({ "note": "kept" })), None, &stamp()),
    )
    .await
    .expect("a merge leaving the link alone does not wait")
    .expect("the merge lands");
    hold.rollback().await.expect("release");
}
