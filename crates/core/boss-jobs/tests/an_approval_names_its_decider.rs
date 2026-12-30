//! An approval names who decides when it is filed (backlog 65396fb4).
//!
//! Until this landed the approval protocol's `decide` step declared no
//! audience at all, so a filed approval sat ready and assigned to no one
//! in the role's task queue, which no person's desk reads. Seen
//! 2026-12-14: approval 06c7bef9 waited 48 minutes with nobody named and
//! was answered four minutes after someone was nominated by hand.
//!
//! The row now says it once: `audience = { individual =
//! "{metadata.decider}" }`, an individual audience BOUND to the packet's
//! `decider` field. Admission refuses a filing that names nobody, an
//! actor no registry holds, a machine, or the filer itself (a question
//! answered by who asked it decides nothing — `boss car retire` refuses
//! such a decision, so such an approval could never be used); a filing
//! that names a registered person or agent opens with its decide step
//! nominated to them.
//!
//! These run the REAL platform bundle's `approval` row through the
//! create handler, so the registry data and the mechanism are proven
//! together.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{WorkflowRegistry, WorkflowSpec, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, JobsRepository};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use serde_json::json;
use tower::ServiceExt;

const FILER: &str = "emp-david";
const PERSON: &str = "emp-alice";
const AGENT: &str = "agent-claude";

fn filer_header() -> String {
    json!({
        "id": FILER,
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string()
}

/// Two people on the active roster: the filer and one other.
struct Roster;

#[async_trait::async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, _role: &str) -> Result<Vec<String>, String> {
        Ok(vec![FILER.to_string()])
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == FILER || id == PERSON)
    }
}

fn approval_spec() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == "approval")
        .expect("the bundle ships approval")
}

fn app() -> (axum::Router, Arc<InMemoryJobs>) {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(approval_spec()).expect("approval seeds");
    let jobs = Arc::new(InMemoryJobs::new());
    let kind_registry: Arc<dyn WorkflowRegistry> = kinds;
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Create,
                Resource::job(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let agents = Arc::new(
        boss_jobs::agents::in_memory::InMemoryAgents::new()
            .with_agent(AGENT, ["claude@algedonic.dev"]),
    );
    let state = JobsApiState {
        kind_registry: Some(kind_registry),
        roster: Some(Arc::new(Roster)),
        agents: Some(agents),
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

fn approval(metadata: serde_json::Value) -> serde_json::Value {
    json!({
        "kind": "approval",
        "status": "open",
        "title": "Withdraw the car?",
        "owner_id": FILER,
        "priority": "standard",
        "opened_on": "2026-12-15",
        "tags": [],
        "subject": { "subject_kind": "custom", "id": "boss-platform" },
        "metadata": metadata,
    })
}

async fn post(app: &axum::Router, body: &serde_json::Value) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", filer_header())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn assert_refused(metadata: serde_json::Value, says: &[&str]) {
    let (app, jobs) = app();
    let (status, text) = post(&app, &approval(metadata.clone())).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{metadata} must be refused: {status} {text}"
    );
    for word in says {
        assert!(text.contains(word), "the refusal says `{word}`: {text}");
    }
    let (stored, _) = jobs.list_jobs(&Default::default(), 10, 0).await.unwrap();
    assert!(stored.is_empty(), "a refused filing writes nothing: {text}");
}

/// THE INCIDENT, REFUSED: an approval fully posed — question, context,
/// proposed answer — and naming no one is refused at admission, naming
/// the step and the field, and nothing is written.
#[tokio::test]
async fn an_approval_that_names_no_decider_is_refused_naming_the_field() {
    let posed = json!({
        "question": "Withdraw car 4efa1607?",
        "context_md": "It was rejected by review.",
        "proposed": "approved",
    });
    assert_refused(posed, &["decide", "decider"]).await;
    // A blank names nobody, exactly as an absent field does.
    assert_refused(json!({"decider": "  "}), &["decide", "decider"]).await;
    // And a non-string value names nobody either.
    assert_refused(json!({"decider": ["emp-alice"]}), &["decider"]).await;
}

/// THE FINISH LINE: an approval naming a registered person or agent
/// opens with its decide step nominated to exactly that actor, read
/// back off the stored step.
#[tokio::test]
async fn an_approval_names_its_decider_and_the_decide_step_is_put_to_them() {
    for decider in [PERSON, AGENT] {
        let (app, jobs) = app();
        let (status, text) = post(
            &app,
            &approval(json!({"question": "Withdraw?", "decider": decider})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{decider}: {text}");
        let (stored, _) = jobs.list_jobs(&Default::default(), 10, 0).await.unwrap();
        let job = stored.first().expect("job stored");
        let steps = jobs.list_steps(&job.id).await.unwrap();
        let decide = steps
            .iter()
            .find(|s| s.spec_slug.as_deref() == Some("decide"))
            .expect("the decide step materialized");
        assert_eq!(
            decide.assignee_id.as_deref(),
            Some(decider),
            "the decide step opens put to the decider"
        );
        let asked = steps
            .iter()
            .find(|s| s.spec_slug.as_deref() == Some("asked"))
            .expect("the asked step materialized");
        assert_eq!(asked.assignee_id, None, "only the decide step is bound");
    }
}

/// WHO DECIDES IS PART OF THE RECORD, so it must be someone who can:
/// an id no registry holds, a machine, and the filer itself are each
/// refused, each naming why.
#[tokio::test]
async fn a_decider_must_be_a_registered_actor_other_than_the_filer() {
    assert_refused(json!({"decider": FILER}), &["decider", "filer"]).await;
    assert_refused(json!({"decider": "emp-nobody"}), &["decider", "emp-nobody"]).await;
    assert_refused(
        json!({"decider": "agent-nobody"}),
        &["decider", "agent-nobody"],
    )
    .await;
    assert_refused(
        json!({"decider": "automation:train-conductor"}),
        &["decider", "automation:train-conductor"],
    )
    .await;
}

/// The row tells its reader whether another packet may delegate to it, and
/// the rule that opens a delegated packet decides whether that is true.
#[test]
fn the_row_says_an_approval_is_not_delegated_while_the_rule_names_no_decider() {
    let rule = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../infra/dispatcher/rules/spawn-subjob-on-delegate-subjob-step-ready.toml"
    ))
    .expect("the delegation rule is in the tree");
    assert!(rule.contains("\"jobs.spawn\"") && !rule.contains("decider"));
    let said = approval_spec()
        .description
        .expect("the row says what it is");
    assert!(said.contains("a `delegate-subjob` step cannot open one"));
    assert!(said.contains("--kind approval --decider <person>"));
}
