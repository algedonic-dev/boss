//! A car's builder cannot claim the car's review, at the claim door
//! itself (backlog 2b927025, design d32b58b7 step 3).
//!
//! THE DEFECT. Distinctness lived in two places that were not the door:
//! the station pull's filter skipped a review step for the actor its car
//! records as `built_by`, and a coordinator nominated someone else by
//! hand. Every other claim was admitted — measured 2026-11-17, about 20
//! review nominations were made by hand to keep builders off their own
//! cars, with 45 open cars waiting at review.
//!
//! THE RULE, pinned through the real router: a ready review on a car is
//! claimable by any seat the step admits EXCEPT the actor that built the
//! car. The door judges the HOLDER — the claimant, or the one it is
//! claimed for — in every spelling the agents registry names, because
//! `built_by` records the login a builder signed with while a claim may
//! carry the registered id. The refusal names the holder, the builder
//! and the rule; the step stays ready and nobody's. A step that is not a
//! review, and a review whose holder did not build the car, are claimed
//! as before.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publish::PublishMode;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::agent_budget::BudgetDoor;
use boss_jobs::agent_runs::InMemoryAgentRuns;
use boss_jobs::agents::types::AgentInput;
use boss_jobs::agents::{AgentsRegistry, InMemoryAgents};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest};
use chrono::NaiveDate;
use uuid::Uuid;

/// The seat that built the car, by the login `boss dispatch --started`
/// stamps as `built_by`, and its registered id.
const BUILDER_LOGIN: &str = "claude@algedonic.dev";
const BUILDER_ID: &str = "agent-claude";
/// Another seat, which may review it.
const OTHER_ID: &str = "agent-codex";
const OTHER_LOGIN: &str = "codex@algedonic.dev";
/// A third seat, which built nothing on the car.
const THIRD_ID: &str = "agent-claude-b";
const THIRD_LOGIN: &str = "claude-b@algedonic.dev";

/// A held car whose build is recorded as `built_by`.
fn car(built_by: &str) -> Job {
    car_with(serde_json::json!({ boss_jobs::car::BUILT_BY: built_by }))
}

/// A held car carrying exactly `metadata`.
fn car_with(metadata: serde_json::Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::new_v4()),
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            boss_jobs::regions::CAR_KIND,
            Subject::new("custom", "bosspipeline"),
            "A car held at review",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 18).unwrap(),
        )
    }
}

/// A ready step on `job` carrying an agent block of `profile`.
fn agent_step(job: &Job, slug: &str, profile: &str) -> Step {
    Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some(slug.into()),
        status: StepStatus::Ready,
        metadata: serde_json::json!({
            "authority_role": "platform-admin",
            "agent_profile": profile,
            "agent_model": "opus-5-5",
            "agent_budget_usd": 3.0,
            "agent_effort": "high",
        }),
        ..Step::new(job.id, "task", slug, 1)
    }
}

async fn agents() -> Arc<InMemoryAgents> {
    let agents = Arc::new(InMemoryAgents::new());
    let row = |id: &str, login: &str| AgentInput {
        factory_rotation: Some(true),
        id: id.into(),
        display_name: id.into(),
        default_model: "opus-5-5".into(),
        model_class: None,
        aliases: vec![login.into()],
        role: Some("platform-admin".into()),
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        stations: None,
    };
    agents
        .publish(
            &[
                row(BUILDER_ID, BUILDER_LOGIN),
                row(OTHER_ID, OTHER_LOGIN),
                row(THIRD_ID, THIRD_LOGIN),
            ],
            PublishMode::Take,
            &EventStamp::new("jobs", ActorId::Automation("test".into())),
        )
        .await
        .expect("the rows land");
    agents
}

/// The router as the live policy grants platform-admin: step writes in
/// every scope, and `step-assign` (the coordinator's claim-for).
fn app(jobs: Arc<InMemoryJobs>, agents: Arc<InMemoryAgents>) -> axum::Router {
    app_with_workflows(jobs, agents, None)
}

fn app_with_workflows<R: JobsRepository + 'static>(
    jobs: Arc<R>,
    agents: Arc<InMemoryAgents>,
    kind_registry: Option<Arc<dyn WorkflowRegistry>>,
) -> axum::Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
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
                Resource::step_assign(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        kind_registry,
        agents: Some(agents.clone()),
        agent_budget: Some(Arc::new(BudgetDoor {
            agents,
            runs: Arc::new(InMemoryAgentRuns::new(vec![])),
        })),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

async fn claim(
    app: &axum::Router,
    step: &Step,
    signer: &str,
    claimed_for: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let query = claimed_for
        .map(|who| format!("?claimed_for={who}"))
        .unwrap_or_default();
    let resp = TestRequest::post(format!(
        "/api/jobs/{}/steps/{}/claim{query}",
        step.job_id, step.id
    ))
    .as_user(signer, "platform-admin")
    .send(app)
    .await;
    let body = serde_json::from_slice(&resp.body_bytes).unwrap_or(serde_json::Value::Null);
    (resp.status, body)
}

async fn seeded(built_by: &str, profile: &str) -> (axum::Router, Arc<InMemoryJobs>, Step) {
    let jobs = Arc::new(InMemoryJobs::new());
    let job = car(built_by);
    jobs.create_job(&job).await.unwrap();
    let step = agent_step(&job, boss_jobs::car::REVIEW_SLUG, profile);
    jobs.add_step(&step).await.unwrap();
    (app(jobs.clone(), agents().await), jobs, step)
}

/// The builder, signing in either spelling, is refused its own car's
/// review; the refusal names the holder, the builder and the rule, and
/// the step stays ready and nobody's for another seat to pull.
#[tokio::test]
async fn the_builder_is_refused_its_own_cars_review_in_every_spelling() {
    for signer in [BUILDER_LOGIN, BUILDER_ID] {
        let (app, jobs, step) = seeded(BUILDER_LOGIN, "reviewer").await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "signed as {signer}: {body}");
        assert_eq!(body["built_by"], BUILDER_LOGIN, "{body}");
        assert_eq!(body["holder"], signer, "{body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("built this car")),
            "the refusal says why: {body}"
        );
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Ready, "signed as {signer}");
        assert_eq!(stored.assignee_id, None, "signed as {signer}");
    }
}

/// A claim FOR the builder is judged on the holder, not the caller: a
/// coordinator cannot hand the builder its own review either.
#[tokio::test]
async fn a_claim_for_the_builder_is_refused_on_the_holder() {
    let (app, jobs, step) = seeded(OTHER_LOGIN, "reviewer").await;
    let (status, body) = claim(&app, &step, BUILDER_LOGIN, Some(OTHER_ID)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["holder"], OTHER_ID, "{body}");
    assert_eq!(body["built_by"], OTHER_LOGIN, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
}

/// Any other seat takes the review, for itself or claimed for it.
#[tokio::test]
async fn any_other_seat_claims_the_review() {
    let (app, jobs, step) = seeded(BUILDER_LOGIN, "reviewer").await;
    let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);

    let (app, jobs, step) = seeded(BUILDER_LOGIN, "reviewer").await;
    let (status, body) = claim(&app, &step, BUILDER_LOGIN, Some(OTHER_ID)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.assignee_id.as_deref(), Some(OTHER_ID));
}

// ---------------------------------------------------------------------------
// THE LATEST EDITOR, NOT THE FIRST (backlog 74515a2c, design efb0e44d car 1;
// David's decision 197882a9, 2026-12-01: "a change's reviewer may not be its
// most recent editor; earlier editors may"). `agent_run` names the run of
// the car's last green, so after a repair it names the repairer, while
// `built_by` keeps the original builder. Until this car the door read
// `built_by` alone: it refused the original builder and admitted the
// repairer, the reverse of the rule, and a car the auto-park filed with no
// `built_by` (most cars since 2026-11-26) refused nobody at all.

/// An `agent-run` packet whose `metadata.agent` is `agent`.
fn run(agent: &str) -> Job {
    car_with(serde_json::json!({ "agent": agent }))
}

/// A car carrying `metadata`, with `run` stored beside it when given, and
/// a ready `reviewer` review on the car.
async fn seeded_with(
    metadata: serde_json::Value,
    run: Option<&Job>,
) -> (axum::Router, Arc<InMemoryJobs>, Step) {
    let jobs = Arc::new(InMemoryJobs::new());
    if let Some(run) = run {
        jobs.create_job(run).await.unwrap();
    }
    let job = car_with(metadata);
    jobs.create_job(&job).await.unwrap();
    let step = agent_step(&job, boss_jobs::car::REVIEW_SLUG, "reviewer");
    jobs.add_step(&step).await.unwrap();
    (app(jobs.clone(), agents().await), jobs, step)
}

/// The brief's own case: a car built by seat A and repaired by seat B is
/// refused to B and offered to A and to C.
#[tokio::test]
async fn a_repaired_cars_review_is_refused_to_its_repairer_and_offered_to_its_builder() {
    let repair = run(OTHER_ID);
    let metadata = serde_json::json!({
        boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
        "agent_run": repair.id.to_string(),
    });

    let (app, jobs, step) = seeded_with(metadata.clone(), Some(&repair)).await;
    let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the repairer: {body}");
    assert_eq!(body["latest_editor"], OTHER_ID, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
    assert_eq!(stored.assignee_id, None);

    for signer in [BUILDER_LOGIN, THIRD_LOGIN] {
        let (app, jobs, step) = seeded_with(metadata.clone(), Some(&repair)).await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(status, StatusCode::OK, "signed as {signer}: {body}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Active, "signed as {signer}");
    }
}

/// THE NAME GONE, THE RULE STAYS (efe5454e). A re-review whose CHANGES a
/// repair answered now stands ready and nobody's: the claim door alone
/// keeps its latest editor out. The step is as the return leaves it, its
/// run edge still naming the first round's closed run. The repairer is
/// refused in either spelling and by a claim made for it, and the step
/// stays nobody's; the seat that asked for the changes and the car's
/// first builder may each take it.
#[tokio::test]
async fn an_unnamed_re_review_is_refused_to_its_repairer_and_open_to_the_other_seats() {
    let repair = run(OTHER_ID);
    let seed = || async {
        let (app, jobs, mut step) = seeded_with(
            serde_json::json!({
                boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
                "agent_run": repair.id.to_string(),
            }),
            Some(&repair),
        )
        .await;
        let first_round = run(THIRD_ID);
        jobs.create_job(&first_round).await.unwrap();
        let held = "b".repeat(40);
        step.metadata["hold"] = serde_json::json!("trust boundary");
        step.metadata["hold_sha"] = serde_json::json!(held);
        step.metadata["agent_run"] = serde_json::json!(first_round.id.to_string());
        step.metadata["returned_to_station"] = serde_json::json!({
            "reason": "repaired", "actor": THIRD_ID, "holder": THIRD_ID,
            "reviewed_sha": "a".repeat(40), "hold_sha": held,
        });
        jobs.update_step(&step).await.unwrap();
        (app, jobs, step)
    };
    for (signer, claimed_for) in [
        (OTHER_LOGIN, None),
        (OTHER_ID, None),
        (THIRD_LOGIN, Some(OTHER_ID)),
    ] {
        let (app, jobs, step) = seed().await;
        let (status, body) = claim(&app, &step, signer, claimed_for).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{signer}: {body}");
        assert_eq!(body["latest_editor"], OTHER_ID, "{body}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Ready, "{signer}");
        assert_eq!(stored.assignee_id, None, "{signer}");
    }
    for signer in [THIRD_LOGIN, BUILDER_LOGIN] {
        let (app, jobs, step) = seed().await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(status, StatusCode::OK, "{signer}: {body}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Active, "{signer}");
    }
}

/// A car the auto-park filed records no `built_by`, only its run: the
/// run's agent is its editor and is refused; another seat claims it.
#[tokio::test]
async fn a_car_with_only_its_run_refuses_the_runs_agent() {
    let build = run(BUILDER_ID);
    let metadata = serde_json::json!({ "agent_run": build.id.to_string() });

    let (app, _, step) = seeded_with(metadata.clone(), Some(&build)).await;
    let (status, body) = claim(&app, &step, BUILDER_LOGIN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["latest_editor"], BUILDER_ID, "{body}");

    let (app, _, step) = seeded_with(metadata, Some(&build)).await;
    let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// A car the auto-park filed from a gate that named no run records the
/// gate-run's `opened_by` as `built_by` — the REGISTERED id admission
/// stamps, not a login (backlog fd463d62). That seat is refused in every
/// spelling its agents row names; an independent seat claims the review.
#[tokio::test]
async fn a_car_whose_editor_is_its_gates_opener_refuses_that_seat_only() {
    let metadata = serde_json::json!({ boss_jobs::car::BUILT_BY: BUILDER_ID });
    for signer in [BUILDER_LOGIN, BUILDER_ID] {
        let (app, jobs, step) = seeded_with(metadata.clone(), None).await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "signed as {signer}: {body}");
        assert_eq!(body["latest_editor"], BUILDER_ID, "{body}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Ready, "signed as {signer}");
    }
    let (app, jobs, step) = seeded_with(metadata, None).await;
    let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
}

/// A car that records no editor at all, neither `built_by` nor a
/// readable run, FAILS CLOSED: no seat may claim its review, and the
/// refusal says the car records no editor (design efb0e44d D2).
#[tokio::test]
async fn a_car_with_no_recorded_editor_is_refused_to_every_seat() {
    for signer in [BUILDER_LOGIN, OTHER_LOGIN, THIRD_LOGIN] {
        let (app, jobs, step) = seeded_with(serde_json::json!({}), None).await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "signed as {signer}: {body}");
        assert!(
            body["error"]
                .as_str()
                .is_some_and(|e| e.contains("records no editor")),
            "the refusal says why: {body}"
        );
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Ready, "signed as {signer}");
    }
}

/// A run the car names that is not in the record falls back to
/// `built_by`, which still refuses its builder.
#[tokio::test]
async fn a_car_whose_run_is_not_recorded_falls_back_to_built_by() {
    let metadata = serde_json::json!({
        boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
        "agent_run": Uuid::new_v4().to_string(),
    });
    let (app, _, step) = seeded_with(metadata.clone(), None).await;
    let (status, body) = claim(&app, &step, BUILDER_ID, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["latest_editor"], BUILDER_LOGIN, "{body}");

    let (app, _, step) = seeded_with(metadata, None).await;
    let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The rule is the review profile's alone: the builder still claims a
/// step of its own car that is not a review.
#[tokio::test]
async fn a_step_that_is_not_a_review_is_claimed_by_its_builder() {
    let (app, jobs, step) = seeded(BUILDER_LOGIN, "builder").await;
    let (status, body) = claim(&app, &step, BUILDER_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
}

const NOMINATION_KEY: &str = "nomination_requested";

fn nomination(holder: &str) -> serde_json::Value {
    serde_json::json!({ "assignee_id": holder, "why": "next review", "by": THIRD_ID })
}

async fn name_reviewer(
    app: &axum::Router,
    step: &Step,
    door: &str,
    holder: &str,
) -> boss_testing::TestResponse {
    let path = format!("/api/jobs/{}/steps/{}", step.job_id, step.id);
    let (request, body) = match door {
        "put" => (
            TestRequest::put(path),
            serde_json::json!({ "assignee_id": holder }),
        ),
        "manual" => (
            TestRequest::new(Method::PATCH, format!("{path}/metadata")),
            serde_json::json!({ (NOMINATION_KEY): nomination(holder) }),
        ),
        "automatic" => (
            TestRequest::post(format!("{path}/nominate-if-unassigned")),
            nomination(holder),
        ),
        _ => unreachable!(),
    };
    request
        .as_user(THIRD_LOGIN, "platform-admin")
        .json(&body)
        .send(app)
        .await
}

#[tokio::test]
async fn review_nomination_refuses_the_latest_editor_in_each_assignment_door() {
    let repair = run(OTHER_ID);
    let metadata = serde_json::json!({
        boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
        "agent_run": repair.id.to_string(),
    });

    for door in ["put", "manual", "automatic"] {
        let (app, jobs, step) = seeded_with(metadata.clone(), Some(&repair)).await;
        let response = name_reviewer(&app, &step, door, OTHER_LOGIN).await;
        response.assert_status(StatusCode::FORBIDDEN);
        let body: serde_json::Value = serde_json::from_slice(&response.body_bytes).unwrap();
        assert_eq!(body["holder"], OTHER_LOGIN, "door {door}");
        assert_eq!(body["latest_editor"], OTHER_ID, "door {door}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored, step, "door {door} must write nothing");

        let response = name_reviewer(&app, &step, door, BUILDER_ID).await;
        response.assert_status(StatusCode::NO_CONTENT);
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        if door != "manual" {
            assert_eq!(
                stored.assignee_id.as_deref(),
                Some(BUILDER_ID),
                "door {door}"
            );
        }
        if door != "put" {
            assert_eq!(
                stored.metadata[NOMINATION_KEY]["assignee_id"], BUILDER_ID,
                "door {door}"
            );
        }
    }
}

#[tokio::test]
async fn a_review_nomination_without_a_recorded_editor_writes_nothing() {
    for door in ["put", "manual", "automatic"] {
        let (app, jobs, step) = seeded_with(serde_json::json!({}), None).await;
        let response = name_reviewer(&app, &step, door, OTHER_LOGIN).await;
        response.assert_status(StatusCode::FORBIDDEN);
        assert!(String::from_utf8_lossy(&response.body_bytes).contains("records no editor"));
        assert_eq!(
            jobs.get_step(&step.id).await.unwrap().unwrap(),
            step,
            "door {door}"
        );
    }
}

#[tokio::test]
async fn review_nomination_cannot_use_the_first_builder_when_the_latest_green_read_fails() {
    let repair = run(OTHER_ID);
    let metadata = serde_json::json!({
        boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
        "agent_run": repair.id.to_string(),
    });
    for door in ["put", "manual", "automatic"] {
        let (app, jobs, step) = seeded_with(metadata.clone(), Some(&repair)).await;
        jobs.fail_job_read(&repair.id);
        let response = name_reviewer(&app, &step, door, THIRD_ID).await;
        response.assert_status(StatusCode::INTERNAL_SERVER_ERROR);
        assert!(String::from_utf8_lossy(&response.body_bytes).contains("latest green"));
        assert_eq!(
            jobs.get_step(&step.id).await.unwrap().unwrap(),
            step,
            "door {door}"
        );
    }
}

#[tokio::test]
async fn a_declared_review_rule_is_judged_without_an_agent_profile() {
    let jobs = Arc::new(InMemoryJobs::new());
    let job = car(BUILDER_ID);
    jobs.create_job(&job).await.unwrap();
    let step = Step {
        status: StepStatus::Ready,
        metadata: serde_json::json!({ "eligibility": ["not-latest-editor"] }),
        ..Step::new(job.id, "task", "Independent judgment", 1)
    };
    jobs.add_step(&step).await.unwrap();
    let app = app(jobs.clone(), agents().await);

    let response = name_reviewer(&app, &step, "put", BUILDER_LOGIN).await;
    response.assert_status(StatusCode::FORBIDDEN);
    assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
}

#[tokio::test]
async fn a_legacy_car_step_needs_a_readable_workflow_before_it_is_nominated() {
    let jobs = Arc::new(InMemoryJobs::new());
    let job = car(BUILDER_ID);
    jobs.create_job(&job).await.unwrap();
    let step = Step {
        status: StepStatus::Ready,
        spec_slug: Some(boss_jobs::car::REVIEW_SLUG.into()),
        ..Step::new(job.id, "task", "Open for review", 1)
    };
    jobs.add_step(&step).await.unwrap();
    let registry = Arc::new(InMemoryWorkflows::new());
    let app = app_with_workflows(jobs.clone(), agents().await, Some(registry));

    for door in ["put", "manual", "automatic"] {
        name_reviewer(&app, &step, door, THIRD_ID)
            .await
            .assert_status(StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
    }
}

#[tokio::test]
async fn a_parent_read_failure_refuses_nomination_before_any_write() {
    let (app, jobs, step) = seeded(BUILDER_ID, "reviewer").await;
    jobs.fail_job_read(&step.job_id);
    for door in ["put", "manual", "automatic"] {
        name_reviewer(&app, &step, door, THIRD_ID)
            .await
            .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
    }
}

#[tokio::test]
async fn an_existing_review_assignment_can_be_replayed_and_cleared() {
    let jobs = Arc::new(InMemoryJobs::new());
    let job = car(BUILDER_LOGIN);
    jobs.create_job(&job).await.unwrap();
    let mut step = agent_step(&job, boss_jobs::car::REVIEW_SLUG, "reviewer");
    step.assignee_id = Some(BUILDER_ID.into());
    step.metadata[NOMINATION_KEY] = nomination(BUILDER_ID);
    jobs.add_step(&step).await.unwrap();
    let app = app(jobs.clone(), agents().await);

    for door in ["put", "manual"] {
        let response = name_reviewer(&app, &step, door, BUILDER_ID).await;
        response.assert_status(StatusCode::NO_CONTENT);
    }
    let path = format!("/api/jobs/{}/steps/{}", step.job_id, step.id);
    let cleared = TestRequest::new(Method::PATCH, format!("{path}/metadata"))
        .as_user(THIRD_LOGIN, "platform-admin")
        .json(&serde_json::json!({ (NOMINATION_KEY): null }))
        .send(&app)
        .await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT);
    let released = TestRequest::put(path)
        .as_user(THIRD_LOGIN, "platform-admin")
        .json(&serde_json::json!({ "assignee_id": null }))
        .send(&app)
        .await;
    assert_eq!(released.status, StatusCode::NO_CONTENT);
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.assignee_id, None);
    assert!(stored.metadata.get(NOMINATION_KEY).is_none());
}

/// The bar rests on the step's own `agent_profile` wherever the row
/// declares no `eligibility`, which is every car's review under
/// ship-a-change v23 (backlog da0ee45e). So the agent block is the
/// protocol's: the merge door refuses to change or delete any of its
/// keys, and the latest editor is refused the claim before and after the
/// attempt. Driven over Postgres, the adapter that answers live.
#[tokio::test(flavor = "multi_thread")]
async fn the_latest_editor_cannot_rewrite_the_profile_that_bars_it() {
    let db = boss_testing::TestDb::new().await;
    let jobs = Arc::new(boss_jobs::PgJobs::new(db.pool.clone()));
    let app = app_with_workflows(jobs.clone(), agents().await, None);
    let repair = run(OTHER_ID);
    jobs.create_job(&repair).await.unwrap();

    let patches = boss_jobs::agent_spec::KEYS.into_iter().flat_map(|key| {
        [
            (key, serde_json::json!({ key: "builder" })),
            (key, serde_json::json!({ key: null })),
        ]
    });
    let mut admitted = Vec::new();
    for (key, patch) in patches {
        for declared in [false, true] {
            let job = car_with(serde_json::json!({
                boss_jobs::car::BUILT_BY: BUILDER_LOGIN,
                "agent_run": repair.id.to_string(),
            }));
            jobs.create_job(&job).await.unwrap();
            let mut step = agent_step(&job, boss_jobs::car::REVIEW_SLUG, "reviewer");
            step.metadata["agent_executor_provenance"] = serde_json::json!("advisory");
            if declared {
                step.metadata["eligibility"] = serde_json::json!(["not-latest-editor"]);
            }
            jobs.add_step(&step).await.unwrap();

            // The control: the latest editor is barred before it writes.
            let (status, body) = claim(&app, &step, OTHER_LOGIN, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "before the write: {body}");

            let merge = TestRequest::new(
                Method::PATCH,
                format!("/api/jobs/{}/steps/{}/metadata", step.job_id, step.id),
            )
            .as_user(OTHER_LOGIN, "platform-admin")
            .json(&patch)
            .send(&app)
            .await;
            let (status, _) = claim(&app, &step, OTHER_LOGIN, None).await;
            let refusal = String::from_utf8_lossy(&merge.body_bytes);
            if merge.status != StatusCode::CONFLICT
                || !refusal.contains(key)
                || status != StatusCode::FORBIDDEN
            {
                admitted.push(format!(
                    "declared={declared} {patch}: merge {}, claim {status}",
                    merge.status
                ));
            }
        }
    }
    assert!(admitted.is_empty(), "{admitted:#?}");
}

// ---------------------------------------------------------------------------
// NOT THE REVIEWER (backlog 74515a2c, design efb0e44d D2/D4). A passing
// review opens a release step that excludes the car's latest editor AND
// the authors of the RELEASE verdicts at the held head. Car 4's release
// step declares both; this pins the
// second predicate at the claim and nomination doors before any workflow
// carries it. A car whose reviewer cannot be read is released by nobody.

const RELEASE_HEAD: &str = "1111111111111111111111111111111111111111";
const OLD_RELEASE_HEAD: &str = "2222222222222222222222222222222222222222";

/// A car built by [`BUILDER_LOGIN`], with an optional passing review at
/// the held head and a ready release step declaring both predicates.
async fn seeded_release(
    review: Option<&Job>,
    review_run: Option<String>,
) -> (axum::Router, Arc<InMemoryJobs>, Step) {
    seeded_release_at_phase(review, review_run, StepStatus::Completed).await
}

async fn seeded_release_at_phase(
    review: Option<&Job>,
    review_run: Option<String>,
    review_status: StepStatus,
) -> (axum::Router, Arc<InMemoryJobs>, Step) {
    let jobs = Arc::new(InMemoryJobs::new());
    let spec = boss_jobs::seed_loader::parse_workflows(
        include_str!("../../../../infra/platform/workflows/ship-a-change.toml"),
        "platform",
        "ship-a-change.toml",
    )
    .unwrap()
    .remove(0);
    let job = car(BUILDER_LOGIN).with_workflow_version(spec.version);
    let registry = Arc::new(InMemoryWorkflows::for_bootstrap());
    registry.seed(spec).unwrap();
    jobs.create_job(&job).await.unwrap();
    if let Some(run) = review {
        let mut recorded = release_review(
            job.id,
            run.metadata["agent"].as_str().unwrap_or_default(),
            RELEASE_HEAD,
        );
        recorded.id = run.id;
        jobs.create_job(&recorded).await.unwrap();
    }
    let reviewed = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some(boss_jobs::car::REVIEW_SLUG.into()),
        status: review_status,
        metadata: serde_json::json!({ "agent_run": review_run, "hold_sha": RELEASE_HEAD }),
        ..Step::new(job.id, "task", boss_jobs::car::REVIEW, 1)
    };
    jobs.add_step(&reviewed).await.unwrap();
    let release = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some("release".into()),
        status: StepStatus::Ready,
        metadata: serde_json::json!({
            "authority_role": "platform-admin",
            "eligibility": ["not-latest-editor", "not-the-reviewer"],
        }),
        ..Step::new(job.id, "task", "release", 2)
    };
    jobs.add_step(&release).await.unwrap();
    (
        app_with_workflows(jobs.clone(), agents().await, Some(registry)),
        jobs,
        release,
    )
}

fn release_review(car: JobId, actor: &str, head: &str) -> Job {
    Job {
        kind: "agent-run".into(),
        ..car_with(serde_json::json!({
            "packet": car,
            "step": "review",
            "agent": actor,
            "review": { "car": car, "verdict": "release", "reviewed_sha": head },
        }))
    }
}

#[tokio::test]
async fn release_independence_counts_each_passing_review_of_the_held_head() {
    let recorded = run(THIRD_ID);
    let (app, jobs, step) = seeded_release(Some(&recorded), Some(recorded.id.to_string())).await;
    let first = release_review(step.job_id, OTHER_ID, RELEASE_HEAD);
    jobs.create_job(&first).await.unwrap();

    for (actor, review) in [(OTHER_LOGIN, first), (THIRD_LOGIN, recorded)] {
        let response = name_reviewer(&app, &step, "put", actor).await;
        response.assert_status(StatusCode::FORBIDDEN);
        assert!(
            String::from_utf8_lossy(&response.body_bytes).contains(&review.id.to_string()),
            "the refusal must identify the review verdict for {actor}"
        );
        assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
    }
}

/// The reviewer, in either spelling, is refused the release; so is the
/// latest editor; a third seat claims it.
#[tokio::test]
async fn a_release_is_refused_to_its_reviewer_and_its_latest_editor() {
    let review = run(OTHER_ID);
    for signer in [OTHER_LOGIN, OTHER_ID] {
        let (app, jobs, step) = seeded_release(Some(&review), Some(review.id.to_string())).await;
        let (status, body) = claim(&app, &step, signer, None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "the reviewer as {signer}: {body}"
        );
        assert_eq!(body["rule"], "not-the-reviewer", "{body}");
        assert_eq!(body["reviewer"], OTHER_ID, "{body}");
        assert_eq!(body["reviewer_run"], review.id.to_string(), "{body}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored, step, "signed as {signer}");
    }

    let (app, jobs, step) = seeded_release(Some(&review), Some(review.id.to_string())).await;
    let (status, body) = claim(&app, &step, BUILDER_LOGIN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the builder: {body}");
    assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);

    let stale = release_review(step.job_id, THIRD_ID, OLD_RELEASE_HEAD);
    jobs.create_job(&stale).await.unwrap();
    let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
    assert_eq!(status, StatusCode::OK, "a third seat: {body}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
}

/// No reviewer recorded, or a reviewer run that names no agent: nobody
/// may claim the release. A failed read of the run refuses too.
#[tokio::test]
async fn a_release_with_no_readable_reviewer_fails_closed() {
    let (app, jobs, step) = seeded_release(None, None).await;
    let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no review run: {body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|e| e.contains("records no reviewer")),
        "{body}"
    );
    assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);

    let unrecorded = Uuid::new_v4().to_string();
    let (app, jobs, step) = seeded_release(None, Some(unrecorded)).await;
    let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a run not in the record: {body}"
    );
    assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);

    let review = run(OTHER_ID);
    let (app, jobs, step) = seeded_release(Some(&review), Some(review.id.to_string())).await;
    jobs.fail_steps_read(&review.id);
    let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a failed read: {body}"
    );
    assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
}

#[tokio::test]
async fn release_requires_the_completed_review_steps_passing_verdict() {
    for (case, review_status, source_verdict, source_head, has_edge) in [
        (
            "review still active",
            StepStatus::Active,
            "release",
            RELEASE_HEAD,
            true,
        ),
        (
            "no source run",
            StepStatus::Completed,
            "release",
            RELEASE_HEAD,
            false,
        ),
        (
            "source asked for changes",
            StepStatus::Completed,
            "changes",
            RELEASE_HEAD,
            true,
        ),
        (
            "source read an old head",
            StepStatus::Completed,
            "release",
            OLD_RELEASE_HEAD,
            true,
        ),
        (
            "completed source passed",
            StepStatus::Completed,
            "release",
            RELEASE_HEAD,
            true,
        ),
    ] {
        let source_id = JobId::new();
        let (app, jobs, step) =
            seeded_release_at_phase(None, has_edge.then(|| source_id.to_string()), review_status)
                .await;
        let mut source = release_review(step.job_id, OTHER_ID, source_head);
        source.id = source_id;
        source.metadata["review"]["verdict"] = serde_json::json!(source_verdict);
        jobs.create_job(&source).await.unwrap();
        let sibling = release_review(step.job_id, OTHER_ID, RELEASE_HEAD);
        jobs.create_job(&sibling).await.unwrap();

        if case == "completed source passed" {
            let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
            assert_eq!(status, StatusCode::OK, "{case}: {body}");
            continue;
        }
        for door in ["put", "manual", "automatic"] {
            let response = name_reviewer(&app, &step, door, THIRD_ID).await;
            assert_eq!(response.status, StatusCode::FORBIDDEN, "{case}, {door}");
            assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
        }
        let (status, body) = claim(&app, &step, THIRD_LOGIN, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{case}: {body}");
        assert_eq!(jobs.get_step(&step.id).await.unwrap().unwrap(), step);
    }
}

/// Every assignment door judges the same predicate before it writes.
#[tokio::test]
async fn release_nomination_refuses_the_reviewer_in_each_assignment_door() {
    let review = run(OTHER_ID);
    for door in ["put", "manual", "automatic"] {
        let (app, jobs, step) = seeded_release(Some(&review), Some(review.id.to_string())).await;
        let response = name_reviewer(&app, &step, door, OTHER_ID).await;
        response.assert_status(StatusCode::FORBIDDEN);
        assert!(
            String::from_utf8_lossy(&response.body_bytes).contains("not-the-reviewer"),
            "door {door}"
        );
        assert_eq!(
            jobs.get_step(&step.id).await.unwrap().unwrap(),
            step,
            "door {door}"
        );
    }
}
