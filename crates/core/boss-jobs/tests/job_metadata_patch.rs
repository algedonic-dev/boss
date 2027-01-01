//! `PATCH /api/jobs/{id}/metadata` — the atomic top-level metadata
//! merge, and the race it retires.
//!
//! The 2026-08-21 UX audit's finding: with only the full-replacement
//! job PUT, every "set one metadata key" caller ran GET → spread → PUT
//! client-side (`dismissFromWatchlist`, the conductor's
//! `merge_job_metadata`). The race is over the ENVELOPE, not the field:
//! the board closes the packet (status closed + `metadata.outcome`
//! stamped) between the GET and the PUT, and the write resurrects it
//! open with the outcome erased — on the system of record. These tests
//! pin the merge semantics (add preserves, null removes), the envelope
//! immunity in exactly the audit's shape, the policy gate, and the
//! JOB_UPDATED event carrying the post-merge state.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, Resource, Scope, User};
use boss_policy_client::{FakePolicyClient, PolicyClient};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use tower::ServiceExt;
use uuid::Uuid;

fn filer(id: &str) -> User {
    User {
        id: id.to_string(),
        role: "service-tech".to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: Some("service".into()),
    }
}

fn job_with_metadata(id: &str, owner: &str, metadata: serde_json::Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            "user-feedback",
            Subject::new("custom", "/ux/jobs"),
            "The column picker forgets my choice",
            owner.to_string(),
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 8, 1).unwrap(),
        )
    }
}

fn build_app(policy: Arc<dyn PolicyClient>) -> (Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let state = JobsApiState::minimal(
        jobs.clone(),
        bus,
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    );
    (router(state), jobs)
}

fn allow_update() -> Arc<dyn PolicyClient> {
    Arc::new(
        FakePolicyClient::builder()
            .allow("service-tech", Action::Update, Resource::job(), Scope::All)
            .build(),
    )
}

#[tokio::test]
async fn scratch_cannot_acquire_a_durable_binding() {
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000092",
        &user.id,
        serde_json::json!({}),
    );
    jobs.create_job(&job).await.unwrap();
    for binding in ["immutable_keys", "guarded_keys"] {
        let command = serde_json::json!({
            "contract_version": 2,
            "idempotency_key": Uuid::new_v4(),
            "expected": {"scratch.checkpoint": {"present": false}},
            "patch": {"scratch.checkpoint": "pending"},
            (binding): ["scratch.checkpoint"],
        });
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/api/jobs/{}/metadata/conditional", job.id))
                    .header("content-type", "application/json")
                    .header("x-boss-user", serde_json::to_string(&user).unwrap())
                    .body(Body::from(command.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("scratch.*"));
    }
}

#[tokio::test]
async fn a_conditional_command_commits_one_exact_original_receipt() {
    let (app, jobs) = build_app(Arc::new(
        FakePolicyClient::builder()
            .allow("service-tech", Action::Update, Resource::job(), Scope::All)
            .allow("service-tech", Action::Read, Resource::job(), Scope::All)
            .build(),
    ));
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000091",
        &user.id,
        serde_json::json!({"place":"original","keep":true}),
    );
    jobs.create_job(&job).await.unwrap();
    let command = serde_json::json!({
        "contract_version":2,"idempotency_key":Uuid::new_v4(),
        "expected":{"place":{"present":true,"value":"original"}},
        "patch":{"place":"claimed"}
    });
    let mut original = None;
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/jobs/{}/metadata/conditional", job.id))
                    .header("content-type", "application/json")
                    .header("x-boss-user", serde_json::to_string(&user).unwrap())
                    .body(Body::from(command.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the real conditional route must accept and replay the same committed command"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(first) = &original {
            assert_eq!(
                &receipt, first,
                "an exact retry returns the original receipt"
            );
        } else {
            original = Some(receipt);
        }
    }
    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(
        after.metadata,
        serde_json::json!({"place":"claimed","keep":true})
    );
    let original = original.unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/jobs/{}/metadata/conditional/{}?actor={}",
                    job.id,
                    command["idempotency_key"].as_str().unwrap(),
                    original["actor"].as_str().unwrap()
                ))
                .header("x-boss-user", serde_json::to_string(&user).unwrap())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "an observer reads the server-committed original without issuing a metadata command"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        original
    );
}

async fn patch_metadata(
    app: &Router,
    user: &User,
    job_id: &str,
    body: &str,
) -> axum::http::Response<Body> {
    write_job(
        app,
        user,
        "PATCH",
        &format!("/api/jobs/{job_id}/metadata"),
        body,
    )
    .await
}

async fn write_job(
    app: &Router,
    user: &User,
    method: &str,
    uri: &str,
    body: &str,
) -> axum::http::Response<Body> {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(user).unwrap())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn car_operator_stop_is_reserved_at_admission() {
    use serde_json::json;

    // The stop, and the record its lift leaves (0c35b081).
    for key in boss_jobs::car::CAR_OPERATOR_STOP_KEYS {
        let (app, jobs) = build_app(Arc::new(
            FakePolicyClient::builder()
                .allow("service-tech", Action::Create, Resource::job(), Scope::All)
                .build(),
        ));
        let user = filer("emp-1");
        let mut car = job_with_metadata(
            "00000000-0000-0000-0000-000000000093",
            &user.id,
            json!({(key): true}),
        );
        car.kind = "ship-a-change".into();
        let response = write_job(
            &app,
            &user,
            "POST",
            "/api/jobs",
            &serde_json::to_string(&car).unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("car-level operator_stop"));
        assert!(jobs.get_job(&car.id).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn car_operator_stop_is_reserved_in_both_merges() {
    use serde_json::json;

    // The stop, and the record its lift leaves (0c35b081).
    for key in boss_jobs::car::CAR_OPERATOR_STOP_KEYS {
        let (app, jobs) = build_app(allow_update());
        let user = filer("emp-1");
        let mut car = job_with_metadata(
            "00000000-0000-0000-0000-000000000093",
            &user.id,
            json!({"note": "before"}),
        );
        car.kind = "ship-a-change".into();
        jobs.create_job(&car).await.unwrap();
        let patch = json!({(key): true, "note": "rejected"});
        let uri = format!("/api/jobs/{}/metadata", car.id);
        let command = json!({
            "contract_version": 2,
            "idempotency_key": Uuid::new_v4(),
            "expected": {"note": {"present": true, "value": "before"}},
            "patch": patch,
        });
        for (method, path, body) in [
            ("PATCH", uri.clone(), patch.to_string()),
            ("POST", format!("{uri}/conditional"), command.to_string()),
        ] {
            let response = write_job(&app, &user, method, &path, &body).await;
            assert_eq!(response.status(), StatusCode::CONFLICT, "{method} {path}");
        }
        assert_eq!(
            jobs.get_job(&car.id).await.unwrap().unwrap().metadata,
            car.metadata
        );
        let response =
            patch_metadata(&app, &user, &car.id.to_string(), r#"{"note":"ordinary"}"#).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            jobs.get_job(&car.id).await.unwrap().unwrap().metadata,
            json!({"note": "ordinary"})
        );
    }
}

#[tokio::test]
async fn car_operator_stop_survives_a_full_replacement_as_stored() {
    use serde_json::{Value, json};

    // The stop, and the record its lift leaves (0c35b081).
    for key in boss_jobs::car::CAR_OPERATOR_STOP_KEYS {
        let (app, jobs) = build_app(allow_update());
        let user = filer("emp-1");
        for (n, stored, sent) in [
            (0x94, None, Some(json!(true))),
            (0x95, Some(json!(true)), None),
        ] {
            let mut car = job_with_metadata(
                &Uuid::from_u128(n).to_string(),
                &user.id,
                json!({"note": "before"}),
            );
            car.kind = "ship-a-change".into();
            if let Some(marker) = stored.as_ref() {
                car.metadata[key] = marker.clone();
            }
            jobs.create_job(&car).await.unwrap();
            let replacement_metadata = match sent {
                Some(marker) => json!({"note": "ordinary", (key): marker}),
                None => json!({"note": "ordinary"}),
            };
            let body = serde_json::to_string(&Job {
                metadata: replacement_metadata,
                ..car.clone()
            })
            .unwrap();
            let response =
                write_job(&app, &user, "PUT", &format!("/api/jobs/{}", car.id), &body).await;
            assert!(response.status().is_success(), "{}", response.status());
            let after: Value = jobs.get_job(&car.id).await.unwrap().unwrap().metadata;
            assert_eq!(after.get(key), stored.as_ref());
            assert_eq!(after["note"], "ordinary");
        }
    }
}

#[tokio::test]
async fn merge_adds_a_key_and_preserves_the_existing_ones() {
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000001",
        &user.id,
        serde_json::json!({ "route": "/ux/jobs", "submitted_by": "emp-1" }),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000001",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(after.metadata["watchlist_dismissed"], "true");
    assert_eq!(
        after.metadata["route"], "/ux/jobs",
        "existing keys must survive the merge"
    );
    assert_eq!(after.metadata["submitted_by"], "emp-1");
}

#[tokio::test]
async fn a_null_value_removes_the_key_and_only_that_key() {
    // The conductor's overlay convention (`overlay_metadata`): null is
    // a removal, how a caller sheds a stale key instead of carrying ""
    // forever.
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000002",
        &user.id,
        serde_json::json!({ "route": "/ux/jobs", "watchlist_dismissed": "true" }),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000002",
        r#"{"watchlist_dismissed":null}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert!(
        after.metadata.get("watchlist_dismissed").is_none(),
        "null must remove the key: {}",
        after.metadata
    );
    assert_eq!(after.metadata["route"], "/ux/jobs");
}

#[tokio::test]
async fn a_job_whose_metadata_was_never_an_object_still_merges() {
    // Jobs born with `metadata: null` exist (the policy test fixtures
    // are the in-repo example). The merge folds that to `{}`.
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000003",
        &user.id,
        serde_json::Value::Null,
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000003",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(after.metadata["watchlist_dismissed"], "true");
}

/// THE AUDIT'S EXACT RACE SHAPE. The board closed the packet — status
/// closed, `metadata.outcome` stamped — and only then does the dismiss
/// land. Through the old GET → PUT it resurrected the packet open with
/// the outcome erased. Through the PATCH the envelope is untouchable:
/// status stays closed, the outcome stays present, and the one patched
/// key lands beside it.
#[tokio::test]
async fn patching_one_key_on_a_closed_packet_leaves_it_closed_with_its_outcome() {
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let closed_on = NaiveDate::from_ymd_opt(2026, 8, 20).unwrap();
    let mut job = job_with_metadata(
        "00000000-0000-0000-0000-000000000004",
        &user.id,
        serde_json::json!({ "route": "/ux/jobs", "outcome": "completed" }),
    );
    job.status = JobStatus::Closed;
    job.closed_on = Some(closed_on);
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000004",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(
        after.status,
        JobStatus::Closed,
        "a metadata patch must not resurrect a closed packet"
    );
    assert_eq!(
        after.closed_on,
        Some(closed_on),
        "closed_on is envelope, not metadata"
    );
    assert_eq!(
        after.metadata["outcome"], "completed",
        "the terminal's outcome must survive the dismiss"
    );
    assert_eq!(after.metadata["watchlist_dismissed"], "true");

    // And the JOB_UPDATED the merge recorded says the same: the event
    // is what the rebuild replays, so a payload carrying `open` here
    // would re-create the resurrection in the rebuild path.
    let updated: Vec<_> = jobs
        .recorded_events()
        .into_iter()
        .filter(|e| e.kind == "jobs.job.updated")
        .collect();
    let payload = &updated.last().expect("a JOB_UPDATED was recorded").payload;
    assert_eq!(payload["status"], "closed");
    assert_eq!(payload["metadata"]["outcome"], "completed");
    assert_eq!(payload["metadata"]["watchlist_dismissed"], "true");
}

#[tokio::test]
async fn the_merge_records_job_updated_with_the_post_merge_state() {
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000005",
        &user.id,
        serde_json::json!({ "route": "/ux/jobs" }),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000005",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let updated: Vec<_> = jobs
        .recorded_events()
        .into_iter()
        .filter(|e| e.kind == "jobs.job.updated")
        .collect();
    assert_eq!(updated.len(), 1, "exactly one state event per merge");
    let payload = &updated[0].payload;
    assert_eq!(payload["id"], job.id.to_string());
    assert_eq!(payload["metadata"]["watchlist_dismissed"], "true");
    assert_eq!(
        payload["metadata"]["route"], "/ux/jobs",
        "the event carries the MERGED metadata, not the patch"
    );
    assert!(
        payload.get("_actor").is_some(),
        "outbox events carry the actor stamp"
    );
}

#[tokio::test]
async fn policy_denial_is_403_and_writes_nothing() {
    let (app, jobs) = build_app(Arc::new(FakePolicyClient::deny_all()));
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000006",
        &user.id,
        serde_json::json!({ "route": "/ux/jobs" }),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000006",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let after = jobs.get_job(&job.id).await.unwrap().unwrap();
    assert!(
        after.metadata.get("watchlist_dismissed").is_none(),
        "a denied patch must not write"
    );
    assert!(
        !jobs
            .recorded_events()
            .iter()
            .any(|e| e.kind == "jobs.job.updated"),
        "a denied patch must not record an event"
    );
}

#[tokio::test]
async fn a_job_outside_the_callers_scope_is_403() {
    // Same scope gate as the job PUT: Update within Scope::Self_ does
    // not reach somebody else's packet.
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "service-tech",
                Action::Update,
                Resource::job(),
                Scope::Self_,
            )
            .build(),
    );
    let (app, jobs) = build_app(policy);
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000007",
        "emp-somebody-else",
        serde_json::json!({}),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000007",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_non_object_body_is_refused() {
    let (app, jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let job = job_with_metadata(
        "00000000-0000-0000-0000-000000000008",
        &user.id,
        serde_json::json!({}),
    );
    jobs.create_job(&job).await.unwrap();

    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-000000000008",
        r#"["not","an","object"]"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn an_unknown_job_is_404() {
    let (app, _jobs) = build_app(allow_update());
    let user = filer("emp-1");
    let resp = patch_metadata(
        &app,
        &user,
        "00000000-0000-0000-0000-0000000000ff",
        r#"{"watchlist_dismissed":"true"}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}
