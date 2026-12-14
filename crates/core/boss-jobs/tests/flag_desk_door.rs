//! `GET /api/flags/desk/{person}` — a flag reaches the desk of the
//! first seated person up its job's station line, else every holder of
//! the root's authority role (design 59728673 car 2, backlog 274148b2).
//!
//! The first test is the item's own success test: "with only David
//! seated (at Algedonic), every flagged job appears on his desk within
//! one read, and none needs a fake step" — met with no seat write, by
//! the D4 fallback. The second pins that seating someone lower in the
//! tree re-routes a flag from the data alone (D4), and the third that a
//! roster which cannot answer seats is a 503, never an empty desk.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::flag_desk::Seat;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::owner_resolution::RosterLookup;
use boss_jobs::registry::{InMemoryWorkflows, WorkflowStatus};
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::stations::{
    InMemoryStations, StationKind, StationMode, StationRegistry, StationSpec,
};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::{AccessTier, Action, Resource, Scope, User};
use boss_policy_client::{FakePolicyClient, PolicyClient};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const AT_REVIEW: &str = "00000000-0000-4000-8000-0000000d5c01";
const NO_STEP: &str = "00000000-0000-4000-8000-0000000d5c02";

/// The roster as people-api answers it: who holds a role, and who is
/// seated where. `seats: None` is a roster that does not serve seats.
struct Roster {
    admins: Vec<String>,
    seats: Mutex<Option<Vec<Seat>>>,
}

#[async_trait]
impl RosterLookup for Roster {
    async fn active_holders(&self, role: &str) -> Result<Vec<String>, String> {
        Ok(if role == "platform-admin" {
            self.admins.clone()
        } else {
            Vec::new()
        })
    }
    async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
        Ok(self.admins.iter().any(|a| a == id))
    }
    async fn seated(&self) -> Result<Vec<Seat>, String> {
        self.seats
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "people-api did not answer".to_string())
    }
}

fn user(id: &str, role: &str) -> User {
    User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: Some("it".into()),
    }
}

fn row(name: &str, id: &str, parent: Option<&str>) -> StationSpec {
    let mut s = StationSpec::draft(
        name,
        name,
        StationKind::Group,
        StationPredicate {
            tags_any: vec![format!("station:{name}")],
            ..Default::default()
        },
        chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
    );
    s.status = WorkflowStatus::Active;
    s.id = Some(id.into());
    s.parent = parent.map(str::to_string);
    s.mode = Some(StationMode::Standing);
    s
}

async fn build_app(roster: Arc<Roster>) -> (Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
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
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let stations = Arc::new(InMemoryStations::new());
    let actor = ActorId::automation("flag-desk-fixture");
    for spec in [
        row("algedonic", "id-root", None),
        row("engineering", "id-eng", Some("id-root")),
        row("review", "id-review", Some("id-eng")),
    ] {
        stations
            .publish_declared(spec, &actor, chrono::Utc::now())
            .await
            .unwrap();
    }
    let mut state = JobsApiState::minimal(
        jobs.clone(),
        bus.clone(),
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    );
    state.roster = Some(roster);
    state.stations = Some(stations);
    // No protocol row for the fixture's kind: a job with no live step
    // walks from the root, as `line_of` does for no station.
    state.kind_registry = Some(Arc::new(InMemoryWorkflows::new()));
    (router(state), jobs)
}

async fn send(
    app: &Router,
    who: &User,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", serde_json::to_string(who).unwrap())
                .body(match body {
                    Some(b) => Body::from(b.to_string()),
                    None => Body::empty(),
                })
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, v)
}

/// A packet, with a live step queued at `at` when one is given.
async fn seed(jobs: &Arc<InMemoryJobs>, id: &str, at: Option<&str>) {
    let job = Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        status: JobStatus::Open,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "A job that owes a person a decision",
            "emp-1",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 13).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    if let Some(at) = at {
        let mut build = Step::new(job.id, "task", "Build the change", 0);
        build.spec_slug = Some("build".into());
        build.status = StepStatus::Active;
        build.metadata = json!({ "at": at });
        jobs.add_step(&build).await.unwrap();
    }
}

async fn flag(app: &Router, id: &str, question: &str) {
    let (status, body) = send(
        app,
        &user("agent-claude", "platform-admin"),
        "POST",
        &format!("/api/jobs/{id}/flags"),
        Some(json!({
            "question": question,
            "context_md": "Measured on the record.",
            "proposal": "Do the obvious thing.",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

async fn desk(app: &Router, person: &str) -> (StatusCode, Value) {
    send(
        app,
        &user("emp-david", "platform-admin"),
        "GET",
        &format!("/api/flags/desk/{person}"),
        None,
    )
    .await
}

fn questions(body: &Value) -> Vec<String> {
    body["flags"]
        .as_array()
        .unwrap_or_else(|| panic!("no flags list: {body}"))
        .iter()
        .map(|r| r["flag"]["question"].as_str().unwrap_or("").to_string())
        .collect()
}

// The item's success test. Only David is on the roster, seated nowhere,
// holding platform-admin: every flagged job — one standing at a deep
// station, one with no live step at all — is on his desk in one read,
// oldest first, each with its age and routed by the fallback. Nobody
// else's desk shows them.
#[tokio::test]
async fn with_only_david_every_flagged_job_is_on_his_desk_in_one_read() {
    let roster = Arc::new(Roster {
        admins: vec!["emp-david".into()],
        seats: Mutex::new(Some(Vec::new())),
    });
    let (app, jobs) = build_app(roster).await;
    seed(&jobs, AT_REVIEW, Some("id-review")).await;
    seed(&jobs, NO_STEP, None).await;
    flag(&app, AT_REVIEW, "first: plan A steps 5-7 on w-4?").await;
    flag(&app, NO_STEP, "second: an audit_log retention policy?").await;

    let (status, body) = desk(&app, "emp-david").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2, "{body}");
    assert_eq!(
        questions(&body),
        vec![
            "first: plan A steps 5-7 on w-4?".to_string(),
            "second: an audit_log retention policy?".to_string()
        ],
        "oldest first"
    );
    for r in body["flags"].as_array().unwrap() {
        assert_eq!(r["routed"]["by"], "fallback", "{r}");
        assert!(r["age_seconds"].as_i64().is_some(), "an age: {r}");
    }
    assert_eq!(
        body["flags"][0]["routed"]["walked_from"], "review",
        "the walk starts at the live step's station"
    );
    assert_eq!(
        body["flags"][1]["routed"]["walked_from"], "algedonic",
        "a job with no live step and no protocol owner walks from the root"
    );

    let (status, other) = desk(&app, "emp-nobody").await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["count"], 0, "{other}");
}

// D4: seating a person at a station on the job's line takes the flag to
// their desk and off the fallback's, with no write to the job; a flag
// whose line does not pass their station stays where it was.
#[tokio::test]
async fn seating_a_person_lower_in_the_tree_re_routes_the_flag() {
    let roster = Arc::new(Roster {
        admins: vec!["emp-david".into()],
        seats: Mutex::new(Some(Vec::new())),
    });
    let (app, jobs) = build_app(roster.clone()).await;
    seed(&jobs, AT_REVIEW, Some("id-review")).await;
    seed(&jobs, NO_STEP, None).await;
    flag(&app, AT_REVIEW, "at review").await;
    flag(&app, NO_STEP, "at the root").await;

    *roster.seats.lock().unwrap() = Some(vec![Seat {
        person: "emp-lead".into(),
        stations: vec!["engineering".into()],
    }]);

    let (status, lead) = desk(&app, "emp-lead").await;
    assert_eq!(status, StatusCode::OK, "{lead}");
    assert_eq!(questions(&lead), vec!["at review".to_string()]);
    assert_eq!(lead["flags"][0]["routed"]["by"], "seat");
    assert_eq!(lead["flags"][0]["routed"]["seated_at"], "engineering");

    let (_, david) = desk(&app, "emp-david").await;
    assert_eq!(questions(&david), vec!["at the root".to_string()]);
}

// Builder rule 21.2: a roster that cannot say who is seated is not a
// roster where nobody is — the desk refuses rather than route every flag
// to the fallback.
#[tokio::test]
async fn a_roster_that_cannot_answer_seats_is_a_503_never_an_empty_desk() {
    let roster = Arc::new(Roster {
        admins: vec!["emp-david".into()],
        seats: Mutex::new(None),
    });
    let (app, jobs) = build_app(roster).await;
    seed(&jobs, AT_REVIEW, Some("id-review")).await;
    flag(&app, AT_REVIEW, "anything").await;
    let (status, body) = desk(&app, "emp-david").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"].as_str().unwrap_or("").contains("seats"),
        "{body}"
    );
}
