//! The retirement guard holds the records it judges until the caller's
//! transaction ends. The fixture uses a worker-local scratch database.

use std::time::Duration;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::changes_alarm_retirement::{CAR_KEY, SCOPE, StaleReason};
use boss_jobs::postgres::lock_stale_changes_alarm_in_tx;
use boss_jobs::{JobsRepository, PgJobs};
use boss_testing::TestDb;
use chrono::NaiveDate;
use serde_json::json;

const REVIEWED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const REPAIRED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const VERDICT_AT: &str = "2026-11-27T22:05:00+00:00";

struct Fixture {
    alarm: JobId,
    car: JobId,
    run: JobId,
    review: Step,
}

fn job(kind: &str, subject: Subject) -> Job {
    let mut packet = Job::new(
        kind,
        subject,
        kind,
        "fixture",
        Priority::Urgent,
        NaiveDate::from_ymd_opt(2026, 11, 27).unwrap(),
    );
    packet.status = JobStatus::Open;
    packet
}

async fn plant(repo: &PgJobs, opened_by: &str) -> Fixture {
    let car = job("ship-a-change", Subject::new("custom", "source"));
    let car_id = car.id.to_string();
    let run = job("agent-run", Subject::new("custom", &car_id)).with_metadata(json!({
        "packet": car_id, "step": "review",
        "review": {
            "car": car_id, "verdict": "changes", "reviewed_sha": REVIEWED, "at": VERDICT_AT,
        }
    }));
    let alarm = job("backlog-item", Subject::new("custom", &car_id)).with_metadata(json!({
        "scope": SCOPE, (CAR_KEY): car_id, "car": car_id, "review_run": run.id,
        "reviewed_sha": REVIEWED, "verdict_at": VERDICT_AT, "opened_by": opened_by,
    }));
    for packet in [&car, &run, &alarm] {
        repo.create_job(packet).await.unwrap();
    }
    let mut review = Step::new(car.id, "task", "Review", 0);
    review.spec_slug = Some("review".into());
    review.status = StepStatus::Active;
    review.metadata = json!({"hold": "independent review", "hold_sha": REPAIRED});
    repo.add_step(&review).await.unwrap();
    Fixture {
        alarm: alarm.id,
        car: car.id,
        run: run.id,
        review,
    }
}

const RAISER: &str = "automation:rule:a-changes-held-car-is-returned-and-alarmed-until-repaired";

#[tokio::test]
async fn a_locked_guard_keeps_the_review_head_stable_until_the_transaction_ends() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let fixture = plant(&repo, RAISER).await;
    let mut tx = db.pool.begin().await.unwrap();
    let actual =
        lock_stale_changes_alarm_in_tx(&mut tx, &fixture.alarm, &fixture.car, &fixture.run)
            .await
            .unwrap();
    assert_eq!(actual, Some(StaleReason::HeldHeadChanged));
    let guard_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let step_id = fixture.review.id;
    let writer_repo = PgJobs::new(db.pool.clone());
    let writer = tokio::spawn(async move {
        let stamp = EventStamp::new("fixture", ActorId::automation("fixture"));
        let patch = json!({"hold_sha": REVIEWED});
        writer_repo
            .merge_step_metadata_at(&step_id, patch.as_object().unwrap(), &stamp)
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(guard_pid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the live metadata writer must wait on the guard transaction");
    tx.commit().await.unwrap();
    let written = writer.await.unwrap();
    assert_eq!(written.metadata["hold_sha"], REVIEWED);

    let mut tx = db.pool.begin().await.unwrap();
    let actual =
        lock_stale_changes_alarm_in_tx(&mut tx, &fixture.alarm, &fixture.car, &fixture.run)
            .await
            .unwrap();
    assert_eq!(actual, None);
    assert_eq!(
        repo.get_job(&fixture.alarm).await.unwrap().unwrap().status,
        JobStatus::Open
    );
}

#[tokio::test]
async fn a_different_review_row_cannot_qualify_the_alarm() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let fixture = plant(&repo, RAISER).await;
    let mut foreign_run = repo.get_job(&fixture.run).await.unwrap().unwrap();
    foreign_run.id = JobId::new();
    repo.create_job(&foreign_run).await.unwrap();
    let mut tx = db.pool.begin().await.unwrap();

    let actual =
        lock_stale_changes_alarm_in_tx(&mut tx, &fixture.alarm, &fixture.car, &foreign_run.id)
            .await
            .unwrap();
    assert_eq!(actual, None);
}

#[tokio::test]
async fn identical_alarm_metadata_cannot_substitute_for_the_admitted_raiser() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let fixture = plant(&repo, "agent-codex").await;
    let mut tx = db.pool.begin().await.unwrap();

    let actual =
        lock_stale_changes_alarm_in_tx(&mut tx, &fixture.alarm, &fixture.car, &fixture.run)
            .await
            .unwrap();
    assert_eq!(actual, None);
}
