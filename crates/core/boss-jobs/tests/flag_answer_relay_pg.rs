//! The flag answer and its relay wake commit together (8f1389d2).

use std::sync::Arc;

use axum::http::StatusCode;
use boss_core::port::EventBus;
use boss_jobs::JobsRepository;
use boss_jobs::flags::CLEARED;
use boss_testing::RecordingEventBus;
use serde_json::{Value, json};

#[path = "support/flag_answer_fixture.rs"]
mod fixture;

use fixture::{answer_uri, app_with, flagged, job_id, send, user};

#[tokio::test]
async fn a_committed_flag_answer_leaves_one_wake_after_the_api_is_gone() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let api_bus = RecordingEventBus::new();
    let app = app_with(jobs.clone(), api_bus.clone());
    let flag = flagged(&app, &jobs).await;
    let before = jobs.get_job(&job_id()).await.unwrap().unwrap().metadata;
    let build = jobs.list_steps(&job_id()).await.unwrap().remove(0);
    let wait = json!({
        "on": "person", "id": "emp-david", "since": "2026-12-28T10:00:00Z",
        "why": "waiting for the flag's answer", "flag": flag,
    });
    let patch = serde_json::Map::from_iter([("waiting_on".into(), wait.clone())]);
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::Automation("test".into()),
    );
    jobs.merge_step_metadata_at(&build.id, &patch, &stamp)
        .await
        .unwrap();

    sqlx::query(
        "ALTER TABLE event_outbox ADD CONSTRAINT refuse_flag_wake CHECK (kind <> 'jobs.flag.cleared')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let (status, body) = send(
        &app,
        &user("emp-david"),
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        jobs.get_job(&job_id()).await.unwrap().unwrap().metadata,
        before,
        "a refused wake rolls the answer back"
    );
    sqlx::query("ALTER TABLE event_outbox DROP CONSTRAINT refuse_flag_wake")
        .execute(&db.pool)
        .await
        .unwrap();

    let (status, body) = send(
        &app,
        &user("emp-david"),
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["event_staged"], true, "{body}");
    assert_eq!(body["event_published"], false, "{body}");
    let (status, duplicate) = send(
        &app,
        &user("emp-david"),
        "POST",
        &answer_uri(&flag),
        Some(json!({ "kind": "approve" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    drop(app);

    let wake: Vec<Value> = sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = $1")
        .bind(CLEARED)
        .fetch_all(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        wake.len(),
        1,
        "the committed answer must leave a relay wake"
    );
    assert!(api_bus.events_by_kind(CLEARED).is_empty());
    let decision_key = body["decision_key"].as_str().unwrap();
    let job = jobs.get_job(&job_id()).await.unwrap().unwrap();
    assert_eq!(job.metadata[decision_key]["flag_id"], flag);
    assert_eq!(wake[0]["flag_id"], flag);
    assert_eq!(wake[0]["decision_key"], decision_key);
    assert_eq!(wake[0]["decision"], job.metadata[decision_key]);
    let step = jobs.get_step(&build.id).await.unwrap().unwrap();
    assert_eq!(step.metadata["waiting_on"], wait, "the relay owns the wake");

    let recovered_bus = RecordingEventBus::new();
    let relay: Arc<dyn EventBus> = recovered_bus.clone();
    for _ in 0..2 {
        boss_events::outbox::drain_outbox_once(&db.pool, &relay, 100)
            .await
            .unwrap();
    }
    let delivered = recovered_bus.events_by_kind(CLEARED);
    assert_eq!(delivered.len(), 1, "one wake despite a second relay pass");
    assert_eq!(delivered[0].payload, wake[0]);
}
