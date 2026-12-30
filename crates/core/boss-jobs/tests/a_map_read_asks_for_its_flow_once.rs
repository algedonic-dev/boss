//! HOW OFTEN the IT map pays for its flow read (backlog 29f7e897).
//!
//! Measured live 2026-10-19 04:47-05:02Z: in fifteen minutes the regions
//! and borders reads ran 59 times each at 7-99 s, the step-flow cube
//! logged 87 executions over a second (467 s in all, max 53.7 s) AFTER
//! its per-execution repair (17959b76), and the yard's per-map-read
//! warning fired 176 times — 118 page reads and ~58 mover readings. Each
//! map read ran the cube twice, once per window, and the mover's reading
//! ran it twice more to discard both: its placement reads station
//! MEMBERSHIP, never `served`.
//!
//! From item ab09f1af's car 2 until design 7b8ed079 the map counted flow
//! on a replayed packet-membership basis. Since that design's car 1
//! (2026-11-10) it counts each station's flow over the steps that became
//! ready and completed in its windows, in its own pass, because the
//! membership projection had been stale since 2026-10-30; car 2 deleted
//! the replay, its tables and its doors, so there is no history read
//! left for the map to start.
//!
//! What this pins, on the in-memory adapter:
//!
//! 1. **State reads never start or await history.** Regions and borders
//!    never read the step-events cube, and date their flow at their own
//!    instant.
//! 2. **The mover asks for no flow at all.** It places packets by the
//!    same partition, so its reading is the full read's reading.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router_shared, run_mover};
use boss_jobs::moves::{InMemoryMoves, MovesFeed};
use boss_jobs::station_queue::{StationPredicate, StepMatch};
use boss_jobs::stations::InMemoryStations;
use boss_jobs::{InMemoryJobs, JobsRepository, StationKind, StationSpec};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

const JOB: &str = "aaaaaaaa-0000-4000-8000-0000000029f7";
/// Served an hour ago: this window.
const NOW_ONLY: &str = "11111111-0000-4000-8000-0000000029f7";
/// Served thirty hours ago: the previous window.
const PREVIOUS_ONLY: &str = "22222222-0000-4000-8000-0000000029f7";
/// Served sixty hours ago: neither window.
const TOO_OLD: &str = "33333333-0000-4000-8000-0000000029f7";
/// Served in BOTH windows — re-promoted and completed again. One
/// obligation in the wider window, so the previous window does not
/// count it: the subtraction the two reads did, kept exactly.
const BOTH: &str = "44444444-0000-4000-8000-0000000029f7";
/// Standing at the station now, so the marshalling region has a member.
const STANDING: &str = "55555555-0000-4000-8000-0000000029f7";

fn user_header(role: &str) -> String {
    serde_json::to_string(&User {
        id: "emp-david".to_string(),
        role: role.to_string(),
        access_tier: AccessTier::User,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

/// The live `q.platform-admin.task` in miniature: every ready task.
fn task_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "q.platform-admin.task",
        "Ready tasks",
        StationKind::Constraint,
        StationPredicate {
            status: Some(JobStatus::Open),
            step: Some(StepMatch {
                kind: Some("task".into()),
                status_in: vec![StepStatus::Ready],
                ..Default::default()
            }),
            ..Default::default()
        },
        Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

fn step(id: &str, slug: &str, status: StepStatus) -> Step {
    Step {
        id: StepId::from_uuid(Uuid::parse_str(id).unwrap()),
        spec_slug: Some(slug.into()),
        status,
        ..Step::new(
            JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
            "task",
            slug,
            0,
        )
    }
}

fn done(step_id: &str, at: DateTime<Utc>) -> Event {
    Event {
        id: Uuid::new_v4(),
        timestamp: at,
        source: "jobs".into(),
        kind: "step.done.task".into(),
        payload: serde_json::json!({ "job_id": JOB, "step_id": step_id, "kind": "task" }),
    }
}

/// One open ship-a-change packet whose task steps were served at the
/// instants the constants name — so the step-events cube COULD count
/// them, and a map that still asked it would draw a number — one task
/// still standing, and the platform protocols in the registry so the
/// inbound line can be drawn.
async fn state() -> (
    Arc<JobsApiState<InMemoryJobs, RecordingEventBus>>,
    Arc<InMemoryJobs>,
) {
    let jobs = Arc::new(InMemoryJobs::new());
    let now = Utc::now();
    let packet = Job {
        id: JobId::from_uuid(Uuid::parse_str(JOB).unwrap()),
        status: JobStatus::Open,
        ..Job::new(
            "ship-a-change",
            Subject::new("custom", "bosspipeline"),
            "a car whose tasks drain",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
        )
    };
    jobs.create_job_at(&packet, now - Duration::hours(72), &[])
        .await
        .unwrap();
    for (id, slug, status) in [
        (NOW_ONLY, "now-only", StepStatus::Completed),
        (PREVIOUS_ONLY, "previous-only", StepStatus::Completed),
        (TOO_OLD, "too-old", StepStatus::Completed),
        (BOTH, "both", StepStatus::Completed),
        (STANDING, "standing", StepStatus::Ready),
    ] {
        jobs.add_step_at(&step(id, slug, status), now - Duration::hours(72), &[])
            .await
            .unwrap();
    }
    jobs.record_events(&[
        done(NOW_ONLY, now - Duration::hours(1)),
        done(PREVIOUS_ONLY, now - Duration::hours(30)),
        done(TOO_OLD, now - Duration::hours(60)),
        done(BOTH, now - Duration::hours(30)),
        done(BOTH, now - Duration::hours(1)),
    ])
    .await
    .unwrap();

    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    for spec in boss_jobs::registry::seedable_platform_workflows() {
        kinds.seed(spec).expect("seed platform kind");
    }
    let stations = Arc::new(InMemoryStations::new());
    stations
        .seed(task_station())
        .expect("seed the task station");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("operator", Action::Read, Resource::estate(), Scope::All)
            .allow("own", Action::Read, Resource::job(), Scope::Self_)
            .allow(
                "outside",
                Action::Read,
                Resource::job(),
                Scope::Department("ops".into()),
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        stations: Some(stations),
        kind_registry: Some(kinds as Arc<dyn boss_jobs::WorkflowRegistry>),
        yard_moves: Some(Arc::new(MovesFeed::new(Arc::new(InMemoryMoves::new())))),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (Arc::new(state), jobs)
}

async fn get(app: &axum::Router, uri: &str) -> Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("x-boss-user", user_header("operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn regions_and_borders_share_one_completed_map_reading() {
    let (state, jobs) = state().await;
    let app = router_shared(state);
    let regions = get(&app, "/api/yard/regions?window=24h").await;
    let car = JobId::from_uuid(Uuid::parse_str(JOB).unwrap());
    let steps_after_regions = jobs.steps_reads(&car);
    jobs.fail_jobs_list("ship-a-change", 0);

    // Judge the actual shared-read behavior before the new wire field:
    // a second independent build hits the injected list refusal (500).
    let borders = get(&app, "/api/yard/borders?window=24h").await;
    assert_eq!(
        jobs.steps_reads(&car),
        steps_after_regions,
        "borders must reuse the completed paired map, not read car steps again"
    );
    assert!(
        regions["map_as_of"].as_str().is_some(),
        "a completed map must retain its actual reading instant: {regions}"
    );
    assert_eq!(borders["map_as_of"], regions["map_as_of"]);
}

#[tokio::test(start_paused = true)]
async fn a_stale_map_keeps_its_reading_and_names_a_failed_refresh_on_both_surfaces() {
    let (state, jobs) = state().await;
    let app = router_shared(state);
    let regions = get(&app, "/api/yard/regions?window=24h").await;
    let borders = get(&app, "/api/yard/borders?window=24h").await;
    assert!(regions["map_as_of"].as_str().is_some(), "{regions}");
    assert_eq!(regions["map_as_of"], borders["map_as_of"]);
    jobs.fail_jobs_list("ship-a-change", 0);
    tokio::time::advance(StdDuration::from_secs(31)).await;
    let stale = get(&app, "/api/yard/regions?window=24h").await;
    assert_eq!(stale["map_as_of"], regions["map_as_of"]);
    assert_eq!(
        stale["regions"], regions["regions"],
        "refresh must not erase the good counts"
    );
    let failed = tokio::time::timeout(StdDuration::from_secs(2), async {
        loop {
            let reading = get(&app, "/api/yard/regions?window=24h").await;
            if reading["map_refresh_error"].as_str().is_some() {
                break reading;
            }
            tokio::time::sleep(StdDuration::from_millis(10)).await;
        }
    })
    .await
    .expect("stale success must expose the refused refresh, not silently hide it");
    let reason = failed["map_refresh_error"].as_str().unwrap();
    assert!(
        reason.contains("ship-a-change list at offset 0 unreadable (injected by fail_jobs_list)"),
        "{failed}"
    );
    assert_eq!(failed["map_as_of"], regions["map_as_of"]);
    assert_eq!(failed["regions"], regions["regions"]);
    let stale_borders = get(&app, "/api/yard/borders?window=24h").await;
    assert_eq!(stale_borders["map_as_of"], borders["map_as_of"]);
    assert_eq!(stale_borders["borders"], borders["borders"]);
    assert_eq!(
        stale_borders["map_refresh_error"],
        failed["map_refresh_error"]
    );
}

async fn map_as(app: &axum::Router, uri: &str, user: &Value) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("x-boss-user", user.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_completed_map_is_not_shared_across_window_scope_caller_or_full_user() {
    let operator: Value = serde_json::from_str(&user_header("operator")).unwrap();
    let owner: Value = serde_json::from_str(&user_header("own")).unwrap();
    let mut another_caller = operator.clone();
    another_caller["id"] = serde_json::json!("emp-other");
    let mut changed_user = operator.clone();
    changed_user["direct_report_ids"] = serde_json::json!(["emp-report"]);
    for (case, uri, user) in [
        ("window", "/api/yard/borders?window=48h", operator),
        ("translated scope", "/api/yard/borders?window=24h", owner),
        (
            "actual caller",
            "/api/yard/borders?window=24h",
            another_caller,
        ),
        ("full user", "/api/yard/borders?window=24h", changed_user),
    ] {
        let (state, jobs) = state().await;
        let app = router_shared(state);
        let warm = get(&app, "/api/yard/regions?window=24h").await;
        assert!(warm["map_as_of"].as_str().is_some(), "{case}: {warm}");
        jobs.fail_jobs_list("ship-a-change", 0);
        let (status, unavailable) = tokio::time::timeout(
            StdDuration::from_secs(2),
            map_as(&app, uri, &user),
        )
        .await
        .expect(
            "a completed cold refusal must return its cause without waiting through cache backoff",
        );
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{case}: {unavailable}"
        );
        assert!(unavailable["map_as_of"].is_null(), "{case}: {unavailable}");
        assert!(
            unavailable["why"]
                .as_str()
                .unwrap()
                .contains("ship-a-change list at offset 0 unreadable (injected by fail_jobs_list)"),
            "a distinct {case} must expose its own failed read, never the other key's map: {unavailable}"
        );
    }
}

#[tokio::test]
async fn a_denied_map_caller_cannot_reuse_a_privileged_completed_map() {
    let (state, jobs) = state().await;
    let app = router_shared(state);
    let warm = get(&app, "/api/yard/regions?window=24h").await;
    assert!(warm["map_as_of"].as_str().is_some(), "{warm}");
    let car = JobId::from_uuid(Uuid::parse_str(JOB).unwrap());
    let before = jobs.steps_reads(&car);
    jobs.fail_jobs_list("ship-a-change", 0);
    let denied: Value = serde_json::from_str(&user_header("no-grant")).unwrap();
    let (status, map) = map_as(&app, "/api/yard/regions?window=24h", &denied).await;
    assert_eq!(status, StatusCode::OK, "{map}");
    assert!(
        map["regions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["name"] != "sensors")
            .all(|r| r["count"] == 0),
        "denied scope is an empty map, never a privileged cached count: {map}"
    );
    assert_eq!(
        jobs.steps_reads(&car),
        before,
        "denied scope reads no car steps"
    );
    let sensors = map["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "sensors")
        .unwrap();
    assert!(
        sensors["count"].is_null(),
        "unread telemetry must not become an invented zero: {sensors}"
    );
}

struct ChangingPolicy(std::sync::RwLock<Arc<FakePolicyClient>>);

#[async_trait::async_trait]
impl PolicyClient for ChangingPolicy {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<boss_policy_client::Decision, boss_policy_client::PolicyClientError> {
        let policy = self.0.read().unwrap().clone();
        policy.check(user, action, resource).await
    }

    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<boss_policy_client::Predicate, boss_policy_client::PolicyClientError> {
        let policy = self.0.read().unwrap().clone();
        policy.scope_predicate(user, resource).await
    }
}

#[tokio::test]
async fn a_cached_map_reauthorizes_the_same_user_and_separates_changed_estate_grants() {
    let (state, jobs) = state().await;
    let full = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("operator", Action::Read, Resource::estate(), Scope::All)
            .build(),
    );
    let policy = Arc::new(ChangingPolicy(std::sync::RwLock::new(full.clone())));
    let state = Arc::new(JobsApiState {
        policy: policy.clone(),
        ..Arc::try_unwrap(state).ok().unwrap()
    });
    let app = router_shared(state);
    let warm = get(&app, "/api/yard/regions?window=24h").await;
    assert!(warm["map_as_of"].as_str().is_some(), "{warm}");
    jobs.fail_jobs_list("ship-a-change", 0);

    // Identical User and job scope, changed estate grant: a distinct
    // snapshot must be built, rather than leaking the former estate map.
    *policy.0.write().unwrap() = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let operator: Value = serde_json::from_str(&user_header("operator")).unwrap();
    let (status, unread) = map_as(&app, "/api/yard/borders?window=24h", &operator).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{unread}");
    assert!(unread["map_as_of"].is_null(), "{unread}");
    assert!(
        unread["why"]
            .as_str()
            .unwrap()
            .contains("ship-a-change list at offset 0 unreadable")
    );

    // Revoking read authority on the very same cached identity must
    // take effect before any cache hit is served.
    *policy.0.write().unwrap() = Arc::new(FakePolicyClient::builder().build());
    let denied = get(&app, "/api/yard/regions?window=24h").await;
    assert!(
        denied["regions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["name"] != "sensors")
            .all(|r| r["count"] == 0)
    );
    assert!(
        denied["regions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "sensors")
            .unwrap()["count"]
            .is_null()
    );

    *policy.0.write().unwrap() = full;
    let restored = get(&app, "/api/yard/borders?window=24h").await;
    assert_eq!(restored["map_as_of"], warm["map_as_of"]);
}

struct HeldMapPolicy {
    rows: FakePolicyClient,
    job_reads: std::sync::atomic::AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl PolicyClient for HeldMapPolicy {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<boss_policy_client::Decision, boss_policy_client::PolicyClientError> {
        self.rows.check(user, action, resource).await
    }

    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<boss_policy_client::Predicate, boss_policy_client::PolicyClientError> {
        if user.id == "emp-david"
            && resource.as_str() == "job"
            && self
                .job_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
        {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.rows.scope_predicate(user, resource).await
    }
}

#[tokio::test(start_paused = true)]
async fn a_cold_map_still_building_after_25_seconds_is_not_an_outage() {
    let (state, _) = state().await;
    let policy = Arc::new(HeldMapPolicy {
        rows: FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("operator", Action::Read, Resource::estate(), Scope::All)
            .build(),
        job_reads: std::sync::atomic::AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let state = Arc::new(JobsApiState {
        policy: policy.clone(),
        ..Arc::try_unwrap(state).ok().unwrap()
    });
    let app = router_shared(state);
    let user: Value = serde_json::from_str(&user_header("operator")).unwrap();
    let first_app = app.clone();
    let first_user = user.clone();
    let first = tokio::spawn(async move {
        map_as(&first_app, "/api/yard/regions?window=24h", &first_user).await
    });
    tokio::time::timeout(StdDuration::from_secs(1), policy.entered.notified())
        .await
        .expect("the owned map build must reach its held policy read");
    let mut other = user;
    other["id"] = serde_json::json!("emp-other");
    let (status, other_map) = map_as(&app, "/api/yard/regions?window=24h", &other).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "another caller is not blocked: {other_map}"
    );
    assert!(other_map["map_as_of"].as_str().is_some());
    tokio::time::advance(StdDuration::from_secs(26)).await;
    let (status, pending) = first.await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{pending}");
    assert_eq!(pending["state"], "building");
    assert!(pending["map_as_of"].is_null());
    assert!(
        pending["why"]
            .as_str()
            .unwrap()
            .contains("map reading pending"),
        "{pending}"
    );
    policy.release.notify_one();
    let ready = get(&app, "/api/yard/regions?window=24h").await;
    assert!(
        ready["map_as_of"].as_str().is_some(),
        "the background task survived waiter timeout: {ready}"
    );
    let borders = get(&app, "/api/yard/borders?window=24h").await;
    assert_eq!(borders["map_as_of"], ready["map_as_of"]);
}

fn region<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["regions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no region {name} in {v}"))
}

/// A cold history scan must not sit on the page's state endpoints — and
/// since design 7b8ed079 car 1 none is asked: the map counts its flow
/// over the step record in its own pass, so even a cold read answers a
/// counted flow, dated at the map's own instant.
#[tokio::test]
async fn regions_and_borders_do_not_start_or_wait_for_a_cold_flow() {
    let (state, _jobs) = state().await;
    let app = router_shared(state);
    for uri in ["/api/yard/regions", "/api/yard/borders"] {
        let value = tokio::time::timeout(StdDuration::from_secs(2), get(&app, uri))
            .await
            .expect("state read is independent of the history snapshot");
        assert!(value["flow_as_of"].is_string(), "{value}");
        assert_eq!(
            value["flow_as_of"], value["map_as_of"],
            "the flow is counted in the map's own pass: {value}"
        );
    }
}

/// Neither state endpoint reads membership history or the step-events
/// cube: the map counts its own flow over the step record (design
/// 7b8ed079 car 1), so every station is judged on that count.
#[tokio::test]
async fn the_map_asks_neither_membership_history_nor_the_step_cube() {
    let (state, jobs) = state().await;
    let app = router_shared(state);
    let v = get(&app, "/api/yard/regions").await;
    let station = region(&v, "marshalling")["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "station:q.platform-admin.task")
        .cloned()
        .unwrap_or_else(|| panic!("no task station machine in {v}"));
    assert_ne!(
        station["state"], "unknown",
        "the station is judged on its counted flow: {station}"
    );

    // Borders shares the regions read, and neither reads the cube.
    let b = get(&app, "/api/yard/borders").await;
    assert_eq!(jobs.flow_cube_passes(), 0, "the map never reads the cube");
    // And both say WHEN the flow was counted — one instant, the map's own.
    assert_eq!(v["flow_as_of"], v["map_as_of"], "{v}");
    assert_eq!(
        v["flow_as_of"], b["flow_as_of"],
        "the two answers name the one reading"
    );
}

/// Concurrent state reads share the completed reading without running
/// history (design 7b8ed079, car 1). Cache single-flight controls
/// separately cover the refresh.
#[tokio::test]
async fn concurrent_map_reads_share_completed_flow_without_history() {
    let (state, _jobs) = state().await;
    let app = router_shared(state);
    let reads = (0..4).map(|i| {
        let app = app.clone();
        async move {
            let uri = if i % 2 == 0 {
                "/api/yard/regions"
            } else {
                "/api/yard/borders"
            };
            let value = get(&app, uri).await;
            assert_eq!(value["flow_as_of"], value["map_as_of"], "{value}");
            value["flow_as_of"].clone()
        }
    });
    let instants = futures::future::join_all(reads).await;
    assert!(
        instants.windows(2).all(|w| w[0] == w[1]),
        "four concurrent reads share one reading: {instants:?}"
    );
}

/// The mover's reading places packets by station membership and never
/// reads `served`, so it never pays for a flow read — and it still reads
/// the marshalling region, so nothing there waits to be judged later.
#[tokio::test]
async fn the_mover_places_packets_without_reading_the_flow() {
    let (state, jobs) = state().await;
    let feed = state.yard_moves.clone().expect("the record is wired");
    let (cancel, cancelled) = tokio::sync::watch::channel(false);
    let mover = tokio::spawn(run_mover(state, cancelled));
    let mut status = feed.status();
    for _ in 0..200 {
        if status.state != "starting" {
            break;
        }
        tokio::time::sleep(StdDuration::from_millis(25)).await;
        status = feed.status();
    }
    cancel.send(true).unwrap();
    mover.await.unwrap();
    assert_eq!(status.state, "recording", "{status:?}");
    assert!(
        !status.why.contains("marshalling"),
        "the marshalling region was read: {status:?}"
    );
    assert_eq!(
        jobs.flow_cube_passes(),
        0,
        "the mover reads no flow: {status:?}"
    );
}

/// A packet of `kind` that closed yesterday, with one completed step.
async fn closed_packet(jobs: &InMemoryJobs, kind: &str, metadata: Value) -> JobId {
    let now = Utc::now();
    let packet = Job {
        status: JobStatus::Closed,
        closed_on: Some((now - Duration::hours(20)).date_naive()),
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "bosspipeline"),
            "a packet that closed yesterday",
            "emp-david",
            Priority::Standard,
            (now - Duration::hours(30)).date_naive(),
        )
    };
    jobs.create_job_at(&packet, now - Duration::hours(30), &[])
        .await
        .unwrap();
    let done = Step {
        status: StepStatus::Completed,
        ..Step::new(packet.id, "task", "done", 0)
    };
    jobs.add_step_at(&done, now - Duration::hours(30), &[])
        .await
        .unwrap();
    packet.id
}

/// The packets only a map's own lists carry, two of each: closed cars,
/// closed inbound items, arrived trains and closed publish packets.
async fn closed_packets(jobs: &InMemoryJobs) -> Vec<(&'static str, JobId)> {
    let mut out = Vec::new();
    for (kind, metadata) in [
        ("ship-a-change", serde_json::json!({})),
        ("backlog-item", serde_json::json!({})),
        ("pr-train", serde_json::json!({ "outcome": "arrived" })),
        (
            boss_jobs::regions::PUBLISH_KIND,
            serde_json::json!({ "outcome": "published" }),
        ),
    ] {
        for _ in 0..2 {
            out.push((kind, closed_packet(jobs, kind, metadata.clone()).await));
        }
    }
    out
}

/// ONE STATEMENT FOR ALL THEIR STEPS (backlog aad6c5db). Read packet by
/// packet, one map of a benchmark database took 1,679 statements, and the
/// number grows with every packet that closes.
#[tokio::test]
async fn a_map_reads_no_packets_steps_on_their_own() {
    let (state, jobs) = state().await;
    let packets = closed_packets(&jobs).await;
    let app = router_shared(state);
    get(&app, "/api/yard/regions?window=24h").await;
    for (kind, id) in packets {
        assert!(
            jobs.steps_reads(&id) > 0,
            "the map reads the {kind}'s steps"
        );
        assert_eq!(
            jobs.steps_reads_alone(&id),
            0,
            "the {kind}'s steps are read among the others'"
        );
    }
}

/// ONE SLOW LIST HOLDS UP ITS OWN LANE ONLY (backlog aad6c5db). With one
/// lane's list held open, the map still lists what the other two lanes
/// carry, and answers once the held list does. Each kind here is listed
/// by one lane alone.
#[tokio::test]
async fn a_slow_list_does_not_hold_up_the_maps_other_lanes() {
    let lanes = ["ship-a-change", "backlog-item", "agent-run"];
    for held in lanes {
        let (state, jobs) = state().await;
        let mut packets = std::collections::HashMap::new();
        for lane in lanes {
            packets.insert(
                lane,
                closed_packet(&jobs, lane, serde_json::json!({})).await,
            );
        }
        let read = |lane: &str| jobs.times_listed(&packets[lane]) > 0;
        let app = router_shared(state);
        let hold = jobs.hold_jobs_list(held);
        let asked = tokio::spawn(async move { get(&app, "/api/yard/regions?window=24h").await });
        tokio::time::timeout(StdDuration::from_secs(5), async {
            while !lanes.iter().all(|lane| *lane == held || read(lane)) {
                tokio::time::sleep(StdDuration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{held} is slow and another lane waits for it"));
        assert!(!read(held), "{held} is still held");
        assert!(!asked.is_finished(), "the map waits for the {held} list");
        drop(hold);
        let map = tokio::time::timeout(StdDuration::from_secs(5), asked).await;
        let map = map.expect("the map answers once the list does").unwrap();
        assert!(map["map_as_of"].is_string(), "{held}: {map}");
    }
}

/// How many packets stand in marshalling, as the map says it.
fn marshalling(map: &Value) -> i64 {
    let regions = map["regions"].as_array().expect("the map has regions");
    let region = regions.iter().find(|r| r["name"] == "marshalling");
    region.expect("marshalling is a region")["count"]
        .as_i64()
        .expect("marshalling was read")
}

/// A TRAIN THAT CLOSES WHILE THE MAP IS READ LEAVES THE MAP (backlog
/// c7b94734). The open packets are read first and still hold it; the
/// trains are read later and do not. Kept, it would be drawn standing in
/// marshalling, where no train stands.
#[tokio::test]
async fn a_train_that_closes_during_the_read_is_not_drawn_in_marshalling() {
    let (state, jobs) = state().await;
    let train = Job {
        status: JobStatus::Open,
        ..Job::new(
            "pr-train",
            Subject::new("custom", "bosspipeline"),
            "a train refused while the map is read",
            "emp-david",
            Priority::Standard,
            Utc::now().date_naive(),
        )
    };
    let board = Step {
        status: StepStatus::Ready,
        ..Step::new(train.id, "task", "board", 0)
    };
    jobs.create_job_at(&train, Utc::now(), &[]).await.unwrap();
    jobs.add_step_at(&board, Utc::now(), &[]).await.unwrap();
    // The other lanes start once the open packets are read, so a list of
    // theirs that has answered says the open packets were.
    let item = closed_packet(&jobs, "backlog-item", serde_json::json!({})).await;
    let app = router_shared(state);
    let hold = jobs.hold_jobs_list("pr-train");
    let asked = {
        let app = app.clone();
        tokio::spawn(async move { get(&app, "/api/yard/regions?window=24h").await })
    };
    tokio::time::timeout(StdDuration::from_secs(5), async {
        while jobs.times_listed(&item) == 0 {
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
    })
    .await
    .expect("the open packets are read before the lanes");
    let closed = Job {
        status: JobStatus::Closed,
        closed_on: Some(Utc::now().date_naive()),
        ..train
    };
    jobs.update_job(&closed).await.unwrap();
    drop(hold);
    let during = tokio::time::timeout(StdDuration::from_secs(5), asked).await;
    let during = during.expect("the map answers").unwrap();
    // Another window is another reading, begun after the train closed.
    let after = get(&app, "/api/yard/regions?window=48h").await;
    assert_eq!(marshalling(&during), marshalling(&after), "{during}");
}

/// ARRIVED TRAINS WHOSE STEPS CANNOT BE READ MAKE THE MAP SAY SO, and
/// never read as trains with no steps. The yard's own list reads the
/// newest sixty trains and fails first when one of those is unreadable,
/// so this train is older than sixty others.
#[tokio::test]
async fn unreadable_steps_of_an_arrived_train_refuse_the_map() {
    let (state, jobs) = state().await;
    let arrived = serde_json::json!({ "outcome": "arrived" });
    let train = closed_packet(&jobs, "pr-train", arrived).await;
    for _ in 0..60 {
        let newer = Job {
            status: JobStatus::Closed,
            closed_on: Some(Utc::now().date_naive()),
            ..Job::new(
                "pr-train",
                Subject::new("custom", "bosspipeline"),
                "a newer train",
                "emp-david",
                Priority::Standard,
                Utc::now().date_naive(),
            )
        };
        jobs.create_job_at(&newer, Utc::now(), &[]).await.unwrap();
    }
    jobs.fail_steps_read(&train);
    let operator: Value = serde_json::from_str(&user_header("operator")).unwrap();
    let app = router_shared(state);
    let (status, map) = map_as(&app, "/api/yard/regions?window=24h", &operator).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{map}");
    let why = map["why"].as_str().unwrap_or_default();
    assert!(why.contains(&train.to_string()), "{map}");
}
