//! A design that replaces a recorded answer asks for the new one, of
//! someone with the authority of whoever gave the old one (backlog
//! d47d28d0) — driven through the jobs API's own router over the
//! in-memory store, with the design-doc row the bundle ships.

use std::sync::Arc;

use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_jobs::JobsRepository;
use boss_policy_client::{FakePolicyClient, PolicyClient};
use serde_json::{Value, json};

use super::*;

fn bundled() -> boss_jobs::registry::WorkflowSpec {
    boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "design-doc")
        .expect("the bundle carries design-doc")
}

fn signed_as(id: &str) -> Option<crate::identity::Caller> {
    Some(crate::identity::Caller {
        id: id.into(),
        source: crate::identity::Source::Env,
    })
}

fn q(anchor: &str) -> Value {
    json!({ "anchor": anchor, "title": format!("{anchor}?"), "proposal": "Operations." })
}

struct Desk {
    base: String,
    jobs: Arc<boss_jobs::InMemoryJobs>,
}

impl Desk {
    /// The API with one registered agent, `agent-claude`. `emp-*` ids are
    /// in no agents row, which is what a person is.
    async fn open() -> Self {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
        let publisher = boss_core::publisher::DomainPublisher::new(bus_dyn, "jobs");
        // The SHIPPED platform grants, so what an agent may answer here is
        // what one may answer in production.
        let policy: Arc<dyn PolicyClient> =
            Arc::new(FakePolicyClient::builder().with_default_rules().build());
        let agents = Arc::new(
            boss_jobs::agents::InMemoryAgents::new()
                .with_agent("agent-claude", ["claude@algedonic.dev"]),
        );
        let state = boss_jobs::http::JobsApiState {
            agents: Some(agents.clone()),
            ..boss_jobs::http::JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                policy,
                Arc::new(boss_clock_client::WallClockClient),
            )
        };
        let registry = boss_jobs::agents::http::router(boss_jobs::agents::http::AgentsApiState {
            registry: agents,
            classes: None,
            departments: None,
            pools: None,
            stations: None,
        });
        let app = boss_jobs::http::router(state).merge(registry);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base: format!("http://{addr}"),
            jobs,
        }
    }

    fn wire(&self, id: &str) -> Wire {
        Wire::at(self.base.clone(), signed_as(id)).unwrap()
    }

    /// A design whose review asks `questions`, materialized from the row:
    /// answered by `by` when one is given, else open at its review.
    async fn design(&self, questions: Value, by: Option<&str>) -> Job {
        let spec = bundled();
        let mut job = Job::new(
            "design-doc",
            Subject::new("custom", "boss-platform"),
            "A design",
            "emp-david",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = json!({ "title": "A design", "markdown": "Prose.",
            "questions": questions, "no_open_questions": "false" });
        self.jobs.create_job(&job).await.unwrap();
        let mut steps = boss_jobs::registry::materialize_steps(
            &spec,
            &job.subject,
            job.id,
            &job.metadata,
            boss_core::job::StepId::new,
        );
        steps[0].status = StepStatus::Completed;
        boss_jobs::registry::reevaluate(&spec, &mut steps, &job.subject, &job.metadata);
        let review = review_of(&mut steps);
        assert_eq!(review.status, StepStatus::Ready);
        if let Some(by) = by {
            let answers: Vec<Value> = questions
                .as_array()
                .unwrap()
                .iter()
                .map(|q| json!({ "anchor": q["anchor"], "decision": q["proposal"] }))
                .collect();
            review.metadata["resolutions"] = json!(answers);
            review.status = StepStatus::Completed;
            review.completed_by = Some(by.parse().unwrap());
            review.completed_at = Some("2026-12-10T03:43:15Z".parse().unwrap());
        }
        for step in &steps {
            self.jobs.add_step(step).await.unwrap();
        }
        job
    }

    async fn review(&self, job: &Job) -> Step {
        let mut steps = self.jobs.list_steps(&job.id).await.unwrap();
        review_of(&mut steps).clone()
    }
}

fn review_of(steps: &mut [Step]) -> &mut Step {
    steps
        .iter_mut()
        .find(|s| s.spec_slug.as_deref() == Some("review"))
        .unwrap()
}

async fn filed(replaces: Vec<String>, questions: Vec<String>, no_questions: bool) -> String {
    let err = super::super::run(
        "Incidents stand at operations".into(),
        "This replaces q2.".into(),
        None,
        questions,
        no_questions,
        None,
        None,
        vec![],
        vec![],
        replaces,
    )
    .await
    .expect_err("refused before anything is filed");
    format!("{err:#}")
}

/// THE FINISH LINE'S REFUSAL: a design that replaces a recorded answer
/// and asks nothing is not filed.
#[tokio::test]
async fn a_design_that_replaces_an_answer_cannot_be_filed_without_asking_for_the_new_one() {
    let r = vec!["Q1|4c92860f-b0dd-4bac-8306-d002ed3d1d8a|q2".to_string()];
    let said = filed(r.clone(), vec![], true).await;
    for phrase in ["--no-questions", "--replaces", "--question"] {
        assert!(said.contains(phrase), "{phrase}: {said}");
    }
    // Neither the flag nor a question: the same refusal, not the general
    // one, which offers --no-questions as a way out.
    assert_eq!(filed(r, vec![], false).await, said);
}

#[tokio::test]
async fn the_refusal_an_author_reads_says_to_declare_a_replacement() {
    let said = filed(vec![], vec![], false).await;
    assert!(said.contains(DECLARE_IT), "{said}");
}

#[test]
fn a_replacement_names_its_question_its_design_and_its_anchor() {
    assert_eq!(
        parse(" Q1 | 4c92860f | q2-sweep ").unwrap(),
        Given {
            question: "Q1".into(),
            design: "4c92860f".into(),
            anchor: "q2-sweep".into()
        }
    );
    for raw in [
        "",
        "Q1",
        "Q1|4c92860f",
        "Q1||q2",
        "|4c92860f|q2",
        "Q1|4c92860f| ",
    ] {
        let err = parse(raw).unwrap_err().to_string();
        assert!(err.contains("question|design|anchor"), "{raw:?}: {err}");
    }
}

/// The receipt is copied off the replaced review; a question nobody has
/// answered is refused, naming what that review does hold.
#[tokio::test]
async fn only_an_answer_that_is_on_the_record_is_replaced() {
    let desk = Desk::open().await;
    let wire = desk.wire("agent-claude");
    let old = desk
        .design(json!([q("q1"), q("q2")]), Some("emp-david"))
        .await;
    let raw = |anchor: &str| vec![format!("Q1|{}|{anchor}", old.id)];
    let (questions, person) = read(&wire, &raw("q2"), &[q("Q1"), q("Q2")]).await.unwrap();
    assert_eq!(person.as_deref(), Some("emp-david"));
    let replaced = &questions[0][KEY][0];
    assert_eq!(replaced["design"], json!(old.id.to_string()));
    assert_eq!(replaced["anchor"], "q2");
    assert_eq!(replaced["answered_by"], "emp-david");
    assert!(
        replaced["answered_at"]
            .as_str()
            .is_some_and(|at| at.starts_with("2026-12-10T03:43:15")),
        "{replaced}"
    );
    // The person answering reads what they replace: the review page draws
    // the proposal, and the key is for machines.
    let proposal = questions[0]["proposal"].as_str().unwrap();
    assert!(proposal.starts_with("Operations."), "{proposal}");
    assert!(
        proposal.contains("emp-david") && proposal.contains(&format!("/ux/jobs/{}", old.id)),
        "{proposal}"
    );
    assert_eq!(questions[1], q("Q2"), "an unnamed question is untouched");

    // No such question there.
    let err = read(&wire, &raw("q9"), &[q("Q1")]).await.unwrap_err();
    let said = format!("{err:#}");
    assert!(said.contains("q9") && said.contains("q1, q2"), "{said}");
    // A question of THIS design that does not exist.
    let err = read(&wire, &[format!("Q7|{}|q2", old.id)], &[q("Q1")])
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("asks no question Q7"),
        "{err:#}"
    );
    // A review still open has recorded nothing to replace.
    let open = desk.design(json!([q("q1")]), None).await;
    let err = read(&wire, &[format!("Q1|{}|q1", open.id)], &[q("Q1")])
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("no recorded answer"), "{err:#}");
}

#[test]
fn an_answer_nobody_is_recorded_as_giving_is_refused() {
    let mut design = json!({ "id": "4c92860f-b0dd-4bac-8306-d002ed3d1d8a", "steps": [{
        "kind": "review-design", "status": "completed", "completed_by": "emp-david",
        "completed_at": "2026-12-10T03:43:15Z",
        "metadata": { "resolutions": [
            { "anchor": "q1", "decision": " " }, { "anchor": "q2", "decision": "Repair." }] } }] });
    assert!(recorded_answer(&design, "q2").is_ok());
    assert!(
        recorded_answer(&design, "q1").is_err(),
        "a blank decision is no answer"
    );
    design["steps"][0]["completed_by"] = Value::Null;
    let err = recorded_answer(&design, "q2").unwrap_err();
    assert!(err.contains("who"), "{err}");
}

/// WHOSE ANSWER IT IS NOW. A person's answer is replaced by that person's;
/// an agent's, or an agent's under its alias, asks nobody by name; two
/// people cannot both hold one review.
#[tokio::test]
async fn the_person_who_gave_the_old_answer_is_the_one_asked() {
    let desk = Desk::open().await;
    let wire = desk.wire("agent-claude");
    let one = json!([q("q1")]);
    let by_david = desk.design(one.clone(), Some("emp-david")).await;
    let by_ann = desk.design(one.clone(), Some("emp-ann")).await;
    let by_agent = desk.design(one.clone(), Some("agent-claude")).await;
    let by_alias = desk.design(one, Some("claude@algedonic.dev")).await;
    let raw =
        |jobs: &[&Job]| -> Vec<String> { jobs.iter().map(|j| format!("Q1|{}|q1", j.id)).collect() };
    let asks = [q("Q1")];
    for agents in [&by_agent, &by_alias] {
        let (_, person) = read(&wire, &raw(&[agents]), &asks).await.unwrap();
        assert_eq!(person, None);
    }
    let (questions, person) = read(&wire, &raw(&[&by_agent, &by_david]), &asks)
        .await
        .unwrap();
    assert_eq!(person.as_deref(), Some("emp-david"), "the person outranks");
    assert_eq!(questions[0][KEY].as_array().unwrap().len(), 2);
    let err = read(&wire, &raw(&[&by_david, &by_ann]), &asks)
        .await
        .unwrap_err();
    let said = format!("{err:#}");
    assert!(
        said.contains("emp-david") && said.contains("emp-ann"),
        "{said}"
    );
}

/// AND NO AGENT ANSWERS FOR THEM. The new review opens in the person's
/// queue; the server refuses an agent writing the answer and completing
/// the step, and takes both from the person.
#[tokio::test]
async fn an_agent_cannot_answer_a_review_that_replaces_a_persons_answer() {
    let desk = Desk::open().await;
    let agent = desk.wire("agent-claude");
    let old = desk.design(json!([q("q1")]), Some("emp-david")).await;
    let new = desk.design(json!([q("Q1")]), None).await;
    let (questions, person) = read(&agent, &[format!("Q1|{}|q1", old.id)], &[q("Q1")])
        .await
        .unwrap();
    let review = desk.review(&new).await;
    let body = json!({ "metadata": {
        "title": "A design", "markdown": "Prose.", "questions": questions } });
    let (job, step) = (new.id.to_string(), review.id.to_string());
    let mirror = super::super::review_mirror_write(&job, &step, &body, "", &[]);
    open_review(&agent, &job, mirror, person.as_deref())
        .await
        .unwrap();

    let held = desk.review(&new).await;
    assert_eq!(held.assignee_id.as_deref(), Some("emp-david"));
    assert_eq!(held.metadata["questions"][0][KEY][0]["anchor"], "q1");

    let answer = json!({ "resolutions": [{ "anchor": "Q1", "decision": "Operations." }] });
    let merge = format!("/api/jobs/{job}/steps/{step}/metadata");
    let put = format!("/api/jobs/{job}/steps/{step}");
    let done = json!({ "status": "completed" });
    for (method, path, body) in [
        (reqwest::Method::PATCH, &merge, &answer),
        (reqwest::Method::PUT, &put, &done),
        (reqwest::Method::PUT, &put, &json!({ "assignee_id": null })),
    ] {
        let (status, said) = agent
            .call_answering(method.clone(), path, Some(body.clone()))
            .await
            .unwrap();
        assert_eq!(
            status,
            reqwest::StatusCode::FORBIDDEN,
            "{method} {path} {body}: {}",
            String::from_utf8_lossy(&said)
        );
    }
    assert_eq!(desk.review(&new).await.status, StepStatus::Ready);

    let person = desk.wire("emp-david");
    for (method, path, body) in [
        (reqwest::Method::PATCH, &merge, &answer),
        (reqwest::Method::PUT, &put, &done),
    ] {
        person.call(method, path, Some(body.clone())).await.unwrap();
    }
    assert_eq!(desk.review(&new).await.status, StepStatus::Completed);
}

/// The control, and the gap the nomination closes: a review that replaces
/// nobody's answer is nominated to nobody, and an agent holding
/// platform-admin answers it.
#[tokio::test]
async fn a_review_that_replaces_no_persons_answer_is_asked_of_no_one_by_name() {
    let desk = Desk::open().await;
    let agent = desk.wire("agent-claude");
    let new = desk.design(json!([q("Q1")]), None).await;
    let review = desk.review(&new).await;
    let body = json!({ "metadata": { "title": "A design", "markdown": "Prose.",
        "questions": [q("Q1")] } });
    let (job, step) = (new.id.to_string(), review.id.to_string());
    let mirror = super::super::review_mirror_write(&job, &step, &body, "", &[]);
    open_review(&agent, &job, mirror, None).await.unwrap();
    assert_eq!(desk.review(&new).await.assignee_id, None);
    let path = format!("/api/jobs/{job}/steps/{step}");
    for (method, path, body) in [
        (
            reqwest::Method::PATCH,
            format!("{path}/metadata"),
            json!({ "resolutions": [{ "anchor": "Q1", "decision": "Operations." }] }),
        ),
        (
            reqwest::Method::PUT,
            path.clone(),
            json!({ "status": "completed" }),
        ),
    ] {
        agent.call(method, &path, Some(body)).await.unwrap();
    }
    assert_eq!(desk.review(&new).await.status, StepStatus::Completed);
}
