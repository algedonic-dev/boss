//! Layer 4: a `backlog-item` whose change is live and which owes a reading
//! over time waits for the END of that window, then stands ready (design
//! 236e5c94, backlog c1203e84).
//!
//! The defect, measured 2026-12-29: aad6c5db stood at a ready `build` for
//! the day its change had to be watched, was handed to three builders with
//! nothing to build, and, being urgent, refused ordinary builds by name.
//!
//! Driven through the real router against the real platform bundle, with
//! the clock rule's own judgement (`required_observation::writes`) standing
//! where the dispatcher's handler stands.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_jobs::required_observation::{KEY, OPEN, writes};
use boss_jobs::{InMemoryJobs, JobsRepository};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::backlog_item_build_waits_for_its_cars_proof::{
    admin_header, app, read, routed_to_build, send, step_of, try_complete,
};

/// A landed car answering `item`, its `proven` completed at `proven_at`.
async fn proven_car(jobs: &InMemoryJobs, item: &str, proven_at: DateTime<Utc>) -> JobId {
    let mut car = Job::new(
        "ship-a-change",
        Subject::new("custom", "fix/a"),
        "Backlog item: fix/a",
        "emp-bootstrap-admin",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    car.status = JobStatus::Closed;
    car.metadata = json!({ "branch": "fix/a", "merged": "true", "outcome": "merged",
                           "backlog_item": item });
    jobs.create_job(&car).await.expect("create the car");
    let mut step = Step::new(car.id, "task", "proven", 0);
    step.spec_slug = Some("proven".into());
    step.status = StepStatus::Completed;
    step.completed_at = Some(proven_at);
    jobs.add_step(&step).await.expect("add its step");
    car.id
}

fn window(receipt: impl std::fmt::Display, started: DateTime<Utc>, seconds: i64) -> Value {
    json!({ "disposition": "observe", "observation_receipt": receipt.to_string(),
            "observation_started_at": started.to_rfc3339(),
            "observation_seconds": seconds.to_string() })
}

fn status<'a>(item: &'a Value, slug: &str) -> &'a str {
    step_of(item, slug)["status"].as_str().unwrap_or_default()
}

/// The clock handler's one write, at `now`.
async fn tick(app: &axum::Router, id: &str, now: DateTime<Utc>) {
    let item = read(app, id).await;
    let build = &step_of(&item, "build")["metadata"];
    let Some(patch) = writes(&item["metadata"], build, now).expect("the window reads") else {
        return;
    };
    let (code, body) = send(
        app,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/jobs/{id}/metadata"))
            .header("content-type", "application/json")
            .header("x-boss-user", admin_header())
            .body(Body::from(patch.to_string()))
            .unwrap(),
    )
    .await;
    assert!(code.is_success(), "{code}: {body}");
}

/// The `closed` terminal stands ready and, completed as the dispatcher
/// completes it, closes the item as done.
async fn closes(app: &axum::Router, id: &str) {
    let item = read(app, id).await;
    assert_eq!(status(&item, "closed"), "ready", "{item}");
    let (code, body) = try_complete(app, id, &item, "closed", json!({})).await;
    assert!(code.is_success(), "{code}: {body}");
    let item = read(app, id).await;
    assert_eq!(item["status"], "closed", "{item}");
    assert_eq!(item["metadata"]["outcome"], "completed");
}

/// Routed, live, and waiting on a window of `seconds` that began `ago`.
async fn waiting(
    ago: Duration,
    seconds: i64,
) -> (axum::Router, String, std::sync::Arc<InMemoryJobs>) {
    let (app, jobs) = app();
    let (id, item) = routed_to_build(&app).await;
    let started = Utc::now() - ago;
    let car = proven_car(&jobs, &id, started).await;
    let (code, body) = try_complete(&app, &id, &item, "build", window(car, started, seconds)).await;
    assert!(code.is_success(), "{code}: {body}");
    (app, id, jobs)
}

#[tokio::test]
async fn the_reading_is_nobodys_work_until_its_window_has_ended() {
    let (app, id, _jobs) = waiting(Duration::hours(1), 86_400).await;
    let item = read(&app, &id).await;
    assert_eq!(item["status"], "open", "an owed reading closes nothing");
    assert_eq!(status(&item, "observe"), "pending");
    let before = item["priority"].clone();
    let due: DateTime<Utc> = Utc::now() + Duration::hours(23);

    tick(&app, &id, due - Duration::minutes(5)).await;
    let item = read(&app, &id).await;
    assert_eq!(
        item["metadata"][KEY]["step"], "observe",
        "the wait is shown"
    );
    assert_eq!(status(&item, "observe"), "pending", "five minutes early");

    tick(&app, &id, due + Duration::minutes(5)).await;
    let item = read(&app, &id).await;
    assert_eq!(item["metadata"][OPEN], true);
    assert_eq!(
        status(&item, "observe"),
        "ready",
        "and at once on that write"
    );
    assert_eq!(item["priority"], before, "the item keeps its own priority");
}

/// `observation_open` is a key anyone who may write the item may write.
/// The answer is refused all the same until the window has ended.
#[tokio::test]
async fn an_answer_before_the_end_is_refused_whatever_the_item_says() {
    let (app, id, _jobs) = waiting(Duration::hours(1), 86_400).await;
    tick(&app, &id, Utc::now() + Duration::days(2)).await;
    let item = read(&app, &id).await;
    assert_eq!(status(&item, "observe"), "ready");
    let met = json!({ "result": "met", "reading": "an hour of it" });
    let (code, body) = try_complete(&app, &id, &item, "observe", met).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("the window runs until"), "{body}");
    assert_eq!(read(&app, &id).await["status"], "open");
}

#[tokio::test]
async fn a_reading_that_was_met_closes_the_item() {
    let (app, id, _jobs) = waiting(Duration::hours(25), 86_400).await;
    tick(&app, &id, Utc::now()).await;
    let item = read(&app, &id).await;
    let (code, body) = try_complete(
        &app,
        &id,
        &item,
        "observe",
        json!({ "result": "met", "reading": "a day" }),
    )
    .await;
    assert!(code.is_success(), "{code}: {body}");
    closes(&app, &id).await;
}

/// An adverse reading returns the work, and the car that was proven before
/// it does not answer the item twice.
#[tokio::test]
async fn an_adverse_reading_opens_a_repair_only_a_later_proof_completes() {
    let (app, id, jobs) = waiting(Duration::hours(25), 86_400).await;
    tick(&app, &id, Utc::now()).await;
    let item = read(&app, &id).await;
    let bad = json!({ "result": "not-met", "reading": "three of 24 hours were over" });
    let (code, body) = try_complete(&app, &id, &item, "observe", bad).await;
    assert!(code.is_success(), "{code}: {body}");
    let item = read(&app, &id).await;
    assert_eq!(item["status"], "open");
    assert_eq!(status(&item, "rebuild"), "ready");

    let (code, body) = try_complete(&app, &id, &item, "rebuild", json!({})).await;
    assert_eq!(code, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("was not met"), "{body}");

    proven_car(&jobs, &id, Utc::now() + Duration::seconds(1)).await;
    let item = read(&app, &id).await;
    let (code, body) = try_complete(&app, &id, &item, "rebuild", json!({})).await;
    assert!(code.is_success(), "{code}: {body}");
    closes(&app, &id).await;
}

/// A window with a missing part, one that has not begun, and one started
/// by a packet nobody can read are refused, and the build stays open.
#[tokio::test]
async fn a_build_cannot_owe_a_reading_it_does_not_describe() {
    let hour = Duration::hours(1);
    for (case, says) in [
        ("no-window", "observation_receipt"),
        ("not-begun", "has not come yet"),
        ("no-receipt", "no such packet reads"),
    ] {
        let (app, jobs) = app();
        let (id, item) = routed_to_build(&app).await;
        let car = proven_car(&jobs, &id, Utc::now()).await;
        let evidence = match case {
            "no-window" => json!({ "disposition": "observe" }),
            "not-begun" => window(car, Utc::now() + hour, 60),
            _ => window(JobId::new(), Utc::now() - hour, 60),
        };
        let (code, body) = try_complete(&app, &id, &item, "build", evidence).await;
        assert_eq!(code, StatusCode::CONFLICT, "{case}: {body}");
        assert!(body.to_string().contains(says), "{case}: {body}");
        assert_eq!(status(&read(&app, &id).await, "build"), "ready", "{case}");
    }
}
