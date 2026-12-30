//! `infra/platform/workflows/change-a-privilege.toml`, driven
//! through the real router (design 71f1113a, David 2026-11-30; backlog
//! dfe749f9, car 1).
//!
//! What must hold: a packet
//! with no reason or with two changes is not admitted; the filer cannot
//! sign and an agent cannot sign; the signer reads who gains what; and an
//! approved packet stands open at `apply`, never reading as made.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Assurance, JobId, JobStatus, Step, StepStatus};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::filer_never_signs;
use boss_jobs::http::{FixtureGatewayVerifier, JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{WorkflowRegistry, WorkflowSpec};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::workflow_lint::validate_workflow;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobFilter, JobsRepository};
use boss_policy_client::privilege_change::{self, After, Before, Change, Effect, KIND, Op};
use boss_policy_client::{
    Action, FakePolicyClient, PolicyClient, PolicyRule, Resource, Scope, UserOverride,
};
use boss_testing::RecordingEventBus;
use boss_testing::passkey::{PRESENCE_HEADER, TEST_GATEWAY_KEY, passkey_ticket};
use serde_json::{Value, json};
use tower::ServiceExt;

const DAVID: &str = "emp-david";
const SECOND: &str = "emp-second";
const AGENT: &str = "agent-claude";
const WHY: &str = "A recorded car probe reads the active pool rows, never their history";

struct Roster;

#[async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(match role {
            "platform-admin" => vec![DAVID.into(), SECOND.into()],
            _ => Vec::new(),
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok([DAVID, SECOND].contains(&id))
    }
}

fn shipped() -> WorkflowSpec {
    let file = Path::new(boss_jobs::registry::platform_bundle_path()).join(format!("{KIND}.toml"));
    let mut rows = load_workflows(file).expect("the shipped row parses");
    assert_eq!(rows.len(), 1);
    rows.pop().unwrap()
}

/// Every caller here carries `platform-admin`, as the registered agents
/// do live: the role alone must not be what keeps anyone from signing.
fn app() -> (Router, Arc<InMemoryJobs>) {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(shipped()).expect("the shipped row seeds");
    let jobs = Arc::new(InMemoryJobs::new());
    let admin = "platform-admin";
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(admin, Action::Create, Resource::job(), Scope::All)
            .allow(admin, Action::Read, Resource::job(), Scope::All)
            .allow(admin, Action::Update, Resource::job(), Scope::All)
            .allow(admin, Action::Update, Resource::step(), Scope::All)
            .allow(
                admin,
                Action::SignOff,
                Resource::new("step-signoff:platform-admin"),
                Scope::All,
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(Roster)),
        gateway_verifier: Some(Arc::new(FixtureGatewayVerifier::new(
            TEST_GATEWAY_KEY.to_vec(),
        ))),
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

async fn send(
    app: &Router,
    who: &str,
    method: &str,
    uri: &str,
    ticket: Option<&str>,
    body: &Value,
) -> (StatusCode, String) {
    let user = json!({
        "id": who, "role": "platform-admin", "access_tier": "operator",
        "territory_account_ids": [], "direct_report_ids": [], "department": null,
    });
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", user.to_string());
    if let Some(ticket) = ticket {
        req = req.header(PRESENCE_HEADER, ticket);
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The first real packet's shape: the probe reader's one override.
fn an_override() -> Change {
    Change {
        op: Op::OverrideCreate,
        reason: WHY.into(),
        before: Before::Override {
            row: None,
            role: Some("audit-readonly".into()),
            role_rule: None,
            every_kind: None,
        },
        after: After::Override {
            row: Some(UserOverride {
                id: "probe-reader-reads-active-pools".into(),
                user_id: "automation:run-car-probe-reader".into(),
                resource: Resource::new("pool-active"),
                action: Action::Read,
                scope: Scope::All,
                reason: WHY.into(),
                expires_at: None,
            }),
        },
    }
}

fn a_rule() -> Change {
    let row = PolicyRule::new(
        "bookkeeper",
        Resource::new("asset"),
        Action::Update,
        Scope::All,
    );
    Change {
        op: Op::RuleRetire,
        reason: "Bookkeepers no longer edit assets".into(),
        before: Before::Rule {
            rule: Some(row.clone()),
            role_holders: vec!["emp-a".into()],
            role_holder_count: 1,
            every_kind: None,
        },
        after: After::Rule {
            rule: PolicyRule {
                active: false,
                ..row
            },
        },
    }
}

fn body(metadata: Value) -> Value {
    json!({
        "kind": KIND, "status": "open", "owner_id": DAVID, "priority": "standard",
        "tags": [], "title": "Change a privilege",
        "subject": { "subject_kind": "custom", "id": "a-privilege" },
        "metadata": metadata,
    })
}

async fn file(app: &Router, who: &str, change: &Change) -> String {
    let md = change.metadata().expect("one change");
    let (status, text) = send(app, who, "POST", "/api/jobs", None, &body(md)).await;
    assert!(status.is_success(), "{status}: {text}");
    let filed: Value = serde_json::from_str(&text).unwrap();
    filed["id"].as_str().expect("an id").to_string()
}

fn job_id(id: &str) -> JobId {
    JobId::from_uuid(id.parse().expect("a job id"))
}

async fn filed(jobs: &InMemoryJobs) -> i64 {
    let every = JobFilter::default();
    jobs.list_jobs(&every, 1, 0).await.unwrap().1
}

async fn step(jobs: &InMemoryJobs, job: &str, slug: &str) -> Step {
    jobs.list_steps(&job_id(job))
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.spec_slug.as_deref() == Some(slug))
        .unwrap_or_else(|| panic!("the packet has a `{slug}` step"))
}

/// The person's first two acts, as the packet page sends them: the
/// decision, then the stamp over the step as it then stands.
async fn stamp(
    app: &Router,
    jobs: &InMemoryJobs,
    job: &str,
    who: &str,
    decision: &str,
) -> [(StatusCode, String); 2] {
    let at = step(jobs, job, "authorise").await.id;
    let base = format!("/api/jobs/{job}/steps/{at}");
    let decided = send(
        app,
        who,
        "PATCH",
        &format!("{base}/metadata"),
        None,
        &json!({ "decision": decision }),
    )
    .await;
    let ticket = passkey_ticket(&step(jobs, job, "authorise").await, who);
    let signed = send(
        app,
        who,
        "POST",
        &format!("{base}/sign-offs"),
        Some(&ticket),
        &json!({ "role": "platform-admin" }),
    )
    .await;
    [decided, signed]
}

async fn complete(app: &Router, jobs: &InMemoryJobs, job: &str, who: &str) -> (StatusCode, String) {
    let at = step(jobs, job, "authorise").await.id;
    let uri = format!("/api/jobs/{job}/steps/{at}");
    let done = json!({ "status": "completed" });
    send(app, who, "PUT", &uri, None, &done).await
}

/// All three acts, the last the bare completion.
async fn decide(
    app: &Router,
    jobs: &InMemoryJobs,
    job: &str,
    who: &str,
    decision: &str,
) -> [(StatusCode, String); 3] {
    let [decided, signed] = stamp(app, jobs, job, who, decision).await;
    [decided, signed, complete(app, jobs, job, who).await]
}

#[test]
fn the_row_is_sound_and_the_converge_seeds_it() {
    let row = shipped();
    let errors = validate_workflow(&row, &StepRegistry::v1());
    assert!(errors.is_empty(), "{errors:?}");
    let bundle = load_workflows(boss_jobs::registry::platform_bundle_path()).unwrap();
    assert_eq!(
        bundle.iter().filter(|w| w.kind == KIND).count(),
        1,
        "the converge seeds it"
    );

    let authorise = row
        .steps
        .iter()
        .find(|s| s.title == privilege_change::SIGNED_STEP)
        .unwrap();
    assert_eq!(authorise.assurance_required, Some(Assurance::Presence));
    assert_eq!(authorise.sign_offs_required, ["platform-admin"]);
    assert_eq!(authorise.metadata_defaults["human_only"], true);
    assert!(filer_never_signs::declared(&authorise.metadata_defaults));
    // Everything a filing carries is on the step the passkey signs.
    for key in privilege_change::KEYS {
        assert_eq!(
            authorise.metadata_defaults[key],
            format!("{{metadata.{key}}}"),
            "`{key}`"
        );
        assert!(authorise.fields.iter().any(|f| f.name == key && f.required));
    }
    // The schema and the step name the same words the code does.
    for (field, words) in [
        ("op", Op::ALL.map(Op::as_str).join("|")),
        ("effect", Effect::ALL.map(Effect::as_str).join("|")),
    ] {
        let declared = authorise.fields.iter().find(|f| f.name == field).unwrap();
        assert_eq!(declared.field_type, words);
        let schema = &row.metadata_schema["properties"][field]["enum"];
        assert_eq!(json!(words.split('|').collect::<Vec<_>>()), *schema);
    }
}

#[tokio::test]
async fn the_signer_reads_who_gains_what_and_the_rows_agree() {
    let (app, jobs) = app();
    for (change, says) in [
        (
            an_override(),
            [
                "automation:run-car-probe-reader gains read on pool-active: every row",
                "This WIDENS access",
                WHY,
            ],
        ),
        (
            a_rule(),
            [
                "Role bookkeeper loses update on asset (today: every row)",
                "This NARROWS access",
                "1 hold this role today: `emp-a`",
            ],
        ),
    ] {
        let job = file(&app, AGENT, &change).await;
        let authorise = step(&jobs, &job, "authorise").await;
        assert_eq!(authorise.status, StepStatus::Ready);
        assert!(authorise.title.contains(says[0]), "{}", authorise.title);
        let words = authorise.metadata["context_md"].as_str().unwrap();
        for line in says {
            assert!(words.contains(line), "{line}\n{words}");
        }
        let (read, _) = privilege_change::from_signed(&authorise.metadata).unwrap();
        assert_eq!(read, change);
    }
}

#[tokio::test]
async fn a_packet_with_no_reason_is_not_admitted() {
    let (app, jobs) = app();
    for reason in [Value::Null, json!(""), json!("  \n")] {
        let mut md = an_override().metadata().unwrap();
        md["reason"] = reason.clone();
        let (status, text) = send(&app, AGENT, "POST", "/api/jobs", None, &body(md)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{reason}: {text}");
        assert!(text.contains("reason"), "{text}");
    }
    assert_eq!(filed(&jobs).await, 0);
}

#[tokio::test]
async fn two_changes_in_one_packet_are_not_admitted() {
    let (app, jobs) = app();
    let mut md = an_override().metadata().unwrap();
    md["after"] = json!([md["after"], a_rule().metadata().unwrap()["after"]]);
    let (status, text) = send(&app, AGENT, "POST", "/api/jobs", None, &body(md)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");
    assert!(text.contains("after"), "{text}");
    assert_eq!(filed(&jobs).await, 0);
}

/// A person who holds the role, has a passkey and filed the packet is
/// refused; another such person signs the same packet.
#[tokio::test]
async fn the_filer_cannot_sign_and_someone_else_can() {
    let (app, jobs) = app();
    let job = file(&app, DAVID, &an_override()).await;
    let [_, signed, completed] = decide(&app, &jobs, &job, DAVID, "approved").await;
    assert_eq!(signed.0, StatusCode::FORBIDDEN, "{}", signed.1);
    assert!(signed.1.contains("filer may not sign"), "{}", signed.1);
    assert!(!completed.0.is_success(), "{}", completed.1);
    let authorise = step(&jobs, &job, "authorise").await;
    assert!(authorise.sign_offs.is_empty());
    assert_eq!(authorise.status, StepStatus::Ready);

    // Nor may the filer take the rule off the step first.
    let (status, text) = send(
        &app,
        DAVID,
        "PATCH",
        &format!("/api/jobs/{job}/steps/{}/metadata", authorise.id),
        None,
        &json!({ filer_never_signs::KEY: null }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");

    let [_, signed, completed] = decide(&app, &jobs, &job, SECOND, "approved").await;
    assert_eq!(signed.0, StatusCode::OK, "{}", signed.1);
    assert!(completed.0.is_success(), "{}", completed.1);
}

/// The door is not the only guard. A live stamp by whoever the packet now
/// names as its filer carries no completion, however it got there.
#[tokio::test]
async fn a_filers_stamp_already_on_the_step_completes_nothing() {
    let (app, jobs) = app();
    let job = file(&app, AGENT, &an_override()).await;
    let [_, signed] = stamp(&app, &jobs, &job, DAVID, "approved").await;
    assert_eq!(signed.0, StatusCode::OK, "{}", signed.1);
    let mut packet = jobs.get_job(&job_id(&job)).await.unwrap().unwrap();
    packet.metadata["opened_by"] = json!(DAVID);
    jobs.update_job(&packet).await.unwrap();
    let (status, text) = complete(&app, &jobs, &job, DAVID).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert!(text.contains("filer may not sign"), "{text}");
    assert_eq!(
        step(&jobs, &job, "authorise").await.status,
        StepStatus::Ready
    );
}

/// An agent carries the role. It is refused without a passkey, and a
/// stamp under an agent's name completes nothing even with one.
#[tokio::test]
async fn an_agent_cannot_sign() {
    let (app, jobs) = app();
    let job = file(&app, "agent-codex", &an_override()).await;
    let at = step(&jobs, &job, "authorise").await.id;
    let (status, text) = send(
        &app,
        AGENT,
        "POST",
        &format!("/api/jobs/{job}/steps/{at}/sign-offs"),
        None,
        &json!({ "role": "platform-admin" }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{text}");

    let [decided, _, completed] = decide(&app, &jobs, &job, AGENT, "approved").await;
    assert_eq!(decided.0, StatusCode::FORBIDDEN, "{}", decided.1);
    assert!(!completed.0.is_success(), "{}", completed.1);
    assert_eq!(
        step(&jobs, &job, "authorise").await.status,
        StepStatus::Ready
    );
}

/// An approved packet is open, stands at `apply`, says what it waits
/// for, and no agent can fill the answer in or complete it bare.
#[tokio::test]
async fn an_approved_packet_waits_at_apply_and_never_reads_as_made() {
    let (app, jobs) = app();
    let job = file(&app, AGENT, &an_override()).await;
    let [_, signed, completed] = decide(&app, &jobs, &job, DAVID, "approved").await;
    assert_eq!(signed.0, StatusCode::OK, "{}", signed.1);
    assert!(completed.0.is_success(), "{}", completed.1);

    let apply = step(&jobs, &job, privilege_change::APPLY_STEP).await;
    assert_eq!(apply.status, StepStatus::Ready);
    assert_eq!(
        apply.metadata["written_by"],
        boss_policy_client::privilege_change::WRITER,
        "the policy service writes for the rule this step is reserved for"
    );
    let waits = apply.metadata["waits_for"].as_str().unwrap();
    assert!(waits.starts_with("APPROVED, NOT YET CONFIRMED."), "{waits}");
    // The write lands before its receipt, so an open step cannot say that
    // nothing changed (review 165ef0bf F1).
    assert!(waits.contains("may already have been made"), "{waits}");
    assert!(waits.contains("apply-a-signed-privilege-change"), "{waits}");
    for (terminal, stands) in [
        ("applied", StepStatus::Pending),
        ("refused", StepStatus::Pending),
        ("declined", StepStatus::Skipped),
    ] {
        assert_eq!(
            step(&jobs, &job, terminal).await.status,
            stands,
            "`{terminal}`"
        );
    }
    let packet = jobs.get_job(&job_id(&job)).await.unwrap().unwrap();
    assert_eq!(packet.status, JobStatus::Open);

    let base = format!("/api/jobs/{job}/steps/{}", apply.id);
    let answer = json!({
        "disposition": "applied", "door_status": 200, "door_body": "{}",
        "before_read": {}, "audit_row": "1",
    });
    let done = json!({ "status": "completed" });
    // Nobody types that a privilege changed: not an agent, and not the
    // person who signed it either.
    for who in [AGENT, DAVID] {
        let record = format!("{base}/metadata");
        let (status, text) = send(&app, who, "PATCH", &record, None, &answer).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {text}");
        let (status, text) = send(&app, who, "PUT", &base, None, &done).await;
        assert!(!status.is_success(), "{who}: {text}");
    }
    assert_eq!(
        step(&jobs, &job, "apply").await.status,
        StepStatus::Ready,
        "still waiting"
    );
}

/// The one writer's answer closes the packet, as made or as not made.
#[tokio::test]
async fn the_rules_answer_opens_the_ending_it_names() {
    for (said, row) in [("applied", "41"), ("refused", "none")] {
        let (app, jobs) = app();
        let job = file(&app, AGENT, &an_override()).await;
        decide(&app, &jobs, &job, DAVID, "approved").await;
        let apply = step(&jobs, &job, privilege_change::APPLY_STEP).await;
        let base = format!("/api/jobs/{job}/steps/{}", apply.id);
        let answer = json!({
            "disposition": said, "door_status": 200, "door_body": "{}",
            "before_read": {"row": null}, "audit_row": row,
        });
        let rule = privilege_change::WRITER;
        let record = format!("{base}/metadata");
        let (status, text) = send(&app, rule, "PATCH", &record, None, &answer).await;
        assert!(status.is_success(), "{said}: {text}");
        let done = json!({ "status": "completed" });
        let (status, text) = send(&app, rule, "PUT", &base, None, &done).await;
        assert!(status.is_success(), "{said}: {text}");
        // The ending the answer names opens, and no other can.
        for ending in ["applied", "refused"] {
            let stands = step(&jobs, &job, ending).await.status;
            assert_eq!(
                stands == StepStatus::Ready,
                ending == said,
                "`{ending}`: {stands:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_rejected_change_is_declined_and_never_reaches_apply() {
    let (app, jobs) = app();
    let job = file(&app, AGENT, &a_rule()).await;
    let [_, _, completed] = decide(&app, &jobs, &job, DAVID, "rejected").await;
    assert!(completed.0.is_success(), "{}", completed.1);
    assert_ne!(step(&jobs, &job, "apply").await.status, StepStatus::Ready);
    assert_eq!(
        step(&jobs, &job, "declined").await.status,
        StepStatus::Ready
    );
}
