//! A design David answered otherwise is not recorded as approved, and the
//! build of the item it answers waits for the design's fold (backlog
//! 541db596).
//!
//! THE DEFECT. `complete-feedback-design-review-on-design-review-decided`
//! completed the item's `design-review` the moment the design's review
//! completed, with `verdict: approved` and `the build goes ahead as it
//! proposes`, whatever the answers were. Measured 2026-11-30: eb004073's
//! answer directed a different pathway and b4964fa9's build opened;
//! 83cd9401's was `None of the four, not yet`, and 4692cd2f's build was
//! ready and unheld one second later.
//!
//! WHAT IS HELD HERE, end to end: the shipped Workflows through the real
//! jobs router, the rule FILES matched against the events that router
//! records, and the two handlers those rules name, with the questions and
//! answers of the designs themselves
//! (`boss-jobs/tests/fixtures/designs-as-they-were-answered.json`).

use boss_core::job::Step;
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_dispatcher::rules::expr::NoHelpers;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_dispatcher::rules::registry::{Registry, match_event};
use boss_dispatcher_handlers::handlers::common::api_client;
use boss_dispatcher_handlers::handlers::jobs_clear_waiting::JobsClearWaiting;
use boss_dispatcher_handlers::handlers::jobs_complete_linked_step::JobsCompleteLinkedStep;
use boss_jobs::block;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, dispatcher_rules_dir, repo_root};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const DECIDED: &str = "complete-feedback-design-review-on-design-review-decided";
const PUBLISHED: &str = "complete-feedback-design-review-on-design-doc-published";
const WAKES: [&str; 2] = ["jobs-clear-waiting-on", "jobs-clear-waiting-on-step"];
const ADMIN: &str = r#"{"id":"emp-owner","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

/// What the store does, once, right after the first block is written and
/// before the writer reads anything again.
type AfterBlock = Arc<Mutex<Option<StepId>>>;
type StepId = boss_core::job::StepId;

struct Stack {
    base: String,
    http: reqwest::Client,
    jobs: Arc<InMemoryJobs>,
    /// The step completed in the store when the next block lands.
    after_block: AfterBlock,
}

async fn stack() -> Stack {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let jobs =
        Arc::new(InMemoryJobs::new().with_workflows(kinds.clone() as Arc<dyn WorkflowRegistry>));
    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Create, Resource::job()),
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Update, Resource::step()),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let after_block: AfterBlock = Arc::default();
    let (hook_jobs, hook) = (jobs.clone(), after_block.clone());
    let app = router(JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
    .layer(axum::middleware::from_fn(
        move |req: axum::extract::Request, next: axum::middleware::Next| {
            let (jobs, hook) = (hook_jobs.clone(), hook.clone());
            async move {
                let block = req.uri().path().ends_with("/metadata/conditional");
                let answer = next.run(req).await;
                let fold = match block {
                    true => hook.lock().unwrap().take(),
                    false => None,
                };
                if let Some(fold) = fold {
                    let mut step = jobs.get_step(&fold).await.unwrap().unwrap();
                    step.status = boss_core::job::StepStatus::Completed;
                    jobs.update_step(&step).await.unwrap();
                }
                answer
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Stack {
        base,
        http: reqwest::Client::new(),
        jobs,
        after_block,
    }
}

impl Stack {
    async fn send(&self, method: reqwest::Method, path: &str, body: Value) -> Value {
        let resp = self
            .http
            .request(method.clone(), format!("{}{path}", self.base))
            .header("x-boss-user", ADMIN)
            .json(&body)
            .send()
            .await
            .expect("request");
        let status = resp.status();
        let said = resp.text().await.unwrap_or_default();
        assert!(status.is_success(), "{method} {path}: {status}: {said}");
        serde_json::from_str(&said).unwrap_or(Value::Null)
    }

    async fn job(&self, id: &str) -> Value {
        self.send(
            reqwest::Method::GET,
            &format!("/api/jobs/{id}"),
            Value::Null,
        )
        .await
    }

    async fn step(&self, id: &str, slug: &str) -> Value {
        let job = self.job(id).await;
        job["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|s| s["spec_slug"] == slug)
            .unwrap_or_else(|| panic!("`{slug}` on {id}"))
            .clone()
    }

    async fn stored(&self, id: &str, slug: &str) -> Step {
        let step = self.step(id, slug).await;
        let id = step["id"].as_str().unwrap().parse().expect("a step id");
        let id = StepId::from_uuid(id);
        self.jobs.get_step(&id).await.unwrap().unwrap()
    }

    async fn file(&self, kind: &str, title: &str, metadata: Value) -> String {
        let job = self
            .send(
                reqwest::Method::POST,
                "/api/jobs",
                json!({
                    "kind": kind, "title": title, "owner_id": "emp-owner",
                    "subject": { "subject_kind": "custom", "id": "bosspipeline" },
                    "status": "open", "priority": "standard", "metadata": metadata, "tags": [],
                }),
            )
            .await;
        job["id"].as_str().expect("job id").to_string()
    }

    async fn done(&self, id: &str, slug: &str, fields: Value) {
        let step = self.step(id, slug).await;
        if step["status"] == "completed" {
            return;
        }
        let path = format!("/api/jobs/{id}/steps/{}", step["id"].as_str().unwrap());
        self.send(reqwest::Method::PATCH, &format!("{path}/metadata"), fields)
            .await;
        self.send(
            reqwest::Method::PUT,
            &path,
            json!({ "status": "completed" }),
        )
        .await;
    }

    /// An item of `kind` routed to design, and the design that answers it,
    /// as `boss design --answers` files the pair: the item stands at its
    /// `design-review`, the design at its `review`.
    async fn asked(&self, kind: &str, recorded: &Value) -> (String, String) {
        let item = self
            .file(
                kind,
                "the item",
                json!({ "message": "m", "area": "platform" }),
            )
            .await;
        let first = match kind {
            "user-feedback" => "submitted",
            _ => "filed",
        };
        self.done(&item, first, json!({})).await;
        self.done(
            &item,
            "triage",
            json!({ "disposition": "design", "evidence": "a decision" }),
        )
        .await;
        let design = self
            .file(
                "design-doc",
                recorded["title"].as_str().unwrap(),
                json!({
                    "title": recorded["title"], "markdown": "# the design",
                    "questions": recorded["questions"],
                    "no_open_questions": recorded["no_open_questions"],
                    "answers": item,
                }),
            )
            .await;
        self.done(&design, "drafted", json!({})).await;
        self.done(&item, "draft-design", json!({ "design_id": design }))
            .await;
        assert_eq!(self.step(&item, "design-review").await["status"], "ready");
        (item, design)
    }

    async fn answer(&self, design: &str, recorded: &Value) {
        self.done(
            design,
            "review",
            json!({ "resolutions": recorded["resolutions"] }),
        )
        .await;
    }

    async fn fold(&self, design: &str) {
        self.done(
            design,
            "fold",
            json!({ "fold_change": "what is built", "folded_into": "none" }),
        )
        .await;
        self.done(design, "published", json!({})).await;
    }

    /// Every event recorded from `from` on, delivered to the rules named,
    /// read from their files — and whatever those deliveries record, until
    /// nothing is left. The index after the last one.
    async fn deliver(&self, from: usize, rules: &[&str]) -> Result<usize, HandlerError> {
        let mut at = from;
        loop {
            let events = self.jobs.recorded_events();
            let Some(event) = events.get(at) else {
                return Ok(at);
            };
            at += 1;
            for rule in rules {
                let path = dispatcher_rules_dir().join(format!("{rule}.toml"));
                let toml = std::fs::read_to_string(&path).expect("the rule file reads");
                let registry = Registry::from_toml(&toml).expect("the rule file parses");
                let outcome = match_event(&registry, &event.kind, &event.payload, &NoHelpers);
                for invocation in outcome.matched.iter().flat_map(|m| &m.invocations) {
                    let handler: Arc<dyn Handler> = match invocation.handler.as_str() {
                        "jobs.complete_linked_step" => JobsCompleteLinkedStep::with_client(
                            api_client(),
                            self.base.clone(),
                            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
                        ),
                        "jobs.clear_waiting" => {
                            JobsClearWaiting::with_client(api_client(), self.base.clone())
                        }
                        other => panic!("{rule} names {other}"),
                    };
                    handler
                        .invoke(
                            &invocation.args,
                            &InvocationContext {
                                event_timestamp: Some(event.timestamp),
                                rule_name: rule.to_string(),
                                triggering_event_id: event.id.to_string(),
                                triggering_topic: event.kind.clone(),
                                event_payload: event.payload.clone(),
                            },
                        )
                        .await?;
                }
            }
        }
    }

    fn recorded(&self) -> usize {
        self.jobs.recorded_events().len()
    }

    async fn all(&self, from: usize) -> usize {
        self.deliver(from, &[DECIDED, PUBLISHED, WAKES[0], WAKES[1]])
            .await
            .expect("every delivery applies")
    }
}

fn design(design8: &str) -> Value {
    let path =
        repo_root().join("crates/core/boss-jobs/tests/fixtures/designs-as-they-were-answered.json");
    let all: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(path).expect("the fixture reads")).unwrap();
    all.into_iter()
        .find(|d| d["design"].as_str().unwrap().starts_with(design8))
        .unwrap_or_else(|| panic!("the fixture holds {design8}"))
}

fn words(recorded: &Value) -> &str {
    recorded["resolutions"][0]["decision"].as_str().unwrap()
}

/// What both rules write for a design answered as it proposes: the line
/// they have always written.
fn as_proposed_line(when: &str, recorded: &Value, design: &str) -> String {
    format!(
        "design decided: {} ({design}) — every question resolved {when}; the build goes ahead \
         as it proposes",
        recorded["title"].as_str().unwrap()
    )
}

/// BOTH REAL CASES, on both kinds a design answers. The design-review
/// records that it was answered otherwise, with his words; the item waits
/// on the design's `fold`, recorded before the build could open; and the
/// fold ends the wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_design_answered_in_his_own_words_holds_its_build_until_the_fold() {
    for kind in ["backlog-item", "user-feedback"] {
        for design8 in ["83cd9401", "eb004073"] {
            let s = stack().await;
            let recorded = design(design8);
            let (item, design) = s.asked(kind, &recorded).await;
            let from = s.recorded();
            s.answer(&design, &recorded).await;
            let at = s.all(from).await;

            let review = s.step(&item, "design-review").await;
            assert_eq!(review["status"], "completed", "{review}");
            let answer = review["metadata"]["answer"].as_str().expect("an answer");
            assert!(answer.contains(words(&recorded)), "{design8}: {answer}");
            assert!(
                answer.contains("answered otherwise") && !answer.contains("as it proposes"),
                "{design8}: {answer}"
            );
            let said = &review["metadata"]["answered_otherwise"];
            assert_eq!(said["design"], json!(design), "{review}");
            assert_eq!(said["own_words"], 1, "{review}");
            assert_eq!(said["asked"], 1, "{review}");

            let md = s.job(&item).await["metadata"].clone();
            assert_eq!(block::waits_on(&md), Some(design.as_str()), "{md}");
            assert_eq!(block::waits_on_step(&md), Some("fold"), "{md}");
            assert!(
                md[block::WAITING_ON_WHY]
                    .as_str()
                    .is_some_and(|w| w.contains("answered otherwise") && w.contains("fold")),
                "{md}"
            );

            // THE WAIT COMES FIRST: no moment in which the build is open
            // and a pull, which passes over a waiting packet, could take it.
            let events = s.jobs.recorded_events();
            let of_item =
                |e: &boss_core::event::Event| e.payload.to_string().contains(item.as_str());
            let blocked = events[from..]
                .iter()
                .position(|e| {
                    of_item(e)
                        && e.kind.starts_with("jobs.job.")
                        && e.payload.to_string().contains(block::WAITING_ON_WHY)
                })
                .expect("the block is recorded");
            let decided = events[from..]
                .iter()
                .position(|e| e.kind == "step.done.answer-question" && of_item(e))
                .expect("the design-review's completion is recorded");
            assert!(blocked < decided, "blocked at {blocked}, decided {decided}");

            s.fold(&design).await;
            s.all(at).await;
            let md = s.job(&item).await["metadata"].clone();
            assert_eq!(block::waits_on(&md), None, "{md}");
            assert_eq!(md[block::WAITING_ON_CLEARED]["step"], "fold", "{md}");
            assert_eq!(s.step(&item, "build").await["status"], "ready");
            assert!(md.get("obligation_noop").is_none(), "{md}");
        }
    }
}

/// ANSWERED AS IT PROPOSES, EXACTLY AS BEFORE: verbatim (31b3fb6e), and
/// the two copies on the record cut where the proposal's alternative
/// begins. No wait, no new key, the same line, at the same moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_design_answered_as_proposed_opens_its_build_at_the_review() {
    for design8 in ["31b3fb6e", "788a8963", "ccdee4b3"] {
        let s = stack().await;
        let recorded = design(design8);
        let (item, design) = s.asked("backlog-item", &recorded).await;
        let from = s.recorded();
        s.answer(&design, &recorded).await;
        s.all(from).await;
        let review = s.step(&item, "design-review").await;
        assert_eq!(
            review["metadata"]["answer"],
            json!(as_proposed_line("at the review", &recorded, &design)),
            "{design8}"
        );
        assert_eq!(review["metadata"]["verdict"], "approved");
        assert!(review["metadata"].get("answered_otherwise").is_none());
        let md = s.job(&item).await["metadata"].clone();
        assert!(md.get(block::WAITING_ON).is_none(), "{md}");
        assert_eq!(s.step(&item, "build").await["status"], "ready");
    }
}

/// A DESIGN THAT ASKED NO ONE has no review to fire the first rule, and
/// its publish completes an item's open design-review as it always did.
#[tokio::test(flavor = "multi_thread")]
async fn a_design_that_asked_no_question_behaves_as_before() {
    let s = stack().await;
    let recorded = design("d3671edb");
    let (item, design) = s.asked("backlog-item", &recorded).await;
    assert_eq!(s.step(&design, "review").await["status"], "pending");
    let from = s.recorded();
    s.fold(&design).await;
    s.all(from).await;
    let review = s.step(&item, "design-review").await;
    assert_eq!(
        review["metadata"]["answer"],
        json!(as_proposed_line(
            "and the design published",
            &recorded,
            &design
        ))
    );
    assert!(review["metadata"].get("answered_otherwise").is_none());
    assert!(
        s.job(&item).await["metadata"]
            .get(block::WAITING_ON)
            .is_none()
    );
}

/// AN UNREADABLE RESOLUTION HOLDS AND SAYS WHY. The review door refuses
/// an uncovered question and one answered twice; it admits an answer to a
/// question nobody asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_resolution_nobody_can_read_holds_the_build_and_says_why() {
    let s = stack().await;
    let recorded = design("31b3fb6e");
    let (item, design) = s.asked("backlog-item", &recorded).await;
    let from = s.recorded();
    let mut stray = recorded.clone();
    stray["resolutions"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "anchor": "Q9", "decision": "No." }));
    s.answer(&design, &stray).await;
    s.all(from).await;
    let review = s.step(&item, "design-review").await;
    let answer = review["metadata"]["answer"].as_str().expect("an answer");
    assert!(answer.contains("name no question asked"), "{answer}");
    assert_eq!(review["metadata"]["answered_otherwise"]["unreadable"], 1);
    let md = s.job(&item).await["metadata"].clone();
    assert_eq!(block::waits_on_step(&md), Some("fold"), "{md}");
}

/// AN ITEM THAT ALREADY WAITS ON SOMETHING ELSE holds one block, and that
/// one is not replaced: the design-review stays open, both packets say
/// why, and the design's publish completes it, answered otherwise, with
/// the fold done.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_already_blocked_keeps_its_block_and_its_review_waits_for_the_publish() {
    let s = stack().await;
    let recorded = design("83cd9401");
    let (item, design) = s.asked("backlog-item", &recorded).await;
    let other = s.file("backlog-item", "another", json!({})).await;
    let theirs = block::block_patch(&other, None, "sequenced", "agent-a", "t0");
    s.send(
        reqwest::Method::PATCH,
        &format!("/api/jobs/{item}/metadata"),
        theirs.clone(),
    )
    .await;
    let from = s.recorded();
    s.answer(&design, &recorded).await;
    let at = s.all(from).await;
    assert_eq!(s.step(&item, "design-review").await["status"], "ready");
    assert_eq!(s.step(&item, "build").await["status"], "pending");
    for (on, key, counterpart) in [(&item, "car", &design), (&design, "packet", &item)] {
        let note = s.job(on).await["metadata"]["obligation_noop"].clone();
        assert_eq!(note[key], json!(counterpart), "{note}");
        assert!(
            note["why"].as_str().is_some_and(|w| w.contains(&other[..8])
                && w.contains("answered otherwise")
                && w.contains("publishes")),
            "{note}"
        );
    }
    s.fold(&design).await;
    s.all(at).await;
    let review = s.step(&item, "design-review").await;
    assert_eq!(review["status"], "completed", "{review}");
    assert!(
        review["metadata"]["answer"]
            .as_str()
            .is_some_and(|a| a.contains(words(&recorded)))
    );
    let md = s.job(&item).await["metadata"].clone();
    for (key, value) in theirs.as_object().unwrap() {
        assert_eq!(&md[key], value, "their block stands: {md}");
    }
}

/// A block on this design's own `review` is over at this very event, and
/// the wake that ends it is a sibling delivery: in either order the item
/// ends up waiting on the fold.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_on_the_designs_review_becomes_one_on_its_fold() {
    for rules in [[DECIDED, WAKES[1]], [WAKES[1], DECIDED]] {
        let s = stack().await;
        let recorded = design("83cd9401");
        let (item, design) = s.asked("backlog-item", &recorded).await;
        s.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{item}/metadata"),
            block::block_patch(&design, Some("review"), "wait for the answer", "a", "t0"),
        )
        .await;
        let from = s.recorded();
        s.answer(&design, &recorded).await;
        s.deliver(from, &rules).await.expect("applies");
        let md = s.job(&item).await["metadata"].clone();
        assert_eq!(block::waits_on_step(&md), Some("fold"), "{rules:?}: {md}");
    }
}

/// A block already naming the fold (the hand block of 2026-11-30) is kept
/// as its writer wrote it, and a block on the whole design is not narrowed.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_that_already_outlasts_the_fold_is_kept_as_written() {
    for step in [Some("fold"), None] {
        let s = stack().await;
        let recorded = design("83cd9401");
        let (item, design) = s.asked("backlog-item", &recorded).await;
        let theirs = block::block_patch(&design, step, "by hand", "claude-b@algedonic.dev", "t0");
        s.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{item}/metadata"),
            theirs.clone(),
        )
        .await;
        let from = s.recorded();
        s.answer(&design, &recorded).await;
        s.all(from).await;
        assert_eq!(s.step(&item, "design-review").await["status"], "completed");
        let md = s.job(&item).await["metadata"].clone();
        for (key, value) in theirs.as_object().unwrap() {
            assert_eq!(&md[key], value, "{step:?}: {md}");
        }
    }
}

/// THE FOLD DONE FIRST leaves nothing to wait for, whether it was done
/// before the delivery or while the block was being written, after the
/// wake that would have ended it.
#[tokio::test(flavor = "multi_thread")]
async fn a_fold_already_done_leaves_no_wait_behind() {
    for during in [false, true] {
        let s = stack().await;
        let recorded = design("83cd9401");
        let (item, design) = s.asked("backlog-item", &recorded).await;
        let from = s.recorded();
        s.answer(&design, &recorded).await;
        let mut fold = s.stored(&design, "fold").await;
        if during {
            *s.after_block.lock().unwrap() = Some(fold.id);
        } else {
            fold.status = boss_core::job::StepStatus::Completed;
            s.jobs.update_step(&fold).await.unwrap();
        }
        s.deliver(from, &[DECIDED]).await.expect("applies");
        assert!(
            s.after_block.lock().unwrap().is_none(),
            "the race was run: {during}"
        );
        let review = s.step(&item, "design-review").await;
        assert_eq!(review["status"], "completed", "during: {during}");
        assert!(review["metadata"].get("answered_otherwise").is_some());
        let md = s.job(&item).await["metadata"].clone();
        assert_eq!(block::waits_on(&md), None, "during: {during}: {md}");
    }
}

/// A REDELIVERY of the same completion writes nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn a_redelivered_decision_writes_nothing_more() {
    let s = stack().await;
    let recorded = design("83cd9401");
    let (_item, design) = s.asked("backlog-item", &recorded).await;
    let from = s.recorded();
    s.answer(&design, &recorded).await;
    s.all(from).await;
    let before = s.recorded();
    s.deliver(from, &[DECIDED]).await.expect("applies");
    assert_eq!(s.recorded(), before);
}

/// A RULE THAT JUDGES AND CANNOT HOLD is refused as authoring, never run
/// as an approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_judges_an_answer_names_what_it_waits_for_and_writes() {
    use boss_dispatcher::rules::expr::Value as Arg;
    let s = stack().await;
    let recorded = design("83cd9401");
    let (item, design) = s.asked("backlog-item", &recorded).await;
    s.answer(&design, &recorded).await;
    let arg = |k: &str, v: &str| (k.to_string(), Arg::String(v.to_string()));
    let whole = [
        arg("judged_step", "review"),
        arg("held_until", "fold"),
        arg(
            "otherwise_metadata",
            r#"{"verdict": "approved", "answer": "{otherwise}"}"#,
        ),
    ];
    let bad = [
        vec![whole[0].clone()],
        vec![whole[0].clone(), whole[1].clone()],
        vec![whole[0].clone(), whole[2].clone()],
        vec![
            whole[0].clone(),
            whole[1].clone(),
            arg("otherwise_metadata", "not json"),
        ],
        vec![whole[1].clone(), whole[2].clone()],
    ];
    for judged in bad {
        let mut args = vec![
            arg("link", "answers"),
            arg("steps", "design-review"),
            arg(
                "done_metadata",
                r#"{"verdict": "approved", "answer": "as it proposes"}"#,
            ),
        ];
        args.extend(judged.clone());
        let refused = JobsCompleteLinkedStep::with_client(
            api_client(),
            s.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        )
        .invoke(
            &args,
            &InvocationContext {
                event_timestamp: None,
                rule_name: "a-rule".into(),
                triggering_event_id: "evt-1".into(),
                triggering_topic: "step.done.review-design".into(),
                event_payload: json!({ "job_id": design, "step_id": "s" }),
            },
        )
        .await;
        assert!(
            matches!(refused, Err(HandlerError::Permanent(_))),
            "{judged:?}: {refused:?}"
        );
        assert_eq!(s.step(&item, "design-review").await["status"], "ready");
    }
}
