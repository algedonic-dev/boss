//! THE OTHER END OF THE PACKET (design 71f1113a, backlog 844aa03d). The
//! signed-change door judges the packet the jobs API answers, whole. Its
//! unit tests judge packets written by hand; here one is filed, signed
//! with a passkey ticket and completed through the real jobs router under
//! the staged protocol row, and handed to that judge as a GET reads it.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::Step;
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{FixtureGatewayVerifier, JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::WorkflowRegistry;
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows};
use boss_policy::signed_change::{Ticket, approved};
use boss_policy_client::privilege_change::{After, Before, Change, KIND, Op, SIGNED_STEP};
use boss_policy_client::{
    Action, FakePolicyClient, PolicyClient, PolicyRule, Resource, Scope, UserOverride,
};
use boss_testing::RecordingEventBus;
use boss_testing::passkey::{PRESENCE_HEADER, TEST_GATEWAY_KEY, passkey_ticket};
use serde_json::{Value, json};
use tower::ServiceExt;

const SIGNER: &str = "emp-founder";
const FILER: &str = "agent-filer";

struct Roster;

#[async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, _role: &str) -> Result<Vec<String>, String> {
        Ok(vec![SIGNER.into()])
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == SIGNER)
    }
}

fn jobs_api() -> Router {
    let shipped =
        Path::new(boss_jobs::registry::platform_bundle_path()).join(format!("{KIND}.toml"));
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for row in load_workflows(shipped).expect("the row parses") {
        kinds.seed(row).expect("the row seeds");
    }
    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Create, Resource::job()),
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Update, Resource::step()),
        (
            Action::SignOff,
            Resource::new("step-signoff:platform-admin"),
        ),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let publishes: Arc<dyn EventBus> = bus.clone();
    router(JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(Roster)),
        gateway_verifier: Some(Arc::new(FixtureGatewayVerifier::new(
            TEST_GATEWAY_KEY.to_vec(),
        ))),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(publishes, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

/// One request that must succeed, and what it answers.
async fn send(
    api: &Router,
    who: &str,
    (method, uri): (&str, &str),
    ticket: Option<&str>,
    body: Value,
) -> Value {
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
    let resp = api
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(status.is_success(), "{method} {uri}: {status} {text}");
    serde_json::from_str(&text).unwrap_or_default()
}

/// The packet as a GET reads it, and the ticket a caller makes from it.
async fn read(api: &Router, job: &str) -> (Value, Ticket) {
    let uri = format!("/api/jobs/{job}");
    let packet = send(api, FILER, ("GET", &uri), None, json!({})).await;
    let signed = signed_step(&packet);
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let ticket = Ticket {
        packet_id: job.parse().unwrap(),
        step_id: text(&signed["id"]),
        approver: text(&signed["sign_offs"][0]["authority_id"]),
        shape_hash: text(&signed["sign_offs"][0]["shape_hash"]),
    };
    (packet, ticket)
}

fn signed_step(packet: &Value) -> &Value {
    packet["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["spec_slug"] == SIGNED_STEP)
        .expect("the signed step")
}

async fn file(api: &Router, change: &Change) -> String {
    let body = json!({
        "kind": KIND, "status": "open", "owner_id": SIGNER, "priority": "standard",
        "tags": [], "title": "Change a privilege",
        "subject": { "subject_kind": "custom", "id": "a-privilege" },
        "metadata": change.metadata().expect("one change"),
    });
    let filed = send(api, FILER, ("POST", "/api/jobs"), None, body).await;
    filed["id"].as_str().expect("an id").to_string()
}

/// The person's three acts, as the packet page sends them.
async fn decide(api: &Router, job: &str, decision: &str) {
    let (_, ticket) = read(api, job).await;
    let step = format!("/api/jobs/{job}/steps/{}", ticket.step_id);
    let decided = json!({ "decision": decision });
    let at = format!("{step}/metadata");
    send(api, SIGNER, ("PATCH", &at), None, decided).await;
    let (packet, _) = read(api, job).await;
    let stands: Step = serde_json::from_value(signed_step(&packet).clone()).unwrap();
    let passkey = passkey_ticket(&stands, SIGNER);
    let at = format!("{step}/sign-offs");
    let role = json!({ "role": "platform-admin" });
    send(api, SIGNER, ("POST", &at), Some(&passkey), role).await;
    let done = json!({ "status": "completed" });
    send(api, SIGNER, ("PUT", &step), None, done).await;
}

fn an_override() -> Change {
    let reason = "A recorded car probe reads the active pool rows".to_string();
    Change {
        op: Op::OverrideCreate,
        reason: reason.clone(),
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
                reason,
                expires_at: None,
            }),
        },
    }
}

fn a_retirement() -> Change {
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

/// Approved, it allows its one change; before the decision, after a
/// rejection, and for the packet's own filer it allows nothing.
#[tokio::test]
async fn the_packet_the_jobs_doors_leave_allows_its_one_change() {
    for change in [an_override(), a_retirement()] {
        let api = jobs_api();
        let job = file(&api, &change).await;
        let (packet, ticket) = read(&api, &job).await;
        let (status, why) = approved(&packet, &ticket).unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT, "{why}");
        assert!(why.contains("not completed"), "{why}");

        decide(&api, &job, "approved").await;
        let (mut packet, ticket) = read(&api, &job).await;
        assert_eq!(ticket.approver, SIGNER);
        assert_eq!(approved(&packet, &ticket), Ok(change));
        packet["metadata"]["opened_by"] = json!(SIGNER);
        let (status, why) = approved(&packet, &ticket).unwrap_err();
        assert_eq!(status, StatusCode::FORBIDDEN, "{why}");
    }

    let api = jobs_api();
    let job = file(&api, &a_retirement()).await;
    decide(&api, &job, "rejected").await;
    let (packet, ticket) = read(&api, &job).await;
    let (_, why) = approved(&packet, &ticket).unwrap_err();
    assert!(why.contains("decision is `rejected`"), "{why}");
}
