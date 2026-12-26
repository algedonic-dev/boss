//! The line a change goes round, on the rows AS SHIPPED (backlog 4d416279
//! slice (b2), design ac03ddee, revised by design d3870570): Engineering,
//! development and the loading dock each admit with a protocol of their
//! own beside the gates' `test-a-change`.
//!
//! `station_hand_off_pg` proves the engine on a miniature of this line.
//! This file publishes the bundle as the platform seed does, adds the
//! routes the decision of 2026-12-17 describes, and sends one packet
//! round through the real jobs router. THE ROUTES HERE ARE THE TEST'S:
//! none is shipped, and `nothing_shipped_hands_a_packet_to_the_line`
//! holds that the rows alone admit nothing.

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
/// answer serves.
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
#[test]
fn the_line_asks_the_defaults_duties_once() {
    let default = load_workflows(
        boss_testing::repo_root()
            .join("infra/platform/station-protocols/default-station-admission.toml"),
    )
    .expect("the staged default parses")
    .remove(0);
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
            let declared = &step.metadata_defaults["answered_on_record"];
            assert_eq!(step.title, title, "{kind}");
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

/// INERT ON LANDING: the one hand-off step any shipped protocol holds is
/// Engineering's own, so no packet reaches Engineering's frame, and none
/// of its children without it.
#[test]
fn nothing_shipped_hands_a_packet_to_the_line() {
    let handing: Vec<(String, String)> = workflows()
        .into_iter()
        .flat_map(|spec| {
            let kind = spec.kind.clone();
            spec.steps
                .into_iter()
                .filter(|step| step.kind == AT_STATION)
                .map(move |step| (kind.clone(), step.title))
        })
        .collect();
    assert_eq!(handing, [("make-a-change".into(), "enter".into())]);
}

/// The routes as decided on 4d416279 (2026-12-17). Admission's outcomes are
/// not decided there; the validator asks for a destination, and a new
/// change is tested first.
fn routes() -> StationRouteSet {
    let (gates, development, dock) = (id("gates"), id("development"), id("loading-dock"));
    let admission = id("admission");
    let mut rules = vec![
        json!({"from": gates, "outcome": "green", "to": development}),
        json!({"from": gates, "outcome": "red", "to": development}),
        json!({"from": gates, "outcome": "refused", "to": gates}),
        json!({"from": gates, "outcome": "lost", "to": gates}),
        json!({"from": development, "outcome": "repaired", "to": gates}),
        json!({"from": development, "outcome": "cleared", "to": dock}),
        json!({"from": development, "outcome": "refused", "to": "return", "as": "refused"}),
        json!({"from": dock, "outcome": "boarded", "to": "return", "as": "loaded"}),
        json!({"from": dock, "outcome": "refused", "to": "return", "as": "refused"}),
    ];
    for outcome in ["car-formed", "joined", "data-only", "refused"] {
        rules.push(json!({"from": admission, "outcome": outcome, "to": gates}));
    }
    serde_json::from_value(json!({"parent": id("engineering"), "version": 1, "rules": rules}))
        .unwrap()
}

/// What the next slice publishes has somewhere to go: every outcome of
/// every child routes to one destination the rows accept.
#[test]
fn the_decided_routes_are_accepted_over_the_shipped_rows() {
    assert_eq!(routes().validate(&stations(), &workflows()), Ok(()));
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
        let db = TestDb::new().await;
        let stamp = stamp();
        let registry = PgWorkflows::for_fixture(db.pool.clone());
        let mut protocols = workflows();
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
        rows.publish_routing(&routes.parent, 1, staged, &stamp)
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
        let step = self.step(title).await;
        assert_eq!(step.status, StepStatus::Ready, "`{title}`");
        self.send("PATCH", &format!("/steps/{}/metadata", step.id), fields)
            .await;
        let done = json!({"status": "completed"});
        self.send("PUT", &format!("/steps/{}", step.id), done).await;
        self.run_rules().await;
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
    assert_eq!(line.judge().await.len(), DUTIES.len());
    assert_eq!(line.standing().await, ["engineering", "gates"]);
    line.judge().await;

    line.gate(Some("clippy")).await;
    assert_eq!(line.standing().await, ["engineering", "development"]);
    line.judge().await;
    let repaired = json!({"head": "0f1e2d3c", "repair": "the lint"});
    line.finish("repair", repaired).await;
    assert_eq!(line.standing().await, ["engineering", "gates"]);

    // Gates ask nothing on a second visit, and Development only what the
    // new verdict may have changed.
    assert_eq!(line.judge().await, Vec::<&str>::new());
    line.hold(json!("waits for its review")).await;
    line.gate(None).await;
    assert_eq!(line.judge().await, ["consider-bundle"]);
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
    line.finish("belongs-here", judgement("belongs-here", "here"))
        .await;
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
/// back here without a gate between, so this one sends a cleared change
/// round to Development again.
#[tokio::test(flavor = "multi_thread")]
async fn development_keeps_its_bundle_answer_while_no_gate_judged_again() {
    let mut again = routes();
    again
        .rules
        .iter_mut()
        .find(|rule| rule.outcome == "cleared")
        .expect("development returns cleared")
        .to = id("development");
    let line = Line::over(again).await;
    line.judge().await;
    line.judge().await;
    line.gate(None).await;
    line.finish("belongs-here", judgement("belongs-here", "here"))
        .await;
    let judged = line.step("consider-bundle").await;
    line.finish("consider-bundle", judgement("consider-bundle", "single"))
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

/// What a first green costs: Engineering asks a judge all five duties, and
/// each child only the two that are about itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_green_is_judged_eleven_times_and_not_twenty() {
    let line = Line::open().await;
    let own = ["belongs-here", "consider-bundle"];
    assert_eq!(line.judge().await.len(), 5);
    assert_eq!(line.judge().await, own, "gates");
    line.gate(None).await;
    assert_eq!(line.judge().await, own, "development");
    assert_eq!(line.judge().await, own, "loading-dock");
    line.mark(json!({"merged": "true"})).await;
    assert_eq!(line.returned().await, "loaded");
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
    line.gate(None).await;
    line.finish("belongs-here", judgement("belongs-here", "not-here"))
        .await;
    assert_eq!(line.standing().await, ["engineering", "development"]);
    line.finish("record-return", judgement("record-return", "return"))
        .await;
    assert_eq!(line.standing().await, Vec::<String>::new());
    assert_eq!(line.returned().await, "refused");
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
