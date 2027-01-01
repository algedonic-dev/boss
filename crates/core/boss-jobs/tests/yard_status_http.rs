//! `GET /api/yard/status` — the yard status read-model, end-to-end
//! through the real router against the in-memory adapters.
//!
//! The contracts this pins are the ones an operator used to SSH for:
//!
//! 1. **A blocked train names its block, prominently.** The deploy-block
//!    reason lived in `deployed.metadata.deploy_blocked` and was read by
//!    nobody (2026-09-02, four hours wedged). The payload surfaces it on
//!    the train row as a first-class `block`.
//! 2. **The boarding predicate is computed from the LIVE cadence rows** —
//!    the `min_dock_depth` and `at_times` come from `cadence_rules`, not
//!    a constant baked into the page. Change the rule, the line moves.
//! 3. **The dock, recent trains, stranded greens, and policy thresholds**
//!    all read from the record, never a guess.
//! 4. **The read is policy-scoped like every queue surface** — an
//!    unreadable caller gets an empty, well-formed yard, not a 403 and
//!    not a false-empty.
//! 5. **The yard tells the time in instants, from the stamps the record
//!    holds.** A gate's `since` is its `opened_at`; an open train carries
//!    `boarded_at`; a closed train's `journey_seconds` reads the
//!    terminal instant from the job's `closed_at` — the shape the server
//!    actually writes, where the outcome step itself is never stamped.

#[path = "yard_status_http/lanes.rs"]
mod lanes;
#[path = "yard_status_http/train_batches.rs"]
mod train_batches;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::cadence::{
    CadenceError, CadenceRepository, CadenceRuleRow, FiringOutcome, InMemoryCadence, LastFiring,
    NewFiring,
};
use boss_jobs::delivery::{
    DeliveryPolicyRepository, DeliveryPolicyRow, InMemoryDeliveryPolicy, StoredPolicy,
};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const NOW: &str = "2026-09-03T12:00:00Z";

/// An old settled car behind a whole page of the yard's car read.
/// Different opened_on dates make the page boundary independent of
/// same-day ordering. The former 400-row window lost this car, and so
/// does any one page (d59c4a37).
async fn late_car_history(jobs: &InMemoryJobs, metadata: Value) -> Job {
    let mut old = job(
        "ship-a-change",
        &Uuid::from_u128(0xa000).to_string(),
        "An old merged car",
        JobStatus::Closed,
        metadata,
    );
    old.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    jobs.create_job_at(&old, t(NOW), &[]).await.unwrap();
    let page = boss_jobs::yard::CARS_AT_ONCE;
    for n in 0..u128::from(page.unsigned_abs()) {
        let newer = job(
            "ship-a-change",
            &Uuid::from_u128(0xb_0000 + n).to_string(),
            "A newer closed car",
            JobStatus::Closed,
            json!({"branch":format!("feat/newer-{n}")}),
        );
        jobs.create_job_at(&newer, t(NOW), &[]).await.unwrap();
    }
    let filter = boss_jobs::port::JobFilter {
        kind: Some("ship-a-change".into()),
        ..Default::default()
    };
    for limit in [1000, page] {
        let (rows, total) = jobs.list_jobs(&filter, limit, 0).await.unwrap();
        assert_eq!(total, page + 1);
        assert_eq!(rows.len(), limit as usize);
        assert!(rows.iter().all(|j| j.id != old.id));
    }
    old
}

async fn history_gate(jobs: &InMemoryJobs, n: u128, branch: &str, verdict: &str, held: bool) {
    parked_gate(jobs, n, branch, verdict, held, None).await;
}

/// [`history_gate`], naming the item the run parks for (`park_backlog_item`).
async fn parked_gate(
    jobs: &InMemoryJobs,
    n: u128,
    branch: &str,
    verdict: &str,
    held: bool,
    item: Option<&JobId>,
) {
    let mut gate = job(
        "gate-run",
        &Uuid::from_u128(0xc000 + n).to_string(),
        "A historical branch's recent gate",
        JobStatus::Closed,
        json!({"branch":branch}),
    );
    if let Some(item) = item {
        gate.metadata["park_backlog_item"] = json!(item.to_string());
    }
    if held {
        gate.metadata["hold"] = json!("Independent review before boarding");
    }
    jobs.create_job_at(&gate, t(NOW), &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &gate.id,
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({"verdict":verdict}),
        ),
        t(NOW),
        &[],
    )
    .await
    .unwrap();
}

fn lane_branches<'a>(body: &'a Value, lane: &str) -> Vec<&'a str> {
    body[lane]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["branch"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_late_settled_car_spends_its_green_but_an_unclaimed_green_remains() {
    let (app, jobs) = app_with(vec![], vec![]);
    late_car_history(&jobs, json!({"branch":"feat/settled", "merged":"true"})).await;
    history_gate(&jobs, 0, "feat/settled", "green", false).await;
    history_gate(&jobs, 1, "feat/unclaimed", "green", false).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        lane_branches(&body, "stranded"),
        vec!["feat/unclaimed"],
        "{body}"
    );
}

#[tokio::test]
async fn late_closed_cars_and_rerail_origins_clear_only_settled_lanes() {
    let (app, jobs) = app_with(vec![], vec![]);
    late_car_history(
        &jobs,
        json!({"branch":"feat/settled-held", "rerail_origins":[
            {"branch":"feat/settled-red", "head":"old-red"},
            {"branch":"feat/settled-lost", "head":"old-lost"}
        ]}),
    )
    .await;
    for (n, branch, verdict, held) in [
        (0, "feat/settled-held", "green", true),
        (1, "feat/settled-red", "failed", false),
        (2, "feat/settled-lost", "lost", false),
        (3, "feat/current-held", "green", true),
        (4, "feat/current-red", "failed", false),
        (5, "feat/current-lost", "lost", false),
    ] {
        history_gate(&jobs, n, branch, verdict, held).await;
    }
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        lane_branches(&body, "held"),
        vec!["feat/current-held"],
        "{body}"
    );
    assert_eq!(
        lane_branches(&body, "garage"),
        vec!["feat/current-red"],
        "{body}"
    );
    assert_eq!(
        lane_branches(&body, "limbo"),
        vec!["feat/current-lost"],
        "{body}"
    );
    assert!(lane_branches(&body, "stranded").is_empty(), "{body}");
}

/// Backlog 730c3985: a red whose own park item has CLOSED is settled by
/// that close, not awaiting rework. The handler reads each red's item, as
/// THIS caller reads it, and the payload carries the red apart in
/// `settled_reds` with the item, its close and its outcome. An open item,
/// or one the caller's scope does not read, settles nothing: the red stays.
#[tokio::test]
async fn a_red_whose_park_item_closed_leaves_the_garage_and_is_named_apart() {
    let (app, jobs) = app_with(vec![], vec![]);
    let item = |n: u128, status: JobStatus, owner: &str, metadata: Value| {
        let mut j = job(
            "backlog-item",
            &Uuid::from_u128(n).to_string(),
            "An item",
            status,
            metadata,
        );
        j.owner_id = owner.into();
        j
    };
    let closed = item(
        0xf100,
        JobStatus::Closed,
        "emp-david",
        json!({"closed_at": "2026-12-03T16:59:29Z", "outcome": "completed"}),
    );
    let open = item(0xf101, JobStatus::Open, "emp-david", json!({}));
    let unscoped = item(
        0xf102,
        JobStatus::Closed,
        "emp-other",
        json!({"outcome": "stale"}),
    );
    for i in [&closed, &open, &unscoped] {
        jobs.create_job_at(i, t(NOW), &[]).await.unwrap();
    }
    for (n, branch, i) in [
        (0, "fix/item-closed", &closed),
        (1, "fix/item-open", &open),
        (2, "fix/item-unscoped", &unscoped),
    ] {
        parked_gate(&jobs, n, branch, "failed", false, Some(&i.id)).await;
    }
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        lane_branches(&body, "garage"),
        vec!["fix/item-open"],
        "{body}"
    );
    assert_eq!(
        lane_branches(&body, "settled_reds"),
        vec!["fix/item-closed", "fix/item-unscoped"],
        "{body}"
    );
    let first = &body["settled_reds"][0];
    assert_eq!(first["item"], closed.id.to_string(), "{body}");
    assert_eq!(first["item_status"], "closed", "{body}");
    assert_eq!(first["closed_at"], "2026-12-03T16:59:29Z", "{body}");
    assert_eq!(first["outcome"], "completed", "{body}");
    // A caller who cannot read the other owner's item learns nothing
    // of its close, and that red still stands as rework for it.
    let (status, slice) = get(&app, "builder").await;
    assert_eq!(status, StatusCode::OK, "{slice}");
    assert_eq!(
        lane_branches(&slice, "garage"),
        vec!["fix/item-open", "fix/item-unscoped"],
        "{slice}"
    );
    assert_eq!(
        lane_branches(&slice, "settled_reds"),
        vec!["fix/item-closed"],
        "{slice}"
    );
}

/// A held run keeps its `hold` for life, so the held read is every run
/// ever gated on one; a run whose car settled awaits nothing and its
/// steps, which carry the gate's whole receipt, are not read (backlog
/// e150d1aa: about 180 MB on every status and map read). One whose car is
/// open, and one no car carries, are read however old they are.
#[tokio::test]
async fn a_held_run_whose_car_settled_costs_no_steps_read() {
    let (app, jobs) = app_with(vec![], vec![]);
    for (n, branch, status) in [
        (0xa100, "feat/landed", JobStatus::Closed),
        (0xa101, "feat/reworked", JobStatus::Open),
    ] {
        let car = job(
            "ship-a-change",
            &Uuid::from_u128(n).to_string(),
            "A car",
            status,
            json!({"branch":branch}),
        );
        jobs.create_job_at(&car, t(NOW), &[]).await.unwrap();
    }
    history_gate(&jobs, 0, "feat/landed", "green", true).await;
    history_gate(&jobs, 1, "feat/reworked", "failed", true).await;
    history_gate(&jobs, 2, "feat/kept", "green", true).await;
    let mut train = job(
        "gate-run",
        &Uuid::from_u128(0xc003).to_string(),
        "A train's gate",
        JobStatus::Closed,
        json!({"branch":"train/one", "train_gate":true, "hold":"the train's"}),
    );
    train.opened_on = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    jobs.create_job_at(&train, t(NOW), &[]).await.unwrap();
    // A run whose submission cannot be read is not the query's to judge,
    // so its row comes back; no lane awaits it all the same.
    let mut unproven = job(
        "gate-run",
        &Uuid::from_u128(0xc004).to_string(),
        "A gate whose source cannot be read",
        JobStatus::Closed,
        json!({"branch":"feat/landed", "gate_submission":{}, "hold":"waits"}),
    );
    unproven.opened_on = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    jobs.create_job_at(&unproven, t(NOW), &[]).await.unwrap();
    // Push all five past the recency window, which reads whatever it holds.
    for n in 0..boss_jobs::yard::GATE_RUN_WINDOW {
        let mut newer = job(
            "gate-run",
            &Uuid::from_u128(0xe000 + u128::from(n.unsigned_abs())).to_string(),
            "A newer gate",
            JobStatus::Closed,
            json!({"branch":"main", "main_gate": true}),
        );
        newer.opened_on = NaiveDate::from_ymd_opt(2026, 9, 4).unwrap();
        jobs.create_job_at(&newer, t(NOW), &[]).await.unwrap();
    }
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(lane_branches(&body, "held"), vec!["feat/kept"], "{body}");
    assert_eq!(
        lane_branches(&body, "garage"),
        vec!["feat/reworked"],
        "{body}"
    );
    let reads = |n: u128| {
        jobs.steps_reads(&boss_core::job::JobId::from_uuid(Uuid::from_u128(
            0xc000 + n,
        )))
    };
    // Nor is its row, nor a train gate's: the held read asked for about
    // 5900 rows of 20 KB on every read, to drop them here (aad6c5db).
    let listed = |n: u128| jobs.times_listed(&JobId::from_uuid(Uuid::from_u128(0xc000 + n)));
    assert_eq!(listed(0), 0, "its car landed: the row is not fetched");
    assert_eq!(listed(3), 0, "a train's gate: the row is not fetched");
    assert_eq!(
        (listed(1), listed(2)),
        (1, 1),
        "the held read answers these"
    );
    assert_eq!(reads(0), 0, "its car landed: nothing awaits this run");
    assert_eq!(
        (listed(4), reads(4)),
        (1, 0),
        "the query leaves it to the yard's whole rule, which drops it"
    );
    assert!(
        reads(1) > 0,
        "its car is open: the garage needs its verdict"
    );
    assert!(reads(2) > 0, "no car carries it: the held lane needs it");
}

#[tokio::test]
async fn every_car_page_keeps_the_callers_scope_and_invisible_cars_spend_no_green() {
    let (app, jobs) = app_with(vec![depth_rule()], vec![]);
    late_car_history(&jobs, json!({"branch":"feat/owned-settled"})).await;
    history_gate(&jobs, 0, "feat/owned-settled", "green", false).await;
    history_gate(&jobs, 1, "feat/visible-unclaimed", "green", false).await;
    let mut hidden = job(
        "ship-a-change",
        &Uuid::from_u128(0xd000).to_string(),
        "A car this caller cannot read",
        JobStatus::Closed,
        json!({"branch":"feat/visible-unclaimed"}),
    );
    hidden.owner_id = "emp-other".into();
    jobs.create_job_at(&hidden, t(NOW), &[]).await.unwrap();
    let (status, body) = get(&app, "builder").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        lane_branches(&body, "stranded"),
        vec!["feat/visible-unclaimed"],
        "{body}"
    );
    assert_eq!(body["boarding"]["last_board_reading"], "withheld", "{body}");
    let (_, full) = get(&app, "operator").await;
    assert!(lane_branches(&full, "stranded").is_empty(), "{full}");
}

async fn car_page_failure(offset: i64) {
    let (app, jobs) = app_with(vec![], vec![]);
    late_car_history(&jobs, json!({"branch":"feat/settled"})).await;
    history_gate(&jobs, 0, "feat/settled", "green", false).await;
    jobs.fail_jobs_list("ship-a-change", offset);
    let (status, text) = get_text(&app, "operator").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(
        text.contains("ship-a-change") && text.contains(&format!("offset {offset}")),
        "{text}"
    );
}

#[tokio::test]
async fn an_unreadable_first_car_page_refuses_the_yard() {
    car_page_failure(0).await;
}

#[tokio::test]
async fn an_unreadable_later_car_page_refuses_the_partial_cross_reference() {
    car_page_failure(boss_jobs::yard::CARS_AT_ONCE).await;
}

async fn history_region(app: &axum::Router) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/yard/regions")
                .header("x-boss-user", user_header("operator"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test(start_paused = true)]
async fn the_shared_region_clears_a_late_settled_green_but_keeps_real_trouble() {
    let (app, jobs) = app_with(vec![], vec![]);
    late_car_history(&jobs, json!({"branch":"feat/settled"})).await;
    history_gate(&jobs, 0, "feat/settled", "green", false).await;
    let garage = |v: &Value| {
        v["regions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "garage")
            .unwrap()
            .clone()
    };
    let (status, body) = history_region(&app).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(garage(&body)["count"], 0, "{body}");
    assert_eq!(garage(&body)["state"], "clear", "{body}");
    history_gate(&jobs, 1, "feat/unclaimed", "green", false).await;
    // The paired map retains its good reading while its refresh publishes.
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let body = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (status, body) = history_region(&app).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            if garage(&body)["count"] == 1 {
                break body;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the refreshed map publishes the unclaimed native green");
    assert_eq!(garage(&body)["count"], 1, "{body}");
    assert_eq!(garage(&body)["state"], "troubled", "{body}");
}

#[tokio::test]
async fn an_unreadable_later_car_page_also_refuses_the_shared_regions_read() {
    let (app, jobs) = app_with(vec![], vec![]);
    late_car_history(&jobs, json!({"branch":"feat/settled"})).await;
    jobs.fail_jobs_list("ship-a-change", boss_jobs::yard::CARS_AT_ONCE);
    let (status, body) = history_region(&app).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(
        body["why"],
        "map read failed (500 Internal Server Error): storage failure: ship-a-change list at offset 10000 unreadable (injected by fail_jobs_list)"
    );
    assert_eq!(body["map_as_of"], Value::Null);
    assert!(
        body.get("regions").is_none(),
        "no fabricated regions: {body}"
    );
}

fn t(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().into()
}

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

fn depth_rule() -> CadenceRuleRow {
    CadenceRuleRow {
        name: "train-board-on-dock-depth".into(),
        verb: "board".into(),
        basis: "queue-depth".into(),
        every_minutes: None,
        at_times: None,
        min_dock_depth: Some(4),
        cooldown_minutes: Some(120),
        cadence: None,
        anchor_date: None,
        business_calendar: None,
    }
}

fn clock_rule() -> CadenceRuleRow {
    CadenceRuleRow {
        name: "train-window".into(),
        verb: "run".into(),
        basis: "clock".into(),
        every_minutes: None,
        at_times: Some(json!(["06:00", "18:00"])),
        min_dock_depth: None,
        cooldown_minutes: None,
        cadence: None,
        anchor_date: None,
        business_calendar: None,
    }
}

/// The conductor's heartbeat rule: an interval basis, verb `reconcile`.
fn reconcile_rule() -> CadenceRuleRow {
    CadenceRuleRow {
        name: "train-reconcile".into(),
        verb: "reconcile".into(),
        basis: "interval".into(),
        every_minutes: Some(10),
        at_times: None,
        min_dock_depth: None,
        cooldown_minutes: None,
        cadence: None,
        anchor_date: None,
        business_calendar: None,
    }
}

/// Record a firing the way the conductor does: claim the window, then
/// (when the verb has finished) merge its exit code in. `rc: None`
/// leaves the run in flight.
async fn fire(cadence: &InMemoryCadence, rule: &str, verb: &str, at: &str, rc: Option<i32>) {
    let firing_id = format!("{rule}@{at}");
    cadence
        .claim_firing(&NewFiring {
            firing_id: firing_id.clone(),
            rule_name: rule.into(),
            verb: verb.into(),
            basis: "test".into(),
            fired_at: t(at),
            detail: json!({}),
        })
        .await
        .unwrap();
    if let Some(rc) = rc {
        cadence
            .record_outcome(
                &firing_id,
                &FiringOutcome {
                    rc,
                    runtime_secs: 30,
                    observations: None,
                    board_decision: None,
                },
            )
            .await
            .unwrap();
    }
}

fn policy_row() -> StoredPolicy {
    StoredPolicy {
        row: DeliveryPolicyRow {
            name: "train-conductor".into(),
            version: 1,
            max_red_trains: 2,
            stall_hours: 6,
            consist_budget_secs: 600,
            consist_output_budget: 2000,
            consist_files_named: 5,
            skip_reason_file_budget: 200,
            blip_cause_budget: 200,
            ci_host_floor_gb: 10,
            gate_queue_owner: boss_jobs::delivery::legacy_gate_queue_owner(),
            car_gate_age_bound_mins: boss_jobs::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS,
            held_review_bound: boss_jobs::delivery::DEFAULT_HELD_REVIEW_BOUND,
            gate_queue_floor: boss_jobs::delivery::DEFAULT_GATE_QUEUE_FLOOR,
            channels: serde_json::Value::Null,
        },
        status: "active".into(),
    }
}

fn app_with(
    rules: Vec<CadenceRuleRow>,
    policy: Vec<StoredPolicy>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_cadence(InMemoryCadence::new(rules), policy)
}

/// `app_with`, but over a cadence repository the test has already
/// written firings into.
///
/// The `loading-dock` station row is wired, because the dock has exactly
/// one membership rule and the handler reads it there — a test that
/// listed cars without the row was testing a hand-rolled predicate that
/// no deployment ran (backlog 52fed017). A test ABOUT the row's absence
/// passes `None` to [`app_with_parts`]. The `gates` row is wired beside
/// it with FOUR bays — not the bundle's two — so a capacity of 4 on the
/// payload can only have come from the row (item 0a78f8f8).
fn app_with_cadence(
    cadence: InMemoryCadence,
    policy: Vec<StoredPolicy>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations
        .seed(dock_station_row())
        .expect("seed the dock row");
    stations
        .seed(gates_station_row(4))
        .expect("seed the gates row");
    app_with_parts(cadence, policy, Some(stations))
}

/// The `gates` equipment station in miniature: what the yard reads off
/// it is `bays`, the gate capacity.
fn gates_station_row(bays: i32) -> boss_jobs::StationSpec {
    let mut s = boss_jobs::StationSpec::draft(
        boss_jobs::stations::GATES_STATION,
        "Gates",
        boss_jobs::StationKind::Equipment,
        boss_jobs::station_queue::StationPredicate {
            kind: Some("gate-run".into()),
            status: Some(JobStatus::Open),
            ..Default::default()
        },
        t(NOW),
    );
    s.automaton = Some("automation:gate-runner".into());
    s.bays = Some(bays);
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// `app_with_cadence`, with the station registry named explicitly — so a
/// test can withhold the dock's row and assert what the payload says
/// when the dock cannot be read.
fn app_with_parts(
    cadence: InMemoryCadence,
    policy: Vec<StoredPolicy>,
    stations: Option<Arc<dyn boss_jobs::StationRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_cadence_repo(Arc::new(cadence), policy, stations)
}

/// `app_with_parts` over any cadence repository — so a test can wire one
/// whose READS FAIL. `InMemoryCadence` always answers and a `None`
/// repository is never asked, so neither can produce the storage error
/// the handler actually meets in production (see [`FailingCadence`]).
fn app_with_cadence_repo(
    cadence: Arc<dyn CadenceRepository>,
    policy: Vec<StoredPolicy>,
    stations: Option<Arc<dyn boss_jobs::StationRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_kinds(cadence, policy, stations, None)
}

/// `app_with_cadence_repo` with a workflow registry, which the held
/// cars' release judgement reads the pinned protocol from (backlog
/// ed8e5c85).
fn app_with_kinds(
    cadence: Arc<dyn CadenceRepository>,
    policy: Vec<StoredPolicy>,
    stations: Option<Arc<dyn boss_jobs::StationRegistry>>,
    kinds: Option<Arc<dyn boss_jobs::registry::WorkflowRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let policy_client: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            // The narrowed scopes of backlog d0058c92. `user_header` puts
            // every caller in department `it`, so `it-lead` reads every
            // packet and `sales-lead`'s grant translates to none.
            .allow("builder", Action::Read, Resource::job(), Scope::Self_)
            .allow(
                "it-lead",
                Action::Read,
                Resource::job(),
                Scope::Department("it".into()),
            )
            .allow(
                "sales-lead",
                Action::Read,
                Resource::job(),
                Scope::Department("sales".into()),
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let delivery: Arc<dyn DeliveryPolicyRepository> = Arc::new(InMemoryDeliveryPolicy::new(policy));
    let state = JobsApiState {
        stations,
        kind_registry: kinds,
        cadence: Some(cadence),
        delivery: Some(delivery),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy_client,
            Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now: t(NOW),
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

fn ship_a_change_workflows() -> Arc<boss_jobs::InMemoryWorkflows> {
    let kinds = Arc::new(boss_jobs::InMemoryWorkflows::for_fixture());
    let mut spec = boss_jobs::WorkflowSpec::platform_seed(
        "ship-a-change",
        "Ship a change",
        "test",
        vec!["custom".into()],
        vec![boss_jobs::StepSpec {
            title: "review".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: "Open for review".into(),
            ..Default::default()
        }],
    );
    spec.version = 16;
    kinds.seed(spec).unwrap();
    kinds
}

fn job(kind: &str, id: &str, title: &str, status: JobStatus, metadata: Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        workflow_version: 16,
        status,
        closed_on: if status == JobStatus::Closed {
            Some(NaiveDate::from_ymd_opt(2026, 9, 3).unwrap())
        } else {
            None
        },
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "s"),
            title,
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 3).unwrap(),
        )
    }
}

fn step(job_id: &JobId, slug: &str, title: &str, status: StepStatus, metadata: Value) -> Step {
    let mut s = Step::new(*job_id, "task", title, 0);
    s.id = StepId::new();
    s.spec_slug = Some(slug.into());
    s.status = status;
    s.metadata = metadata;
    s
}

async fn seed_full(jobs: &InMemoryJobs) {
    let now = t(NOW);
    // A blocked, merged, mid-deploy train.
    let train = job(
        "pr-train",
        "11111111-1111-1111-1111-111111111111",
        "train #200",
        JobStatus::Open,
        json!({
            "boarded_jobs": ["22222222-2222-2222-2222-222222222222"],
            // The conductor's stamp at board: the heaviest of the
            // cars' channels (cffef553).
            "delivery_channel": "config",
        }),
    );
    jobs.create_job_at(&train, now, &[]).await.unwrap();
    for s in [
        step(
            &train.id,
            "collect",
            "Collect what is ready to board",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T06:00:00Z" }),
        ),
        step(
            &train.id,
            "merged",
            "Merged into main",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T06:45:00Z", "merge_ref": "abcdef123456" }),
        ),
        step(
            &train.id,
            "deployed",
            "Deployed to the playground",
            StepStatus::Ready,
            json!({
                "deploy_blocked": "deploy tree busy (branch=main, dirty=True) — will retry",
                "deploy_blocked_since": "2026-09-03T06:46:00Z",
            }),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    // An arrived train (recent), in the shape the server writes: the
    // conductor stamps `collect`, the `arrived` OUTCOME step is completed
    // bare by the terminal machinery, and the close instant lands on the
    // job as `closed_at` (`close_job_on_terminal`). Measured 2026-09-08
    // on every closed train; a fixture that stamped the step instead
    // passed while the live board read null.
    let arrived = job(
        "pr-train",
        "33333333-3333-3333-3333-333333333333",
        "train #199",
        JobStatus::Closed,
        json!({ "outcome": "arrived", "closed_at": "2026-09-03T05:30:00+00:00" }),
    );
    jobs.create_job_at(&arrived, now, &[]).await.unwrap();
    for s in [
        step(
            &arrived.id,
            "collect",
            "Collect what is ready to board",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T05:00:00Z" }),
        ),
        step(
            &arrived.id,
            "arrived",
            "Train arrived",
            StepStatus::Completed,
            json!({ "outcome_kind": "completed" }),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    // Two parked cars on the dock: the row's predicate is an open
    // ship-a-change with a branch, no `train` marker, and a review step
    // at ready/active carrying no hold — so the review step is part of
    // the seed, not decoration.
    for (id, branch, title) in [
        ("22222222-2222-2222-2222-222222222222", "feat/a", "A fix"),
        ("44444444-4444-4444-4444-444444444444", "feat/b", "B fix"),
    ] {
        let car = job(
            "ship-a-change",
            id,
            title,
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Ready,
                json!({}),
            ),
            now,
            &[],
        )
        .await
        .unwrap();
    }
    // Note: feat/a IS a boarded car (on the train above) but stays open;
    // it carries no `train` marker of its own, so the row admits it and
    // both read as parked here.

    // A stranded green gate-run: a branch with a green verdict, no car.
    let gr = job(
        "gate-run",
        "55555555-5555-5555-5555-555555555555",
        "gate feat/stranded",
        JobStatus::Closed,
        json!({ "branch": "feat/stranded" }),
    );
    jobs.create_job_at(&gr, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &gr.id,
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({ "verdict": "green" }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();

    // An IN-FLIGHT gate-run: open, no verdict yet — occupies a slot. It
    // carries the `opened_at` instant `boss gate` stamps.
    let gating = job(
        "gate-run",
        "66666666-6666-6666-6666-666666666666",
        "gate feat/gating",
        JobStatus::Open,
        json!({ "branch": "feat/gating", "opened_at": "2026-09-03T11:40:00Z" }),
    );
    jobs.create_job_at(&gating, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &gating.id,
            "record-verdict",
            "Record the receipt",
            StepStatus::Active,
            json!({}),
        ),
        now,
        &[],
    )
    .await
    .unwrap();

    // A QUEUED gate-run: open, no verdict, and stamped `queued_at` —
    // `boss gate --wait` took a place in line because the build node was
    // at its bound. It holds NO bay, and until the queue lane existed the
    // floor showed nothing at all for it.
    let waiting = job(
        "gate-run",
        "99999999-9999-9999-9999-999999999999",
        "gate feat/waiting",
        JobStatus::Open,
        json!({ "branch": "feat/waiting", "queued_at": "2026-09-03T11:45:00Z" }),
    );
    jobs.create_job_at(&waiting, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &waiting.id,
            "record-verdict",
            "Record the receipt",
            StepStatus::Active,
            json!({}),
        ),
        now,
        &[],
    )
    .await
    .unwrap();

    // A RED gate-run: a failed verdict naming the check — the garage. Its
    // receipt carries the checks array the runner writes.
    let red = job(
        "gate-run",
        "77777777-7777-7777-7777-777777777777",
        "gate feat/broken",
        JobStatus::Closed,
        json!({ "branch": "feat/broken" }),
    );
    jobs.create_job_at(&red, now, &[]).await.unwrap();
    let red_receipt = json!({
        "verdict": "failed",
        "head": "e16708f69bc5b0a0a3f4bd1572f9db6dec76e7c8",
        "checks": [
            {"name": "clippy", "result": "pass"},
            {"name": "test", "result": "fail"},
        ],
    })
    .to_string();
    jobs.add_step_at(
        &step(
            &red.id,
            "record-verdict",
            "Record the receipt",
            StepStatus::Completed,
            json!({ "verdict": "failed", "receipt": red_receipt }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();
}

/// Two parked cars and nothing else — a dock with no train on the track,
/// so the board decision is about the dock and the cooldown alone.
async fn seed_dock_only(jobs: &InMemoryJobs) {
    let now = t(NOW);
    for (id, branch, title) in [
        ("22222222-2222-2222-2222-222222222222", "feat/a", "A fix"),
        ("44444444-4444-4444-4444-444444444444", "feat/b", "B fix"),
    ] {
        let car = job(
            "ship-a-change",
            id,
            title,
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        // The review step the dock's row reads: ready, no hold.
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Ready,
                json!({}),
            ),
            now,
            &[],
        )
        .await
        .unwrap();
    }
}

async fn get(app: &axum::Router, role: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/yard/status")
                .header("x-boss-user", user_header(role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, v)
}

#[tokio::test]
async fn the_status_names_the_buried_block_reason() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let trains = body["trains"].as_array().unwrap();
    assert_eq!(trains.len(), 1, "one open train");
    let train = &trains[0];
    assert_eq!(train["phase"], "deploying");
    // The block that used to be buried is now a first-class field.
    assert_eq!(train["block"]["kind"], "deploy-blocked");
    assert_eq!(
        train["block"]["reason"],
        "deploy tree busy (branch=main, dirty=True) — will retry"
    );
    assert_eq!(train["block"]["since"], "2026-09-03T06:46:00Z");
    assert_eq!(train["car_count"], 1);
    // "Aboard since": the collect stamp, an instant, additive on the row.
    assert_eq!(train["boarded_at"], "2026-09-03T06:00:00Z");
    // How the train ships — the conductor's stamp, read off the train
    // rather than re-derived from its cars, so the page can name a
    // 'config train' without opening every car (cffef553).
    assert_eq!(train["channel"], "config");
}

#[tokio::test]
async fn the_boarding_predicate_comes_from_the_live_cadence_rules() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    let b = &body["boarding"];
    assert_eq!(b["dock_threshold"], 4);
    assert_eq!(b["cooldown_minutes"], 120);
    assert_eq!(b["at_times"], json!(["06:00", "18:00"]));
    assert_eq!(b["dock_depth"], 2);
    assert_eq!(b["threshold_met"], false);
    let summary = b["summary"].as_str().unwrap();
    assert!(summary.contains("4 parked cars"), "{summary}");
    assert!(summary.contains("06:00 / 18:00 UTC"), "{summary}");
    assert!(summary.contains("2 car(s) parked now"), "{summary}");
}

#[tokio::test]
async fn a_changed_cadence_rule_moves_the_line() {
    // The whole point of reading the registry: change the threshold, the
    // page changes — no folklore, no redeploy.
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let (app, jobs) = app_with(vec![d], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;
    assert_eq!(body["boarding"]["dock_threshold"], 2);
    // Two parked, threshold two → met.
    assert_eq!(body["boarding"]["threshold_met"], true);
}

/// The loading-dock station row, in miniature: the clause under test is
/// `step.metadata_unmarked`, and everything else mirrors the seeded row.
/// The row's own fidelity is pinned elsewhere (`stations_pg`'s migration
/// test, and the conductor's `dock_pin`); what this shape is here for is
/// the PLUMBING — that a held car is dropped by the station queue, so it
/// never reaches `dock_depth`, so it cannot make `threshold_met` true.
fn dock_station_row() -> boss_jobs::StationSpec {
    let mut s = boss_jobs::StationSpec::draft(
        "loading-dock",
        "Loading dock — parked ship-a-change cars",
        boss_jobs::StationKind::Equipment,
        boss_jobs::station_queue::StationPredicate {
            kind: Some("ship-a-change".into()),
            status: Some(JobStatus::Open),
            metadata_present: vec!["branch".into()],
            metadata_absent: vec!["train".into()],
            step: Some(boss_jobs::station_queue::StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                metadata_unmarked: vec!["hold".into()],
                ..Default::default()
            }),
            ..Default::default()
        },
        t(NOW),
    );
    s.automaton = Some("automation:train-conductor".into());
    s.bays = Some(1);
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

/// Two parked cars whose review steps carry the hold an operator wrote,
/// plus their review steps — the dock as it stood at 18:07Z.
async fn seed_held_dock(jobs: &InMemoryJobs, holds: [Value; 2]) {
    let now = t(NOW);
    for ((id, branch, title), hold) in [
        ("22222222-2222-2222-2222-222222222222", "feat/a", "A fix"),
        ("44444444-4444-4444-4444-444444444444", "feat/b", "B fix"),
    ]
    .into_iter()
    .zip(holds)
    {
        let car = job(
            "ship-a-change",
            id,
            title,
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        let mut metadata = json!({});
        if !hold.is_null() {
            metadata["hold"] = hold;
        }
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Ready,
                metadata,
            ),
            now,
            &[],
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_car_waiting_for_release_appears_on_both_dock_reads() {
    let (app, jobs) = app_with(vec![depth_rule()], vec![policy_row()]);
    seed_held_dock(&jobs, [json!("waiting for review"), Value::Null]).await;
    let (status, before_yard) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{before_yard}");
    let queue_path = "/api/stations/loading-dock/queue";
    let (status, before_queue) = get_uri(&app, "operator", queue_path).await;
    assert_eq!(status, StatusCode::OK, "{before_queue}");
    assert_eq!(before_queue["total"], 1, "{before_queue}");
    assert!(before_yard.get("release_phase").is_none(), "{before_yard}");
    assert!(
        before_queue.get("release_phase").is_none(),
        "{before_queue}"
    );

    let parked = job(
        "ship-a-change",
        "66666666-6666-6666-6666-666666666666",
        "A car awaiting release",
        JobStatus::Open,
        json!({
            "branch": "feat/awaiting-release",
            "regate_receipt": {"verdict": "green", "head": "1111111111111111111111111111111111111111"}
        }),
    );
    let now = t(NOW);
    jobs.create_job_at(&parked, now, &[]).await.unwrap();
    for s in [
        step(
            &parked.id,
            "review",
            "Review",
            StepStatus::Completed,
            json!({}),
        ),
        step(
            &parked.id,
            "release",
            "Release",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    let (status, yard) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{yard}");
    let (status, queue) = get_uri(&app, "operator", queue_path).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert_eq!(yard["dock"], before_yard["dock"]);
    assert_eq!(yard["held_cars"], before_yard["held_cars"]);
    assert_eq!(
        yard["boarding"]["dock_depth"],
        before_yard["boarding"]["dock_depth"]
    );
    assert_eq!(queue["total"], before_queue["total"]);
    for answer in [&yard, &queue] {
        let rows = answer["release_phase"]
            .as_array()
            .expect("Release phase rows");
        assert_eq!(rows.len(), 1, "{answer}");
        assert_eq!(rows[0]["id"], parked.id.to_string());
        assert_eq!(rows[0]["branch"], "feat/awaiting-release");
        assert_eq!(
            rows[0]["reasons"],
            json!([
                "its release step records no release that stands: it boards once that step is released at this head (backlog 74515a2c)"
            ])
        );
    }
}

/// THE MEASURED FAILURE (backlog 36c3d4ca). At 18:07:34Z on 2026-09-10,
/// right after train 8fa00047 took the two boardable cars,
/// `/api/yard/status` said `dock_depth: 2`, `threshold_met: true` and "2
/// car(s) parked now — the dock threshold is met" — while BOTH remaining
/// cars were held and neither could board. For boarding purposes the dock
/// was empty and the surface said the opposite.
///
/// A dock of only-held cars must report depth 0, and the sentence an
/// operator reads must say it is below the threshold rather than met.
#[tokio::test]
async fn a_dock_of_only_held_cars_is_not_a_met_threshold() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(1);
    let (app, jobs) = app_with_cadence(InMemoryCadence::new(vec![d]), vec![policy_row()]);
    // One held with a reason, one held with no reason recorded — both
    // shapes an operator writes, and `boss gate --hold` writes the first.
    seed_held_dock(&jobs, [json!("waiting on a kubectl delete"), json!(true)]).await;

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);
    let b = &body["boarding"];
    assert_eq!(
        body["dock"].as_array().unwrap().len(),
        0,
        "a held car is not at the dock for boarding purposes"
    );
    assert_eq!(b["dock_depth"], 0);
    assert_eq!(
        b["threshold_met"], false,
        "the threshold cannot be met by cars that cannot board — this read \
         `true` on a dock of two held cars"
    );
    assert!(
        b["summary"]
            .as_str()
            .unwrap()
            .contains("below the dock threshold"),
        "{}",
        b["summary"]
    );
}

/// The other half of the same clause: releasing a hold puts the car back
/// on the dock. A release is written `hold: false`, NOT by deleting the
/// key (that is how car 04520403 was released on 2026-09-10), so a rule
/// built on "the key is missing" would hold the car forever and the dock
/// would never refill.
#[tokio::test]
async fn a_released_hold_returns_the_car_to_the_dock() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(1);
    let (app, jobs) = app_with_cadence(InMemoryCadence::new(vec![d]), vec![policy_row()]);
    // One released by writing false, one that never carried a hold.
    seed_held_dock(&jobs, [json!(false), Value::Null]).await;

    let (_, body) = get(&app, "operator").await;
    let b = &body["boarding"];
    assert_eq!(b["dock_depth"], 2, "both cars are boardable");
    assert_eq!(b["threshold_met"], true);
    // And the payload names where the dock came from: the row was read,
    // so the lane it produced is a reading rather than a guess.
    assert_eq!(body["dock_source"], "station");
}

/// A SCOPED SLICE OF THE DOCK SAYS IT IS ONE (review ab677408 of car
/// 7b37efdf, backlog 544984e5). The yard serves each caller the cars its
/// READ_JOB scope admits, and the dock of a scoped read came from the
/// station row exactly as a full one did, so `dock_source` is `station`
/// for both. `boss dispatch`'s urgent-first door counts `held_cars` as
/// the global held pile against `held_review_bound`; it read a slice as
/// the pile, because nothing in the payload told the two apart. So the
/// payload says which it served: `read_scope` is `all` for a caller whose
/// scope reads every packet and `scoped` for anyone narrower — the same
/// translated scope that decides whether the firings are read.
#[tokio::test]
async fn a_scoped_read_of_the_dock_says_scoped_and_a_full_one_says_all() {
    let (app, jobs) =
        app_with_cadence(InMemoryCadence::new(vec![depth_rule()]), vec![policy_row()]);
    // Two held cars `emp-david` owns, and one held car someone else owns.
    seed_held_dock(&jobs, [json!("review"), json!("review")]).await;
    let other = Job {
        owner_id: "emp-other".into(),
        ..job(
            "ship-a-change",
            "55555555-5555-5555-5555-555555555555",
            "C fix",
            JobStatus::Open,
            json!({ "branch": "feat/c" }),
        )
    };
    jobs.create_job_at(&other, t(NOW), &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &other.id,
            "review",
            "Open for review",
            StepStatus::Ready,
            json!({ "hold": "review" }),
        ),
        t(NOW),
        &[],
    )
    .await
    .unwrap();

    let (status, full) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{full}");
    assert_eq!(full["dock_source"], "station", "{full}");
    assert_eq!(
        full["held_cars"].as_array().map(Vec::len),
        Some(3),
        "{full}"
    );
    assert_eq!(full["read_scope"], "all", "{full}");

    let (status, slice) = get(&app, "builder").await;
    assert_eq!(status, StatusCode::OK, "{slice}");
    assert_eq!(
        slice["dock_source"], "station",
        "the slice was read from the row too"
    );
    assert_eq!(
        slice["held_cars"].as_array().map(Vec::len),
        Some(2),
        "{slice}"
    );
    assert_eq!(slice["read_scope"], "scoped", "{slice}");
}

/// The dock has ONE definition — the `loading-dock` station row — and a
/// server that cannot read it owes the operator that sentence, not an
/// empty lane. The handler used to hand-roll the predicate as a fallback
/// (the THIRD copy of it; backlog 52fed017, after the client's in
/// c0708d66), which on the station-less path turned an unreadable dock
/// into an apparently empty one, under a LAXER rule than the row's — no
/// review-step term at all, so a car that could not board still counted.
///
/// "Empty" is a claim. An operator reading `dock: []` reads a fact about
/// the yard; the honest answer is that the dock could not be read, which
/// is what the client lane chose in c0708d66 and what CLAUDE.md §Doors
/// means by "a wrong target answers instead of erroring".
///
/// Three cars stand here, one of them held. With no station registry
/// wired, none is listed in either lane and `dock_source` says why.
#[tokio::test]
async fn an_unreadable_dock_row_says_unavailable_rather_than_empty() {
    let (app, jobs) = app_with_parts(
        InMemoryCadence::new(vec![depth_rule()]),
        vec![policy_row()],
        None,
    );
    seed_dock_with_holds(&jobs).await;

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "the rest of the yard still answers");
    assert_eq!(
        body["dock_source"], "unavailable",
        "the dock's row could not be read, and the payload says so: {body}"
    );
    assert_eq!(
        body["dock"].as_array().unwrap().len(),
        0,
        "no membership rule was available to list a car under: {}",
        body["dock"]
    );
    assert_eq!(
        body["held_cars"].as_array().unwrap().len(),
        0,
        "the held lane is a split of the same unread dock: {}",
        body["held_cars"]
    );
    // The trains are a different read and are unaffected — the dock is
    // the one lane that degrades.
    assert!(body["trains"].is_array());
}

/// The payload's two halves must agree about the SAME read. `dock_source`
/// states the dock's provenance (52fed017); the boarding block's
/// `dock_depth`, `threshold_met` and three sentences are the consequence
/// of it (efe6ef10). Both descend from the one `Option` [`dock_cars`]
/// returns — and for the hours those two changes were in flight at once
/// neither could reach the other's file, so the handler passed
/// `Reading::Read` unconditionally and the payload said `dock_source:
/// unavailable` beside `dock_depth: 0` and "below threshold": an
/// admission and a count, about a single unread row (backlog 2cb91534).
///
/// Pinned HERE, at the handler, rather than on `build_status_for`: the
/// seam itself was honest both times, and a unit test on it passes
/// whichever reading the handler chooses to hand it. The fact lives once
/// now — one `dock_reading` feeds the seam AND `dock_source` — and this
/// is the test that says so from outside (CLAUDE.md §9a).
#[tokio::test]
async fn an_unreadable_dock_says_so_in_the_boarding_block_too() {
    // The cadence IS readable — a 4-car depth rule, and a firing read
    // that answers `None` — so the dock is the ONLY unread input and
    // every admission below can only be about it.
    let (app, jobs) = app_with_parts(
        InMemoryCadence::new(vec![depth_rule()]),
        vec![policy_row()],
        None,
    );
    seed_dock_with_holds(&jobs).await;

    let (_, body) = get(&app, "operator").await;
    assert_eq!(body["dock_source"], "unavailable", "{body}");
    let b = &body["boarding"];
    // The rows that WERE read still answer, so nothing below is the
    // cadence failing in the dock's name.
    assert_eq!(b["dock_threshold"], 4, "{b}");
    assert_eq!(b["cadence_reading"], "read", "{b}");
    assert_eq!(b["last_board_reading"], "read", "{b}");
    // The consequence of `dock_source: unavailable`: not a count, and not
    // a verdict reached without one.
    assert!(b["dock_depth"].is_null(), "a count nobody took: {b}");
    assert!(b["threshold_met"].is_null(), "{b}");
    // And every sentence carries the one admission phrase rather than a
    // permissive answer a reader would act on.
    for field in ["summary", "next_board", "held_because"] {
        let s = b[field]
            .as_str()
            .unwrap_or_else(|| panic!("{field} is a sentence, not {}", b[field]));
        assert!(s.contains(boss_jobs::yard::DEPTH_UNREAD), "{field}: {s}");
        assert!(!s.contains("below threshold"), "{field}: {s}");
        assert!(!s.contains("boards on the next tick"), "{field}: {s}");
    }
    // The invariant every other arm of this sentence holds: a depth rule
    // has no clock, so a time of day here would be invented, and no
    // colon is how that is pinned.
    let next_board = b["next_board"].as_str().unwrap();
    assert!(!next_board.contains(':'), "{next_board}");
}

/// A cadence repository whose READS FAIL — the shape the handler used to
/// erase. `active_rules()` ran through `unwrap_or_default()` and
/// `last_firing()` through `.ok().flatten()`, so a storage error arrived
/// in the read-model as "no rules configured" and "never boarded"
/// (31783deb). Neither `InMemoryCadence` (always answers) nor a `None`
/// repository (never asked) can produce that error, so the test needs
/// this one.
///
/// `rules: None` fails the rules read; `firing_fails` fails the firing
/// read. The two fail independently in production and so do they here.
struct FailingCadence {
    rules: Option<Vec<CadenceRuleRow>>,
    firing_fails: bool,
}

#[async_trait::async_trait]
impl CadenceRepository for FailingCadence {
    async fn active_rules(&self) -> Result<Vec<CadenceRuleRow>, CadenceError> {
        self.rules
            .clone()
            .ok_or_else(|| CadenceError::Storage("connection reset by peer".into()))
    }

    async fn last_firing(&self, _rule: &str) -> Result<Option<LastFiring>, CadenceError> {
        if self.firing_fails {
            Err(CadenceError::Storage("connection reset by peer".into()))
        } else {
            Ok(None)
        }
    }

    async fn claim_firing(&self, _new: &NewFiring) -> Result<bool, CadenceError> {
        Err(CadenceError::Storage("read-only fake".into()))
    }

    async fn record_outcome(
        &self,
        _firing_id: &str,
        _outcome: &FiringOutcome,
    ) -> Result<(), CadenceError> {
        Err(CadenceError::Storage("read-only fake".into()))
    }
}

/// The cadence half of 31783deb, at the layer where the information was
/// destroyed. A FAILED rules read was indistinguishable from no rules, so
/// the payload said `dock_threshold: null`, `at_times: []`, "No boarding
/// cadence is configured" and "no depth rule is configured — nothing
/// boards on dock depth" — four confident statements about a registry
/// this process could not reach, and the comment above the read said it
/// degraded to "unknown cadence".
///
/// Permissive is the direction that matters: "nothing is configured" is
/// the answer that lets a reader conclude nothing is waiting on a rule.
#[tokio::test]
async fn a_failed_cadence_read_says_unknown_rather_than_no_cadence_configured() {
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations
        .seed(dock_station_row())
        .expect("seed the dock row");
    let (app, jobs) = app_with_cadence_repo(
        Arc::new(FailingCadence {
            rules: None,
            firing_fails: true,
        }),
        vec![policy_row()],
        Some(stations),
    );
    seed_full(&jobs).await;

    let (status, body) = get(&app, "operator").await;
    // The board is still drawn: the trains and the dock are what the
    // operator came for, and a cadence blip must not black it out.
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["trains"].as_array().unwrap().len(), 1);
    assert_eq!(body["dock_source"], "station", "the dock read fine");

    let b = &body["boarding"];
    assert_eq!(b["cadence_reading"], "unread", "{b}");
    assert_eq!(b["last_board_reading"], "unread", "{b}");
    let summary = b["summary"].as_str().unwrap();
    assert!(
        !summary.contains("No boarding cadence is configured"),
        "{summary}"
    );
    assert!(
        summary.contains("the boarding cadence could not be read"),
        "{summary}"
    );
    let next_board = b["next_board"].as_str().unwrap();
    assert!(
        !next_board.contains("no depth rule is configured"),
        "{next_board}"
    );
    assert!(
        next_board.contains("the boarding cadence could not be read"),
        "{next_board}"
    );
    // The dock WAS read, so its count still stands beside the admission:
    // one failed read must not silence the ones that answered.
    assert_eq!(b["dock_depth"], 2, "{b}");
}

/// The firing half. `last_firing()` failing left `held_because`,
/// `cooldown_remaining_minutes` and `last_board_at` all null, which
/// together read as "no cooldown in force, boards on the next tick" — on
/// a dock that is at its threshold with a clear track, the most
/// permissive answer the block can give, produced by a failure.
#[tokio::test]
async fn a_failed_firing_read_does_not_report_the_dock_clear_to_board() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations
        .seed(dock_station_row())
        .expect("seed the dock row");
    let (app, jobs) = app_with_cadence_repo(
        Arc::new(FailingCadence {
            rules: Some(vec![d]),
            firing_fails: true,
        }),
        vec![policy_row()],
        Some(stations),
    );
    // Two boardable cars, no train on the track: threshold met, nothing
    // else holding. Everything the cooldown answer rests on is read —
    // except the firing.
    seed_held_dock(&jobs, [json!(false), Value::Null]).await;

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);
    let b = &body["boarding"];
    // The rules read answered, so the rule's own numbers stand.
    assert_eq!(b["dock_threshold"], 2, "{b}");
    assert_eq!(b["threshold_met"], true, "{b}");
    assert_eq!(b["cadence_reading"], "read", "{b}");
    // The firing did not, and the payload says which nulls that explains.
    assert_eq!(b["last_board_reading"], "unread", "{b}");
    assert!(b["last_board_at"].is_null(), "{b}");
    assert!(b["cooldown_remaining_minutes"].is_null(), "{b}");
    let next_board = b["next_board"].as_str().unwrap();
    assert_ne!(next_board, "boards on the next tick", "{b}");
    assert!(
        next_board.contains("the board rule's last firing could not be read"),
        "{next_board}"
    );
    let held = b["held_because"].as_str().unwrap();
    assert!(
        held.contains("the board rule's last firing could not be read"),
        "{held}"
    );
}

/// 2026-09-07, twice: the operator watched a threshold-met dock not
/// board and asked why. The answer lived only in the conductor's journal
/// — a cooldown with minutes left. Now the payload says so, with the
/// minutes, read from the board rule's own last firing.
#[tokio::test]
async fn a_recent_board_firing_reads_as_a_cooldown_hold_with_the_minutes_left() {
    // Threshold 2 so the two-car dock is met; no train on the track (an
    // open train would rank first — the next test).
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let cadence = InMemoryCadence::new(vec![d]);
    // Boarded 33 minutes before NOW, cleanly (rc 0): 120 − 33 = 87 left.
    fire(
        &cadence,
        "train-board-on-dock-depth",
        "board",
        "2026-09-03T11:27:00Z",
        Some(0),
    )
    .await;
    let (app, jobs) = app_with_cadence(cadence, vec![policy_row()]);
    seed_dock_only(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let b = &body["boarding"];
    assert_eq!(b["dock_depth"], 2);
    assert_eq!(b["threshold_met"], true);
    assert_eq!(b["held_because"], "cooldown — 87 min left");
    // A finished board is no board in progress, and says nothing new on
    // the wire: the key is absent, as it is to every older reader.
    assert!(b.get("board_in_progress").is_none(), "{b}");
    assert_eq!(b["cooldown_remaining_minutes"], 87);
    assert_eq!(b["last_board_at"], "2026-09-03T11:27:00Z");
    assert_eq!(
        b["next_board"],
        "boards on the next tick once the cooldown clears (87 min)"
    );
}

/// Backlog 5b392fd4: the board records its firing before it opens the
/// train packet, so for the ~70 s of assembly and consist check the
/// block read as a board that produced no train and spent its cooldown.
/// A firing with no outcome yet, and no train on the track, is served as
/// the board in progress — and its cooldown minutes stand, unchanged.
#[tokio::test]
async fn a_board_firing_with_no_outcome_yet_reads_as_boarding_in_progress() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let cadence = InMemoryCadence::new(vec![d]);
    fire(
        &cadence,
        "train-board-on-dock-depth",
        "board",
        "2026-09-03T11:59:10Z",
        None,
    )
    .await;
    let (app, jobs) = app_with_cadence(cadence, vec![policy_row()]);
    seed_dock_only(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let b = &body["boarding"];
    assert_eq!(
        b["held_because"], "boarding in progress since 11:59Z (no outcome recorded yet)",
        "{b}"
    );
    assert_eq!(
        b["next_board"], "when the board in progress records its outcome",
        "{b}"
    );
    assert_eq!(b["board_in_progress"], true, "{b}");
    assert_eq!(b["cooldown_remaining_minutes"], 120, "{b}");
    assert_eq!(b["last_board_at"], "2026-09-03T11:59:10Z", "{b}");
}

/// 43fb424f, measured 2026-09-14 off the live yard: train 33eaad45
/// boarded at 18:06:11 on the 18:05 clock window, train d078acd2 at
/// 18:22:09 on the depth rule — 16 min apart under the "min 45 min
/// between boards" the summary stated. The conductor paces each rule on
/// its OWN last firing, so the two boards were both legal; the yard
/// read `last_board_at` from the depth rule alone, so the clock board
/// never appeared (at 18:06 the block still showed 17:26:57), and the
/// sentence claimed a spacing the track does not keep. Now the handler
/// reads BOTH board rules' firings: the last board is the newest of the
/// two, the cooldown stays measured on the depth rule's, and the block
/// says whose cooldown it is.
#[tokio::test]
async fn a_clock_window_board_is_the_last_board_while_the_cooldown_stays_the_depth_rules() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let cadence = InMemoryCadence::new(vec![d, clock_rule()]);
    // The depth rule boarded 33 min before NOW; the clock window boarded
    // 5 min before NOW, newer.
    fire(
        &cadence,
        "train-board-on-dock-depth",
        "board",
        "2026-09-03T11:27:00Z",
        Some(0),
    )
    .await;
    fire(
        &cadence,
        "train-window",
        "run",
        "2026-09-03T11:55:00Z",
        Some(0),
    )
    .await;
    let (app, jobs) = app_with_cadence(cadence, vec![policy_row()]);
    seed_dock_only(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let b = &body["boarding"];
    // The last board is the clock window's …
    assert_eq!(b["last_board_at"], "2026-09-03T11:55:00Z", "{b}");
    // … the cooldown is the depth rule's (120 − 33 = 87), not the clock
    // board's 115 …
    assert_eq!(b["cooldown_remaining_minutes"], 87, "{b}");
    assert_eq!(b["cooldown_rule"], "train-board-on-dock-depth", "{b}");
    // … and the sentence names the rule the minimum belongs to.
    let summary = b["summary"].as_str().unwrap();
    assert!(
        summary.contains("(min 120 min between depth-rule boards)"),
        "{summary}"
    );
    assert!(!summary.contains("between boards)"), "{summary}");
}

/// The single track is the hold the conductor checks first: a train
/// still before its merge holds the dock before its depth does, and the
/// sentence still names the depth that has to follow. The seed's own
/// open train is merged (mid-deploy) and does NOT count — two trains are
/// open, the track reads one.
///
/// A clock rule is configured here, so the sentence also says the depth
/// threshold does not hold IT: the track binds every departing verb, the
/// threshold binds the depth rule alone.
#[tokio::test]
async fn an_open_train_reads_as_track_occupied_before_anything_else() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let now = t(NOW);
    // A fresh id: `seed_full` already owns 1111…7777, and the in-memory
    // `create_job_at` mirrors the Pg replay guard — an existing id is a
    // silent no-op, which is how a first draft of this test seeded
    // nothing and read one train.
    let pre_merge = job(
        "pr-train",
        "88888888-8888-8888-8888-888888888888",
        "train #201",
        JobStatus::Open,
        json!({}),
    );
    jobs.create_job_at(&pre_merge, now, &[]).await.unwrap();
    for s in [
        step(
            &pre_merge.id,
            "pr",
            "Open the batched PR",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T11:00:00Z" }),
        ),
        step(
            &pre_merge.id,
            "ci",
            "CI verdict",
            StepStatus::Ready,
            json!({}),
        ),
        step(
            &pre_merge.id,
            "merged",
            "Merged into main",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }
    let (_, body) = get(&app, "operator").await;

    assert_eq!(body["trains"].as_array().map(Vec::len), Some(2));
    let b = &body["boarding"];
    assert_eq!(b["held_because"], "track occupied (1 open train)");
    assert!(b["cooldown_remaining_minutes"].is_null());
    assert!(b["last_board_at"].is_null());
    assert_eq!(
        b["next_board"],
        "boards on the next tick once the track clears and the dock reaches 4 \
         — or sooner at a scheduled clock window, which the dock threshold does not hold"
    );
}

/// 2026-09-07 (f3796323), twice: a merged train whose sha bricked its
/// boot sat at `converged`, and the board said the fix-forward car was
/// held by the track — the very train it would have converged. A merged
/// train's content is on main; the next consist merges on top of it and
/// converges it by ancestry, so it holds nothing. The seed's one open
/// train is merged and mid-deploy: the dock reads its depth, not a track.
#[tokio::test]
async fn a_merged_train_waiting_to_deploy_does_not_hold_the_track() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    assert_eq!(body["trains"][0]["phase"], "deploying");
    let b = &body["boarding"];
    assert_eq!(b["held_because"], "below threshold (depth 2 of 4)");
    // And the clock rule this fixture configures is not held by the dock
    // threshold, so the wire says so rather than promising a wait for a
    // depth the 06:00 / 18:00 window never reads.
    assert_eq!(
        b["next_board"],
        "boards on the next tick once the dock reaches 4 \
         — or sooner at a scheduled clock window, which the dock threshold does not hold"
    );
}

/// `conductor.last_verb` said `train-reconcile` — the RULE's name, passed
/// where the verb belonged. The verb is on the rule row; it is read there.
#[tokio::test]
async fn the_conductor_block_names_the_verb_it_ran_not_the_rule() {
    let cadence = InMemoryCadence::new(vec![depth_rule(), reconcile_rule()]);
    fire(
        &cadence,
        "train-reconcile",
        "reconcile",
        "2026-09-03T11:57:00Z",
        Some(0),
    )
    .await;
    let (app, jobs) = app_with_cadence(cadence, vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    let c = &body["conductor"];
    assert_eq!(c["last_verb"], "reconcile");
    assert_eq!(c["last_rc"], 0);
    assert_eq!(c["silent_for_minutes"], 3);
    assert_eq!(c["expected_every_minutes"], 10);
    assert_eq!(c["silent"], false);
}

#[tokio::test]
async fn the_dock_recent_stranded_and_policy_all_read_from_the_record() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    // Dock: two parked cars, each with a branch.
    let dock = body["dock"].as_array().unwrap();
    assert_eq!(dock.len(), 2);
    let branches: Vec<&str> = dock.iter().filter_map(|c| c["branch"].as_str()).collect();
    assert!(branches.contains(&"feat/a"));
    assert!(branches.contains(&"feat/b"));

    // Recent: one arrived train with a journey time — collect 05:00 to
    // the job's `closed_at` 05:30, the outcome step itself unstamped.
    let recent = body["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0]["outcome"], "arrived");
    assert_eq!(recent[0]["journey_seconds"], 1800);

    // Stranded: the green gate-run whose branch is no car. It names its
    // PACKET as well as its branch — the approach lane draws a wagon per
    // row and opens that packet, so recovering it client-side from a
    // window of gate-runs is what grew a second copy of "is this green
    // spent?" in the web lens (CLAUDE.md §9a, 2026-09-10).
    let stranded = body["stranded"].as_array().unwrap();
    assert_eq!(stranded.len(), 1);
    assert_eq!(stranded[0]["branch"], "feat/stranded");
    assert!(
        stranded[0]["packet_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "a stranded row names its gate-run packet: {}",
        stranded[0]
    );

    // Policy thresholds from the active row.
    assert_eq!(body["policy"]["stall_hours"], 6);
    assert_eq!(body["policy"]["max_red_trains"], 2);
    // The bound `boss dispatch`'s urgent-first door reads beside
    // `held_cars`, at the key `crate::owed_review::pile` reads it by
    // (boss-cli; backlog 544984e5).
    assert_eq!(body["policy"]["held_review_bound"], 10);
    // The gates' queue floor, served as policy and against the line
    // (backlog 9dbac3e7).
    assert_eq!(body["policy"]["gate_queue_floor"], 3);
    assert_eq!(body["gates"]["floor"]["floor"], 3);

    // The server clock rides along so the client dates elapsed times
    // against it, not its own wallclock.
    assert!(body["now"].is_string());
}

#[tokio::test]
async fn the_gate_slots_and_garage_read_from_the_gate_runs() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    // Capacity is the gates station's bays (4 in this fixture), not a
    // constant and not the policy (item 0a78f8f8).
    let gates = &body["gates"];
    assert_eq!(gates["capacity"], 4);
    // One in-flight gate-run occupies a slot; the green and red runs do
    // not (they have verdicts).
    let active = gates["active"].as_array().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["branch"], "feat/gating");
    assert_eq!(
        active[0]["packet_id"],
        "66666666-6666-6666-6666-666666666666"
    );
    // The QUEUED run rides beside the active ones — its branch, its
    // packet and its place in line — and takes no bay. A queue an
    // operator cannot see reads as a gate that never launched.
    let queued = gates["queued"].as_array().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["branch"], "feat/waiting");
    assert_eq!(
        queued[0]["packet_id"],
        "99999999-9999-9999-9999-999999999999"
    );
    assert_eq!(queued[0]["position"], 1);
    assert_eq!(queued[0]["queued_at"], "2026-09-03T11:45:00Z");
    // The instant the run opened, so a bay can draw elapsed time — not
    // the day it opened on.
    assert_eq!(active[0]["since"], "2026-09-03T11:40:00Z");

    // The garage holds the branch whose latest gate is red, named with
    // its failing check.
    let garage = body["garage"].as_array().unwrap();
    assert_eq!(garage.len(), 1);
    assert_eq!(garage[0]["branch"], "feat/broken");
    assert_eq!(garage[0]["failed_check"], "test");
    assert!(
        garage[0]["packet_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "a garaged row names its gate-run packet: {}",
        garage[0]
    );
    // The gate EXIT is its own lane, always present: nothing here was
    // settled unjudged, so it is empty rather than absent.
    assert_eq!(body["limbo"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn an_unreadable_caller_gets_an_empty_well_formed_yard_not_a_403() {
    let (app, jobs) = app_with(vec![depth_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    // A role with no job-read grant → Predicate::None → empty yard.
    let (status, body) = get(&app, "outsider").await;
    assert_eq!(status, StatusCode::OK, "empty, not forbidden");
    assert_eq!(body["trains"].as_array().unwrap().len(), 0);
    assert_eq!(body["dock"].as_array().unwrap().len(), 0);
    // Still a well-formed payload — the boarding block renders "nothing",
    // never a false-empty error.
    assert!(body["boarding"].is_object());
}

/// The board rule and the conductor's heartbeat, each with a firing on
/// the record — the two instants backlog d0058c92 is about — over the
/// two-car dock, which `emp-david` owns, so a `Self_` caller still reads
/// the dock and the trains its scope gives it.
async fn app_with_both_firings() -> (axum::Router, Arc<InMemoryJobs>) {
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let cadence = InMemoryCadence::new(vec![d, reconcile_rule()]);
    fire(
        &cadence,
        "train-board-on-dock-depth",
        "board",
        "2026-09-03T11:27:00Z",
        Some(0),
    )
    .await;
    fire(
        &cadence,
        "train-reconcile",
        "reconcile",
        "2026-09-03T11:57:00Z",
        Some(0),
    )
    .await;
    let (app, jobs) = app_with_cadence(cadence, vec![policy_row()]);
    seed_dock_only(&jobs).await;
    (app, jobs)
}

/// A NARROWED SCOPE READS NO MACHINE FIRING HERE EITHER (backlog
/// d0058c92, from review b987dbc2 of car 84c2a922). The board rule's
/// last firing and the conductor's heartbeat are the cadence record,
/// which is not scoped by packet: it says when the track last boarded
/// and when the conductor last ran, whoever's packets they moved. The IT
/// map withholds both below a scope that reads every packet; this read
/// gated only on the policy's `None`, so a caller whose scope reads its
/// own packets still read `boarding.last_board_at` and
/// `conductor.last_seen` — and every value derived from them: the
/// cooldown's minutes (the depth firing, by subtraction), the
/// conductor's `silent_for_minutes` (the heartbeat, beside `now`), and
/// the board's refusal line.
///
/// So none of those is READ for such a caller, and the payload says
/// WITHHELD rather than "could not be read" (a failure's words) or a
/// bare null (which reads as "never boarded" / "never heard from").
#[tokio::test]
async fn a_narrowed_scope_reads_no_board_firing_and_no_heartbeat() {
    let (app, _jobs) = app_with_both_firings().await;
    let (status, body) = get(&app, "builder").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // What its scope gives it, it still reads: the dock is its own cars.
    let b = &body["boarding"];
    assert_eq!(b["dock_depth"], 2, "{b}");

    // The board rule's firing: not read, and said to be withheld.
    assert!(b["last_board_at"].is_null(), "{b}");
    assert!(b["cooldown_remaining_minutes"].is_null(), "{b}");
    assert_eq!(b["last_board_reading"], "withheld", "{b}");
    for field in ["held_because", "next_board"] {
        let line = b[field].as_str().unwrap_or_default();
        assert!(line.contains("withheld"), "{field}: {b}");
        assert!(!line.contains("could not be read"), "{field}: {b}");
        // 120 − 33: the minutes left would hand back the firing.
        assert!(!line.contains("87"), "{field}: {b}");
    }

    // The heartbeat: not read, and said to be withheld — not `silent`,
    // and not a "no firing on record" a reader would take as an alarm.
    let c = &body["conductor"];
    assert!(c["last_seen"].is_null(), "{c}");
    assert!(c["silent_for_minutes"].is_null(), "{c}");
    assert!(c["last_rc"].is_null(), "{c}");
    assert_eq!(c["silent"], false, "{c}");
    assert!(
        c["withheld"]
            .as_str()
            .is_some_and(|w| w.contains("scope") && w.contains("every packet")),
        "{c}"
    );

    // And neither instant rides anywhere else in the payload.
    let text = body.to_string();
    for instant in ["11:27", "11:57"] {
        assert!(!text.contains(instant), "{instant} leaked: {text}");
    }
}

/// A department grant held OUTSIDE its department is a predicate, not
/// `Predicate::None`, and translates to an empty scope (`job_scope_from_
/// predicate`). This read checked only the policy's own answer, so such a
/// caller got an empty yard with the cadence record read in beside it.
/// Judged on the translated scope it is the caller who reads no packets,
/// and gets the empty yard every such caller gets.
#[tokio::test]
async fn a_department_grant_outside_its_department_reads_the_empty_yard() {
    let (app, _jobs) = app_with_both_firings().await;
    let (status, body) = get(&app, "sales-lead").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["dock"].as_array().map(Vec::len), Some(0), "{body}");
    assert!(body["boarding"]["last_board_at"].is_null(), "{body}");
    assert!(body["conductor"]["last_seen"].is_null(), "{body}");
    let text = body.to_string();
    for instant in ["11:27", "11:57"] {
        assert!(!text.contains(instant), "{instant} leaked: {text}");
    }
}

/// The first object anywhere in `v` whose `id` is `id`.
fn find_by_id<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if o.get("id").and_then(Value::as_str) == Some(id) => Some(v),
        Value::Object(o) => o.values().find_map(|x| find_by_id(x, id)),
        Value::Array(a) => a.iter().find_map(|x| find_by_id(x, id)),
        _ => None,
    }
}

async fn get_uri(app: &axum::Router, role: &str, uri: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("x-boss-user", user_header(role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// THE MAP IS THE SAME PASS (backlog d0058c92). `/api/yard/regions`
/// builds its regions off `read_yard`, the status's own read, so the
/// conductor machine on the track and NEXT UP's train-board row were
/// drawn from the same two firings for the same narrowed caller. They
/// are withheld there by the same rule: the conductor machine says
/// WITHHELD (not a running tick, not "no firing on record"), and neither
/// instant, nor the minutes since one, rides the map. The operator is
/// the control, off the same record.
#[tokio::test]
async fn the_map_withholds_the_same_two_firings_from_a_narrowed_scope() {
    let (app, _jobs) = app_with_both_firings().await;

    let (status, v) = get_uri(&app, "builder", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let conductor = find_by_id(&v, "conductor").expect("the track draws the conductor");
    let why = conductor["why"].as_str().unwrap_or_default();
    assert!(why.contains("withheld"), "{conductor}");
    // A state of its own (backlog 1805bac0): until then it arrived as
    // `unknown`, and the HUD's machine summary counted a refusal by
    // policy among the failed-or-unknown, as trouble.
    assert_eq!(conductor["state"], "withheld", "{conductor}");
    let summary = &v["machines"];
    assert_eq!(summary["withheld"], 1, "{summary}");
    let listed = summary["failed_or_unknown"].as_array().unwrap();
    assert!(
        listed.iter().all(|m| m["id"] != "conductor"),
        "a withheld machine is not trouble: {summary}"
    );
    let text = v.to_string();
    for leak in ["11:27", "11:57", "3m ago", "87 min"] {
        assert!(
            !text.contains(leak),
            "{leak} reached a narrowed scope: {text}"
        );
    }

    let (status, v) = get_uri(&app, "operator", "/api/yard/regions").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let conductor = find_by_id(&v, "conductor").expect("the track draws the conductor");
    assert_eq!(
        conductor["why"], "reconcile 3m ago, within its declared heartbeat",
        "the control: {conductor}"
    );
    // A full scope's summary carries no withheld count (backlog 1805bac0).
    assert!(v["machines"].get("withheld").is_none(), "{}", v["machines"]);
}

/// The operator control for the two pins above: a scope that reads every
/// packet — unrestricted, or a department grant inside its department —
/// reads both firings and everything derived from them, unchanged, with
/// no `withheld` on the conductor block. Without it the narrowed pins
/// would pass on a read that withheld from everyone.
#[tokio::test]
async fn a_scope_that_reads_every_packet_reads_both_firings() {
    let (app, _jobs) = app_with_both_firings().await;
    for role in ["operator", "it-lead"] {
        let (status, body) = get(&app, role).await;
        assert_eq!(status, StatusCode::OK, "{role}: {body}");
        let b = &body["boarding"];
        assert_eq!(b["last_board_at"], "2026-09-03T11:27:00Z", "{role}: {b}");
        assert_eq!(b["last_board_reading"], "read", "{role}: {b}");
        assert_eq!(b["cooldown_remaining_minutes"], 87, "{role}: {b}");
        assert_eq!(b["held_because"], "cooldown — 87 min left", "{role}: {b}");
        let c = &body["conductor"];
        assert_eq!(c["last_seen"], "2026-09-03T11:57:00+00:00", "{role}: {c}");
        assert_eq!(c["silent_for_minutes"], 3, "{role}: {c}");
        assert_eq!(c["last_rc"], 0, "{role}: {c}");
        assert!(c.get("withheld").is_none(), "{role}: {c}");
    }
}

#[tokio::test]
async fn no_cadence_or_policy_wired_degrades_gracefully() {
    // The trains are what this one is about; a yard with no cadence
    // configured still answers, saying so plainly. No station registry is
    // wired either, so the dock reads `unavailable` — asserted on its own
    // in `an_unreadable_dock_row_says_unavailable_rather_than_empty`.
    let jobs = Arc::new(InMemoryJobs::new());
    let policy_client: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState::minimal(
        jobs.clone(),
        bus,
        DomainPublisher::new(bus_dyn, "jobs"),
        policy_client,
        Arc::new(boss_clock_client::WallClockClient),
    );
    let app = router(state);
    seed_full(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);
    // Trains still surface.
    assert_eq!(body["trains"].as_array().unwrap().len(), 1);
    // No cadence REPOSITORY is wired, so the rows could not be read —
    // which is not the same fact as a registry that holds no cadence, and
    // the payload now says the one that is true. It used to say "No
    // boarding cadence is configured" and "no depth rule is configured —
    // nothing boards on dock depth": two claims about a registry this
    // process never reached (31783deb). Same call the dock made for an
    // unreadable station row one field over (`dock_source`), and the two
    // cases it covers are the same two: nothing wired, or the read
    // failed.
    assert!(body["boarding"]["dock_threshold"].is_null());
    assert_eq!(body["boarding"]["cadence_reading"], "unread");
    assert_eq!(body["boarding"]["last_board_reading"], "unread");
    let next_board = body["boarding"]["next_board"].as_str().unwrap();
    assert_eq!(
        next_board,
        "cannot say — the boarding cadence could not be read, \
         so no boarding rule can be evaluated"
    );
    // A `null` hold reads as "boards on the conductor's next tick", which
    // nothing here can claim.
    let held = body["boarding"]["held_because"].as_str().unwrap();
    assert!(
        held.contains("the boarding cadence could not be read"),
        "{held}"
    );
    let summary = body["boarding"]["summary"].as_str().unwrap();
    assert!(
        !summary.contains("No boarding cadence is configured"),
        "{summary}"
    );
    assert!(
        summary.contains("the boarding cadence could not be read"),
        "{summary}"
    );
    // No policy → thresholds null, never a fabricated default.
    assert!(body["policy"]["stall_hours"].is_null());
    // No station registry → gate capacity is the compiled fallback, the
    // same bound a gate obeys against an unreachable registry — read off
    // the constant, not retyped, because it moves with the gates row's
    // bays (3 -> 4 on 2026-09-28, backlog 366c2ed5, then the policy's).
    assert_eq!(
        body["gates"]["capacity"],
        boss_jobs::stations::COMPILED_GATE_BAYS
    );
}

/// A day of arrivals must not push the open train off the board.
///
/// The trains read was ONE query — "open OR closed since" — ordered by
/// `opened_on` (a DATE) and cut at `TRAIN_WINDOW`. On 2026-09-07 the yard
/// opened 82 trains in a day; the window sliced that same-day tie
/// wherever Postgres chose, the one open train fell out, and
/// `/api/yard/status` drew `trains: []` while
/// `/api/jobs?kind=pr-train&status=open` showed it — measured three
/// times at the yard's exact query (`limit=60`), absent every time, and
/// present at `limit=100`. The open trains are read on their own now.
///
/// The open train here is a day OLDER than the flood, which is when
/// `opened_on desc` puts it last deterministically in both adapters —
/// the same-day case is merely arbitrary, this one is certain. Red first:
/// with the single windowed read, `trains` comes back empty.
#[tokio::test]
async fn a_day_of_arrivals_does_not_push_the_open_train_off_the_board() {
    use boss_jobs::yard::{RECENT_LIMIT, TRAIN_WINDOW};

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let mut in_flight = job(
        "pr-train",
        "11111111-1111-1111-1111-111111111111",
        "train #200",
        JobStatus::Open,
        json!({}),
    );
    in_flight.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    jobs.create_job_at(&in_flight, now, &[]).await.unwrap();

    // Exactly one window of same-day arrivals, every one newer than the
    // open train and closed inside the retention window.
    for i in 0..TRAIN_WINDOW {
        let arrived = job(
            "pr-train",
            &format!("33333333-3333-3333-3333-{i:012}"),
            &format!("train #{}", 201 + i),
            JobStatus::Closed,
            json!({}),
        );
        jobs.create_job_at(&arrived, now, &[]).await.unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let trains = body["trains"].as_array().unwrap();
    assert_eq!(
        trains.len(),
        1,
        "the open train is on the board whatever arrived after it: {body}"
    );
    assert_eq!(trains[0]["id"], in_flight.id.to_string());
    assert_eq!(trains[0]["title"], "train #200");

    // The recent tail still reads the arrivals, capped as before.
    assert_eq!(body["recent"].as_array().unwrap().len(), RECENT_LIMIT);
}

/// More open trains than one window must all be on the board.
///
/// The open read was split out of the windowed one (above) and its
/// comment said the in-flight trains are "read whole", but it was still
/// ONE `list_jobs(.., TRAIN_WINDOW, 0)` page whose total was dropped:
/// past `TRAIN_WINDOW` open trains the rest fell off `trains` with no
/// sign the population had been cut (backlog 5d96c12d — a source bound,
/// not a measured estate). The control reads the same population
/// straight from the repository, so the board is compared to the
/// record rather than to a number retyped here. Red first: with the one
/// page, `trains` holds exactly `TRAIN_WINDOW`.
#[tokio::test]
async fn every_open_train_is_on_the_board_past_one_window() {
    use boss_jobs::yard::TRAIN_WINDOW;

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let open = TRAIN_WINDOW + 1;
    for i in 0..open {
        let train = job(
            "pr-train",
            &format!("77777777-7777-7777-7777-{i:012}"),
            &format!("open train #{i}"),
            JobStatus::Open,
            json!({}),
        );
        jobs.create_job_at(&train, now, &[]).await.unwrap();
    }

    // Control: the record holds more open trains than one window, so a
    // one-page read is a smaller answer than the population's.
    let filter = boss_jobs::port::JobFilter {
        kind: Some("pr-train".to_string()),
        status: Some(JobStatus::Open),
        ..Default::default()
    };
    let (page, total) = jobs.list_jobs(&filter, TRAIN_WINDOW, 0).await.unwrap();
    assert_eq!((page.len() as i64, total), (TRAIN_WINDOW, open));

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let ids: std::collections::HashSet<&str> = body["trains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(
        ids.len() as i64,
        total,
        "every open train the record holds is on the board, not one window of them"
    );
}

/// An arrived train as the conductor records one: the outcome stamped,
/// the arrival report's timings, and the `closed_at` the server writes.
/// `board_to_merge_s` and the merge→`closed_at` gap are the two legs the
/// ETA measures.
fn arrived_train(i: i64, board_to_merge_s: i64, merge_to_arrival_s: i64) -> Job {
    let merged = t("2026-09-01T10:00:00Z");
    let closed = merged + chrono::Duration::seconds(merge_to_arrival_s);
    let mut j = job(
        "pr-train",
        &format!("44444444-4444-4444-4444-{i:012}"),
        &format!("arrived train #{i}"),
        JobStatus::Closed,
        json!({
            "outcome": "arrived",
            "closed_at": closed.to_rfc3339(),
            "arrival_report": { "timings": {
                "board_to_merge_s": board_to_merge_s,
                "merged_at": merged.to_rfc3339(),
            }},
        }),
    );
    // OLDER than the refusal flood, so `opened_on desc` puts every one of
    // these behind the noise — the position that makes a recency-only
    // read miss them entirely.
    j.opened_on = NaiveDate::from_ymd_opt(2026, 9, 1).unwrap();
    j
}

/// A board the consist check refused: the Job opened, cancelled, carried
/// no cars and measured nothing. 696 of the 1,014 pr-trains on the live
/// record are this (measured 2026-09-10).
fn refused_train(i: i64) -> Job {
    job(
        "pr-train",
        &format!("55555555-5555-5555-5555-{i:012}"),
        &format!("refused train #{i}"),
        JobStatus::Closed,
        json!({ "outcome": "cancelled", "boarded_jobs": [] }),
    )
}

/// An open train that has boarded but not merged, 5 minutes before `NOW`.
fn boarding_train() -> (Job, Vec<Step>) {
    let mut j = job(
        "pr-train",
        "66666666-6666-6666-6666-666666666666",
        "PR train in flight",
        JobStatus::Open,
        json!({ "boarded_jobs": ["a", "b", "c"] }),
    );
    j.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    let boarded = json!({ "completed_at": "2026-09-03T11:55:00Z" });
    let steps = vec![
        step(
            &j.id,
            "collect",
            "Collect what is ready to board",
            StepStatus::Completed,
            boarded.clone(),
        ),
        step(
            &j.id,
            "pr",
            "Open the batched PR",
            StepStatus::Completed,
            boarded,
        ),
        step(&j.id, "ci", "CI verdict", StepStatus::Active, json!({})),
        step(
            &j.id,
            "merged",
            "Merged into main",
            StepStatus::Ready,
            json!({}),
        ),
    ];
    (j, steps)
}

/// A TRAIN IN FLIGHT STATES ITS ETA — and the estimate reaches PAST the
/// refusal flood to find the arrivals it is measured from.
///
/// THE TRAP THIS PINS. A board the consist check refuses still opens a
/// pr-train Job and cancels it, so the recent population is
/// overwhelmingly zero-length cancellations: measured 2026-09-10, 696 of
/// 1,014 pr-trains are `cancelled`, and of the 40 most recent — the
/// window the departure board fetches client-side — exactly ONE had
/// arrived. Reaching 10 measurable arrivals from the newest end needs a
/// window 583 trains deep. So the arrived population is narrowed IN THE
/// QUERY (`metadata_contains`), not sampled by recency and filtered
/// after. This test puts a full `TRAIN_WINDOW` of refusals NEWER than
/// every arrival: a read that samples on recency sees nothing but zeros
/// and the ETA comes back unknown (or worse, near-instant).
#[tokio::test]
async fn a_train_in_flight_states_an_eta_measured_past_the_refusal_flood() {
    use boss_jobs::yard::{MIN_ETA_ARRIVALS, TRAIN_WINDOW};

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let (in_flight, steps) = boarding_train();
    jobs.create_job_at(&in_flight, now, &[]).await.unwrap();
    for s in &steps {
        jobs.add_step_at(s, now, &[]).await.unwrap();
    }

    // A whole window of refusals, all NEWER than the arrivals below.
    for i in 0..TRAIN_WINDOW {
        jobs.create_job_at(&refused_train(i), now, &[])
            .await
            .unwrap();
    }
    // Exactly the floor's worth of measurable arrivals, spread so the
    // 10th/90th percentiles are distinct observations: board→merge
    // 900..1800, merge→arrival 600..1500.
    for i in 0..MIN_ETA_ARRIVALS {
        let k = i64::try_from(i).unwrap();
        jobs.create_job_at(&arrived_train(k, 900 + k * 100, 600 + k * 100), now, &[])
            .await
            .unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    // The recency window really is drowned — this is the noise a naive
    // sample would have averaged.
    let recent = body["recent"].as_array().unwrap();
    assert!(
        recent.iter().all(|r| r["outcome"] == "cancelled"),
        "the recent tail is all refusals, which is the point: {recent:?}"
    );

    let eta = &body["trains"][0]["eta"];
    assert_eq!(
        eta["kind"], "estimate",
        "the arrivals are behind a window of refusals — only a filter in \
         the query reaches them: {body}"
    );
    assert_eq!(
        eta["leg"], "boarding → arrival",
        "the leg is named on the wire, so a reader never guesses which one"
    );
    assert_eq!(eta["sample_size"], MIN_ETA_ARRIVALS);
    // 5 minutes (300s) into the board→merge leg. median 1400/1100,
    // p10 1000/700, p90 1800/1500.
    assert_eq!(eta["remaining_seconds"], (1400 - 300) + 1100);
    assert_eq!(eta["remaining_low_seconds"], (1000 - 300) + 700);
    assert_eq!(eta["remaining_high_seconds"], (1800 - 300) + 1500);
    assert_eq!(eta["overdue"], false);
    assert!(
        eta["basis"].as_str().unwrap().contains("arrivals"),
        "the number arrives with its provenance: {eta}"
    );
}

/// Thin history REFUSES, and names what it was short of. A number drawn
/// from three arrivals reads as a promise; "3 arrived, 10 needed" sends
/// nobody to re-derive why there is no figure.
#[tokio::test]
async fn too_few_arrivals_refuse_with_a_stated_reason() {
    use boss_jobs::yard::MIN_ETA_ARRIVALS;

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let (in_flight, steps) = boarding_train();
    jobs.create_job_at(&in_flight, now, &[]).await.unwrap();
    for s in &steps {
        jobs.add_step_at(s, now, &[]).await.unwrap();
    }
    for i in 0..20 {
        jobs.create_job_at(&refused_train(i), now, &[])
            .await
            .unwrap();
    }
    for i in 0..3 {
        jobs.create_job_at(&arrived_train(i, 1200, 1100), now, &[])
            .await
            .unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let eta = &body["trains"][0]["eta"];
    assert_eq!(eta["kind"], "unknown", "3 arrivals is an anecdote: {body}");
    let reason = eta["reason"].as_str().unwrap();
    assert!(reason.contains('3'), "name what it found: {reason}");
    assert!(
        reason.contains(&MIN_ETA_ARRIVALS.to_string()),
        "name the floor it fell short of: {reason}"
    );
    assert!(
        eta.get("remaining_seconds").is_none(),
        "no number rides alongside a refusal: {eta}"
    );
}

/// A MERGED train is told the remaining leg only. merge→arrival measured
/// a median of 1,183s — HALF the journey — so handing a merged train the
/// whole-journey figure roughly doubles what it has left.
#[tokio::test]
async fn a_merged_train_is_estimated_on_the_remaining_leg_only() {
    use boss_jobs::yard::MIN_ETA_ARRIVALS;

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let mut merged_train = job(
        "pr-train",
        "77777777-7777-7777-7777-777777777777",
        "PR train past the merge",
        JobStatus::Open,
        json!({ "boarded_jobs": ["a"] }),
    );
    merged_train.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    let merged_at = json!({ "completed_at": "2026-09-03T11:55:00Z" });
    let steps = vec![
        step(
            &merged_train.id,
            "collect",
            "Collect what is ready to board",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T11:00:00Z" }),
        ),
        step(
            &merged_train.id,
            "pr",
            "Open the batched PR",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T11:00:00Z" }),
        ),
        step(
            &merged_train.id,
            "ci",
            "CI verdict",
            StepStatus::Completed,
            merged_at.clone(),
        ),
        step(
            &merged_train.id,
            "merged",
            "Merged into main",
            StepStatus::Completed,
            merged_at,
        ),
        step(
            &merged_train.id,
            "deployed",
            "Deployed to the playground",
            StepStatus::Ready,
            json!({}),
        ),
        step(
            &merged_train.id,
            "converged",
            "Cluster converged",
            StepStatus::Pending,
            json!({}),
        ),
    ];
    jobs.create_job_at(&merged_train, now, &[]).await.unwrap();
    for s in &steps {
        jobs.add_step_at(s, now, &[]).await.unwrap();
    }
    for i in 0..MIN_ETA_ARRIVALS {
        let k = i64::try_from(i).unwrap();
        jobs.create_job_at(&arrived_train(k, 900 + k * 100, 600 + k * 100), now, &[])
            .await
            .unwrap();
    }

    let (_, body) = get(&app, "operator").await;
    let eta = &body["trains"][0]["eta"];
    assert_eq!(eta["kind"], "estimate");
    assert_eq!(
        eta["leg"], "merge → arrival",
        "a merged train is estimated on the leg it is actually on: {body}"
    );
    // 5 minutes past the merge, against the merge→arrival median of 1100.
    assert_eq!(eta["remaining_seconds"], 1100 - 300);
    assert!(
        eta["remaining_seconds"].as_i64().unwrap() < (1400 - 300) + 1100,
        "less than the whole-journey figure — mixing the legs is the \
         defect this pins"
    );
}

// ---------------------------------------------------------------------
// 5. The dock's two lanes — parked, and HELD.
//
// A held car (`metadata.hold` on its review step) is on the dock and
// cannot board. The conductor has always known that; the loading-dock
// station row learned it in 36c3d4ca. Both of those make the car
// INVISIBLE to anything that lists dock members, which is how a state
// past its own alarm threshold came to render exactly like a healthy
// one (CLAUDE.md §Diagnosis, "a troubled packet must look troubled").
// The status serves it in a lane of its own instead.
// ---------------------------------------------------------------------

/// A dock of one free car and one held car, plus a released hold — the
/// three readings that have to come apart.
async fn seed_dock_with_holds(jobs: &InMemoryJobs) {
    let now = t(NOW);
    for (id, branch, title, hold) in [
        (
            "22222222-2222-2222-2222-222222222222",
            "feat/free",
            "A free car",
            json!({}),
        ),
        (
            "44444444-4444-4444-4444-444444444444",
            "feat/held",
            "A held car",
            json!({ "hold": "waiting on an operator action" }),
        ),
        (
            "88888888-8888-8888-8888-888888888888",
            "feat/released",
            "A released car",
            json!({ "hold": false }),
        ),
    ] {
        let car = job(
            "ship-a-change",
            id,
            title,
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Ready,
                hold,
            ),
            now,
            &[],
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_held_car_lists_in_its_own_lane_with_the_reason() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_dock_with_holds(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    let held: Vec<&Value> = body["held_cars"].as_array().unwrap().iter().collect();
    assert_eq!(held.len(), 1, "one held car: {}", body["held_cars"]);
    assert_eq!(held[0]["branch"], "feat/held");
    assert_eq!(held[0]["reason"], "waiting on an operator action");
    assert_eq!(held[0]["title"], "A held car");
    assert_eq!(
        held[0]["id"], "44444444-4444-4444-4444-444444444444",
        "the row names the packet an operator must open"
    );
    assert!(
        held[0]["parked_since"].is_string(),
        "how long it has been on the dock, so a long hold reads as one"
    );
}

#[tokio::test]
async fn a_held_car_names_what_a_recorded_changes_verdict_owes() {
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations.seed(dock_station_row()).unwrap();
    let (app, jobs) = app_with_kinds(
        Arc::new(InMemoryCadence::new(vec![depth_rule(), clock_rule()])),
        vec![policy_row()],
        Some(stations),
        Some(ship_a_change_workflows()),
    );
    let now = t(NOW);
    // Backlog 8493ca22: every class the item names, from the record. A
    // `freed` car's reviewer claim was released by `boss step release`
    // after its verdict (6618b3c6: car 0966b9e0 read no repair); a
    // `never` car's review step names no run at all.
    for (i, (branch, head, reviewed, verdict, expected)) in [
        ("feat/unrepaired", H1, Some(H1), "changes", Some("repair")),
        ("feat/repaired", H2, Some(H1), "changes", Some("re-review")),
        ("feat/folded-repaired", H2, Some(H1), "changes", None),
        (
            "feat/reserved-repaired",
            H2,
            Some(H1),
            "changes",
            Some("reserved"),
        ),
        (
            "feat/reserved-release",
            H1,
            Some(H1),
            "changes",
            Some("repair"),
        ),
        ("feat/unbound", "", Some(H1), "changes", None),
        ("feat/bad-head", "unreadable", Some(H1), "changes", None),
        ("feat/active-review", H1, None, "changes", None),
        ("feat/other-car", H2, Some(H1), "changes", None),
        ("feat/missing-run", H1, None, "changes", None),
        (
            "feat/freed-unrepaired",
            H1,
            Some(H1),
            "changes",
            Some("repair"),
        ),
        (
            "feat/released-earlier",
            H2,
            Some(H1),
            "release",
            Some("re-review"),
        ),
        ("feat/released", H1, Some(H1), "release", Some("release")),
        (
            "feat/never-reviewed",
            H1,
            None,
            "changes",
            Some("first-review"),
        ),
        ("feat/reserved-never", H1, None, "changes", Some("reserved")),
    ]
    .into_iter()
    .enumerate()
    {
        let car_id = format!("44444444-4444-4444-4444-{i:012}");
        let run_id = format!("5eed5eed-0000-4000-8000-{i:012}");
        let car = job(
            "ship-a-change",
            &car_id,
            "A held car",
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        let mut hold = json!({ "hold": "review required", "hold_sha": head, "agent_run": run_id });
        if branch == "feat/reserved-repaired" {
            hold[boss_jobs::car::RELEASER] = json!("emp-reserved-reviewer");
        } else if branch.starts_with("feat/reserved-") {
            hold[boss_jobs::car::RELEASER] = json!("emp-david");
        }
        if branch == "feat/folded-repaired" {
            hold[boss_jobs::car_fold::FOLDED_INTO] = json!("a4d3f84e-0000-4000-8000-000000000001");
        }
        if branch == "feat/freed-unrepaired" {
            hold["agent_run"] = Value::Null;
            hold[boss_jobs::step_release::KEY] =
                json!({ boss_jobs::step_release::FROM_RUN: run_id });
        }
        let never = branch.ends_with("-never") || branch == "feat/never-reviewed";
        if never {
            hold["agent_run"] = Value::Null;
        }
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Active,
                hold,
            ),
            now,
            &[],
        )
        .await
        .unwrap();

        if branch != "feat/missing-run" && !never {
            let mut metadata = json!({});
            if let Some(reviewed) = reviewed {
                let target = if branch == "feat/other-car" {
                    "22222222-2222-2222-2222-222222222222"
                } else {
                    &car_id
                };
                metadata["review"] = json!({
                    "car": target, "branch": branch, "reviewed_sha": reviewed, "verdict": verdict
                });
            }
            let status = if reviewed.is_some() {
                JobStatus::Closed
            } else {
                JobStatus::Open
            };
            jobs.create_job_at(
                &job("agent-run", &run_id, "Review", status, metadata),
                now,
                &[],
            )
            .await
            .unwrap();
        }

        let (status, body) = get(&app, "operator").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let held = body["held_cars"].as_array().unwrap();
        let row = held.iter().find(|row| row["branch"] == branch).unwrap();
        if branch != "feat/folded-repaired" {
            assert_eq!(row.get("owed"), expected.map(Value::from).as_ref(), "{row}");
        }
        assert_eq!(row["release"]["releasable"], false, "{row}");
        let refusal = row["release"]["refusal"].as_str().unwrap();
        let reason = match branch {
            "feat/repaired" => {
                "Run 5eed5eed recorded CHANGES at 11111111. The held head 22222222 requires a new review."
            }
            "feat/unrepaired" | "feat/bad-head" | "feat/reserved-release" => {
                "verdict is \"changes\", not \"release\""
            }
            "feat/folded-repaired" => "folded into car a4d3f84e",
            "feat/reserved-repaired" => "reserved for emp-reserved-reviewer",
            "feat/unbound" => "records no head its hold was judged at",
            "feat/missing-run" => "the reviewer's run could not be read",
            "feat/other-car" => "review is of car 22222222",
            "feat/released-earlier" => "a review of another head",
            _ => continue,
        };
        assert!(refusal.contains(reason), "{branch}: {refusal}");
    }
}

/// A REVIEW RUN THAT ENDED WITHOUT A VERDICT HIDES NO EARLIER ONE (backlog
/// 44e257f0). Each dispatch writes the review step's `agent_run` over the
/// last, so a newer run that closed with no verdict left the yard judging
/// nothing, while the repair door read past it to the standing CHANGES
/// (6ba6bb80). A newer run still at work is waited for, and a RELEASE the
/// step no longer names is owed a fresh review (1f3f000d).
#[tokio::test]
async fn a_review_run_that_ended_without_a_verdict_hides_no_earlier_verdict() {
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations.seed(dock_station_row()).unwrap();
    let (app, jobs) = app_with_kinds(
        Arc::new(InMemoryCadence::new(vec![depth_rule(), clock_rule()])),
        vec![policy_row()],
        Some(stations),
        Some(ship_a_change_workflows()),
    );
    let now = t(NOW);
    for (i, (branch, earlier, newer, freed, expected)) in [
        (
            "feat/masked-changes",
            Some(("changes", H1)),
            JobStatus::Closed,
            false,
            Some("repair"),
        ),
        (
            "feat/masked-and-freed",
            Some(("changes", H1)),
            JobStatus::Closed,
            true,
            Some("repair"),
        ),
        (
            "feat/masked-older-head",
            Some(("changes", H2)),
            JobStatus::Closed,
            false,
            Some("re-review"),
        ),
        (
            "feat/masked-release",
            Some(("release", H1)),
            JobStatus::Closed,
            false,
            Some("re-review"),
        ),
        (
            "feat/review-at-work",
            Some(("changes", H1)),
            JobStatus::Open,
            false,
            None,
        ),
        (
            "feat/no-verdict-at-all",
            None,
            JobStatus::Closed,
            false,
            None,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let car_id = format!("44444444-4444-4444-4444-{i:012}");
        let earlier_id = format!("0e1de100-0000-4000-8000-{i:012}");
        let newer_id = format!("5eed5eed-0000-4000-8000-{i:012}");
        let car = job(
            "ship-a-change",
            &car_id,
            "A held car",
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        let mut review = json!({ "hold": "review required", "hold_sha": H1 });
        if freed {
            review[boss_jobs::step_release::KEY] =
                json!({ boss_jobs::step_release::FROM_RUN: newer_id });
        } else {
            review["agent_run"] = json!(newer_id);
        }
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Active,
                review,
            ),
            now,
            &[],
        )
        .await
        .unwrap();
        let edge = json!({ "packet": car_id, "step": "review" });
        let mut runs = vec![(newer_id, newer, edge.clone(), 1)];
        if let Some((verdict, reviewed)) = earlier {
            let mut judged = edge;
            judged["review"] = json!({
                "car": car_id, "branch": branch, "reviewed_sha": reviewed, "verdict": verdict
            });
            runs.push((earlier_id, JobStatus::Closed, judged, 2));
        }
        for (id, status, metadata, hours_ago) in runs {
            let at = now - chrono::Duration::hours(hours_ago);
            let mut run = job("agent-run", &id, "Review", status, metadata);
            run.opened_at = Some(at);
            jobs.create_job_at(&run, at, &[]).await.unwrap();
        }

        let (status, body) = get(&app, "operator").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let held = body["held_cars"].as_array().unwrap();
        let row = held.iter().find(|row| row["branch"] == branch).unwrap();
        assert_eq!(row.get("owed"), expected.map(Value::from).as_ref(), "{row}");
        // The door still judges the run the step names: nothing here
        // makes a car releasable.
        assert_eq!(row["release"]["releasable"], false, "{row}");
        let refusal = row["release"]["refusal"].as_str().unwrap();
        let named = refusal
            .contains("ended without a verdict. The latest recorded verdict is run 0e1de100");
        assert_eq!(named, expected.is_some(), "{branch}: {refusal}");
    }
}

/// A FOLDED CAR WHOSE CARRIER WAS SPENT SAYS SO (design 2f75d67d D2,
/// backlog 6e6ab9ac): "an abandoned carrier leaves the folded car closed
/// by nothing and drawn as orphaned". The row named the carrier and said
/// it lands when that car lands, whatever the carrier had become; the
/// yard now reads the carrier and carries how it was spent. A carrier
/// still in flight carries nothing, and neither does an unfolded car.
#[tokio::test]
async fn a_folded_car_names_a_carrier_spent_without_landing() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);
    let abandoned = "a4d3f84e-0000-4000-8000-000000000001";
    let in_flight = "a4d3f84e-0000-4000-8000-000000000002";
    for (id, status, outcome) in [
        (abandoned, JobStatus::Closed, json!("abandoned")),
        (in_flight, JobStatus::Open, Value::Null),
    ] {
        let mut md = json!({ "branch": format!("fix/carrier-{}", &id[30..]) });
        if !outcome.is_null() {
            md["outcome"] = outcome;
        }
        jobs.create_job_at(&job("ship-a-change", id, "A carrier", status, md), now, &[])
            .await
            .unwrap();
    }
    for (i, (branch, into)) in [
        ("feat/orphaned", Some(abandoned)),
        ("feat/riding", Some(in_flight)),
        ("feat/unfolded", None),
    ]
    .into_iter()
    .enumerate()
    {
        let car_id = format!("66666666-6666-4666-8666-{i:012}");
        let car = job(
            "ship-a-change",
            &car_id,
            "A held car",
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        let mut md = json!({ "hold": "waiting on a node" });
        if let Some(into) = into {
            md[boss_jobs::car_fold::FOLDED_INTO] = json!(into);
        }
        jobs.add_step_at(
            &step(&car.id, "review", "Open for review", StepStatus::Active, md),
            now,
            &[],
        )
        .await
        .unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let held = body["held_cars"].as_array().unwrap();
    let row = |branch: &str| {
        held.iter()
            .find(|row| row["branch"] == branch)
            .unwrap_or_else(|| panic!("{branch} in {body}"))
    };
    assert_eq!(
        row("feat/orphaned")["carrier_spent"],
        "closed, outcome 'abandoned'",
        "{body}"
    );
    assert_eq!(row("feat/orphaned")["folded_into"], abandoned);
    for branch in ["feat/riding", "feat/unfolded"] {
        assert!(
            row(branch).get("carrier_spent").is_none(),
            "{}",
            row(branch)
        );
    }
}

/// A RELEASED hold — `hold: false`, the marker written off rather than
/// the key deleted — is no hold. `truthy`/`is_some` readings differ from
/// the marker definition on exactly this value, and a car stranded in
/// the held lane by that difference would never board again. The lane
/// reads `stranded::marked`, the one definition.
#[tokio::test]
async fn a_released_hold_puts_the_car_back_in_the_dock_lane() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_dock_with_holds(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    let dock: Vec<&str> = body["dock"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["branch"].as_str().unwrap())
        .collect();
    assert_eq!(
        dock,
        vec!["feat/free", "feat/released"],
        "a released hold boards again: {}",
        body["dock"]
    );
    let held: Vec<&str> = body["held_cars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["branch"].as_str().unwrap())
        .collect();
    assert_eq!(held, vec!["feat/held"]);
}

/// The depth that fires a train counts boardable cars only. Measured
/// live on 2026-09-10: `dock_depth: 2, threshold_met: true, "2 car(s)
/// parked now — the dock threshold is met"` while BOTH cars were held
/// and neither could board. The conductor's own predicate had always
/// excluded them; the read-model now agrees with it.
#[tokio::test]
async fn a_held_car_does_not_count_toward_the_dock_depth() {
    let mut d = depth_rule();
    d.min_dock_depth = Some(2);
    let (app, jobs) = app_with(vec![d, clock_rule()], vec![policy_row()]);
    seed_dock_with_holds(&jobs).await;
    let (_, body) = get(&app, "operator").await;

    let b = &body["boarding"];
    assert_eq!(b["dock_depth"], 2, "free + released, not the held one");
    assert_eq!(b["threshold_met"], true);
}

/// A held green is read by its HOLD, not by its place in the recency
/// window. David, 2026-09-15: the dev-pod car (gate-run 3164b0d5,
/// green on `--hold` since 17:56Z 09-14) stopped showing as held after
/// 80 gate-runs opened behind it — the cross-ref read the newest
/// `GATE_RUN_WINDOW` runs and the one state that exists to be SEEN until
/// a person releases it fell off the end. A limit is not a filter
/// (backlog 2fa96d34). One window of newer runs plus one is the exact
/// flood that hid it.
#[tokio::test]
async fn a_held_green_older_than_the_window_is_still_named_by_the_held_lane() {
    use boss_jobs::yard::GATE_RUN_WINDOW;

    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    // The held green: gated green, no car, an operator's hold reason,
    // opened the day BEFORE the flood so `opened_on desc` puts it last.
    let mut held = job(
        "gate-run",
        "77777777-7777-7777-7777-777777777777",
        "gate feat/held-old",
        JobStatus::Closed,
        json!({ "branch": "feat/held-old", "hold": "lands at the next restart" }),
    );
    held.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    jobs.create_job_at(&held, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &held.id,
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({ "verdict": "green" }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();

    // One window of newer runs, plus one — every one opened after the
    // held green, none of them held.
    for i in 0..=GATE_RUN_WINDOW {
        let newer = job(
            "gate-run",
            &format!("88888888-8888-8888-8888-{i:012}"),
            &format!("gate feat/newer-{i}"),
            JobStatus::Closed,
            json!({ "branch": format!("feat/newer-{i}") }),
        );
        jobs.create_job_at(&newer, now, &[]).await.unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK);

    let held_lane = body["held"].as_array().unwrap();
    assert_eq!(
        held_lane.len(),
        1,
        "the held green is named whatever gated after it: {body}"
    );
    assert_eq!(held_lane[0]["branch"], "feat/held-old");
    assert_eq!(held_lane[0]["reason"], "lands at the next restart");
    assert_eq!(held_lane[0]["packet_id"], held.id.to_string());

    // The payload SAYS the recency lanes were cut: the page can tell an
    // operator "lanes read the newest N runs" rather than let an empty
    // stranded lane read as a fact about the whole record.
    assert_eq!(body["gate_runs_truncated"], true, "{body}");
    assert_eq!(body["gate_run_window"], GATE_RUN_WINDOW, "{body}");
}

/// The other leg: a record that fits inside the window is not reported
/// as cut, so the notice is a reading, not a fixture.
#[tokio::test]
async fn a_record_inside_the_window_is_not_reported_truncated() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (_, body) = get(&app, "operator").await;
    assert_eq!(body["gate_runs_truncated"], false, "{body}");
}

/// A held gate-run and `newer` later holds stacked on top of it, every
/// one still owed: closed, with no car. They were train gates until the
/// held read stopped asking for those (backlog aad6c5db); a hold the
/// query leaves out fills no page, so only owed ones turn it.
async fn seed_held_green_under_owed_holds(jobs: &InMemoryJobs, newer: usize) -> Job {
    let now = t(NOW);
    let mut held = job(
        "gate-run",
        "77777777-7777-7777-7777-777777777777",
        "gate feat/held-old",
        JobStatus::Closed,
        json!({ "branch": "feat/held-old", "hold": "lands at the next restart" }),
    );
    held.opened_on = NaiveDate::from_ymd_opt(2026, 9, 2).unwrap();
    jobs.create_job_at(&held, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &held.id,
            "gate",
            "Gate",
            StepStatus::Completed,
            json!({ "verdict": "green" }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();
    for i in 0..newer {
        let owed = job(
            "gate-run",
            &format!("99999999-9999-9999-9999-{i:012}"),
            &format!("gate feat/owed-{i}"),
            JobStatus::Closed,
            json!({ "branch": format!("feat/owed-{i}"), "hold": "awaits a review" }),
        );
        jobs.create_job_at(&owed, now, &[]).await.unwrap();
    }
    held
}

/// THE HELD READ HAS NO CAP (backlog 4e918604). It turned at most five
/// pages of 400 and, past them, logged a warning and judged the yard
/// from the 2000 rows it held: measured 2026-10-19, 2214 held gate-runs
/// on record, the warning fired 176 times in 15 minutes — once per map
/// read — and every region, border and the mover's reading judged held
/// runs from 2000 of them. An absence judged from a capped page is a
/// read that could not finish passed off as an empty one. 2001 newer
/// holds is the old cap plus one, so the held green sits exactly where
/// the capped read stopped looking. It replaces the one-page-plus-one
/// pin that held the page turn while the cap stood.
#[tokio::test]
async fn a_held_green_behind_more_holds_than_the_old_cap_is_still_read() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_held_green_under_owed_holds(&jobs, 2001).await;

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let held_lane = body["held"].as_array().unwrap();
    assert_eq!(
        held_lane
            .iter()
            .map(|h| h["branch"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["feat/held-old"],
        "the held green past 2000 newer holds is named: {body}"
    );
}

/// The other half of the same defect: a held page that FAILS mid-read
/// was a `break` with the rows already read, so the yard answered 200
/// from a partial held set. A held read that cannot finish fails the
/// yard, naming why, as the open gate-run read beside it already did.
#[tokio::test]
async fn a_held_read_that_fails_past_its_first_page_fails_the_yard() {
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_held_green_under_owed_holds(&jobs, 2001).await;
    jobs.fail_jobs_list("gate-run", 1000);

    let (status, text) = get_text(&app, "operator").await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a partial held set is not an answer: {text}"
    );
    assert!(text.contains("unreadable"), "says why: {text}");
}

/// The yard's answer as text — an error body is prose, and the test
/// needs its words.
async fn get_text(app: &axum::Router, role: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/yard/status")
                .header("x-boss-user", user_header(role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// A gate-run's steps ARE its verdict. Read as empty, the stranded green
/// in `seed_full` had no green, and it fell out of the stranded lane
/// under a 200 (backlog f6c97006). A failed read now fails the yard,
/// naming the packet, as a failed train steps read already did
/// (31783deb).
#[tokio::test]
async fn a_gate_run_whose_steps_cannot_be_read_fails_the_yard_naming_it() {
    const STRANDED: &str = "55555555-5555-5555-5555-555555555555";
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    seed_full(&jobs).await;
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "control: {body}");
    assert_eq!(body["stranded"][0]["packet_id"], STRANDED, "{body}");

    jobs.fail_steps_read(&JobId::from_uuid(Uuid::parse_str(STRANDED).unwrap()));
    let (status, text) = get_text(&app, "operator").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    assert!(text.contains(STRANDED), "names the packet: {text}");
}

/// A converge's evidence is on its `run` step. Read as empty, a converge
/// that LANDED a config car read as a packet with no run inside a window
/// that reaches the merge — and the siding said `converging`, a
/// confident not-yet. A failed read leaves the window unread, and the
/// row says so (backlog f6c97006).
#[tokio::test]
async fn a_converge_whose_steps_cannot_be_read_leaves_the_landing_unread() {
    const TRAIN: &str = "aaaaaaaa-0000-0000-0000-000000000001";
    const CAR: &str = "aaaaaaaa-0000-0000-0000-000000000002";
    const CONVERGE: &str = "aaaaaaaa-0000-0000-0000-000000000003";
    let (app, jobs) = app_with(vec![depth_rule(), clock_rule()], vec![policy_row()]);
    let now = t(NOW);

    let train = job(
        "pr-train",
        TRAIN,
        "train #300",
        JobStatus::Open,
        json!({ "boarded_jobs": [CAR], "delivery_channel": "config" }),
    );
    jobs.create_job_at(&train, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &train.id,
            "merged",
            "Merged into main",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-03T06:45:00Z", "merge_ref": "abcdef123456" }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();
    let car = job(
        "ship-a-change",
        CAR,
        "a manifest fix",
        JobStatus::Open,
        json!({ "branch": "fix/manifest", "delivery_channel": "config", "train": TRAIN }),
    );
    jobs.create_job_at(&car, now, &[]).await.unwrap();
    // Opened before the merge, so the window reaches it: "none matched"
    // would be a reading, which is exactly what makes an empty run wrong.
    let converge = job(
        "maintenance-cluster-converge",
        CONVERGE,
        "cluster converge",
        JobStatus::Closed,
        json!({ "opened_at": "2026-09-03T06:00:00Z", "closed_at": "2026-09-03T07:00:00Z" }),
    );
    jobs.create_job_at(&converge, now, &[]).await.unwrap();
    jobs.add_step_at(
        &step(
            &converge.id,
            "run",
            "run",
            StepStatus::Completed,
            json!({ "result": "ok", "build_head": "abcdef123456" }),
        ),
        now,
        &[],
    )
    .await
    .unwrap();

    let landing_of = |body: &Value| {
        body["sidings"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == CAR))
            .map(|r| r["landing"]["kind"].clone())
            .unwrap_or(Value::Null)
    };
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(landing_of(&body), "landed", "control: {body}");

    jobs.fail_steps_read(&converge.id);
    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        landing_of(&body),
        "unread",
        "an unread converge is not a converging one: {body}"
    );
}

/// WHAT A HELD CAR'S RELEASE RESTS ON, ON ITS ROW (backlog ed8e5c85,
/// David 2026-10-09: "I can't see them, can't see why they are held,
/// nor can I easily release them when they are ready"). Each held car
/// carries its reviewer run, the verdict, the head that review read
/// against the head the hold was placed at, the reviewer's SAFE line,
/// the models, and the release door's own answer. A car reviewed at its
/// held head is releasable. A car whose review read another head is not,
/// and says why in the door's words.
#[tokio::test]
async fn a_held_cars_row_carries_what_its_release_rests_on() {
    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations.seed(dock_station_row()).unwrap();
    let mut d = depth_rule();
    d.min_dock_depth = Some(1);
    let (app, jobs) = app_with_kinds(
        Arc::new(InMemoryCadence::new(vec![d])),
        vec![policy_row()],
        Some(stations),
        Some(ship_a_change_workflows()),
    );
    let now = t(NOW);
    for (car_id, run_id, branch, reviewed) in [
        (
            "22222222-2222-2222-2222-222222222222",
            "5eed5eed-0000-4000-8000-000000000001",
            "feat/a",
            H1,
        ),
        (
            "44444444-4444-4444-4444-444444444444",
            "5eed5eed-0000-4000-8000-000000000002",
            "feat/b",
            H2,
        ),
    ] {
        let car = job(
            "ship-a-change",
            car_id,
            "A held car",
            JobStatus::Open,
            json!({ "branch": branch }),
        );
        jobs.create_job_at(&car, now, &[]).await.unwrap();
        let mut review_md =
            json!({ "hold": "trust-boundary car", "hold_sha": H1, "agent_run": run_id });
        // The release rule's record of a door refusal, as
        // `jobs_release_on_review::refusal_record` writes it (backlog
        // 60993cda): the car it could not release says so on its row.
        if branch == "feat/b" {
            review_md[boss_jobs::car::AUTO_RELEASE] = json!({
                "review": run_id, "outcome": "refused",
                "why": "boss release: REFUSED — a review of another head is no review of this one",
                "by": "automation:rule:release-a-held-car-on-its-reviewer-verdict",
                "at": "2026-09-03T11:05:00+00:00",
            });
        }
        jobs.add_step_at(
            &step(
                &car.id,
                "review",
                "Open for review",
                StepStatus::Active,
                review_md,
            ),
            now,
            &[],
        )
        .await
        .unwrap();
        let run = job(
            "agent-run",
            run_id,
            "review the held car",
            JobStatus::Closed,
            json!({
                "model": "opus-5[1m]",
                "model_observed": { "observed": "opus-5-5" },
                "review": {
                    "car": car_id, "branch": branch, "reviewed_sha": reviewed,
                    "verdict": "release", "at": "2026-09-03T11:00:00Z",
                    "findings": "### VERDICT: release\nSAFE TO RELEASE WITHOUT DAVID: yes. Narrow.",
                },
            }),
        );
        jobs.create_job_at(&run, now, &[]).await.unwrap();
        let building = step(
            &run.id,
            "building",
            "Building",
            StepStatus::Active,
            json!({}),
        );
        jobs.add_step_at(&building, now, &[]).await.unwrap();
        let source_result = jobs.record_step_metadata_at(&building.id,boss_jobs::release_window::SOURCE_KEY,
            &json!({"car":car_id,"head":reviewed,"base":H1,"main":H1,"path":boss_jobs::release_window::MANIFEST_PATH,"mode":"100644","base_mode":"100644","base_manifest":"kind: ConfigMap\nmetadata:\n  name: boss-machine-gate\ndata:\n  mode: report\n","manifest":"kind: ConfigMap\nmetadata:\n  name: boss-machine-gate\ndata:\n  mode: report\n","diff":""}),
            &boss_core::publisher::EventStamp::new("test",boss_core::actor::ActorId::automation("review"))).await.unwrap();
        let boss_jobs::first_record::FirstRecordResult::Recorded(source) = source_result else {
            panic!("fixture source was not recorded")
        };
        let mut source_run = jobs.get_job(&run.id).await.unwrap().unwrap();
        source_run.metadata["review"]["source_binding"] =
            json!({"digest":source.digest,"event_id":source.event_id});
        jobs.update_job_at(&source_run, source_run.status, now, &[])
            .await
            .unwrap();
    }

    let (status, body) = get(&app, "operator").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let held = body["held_cars"].as_array().unwrap();
    assert_eq!(held.len(), 2, "{body}");
    let row = |branch: &str| {
        held.iter()
            .find(|h| h["branch"] == branch)
            .unwrap_or_else(|| panic!("{branch} in {body}"))["release"]
            .clone()
    };
    let a = row("feat/a");
    assert_eq!(a["releasable"], true, "{a}");
    assert_eq!(a["refusal"], Value::Null, "{a}");
    assert_eq!(a["review"], "5eed5eed-0000-4000-8000-000000000001");
    assert_eq!(a["verdict"], "release");
    assert_eq!(a["reviewed_sha"], H1);
    assert_eq!(a["head"], H1);
    assert_eq!(a["head_matches"], true);
    // Whose release it is and whether a verdict stands at the held head
    // are fields, not only the refusal's prose (backlog ee9a627a).
    assert_eq!(a["verdict_stands"], true, "{a}");
    assert_eq!(a["releaser"], Value::Null, "reserved for no one: {a}");
    assert_eq!(
        a["safe_line"],
        "SAFE TO RELEASE WITHOUT DAVID: yes. Narrow."
    );
    assert_eq!(a["reviewer_model"]["observed"], "opus-5-5");
    // The observation is a cross-check; only a launcher's record decides
    // a match, and this run has none (backlog e6b05dd6).
    assert_eq!(a["reviewer_model"]["matches"], Value::Null);
    assert!(
        a["reviewer_model"]["says"]
            .as_str()
            .unwrap()
            .contains("launched unknown"),
        "{a}"
    );
    // A TROUBLED PACKET LOOKS TROUBLED (backlog 60993cda): the car the
    // release rule tried and failed to release carries the rule's record
    // on its row; the car nobody tried carries none.
    let held_row = |branch: &str| {
        held.iter()
            .find(|h| h["branch"] == branch)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert!(
        held_row("feat/a").get("auto_release").is_none(),
        "{}",
        held_row("feat/a")
    );
    let tried = &held_row("feat/b")["auto_release"];
    assert_eq!(tried["outcome"], "refused", "{tried}");
    assert_eq!(tried["review"], "5eed5eed-0000-4000-8000-000000000002");
    assert_eq!(
        tried["by"],
        "automation:rule:release-a-held-car-on-its-reviewer-verdict"
    );
    assert_eq!(tried["at"], "2026-09-03T11:05:00+00:00");
    assert!(
        tried["why"].as_str().unwrap().contains("another head"),
        "{tried}"
    );
    let b = row("feat/b");
    assert_eq!(b["releasable"], false, "{b}");
    assert_eq!(b["head_matches"], false, "{b}");
    assert_eq!(b["verdict_stands"], false, "{b}");
    assert!(
        b["refusal"]
            .as_str()
            .unwrap()
            .contains("a review of another head is no review of this one"),
        "{b}"
    );

    // The door the row's control calls refuses the same car in the same
    // words, and a granted release still passes the merge door's write
    // gate: this caller reads every packet but holds no step update, so
    // it is refused there and the hold stays on.
    // Each body names the hold the asker judged (review 792b871a N1).
    let post = |car: &'static str, review: &'static str, hold: &'static str| {
        let app = app.clone();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/jobs/{car}/release"))
                        .header("x-boss-user", user_header("operator"))
                        .header("content-type", "application/json")
                        .body(Body::from(
                            json!({ "review": review, "hold": { "reason": hold, "sha": H1 } })
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    let shown = "trust-boundary car";
    let (status, text) = post(
        "44444444-4444-4444-4444-444444444444",
        "5eed5eed-0000-4000-8000-000000000002",
        shown,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.starts_with("boss release: REFUSED — "), "{text}");
    assert!(text.contains("another head"), "{text}");
    // A hold other than the one the car carries is refused before the
    // write, naming both.
    let (status, text) = post(
        "22222222-2222-2222-2222-222222222222",
        "5eed5eed-0000-4000-8000-000000000001",
        "an older reason",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(text.contains("\"an older reason\""), "{text}");
    assert!(text.contains("\"trust-boundary car\""), "{text}");
    let (status, text) = post(
        "22222222-2222-2222-2222-222222222222",
        "5eed5eed-0000-4000-8000-000000000001",
        shown,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let (_, body) = get(&app, "operator").await;
    assert_eq!(
        body["held_cars"].as_array().unwrap().len(),
        2,
        "a refused write leaves both cars held: {body}"
    );
}
