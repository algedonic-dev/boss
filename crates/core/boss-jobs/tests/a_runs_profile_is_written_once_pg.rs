//! A packet's `profile` is written once (backlog e9f84298, from review
//! runs 71005282 and f18e8d95 of car 221885da).
//!
//! The claim door reads an agent-run's `profile` against its building
//! bill's `workerless_profiles` and, for a listed one, draws no host
//! (`boss_jobs::flow_resources::waive_workerless`). The started door
//! reads the same key to refuse a worker under such a claim. Both read
//! ordinary job metadata, and the metadata PATCH admitted any change to
//! it: a run claimed as `analyst` (no host drawn) could PATCH itself to
//! `builder`, pass the started door, and run a 2.5-vCPU worker no host
//! pool counts — the 5608c1a2 class.
//!
//! So the key the bill is decided by cannot be rewritten by the packet's
//! own writers: the metadata PATCH (plain and conditional) refuses a
//! changed value or a null with 409 and writes nothing, an unchanged
//! re-send lands, and a packet that records none may record one once.
//! The job PUT, which REPLACES metadata, carries the stored value
//! forward the way it carries `opened_by`. Pinned through the real
//! router over BOTH adapters, which must agree.

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use boss_core::{
    job::{Job, Priority, Subject},
    port::EventBus,
    publisher::DomainPublisher,
};
use boss_jobs::{
    InMemoryJobs, JobsRepository, PgJobs,
    http::{JobsApiState, router},
    resources::RUN_PROFILE_KEY,
};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    router(JobsApiState::minimal(
        jobs,
        bus,
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

/// The run's own actor: the writer the policy already admits, which is
/// exactly the writer that must not move the key.
fn the_run() -> String {
    serde_json::to_string(&User {
        id: "agent-claude-b".into(),
        role: "platform-admin".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    })
    .unwrap()
}

async fn send(app: Router, method: &str, uri: String, body: Value) -> (StatusCode, Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", the_run())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"text": String::from_utf8_lossy(&bytes)})),
    )
}

async fn run<R: JobsRepository>(jobs: &R, metadata: Value) -> Job {
    packet(jobs, "agent-run", metadata).await
}

async fn packet<R: JobsRepository>(jobs: &R, kind: &str, metadata: Value) -> Job {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "e9f84298"),
        "analyst run: a profile written once",
        "emp-owner",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
    );
    job.metadata = metadata;
    jobs.create_job(&job).await.unwrap();
    job
}

async fn stored<R: JobsRepository>(jobs: &R, job: &Job) -> Value {
    jobs.get_job(&job.id).await.unwrap().unwrap().metadata
}

async fn events<R: JobsRepository>(jobs: &R, job: &Job) -> usize {
    jobs.events_for_job(&job.id, 1000).await.unwrap().len()
}

/// Every rule, against one adapter. Returns what each case answered, so
/// the two adapters are compared as a whole.
async fn the_rules<R: JobsRepository + 'static>(jobs: Arc<R>) -> Vec<String> {
    let mut answers = Vec::new();
    let metadata = |job: &Job| format!("/api/jobs/{}/metadata", job.id);

    // 1. The exploit: claimed as analyst, the run PATCHes itself to
    //    builder. Refused by name, and NOTHING is written.
    let job = run(jobs.as_ref(), json!({RUN_PROFILE_KEY: "analyst"})).await;
    let before = (
        stored(jobs.as_ref(), &job).await,
        events(jobs.as_ref(), &job).await,
    );
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&job),
        json!({RUN_PROFILE_KEY: "builder", "note": "rides along"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["refused_keys"], json!([RUN_PROFILE_KEY]), "{body}");
    assert_eq!(body["stored"], "analyst", "{body}");
    assert_eq!(
        (
            stored(jobs.as_ref(), &job).await,
            events(jobs.as_ref(), &job).await
        ),
        before,
        "a refused profile writes neither the row nor an event"
    );
    answers.push(format!("change:{status}"));

    // 2. A null would erase it, and the claim reads a missing profile
    //    as billed — but the started door would then ask nothing either.
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&job),
        json!({RUN_PROFILE_KEY: null}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        stored(jobs.as_ref(), &job).await[RUN_PROFILE_KEY],
        "analyst"
    );
    answers.push(format!("null:{status}"));

    // 3. The conditional door is the same door: refused the same way.
    //    The 409 alone does not say so: with the guard lifted from this
    //    door it still answers 409, as a JobChanged refusal (review run
    //    38a52d14, N2), so the refused key is what pins the guard here.
    let (status, body) = send(
        app(jobs.clone()),
        "POST",
        format!("{}/conditional", metadata(&job)),
        json!({"contract_version": 1,
               "idempotency_key": "00000000-0000-4000-8000-00000000e9f8",
               "patch": {RUN_PROFILE_KEY: "builder"},
               "expected": {RUN_PROFILE_KEY: {"present": true, "value": "analyst"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["refused_keys"], json!([RUN_PROFILE_KEY]), "{body}");
    assert_eq!(
        stored(jobs.as_ref(), &job).await[RUN_PROFILE_KEY],
        "analyst"
    );
    answers.push(format!("conditional:{status}"));

    // 4. An unchanged re-send is not a change: it lands with its company.
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&job),
        json!({RUN_PROFILE_KEY: "analyst", "note": "kept"}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let md = stored(jobs.as_ref(), &job).await;
    assert_eq!(
        (&md[RUN_PROFILE_KEY], &md["note"]),
        (&json!("analyst"), &json!("kept"))
    );
    answers.push(format!("same:{status}"));

    // 5. The job PUT REPLACES metadata, so a body naming another profile
    //    — or none — keeps the stored one, as it keeps `opened_by`.
    for sent in [json!("builder"), Value::Null] {
        let mut body = serde_json::to_value(jobs.get_job(&job.id).await.unwrap().unwrap()).unwrap();
        body["metadata"][RUN_PROFILE_KEY] = sent.clone();
        if sent.is_null() {
            body["metadata"]
                .as_object_mut()
                .unwrap()
                .remove(RUN_PROFILE_KEY);
        }
        let (status, answer) = send(
            app(jobs.clone()),
            "PUT",
            format!("/api/jobs/{}", job.id),
            body,
        )
        .await;
        assert!(status.is_success(), "{status} {answer}");
        assert_eq!(
            stored(jobs.as_ref(), &job).await[RUN_PROFILE_KEY],
            "analyst",
            "a PUT sending {sent} keeps the stored profile"
        );
        answers.push(format!("put:{status}"));
    }

    // 6. A packet that records no profile may record one, once.
    let bare = run(jobs.as_ref(), json!({})).await;
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&bare),
        json!({RUN_PROFILE_KEY: "builder"}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&bare),
        json!({RUN_PROFILE_KEY: "analyst"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        stored(jobs.as_ref(), &bare).await[RUN_PROFILE_KEY],
        "builder"
    );
    answers.push(format!("first-then-change:{status}"));

    // 7. A write that does not name the key is untouched by the rule.
    let (status, body) = send(
        app(jobs.clone()),
        "PATCH",
        metadata(&job),
        json!({"unrelated": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    answers.push(format!("unnamed:{status}"));
    answers
}

#[tokio::test(flavor = "multi_thread")]
async fn in_memory_and_postgres_hold_a_runs_profile_to_its_first_value() {
    let db = TestDb::new().await;
    let memory = the_rules(Arc::new(InMemoryJobs::new())).await;
    let postgres = the_rules(Arc::new(PgJobs::new(db.pool.clone()))).await;
    assert_eq!(memory, postgres, "both adapters answer alike");
}

async fn source_rules<R: JobsRepository + 'static>(jobs: Arc<R>) {
    for (key, recorded, replacement) in [
        (
            "packet",
            json!("11111111-1111-4111-8111-111111111111"),
            json!("22222222-2222-4222-8222-222222222222"),
        ),
        ("step", json!("build"), json!("review")),
    ] {
        let job = run(jobs.as_ref(), json!({key: recorded})).await;
        let uri = format!("/api/jobs/{}", job.id);
        let metadata_uri = format!("{uri}/metadata");
        let before = stored(jobs.as_ref(), &job).await;
        let before_events = events(jobs.as_ref(), &job).await;

        for value in [replacement.clone(), Value::Null] {
            let (status, answer) = send(
                app(jobs.clone()),
                "PATCH",
                metadata_uri.clone(),
                json!({key: value, "note": "must not be written"}),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{key}: {answer}");
            assert_eq!(answer["refused_keys"], json!([key]), "{answer}");
        }

        let (status, answer) = send(
            app(jobs.clone()),
            "POST",
            format!("{metadata_uri}/conditional"),
            json!({
                "contract_version": 1,
                "idempotency_key": "00000000-0000-4000-8000-00000000d003",
                "patch": {key: replacement},
                "expected": {key: {"present": true, "value": recorded}},
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {answer}");
        assert_eq!(answer["refused_keys"], json!([key]), "{answer}");
        assert_eq!(stored(jobs.as_ref(), &job).await, before);
        assert_eq!(events(jobs.as_ref(), &job).await, before_events);

        let (status, answer) = send(
            app(jobs.clone()),
            "PATCH",
            metadata_uri,
            json!({key: recorded, "note": "retained"}),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{key}: {answer}");
        assert_eq!(stored(jobs.as_ref(), &job).await["note"], "retained");

        let mut body = serde_json::to_value(jobs.get_job(&job.id).await.unwrap().unwrap()).unwrap();
        body["metadata"][key] = replacement.clone();
        let (status, answer) = send(app(jobs.clone()), "PUT", uri.clone(), body.clone()).await;
        assert!(status.is_success(), "{key}: {status} {answer}");
        assert_eq!(stored(jobs.as_ref(), &job).await[key], recorded);
        body["metadata"].as_object_mut().unwrap().remove(key);
        let (status, answer) = send(app(jobs.clone()), "PUT", uri, body).await;
        assert!(status.is_success(), "{key}: {status} {answer}");
        assert_eq!(stored(jobs.as_ref(), &job).await[key], recorded);

        let bare = run(jobs.as_ref(), json!({})).await;
        let (status, answer) = send(
            app(jobs.clone()),
            "PATCH",
            format!("/api/jobs/{}/metadata", bare.id),
            json!({key: recorded}),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{key}: {answer}");
        assert_eq!(stored(jobs.as_ref(), &bare).await[key], recorded);

        let other = packet(jobs.as_ref(), "backlog-item", json!({key: recorded})).await;
        let (status, answer) = send(
            app(jobs.clone()),
            "PATCH",
            format!("/api/jobs/{}/metadata", other.id),
            json!({key: replacement}),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{key}: {answer}");
        assert_eq!(stored(jobs.as_ref(), &other).await[key], replacement);
        let mut body =
            serde_json::to_value(jobs.get_job(&other.id).await.unwrap().unwrap()).unwrap();
        body["metadata"][key] = recorded.clone();
        let (status, answer) = send(
            app(jobs.clone()),
            "PUT",
            format!("/api/jobs/{}", other.id),
            body,
        )
        .await;
        assert!(status.is_success(), "{key}: {status} {answer}");
        assert_eq!(stored(jobs.as_ref(), &other).await[key], recorded);
    }
}

#[tokio::test]
async fn memory_holds_a_runs_packet_and_step_to_their_first_values() {
    source_rules(Arc::new(InMemoryJobs::new())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_holds_a_runs_packet_and_step_to_their_first_values() {
    let db = TestDb::new().await;
    source_rules(Arc::new(PgJobs::new(db.pool.clone()))).await;
}
