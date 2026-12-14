//! Engineering's admission station admits with `marshal-a-car` (backlog
//! 00fa31bf, design ac03ddee position 4; the station once called
//! marshalling, named `admission` by 187ab077).
//!
//! The first live station protocol. These tests drive the rows AS
//! SHIPPED in `infra/platform/` through the real doors: the workflow is
//! published through the reconcile door, which runs the publish lint and
//! its return-contract guarantee (dbcc0fed), the station row through the
//! station registry's draft and publish, a packet is admitted with the
//! production frame push (074cb7c8), and the frame returns through
//! `return_station_frame_at`, which writes the declared outputs onto the
//! packet in the transaction that records the pop.
//!
//! NOT HERE: the parent's routing of a popped frame (aae79d4d), the
//! cluster pass that decides which items share a car (5dd77f43's
//! `boss bundle-suggest`, run by the `sort` step's analyst), and the
//! multi-item car itself (c6e4d75e).

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::registry::{
    PgWorkflows, Terminal, WorkflowRegistry, WorkflowSpec, platform_bundle_path,
};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_frames::FramePushed;
use boss_jobs::station_seed::load_stations_beside;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationRegistry, StationSpec};
use boss_testing::TestDb;
use chrono::Utc;
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const KIND: &str = "marshal-a-car";
const ADMISSION: &str = "admission";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

fn protocol() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .expect("the platform bundle parses")
        .into_iter()
        .find(|w| w.kind == KIND)
        .unwrap_or_else(|| panic!("{KIND} ships in the platform bundle"))
}

fn station() -> StationSpec {
    load_stations_beside(Path::new(platform_bundle_path()))
        .expect("the platform station bundle sits beside the workflows")
        .expect("the platform station bundle parses")
        .into_iter()
        .find(|s| s.name == ADMISSION)
        .expect("Engineering's admission station ships in the platform bundle")
}

/// The shipped protocol and station row, published through the real doors.
async fn publish(db: &TestDb) -> StationSpec {
    let stamp = stamp();
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[protocol()], stamp.actor(), stamp.timestamp)
        .await
        .expect("marshal-a-car passes the publish lint and its return-contract guarantee");
    let spec = station();
    let stations = PgStations::new(db.pool.clone());
    stations
        .create_draft(spec.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    stations
        .publish(&spec.name, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    spec
}

/// An open backlog item, as Engineering receives one.
async fn item(repo: &PgJobs) -> JobId {
    let mut job = Job::new(
        "backlog-item",
        Subject::new("custom", "marshal"),
        "An item routed to build",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    repo.create_job(&job).await.unwrap();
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
    .expect("the admission station admits the item with its protocol")
}

/// The frame's step for one protocol step title.
async fn frame_step(repo: &PgJobs, frame: &FramePushed, title: &str) -> Step {
    for id in &frame.step_ids {
        let step = repo.get_step(id).await.unwrap().unwrap();
        if step.spec_slug.as_deref() == Some(title) {
            return step;
        }
    }
    panic!("the {KIND} frame has no `{title}` step")
}

/// Complete one frame step with the fields it records.
async fn complete(repo: &PgJobs, frame: &FramePushed, title: &str, fields: Value) -> Step {
    let mut step = frame_step(repo, frame, title).await;
    step.status = StepStatus::Completed;
    if !step.metadata.is_object() {
        step.metadata = json!({});
    }
    for (k, v) in fields.as_object().unwrap() {
        step.metadata[k] = v.clone();
    }
    repo.update_step(&step).await.unwrap();
    step
}

#[test]
fn admission_declares_marshal_a_car_and_the_protocol_names_admission_its_owner() {
    let station = station();
    assert_eq!(station.admits_with.as_deref(), Some(KIND));
    let protocol = protocol();
    assert_eq!(
        protocol.metadata["owner"].as_str(),
        station.id.as_deref(),
        "D1: the protocol is namespaced to the station that admits with it"
    );
    let mut outcomes: Vec<(String, Vec<String>)> = protocol.metadata["returns"]["outcomes"]
        .as_array()
        .expect("marshal-a-car declares a return contract")
        .iter()
        .map(|o| {
            let mut fields: Vec<String> = o["required_fields"]
                .as_array()
                .map(|a| a.iter().map(|f| f.as_str().unwrap().to_string()).collect())
                .unwrap_or_default();
            fields.sort();
            (o["outcome"].as_str().unwrap().to_string(), fields)
        })
        .collect();
    outcomes.sort();
    assert_eq!(
        outcomes,
        vec![
            (
                "car-formed".into(),
                vec!["return_output.car".into(), "return_output.items".into()]
            ),
            (
                "data-only".into(),
                vec![
                    "return_output.publish-door".into(),
                    "return_output.registry".into()
                ]
            ),
            ("joined".into(), vec!["return_output.car".into()]),
            ("refused".into(), vec!["return_output.reason".into()]),
        ],
        "the four outcomes 00fa31bf names, each with its fields"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_admitted_at_admission_pops_joined_naming_its_car() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = item(&repo).await;
    let frame = admit(&repo, job, &station).await;
    assert_eq!(frame.workflow_kind, KIND);

    complete(&repo, &frame, "sort", json!({"result": "joined"})).await;
    complete(&repo, &frame, "assemble", json!({"car": "car-7f3a"})).await;
    let terminal = complete(&repo, &frame, "joined", json!({})).await;

    let popped = repo
        .return_station_frame_at(&job, terminal.id, &stamp())
        .await
        .unwrap()
        .expect("the joined terminal returns the frame");
    assert_eq!(popped.outcome, "joined");
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    assert_eq!(packet.metadata["return_output.car"], json!("car-7f3a"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_data_only_item_pops_naming_its_registry_door() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = item(&repo).await;
    let frame = admit(&repo, job, &station).await;

    complete(&repo, &frame, "sort", json!({"result": "data-only"})).await;
    complete(
        &repo,
        &frame,
        "route-data",
        json!({"registry": "workflows", "publish_door": "boss workflow publish"}),
    )
    .await;
    let terminal = complete(&repo, &frame, "data-only", json!({})).await;

    let popped = repo
        .return_station_frame_at(&job, terminal.id, &stamp())
        .await
        .unwrap()
        .expect("the data-only terminal returns the frame");
    assert_eq!(popped.outcome, "data-only");
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    assert_eq!(
        packet.metadata["return_output.registry"],
        json!("workflows")
    );
    assert_eq!(
        packet.metadata["return_output.publish-door"],
        json!("boss workflow publish")
    );
}

/// A forming item pops `car-formed` naming the car and its items.
#[tokio::test(flavor = "multi_thread")]
async fn the_forming_item_pops_car_formed_naming_the_car_and_its_items() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = item(&repo).await;
    let frame = admit(&repo, job, &station).await;

    complete(&repo, &frame, "sort", json!({"result": "car-formed"})).await;
    complete(&repo, &frame, "assemble", json!({"car": "car-7f3a"})).await;
    complete(&repo, &frame, "form", json!({"items": "a1,b2,c3"})).await;
    let terminal = complete(&repo, &frame, "car-formed", json!({})).await;

    let popped = repo
        .return_station_frame_at(&job, terminal.id, &stamp())
        .await
        .unwrap()
        .expect("the car-formed terminal returns the frame");
    assert_eq!(popped.outcome, "car-formed");
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    assert_eq!(packet.metadata["return_output.car"], json!("car-7f3a"));
    assert_eq!(packet.metadata["return_output.items"], json!("a1,b2,c3"));
}

/// The finish line's last clause: publish refuses a marshal-a-car version
/// with a terminal outside its contract.
#[tokio::test(flavor = "multi_thread")]
async fn publish_refuses_a_marshal_a_car_version_with_a_terminal_outside_its_contract() {
    let db = TestDb::new().await;
    let mut stray = protocol();
    let mut extra = stray
        .steps
        .iter()
        .find(|s| s.title == "refused")
        .expect("marshal-a-car has a refused terminal")
        .clone();
    extra.title = "abandoned".into();
    extra.terminal = Some(Terminal {
        outcome: "abandoned".into(),
    });
    stray.steps.push(extra);
    // The authoring door: draft, then publish, which runs the publish lint.
    let stamp = stamp();
    let registry = PgWorkflows::for_fixture(db.pool.clone());
    let refused = match registry
        .create_draft(stray, stamp.actor(), stamp.timestamp)
        .await
    {
        Err(e) => e,
        Ok(_) => registry
            .publish(KIND, stamp.actor(), stamp.timestamp)
            .await
            .expect_err("a terminal outside the contract is refused"),
    };
    let why = format!("{refused:?} {refused}");
    assert!(
        why.contains("abandoned"),
        "the refusal names the terminal: {why}"
    );
    assert!(
        registry.get_active(KIND).await.is_err()
            || registry
                .get_active(KIND)
                .await
                .is_ok_and(|w| w.steps.iter().all(|s| s.title != "abandoned")),
        "the refused version never goes live"
    );
}
