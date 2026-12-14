//! A step asked of a person at runtime is theirs to answer (backlog
//! bf04cfca, the car after `boss step ask-human`).
//!
//! David, 2026-11-26: "I thought we had the ability to request a human
//! operator for any step". Car 1 (05890e69) gave an agent the door that
//! ASKS: it writes the `human_presentation` and the
//! `nomination_requested` record onto a READY step through the merge
//! door and puts the step in the person's queue. Its own header named
//! what it left open: "The server does not yet refuse an AGENT
//! completing a step a person was asked for". Measured here first: before
//! this car every refusal below answered 2xx — an agent could ask David
//! and then answer for him, or take the ask out of his queue, in one
//! write.
//!
//! THE RULE. While an open step stands asked of a person — it carries a
//! `human_presentation`, its `nomination_requested` names a person, and
//! that person holds it — only a person may complete or skip it, move it
//! out of the person's queue, or write the person's record on it (every
//! key but context). An agent may still ask, and may add context. The
//! person answers, or hands it back, and once it is handed back the step
//! is its station's again.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{StepSpec, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use tower::ServiceExt;

const DAVID: &str = "emp-david";
/// The three spellings an agent reaches the API with: its session login
/// (human-shaped, not on the roster), its registered-agent id, and an
/// `<mode>:<model>` session id.
const AGENTS: [&str; 3] = ["claude@algedonic.dev", "agent-claude-b", "claude:opus-5"];
const ASKER: &str = "agent-claude-b";

/// The write that hands an asked step back, spelled once: the body
/// `a_handed_back_step_is_the_stations_again` sends AS THE PERSON and
/// sees land, and the body every refusal's hint must name. A refused
/// agent passes the hint on to the person, so the door it names must be
/// one a person can use. The hint used to name `boss step unname`, which
/// refuses any holder outside the agents registry (boss-cli steps.rs,
/// `holder_spellings`) — it sent David to the one verb that refuses him
/// (review 55dafbd1, B1). The step page's holder control (the Assignee
/// picker set to unassigned, then Save assignment) sends this body.
///
/// That holds for a READY asked step only. Once the person has started
/// it (Start is their own claim, and the step stays asked while they
/// hold it), a bare clear is refused 409 by the active-holder rule and
/// the page disables the picker; the hand-back there is the page's
/// Release, [`HAND_BACK_STARTED`] (review 7a3b22b4, B2).
const HAND_BACK: &str = r#"{"assignee_id": null}"#;

/// The hand-back of a STARTED asked step: the page's Release, the body
/// `RELEASE` in apps/web/src/steps/holder.ts, which takes an active step
/// off its holder and back to ready. Proven to land by
/// `a_started_step_is_handed_back_by_its_release`; every refusal's hint
/// must name it beside [`HAND_BACK`].
const HAND_BACK_STARTED: &str = r#"{"status": "ready", "assignee_id": null}"#;

struct FixedRoster;

#[async_trait]
impl RosterLookup for FixedRoster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(match role {
            "platform-admin" => vec![DAVID.to_string()],
            _ => Vec::new(),
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == DAVID)
    }
}

fn user(id: &str, role: &str) -> String {
    serde_json::json!({
        "id": id,
        "role": role,
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": null,
    })
    .to_string()
}

fn agent(id: &str) -> String {
    user(id, "platform-admin")
}

fn david() -> String {
    user(DAVID, "platform-admin")
}

/// An ordinary protocol: one task step routed to a role, declaring
/// nothing about who may do it — the shape of every review-design step.
fn chore_spec() -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        "chore",
        "Chore",
        "test",
        vec!["custom".into()],
        vec![StepSpec {
            title: "decide".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: "Decide".into(),
            authority_role: Some("platform-admin".into()),
            ..Default::default()
        }],
    )
}

fn app() -> (Router, Arc<InMemoryJobs>) {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(chore_spec()).unwrap();
    let jobs = Arc::new(InMemoryJobs::new());
    let mut policy = FakePolicyClient::builder();
    for role in ["system", "platform-admin"] {
        policy = policy
            .allow(role, Action::Create, Resource::job(), Scope::All)
            .allow(role, Action::Update, Resource::step(), Scope::All)
            .allow(role, Action::Update, Resource::job(), Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(FixedRoster)),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs)
}

async fn read(resp: axum::http::Response<Body>) -> (StatusCode, serde_json::Value, String) {
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!(null));
    (status, json, text)
}

async fn file(app: &Router, jobs: &InMemoryJobs) -> Step {
    let job = Job::new(
        "chore",
        Subject::new("custom", "a-question"),
        "A question for David",
        "automation:filer",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 3).unwrap(),
    );
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", user("automation:filer", "system"))
                .body(Body::from(serde_json::to_vec(&job).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, body, _) = read(resp).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap();
    let job_id = boss_core::job::JobId::from_uuid(uuid::Uuid::parse_str(id).unwrap());
    jobs.list_steps(&job_id)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.spec_slug.as_deref() == Some("decide"))
        .expect("the decide step")
}

async fn send(
    app: &Router,
    method: &str,
    step: &Step,
    path: &str,
    as_user: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/jobs/{}/steps/{}{path}", step.job_id, step.id))
                .header("content-type", "application/json")
                .header("x-boss-user", as_user)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    read(resp).await
}

async fn put_step(
    app: &Router,
    step: &Step,
    as_user: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value, String) {
    send(app, "PUT", step, "", as_user, body).await
}

async fn patch_metadata(
    app: &Router,
    step: &Step,
    as_user: &str,
    patch: serde_json::Value,
) -> (StatusCode, serde_json::Value, String) {
    send(app, "PATCH", step, "/metadata", as_user, patch).await
}

fn presentation() -> serde_json::Value {
    serde_json::json!({
        "ask": "Choose the retention window",
        "why_person": "It decides what the company keeps, which is the owner's call",
        "action": "Open the step",
        "after": "When you complete the step its packet moves on",
        "evidence": "current-step",
    })
}

/// What `boss step ask-human` sends, in its order: the ask and the
/// nomination record in one merge-door write, then the assignee alone.
async fn ask(app: &Router, step: &Step, whom: &str, with_presentation: bool) {
    let mut patch = serde_json::json!({
        "nomination_requested": {
            "assignee_id": whom,
            "why": "It decides what the company keeps",
            "by": ASKER,
            "at": "2026-12-03T02:00:00+00:00",
        },
    });
    if with_presentation {
        patch["human_presentation"] = presentation();
    }
    let (status, _, text) = patch_metadata(app, step, &agent(ASKER), patch).await;
    assert!(status.is_success(), "an agent may ask: {status} {text}");
    let (status, _, text) = put_step(
        app,
        step,
        &agent(ASKER),
        serde_json::json!({ "assignee_id": whom }),
    )
    .await;
    assert!(status.is_success(), "an agent may ask: {status} {text}");
}

fn assert_refused(status: StatusCode, body: &serde_json::Value, text: &str, actor: &str) {
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a step asked of {DAVID} must refuse {actor}: {text}"
    );
    assert_eq!(body["actor_id"], actor, "{text}");
    assert_eq!(body["asked_person"], DAVID, "{text}");
    assert!(
        body["rule"].as_str().is_some_and(|r| r.contains("asked")),
        "the refusal names the rule: {text}"
    );
    // The hand-back door the hint names is the person's own: the body
    // the hand-back test proves lands when the person sends it, and
    // never the agents-only verb (review 55dafbd1, B1).
    let hint = body["hint"].as_str().unwrap_or_default();
    assert!(
        hint.contains(HAND_BACK),
        "the hint names the hand-back write a person can make, {HAND_BACK}: {text}"
    );
    // And the one that lands once the person has started the step: the
    // bare clear above answers 409 there (review 7a3b22b4, B2).
    assert!(
        hint.contains(HAND_BACK_STARTED),
        "the hint names the hand-back of a started step, {HAND_BACK_STARTED}: {text}"
    );
    assert!(
        !hint.contains("boss step unname"),
        "`boss step unname` refuses a person holder, so the hint must not send one there: {text}"
    );
}

async fn assert_still_asked(jobs: &InMemoryJobs, step: &Step) {
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready, "a refusal writes nothing");
    assert_eq!(stored.completed_by, None);
    assert_eq!(stored.assignee_id.as_deref(), Some(DAVID));
    assert_eq!(stored.metadata["human_presentation"], presentation());
    assert_eq!(
        stored.metadata["nomination_requested"]["assignee_id"],
        DAVID
    );
}

/// THE ASK STANDS. Asking is an agent's act, and it lands.
#[tokio::test]
async fn an_agent_may_ask_a_person() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;
    assert_still_asked(&jobs, &step).await;
}

/// THE HOLE car 1 named. Completing or skipping the asked step is the
/// person's answer, and no agent — in any spelling — and no automation
/// gives it.
#[tokio::test]
async fn an_agent_cannot_answer_what_a_person_was_asked() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;

    for actor in AGENTS {
        for status in ["completed", "skipped"] {
            let (code, body, text) = put_step(
                &app,
                &step,
                &agent(actor),
                serde_json::json!({ "status": status }),
            )
            .await;
            assert_refused(code, &body, &text, actor);
            assert_still_asked(&jobs, &step).await;
        }
    }
    let (code, body, text) = put_step(
        &app,
        &step,
        &user("system:dispatcher", "system"),
        serde_json::json!({ "status": "completed", "completed_by": DAVID }),
    )
    .await;
    assert_refused(code, &body, &text, "system:dispatcher");
    assert_still_asked(&jobs, &step).await;
}

/// THE ROADS ROUND IT. Each would leave the step no longer asked, and
/// the completion after it unguarded: taking it into an agent's own
/// queue, clearing the holder, or deleting the ask or its record
/// through the merge door. And the person's record is theirs: an agent
/// writing an answer onto the step is refused like the completion,
/// while context for the person still lands.
#[tokio::test]
async fn an_agent_cannot_take_the_ask_away_or_write_the_answer() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;
    let actor = AGENTS[1];

    for body in [
        serde_json::json!({ "assignee_id": actor }),
        serde_json::json!({ "assignee_id": null }),
    ] {
        let (code, refusal, text) = put_step(&app, &step, &agent(actor), body).await;
        assert_refused(code, &refusal, &text, actor);
        assert_still_asked(&jobs, &step).await;
    }
    for patch in [
        serde_json::json!({ "nomination_requested": null }),
        serde_json::json!({ "human_presentation": null }),
        serde_json::json!({ "decision": "keep ninety days" }),
    ] {
        let (code, refusal, text) = patch_metadata(&app, &step, &agent(actor), patch).await;
        assert_refused(code, &refusal, &text, actor);
        assert_still_asked(&jobs, &step).await;
    }
    let (code, _, text) = patch_metadata(
        &app,
        &step,
        &agent(actor),
        serde_json::json!({ "context_md": "Ninety days is what the backups hold today." }),
    )
    .await;
    assert!(
        code.is_success(),
        "context for the person lands: {code} {text}"
    );
}

/// THE PERSON ANSWERS — their record, then the flip.
#[tokio::test]
async fn the_person_answers() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;

    let (code, _, text) = patch_metadata(
        &app,
        &step,
        &david(),
        serde_json::json!({ "decision": "keep ninety days" }),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
    let (code, _, text) = put_step(
        &app,
        &step,
        &david(),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Completed);
    assert_eq!(
        stored
            .completed_by
            .map(|actor| actor.to_string())
            .as_deref(),
        Some(DAVID)
    );
}

/// OR HANDS IT BACK — their own act, the record kept — and then the
/// step is its station's again, for whoever its row routes it to.
#[tokio::test]
async fn a_handed_back_step_is_the_stations_again() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;

    let (code, _, text) = put_step(
        &app,
        &step,
        &david(),
        serde_json::from_str(HAND_BACK).unwrap(),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.assignee_id, None);
    assert_eq!(
        stored.metadata["nomination_requested"]["assignee_id"], DAVID,
        "the record of the ask is kept"
    );

    let (code, _, text) = put_step(
        &app,
        &step,
        &agent(ASKER),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
}

/// AND ONCE THEY HAVE STARTED IT, by its release (review 7a3b22b4, B2).
/// Start is the person's own claim: the step goes ACTIVE in their hands
/// and still stands asked, so an agent is refused there too, and the
/// hint it passes on must name a hand-back that lands in THIS state. The
/// bare clear is the active-holder rule's 409 — measured here, so the
/// two bodies stay told apart — and the release lands.
#[tokio::test]
async fn a_started_step_is_handed_back_by_its_release() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;

    let (code, _, text) = send(
        &app,
        "POST",
        &step,
        "/claim",
        &david(),
        serde_json::json!({}),
    )
    .await;
    assert!(code.is_success(), "the person starts it: {code} {text}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active, "{text}");
    assert_eq!(stored.assignee_id.as_deref(), Some(DAVID));

    let (code, body, text) = put_step(
        &app,
        &step,
        &agent(ASKER),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert_refused(code, &body, &text, ASKER);

    let (code, _, text) = put_step(
        &app,
        &step,
        &david(),
        serde_json::from_str(HAND_BACK).unwrap(),
    )
    .await;
    assert_eq!(
        code,
        StatusCode::CONFLICT,
        "a bare clear does not release a started step: {text}"
    );

    let (code, _, text) = put_step(
        &app,
        &step,
        &david(),
        serde_json::from_str(HAND_BACK_STARTED).unwrap(),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
    assert_eq!(stored.assignee_id, None);
    assert_eq!(
        stored.metadata["nomination_requested"]["assignee_id"], DAVID,
        "the record of the ask is kept"
    );

    let (code, _, text) = put_step(
        &app,
        &step,
        &agent(ASKER),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert!(code.is_success(), "{code} {text}");
}

/// THE BOUNDARY, both sides. A step nominated to an AGENT carrying an
/// ask is the agent's to finish; a step nominated to a person WITHOUT an
/// ask is a routing, not a request for the person's act, and keeps the
/// rule it had.
#[tokio::test]
async fn only_an_ask_of_a_person_reserves_the_step() {
    let (app, jobs) = app();

    let step = file(&app, &jobs).await;
    ask(&app, &step, ASKER, true).await;
    let (code, _, text) = put_step(
        &app,
        &step,
        &agent(ASKER),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert!(code.is_success(), "an agent's own step: {code} {text}");

    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, false).await;
    let (code, _, text) = put_step(
        &app,
        &step,
        &agent(ASKER),
        serde_json::json!({ "status": "completed" }),
    )
    .await;
    assert!(
        code.is_success(),
        "a nomination without an ask: {code} {text}"
    );
}

// ── EVERY GUARDED DOOR, NOT ONLY THE PUT (review of e785a65f, N5) ──────
//
// The tests above send the answer through the step PUT and the merge
// door. Two more doors complete a step or write its record, and the rule
// must hold on each: `POST .../complete-if`, the conditional completion
// automations use, and `POST .../metadata/records`, the first-record
// door. A declared `human_only` step already has a refusal test on both
// (conditional_completion.rs, first_step_record_http.rs); a step asked
// of a person at runtime had none, so a refactor that routed either door
// round the ask would have passed every test. Each door below refuses
// every agent spelling and an automation, writes nothing, and still
// lands for the person, so the refusal is the ask's and not the door's.

/// The conditional completion's body, expecting the asked step as it
/// stands: ready, held by the person.
fn complete_if(evidence: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "operation_id": "5b0f3c1e-8f0a-4d7e-9a43-bf04cfca0005",
        "expected": { "status": "ready", "assignee_id": DAVID },
        "evidence": evidence,
    })
}

/// The first-record door's body: one key, written only if absent.
fn first_record(key: &str, value: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "key": key, "value": value, "expected_absence": true })
}

/// COMPLETE-IF. The door an automation completes a step through is the
/// person's answer like the PUT: refused to every agent spelling and to
/// an automation, with or without evidence, and the step stays asked.
#[tokio::test]
async fn an_agent_cannot_answer_an_asked_step_through_complete_if() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;
    // The step's record once asked. Every refusal below must leave it
    // exactly so: no answer, no evidence, no completion key written,
    // not only the fields `assert_still_asked` names (review b8f9b01c).
    let asked = jobs.get_step(&step.id).await.unwrap().unwrap().metadata;
    assert_eq!(asked["human_presentation"], presentation());

    let callers = AGENTS
        .iter()
        .map(|actor| (actor.to_string(), agent(actor)))
        .chain([(
            "system:dispatcher".to_string(),
            user("system:dispatcher", "system"),
        )]);
    for (actor, as_user) in callers {
        for evidence in [
            serde_json::json!({}),
            serde_json::json!({ "decision": "keep ninety days" }),
        ] {
            let (code, body, text) = send(
                &app,
                "POST",
                &step,
                "/complete-if",
                &as_user,
                complete_if(evidence),
            )
            .await;
            assert_refused(code, &body, &text, &actor);
            assert_still_asked(&jobs, &step).await;
            let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
            assert_eq!(
                stored.metadata, asked,
                "a refused conditional completion writes nothing to the step's record ({actor})"
            );
        }
    }

    let (code, _, text) = send(
        &app,
        "POST",
        &step,
        "/complete-if",
        &david(),
        complete_if(serde_json::json!({})),
    )
    .await;
    assert!(code.is_success(), "the person completes it: {code} {text}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Completed);
    // The person is the completer, not only the status (review b8f9b01c).
    assert_eq!(
        stored
            .completed_by
            .map(|actor| actor.to_string())
            .as_deref(),
        Some(DAVID)
    );
}

/// FIRST-RECORD. Writing the person's answer as a first record is
/// writing their record: refused to every agent spelling and to an
/// automation. Context for the person still lands through it, and the
/// person's own record does.
#[tokio::test]
async fn an_agent_cannot_write_the_answer_as_a_first_record() {
    let (app, jobs) = app();
    let step = file(&app, &jobs).await;
    ask(&app, &step, DAVID, true).await;

    let callers = AGENTS
        .iter()
        .map(|actor| (actor.to_string(), agent(actor)))
        .chain([(
            "system:dispatcher".to_string(),
            user("system:dispatcher", "system"),
        )]);
    for (actor, as_user) in callers {
        let (code, body, text) = send(
            &app,
            "POST",
            &step,
            "/metadata/records",
            &as_user,
            first_record("decision", serde_json::json!("keep ninety days")),
        )
        .await;
        assert_refused(code, &body, &text, &actor);
        assert_still_asked(&jobs, &step).await;
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert!(
            stored.metadata.get("decision").is_none(),
            "a refused first record writes nothing"
        );
    }

    let (code, _, text) = send(
        &app,
        "POST",
        &step,
        "/metadata/records",
        &agent(ASKER),
        first_record(
            "context_md",
            serde_json::json!("Ninety days is what the backups hold today."),
        ),
    )
    .await;
    assert!(
        code.is_success(),
        "context for the person lands: {code} {text}"
    );

    let (code, _, text) = send(
        &app,
        "POST",
        &step,
        "/metadata/records",
        &david(),
        first_record("decision", serde_json::json!("keep ninety days")),
    )
    .await;
    assert!(
        code.is_success(),
        "the person's own record lands: {code} {text}"
    );
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.metadata["decision"], "keep ninety days");
}
