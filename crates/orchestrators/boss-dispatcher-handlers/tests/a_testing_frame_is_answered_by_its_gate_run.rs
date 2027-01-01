//! A GATE-RUN ANSWERS THE TESTING FRAME OF THE CHANGE IT TESTED (backlog
//! 4d416279, design ac03ddee position 5).
//!
//! The rows as shipped, the real jobs router over Postgres, and the two
//! handlers that act on it in production: `jobs.auto-park`, which reads
//! every gate verdict, and `jobs.complete_step`, which completes the
//! terminal a frame reaches. The change is admitted with the production
//! frame push and the launch's own writes are sent by hand here;
//! `boss gate`'s half is pinned in boss-cli.
//!
//! Nothing routes a packet to the Testing station yet, so no live
//! gate-run carries the edge these do.

use std::path::Path;
use std::sync::Arc;

use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};
use boss_dispatcher_handlers::handlers::jobs_auto_park::JobsAutoPark;
use boss_dispatcher_handlers::handlers::jobs_complete_step::JobsCompleteStep;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{load_pools, platform_pools_path};
use boss_jobs::registry::{PgWorkflows, WorkflowRegistry, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_seed::{load_stations_beside, seed_stations};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationRegistry, testing_frame};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::TestDb;
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

const BRANCH: &str = "feat/a-change-under-test";
const H1: &str = "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2";
const H2: &str = "0f1e2d3c4b5a69788796a5b4c3d2c90876d34a8d";
const RULE: &str = "auto-park-on-gate-green";
/// The admission duties a frame runs before its `test` step.
const DUTIES: usize = 5;
/// Who answers them here.
const ANALYST: &str = r#"{"id":"emp-analyst","role":"platform-admin","access_tier":"operator","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}"#;

/// The five duties as a change that passes them all answers them.
fn admitted() -> Vec<(&'static str, Value)> {
    let found = |disposition: &str| json!({"disposition": disposition, "evidence": "read"});
    vec![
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

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

struct Floor {
    db: TestDb,
    repo: PgJobs,
    base: String,
    gates: String,
    opt_out: OptOut,
}

/// An operator's write that takes a car's mark off just before the jobs API
/// is given one request of a delivery: its method, the end of its path, and
/// the car. Once.
type OptOut = Arc<std::sync::Mutex<Option<(reqwest::Method, String, JobId)>>>;

async fn floor() -> Floor {
    let db = TestDb::new().await;
    let stamp = stamp();
    let bundle = load_workflows(platform_bundle_path()).expect("the platform bundle parses");
    let workflows = Arc::new(PgWorkflows::for_fixture(db.pool.clone()));
    workflows
        .bootstrap_reconcile(&bundle, stamp.actor(), stamp.timestamp)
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
    let gates = stations
        .get_active(boss_jobs::stations::GATES_STATION)
        .await
        .expect("the gates station is live")
        .id
        .expect("the gates station has an id");

    let policy: Arc<dyn PolicyClient> = Arc::new(
        [
            (Action::Read, Resource::job()),
            (Action::Update, Resource::job()),
            (Action::Update, Resource::step()),
        ]
        .into_iter()
        .fold(FakePolicyClient::builder(), |p, (action, resource)| {
            p.allow("platform-admin", action, resource, Scope::All)
        })
        .build(),
    );
    let bus = boss_testing::RecordingEventBus::new();
    let bus_dyn: Arc<dyn boss_core::port::EventBus> = bus.clone();
    let app = router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        kind_registry: Some(workflows as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            Arc::new(PgJobs::new(db.pool.clone())),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let opt_out = OptOut::default();
    let app = {
        let (opt_out, pool) = (opt_out.clone(), db.pool.clone());
        app.layer(axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let (opt_out, pool) = (opt_out.clone(), pool.clone());
                async move {
                    let due = opt_out.lock().unwrap().take_if(|(method, path, _)| {
                        request.method() == *method && request.uri().path().ends_with(&**path)
                    });
                    if let Some((.., car)) = due {
                        sqlx::query("UPDATE jobs SET metadata = metadata - $2 WHERE id::text = $1")
                            .bind(car.to_string())
                            .bind(testing_frame::LINE_MARK)
                            .execute(&pool)
                            .await
                            .unwrap();
                    }
                    next.run(request).await
                }
            },
        ))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Floor {
        repo: PgJobs::new(db.pool.clone()),
        db,
        base,
        gates,
        opt_out,
    }
}

fn packet(kind: &str, metadata: Value) -> Job {
    let mut job = Job::new(
        kind,
        Subject::new("custom", BRANCH),
        "A change to test",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.metadata = metadata;
    job
}

impl Floor {
    /// A built car on [`BRANCH`] with every step of its own protocol,
    /// admitted to the Testing station.
    async fn car_under_test(&self) -> JobId {
        self.under_test("ship-a-change").await
    }

    async fn under_test(&self, kind: &str) -> JobId {
        self.sent_to_test(kind, json!({"branch": BRANCH})).await
    }

    /// The same car, marked for Engineering's line and handed over to it.
    async fn marked_car_under_test(&self) -> JobId {
        let marked = json!({"branch": BRANCH, testing_frame::LINE_MARK: "true"});
        self.sent_to_test("ship-a-change", marked).await
    }

    async fn sent_to_test(&self, kind: &str, metadata: Value) -> JobId {
        let marked = metadata.get(testing_frame::LINE_MARK).is_some();
        let workflows = PgWorkflows::for_fixture(self.db.pool.clone());
        let spec = workflows.get_active(kind).await.expect("it is active");
        let mut car = packet(kind, metadata);
        car.workflow_version = spec.version;
        self.repo.create_job(&car).await.unwrap();
        for (order, own) in (0_i32..).zip(&spec.steps) {
            let mut step = Step::new(car.id, &own.kind, &own.title, order);
            step.spec_slug = Some(own.title.clone());
            // Built, which is when a car is handed over.
            step.status = match (kind, own.title.as_str()) {
                ("ship-a-change", "opened" | "scope" | "build") => StepStatus::Completed,
                ("ship-a-change", "gate") => StepStatus::Ready,
                ("ship-a-change", testing_frame::LINE) if marked => StepStatus::Active,
                _ => step.status,
            };
            self.repo.add_step(&step).await.unwrap();
        }
        self.admit(car.id).await;
        car.id
    }

    /// Admitted, and through the intake to its `test` step.
    async fn admit(&self, car: JobId) {
        self.push_frame(car).await;
        self.intake(car, &admitted()).await;
    }

    /// Answer the frame's duties through the step doors, in order: each
    /// must be ready when its turn comes, or answered already, by its row
    /// or this change's own earlier visit, with the same word.
    async fn intake(&self, car: JobId, answers: &[(&str, Value)]) {
        for (duty, fields) in answers {
            let step = self.newest(car, duty).await;
            if step.status == StepStatus::Completed {
                assert_eq!(
                    step.metadata["disposition"], fields["disposition"],
                    "{duty}"
                );
                continue;
            }
            assert_eq!(step.status, StepStatus::Ready, "{duty}");
            self.complete(car, step.id, Some(fields)).await;
        }
    }

    /// Merge `fields` into the packet's own metadata, through its door.
    async fn mark(&self, car: JobId, fields: &Value) {
        let answer = reqwest::Client::new()
            .patch(format!("{}/api/jobs/{car}/metadata", self.base))
            .header("x-boss-user", ANALYST)
            .json(fields)
            .send()
            .await
            .unwrap();
        assert!(answer.status().is_success(), "{}", answer.status());
    }

    /// The step doors as an analyst uses them: evidence, then status.
    async fn complete(&self, car: JobId, step: StepId, fields: Option<&Value>) {
        if let Some(fields) = fields {
            self.write(car, step, fields).await;
        }
        let path = format!("{}/api/jobs/{car}/steps/{step}", self.base);
        let done = json!({"status": "completed"});
        self.sent(reqwest::Client::new().put(path).json(&done))
            .await;
    }

    async fn write(&self, car: JobId, step: StepId, fields: &Value) {
        let path = format!("{}/api/jobs/{car}/steps/{step}/metadata", self.base);
        self.sent(reqwest::Client::new().patch(path).json(fields))
            .await;
    }

    async fn sent(&self, write: reqwest::RequestBuilder) {
        let answer = write.header("x-boss-user", ANALYST).send().await.unwrap();
        let status = answer.status();
        let said = answer.text().await.unwrap();
        assert!(status.is_success(), "{status}: {said}");
    }

    /// The newest step of the packet with this name.
    async fn newest(&self, car: JobId, slug: &str) -> Step {
        let steps = self.repo.list_steps(&car).await.unwrap();
        steps
            .into_iter()
            .filter(|s| s.spec_slug.as_deref() == Some(slug))
            .max_by_key(|s| s.sort_order)
            .unwrap_or_else(|| panic!("a `{slug}` step"))
    }

    async fn push_frame(&self, car: JobId) {
        self.repo
            .admit_station_frame_at(&car, &self.gates, Uuid::new_v4(), &stamp())
            .await
            .unwrap()
            .expect("the gates station admits the change");
    }

    /// The packet as the handler reads it.
    async fn served(&self, id: JobId) -> Value {
        let job = self.repo.get_job(&id).await.unwrap().unwrap();
        let mut served = serde_json::to_value(&job).unwrap();
        served["steps"] = json!(self.repo.list_steps(&id).await.unwrap());
        served
    }

    async fn held(&self, car: JobId) -> Value {
        let served = self.served(car).await;
        let outputs = served["metadata"].as_object().unwrap().iter();
        Value::Object(
            outputs
                .filter_map(|(k, v)| Some((k.strip_prefix("return_output.")?.into(), v.clone())))
                .collect(),
        )
    }

    /// Launch a gate-run of `branch` at `head` on the car's frame: the
    /// stamp, then the edge read back off it.
    async fn launch(&self, car: JobId, branch: &str, head: &str) -> JobId {
        self.launch_with(car, branch, head, json!({})).await
    }

    /// [`Self::launch`], with more of the park intent `boss gate` stamps.
    async fn launch_with(&self, car: JobId, branch: &str, head: &str, more: Value) -> JobId {
        let mut metadata = json!({"branch": branch, "sha": head, "park_summary": "s",
            "park_excludes": "e", "park_test": "t", "park_verified": "v",
            "park_probe": "echo landed", "park_expect": "landed"});
        for (key, value) in more.as_object().unwrap() {
            metadata[key] = value.clone();
        }
        let run = packet("gate-run", metadata);
        self.repo.create_job(&run).await.unwrap();
        let id = run.id.to_string();
        let plan = testing_frame::launch(&self.served(car).await, &id, head, Utc::now())
            .unwrap()
            .expect("the car waits at its `test` step");
        let step = StepId::from_uuid(Uuid::parse_str(&plan.step).expect("a step id"));
        self.repo
            .merge_step_metadata_at(&step, plan.merge.as_object().unwrap(), &stamp())
            .await
            .unwrap();
        let edge = testing_frame::edge_patch(&self.served(car).await, &id).expect("held");
        sqlx::query("UPDATE jobs SET metadata = metadata || $2::jsonb WHERE id::text = $1")
            .bind(&id)
            .bind(edge)
            .execute(&self.db.pool)
            .await
            .unwrap();
        run.id
    }

    /// Record the gate-run's verdict as the conductor does.
    async fn record(&self, run: JobId, verdict: &str, receipt: &Value) {
        let mut step = Step::new(run, "gate-verdict", "Record the receipt", 1);
        step.spec_slug = Some("record-verdict".into());
        step.status = StepStatus::Completed;
        step.metadata = json!({"verdict": verdict, "receipt": receipt.to_string()});
        let facts = boss_jobs::failure_facts::failure_facts(verdict, Some(receipt));
        for (fact, value) in facts.fields() {
            step.metadata[fact] = value;
        }
        self.repo.add_step(&step).await.unwrap();
    }

    /// The verdict event, through the handler that reads every one.
    async fn deliver(&self, run: JobId) -> Result<(), HandlerError> {
        let steps = self.repo.list_steps(&run).await.unwrap();
        let verdict = &steps[0];
        let handler = JobsAutoPark::new(
            self.base.clone(),
            Arc::new(boss_core::platform_owner::Fixed("emp-owner".into())),
        );
        let event = json!({"job_id": run.to_string(), "step_id": verdict.id.to_string(),
                           "kind": "gate-verdict", "metadata": verdict.metadata});
        handler
            .invoke(&[], &context("step.done.gate-verdict", event))
            .await
    }

    /// Complete the terminal the frame reached, as the marker rule does.
    async fn settle(&self, car: JobId) -> Result<(), HandlerError> {
        let steps = self.repo.list_steps(&car).await.unwrap();
        let ready: Vec<_> = steps
            .iter()
            .filter(|s| s.kind == "outcome" && s.status == StepStatus::Ready)
            .collect();
        assert_eq!(ready.len(), 1, "one terminal is ready: {ready:?}");
        let event = json!({"job_id": car.to_string(), "step_id": ready[0].id.to_string(),
                           "kind": "outcome", "metadata": {}});
        JobsCompleteStep::new(self.base.clone(), Arc::new(StepRegistry::v1()))
            .invoke(&[], &context("step.ready.outcome", event))
            .await
    }

    async fn outcomes(&self, car: JobId) -> Vec<String> {
        let frames = self.repo.station_frames(&car).await.unwrap();
        frames
            .into_iter()
            .filter_map(|f| Some(f.returned?.returned.outcome))
            .collect()
    }

    /// Every step still open or done in the newest frame, by name.
    async fn frame(&self, car: JobId) -> Vec<(String, StepStatus)> {
        let frames = self.repo.station_frames(&car).await.unwrap();
        let own = &frames.last().expect("admitted").admitted.step_ids;
        let steps = self.repo.list_steps(&car).await.unwrap();
        own.iter()
            .map(|id| steps.iter().find(|s| s.id == *id).unwrap())
            .map(|s| (s.spec_slug.clone().unwrap_or_default(), s.status))
            .collect()
    }

    /// The car's step `slug`, as the handler reads it.
    async fn step(&self, car: JobId, slug: &str) -> Value {
        let served = self.served(car).await;
        let mut steps = served["steps"].as_array().unwrap().iter();
        let found = steps.find(|s| s["spec_slug"] == slug);
        found.unwrap_or_else(|| panic!("a `{slug}` step")).clone()
    }

    /// The newest frame's `test` step completed green by another hand than
    /// this delivery's, with its stamp kept: `judged` is what waits.
    async fn test_already_completed(&self, car: JobId) {
        let steps = self.repo.list_steps(&car).await.unwrap();
        let newest = |slug: &str| {
            let mut own = steps
                .iter()
                .filter(|s| s.spec_slug.as_deref() == Some(slug));
            own.next_back().expect("the visit's own step").clone()
        };
        let (mut test, mut judged) = (newest("test"), newest("judged"));
        test.status = StepStatus::Completed;
        test.metadata["verdict"] = json!("green");
        judged.status = StepStatus::Ready;
        self.repo.update_step(&test).await.unwrap();
        self.repo.update_step(&judged).await.unwrap();
    }

    async fn refusal(&self, run: JobId) -> Option<String> {
        let run = self.repo.get_job(&run).await.unwrap().unwrap();
        let why = run.metadata.pointer("/testing_frame_refused/why")?;
        why.as_str().map(str::to_string)
    }
}

fn context(topic: &str, event_payload: Value) -> InvocationContext {
    InvocationContext {
        rule_name: RULE.into(),
        triggering_event_id: Uuid::new_v4().to_string(),
        triggering_topic: topic.into(),
        event_timestamp: Some(Utc::now()),
        event_payload,
    }
}

fn green(head: &str) -> Value {
    json!({"verdict": "green", "head": head, "mode": "auto"})
}

fn red(head: &str) -> Value {
    json!({"verdict": "failed", "head": head,
           "checks": [{"name": "fmt", "result": "pass"}, {"name": "clippy", "result": "fail"}],
           "fails": ["clippy: assertion failed"],
           "runtime_evidence": {"intervals": ["x".repeat(50_000)]}})
}

/// THE WHOLE WAY ROUND. A red returns naming its checks and what failed,
/// the repair is tested at a new head on a second visit and returns
/// green, and the own steps of a car without the mark are never touched.
#[tokio::test(flavor = "multi_thread")]
async fn a_red_then_its_repair_come_back_through_the_frame() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let first = f.launch(car, BRANCH, H1).await;
    f.record(first, "failed", &red(H1)).await;
    f.deliver(first).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["red"]);
    assert_eq!(f.step(car, "gate").await["status"], "ready");
    let held = f.held(car).await;
    assert_eq!(held["failed-checks"], "clippy");
    let carried: Value = serde_json::from_str(held["receipt"].as_str().unwrap()).unwrap();
    assert_eq!(
        carried,
        json!({"gate_run": first.to_string(), "verdict": "failed", "head": H1,
               "fails": ["clippy: assertion failed"]})
    );

    f.admit(car).await;
    let second = f.launch(car, BRANCH, H2).await;
    f.record(second, "green", &green(H2)).await;
    f.deliver(second).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["red", "green"]);
    assert_eq!(
        f.held(car).await,
        json!({"verdict": "green", "sha": H2, "receipt":
            json!({"gate_run": second.to_string(), "verdict": "green", "head": H2}).to_string()})
    );

    // A redelivery of either writes nothing and says nothing.
    let stands = f.served(car).await;
    for run in [first, second] {
        f.deliver(run).await.unwrap();
        assert_eq!(f.refusal(run).await, None);
    }
    assert_eq!(f.served(car).await["steps"], stands["steps"]);
    let own = stands["steps"].as_array().unwrap().iter();
    let gate: Vec<_> = own.filter(|s| s["spec_slug"] == "gate").collect();
    assert_eq!(gate.len(), 1);
    assert_eq!(f.step(car, "review").await["status"], "pending");
    assert_eq!(gate[0]["status"], "ready", "the car's own gate step");
    assert_eq!(gate[0]["metadata"].get("receipt"), None);
}

/// A MARKED CAR THE STATION PASSED IS READ AS ANY GREEN CAR IS (4d416279).
/// Its own `gate` carries the receipt and names the run that earned it, and
/// `review` is open under the hold, before the frame returns. A gate the car
/// ran on its own step before it was sent to the station does not stand in
/// the way. A later green at the dock finds the step done and refreshes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_green_at_the_station_finishes_a_marked_cars_own_gate_step() {
    let f = floor().await;
    let car = f.marked_car_under_test().await;
    let gate = f.step(car, "gate").await;
    let gate = StepId::from_uuid(Uuid::parse_str(gate["id"].as_str().unwrap()).unwrap());
    let before = json!({"gate_run": "an-earlier-red", "gated_head": H1});
    f.repo
        .merge_step_metadata_at(&gate, before.as_object().unwrap(), &stamp())
        .await
        .unwrap();

    let run = f.launch_with(car, BRANCH, H2, json!({"hold": HOLD})).await;
    f.record(run, "green", &green(H2)).await;
    f.deliver(run).await.unwrap();

    assert!(f.outcomes(car).await.is_empty(), "not returned yet");
    let own = f.step(car, "gate").await;
    assert_eq!(own["status"], "completed");
    assert_eq!(own["metadata"]["gate_run"], run.to_string());
    assert_eq!(own["metadata"]["gated_head"], H2);
    assert_eq!(own["metadata"]["receipt"], green(H2).to_string());
    assert_eq!(
        own["metadata"].get("lost_gate_run"),
        None,
        "nothing was lost"
    );
    let review = f.step(car, "review").await;
    assert_eq!(review["status"], "ready");
    assert_eq!(review["metadata"]["hold"], HOLD);
    let served = f.served(car).await;
    assert!(boss_jobs::car::is_parked(&served), "the dock holds it");
    assert!(!boss_jobs::car::is_building(&served));
}

/// THE MARK TAKEN OFF WHILE ITS GREEN IS BEING RECORDED (review cacf4b3c
/// F2). Before the refresh's own read, before the evidence, and in the last
/// gap, before the write that completes the step: each leaves the car's own
/// `gate` open and no review of it owed, and the delivery's replay brings
/// the frame home without touching the step.
#[tokio::test(flavor = "multi_thread")]
async fn a_mark_taken_off_during_the_delivery_leaves_the_cars_own_gate_open() {
    for cut in ["review", "evidence", "completion"] {
        let f = floor().await;
        let car = f.marked_car_under_test().await;
        let id = |step: Value| step["id"].as_str().unwrap().to_string();
        let gate = id(f.step(car, "gate").await);
        let review = id(f.step(car, "review").await);
        let run = f.launch_with(car, BRANCH, H2, json!({"hold": HOLD})).await;
        f.record(run, "green", &green(H2)).await;
        let at = match cut {
            "review" => (reqwest::Method::PATCH, format!("/steps/{review}/metadata")),
            "evidence" => (reqwest::Method::PATCH, format!("/steps/{gate}/metadata")),
            _ => (reqwest::Method::PUT, format!("/steps/{gate}")),
        };
        *f.opt_out.lock().unwrap() = Some((at.0, at.1, car));

        let first = f.deliver(run).await;
        assert_eq!(*f.opt_out.lock().unwrap(), None, "{cut}: the mark came off");
        // The refresh writes the review before the car is read again, so
        // only the later two are met by a refusal.
        assert_eq!(first.is_err(), cut != "review", "{cut}: {first:?}");
        for _ in 0..2 {
            assert_eq!(f.step(car, "gate").await["status"], "ready", "{cut}");
            let served = f.served(car).await;
            assert!(
                !boss_jobs::car::is_parked(&served),
                "{cut}: not at the dock"
            );
            f.deliver(run).await.unwrap();
        }
        f.settle(car).await.unwrap();
        assert_eq!(f.outcomes(car).await, ["green"], "{cut}: the frame returns");
        assert_eq!(f.step(car, "gate").await["status"], "ready", "{cut}");
    }
}

/// The same green delivered again to a car still marked changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_to_a_marked_car_leaves_its_finished_gate_as_it_is() {
    let f = floor().await;
    let car = f.marked_car_under_test().await;
    let run = f.launch(car, BRANCH, H2).await;
    f.record(run, "green", &green(H2)).await;
    f.deliver(run).await.unwrap();
    let finished = f.step(car, "gate").await;
    assert_eq!(finished["status"], "completed");
    f.deliver(run).await.unwrap();
    assert_eq!(f.step(car, "gate").await, finished);
    f.mark(car, &json!({ (testing_frame::LINE_MARK): null }))
        .await;
    f.deliver(run).await.unwrap();
    assert_eq!(
        f.step(car, "gate").await,
        finished,
        "finished stays finished"
    );
}

/// The outcome is the protocol's, read from the record: what judged
/// nothing is no red, and a withdrawn run leaves the car for the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_judged_nothing_strikes_nothing_and_a_withdrawn_one_waits() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let withdrawn = f.launch(car, BRANCH, H1).await;
    f.record(
        withdrawn,
        "withdrawn",
        &json!({"withdrawn_because": "twin"}),
    )
    .await;
    f.deliver(withdrawn).await.unwrap();
    assert_eq!(f.refusal(withdrawn).await, None);
    assert_eq!(
        f.frame(car).await[DUTIES],
        ("test".into(), StepStatus::Ready)
    );

    for (visit, (verdict, receipt, outcome)) in [
        (
            "refused",
            json!({"verdict": "refused", "refused_because": "disk floor: 61GB free"}),
            "refused",
        ),
        ("lost", json!("node bounced"), "lost"),
        // `failed`, and nothing was judged: the outcome is not a red.
        (
            "failed",
            json!({"verdict": "unreadable", "error": "no receipt.json"}),
            "refused",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if visit > 0 {
            f.admit(car).await;
        }
        let run = f.launch(car, BRANCH, H1).await;
        f.record(run, verdict, &receipt).await;
        f.deliver(run).await.unwrap();
        f.settle(car).await.unwrap();
        assert_eq!(f.outcomes(car).await.last().unwrap(), outcome, "{verdict}");
        let held = f.held(car).await;
        assert!(held["reason"].is_string(), "{verdict}: {held}");
        assert!(held.get("failed-checks").is_none(), "{verdict}: {held}");
    }
}

/// A LOST GATE IS LAUNCHED AGAIN ON THE FRAME THE CHANGE COMES BACK TO.
/// `lost` is an outcome, so the frame that met it is answered and returns;
/// the conductor's one relaunch waits for that and takes the next frame,
/// which its green then answers. A relaunch a newer launch overtook
/// answers nothing, and its edge says so rather than letting the branch
/// scan finish the car's own `gate` step.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_gates_relaunch_answers_the_frame_its_change_came_back_to() {
    use testing_frame::{AfterLoss, after_loss};
    let f = floor().await;
    let car = f.car_under_test().await;
    let lost = f.launch(car, BRANCH, H1).await;
    let left = |served: &Value| after_loss(served, &lost.to_string()).expect("its frame");
    let owed = |served: &Value| matches!(left(served), AfterLoss::Unanswered(_));
    f.record(lost, "lost", &json!("node bounced")).await;
    assert!(owed(&f.served(car).await), "not answered yet");
    f.deliver(lost).await.unwrap();
    assert!(owed(&f.served(car).await), "answered, not returned");
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["lost"]);
    let stands = f.served(car).await;
    assert!(matches!(left(&stands), AfterLoss::Gone(_)), "not sent back");

    // What the parent's route pushes with the pop.
    f.admit(car).await;
    let back = f.served(car).await;
    assert_eq!(left(&back), AfterLoss::Waiting);
    let edge = testing_frame::open_edge(&back).expect("a frame waits");
    let relaunch = f.launch(car, BRANCH, H1).await;
    let held = f.served(car).await;
    assert!(matches!(left(&held), AfterLoss::Gone(_)), "taken");
    let run = f.repo.get_job(&relaunch).await.unwrap().unwrap();
    assert_eq!(run.metadata["fulfils"], edge["fulfils"]);

    // Overtaken by a launch at a newer head.
    let newer = f.launch(car, BRANCH, H2).await;
    f.record(relaunch, "green", &green(H1)).await;
    f.deliver(relaunch).await.unwrap();
    let why = f.refusal(relaunch).await.expect("on its record");
    assert!(why.contains("is held by gate-run"), "{why}");
    f.record(newer, "green", &green(H2)).await;
    f.deliver(newer).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["lost", "green"]);
    assert_eq!(f.step(car, "gate").await["status"], "ready");
}

/// ONLY THIS CHANGE, AT ITS PRESENT HEAD. A verdict whose gate-run was
/// overtaken, tested another commit or gated another branch completes no
/// step, and its gate-run says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_verdict_that_is_not_the_changes_own_answers_nothing() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let overtaken = f.launch(car, BRANCH, H1).await;
    let another_commit = f.launch(car, BRANCH, H2).await;
    f.record(overtaken, "green", &green(H1)).await;
    f.deliver(overtaken).await.unwrap();
    let why = f.refusal(overtaken).await.expect("refused on the record");
    assert!(why.contains("is held by gate-run"), "{why}");

    f.record(another_commit, "green", &green(H1)).await;
    f.deliver(another_commit).await.unwrap();
    let why = f.refusal(another_commit).await.expect("refused");
    assert!(why.contains("this gate-run tested"), "{why}");

    let another_branch = f.launch(car, "feat/not-this-one", H2).await;
    f.record(another_branch, "failed", &red(H2)).await;
    f.deliver(another_branch).await.unwrap();
    let why = f.refusal(another_branch).await.expect("refused");
    assert!(why.contains("carries branch"), "{why}");

    let frame = f.frame(car).await;
    assert_eq!(frame[DUTIES], ("test".into(), StepStatus::Ready));
    assert!(f.outcomes(car).await.is_empty());
    let cars: (i64,) = sqlx::query_as("SELECT count(*) FROM jobs WHERE kind = 'ship-a-change'")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(cars.0, 1, "no green filed a second car");
}

/// A CHANGE THE INTAKE STOPS GOES BACK WITHOUT A GATE (design 79a93644,
/// David 2026-12-16; backlog 631e65d8). Whichever duty stops it, the
/// reason that duty's recorder wrote is the packet's, with who decided it
/// on the step it was copied to, and the frame returns `turned-away`, never
/// the `refused` that sends a change back for another gate. No gate starts at any point of it, and the repair is
/// tested on its next visit with nothing left of the first.
///
/// A car's kind declares no tags, so it lacks none and BOSS records that
/// duty itself. A backlog item's does, and a judge may still stop one there.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_its_intake_returns_is_turned_away_in_the_intakes_own_words() {
    let f = floor().await;
    let found = |disposition: &str| json!({"disposition": disposition, "evidence": "read"});
    let elsewhere = json!({"disposition": "not-here", "reason": "no branch"});
    let car = f.car_under_test().await;
    let tagged = f.under_test("backlog-item").await;
    for (packet, stated) in [(car, true), (tagged, false)] {
        let first = f.launch(packet, BRANCH, H1).await;
        f.record(first, "lost", &json!("node bounced")).await;
        f.deliver(first).await.unwrap();
        f.settle(packet).await.unwrap();
        let tags = f.newest(packet, "check-priority-and-tags").await;
        let by_boss = tags.completed_by == Some(ActorId::automation("jobs"));
        assert_eq!(by_boss, stated, "{:?}", tags.metadata);
    }

    for (visit, (car, stopped, answer, word)) in [
        (car, Some(0), elsewhere, "return"),
        (car, Some(1), found("duplicate"), "return"),
        (tagged, Some(2), found("missing"), "return"),
        // Returned though every duty before it passed: the reason is on the
        // step before BOSS could record the admission.
        (car, None, json!({}), "return"),
        // The duty that stopped it decides, whichever word follows.
        (car, Some(1), found("duplicate"), "admit"),
    ]
    .into_iter()
    .enumerate()
    {
        let before = f.outcomes(car).await.len();
        let why = format!("visit {visit}: not tested here");
        // Another change each time, so no duty keeps its earlier answer.
        f.mark(car, &json!({"area": why})).await;
        f.push_frame(car).await;
        let launch = async |when: &str| {
            let served = f.served(car).await;
            let said = testing_frame::launch(&served, "run", H1, Utc::now());
            said.expect_err(when)
        };
        launch("before any duty").await;
        let mut answers = admitted();
        answers.pop();
        let decided = json!({"disposition": word, "reason": why});
        if let Some(at) = stopped {
            answers.truncate(at + 1);
            answers[at].1 = answer;
        } else {
            let last = f.newest(car, "record-return").await;
            f.write(car, last.id, &decided).await;
        }
        f.intake(car, &answers).await;
        launch("before the decision is recorded").await;
        f.intake(car, &[("record-return", decided)]).await;

        let intake = f.newest(car, "record-return").await;
        let copied = f.newest(car, "unjudged").await;
        assert_eq!(copied.status, StepStatus::Completed);
        assert_eq!(copied.metadata["reason"], why);
        assert_eq!(
            copied.metadata["intake_return"],
            json!({"step": "record-return", "step_id": intake.id,
                   "decided_by": intake.completed_by, "decided_at": intake.completed_at})
        );
        assert!(
            intake
                .completed_by
                .unwrap()
                .to_string()
                .contains("emp-analyst")
        );
        assert_eq!(f.newest(car, "test").await.status, StepStatus::Skipped);
        launch("before the frame closes").await;

        // A re-sent completion copies nothing twice.
        f.complete(car, intake.id, None).await;
        let done: (i64,) = sqlx::query_as(
            "SELECT count(*) FROM event_outbox
              WHERE kind = 'jobs.step.completed' AND payload->>'step_id' = $1",
        )
        .bind(copied.id.to_string())
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
        assert_eq!(done.0, 1, "its completion is recorded once");

        f.settle(car).await.unwrap();
        assert_eq!(f.outcomes(car).await.len(), before + 1);
        assert_eq!(f.outcomes(car).await.last().unwrap(), "turned-away");
        assert_eq!(f.held(car).await, json!({"reason": why}));
        // The return delivered again returns nothing again.
        let stands = f.served(car).await;
        let terminal = f.newest(car, "turned-away").await;
        f.complete(car, terminal.id, None).await;
        assert_eq!(f.served(car).await["metadata"], stands["metadata"]);
        assert_eq!(f.outcomes(car).await.len(), before + 1);
    }

    f.admit(car).await;
    let run = f.launch(car, BRANCH, H2).await;
    f.record(run, "green", &green(H2)).await;
    f.deliver(run).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await.last().unwrap(), "green");
    let held = f.held(car).await;
    assert_eq!(held.get("reason"), None, "{held}");
    assert_eq!(held["verdict"], "green");
}

/// ONCE A GATE HAS STARTED ONLY ITS RESULT SAYS WHY. The intake admitted
/// the change, its reason stays on the frame, and a lost gate returns the
/// gate's own words.
#[tokio::test(flavor = "multi_thread")]
async fn an_admitted_changes_intake_reason_never_reaches_the_packet() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let unjudged = f.newest(car, "unjudged").await;
    assert_eq!(unjudged.status, StepStatus::Pending);
    let run = f.launch(car, BRANCH, H1).await;
    f.record(run, "lost", &json!("node bounced")).await;
    f.deliver(run).await.unwrap();
    let answered = f.newest(car, "unjudged").await;
    assert_eq!(
        answered.metadata.get("intake_return"),
        unjudged.metadata.get("intake_return")
    );
    let admitted = f.newest(car, "record-return").await;
    assert_eq!(admitted.metadata["disposition"], "admit");
    assert!(admitted.metadata["reason"].is_string());
    assert_ne!(answered.metadata["reason"], admitted.metadata["reason"]);
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["lost"]);
}

/// A verdict interrupted after its first step goes on from there.
#[tokio::test(flavor = "multi_thread")]
async fn a_redelivered_verdict_finishes_what_an_interrupted_one_began() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let run = f.launch(car, BRANCH, H1).await;
    f.record(run, "green", &green(H1)).await;
    // The first delivery died between the fields and the status.
    let steps = f.repo.list_steps(&car).await.unwrap();
    let test = steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some("test"));
    f.repo
        .merge_step_metadata_at(
            &test.unwrap().id,
            json!({"verdict": "green"}).as_object().unwrap(),
            &stamp(),
        )
        .await
        .unwrap();
    f.deliver(run).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["green"]);
}

/// A train's gate parks nothing, so its green returns the train as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_trains_green_needs_no_park_intent() {
    let f = floor().await;
    let train = f.under_test("pr-train").await;
    let bare = json!({"park_summary": null});
    let run = f.launch_with(train, BRANCH, H1, bare).await;
    f.record(run, "green", &green(H1)).await;
    f.deliver(run).await.unwrap();
    assert_eq!(f.refusal(run).await, None);
    f.settle(train).await.unwrap();
    assert_eq!(f.outcomes(train).await, ["green"]);
    let md = f.served(train).await["metadata"].clone();
    assert_eq!(md.get("regate_receipt"), None);
}

const ITEM: &str = "4d416279-8f32-4111-bcc0-fd509b44b7c7";
const HOLD: &str = "trust-boundary car: waits for its review";

/// WHAT THE GATE WAS ASKED TO PARK REACHES THE CAR BEFORE THE FRAME
/// RETURNS. The parent routes a green on its hold, so a car whose hold
/// came after the return could be sent to the dock unreviewed. The car
/// carries it as every re-gated car does: the receipt whole under
/// `regate_receipt`, which its readers prefer, with its proof, its item
/// answer and its prose beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_green_brings_its_park_intent_to_the_car_before_the_frame_returns() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let intent = json!({"hold": HOLD, "park_partial_item": ITEM});
    let red_run = f.launch_with(car, BRANCH, H1, intent.clone()).await;
    f.record(red_run, "failed", &red(H1)).await;
    f.deliver(red_run).await.unwrap();
    f.settle(car).await.unwrap();
    let after_red = f.served(car).await["metadata"].clone();
    for key in ["regate_receipt", "proof_probe", "partial_item", "editors"] {
        assert_eq!(after_red.get(key), None, "a red brings no `{key}`");
    }
    assert_eq!(f.step(car, "review").await["metadata"].get("hold"), None);

    f.admit(car).await;
    let run = f.launch_with(car, BRANCH, H2, intent).await;
    f.record(run, "green", &green(H2)).await;
    // The first delivery died once the verdict stood on the frame.
    f.test_already_completed(car).await;
    f.deliver(run).await.unwrap();

    assert_eq!(f.outcomes(car).await, ["red"], "the frame has not returned");
    let md = f.served(car).await["metadata"].clone();
    assert_eq!(md["regate_receipt"], green(H2).to_string());
    assert_eq!(md["regate_summary"], "s");
    assert_eq!(md["proof_probe"], "echo landed");
    assert_eq!(md["proof_expect"], "landed");
    assert_eq!(md["partial_item"], ITEM);
    let editors = md["editors"].as_array().expect("the green's editor");
    assert_eq!(editors.len(), 1, "{editors:?}");
    assert_eq!(editors[0]["sha"], H2);
    let review = f.step(car, "review").await;
    assert_eq!(review["metadata"]["hold"], HOLD);
    assert_eq!(review["metadata"]["hold_sha"], H2);

    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["red", "green"]);
    let stands = f.served(car).await;
    f.deliver(run).await.unwrap();
    assert_eq!(f.served(car).await["metadata"], stands["metadata"]);
    assert_eq!(f.served(car).await["steps"], stands["steps"]);
}

/// INTENT THE CAR CANNOT TAKE IS REFUSED WHILE THE FRAME STILL WAITS AT
/// `test`, so the next launch takes it. Refused later, the frame would
/// hold a completed `test` no launch could restamp.
#[tokio::test(flavor = "multi_thread")]
async fn intent_the_car_cannot_take_leaves_the_frame_at_test() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let unproven = json!({"park_probe": null, "park_expect": null});
    let run = f.launch_with(car, BRANCH, H1, unproven).await;
    f.record(run, "green", &green(H1)).await;
    let why = f.deliver(run).await.expect_err("it names no proof");
    assert!(matches!(why, HandlerError::Permanent(_)), "{why}");
    assert_eq!(
        f.frame(car).await[DUTIES],
        ("test".into(), StepStatus::Ready)
    );

    // A bare green, which would have left the car with no hold or proof.
    let bare = f
        .launch_with(car, BRANCH, H1, json!({"park_summary": null}))
        .await;
    f.record(bare, "green", &green(H1)).await;
    f.deliver(bare).await.unwrap();
    let why = f.refusal(bare).await.expect("refused on the record");
    assert!(why.contains("without park intent"), "{why}");
    assert_eq!(
        f.frame(car).await[DUTIES],
        ("test".into(), StepStatus::Ready)
    );

    let unholdable = f.launch_with(car, BRANCH, H1, json!({"hold": HOLD})).await;
    f.record(unholdable, "green", &green(H1)).await;
    let steps = f.repo.list_steps(&car).await.unwrap();
    let mut review = steps
        .into_iter()
        .find(|s| s.spec_slug.as_deref() == Some("review"))
        .unwrap();
    review.status = StepStatus::Skipped;
    f.repo.update_step(&review).await.unwrap();
    let why = f.deliver(unholdable).await.expect_err("nowhere to hold it");
    assert!(why.to_string().contains("no open review step"), "{why}");
    assert_eq!(
        f.frame(car).await[DUTIES],
        ("test".into(), StepStatus::Ready)
    );
    let md = f.served(car).await["metadata"].clone();
    assert_eq!(md.get("regate_receipt"), None, "nothing was written");

    // The next launch's green, delivered once and uninterrupted, answers
    // the frame and brings its intent in the same delivery.
    let next = f.launch(car, BRANCH, H1).await;
    f.record(next, "green", &green(H1)).await;
    f.deliver(next).await.unwrap();
    let md = f.served(car).await["metadata"].clone();
    assert_eq!(md["regate_receipt"], green(H1).to_string());
    assert_eq!(md["proof_probe"], "echo landed");
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["green"]);
}

/// PARK INTENT IS A CAR'S (backlog a6e43a56). A green that states it for a
/// frame standing on any other packet is refused as intent a car cannot
/// take is, at `test`: the packet keeps no receipt, proof, editor or item
/// answer of a car's, and a bare gate still answers its frame.
#[tokio::test(flavor = "multi_thread")]
async fn park_intent_is_refused_on_a_packet_that_is_no_car() {
    let f = floor().await;
    let train = f.under_test("pr-train").await;
    let intent = json!({"park_backlog_item": ITEM});
    let run = f.launch_with(train, BRANCH, H1, intent).await;
    f.record(run, "green", &green(H1)).await;
    let stands = f.served(train).await;
    let why = f.deliver(run).await.expect_err("a train parks nothing");
    assert!(matches!(why, HandlerError::Permanent(_)), "{why}");
    assert!(why.to_string().contains("is a pr-train"), "{why}");
    // By name: what a frame runs before `test` is its protocol's to say.
    let waits = ("test".to_string(), StepStatus::Ready);
    let frame = f.frame(train).await;
    assert!(frame.contains(&waits), "{frame:?}");
    let after = f.served(train).await;
    assert_eq!(after["metadata"], stands["metadata"], "nothing was written");
    assert_eq!(after["steps"], stands["steps"], "nothing was written");

    let bare = json!({"park_summary": null});
    let next = f.launch_with(train, BRANCH, H1, bare).await;
    f.record(next, "green", &green(H1)).await;
    f.deliver(next).await.unwrap();
    f.settle(train).await.unwrap();
    assert_eq!(f.outcomes(train).await, ["green"]);
}

/// AND IT IS REFUSED WHOEVER COMPLETED `test`. The step door takes that
/// answer from any hand, and the green delivered after it meets only
/// `judged` (review 95b832d6, F2).
#[tokio::test(flavor = "multi_thread")]
async fn park_intent_is_refused_on_no_car_once_another_hand_completed_test() {
    let f = floor().await;
    let train = f.under_test("pr-train").await;
    let intent = json!({"park_backlog_item": ITEM});
    let run = f.launch_with(train, BRANCH, H1, intent).await;
    f.record(run, "green", &green(H1)).await;
    f.test_already_completed(train).await;
    let stands = f.served(train).await;
    let why = f.deliver(run).await.expect_err("a train parks nothing");
    assert!(matches!(why, HandlerError::Permanent(_)), "{why}");
    assert!(why.to_string().contains("is a pr-train"), "{why}");
    let after = f.served(train).await;
    assert_eq!(after["metadata"], stands["metadata"], "nothing was written");
    assert_eq!(after["steps"], stands["steps"], "nothing was written");
}
