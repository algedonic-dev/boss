//! `GET /api/yard/status` asks its reads in two lanes (backlog aad6c5db),
//! so one page wants two connections of the pool where it wanted one. No
//! read may hold a connection while it waits for another: with a pool of
//! one, and more pages open than it has connections, every page answers,
//! and answers what a page alone does.
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use boss_core::job::{Job, JobStatus, Priority, Subject};
use boss_jobs::cadence::PgCadence;
use boss_jobs::{JobsRepository, PgJobs};
use boss_testing::TestDb;
use serde_json::{Value, json};
use tower::ServiceExt;

fn app(pool: &sqlx::PgPool) -> axum::Router {
    let bus = boss_testing::RecordingEventBus::new();
    let mut state = boss_jobs::http::JobsApiState::minimal(
        Arc::new(PgJobs::new(pool.clone())),
        bus.clone(),
        boss_core::publisher::DomainPublisher::new(bus, "jobs"),
        Arc::new(boss_policy_client::PermissivePolicyClient),
        Arc::new(boss_clock_client::FixedClockClient::new(
            boss_clock_client::ClockNow {
                now: "2026-12-28T12:00:00Z".parse().unwrap(),
                simulated: false,
                epoch_start: None,
                epoch_end: None,
                paused: false,
                restart_in_progress: false,
                warp_factor: None,
            },
        )),
    );
    state.cadence = Some(Arc::new(PgCadence::new(pool.clone())));
    state.stations = Some(Arc::new(boss_jobs::PgStations::new(pool.clone())));
    boss_jobs::http::router(state)
}

async fn yard(app: &axum::Router) -> Value {
    let user = json!({"id":"agent-test","role":"platform-admin","access_tier":"operator"});
    let request = Request::builder()
        .uri("/api/yard/status")
        .header("x-boss-user", user.to_string())
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    let mut body: Value = serde_json::from_slice(&bytes).unwrap();
    body.as_object_mut().unwrap().remove("read_ms").unwrap();
    body
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_opened_together_on_a_pool_of_one_all_answer_alike() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    for (kind, status, metadata) in [
        ("pr-train", JobStatus::Open, json!({})),
        ("pr-train", JobStatus::Closed, json!({"outcome":"arrived"})),
        ("ship-a-change", JobStatus::Open, json!({"branch":"fix/a"})),
        ("gate-run", JobStatus::Open, json!({"branch":"fix/a"})),
        (
            "gate-run",
            JobStatus::Closed,
            json!({"branch":"fix/b","hold":"a review"}),
        ),
    ] {
        let mut row = Job::new(
            kind,
            Subject::new("custom", "yard"),
            format!("a {kind}"),
            "agent-test",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        );
        row.status = status;
        row.closed_on = (status == JobStatus::Closed).then_some(row.opened_on);
        row.metadata = metadata;
        repo.create_job(&row).await.unwrap();
    }
    let alone = yard(&app(&db.pool)).await;
    assert_eq!(alone["trains"].as_array().map(Vec::len), Some(1), "{alone}");
    assert_eq!(alone["recent"].as_array().map(Vec::len), Some(1), "{alone}");

    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(60))
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let app = app(&one);
    for body in futures::future::join_all((0..6).map(|_| yard(&app))).await {
        assert_eq!(body, alone);
    }
}
