//! A STATION FRAME'S STEP IS JUDGED BY THE PROTOCOL THE FRAME PINNED
//! (backlog 71bfc9f7, for 4d416279), at every door that judges one.
//!
//! The step doors read one protocol, the packet's. A frame's steps are in
//! no packet's protocol, so the doors found nothing to judge them by and
//! let each write through: a frame step whose `ready_when` did not hold
//! was completed by hand, and a Testing frame's `test` step took a gate's
//! stamp before its intake had admitted the change. Only `boss gate` and
//! the conductor held that rule.
//!
//! The rows as shipped where the claim is about them, two small protocols
//! where it needs a step of the same name on the packet and in the frame,
//! and the real jobs router over Postgres throughout.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{load_pools, platform_pools_path};
use boss_jobs::registry::{
    PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, materialize_steps,
    platform_bundle_path,
};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::station_seed::{load_stations_beside, seed_stations};
use boss_jobs::stations::StationMode;
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{
    JobsRepository, PgJobs, PgStations, StationKind, StationRegistry, StationSpec, testing_frame,
};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::Utc;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const CAR: &str = "ship-a-change";
const RUN: &str = "5f0f6a0e-6c55-4b0c-8d3e-1f6f0f8b9a10";
const LATER_RUN: &str = "7a1f6a0e-6c55-4b0c-8d3e-1f6f0f8b9a11";
const HEAD: &str = "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2";

/// The five duties as a change that passes them all answers them.
const DUTIES: [(&str, &str, &str); 5] = [
    ("belongs-here", "here", "reason"),
    ("find-duplicate", "unique", "evidence"),
    ("check-priority-and-tags", "present", "evidence"),
    ("consider-bundle", "single", "evidence"),
    ("record-return", "admit", "reason"),
];

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

fn app(db: &TestDb) -> Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .allow("ceo", Action::Publish, Resource::workflow(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        kind_registry: Some(
            Arc::new(PgWorkflows::for_fixture(db.pool.clone())) as Arc<dyn WorkflowRegistry>
        ),
        stations: Some(Arc::new(PgStations::new(db.pool.clone())) as Arc<dyn StationRegistry>),
        ..JobsApiState::minimal(
            Arc::new(PgJobs::new(db.pool.clone())),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

/// One open packet with every step of its own protocol, standing in one
/// frame.
struct Standing {
    db: TestDb,
    repo: PgJobs,
    app: Router,
    job: JobId,
}

impl Standing {
    /// A car at the shipped station of that name.
    async fn at(station: &str) -> Self {
        let db = TestDb::new().await;
        let stamp = stamp();
        PgWorkflows::for_fixture(db.pool.clone())
            .bootstrap_reconcile(
                &load_workflows(platform_bundle_path()).expect("the platform bundle parses"),
                stamp.actor(),
                stamp.timestamp,
            )
            .await
            .expect("the platform bundle publishes");
        let stations = PgStations::new(db.pool.clone());
        seed_stations(
            &stations,
            &load_stations_beside(Path::new(platform_bundle_path()))
                .expect("the stations sit beside the workflows")
                .expect("the station bundle parses"),
            &load_pools(platform_pools_path()).expect("the platform pools parse"),
            stamp.actor(),
            stamp.timestamp,
            false,
        )
        .await
        .expect("the station bundle publishes");
        let id = stations.get_active(station).await.unwrap().id.unwrap();
        Self::open(db, CAR, &id).await
    }

    /// A packet of [`OWN`] at a station that admits with [`FRAME`].
    async fn of_two_small_protocols() -> Self {
        Self::of(&small_protocols()).await
    }

    /// The same, of an [`OWN`] and a [`FRAME`] the caller wrote.
    async fn of(protocols: &[WorkflowSpec; 2]) -> Self {
        let db = TestDb::new().await;
        let stamp = stamp();
        PgWorkflows::for_fixture(db.pool.clone())
            .bootstrap_reconcile(protocols, stamp.actor(), stamp.timestamp)
            .await
            .expect("the two protocols publish");
        let stations = PgStations::new(db.pool.clone());
        let spec = StationSpec {
            id: Some(BENCH.into()),
            admits_with: Some(FRAME.into()),
            mode: Some(StationMode::Standing),
            ..StationSpec::draft(
                "bench",
                "Bench",
                StationKind::Group,
                StationPredicate {
                    kind: Some(OWN.into()),
                    ..Default::default()
                },
                stamp.timestamp,
            )
        };
        stations
            .create_draft(spec, stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
        stations
            .publish("bench", stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
        Self::open(db, OWN, BENCH).await
    }

    async fn open(db: TestDb, kind: &str, station: &str) -> Self {
        let repo = PgJobs::new(db.pool.clone());
        let spec = PgWorkflows::for_fixture(db.pool.clone())
            .get_active(kind)
            .await
            .unwrap();
        let mut job = Job::new(
            kind,
            Subject::new("custom", "a-change"),
            "A change",
            "emp-test",
            Priority::Standard,
            Utc::now().date_naive(),
        );
        job.status = JobStatus::Open;
        job.workflow_version = spec.version;
        job.metadata = json!({"branch": "feat/a"});
        repo.create_job(&job).await.unwrap();
        for step in materialize_steps(&spec, &job.subject, job.id, &job.metadata, StepId::new) {
            repo.add_step(&step).await.unwrap();
        }
        repo.admit_station_frame_at(&job.id, station, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .expect("the station admits the packet");
        Self {
            app: app(&db),
            repo,
            db,
            job: job.id,
        }
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Value,
        expect: Option<&Value>,
    ) -> (u16, String) {
        let path = format!("/api/jobs/{}{path}", self.job);
        self.ask(method, &path, body, expect).await
    }

    async fn ask(
        &self,
        method: &str,
        path: &str,
        body: Value,
        expect: Option<&Value>,
    ) -> (u16, String) {
        let user = serde_json::to_string(&User {
            id: "emp-cto".into(),
            role: "ceo".into(),
            access_tier: AccessTier::Operator,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        })
        .unwrap();
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("x-boss-user", user);
        if let Some(expect) = expect {
            request = request.header(
                boss_jobs::step_metadata_write::EXPECT_HEADER,
                expect.to_string(),
            );
        }
        let answer = self
            .app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = answer.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(answer.into_body())
            .await
            .unwrap()
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The newest step of that name: the frame's, where the packet has one
    /// of its own too.
    async fn step(&self, slug: &str) -> Step {
        let steps = self.repo.list_steps(&self.job).await.unwrap();
        steps
            .into_iter()
            .filter(|s| s.spec_slug.as_deref() == Some(slug))
            .max_by_key(|s| s.sort_order)
            .unwrap_or_else(|| panic!("a `{slug}` step"))
    }

    async fn put(&self, step: &Step, status: &str) -> (u16, String) {
        let path = format!("/steps/{}", step.id);
        self.send("PUT", &path, json!({"status": status}), None)
            .await
    }

    async fn merge(&self, step: &Step, patch: Value) -> (u16, String) {
        let path = format!("/steps/{}/metadata", step.id);
        self.send("PATCH", &path, patch, None).await
    }

    async fn answer(&self, duty: &str, said: &str, field: &str) {
        let step = self.step(duty).await;
        let fields = json!({"disposition": said, field: "read"});
        ok(self.merge(&step, fields).await);
        ok(self.put(&step, "completed").await);
    }

    /// Every duty answered so the change is admitted. The service records a
    /// duty whose row states its answer, so that one is read, not written.
    async fn intake(&self) {
        for (duty, said, field) in DUTIES {
            let step = self.step(duty).await;
            if step.status == StepStatus::Completed {
                assert_eq!(step.metadata["disposition"], said, "{duty}");
                let held = &step.metadata["answered_when"]["held"];
                assert!(held.is_string(), "{duty} was recorded: {held}");
            } else {
                self.answer(duty, said, field).await;
            }
        }
    }

    /// The packet as every writer of a stamp reads it.
    async fn served(&self) -> Value {
        let job = self.repo.get_job(&self.job).await.unwrap().unwrap();
        let mut served = serde_json::to_value(&job).unwrap();
        served["steps"] = json!(self.repo.list_steps(&self.job).await.unwrap());
        served
    }

    /// The count the gates' feed serves.
    async fn gates_feed(&self) -> Value {
        let (status, said) = self.ask("GET", "/api/stations/load", json!({}), None).await;
        assert_eq!(status, 200, "{said}");
        let load: Value = serde_json::from_str(&said).unwrap();
        let rows = load["data"].as_array().unwrap();
        let gates = rows.iter().find(|row| row["station"] == "gates");
        gates.expect("the gates' row")["feed"]["count"].clone()
    }

    async fn returned(&self) -> bool {
        let frames = self.repo.station_frames(&self.job).await.unwrap();
        frames.last().expect("a frame").returned.is_some()
    }
}

fn ok((status, said): (u16, String)) {
    assert!((200..300).contains(&status), "{status}: {said}");
}

/// Refused with `status`, saying each of `words`.
fn refused((status, said): (u16, String), want: u16, words: &[&str]) {
    assert_eq!(status, want, "{said}");
    for word in words {
        assert!(said.contains(word), "`{word}` is not in: {said}");
    }
}

// ---------------------------------------------------------------------------
// The step PUT: completing, opening and skipping
// ---------------------------------------------------------------------------

/// THE FINDING (71bfc9f7 F2). The loading dock's `boarded` waits on the
/// packet's `merged` marker. Every step it names is done, so the edge list
/// lets it through, and only its `ready_when` can say it is not time.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_step_whose_ready_when_does_not_hold_is_not_written_by_hand() {
    let car = Standing::at("loading-dock").await;
    car.intake().await;
    let boarded = car.step("boarded").await;
    assert_eq!(boarded.status, StepStatus::Pending);

    for status in ["completed", "ready"] {
        refused(
            car.put(&boarded, status).await,
            409,
            &["ready_when does not hold", "job.metadata.merged"],
        );
    }
    refused(
        car.put(&boarded, "skipped").await,
        409,
        &["skipped by its protocol"],
    );
    assert_eq!(car.step("boarded").await.status, StepStatus::Pending);
    assert!(!car.returned().await, "nothing returned the frame");

    // Its own wait answered, the same write is the protocol's own.
    ok(car
        .send("PATCH", "/metadata", json!({"merged": "true"}), None)
        .await);
    assert_eq!(car.step("boarded").await.status, StepStatus::Ready);
    ok(car.put(&boarded, "completed").await);
    assert!(car.returned().await);
}

/// AN ABORT IS THE PACKET'S, NEVER A FRAME'S. A packet's aborted terminal
/// completes from any open state, because it stops the packet wherever it
/// is. A frame's returns the packet to its parent with an outcome, and a
/// change nobody judged must not come back red.
#[tokio::test(flavor = "multi_thread")]
async fn a_frames_aborted_terminal_waits_for_its_ready_when() {
    let car = Standing::at("gates").await;
    for outcome in ["red", "refused", "lost"] {
        let terminal = car.step(outcome).await;
        assert_eq!(terminal.metadata["outcome_kind"], "aborted");
        refused(car.put(&terminal, "completed").await, 409, &["step"]);
        assert_eq!(car.step(outcome).await.status, StepStatus::Pending);
    }
    assert!(!car.returned().await);

    let abandoned = car.step("abandoned").await;
    assert_eq!(abandoned.status, StepStatus::Pending);
    ok(car.merge(&abandoned, json!({"reason": "not wanted"})).await);
    ok(car.put(&abandoned, "completed").await);
    let job = car.repo.get_job(&car.job).await.unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Closed, "the packet's own still does");
}

/// A frame whose pinned version cannot be read is refused by its name. The
/// packet's protocol is readable here and says nothing about the step, so
/// falling back to it would let the write through.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_whose_version_cannot_be_read_is_refused_by_name() {
    let car = Standing::at("gates").await;
    let frame = car.repo.station_frames(&car.job).await.unwrap().remove(0);
    sqlx::query("ALTER TABLE workflows DISABLE TRIGGER USER")
        .execute(&car.db.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM workflows WHERE kind = 'test-a-change'")
        .execute(&car.db.pool)
        .await
        .unwrap();
    let named = [
        frame.id.to_string(),
        format!("test-a-change@v{}", frame.admitted.workflow_version),
    ];
    let named: Vec<&str> = named.iter().map(String::as_str).collect();

    let (first, test) = (car.step("belongs-here").await, car.step("test").await);
    ok(car
        .merge(&first, json!({"disposition": "here", "reason": "read"}))
        .await);
    refused(car.put(&first, "completed").await, 500, &named);
    refused(car.put(&first, "skipped").await, 500, &named);
    let red = car.step("red").await;
    refused(car.put(&red, "completed").await, 500, &named);
    refused(
        car.merge(&test, json!({"gate_run": RUN})).await,
        500,
        &named,
    );
    refused(
        car.send(
            "POST",
            &format!("/steps/{}/claim", first.id),
            json!({}),
            None,
        )
        .await,
        503,
        &named,
    );
    assert_eq!(car.step("belongs-here").await.status, StepStatus::Ready);
    let test = car.step("test").await;
    assert_eq!(test.status, StepStatus::Pending);
    assert!(test.metadata.get("gate_run").is_none());

    // The packet's own steps do not depend on it.
    ok(car
        .merge(&car.step("scope").await, json!({"note": "still written"}))
        .await);
}

// ---------------------------------------------------------------------------
// The gate's stamp
// ---------------------------------------------------------------------------

/// A gate's stamp on a `test` step its intake has not opened, at each door
/// that writes a step's metadata, is refused naming what the step waits on.
#[tokio::test(flavor = "multi_thread")]
async fn a_gates_stamp_waits_for_the_intake() {
    let car = Standing::at("gates").await;
    let test = car.step("test").await;
    assert_eq!(test.status, StepStatus::Pending);
    let waits = ["`record-return`", "`consider-bundle`"];

    for stamp in [
        json!({"gate_run": RUN, "gated_head": HEAD}),
        json!({"gate_run": RUN}),
        json!({"gated_head": HEAD}),
    ] {
        refused(car.merge(&test, stamp).await, 409, &waits);
    }
    let record = json!({"key": "gate_run", "value": RUN, "expected_absence": true});
    let records = format!("/steps/{}/metadata/records", test.id);
    refused(car.send("POST", &records, record, None).await, 409, &waits);
    assert_eq!(car.step("test").await.metadata, test.metadata);

    // Nothing else on the step waits: a note is not a gate, and clearing a
    // stamp it does not carry asks for none.
    ok(car.merge(&test, json!({"note": "read"})).await);
    ok(car.merge(&test, json!({"gate_run": null})).await);

    // With one duty left to judge it still waits, and the return the service
    // records after that duty lets the stamp land.
    for (duty, said, field) in &DUTIES[..3] {
        if car.step(duty).await.status != StepStatus::Completed {
            car.answer(duty, said, field).await;
        }
    }
    refused(
        car.merge(&test, json!({"gate_run": RUN})).await,
        409,
        &waits,
    );
    let (duty, said, field) = DUTIES[3];
    car.answer(duty, said, field).await;
    let returned = car.step("record-return").await;
    assert_eq!(returned.status, StepStatus::Completed);
    assert_eq!(returned.metadata["disposition"], "admit");
    let stamp = json!({"gate_run": RUN, "gated_head": HEAD});
    ok(car.merge(&car.step("test").await, stamp).await);
}

/// WHAT ANSWERS A STEP IS THE PROTOCOL'S TO SAY (review 98ef341b F1).
/// `fulfilled_by` is how a launcher finds the step a gate answers. Any
/// writer could clear it: the launch then found no Testing frame on the car
/// and went round the station, and a step that never had it could be given
/// it.
#[tokio::test(flavor = "multi_thread")]
async fn no_writer_changes_what_answers_a_step() {
    let car = Standing::at("gates").await;
    let duty = car.step("record-return").await;
    refused(
        car.merge(&duty, json!({"fulfilled_by": "gate-run"})).await,
        409,
        &["fulfilled_by"],
    );
    car.intake().await;
    let test = car.step("test").await;
    assert_eq!(test.metadata["fulfilled_by"], "gate-run");
    for patch in [
        json!({"fulfilled_by": null}),
        json!({"fulfilled_by": "ops-request"}),
        json!({"fulfilled_by": null, "note": "read"}),
    ] {
        refused(car.merge(&test, patch).await, 409, &["fulfilled_by"]);
    }
    assert_eq!(car.step("test").await.metadata, test.metadata);
    assert!(
        testing_frame::launch(&car.served().await, RUN, HEAD, Utc::now())
            .unwrap()
            .is_some(),
        "a launch still finds the step"
    );
    // Sent back as it was read, it changes nothing and lands.
    ok(car
        .merge(&test, json!({"fulfilled_by": "gate-run", "note": "read"}))
        .await);
}

/// THE PROTOCOL SAYS WHICH STEP A GATE ANSWERS, not a key on the step
/// (review c4b5d472 A1). With `fulfilled_by` gone from the row the door took
/// the stamp. No writer clears it now, so the row is planted without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_cleared_key_does_not_let_a_stamp_past_the_intake() {
    let car = Standing::at("gates").await;
    let test = car.step("test").await;
    let mut cleared = test.clone();
    let keys = cleared.metadata.as_object_mut().unwrap();
    assert!(keys.remove("fulfilled_by").is_some());
    car.repo.update_step(&cleared).await.unwrap();
    let planted = car.step("test").await.metadata;
    assert!(planted.get("fulfilled_by").is_none(), "{planted}");
    refused(
        car.merge(&test, json!({"gate_run": RUN})).await,
        409,
        &["`record-return`"],
    );
    let step = car.step("test").await;
    assert_eq!(step.status, StepStatus::Pending);
    assert!(step.metadata.get("gate_run").is_none(), "{}", step.metadata);
}

/// AND WHICH IT DOES NOT (review 98ef341b F2). Two frames alike but for one
/// declaration: a waiting `test` step takes a stamp unless its protocol has
/// a gate answer it.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_step_no_gate_answers_takes_the_stamp() {
    for answered in [false, true] {
        let mut two = small_protocols();
        let mut test = StepSpec {
            title: "test".into(),
            kind: "task".into(),
            ready_when: "steps.weigh.done".into(),
            ..Default::default()
        };
        if answered {
            test.metadata_defaults = json!({"fulfilled_by": "gate-run"});
        }
        let finish = two[1].steps.last_mut().unwrap();
        finish.ready_when = "steps.inspect.done AND steps.test.done".into();
        two[1].steps.insert(2, test);
        let packet = Standing::of(&two).await;
        let test = packet.step("test").await;
        assert_eq!(test.status, StepStatus::Pending);
        let said = packet.merge(&test, json!({"gate_run": RUN})).await;
        if answered {
            refused(said, 409, &["`weigh`"]);
        } else {
            ok(said);
            assert_eq!(packet.step("test").await.metadata["gate_run"], RUN);
        }
    }
}

/// EVERY WRITER THAT STAMPS STILL DOES, once the intake has admitted the
/// change. `boss gate` and the conductor's relaunch of a lost gate make
/// the write [`testing_frame::launch`] plans, judged on what they read; a
/// launch at a newer head makes it again over the first.
#[tokio::test(flavor = "multi_thread")]
async fn a_launch_stamps_the_test_step_its_intake_opened() {
    let car = Standing::at("gates").await;
    assert!(
        testing_frame::launch(&car.served().await, RUN, HEAD, Utc::now()).is_err(),
        "the launchers' own rule, which the door now holds too"
    );
    car.intake().await;
    assert_eq!(car.step("test").await.status, StepStatus::Ready);

    for run in [RUN, LATER_RUN] {
        let plan = testing_frame::launch(&car.served().await, run, HEAD, Utc::now())
            .unwrap()
            .expect("the car waits at its `test` step");
        let path = format!("/steps/{}/metadata", plan.step);
        let judged = Value::Object(plan.expect);
        ok(car.send("PATCH", &path, plan.merge, Some(&judged)).await);
        assert_eq!(car.step("test").await.metadata["gate_run"], run);
    }
}

/// A car's own `gate` step is stamped as it always was, before it is ready
/// or after, while the car stands in a frame or not.
#[tokio::test(flavor = "multi_thread")]
async fn a_cars_own_gate_step_takes_its_stamp_as_before() {
    let car = Standing::at("gates").await;
    let gate = car.step("gate").await;
    assert_eq!(gate.status, StepStatus::Pending);
    ok(car.merge(&gate, json!({"gate_run": RUN})).await);
    assert_eq!(car.step("gate").await.metadata["gate_run"], RUN);
}

// ---------------------------------------------------------------------------
// A name on both protocols
// ---------------------------------------------------------------------------

const OWN: &str = "a-weighed-packet";
const FRAME: &str = "weigh-a-packet";
const BENCH: &str = "bench-stable-id";

/// The packet's `inspect` is a machine's and closes under a contract no
/// adapter here holds; the frame's asks for neither. The frame's `weigh`
/// is a machine's, and the packet's is not.
fn small_protocols() -> [WorkflowSpec; 2] {
    let step = |title: &str, ready_when: &str| StepSpec {
        title: title.into(),
        kind: "task".into(),
        ready_when: ready_when.into(),
        ..Default::default()
    };
    let machine = Some("equipment:scale".to_string());
    let last = |after: &str| StepSpec {
        terminal: Some(Terminal {
            outcome: "done".into(),
        }),
        ..step("finish", after)
    };
    let own = WorkflowSpec::platform_seed(
        OWN,
        "A weighed packet",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                executor: machine.clone(),
                metadata_defaults: json!({"completion_contract": "nobody-holds-this"}),
                ..step("inspect", "true")
            },
            step("weigh", "true"),
            last("steps.inspect.done AND steps.weigh.done"),
        ],
    );
    let mut frame = WorkflowSpec::platform_seed(
        FRAME,
        "Weigh a packet",
        "test",
        vec!["custom".into()],
        vec![
            step("inspect", "true"),
            StepSpec {
                executor: machine,
                ..step("weigh", "true")
            },
            last("steps.inspect.done AND steps.weigh.done"),
        ],
    );
    frame.metadata = json!({
        "owner": BENCH,
        "returns": {"version": 1, "outcomes": [{"outcome": "done"}]}
    });
    [own, frame]
}

/// The claim door and the completion contract read the step by its name,
/// so a frame's `inspect` was held to what the packet's `inspect` asks.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_step_is_not_held_to_a_packets_step_of_the_same_name() {
    let packet = Standing::of_two_small_protocols().await;
    let inspect = packet.step("inspect").await;
    let claim = |step: &Step| format!("/steps/{}/claim", step.id);
    ok(packet.send("POST", &claim(&inspect), json!({}), None).await);
    ok(packet.put(&inspect, "completed").await);

    // And what the frame's own step asks is asked.
    let weigh = packet.step("weigh").await;
    refused(
        packet.send("POST", &claim(&weigh), json!({}), None).await,
        403,
        &["equipment:scale"],
    );

    // The packet's own two are judged by the packet's protocol still.
    let steps = packet.repo.list_steps(&packet.job).await.unwrap();
    refused(
        packet
            .send("POST", &claim(&steps[0]), json!({}), None)
            .await,
        403,
        &["equipment:scale"],
    );
    refused(
        packet.put(&steps[0], "completed").await,
        409,
        &["completion contract"],
    );
    ok(packet
        .send("POST", &claim(&steps[1]), json!({}), None)
        .await);
}

/// A packet moved to a longer version of its own protocol keeps its frame's
/// steps where they were, so the place of the step the version adds is the
/// place of a frame's step too. The name tells them apart.
#[tokio::test(flavor = "multi_thread")]
async fn a_longer_version_of_the_packets_protocol_takes_no_frame_step() {
    let packet = Standing::of_two_small_protocols().await;
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let longer = longer_version(&registry).await;
    let mut job = packet.repo.get_job(&packet.job).await.unwrap().unwrap();
    job.workflow_version = longer.version;

    let inspect = packet.step("inspect").await;
    assert_eq!(inspect.sort_order, 3, "the place of `file-it`");
    let of_step = boss_jobs::step_protocol::of_step(&packet.repo, &registry, &job, &inspect)
        .await
        .unwrap();
    assert_eq!(of_step.spec.kind, FRAME);
    assert!(of_step.frame.is_some());
}

/// THE MOVE ITSELF, through its door (71bfc9f7, the convert reader). It
/// matched rows by name, so a frame's `inspect` was taken for the packet's
/// and rewritten; and the step the version adds took a frame step's place,
/// where the return of the frame no longer finds it.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_to_a_longer_version_rewrites_no_frame_step() {
    let packet = Standing::of_two_small_protocols().await;
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let longer = longer_version(&registry).await;
    let frames = packet.repo.station_frames(&packet.job).await.unwrap();
    let of_frame = |step: &Step| frames[0].admitted.step_ids.contains(&step.id);
    let before = packet.repo.list_steps(&packet.job).await.unwrap();

    let to = json!({"to_version": longer.version});
    let (status, said) = packet.send("POST", "/convert", to, None).await;
    assert_eq!(status, 200, "{said}");
    // The record names each row the move wrote, and what it changed.
    let said: Value = serde_json::from_str(&said).unwrap();
    let moved = said["reprojected"].as_array().unwrap();
    assert_eq!(moved.len(), 3, "{said}");
    for row in moved {
        assert_eq!(row["changed"], json!(["sort_order"]), "{said}");
    }

    let after = packet.repo.list_steps(&packet.job).await.unwrap();
    let (framed, own): (Vec<Step>, Vec<Step>) = after.into_iter().partition(of_frame);
    let named = |steps: &[Step]| -> Vec<String> {
        steps
            .iter()
            .map(|s| format!("{} {}", s.sort_order, s.spec_slug.as_deref().unwrap()))
            .collect()
    };
    assert_eq!(
        named(&own),
        ["0 inspect", "1 weigh", "2 finish", "3 file-it"]
    );
    assert_eq!(named(&framed), ["4 inspect", "5 weigh", "6 finish"]);
    // Only their places moved.
    for step in &framed {
        let was = before.iter().find(|b| b.id == step.id).unwrap();
        assert_eq!(
            &Step {
                sort_order: was.sort_order,
                ..step.clone()
            },
            was
        );
    }
    // Each `inspect` is still held to its own protocol: the frame's closes,
    // and the packet's waits for the contract it names.
    ok(packet.put(&framed[0], "completed").await);
    refused(
        packet.put(&own[0], "completed").await,
        409,
        &["completion contract"],
    );
}

/// THE FINDING (9eb842d1, review ccbe239d A1). A move that lands between a
/// frame terminal's write and its settle shifts the frame's rows. The
/// settle looked for the terminal at its old place, missed it, answered
/// 204 and left the frame open. The trigger leaves the rows where such a
/// move does, before the settle can read them.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_between_a_terminals_write_and_its_settle_loses_no_return() {
    let packet = Standing::of_two_small_protocols().await;
    let finish = lose_the_frames_pass(&packet).await;
    assert_eq!(sweep(&packet, "POST").await.0, 200);
    for said in [
        "CREATE FUNCTION a_move() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         UPDATE steps SET sort_order = sort_order + 2 \
         WHERE job_id = NEW.job_id AND sort_order >= 3; RETURN NULL; END $$",
        "CREATE TRIGGER a_move AFTER UPDATE ON steps FOR EACH ROW \
         WHEN (OLD.status <> 'completed' AND NEW.status = 'completed' AND NEW.sort_order = 5) \
         EXECUTE FUNCTION a_move()",
    ] {
        sqlx::query(said).execute(&packet.db.pool).await.unwrap();
    }

    ok(packet.put(&finish, "completed").await);

    let moved = packet.repo.get_step(&finish.id).await.unwrap().unwrap();
    assert_eq!(moved.sort_order, 7, "the move landed");
    assert!(packet.returned().await, "the frame returned");
}

/// A value a frame's step already holds is not the move's to refuse, as
/// one on the packet's own step is not (review ccbe239d A2).
#[tokio::test(flavor = "multi_thread")]
async fn a_value_a_frame_step_holds_refuses_no_move() {
    let packet = Standing::of_two_small_protocols().await;
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let longer = longer_version(&registry).await;
    let held = json!({"old_token": "0a1b2c3d4e5f60718293a4b5c6d7e8f901234567"});
    sqlx::query(
        "UPDATE steps SET status = 'completed', kind = 'credential-rotation', \
         metadata = metadata || $2 WHERE id = $1",
    )
    .bind(*packet.step("inspect").await.id.inner().as_uuid())
    .bind(held)
    .execute(&packet.db.pool)
    .await
    .unwrap();

    let to = json!({"to_version": longer.version});
    ok(packet.send("POST", "/convert", to, None).await);
}

/// The rows of every frame move past the end together, the returned one's
/// too: no two rows of the packet share a place (review ccbe239d A4).
#[tokio::test(flavor = "multi_thread")]
async fn a_move_takes_the_rows_of_every_frame_past_the_end() {
    let packet = Standing::of_two_small_protocols().await;
    let finish = lose_the_frames_pass(&packet).await;
    assert_eq!(sweep(&packet, "POST").await.0, 200);
    ok(packet.put(&finish, "completed").await);
    assert!(packet.returned().await);
    packet
        .repo
        .admit_station_frame_at(&packet.job, BENCH, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .expect("a second frame");
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let longer = longer_version(&registry).await;

    let to = json!({"to_version": longer.version});
    ok(packet.send("POST", "/convert", to, None).await);

    let steps = packet.repo.list_steps(&packet.job).await.unwrap();
    let places: Vec<i32> = steps.iter().map(|s| s.sort_order).collect();
    assert_eq!(places, (0..10).collect::<Vec<_>>());
    let frames = packet.repo.station_frames(&packet.job).await.unwrap();
    let framed: Vec<StepId> = steps[4..].iter().map(|s| s.id).collect();
    let admitted: Vec<StepId> = frames
        .iter()
        .flat_map(|f| f.admitted.step_ids.iter().copied())
        .collect();
    assert_eq!(framed, admitted, "in the order they were admitted");
}

/// THE FINDING (6fd57e46). A station admitted the packet after the move
/// was planned and before it was written. The move did not know the
/// frame's rows, so it left them inside the longer version, where a
/// settle reads them as the packet's own. It is refused whole, and run
/// again it takes them past the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_admitted_while_a_move_is_written_refuses_the_move() {
    let packet = Standing::of_two_small_protocols().await;
    let finish = lose_the_frames_pass(&packet).await;
    assert_eq!(sweep(&packet, "POST").await.0, 200);
    ok(packet.put(&finish, "completed").await);
    assert!(packet.returned().await);
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let from = registry.get_active(OWN).await.unwrap();
    let longer = longer_version(&registry).await;

    // The door's own read and plan.
    let repo = &packet.repo;
    let job = repo.get_job(&packet.job).await.unwrap().unwrap();
    let rows = repo.list_steps_versioned(&packet.job).await.unwrap();
    let frames = repo.station_frames(&packet.job).await.unwrap();
    let [own, framed] = boss_jobs::repin::own_and_framed(rows, &frames);
    let plan = boss_jobs::repin::plan_read(&from, &longer, &job, &own)
        .unwrap()
        .past_frames(&longer, &framed);

    repo.admit_station_frame_at(&packet.job, BENCH, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .expect("a second frame");
    let before = repo.list_steps(&packet.job).await.unwrap();
    let admitted = before.iter().find(|s| s.sort_order == 6).unwrap();

    let at = stamp();
    let record = boss_jobs::repin::record(&plan, 1, 2, "emp-test", at.timestamp);
    let refused = repo
        .repin_workflow_version_at(&packet.job, longer.version, &plan, &record, &at)
        .await;
    assert!(
        matches!(refused, Err(boss_jobs::JobsError::StepChanged { id }) if id == admitted.id),
        "{refused:?}"
    );
    assert_eq!(repo.get_job(&packet.job).await.unwrap().unwrap(), job);
    assert_eq!(repo.list_steps(&packet.job).await.unwrap(), before);

    let to = json!({"to_version": longer.version});
    ok(packet.send("POST", "/convert", to, None).await);
    let steps = repo.list_steps(&packet.job).await.unwrap();
    let places: Vec<i32> = steps.iter().map(|s| s.sort_order).collect();
    assert_eq!(places, (0..10).collect::<Vec<_>>());
}

/// A move that adds no step leaves a frame's rows where they are, and it
/// read them all the same: it is not refused for them.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_of_the_same_length_is_not_refused_for_a_frames_rows() {
    let packet = Standing::of_two_small_protocols().await;
    let registry = PgWorkflows::for_fixture(packet.db.pool.clone());
    let at = stamp();
    let mut same = registry.get_active(OWN).await.unwrap();
    same.steps[1].metadata_defaults = json!({"procedure": "Weigh it twice."});
    registry
        .create_draft(same, at.actor(), at.timestamp)
        .await
        .unwrap();
    let same = registry
        .publish(OWN, at.actor(), at.timestamp)
        .await
        .unwrap();

    let to = json!({"to_version": same.version});
    ok(packet.send("POST", "/convert", to, None).await);
    let steps = packet.repo.list_steps(&packet.job).await.unwrap();
    let places: Vec<i32> = steps.iter().map(|s| s.sort_order).collect();
    assert_eq!(places, (0..6).collect::<Vec<_>>());
}

/// One more step on the packet's protocol, published.
async fn longer_version(registry: &PgWorkflows) -> WorkflowSpec {
    let stamp = stamp();
    let mut longer = registry.get_active(OWN).await.unwrap();
    longer.steps.push(StepSpec {
        title: "file-it".into(),
        kind: "task".into(),
        ready_when: "steps.weigh.done".into(),
        terminal: Some(Terminal {
            outcome: "filed".into(),
        }),
        ..Default::default()
    });
    registry
        .create_draft(longer, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    registry
        .publish(OWN, stamp.actor(), stamp.timestamp)
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// What the gates' feed counts of a car in the frame (71bfc9f7 F3)
// ---------------------------------------------------------------------------

/// A car whose intake is open stands at the gates by its duty's address, so
/// it is one of the feed's depth; once admitted it is not, and the gate-run
/// that tests it takes the place.
#[tokio::test(flavor = "multi_thread")]
async fn the_gates_feed_counts_a_car_while_its_intake_is_open() {
    let car = Standing::at("gates").await;
    assert_eq!(car.gates_feed().await, json!(1), "its intake is open");
    car.intake().await;
    assert_eq!(car.step("test").await.status, StepStatus::Ready);
    assert_eq!(car.gates_feed().await, json!(0), "its test is a gate-run's");
}

// ---------------------------------------------------------------------------
// The readiness sweep, over a packet standing in a frame (71bfc9f7)
// ---------------------------------------------------------------------------

/// A pass of the sweep: whether it certified what it read, and its report.
async fn sweep(packet: &Standing, method: &str) -> (u16, Value) {
    let path = "/api/jobs/readiness";
    let (status, said) = packet.ask(method, path, json!({}), None).await;
    (status, serde_json::from_str(&said).expect(&said))
}

/// The frame's two working steps completed by a writer that died before
/// its readiness pass, so nothing opened the frame's `finish`.
async fn lose_the_frames_pass(packet: &Standing) -> Step {
    for slug in ["inspect", "weigh"] {
        let mut step = packet.step(slug).await;
        step.status = StepStatus::Completed;
        packet.repo.update_step(&step).await.unwrap();
    }
    let finish = packet.step("finish").await;
    assert_eq!(finish.status, StepStatus::Pending);
    finish
}

/// THE FINDING (71bfc9f7, the sweep). A frame's waiting step was counted
/// as one no protocol governs, so a move lost on it was never reported and
/// never made, by this sweep or by anything else.
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_makes_a_move_lost_on_a_frames_step() {
    let packet = Standing::of_two_small_protocols().await;
    let (status, whole) = sweep(&packet, "GET").await;
    assert_eq!(status, 200, "{whole}");
    assert_eq!(whole["ungoverned_pending"], 0, "{whole}");
    assert_eq!(whole["data"], json!([]), "{whole}");

    let finish = lose_the_frames_pass(&packet).await;
    let (status, lost) = sweep(&packet, "GET").await;
    assert_eq!(status, 200, "{lost}");
    assert_eq!(lost["satisfied_pending"], 1, "{lost}");
    let owed = &lost["data"][0];
    assert_eq!(owed["step_id"], finish.id.to_string(), "{lost}");
    assert_eq!(owed["workflow_kind"], FRAME, "{lost}");
    assert_eq!(owed["moves_to"], "ready", "{lost}");
    let ready_when = "steps.inspect.done AND steps.weigh.done";
    assert_eq!(owed["ready_when"], ready_when, "{lost}");
    let read_only = packet.step("finish").await.status;
    assert_eq!(read_only, StepStatus::Pending, "a GET writes nothing");

    let (status, made) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{made}");
    assert_eq!(made["satisfied_pending"], 0, "{made}");
    assert_eq!(packet.step("finish").await.status, StepStatus::Ready);
    // The packet's own `finish` waits on the packet's own steps still.
    let steps = packet.repo.list_steps(&packet.job).await.unwrap();
    assert_eq!(steps[2].status, StepStatus::Pending);
}

/// THE FINDING (c0b63303, review 9c6586be P1). The frame's terminal was
/// completed by a writer that stopped before the return. Every pass called
/// the packet clean, and it never came back.
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_makes_a_return_its_writer_never_made() {
    let packet = Standing::of_two_small_protocols().await;
    let mut finish = lose_the_frames_pass(&packet).await;
    finish.status = StepStatus::Completed;
    packet.repo.update_step(&finish).await.unwrap();

    let (status, lost) = sweep(&packet, "GET").await;
    assert_eq!(status, 200, "{lost}");
    let owed = &lost["unreturned"][0];
    let frame = &packet.repo.station_frames(&packet.job).await.unwrap()[0];
    assert_eq!(owed["frame_id"], frame.id.to_string(), "{lost}");
    assert_eq!(owed["station"], BENCH, "{lost}");
    assert_eq!(owed["step_id"], finish.id.to_string(), "{lost}");
    assert_eq!(owed["waits_for"], Value::Null, "{lost}");
    assert!(!packet.returned().await, "a GET writes nothing");

    let (status, made) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{made}");
    assert_eq!(made["unreturned"], json!([]), "{made}");
    assert!(packet.returned().await, "{made}");
    let (status, after) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "a returned frame owes nothing: {after}");
    assert_eq!(after["unreturned"], json!([]), "{after}");
}

/// The same loss on a packet none of whose own steps waits. The sweep
/// looks for steps to open, and a packet with none is still owed its
/// return (item 53ab22e1).
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_makes_a_return_when_no_step_of_the_packet_waits() {
    let packet = Standing::of_two_small_protocols().await;
    let mut finish = lose_the_frames_pass(&packet).await;
    finish.status = StepStatus::Completed;
    packet.repo.update_step(&finish).await.unwrap();
    let mut opened = 0;
    for mut step in packet.repo.list_steps(&packet.job).await.unwrap() {
        if step.status == StepStatus::Pending {
            step.status = StepStatus::Ready;
            packet.repo.update_step(&step).await.unwrap();
            opened += 1;
        }
    }
    assert_eq!(opened, 1, "the packet's own `finish` was all that waited");

    let (status, lost) = sweep(&packet, "GET").await;
    assert_eq!(status, 200, "{lost}");
    let owed = &lost["unreturned"][0]["step_id"];
    assert_eq!(owed, &json!(finish.id.to_string()), "{lost}");
    let (status, made) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{made}");
    assert!(packet.returned().await, "{made}");
}

/// A return the contract refuses is a wait the packet names. Every pass
/// lists it with what it waits for, and makes it once that is there. It
/// fails no pass: one waiting packet says nothing about the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_that_waits_for_a_field_is_listed_by_every_pass() {
    let packet = Standing::of_two_small_protocols().await;
    // The publish lint admits no such contract any more; a frame pinned to
    // a version older than the lint can still hold one.
    for said in [
        "ALTER TABLE workflows DISABLE TRIGGER USER",
        "UPDATE workflows SET metadata = \
         jsonb_set(metadata, '{returns,outcomes,0,required_fields}', '[\"receipt\"]') \
         WHERE kind = 'weigh-a-packet'",
    ] {
        sqlx::query(said).execute(&packet.db.pool).await.unwrap();
    }
    let finish = lose_the_frames_pass(&packet).await;
    assert_eq!(sweep(&packet, "POST").await.0, 200);
    let (status, said) = packet.put(&finish, "completed").await;
    assert_eq!(status, 409, "{said}");

    for method in ["GET", "POST", "POST"] {
        let (status, report) = sweep(&packet, method).await;
        assert_eq!(status, 200, "{method}: {report}");
        assert_eq!(
            report["unreturned"].as_array().unwrap().len(),
            1,
            "{report}"
        );
        let owed = &report["unreturned"][0];
        assert_eq!(owed["step_id"], finish.id.to_string(), "{report}");
        assert_eq!(owed["waits_for"]["missing"], json!(["receipt"]), "{report}");
    }
    assert!(!packet.returned().await);

    let receipt = json!({"receipt": "r1"});
    let (status, said) = packet.send("PATCH", "/metadata", receipt, None).await;
    assert!(status < 300, "{status} {said}");
    let (status, made) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{made}");
    assert_eq!(made["unreturned"], json!([]), "{made}");
    assert!(packet.returned().await, "{made}");
}

/// A return refused for a reason the packet does not name fails the pass,
/// with the frame and the refusal in its words.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_refused_without_a_named_wait_fails_every_pass() {
    let packet = Standing::of_two_small_protocols().await;
    let mut finish = lose_the_frames_pass(&packet).await;
    finish.status = StepStatus::Completed;
    packet.repo.update_step(&finish).await.unwrap();
    for said in [
        "ALTER TABLE workflows DISABLE TRIGGER USER",
        "UPDATE workflows SET metadata = metadata - 'returns' WHERE kind = 'weigh-a-packet'",
    ] {
        sqlx::query(said).execute(&packet.db.pool).await.unwrap();
    }
    let frame = packet.repo.station_frames(&packet.job).await.unwrap()[0].id;
    for _ in 0..2 {
        let (status, report) = sweep(&packet, "POST").await;
        assert_eq!(status, 503, "{report}");
        let error = report["errors"][0].as_str().unwrap();
        assert!(error.contains(&frame.to_string()), "{error}");
        assert!(error.contains("no return contract"), "{error}");
        assert_eq!(report["unreturned"][0]["frame_id"], frame.to_string());
    }
    assert!(!packet.returned().await);
}

/// Only the innermost open frame can return, so an outer one whose
/// terminal is done owes nothing until the frame above it has gone.
#[tokio::test(flavor = "multi_thread")]
async fn an_outer_frame_owes_its_return_once_it_is_innermost() {
    let packet = Standing::of_two_small_protocols().await;
    let mut outer = lose_the_frames_pass(&packet).await;
    outer.status = StepStatus::Completed;
    packet.repo.update_step(&outer).await.unwrap();
    packet
        .repo
        .admit_station_frame_at(&packet.job, BENCH, Uuid::new_v4(), &stamp())
        .await
        .unwrap()
        .expect("a second frame");
    let (status, report) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["unreturned"], json!([]), "{report}");

    let mut inner = lose_the_frames_pass(&packet).await;
    assert_ne!(inner.id, outer.id);
    inner.status = StepStatus::Completed;
    packet.repo.update_step(&inner).await.unwrap();
    let (status, report) = sweep(&packet, "POST").await;
    assert_eq!(status, 200, "{report}");
    let frames = packet.repo.station_frames(&packet.job).await.unwrap();
    assert!(frames.iter().all(|f| f.returned.is_some()), "{report}");
}

/// A frame whose protocol cannot be read is not certified as owing nothing.
#[tokio::test(flavor = "multi_thread")]
async fn the_sweep_names_a_frame_whose_version_cannot_be_read() {
    let packet = Standing::of_two_small_protocols().await;
    lose_the_frames_pass(&packet).await;
    for said in [
        "ALTER TABLE workflows DISABLE TRIGGER USER",
        "DELETE FROM workflows WHERE kind = 'weigh-a-packet'",
    ] {
        sqlx::query(said).execute(&packet.db.pool).await.unwrap();
    }
    let (status, report) = sweep(&packet, "GET").await;
    assert_eq!(status, 503, "{report}");
    assert_eq!(report["complete"], false, "{report}");
    let error = report["errors"][0].as_str().unwrap();
    assert!(error.contains(FRAME), "{error}");
}

/// THREE READERS JUDGE A STEP BY THE PACKET'S PROTOCOL STILL (71bfc9f7):
/// the claim transaction, `jobs.release_executor_refused` and
/// `jobs.nominate_car_reviewer`. Each reads only a step's executor and its
/// resources, and no station's protocol declares either, so none of them
/// can answer wrongly. The first that does declares it here, and those
/// three are moved to `step_protocol::of_step` in the same change.
#[test]
fn no_stations_protocol_declares_what_three_readers_would_miss() {
    let shipped = load_workflows(platform_bundle_path()).expect("the platform bundle parses");
    let stations: Vec<_> = shipped
        .iter()
        .filter(|spec| spec.metadata.get("returns").is_some())
        .collect();
    assert!(stations.iter().any(|spec| spec.kind == "test-a-change"));
    for spec in stations {
        for step in &spec.steps {
            assert!(
                step.executor.is_none() && step.resources.is_none(),
                "{}'s `{}` declares an executor or resources, which the claim transaction and                  two dispatcher handlers read from the packet's protocol (backlog 71bfc9f7)",
                spec.kind,
                step.title
            );
        }
    }
}

// A MOVE THAT LANDS BETWEEN A STEP'S WRITE AND ITS SETTLE (backlog
// 3ea1f114). The settle judged what comes next by the packet as read before
// the write, so a step the new version makes wait was opened by the old one,
// and finishing it closed the packet with the added step skipped.

type RegErr = boss_jobs::registry::WorkflowError;

/// Sends the packet's real move, once, on the first protocol read made
/// after `after` is completed: between a step's write and its settle.
struct MovesInTheSettle {
    inner: PgWorkflows,
    db: sqlx::PgPool,
    door: Router,
    job: JobId,
    after: StepId,
    to: i32,
    done: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl WorkflowRegistry for MovesInTheSettle {
    async fn get_active(&self, kind: &str) -> Result<WorkflowSpec, RegErr> {
        self.inner.get_active(kind).await
    }
    async fn get_version(&self, kind: &str, version: i32) -> Result<WorkflowSpec, RegErr> {
        use std::sync::atomic::Ordering::SeqCst;
        if !self.done.load(SeqCst) {
            let step = PgJobs::new(self.db.clone())
                .get_step(&self.after)
                .await
                .unwrap()
                .unwrap();
            if step.status == StepStatus::Completed && !self.done.swap(true, SeqCst) {
                let said = door(
                    &self.door,
                    "POST",
                    &format!("/api/jobs/{}/convert", self.job),
                    json!({"to_version": self.to}),
                )
                .await;
                assert_eq!(said.0, 200, "{}", said.1);
            }
        }
        self.inner.get_version(kind, version).await
    }
    async fn list_active(&self, c: Option<&str>) -> Result<Vec<WorkflowSpec>, RegErr> {
        self.inner.list_active(c).await
    }
    async fn list_versions(&self, k: &str) -> Result<Vec<WorkflowSpec>, RegErr> {
        self.inner.list_versions(k).await
    }
    async fn create_draft(
        &self,
        s: WorkflowSpec,
        a: &ActorId,
        n: chrono::DateTime<Utc>,
    ) -> Result<WorkflowSpec, RegErr> {
        self.inner.create_draft(s, a, n).await
    }
    async fn publish_guarded(
        &self,
        k: &str,
        g: boss_jobs::registry::PublishGuard<'_>,
        a: &ActorId,
        n: chrono::DateTime<Utc>,
    ) -> Result<WorkflowSpec, RegErr> {
        self.inner.publish_guarded(k, g, a, n).await
    }
    async fn reject_draft(
        &self,
        _: &str,
        _: i32,
        _: &ActorId,
        _: chrono::DateTime<Utc>,
    ) -> Result<(), RegErr> {
        unreachable!()
    }
    async fn publish_authored_guarded(
        &self,
        _: WorkflowSpec,
        _: JobId,
        _: boss_jobs::registry::PublishGuard<'_>,
        _: &ActorId,
        _: chrono::DateTime<Utc>,
    ) -> Result<WorkflowSpec, RegErr> {
        unreachable!()
    }
    async fn bootstrap_reconcile(
        &self,
        _: &[WorkflowSpec],
        _: &ActorId,
        _: chrono::DateTime<Utc>,
    ) -> Result<boss_jobs::registry::KindReconcileStats, RegErr> {
        unreachable!()
    }
    async fn retire(&self, k: &str, a: &ActorId, n: chrono::DateTime<Utc>) -> Result<(), RegErr> {
        self.inner.retire(k, a, n).await
    }
    async fn discard_draft(
        &self,
        k: &str,
        v: i32,
        a: &ActorId,
        n: chrono::DateTime<Utc>,
    ) -> Result<(), RegErr> {
        self.inner.discard_draft(k, v, a, n).await
    }
}

async fn door(app: &Router, method: &str, uri: &str, body: Value) -> (u16, String) {
    let user = serde_json::to_string(&User {
        id: "emp-cto".into(),
        role: "ceo".into(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    })
    .unwrap();
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", user)
        .body(Body::from(body.to_string()))
        .unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(answer.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The app whose registry makes the move.
fn moving_app(p: &Standing, after: StepId, to: i32) -> Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .allow("ceo", Action::Publish, Resource::workflow(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        kind_registry: Some(Arc::new(MovesInTheSettle {
            inner: PgWorkflows::for_fixture(p.db.pool.clone()),
            db: p.db.pool.clone(),
            door: app(&p.db),
            job: p.job,
            after,
            to,
            done: Default::default(),
        }) as Arc<dyn WorkflowRegistry>),
        stations: Some(Arc::new(PgStations::new(p.db.pool.clone())) as Arc<dyn StationRegistry>),
        ..JobsApiState::minimal(
            Arc::new(PgJobs::new(p.db.pool.clone())),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

async fn publish_own(p: &Standing, spec: WorkflowSpec) -> WorkflowSpec {
    let registry = PgWorkflows::for_fixture(p.db.pool.clone());
    let at = stamp();
    registry
        .create_draft(spec, at.actor(), at.timestamp)
        .await
        .unwrap();
    registry
        .publish(OWN, at.actor(), at.timestamp)
        .await
        .unwrap()
}

fn plain(title: &str, ready_when: &str) -> StepSpec {
    StepSpec {
        title: title.into(),
        kind: "task".into(),
        ready_when: ready_when.into(),
        ..Default::default()
    }
}

/// A packet with no frame, on the active version of [`OWN`].
async fn unframed(p: &mut Standing) {
    let spec = PgWorkflows::for_fixture(p.db.pool.clone())
        .get_active(OWN)
        .await
        .unwrap();
    let mut job = Job::new(
        OWN,
        Subject::new("custom", "b"),
        "B",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.workflow_version = spec.version;
    job.metadata = json!({});
    p.repo.create_job(&job).await.unwrap();
    for step in materialize_steps(&spec, &job.subject, job.id, &job.metadata, StepId::new) {
        p.repo.add_step(&step).await.unwrap();
    }
    p.job = job.id;
}

async fn own_step(p: &Standing, slug: &str) -> Step {
    p.repo
        .list_steps(&p.job)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.spec_slug.as_deref() == Some(slug))
        .unwrap()
}

fn finish(after: &str) -> StepSpec {
    StepSpec {
        terminal: Some(Terminal {
            outcome: "done".into(),
        }),
        ..plain("finish", after)
    }
}

/// Complete `step` while the packet is moved to `to`, and answer how
/// `finish` stands once the write has settled.
async fn moved_while_settling(p: &Standing, step: &Step, to: i32) -> StepStatus {
    let moving = moving_app(p, step.id, to);
    let uri = format!("/api/jobs/{}/steps/{}", p.job, step.id);
    ok(door(&moving, "PUT", &uri, json!({"status": "completed"})).await);
    let packet = p.repo.get_job(&p.job).await.unwrap().unwrap();
    assert_eq!(packet.workflow_version, to, "the move landed");
    own_step(p, "finish").await.status
}

/// With no station: the new version puts a review before `finish`.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_in_the_settle_of_a_step_opens_nothing_the_new_version_holds() {
    let mut p = Standing::of_two_small_protocols().await;
    let base = PgWorkflows::for_fixture(p.db.pool.clone())
        .get_active(OWN)
        .await
        .unwrap();
    publish_own(
        &p,
        WorkflowSpec {
            steps: vec![plain("start", "true"), finish("steps.start.done")],
            ..base.clone()
        },
    )
    .await;
    unframed(&mut p).await;
    let reviewed = publish_own(
        &p,
        WorkflowSpec {
            steps: vec![
                plain("start", "true"),
                plain("review", "steps.start.done"),
                finish("steps.start.done AND steps.review.done"),
            ],
            ..base
        },
    )
    .await;
    let start = own_step(&p, "start").await;
    assert_eq!(
        moved_while_settling(&p, &start, reviewed.version).await,
        StepStatus::Pending
    );
    assert_eq!(
        own_step(&p, "review").await.status,
        StepStatus::Ready,
        "the same settle opens what the new version puts next"
    );
}

/// The same with a station's visit: its last step ends the visit, and the
/// packet goes on under the version it was moved to.
#[tokio::test(flavor = "multi_thread")]
async fn a_visit_that_ends_during_a_move_resumes_the_packet_under_the_new_version() {
    let mut p = Standing::of_two_small_protocols().await;
    let base = PgWorkflows::for_fixture(p.db.pool.clone())
        .get_active(OWN)
        .await
        .unwrap();
    let out = StepSpec {
        kind: boss_jobs::station_frames::AT_STATION.into(),
        metadata_defaults: json!({"station": BENCH}),
        ..plain("out", "steps.start.done")
    };
    publish_own(
        &p,
        WorkflowSpec {
            steps: vec![
                plain("start", "true"),
                out.clone(),
                finish("steps.out.done"),
            ],
            ..base.clone()
        },
    )
    .await;
    unframed(&mut p).await;
    let reviewed = publish_own(
        &p,
        WorkflowSpec {
            steps: vec![
                plain("start", "true"),
                out,
                plain("review", "steps.out.done"),
                finish("steps.out.done AND steps.review.done"),
            ],
            ..base
        },
    )
    .await;
    ok(p.put(&own_step(&p, "start").await, "completed").await);
    let hand_off = own_step(&p, "out").await;
    ok(p.send(
        "POST",
        &format!("/steps/{}/admit", hand_off.id),
        json!({}),
        None,
    )
    .await);
    let last = lose_the_frames_pass(&p).await;
    assert_eq!(sweep(&p, "POST").await.0, 200);
    assert_eq!(
        moved_while_settling(&p, &last, reviewed.version).await,
        StepStatus::Pending
    );
    assert!(p.returned().await, "the visit still returns");
    assert_eq!(own_step(&p, "review").await.status, StepStatus::Ready);
}
