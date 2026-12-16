//! `GET /api/yard/borders` — the IT world map's rails, end-to-end
//! through the real router against the in-memory adapters (design
//! d2154293, car 2).
//!
//! What this pins:
//!
//! 1. **Every declared border is answered once, in layout order**, each
//!    carrying the four things a border is for: what one crossing IS in
//!    words, the rate this window against the previous, what is waiting
//!    to cross with each hold's reason, and the machine that moves it
//!    with its last-fired time.
//! 2. **A machine's silence is read from its OWN record.** The boarding
//!    rule's last firing comes from `cadence_firings`, the one place a
//!    firing is written — not from the crossings, which is what a
//!    surface that had no heartbeat would have to guess from.
//! 3. **Unknown is not zero.** A denied caller gets a well-formed
//!    payload; a border whose rows could not be read says so. Neither
//!    renders as a quiet rail.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::borders::BORDERS;
use boss_jobs::cadence::{CadenceRepository, CadenceRuleRow, InMemoryCadence, NewFiring};
use boss_jobs::delivery::{DeliveryPolicyRepository, InMemoryDeliveryPolicy};
use boss_jobs::dispatcher_firings::{
    DispatcherFiringsRepository, InMemoryDispatcherFirings, LastFiring,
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

const NOW: &str = "2026-09-19T12:00:00Z";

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

/// The boarding rule, declaring a 30-minute heartbeat — what the
/// dock -> track border's machine is judged silent against.
fn depth_rule() -> CadenceRuleRow {
    CadenceRuleRow {
        name: "train-board-on-dock-depth".into(),
        verb: "board".into(),
        basis: "queue-depth".into(),
        every_minutes: Some(30),
        at_times: None,
        min_dock_depth: Some(4),
        cooldown_minutes: Some(120),
        cadence: None,
        anchor_date: None,
        business_calendar: None,
    }
}

fn dock_station_row() -> boss_jobs::StationSpec {
    let mut s = boss_jobs::StationSpec::draft(
        "loading-dock",
        "Loading dock — parked ship-a-change cars",
        boss_jobs::StationKind::Group,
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
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

fn app() -> (axum::Router, Arc<InMemoryJobs>, Arc<dyn CadenceRepository>) {
    app_over(Arc::new(InMemoryJobs::new()), dock_station_row())
}

/// [`app`] over `jobs`, with `dock` for its one station row.
fn app_over(
    jobs: Arc<InMemoryJobs>,
    dock: boss_jobs::StationSpec,
) -> (axum::Router, Arc<InMemoryJobs>, Arc<dyn CadenceRepository>) {
    let policy_client: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            // A NARROWED scope — its own packets only (backlog 0964ba80).
            .allow("sales", Action::Read, Resource::job(), Scope::Self_)
            // A department grant held OUTSIDE its department: the caller
            // sits in `it`, so this translates to no packets at all.
            .allow(
                "outsider",
                Action::Read,
                Resource::job(),
                Scope::Department("finance".into()),
            )
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let cadence: Arc<dyn CadenceRepository> = Arc::new(InMemoryCadence::new(vec![depth_rule()]));
    let delivery: Arc<dyn DeliveryPolicyRepository> = Arc::new(InMemoryDeliveryPolicy::new(vec![]));
    // The dispatcher's firing record (b14afc48): auto-park-on-gate-green
    // fired an hour before NOW, which is what the gates -> dock
    // border must answer with instead of the old "nothing records it".
    // (That hop was marshalling -> dock until backlog 94c6ffd0 put the
    // shop floor between the two, and shop-floor -> dock until design
    // 62de32ae put the gates before the dock — the same crossing, the
    // same machine, each time drawn where a car actually makes it.)
    let dispatcher_firings: Arc<dyn DispatcherFiringsRepository> =
        Arc::new(InMemoryDispatcherFirings::new(vec![(
            "auto-park-on-gate-green".to_string(),
            LastFiring {
                firing_id: "dispatcher:auto-park-on-gate-green:evt-1".into(),
                fired_on: "jobs.gate.green".into(),
                fired_at: t("2026-09-19T11:00:00Z"),
                executed_by: None,
            },
        )]));
    let stations = Arc::new(boss_jobs::InMemoryStations::new());
    stations.seed(dock).expect("seed the dock row");
    let state = JobsApiState {
        stations: Some(stations),
        cadence: Some(cadence.clone()),
        delivery: Some(delivery),
        dispatcher_firings: Some(dispatcher_firings),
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
    (router(state), jobs, cadence)
}

fn job(kind: &str, id: &str, title: &str, status: JobStatus, metadata: Value) -> Job {
    Job {
        id: JobId::from_uuid(Uuid::parse_str(id).unwrap()),
        workflow_version: 16,
        status,
        closed_on: (status == JobStatus::Closed)
            .then(|| NaiveDate::from_ymd_opt(2026, 9, 19).unwrap()),
        metadata,
        ..Job::new(
            kind,
            Subject::new("custom", "s"),
            title,
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 19).unwrap(),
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

/// One car parked on the dock (waiting to board) and one train that
/// arrived this morning — enough traffic for a rate and a queue.
async fn seed(jobs: &InMemoryJobs) {
    let now = t(NOW);
    let car = job(
        "ship-a-change",
        "22222222-2222-2222-2222-222222222222",
        "A fix",
        JobStatus::Open,
        json!({ "branch": "fix/a" }),
    );
    jobs.create_job_at(&car, now, &[]).await.unwrap();
    for s in [
        step(
            &car.id,
            "gate",
            "Green, and observed working",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T10:00:00Z" }),
        ),
        step(
            &car.id,
            "review",
            "Open for review",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    let arrived = job(
        "pr-train",
        "44444444-4444-4444-4444-444444444444",
        "train #469",
        JobStatus::Closed,
        json!({ "outcome": "arrived", "closed_at": "2026-09-19T09:00:00Z", "boarded_jobs": ["x"] }),
    );
    jobs.create_job_at(&arrived, now, &[]).await.unwrap();
}

async fn get(app: &axum::Router, role: &str, uri: &str) -> (StatusCode, Value) {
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
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, v)
}

fn border<'a>(v: &'a Value, from: &str, to: &str) -> &'a Value {
    v["borders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["from"] == from && b["to"] == to)
        .unwrap_or_else(|| panic!("no border {from} -> {to} in {v}"))
}

#[tokio::test]
async fn every_border_carries_its_flow_its_queue_and_its_machine() {
    let (app, jobs, _) = app();
    seed(&jobs).await;
    let (status, v) = get(&app, "operator", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let pairs: Vec<(&str, &str)> = v["borders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["from"].as_str().unwrap(), b["to"].as_str().unwrap()))
        .collect();
    let declared: Vec<(&str, &str)> = BORDERS.iter().map(|s| (s.from, s.to)).collect();
    assert_eq!(pairs, declared, "the declared set, in layout order");
    for b in v["borders"].as_array().unwrap() {
        // Motion's facts (design 31bade8f decision 8, car M1) ride every
        // border — as an explicit null where they cannot be told, never
        // absent, so a reader can tell "cannot tell" from an older server.
        for key in [
            "crossing",
            "rate",
            "waiting",
            "holds",
            "holds_by_class",
            "flowing",
            "held_since",
            "flowing_why",
            "machine",
            "state",
            "why",
        ] {
            assert!(
                b.get(key).is_some(),
                "{} -> {} lacks {key}: {b}",
                b["from"],
                b["to"]
            );
        }
        for key in ["name", "kind", "last_fired", "silent", "why"] {
            assert!(
                b["machine"].get(key).is_some(),
                "{} -> {} machine lacks {key}: {b}",
                b["from"],
                b["to"]
            );
        }
        assert!(
            !b["crossing"].as_str().unwrap().is_empty(),
            "a border says what ONE crossing of it is: {b}"
        );
    }
    assert_eq!(v["window_hours"], 24);
    assert_eq!(v["now"], NOW);

    // The dock has a car on it that has not boarded: the dock -> track
    // border is holding traffic, with the record's own reason on it.
    let boarding = border(&v, "dock", "track");
    assert_eq!(boarding["waiting"], 1, "{boarding}");
    assert_eq!(
        boarding["holds_by_class"],
        json!({ "machine": 1, "person": 0, "unknown": 0, "stuck": 0 }),
        "a parked car is in line for a train: {boarding}"
    );
    assert_eq!(boarding["state"], "clear");
    let hold = &boarding["holds"][0];
    assert_eq!(hold["what"], "fix/a");
    assert!(
        hold["why"].as_str().unwrap().contains("boarding depth"),
        "{hold}"
    );

    // A train arrived this morning: one crossing of track -> arrivals,
    // a rate of one a day at a 24h window, and the stamp to prove it.
    let arrivals = border(&v, "track", "arrivals");
    assert_eq!(arrivals["rate"]["current"], 1.0);
    assert_eq!(arrivals["rate"]["samples"], 1);
    assert_eq!(arrivals["last_crossed"], "2026-09-19T09:00:00+00:00");
    // One crossing in 24h is a mean gap of a day, and three hours of
    // quiet is well inside four of them: flowing, and held since nothing.
    assert_eq!(arrivals["flowing"], true, "{arrivals}");
    assert_eq!(arrivals["held_since"], Value::Null);
}

#[tokio::test(start_paused = true)]
async fn the_machine_is_read_from_its_own_firing_record_and_silence_is_trouble() {
    let (app, jobs, cadence) = app();
    seed(&jobs).await;

    // Never fired: the border says so, and says nothing about silence —
    // "cannot tell" must not render as "fine".
    let (_, v) = get(&app, "operator", "/api/yard/borders").await;
    let boarding = border(&v, "dock", "track");
    assert_eq!(boarding["machine"]["name"], "train-board-on-dock-depth");
    assert_eq!(boarding["machine"]["kind"], "cadence");
    assert_eq!(boarding["machine"]["last_fired"], Value::Null);
    assert_eq!(boarding["machine"]["silent"], Value::Null);
    assert_eq!(boarding["state"], "clear");

    // Fired three hours ago against a declared 30-minute heartbeat,
    // with a car waiting: the border is troubled, and the why names it.
    cadence
        .claim_firing(&NewFiring {
            firing_id: "f1".into(),
            rule_name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: "queue-depth".into(),
            fired_at: t("2026-09-19T09:00:00Z"),
            detail: json!({}),
        })
        .await
        .unwrap();
    // Expire the retained paired map, then observe the background publication.
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    let v = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (status, v) = get(&app, "operator", "/api/yard/borders").await;
            assert_eq!(status, StatusCode::OK, "{v}");
            if border(&v, "dock", "track")["machine"]["last_fired"] == "2026-09-19T09:00:00+00:00" {
                break v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the refreshed map publishes the native firing");
    let boarding = border(&v, "dock", "track");
    assert_eq!(
        boarding["machine"]["last_fired"],
        "2026-09-19T09:00:00+00:00"
    );
    assert_eq!(boarding["machine"]["silent_for_minutes"], 180);
    assert_eq!(boarding["machine"]["expected_every_minutes"], 30);
    assert_eq!(boarding["machine"]["silent"], true);
    assert_eq!(boarding["state"], "troubled");
    assert!(
        boarding["why"]
            .as_str()
            .unwrap()
            .contains("silent for 180m"),
        "{boarding}"
    );

    // The dispatcher rule reads its OWN firing record (b14afc48) — the
    // hop that used to be the only one on the map unable to prove it
    // ran. Its silence stays unjudged: an event rule declares no
    // heartbeat, and a `silent: false` here would be a machine drawn
    // healthy on no evidence.
    let parked = border(&v, "gates", "dock");
    assert_eq!(parked["machine"]["kind"], "dispatcher-rule");
    assert_eq!(
        parked["machine"]["last_fired"], "2026-09-19T11:00:00+00:00",
        "{parked}"
    );
    assert_eq!(parked["machine"]["expected_every_minutes"], Value::Null);
    assert_eq!(parked["machine"]["silent"], Value::Null, "{parked}");
    assert!(
        parked["machine"]["why"]
            .as_str()
            .unwrap()
            .contains("dispatcher_firings"),
        "{parked}"
    );
}

#[tokio::test]
async fn a_window_that_cannot_be_read_is_refused_and_a_denied_caller_gets_a_well_formed_map() {
    let (app, jobs, _) = app();
    seed(&jobs).await;
    let (status, _) = get(&app, "operator", "/api/yard/borders?window=nonsense").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, v) = get(&app, "operator", "/api/yard/borders?window=48h").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["window_hours"], 48);

    // A caller the policy grants nothing: an empty, well-formed set —
    // not a 403, and not a false-empty rail with no shape at all.
    let (status, v) = get(&app, "nobody", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["borders"].as_array().unwrap().len(), BORDERS.len());
    let boarding = border(&v, "dock", "track");
    assert_eq!(boarding["waiting"], 0);
    assert_eq!(boarding["state"], "clear");
}

/// THE MACHINE HALVES ARE SCOPED WITH THE REST (backlog e5f7b51e). The
/// region half answers a caller who reads no packets an empty map; the
/// cadence and dispatcher firing halves asked nothing and answered every
/// machine's last-fired instant — to a request with no identity at all.
/// Now that caller is told the record is withheld from it, never that
/// the machine is quiet, and never that the read failed.
#[tokio::test]
async fn a_caller_who_reads_no_packets_reads_no_machine_firings() {
    let (app, jobs, cadence) = app();
    seed(&jobs).await;
    cadence
        .claim_firing(&NewFiring {
            firing_id: "f1".into(),
            rule_name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: "queue-depth".into(),
            fired_at: t("2026-09-19T09:00:00Z"),
            detail: json!({}),
        })
        .await
        .unwrap();

    // Control: the operator reads both halves.
    let (_, v) = get(&app, "operator", "/api/yard/borders").await;
    assert_eq!(
        border(&v, "dock", "track")["machine"]["last_fired"],
        "2026-09-19T09:00:00+00:00"
    );
    assert_eq!(
        border(&v, "gates", "dock")["machine"]["last_fired"],
        "2026-09-19T11:00:00+00:00"
    );

    let unsigned = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/yard/borders")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unsigned.status(), StatusCode::OK);
    let body = unsigned.into_body().collect().await.unwrap().to_bytes();
    let anonymous: Value = serde_json::from_slice(&body).unwrap();
    let (_, nobody) = get(&app, "nobody", "/api/yard/borders").await;
    for (who, v) in [("nobody", nobody), ("no identity at all", anonymous)] {
        for (from, to) in [("dock", "track"), ("gates", "dock")] {
            let machine = &border(&v, from, to)["machine"];
            assert_eq!(machine["last_fired"], Value::Null, "{who}: {machine}");
            // WITHHELD, not unread (backlog 493cebf3): the record was
            // there and was not read FOR THIS CALLER, and a failure
            // reason in its place sends a reader to diagnose a fault
            // that does not exist.
            let why = machine["why"].as_str().unwrap_or_default();
            assert!(
                why.contains("withheld") && why.contains("reads no packets"),
                "{who}: {machine}"
            );
            assert!(!why.contains("could not be read"), "{who}: {machine}");
            // ...and SAYS it in a structured flag the web reads, never
            // in the prose alone (backlog 1805bac0, CLAUDE.md 9a).
            assert_eq!(machine["withheld"], true, "{who}: {machine}");
        }
    }
}

/// A firing so the machine halves have something to withhold.
async fn fire_the_boarding_rule(cadence: &Arc<dyn CadenceRepository>) {
    cadence
        .claim_firing(&NewFiring {
            firing_id: "f1".into(),
            rule_name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: "queue-depth".into(),
            fired_at: t("2026-09-19T09:00:00Z"),
            detail: json!({}),
        })
        .await
        .unwrap();
}

/// A NARROWED SCOPE READS NO MACHINE FIRINGS EITHER (backlog 0964ba80).
/// The gate above withheld the firing records only from a caller whose
/// scope reads NO packets; one who reads SOME — its own — was handed
/// every machine's last-fired instant. The records are not scoped by
/// packet, so below a full scope they are withheld, as the crossings
/// and the estate hosts are (070de88c) — and the border says WITHHELD,
/// never "could not be read". The control is the operator, off the same
/// two records.
#[tokio::test]
async fn a_narrowed_scope_reads_no_machine_firings() {
    let (app, jobs, cadence) = app();
    seed(&jobs).await;
    fire_the_boarding_rule(&cadence).await;

    let (status, v) = get(&app, "sales", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    for (from, to) in [("dock", "track"), ("gates", "dock")] {
        let machine = &border(&v, from, to)["machine"];
        assert_eq!(machine["last_fired"], Value::Null, "{machine}");
        let why = machine["why"].as_str().unwrap_or_default();
        assert!(
            why.contains("withheld") && why.contains("every packet"),
            "{from} -> {to}: {machine}"
        );
        assert!(!why.contains("could not be read"), "{machine}");
        assert_eq!(machine["withheld"], true, "{machine}");
    }

    // The control: a full scope reads both records — and its payload
    // carries no withheld flag at all (backlog 1805bac0: a full scope's
    // answer does not change).
    let (_, v) = get(&app, "operator", "/api/yard/borders").await;
    for b in v["borders"].as_array().unwrap() {
        assert!(b["machine"].get("withheld").is_none(), "{b}");
    }
    assert_eq!(
        border(&v, "dock", "track")["machine"]["last_fired"],
        "2026-09-19T09:00:00+00:00"
    );
    assert_eq!(
        border(&v, "gates", "dock")["machine"]["last_fired"],
        "2026-09-19T11:00:00+00:00"
    );
}

/// A DEPARTMENT GRANT HELD OUTSIDE ITS DEPARTMENT READS NO PACKETS
/// (review 500f8a23 of backlog 0964ba80). The policy answers it a
/// predicate, not `None`, and the jobs API translates that to an EMPTY
/// scope — so the rows were empty, but the gate beside them read the
/// policy's answer and handed the caller the firing records. The
/// translated scope decides now, and the border says the scope reads no
/// packets, as it says for a caller the policy grants nothing.
#[tokio::test]
async fn a_department_grant_held_outside_its_department_reads_no_machine_firings() {
    let (app, jobs, cadence) = app();
    seed(&jobs).await;
    fire_the_boarding_rule(&cadence).await;

    let (status, v) = get(&app, "outsider", "/api/yard/borders").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    for (from, to) in [("dock", "track"), ("gates", "dock")] {
        let machine = &border(&v, from, to)["machine"];
        assert_eq!(machine["last_fired"], Value::Null, "{machine}");
        let why = machine["why"].as_str().unwrap_or_default();
        assert!(
            why.contains("withheld") && why.contains("reads no packets"),
            "{from} -> {to}: {machine}"
        );
    }
}

/// A PREDECESSOR OUTSIDE THE CALLER'S SCOPE IS NOT DESCRIBED TO IT
/// (review 500f8a23 of backlog 0964ba80). The dock reads each parked
/// car's declared predecessor BY ID, the way the conductor does — and it
/// read it with no scope, so a caller who reads only its own packets saw
/// another owner's car named by branch, with where it stood, in its own
/// car's hold reason. The hold is still judged (the car does not board,
/// and the dock must not promise a train), but the reason says only that
/// a predecessor outside the caller's scope holds it. The control is the
/// operator, whose full scope still reads the predecessor by name.
#[tokio::test]
async fn a_predecessor_outside_the_callers_scope_is_not_named_in_the_hold() {
    let (app, jobs, _) = app();
    let now = t(NOW);
    let mut pred = job(
        "ship-a-change",
        "55555555-5555-5555-5555-555555555555",
        "Another owner's change",
        JobStatus::Open,
        json!({ "branch": "fix/another-owners-branch" }),
    );
    pred.owner_id = "emp-someone-else".into();
    jobs.create_job_at(&pred, now, &[]).await.unwrap();
    let car = job(
        "ship-a-change",
        "22222222-2222-2222-2222-222222222222",
        "A fix",
        JobStatus::Open,
        json!({
            "branch": "fix/a",
            "boards_after": "55555555-5555-5555-5555-555555555555",
        }),
    );
    jobs.create_job_at(&car, now, &[]).await.unwrap();
    for s in [
        step(
            &car.id,
            "gate",
            "Green, and observed working",
            StepStatus::Completed,
            json!({ "completed_at": "2026-09-19T10:00:00Z" }),
        ),
        step(
            &car.id,
            "review",
            "Open for review",
            StepStatus::Ready,
            json!({}),
        ),
    ] {
        jobs.add_step_at(&s, now, &[]).await.unwrap();
    }

    for uri in ["/api/yard/borders", "/api/yard/regions"] {
        let (status, v) = get(&app, "sales", uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {v}");
        let text = v.to_string();
        assert!(
            !text.contains("another-owners-branch")
                && !text.contains("Another owner")
                && !text.contains("STILL IN FLIGHT"),
            "{uri}: a predecessor outside the caller's scope was described to it: {text}"
        );
    }
    let (_, v) = get(&app, "sales", "/api/yard/borders").await;
    let boarding = border(&v, "dock", "track");
    let hold = boarding["holds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["what"] == "fix/a")
        .unwrap_or_else(|| panic!("the caller's own car is not on the dock: {boarding}"));
    assert!(
        hold["why"]
            .as_str()
            .is_some_and(|w| w.contains("outside") && w.contains("scope")),
        "the hold says a predecessor outside the scope holds it: {hold}"
    );

    // The control: the operator's full scope reads it by name and state.
    let (_, v) = get(&app, "operator", "/api/yard/borders").await;
    let boarding = border(&v, "dock", "track");
    let hold = boarding["holds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["what"] == "fix/a")
        .unwrap_or_else(|| panic!("no hold for fix/a: {boarding}"));
    let why = hold["why"].as_str().unwrap_or_default();
    assert!(
        why.contains("fix/another-owners-branch") && why.contains("STILL IN FLIGHT"),
        "{hold}"
    );
}

/// The dock's flow row and the map's two dock borders count the same
/// crossings over the same window (backlog 11fb5155, design 5704c7dc; a
/// fact that lives twice gets an equality test, CLAUDE.md 9a). The marks
/// are the platform row's own, read off its file.
#[tokio::test]
async fn the_docks_flow_row_and_the_maps_dock_borders_count_the_same_crossings() {
    let bundle =
        boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
            .expect("the station bundle loads");
    let declared = bundle
        .iter()
        .find(|s| s.name == "loading-dock")
        .expect("the dock row");
    let jobs = Arc::new(InMemoryJobs::new());
    let at = |hours: i64| t(NOW) - chrono::Duration::hours(hours);
    let done = |job: &JobId, slug: &str, title: &str, hours: i64| Step {
        completed_at: Some(at(hours)),
        ..step(job, slug, title, StepStatus::Completed, json!({}))
    };
    let mut n = 0;
    let mut packet = |kind: &str, status: JobStatus, mut metadata: Value| {
        n += 1;
        if status == JobStatus::Closed {
            metadata["closed_at"] = json!("2026-09-19T11:30:00Z");
        }
        job(
            kind,
            &format!("77777777-0000-4000-8000-{n:012}"),
            "a packet",
            status,
            metadata,
        )
    };
    for (status, metadata, hours) in [
        (JobStatus::Open, json!({"branch": "fix/a", "train": "t"}), 2),
        (JobStatus::Open, json!({"branch": "fix/b"}), 3),
        (
            JobStatus::Open,
            json!({"branch": "fix/c", "hold": "review"}),
            5,
        ),
        (
            JobStatus::Open,
            json!({"branch": "fix/d", "train": "t"}),
            30,
        ),
    ] {
        let car = packet("ship-a-change", status, metadata);
        jobs.create_job_at(&car, at(40), &[]).await.unwrap();
        let gate = done(&car.id, "gate", "Green, and observed working", hours);
        jobs.add_step_at(&gate, at(hours), &[]).await.unwrap();
    }
    for (status, metadata, hours) in [
        (JobStatus::Open, json!({"boarded_jobs": ["a", "d"]}), 1),
        (
            JobStatus::Closed,
            json!({"boarded_jobs": ["e", "f", "g"], "outcome": "arrived"}),
            6,
        ),
        (
            JobStatus::Closed,
            json!({"boarded_jobs": ["h", "i"], "outcome": "cancelled"}),
            7,
        ),
    ] {
        let train = packet("pr-train", status, metadata);
        jobs.create_job_at(&train, at(40), &[]).await.unwrap();
        let collect = done(
            &train.id,
            "collect",
            "Collect what is ready to board",
            hours,
        );
        jobs.add_step_at(&collect, at(hours), &[]).await.unwrap();
    }
    let app = app_over(jobs, declared.clone()).0;

    let (status, map) = get(&app, "operator", "/api/yard/borders?window=24h").await;
    assert_eq!(status, StatusCode::OK, "{map}");
    let (status, flow) = get(&app, "operator", "/api/stations/flow?window_hours=24").await;
    assert_eq!(status, StatusCode::OK, "{flow}");
    let dock = flow["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["station"] == "loading-dock")
        .expect("the dock's row");
    assert_eq!(
        (&dock["arrived"], &dock["departed"]),
        (
            &border(&map, "gates", "dock")["rate"]["samples"],
            &border(&map, "dock", "track")["rate"]["samples"],
        ),
        "{dock}"
    );
    assert_eq!(
        (&dock["arrived"], &dock["departed"]),
        (&3.into(), &5.into())
    );
}
