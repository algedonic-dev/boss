//! The retirement guard holds the records it judges until the caller's
//! transaction ends. The fixture uses a worker-local scratch database.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::changes_alarm_retirement::{CAR_KEY, SCOPE, StaleReason};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::postgres::lock_stale_changes_alarm_in_tx;
use boss_jobs::{JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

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
const SWEEP: &str = "rule:a-superseded-changes-alarm-is-retired";

fn app(repo: Arc<PgJobs>) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
    let policy = FakePolicyClient::builder()
        .allow(
            "platform-admin",
            Action::Update,
            Resource::step(),
            Scope::All,
        )
        .build();
    router(JobsApiState::minimal(
        repo,
        bus,
        publisher,
        Arc::new(policy),
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

async fn request(app: Router, step: &Step, fixture: &Fixture, actor: &str) -> (StatusCode, String) {
    let body = json!({
        "car": fixture.car, "review": fixture.run, "reason": "held_head_changed",
        "assignee_id": step.assignee_id,
    });
    let response = app
        .oneshot(
            Request::post(format!(
                "/api/jobs/{}/steps/{}/retire-changes-alarm",
                fixture.alarm, step.id
            ))
            .header("content-type", "application/json")
            .header(
                "x-boss-user",
                json!({
                    "id": actor, "role": "platform-admin", "access_tier": "operator",
                    "territory_account_ids": [], "direct_report_ids": []
                })
                .to_string(),
            )
            .body(Body::from(body.to_string()))
            .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn the_sweep_completes_only_a_current_alarm_and_records_the_reason_once() {
    let db = TestDb::new().await;
    let repo = Arc::new(PgJobs::new(db.pool.clone()));
    let fixture = plant(repo.as_ref(), RAISER).await;
    let mut triage = Step::new(fixture.alarm, "task", "Triage", 0);
    triage.spec_slug = Some("triage".into());
    triage.status = StepStatus::Ready;
    repo.add_step(&triage).await.unwrap();
    let app = app(repo.clone());

    assert_eq!(
        request(app.clone(), &triage, &fixture, "emp-david").await.0,
        StatusCode::FORBIDDEN
    );
    let stamp = EventStamp::new("fixture", ActorId::automation("fixture"));
    for (head, expected) in [(REVIEWED, StatusCode::CONFLICT), (REPAIRED, StatusCode::OK)] {
        let patch = json!({"hold_sha": head});
        repo.merge_step_metadata_at(&fixture.review.id, patch.as_object().unwrap(), &stamp)
            .await
            .unwrap();
        let (status, body) = request(app.clone(), &triage, &fixture, SWEEP).await;
        assert_eq!(status, expected, "{body}");
        let row = repo.get_step(&triage.id).await.unwrap().unwrap();
        if expected == StatusCode::CONFLICT {
            assert_eq!(row.status, StepStatus::Ready);
            assert!(row.metadata.get("disposition").is_none());
        } else {
            assert_eq!(row.status, StepStatus::Completed);
            assert_eq!(row.metadata["disposition"], "stale");
            assert_eq!(
                row.metadata["changes_alarm_retirement"]["reason"],
                "held_head_changed"
            );
        }
    }
    let (status, body) = request(app, &triage, &fixture, SWEEP).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["outcome"],
        "replayed"
    );
}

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
