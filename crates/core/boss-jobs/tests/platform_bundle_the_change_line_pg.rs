//! The line a change goes round, on the rows AS SHIPPED (backlog 4d416279
//! slice (b2), design ac03ddee, revised by design d3870570): Engineering,
//! development and the loading dock each admit with a protocol of their
//! own beside the gates' `test-a-change`.
//!
//! `station_hand_off_pg` proves the engine on a miniature of this line.
//! This file publishes the bundle as the platform seed does, adds the
//! routes the decision of 2026-12-17 describes, and sends one packet
//! round through the real jobs router. THE ROUTES ARE THE SHIPPED FILE,
//! which a person or agent makes live with `boss station route` and no
//! deploy does. `nothing_shipped_hands_an_unmarked_packet_to_a_station` holds that
//! the rows alone admit nothing.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::events::{STATION_FRAME_POPPED, STATION_FRAME_PUSHED};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{load_pools, platform_pools_path};
use boss_jobs::registry::{
    PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, materialize_steps,
    platform_bundle_path,
};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::station_frames::{AT_STATION, StationFrame, replay};
use boss_jobs::station_routes::StationRouteSet;
use boss_jobs::station_seed::{load_stations_beside, seed_stations};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::testing_frame;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationSpec};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::Utc;
use serde_json::{Value, json};
use tower::ServiceExt;

/// Each station of the line with the protocol it admits with, that
/// protocol's outcomes, and the station's own work steps after the duties.
const LINE: [(&str, &str, &[&str], &[&str]); 3] = [
    (
        "engineering",
        "make-a-change",
        &["loaded", "refused"],
        &["enter"],
    ),
    (
        "development",
        "develop-a-change",
        &["repaired", "cleared", "refused"],
        &["repair"],
    ),
    (
        "loading-dock",
        "load-a-change",
        &["boarded", "refused"],
        &[],
    ),
];
/// The default's duties, each with the word that passes and whose earlier
/// answer serves. Gates and the dock take any station's word that a change
/// stands alone ([`the_line_asks_the_defaults_duties_once`]).
const DUTIES: [(&str, &str, &str); 5] = [
    ("belongs-here", "here", "this-station"),
    ("find-duplicate", "unique", "any-station"),
    ("check-priority-and-tags", "present", "any-station"),
    ("consider-bundle", "single", "this-station"),
    ("record-return", "admit", "any-station"),
];
/// Where a verdict leaves which gate-run judged the change, at which head,
/// and what failed. A new verdict replaces it.
const GATE_EVIDENCE: &str = "/metadata/return_output.receipt";
const JUDGE: &str = "emp-cto";
const SENDER: &str = "change-line-sender";

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human(JUDGE.into()))
}

fn workflows() -> Vec<WorkflowSpec> {
    load_workflows(platform_bundle_path()).expect("the platform bundle parses")
}

fn stations() -> Vec<StationSpec> {
    load_stations_beside(Path::new(platform_bundle_path()))
        .expect("the platform station bundle sits beside the workflows")
        .expect("the platform station bundle parses")
}

fn protocol(kind: &str) -> WorkflowSpec {
    workflows()
        .into_iter()
        .find(|row| row.kind == kind)
        .unwrap_or_else(|| panic!("{kind} ships in the platform bundle"))
}

fn station(name: &str) -> StationSpec {
    stations()
        .into_iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("{name} ships in the platform bundle"))
}

fn id(name: &str) -> String {
    station(name).id.expect("a station of the line has an id")
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

#[test]
fn each_station_of_the_line_admits_with_its_own_protocol_and_returns_what_was_decided() {
    for (name, kind, outcomes, work) in LINE {
        let row = station(name);
        assert_eq!(row.admits_with.as_deref(), Some(kind), "{name}");
        let spec = protocol(kind);
        assert_eq!(spec.metadata["owner"].as_str(), row.id.as_deref(), "{kind}");
        let returned: Vec<&str> = spec.metadata["returns"]["outcomes"]
            .as_array()
            .expect("a return contract")
            .iter()
            .map(|outcome| outcome["outcome"].as_str().unwrap())
            .collect();
        assert_eq!(returned, outcomes, "{kind}");
        let after: Vec<&str> = spec
            .steps
            .iter()
            .skip(DUTIES.len())
            .filter(|step| step.terminal.is_none())
            .map(|step| step.title.as_str())
            .collect();
        assert_eq!(after, work, "{kind}");
    }
}

/// THE DUTIES ARE THE DEFAULT'S (187ab077 D1), and what each may carry is
/// one statement in four rows: an answer carries only from a frame that
/// recorded the same pointers, so a row that names others buys its answers
/// again, in silence. Development's bundle duty names one more, the gate
/// receipt it judges by; only its own frames answer it, and they record it.
/// The admission itself carries nowhere: its row states the answer for a
/// change that stands alone, and a judge gives every other.
#[test]
fn the_line_asks_the_defaults_duties_once() {
    let default = protocol("default-station-admission");
    let asked = |spec: &WorkflowSpec| -> Vec<Value> {
        spec.steps
            .iter()
            .take(DUTIES.len())
            .map(|step| json!([step.title, step.kind, step.ready_when, step.fields]))
            .collect()
    };
    let same =
        protocol("test-a-change").steps[0].metadata_defaults["answered_on_record"]["while_same"]
            .clone();
    for needed in [
        "/title",
        "/metadata/branch",
        "/metadata/area",
        "/metadata/company_outcome",
        "/metadata/input_channel",
    ] {
        assert!(
            same.as_array().unwrap().contains(&json!(needed)),
            "{needed}: {same}"
        );
    }
    let kinds = LINE.iter().map(|(_, kind, _, _)| *kind);
    for kind in kinds.chain(["test-a-change"]) {
        let spec = protocol(kind);
        assert_eq!(asked(&spec), asked(&default), "{kind}");
        for (step, (title, passes, judged_at)) in spec.steps.iter().zip(DUTIES) {
            assert_eq!(step.title, title, "{kind}");
            let Some(declared) = step.metadata_defaults.get("answered_on_record") else {
                assert_eq!(title, "record-return", "{kind} carries this one");
                continue;
            };
            assert_ne!(title, "record-return", "{kind} carries no admission");
            let again = matches!(kind, "test-a-change" | "load-a-change");
            let judged_at = match title {
                "consider-bundle" if again => "any-station",
                _ => judged_at,
            };
            assert_eq!(declared["judged_at"], judged_at, "{kind} `{title}`");
            assert_eq!(declared["passes"][0], passes, "{kind} `{title}`");
            let mut reads = same.as_array().unwrap().clone();
            if (kind, title) == ("develop-a-change", "consider-bundle") {
                reads.push(json!(GATE_EVIDENCE));
            }
            assert_eq!(declared["while_same"], json!(reads), "{kind} `{title}`");
        }
    }
}

/// INERT ON LANDING: the shipped protocols that hold a hand-off step are
/// named here, so a new one is a decision someone reads. Engineering's own
/// `enter` stands inside its frame. A backlog item's `readmission` waits
/// for the mark a readmission batch writes on it (fd7540e6), and a change's
/// `line` for one that only a person or an agent sets on that change, so a
/// packet nobody marked is handed to no station.
#[test]
fn nothing_shipped_hands_an_unmarked_packet_to_a_station() {
    let handing: Vec<(String, String, String)> = workflows()
        .into_iter()
        .flat_map(|spec| {
            let kind = spec.kind.clone();
            spec.steps
                .into_iter()
                .filter(|step| step.kind == AT_STATION)
                .map(move |step| (kind.clone(), step.title, step.ready_when))
        })
        .collect();
    let named: Vec<_> = handing.iter().map(|(k, t, _)| (&**k, &**t)).collect();
    assert_eq!(
        named,
        [
            ("backlog-item", "readmission"),
            ("make-a-change", "enter"),
            ("ship-a-change", "line")
        ]
    );
    let waits_for = |kind: &str| {
        let step = handing.iter().find(|(k, _, _)| k == kind);
        step.map(|(_, _, ready_when)| ready_when.as_str())
    };
    assert_eq!(
        waits_for("backlog-item"),
        Some("steps.filed.done AND job.metadata.readmitted_in > \"\""),
        "an item no batch marked is handed to no station"
    );
    assert_eq!(
        waits_for("ship-a-change"),
        Some("steps.build.done AND job.metadata.station_line = \"true\""),
        "an unmarked change is handed to no station"
    );
}

/// The routes as decided on 4d416279 (2026-12-17), read from the file
/// `boss station route` makes live.
fn routes() -> StationRouteSet {
    let file = boss_testing::repo_root().join("infra/platform/station-routes/engineering.toml");
    let text = std::fs::read_to_string(file).expect("Engineering's routes ship as a file");
    toml::from_str(&text).expect("Engineering's routes parse")
}

/// Each row as the item decided it, by the stations' names.
#[test]
fn the_shipped_routes_are_the_decided_ones() {
    let set = routes();
    assert_eq!(set.parent, id("engineering"));
    let to = |from: &str, outcome: &str| {
        let from = id(from);
        let mut rows = set
            .rules
            .iter()
            .filter(|rule| rule.from == from && rule.outcome == outcome);
        let row = rows.next().unwrap_or_else(|| panic!("{outcome} is routed"));
        assert!(rows.next().is_none(), "{outcome} is routed once");
        (row.to.clone(), row.returns_as.clone())
    };
    for (from, outcome, station) in [
        ("gates", "green", "development"),
        ("gates", "red", "development"),
        ("gates", "refused", "gates"),
        ("gates", "lost", "gates"),
        ("development", "repaired", "gates"),
        ("development", "cleared", "loading-dock"),
    ] {
        assert_eq!(to(from, outcome), (id(station), None), "{from} {outcome}");
    }
    for (from, outcome, named) in [
        ("gates", "turned-away", "refused"),
        ("development", "refused", "refused"),
        ("loading-dock", "boarded", "loaded"),
        ("loading-dock", "refused", "refused"),
    ] {
        let returned = ("return".to_string(), Some(named.to_string()));
        assert_eq!(to(from, outcome), returned, "{from} {outcome}");
    }
    // The children that name no protocol admit with the default one.
    for from in [
        "checks",
        "architecture",
        "forge",
        "mirror-publish-review",
        "probe-shed",
    ] {
        let kept = (id("development"), None);
        assert_eq!(to(from, "admitted"), kept, "{from}");
        for outcome in ["not-here", "duplicate", "missing", "returned"] {
            let returned = ("return".to_string(), Some("refused".to_string()));
            assert_eq!(to(from, outcome), returned, "{from} {outcome}");
        }
        // Nothing reaches them yet.
        assert!(set.rules.iter().all(|rule| rule.to != id(from)), "{from}");
    }
    // Admission's outcomes are not decided, and nothing reaches them.
    let admission = id("admission");
    assert!(set.rules.iter().all(|rule| rule.to != admission));
}

/// Every outcome of every child routes to one destination the shipped rows
/// accept, so the door takes the file.
#[test]
fn the_decided_routes_are_accepted_over_the_shipped_rows() {
    assert_eq!(routes().validate(&stations(), &workflows()), Ok(()));
}

/// One outcome of the default left without a row, for a child that names no
/// protocol, is refused (backlog 631e65d8).
#[test]
fn a_child_on_the_default_owes_a_route_for_each_of_its_outcomes() {
    let checks = id("checks");
    let mut short = routes();
    short
        .rules
        .retain(|rule| rule.from != checks || rule.outcome != "duplicate");
    let why = short.validate(&stations(), &workflows()).unwrap_err();
    assert!(
        why.contains("`duplicate`") && why.contains(&checks),
        "{why}"
    );
}

// ---------------------------------------------------------------------------
// One change, round the line
// ---------------------------------------------------------------------------

/// A protocol that hands its packet to Engineering, and a step of its own
/// for the hold a car carries on its `review`.
fn sender() -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        SENDER,
        "Sender",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "admission".into(),
                kind: AT_STATION.into(),
                ready_when: "true".into(),
                metadata_defaults: json!({"station": id("engineering")}),
                ..Default::default()
            },
            StepSpec {
                title: "sent".into(),
                kind: "task".into(),
                ready_when: "steps.admission.done".into(),
                terminal: Some(Terminal {
                    outcome: "sent".into(),
                }),
                ..Default::default()
            },
        ],
    );
    spec.metadata = json!({"owner": id("algedonic")});
    spec
}

struct Line {
    db: TestDb,
    repo: PgJobs,
    app: Router,
    job: JobId,
}

impl Line {
    /// The bundle, published as the platform seed publishes it, the routes
    /// over it, and one change handed to Engineering.
    async fn open() -> Self {
        Self::over(routes()).await
    }

    async fn over(routes: StationRouteSet) -> Self {
        Self::under(workflows(), routes).await
    }

    /// Published and opened under `protocols` instead of the shipped ones.
    async fn under(mut protocols: Vec<WorkflowSpec>, routes: StationRouteSet) -> Self {
        let db = TestDb::new().await;
        let stamp = stamp();
        let registry = PgWorkflows::for_fixture(db.pool.clone());
        protocols.push(sender());
        registry
            .bootstrap_reconcile(&protocols, stamp.actor(), stamp.timestamp)
            .await
            .expect("the bundle passes the publish lint and its return contracts");
        let rows = PgStations::new(db.pool.clone());
        let pools = load_pools(platform_pools_path()).expect("the platform pools parse");
        seed_stations(
            &rows,
            &stations(),
            &pools,
            stamp.actor(),
            stamp.timestamp,
            false,
        )
        .await
        .expect("the station bundle publishes");
        let staged = rows.stage_routing_draft(&routes, &stamp).await.unwrap();
        rows.publish_routing(&routes.parent, routes.version, staged, &stamp)
            .await
            .expect("the decided routes publish");

        let repo = PgJobs::new(db.pool.clone());
        let sender = registry.get_active(SENDER).await.unwrap();
        let mut job = Job::new(
            SENDER,
            Subject::new("custom", "a-change"),
            "A change",
            "emp-test",
            Priority::Standard,
            Utc::now().date_naive(),
        );
        job.status = JobStatus::Open;
        job.workflow_version = sender.version;
        job.metadata = json!({"branch": "feat/a"});
        repo.create_job(&job).await.unwrap();
        for step in materialize_steps(&sender, &job.subject, job.id, &job.metadata, StepId::new) {
            repo.add_step(&step).await.unwrap();
        }
        let app = app(&db);
        let line = Self {
            db,
            repo,
            app,
            job: job.id,
        };
        line.run_rules().await;
        line
    }

    async fn send(&self, method: &str, path: &str, body: Value) {
        let user = serde_json::to_string(&User {
            id: JUDGE.into(),
            role: "ceo".into(),
            access_tier: AccessTier::Operator,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        })
        .unwrap();
        let answer = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/api/jobs/{}{path}", self.job))
                    .header("content-type", "application/json")
                    .header("x-boss-user", user)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = answer.status();
        let bytes = http_body_util::BodyExt::collect(answer.into_body())
            .await
            .unwrap()
            .to_bytes();
        assert!(
            status.is_success(),
            "{method} {path}: {status} {}",
            String::from_utf8_lossy(&bytes)
        );
    }

    async fn steps(&self) -> Vec<Step> {
        self.repo.list_steps(&self.job).await.unwrap()
    }

    /// The newest step of that title.
    async fn step(&self, title: &str) -> Step {
        self.steps()
            .await
            .into_iter()
            .filter(|step| step.spec_slug.as_deref() == Some(title))
            .max_by_key(|step| step.sort_order)
            .unwrap_or_else(|| panic!("no step `{title}`"))
    }

    /// The dispatcher's two rules, until neither has anything left: a ready
    /// outcome is completed and a ready hand-off is handed off.
    async fn run_rules(&self) {
        while let Some(step) = self.steps().await.into_iter().find(|step| {
            step.status == StepStatus::Ready && matches!(step.kind.as_str(), "outcome" | AT_STATION)
        }) {
            if step.kind == AT_STATION {
                self.send("POST", &format!("/steps/{}/admit", step.id), json!({}))
                    .await;
            } else {
                let done = json!({"status": "completed"});
                self.send("PUT", &format!("/steps/{}", step.id), done).await;
            }
        }
    }

    async fn finish(&self, title: &str, fields: Value) {
        self.answer(title, fields).await;
        self.run_rules().await;
    }

    /// The step doors alone, before the dispatcher has read anything.
    async fn answer(&self, title: &str, fields: Value) {
        let step = self.step(title).await;
        assert_eq!(step.status, StepStatus::Ready, "`{title}`");
        self.send("PATCH", &format!("/steps/{}/metadata", step.id), fields)
            .await;
        let done = json!({"status": "completed"});
        self.send("PUT", &format!("/steps/{}", step.id), done).await;
    }

    /// Why this packet may not board, read as a marked car whose hand-off
    /// step is the sender's.
    async fn waits_on_dock(&self) -> Option<String> {
        let mut steps = json!(self.steps().await);
        for step in steps.as_array_mut().unwrap() {
            if step["spec_slug"] == "admission" {
                step["spec_slug"] = json!(testing_frame::LINE);
            }
        }
        testing_frame::waits_on_dock(&json!({
            "id": self.job, "status": "open", "steps": steps,
            "metadata": {testing_frame::LINE_MARK: "true"},
        }))
    }

    async fn mark(&self, fields: Value) {
        self.send("PATCH", "/metadata", fields).await;
        self.run_rules().await;
    }

    /// The car's own `review` step carries its hold; here the sender's.
    async fn hold(&self, hold: Value) {
        let step = self.step("sent").await;
        let path = format!("/steps/{}/metadata", step.id);
        self.send("PATCH", &path, json!({"hold": hold})).await;
        self.run_rules().await;
    }

    async fn stack(&self) -> Vec<StationFrame> {
        let rows: Vec<(uuid::Uuid, chrono::DateTime<Utc>, String, Value)> = sqlx::query_as(
            "SELECT event_id, timestamp, kind, payload FROM event_outbox
             WHERE payload->>'job_id' = $1 AND kind IN ($2, $3) ORDER BY id",
        )
        .bind(self.job.to_string())
        .bind(STATION_FRAME_PUSHED)
        .bind(STATION_FRAME_POPPED)
        .fetch_all(&self.db.pool)
        .await
        .unwrap();
        let events: Vec<Event> = rows
            .into_iter()
            .map(|(id, timestamp, kind, payload)| Event {
                id,
                timestamp,
                source: "jobs".into(),
                kind,
                payload,
            })
            .collect();
        replay(self.job, &events).unwrap()
    }

    /// The stations whose frames stand open, outermost first, by name.
    async fn standing(&self) -> Vec<String> {
        let rows = stations();
        self.stack()
            .await
            .into_iter()
            .filter(|frame| frame.returned.is_none())
            .map(|frame| {
                rows.iter()
                    .find(|row| row.id.as_deref() == Some(&frame.admitted.station))
                    .expect("a frame stands at a shipped station")
                    .name
                    .clone()
            })
            .collect()
    }

    /// Answer the duties the newest frame leaves for a judge, each with the
    /// word that passes. Answers which they were.
    async fn judge(&self) -> Vec<&'static str> {
        let mut asked = Vec::new();
        for (duty, passes, _) in DUTIES {
            if self.step(duty).await.status == StepStatus::Ready {
                self.finish(duty, judgement(duty, passes)).await;
                asked.push(duty);
            }
        }
        asked
    }

    /// One gate-run's answer: red on `failed`, or green. Each run leaves a
    /// receipt of its own, as `boss_jobs::gate_answers` writes it.
    async fn gate(&self, failed: Option<&str>) {
        let verdict = if failed.is_some() { "failed" } else { "green" };
        let run = json!({"gate_run": StepId::new(), "verdict": verdict});
        let receipt = json!({
            "receipt": run.to_string(),
            "sha": "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2",
        });
        if let Some(check) = failed {
            let defect = json!({"entries": 1, "checks": [check]});
            let fields = json!({"verdict": "failed", "product_defect": defect});
            self.finish("test", fields).await;
            self.finish("judged", receipt).await;
            let named = json!({"failed_checks": check});
            self.finish("name-failures", named).await;
        } else {
            self.finish("test", json!({"verdict": "green"})).await;
            self.finish("judged", receipt).await;
        }
    }

    async fn returned(&self) -> Value {
        self.step("admission").await.metadata["returned"].clone()
    }
}

fn app(db: &TestDb) -> Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        kind_registry: Some(
            Arc::new(PgWorkflows::for_fixture(db.pool.clone())) as Arc<dyn WorkflowRegistry>
        ),
        ..JobsApiState::minimal(
            Arc::new(PgJobs::new(db.pool.clone())),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

fn judgement(duty: &str, said: &str) -> Value {
    match duty {
        "belongs-here" | "record-return" => json!({"disposition": said, "reason": "judged"}),
        _ => json!({"disposition": said, "evidence": "judged"}),
    }
}

/// THE WHOLE LINE: a red repaired, a held green released, a train that
/// comes and goes, and the merge that ends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_goes_round_the_shipped_line_and_returns_loaded() {
    let line = Line::open().await;
    assert_eq!(line.standing().await, ["engineering"]);
    line.judge().await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    line.judge().await;

    line.gate(Some("clippy")).await;
    assert_eq!(line.standing().await, ["engineering", "development"]);
    line.judge().await;
    let repaired = json!({"head": "0f1e2d3c", "repair": "the lint"});
    line.finish("repair", repaired).await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);

    // Gates ask nothing on a second visit, and a green leaves Development
    // nothing to ask.
    assert_eq!(line.judge().await, Vec::<&str>::new());
    line.hold(json!("waits for its review")).await;
    line.gate(None).await;
    assert_eq!(line.judge().await, Vec::<&str>::new());
    assert_eq!(line.standing().await, ["engineering", "development"]);
    assert_eq!(line.step("repair").await.status, StepStatus::Pending);
    line.hold(json!(false)).await;
    assert_eq!(line.standing().await, ["engineering", "loading-dock"]);

    // Boarding does not take a change off the dock: a red train gives it
    // back. The merge does, and the dock's return is Engineering's.
    line.judge().await;
    line.mark(json!({"train": "a-train"})).await;
    line.mark(json!({"train": null})).await;
    assert_eq!(line.standing().await, ["engineering", "loading-dock"]);
    line.mark(json!({"train": "another", "merged": "true"}))
        .await;
    assert_eq!(line.standing().await, Vec::<String>::new());
    assert_eq!(line.returned().await, "loaded");
}

/// DEVELOPMENT'S BUNDLE DUTY JUDGES A RED BY ITS GATE EVIDENCE (review
/// 3469bed8 F1): whether the change passes only beside another one. So
/// each new verdict asks it again, for another failed check and for the
/// same one, which a new head may fail for a new reason.
#[tokio::test(flavor = "multi_thread")]
async fn each_new_red_asks_development_about_a_bundle_again() {
    let line = Line::open().await;
    line.judge().await;
    line.judge().await;
    line.gate(Some("clippy")).await;
    line.finish("consider-bundle", judgement("consider-bundle", "bundle"))
        .await;
    line.judge().await;
    for check in ["integration", "integration"] {
        let repaired = json!({"head": "0f1e2d3c", "repair": "the last failure"});
        line.finish("repair", repaired).await;
        line.judge().await;
        line.gate(Some(check)).await;
        assert_eq!(line.standing().await, ["engineering", "development"]);
        let duty = line.step("consider-bundle").await;
        assert_eq!(duty.status, StepStatus::Ready, "{:?}", duty.metadata);
        assert!(line.judge().await.contains(&"consider-bundle"));
    }
}

/// The same evidence is not judged twice. No decided route brings a change
/// back here without a gate between, so this one sends a repaired change
/// round to Development again. No gate returned it that time, so whether it
/// belongs here is a judge's again.
#[tokio::test(flavor = "multi_thread")]
async fn development_keeps_its_bundle_answer_while_no_gate_judged_again() {
    let mut again = routes();
    again
        .rules
        .iter_mut()
        .find(|rule| rule.outcome == "repaired")
        .expect("development returns repaired")
        .to = id("development");
    let line = Line::over(again).await;
    line.judge().await;
    line.judge().await;
    line.gate(Some("clippy")).await;
    let judged = line.step("consider-bundle").await;
    line.finish("consider-bundle", judgement("consider-bundle", "single"))
        .await;
    let repaired = json!({"head": "0f1e2d3c", "repair": "the lint"});
    line.finish("repair", repaired).await;
    line.finish("belongs-here", judgement("belongs-here", "here"))
        .await;
    let duty = line.step("consider-bundle").await;
    assert_ne!(duty.id, judged.id, "a second visit");
    assert_eq!(duty.status, StepStatus::Completed);
    assert_eq!(
        duty.metadata["answered_on_record"]["step_id"],
        json!(judged.id),
        "{:?}",
        duty.metadata
    );
}

/// What a first green costs a judge: Engineering's three questions, whether
/// Testing tests it, and whether the dock takes it, for a change may have
/// reached main while it stood held. Every other duty of the four frames
/// has one possible answer, which its row states, or one already given.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_green_is_judged_five_times_and_not_twenty() {
    let line = Line::open().await;
    let asked = ["belongs-here", "find-duplicate", "consider-bundle"];
    assert_eq!(line.judge().await, asked, "engineering");
    assert_eq!(line.judge().await, ["belongs-here"], "gates");
    line.gate(None).await;
    // Development had nothing to ask.
    assert_eq!(line.standing().await, ["engineering", "loading-dock"]);
    assert_eq!(line.judge().await, ["belongs-here"], "the dock");
    let admitted = line.step("record-return").await;
    assert_eq!(admitted.completed_by, Some(ActorId::automation("jobs")));
    assert_eq!(
        admitted.metadata["answered_when"],
        json!({
            "held": "steps.consider-bundle.done AND \
                     steps.consider-bundle.metadata.disposition = \"single\"",
            "judged": false,
        })
    );
    let single = line.step("consider-bundle").await;
    assert_eq!(
        single.metadata["answered_on_record"]["station"],
        json!(id("engineering")),
        "the dock takes Engineering's judgement, not what Development's row said"
    );
    line.mark(json!({"merged": "true"})).await;
    assert_eq!(line.returned().await, "loaded");
}

/// A change that must land with another one may have to become one car
/// first, so no row admits it: whether it goes on is a judge's to say.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_leaves_the_admission_to_a_judge() {
    let line = Line::open().await;
    for (duty, said) in [
        ("belongs-here", "here"),
        ("find-duplicate", "unique"),
        ("consider-bundle", "bundle"),
    ] {
        line.finish(duty, judgement(duty, said)).await;
    }
    assert_eq!(line.standing().await, ["engineering"]);
    line.finish("record-return", judgement("record-return", "return"))
        .await;
    assert_eq!(line.returned().await, "refused");
}

/// AN EARLIER ADMISSION OF A BUNDLE ADMITS IT NOWHERE ELSE (review
/// 641dc1ea F1). Engineering's judge may let one go on; at gates, at
/// Development and at the dock it is a judge's to say again.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_a_judge_admitted_is_judged_again_at_each_station() {
    let line = Line::open().await;
    let bundled = async |asked: &[&str]| {
        for duty in asked {
            let said = match *duty {
                "belongs-here" => "here",
                "find-duplicate" => "unique",
                "consider-bundle" => "bundle",
                _ => "admit",
            };
            let standing = line.standing().await;
            let step = line.step(duty).await;
            assert_eq!(
                (step.status, &step.completed_by),
                (StepStatus::Ready, &None),
                "{standing:?} asks `{duty}`: {:?}",
                step.metadata
            );
            line.finish(duty, judgement(duty, said)).await;
        }
    };
    bundled(&[
        "belongs-here",
        "find-duplicate",
        "consider-bundle",
        "record-return",
    ])
    .await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    bundled(&["belongs-here", "consider-bundle", "record-return"]).await;
    line.gate(Some("the lint")).await;
    assert_eq!(line.standing().await, ["engineering", "development"]);
    bundled(&["consider-bundle", "record-return"]).await;
    line.finish("repair", json!({"head": "0f1e2d3c", "repair": "the lint"}))
        .await;
    // Gates keep only their own word that the change belongs there.
    bundled(&["consider-bundle", "record-return"]).await;
    line.gate(None).await;
    assert_eq!(line.standing().await, ["engineering", "loading-dock"]);
    bundled(&["belongs-here", "consider-bundle", "record-return"]).await;
    line.mark(json!({"merged": "true"})).await;
    assert_eq!(line.returned().await, "loaded");
}

/// A CAR THE DOCK REFUSES DOES NOT BOARD, WHATEVER ITS JUDGE WROTE LAST
/// (review 427bbdbd F2). A duty stops it and `admit` is recorded all the
/// same: the dock's `refused` is then open and waits for the dispatcher,
/// and a train that reads the car in that moment leaves it. Admitted, it
/// boards.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_dock_refuses_does_not_board_on_a_mistaken_admit() {
    let at_the_dock = async || {
        let line = Line::open().await;
        line.judge().await;
        line.judge().await;
        line.gate(None).await;
        assert_eq!(line.standing().await, ["engineering", "loading-dock"]);
        assert!(line.waits_on_dock().await.is_some(), "its duties are open");
        line
    };
    let line = at_the_dock().await;
    line.answer("belongs-here", judgement("belongs-here", "not-here"))
        .await;
    line.answer("record-return", judgement("record-return", "admit"))
        .await;
    assert_eq!(line.step("refused").await.status, StepStatus::Ready);
    let why = line.waits_on_dock().await.expect("it waits");
    assert!(why.contains("has not admitted it"), "{why}");
    line.run_rules().await;
    assert_eq!(line.returned().await, "refused");
    assert!(line.waits_on_dock().await.is_some());

    let line = at_the_dock().await;
    line.judge().await;
    assert_eq!(line.waits_on_dock().await, None);
    line.mark(json!({"merged": "true"})).await;
    assert_eq!(line.returned().await, "loaded");
}

/// A PACKET IN FLIGHT KEEPS THE ROWS IT WAS ADMITTED UNDER. A frame that
/// stood before the rows stated an answer asks a judge all five duties, and
/// the next station, which admits it under the version live by then, does
/// not.
#[tokio::test(flavor = "multi_thread")]
async fn a_frame_admitted_before_the_rows_stated_an_answer_is_judged_as_it_was() {
    let mut earlier = workflows();
    for step in earlier.iter_mut().flat_map(|spec| &mut spec.steps) {
        if let Some(defaults) = step.metadata_defaults.as_object_mut() {
            defaults.remove("answered_when");
        }
    }
    let line = Line::under(earlier, routes()).await;
    let registry = PgWorkflows::for_fixture(line.db.pool.clone());
    let before = registry.get_active("make-a-change").await.unwrap().version;
    let mut shipped = workflows();
    shipped.push(sender());
    let stamp = stamp();
    registry
        .bootstrap_reconcile(&shipped, stamp.actor(), stamp.timestamp)
        .await
        .expect("the shipped rows supersede the earlier ones");
    let live = registry.get_active("make-a-change").await.unwrap().version;
    assert!(live > before, "v{live} over v{before}");

    let every = DUTIES.map(|(duty, _, _)| duty);
    assert_eq!(line.judge().await, every, "engineering");
    assert_eq!(line.judge().await, ["belongs-here"], "gates");
}

/// A change one of its stations does not take leaves Engineering refused:
/// stopped by Engineering's own duty, or by a child's.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_a_duty_stops_returns_refused() {
    let line = Line::open().await;
    line.finish("belongs-here", judgement("belongs-here", "not-here"))
        .await;
    line.finish("record-return", judgement("record-return", "return"))
        .await;
    assert_eq!(line.returned().await, "refused");

    let line = Line::open().await;
    line.judge().await;
    line.judge().await;
    // The packet is no longer the one that was judged, so Development asks
    // whether it is a duplicate. No row says why a duty stopped a change.
    line.mark(json!({"area": "another"})).await;
    line.gate(None).await;
    line.finish("find-duplicate", judgement("find-duplicate", "duplicate"))
        .await;
    assert_eq!(line.standing().await, ["engineering", "development"]);
    line.finish("record-return", judgement("record-return", "return"))
        .await;
    assert_eq!(line.standing().await, Vec::<String>::new());
    assert_eq!(line.returned().await, "refused");
}

/// A CHANGE THE GATES' INTAKE TURNS AWAY LEAVES THE LINE (review 5f8531e8
/// F2), on its first visit, where the same return completes the step that
/// handed it over, and on a later one, where a route sent it. It says why.
/// A gate that judged nothing still tests the change again.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_gates_intake_turns_away_ends_and_a_refused_gate_does_not() {
    let turn_away = async |line: &Line| {
        line.finish("belongs-here", judgement("belongs-here", "not-here"))
            .await;
        line.finish("record-return", judgement("record-return", "return"))
            .await;
        assert_eq!(line.standing().await, Vec::<String>::new());
        assert_eq!(line.returned().await, "refused");
    };
    let line = Line::open().await;
    line.judge().await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    turn_away(&line).await;
    assert_eq!(line.step("enter").await.status, StepStatus::Completed);
    let packet = line.repo.get_job(&line.job).await.unwrap().unwrap();
    assert_eq!(packet.metadata["return_output.reason"], "judged");

    let line = Line::open().await;
    line.judge().await;
    line.judge().await;
    line.finish("test", json!({"verdict": "refused"})).await;
    line.finish("unjudged", json!({"reason": "disk floor"}))
        .await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    assert_eq!(line.step("test").await.status, StepStatus::Ready);

    line.gate(Some("clippy")).await;
    line.judge().await;
    // The packet has changed, so the answers of the first visit do not carry.
    line.mark(json!({"area": "another"})).await;
    line.finish("repair", json!({"head": "0f1e2d3c", "repair": "the lint"}))
        .await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    turn_away(&line).await;
}

/// WHAT A STATION ON THE DEFAULT PROTOCOL TURNS AWAY LEAVES THE LINE
/// (review dbd45158 F1), whichever of the five it is and whichever way it
/// says so; a route alone would leave Engineering's frame open for good.
/// What one keeps stays. No shipped route sends a change to any of them, so
/// here a green goes there.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_a_default_station_turns_away_ends_refused() {
    for (at, outcome, stopped_by) in [
        ("checks", "not-here", "belongs-here"),
        ("architecture", "duplicate", "find-duplicate"),
        ("forge", "missing", "check-priority-and-tags"),
        ("mirror-publish-review", "returned", "record-return"),
        ("probe-shed", "not-here", "belongs-here"),
        ("checks", "admitted", ""),
    ] {
        let mut sent = routes();
        sent.rules
            .iter_mut()
            .find(|rule| rule.from == id("gates") && rule.outcome == "green")
            .expect("gates return green")
            .to = id(at);
        let mut default = protocol("default-station-admission");
        if outcome == "missing" {
            // Tags are measured on a backlog item only. This packet is not
            // one, so its judge has to be free to answer.
            let row = default.metadata.as_object_mut().unwrap();
            row.remove("required_admission_tag_kinds").unwrap();
        }
        let mut live = workflows();
        live.retain(|row| row.kind != default.kind);
        live.push(default);
        let line = Line::under(live, sent).await;
        let mut older = line.repo.get_job(&line.job).await.unwrap().unwrap();
        older.id = JobId::new();
        older.opened_at = older.opened_at.map(|at| at - chrono::Duration::seconds(1));
        line.repo.create_job(&older).await.unwrap();

        line.judge().await;
        line.judge().await;
        line.gate(None).await;
        assert_eq!(line.standing().await, ["engineering", at]);
        for (duty, passes, _) in DUTIES {
            if line.step(duty).await.status != StepStatus::Ready {
                continue;
            }
            let said = match duty {
                "record-return" if !stopped_by.is_empty() => "return",
                duty if duty == stopped_by => outcome,
                _ => passes,
            };
            let mut answer = judgement(duty, said);
            if said == "duplicate" {
                answer["duplicate_of"] = json!(older.id);
            }
            line.finish(duty, answer).await;
        }
        if outcome == "admitted" {
            assert_eq!(line.standing().await, ["engineering", "development"]);
            continue;
        }
        let standing = line.standing().await;
        assert_eq!(standing, Vec::<String>::new(), "{at} {outcome}");
        assert_eq!(line.returned().await, "refused", "{at} {outcome}");
    }
}

/// Development opens a step on a red and an outcome on a green. A change it
/// was sent with neither is returned, not kept where nothing would open.
#[tokio::test(flavor = "multi_thread")]
async fn development_returns_a_change_no_gate_judged() {
    let mut astray = routes();
    let lost = astray
        .rules
        .iter_mut()
        .find(|rule| rule.outcome == "lost")
        .expect("gates return lost");
    lost.to = id("development");
    let line = Line::over(astray).await;
    line.judge().await;
    line.judge().await;
    line.finish("test", json!({"verdict": "lost"})).await;
    line.finish("unjudged", json!({"reason": "the node went away"}))
        .await;
    line.judge().await;
    assert_eq!(line.standing().await, Vec::<String>::new());
    assert_eq!(line.returned().await, "refused");
}
