//! `GET /api/stations/flow` — the drain rate `GET /api/stations/load`
//! says it is missing.
//!
//! `stations_load`'s own header: *"Depth is close to meaningless
//! without a drain rate — ten role queues each read exactly 48 the day
//! this was written and none was a bottleneck, they were a bug."* This
//! endpoint is that rate, and the contracts it has to keep are the
//! ones that stop it becoming a number the surface invented:
//!
//! 1. **Arrivals and departures come from the log, not a new stamp** —
//!    `step.ready.<kind>` and `step.done.<kind>`, the two events a
//!    step-waiting station's membership already turns on.
//! 2. **The window is wall clock and it is a filter, not a hint** — an
//!    event older than the window is not counted.
//! 3. **A station whose membership the log cannot be attributed to
//!    reports blind, with the clause that blinded it named** — never a
//!    zero, which would read as "nothing is waiting".
//! 4. **A countable station with no traffic reports zero** — absence is
//!    a fact, and it is the reading that says a queue is not draining.
//!
//! Those four are the `?basis=step-events` cube's. The DEFAULT basis,
//! `step-window-v1`, counts each station over the steps' own ready and
//! completion stamps, as the IT map does (design 7b8ed079, car 1): it
//! replays nothing, so the clause that blinds the cube does not blind it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::station_queue::{StationPredicate, StepMatch};
use boss_jobs::{InMemoryJobs, InMemoryStations, JobsRepository, StationKind, StationSpec};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use http_body_util::BodyExt;
use std::collections::BTreeMap;
use tower::ServiceExt;
use uuid::Uuid;

const JOB: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const STEP_A: &str = "11111111-0000-4000-8000-000000000001";
const STEP_B: &str = "22222222-0000-4000-8000-000000000002";
const STEP_OLD: &str = "33333333-0000-4000-8000-000000000003";

// SERIALISE THE REAL TYPE, never a copy of its wire shape (7c3649e2).
fn user_header(id: &str, role: &str) -> String {
    serde_json::to_string(&User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

/// The projected constraint station shape: `q.<role>.<step-kind>`.
fn constraint_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "q.platform-admin.task",
        "platform-admin — task",
        StationKind::Constraint,
        StationPredicate {
            status: Some(JobStatus::Open),
            step: Some(StepMatch {
                kind: Some("task".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                metadata_equals: BTreeMap::from([(
                    "authority_role".to_string(),
                    "platform-admin".to_string(),
                )]),
                ..Default::default()
            }),
            ..Default::default()
        },
        Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// A queue whose membership turns on Job metadata — the loading dock's
/// shape. Countable depth, uncountable flow.
fn dock_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "test-dock",
        "Test dock",
        StationKind::Group,
        StationPredicate {
            kind: Some("car-kind".into()),
            metadata_present: vec!["branch".into()],
            metadata_absent: vec!["train".into()],
            step: Some(StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                ..Default::default()
            }),
            ..Default::default()
        },
        Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// A countable station that saw no traffic at all in the window.
fn quiet_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "q.cto.sign-off",
        "cto — sign-off",
        StationKind::Constraint,
        StationPredicate {
            status: Some(JobStatus::Open),
            step: Some(StepMatch {
                kind: Some("sign-off".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                ..Default::default()
            }),
            ..Default::default()
        },
        Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

fn packet() -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
        status: JobStatus::Open,
        metadata: serde_json::json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            "a packet with obligations",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 1).unwrap(),
        )
    }
}

fn step(id: &str, status: StepStatus) -> Step {
    Step {
        id: StepId::from_uuid(Uuid::parse_str(id).unwrap()),
        spec_slug: Some("triage".into()),
        status,
        metadata: serde_json::json!({ "authority_role": "platform-admin" }),
        ..Step::new(
            JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
            "task",
            "Measure the claim",
            0,
        )
    }
}

fn step_event(kind: &str, step_id: &str, at: DateTime<Utc>) -> Event {
    Event {
        id: Uuid::new_v4(),
        timestamp: at,
        source: "jobs".into(),
        kind: kind.into(),
        payload: serde_json::json!({
            "job_id": JOB,
            "step_id": step_id,
            "kind": "task",
        }),
    }
}

async fn app() -> axum::Router {
    app_and_jobs().await.0
}

async fn app_and_jobs() -> (axum::Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let stations = Arc::new(InMemoryStations::new());
    for spec in [constraint_station(), dock_station(), quiet_station()] {
        stations.seed(spec).expect("station row lands");
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();

    let now = Utc::now();
    jobs.create_job_at(&packet(), now - Duration::hours(30), &[])
        .await
        .expect("packet lands");
    // Two obligations arrived inside the window; one of them was
    // served inside it. The third arrived before the window opened and
    // must not be counted.
    for (id, status, at) in [
        (STEP_A, StepStatus::Ready, now - Duration::hours(3)),
        (STEP_B, StepStatus::Completed, now - Duration::hours(2)),
        (STEP_OLD, StepStatus::Ready, now - Duration::hours(48)),
    ] {
        jobs.add_step_at(&step(id, status), at, &[])
            .await
            .expect("step lands");
    }
    jobs.record_events(&[
        step_event("step.ready.task", STEP_A, now - Duration::hours(3)),
        step_event("step.ready.task", STEP_B, now - Duration::hours(4)),
        step_event("step.done.task", STEP_B, now - Duration::hours(2)),
        step_event("step.ready.task", STEP_OLD, now - Duration::hours(48)),
        step_event("step.done.task", STEP_OLD, now - Duration::hours(47)),
    ])
    .await
    .expect("events record");

    let state = JobsApiState {
        stations: Some(stations),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: Utc::now(),
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        )
    };
    (router(state), jobs)
}

async fn flow(app: &axum::Router, query: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/stations/flow{}basis=step-events",
                    if query.is_empty() {
                        "?".to_owned()
                    } else {
                        format!("{query}&")
                    }
                ))
                .header("x-boss-user", user_header("emp-david", "operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

fn row<'a>(body: &'a serde_json::Value, station: &str) -> &'a serde_json::Value {
    body["data"]
        .as_array()
        .expect("data is a collection")
        .iter()
        .find(|r| r["station"] == station)
        .unwrap_or_else(|| panic!("no row for {station}"))
}

/// Contracts 1, 2 and 4, on one read.
#[tokio::test]
async fn a_countable_station_reports_what_the_log_recorded_inside_the_window() {
    let app = app().await;
    let body = flow(&app, "?window_hours=24").await;
    assert_eq!(body["window_hours"], 24);

    let busy = row(&body, "q.platform-admin.task");
    assert_eq!(busy["basis"], "step-events");
    // STEP_A and STEP_B arrived in the window; STEP_OLD did not.
    assert_eq!(busy["arrived"], 2, "arrivals inside the window");
    assert_eq!(busy["served"], 1, "departures inside the window");
    assert_eq!(busy["net"], 1, "the queue grew by one");
    assert!(busy["unavailable_reason"].is_null());

    // Absence is a fact: a countable queue with no traffic reads zero,
    // which is the reading that says it is not draining.
    let quiet = row(&body, "q.cto.sign-off");
    assert_eq!(quiet["basis"], "step-events");
    assert_eq!(quiet["arrived"], 0);
    assert_eq!(quiet["served"], 0);
}

/// Contract 3: blind is stated, never rendered as a zero.
#[tokio::test]
async fn a_station_the_log_cannot_be_attributed_to_names_the_clause() {
    let app = app().await;
    let body = flow(&app, "?window_hours=24").await;
    let dock = row(&body, "test-dock");
    assert_eq!(dock["basis"], "unavailable");
    assert!(dock["arrived"].is_null(), "no invented arrival count");
    assert!(dock["served"].is_null(), "no invented service count");
    assert!(dock["net"].is_null());
    assert!(
        dock["unavailable_reason"]
            .as_str()
            .expect("a named reason")
            .contains("metadata"),
        "the reason names the clause that blinded it"
    );
}

/// Contract 2, from the other side: widen the window and the older
/// pair enters the count. A window that did not filter would have read
/// the same both times.
#[tokio::test]
async fn a_wider_window_admits_the_older_traffic() {
    let app = app().await;
    let body = flow(&app, "?window_hours=72").await;
    let busy = row(&body, "q.platform-admin.task");
    assert_eq!(busy["arrived"], 3);
    assert_eq!(busy["served"], 2);
    assert_eq!(busy["net"], 1);
}

/// The default window is stated on the envelope rather than assumed by
/// the caller — a surface that renders "last 24h" has to be able to
/// read which window it actually got.
#[tokio::test]
async fn the_envelope_names_its_own_window() {
    let app = app().await;
    let body = flow(&app, "").await;
    assert!(
        body["window_hours"].as_i64().is_some_and(|h| h > 0),
        "the envelope names the window it counted"
    );
    assert!(
        body["since"].as_str().is_some(),
        "and the instant it opened"
    );
}

/// The DEFAULT basis, read with no `basis` named.
async fn counted(app: &axum::Router, query: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/stations/flow{query}"))
                .header("x-boss-user", user_header("emp-david", "operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

/// THE DEFAULT BASIS IS COUNTED OVER THE STEP RECORD (design 7b8ed079,
/// car 1's remainder, backlog 95a9eca2). Until this car the door's
/// default replayed the audit log into packet-membership spans — the
/// projection stale since 2026-10-30, which read every station
/// unavailable (b3572a26). It now counts what the IT map counts: an
/// arrival is a step that became ready at the station inside the window,
/// a departure (served) a step that completed there, and it reads no
/// membership history to do it. The metadata clause that blinds the
/// cube does not blind it, so the dock is counted rather than refused.
#[tokio::test]
async fn the_default_basis_counts_the_step_stamps_and_replays_nothing() {
    let (app, jobs) = app_and_jobs().await;
    // STEP_A became ready three hours ago; it is served an hour ago.
    let now = Utc::now();
    let served = Step {
        status: StepStatus::Completed,
        completed_at: Some(now - Duration::hours(1)),
        ..step(STEP_A, StepStatus::Ready)
    };
    jobs.update_step_at(&served, now - Duration::hours(1), &[])
        .await
        .expect("the step is served");

    let body = counted(&app, "?window_hours=24").await;
    assert_eq!(body["basis"], "step-window-v1", "{body}");
    assert_eq!(body["window_hours"], 24);
    assert!(body["since"].as_str().is_some() && body["as_of"].as_str().is_some());
    let busy = row(&body, "q.platform-admin.task");
    assert_eq!(busy["basis"], "step-window-v1", "{busy}");
    // STEP_A arrived and departed inside the day. STEP_B was born
    // completed with no ready flip and no completion stamp, and STEP_OLD
    // became ready two days ago: neither moved in this window.
    assert_eq!(busy["arrived"], 1, "{busy}");
    assert_eq!(busy["departed"], 1, "{busy}");
    assert_eq!(busy["served"], 1, "what departed is what was served");
    assert_eq!(busy["net"], 0);
    assert!(busy["unavailable_reason"].is_null());
    // The dock's Job-metadata clause blinds the cube; here it is read,
    // and the packet (not a car) never stood there.
    let dock = row(&body, "test-dock");
    assert_eq!(dock["basis"], "step-window-v1", "{dock}");
    assert_eq!(
        (&dock["arrived"], &dock["departed"]),
        (&0.into(), &0.into())
    );
    let quiet = row(&body, "q.cto.sign-off");
    assert_eq!(
        (&quiet["arrived"], &quiet["served"]),
        (&0.into(), &0.into())
    );

    // The window is a filter: three days admits STEP_OLD's arrival.
    let wide = counted(&app, "?window_hours=72").await;
    let busy = row(&wide, "q.platform-admin.task");
    assert_eq!(
        (&busy["arrived"], &busy["departed"]),
        (&2.into(), &1.into())
    );

    // The retired basis is refused by name, never answered as the default.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/stations/flow?basis=packet-membership-v1")
                .header("x-boss-user", user_header("emp-david", "operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // The map judges the same station on its own count.
    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/yard/regions?window=24h")
                .header("x-boss-user", user_header("emp-david", "operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let map: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(map["flow_as_of"], map["map_as_of"], "{map}");
    let machine = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|region| region["machines"].as_array().unwrap())
        .find(|machine| machine["id"] == "station:test-dock")
        .expect("the same evaluated station is on the map");
    assert_ne!(machine["state"], "unknown", "judged: {machine}");
}

// A GROUP IS COUNTED OVER ITS SUBTREE (backlog 42fed52a). The live floor
// judged /it/tree/engineering by engineering's own row, and that row was
// engineering's predicate alone — `tags_any: [station:engineering]`,
// which matched almost nothing — so on 2026-11-21 it read 0 arrived while
// gates inside it read 179, and every admission route was dashed "nothing
// crossed here". The queue read already holds a tree station's packets
// when its own predicate matches OR the step is addressed inside its
// subtree; the flow read now asks the same of the same tree.

const ENGINEERING: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
const GATES: &str = "a426acd5-4c77-4ec9-9686-c96cd59b53d7";
const VERDICTS: &str = "ebbae18b-5bee-468e-8be7-53aa54a91e87";

fn tree_station(
    name: &str,
    id: &str,
    parent: Option<&str>,
    predicate: StationPredicate,
) -> StationSpec {
    let mut s = StationSpec::draft(name, name, StationKind::Group, predicate, Utc::now());
    s.id = Some(id.into());
    s.parent = parent.map(Into::into);
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// Engineering, whose own predicate matches nothing here, holding
/// `gates` (every step of an open gate-run) and, when asked, `verdicts`
/// (the gate-run's verdict step) — so the verdict step is matched by
/// BOTH children. A backlog item's step is addressed `at: gates` and is
/// matched by no predicate at all.
async fn tree_app(with_verdicts: bool) -> axum::Router {
    let jobs = Arc::new(InMemoryJobs::new());
    let stations = Arc::new(InMemoryStations::new());
    let mut rows = vec![
        tree_station(
            "engineering",
            ENGINEERING,
            None,
            StationPredicate {
                tags_any: vec!["station:engineering".into()],
                ..Default::default()
            },
        ),
        tree_station(
            "gates",
            GATES,
            Some(ENGINEERING),
            StationPredicate {
                kind: Some("gate-run".into()),
                status: Some(JobStatus::Open),
                ..Default::default()
            },
        ),
    ];
    if with_verdicts {
        rows.push(tree_station(
            "verdicts",
            VERDICTS,
            Some(ENGINEERING),
            StationPredicate {
                kind: Some("gate-run".into()),
                step: Some(StepMatch {
                    slug: Some("record-verdict".into()),
                    status_in: vec![StepStatus::Ready, StepStatus::Active],
                    ..Default::default()
                }),
                ..Default::default()
            },
        ));
    }
    for spec in rows {
        stations.seed(spec).expect("station row lands");
    }
    let now = Utc::now();
    let run = Job {
        status: JobStatus::Open,
        ..Job::new(
            "gate-run",
            Subject::new("custom", "fix/a-branch"),
            "a gate-run",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
        )
    };
    let item = Job {
        status: JobStatus::Open,
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            "an item built at the gates",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 11, 21).unwrap(),
        )
    };
    // Each step becomes ready and is served inside the day.
    for (job, slug, metadata, ready, done) in [
        (&run, "launched", serde_json::json!({}), 4, 3),
        (&run, "record-verdict", serde_json::json!({}), 3, 2),
        (&item, "build", serde_json::json!({"at": "gates"}), 3, 1),
    ] {
        if jobs.get_job(&job.id).await.expect("read").is_none() {
            jobs.create_job_at(job, now - Duration::hours(30), &[])
                .await
                .expect("packet lands");
        }
        let ready_step = Step {
            spec_slug: Some(slug.into()),
            status: StepStatus::Ready,
            metadata,
            ..Step::new(job.id, "task", slug, 0)
        };
        jobs.add_step_at(&ready_step, now - Duration::hours(ready), &[])
            .await
            .expect("step lands");
        let served = Step {
            status: StepStatus::Completed,
            completed_at: Some(now - Duration::hours(done)),
            ..ready_step
        };
        jobs.update_step_at(&served, now - Duration::hours(done), &[])
            .await
            .expect("the step is served");
    }

    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    router(JobsApiState {
        stations: Some(stations),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now,
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
        )
    })
}

fn moved(row: &serde_json::Value) -> (u64, u64) {
    (
        row["arrived"].as_u64().unwrap_or_else(|| panic!("{row}")),
        row["departed"].as_u64().unwrap_or_else(|| panic!("{row}")),
    )
}

/// The group whose own predicate matches nothing reads what crossed its
/// child, plus the step addressed inside it — never the 0 that dashed
/// every admission route on the floor.
#[tokio::test]
async fn a_group_whose_own_predicate_matches_nothing_counts_its_childs_steps() {
    let app = tree_app(false).await;
    let body = counted(&app, "?window_hours=24").await;
    let gates = row(&body, "gates");
    // THE LEAF IS UNCHANGED: its own predicate alone, as before this car
    // — both gate-run steps, and not the item addressed to it.
    assert_eq!(moved(gates), (2, 2), "{gates}");
    let engineering = row(&body, "engineering");
    assert_eq!(engineering["basis"], "step-window-v1", "{engineering}");
    assert!(engineering["unavailable_reason"].is_null());
    // gates' two steps, and the item's step addressed `at: gates`.
    assert_eq!(moved(engineering), (3, 3), "{engineering}");
    assert_eq!(engineering["served"], 3);
    assert_eq!(engineering["net"], 0);
}

/// A step two children both admit crossed the group once. A client sum
/// of the children's rows would read four; the record says three.
#[tokio::test]
async fn a_step_matched_by_two_children_is_counted_once_at_the_group() {
    let app = tree_app(true).await;
    let body = counted(&app, "?window_hours=24").await;
    assert_eq!(moved(row(&body, "gates")), (2, 2));
    assert_eq!(moved(row(&body, "verdicts")), (1, 1));
    let engineering = row(&body, "engineering");
    assert_eq!(moved(engineering), (3, 3), "{engineering}");
}
