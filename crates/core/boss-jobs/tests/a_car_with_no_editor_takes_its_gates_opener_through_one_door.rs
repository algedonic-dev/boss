//! A car that records no editor takes its own gate's opener as its
//! editor through ONE audited door, and no other way (backlog fd463d62).
//!
//! THE DEFECT. Car e3a8a11c (feat/robots-sol-8) was filed by a green gate
//! launched without BOSS_AGENT_RUN, so it records neither `built_by` nor
//! `agent_run`, and the claim door refuses its landed review to every seat
//! (design efb0e44d D2, correctly fail-closed). The auto-park now records
//! a run-less gate's authenticated opener for every NEW car; a car filed
//! before that had no supported way to be repaired, and the unheld-review
//! watch re-alarmed it every hour.
//!
//! THE RULE, pinned through the real router: `POST
//! /api/jobs/{car}/editor-from-gate` reads the car's OWN gate-run — the
//! one the car records, and no other: a caller may not name one (review
//! a8abd76a F1) — holds it to a finished green whose durable submission
//! froze the car's branch, its receipt's head and the same opener, and
//! writes that gate-run's authenticated `opened_by` as `built_by`, naming
//! the gate-run it came from, through the conditional metadata door (an
//! evented write that lands only while the car still records no editor).
//! It refuses a car that already records an editor, a named gate-run, a
//! gate-run that is not the car's own, a gate that names its run, and an
//! opener that is no seat. Nothing is written on a refusal, and the
//! unknown-editor guard still refuses the review.

use std::sync::Arc;

use axum::http::StatusCode;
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
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest};
use chrono::NaiveDate;
use serde_json::{Value, json};
use uuid::Uuid;

/// The seat that opened the gate, by the registered id admission stamps.
const OPENER: &str = "agent-claude";
const OPENER_LOGIN: &str = "claude@algedonic.dev";
/// An independent seat, which may review the car.
const OTHER: &str = "agent-codex";
const OTHER_LOGIN: &str = "codex@algedonic.dev";
/// The operator running the repair.
const REPAIRER: &str = "agent-claude-b";
const REPAIRER_LOGIN: &str = "claude-b@algedonic.dev";

const BRANCH: &str = "feat/robots-sol-8";
const HEAD: &str = "320ef038ff3152c781da353740df082ec46441e3";

fn packet(kind: &str, metadata: Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::new_v4()),
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "bosspipeline"),
            "a packet",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 9).unwrap(),
        )
    }
}

/// A gate-run for BRANCH at HEAD, opened by OPENER, with the durable
/// submission admission binds (`gate_submission`) freezing its branch,
/// head and opener — the shape gate-run 49799263 has, read 2026-12-09 —
/// and `later`, a plain metadata merge made after the binding.
#[derive(Clone)]
struct Gate {
    job: Job,
    submission: Value,
    later: serde_json::Map<String, Value>,
}

/// [`Gate`], `extra` overriding metadata keys before the submission is
/// built from them.
fn gate_run(extra: Value) -> Gate {
    gate_run_with(extra, |_, _| {})
}

/// [`gate_run`], then `tweak(submission, later)`; a submission set to
/// null is never bound.
fn gate_run_with(
    extra: Value,
    tweak: impl FnOnce(&mut Value, &mut serde_json::Map<String, Value>),
) -> Gate {
    let mut md = json!({ "branch": BRANCH, "sha": HEAD, "opened_by": OPENER });
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        md[k] = v;
    }
    let job = packet(boss_jobs::regions::GATE_RUN_KIND, md.clone());
    let id = job.id.to_string();
    let mut submission = json!({
        "contract_version": 1,
        "command": Uuid::new_v4().to_string(),
        "submitted_by": md["opened_by"].as_str().unwrap_or(OPENER),
        "supervisor": "automation:train-conductor",
        "intent": {
            "contract_version": 1,
            "packet": id,
            "namespace": "boss-dev",
            "name": format!("gate-{}", id.replace('-', "")),
            "head": md["sha"].as_str().unwrap_or(HEAD),
            "mode": "full",
            "file_id": Uuid::new_v4().to_string(),
            "sha256": "0".repeat(64),
            "size_bytes": 1,
        },
        "source": md,
    });
    let mut later = serde_json::Map::new();
    tweak(&mut submission, &mut later);
    Gate {
        job,
        submission,
        later,
    }
}

/// The jobs store, with the protocol the submission is bound under: a
/// `gate-run` declaring `gate_submission` immutable, as
/// `infra/platform/workflows/gate-run.toml` does, so the adapter's own
/// first-binding door writes the immutable index (the hand-off test's
/// method; nothing here plants it).
fn store() -> Arc<InMemoryJobs> {
    use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
    let registry = Arc::new(boss_jobs::registry::InMemoryWorkflows::new());
    for (kind, schema) in [
        (
            boss_jobs::regions::GATE_RUN_KIND,
            json!({"type": "object", "immutable_fields": [boss_jobs::gate_reservation::SUBMISSION]}),
        ),
        (boss_jobs::regions::CAR_KIND, json!({"type": "object"})),
    ] {
        let mut spec = WorkflowSpec::platform_seed(
            kind,
            "Fixture",
            "platform",
            vec!["custom".into()],
            vec![StepSpec {
                title: "done".into(),
                kind: "outcome".into(),
                ready_when: "false".into(),
                terminal: Some(Terminal {
                    outcome: "completed".into(),
                }),
                metadata_defaults: json!({"outcome_kind": "completed"}),
                ..Default::default()
            }],
        );
        spec.metadata_schema = schema;
        registry.seed(spec).expect("the fixture protocol seeds");
    }
    Arc::new(InMemoryJobs::new().with_workflows(registry))
}

/// File `gate`, bind its submission through the adapter's conditional
/// door as its signer, merge `later`, and add its `record-verdict` step
/// as the runner leaves it; no verdict is a gate still running.
async fn add_gate(jobs: &InMemoryJobs, gate: &Gate, verdict: Option<&str>) {
    jobs.create_job(&gate.job).await.unwrap();
    if !gate.submission.is_null() {
        let command: boss_jobs::conditional_metadata::Command = serde_json::from_value(json!({
            "contract_version": 2,
            "idempotency_key": gate.submission["command"],
            "expected": {boss_jobs::gate_reservation::SUBMISSION: {"present": false}},
            "patch": {boss_jobs::gate_reservation::SUBMISSION: gate.submission},
            "immutable_keys": [boss_jobs::gate_reservation::SUBMISSION]}))
        .unwrap();
        let signer = gate.submission["submitted_by"].as_str().unwrap_or(OPENER);
        let stamp = EventStamp::new("jobs", ActorId::human(signer));
        jobs.conditional_job_metadata_at(&gate.job.id, &command, None, &stamp)
            .await
            .expect("the store binds the submission");
    }
    if !gate.later.is_empty() {
        let stamp = EventStamp::new("jobs", ActorId::human(REPAIRER));
        jobs.merge_job_metadata_at(&gate.job.id, &gate.later, None, &stamp)
            .await
            .expect("the plain merge lands");
    }
    let gate = &gate.job;
    let step = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some("record-verdict".into()),
        status: if verdict.is_some() {
            StepStatus::Completed
        } else {
            StepStatus::Ready
        },
        metadata: verdict.map_or(json!({}), |v| json!({ "verdict": v })),
        ..Step::new(gate.id, "task", "Record the receipt", 3)
    };
    jobs.add_step(&step).await.unwrap();
}

/// The car as e3a8a11c stands: no editor, its gate-run named only by the
/// scope locator, its receipt on the completed `gate` step.
fn car_metadata(gate: &Job) -> Value {
    json!({
        "branch": BRANCH,
        boss_jobs::protocol_scope::SOURCE: {
            "gate_run": gate.id.to_string(), "head": HEAD, "state": "bound", "version": 1
        },
    })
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
                row(OPENER, OPENER_LOGIN),
                row(OTHER, OTHER_LOGIN),
                row(REPAIRER, REPAIRER_LOGIN),
            ],
            PublishMode::Take,
            &EventStamp::new("jobs", ActorId::Automation("test".into())),
        )
        .await
        .expect("the rows land");
    agents
}

fn app(jobs: Arc<InMemoryJobs>, agents: Arc<InMemoryAgents>) -> axum::Router {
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
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .build(),
    );
    router(JobsApiState {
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

struct Seeded {
    app: axum::Router,
    jobs: Arc<InMemoryJobs>,
    car: Job,
    gate: Job,
    review: Step,
}

/// The car carrying `car_md` (built from the gate when `None`), its green
/// gate-run, a gate step whose receipt vouches for `receipt_head`, and a
/// ready review.
async fn seeded(gate: Gate, car_md: Option<Value>, receipt_head: &str) -> Seeded {
    seeded_verdict(gate, car_md, receipt_head, Some("green")).await
}

/// [`seeded`], its gate-run's verdict given.
async fn seeded_verdict(
    gate: Gate,
    car_md: Option<Value>,
    receipt_head: &str,
    verdict: Option<&str>,
) -> Seeded {
    let jobs = store();
    add_gate(&jobs, &gate, verdict).await;
    let gate = gate.job;
    let car = packet(
        boss_jobs::regions::CAR_KIND,
        car_md.unwrap_or_else(|| car_metadata(&gate)),
    );
    jobs.create_job(&car).await.unwrap();
    let gate_step = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some(boss_jobs::car::GATE_SLUG.into()),
        status: StepStatus::Completed,
        metadata: json!({
            "receipt": json!({"head": receipt_head, "mode": "full", "fails": []}).to_string(),
        }),
        ..Step::new(car.id, "task", boss_jobs::car::GATE, 1)
    };
    jobs.add_step(&gate_step).await.unwrap();
    let review = Step {
        id: StepId::from_uuid(Uuid::new_v4()),
        spec_slug: Some("landed-review".into()),
        status: StepStatus::Ready,
        metadata: json!({
            "authority_role": "platform-admin",
            "agent_profile": "reviewer",
            "agent_model": "opus-5-5",
            "agent_budget_usd": 3.0,
            "agent_effort": "high",
        }),
        ..Step::new(car.id, "task", "landed-review", 2)
    };
    jobs.add_step(&review).await.unwrap();
    Seeded {
        app: app(jobs.clone(), agents().await),
        jobs,
        car,
        gate,
        review,
    }
}

async fn supply(s: &Seeded, body: Value) -> (StatusCode, String) {
    let resp = TestRequest::post(format!("/api/jobs/{}/editor-from-gate", s.car.id))
        .as_user(REPAIRER, "platform-admin")
        .json(&body)
        .send(&s.app)
        .await;
    (
        resp.status,
        String::from_utf8_lossy(&resp.body_bytes).into_owned(),
    )
}

async fn claim(s: &Seeded, signer: &str) -> (StatusCode, Value) {
    let resp = TestRequest::post(format!(
        "/api/jobs/{}/steps/{}/claim",
        s.car.id, s.review.id
    ))
    .as_user(signer, "platform-admin")
    .send(&s.app)
    .await;
    let body = serde_json::from_slice(&resp.body_bytes).unwrap_or(Value::Null);
    (resp.status, body)
}

async fn car_md(s: &Seeded) -> Value {
    s.jobs.get_job(&s.car.id).await.unwrap().unwrap().metadata
}

/// The brief's case: the door records the gate's opener as `built_by`,
/// naming the gate-run, the head and who ran the repair. Then the opener
/// is refused the review and an independent seat claims it.
#[tokio::test]
async fn the_door_records_the_gates_opener_and_the_review_opens_to_another_seat() {
    let s = seeded(gate_run(json!({})), None, HEAD).await;
    let (status, body) = supply(&s, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let md = car_md(&s).await;
    assert_eq!(md[boss_jobs::car::BUILT_BY], OPENER, "{md}");
    let source = &md[boss_jobs::car_editor::SOURCE];
    assert_eq!(source["gate_run"], s.gate.id.to_string(), "{md}");
    assert_eq!(source["opened_by"], OPENER, "{md}");
    assert_eq!(source["branch"], BRANCH, "{md}");
    assert_eq!(source["head"], HEAD, "{md}");
    assert_eq!(source["by"], REPAIRER, "{md}");

    for signer in [OPENER, OPENER_LOGIN] {
        let (status, body) = claim(&s, signer).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "signed as {signer}: {body}");
        assert_eq!(body["latest_editor"], OPENER, "{body}");
    }
    let (status, body) = claim(&s, OTHER_LOGIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The review's F1 (run a8abd76a): a caller who could NAME the gate-run
/// chose whose opener became the editor. Car C records G1, opened by its
/// builder; another seat re-gates the same branch and head (G2, green,
/// its own durable submission). Naming G2 credited that seat and opened
/// C's review to its builder. The door now reads ONLY the gate-run the
/// car records: any named gate-run — G2, or even G1 — is refused and
/// writes nothing, and the recorded read still credits G1's opener.
#[tokio::test]
async fn a_named_gate_run_is_refused_and_only_the_recorded_one_is_read() {
    let s = seeded(gate_run(json!({})), None, HEAD).await;
    let second = gate_run(json!({ "opened_by": REPAIRER }));
    add_gate(&s.jobs, &second, Some("green")).await;
    let before = car_md(&s).await;
    for named in [second.job.id.to_string(), s.gate.id.to_string()] {
        let (status, body) = supply(&s, json!({ "gate_run": named })).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "named {named}: {body}"
        );
        assert!(body.contains("gate_run"), "named {named}: {body}");
        assert_eq!(car_md(&s).await, before, "named {named}: nothing written");
    }
    for signer in [OPENER, OTHER, REPAIRER] {
        let (status, body) = claim(&s, signer).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{signer}: {body}");
    }

    let (status, body) = supply(&s, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let md = car_md(&s).await;
    assert_eq!(md[boss_jobs::car::BUILT_BY], OPENER, "{md}");
    assert_eq!(
        md[boss_jobs::car_editor::SOURCE]["gate_run"],
        s.gate.id.to_string()
    );
    let (status, body) = claim(&s, OPENER).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the builder: {body}");
}

/// A car that records no gate-run has no gate-run the door may read, and
/// naming one does not supply it: it stays fail-closed.
#[tokio::test]
async fn a_car_that_records_no_gate_run_is_refused_even_when_one_is_named() {
    let gate = gate_run(json!({}));
    let s = seeded(gate.clone(), Some(json!({ "branch": BRANCH })), HEAD).await;
    let before = car_md(&s).await;
    let (status, body) = supply(&s, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing recorded: {body}");
    assert!(body.contains("records no gate-run"), "{body}");
    let (status, body) = supply(&s, json!({ "gate_run": gate.job.id.to_string() })).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(car_md(&s).await, before, "nothing written");
}

/// Every refusal writes nothing, says why, and leaves the review refused
/// to every seat under the unknown-editor guard.
#[tokio::test]
async fn every_refusal_writes_nothing_and_the_guard_still_refuses() {
    let other_head = "0000000000000000000000000000000000000000";
    let green = Some("green");
    let cases = [
        (
            "another branch",
            gate_run(json!({ "branch": "feat/other" })),
            HEAD,
            green,
            "branch",
        ),
        (
            "another head",
            gate_run(json!({})),
            other_head,
            green,
            "head",
        ),
        (
            "the gate names its run",
            gate_run(json!({ "agent_run": Uuid::new_v4().to_string() })),
            HEAD,
            green,
            "names run",
        ),
        (
            "an automation opened it",
            gate_run(json!({ "opened_by": "automation:rule:auto-park-on-gate-green" })),
            HEAD,
            green,
            "not a registered agent or a person",
        ),
        (
            "no opener",
            gate_run(json!({ "opened_by": null })),
            HEAD,
            green,
            "not a registered agent or a person",
        ),
        // F1 (run a8abd76a): the gate-run must be a finished GREEN, and
        // its branch, head and opener are read from the durable
        // submission admission froze, never from locators a PATCH moves.
        (
            "the gate failed",
            gate_run(json!({})),
            HEAD,
            Some("failed"),
            "green",
        ),
        (
            "the gate is still running",
            gate_run(json!({})),
            HEAD,
            None,
            "green",
        ),
        (
            "no durable submission",
            gate_run_with(json!({}), |sub, _| *sub = Value::Null),
            HEAD,
            green,
            "durable submission",
        ),
        (
            "a locator patched onto the car's head",
            gate_run_with(json!({ "sha": other_head }), |_, later| {
                later.insert("sha".into(), json!(HEAD));
            }),
            HEAD,
            green,
            "durable submission",
        ),
        (
            "the submission froze another head",
            gate_run_with(json!({}), |sub, _| {
                sub["intent"]["head"] = json!(other_head)
            }),
            HEAD,
            green,
            "head",
        ),
        (
            "the submission was filed for another gate-run",
            gate_run_with(json!({}), |sub, _| {
                sub["intent"]["packet"] = json!(Uuid::new_v4().to_string())
            }),
            HEAD,
            green,
            "filed for packet",
        ),
        (
            "another seat signed the submission",
            gate_run_with(json!({}), |sub, _| sub["submitted_by"] = json!(REPAIRER)),
            HEAD,
            green,
            "submitted by",
        ),
    ];
    for (case, gate, receipt_head, verdict, says) in cases {
        let s = seeded_verdict(gate, None, receipt_head, verdict).await;
        let before = car_md(&s).await;
        let (status, body) = supply(&s, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{case}: {body}");
        assert!(body.contains(says), "{case}: {body}");
        assert_eq!(car_md(&s).await, before, "{case}: nothing written");
        for signer in [OPENER, OTHER, REPAIRER] {
            let (status, body) = claim(&s, signer).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{case}, {signer}: {body}");
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("records no editor")),
                "{case}, {signer}: {body}"
            );
        }
    }
}

/// A car that already records its editor keeps it: the door supplies a
/// missing editor and never replaces one, whichever key records it.
#[tokio::test]
async fn a_car_that_records_an_editor_is_refused() {
    for (key, value) in [
        (boss_jobs::car::BUILT_BY, OTHER),
        ("agent_run", "6d0c2c1a-0000-4000-8000-000000000000"),
    ] {
        let gate = gate_run(json!({}));
        let mut md = car_metadata(&gate.job);
        md[key] = json!(value);
        let s = seeded(gate, Some(md.clone()), HEAD).await;
        let (status, body) = supply(&s, json!({})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{key}: {body}");
        assert!(body.contains("already records its editor"), "{key}: {body}");
        assert_eq!(car_md(&s).await, md, "{key}: nothing written");
    }
}

/// An unnamed caller is refused before anything is read.
#[tokio::test]
async fn an_unnamed_caller_is_refused() {
    let s = seeded(gate_run(json!({})), None, HEAD).await;
    let resp = TestRequest::post(format!("/api/jobs/{}/editor-from-gate", s.car.id))
        .json(&json!({}))
        .send(&s.app)
        .await;
    assert_eq!(resp.status, StatusCode::UNAUTHORIZED);
    assert!(car_md(&s).await.get(boss_jobs::car::BUILT_BY).is_none());
}
