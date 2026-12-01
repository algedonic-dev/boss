//! `infra/platform/workflows/car-qualification.toml` keeps its decided
//! shape (design 4943a537 D1, David 2026-11-30). One pin file per kind
//! file (see `platform_bundle.rs`), so a new protocol touches no shared
//! line.

use boss_core::job::{Job, JobId, Priority, StepId, Subject};
use boss_jobs::registry::{StepSpec, WorkflowSpec, materialize_steps, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_claim::reviews_its_own_build;

fn bundled() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "car-qualification")
        .expect("car-qualification ships in the platform bundle")
}

fn step<'a>(w: &'a WorkflowSpec, title: &str) -> &'a StepSpec {
    w.steps
        .iter()
        .find(|s| s.title == title)
        .unwrap_or_else(|| panic!("a `{title}` step"))
}

/// The one working step is handed out as a reviewer's, so the claim door
/// refuses the builder by the packet's `built_by`
/// (`station_claim::reviews_its_own_build`), and it is claimed by the two
/// model classes that claim a landed review.
#[test]
fn the_qualification_is_a_reviewer_step_of_either_model_class() {
    let wf = bundled();
    let qualify = step(&wf, "qualify");
    assert_eq!(qualify.ready_when, "steps.filed.done");
    assert_eq!(qualify.executor.as_deref(), Some("model:opus|sol"));
    assert_eq!(
        qualify.agent.as_ref().map(|a| a.profile.as_str()),
        Some("reviewer")
    );
    let landed = load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "ship-a-change")
        .map(|w| step(&w, "landed-review").clone())
        .expect("ship-a-change ships");
    assert_eq!(
        qualify.agent, landed.agent,
        "the same bill as a landed review"
    );
    assert_eq!(qualify.executor, landed.executor);
    let field = |name: &str| {
        qualify
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("qualify has no `{name}` field"))
    };
    assert!(field("outcome").required);
    assert!(field("findings").required);
    assert!(!field("evidence").required);
}

/// One terminal per outcome, and none titled as a car's own step: a
/// reader that matched `proven` by its slug alone must not find one here.
#[test]
fn each_outcome_ends_the_packet_and_none_is_titled_proven() {
    let wf = bundled();
    for (title, outcome) in [
        ("proof-recorded", "proven"),
        ("not-proven-yet", "not-yet"),
        ("qualification-refused", "refused"),
    ] {
        let end = step(&wf, title);
        assert_eq!(end.kind, "outcome");
        assert_eq!(
            end.ready_when,
            format!("steps.qualify.done AND steps.qualify.metadata.outcome = \"{outcome}\"")
        );
        assert_eq!(
            end.terminal.as_ref().map(|t| t.outcome.as_str()),
            Some(outcome)
        );
    }
    assert!(wf.steps.iter().all(|s| s.title != "proven"));
    assert_eq!(wf.steps.len(), 5);
}

/// One open packet per car is the server's fence, and the packet cannot
/// be admitted without the four facts `boss prove` reads off it.
#[test]
fn one_packet_stands_open_per_car_and_names_what_it_qualifies() {
    let wf = bundled();
    assert!(boss_jobs::open_subject::declared(&wf.metadata));
    assert_eq!(
        wf.metadata_schema["required"],
        serde_json::json!(["car", "built_by", "merge_ref", "commit"])
    );
}

/// NEITHER HELD ROW NOR PROBE DOOR MOVED WITH IT: `proven` on
/// ship-a-change is the probe shed's, names no agent, and takes no
/// contract from this kind; and this kind is held by nothing.
#[test]
fn the_cars_own_proof_is_still_the_sheds() {
    let car = load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "ship-a-change")
        .expect("ship-a-change ships");
    let proven = step(&car, "proven");
    assert_eq!(proven.executor.as_deref(), Some("equipment:probe-shed"));
    assert!(proven.agent.is_none());
    assert!(
        !boss_testing::repo_root()
            .join("infra/platform/workflow-holds/car-qualification.toml")
            .exists()
    );
}

/// The claim door's own refusal reaches the packet this row materialises:
/// the builder is refused `qualify` in the spelling the packet records,
/// another agent is not, and no other step asks.
#[test]
fn the_claim_door_refuses_the_builder_its_own_qualification() {
    let wf = bundled();
    let subject = Subject::new("custom", "77fb2bb2-0000-4000-8000-00000000000c");
    let metadata = serde_json::json!({ "built_by": "agent-builder" });
    let mut job = Job::new(
        "car-qualification",
        subject.clone(),
        "Qualify a car",
        "emp-owner",
        Priority::Standard,
        chrono::NaiveDate::from_ymd_opt(2026, 11, 30).expect("a date"),
    );
    job.metadata = metadata.clone();
    let steps = materialize_steps(&wf, &subject, JobId::new(), &metadata, StepId::new);
    let mut asked = 0;
    for (spec, step) in wf.steps.iter().zip(&steps) {
        let refused = reviews_its_own_build(&job, step, |id| id == "agent-builder");
        let admitted = reviews_its_own_build(&job, step, |id| id == "agent-other");
        assert_eq!(admitted, None, "{}", spec.title);
        if spec.title == "qualify" {
            asked += 1;
            assert_eq!(refused, Some("agent-builder"));
        } else {
            assert_eq!(refused, None, "{}", spec.title);
        }
    }
    assert_eq!(asked, 1);
}

/// THE REAL DOOR OVER THE REAL ROW (backlog d5676e2d): an unheld packet
/// ends through the terminal its outcome names, by the write the rule and
/// `--qualify` both send; a claim that commits between that write's read
/// and its row keeps the packet, with nothing written on it.
#[tokio::test]
async fn an_unheld_packet_ends_at_its_terminal_and_a_claim_that_lands_first_keeps_it() {
    use axum::body::Body;
    use axum::http::Request;
    use boss_core::job::StepStatus;
    use boss_jobs::JobsRepository;
    use boss_jobs::car_qualification::{Ending, answer, ending, unheld};
    use boss_policy_client::{AccessTier, Action, FakePolicyClient, Resource, Scope, User};
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;

    let wf = bundled();
    for (outcome, terminal, claimed) in [
        ("refused", "qualification-refused", false),
        ("not-yet", "not-proven-yet", false),
        ("refused", "qualification-refused", true),
    ] {
        let jobs = Arc::new(boss_jobs::InMemoryJobs::new());
        let bus = boss_testing::RecordingEventBus::new();
        let policy = FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build();
        let registry = boss_jobs::registry::InMemoryWorkflows::for_fixture();
        let mut row = wf.clone();
        row.version = 1;
        row.status = boss_jobs::registry::WorkflowStatus::Active;
        registry.seed(row.clone()).expect("the row seeds");
        let mut state = boss_jobs::http::JobsApiState::minimal(
            jobs.clone(),
            bus.clone(),
            boss_core::publisher::DomainPublisher::new(
                bus as Arc<dyn boss_core::port::EventBus>,
                "jobs",
            ),
            Arc::new(policy),
            Arc::new(boss_clock_client::WallClockClient),
        );
        state.kind_registry = Some(Arc::new(registry));
        let app = boss_jobs::http::router(state);

        let subject = Subject::new("custom", "77fb2bb2-0000-4000-8000-00000000000c");
        let mut job = Job::new(
            "car-qualification",
            subject.clone(),
            "Qualify a car",
            "emp-owner",
            Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date"),
        );
        job.workflow_version = 1;
        job.metadata = serde_json::json!({ "car": subject.id, "built_by": "agent-builder" });
        jobs.create_job(&job).await.expect("the packet files");
        let mut qualify = None;
        for mut step in materialize_steps(&row, &subject, job.id, &job.metadata, StepId::new) {
            match step.spec_slug.as_deref() {
                Some("filed") => step.status = StepStatus::Completed,
                Some("qualify") => {
                    step.status = StepStatus::Ready;
                    qualify = Some(step.id);
                }
                _ => {}
            }
            jobs.add_step(&step).await.expect("the step files");
        }
        let qualify = qualify.expect("a `qualify` step");
        let before = jobs.get_step(&qualify).await.expect("a read").expect("it");
        let packet = serde_json::json!({ "steps": [serde_json::to_value(&before).expect("json")] });
        let request = ending(
            unheld(&packet).expect("nobody holds it"),
            outcome,
            "the car left the set",
            uuid::Uuid::from_u128(1),
        );
        if claimed {
            jobs.change_before_next_judged_write(&qualify, |row| {
                row.status = StepStatus::Active;
                row.assignee_id = Some("agent-other".into());
            });
        }
        let user = User {
            id: "automation:rule:a-qualification-ends-when-its-car-leaves-the-set".into(),
            role: "platform-admin".into(),
            access_tier: AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        };
        let said = app
            .oneshot(
                Request::post(format!("/api/jobs/{}/steps/{qualify}/complete-if", job.id))
                    .header("content-type", "application/json")
                    .header("x-boss-user", serde_json::to_string(&user).expect("json"))
                    .body(Body::from(request.to_string()))
                    .expect("a request"),
            )
            .await
            .expect("an answer");
        let status = said.status().as_u16();
        let bytes = said.into_body().collect().await.expect("a body").to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        let want = if claimed {
            Ending::Taken
        } else {
            Ending::Ended
        };
        assert_eq!(answer(status, &body), Some(want), "{status} {body}");
        let after = jobs.get_step(&qualify).await.expect("a read").expect("it");
        if claimed {
            assert_eq!(after.status, StepStatus::Active);
            assert_eq!(after.assignee_id.as_deref(), Some("agent-other"));
            assert_eq!(after.metadata, before.metadata);
            continue;
        }
        assert_eq!(after.status, StepStatus::Completed);
        assert_eq!(after.metadata["outcome"], outcome);
        for step in jobs.list_steps(&job.id).await.expect("the steps") {
            let slug = step.spec_slug.as_deref().unwrap_or_default();
            if step.kind == "outcome" {
                assert_eq!(step.status == StepStatus::Ready, slug == terminal, "{slug}");
            }
        }
    }
}
