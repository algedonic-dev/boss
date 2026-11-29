//! The existing translation port on PostgreSQL, with no HTTP authority
//! enabled. The fixture is deliberately generic: the protocol, not this
//! adapter, decides which terminal and guarded steps a caller may name.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{JOB_CLOSED, JOB_CREATED, STEP_CREATED, STEP_UPDATED, step_state_payload};
use boss_jobs::packet_translation::{
    Outcome, Refusal, Request, StepExpectation, Terminal, Translation, TranslationBasis,
};
use boss_jobs::{JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::{TimeZone, Utc};
use serde_json::{Map, json};

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("translation-fixture".into()))
        .with_timestamp(Utc.with_ymd_and_hms(2026, 11, 22, 12, 0, 0).unwrap())
}

fn job() -> Job {
    Job {
        status: JobStatus::Open,
        opened_at: Some(stamp().timestamp),
        metadata: json!({}),
        ..Job::new(
            "translation-fixture",
            Subject::new("custom", "translation"),
            "translation",
            "emp-fixture",
            Priority::Standard,
            stamp().timestamp.date_naive(),
        )
    }
}

fn step(job: &Job, slug: &str, status: StepStatus) -> Step {
    let mut s = Step::new(job.id, "task", slug, 0);
    s.spec_slug = Some(slug.into());
    s.status = status;
    s
}

async fn plant(repo: &PgJobs) -> Request {
    plant_source(repo, job()).await
}

fn source_steps(source: &Job) -> [Step; 2] {
    [
        step(source, "answer", StepStatus::Ready),
        step(source, "replaced", StepStatus::Pending),
    ]
}

async fn plant_source(repo: &PgJobs, source: Job) -> Request {
    let steps = source_steps(&source);
    let stamp = stamp();
    assert_eq!(
        repo.create_job_with_steps_at(
            &source,
            &steps,
            stamp.timestamp,
            &[stamp.event(JOB_CREATED, serde_json::to_value(&source).unwrap())],
            &steps
                .iter()
                .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
                .collect::<Vec<_>>()
        )
        .await
        .unwrap(),
        boss_jobs::Admission::Admitted
    );
    request_for_source(repo, source, &steps, &stamp).await
}

/// Preserve the historical unknown rather than admitting a fresh birth.
async fn plant_historical_source_without_birth(repo: &PgJobs, source: Job) -> Request {
    assert_eq!(source.opened_at, None);
    let stamp = stamp();
    repo.create_job_at(&source, stamp.timestamp, &[])
        .await
        .unwrap();
    let steps = source_steps(&source);
    for step in &steps {
        repo.add_step_at(
            step,
            stamp.timestamp,
            &[stamp.event(STEP_CREATED, step_state_payload(step))],
        )
        .await
        .unwrap();
    }
    assert_eq!(
        repo.get_job(&source.id).await.unwrap().unwrap().opened_at,
        None
    );
    request_for_source(repo, source, &steps, &stamp).await
}

async fn request_for_source(
    repo: &PgJobs,
    source: Job,
    steps: &[Step],
    stamp: &EventStamp,
) -> Request {
    let observed = repo.list_steps_versioned(&source.id).await.unwrap();
    let successor = job();
    let child_steps = vec![step(&successor, "start", StepStatus::Ready)];
    Request {
        successor_job_events: vec![
            stamp.event(JOB_CREATED, serde_json::to_value(&successor).unwrap()),
        ],
        successor_step_events: child_steps
            .iter()
            .map(|s| stamp.event(STEP_CREATED, step_state_payload(s)))
            .collect(),
        translation: Translation {
            basis: TranslationBasis {
                source: source.id,
                workflow_kind: source.kind,
                workflow_version: source.workflow_version,
                steps: observed
                    .iter()
                    .map(|(s, v)| StepExpectation {
                        id: s.id,
                        status: s.status,
                        assignee_id: s.assignee_id.clone(),
                        version: v.scoped_token(&s.job_id, &s.id),
                    })
                    .collect(),
                metadata: BTreeMap::from([(
                    "replacement".into(),
                    boss_jobs::conditional_metadata::Expected {
                        present: false,
                        value: serde_json::Value::Null,
                    },
                )]),
            },
            terminal: Terminal {
                step: steps[1].id,
                outcome: "replaced".into(),
            },
            edges: Map::from_iter([("replacement".into(), json!(successor.id.to_string()))]),
            successor,
            successor_steps: child_steps,
        },
    }
}

async fn translate(
    repo: &PgJobs,
    r: &Request,
) -> Result<Outcome, boss_jobs::packet_translation::Error> {
    translate_before(repo, r, prepare_until()).await
}

fn prepare_until() -> tokio::time::Instant {
    tokio::time::Instant::now() + boss_events::statement_budget::FIXTURE_BUDGET
}

async fn translate_before(
    repo: &PgJobs,
    r: &Request,
    prepare_until: tokio::time::Instant,
) -> Result<Outcome, boss_jobs::packet_translation::Error> {
    let stamp = stamp();
    repo.translate_packet_at(r, &stamp, prepare_until, &|j| {
        vec![stamp.event(JOB_CLOSED, json!({"id":j.id.to_string()}))]
    })
    .await
}

#[tokio::test]
async fn a_failed_commit_is_unknown_and_the_original_request_can_reconcile() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant(&repo).await;
    let before = facts(&db).await;
    let source = repo
        .get_job(&r.translation.basis.source)
        .await
        .unwrap()
        .unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    sqlx::raw_sql("CREATE FUNCTION refuse_translation_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.job.closed' THEN RAISE EXCEPTION 'fixture refuses translation COMMIT'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER refuse_translation_commit AFTER INSERT ON event_outbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_translation_commit();")
        .execute(&db.pool).await.unwrap();
    let stamp = stamp();
    let error = repo
        .translate_packet_at(&r, &stamp, prepare_until(), &|j| {
            vec![stamp.event(JOB_CLOSED, json!({"id": j.id.to_string()}))]
        })
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::CommitUnknown(boss_jobs::JobsError::Storage(_))
    ));
    // This fixture's deferred constraint did roll back. A caller still cannot
    // generalize that from a COMMIT error: reconcile the original identity.
    unchanged(&db, &repo, &r, before).await;
    assert_eq!(
        repo.get_job(&source.id).await.unwrap(),
        Some(source.clone())
    );
    assert_eq!(repo.list_steps_versioned(&source.id).await.unwrap(), steps);
    assert!(
        repo.list_steps(&r.translation.successor.id)
            .await
            .unwrap()
            .is_empty()
    );
    sqlx::query("DROP TRIGGER refuse_translation_commit ON event_outbox")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(matches!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Translated { .. }
    ));
    let after = facts(&db).await;
    assert_eq!(translate(&repo, &r).await.unwrap(), Outcome::Replayed);
    assert_eq!(facts(&db).await, after);
}

#[tokio::test]
async fn an_expired_preparation_can_retry_the_same_logical_request_with_a_fresh_budget() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant(&repo).await;
    let before = facts(&db).await;
    let error = translate_before(
        &repo,
        &r,
        boss_events::statement_budget::after_the_measured_stall(),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::NotWritten(_)
    ));
    assert!(error.to_string().contains("preparation deadline expired"));
    unchanged(&db, &repo, &r, before).await;
    assert!(matches!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Translated { .. }
    ));
    let after = facts(&db).await;
    assert_eq!(translate(&repo, &r).await.unwrap(), Outcome::Replayed);
    assert_eq!(facts(&db).await, after);
}

#[tokio::test]
async fn an_expired_translation_leaves_the_relation_queue_and_a_later_writer_progresses() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let other = job();
    assert_eq!(
        repo.create_job_with_steps_at(&other, &[], stamp().timestamp, &[], &[])
            .await
            .unwrap(),
        boss_jobs::Admission::Admitted
    );
    let before = facts(&db).await;
    let mut earlier = db.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM jobs WHERE id=$1 FOR UPDATE")
        .bind(*r.translation.basis.source.inner().as_uuid())
        .fetch_one(&mut *earlier)
        .await
        .unwrap();
    // PostgreSQL's lock timeout uses its real clock. A virtual Tokio advance
    // would not advance that clock or prove the backend left the queue.
    let deadline = tokio::time::Instant::now() + boss_events::statement_budget::MEASURED_STALL * 6;
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate_before(&repo, &r, deadline).await })
    };
    waiting(&db, &mut translating, "relation", 1).await;
    let mut later = {
        let pool = db.pool.clone();
        tokio::spawn(async move {
            sqlx::query("UPDATE jobs SET title='later writer progressed' WHERE id=$1")
                .bind(*other.id.inner().as_uuid())
                .execute(&pool)
                .await
        })
    };
    waiting(&db, &mut later, "relation", 2).await;
    let error = tokio::time::timeout(boss_events::statement_budget::FIXTURE_BUDGET, translating)
        .await
        .expect("the caller's preparation budget refuses the waiting translation")
        .unwrap()
        .unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::NotWritten(_)
    ));
    let error = error.to_string();
    println!("waiting translation refused: {error}");
    assert!(
        error.contains("preparation deadline expired")
            || error.contains("lock timeout")
            || error.contains("statement timeout"),
        "{error}"
    );
    // The earlier ROW SHARE remains held. It is compatible with this later
    // writer; only the translation's queued EXCLUSIVE request held it up.
    assert_eq!(finished(later).await.unwrap().rows_affected(), 1);
    unchanged(&db, &repo, &r, before).await;
    earlier.rollback().await.unwrap();
    assert!(matches!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Translated { .. }
    ));
}

#[tokio::test]
async fn a_commit_already_dispatched_is_not_cancelled_by_preparation_expiry() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let original: (String, String) = sqlx::query_as(
        "SELECT current_setting('statement_timeout'), current_setting('lock_timeout')",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TABLE translation_expected_timeouts(statement_timeout text, lock_timeout text)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO translation_expected_timeouts VALUES($1,$2)")
        .bind(original.0)
        .bind(original.1)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION pause_translation_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.job.closed' THEN IF current_setting('statement_timeout')<>(SELECT statement_timeout FROM translation_expected_timeouts) OR current_setting('lock_timeout')<>(SELECT lock_timeout FROM translation_expected_timeouts) THEN RAISE EXCEPTION 'COMMIT did not restore session timeouts'; END IF; PERFORM pg_advisory_xact_lock(19731123); END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER pause_translation_commit AFTER INSERT ON event_outbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pause_translation_commit();")
        .execute(&db.pool).await.unwrap();
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(19731123)")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let deadline = prepare_until();
    let mut committing = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate_before(&repo, &r, deadline).await })
    };
    waiting(&db, &mut committing, "advisory", 1).await;
    tokio::time::pause();
    tokio::time::advance(
        deadline.duration_since(tokio::time::Instant::now()) + Duration::from_secs(1),
    )
    .await;
    tokio::task::yield_now().await;
    assert!(
        !committing.is_finished(),
        "preparation expiry must not cancel an in-flight COMMIT"
    );
    tokio::time::resume();
    blocker.commit().await.unwrap();
    assert!(matches!(
        finished(committing).await.unwrap(),
        Outcome::Translated { .. }
    ));
    assert_eq!(translate(&repo, &r).await.unwrap(), Outcome::Replayed);
}

async fn facts(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn translation_source_without_admission_instant_is_refused() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant_historical_source_without_birth(
        &repo,
        Job {
            opened_at: None,
            ..job()
        },
    )
    .await;
    let source = repo
        .get_job(&r.translation.basis.source)
        .await
        .unwrap()
        .unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let before = facts(&db).await;
    let outcome = translate(&repo, &r).await.unwrap();
    println!("SOURCE missing opened_at: {outcome:?}");
    assert_eq!(
        outcome,
        Outcome::Refused(Refusal::Invalid(
            "translation source has no recorded opened_at instant"
        ))
    );
    unchanged(&db, &repo, &r, before).await;
    assert_eq!(repo.get_job(&source.id).await.unwrap().unwrap(), source);
    assert_eq!(repo.list_steps_versioned(&source.id).await.unwrap(), steps);
}

#[tokio::test]
async fn translation_successor_without_admission_instant_is_refused() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut r = plant(&repo).await;
    r.translation.successor.opened_at = None;
    r.successor_job_events = vec![stamp().event(
        JOB_CREATED,
        serde_json::to_value(&r.translation.successor).unwrap(),
    )];
    let source = repo
        .get_job(&r.translation.basis.source)
        .await
        .unwrap()
        .unwrap();
    let steps = repo.list_steps_versioned(&source.id).await.unwrap();
    let before = facts(&db).await;
    let outcome = translate(&repo, &r).await.unwrap();
    println!(
        "SUCCESSOR missing opened_at: {outcome:?}; standing successor {:?}",
        repo.get_job(&r.translation.successor.id).await.unwrap()
    );
    assert_eq!(
        outcome,
        Outcome::Refused(Refusal::Invalid(
            "translation successor has no recorded opened_at instant"
        ))
    );
    unchanged(&db, &repo, &r, before).await;
    assert_eq!(repo.get_job(&source.id).await.unwrap().unwrap(), source);
    assert_eq!(repo.list_steps_versioned(&source.id).await.unwrap(), steps);
}

async fn unchanged(db: &TestDb, repo: &PgJobs, r: &Request, before: i64) {
    assert_eq!(
        repo.get_job(&r.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
    assert!(
        repo.get_job(&r.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(facts(db).await, before);
}

#[tokio::test]
async fn a_translation_commits_the_graph_terminal_and_exact_audit_once() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant(&repo).await;
    let before = facts(&db).await;
    assert!(matches!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Translated { .. }
    ));
    assert_eq!(facts(&db).await - before, 6); // child + step, two moved steps, source + close marker
    assert_eq!(translate(&repo, &r).await.unwrap(), Outcome::Replayed);
    assert_eq!(facts(&db).await - before, 6);
    let source = repo
        .get_job(&r.translation.basis.source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.status, JobStatus::Closed);
    let states = repo.list_steps(&source.id).await.unwrap();
    assert!(
        states
            .iter()
            .all(|s| if s.id == r.translation.terminal.step {
                s.status == StepStatus::Completed && s.completed_by == Some(stamp().actor().clone())
            } else {
                s.status == StepStatus::Skipped
            })
    );
    let updates: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = 'jobs.step.updated'")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(updates.len(), states.len());
    for s in &states {
        assert!(
            updates.contains(&stamp().event(STEP_UPDATED, step_state_payload(s)).payload),
            "recorded {updates:?}; live {:?}",
            step_state_payload(s)
        );
    }
    let successor = repo
        .get_job(&r.translation.successor.id)
        .await
        .unwrap()
        .unwrap();
    let child_steps = repo.list_steps(&successor.id).await.unwrap();
    let bus: Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    let drained = boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
        .await
        .unwrap();
    assert_eq!(drained.delivered as i64, before + 6);
    for _ in 0..2 {
        boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool)
            .await
            .unwrap();
        assert_eq!(repo.get_job(&source.id).await.unwrap().unwrap(), source);
        assert_eq!(
            repo.get_job(&successor.id).await.unwrap().unwrap(),
            successor
        );
        assert_eq!(repo.list_steps(&source.id).await.unwrap(), states);
        assert_eq!(repo.list_steps(&successor.id).await.unwrap(), child_steps);
    }
}

#[tokio::test]
async fn an_answer_committed_after_the_snapshot_refuses_without_any_translation_facts() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant(&repo).await;
    let (mut answer, v) = repo
        .list_steps_versioned(&r.translation.basis.source)
        .await
        .unwrap()
        .into_iter()
        .find(|(s, _)| s.spec_slug.as_deref() == Some("answer"))
        .unwrap();
    answer.status = StepStatus::Completed;
    repo.update_step_if_unchanged_at(
        &answer,
        v,
        stamp().timestamp,
        &[stamp().event(STEP_UPDATED, step_state_payload(&answer))],
    )
    .await
    .unwrap();
    let before = facts(&db).await;
    assert_eq!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Refused(Refusal::Changed)
    );
    unchanged(&db, &repo, &r, before).await;
}

#[tokio::test]
async fn an_unobserved_open_answer_and_a_taken_successor_refuse() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut r = plant(&repo).await;
    let answer = r
        .translation
        .basis
        .steps
        .iter()
        .find(|s| s.id != r.translation.terminal.step)
        .unwrap()
        .id;
    r.translation.basis.steps.retain(|s| s.id != answer);
    let before = facts(&db).await;
    assert_eq!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Refused(Refusal::Unobserved(answer))
    );
    unchanged(&db, &repo, &r, before).await;
    let r = plant(&repo).await;
    let stranger = Job {
        id: r.translation.successor.id,
        ..job()
    };
    assert_eq!(
        repo.create_job_with_steps_at(&stranger, &[], stamp().timestamp, &[], &[])
            .await
            .unwrap(),
        boss_jobs::Admission::Admitted
    );
    let before = facts(&db).await;
    assert_eq!(
        translate(&repo, &r).await.unwrap(),
        Outcome::Refused(Refusal::SuccessorTaken(stranger.id))
    );
    assert_eq!(facts(&db).await, before);
}

/// Native arrival, not a sleep: the future must still be alive when its
/// backend is observed waiting. Each test has its own database.
async fn waiting<T>(
    db: &TestDb,
    task: &mut tokio::task::JoinHandle<T>,
    locktype: &str,
    count: i64,
) {
    // Transaction-id locks have no database column in pg_locks; use the
    // waiting backend's database so the upgrade control sees that wait too.
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            tokio::select! {
                _ = &mut *task => panic!("writer finished before its {locktype} fence was observed"),
                n = sqlx::query_scalar::<_,i64>("SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted AND (l.locktype=$1 OR $1='any')").bind(locktype).fetch_one(&db.pool) => {
                    if n.unwrap() >= count { assert!(!task.is_finished()); return; }
                }
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("writer reaches a native fence within the harness bound");
}

async fn finished<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("writer does not deadlock")
        .unwrap()
}

/// Pause AFTER successor admission and the source step updates, at the
/// final source event. Every production fence is still held here.
async fn pause(db: &TestDb) -> sqlx::Transaction<'_, sqlx::Postgres> {
    sqlx::raw_sql("CREATE FUNCTION pause_translation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.job.updated' THEN PERFORM pg_advisory_xact_lock(19731122); END IF; RETURN NEW; END $$; CREATE TRIGGER pause_translation BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION pause_translation();").execute(&db.pool).await.unwrap();
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(19731122)")
        .execute(&mut *blocker)
        .await
        .unwrap();
    blocker
}

#[tokio::test(flavor = "multi_thread")]
async fn translation_first_fences_the_real_answer_and_close() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let (mut answer, version) = repo
        .list_steps_versioned(&r.translation.basis.source)
        .await
        .unwrap()
        .into_iter()
        .find(|(s, _)| s.spec_slug.as_deref() == Some("answer"))
        .unwrap();
    answer.status = StepStatus::Completed;
    let blocker = pause(&db).await;
    let mut first = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut first, "advisory", 1).await;
    let mut signing = {
        let repo = repo.clone();
        tokio::spawn(async move {
            repo.update_step_if_unchanged_at(&answer, version, stamp().timestamp, &[])
                .await
        })
    };
    waiting(&db, &mut signing, "relation", 1).await;
    let mut closing = {
        let repo = repo.clone();
        let source = r.translation.basis.source;
        tokio::spawn(async move {
            repo.close_job_at(
                &source,
                stamp().timestamp.date_naive(),
                &Map::new(),
                &stamp(),
                &|_| vec![],
            )
            .await
        })
    };
    waiting(&db, &mut closing, "relation", 2).await;
    blocker.commit().await.unwrap();
    assert!(matches!(
        finished(first).await.unwrap(),
        Outcome::Translated { .. }
    ));
    assert!(finished(signing).await.is_err());
    assert!(finished(closing).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_identical_commands_commit_once_and_replay_the_second() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let before = facts(&db).await;
    let blocker = pause(&db).await;
    let mut first = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut first, "advisory", 1).await;
    let mut duplicate = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut duplicate, "relation", 1).await;
    blocker.commit().await.unwrap();
    assert!(matches!(
        finished(first).await.unwrap(),
        Outcome::Translated { .. }
    ));
    assert_eq!(finished(duplicate).await.unwrap(), Outcome::Replayed);
    assert_eq!(facts(&db).await - before, 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_earlier_row_lock_can_upgrade_before_translation_and_its_new_version_is_seen() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let source = r.translation.basis.source;
    // The exact close writer's SELECT FOR UPDATE -> UPDATE upgrade,
    // paused after the read. SHARE ROW EXCLUSIVE would permit that read
    // and then deadlock against its later ROW EXCLUSIVE upgrade.
    let mut earlier = db.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM jobs WHERE id=$1 FOR UPDATE")
        .bind(*source.inner().as_uuid())
        .fetch_one(&mut *earlier)
        .await
        .unwrap();
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut translating, "any", 1).await;
    sqlx::query("UPDATE jobs SET status='closed' WHERE id=$1")
        .bind(*source.inner().as_uuid())
        .execute(&mut *earlier)
        .await
        .unwrap();
    earlier.commit().await.unwrap();
    assert_eq!(
        finished(translating).await.unwrap(),
        Outcome::Refused(Refusal::Changed)
    );
    assert!(
        repo.get_job(&r.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_failure_at_the_last_event_rolls_back_both_packets_steps_and_outbox() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let r = plant(&repo).await;
    let before = facts(&db).await;
    let steps = repo
        .list_steps_versioned(&r.translation.basis.source)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION refuse_translation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.job.closed' THEN RAISE EXCEPTION 'fixture refuses final translation marker'; END IF; RETURN NEW; END $$; CREATE TRIGGER refuse_translation BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION refuse_translation();").execute(&db.pool).await.unwrap();
    let error = translate(&repo, &r).await.unwrap_err();
    assert!(matches!(
        error,
        boss_jobs::packet_translation::Error::NotWritten(_)
    ));
    assert!(error.to_string().contains("fixture refuses final"));
    unchanged(&db, &repo, &r, before).await;
    assert_eq!(
        repo.list_steps_versioned(&r.translation.basis.source)
            .await
            .unwrap(),
        steps
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_translation_after_admission_rolls_back_and_can_retry() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let before = facts(&db).await;
    let blocker = pause(&db).await;
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut translating, "advisory", 1).await;
    translating.abort();
    assert!(translating.await.unwrap_err().is_cancelled());
    blocker.commit().await.unwrap();
    unchanged(&db, &repo, &r, before).await;
    let retry = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    assert!(matches!(
        finished(retry).await.unwrap(),
        Outcome::Translated { .. }
    ));
    assert_eq!(facts(&db).await - before, 6);
}

#[tokio::test]
async fn an_existing_step_id_is_not_silently_stolen_from_another_packet() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut r = plant(&repo).await;
    let occupied = repo.list_steps(&r.translation.basis.source).await.unwrap()[0].id;
    r.translation.successor_steps[0].id = occupied;
    r.successor_step_events = vec![stamp().event(
        STEP_CREATED,
        step_state_payload(&r.translation.successor_steps[0]),
    )];
    let before = facts(&db).await;
    assert!(
        translate(&repo, &r)
            .await
            .unwrap_err()
            .to_string()
            .contains("step id")
    );
    unchanged(&db, &repo, &r, before).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_real_close_already_in_flight_is_seen_before_translation() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let blocker = pause(&db).await;
    let mut closing = {
        let repo = repo.clone();
        let source = r.translation.basis.source;
        tokio::spawn(async move {
            repo.close_job_at(
                &source,
                stamp().timestamp.date_naive(),
                &Map::new(),
                &stamp(),
                &|_| vec![],
            )
            .await
        })
    };
    waiting(&db, &mut closing, "advisory", 1).await;
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut translating, "relation", 1).await;
    blocker.commit().await.unwrap();
    assert!(finished(closing).await.unwrap().is_some());
    assert_eq!(
        finished(translating).await.unwrap(),
        Outcome::Refused(Refusal::Changed)
    );
    assert!(
        repo.get_job(&r.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
}

/// Pause an ordinary admission/step insert at its event, after the row
/// exists inside that writer's still-uncommitted transaction.
async fn pause_created(db: &TestDb) -> sqlx::Transaction<'_, sqlx::Postgres> {
    sqlx::raw_sql("CREATE FUNCTION pause_created() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind IN ('jobs.job.created','jobs.step.created') THEN PERFORM pg_advisory_xact_lock(19731122); END IF; RETURN NEW; END $$; CREATE TRIGGER pause_created BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION pause_created();").execute(&db.pool).await.unwrap();
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(19731122)")
        .execute(&mut *blocker)
        .await
        .unwrap();
    blocker
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inserted_source_step_in_flight_is_in_the_complete_basis_judgement() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let source = repo
        .get_job(&r.translation.basis.source)
        .await
        .unwrap()
        .unwrap();
    let extra = step(&source, "new-answer", StepStatus::Ready);
    let extra_id = extra.id;
    let blocker = pause_created(&db).await;
    let mut insertion = {
        let repo = repo.clone();
        tokio::spawn(async move {
            repo.add_step_at(
                &extra,
                stamp().timestamp,
                &[stamp().event(STEP_CREATED, step_state_payload(&extra))],
            )
            .await
        })
    };
    waiting(&db, &mut insertion, "advisory", 1).await;
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut translating, "relation", 1).await;
    blocker.commit().await.unwrap();
    finished(insertion).await.unwrap();
    assert_eq!(
        finished(translating).await.unwrap(),
        Outcome::Refused(Refusal::Unobserved(extra_id))
    );
    assert!(
        repo.get_job(&r.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_successor_admission_in_flight_wins_its_id_without_an_orphan_translation() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let r = plant(&repo).await;
    let blocker = pause_created(&db).await;
    let mut admission = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move {
            repo.create_job_with_steps_at(
                &r.translation.successor,
                &r.translation.successor_steps,
                stamp().timestamp,
                &r.successor_job_events,
                &r.successor_step_events,
            )
            .await
        })
    };
    waiting(&db, &mut admission, "advisory", 1).await;
    let mut translating = {
        let repo = repo.clone();
        let r = r.clone();
        tokio::spawn(async move { translate(&repo, &r).await })
    };
    waiting(&db, &mut translating, "relation", 1).await;
    blocker.commit().await.unwrap();
    assert_eq!(
        finished(admission).await.unwrap(),
        boss_jobs::Admission::Admitted
    );
    assert_eq!(
        finished(translating).await.unwrap(),
        Outcome::Refused(Refusal::SuccessorTaken(r.translation.successor.id))
    );
    assert_eq!(
        repo.get_job(&r.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
}

use boss_jobs::packet_translation::command::{Command as TranslationCommand, CommandOutcome};
fn command(request: Request) -> TranslationCommand {
    TranslationCommand {
        contract_version: 1,
        idempotency_key: uuid::Uuid::new_v4(),
        request,
    }
}
async fn execute_command(
    repo: &PgJobs,
    command: &TranslationCommand,
) -> Result<CommandOutcome, boss_jobs::packet_translation::Error> {
    let stamp = stamp();
    repo.translate_packet_command_at(command, &stamp, prepare_until(), &|job| {
        vec![stamp.event(JOB_CLOSED, json!({"id":job.id.to_string()}))]
    })
    .await
}
#[tokio::test]
async fn immutable_commands_reconcile_only_the_original_actor_and_complete_content() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let request = plant(&repo).await;
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records original")
    };
    let first = serde_json::to_value(&receipt).unwrap();
    let before = facts(&db).await;
    for field in [
        "metadata",
        "graph",
        "opened_at",
        "basis",
        "event-source",
        "event-kind",
        "event-payload",
    ] {
        let mut changed = original.clone();
        match field {
            "metadata" => {
                changed.request.translation.successor.metadata["meaningful"] = json!("different");
                changed.request.successor_job_events[0] = stamp().event(
                    JOB_CREATED,
                    serde_json::to_value(&changed.request.translation.successor).unwrap(),
                );
            }
            "graph" => {
                changed.request.translation.successor_steps[0].title = "different graph".into();
                changed.request.successor_step_events[0] = stamp().event(
                    STEP_CREATED,
                    step_state_payload(&changed.request.translation.successor_steps[0]),
                );
            }
            "opened_at" => {
                changed.request.translation.successor.opened_at =
                    Some(stamp().timestamp + chrono::Duration::seconds(1));
                changed.request.successor_job_events[0] = stamp().event(
                    JOB_CREATED,
                    serde_json::to_value(&changed.request.translation.successor).unwrap(),
                );
            }
            "basis" => changed.request.translation.basis.steps[0].version.push('0'),
            "event-source" => {
                changed.request.successor_job_events[0].source = "another-service".into()
            }
            "event-kind" => changed.request.successor_job_events[0].kind = JOB_CLOSED.into(),
            "event-payload" => {
                changed.request.successor_job_events[0].payload["opaque-provenance"] =
                    json!("changed")
            }
            _ => unreachable!(),
        }
        assert!(
            !original.same_content(&changed).unwrap(),
            "{field} is semantic"
        );
        let answer = execute_command(&repo, &changed).await;
        assert!(
            matches!(
                answer,
                Ok(CommandOutcome::Refused(_))
                    | Err(boss_jobs::packet_translation::Error::NotWritten(_))
            ),
            "{field}: {answer:?}"
        );
        assert_eq!(facts(&db).await, before, "{field} writes nothing");
    }
    let actor = EventStamp::new(
        "jobs",
        ActorId::Automation("another-translation-actor".into()),
    );
    assert!(matches!(
        repo.translate_packet_command_at(&original, &actor, prepare_until(), &|_| vec![])
            .await
            .unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &actor.actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    let mut regenerated = original.clone();
    for fact in regenerated
        .request
        .successor_job_events
        .iter_mut()
        .chain(&mut regenerated.request.successor_step_events)
    {
        fact.id = uuid::Uuid::new_v4();
        fact.timestamp += chrono::Duration::seconds(7);
    }
    assert!(original.same_content(&regenerated).unwrap());
    let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &regenerated).await.unwrap()
    else {
        panic!("reconciles retained original")
    };
    assert_eq!(serde_json::to_value(replayed).unwrap(), first);
    assert_eq!(facts(&db).await, before);
    let read = repo
        .packet_translation_receipt(
            &original.request.translation.basis.source,
            &stamp().actor().to_string(),
            original.idempotency_key,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), first);
    let mut another = original.clone();
    another.idempotency_key = uuid::Uuid::new_v4();
    assert!(matches!(
        execute_command(&repo, &another).await.unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &another.request.translation.basis.source,
            &stamp().actor().to_string(),
            another.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(facts(&db).await, before);
}
#[tokio::test]
async fn a_new_command_cannot_manufacture_a_receipt_for_a_legacy_translation() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let request = plant(&repo).await;
    assert!(matches!(
        translate(&repo, &request).await.unwrap(),
        Outcome::Translated { .. }
    ));
    let original = command(request);
    let before = facts(&db).await;
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Refused(_)
    ));
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &stamp().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(facts(&db).await, before);
}
#[tokio::test]
async fn a_command_over_budget_leaves_no_packet_receipt_or_fact() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let request = plant(&repo).await;
    let mut original = command(request);
    original.request.translation.successor.metadata["large"] =
        json!("x".repeat(boss_jobs::packet_budget::BUDGET));
    original.request.successor_job_events[0] = stamp().event(
        JOB_CREATED,
        serde_json::to_value(&original.request.translation.successor).unwrap(),
    );
    let before = facts(&db).await;
    assert!(matches!(
        execute_command(&repo, &original).await,
        Err(boss_jobs::packet_translation::Error::NotWritten(_))
    ));
    assert!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo.get_job(&original.request.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &stamp().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(facts(&db).await, before);
}

#[tokio::test]
async fn an_oversized_complete_receipt_is_refused_before_the_first_write() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut source = job();
    source.metadata = json!({"large":"x".repeat(650_000)});
    let mut request = plant_source(&repo, source).await;
    request.translation.successor.metadata["large"] = json!("x".repeat(190_000));
    request.successor_job_events[0] = stamp().event(
        JOB_CREATED,
        serde_json::to_value(&request.translation.successor).unwrap(),
    );
    let original = command(request);
    original.validate().unwrap();
    let before = facts(&db).await;
    let error = execute_command(&repo, &original).await.unwrap_err();
    assert!(
        matches!(error, boss_jobs::packet_translation::Error::NotWritten(_)),
        "{error:?}"
    );
    assert!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo.get_job(&original.request.translation.basis.source)
            .await
            .unwrap()
            .unwrap()
            .status,
        JobStatus::Open
    );
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &stamp().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(facts(&db).await, before);
}
#[tokio::test]
async fn reconciliation_returns_the_historical_result_after_current_rows_move() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let request = plant(&repo).await;
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records")
    };
    let mut successor = repo
        .get_job(&original.request.translation.successor.id)
        .await
        .unwrap()
        .unwrap();
    successor.title = "later, separately recorded title".into();
    repo.update_job_at(
        &successor,
        JobStatus::Open,
        stamp().timestamp,
        &[stamp().event(
            boss_jobs::events::JOB_UPDATED,
            serde_json::to_value(&successor).unwrap(),
        )],
    )
    .await
    .unwrap();
    let before = facts(&db).await;
    let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &original).await.unwrap()
    else {
        panic!("reconciles")
    };
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        serde_json::to_value(replayed).unwrap()
    );
    assert_eq!(facts(&db).await, before);
    assert_eq!(
        repo.get_job(&successor.id).await.unwrap().unwrap(),
        successor
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_identical_immutable_commands_reconcile_one_original_receipt() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let original = command(plant(&repo).await);
    let before = facts(&db).await;
    let blocker = pause(&db).await;
    let mut first = {
        let repo = repo.clone();
        let c = original.clone();
        tokio::spawn(async move { execute_command(&repo, &c).await })
    };
    waiting(&db, &mut first, "advisory", 1).await;
    let mut second = {
        let repo = repo.clone();
        let c = original.clone();
        tokio::spawn(async move { execute_command(&repo, &c).await })
    };
    waiting(&db, &mut second, "relation", 1).await;
    blocker.commit().await.unwrap();
    let CommandOutcome::Recorded(recorded) = finished(first).await.unwrap() else {
        panic!("first records")
    };
    let CommandOutcome::Reconciled(replayed) = finished(second).await.unwrap() else {
        panic!("second reconciles")
    };
    assert_eq!(
        serde_json::to_value(recorded).unwrap(),
        serde_json::to_value(replayed).unwrap()
    );
    assert_eq!(facts(&db).await - before, 8);
}
#[tokio::test]
async fn command_commit_unknown_requires_original_reconciliation_despite_a_later_not_written() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let original = command(plant(&repo).await);
    let before = facts(&db).await;
    sqlx::raw_sql("CREATE FUNCTION refuse_command_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.kind='jobs.job.translation_recorded' THEN RAISE EXCEPTION 'fixture refuses command COMMIT'; END IF; RETURN NEW; END $$; CREATE CONSTRAINT TRIGGER refuse_command_commit AFTER INSERT ON event_outbox DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_command_commit();").execute(&db.pool).await.unwrap();
    assert!(matches!(
        execute_command(&repo, &original).await,
        Err(boss_jobs::packet_translation::Error::CommitUnknown(_))
    ));
    assert_eq!(facts(&db).await, before);
    assert!(
        repo.packet_translation_receipt(
            &original.request.translation.basis.source,
            &stamp().actor().to_string(),
            original.idempotency_key
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(matches!(
        repo.translate_packet_command_at(
            &original,
            &stamp(),
            boss_events::statement_budget::after_the_measured_stall(),
            &|_| vec![]
        )
        .await,
        Err(boss_jobs::packet_translation::Error::NotWritten(_))
    ));
    // This per-call result does not settle the prior uncertain attempt.
    sqlx::query("DROP TRIGGER refuse_command_commit ON event_outbox")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Recorded(_)
    ));
    let after = facts(&db).await;
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Reconciled(_)
    ));
    assert_eq!(facts(&db).await, after);
}
#[tokio::test]
async fn immutable_translation_receipts_rebuild_twice_from_their_original_linked_facts() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let original = command(plant(&repo).await);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records")
    };
    for kind in [
        boss_jobs::packet_translation::command::LINK_EVENT,
        boss_jobs::packet_translation::command::EVENT,
    ] {
        let declared: Option<String> =
            sqlx::query_scalar("SELECT source FROM event_kinds WHERE kind_pattern=$1")
                .bind(kind)
                .fetch_optional(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            declared.as_deref(),
            Some("jobs"),
            "{kind} must be registered by the actual schema"
        );
    }
    let (kind, payload): (String, serde_json::Value) =
        sqlx::query_as("SELECT kind,payload FROM event_outbox WHERE event_id=$1")
            .bind(*receipt.state_events.last().unwrap())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(kind, boss_jobs::events::JOB_UPDATED);
    assert_eq!(
        payload,
        stamp()
            .event(
                boss_jobs::events::JOB_UPDATED,
                serde_json::to_value(&receipt.source).unwrap()
            )
            .payload,
        "canonical source event payload is unchanged"
    );
    let exact = serde_json::to_value(receipt).unwrap();
    let bus: Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
        .await
        .unwrap();
    let before = facts(&db).await;
    for _ in 0..2 {
        boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool)
            .await
            .unwrap();
        let read = repo
            .packet_translation_receipt(
                &original.request.translation.basis.source,
                &stamp().actor().to_string(),
                original.idempotency_key,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), exact);
        let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &original).await.unwrap()
        else {
            panic!("reconciles rebuilt receipt")
        };
        assert_eq!(serde_json::to_value(replayed).unwrap(), exact);
        assert_eq!(facts(&db).await, before);
    }
}

/// Construct histories as data BEFORE their one append through AuditWriter.
/// No immutable audit row is changed or deleted. Ordinary admission seeds
/// the fresh fixture projection for the real event-reference guards.
#[tokio::test]
async fn original_receipt_links_and_causal_preimages_cannot_be_replaced_by_matching_labels() {
    use boss_core::audit::AuditWriter;
    use boss_core::event::Event;
    let producer = TestDb::new().await;
    let repo = PgJobs::new(producer.pool.clone());
    let original = command(plant(&repo).await);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records")
    };
    let exact = serde_json::to_value(&receipt).unwrap();
    let rows: Vec<(
        uuid::Uuid,
        chrono::DateTime<Utc>,
        String,
        String,
        serde_json::Value,
    )> = sqlx::query_as(
        "SELECT event_id,timestamp,source,kind,payload FROM event_outbox ORDER BY id",
    )
    .fetch_all(&producer.pool)
    .await
    .unwrap();
    let original_events: Vec<_> = rows
        .into_iter()
        .map(|(id, timestamp, source, kind, payload)| Event {
            id,
            timestamp,
            source,
            kind,
            payload,
        })
        .collect();
    for mutation in [
        "positive-before",
        "missing-marker",
        "missing-link",
        "missing-state",
        "duplicate-state",
        "bad-link",
        "unreadable",
        "unknown-version",
        "unknown-field",
        "actor",
        "reordered-link",
        "paired-poststate",
        "paired-preimage",
        "positive-after",
    ] {
        let db = TestDb::new().await;
        let target = PgJobs::new(db.pool.clone());
        let mut sentinel = job();
        sentinel.title = "Projection rollback sentinel".into();
        let sentinel_fact = stamp().event(JOB_CREATED, serde_json::to_value(&sentinel).unwrap());
        assert_eq!(
            target
                .create_job_with_steps_at(
                    &sentinel,
                    &[],
                    stamp().timestamp,
                    std::slice::from_ref(&sentinel_fact),
                    &[]
                )
                .await
                .unwrap(),
            boss_jobs::Admission::Admitted
        );
        let before_steps: Vec<_> = receipt
            .steps_before
            .iter()
            .map(|row| row.step.clone())
            .collect();
        for (row, steps) in [
            (&receipt.source_before, before_steps.as_slice()),
            (
                &original.request.translation.successor,
                original.request.translation.successor_steps.as_slice(),
            ),
        ] {
            let born = original_events
                .iter()
                .find(|event| {
                    event.kind == JOB_CREATED && event.payload["id"] == json!(row.id.to_string())
                })
                .unwrap()
                .clone();
            let step_facts: Vec<_> = steps
                .iter()
                .map(|step| {
                    original_events
                        .iter()
                        .find(|event| {
                            event.kind == STEP_CREATED
                                && event.payload["id"] == json!(step.id.to_string())
                        })
                        .unwrap()
                        .clone()
                })
                .collect();
            assert_eq!(
                target
                    .create_job_with_steps_at(row, steps, stamp().timestamp, &[born], &step_facts)
                    .await
                    .unwrap(),
                boss_jobs::Admission::Admitted
            );
        }
        let source = target.get_job(&receipt.source.id).await.unwrap().unwrap();
        let steps = target.list_steps(&source.id).await.unwrap();
        let before_count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let bootstrap: std::collections::HashSet<uuid::Uuid> =
            sqlx::query_scalar("SELECT event_id FROM event_outbox")
                .fetch_all(&db.pool)
                .await
                .unwrap()
                .into_iter()
                .collect();
        let bus: Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
        let drained = boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
            .await
            .unwrap();
        assert_eq!(drained.delivered as usize, bootstrap.len());
        let mut events: Vec<_> = original_events
            .iter()
            .filter(|event| !bootstrap.contains(&event.id))
            .cloned()
            .collect();
        let source_fact = *receipt.state_events.last().unwrap();
        match mutation {
            "missing-marker" => events.retain(|event| event.id != receipt.event_id),
            "missing-link" => events.retain(|event| event.id != receipt.link_event_id),
            "missing-state" => events.retain(|event| event.id != source_fact),
            "reordered-link" => {
                let link = events
                    .iter()
                    .position(|event| event.id == receipt.link_event_id)
                    .unwrap();
                let state = events
                    .iter()
                    .position(|event| event.id == source_fact)
                    .unwrap();
                events.swap(link, state);
            }
            _ => {}
        }
        for event in &mut events {
            if event.id == receipt.event_id {
                match mutation {
                    "duplicate-state" => {
                        event.payload["state_events"][1] = event.payload["state_events"][0].clone()
                    }
                    "unreadable" => event.payload = json!({"unreadable":true}),
                    "unknown-version" => event.payload["contract_version"] = json!(99),
                    "unknown-field" => event.payload["unknown_receipt_field"] = json!(true),
                    "actor" => {
                        event.payload["_actor"] = json!("automation:another-translation-actor")
                    }
                    "paired-poststate" => event.payload["source"]["title"] = json!("forged result"),
                    "paired-preimage" => {
                        event.payload["source"]["title"] = json!("forged result");
                        event.payload["source_before"]["title"] = json!("forged result");
                    }
                    _ => {}
                }
            }
            if event.id == receipt.link_event_id {
                match mutation {
                    "bad-link" => event.payload["receipt_event_id"] = json!(uuid::Uuid::new_v4()),
                    "duplicate-state" => {
                        event.payload["state_events"][1] = event.payload["state_events"][0].clone()
                    }
                    _ => {}
                }
            }
            if event.id == source_fact && matches!(mutation, "paired-poststate" | "paired-preimage")
            {
                event.payload["title"] = json!("forged result");
            }
        }
        let writer = boss_events::PgAuditWriter::new(db.pool.clone());
        writer.write_batch(&events).await.unwrap();
        let result = boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool).await;
        if mutation.starts_with("positive-") {
            result.unwrap();
            let read = target
                .packet_translation_receipt(
                    &receipt.source.id,
                    &stamp().actor().to_string(),
                    original.idempotency_key,
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(serde_json::to_value(read).unwrap(), exact);
            assert_eq!(
                target.get_job(&sentinel.id).await.unwrap().unwrap(),
                sentinel
            );
        } else {
            let error = result.expect_err(mutation).to_string();
            println!("{mutation}: {error}");
            if mutation == "paired-preimage" {
                assert!(
                    error.contains("actual preceding source/step projection"),
                    "{error}"
                );
            }
            if mutation == "paired-poststate" {
                assert!(
                    error.contains("retained original command and fenced preimage"),
                    "{error}"
                );
            }
            assert_eq!(
                target.get_job(&source.id).await.unwrap().unwrap(),
                source,
                "{mutation} rolls back projection writes"
            );
            assert_eq!(target.list_steps(&source.id).await.unwrap(), steps);
            let after_count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
                .fetch_one(&db.pool)
                .await
                .unwrap();
            assert_eq!(after_count, before_count);
            assert!(
                target
                    .packet_translation_receipt(
                        &source.id,
                        &stamp().actor().to_string(),
                        original.idempotency_key
                    )
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn extra_state_or_receipt_markers_refuse_before_any_write() {
    for kind in [
        boss_jobs::events::JOB_UPDATED,
        boss_jobs::packet_translation::command::EVENT,
        boss_jobs::packet_translation::command::LINK_EVENT,
    ] {
        let db = TestDb::new().await;
        let repo = PgJobs::new(db.pool.clone());
        let request = plant(&repo).await;
        let original = command(request);
        let before = facts(&db).await;
        let stamp = stamp();
        let result = repo
            .translate_packet_command_at(&original, &stamp, prepare_until(), &|job| {
                vec![stamp.event(kind, serde_json::to_value(job).unwrap())]
            })
            .await;
        assert!(
            matches!(
                result,
                Err(boss_jobs::packet_translation::Error::NotWritten(_))
            ),
            "{kind}: {result:?}"
        );
        assert!(
            repo.get_job(&original.request.translation.successor.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            repo.get_job(&original.request.translation.basis.source)
                .await
                .unwrap()
                .unwrap()
                .status,
            JobStatus::Open
        );
        assert_eq!(facts(&db).await, before);
    }
}
#[tokio::test]
async fn unknown_commands_and_nil_identity_refuse_without_writes() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let request = plant(&repo).await;
    let original = command(request);
    let before = facts(&db).await;
    for version in [0, 2] {
        let mut changed = original.clone();
        changed.contract_version = version;
        assert!(matches!(
            execute_command(&repo, &changed).await,
            Err(boss_jobs::packet_translation::Error::NotWritten(_))
        ));
    }
    let mut changed = original.clone();
    changed.idempotency_key = uuid::Uuid::nil();
    assert!(matches!(
        execute_command(&repo, &changed).await,
        Err(boss_jobs::packet_translation::Error::NotWritten(_))
    ));
    for path in ["outer", "request", "terminal"] {
        let mut wire = serde_json::to_value(&original).unwrap();
        match path {
            "outer" => wire["unknown"] = json!(true),
            "request" => wire["request"]["unknown"] = json!(true),
            "terminal" => wire["request"]["translation"]["terminal"]["unknown"] = json!(true),
            _ => unreachable!(),
        }
        assert!(
            serde_json::from_value::<TranslationCommand>(wire).is_err(),
            "{path}"
        );
    }
    assert_eq!(facts(&db).await, before);
}

#[tokio::test]
async fn historical_opaque_metadata_and_ordinary_state_keys_are_not_translation_links() {
    let mut refused = Vec::new();
    for shape in ["metadata-only", "ordinary-string", "ordinary-object"] {
        let db = TestDb::new().await;
        let repo = PgJobs::new(db.pool.clone());
        let mut original = job();
        original.metadata = json!({"_translation_receipt_event_id":{"contract_version":1,"arbitrary":"historical data"}});
        let mut fact = stamp().event(JOB_CREATED, serde_json::to_value(&original).unwrap());
        match shape {
            "ordinary-string" => {
                fact.payload["_translation_receipt_event_id"] = json!(uuid::Uuid::new_v4())
            }
            "ordinary-object" => {
                fact.payload["_translation_receipt_event_id"] = json!({"contract_version":1,"receipt_event_id":uuid::Uuid::new_v4(),"arbitrary":"historical data"})
            }
            _ => {}
        }
        assert_eq!(
            repo.create_job_with_steps_at(&original, &[], stamp().timestamp, &[fact], &[])
                .await
                .unwrap(),
            boss_jobs::Admission::Admitted
        );
        let bus: Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
        boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
            .await
            .unwrap();
        match boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool).await {
            Ok(_) => assert_eq!(repo.get_job(&original.id).await.unwrap().unwrap(), original),
            Err(error) => {
                println!("{shape}: {error}");
                refused.push(shape);
            }
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM packet_translation_receipts")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            count, 0,
            "{shape} does not mint an original command receipt"
        );
    }
    assert!(
        refused.is_empty(),
        "historical opaque facts cannot acquire new receipt obligations: {refused:?}"
    );
}

#[tokio::test]
async fn materialized_event_partition_must_match_rows_before_any_write() {
    use boss_core::partition::Partition;
    let mut accepted = Vec::new();
    for side in ["admission", "source"] {
        let db = TestDb::new().await;
        let repo = PgJobs::new(db.pool.clone());
        let mut request = plant(&repo).await;
        let mut execution = stamp();
        if side == "admission" {
            request.successor_job_events[0].payload["_partition"] = json!("simulated");
            request.successor_job_events[0].payload["_simulated"] = json!(true);
        } else {
            execution = execution.with_partition(Partition::Simulated);
        }
        let original = command(request);
        let before = facts(&db).await;
        let result = repo
            .translate_packet_command_at(&original, &execution, prepare_until(), &|job| {
                vec![execution.event(JOB_CLOSED, json!({"id":job.id.to_string()}))]
            })
            .await;
        if matches!(
            result,
            Err(boss_jobs::packet_translation::Error::NotWritten(_))
        ) {
            assert!(
                repo.get_job(&original.request.translation.successor.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(facts(&db).await, before);
        } else {
            println!("{side}: {result:?}");
            accepted.push(side);
        }
    }
    assert!(
        accepted.is_empty(),
        "contradictory event partition would make replay differ from rows: {accepted:?}"
    );
}
#[tokio::test]
async fn a_correctly_stamped_non_real_successor_preserves_its_partition() {
    use boss_core::partition::Partition;
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let mut request = plant(&repo).await;
    request.translation.successor.partition = Partition::Simulated;
    let admission = stamp().with_partition(Partition::Simulated);
    request.successor_job_events = vec![admission.event(
        JOB_CREATED,
        serde_json::to_value(&request.translation.successor).unwrap(),
    )];
    request.successor_step_events = request
        .translation
        .successor_steps
        .iter()
        .map(|step| admission.event(STEP_CREATED, step_state_payload(step)))
        .collect();
    let original = command(request);
    let CommandOutcome::Recorded(receipt) = execute_command(&repo, &original).await.unwrap() else {
        panic!("records correctly stamped data")
    };
    assert_eq!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .unwrap()
            .partition,
        Partition::Simulated
    );
    assert_eq!(receipt.source.partition, Partition::Real);
    let exact = serde_json::to_value(receipt).unwrap();
    let bus: Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 1000)
        .await
        .unwrap();
    boss_jobs::rebuild::rebuild_jobs_and_steps(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        repo.get_job(&original.request.translation.successor.id)
            .await
            .unwrap()
            .unwrap()
            .partition,
        Partition::Simulated
    );
    let CommandOutcome::Reconciled(replayed) = execute_command(&repo, &original).await.unwrap()
    else {
        panic!("reconciles")
    };
    assert_eq!(serde_json::to_value(replayed).unwrap(), exact);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_expired_original_receipt_read_leaves_the_native_relation_queue() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let original = command(plant(&repo).await);
    let before = facts(&db).await;
    let mut blocker = db.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE packet_translation_receipts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + boss_events::statement_budget::MEASURED_STALL * 6;
    let mut reading = {
        let repo = repo.clone();
        let command = original.clone();
        tokio::spawn(async move {
            repo.translate_packet_command_at(&command, &stamp(), deadline, &|_| vec![])
                .await
        })
    };
    waiting(&db, &mut reading, "relation", 1).await;
    let error = tokio::time::timeout(boss_events::statement_budget::FIXTURE_BUDGET, reading)
        .await
        .expect("original preparation deadline answers within the canonical fixture budget")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(error, boss_jobs::packet_translation::Error::NotWritten(_)),
        "{error:?}"
    );
    let cleared=tokio::time::timeout(boss_events::statement_budget::MEASURED_STALL,async {
        loop {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid WHERE a.datname=current_database() AND NOT l.granted AND l.relation='packet_translation_receipts'::regclass")
                .fetch_one(&db.pool).await.unwrap();
            if count==0 {break;}
            tokio::task::yield_now().await;
        }
    }).await;
    assert!(
        cleared.is_ok(),
        "the caller timed out, but its receipt SELECT is still queued behind the held native table"
    );
    assert_eq!(facts(&db).await, before);
    blocker.rollback().await.unwrap();
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Recorded(_)
    ));
    assert!(matches!(
        execute_command(&repo, &original).await.unwrap(),
        CommandOutcome::Reconciled(_)
    ));
}
