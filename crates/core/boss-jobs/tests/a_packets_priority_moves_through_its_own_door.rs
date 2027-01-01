//! `PUT /api/jobs/{id}/priority` moves ONE field, with a reason, on the
//! record (backlog eb26059d).
//!
//! MEASURED 2026-10-18: raising 99b7ae76 from standard to urgent took a
//! GET of the whole job, an edit, and a PUT of the whole body back —
//! the job PUT replaces the row — then a hand diff of the read-back. No
//! verb and no narrow route set the field, and nothing recorded why.
//!
//! These pin the door the item asked for: the move lands and reads
//! back; the packet's reserved `priority_changes` list records from,
//! to, who and why; the state event is signed by the caller; a finished
//! packet is refused with nothing written; a reason is required; asking
//! for the priority it already has writes nothing; the caller needs
//! Update on the job; and the list has one writer — the metadata merge
//! door refuses it and the job PUT cannot rewrite it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const KIND: &str = "ship-a-change";
const ADMIN: &str = r#"{"id":"emp-bootstrap-admin","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;
const READER: &str = r#"{"id":"emp-reader","role":"reader","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

struct AdminRoster;

#[async_trait::async_trait]
impl RosterLookup for AdminRoster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(match role {
            "platform-admin" => vec!["emp-bootstrap-admin".to_string()],
            _ => Vec::new(),
        })
    }

    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(id == "emp-bootstrap-admin")
    }
}

struct App {
    router: axum::Router,
    jobs: Arc<InMemoryJobs>,
}

fn app() -> App {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let jobs = Arc::new(InMemoryJobs::new());
    let mut policy = FakePolicyClient::builder();
    for (action, resource) in [
        (Action::Create, Resource::job()),
        (Action::Read, Resource::job()),
        (Action::Update, Resource::job()),
        (Action::Close, Resource::job()),
        (Action::Update, Resource::step()),
    ] {
        policy = policy.allow("platform-admin", action, resource, Scope::All);
    }
    // A reader sees every packet and may change none.
    policy = policy.allow("reader", Action::Read, Resource::job(), Scope::All);
    // An owner may change only the packets it owns (backlog 227e8b8a).
    policy = policy
        .allow("owner", Action::Read, Resource::job(), Scope::All)
        .allow("owner", Action::Update, Resource::job(), Scope::Self_);
    let policy: Arc<dyn PolicyClient> = Arc::new(policy.build());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        roster: Some(Arc::new(AdminRoster)),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    App {
        router: router(state),
        jobs,
    }
}

async fn send(app: &App, user: &str, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", user)
        .body(Body::from(body.to_string()))
        .expect("request");
    let resp = app.router.clone().oneshot(req).await.expect("request");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };
    (status, json)
}

async fn open(app: &App) -> String {
    let (status, job) = send(
        app,
        ADMIN,
        "POST",
        "/api/jobs",
        json!({
            "kind": KIND,
            "subject": {"subject_kind": "custom", "id": "feat/x"},
            "title": "t", "owner_id": "emp-bootstrap-admin",
            "status": "open", "priority": "standard",
            "metadata": {}, "tags": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "job create: {job}");
    job["id"].as_str().expect("job id").to_string()
}

async fn read(app: &App, id: &str) -> Value {
    let (status, job) = send(app, ADMIN, "GET", &format!("/api/jobs/{id}"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "job read: {job}");
    job
}

async fn set(app: &App, user: &str, id: &str, body: Value) -> (StatusCode, Value) {
    send(app, user, "PUT", &format!("/api/jobs/{id}/priority"), body).await
}

fn changes(job: &Value) -> Vec<Value> {
    job.pointer("/metadata/priority_changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn conditional_priority_moves_require_the_observed_priority_and_metadata() {
    let app = app();
    let id = open(&app).await;
    let before = app.jobs.recorded_events().len();
    let ask = json!({"priority":100, "why":"hold the recovered alarm",
        "expected":{"priority":"standard", "metadata":{"priority_changes":null}}});
    let (status, body) = set(&app, ADMIN, &id, ask.clone()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a matching observation may move: {body}"
    );
    assert_eq!(read(&app, &id).await["priority"], 100);
    let after = app.jobs.recorded_events().len();
    assert_eq!(after, before + 1, "one retained state event");
    let (status, body) = set(&app, ADMIN, &id, ask).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a stale observation refuses even a no-op: {body}"
    );
    assert_eq!(app.jobs.recorded_events().len(), after);
    assert_eq!(changes(&read(&app, &id).await).len(), 1);
}

#[tokio::test]
async fn conditional_priority_restoration_never_overwrites_a_newer_move_back_to_scheduled() {
    let app = app();
    let id = open(&app).await;
    assert_eq!(
        set(
            &app,
            ADMIN,
            &id,
            json!({"priority":100,"why":"recovery hold"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let observed = changes(&read(&app, &id).await);
    for priority in [json!("critical"), json!(100)] {
        assert_eq!(
            set(
                &app,
                ADMIN,
                &id,
                json!({"priority":priority,"why":"new operator decision"})
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let before = app.jobs.recorded_events().len();
    let (status, body) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority":"standard","why":"end old hold",
        "expected":{"priority":100,"metadata":{"priority_changes":observed}}}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the priority returned, but its history changed: {body}"
    );
    assert_eq!(read(&app, &id).await["priority"], 100);
    assert_eq!(changes(&read(&app, &id).await).len(), 3);
    assert_eq!(app.jobs.recorded_events().len(), before);
}

#[tokio::test]
async fn conditional_priority_moves_keep_recovery_metadata_and_authority_in_the_guard() {
    let app = app();
    let id = open(&app).await;
    let (status, _) = send(
        &app,
        ADMIN,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        json!({"held_days":7}),
    )
    .await;
    assert!(status.is_success());
    let before = app.jobs.recorded_events().len();
    let stale = json!({"priority":100,"why":"old recovery observation",
        "expected":{"priority":"standard","metadata":{"held_days":null}}});
    let (status, body) = set(&app, ADMIN, &id, stale).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "metadata changed while priority did not: {body}"
    );
    let matching = json!({"priority":100,"why":"current observation",
        "expected":{"priority":"standard","metadata":{"held_days":7}}});
    assert_eq!(
        set(&app, READER, &id, matching.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let (left, right) = tokio::join!(
        set(&app, ADMIN, &id, matching.clone()),
        set(&app, ADMIN, &id, matching)
    );
    let statuses = [left.0, right.0];
    assert_eq!(statuses.iter().filter(|s| **s == StatusCode::OK).count(), 1);
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        1
    );
    let stored = read(&app, &id).await;
    assert_eq!(stored["metadata"]["held_days"], 7);
    assert_eq!(changes(&stored).len(), 1);
    assert_eq!(app.jobs.recorded_events().len(), before + 1);
}

#[tokio::test]
async fn the_move_lands_reads_back_and_records_who_and_why() {
    let app = app();
    let id = open(&app).await;
    let events_before = app.jobs.recorded_events().len();
    let (status, body) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority": "critical", "why": "the conductor is blocked on it"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true, "{body}");
    assert_eq!(body["from"], 200, "{body}");
    assert_eq!(body["priority"], 800, "{body}");

    let job = read(&app, &id).await;
    assert_eq!(job["priority"], 800, "the packet holds the move: {job}");
    let list = changes(&job);
    assert_eq!(list.len(), 1, "{job}");
    assert_eq!(list[0]["from"], 200);
    assert_eq!(list[0]["to"], 800);
    assert_eq!(list[0]["by"], "emp-bootstrap-admin");
    assert_eq!(list[0]["why"], "the conductor is blocked on it");
    assert!(list[0]["at"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(body["record"], list[0], "the answer is the record");

    // On the log, signed by the caller, carrying the row it wrote.
    let events = app.jobs.recorded_events();
    let written: Vec<_> = events[events_before..].iter().collect();
    assert_eq!(written.len(), 1, "one state event: {written:?}");
    assert_eq!(written[0].kind, "jobs.job.updated");
    assert_eq!(written[0].payload["priority"], 800);
    assert_eq!(written[0].payload["_actor"], "emp-bootstrap-admin");

    // A second move appends; the first record stays as it was.
    let (status, _) = set(&app, ADMIN, &id, json!({"priority": 900, "why": "dark"})).await;
    assert_eq!(status, StatusCode::OK);
    let list = changes(&read(&app, &id).await);
    assert_eq!(list.len(), 2);
    assert_eq!(
        (list[1]["from"].as_u64(), list[1]["to"].as_u64()),
        (Some(800), Some(900))
    );
}

/// Setting an urgent packet to urgent says it still is: one record,
/// signed and dated, from which its lapse is counted (fe4a08fc D5).
#[tokio::test]
async fn an_urgent_packet_set_to_urgent_again_is_reaffirmed_on_the_record() {
    let app = app();
    let id = open(&app).await;
    let urgent = |why: &str| json!({"priority": "critical", "why": why});
    assert_eq!(
        set(&app, ADMIN, &id, urgent("dark")).await.0,
        StatusCode::OK
    );
    let before = app.jobs.recorded_events().len();
    let (status, body) = set(&app, ADMIN, &id, urgent("still dark")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true, "{body}");
    assert_eq!(
        (&body["from"], &body["priority"]),
        (&json!(800), &json!(800))
    );
    let job = read(&app, &id).await;
    assert_eq!(job["priority"], 800);
    let list = changes(&job);
    assert_eq!(list.len(), 2, "{job}");
    assert_eq!(body["record"], list[1], "the answer is the record");
    assert_eq!(list[1]["why"], "still dark");
    assert_eq!(list[1]["by"], "emp-bootstrap-admin");
    assert_eq!(
        app.jobs.recorded_events().len(),
        before + 1,
        "one state event"
    );
}

#[tokio::test]
async fn the_priority_it_already_has_writes_nothing() {
    let app = app();
    let id = open(&app).await;
    let events_before = app.jobs.recorded_events().len();
    let (status, body) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority": "standard", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], false, "{body}");
    assert!(changes(&read(&app, &id).await).is_empty());
    assert_eq!(
        app.jobs.recorded_events().len(),
        events_before,
        "nothing recorded"
    );
}

#[tokio::test]
async fn a_move_without_a_reason_or_with_an_unknown_word_is_refused() {
    let app = app();
    let id = open(&app).await;
    for body in [
        json!({"priority": "critical", "why": "   "}),
        json!({"priority": "critical"}),
        json!({"priority": "loud", "why": "w"}),
    ] {
        let (status, said) = set(&app, ADMIN, &id, body.clone()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}: {said}");
    }
    let job = read(&app, &id).await;
    assert_eq!(job["priority"], 200);
    assert!(changes(&job).is_empty());
}

/// Design 67f17da0 D4, readers before writers (backlog 9ca42fe5,
/// 2026-12-17): the door takes a band's NAME and moves the packet to
/// that band's default, as `boss job priority` already did, so a string
/// writer can say `high` or `critical` before any door refuses the old
/// words. The create door reads the same wire.
#[tokio::test]
async fn a_band_name_moves_the_packet_to_its_default() {
    let app = app();
    let id = open(&app).await;
    let (status, said) = set(&app, ADMIN, &id, json!({"priority": "high", "why": "w"})).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let job = read(&app, &id).await;
    assert_eq!(job["priority"], 500, "{job}");
    assert_eq!(job["priority_band"]["name"], "high", "{job}");
    let (status, said) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(read(&app, &id).await["priority"], 800);
    assert_eq!(changes(&read(&app, &id).await).len(), 2);

    let (status, job) = send(
        &app,
        ADMIN,
        "POST",
        "/api/jobs",
        json!({
            "kind": KIND,
            "subject": {"subject_kind": "custom", "id": "feat/y"},
            "title": "t", "owner_id": "emp-bootstrap-admin",
            "status": "open", "priority": "high",
            "metadata": {}, "tags": [],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "job create: {job}");
    let created = job["id"].as_str().expect("job id");
    assert_eq!(read(&app, created).await["priority"], 500);
}

#[tokio::test]
async fn a_finished_packets_priority_does_not_move() {
    let app = app();
    let id = open(&app).await;
    let mut body = read(&app, &id).await;
    body.as_object_mut().unwrap().remove("steps");
    body["status"] = json!("closed");
    let (status, said) = send(&app, ADMIN, "PUT", &format!("/api/jobs/{id}"), body).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "close by hand: {said}");

    let (status, said) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(
        said.to_string().contains("closed"),
        "names the status: {said}"
    );
    let job = read(&app, &id).await;
    assert_eq!(job["priority"], 200);
    assert!(changes(&job).is_empty());
}

#[tokio::test]
async fn a_caller_who_may_not_update_the_job_is_refused() {
    let app = app();
    let id = open(&app).await;
    let (status, said) = set(
        &app,
        READER,
        &id,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{said}");
    assert_eq!(read(&app, &id).await["priority"], 200);
}

#[tokio::test]
async fn the_record_has_one_writer() {
    let app = app();
    let id = open(&app).await;
    let (status, _) = set(
        &app,
        ADMIN,
        &id,
        json!({"priority": "critical", "why": "first"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kept = changes(&read(&app, &id).await);

    // The merge door refuses the key outright.
    let (status, said) = send(
        &app,
        ADMIN,
        "PATCH",
        &format!("/api/jobs/{id}/metadata"),
        json!({"priority_changes": null}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert!(
        said.to_string().contains("/priority"),
        "names the door: {said}"
    );

    // The job PUT carries the stored list over whatever its body holds.
    let mut body = read(&app, &id).await;
    body.as_object_mut().unwrap().remove("steps");
    body["metadata"]["priority_changes"] = json!([{"forged": true}]);
    let (status, said) = send(&app, ADMIN, "PUT", &format!("/api/jobs/{id}"), body).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
    assert_eq!(changes(&read(&app, &id).await), kept);
}

// A RAISED BUNDLE MEMBER RAISES ITS WAITING PARENT (backlog 227e8b8a;
// review 36572ee6 of car 51bd8574). The adapter contract is pinned on
// both adapters in `a_packets_priority_moves_through_its_own_door_pg.rs`;
// these pin the door: the answer reports the parent's raise, and the
// parent's write is authorised as the parent, not as the member.

const OWNER: &str = r#"{"id":"emp-owner","role":"owner","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

fn job_id(id: &str) -> boss_core::job::JobId {
    boss_core::job::JobId::from_uuid(uuid::Uuid::parse_str(id).expect("full id"))
}

/// Two packets in the shape `boss bundle` leaves them, the member owned
/// by `member_owner` and the parent by the admin.
async fn bundled(app: &App, member_owner: &str, parent_priority: &str) -> (String, String) {
    use boss_jobs::JobsRepository;
    let parent = open(app).await;
    let member = open(app).await;
    let now = chrono::Utc::now();
    let mut p = app.jobs.get_job(&job_id(&parent)).await.unwrap().unwrap();
    p.metadata = json!({"bundle": {"members": [member], "why": "one change"}});
    p.priority = serde_json::from_value(json!(parent_priority)).unwrap();
    app.jobs
        .update_job_at(&p, boss_core::job::JobStatus::Open, now, &[])
        .await
        .unwrap();
    let mut m = app.jobs.get_job(&job_id(&member)).await.unwrap().unwrap();
    m.owner_id = member_owner.to_string();
    m.metadata = json!({"bundled_into": parent, "waiting_on": parent, "waiting_on_step": ""});
    app.jobs
        .update_job_at(&m, boss_core::job::JobStatus::Open, now, &[])
        .await
        .unwrap();
    (parent, member)
}

#[tokio::test]
async fn a_raised_member_raises_its_waiting_parent_and_says_so() {
    let app = app();
    let (parent, member) = bundled(&app, "emp-bootstrap-admin", "standard").await;
    let events_before = app.jobs.recorded_events().len();
    let (status, body) = set(
        &app,
        ADMIN,
        &member,
        json!({"priority": "critical", "why": "the operator needs it"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["priority"], 800, "{body}");
    assert_eq!(body["parent"]["id"], parent, "{body}");
    assert_eq!(body["parent"]["from"], 200, "{body}");
    assert_eq!(body["parent"]["priority"], 800, "{body}");

    let stored = read(&app, &parent).await;
    assert_eq!(stored["priority"], 800, "{stored}");
    let list = changes(&stored);
    assert_eq!(list.len(), 1, "{stored}");
    assert_eq!(list[0]["by"], "emp-bootstrap-admin");
    assert!(
        list[0]["why"].as_str().unwrap().contains(&member),
        "the parent's record names the member: {}",
        list[0]
    );
    assert_eq!(
        body["parent"]["record"], list[0],
        "the answer is the record"
    );
    let events = app.jobs.recorded_events();
    let written: Vec<_> = events[events_before..]
        .iter()
        .filter(|e| e.kind == "jobs.job.updated")
        .map(|e| e.payload["id"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        written.contains(&member) && written.contains(&parent),
        "{written:?}"
    );

    // A packet in no bundle answers no parent.
    let lone = open(&app).await;
    let (status, body) = set(
        &app,
        ADMIN,
        &lone,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["parent"].is_null(), "{body}");
}

#[tokio::test]
async fn a_member_raise_the_caller_may_not_make_on_the_parent_is_refused_whole() {
    let app = app();
    // The caller may update the member (it owns it) but not the parent.
    let (parent, member) = bundled(&app, "emp-owner", "standard").await;
    let events_before = app.jobs.recorded_events().len();
    let (status, said) = set(
        &app,
        OWNER,
        &member,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{said}");
    assert!(
        said.to_string().contains(&parent),
        "the refusal names the parent: {said}"
    );
    assert_eq!(read(&app, &member).await["priority"], 200);
    assert_eq!(read(&app, &parent).await["priority"], 200);
    assert_eq!(
        app.jobs.recorded_events().len(),
        events_before,
        "nothing written"
    );

    // The same caller may lower its member, and may raise it to a rank
    // the parent already beats: neither writes the parent.
    let (parent, member) = bundled(&app, "emp-owner", "emergency").await;
    let (status, said) = set(
        &app,
        OWNER,
        &member,
        json!({"priority": "critical", "why": "w"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert!(said["parent"].is_null(), "{said}");
    let (status, said) = set(&app, OWNER, &member, json!({"priority": 100, "why": "w"})).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(read(&app, &parent).await["priority"], 900);
}

/// The words of the old enum that name no band are refused at every door
/// that takes a priority, and nothing is written (backlog 9ca42fe5, design
/// 67f17da0 D4). Each refusal says what to send instead. `standard` is a
/// band's name too, and a number is a number.
#[tokio::test]
async fn an_old_priority_word_is_refused_at_every_door_that_takes_one() {
    let app = app();
    let id = open(&app).await;
    let job = read(&app, &id).await;
    let before = app.jobs.recorded_events().len();
    for (word, band, number) in [
        ("emergency", "critical", "900"),
        ("urgent", "critical", "800"),
        ("scheduled", "standard", "100"),
    ] {
        let mut whole = job.clone();
        whole["priority"] = json!(word);
        let mut another = json!({
            "kind": KIND, "subject": {"subject_kind": "custom", "id": "feat/y"},
            "title": "t", "owner_id": "emp-bootstrap-admin",
            "status": "open", "metadata": {}, "tags": [],
        });
        another["priority"] = json!(word);
        let one = format!("/api/jobs/{id}");
        let door = format!("{one}/priority");
        for (method, uri, body) in [
            ("POST", "/api/jobs", another),
            ("PUT", one.as_str(), whole),
            ("PUT", door.as_str(), json!({"priority": word, "why": "w"})),
            (
                "PUT",
                door.as_str(),
                json!({"priority": 500, "why": "w",
                    "expected": {"priority": word, "metadata": {}}}),
            ),
        ] {
            let (status, said) = send(&app, ADMIN, method, uri, body).await;
            let at = format!("{method} {uri} `{word}`: {said}");
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{at}");
            let said = said.as_str().unwrap_or_default();
            assert!(said.contains(word) && said.contains(band), "{at}");
            assert!(said.contains(number), "{at}");
        }
    }
    assert_eq!(app.jobs.recorded_events().len(), before);
    assert_eq!(read(&app, &id).await["priority"], 200);
    for takes in [json!("high"), json!("standard"), json!(100)] {
        let (status, said) = set(&app, ADMIN, &id, json!({"priority": takes, "why": "w"})).await;
        assert_eq!(status, StatusCode::OK, "{takes}: {said}");
    }
}

// A band that is full (design fe4a08fc D2 and D3, backlog 0e13e3b4). The
// tree's Critical row holds ten open backlog items.

const ALARM: &str = r#"{"id":"rule:estate-alarm-on-comparison","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

async fn file(app: &App, user: &str, n: usize, priority: &str) -> (StatusCode, Value) {
    send(
        app,
        user,
        "POST",
        "/api/jobs",
        json!({
            "kind": "backlog-item",
            "subject": {"subject_kind": "custom", "id": "bosspipeline"},
            "title": format!("item {n}"), "owner_id": "emp-bootstrap-admin",
            "status": "open", "priority": priority,
            "metadata": {"area": "jobs", "description": "d", "input_channel": "roadmap"},
            "tags": [],
        }),
    )
    .await
}

async fn filed(app: &App, user: &str, n: usize, priority: &str) -> String {
    let (status, said) = file(app, user, n, priority).await;
    assert_eq!(status, StatusCode::CREATED, "item {n}: {said}");
    said["id"].as_str().expect("id").to_string()
}

/// Ten Critical items, filed by an agent's or a person's hand.
async fn full(app: &App) -> Vec<String> {
    let mut ids = Vec::new();
    for n in 0..10 {
        ids.push(filed(app, ADMIN, n, "critical").await);
    }
    ids
}

#[tokio::test]
async fn an_eleventh_urgent_item_is_refused_naming_what_could_be_lowered() {
    let app = app();
    let ids = full(&app).await;
    let waiting = filed(&app, ADMIN, 10, "high").await;
    // The first filed is reaffirmed, so it is now the newest set.
    let again = json!({"priority": "critical", "why": "still down"});
    assert_eq!(
        set(&app, ADMIN, &ids[0], again.clone()).await.0,
        StatusCode::OK,
        "a full band still takes a reaffirmation"
    );
    let before = app.jobs.recorded_events().len();

    let raise = json!({"priority": "critical", "why": "down too"});
    let mut body = read(&app, &waiting).await;
    body["priority"] = json!(700);
    let refusals = [
        ("filing", file(&app, ADMIN, 11, "critical").await),
        ("door", set(&app, ADMIN, &waiting, raise.clone()).await),
        (
            "whole job",
            send(&app, ADMIN, "PUT", &format!("/api/jobs/{waiting}"), body).await,
        ),
    ];
    for (door, (status, said)) in &refusals {
        assert_eq!(*status, StatusCode::CONFLICT, "{door}: {said}");
        assert_eq!(said["code"], "priority-band-full", "{door}: {said}");
        assert_eq!((&said["max_open"], &said["open"]), (&json!(10), &json!(10)));
        let named: Vec<&str> = said["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .map(|c| c["id"].as_str().expect("id"))
            .collect();
        let mut oldest_set_first: Vec<&str> = ids[1..].iter().map(String::as_str).collect();
        oldest_set_first.push(&ids[0]);
        assert_eq!(named, oldest_set_first, "{door}");
        assert_eq!(said["candidates"][0]["title"], "item 1", "{door}: {said}");
        assert_eq!(said["candidates"][0]["hours_since_set"], 0, "{door}");
        assert!(
            said["candidates"][0]["last_step_done_at"].is_string(),
            "{door}: {said}"
        );
        let hint = said["hint"].as_str().expect("hint");
        assert!(hint.contains("boss job priority <id> high --why"), "{hint}");
    }
    assert_eq!(app.jobs.recorded_events().len(), before, "nothing written");

    // Lowering one, as the refusal says, makes room for exactly one.
    let lower = json!({"priority": "high", "why": "it can wait"});
    assert_eq!(set(&app, ADMIN, &ids[1], lower).await.0, StatusCode::OK);
    let (status, said) = set(&app, ADMIN, &waiting, raise.clone()).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(said["over_bound"], Value::Null, "{said}");
    assert_eq!(
        set(&app, ADMIN, &ids[1], raise).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn a_machines_alarm_enters_a_full_band_and_records_the_excess() {
    let app = app();
    full(&app).await;
    let over = json!({"count": 11, "max_open": 10});
    let (status, said) = file(&app, ALARM, 11, "critical").await;
    assert_eq!(status, StatusCode::CREATED, "{said}");
    assert_eq!(said["over_bound"], over, "{said}");
    let job = read(&app, said["id"].as_str().expect("id")).await;
    let list = changes(&job);
    assert_eq!(list.len(), 1, "{job}");
    assert_eq!(list[0]["over_bound"], over);
    assert_eq!(
        (&list[0]["from"], &list[0]["to"]),
        (&json!(800), &json!(800))
    );
    assert!(
        boss_jobs::priority::only_filed_over(&job["metadata"]),
        "{job}"
    );

    // And a machine's raise, on the record its move writes.
    let waiting = filed(&app, ADMIN, 12, "high").await;
    let raise = json!({"priority": "critical", "why": "it fired again"});
    let (status, said) = set(&app, ALARM, &waiting, raise).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let over = json!({"count": 12, "max_open": 10});
    assert_eq!(said["over_bound"], over, "{said}");
    let job = read(&app, &waiting).await;
    assert_eq!(changes(&job)[0]["over_bound"], over, "{job}");
    assert!(
        !boss_jobs::priority::only_filed_over(&job["metadata"]),
        "a raise is an act"
    );

    // The excess counts: a person is still refused.
    let (status, said) = file(&app, ADMIN, 13, "critical").await;
    assert_eq!(status, StatusCode::CONFLICT, "{said}");
    assert_eq!(said["open"], 12, "{said}");
}

/// Only an open backlog item counts or is refused: a car, an unlimited
/// band and a finished item leave the band as it was.
#[tokio::test]
async fn only_open_backlog_items_count_against_the_limit() {
    let app = app();
    let ids = full(&app).await;
    let car = open(&app).await;
    let raise = json!({"priority": "critical", "why": "w"});
    assert_eq!(set(&app, ADMIN, &car, raise).await.0, StatusCode::OK);
    filed(&app, ADMIN, 11, "high").await;
    let mut body = read(&app, &ids[3]).await;
    body["status"] = json!("cancelled");
    let (status, said) = send(&app, ADMIN, "PUT", &format!("/api/jobs/{}", ids[3]), body).await;
    assert!(status.is_success(), "{said}");
    filed(&app, ADMIN, 12, "critical").await;
}
