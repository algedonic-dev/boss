//! The repository judges the recovery window at its authoritative write.
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{InMemoryJobs, JobsRepository};
use chrono::{DateTime, Duration, Utc};
use serde_json::json;

fn protocol(terminal: bool) -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        "field-service",
        "Held work",
        "test",
        vec!["asset".into()],
        vec![
            StepSpec {
                title: "measure".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                terminal: terminal.then(|| Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
            StepSpec {
                title: "build".into(),
                kind: "task".into(),
                ready_when: "steps.measure.done".into(),
                ..Default::default()
            },
        ],
    )
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-23T00:00:00Z")
        .unwrap()
        .into()
}

async fn fixture<R: JobsRepository>(repo: &R) -> (Job, Step) {
    let mut job = Job::new(
        "field-service",
        Subject::new("asset", "hold-fixture"),
        "Recovery window",
        "emp-owner",
        Priority::Standard,
        now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.opened_at = Some(now());
    repo.create_job_at(&job, now(), &[]).await.unwrap();
    let mut step = Step::new(job.id, "task", "Measure", 0);
    step.status = StepStatus::Ready;
    repo.add_step(&step).await.unwrap();
    (job, step)
}

async fn late_hold_refuses<R: JobsRepository>(repo: &R) {
    let (stale_job, stale_step) = fixture(repo).await;
    let (_, version) = repo
        .get_step_versioned(&stale_step.id)
        .await
        .unwrap()
        .unwrap();
    // Both callers finished their last read before the recovery writer.
    let mut held = stale_job.clone();
    held.metadata = json!({"recovered_at": now().to_rfc3339(), "held_days": 7});
    repo.update_job_at(&held, JobStatus::Open, now(), &[])
        .await
        .unwrap();
    let mut close = stale_job;
    close.status = JobStatus::Closed;
    let events = [
        EventStamp::new("jobs", ActorId::Automation("test".into())).event(
            boss_jobs::events::JOB_UPDATED,
            json!({"job_id": held.id.to_string()}),
        ),
    ];
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into())).with_timestamp(now());
    assert!(
        repo.close_job_at(
            &held.id,
            now().date_naive(),
            &serde_json::Map::new(),
            &stamp,
            &|_| Vec::new()
        )
        .await
        .is_err(),
        "the owned-field close honors the same hold"
    );
    assert!(
        repo.update_job_at(&close, JobStatus::Open, now(), &events)
            .await
            .is_err(),
        "a stale whole-job body cannot erase the newly recorded hold"
    );
    let mut done = stale_step;
    done.status = StepStatus::Completed;
    assert!(
        repo.update_step_if_unchanged_at(&done, version, now(), &events)
            .await
            .is_err(),
        "unchanged step version does not make a late parent hold disappear"
    );
    done.metadata = json!({"disposition":"build"});
    assert!(
        repo.update_step_if_unchanged_at(&done, version, now(), &events)
            .await
            .is_err(),
        "an unavailable pinned protocol cannot prove a nonclosing route"
    );
    done.metadata = json!({});
    done.status = StepStatus::Skipped;
    assert!(
        repo.update_step_if_unchanged_at(&done, version, now(), &events)
            .await
            .is_err(),
        "skipping the last open step cannot bypass the hold"
    );
    done.status = StepStatus::Completed;
    assert_eq!(
        repo.get_job(&held.id).await.unwrap().unwrap().metadata,
        held.metadata
    );
    assert_eq!(
        repo.get_job(&held.id).await.unwrap().unwrap().status,
        JobStatus::Open
    );
    assert_eq!(
        repo.get_step(&done.id).await.unwrap().unwrap().status,
        StepStatus::Ready
    );
    // Exact expiry, including the original stale copies, permits the work.
    let expiry = now() + Duration::days(7);
    repo.update_step_if_unchanged_at(&done, version, expiry, &[])
        .await
        .unwrap();
    repo.update_job_at(&close, JobStatus::Open, expiry, &[])
        .await
        .unwrap();
}

#[tokio::test]
async fn memory_refuses_a_hold_arriving_after_the_last_client_read() {
    let repo = InMemoryJobs::new();
    late_hold_refuses(&repo).await;
    assert!(
        repo.recorded_events().is_empty(),
        "refusals recorded no events"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_refuses_a_hold_arriving_after_the_last_client_read() {
    let db = boss_testing::TestDb::new().await;
    late_hold_refuses(&boss_jobs::PgJobs::new(db.pool.clone())).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0, "refusals recorded no events");
}

async fn boundaries<R: JobsRepository>(repo: &R) {
    for (metadata, at, allowed) in [
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":7}),
            now() + Duration::days(7) - Duration::nanoseconds(1),
            false,
        ),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":7}),
            now() + Duration::days(7),
            true,
        ),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":7}),
            now() + Duration::days(8),
            true,
        ),
        (json!({"held_days":7}), now(), false),
        (json!({"recovered_at":"bad","held_days":7}), now(), false),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":"7"}),
            now(),
            false,
        ),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":0}),
            now(),
            false,
        ),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":i64::MAX}),
            now(),
            false,
        ),
        (
            json!({"recovered_at":now().to_rfc3339(),"held_days":7,"hold_ended":"work taken"}),
            now(),
            false,
        ),
        // Ordinary machine work-taking and relapse remove the marker.
        (
            json!({"recovered_at":now().to_rfc3339(),"hold_ended":"work taken"}),
            now(),
            true,
        ),
        (json!({}), now(), true),
        // Legacy recovery prose without the structured window stays ordinary.
        (json!({"recovered_at":"legacy"}), now(), true),
    ] {
        let (mut job, mut step) = fixture(repo).await;
        job.metadata = metadata;
        repo.update_job_at(&job, JobStatus::Open, now(), &[])
            .await
            .unwrap();
        let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
        step.status = StepStatus::Completed;
        let answer = repo
            .update_step_if_unchanged_at(&step, version, at, &[])
            .await;
        assert_eq!(
            answer.is_ok(),
            allowed,
            "step: {:?}: {answer:?}",
            job.metadata
        );
        job.status = JobStatus::Closed;
        let answer = repo.update_job_at(&job, JobStatus::Open, at, &[]).await;
        assert_eq!(
            answer.is_ok(),
            allowed,
            "job: {:?}: {answer:?}",
            job.metadata
        );
    }
}

#[tokio::test]
async fn memory_preserves_the_recorded_boundary_and_machine_lifecycle() {
    boundaries(&InMemoryJobs::new()).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_preserves_the_recorded_boundary_and_machine_lifecycle() {
    let db = boss_testing::TestDb::new().await;
    boundaries(&boss_jobs::PgJobs::new(db.pool.clone())).await;
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn postgres_completion_waits_for_the_actual_late_hold_writer() {
    use std::sync::Arc;
    let db = boss_testing::TestDb::new().await;
    let repo = Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    for whole_job in [false, true] {
        let (mut job, mut step) = fixture(repo.as_ref()).await;
        let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
        let mut hold_writer = db.pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *hold_writer)
            .await
            .unwrap();
        let hold = json!({"recovered_at":now().to_rfc3339(),"held_days":7});
        sqlx::query("UPDATE jobs SET metadata=$2 WHERE id=$1")
            .bind(*job.id.inner().as_uuid())
            .bind(&hold)
            .execute(&mut *hold_writer)
            .await
            .unwrap();
        job.status = JobStatus::Closed;
        step.status = StepStatus::Completed;
        let (job_id, step_id) = (job.id, step.id);
        let other = repo.clone();
        let mut closing = tokio::spawn(async move {
            if whole_job {
                other.update_job_at(&job, JobStatus::Open, now(), &[]).await
            } else {
                other
                    .update_step_if_unchanged_at(&step, version, now(), &[])
                    .await
            }
        });
        // Witness an actual database lock wait, never assume arrival from delay.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                tokio::select! {
                    result = &mut closing => panic!("completion escaped the hold transaction: {result:?}"),
                    blocked = sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))"
                    ).bind(pid).fetch_one(&db.pool) => {
                        if blocked.unwrap() { break; }
                    }
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("completion reached the authoritative hold lock");
        hold_writer.commit().await.unwrap();
        assert!(
            closing.await.unwrap().is_err(),
            "the committed late hold refuses completion"
        );
        let after = repo.get_job(&job_id).await.unwrap().unwrap();
        assert_eq!(after.status, JobStatus::Open);
        assert_eq!(after.metadata, hold);
        assert_eq!(
            repo.get_step(&step_id).await.unwrap().unwrap().status,
            StepStatus::Ready
        );
    }
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread")]
async fn postgres_recovery_intent_claim_waits_for_the_actual_late_hold_writer() {
    use boss_jobs::recovery_hold::ClaimIntent;
    use std::sync::Arc;

    let db = boss_testing::TestDb::new().await;
    let repo = Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let (job, step) = fixture(repo.as_ref()).await;
    let step_id = step.id;
    let mut hold_writer = db.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *hold_writer)
        .await
        .unwrap();
    let hold = json!({"recovered_at":now().to_rfc3339(),"held_days":7});
    sqlx::query("UPDATE jobs SET metadata=$2 WHERE id=$1")
        .bind(*job.id.inner().as_uuid())
        .bind(&hold)
        .execute(&mut *hold_writer)
        .await
        .unwrap();
    let other = Arc::clone(&repo);
    let mut claiming = tokio::spawn(async move {
        let stamp = EventStamp::new("jobs", ActorId::automation("recovery-claim-test"))
            .with_timestamp(now());
        other
            .claim_step_displacing_with_intent_at(
                &step_id,
                "emp-owner",
                &[],
                Some(ClaimIntent::Ordinary),
                &stamp,
                &[],
            )
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            tokio::select! {
                result = &mut claiming => panic!("claim escaped the hold transaction: {result:?}"),
                blocked = sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))"
                ).bind(pid).fetch_one(&db.pool) => {
                    if blocked.unwrap() { break; }
                }
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("claim reached the authoritative hold lock");
    hold_writer.commit().await.unwrap();
    assert!(matches!(
        claiming.await.unwrap(),
        Err(boss_jobs::port::JobsError::RecoveryHold(_))
    ));
    assert_eq!(repo.get_step(&step_id).await.unwrap(), Some(step));
    assert_eq!(repo.get_job(&job.id).await.unwrap().unwrap().metadata, hold);
}

async fn routing<R: JobsRepository>(repo: &R, terminal: bool) {
    for disposition in ["build", "design", "verify"] {
        for last in [false, true] {
            let (mut job, mut step) = fixture(repo).await;
            job.metadata = json!({"recovered_at":now().to_rfc3339(),"held_days":7});
            repo.update_job_at(&job, JobStatus::Open, now(), &[])
                .await
                .unwrap();
            if !last {
                repo.add_step(&Step::new(job.id, "task", "Real work", 1))
                    .await
                    .unwrap();
            }
            let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
            step.status = StepStatus::Completed;
            step.metadata = json!({"disposition":disposition});
            let result = repo
                .update_step_if_unchanged_at(&step, version, now(), &[])
                .await;
            assert_eq!(
                result.is_ok(),
                !terminal && !last,
                "disposition={disposition}, declared_terminal={terminal}, last={last}: {result:?}"
            );
            if last {
                let mut forged = step.clone();
                forged.sign_offs_required = vec!["invented-unsatisfied-role".into()];
                assert!(
                    repo.update_step_if_unchanged_at(&forged, version, now(), &[])
                        .await
                        .is_err(),
                    "the row preserves its real requirements; a caller cannot disguise a closing step as unsigned"
                );
            }
            // A prior routing label on a packet is never a whole-job close waiver.
            job.status = JobStatus::Closed;
            job.metadata["disposition"] = disposition.into();
            assert!(
                repo.update_job_at(&job, JobStatus::Open, now(), &[])
                    .await
                    .is_err()
            );
        }
    }
    // Settling a real-work route prunes branches before the machine's
    // next hold-end tick. A skipped terminal is not a completed terminal.
    let (mut job, mut step) = fixture(repo).await;
    repo.add_step(&Step::new(job.id, "task", "Real work", 1))
        .await
        .unwrap();
    job.metadata = json!({"recovered_at":now().to_rfc3339(),"held_days":7});
    repo.update_job_at(&job, JobStatus::Open, now(), &[])
        .await
        .unwrap();
    let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
    step.status = StepStatus::Skipped;
    repo.update_step_if_unchanged_at(&step, version, now(), &[])
        .await
        .expect("a nonclosing branch prune remains permitted");
}

#[tokio::test]
async fn http_real_work_routing_prunes_unused_branches_without_ending_the_hold() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use boss_core::{port::EventBus, publisher::DomainPublisher};
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;
    let mut spec = protocol(false);
    spec.steps[1].ready_when =
        "steps.measure.done AND steps.measure.metadata.disposition = \"build\"".into();
    spec.steps.push(StepSpec {
        title: "stale".into(),
        kind: "outcome".into(),
        ready_when: "steps.measure.done AND steps.measure.metadata.disposition = \"stale\"".into(),
        terminal: Some(Terminal {
            outcome: "stale".into(),
        }),
        ..Default::default()
    });
    let registry = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    registry.seed(spec.clone()).unwrap();
    let repo = Arc::new(InMemoryJobs::new().with_workflows(registry.clone()));
    let mut job = Job::new(
        "field-service",
        Subject::new("asset", "branch-fixture"),
        "Take real work",
        "emp-owner",
        Priority::Standard,
        now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = json!({"recovered_at":Utc::now().to_rfc3339(),"held_days":7});
    repo.create_job_at(&job, now(), &[]).await.unwrap();
    let mut steps = boss_jobs::registry::materialize_steps(
        &spec,
        &job.subject,
        job.id,
        &job.metadata,
        boss_core::job::StepId::new,
    );
    steps[0].status = StepStatus::Ready;
    steps[0].metadata = json!({"disposition":"build"});
    for step in &steps {
        repo.add_step(step).await.unwrap();
    }
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    );
    let bus = boss_testing::RecordingEventBus::new();
    let bus_port: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState {
        kind_registry: Some(registry),
        ..JobsApiState::minimal(
            repo.clone(),
            bus,
            DomainPublisher::new(bus_port, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let request=Request::builder().method("PUT")
        .uri(format!("/api/jobs/{}/steps/{}",job.id,steps[0].id))
        .header("content-type","application/json")
        .header("x-boss-user",r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#)
        .body(Body::from(json!({"status":"completed"}).to_string())).unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(
        repo.get_step(&steps[1].id).await.unwrap().unwrap().status,
        StepStatus::Ready
    );
    assert_eq!(
        repo.get_step(&steps[2].id).await.unwrap().unwrap().status,
        StepStatus::Skipped
    );
    let after = repo.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(after.status, JobStatus::Open);
    assert_eq!(after.metadata["held_days"], 7);
}

#[tokio::test]
async fn memory_real_work_routing_must_leave_the_packet_open() {
    for terminal in [false, true] {
        let registry = std::sync::Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
        registry.seed(protocol(terminal)).unwrap();
        // The latest version says the opposite; the packet's pinned v1 decides.
        let mut later = protocol(!terminal);
        later.version = 2;
        registry.seed(later).unwrap();
        routing(&InMemoryJobs::new().with_workflows(registry), terminal).await;
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_real_work_routing_must_leave_the_packet_open() {
    use boss_jobs::WorkflowRegistry;
    for terminal in [false, true] {
        let db = boss_testing::TestDb::new().await;
        let registry = boss_jobs::registry::PgWorkflows::for_fixture(db.pool.clone());
        let actor = ActorId::Automation("test".into());
        registry
            .create_draft(protocol(terminal), &actor, now())
            .await
            .unwrap();
        registry
            .create_draft(protocol(!terminal), &actor, now())
            .await
            .unwrap();
        routing(&boss_jobs::PgJobs::new(db.pool.clone()), terminal).await;
    }
}

#[tokio::test]
async fn http_refuses_held_completion_and_whole_job_close_as_conflicts_without_events() {
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use boss_core::{port::EventBus, publisher::DomainPublisher};
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;
    let repo = Arc::new(InMemoryJobs::new());
    let (mut job, step) = fixture(repo.as_ref()).await;
    let mut stale_edit = job.clone();
    stale_edit.title = "Edited title".into();
    // HTTP records events on the wall clock. The injected port tests above
    // own exact domain boundaries; this fixture must not expire as CI ages.
    let recovered_at = Utc::now().to_rfc3339();
    job.metadata = json!({"recovered_at":recovered_at,"held_days":7});
    repo.update_job_at(&job, JobStatus::Open, now(), &[])
        .await
        .unwrap();
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Close, Resource::job(), Scope::All)
            .allow("platform-admin", Action::Read, Resource::step(), Scope::All)
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    );
    let bus = boss_testing::RecordingEventBus::new();
    let bus_port: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState::minimal(
        repo.clone(),
        bus.clone(),
        DomainPublisher::new(bus_port, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let mut closed = job.clone();
    closed.status = JobStatus::Closed;
    for (path, body) in [
        (
            format!("/api/jobs/{}/steps/{}", job.id, step.id),
            json!({"status":"completed"}),
        ),
        (
            format!("/api/jobs/{}", job.id),
            serde_json::to_value(&closed).unwrap(),
        ),
    ] {
        let request = Request::builder().method("PUT").uri(path)
            .header("content-type", "application/json")
            .header("x-boss-user", r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#)
            .body(Body::from(body.to_string())).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains("recovery hold refused:"), "{text}");
        assert!(repo.recorded_events().is_empty());
        assert!(bus.events().is_empty());
    }
    assert_eq!(
        repo.get_job(&job.id).await.unwrap().unwrap().status,
        JobStatus::Open
    );
    assert_eq!(
        repo.get_step(&step.id).await.unwrap().unwrap().status,
        StepStatus::Ready
    );
    // An open edit can have been prepared before the machine wrote the
    // hold. Replacing the Job's body must keep the machine's fields in
    // both the projection and the full-row event.
    let put_job = |body: &Job| {
        Request::put(format!("/api/jobs/{}", body.id))
            .header("content-type", "application/json")
            .header("x-boss-user", r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#)
            .body(Body::from(serde_json::to_vec(body).unwrap()))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(put_job(&stale_edit))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let stored = repo.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Edited title");
    assert_eq!(
        stored.metadata["recovered_at"],
        job.metadata["recovered_at"]
    );
    assert_eq!(stored.metadata["held_days"], 7);
    let events = repo.recorded_events();
    let edited = events
        .iter()
        .find(|event| event.kind == boss_jobs::events::JOB_UPDATED)
        .expect("the ordinary edit records its resulting job");
    assert_eq!(edited.payload["metadata"], stored.metadata);

    // The job door already read the first recovery, then the machine
    // recorded a new instant. The compare must precede any row or event
    // write even though the status and the window length did not change.
    let restarted_at = (Utc::now() + Duration::seconds(1)).to_rfc3339();
    let expected_at = restarted_at.clone();
    repo.change_job_after_next_read(&job.id, move |job| {
        job.metadata["recovered_at"] = json!(restarted_at);
    });
    stale_edit.title = "Raced edit".into();
    assert_eq!(
        app.clone()
            .oneshot(put_job(&stale_edit))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let stored = repo.get_job(&job.id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Edited title");
    assert_eq!(stored.metadata["recovered_at"], expected_at);
    assert_eq!(stored.metadata["held_days"], 7);
    assert_eq!(repo.recorded_events().len(), events.len());

    // Control: the machine's ordinary recorded work-taking end permits
    // the very same HTTP completion and its normal terminal close.
    job.metadata = json!({"recovered_at":recovered_at,"hold_ended":"work taken"});
    repo.update_job_at(&job, JobStatus::Open, now(), &[])
        .await
        .unwrap();
    let request = Request::builder().method("PUT")
        .uri(format!("/api/jobs/{}/steps/{}", job.id, step.id))
        .header("content-type", "application/json")
        .header("x-boss-user", r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":null}"#)
        .body(Body::from(json!({"status":"completed"}).to_string())).unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        repo.get_job(&job.id).await.unwrap().unwrap().status,
        JobStatus::Closed
    );
    assert!(!repo.recorded_events().is_empty());
}

async fn held_translation<R: JobsRepository>(repo: &R) -> boss_jobs::packet_translation::Request {
    use boss_jobs::{conditional_metadata::Expected, packet_translation as pt};
    use std::collections::BTreeMap;
    let (mut source, step) = fixture(repo).await;
    source.metadata = json!({"recovered_at":now().to_rfc3339(),"held_days":7});
    repo.update_job_at(&source, JobStatus::Open, now(), &[])
        .await
        .unwrap();
    source = repo.get_job(&source.id).await.unwrap().unwrap();
    let (_, version) = repo.get_step_versioned(&step.id).await.unwrap().unwrap();
    let mut successor = Job::new(
        "field-service",
        Subject::new("asset", "hold-successor"),
        "Successor",
        "emp-owner",
        Priority::Standard,
        now().date_naive(),
    );
    successor.status = JobStatus::Open;
    successor.opened_at = Some(now());
    let request = pt::Request {
        translation: pt::Translation {
            basis: pt::TranslationBasis {
                source: source.id,
                workflow_kind: source.kind.clone(),
                workflow_version: source.workflow_version,
                steps: vec![pt::StepExpectation {
                    id: step.id,
                    status: step.status,
                    assignee_id: step.assignee_id.clone(),
                    version: version.scoped_token(&step.job_id, &step.id),
                }],
                metadata: BTreeMap::from([(
                    "successor".into(),
                    Expected {
                        present: false,
                        value: serde_json::Value::Null,
                    },
                )]),
            },
            terminal: pt::Terminal {
                step: step.id,
                outcome: "superseded".into(),
            },
            edges: serde_json::Map::from_iter([(
                "successor".into(),
                json!(successor.id.to_string()),
            )]),
            successor: successor.clone(),
            successor_steps: Vec::new(),
        },
        successor_job_events: vec![
            EventStamp::new("jobs", ActorId::Automation("test".into())).event(
                boss_jobs::events::JOB_CREATED,
                serde_json::to_value(&successor).unwrap(),
            ),
        ],
        successor_step_events: Vec::new(),
    };
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into())).with_timestamp(now());
    let answer = repo
        .translate_packet_at(
            &request,
            &stamp,
            tokio::time::Instant::now() + std::time::Duration::from_secs(10),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
    assert!(
        matches!(&answer,pt::Outcome::Refused(pt::Refusal::Invalid(reason)) if reason.contains("recovery window")),
        "held translation: {answer:?}"
    );
    assert_eq!(
        repo.get_job(&source.id).await.unwrap().unwrap().metadata,
        source.metadata
    );
    assert_eq!(
        repo.get_job(&source.id).await.unwrap().unwrap().status,
        JobStatus::Open
    );
    assert_eq!(
        repo.get_step(&step.id).await.unwrap().unwrap().status,
        StepStatus::Ready
    );
    assert!(repo.get_job(&successor.id).await.unwrap().is_none());
    request
}

async fn expired_translation<R: JobsRepository>(
    repo: &R,
    request: &boss_jobs::packet_translation::Request,
) {
    let stamp = EventStamp::new("jobs", ActorId::Automation("test".into()))
        .with_timestamp(now() + Duration::days(7));
    let answer = repo
        .translate_packet_at(
            request,
            &stamp,
            tokio::time::Instant::now() + std::time::Duration::from_secs(10),
            &|_| Vec::new(),
        )
        .await
        .unwrap();
    assert!(
        matches!(
            answer,
            boss_jobs::packet_translation::Outcome::Translated { .. }
        ),
        "expiry control: {answer:?}"
    );
}

#[tokio::test]
async fn memory_translation_refuses_the_hold_without_admission_or_events() {
    let repo = InMemoryJobs::new();
    let request = held_translation(&repo).await;
    assert!(repo.recorded_events().is_empty());
    expired_translation(&repo, &request).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_translation_refuses_the_hold_without_admission_or_events() {
    let db = boss_testing::TestDb::new().await;
    let repo = boss_jobs::PgJobs::new(db.pool.clone());
    let request = held_translation(&repo).await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    expired_translation(&repo, &request).await;
}
