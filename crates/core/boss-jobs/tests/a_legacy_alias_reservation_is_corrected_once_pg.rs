//! The one correction of a legacy alias reservation, on Postgres (backlog
//! c3e83668, design 2b3a267e Q1): what the in-memory door tests cannot
//! prove. The reservation, the record that spends the approval and both
//! events are ONE transaction; whatever moves the step or withdraws the
//! approval while the write waits is seen, and refuses; two senders write
//! it once; and the log rebuilds the same step and the same record. The
//! approvals are fixtures.

use boss_core::actor::ActorId;
use boss_core::job::{
    Assurance, Job, JobId, JobStatus, Priority, SignOffStamp, Step, StepStatus, Subject,
    step_shape_hash,
};
use boss_core::publisher::EventStamp;
use boss_jobs::release_reservation::{Ask, CORRECTION_KIND, IdentityEvidence, Outcome};
use boss_jobs::{JobsRepository, PgJobs};
use boss_testing::TestDb;
use serde_json::{Value, json};

const ALIAS: &str = "codex@login.example";
const OWNER: &str = "agent-codex";
const HEAD: &str = "1111111111111111111111111111111111111111";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("a-fixture".into()))
}

struct World {
    db: TestDb,
    jobs: PgJobs,
    step: Step,
}

async fn filed(jobs: &PgJobs, kind: &str, status: JobStatus, step: &mut Step) -> JobId {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "s"),
        "a packet",
        "emp-david",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap(),
    );
    job.status = status;
    step.job_id = job.id;
    let s = stamp();
    let created = s.event(
        boss_jobs::events::JOB_CREATED,
        serde_json::to_value(&job).unwrap(),
    );
    jobs.create_job_at(&job, s.timestamp, &[created])
        .await
        .unwrap();
    let created = s.event(
        boss_jobs::events::STEP_CREATED,
        serde_json::to_value(&*step).unwrap(),
    );
    jobs.add_step_at(step, s.timestamp, &[created])
        .await
        .unwrap();
    job.id
}

/// A car reserved for an alias, and the founder's approval of moving it.
async fn world() -> (World, Ask) {
    let db = TestDb::new().await;
    let jobs = PgJobs::new(db.pool.clone());
    let mut step = Step::new(JobId::new(), "task", boss_jobs::car::REVIEW, 0);
    step.spec_slug = Some("review".into());
    step.status = StepStatus::Active;
    step.metadata = json!({"hold": "waits for its review ", "hold_sha": HEAD, "releaser": ALIAS,
        "agent_run": "the reviewer", "procedure": "kept"});
    let car = filed(&jobs, "ship-a-change", JobStatus::Open, &mut step).await;
    let (_, version) = jobs.get_step_versioned(&step.id).await.unwrap().unwrap();
    let words = json!({
        "car_id": car, "review_step_id": step.id, "old_releaser": ALIAS,
        "hold_reason": "waits for its review ", "hold_sha": HEAD,
        "step_version": version.scoped_token(&car, &step.id), "new_releaser": OWNER,
        "expires_at": "2999-01-01T00:00:00Z", "why": "a fixture", "decision": "approved",
    });
    let title = "Approve reserving the car";
    let mut approve = Step::new(JobId::new(), "sign-off", title, 1);
    approve.spec_slug = Some("approve".into());
    approve.status = StepStatus::Completed;
    approve.assurance_required = Some(Assurance::Presence);
    approve.sign_offs_required = vec!["platform-admin".into()];
    approve.sign_offs = vec![SignOffStamp {
        authority_id: "emp-david".into(),
        role: "platform-admin".into(),
        stamped_at: "2026-12-16T12:00:00Z".parse().unwrap(),
        shape_hash: step_shape_hash(title, &words),
        assurance: Assurance::Presence,
        presence_nonce: Some("nonce".into()),
        voided_at: None,
        voided_by_event: None,
    }];
    approve.metadata = words;
    let approval = filed(&jobs, CORRECTION_KIND, JobStatus::Closed, &mut approve).await;
    let now = "2026-12-16T13:00:00Z".parse().unwrap();
    let ask = Ask {
        car,
        step: step.id,
        approval: *approval.inner().as_uuid(),
        approvers: vec!["emp-david".into()],
        identity: Ok(IdentityEvidence {
            alias: ALIAS.into(),
            agent: OWNER.into(),
            agents_read: 1,
            no_person_beside: "emp-david".into(),
            read_at: now,
            agents_digest: "digest".into(),
        }),
        now,
        by: "agent-claude".into(),
    };
    // The step as stored, so later comparisons are of two reads.
    let step = jobs.get_step(&step.id).await.unwrap().unwrap();
    (World { db, jobs, step }, ask)
}

impl World {
    async fn correct(&self, ask: &Ask) -> Outcome {
        self.jobs
            .correct_release_reservation_at(ask, &stamp())
            .await
            .unwrap()
    }
    async fn now(&self) -> Step {
        self.jobs.get_step(&self.step.id).await.unwrap().unwrap()
    }
    async fn kinds(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT kind FROM event_outbox ORDER BY id")
            .fetch_all(&self.db.pool)
            .await
            .unwrap()
    }
    async fn records(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM step_first_records")
            .fetch_one(&self.db.pool)
            .await
            .unwrap()
    }
    /// Nothing landed: the step, its record and the log are as they were.
    async fn untouched(&self, events: usize) {
        assert_eq!(self.now().await, self.step);
        assert_eq!(self.records().await, 0);
        assert_eq!(self.kinds().await.len(), events);
    }
}

fn refused(outcome: Outcome) -> String {
    match outcome {
        Outcome::Refused(why) => why,
        other => panic!("this must be refused, not {other:?}"),
    }
}

#[tokio::test]
async fn a_correction_is_one_transaction_that_replays_and_rebuilds_the_same() {
    let (w, ask) = world().await;
    let events = w.kinds().await.len();
    let Outcome::Corrected(record) = w.correct(&ask).await else {
        panic!("the approved correction lands")
    };
    let after = w.now().await;
    let mut expected = w.step.clone();
    expected.metadata["releaser"] = json!(OWNER);
    expected.metadata["releaser_correction"] = record.value.clone();
    assert_eq!(after, expected, "no other field of the step moved");
    assert_eq!(
        w.kinds().await[events..],
        ["jobs.step.first_recorded", "jobs.step.updated"]
    );

    // Lost answer: the same approval, with no registry read behind it.
    let blind = Ask {
        identity: Err("no registry was read".into()),
        ..ask.clone()
    };
    assert_eq!(w.correct(&blind).await, Outcome::Replayed(record.clone()));
    let other = Ask {
        approval: *w.step.job_id.inner().as_uuid(),
        ..ask.clone()
    };
    assert!(refused(w.correct(&other).await).contains("takes one correction"));
    // The record is immutable to every other writer.
    let erase = json!({"releaser_correction": null});
    let erased = w
        .jobs
        .merge_step_metadata_at(&w.step.id, erase.as_object().unwrap(), &stamp())
        .await;
    assert!(erased.is_err(), "a first record is never erased");
    assert_eq!(w.now().await, after);
    assert_eq!(w.kinds().await.len(), events + 2);

    let bus: std::sync::Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&w.db.pool, &bus, 500)
        .await
        .unwrap();
    boss_jobs::rebuild::rebuild_jobs_and_steps(&w.db.pool)
        .await
        .unwrap();
    assert_eq!(w.now().await, after, "the log rebuilds the corrected step");
    assert_eq!(w.correct(&blind).await, Outcome::Replayed(record));
}

#[tokio::test]
async fn a_refusal_and_a_failed_write_leave_nothing_and_the_retry_lands() {
    let (w, ask) = world().await;
    let events = w.kinds().await.len();
    let late = Ask {
        now: "2999-01-01T00:00:00Z".parse().unwrap(),
        ..ask.clone()
    };
    assert!(refused(w.correct(&late).await).contains("expired"));
    let stranger = Ask {
        approvers: vec!["emp-another".into()],
        ..ask.clone()
    };
    assert!(refused(w.correct(&stranger).await).contains("not among the approvers"));
    let mut swapped = ask.clone();
    if let Ok(identity) = swapped.identity.as_mut() {
        identity.agent = "agent-claude".into();
    }
    assert!(refused(w.correct(&swapped).await).contains("not the ones this approval names"));
    let absent = Ask {
        approval: uuid::Uuid::new_v4(),
        ..ask.clone()
    };
    assert!(refused(w.correct(&absent).await).contains("names no packet"));
    w.untouched(events).await;

    // The LAST write of the transaction fails: the reservation, the
    // record and the first event go with it.
    for sql in [
        "CREATE FUNCTION refuse_state() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'the log is full'; END$$",
        "CREATE TRIGGER refuse_state BEFORE INSERT ON event_outbox FOR EACH ROW \
         WHEN (NEW.kind = 'jobs.step.updated') EXECUTE FUNCTION refuse_state()",
    ] {
        sqlx::query(sql).execute(&w.db.pool).await.unwrap();
    }
    let failed = w.jobs.correct_release_reservation_at(&ask, &stamp()).await;
    assert!(failed.is_err(), "{failed:?}");
    w.untouched(events).await;
    sqlx::query("DROP TRIGGER refuse_state ON event_outbox")
        .execute(&w.db.pool)
        .await
        .unwrap();
    assert!(matches!(w.correct(&ask).await, Outcome::Corrected(_)));
}

#[tokio::test]
async fn two_senders_at_once_spend_the_approval_once() {
    let (w, ask) = world().await;
    let events = w.kinds().await.len();
    let (a, b) = tokio::join!(w.correct(&ask), w.correct(&ask));
    assert!(
        matches!(
            (&a, &b),
            (Outcome::Corrected(_), Outcome::Replayed(_))
                | (Outcome::Replayed(_), Outcome::Corrected(_))
        ),
        "{a:?} {b:?}"
    );
    assert_eq!(w.records().await, 1);
    assert_eq!(w.kinds().await.len(), events + 2);
}

/// Wait until some backend waits on a lock, so the write is known to have
/// reached the row this test holds.
async fn blocked(pool: &sqlx::PgPool) {
    for _ in 0..500 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the correction never waited on the held row");
}

/// A step write, a cancelled approval or a closed car that is already in
/// its own transaction when the correction arrives is waited for and then
/// judged, never written past.
#[tokio::test]
async fn what_commits_while_the_correction_waits_is_judged() {
    for (sql, of_approval, says) in [
        (
            "UPDATE steps SET metadata = metadata || '{\"releaser\":\"emp-david\"}' WHERE job_id = $1",
            false,
            "names the reservation",
        ),
        (
            "UPDATE steps SET updated_at = now() WHERE job_id = $1",
            false,
            "names the step version",
        ),
        (
            "UPDATE steps SET status = 'completed' WHERE job_id = $1",
            false,
            "is finished",
        ),
        (
            "UPDATE jobs SET status = 'cancelled' WHERE id = $1",
            true,
            "is cancelled",
        ),
        (
            "UPDATE jobs SET status = 'cancelled' WHERE id = $1",
            false,
            "is not an open ship-a-change",
        ),
    ] {
        let (w, ask) = world().await;
        let events = w.kinds().await.len();
        let id = if of_approval {
            ask.approval
        } else {
            *ask.car.inner().as_uuid()
        };
        let mut other = w.db.pool.begin().await.unwrap();
        sqlx::query(sql)
            .bind(id)
            .execute(&mut *other)
            .await
            .unwrap();
        let (outcome, ()) = tokio::join!(w.correct(&ask), async {
            blocked(&w.db.pool).await;
            other.commit().await.unwrap();
        });
        let why = refused(outcome);
        assert!(why.contains(says), "{sql}: {why}");
        assert_eq!(w.records().await, 0, "{sql}");
        assert_eq!(w.kinds().await.len(), events, "{sql}");
        let after: Value = w.now().await.metadata;
        assert_ne!(after["releaser"], OWNER, "{sql}");
    }
}
