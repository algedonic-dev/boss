//! Every job read serves `priority` as its NUMBER with `priority_band`
//! beside it, and `GET /api/priority-bands` serves the registry.
//!
//! WHY (backlog 9ca42fe5, design 67f17da0 D5, car 2a — readers first,
//! 2026-12-06). David decided priority is a number and the words are
//! bands over it held in a registry (`infra/platform/priority-bands/`,
//! read by `boss_core::priority`). The car that makes the stored value a
//! number (2b) changes the door's grammar and deletes the enum; before
//! it can land without stranding a reader, every reader needs the band
//! on the wire already. So this car serves the band each stored word
//! migrates into — computed through the registry
//! (`boss_core::priority::band_of`), never a table of words.
//!
//! THE NUMBER (D1/D5, 2026-12-13). That car left `priority` the word it
//! always was. Every reader has read the number since, so the same reads
//! now serve it for every value: a packet set by the word `urgent` reads
//! 800, in band Critical.
//!
//! The reads held here are the ones that hand out a packet:
//! `GET /api/jobs` (whole, picked and the human-required view),
//! `GET /api/jobs/{id}` (whose `JobDetail` is also what the station
//! queue and the release door hand out), and the live landing feed.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_clock_client::{ClockClient, ClockNow, FixedClockClient};
use boss_core::job::{Job, JobId, JobStatus, Priority, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::InMemoryJobs;
use boss_jobs::JobsRepository;
use boss_jobs::http::{JobsApiState, router};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const URGENT: &str = "00000000-0000-0000-0000-0000000b0001";
const SCHEDULED: &str = "00000000-0000-0000-0000-0000000b0002";

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 6).expect("valid date")
}

fn reader(role: &str) -> User {
    User {
        id: format!("emp-{role}"),
        role: role.into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

fn packet(id: &str, priority: Priority) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).expect("uuid")),
        status: JobStatus::Open,
        ..Job::new(
            "ops-request",
            Subject::new("asset", "BOSSNET"),
            format!("{priority:?} packet"),
            "emp-david",
            priority,
            day(),
        )
    }
}

async fn app() -> Router {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Read, Resource::workflow(), Scope::All)
            .allow("guest", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let clock: Arc<dyn ClockClient> = Arc::new(FixedClockClient::new(ClockNow {
        now: day().and_hms_opt(12, 0, 0).expect("noon").and_utc(),
        simulated: true,
        epoch_start: None,
        epoch_end: None,
        paused: false,
        restart_in_progress: false,
        warp_factor: None,
    }));
    for (id, p) in [(URGENT, Priority::Urgent), (SCHEDULED, Priority::Scheduled)] {
        jobs.create_job(&packet(id, p)).await.expect("job");
    }
    router(JobsApiState::minimal(jobs, bus, publisher, policy, clock))
}

async fn get(app: &Router, uri: &str, role: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header(
                    "x-boss-user",
                    serde_json::to_string(&reader(role)).expect("user"),
                )
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    let status = resp.status();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let body: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
    (status, body)
}

fn critical() -> Value {
    json!({
        "name": "critical",
        "label": "Critical",
        "outranks_standard": true,
        "triggers_escalation": true,
        "first_dispatch_guard": true,
    })
}

fn standard() -> Value {
    json!({
        "name": "standard",
        "label": "Standard",
        "outranks_standard": false,
        "triggers_escalation": false,
        "first_dispatch_guard": false,
    })
}

/// Each row: its priority as the number, and the band beside it.
fn assert_rows_carry_their_band(rows: &[Value], read: &str) {
    let row = |id: &str| {
        rows.iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("{read}: no row {id} in {rows:?}"))
            .clone()
    };
    let (urgent, scheduled) = (row(URGENT), row(SCHEDULED));
    assert_eq!(urgent["priority"], 800, "{read}: the number itself");
    assert_eq!(urgent["priority_band"], critical(), "{read}");
    assert_eq!(scheduled["priority"], 100, "{read}");
    assert_eq!(scheduled["priority_band"], standard(), "{read}");
}

#[tokio::test]
async fn the_list_serves_each_rows_band_beside_its_number() {
    let app = app().await;
    for query in [
        "status=open",
        "status=open&full=true",
        "status=open&pick=title",
        "status=open&human_required_view=true",
    ] {
        let (status, body) = get(&app, &format!("/api/jobs?{query}"), "ceo").await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        let rows = body["data"].as_array().expect("data").clone();
        assert_rows_carry_their_band(&rows, query);
    }
}

#[tokio::test]
async fn the_packet_read_serves_its_band_beside_its_number() {
    let app = app().await;
    let (status, body) = get(&app, &format!("/api/jobs/{URGENT}"), "ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["priority"], 800);
    assert_eq!(body["priority_band"], critical());
}

#[tokio::test]
async fn the_live_feed_serves_each_rows_band_beside_its_number() {
    let app = app().await;
    let (status, body) = get(&app, "/api/jobs/live", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["recent"].as_array().expect("recent").clone();
    assert_rows_carry_their_band(&rows, "live");
}

/// `GET /api/priority-bands`: the registry as `boss_core::priority`
/// holds it, lowest floor first, each row with the ceiling its
/// neighbour gives it — so a surface explaining a priority reads the
/// rows rather than a copy of them.
#[tokio::test]
async fn the_registry_read_serves_every_band_with_its_range() {
    let app = app().await;
    let (status, body) = get(&app, "/api/priority-bands", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["max"], 1000);
    let bands = body["bands"].as_array().expect("bands");
    let names: Vec<&str> = bands.iter().filter_map(|b| b["name"].as_str()).collect();
    assert_eq!(names, ["standard", "high", "critical"]);
    let high = &bands[1];
    assert_eq!(
        (
            &high["floor"],
            &high["ceiling"],
            &high["default"],
            &high["version"]
        ),
        (&json!(400), &json!(699), &json!(500), &json!(1))
    );
    assert_eq!(high["label"], "High");
    assert!(high["meaning"].as_str().is_some_and(|m| !m.is_empty()));
    assert_eq!(
        bands[2]["migrates_from"],
        json!({"emergency": 900, "urgent": 800})
    );
    assert_eq!(bands[2]["ceiling"], 1000);
}

/// The bands are protocol data, read under the workflow read like
/// `/api/workflows`; a caller denied it is refused, never served an
/// empty registry that reads as "no bands".
#[tokio::test]
async fn the_registry_read_is_refused_to_a_caller_who_may_not_read_protocols() {
    let app = app().await;
    let (status, body) = get(&app, "/api/priority-bands", "guest").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
