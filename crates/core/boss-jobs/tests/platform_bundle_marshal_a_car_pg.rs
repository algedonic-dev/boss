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
//! The protocol extends the default one (631e65d8, design 187ab077 D1), so
//! the five default duties run before its own steps. That the row
//! satisfies the duty rule is held where the rule is judged, in
//! `stations_pg` and `a_declared_protocol_keeps_the_default_duties_pg`.
//!
//! NOT HERE: the parent's routing of a popped frame (aae79d4d), the
//! cluster pass that decides which items share a car (5dd77f43's
//! `boss bundle-suggest`, run by the `consider-bundle` step's analyst),
//! and the multi-item car itself (c6e4d75e).

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::EventStamp;
use boss_jobs::registry::{
    PgWorkflows, Terminal, WorkflowRegistry, WorkflowSpec, platform_bundle_path,
    reevaluate_station_frame,
};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_frames::FramePushed;
use boss_jobs::station_seed::load_stations_beside;
use boss_jobs::step_registry::StepRegistry;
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
    item_marked(repo, json!({})).await
}

async fn item_marked(repo: &PgJobs, marks: Value) -> JobId {
    let mut job = Job::new(
        "backlog-item",
        Subject::new("custom", "marshal"),
        "An item routed to build",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = marks;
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
            // Nothing exists yet for it to name (11557efa).
            ("ready".into(), vec![]),
            ("refused".into(), vec!["return_output.reason".into()]),
        ],
        "the four outcomes 00fa31bf names and `ready`, each with its fields"
    );
}

/// THE DUTIES ARE THE DEFAULT'S, NOT NAMESAKES (631e65d8). The publish
/// rule compares a duty's title and kind; this compares what it asks and
/// when it runs, so the two files cannot drift apart (CLAUDE.md §9a).
#[test]
fn the_five_duties_are_the_defaults_own_steps_before_the_stations() {
    let default = load_workflows(
        boss_testing::repo_root().join("infra/platform/workflows/default-station-admission.toml"),
    )
    .expect("the staged default parses")
    .remove(0);
    let asked = |spec: &WorkflowSpec| -> Vec<Value> {
        spec.steps
            .iter()
            .take(5)
            .map(|s| json!([s.title, s.kind, s.ready_when, s.fields]))
            .collect()
    };
    let duties = default.steps.iter().filter(|s| s.terminal.is_none());
    assert_eq!(duties.count(), 5);
    assert_eq!(asked(&protocol()), asked(&default));
}

/// The default protocol's five duties as an item that passes them all
/// answers them (design 187ab077 D4).
fn passed() -> Vec<(&'static str, Value)> {
    vec![
        (
            "belongs-here",
            json!({"disposition": "here", "reason": "a change to the tree"}),
        ),
        (
            "find-duplicate",
            json!({"disposition": "unique", "evidence": "1,648 open items read"}),
        ),
        (
            "check-priority-and-tags",
            json!({"disposition": "present", "evidence": "standard; area jobs"}),
        ),
        (
            "consider-bundle",
            json!({"disposition": "bundle", "evidence": "with a1 and b2"}),
        ),
        (
            "record-return",
            json!({"disposition": "admit", "reason": "every duty passed"}),
        ),
    ]
}

/// `duties` in order up to `title`, which answers `fields` instead.
fn stopped_at(title: &str, fields: Value) -> Vec<(&'static str, Value)> {
    let mut answers = passed();
    let at = answers.iter().position(|(t, _)| *t == title).unwrap();
    answers.truncate(at + 1);
    answers[at].1 = fields;
    answers
}

/// Drive one item through a frame, completing whichever step the pinned
/// row makes ready with the next answer, which must be the answer to it.
/// Returns the outcome and every `return_output.*` the packet then holds.
async fn marshalled(
    repo: &PgJobs,
    station: &StationSpec,
    answers: &[(&str, Value)],
) -> (String, Value) {
    let row = protocol();
    let job = item(repo).await;
    let frame = admit(repo, job, station).await;
    assert_eq!(frame.workflow_kind, KIND);
    let mut answers = answers.iter();
    loop {
        let packet = repo.get_job(&job).await.unwrap().unwrap();
        let mut pinned = row.clone();
        pinned.version = frame.workflow_version;
        let frames = repo.station_frames(&job).await.unwrap();
        let mut steps = repo.list_steps(&job).await.unwrap();
        reevaluate_station_frame(&packet, &frames[0], &pinned, &mut steps).unwrap();
        let ready: Vec<&str> = steps
            .iter()
            .filter(|s| s.status == StepStatus::Ready)
            .filter_map(|s| s.spec_slug.as_deref())
            .collect();
        let [title] = ready.as_slice() else {
            panic!("one step is ready at a time, not {ready:?}");
        };
        let spec = row.steps.iter().find(|s| s.title == *title).unwrap();
        if spec.terminal.is_some() {
            assert_eq!(answers.next(), None, "`{title}` came before its time");
            let terminal = complete(repo, &frame, title, json!({})).await;
            let popped = repo
                .return_station_frame_at(&job, terminal.id, &stamp())
                .await
                .unwrap()
                .expect("the terminal returns the frame");
            let packet = repo.get_job(&job).await.unwrap().unwrap();
            let held = packet.metadata.as_object().unwrap().iter();
            let outputs = held
                .filter(|(key, _)| key.starts_with("return_output."))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            return (popped.outcome, Value::Object(outputs));
        }
        let (answered, fields) = answers
            .next()
            .unwrap_or_else(|| panic!("`{title}` is ready and nothing answers it"));
        assert_eq!(answered, title, "the next step to be ready");
        StepRegistry::validate_authored_fields(&spec.fields, fields)
            .unwrap_or_else(|why| panic!("`{title}` refused {fields}: {why:?}"));
        complete(repo, &frame, title, fields.clone()).await;
    }
}

/// AN ITEM THAT PASSES THE DEFAULT'S DUTIES is then sorted, and leaves by
/// one of the five outcomes carrying exactly that outcome's fields. The
/// reason the intake recorded stays on the frame: on the packet it would
/// stop a later station from returning a reason of its own (4d416279).
#[tokio::test(flavor = "multi_thread")]
async fn an_item_that_passes_the_duties_is_sorted_and_returns_its_outcome() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    for (result, steps, outputs) in [
        (
            "car-formed",
            vec![
                ("assemble", json!({"car": "car-7f3a"})),
                ("form", json!({"items": "a1,b2,c3"})),
            ],
            json!({"return_output.car": "car-7f3a", "return_output.items": "a1,b2,c3"}),
        ),
        (
            "joined",
            vec![("assemble", json!({"car": "car-7f3a"}))],
            json!({"return_output.car": "car-7f3a"}),
        ),
        (
            "data-only",
            vec![(
                "route-data",
                json!({"registry": "workflows", "publish_door": "boss workflow publish"}),
            )],
            json!({
                "return_output.registry": "workflows",
                "return_output.publish-door": "boss workflow publish",
            }),
        ),
        // No car exists until a build is under way, so none is asked for.
        ("ready", vec![], json!({})),
        (
            "refused",
            vec![("refuse", json!({"reason": "names no file"}))],
            json!({"return_output.reason": "names no file"}),
        ),
    ] {
        let mut answers = passed();
        answers.push(("sort", json!({"result": result})));
        answers.extend(steps);
        assert_eq!(
            marshalled(&repo, &station, &answers).await,
            (result.to_string(), outputs)
        );
    }
}

/// AN ITEM A DUTY STOPS is never sorted. The duties after the one that
/// stopped it do not run, the intake records the return, and the item
/// leaves `refused` with its reason, so a parent routes no outcome for it.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_a_duty_stops_returns_refused_without_being_sorted() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let returned = json!({"disposition": "return", "reason": "stopped at intake"});
    for (duty, fields, recorded) in [
        (
            "belongs-here",
            json!({"disposition": "not-here", "reason": "Finance's to route"}),
            &returned,
        ),
        (
            "find-duplicate",
            json!({"disposition": "duplicate", "evidence": "a1 is the older item"}),
            &returned,
        ),
        (
            "check-priority-and-tags",
            json!({"disposition": "missing", "evidence": "no area"}),
            &returned,
        ),
        // Every duty passed, and the intake still says return.
        (
            "consider-bundle",
            json!({"disposition": "single", "evidence": "nothing related"}),
            &returned,
        ),
        // A duty stopped it, so the word `admit` does not admit it.
        (
            "belongs-here",
            json!({"disposition": "not-here", "reason": "Finance's to route"}),
            &json!({"disposition": "admit", "reason": "a slip"}),
        ),
    ] {
        let mut answers = stopped_at(duty, fields);
        answers.push(("record-return", recorded.clone()));
        answers.push(("refuse", json!({"reason": "what it needs"})));
        assert_eq!(
            marshalled(&repo, &station, &answers).await,
            (
                "refused".to_string(),
                json!({"return_output.reason": "what it needs"})
            ),
            "{duty}"
        );
    }
}

/// The tag duty is read by its name, so this protocol's carries what BOSS
/// measured of the item when the station admitted it (36c99a70).
#[tokio::test(flavor = "multi_thread")]
async fn the_tag_duty_carries_what_the_item_lacked_at_admission() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let job = item(&repo).await;
    let frame = admit(&repo, job, &station).await;
    let duty = frame_step(&repo, &frame, "check-priority-and-tags").await;
    let finding = &duty.metadata["measured_at_admission"];
    // The number, as every read serves it (design 67f17da0 D5).
    assert_eq!(finding["priority"], 200);
    assert_eq!(finding["tag_kinds"]["read"], "judged");
}

/// Five of the six tag kinds are required here. `trust-area` is not: most
/// items cross no trust boundary, and no word in its list says so, so
/// requiring it would stop them all (11557efa). Its absence is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_without_a_trust_area_passes_and_one_without_a_size_does_not() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let station = publish(&db).await;
    let marks = json!({
        "area": "jobs",
        "company_outcome": "upkeep",
        "defect_class": "protocol-has-no-true-answer",
        "input_channel": "discovery-while-working",
        "size": "small",
    });
    for (without, outcome, blocking, advisory) in [
        (None, "present", json!([]), json!(["trust-area"])),
        (
            Some("size"),
            "missing",
            json!(["size"]),
            json!(["trust-area"]),
        ),
    ] {
        let mut marks = marks.clone();
        if let Some(key) = without {
            marks.as_object_mut().unwrap().remove(key);
        }
        let job = item_marked(&repo, marks).await;
        let frame = admit(&repo, job, &station).await;
        let duty = frame_step(&repo, &frame, "check-priority-and-tags").await;
        assert_eq!(
            duty.metadata["measured_at_admission"]["tag_requirements"],
            json!({"outcome": outcome, "blocking": blocking, "advisory": advisory}),
            "without {without:?}"
        );
    }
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
