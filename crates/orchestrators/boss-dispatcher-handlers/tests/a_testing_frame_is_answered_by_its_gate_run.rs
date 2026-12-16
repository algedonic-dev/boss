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

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

struct Floor {
    db: TestDb,
    repo: PgJobs,
    base: String,
    gates: String,
}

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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Floor {
        repo: PgJobs::new(db.pool.clone()),
        db,
        base,
        gates,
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
    /// A car on [`BRANCH`] with every step of its own protocol, admitted
    /// to the Testing station.
    async fn car_under_test(&self) -> JobId {
        self.under_test("ship-a-change").await
    }

    async fn under_test(&self, kind: &str) -> JobId {
        let workflows = PgWorkflows::for_fixture(self.db.pool.clone());
        let spec = workflows.get_active(kind).await.expect("it is active");
        let mut car = packet(kind, json!({"branch": BRANCH}));
        car.workflow_version = spec.version;
        self.repo.create_job(&car).await.unwrap();
        for (order, own) in (0_i32..).zip(&spec.steps) {
            let mut step = Step::new(car.id, &own.kind, &own.title, order);
            step.spec_slug = Some(own.title.clone());
            self.repo.add_step(&step).await.unwrap();
        }
        self.admit(car.id).await;
        car.id
    }

    async fn admit(&self, car: JobId) {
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
/// green, and the car's own steps are never touched.
#[tokio::test(flavor = "multi_thread")]
async fn a_red_then_its_repair_come_back_through_the_frame() {
    let f = floor().await;
    let car = f.car_under_test().await;
    let first = f.launch(car, BRANCH, H1).await;
    f.record(first, "failed", &red(H1)).await;
    f.deliver(first).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["red"]);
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
    assert_eq!(gate[0]["status"], "pending", "the car's own gate step");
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
    assert_eq!(f.frame(car).await[0], ("test".into(), StepStatus::Ready));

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
    assert_eq!(frame[0], ("test".into(), StepStatus::Ready));
    assert!(f.outcomes(car).await.is_empty());
    let cars: (i64,) = sqlx::query_as("SELECT count(*) FROM jobs WHERE kind = 'ship-a-change'")
        .fetch_one(&f.db.pool)
        .await
        .unwrap();
    assert_eq!(cars.0, 1, "no green filed a second car");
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
    let steps = f.repo.list_steps(&car).await.unwrap();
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
    f.repo.update_step(&test).await.unwrap();
    f.repo.update_step(&judged).await.unwrap();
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
    assert_eq!(f.frame(car).await[0], ("test".into(), StepStatus::Ready));

    // A bare green, which would have left the car with no hold or proof.
    let bare = f
        .launch_with(car, BRANCH, H1, json!({"park_summary": null}))
        .await;
    f.record(bare, "green", &green(H1)).await;
    f.deliver(bare).await.unwrap();
    let why = f.refusal(bare).await.expect("refused on the record");
    assert!(why.contains("without park intent"), "{why}");
    assert_eq!(f.frame(car).await[0], ("test".into(), StepStatus::Ready));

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
    assert_eq!(f.frame(car).await[0], ("test".into(), StepStatus::Ready));
    let md = f.served(car).await["metadata"].clone();
    assert_eq!(md.get("regate_receipt"), None, "nothing was written");

    let next = f.launch(car, BRANCH, H1).await;
    f.record(next, "green", &green(H1)).await;
    f.deliver(next).await.unwrap();
    f.settle(car).await.unwrap();
    assert_eq!(f.outcomes(car).await, ["green"]);
}
