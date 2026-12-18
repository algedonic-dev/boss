//! The jobs API ends an evidence-only run for its own agent, and for
//! nobody else (backlog dd49f300, design a0951d90 Q1; review a4bd0c01 F1).
//!
//! Through the real router, on the SHIPPED agent-run row, against both
//! adapters. The transaction itself is pinned by
//! `an_evidence_receipt_commits_both_steps_or_neither`; here are who may
//! ask for it, what each refusal says, and that the run is CLOSED after it
//! whether the receipt was accepted now or by a request that then died.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::agent_runs::EDGE_KEY;
use boss_jobs::agent_runs::evidence_only::{
    Acceptance, AcceptanceRequest, EVIDENCE_RESULT, EVIDENCE_TERMINAL, RECEIPT_FIELD,
    receipt_matches,
};
use boss_jobs::agents::InMemoryAgents;
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::execution_inputs::sha256_hex;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{WorkflowSpec, seedable_platform_workflows};
use boss_jobs::{
    Admission, InMemoryJobs, InMemoryWorkflows, JobsRepository, PgJobs, PgWorkflows,
    WorkflowRegistry,
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb, TestRequest};
use chrono::Utc;
use serde_json::{Map, Value, json};

const AGENT: &str = "agent-claude";
const LOGIN: &str = "claude@algedonic.dev";
const REPORT: &str = "Measured on main; no source slice remains.\n";
const REASON: &str = "evidence only: the fix is already on main";
const CONTRACT_REFUSAL: &str =
    "evidence-only completion requires the jobs-service receipt acceptance transaction";

struct Fixture<J> {
    jobs: Arc<J>,
    workflows: Arc<dyn WorkflowRegistry>,
    app: axum::Router,
}

fn served<J: JobsRepository + 'static>(
    jobs: Arc<J>,
    workflows: Arc<dyn WorkflowRegistry>,
    agents: Option<InMemoryAgents>,
) -> Fixture<J> {
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::job(),
                Scope::All,
            )
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .allow("builder", Action::Update, Resource::step(), Scope::Self_)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState {
        kind_registry: Some(workflows.clone()),
        agents: agents.map(|agents| Arc::new(agents) as _),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    Fixture {
        jobs,
        workflows,
        app,
    }
}

fn registered() -> InMemoryAgents {
    InMemoryAgents::new()
        .with_agent(AGENT, [LOGIN])
        .with_agent("agent-codex", ["codex@algedonic.dev"])
}

fn memory_with(agents: Option<InMemoryAgents>) -> Fixture<InMemoryJobs> {
    let workflows = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        if spec.kind != "agent-run" {
            workflows.seed(spec).expect("seed the other kinds");
        }
    }
    let jobs = Arc::new(InMemoryJobs::new().with_workflows(workflows.clone()));
    served(jobs, workflows, agents)
}

fn on_postgres(db: &TestDb) -> Fixture<PgJobs> {
    served(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Arc::new(PgWorkflows::for_fixture(db.pool.clone())),
        Some(registered()),
    )
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("receipt-route-test".into()))
}

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("an object")
}

fn packet(kind: &str, metadata: Value) -> Job {
    Job {
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "receipt-route-fixture"),
            "A packet beside an evidence receipt",
            "emp-bootstrap-admin",
            Priority::Standard,
            Utc::now().date_naive(),
        )
    }
}

fn signed(id: &str, role: &str) -> String {
    json!({
        "id": id,
        "role": role,
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

/// An open builder run at an active `building`, and the step it claimed.
struct Scene {
    run: JobId,
    parent: JobId,
    parent_step: StepId,
    request: Value,
}

/// What a refusal must leave exactly as it was.
#[derive(Debug, PartialEq)]
struct Standing {
    run: Job,
    steps: Vec<Step>,
    parent: Job,
    parent_step: Step,
}

impl<J: JobsRepository + 'static> Fixture<J> {
    async fn scene(&self) -> Scene {
        self.scene_on(|_| {}, true).await
    }

    async fn scene_on(&self, edit: impl FnOnce(&mut WorkflowSpec), born: bool) -> Scene {
        let mut row = seedable_platform_workflows()
            .into_iter()
            .find(|spec| spec.kind == "agent-run")
            .expect("the bundle ships agent-run");
        edit(&mut row);
        let spec = self
            .workflows
            .publish_authored(row, JobId::new(), stamp().actor(), Utc::now())
            .await
            .expect("publish the run's protocol");

        let parent = packet("backlog-item", json!({}));
        let mut source = Step::new(parent.id, "task", "Build the change", 0);
        source.spec_slug = Some("build".into());
        source.assignee_id = Some(AGENT.into());
        source.status = StepStatus::Active;
        let mut run = packet("agent-run", json!({}));
        run.workflow_version = spec.version;
        // The run records the LOGIN, its building step the registered id:
        // one agent, as live run 20772c36 carries it.
        run.metadata = json!({
            "packet": parent.id,
            "step": "build",
            "agent": LOGIN,
            "model": "opus-5-5",
            "budget_usd": 5.0,
            "effort": "high",
            "profile": "builder",
            "claim_receipt": source,
            "report": REPORT,
        });
        source.metadata = json!({ (EDGE_KEY): run.id });
        self.jobs.create_job(&parent).await.expect("the parent");
        self.jobs.add_step(&source).await.expect("the parent step");
        let mut steps = boss_jobs::registry::materialize_steps(
            &spec,
            &run.subject,
            run.id,
            &run.metadata,
            StepId::new,
        );
        for step in &mut steps {
            match step.spec_slug.as_deref() {
                Some("claimed" | "briefed") => step.status = StepStatus::Completed,
                Some("building") => {
                    step.status = StepStatus::Active;
                    step.assignee_id = Some(AGENT.into());
                }
                _ => {}
            }
        }
        if born {
            let birth = stamp();
            let events: Vec<Event> = steps
                .iter()
                .map(|step| birth.event(STEP_CREATED, step_state_payload(step)))
                .collect();
            let admitted = self
                .jobs
                .create_job_with_steps_at(
                    &run,
                    &steps,
                    birth.timestamp,
                    &[birth.event(JOB_CREATED, json!(run))],
                    &events,
                )
                .await
                .expect("admit the run");
            assert_eq!(admitted, Admission::Admitted);
        } else {
            // No admission on the record: its history cannot be read.
            self.jobs.create_job(&run).await.expect("the run");
            for step in &steps {
                self.jobs.add_step(step).await.expect("the run's step");
            }
        }
        Scene {
            run: run.id,
            parent: parent.id,
            parent_step: source.id,
            request: json!({
                "parent_job": parent.id,
                "parent_step": source.id,
                "reason": REASON,
                "report_sha256": sha256_hex(REPORT.as_bytes()),
            }),
        }
    }

    async fn ask(&self, scene: &Scene, body: &Value, user: Option<String>) -> (StatusCode, Value) {
        let path = format!("/api/agent-runs/{}/evidence-receipt", scene.run);
        let mut request = TestRequest::post(path).json(body);
        if let Some(user) = user {
            request = request.header("x-boss-user", user);
        }
        let answer = request.send(&self.app).await;
        let text = answer.body_text();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (answer.status, body)
    }

    async fn ask_as_agent(&self, scene: &Scene) -> (StatusCode, Value) {
        self.ask(scene, &scene.request, Some(signed(AGENT, "platform-admin")))
            .await
    }

    async fn standing(&self, scene: &Scene) -> Standing {
        let job = |id: JobId| async move {
            let job = self.jobs.get_job(&id).await.expect("read a packet");
            job.expect("the packet stands")
        };
        let parent_step = self.jobs.get_step(&scene.parent_step).await;
        Standing {
            run: job(scene.run).await,
            steps: self.jobs.list_steps(&scene.run).await.expect("the steps"),
            parent: job(scene.parent).await,
            parent_step: parent_step
                .expect("read the parent step")
                .expect("it stands"),
        }
    }

    async fn step(&self, scene: &Scene, slug: &str) -> Step {
        let mut steps = self.jobs.list_steps(&scene.run).await.expect("the steps");
        steps.retain(|step| step.spec_slug.as_deref() == Some(slug));
        steps.pop().unwrap_or_else(|| panic!("no step `{slug}`"))
    }

    /// Refused with this status and code, saying what to do next, and
    /// nothing moved.
    async fn refuses(
        &self,
        scene: &Scene,
        body: &Value,
        user: Option<String>,
        expected: (StatusCode, &str),
        why: &str,
    ) -> Value {
        let before = self.standing(scene).await;
        let (status, answer) = self.ask(scene, body, user).await;
        assert_eq!(
            (status, answer["code"].as_str()),
            (expected.0, Some(expected.1)),
            "{why}: {answer}"
        );
        assert_eq!(answer["written"], false, "{why}: {answer}");
        for said in ["error", "next"] {
            assert!(
                answer[said].as_str().is_some_and(|text| text.len() > 10),
                "{why}: `{said}` says something: {answer}"
            );
        }
        assert_eq!(self.standing(scene).await, before, "{why}: nothing moved");
        answer
    }

    async fn refuses_as_agent(&self, scene: &Scene, expected: (StatusCode, &str), why: &str) {
        let user = Some(signed(AGENT, "platform-admin"));
        self.refuses(scene, &scene.request, user, expected, why)
            .await;
    }

    async fn patch_run(&self, scene: &Scene, patch: Value) {
        self.jobs
            .merge_job_metadata_at(&scene.run, &obj(patch), None, &stamp())
            .await
            .expect("patch the run");
    }

    /// The run ended on its own outcome, its other endings unused and its
    /// parent as it stood.
    async fn ended(&self, scene: &Scene, before: &Standing) {
        let after = self.standing(scene).await;
        assert_eq!(after.run.status, JobStatus::Closed);
        assert_eq!(after.run.metadata["outcome"], EVIDENCE_TERMINAL);
        assert!(after.run.metadata["closed_at"].is_string());
        for step in &after.steps {
            let slug = step.spec_slug.as_deref().unwrap_or_default();
            let expected = match slug {
                "claimed" | "briefed" | "building" | EVIDENCE_TERMINAL => StepStatus::Completed,
                _ => StepStatus::Skipped,
            };
            assert_eq!(step.status, expected, "`{slug}`");
        }
        assert_eq!(after.parent, before.parent);
        assert_eq!(after.parent_step, before.parent_step);
    }

    /// Complete a step through the ordinary doors: `extra` through the
    /// merge door, then the status through the PUT.
    async fn by_hand(&self, scene: &Scene, slug: &str, extra: Value) -> (StatusCode, String) {
        let user = signed(AGENT, "platform-admin");
        let path = format!(
            "/api/jobs/{}/steps/{}",
            scene.run,
            self.step(scene, slug).await.id
        );
        let merged = TestRequest::new(Method::PATCH, format!("{path}/metadata"))
            .header("x-boss-user", user.clone())
            .json(&extra)
            .send(&self.app)
            .await;
        if !merged.status.is_success() {
            return (merged.status, merged.body_text());
        }
        let put = TestRequest::put(path)
            .header("x-boss-user", user)
            .json(&json!({ "status": "completed" }))
            .send(&self.app)
            .await;
        (put.status, put.body_text())
    }
}

boss_testing::adapters_agree! {
    adapters {
        in_memory => { (memory_with(Some(registered())), ()) },
        postgres => {
            let db = TestDb::new().await;
            (on_postgres(&db), db)
        },
    }
    cases {
        the_runs_own_agent_ends_it_on_its_own_outcome,
        an_acceptance_that_died_before_the_close_is_finished_by_the_same_request,
        nobody_but_the_runs_agent_ends_it,
        a_conflict_a_refusal_and_an_unread_source_each_say_so,
        the_ordinary_doors_still_deliver_and_still_refuse_evidence_only,
        each_job_door_refuses_a_link_to_the_ended_run,
    }
}

async fn the_runs_own_agent_ends_it_on_its_own_outcome<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    // By its registered id, and by the login it signs with.
    for id in [AGENT, LOGIN] {
        let scene = f.scene().await;
        let before = f.standing(&scene).await;
        let (status, answer) = f
            .ask(&scene, &scene.request, Some(signed(id, "platform-admin")))
            .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["outcome"], "accepted");
        assert!(receipt_matches(
            &answer["receipt"],
            &scene.run.to_string(),
            &scene.parent.to_string(),
            &scene.parent_step.to_string(),
            REPORT,
        ));
        f.ended(&scene, &before).await;
        let building = f.step(&scene, "building").await;
        let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
        assert_eq!(building.metadata["result"], EVIDENCE_RESULT);
        assert_eq!(terminal.metadata[RECEIPT_FIELD], answer["receipt"]);
        for step in [&building, &terminal] {
            let by = step.completed_by.as_ref().map(ToString::to_string);
            assert_eq!(by.as_deref(), Some(AGENT), "signed {id}");
        }

        // Sent again to the closed run, it reads its receipt back.
        let closed = f.standing(&scene).await;
        let (status, again) = f.ask_as_agent(&scene).await;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again["outcome"], "replayed");
        assert_eq!(again["receipt"], answer["receipt"]);
        assert_eq!(f.standing(&scene).await, closed, "and moves nothing");
    }
}

async fn an_acceptance_that_died_before_the_close_is_finished_by_the_same_request<
    J: JobsRepository + 'static,
>(
    f: &Fixture<J>,
    _: &str,
) {
    let scene = f.scene().await;
    let before = f.standing(&scene).await;
    // The transaction alone: where a process that died between the commit
    // and the close leaves the run.
    let accepted = f
        .jobs
        .accept_evidence_receipt_at(
            &AcceptanceRequest {
                run: scene.run,
                parent_job: scene.parent,
                parent_step: scene.parent_step,
                reason: REASON.into(),
                report_sha256: sha256_hex(REPORT.as_bytes()),
                resource_claim: None,
            },
            &stamp(),
        )
        .await
        .expect("the store answers");
    let Acceptance::Accepted(receipt) = accepted else {
        panic!("expected an acceptance, got {accepted:?}");
    };
    assert_eq!(f.standing(&scene).await.run.status, JobStatus::Open);

    let (status, answer) = f.ask_as_agent(&scene).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "replayed");
    assert_eq!(answer["receipt"], receipt);
    f.ended(&scene, &before).await;
}

async fn nobody_but_the_runs_agent_ends_it<J: JobsRepository + 'static>(f: &Fixture<J>, _: &str) {
    let forbidden = (StatusCode::FORBIDDEN, "not-the-runs-agent");
    let scene = f.scene().await;
    for (who, user) in [
        (
            "another agent",
            Some(signed("agent-codex", "platform-admin")),
        ),
        (
            "another agent's login",
            Some(signed("codex@algedonic.dev", "platform-admin")),
        ),
        (
            "a person",
            Some(signed("emp-bootstrap-admin", "platform-admin")),
        ),
        (
            "an unregistered agent",
            Some(signed("agent-ghost", "platform-admin")),
        ),
        (
            "an automation",
            Some(signed("automation:jobs", "platform-admin")),
        ),
        ("nobody", None),
    ] {
        f.refuses(&scene, &scene.request, user, forbidden, who)
            .await;
    }
    let no_grant = Some(signed(AGENT, "unlisted-role"));
    let denied = (StatusCode::FORBIDDEN, "policy-denied");
    f.refuses(&scene, &scene.request, no_grant, denied, "no grant")
        .await;

    // The run's record and its building step must BOTH name the caller:
    // either one alone is a fact another writer could have set.
    f.patch_run(&scene, json!({ "agent": "agent-codex" })).await;
    f.refuses_as_agent(&scene, forbidden, "the run names another agent")
        .await;
    let codex = Some(signed("agent-codex", "platform-admin"));
    f.refuses(&scene, &scene.request, codex, forbidden, "it holds no step")
        .await;

    let scene = f.scene().await;
    let mut building = f.step(&scene, "building").await;
    building.assignee_id = None;
    f.jobs.update_step(&building).await.expect("unassign");
    f.refuses_as_agent(&scene, forbidden, "nobody holds the building step")
        .await;

    // A caller whose grant reaches only its own work still ends its run.
    let scene = f.scene().await;
    let (status, answer) = f
        .ask(&scene, &scene.request, Some(signed(AGENT, "builder")))
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // Another kind of packet is not a run.
    let scene = Scene {
        run: scene.parent,
        ..f.scene().await
    };
    let (status, _) = f.ask_as_agent(&scene).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn a_conflict_a_refusal_and_an_unread_source_each_say_so<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    use StatusCode as S;
    let agent = || Some(signed(AGENT, "platform-admin"));

    // Conflicts: the record is not what the request names.
    let scene = f.scene().await;
    let mut stale = scene.request.clone();
    stale["report_sha256"] = json!(sha256_hex(b"another report"));
    let changed = (S::CONFLICT, "report-changed");
    f.refuses(&scene, &stale, agent(), changed, "another report")
        .await;
    let (status, _) = f.ask_as_agent(&scene).await;
    assert_eq!(status, S::OK);
    let mut other = scene.request.clone();
    other["reason"] = json!("another reason");
    let standing = (S::CONFLICT, "already-recorded");
    f.refuses(&scene, &other, agent(), standing, "another request")
        .await;

    // Refusals: this run does not end this way as it stands.
    for (patch, code) in [
        (json!({ "report": " " }), "no-report"),
        (json!({ "profile": "analyst" }), "run-not-open"),
        (json!({ "packet": JobId::new() }), "parent-claim-moved"),
    ] {
        let scene = f.scene().await;
        f.patch_run(&scene, patch).await;
        f.refuses_as_agent(&scene, (S::UNPROCESSABLE_ENTITY, code), code)
            .await;
    }
    let scene = f.scene().await;
    let mut blank = scene.request.clone();
    blank["reason"] = json!("");
    let invalid = (S::UNPROCESSABLE_ENTITY, "invalid-reason");
    f.refuses(&scene, &blank, agent(), invalid, "no reason")
        .await;

    let mut building = f.step(&scene, "building").await;
    building.status = StepStatus::Ready;
    f.jobs.update_step(&building).await.expect("not started");
    let unstarted = (S::UNPROCESSABLE_ENTITY, "building-not-active");
    f.refuses_as_agent(&scene, unstarted, "not started").await;

    let scene = f.scene().await;
    let gate = packet("gate-run", json!({ (EDGE_KEY): scene.run }));
    f.jobs.create_job(&gate).await.expect("a linked gate");
    let delivered = (S::UNPROCESSABLE_ENTITY, "delivery-recorded");
    f.refuses_as_agent(&scene, delivered, "a gate names it")
        .await;

    // An older protocol without the terminal.
    let scene = f
        .scene_on(
            |row| {
                let building = row.steps.iter_mut().find(|step| step.title == "building");
                for field in &mut building.expect("a building step").fields {
                    field.field_type = field.field_type.replace("|evidence-only", "");
                }
            },
            true,
        )
        .await;
    let older = (S::UNPROCESSABLE_ENTITY, "protocol-without-terminal");
    f.refuses_as_agent(&scene, older, "an older row").await;

    // Unread is neither: nothing was found out, and it is never "none".
    let scene = f.scene_on(|_| {}, false).await;
    let unread = (S::SERVICE_UNAVAILABLE, "delivery-unread");
    f.refuses_as_agent(&scene, unread, "no history").await;

    // A request that says more than the door reads is refused whole.
    let scene = f.scene().await;
    let mut extra = scene.request.clone();
    extra["run"] = json!(JobId::new());
    let (status, _) = f.ask(&scene, &extra, agent()).await;
    assert_eq!(status, S::UNPROCESSABLE_ENTITY);
}

/// The row declares its contract on `building` itself, so a lost
/// registration refuses EVERY run's ending (review a4bd0c01 F1). Judged
/// here on the very run the route can end.
async fn the_ordinary_doors_still_deliver_and_still_refuse_evidence_only<
    J: JobsRepository + 'static,
>(
    f: &Fixture<J>,
    _: &str,
) {
    let scene = f.scene().await;
    let (status, body) = f
        .by_hand(&scene, "building", json!({ "result": "delivered" }))
        .await;
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(
        f.step(&scene, "building").await.status,
        StepStatus::Completed
    );
    assert_eq!(f.step(&scene, "reported").await.status, StepStatus::Ready);

    let scene = f.scene().await;
    let (status, body) = f
        .by_hand(&scene, "building", json!({ "result": EVIDENCE_RESULT }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains(CONTRACT_REFUSAL), "{body}");
    assert_eq!(f.step(&scene, "building").await.status, StepStatus::Active);

    let mut terminal = f.step(&scene, EVIDENCE_TERMINAL).await;
    terminal.status = StepStatus::Ready;
    f.jobs
        .update_step(&terminal)
        .await
        .expect("stand it at ready");
    let (status, body) = f
        .by_hand(
            &scene,
            EVIDENCE_TERMINAL,
            json!({ (RECEIPT_FIELD): { "schema": 1 } }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains(CONTRACT_REFUSAL), "{body}");
}

/// The doors that write a car's link each answer 409, and the sentence
/// names the run, its receipt and the way on (dd49f300,
/// `decided_2026_12_16`). The store's own cases are in
/// `an_evidence_receipt_commits_both_steps_or_neither`.
async fn each_job_door_refuses_a_link_to_the_ended_run<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    let row = seedable_platform_workflows()
        .into_iter()
        .find(|spec| spec.kind == "ship-a-change")
        .expect("the bundle ships ship-a-change");
    f.workflows
        .publish_authored(row, JobId::new(), stamp().actor(), Utc::now())
        .await
        .expect("publish the car's protocol");
    let scene = f.scene().await;
    let mut car = packet("ship-a-change", json!({ "branch": "fix/x" }));
    car.owner_id = AGENT.into();
    f.jobs.create_job(&car).await.expect("a standing car");
    let (status, answer) = f.ask_as_agent(&scene).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let terminal = f.step(&scene, EVIDENCE_TERMINAL).await;

    let link = json!({ (EDGE_KEY): scene.run });
    let mut born = packet("ship-a-change", link.clone());
    born.owner_id = AGENT.into();
    let mut whole = car.clone();
    whole.metadata[EDGE_KEY] = json!(scene.run);
    let command = json!({
        "contract_version": 2,
        "idempotency_key": uuid::Uuid::new_v4(),
        "expected": { (EDGE_KEY): { "present": false } },
        "patch": link,
    });
    let path = format!("/api/jobs/{}", car.id);
    for (door, request) in [
        ("create", TestRequest::post("/api/jobs").json(&json!(born))),
        ("put", TestRequest::put(path.clone()).json(&json!(whole))),
        (
            "merge",
            TestRequest::new(Method::PATCH, format!("{path}/metadata")).json(&link),
        ),
        (
            "conditional",
            TestRequest::post(format!("{path}/metadata/conditional")).json(&command),
        ),
    ] {
        let answer = request
            .header("x-boss-user", signed(AGENT, "platform-admin"))
            .send(&f.app)
            .await;
        let body = answer.body_text();
        assert_eq!(answer.status, StatusCode::CONFLICT, "{door}: {body}");
        for said in [
            scene.run.to_string(),
            terminal.id.to_string(),
            sha256_hex(REPORT.as_bytes()),
            "Dispatch a new run".into(),
        ] {
            assert!(body.contains(&said), "{door}: {said:?} in {body}");
        }
    }
    let standing = f.jobs.get_job(&car.id).await.expect("read").expect("it");
    assert_eq!(standing.metadata, car.metadata, "nothing written");
    let born = f.jobs.get_job(&born.id).await.expect("read");
    assert!(born.is_none(), "and nothing admitted");
}

/// A close the store could not write is said to be half done, and the
/// same request finishes it.
#[tokio::test]
async fn a_close_that_fails_after_the_acceptance_is_finished_by_the_same_request() {
    let f = memory_with(Some(registered()));
    let scene = f.scene().await;
    let before = f.standing(&scene).await;
    f.jobs.fail_job_close(&scene.run);
    let (status, answer) = f.ask_as_agent(&scene).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    assert_eq!(answer["code"], "accepted-not-settled");
    assert_eq!(answer["written"], true);
    assert_eq!(f.standing(&scene).await.run.status, JobStatus::Open);

    f.jobs.restore_job_close(&scene.run);
    let (status, again) = f.ask_as_agent(&scene).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["outcome"], "replayed");
    assert_eq!(again["receipt"], answer["receipt"]);
    f.ended(&scene, &before).await;
}

/// No evidence of who the caller is is not a pass: a registry that is
/// missing refuses as unread, and one that names two agents for a login
/// names nobody.
#[tokio::test]
async fn a_registry_that_cannot_name_the_caller_refuses() {
    let f = memory_with(None);
    let scene = f.scene().await;
    let unread = (StatusCode::SERVICE_UNAVAILABLE, "unread");
    f.refuses_as_agent(&scene, unread, "no registry").await;

    let twice = InMemoryAgents::new()
        .with_agent(AGENT, [])
        .with_agent("agent-codex", [AGENT]);
    let f = memory_with(Some(twice));
    let scene = f.scene().await;
    f.patch_run(&scene, json!({ "agent": AGENT })).await;
    let nobody = (StatusCode::FORBIDDEN, "not-the-runs-agent");
    f.refuses_as_agent(&scene, nobody, "an ambiguous spelling")
        .await;
}
