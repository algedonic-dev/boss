//! A step that makes another service act by completing is put to that service
//! first (design a62c9eac D2-D5, backlog 4aac7fa7).
//!
//! On 2026-12-16 the owner recorded money put in on 2026-09-24. September was
//! locked, the step completed, the ledger posted nothing and nobody was told.
//! These hold the door through the real router with a stand-in service: what
//! it refuses is not written, a silent one completes nothing, and the same
//! judgement can be read before anyone signs.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::service_accepts::ServiceAccepts;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, FakePolicyClientBuilder, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const KIND: &str = "records-money";
const CONTRACT: &str = "books-accept-v1";
const LOCKED: &str = "period 2026-09 is locked";

fn spec() -> WorkflowSpec {
    let step = |title: &str, kind: &str, ready_when: &str| StepSpec {
        title: title.into(),
        kind: kind.into(),
        ready_when: ready_when.into(),
        title_template: title.into(),
        authority_role: Some("platform-admin".into()),
        ..Default::default()
    };
    let mut spec = WorkflowSpec::platform_seed(
        KIND,
        "Records money",
        "platform",
        vec!["custom".into()],
        vec![
            StepSpec {
                metadata_defaults: json!({"completion_contract": CONTRACT}),
                ..step("record", "task", "true")
            },
            step("file", "task", "true"),
            StepSpec {
                metadata_defaults: json!({"outcome_kind": "completed"}),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..step("done", "outcome", "steps.record.done AND steps.file.done")
            },
        ],
    );
    spec.metadata = json!({"owner_role": "platform-admin"});
    spec
}

/// The other service: it answers what it is told to and keeps what it was
/// asked, by whom.
#[derive(Clone)]
struct Service {
    url: String,
    answer: Arc<Mutex<(StatusCode, String)>>,
    asked: Arc<Mutex<Vec<(Value, Value)>>>,
}

impl Service {
    async fn start() -> Self {
        let answer = Arc::new(Mutex::new((StatusCode::OK, String::new())));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (says, keeps) = (answer.clone(), asked.clone());
        let app = axum::Router::new().route(
            "/ask",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, axum::Json(event): axum::Json<Value>| {
                    let (says, keeps) = (says.clone(), keeps.clone());
                    async move {
                        let who = headers["x-boss-user"].to_str().unwrap();
                        let who = serde_json::from_str(who).unwrap();
                        keeps.lock().unwrap().push((event, who));
                        says.lock().unwrap().clone()
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ask", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, answer, asked }
    }
    fn says(&self, status: StatusCode, body: impl ToString) {
        *self.answer.lock().unwrap() = (status, body.to_string());
    }
}

fn app(url: &str) -> axum::Router {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(spec()).unwrap();
    let all = |policy: FakePolicyClientBuilder, action, resource| {
        policy.allow("platform-admin", action, resource, Scope::All)
    };
    let policy = all(FakePolicyClient::builder(), Action::Create, Resource::job());
    let policy = all(policy, Action::Read, Resource::job());
    let policy = all(policy, Action::Update, Resource::step());
    let bus = RecordingEventBus::new();
    let mut state = JobsApiState::minimal(
        Arc::new(InMemoryJobs::new()),
        bus.clone(),
        DomainPublisher::new(bus as Arc<dyn EventBus>, "jobs"),
        Arc::new(policy.build()),
        Arc::new(boss_clock_client::WallClockClient),
    );
    state.kind_registry = Some(kinds as Arc<dyn WorkflowRegistry>);
    let http = boss_core::machine_token::Client::unstamped(reqwest::Client::builder()).unwrap();
    state.completion_contracts.insert(
        CONTRACT.into(),
        Arc::new(ServiceAccepts::with_client(url.into(), http)),
    );
    router(state)
}

async fn send(app: &axum::Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let owner = json!({"id": "emp-owner", "role": "platform-admin", "access_tier": "operator"});
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", owner.to_string())
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, body)
}

/// An open packet whose `record` step holds its values: its path and the
/// step's.
async fn packet(app: &axum::Router) -> (String, String) {
    let new = json!({"kind": KIND, "title": "Money put in", "owner_id": "emp-owner",
        "subject": {"subject_kind": "custom", "id": "/books"}, "priority": "standard",
        "status": "open", "metadata": {}, "tags": []});
    let (status, job) = send(app, "POST", "/api/jobs", new).await;
    assert_eq!(status, StatusCode::CREATED, "{job}");
    let job = format!("/api/jobs/{}", job["id"].as_str().unwrap());
    let step = step_path(app, &job, "record").await;
    let values = json!({"received_on": "2026-09-24", "amount_cents": 500_000});
    let (status, said) = send(app, "PATCH", &format!("{step}/metadata"), values).await;
    assert!(status.is_success(), "{said}");
    (job, step)
}

async fn step(app: &axum::Router, job: &str, slug: &str) -> Value {
    let (status, read) = send(app, "GET", job, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let steps = read["steps"].as_array().unwrap();
    let mut found = steps.iter().filter(|s| s["spec_slug"] == slug);
    found.next().unwrap().clone()
}

async fn step_path(app: &axum::Router, job: &str, slug: &str) -> String {
    let id = step(app, job, slug).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    format!("{job}/steps/{id}")
}

async fn complete(app: &axum::Router, step: &str) -> (StatusCode, Value) {
    send(app, "PUT", step, json!({"status": "completed"})).await
}

#[tokio::test]
async fn what_the_service_refuses_is_not_completed_and_its_words_are_the_answer() {
    let service = Service::start().await;
    let app = app(&service.url);
    let (job, record) = packet(&app).await;
    service.says(StatusCode::OK, json!({"facts": [], "refused": [LOCKED]}));

    let (status, said) = complete(&app, &record).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(said.to_string().contains(LOCKED), "{said}");
    assert_eq!(step(&app, &job, "record").await["status"], "ready");

    // The event the completion would have sent, with its values and its day,
    // asked as this service with a role that writes nothing.
    let asked = service.asked.lock().unwrap().clone();
    let [(event, who)] = &asked[..] else {
        panic!("asked {} times", asked.len())
    };
    assert_eq!(event["kind"], "step.done.task");
    let payload = &event["payload"];
    assert_eq!(payload["workflow_kind"], KIND);
    assert_eq!(payload["spec_slug"], "record");
    assert_eq!(payload["metadata"]["received_on"], "2026-09-24");
    assert_eq!(payload["metadata"]["amount_cents"], 500_000);
    assert!(payload["completed_on"].is_string(), "{payload}");
    assert_eq!(payload["_actor"], json!("emp-owner"));
    assert_eq!(who["id"], "automation:jobs");
    assert_eq!(who["role"], "audit-readonly");
}

#[tokio::test]
async fn an_accepted_completion_is_written_and_a_step_that_names_no_contract_asks_nobody() {
    let service = Service::start().await;
    let app = app(&service.url);
    let (job, record) = packet(&app).await;
    service.says(
        StatusCode::OK,
        json!({"facts": [{"kind": "x"}], "refused": []}),
    );
    let (status, said) = complete(&app, &record).await;
    assert!(status.is_success(), "{said}");
    assert_eq!(step(&app, &job, "record").await["status"], "completed");
    assert_eq!(service.asked.lock().unwrap().len(), 1);

    let file = step_path(&app, &job, "file").await;
    let (status, said) = complete(&app, &file).await;
    assert!(status.is_success(), "{said}");
    assert_eq!(service.asked.lock().unwrap().len(), 1);
}

/// NO EVIDENCE IS NOT A PASS (D4). A step completed in error cannot be
/// edited, and one left open costs a retry.
#[tokio::test]
async fn a_service_that_gives_no_judgement_leaves_the_step_open() {
    let service = Service::start().await;
    let live = app(&service.url);
    let (job, record) = packet(&live).await;
    for (status, body) in [
        (StatusCode::SERVICE_UNAVAILABLE, "policy unavailable".into()),
        (StatusCode::FORBIDDEN, "no grant".into()),
        (StatusCode::NOT_FOUND, String::new()),
        (StatusCode::OK, "<html>".into()),
        (StatusCode::OK, json!({"refused": []}).to_string()),
        (StatusCode::OK, json!({"facts": [1]}).to_string()),
        (
            StatusCode::CREATED,
            json!({"facts": [1], "refused": []}).to_string(),
        ),
    ] {
        service.says(status, &body);
        let (answer, said) = complete(&live, &record).await;
        assert_eq!(
            answer,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{status} {body}: {said}"
        );
        assert!(said.to_string().contains("nothing was written"), "{said}");
        assert_eq!(step(&live, &job, "record").await["status"], "ready");
    }

    let held = boss_testing::dark_port();
    let dark = app(&held.base);
    let (job, record) = packet(&dark).await;
    let (answer, said) = complete(&dark, &record).await;
    assert_eq!(answer, StatusCode::INTERNAL_SERVER_ERROR, "{said}");
    assert!(said.to_string().contains("did not answer"), "{said}");
    assert_eq!(step(&dark, &job, "record").await["status"], "ready");
}

/// A protocol names the contract because the step must leave something in the
/// other service. When no rule there matches, it would leave nothing.
#[tokio::test]
async fn a_completion_that_would_record_nothing_is_refused() {
    let service = Service::start().await;
    let app = app(&service.url);
    let (job, record) = packet(&app).await;
    service.says(StatusCode::OK, json!({"facts": [], "refused": []}));
    let (status, said) = complete(&app, &record).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(said.to_string().contains("would record nothing"), "{said}");
    assert_eq!(step(&app, &job, "record").await["status"], "ready");
}

/// The page asks before it asks for a passkey (D5): the same judgement on
/// the step as it stands, and nothing written.
#[tokio::test]
async fn the_judgement_can_be_read_before_anyone_completes_the_step() {
    let service = Service::start().await;
    let app = app(&service.url);
    let (job, record) = packet(&app).await;
    let before = step(&app, &job, "record").await;
    let check = format!("{record}/completion-check");

    service.says(StatusCode::OK, json!({"facts": [], "refused": [LOCKED]}));
    let (status, said) = send(&app, "GET", &check, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said, json!({"contract": CONTRACT, "refused": LOCKED}));

    service.says(StatusCode::OK, json!({"facts": [1], "refused": []}));
    let (status, said) = send(&app, "GET", &check, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said, json!({"contract": CONTRACT, "refused": null}));

    service.says(StatusCode::SERVICE_UNAVAILABLE, "down");
    let (status, said) = send(&app, "GET", &check, Value::Null).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{said}");
    assert_eq!(step(&app, &job, "record").await, before);

    // A step that names no contract is asked about nobody's.
    let file = step_path(&app, &job, "file").await;
    let (status, said) = send(
        &app,
        "GET",
        &format!("{file}/completion-check"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said, json!({"contract": null, "refused": null}));

    // A settled step is past asking.
    service.says(StatusCode::OK, json!({"facts": [1], "refused": []}));
    assert!(complete(&app, &record).await.0.is_success());
    let (status, said) = send(&app, "GET", &check, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
}
