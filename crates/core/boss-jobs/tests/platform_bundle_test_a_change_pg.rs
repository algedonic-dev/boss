//! The gates station admits with `test-a-change` (backlog 4d416279,
//! design ac03ddee position 5, revised by design d3870570: Testing is one
//! station for single changes and assembled trains).
//!
//! These tests drive the rows AS SHIPPED in `infra/platform/` through the
//! real doors, the way `platform_bundle_marshal_a_car_pg` drives the
//! first station protocol: the publish lint and its return-contract
//! guarantee (dbcc0fed), the platform seed of the station rows, the
//! production frame push (074cb7c8), and `return_station_frame_at`, which
//! writes the declared outputs onto the packet in the transaction that
//! records the pop.
//!
//! NOT HERE, because it is not built: Engineering's routing of the four
//! outcomes, and any protocol that routes a change to the station. The
//! steps are completed here as the verdict's reader completes them, the
//! second half of the file with `boss_jobs::gate_answers`. That reader
//! itself is driven over these rows in boss-dispatcher-handlers
//! (`a_testing_frame_is_answered_by_its_gate_run`).

use std::collections::BTreeSet;
use std::path::Path;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::events::{JOB_CREATED, JOB_UPDATED, STATION_FRAME_POPPED};
use boss_jobs::failure_facts::failure_facts;
use boss_jobs::gate_answers::answers;
use boss_jobs::pools::{load_pools, platform_pools_path};
use boss_jobs::registry::{
    PgWorkflows, WorkflowRegistry, WorkflowSpec, platform_bundle_path, reevaluate_station_frame,
};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_frames::FramePushed;
use boss_jobs::station_queue::step_addressed_in;
use boss_jobs::station_seed::{load_stations_beside, seed_stations};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationRegistry, StationSpec};
use boss_testing::TestDb;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

const KIND: &str = "test-a-change";
/// The default admission duties the protocol runs before its `test`.
const DUTIES: usize = 5;
const RECEIPT: &str = r#"{"head":"c90876d34a8d","mode":"auto","verdict":"green"}"#;
const SHA: &str = "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

fn protocol(kind: &str) -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == kind)
        .unwrap_or_else(|| panic!("{kind} ships in the platform bundle"))
}

fn stations_bundle() -> Vec<StationSpec> {
    load_stations_beside(Path::new(platform_bundle_path()))
        .expect("the platform station bundle sits beside the workflows")
        .expect("the platform station bundle parses")
}

fn gates() -> StationSpec {
    stations_bundle()
        .into_iter()
        .find(|s| s.name == boss_jobs::stations::GATES_STATION)
        .expect("the gates station ships in the platform bundle")
}

/// The shipped bundles, published the way the platform seed publishes
/// them at every start: the workflows, then the stations judged against
/// them.
async fn publish(db: &TestDb) -> StationSpec {
    let stamp = stamp();
    let workflows = load_workflows(platform_bundle_path()).expect("the platform bundle parses");
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&workflows, stamp.actor(), stamp.timestamp)
        .await
        .expect("test-a-change passes the publish lint and its return-contract guarantee");
    let pools = load_pools(platform_pools_path()).expect("the platform pools parse");
    let stations = PgStations::new(db.pool.clone());
    seed_stations(
        &stations,
        &stations_bundle(),
        &pools,
        stamp.actor(),
        stamp.timestamp,
        false,
    )
    .await
    .expect("the station bundle publishes");
    let live = stations
        .get_active(boss_jobs::stations::GATES_STATION)
        .await
        .expect("the gates station is live");
    assert_eq!(live.admits_with.as_deref(), Some(KIND));
    live
}

/// An open packet of `kind`: a car or a train, the two lanes' work.
async fn packet(repo: &PgJobs, kind: &str) -> JobId {
    let mut job = Job::new(
        kind,
        Subject::new("custom", "testing"),
        "A change to test",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    let stamp = stamp();
    let opened = stamp.event(JOB_CREATED, serde_json::to_value(&job).unwrap());
    repo.create_job_at(&job, stamp.timestamp, &[opened])
        .await
        .unwrap();
    job.id
}

async fn admit(repo: &PgJobs, job: JobId, station: &StationSpec) -> FramePushed {
    repo.admit_station_frame_at(
        &job,
        station.id.as_deref().unwrap(),
        Uuid::new_v4(),
        &stamp(),
    )
    .await
    .unwrap()
    .expect("the gates station admits the change with its protocol")
}

/// Complete one frame step with the fields it records.
async fn complete(repo: &PgJobs, frame: &FramePushed, title: &str, fields: Value) -> Step {
    for id in &frame.step_ids {
        let mut step = repo.get_step(id).await.unwrap().unwrap();
        if step.spec_slug.as_deref() != Some(title) {
            continue;
        }
        step.status = StepStatus::Completed;
        if !step.metadata.is_object() {
            step.metadata = json!({});
        }
        for (k, v) in fields.as_object().unwrap() {
            step.metadata[k] = v.clone();
        }
        repo.update_step(&step).await.unwrap();
        return step;
    }
    panic!("the {KIND} frame has no `{title}` step")
}

/// One visit: `steps` completed in order, then the frame popped through
/// its last step. Answers the outcome, or the refusal in words.
async fn visit(
    repo: &PgJobs,
    job: JobId,
    frame: &FramePushed,
    steps: &[(&str, Value)],
) -> Result<String, String> {
    let mut last = None;
    for (title, fields) in steps {
        last = Some(complete(repo, frame, title, fields.clone()).await);
    }
    repo.return_station_frame_at(&job, last.expect("a visit completes a step").id, &stamp())
        .await
        .map(|popped| popped.expect("the terminal returns the frame").outcome)
        .map_err(|why| why.to_string())
}

fn red_visit() -> Vec<(&'static str, Value)> {
    vec![
        ("test", json!({"verdict": "failed"})),
        ("judged", json!({"receipt": RECEIPT, "sha": SHA})),
        ("name-failures", json!({"failed_checks": "clippy, test"})),
        ("red", json!({})),
    ]
}

fn green_visit() -> Vec<(&'static str, Value)> {
    vec![
        ("test", json!({"verdict": "green"})),
        ("judged", json!({"receipt": RECEIPT, "sha": SHA})),
        ("green", json!({})),
    ]
}

async fn held(repo: &PgJobs, job: JobId, field: &str) -> Option<Value> {
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    packet
        .metadata
        .get(format!("return_output.{field}"))
        .cloned()
}

#[test]
fn the_gates_station_declares_test_a_change_and_the_protocol_names_it_owner() {
    let station = gates();
    assert_eq!(station.admits_with.as_deref(), Some(KIND));
    let protocol = protocol(KIND);
    assert_eq!(
        protocol.metadata["owner"].as_str(),
        station.id.as_deref(),
        "D1: the protocol is namespaced to the station that admits with it"
    );
    let outcomes: Vec<(String, BTreeSet<String>)> = protocol.metadata["returns"]["outcomes"]
        .as_array()
        .expect("test-a-change declares a return contract")
        .iter()
        .map(|o| {
            let fields = o["required_fields"]
                .as_array()
                .expect("every outcome requires fields")
                .iter()
                .map(|f| f.as_str().unwrap().to_string())
                .collect();
            (o["outcome"].as_str().unwrap().to_string(), fields)
        })
        .collect();
    let want = |outcome: &str, fields: &[&str]| {
        (
            outcome.to_string(),
            fields
                .iter()
                .map(|f| format!("return_output.{f}"))
                .collect::<BTreeSet<_>>(),
        )
    };
    assert_eq!(
        outcomes,
        vec![
            want("green", &["receipt", "verdict", "sha"]),
            want("red", &["receipt", "verdict", "failed-checks"]),
            want("refused", &["reason"]),
            want("turned-away", &["reason"]),
            want("lost", &["reason"]),
        ],
        "the four outcomes 4d416279 names and the intake's own, each with its fields"
    );
}

/// The verdict words live in two rows, so they are held equal (CLAUDE.md
/// §9a): what a gate-run can record is what a frame's `test` step can be
/// answered with. `withdrawn` is the one left out, because a withdrawn
/// run tested nothing and the frame waits for the next.
#[test]
fn the_protocol_takes_every_verdict_a_gate_can_leave_but_a_withdrawal() {
    let words = |kind: &str, step: &str| -> BTreeSet<String> {
        protocol(kind)
            .steps
            .iter()
            .find(|s| s.title == step)
            .unwrap_or_else(|| panic!("{kind} has a `{step}` step"))
            .fields
            .iter()
            .find(|f| f.name == "verdict")
            .unwrap_or_else(|| panic!("{kind} `{step}` records a verdict"))
            .field_type
            .split('|')
            .map(str::to_string)
            .collect()
    };
    let mut gate = words("gate-run", "record-verdict");
    assert!(gate.remove("withdrawn"), "{gate:?}");
    assert_eq!(words(KIND, "test"), gate);
}

/// THE DUTIES ARE THE DEFAULT'S, NOT NAMESAKES (631e65d8, design 187ab077
/// D1), as marshal-a-car's are: what each asks and when it runs, held
/// equal so the two files cannot drift apart (CLAUDE.md §9a).
#[test]
fn the_five_duties_are_the_defaults_own_steps_before_the_test() {
    let default = load_workflows(
        boss_testing::repo_root()
            .join("infra/platform/station-protocols/default-station-admission.toml"),
    )
    .expect("the staged default parses")
    .remove(0);
    let asked = |spec: &WorkflowSpec| -> Vec<Value> {
        spec.steps
            .iter()
            .take(DUTIES)
            .map(|s| json!([s.title, s.kind, s.ready_when, s.fields]))
            .collect()
    };
    let duties = default.steps.iter().filter(|s| s.terminal.is_none());
    assert_eq!(duties.count(), DUTIES);
    assert_eq!(asked(&protocol(KIND)), asked(&default));
}

/// The intake is the station's own work and stands in its queue: no
/// gate-run exists yet to stand beside.
#[test]
fn every_duty_stands_at_the_gates_station() {
    let station = gates();
    for duty in protocol(KIND).steps.iter().take(DUTIES) {
        assert_eq!(
            duty.metadata_defaults["at"].as_str(),
            station.id.as_deref(),
            "`{}`",
            duty.title
        );
        assert!(duty.metadata_defaults.get("fulfilled_by").is_none());
    }
}

/// A change under test never stands in the gates queue beside the
/// gate-run that tests it: the gate-run is the one packet there, and the
/// one that takes a place. Every work step after the duties says so, so
/// none can be added that resolves to the station through the owner.
#[test]
fn a_change_under_test_is_not_a_second_packet_in_the_gates_queue() {
    let station = gates();
    let inside = BTreeSet::from([
        station.name.clone(),
        station.id.clone().expect("the gates station has an id"),
    ]);
    let protocol = protocol(KIND);
    let job = JobId::new();
    let mut judged = 0;
    let work = protocol.steps.iter().filter(|s| s.terminal.is_none());
    for spec in work.skip(DUTIES) {
        assert_eq!(
            spec.metadata_defaults["fulfilled_by"], "gate-run",
            "`{}` is answered by the gate-run",
            spec.title
        );
        let mut step = Step::new(job, &spec.kind, &spec.title, 0);
        step.spec_slug = Some(spec.title.clone());
        step.status = StepStatus::Ready;
        assert!(
            !step_addressed_in(&inside, Some(&protocol), &step),
            "`{}` would stand in the gates queue",
            spec.title
        );
        judged += 1;
    }
    assert_eq!(judged, 4, "every work step was judged");
}

/// One protocol serves both lanes: a car and a train each pop green
/// carrying the receipt, the verdict and the commit that was tested.
#[tokio::test(flavor = "multi_thread")]
async fn a_green_gate_returns_a_car_and_a_train_with_the_evidence() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    for kind in ["ship-a-change", "pr-train"] {
        let job = packet(&repo, kind).await;
        let frame = admit(&repo, job, &station).await;
        assert_eq!(frame.workflow_kind, KIND);
        assert_eq!(
            visit(&repo, job, &frame, &green_visit()).await.as_deref(),
            Ok("green"),
            "{kind}"
        );
        assert_eq!(held(&repo, job, "receipt").await, Some(json!(RECEIPT)));
        assert_eq!(held(&repo, job, "verdict").await, Some(json!("green")));
        assert_eq!(held(&repo, job, "sha").await, Some(json!(SHA)));
        assert_eq!(held(&repo, job, "failed-checks").await, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_red_gate_returns_the_change_naming_what_failed() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &station).await;
    assert_eq!(
        visit(&repo, job, &frame, &red_visit()).await.as_deref(),
        Ok("red")
    );
    assert_eq!(
        held(&repo, job, "failed-checks").await,
        Some(json!("clippy, test"))
    );
    assert_eq!(held(&repo, job, "receipt").await, Some(json!(RECEIPT)));
    assert_eq!(held(&repo, job, "verdict").await, Some(json!("failed")));
}

/// A verdict names what failed: a red whose failed checks are blank
/// returns nothing, and the change stays at the station.
#[tokio::test(flavor = "multi_thread")]
async fn a_red_that_names_no_check_does_not_leave_the_station() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &station).await;
    let mut steps = red_visit();
    steps[2].1 = json!({"failed_checks": " "});
    let why = visit(&repo, job, &frame, &steps)
        .await
        .expect_err("a red naming nothing is refused");
    assert!(why.contains("failed-checks"), "{why}");
    assert_eq!(
        held(&repo, job, "verdict").await,
        None,
        "nothing was written"
    );
}

/// An infrastructure refusal is its own outcome: it says why and names no
/// failed check, so a parent reading it has nothing to strike a car with.
/// A lost run is the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_gate_that_judged_nothing_returns_a_reason_and_no_red() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    for outcome in ["refused", "lost"] {
        let job = packet(&repo, "ship-a-change").await;
        let frame = admit(&repo, job, &station).await;
        let steps = [
            ("test", json!({"verdict": outcome})),
            ("unjudged", json!({"reason": "disk floor: 61GB free"})),
            (outcome, json!({})),
        ];
        assert_eq!(
            visit(&repo, job, &frame, &steps).await.as_deref(),
            Ok(outcome)
        );
        assert_eq!(
            held(&repo, job, "reason").await,
            Some(json!("disk floor: 61GB free"))
        );
        assert_eq!(held(&repo, job, "failed-checks").await, None, "{outcome}");
        assert_eq!(held(&repo, job, "receipt").await, None, "{outcome}");
    }
}

/// Every `return_output.*` key the packet holds.
async fn outputs(repo: &PgJobs, job: JobId) -> Value {
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    let held = packet.metadata.as_object().unwrap().iter();
    Value::Object(
        held.filter(|(key, _)| key.starts_with("return_output."))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    )
}

/// A write to the packet by anyone but a station's return.
async fn edit(db: &TestDb, job: JobId, patch: Value) {
    let written = sqlx::query(
        "UPDATE jobs SET metadata = jsonb_strip_nulls(metadata || $2::jsonb) WHERE id::text = $1",
    )
    .bind(job.to_string())
    .bind(patch)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(written.rows_affected(), 1);
}

/// The packet states and pops the log recorded, oldest first.
async fn recorded(db: &TestDb, job: JobId) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT kind, payload FROM event_outbox
          WHERE (kind = $1 AND payload->>'id' = $3) OR (kind = $2 AND payload->>'job_id' = $3)
          ORDER BY id",
    )
    .bind(JOB_UPDATED)
    .bind(STATION_FRAME_POPPED)
    .bind(job.to_string())
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

const REPAIRED_RECEIPT: &str = r#"{"head":"0f1e2d3c4b5a","mode":"auto","verdict":"green"}"#;
const REPAIRED_SHA: &str = "0f1e2d3c4b5a69788796a5b4c3d2c90876d34a8d";

/// The gate-run that passes the repaired change, at its new head.
fn repaired_visit() -> Vec<(&'static str, Value)> {
    let mut steps = green_visit();
    steps[1].1 = json!({"receipt": REPAIRED_RECEIPT, "sha": REPAIRED_SHA});
    steps
}

fn repaired_outputs() -> Value {
    json!({
        "return_output.receipt": REPAIRED_RECEIPT,
        "return_output.sha": REPAIRED_SHA,
        "return_output.verdict": "green",
    })
}

/// THE STATION'S LATEST RETURN IS WHAT THE PACKET HOLDS OF IT (4d416279,
/// review 5ac22fdd F3). A red that was repaired returns green, and the
/// checks the first visit failed leave with it: an outcome writes only
/// its own fields, so `failed-checks` would otherwise stand beside the
/// green.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_visit_returns_with_only_its_own_outputs() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let first = admit(&repo, job, &station).await;
    assert_eq!(
        visit(&repo, job, &first, &red_visit()).await.as_deref(),
        Ok("red")
    );
    let red = outputs(&repo, job).await;
    assert_eq!(red["return_output.failed-checks"], json!("clippy, test"));

    let second = admit(&repo, job, &station).await;
    assert_eq!(
        outputs(&repo, job).await,
        red,
        "the first outcome stands until the second is known"
    );
    assert_eq!(
        visit(&repo, job, &second, &repaired_visit())
            .await
            .as_deref(),
        Ok("green")
    );
    assert_eq!(outputs(&repo, job).await, repaired_outputs());

    // THE EARLIER VALUES ARE STILL READ, in the state the log recorded
    // with the first pop and on the first visit's own steps.
    let log = recorded(&db, job).await;
    let kinds: Vec<&str> = log.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            JOB_UPDATED,
            STATION_FRAME_POPPED,
            JOB_UPDATED,
            STATION_FRAME_POPPED
        ],
        "each return records the packet once, with its pop"
    );
    let state = &log[0].1["metadata"];
    assert_eq!(state["return_output.failed-checks"], json!("clippy, test"));
    assert!(log[2].1["metadata"]["return_output.failed-checks"].is_null());
    let mut kept = None;
    for id in &first.step_ids {
        let step = repo.get_step(id).await.unwrap().unwrap();
        kept = kept.or(step.metadata.get("failed_checks").cloned());
    }
    assert_eq!(kept, Some(json!("clippy, test")));

    // A RE-SENT RETURN READS THE RECORDED ONE, the first visit's as well
    // as the second's: neither clears nor writes again.
    for (frame, title, outcome) in [(&second, "green", "green"), (&first, "red", "red")] {
        let mut terminal = None;
        for id in &frame.step_ids {
            let step = repo.get_step(id).await.unwrap().unwrap();
            terminal = terminal.or((step.spec_slug.as_deref() == Some(title)).then_some(step.id));
        }
        let again = repo
            .return_station_frame_at(&job, terminal.unwrap(), &stamp())
            .await
            .unwrap()
            .expect("the recorded return");
        assert_eq!(again.outcome, outcome);
    }
    assert_eq!(recorded(&db, job).await, log);
    assert_eq!(outputs(&repo, job).await, repaired_outputs());

    // THE LOG REBUILDS IT, the cleared key included.
    edit(&db, job, json!({"return_output.failed-checks": "stale"})).await;
    let bus: std::sync::Arc<dyn boss_core::port::EventBus> = boss_testing::RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 500)
        .await
        .expect("the outbox relays");
    boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("the log replays");
    assert_eq!(outputs(&repo, job).await, repaired_outputs());
}

/// Every way back in: an outcome that writes none of the first one's
/// fields, one that writes the same field, and a third visit after a
/// second. What stands is always the last outcome's and nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn every_later_visit_replaces_what_the_one_before_it_returned() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let unjudged = |outcome: &'static str, reason: &str| {
        vec![
            ("test", json!({"verdict": outcome})),
            ("unjudged", json!({"reason": reason})),
            (outcome, json!({})),
        ]
    };
    let reason = |verdict: &str, why: &str| json!({"return_output.reason": why, "return_output.verdict": verdict});
    for (steps, outcome, want) in [
        (
            unjudged("refused", "disk floor: 61GB free"),
            "refused",
            reason("refused", "disk floor: 61GB free"),
        ),
        (
            unjudged("refused", "disk floor: 12GB free"),
            "refused",
            reason("refused", "disk floor: 12GB free"),
        ),
        (
            unjudged("lost", "node bounced"),
            "lost",
            reason("lost", "node bounced"),
        ),
        (
            red_visit(),
            "red",
            json!({
                "return_output.receipt": RECEIPT,
                "return_output.sha": SHA,
                "return_output.verdict": "failed",
                "return_output.failed-checks": "clippy, test",
            }),
        ),
        (
            unjudged("lost", "node bounced"),
            "lost",
            reason("lost", "node bounced"),
        ),
        (repaired_visit(), "green", repaired_outputs()),
    ] {
        let frame = admit(&repo, job, &station).await;
        assert_eq!(
            visit(&repo, job, &frame, &steps).await.as_deref(),
            Ok(outcome)
        );
        assert_eq!(outputs(&repo, job).await, want, "{outcome}");
    }
}

/// ONLY THE STATION'S OWN. Admission returns a `reason` too, so the key
/// alone does not say whose it is: the one admission wrote stays through
/// both of Testing's visits, and Testing does not write over it.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_visit_leaves_what_another_station_returned() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let admission = PgStations::new(db.pool.clone())
        .get_active("admission")
        .await
        .expect("the admission station is live");
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &admission).await;
    let refused = [
        ("sort", json!({"result": "refused"})),
        ("refuse", json!({"reason": "names no file"})),
        ("refused", json!({})),
    ];
    assert_eq!(
        visit(&repo, job, &frame, &refused).await.as_deref(),
        Ok("refused")
    );
    for (steps, outcome) in [(red_visit(), "red"), (repaired_visit(), "green")] {
        let frame = admit(&repo, job, &station).await;
        assert_eq!(
            visit(&repo, job, &frame, &steps).await.as_deref(),
            Ok(outcome)
        );
        assert_eq!(
            held(&repo, job, "reason").await,
            Some(json!("names no file")),
            "{outcome}"
        );
        let checks = held(&repo, job, "failed-checks").await;
        assert_eq!(checks.is_some(), outcome == "red", "{checks:?}");
    }

    let frame = admit(&repo, job, &station).await;
    let lost = [
        ("test", json!({"verdict": "lost"})),
        ("unjudged", json!({"reason": "node bounced"})),
        ("lost", json!({})),
    ];
    let why = visit(&repo, job, &frame, &lost)
        .await
        .expect_err("the reason is admission's");
    assert!(
        why.contains("`return_output.reason` already exists"),
        "{why}"
    );
    // NOTHING HALF DONE: the refused return took its clearing back.
    let mut stands = repaired_outputs();
    stands["return_output.reason"] = json!("names no file");
    assert_eq!(outputs(&repo, job).await, stands);
}

/// A value somebody has since changed is neither cleared nor written
/// over, and the refusal leaves the packet as it stood.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_visit_leaves_an_output_somebody_changed() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &station).await;
    visit(&repo, job, &frame, &red_visit()).await.unwrap();
    edit(&db, job, json!({"return_output.sha": "corrected"})).await;
    let stands = outputs(&repo, job).await;
    let log = recorded(&db, job).await;

    let frame = admit(&repo, job, &station).await;
    let why = visit(&repo, job, &frame, &repaired_visit())
        .await
        .expect_err("somebody else's value stands");
    assert!(
        why.contains("`return_output.sha` was changed on the packet"),
        "{why}"
    );
    assert_eq!(outputs(&repo, job).await, stands);
    assert_eq!(recorded(&db, job).await, log);
}

/// A GREEN NEVER STANDS BESIDE A RED'S CHECKS, EDITED OR NOT (d3893154,
/// F1 of review 64ca0f99). A green does not write `failed-checks`, so an
/// edited value used to be left as the editor's and the green returned
/// beside it. The pop now refuses and names the key, with nothing
/// written, and the same return lands once the key is off the packet.
#[tokio::test(flavor = "multi_thread")]
async fn a_green_does_not_return_beside_an_edited_reds_checks() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &station).await;
    visit(&repo, job, &frame, &red_visit()).await.unwrap();
    edit(
        &db,
        job,
        json!({"return_output.failed-checks": "clippy, and look at fmt"}),
    )
    .await;
    let stands = outputs(&repo, job).await;
    let log = recorded(&db, job).await;

    let frame = admit(&repo, job, &station).await;
    let why = visit(&repo, job, &frame, &repaired_visit())
        .await
        .expect_err("the red's checks stand edited");
    assert!(
        why.contains("`return_output.failed-checks` was changed on the packet"),
        "{why}"
    );
    assert_eq!(outputs(&repo, job).await, stands);
    assert_eq!(recorded(&db, job).await, log);

    edit(&db, job, json!({"return_output.failed-checks": null})).await;
    assert_eq!(
        visit(&repo, job, &frame, &[("green", json!({}))])
            .await
            .as_deref(),
        Ok("green")
    );
    assert_eq!(outputs(&repo, job).await, repaired_outputs());
}

// ---------------------------------------------------------------------
// FROM THE GATE-RUN'S RECORD TO THE OUTCOME (review 5ac22fdd F1). The
// tests above complete the steps they choose. These choose none: the
// frame is driven by the engine's own readiness over the shipped row, and
// each step that becomes ready is completed with what the gate-run's
// record answers, so the outcome is the row's.
// ---------------------------------------------------------------------

/// A closed gate-run as the conductor records it: the verdict, the
/// receipt, and the failure facts the one definition reads from them.
fn gate_run(verdict: &str, receipt: &str) -> Value {
    let mut run = gate_run_without_facts(verdict, receipt);
    let parsed: Option<Value> = serde_json::from_str(receipt).ok();
    for (fact, value) in failure_facts(verdict, parsed.as_ref()).fields() {
        run["steps"][0]["metadata"][fact] = value;
    }
    run
}

/// A gate-run from before the facts were recorded (c02fc3b3).
fn gate_run_without_facts(verdict: &str, receipt: &str) -> Value {
    json!({
        "kind": "gate-run",
        "metadata": {"sha": SHA},
        "steps": [{
            "spec_slug": "record-verdict",
            "metadata": {"verdict": verdict, "receipt": receipt},
        }],
    })
}

const DEADLINE: &str =
    "test: a::b - panicked at x.rs:1:1: port publication deadline expired; elapsed=4.7s";
const ASSERTION: &str = "clippy: a::c - panicked at y.rs:1:1: assertion failed: ok";

/// A red receipt: `checks` failed, with `fails`, while the gate drive
/// stalled for `stall_s` of the `test` check's own interval.
fn red_receipt(checks: &[&str], fails: &[&str], stall_s: u64) -> String {
    let checks: Vec<Value> = checks
        .iter()
        .map(|name| json!({"name": name, "result": "fail"}))
        .collect();
    json!({
        "verdict": "failed",
        "head": SHA,
        "checks": checks,
        "fails": fails,
        "runtime_evidence": {"intervals": [{
            "from": "check-start:test", "to": "check-finish:test", "state": "measured",
            "elapsed_ns": 1_710_000_000_000_u64,
            "stall_usec": {"io.full": stall_s * 1_000_000},
        }]},
    })
    .to_string()
}

/// The duties as a change that passes them all answers them.
fn admitted() -> [(&'static str, Value); DUTIES] {
    let found = |disposition: &str| json!({"disposition": disposition, "evidence": "read"});
    [
        (
            "belongs-here",
            json!({"disposition": "here", "reason": "a pushed branch"}),
        ),
        ("find-duplicate", found("unique")),
        ("check-priority-and-tags", found("present")),
        ("consider-bundle", found("single")),
        (
            "record-return",
            json!({"disposition": "admit", "reason": "every duty passed"}),
        ),
    ]
}

/// Drive a frame from one gate-run to its outcome, or say where it stood.
async fn tested(
    repo: &PgJobs,
    job: JobId,
    frame: &FramePushed,
    gate_run: &Value,
) -> Result<String, String> {
    let row = protocol(KIND);
    let mut answers = answers(gate_run);
    answers.extend(admitted());
    for _ in 0..=row.steps.len() {
        let packet = repo.get_job(&job).await.unwrap().unwrap();
        let mut pinned = row.clone();
        pinned.version = frame.workflow_version;
        let frames = repo.station_frames(&job).await.unwrap();
        let open = frames
            .iter()
            .rfind(|f| f.returned.is_none())
            .expect("the frame stands open");
        let mut steps = repo.list_steps(&job).await.unwrap();
        reevaluate_station_frame(&packet, open, &pinned, &mut steps).unwrap();
        let ready: Vec<&str> = steps
            .iter()
            .filter(|s| frame.step_ids.contains(&s.id) && s.status == StepStatus::Ready)
            .filter_map(|s| s.spec_slug.as_deref())
            .collect();
        let [title] = ready.as_slice() else {
            return Err(format!("one step is ready at a time, not {ready:?}"));
        };
        let spec = row.steps.iter().find(|s| s.title == *title).unwrap();
        if spec.terminal.is_some() {
            return visit(repo, job, frame, &[(title, json!({}))]).await;
        }
        let Some((_, fields)) = answers.iter().find(|(step, _)| step == title) else {
            return Err(format!(
                "`{title}` is ready and the gate-run answers it nothing"
            ));
        };
        StepRegistry::validate_authored_fields(&spec.fields, fields)
            .map_err(|why| format!("`{title}` refused {fields}: {why:?}"))?;
        complete(repo, frame, title, fields.clone()).await;
    }
    Err("the frame never reached an outcome".into())
}

/// Test each gate-run on a packet of its own and judge what came back:
/// the outcome, the checks a red names, and the words of a reason.
async fn expect(cases: &[(&str, Value, &str, Option<&str>)]) {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    for (case, run, outcome, words) in cases {
        let job = packet(&repo, "ship-a-change").await;
        let frame = admit(&repo, job, &station).await;
        assert_eq!(
            tested(&repo, job, &frame, run).await.as_deref(),
            Ok(*outcome),
            "{case}"
        );
        let text = |v: Option<Value>| v.and_then(|v| v.as_str().map(str::to_string));
        let failed = text(held(&repo, job, "failed-checks").await);
        let reason = text(held(&repo, job, "reason").await);
        match *outcome {
            "green" => assert_eq!((failed, reason), (None, None), "{case}"),
            "red" => {
                assert_eq!(failed.as_deref(), *words, "{case}");
                assert_eq!(reason, None, "{case}");
                assert_eq!(held(&repo, job, "sha").await, Some(json!(SHA)), "{case}");
            }
            _ => {
                let reason = reason.unwrap_or_else(|| panic!("{case}: no reason came back"));
                let words = words.expect("a run that judged nothing says why");
                assert!(reason.contains(words), "{case}: {reason}");
                assert_eq!(failed, None, "{case}: nothing was judged, nothing failed");
                assert_eq!(held(&repo, job, "receipt").await, None, "{case}");
            }
        }
    }
}

/// THE FINDING. A `failed` run whose only fact is an equipment fault is
/// no red: it names a check the change did not fail, and a parent that
/// routes a red to repair would strike a clean car for the gate drive
/// (d7e5b016).
#[tokio::test(flavor = "multi_thread")]
async fn a_run_only_the_equipment_failed_returns_refused_in_the_faults_own_words() {
    let pgdata = {
        let entry = include_str!("../src/failure_facts/pgdata-train-panic.txt").trim_ascii_end();
        let mut r: Value = serde_json::from_str(&red_receipt(&["test"], &[entry], 2)).unwrap();
        r["runtime_evidence"]["pgdata"] = json!({
            "state": "measured", "mount": "/gate-pgdata", "full": true,
            "capacity_bytes": 6_442_450_944_u64, "peak_bytes": 6_442_450_944_u64,
        });
        r.to_string()
    };
    expect(&[
        (
            "stall-deadline",
            gate_run("failed", &red_receipt(&["test"], &[DEADLINE], 651)),
            "refused",
            Some("651 s of io.full stall"),
        ),
        (
            "postgres-capacity",
            gate_run("failed", &pgdata),
            "refused",
            Some("No space left on device"),
        ),
    ])
    .await;
}

/// The finding's second half: a `failed` run whose receipt names nothing
/// had no check for `name-failures` and stood at the station for good,
/// with no outcome and no reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_run_that_judged_nothing_returns_refused_and_says_so() {
    let refusal = json!({"verdict": "refused", "refused_because": "disk floor: 61GB free"});
    expect(&[
        (
            "not JSON",
            gate_run("failed", "the pod's log ended here"),
            "refused",
            Some("not readable JSON"),
        ),
        (
            "unreadable",
            gate_run(
                "failed",
                r#"{"verdict":"unreadable","error":"no receipt.json"}"#,
            ),
            "refused",
            Some("no receipt.json"),
        ),
        (
            "names nothing",
            gate_run("failed", &red_receipt(&[], &[], 0)),
            "refused",
            Some("names no failing check"),
        ),
        (
            "the receipt refused",
            gate_run("failed", &refusal.to_string()),
            "refused",
            Some("disk floor: 61GB free"),
        ),
    ])
    .await;
}

/// A product defect is a red, alone or beside an equipment fault
/// (`FailureFacts::strikes`), and the red names the defect's checks: the
/// check the drive stalled is not the change's to repair.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_holds_a_product_defect_returns_red_naming_its_checks() {
    let both = red_receipt(&["test", "clippy"], &[DEADLINE, ASSERTION], 651);
    assert!(
        gate_run("failed", &both)["steps"][0]["metadata"]["equipment_fault"].is_object(),
        "the fixture holds both facts"
    );
    expect(&[
        (
            "a defect",
            gate_run("failed", &red_receipt(&["test"], &[DEADLINE], 2)),
            "red",
            Some("test"),
        ),
        (
            "both facts",
            gate_run("failed", &both),
            "red",
            Some("clippy"),
        ),
        (
            "a defect that names no check",
            gate_run("failed", &red_receipt(&[], &["the build broke"], 0)),
            "red",
            Some(
                "(no check named) an entry names no check, so no check's stall can waive it: \
                 the build broke",
            ),
        ),
    ])
    .await;
}

/// A run from before the facts were recorded carries neither. It is read
/// from its receipt by the same definition, never as a red on its word.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_from_before_the_facts_is_read_from_its_receipt() {
    let old = gate_run_without_facts;
    expect(&[
        (
            "an old defect",
            old("failed", &red_receipt(&["test"], &[DEADLINE], 2)),
            "red",
            Some("test"),
        ),
        (
            "an old stall",
            old("failed", &red_receipt(&["test"], &[DEADLINE], 651)),
            "refused",
            Some("651 s of io.full stall"),
        ),
        (
            "an old red with no readable receipt",
            old("failed", "gone"),
            "refused",
            Some("not readable JSON"),
        ),
        (
            "an old refusal",
            old(
                "refused",
                r#"{"verdict":"refused","refused_because":"61GB free"}"#,
            ),
            "refused",
            Some("61GB free"),
        ),
        (
            "an old loss",
            old("lost", "node bounced"),
            "lost",
            Some("environment ended"),
        ),
    ])
    .await;
}

/// The rest of the table: gate-run's other verdicts, and a green its own
/// record does not bear out, which the conductor does not merge on either
/// (`train_gate::standing`).
#[tokio::test(flavor = "multi_thread")]
async fn a_green_is_returned_only_when_the_record_bears_it_out() {
    let receipt = json!({"verdict": "green", "head": SHA}).to_string();
    let mut contradicted = gate_run("green", &receipt);
    contradicted["steps"][0]["metadata"]["machine_fault"] = json!({
        "kind": "stall-deadline", "checks": ["test"], "io_full_s": 651, "wall_s": 1710,
        "why": "the drive stalled",
    });
    let mut struck = gate_run("green", &receipt);
    struck["steps"][0]["metadata"]["product_defect"] =
        json!({"checks": ["test"], "entries": 1, "why": "test failed"});
    expect(&[
        ("green", gate_run("green", &receipt), "green", None),
        (
            "refused",
            gate_run("refused", r#"{"refused_because":"disk floor"}"#),
            "refused",
            Some("disk floor"),
        ),
        (
            "lost",
            gate_run("lost", "node bounced"),
            "lost",
            Some("environment ended"),
        ),
        (
            "green beside an equipment fault",
            contradicted,
            "refused",
            Some("two halves disagree: the drive stalled"),
        ),
        (
            "green beside a product defect",
            struck,
            "refused",
            Some("two halves disagree: test failed"),
        ),
        (
            "green with no receipt",
            gate_run("green", ""),
            "refused",
            Some("two halves disagree"),
        ),
        (
            "green that names no commit",
            gate_run("green", r#"{"verdict":"green","head":""}"#),
            "refused",
            Some("two halves disagree"),
        ),
    ])
    .await;
}

/// A withdrawn run tested nothing, and neither did one still running:
/// each answers no step, and the frame waits at `test` for the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawn_run_leaves_the_change_waiting_for_the_next() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = packet(&repo, "ship-a-change").await;
    let frame = admit(&repo, job, &station).await;
    for run in [
        gate_run("withdrawn", r#"{"withdrawn_because":"twin"}"#),
        gate_run_without_facts("", ""),
    ] {
        assert_eq!(answers(&run), vec![]);
        let why = tested(&repo, job, &frame, &run).await.unwrap_err();
        assert!(why.starts_with("`test` is ready"), "{why}");
    }
    let next = gate_run(
        "green",
        &json!({"verdict": "green", "head": SHA}).to_string(),
    );
    assert_eq!(
        tested(&repo, job, &frame, &next).await.as_deref(),
        Ok("green")
    );
}
