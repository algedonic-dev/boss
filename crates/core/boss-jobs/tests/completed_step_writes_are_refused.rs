//! A write to a completed step must be REFUSED, not accepted and dropped.
//!
//! THE DEFECT (packet 09576fab). `PUT /api/jobs/{id}/steps/{step_id}`
//! against a completed step returns 204 and silently discards the parts
//! of the write the row freezes. Both adapters freeze `status`,
//! `completed_on` and `metadata` on a terminal row — deliberately, so a
//! write merged against a stale pre-completion fetch cannot demote a
//! finished step — but the handler reports success either way, so a
//! caller cannot tell a write that landed from one that vanished.
//!
//! WHAT IT COST. Three cars' stale gate receipts were "repaired", the
//! API said 204 three times, the writes never happened, and the cars
//! were reported fixed while staying unboardable. It cost two more
//! corrections on 2026-08-27: an accepted `correct-the-record` verdict
//! could not be applied to the sentence it corrected, because that
//! sentence lives in a completed step's metadata — so the correction
//! had to be recorded on the job, beside the claim rather than on it.
//!
//! THE OPEN QUESTION THE PACKET ASKED, now answered: is any metadata on
//! a completed step legitimately mutable? No. The conductor's
//! `boarded_head` stamp — the one path that visibly works against
//! finished cars — writes JOB metadata via `merge_job_metadata`, not
//! step metadata (train.rs: `car.get("metadata")`). So the frozen set
//! can be refused wholesale.
//!
//! WHO REFUSES WHAT. The `status` half was already fixed, by a check
//! further down the same handler added for this defect (job 903e6b90).
//! This change covers only `completed_on` and `metadata`, the two
//! fields still being dropped in silence — and deliberately leaves
//! `status` alone so the existing, more specific message survives.
//! `a_demotion_still_gets_the_specific_message` pins that boundary.
//!
//! WHY NOT REFUSE EVERY WRITE TO A TERMINAL STEP. Because the freeze
//! exists to make racing writers harmless: dispatcher assign retries
//! and JetStream redeliveries re-PUT content that is already stored.
//! Those are no-ops today and must stay 204 — turning them into 409s
//! would convert a harmless redelivery into a loud failure. The refusal
//! is therefore scoped to a write that would actually CHANGE a frozen
//! field.
//!
//! SINCE e39a9d2a the PUT writes no metadata at all: a `metadata` body
//! is refused 409 naming the merge door. A body that would CHANGE a
//! terminal step's metadata still gets THIS refusal (it names the
//! frozen field, which is the truer answer); an unchanged one gets the
//! merge-door refusal, and a redelivery re-sends its keys there.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use tower::ServiceExt;
use uuid::Uuid;

const JOB: &str = "00000000-0000-0000-0000-0000000000a1";
const DONE_STEP: &str = "00000000-0000-0000-0000-0000000000b1";
const LIVE_STEP: &str = "00000000-0000-0000-0000-0000000000b2";

fn operator() -> User {
    User {
        id: "emp-op".to_string(),
        role: "platform-admin".to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

fn allow_update() -> Arc<dyn PolicyClient> {
    Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .build(),
    )
}

fn build_app() -> (Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let state = JobsApiState::minimal(
        jobs.clone(),
        bus,
        publisher,
        allow_update(),
        Arc::new(boss_clock_client::WallClockClient),
    );
    (router(state), jobs)
}

fn step(id: &str, status: StepStatus, metadata: serde_json::Value) -> Step {
    Step {
        id: StepId::from_uuid(Uuid::parse_str(id).unwrap()),
        spec_slug: Some("investigate".into()),
        assignee_id: Some("emp-op".into()),
        status,
        completed_on: match status {
            StepStatus::Completed => NaiveDate::from_ymd_opt(2026, 8, 20),
            _ => None,
        },
        metadata,
        ..Step::new(
            JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
            "generic",
            "Reproduce and investigate",
            1,
        )
    }
}

async fn seed() -> (Router, Arc<InMemoryJobs>) {
    let (app, jobs) = build_app();
    let job = Job {
        id: JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "incident",
            Subject::new("custom", "bosspipeline"),
            "The CI runner lost outbound network",
            "emp-op",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 8, 18).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    jobs.add_step(&step(
        DONE_STEP,
        StepStatus::Completed,
        serde_json::json!({ "finding": "the original sentence" }),
    ))
    .await
    .unwrap();
    jobs.add_step(&step(
        LIVE_STEP,
        StepStatus::Ready,
        serde_json::json!({ "finding": "still editable" }),
    ))
    .await
    .unwrap();
    (app, jobs)
}

async fn put_step(app: &Router, step_id: &str, body: &str) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/jobs/{JOB}/steps/{step_id}"))
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(&operator()).unwrap())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// The step merge door — the one writer of step metadata since backlog
/// e39a9d2a (Stage 2's last car: the PUT writes no metadata).
async fn patch_step_metadata(
    app: &Router,
    step_id: &str,
    body: &str,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/jobs/{JOB}/steps/{step_id}/metadata"))
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(&operator()).unwrap())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn body_of(resp: axum::http::Response<Body>) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// THE BUG. A metadata change against a completed step must not be
/// answered with success and then dropped.
#[tokio::test]
async fn a_metadata_change_on_a_completed_step_is_refused() {
    let (app, jobs) = seed().await;

    let resp = put_step(
        &app,
        DONE_STEP,
        r#"{"metadata":{"finding":"the original sentence","correction":"this claim is false"}}"#,
    )
    .await;

    let status = resp.status();
    let body = body_of(resp).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a write that would change frozen state on a completed step must be REFUSED. \
         Returning success and discarding it is what let three cars be reported repaired \
         while their receipts were never written (09576fab).\nbody: {body}"
    );

    // And the row is untouched either way — the refusal must not be a
    // partial write.
    let stored = jobs
        .get_step(&StepId::from_uuid(Uuid::parse_str(DONE_STEP).unwrap()))
        .await
        .unwrap()
        .expect("step exists");
    assert_eq!(
        stored.metadata,
        serde_json::json!({ "finding": "the original sentence" }),
        "the stored metadata must be unchanged"
    );
}

/// The refusal has to say WHICH fields it refused, or the caller learns
/// only that something was wrong — the same blindness in a new colour.
#[tokio::test]
async fn the_refusal_names_the_frozen_field() {
    let (app, _jobs) = seed().await;

    let resp = put_step(&app, DONE_STEP, r#"{"metadata":{"correction":"x"}}"#).await;
    let body = body_of(resp).await;

    assert!(
        body.contains("metadata"),
        "the 409 must name the frozen field the caller tried to change.\nbody: {body}"
    );
}

/// THE HALF THAT IS EASY TO BREAK BY OVERREACHING. The freeze exists so
/// that racing writers are harmless: a dispatcher retry or a JetStream
/// redelivery re-PUTs content already stored. Those must stay 204.
///
/// Since backlog e39a9d2a the PUT writes no metadata, so a redelivery
/// is two writes, each harmless on its own door: the status re-PUT, and
/// the stored keys re-sent through the merge door, which answers an
/// unchanged re-send to a terminal step 204.
#[tokio::test]
async fn a_redelivery_that_changes_nothing_still_succeeds() {
    let (app, _jobs) = seed().await;

    let resp = put_step(&app, DONE_STEP, r#"{"status":"completed"}"#).await;
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "a write that changes no frozen field is a harmless redelivery and must not 409 — \
         turning retries into failures would trade a silent bug for a noisy one"
    );

    let resp = patch_step_metadata(&app, DONE_STEP, r#"{"finding":"the original sentence"}"#).await;
    let status = resp.status();
    let body = body_of(resp).await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "the same keys re-sent through the merge door are a redelivery too.\nbody: {body}"
    );
}

#[tokio::test]
async fn a_finished_step_keeps_its_embedded_job() {
    let (app, jobs) = seed().await;
    let child = Job::new(
        "incident",
        Subject::new("custom", "bosspipeline"),
        "Child investigation",
        "emp-op",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 8, 18).unwrap(),
    );
    jobs.create_job(&child).await.unwrap();
    let link = serde_json::json!({ "embedded_job": child.id }).to_string();

    let resp = put_step(&app, LIVE_STEP, &link).await;
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "{}",
        body_of(resp).await
    );
    let resp = put_step(&app, LIVE_STEP, r#"{"status":"completed"}"#).await;
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "{}",
        body_of(resp).await
    );
    let resp = put_step(&app, LIVE_STEP, &link).await;
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "{}",
        body_of(resp).await
    );

    let resp = put_step(&app, LIVE_STEP, r#"{"embedded_job":null}"#).await;
    let status = resp.status();
    let body = body_of(resp).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let refusal: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        refusal["refused_fields"],
        serde_json::json!(["embedded_job"])
    );
    let stored = jobs
        .get_step(&StepId::from_uuid(Uuid::parse_str(LIVE_STEP).unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.embedded_job, Some(child.id));
}

/// An UNCHANGED metadata re-send through the PUT is no longer a
/// redelivery the PUT absorbs: the PUT refuses any `metadata` key
/// (backlog e39a9d2a) and names the merge door that takes it — and it
/// writes nothing.
#[tokio::test]
async fn an_unchanged_metadata_put_on_a_completed_step_names_the_merge_door() {
    let (app, jobs) = seed().await;

    let resp = put_step(
        &app,
        DONE_STEP,
        r#"{"metadata":{"finding":"the original sentence"},"status":"completed"}"#,
    )
    .await;
    let status = resp.status();
    let body: serde_json::Value = serde_json::from_str(&body_of(resp).await).unwrap();

    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(
        body["merge_door"],
        format!("/api/jobs/{JOB}/steps/{DONE_STEP}/metadata"),
        "body: {body}"
    );
    assert_eq!(
        body["hint"],
        boss_jobs::step_metadata_write::METADATA_BODY_HINT,
        "body: {body}"
    );
    let stored = jobs
        .get_step(&StepId::from_uuid(Uuid::parse_str(DONE_STEP).unwrap()))
        .await
        .unwrap()
        .expect("step exists");
    assert_eq!(
        stored.metadata,
        serde_json::json!({ "finding": "the original sentence" })
    );
}

/// THE SIBLING GUARD KEEPS ITS CASE.
///
/// A demotion against a terminal step was already refused before this
/// change, by a check further down the handler added for this same
/// defect (job 903e6b90). Its message is better than a generic frozen-
/// field list: it names the status the step is and the status the
/// caller tried to set. The frozen-field check runs EARLIER in the
/// handler, so if it also claimed `status` it would preempt that
/// message with a vaguer one — a silent downgrade nobody would notice,
/// because both answers are still 409.
#[tokio::test]
async fn a_demotion_still_gets_the_specific_message() {
    let (app, _jobs) = seed().await;

    let resp = put_step(&app, DONE_STEP, r#"{"status":"ready"}"#).await;
    let status = resp.status();
    let body = body_of(resp).await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body.contains("does not move backwards"),
        "a status demotion must keep the specific refusal that names both statuses, not fall \
         into the generic frozen-field list.\nbody: {body}"
    );
    assert!(
        body.contains("completed") && body.contains("ready"),
        "and that message names where the step is and where the caller tried to put it.\n\
         body: {body}"
    );
}

/// A live step is untouched by any of this — through the merge door,
/// the one writer of step metadata since backlog e39a9d2a.
#[tokio::test]
async fn a_live_step_still_accepts_metadata() {
    let (app, jobs) = seed().await;

    let resp = patch_step_metadata(&app, LIVE_STEP, r#"{"finding":"edited"}"#).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let stored = jobs
        .get_step(&StepId::from_uuid(Uuid::parse_str(LIVE_STEP).unwrap()))
        .await
        .unwrap()
        .expect("step exists");
    assert_eq!(stored.metadata, serde_json::json!({ "finding": "edited" }));
}
