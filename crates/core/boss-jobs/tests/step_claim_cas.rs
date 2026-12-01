//! The claim primitive (queue-visibility Q2, in the decision record): Ready→Active is a
//! compare-and-set, not a blind PUT. Two actors pulling the same
//! step from a group queue must resolve to exactly one winner, and
//! the loser must be told who holds it — otherwise the network
//! canvas will one day animate two people winning the same packet.

use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_jobs::InMemoryJobs;
use boss_jobs::JobsRepository;
use boss_jobs::port::JobsError;
use chrono::{NaiveDate, Utc};
use uuid::Uuid;

#[path = "support/qualified_slice_writers.rs"]
mod slice_writer_controls;

#[tokio::test]
async fn slice_qualification_has_no_ordinary_memory_runtime_writer() {
    let jobs = InMemoryJobs::new();
    slice_writer_controls::exercise(&jobs, || async {
        serde_json::to_value(jobs.recorded_events()).unwrap()
    })
    .await;
}

async fn seeded_step(status: StepStatus, assignee: Option<&str>) -> (InMemoryJobs, StepId) {
    let jobs = InMemoryJobs::new();
    let job_id = JobId::from_uuid(Uuid::new_v4());
    let job = Job {
        id: job_id,
        status: JobStatus::Open,
        metadata: serde_json::Value::Null,
        ..Job::new(
            "field-service",
            Subject::new("asset", "SYS-1"),
            "Repair",
            "emp-owner",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        )
    };
    let mut step = Step::new(job_id, "task", "Do the work", 0);
    step.spec_slug = Some("work".into());
    step.status = status;
    step.assignee_id = assignee.map(str::to_string);
    let step_id = step.id;
    jobs.create_job_at(&job, Utc::now(), &[]).await.unwrap();
    jobs.add_step_at(&step, Utc::now(), &[]).await.unwrap();
    (jobs, step_id)
}

#[tokio::test]
async fn a_claim_wins_exactly_once() {
    let (jobs, step_id) = seeded_step(StepStatus::Ready, None).await;

    let won = jobs
        .claim_step_at(
            &step_id,
            "emp-a",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await
        .expect("first claim wins");
    assert_eq!(won.assignee_id.as_deref(), Some("emp-a"));
    assert_eq!(won.status, StepStatus::Active);

    let lost = jobs
        .claim_step_at(
            &step_id,
            "emp-b",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    match lost {
        Err(JobsError::ClaimConflict { holder, status }) => {
            assert_eq!(holder.as_deref(), Some("emp-a"), "loser learns the holder");
            assert_eq!(status, "active");
        }
        other => panic!("second claim must conflict, got {other:?}"),
    }

    // The row still shows the winner — the losing claim wrote nothing.
    let after = jobs.get_step(&step_id).await.unwrap().unwrap();
    assert_eq!(after.assignee_id.as_deref(), Some("emp-a"));
}

#[tokio::test]
async fn reclaim_by_the_holder_is_idempotent() {
    let (jobs, step_id) = seeded_step(StepStatus::Ready, None).await;
    jobs.claim_step_at(
        &step_id,
        "emp-a",
        &boss_core::publisher::EventStamp::new(
            "jobs",
            boss_core::actor::ActorId::automation("test"),
        ),
        &[],
    )
    .await
    .expect("claim");
    let again = jobs
        .claim_step_at(
            &step_id,
            "emp-a",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await
        .expect("re-claim by the same actor is a no-op success");
    assert_eq!(again.assignee_id.as_deref(), Some("emp-a"));
    assert_eq!(again.status, StepStatus::Active);
}

#[tokio::test]
async fn an_unverified_slice_binding_cannot_claim_or_write_an_event() {
    let (jobs, id) = seeded_step(StepStatus::Ready, None).await;
    let before = jobs.get_step(&id).await.unwrap().unwrap();
    let mut bound = before.clone();
    bound.metadata = serde_json::json!({
        "claim_contract": "qualified-slice-v1",
        "slice_qualification": {"generation": 1}
    });
    jobs.update_step_at(&bound, Utc::now(), &[]).await.unwrap();
    let events = jobs.recorded_events();
    let result = jobs
        .claim_step_at(
            &id,
            "emp-a",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    assert!(
        result.is_err(),
        "unread pinned contract and malformed binding cannot authorize a claim: {result:?}"
    );
    assert_eq!(jobs.get_step(&id).await.unwrap().unwrap(), bound);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        serde_json::to_value(events).unwrap()
    );

    let (legacy, legacy_id) = seeded_step(StepStatus::Ready, None).await;
    assert!(
        legacy
            .claim_step_at(
                &legacy_id,
                "emp-a",
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test")
                ),
                &[]
            )
            .await
            .is_ok(),
        "legacy work remains claimable"
    );
}

#[tokio::test]
async fn http_slice_unknown_refuses_before_any_claim_event_and_legacy_still_starts() {
    use boss_core::publisher::DomainPublisher;
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope, User};
    use std::sync::Arc;
    use tower::ServiceExt;
    for (bound, active) in [(true, false), (true, true), (false, false), (false, true)] {
        let (jobs, id) = seeded_step(StepStatus::Ready, None).await;
        if active {
            jobs.claim_step_at(
                &id,
                "emp-a",
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test"),
                ),
                &[],
            )
            .await
            .unwrap();
        }
        let mut step = jobs.get_step(&id).await.unwrap().unwrap();
        if bound {
            step.metadata = serde_json::json!({"claim_contract":"qualified-slice-v1", "slice_qualification":{"generation":1}});
            jobs.update_step_at(&step, Utc::now(), &[]).await.unwrap();
        }
        let jobs = Arc::new(jobs);
        let bus = boss_testing::RecordingEventBus::new();
        let policy = Arc::new(
            FakePolicyClient::builder()
                .allow("worker", Action::Read, Resource::job(), Scope::All)
                .allow("worker", Action::Update, Resource::step(), Scope::All)
                .build(),
        );
        let state = JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus.clone(), "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        );
        let app = router(state);
        let user = User {
            id: "emp-a".into(),
            role: "worker".into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        };
        let before = serde_json::to_value(jobs.recorded_events()).unwrap();
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/jobs/{}/steps/{id}/claim", step.job_id))
                    .header("x-boss-user", serde_json::to_string(&user).unwrap())
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if bound {
                axum::http::StatusCode::CONFLICT
            } else {
                axum::http::StatusCode::OK
            }
        );
        if bound {
            use http_body_util::BodyExt;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(
                std::str::from_utf8(&body)
                    .unwrap()
                    .contains("slice readiness UNKNOWN")
            );
            assert_eq!(jobs.get_step(&id).await.unwrap().unwrap(), step);
            assert_eq!(
                serde_json::to_value(jobs.recorded_events()).unwrap(),
                before
            );
        } else {
            assert_eq!(
                jobs.get_step(&id).await.unwrap().unwrap().status,
                StepStatus::Active
            );
        }
    }
}

#[tokio::test]
async fn named_http_claim_requires_deliberate_resumption_of_a_waiting_recovery() {
    use axum::http::{Request, StatusCode};
    use boss_core::publisher::DomainPublisher;
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope, User};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    let held = json!({"recovered_at": Utc::now().to_rfc3339(), "held_days": 7});
    let elapsed = json!({
        "recovered_at": (Utc::now() - chrono::Duration::days(8)).to_rfc3339(),
        "held_days": 7
    });
    for (suffix, metadata, permitted, status, recorded_intent) in [
        (
            "?recovery_intent=resume_recovery",
            held.clone(),
            true,
            StatusCode::OK,
            Some("resume_recovery"),
        ),
        ("", held.clone(), true, StatusCode::CONFLICT, None),
        (
            "",
            json!({"held_days": 7}),
            true,
            StatusCode::CONFLICT,
            None,
        ),
        ("", elapsed, true, StatusCode::OK, None),
        ("", json!(null), true, StatusCode::OK, None),
        (
            "?recovery_intent=ordinary",
            json!({}),
            true,
            StatusCode::OK,
            None,
        ),
        (
            "?recovery_intent=ordinary",
            held.clone(),
            true,
            StatusCode::CONFLICT,
            None,
        ),
        (
            "?recovery_intent=resume_recovery",
            json!({"held_days": 7}),
            true,
            StatusCode::CONFLICT,
            None,
        ),
        (
            "?recovery_intent=",
            held.clone(),
            true,
            StatusCode::BAD_REQUEST,
            None,
        ),
        (
            "?recovery_intent=resume_recovery",
            held.clone(),
            false,
            StatusCode::FORBIDDEN,
            None,
        ),
        (
            "/resume-recovery",
            held.clone(),
            true,
            StatusCode::OK,
            Some("resume_recovery"),
        ),
        (
            "/resume-recovery",
            json!({"held_days": 7}),
            true,
            StatusCode::CONFLICT,
            None,
        ),
        (
            "/resume-recovery",
            held.clone(),
            false,
            StatusCode::FORBIDDEN,
            None,
        ),
        (
            "/resume-recovery?recovery_intent=ordinary",
            held,
            true,
            StatusCode::BAD_REQUEST,
            None,
        ),
    ] {
        let (jobs, id) = seeded_step(StepStatus::Ready, None).await;
        let step = jobs.get_step(&id).await.unwrap().unwrap();
        let mut job = jobs.get_job(&step.job_id).await.unwrap().unwrap();
        job.metadata = metadata;
        jobs.update_job_at(&job, JobStatus::Open, Utc::now(), &[])
            .await
            .unwrap();
        let jobs = Arc::new(jobs);
        let bus = boss_testing::RecordingEventBus::new();
        let policy = Arc::new(
            FakePolicyClient::builder()
                .allow("worker", Action::Read, Resource::job(), Scope::All)
                .allow("worker", Action::Update, Resource::step(), Scope::All)
                .build(),
        );
        let state = JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        );
        let user = User {
            id: "emp-a".into(),
            role: if permitted { "worker" } else { "viewer" }.into(),
            access_tier: boss_policy_client::AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        };
        let before = jobs.recorded_events().len();
        let response = router(state)
            .oneshot(
                Request::post(format!("/api/jobs/{}/steps/{id}/claim{suffix}", job.id))
                    .header("x-boss-user", serde_json::to_string(&user).unwrap())
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{suffix}, permitted={permitted}");
        if status == StatusCode::CONFLICT {
            use http_body_util::BodyExt;
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let problem = std::str::from_utf8(&body).unwrap();
            assert!(problem.contains("recovery window"));
        }
        let stored = jobs.get_step(&id).await.unwrap().unwrap();
        let events = jobs.recorded_events();
        let written = &events[before..];
        if status == StatusCode::OK {
            assert_eq!(stored.status, StepStatus::Active);
            assert_eq!(stored.assignee_id.as_deref(), Some("emp-a"));
            let fact = written
                .iter()
                .find(|event| event.kind == boss_jobs::events::STEP_UPDATED)
                .expect("the admitted claim records a step fact");
            assert_eq!(fact.payload["_actor"], "emp-a");
            assert_eq!(
                fact.payload.get("_claim_intent").and_then(Value::as_str),
                recorded_intent
            );
            assert!(stored.metadata.get("_claim_intent").is_none());
        } else {
            assert_eq!(stored, step);
            assert!(written.is_empty(), "{suffix}: refusal wrote an event");
        }
    }
}

#[tokio::test]
async fn ordinary_step_writers_cannot_forge_slice_reservations() {
    let (jobs, id) = seeded_step(StepStatus::Ready, None).await;
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("test"),
    );
    for key in ["claim_contract", "slice_qualification"] {
        let before = jobs.get_step(&id).await.unwrap().unwrap();
        let events = serde_json::to_value(jobs.recorded_events()).unwrap();
        let patch = serde_json::Map::from_iter([(key.into(), serde_json::json!("forged"))]);
        assert!(
            jobs.merge_step_metadata_at(&id, &patch, &stamp)
                .await
                .is_err()
        );
        assert!(
            jobs.record_step_metadata_if_unchanged_at(
                &id,
                key,
                &serde_json::json!("forged"),
                None,
                &stamp
            )
            .await
            .is_err()
        );
        let (_, read) = jobs.get_step_versioned(&id).await.unwrap().unwrap();
        let mut body = before.clone();
        body.metadata[key] = serde_json::json!("forged");
        assert!(
            jobs.update_step_if_unchanged_at(&body, read, stamp.timestamp, &[])
                .await
                .is_err()
        );
        assert_eq!(jobs.get_step(&id).await.unwrap().unwrap(), before);
        assert_eq!(
            serde_json::to_value(jobs.recorded_events()).unwrap(),
            events
        );
    }
    let ordinary = serde_json::Map::from_iter([("note".into(), serde_json::json!("ordinary"))]);
    assert!(
        jobs.merge_step_metadata_at(&id, &ordinary, &stamp)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_valid_bound_slice_needs_a_trusted_observer_while_its_unbound_sibling_claims() {
    use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
    let workflows = std::sync::Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    let mut spec = WorkflowSpec::platform_seed(
        "qualified-fixture",
        "Qualified",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "start".into(),
                kind: "trigger".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "first".into(),
                kind: "task".into(),
                ready_when: "steps.start.done".into(),
                metadata_defaults: serde_json::json!({"claim_contract":"qualified-slice-v1"}),
                ..Default::default()
            },
            StepSpec {
                title: "second".into(),
                kind: "task".into(),
                ready_when: "steps.start.done".into(),
                metadata_defaults: serde_json::json!({"claim_contract":"qualified-slice-v1"}),
                ..Default::default()
            },
            StepSpec {
                title: "done".into(),
                kind: "outcome".into(),
                ready_when: "steps.first.done AND steps.second.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
        ],
    );
    let mut job = Job::new(
        "qualified-fixture",
        Subject::new("custom", "fixture"),
        "Slices",
        "owner",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
    );
    job.status = JobStatus::Open;
    spec.version = job.workflow_version;
    workflows.seed(spec).unwrap();
    let jobs = InMemoryJobs::new().with_workflows(workflows);
    jobs.create_job_at(&job, Utc::now(), &[]).await.unwrap();
    let mut first = Step::new(job.id, "task", "First", 1);
    first.spec_slug = Some("first".into());
    first.status = StepStatus::Ready;
    first.metadata = serde_json::json!({"claim_contract":"qualified-slice-v1", "slice_qualification":{
        "schema":1,"job":job.id,"step":first.id,"car":Uuid::new_v4(),"head":"a".repeat(40),
        "gate":Uuid::new_v4(),"generation":1,"command":Uuid::new_v4(),"event":Uuid::new_v4()
    }});
    let mut second = Step::new(job.id, "task", "Second", 2);
    second.spec_slug = Some("second".into());
    second.status = StepStatus::Ready;
    second.metadata = serde_json::json!({"claim_contract":"qualified-slice-v1"});
    let mut fixture_seed = first.clone();
    fixture_seed
        .metadata
        .as_object_mut()
        .unwrap()
        .remove("slice_qualification");
    jobs.add_step_at(&fixture_seed, Utc::now(), &[])
        .await
        .unwrap();
    // Only the existing test-support whole-row fixture door plants the
    // bound state; ordinary runtime creation is deliberately refused.
    jobs.update_step_at(&first, Utc::now(), &[]).await.unwrap();
    jobs.add_step_at(&second, Utc::now(), &[]).await.unwrap();
    let before = serde_json::to_value(jobs.recorded_events()).unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("test"),
    );
    let result = jobs.claim_step_at(&first.id, "emp-a", &stamp, &[]).await;
    assert!(
        matches!(result,Err(JobsError::SelectionConflict(ref cause)) if cause.contains("trusted current source-binding observation unavailable")),
        "{result:?}"
    );
    assert_eq!(jobs.get_step(&first.id).await.unwrap().unwrap(), first);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before
    );
    assert!(
        jobs.claim_step_at(&second.id, "emp-a", &stamp, &[])
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_active_holder_is_not_a_durable_replay_of_a_new_bound_dispatch() {
    let (jobs, id) = seeded_step(StepStatus::Ready, None).await;
    let stamp = boss_core::publisher::EventStamp::new(
        "jobs",
        boss_core::actor::ActorId::automation("test"),
    );
    let mut bound = jobs.claim_step_at(&id, "emp-a", &stamp, &[]).await.unwrap();
    bound.metadata = serde_json::json!({"claim_contract":"qualified-slice-v1", "slice_qualification":{"generation":1}});
    jobs.update_step_at(&bound, Utc::now(), &[]).await.unwrap();
    let before = serde_json::to_value(jobs.recorded_events()).unwrap();
    let result = jobs.claim_step_at(&id, "emp-a", &stamp, &[]).await;
    assert!(
        matches!(result, Err(JobsError::SelectionConflict(ref cause)) if cause.contains("slice readiness UNKNOWN")),
        "{result:?}"
    );
    assert_eq!(jobs.get_step(&id).await.unwrap().unwrap(), bound);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before
    );
    let (legacy, legacy_id) = seeded_step(StepStatus::Ready, None).await;
    for _ in 0..2 {
        assert!(
            legacy
                .claim_step_at(&legacy_id, "emp-a", &stamp, &[])
                .await
                .is_ok()
        );
    }
}

#[tokio::test]
async fn a_step_that_is_not_ready_cannot_be_claimed() {
    for status in [
        StepStatus::Pending,
        StepStatus::Completed,
        StepStatus::Skipped,
    ] {
        let (jobs, step_id) = seeded_step(status, None).await;
        let res = jobs
            .claim_step_at(
                &step_id,
                "emp-a",
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test"),
                ),
                &[],
            )
            .await;
        match res {
            Err(JobsError::ClaimConflict { holder, status: st }) => {
                assert_eq!(holder, None);
                assert_ne!(st, "ready");
            }
            other => panic!("claiming a {status:?} step must fail, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_dispatcher_assigned_ready_step_is_not_poachable() {
    // The group-queue lens hides steps another actor already holds;
    // the CAS is the backstop for a stale read racing that hide.
    let (jobs, step_id) = seeded_step(StepStatus::Ready, Some("emp-a")).await;
    let res = jobs
        .claim_step_at(
            &step_id,
            "emp-b",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await;
    match res {
        Err(JobsError::ClaimConflict { holder, status }) => {
            assert_eq!(holder.as_deref(), Some("emp-a"));
            assert_eq!(status, "ready");
        }
        other => panic!("poaching must conflict, got {other:?}"),
    }
}

/// A step seeded with a run edge naming the run that last executed it,
/// beside one ordinary metadata key the claim must not touch.
async fn seeded_step_with_edge(
    status: StepStatus,
    assignee: Option<&str>,
) -> (InMemoryJobs, StepId) {
    let (jobs, step_id) = seeded_step(status, assignee).await;
    let mut step = jobs.get_step(&step_id).await.unwrap().unwrap();
    step.metadata = serde_json::json!({
        boss_jobs::agent_runs::EDGE_KEY: "run-that-went-before",
        "notes": "kept",
    });
    jobs.update_step(&step).await.unwrap();
    (jobs, step_id)
}

/// FRESHNESS OF THE RUN EDGE BELONGS AT THE CLAIM (backlog 9562f6df).
/// A step that came free with the previous run's `agent_run` still on
/// it — freed by any door that did not null it — and was then claimed
/// by someone else, a person in the UI say, kept naming that run, so a
/// completion by the new holder would deliver onto a run that did not
/// do the work. The claim that CHANGES the holder clears the edge.
#[tokio::test]
async fn a_claim_by_a_new_holder_clears_the_previous_runs_edge() {
    let (jobs, step_id) = seeded_step_with_edge(StepStatus::Ready, None).await;
    let won = jobs
        .claim_step_at(
            &step_id,
            "emp-b",
            &boss_core::publisher::EventStamp::new(
                "jobs",
                boss_core::actor::ActorId::automation("test"),
            ),
            &[],
        )
        .await
        .expect("claim");
    assert!(
        won.metadata.get(boss_jobs::agent_runs::EDGE_KEY).is_none(),
        "a new holder must not inherit the previous run's edge: {}",
        won.metadata
    );
    assert_eq!(won.metadata["notes"], "kept", "only the edge is cleared");
    let after = jobs.get_step(&step_id).await.unwrap().unwrap();
    assert!(
        after
            .metadata
            .get(boss_jobs::agent_runs::EDGE_KEY)
            .is_none()
    );
}

/// And a re-claim by the SAME holder is the idempotent no-op it was
/// designed to be — the edge its own dispatch wrote survives it, both
/// on a step it already holds active and on one nominated to it.
#[tokio::test]
async fn a_reclaim_by_the_holder_keeps_its_run_edge() {
    for status in [StepStatus::Active, StepStatus::Ready] {
        let (jobs, step_id) = seeded_step_with_edge(status, Some("emp-a")).await;
        let again = jobs
            .claim_step_at(
                &step_id,
                "emp-a",
                &boss_core::publisher::EventStamp::new(
                    "jobs",
                    boss_core::actor::ActorId::automation("test"),
                ),
                &[],
            )
            .await
            .expect("re-claim by the holder");
        assert_eq!(
            again.metadata[boss_jobs::agent_runs::EDGE_KEY],
            "run-that-went-before",
            "a {status:?} step re-claimed by its holder keeps its edge"
        );
    }
}

/// The automation a Workflow row declares as a step's `individual`
/// audience — the holder every such step is BORN with (materialisation
/// sets `assignee_id` to it).
const EXECUTOR: &str = "automation:boss-step";

fn stamp() -> boss_core::publisher::EventStamp {
    boss_core::publisher::EventStamp::new("jobs", boss_core::actor::ActorId::automation("test"))
}

/// A CLAIM FOR SOMEONE ELSE TAKES A READY STEP FROM ITS DECLARED EXECUTOR
/// (backlog 5d1c0b7a). Every `{individual = "automation:…"}` step is
/// Ready AND held by that automation, so a CAS that admitted only NULL or
/// the new holder answered 409 to the executor's own claim-for on every
/// real step. The route names who a claim may displace; the CAS takes
/// a Ready step held by one of them as though it were free.
#[tokio::test]
async fn a_ready_step_held_by_a_displaceable_holder_goes_to_the_nominee() {
    let (jobs, step_id) = seeded_step_with_edge(StepStatus::Ready, Some(EXECUTOR)).await;
    let won = jobs
        .claim_step_displacing_at(&step_id, "emp-b", &[EXECUTOR.to_string()], &stamp(), &[])
        .await
        .expect("a step held by the declared executor goes to the nominee");
    assert_eq!(won.assignee_id.as_deref(), Some("emp-b"));
    assert_eq!(won.status, StepStatus::Active);
    assert!(
        won.metadata.get(boss_jobs::agent_runs::EDGE_KEY).is_none(),
        "a new holder does not inherit the displaced holder's run edge"
    );
}

/// The displacement is of a READY step only: an active one was claimed,
/// and a claim never takes it from whoever claimed it.
#[tokio::test]
async fn an_active_step_is_never_displaced() {
    let (jobs, step_id) = seeded_step(StepStatus::Active, Some(EXECUTOR)).await;
    match jobs
        .claim_step_displacing_at(&step_id, "emp-b", &[EXECUTOR.to_string()], &stamp(), &[])
        .await
    {
        Err(JobsError::ClaimConflict { holder, status }) => {
            assert_eq!(holder.as_deref(), Some(EXECUTOR));
            assert_eq!(status, "active");
        }
        other => panic!("an active step must not be displaced, got {other:?}"),
    }
}

/// And only the holders the route named: a Ready step someone ELSE holds
/// still conflicts, and the plain claim displaces no one.
#[tokio::test]
async fn a_holder_the_claim_does_not_name_is_not_displaced() {
    let (jobs, step_id) = seeded_step(StepStatus::Ready, Some("emp-a")).await;
    let named_other = jobs
        .claim_step_displacing_at(&step_id, "emp-b", &[EXECUTOR.to_string()], &stamp(), &[])
        .await;
    assert!(
        matches!(named_other, Err(JobsError::ClaimConflict { .. })),
        "{named_other:?}"
    );

    let (jobs, step_id) = seeded_step(StepStatus::Ready, Some(EXECUTOR)).await;
    let plain = jobs.claim_step_at(&step_id, "emp-b", &stamp(), &[]).await;
    assert!(
        matches!(plain, Err(JobsError::ClaimConflict { .. })),
        "{plain:?}"
    );
    let after = jobs.get_step(&step_id).await.unwrap().unwrap();
    assert_eq!(after.assignee_id.as_deref(), Some(EXECUTOR));
    assert_eq!(after.status, StepStatus::Ready);
}

/// A displaceable holder is compared by EXACT spelling: a registered id
/// in the list does not displace a step its login holds, and the login
/// listed does (backlog ce8b7d66, S1/S4 of the review of car 5d1c0b7a).
/// So the route lists every spelling of a displaceable caller. The Pg
/// half, where the alias table exists and could have been consulted, is
/// `a_displaceable_holder_is_one_spelling_and_the_route_lists_each` in
/// `a_claim_for_takes_a_ready_step_from_its_executor_pg.rs`.
#[tokio::test]
async fn a_displaceable_holder_is_compared_by_exact_spelling() {
    let (jobs, step_id) = seeded_step(StepStatus::Ready, Some("claude@algedonic.dev")).await;
    let by_id = jobs
        .claim_step_displacing_at(&step_id, "emp-b", &["agent-claude".into()], &stamp(), &[])
        .await;
    assert!(
        matches!(by_id, Err(JobsError::ClaimConflict { .. })),
        "{by_id:?}"
    );
    let every_spelling = ["agent-claude".to_string(), "claude@algedonic.dev".into()];
    let won = jobs
        .claim_step_displacing_at(&step_id, "emp-b", &every_spelling, &stamp(), &[])
        .await
        .expect("the login, listed, is displaced");
    assert_eq!(won.assignee_id.as_deref(), Some("emp-b"));
}
