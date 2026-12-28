//! THE HAND-OFF STEP (backlog 074cb7c8, design ac03ddee, approved by
//! David 2026-12-05): a protocol step names only a station, the station
//! handles the packet with its own declared protocol, and the parent
//! resumes on the outcome the station returns.
//!
//! Every test drives Postgres through the real jobs router: the admit
//! door, the step door, the readiness pass and the frame's return.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use boss_calendar_client::{CalendarClient, CalendarClientError};
use boss_core::actor::ActorId;
use boss_core::calendar::{
    BusinessCalendar, Reservation, ReservationId, ReservationRequest, TimeWindow,
};
use boss_core::event::Event;
use boss_core::job::{
    Job, JobId, JobStatus, Priority, Step, StepField, StepId, StepStatus, Subject,
};
use boss_core::port::EventBus;
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::events::{STATION_FRAME_POPPED, STATION_FRAME_PUSHED, STEP_COMPLETED};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::port::{JobsError, JudgedOn, StepVersion};
use boss_jobs::registry::{
    PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, WorkflowStatus,
    materialize_steps,
};
use boss_jobs::station_frames::{AT_STATION, StationFrame, replay};
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::station_routes::StationRouteSet;
use boss_jobs::stations::{StationMode, StationTrustBoundary};
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::{JobsRepository, PgJobs, PgStations, StationKind, StationRegistry, StationSpec};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::Utc;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The station that declares a protocol.
const STATION: &str = "hand-off-intake-id";
/// A station that declares none.
const BARE: &str = "hand-off-bare-id";
/// A station marked as a trust boundary.
const GUARDED: &str = "hand-off-guarded-id";
const PARENT: &str = "hand-off-parent";
/// The role the frame's `finish` step is for, and the test caller holds:
/// it puts that step in the caller's role queue (`/api/jobs/assignments`)
/// once it is ready (backlog e922df39).
const ROLE: &str = "ceo";

/// The station's protocol: inspect, then one of two terminals.
fn station_protocol() -> WorkflowSpec {
    owned_protocol("hand-off-intake", STATION)
}

/// The same protocol, owned by `owner` (a station declares only a
/// protocol it owns).
fn owned_protocol(kind: &str, owner: &str) -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        kind,
        "Hand-off intake",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "inspect".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "finish".into(),
                kind: "task".into(),
                ready_when: "steps.inspect.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                authority_role: Some(ROLE.into()),
                ..Default::default()
            },
            StepSpec {
                title: "refuse".into(),
                kind: "task".into(),
                ready_when: "steps.inspect.done".into(),
                terminal: Some(Terminal {
                    outcome: "refused".into(),
                }),
                ..Default::default()
            },
        ],
    );
    spec.metadata = json!({
        "owner": owner,
        "returns": {
            "version": 1,
            "outcomes": [{"outcome": "done"}, {"outcome": "refused"}]
        }
    });
    spec
}

/// The sender's protocol: it names only the station, and branches on what
/// the station returns.
fn parent_protocol(station: &str) -> WorkflowSpec {
    let mut spec = WorkflowSpec::platform_seed(
        PARENT,
        "Hand-off parent",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "start".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "admission".into(),
                kind: AT_STATION.into(),
                ready_when: "steps.start.done".into(),
                metadata_defaults: json!({ "station": station }),
                ..Default::default()
            },
            StepSpec {
                title: "accepted".into(),
                kind: "task".into(),
                ready_when: "steps.admission.done AND steps.admission.metadata.returned = \"done\""
                    .into(),
                terminal: Some(Terminal {
                    outcome: "accepted".into(),
                }),
                ..Default::default()
            },
            StepSpec {
                title: "turned-away".into(),
                kind: "task".into(),
                // Every other outcome lands here: `returned` is free text,
                // and the publish lint wants a fork over it to cover all.
                ready_when:
                    "steps.admission.done AND NOT (steps.admission.metadata.returned = \"done\")"
                        .into(),
                terminal: Some(Terminal {
                    outcome: "turned-away".into(),
                }),
                ..Default::default()
            },
        ],
    );
    spec.metadata = json!({ "owner": STATION });
    spec
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Human("emp-cto".into()))
}

async fn publish_station(db: &TestDb, id: &str, admits_with: Option<&str>, guarded: bool) {
    let stamp = stamp();
    let stations = PgStations::new(db.pool.clone());
    let spec = StationSpec {
        id: Some(id.into()),
        admits_with: admits_with.map(str::to_owned),
        mode: Some(StationMode::Standing),
        trust_boundary: guarded.then_some(StationTrustBoundary::Policy),
        ..StationSpec::draft(
            format!("{id}-name"),
            "Hand-off station",
            StationKind::Group,
            StationPredicate {
                kind: Some(PARENT.into()),
                ..Default::default()
            },
            stamp.timestamp,
        )
    };
    stations
        .create_draft(spec.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    stations
        .publish(&spec.name, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
}

/// The station protocol and the three stations, published, and the
/// parent protocol naming `station`. Returns the parent protocol as
/// published.
async fn world(db: &TestDb, station: &str) -> WorkflowSpec {
    let stamp = stamp();
    // The publish lint, asserted: a bootstrap skips an unviable row.
    for spec in [station_protocol(), parent_protocol(station)] {
        let errors = boss_jobs::workflow_lint::validate_workflow(&spec, &StepRegistry::v1());
        assert!(errors.is_empty(), "{}: {errors:?}", spec.kind);
    }
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    workflows
        .bootstrap_reconcile(
            &[
                station_protocol(),
                owned_protocol("hand-off-guarded-intake", GUARDED),
                parent_protocol(station),
            ],
            stamp.actor(),
            stamp.timestamp,
        )
        .await
        .unwrap();
    publish_station(db, STATION, Some(&station_protocol().kind), false).await;
    publish_station(db, BARE, None, false).await;
    publish_station(db, GUARDED, Some("hand-off-guarded-intake"), true).await;
    workflows.get_active(PARENT).await.unwrap()
}

/// A packet on the parent protocol, its steps materialized as admission
/// does.
async fn packet(repo: &PgJobs, protocol: &WorkflowSpec) -> JobId {
    let mut job = Job::new(
        PARENT,
        Subject::new("custom", "hand-off"),
        "Hand-off",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.workflow_version = protocol.version;
    repo.create_job(&job).await.unwrap();
    for step in materialize_steps(protocol, &job.subject, job.id, &job.metadata, StepId::new) {
        repo.add_step(&step).await.unwrap();
    }
    job.id
}

async fn slug(repo: &PgJobs, job: JobId, slug: &str) -> Step {
    repo.list_steps(&job)
        .await
        .unwrap()
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some(slug))
        .unwrap_or_else(|| panic!("no step `{slug}`"))
}

/// The newest step with `slug` (a frame's step, admitted after the
/// parent's own step of the same slug, if any).
async fn frame_step(repo: &PgJobs, job: JobId, slug: &str) -> Step {
    repo.list_steps(&job)
        .await
        .unwrap()
        .into_iter()
        .filter(|step| step.spec_slug.as_deref() == Some(slug))
        .max_by_key(|step| step.sort_order)
        .unwrap_or_else(|| panic!("no step `{slug}`"))
}

fn ceo() -> String {
    serde_json::to_string(&User {
        id: "emp-cto".into(),
        role: ROLE.into(),
        access_tier: AccessTier::Operator,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    })
    .unwrap()
}

fn app(db: &TestDb) -> Router {
    app_with_calendar(db, None)
}

/// The jobs router, with `calendar` as its calendar service.
fn app_with_calendar(db: &TestDb, calendar: Option<Arc<dyn CalendarClient>>) -> Router {
    let jobs = Arc::new(PgJobs::new(db.pool.clone()));
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("ceo", Action::Create, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::job(), Scope::All)
            .allow("ceo", Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        step_registry: Arc::new(StepRegistry::v1()),
        calendar,
        kind_registry: Some(
            Arc::new(PgWorkflows::for_fixture(db.pool.clone())) as Arc<dyn WorkflowRegistry>
        ),
        ..JobsApiState::minimal(
            jobs,
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

async fn send(app: &Router, method: &str, uri: String, body: Value) -> (u16, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", ceo())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

async fn complete(app: &Router, job: JobId, step: StepId) -> (u16, Value) {
    send(
        app,
        "PUT",
        format!("/api/jobs/{job}/steps/{step}"),
        json!({"status": "completed"}),
    )
    .await
}

async fn admit(app: &Router, job: JobId, step: StepId) -> (u16, Value) {
    send(
        app,
        "POST",
        format!("/api/jobs/{job}/steps/{step}/admit"),
        json!({}),
    )
    .await
}

fn ok(answer: &(u16, Value)) {
    assert!((200..300).contains(&answer.0), "{answer:?}");
}

/// The frame events for `job`, in record order, replayed.
async fn stack(db: &TestDb, job: JobId) -> Vec<StationFrame> {
    let rows: Vec<(uuid::Uuid, chrono::DateTime<Utc>, String, Value)> = sqlx::query_as(
        "SELECT event_id, timestamp, kind, payload FROM event_outbox
         WHERE payload->>'job_id' = $1 AND kind IN ($2, $3) ORDER BY id",
    )
    .bind(job.to_string())
    .bind(STATION_FRAME_PUSHED)
    .bind(STATION_FRAME_POPPED)
    .fetch_all(&db.pool)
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
    replay(job, &events).unwrap()
}

/// Start the packet and hand it to its station; answers the admit reply.
async fn handed(app: &Router, repo: &PgJobs, job: JobId) -> (u16, Value) {
    ok(&complete(app, job, slug(repo, job, "start").await.id).await);
    let admission = slug(repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Ready, "{admission:?}");
    admit(app, job, admission.id).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_packet_handed_to_a_station_runs_its_protocol_and_resumes_on_the_outcome() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;

    let answer = handed(&app, &repo, job).await;
    ok(&answer);
    let admission = slug(&repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Active);
    assert_eq!(answer.1["admitted"]["station"], json!(STATION));
    assert_eq!(
        admission.metadata["frame_id"],
        json!(stack(&db, job).await[0].id.to_string())
    );

    ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);
    ok(&complete(&app, job, frame_step(&repo, job, "finish").await.id).await);

    let admission = slug(&repo, job, "admission").await;
    assert_eq!(
        admission.status,
        StepStatus::Completed,
        "the return resumes the parent"
    );
    assert_eq!(admission.metadata["returned"], json!("done"));
    assert_eq!(slug(&repo, job, "accepted").await.status, StepStatus::Ready);
    assert_ne!(
        slug(&repo, job, "turned-away").await.status,
        StepStatus::Ready
    );
    let frames = stack(&db, job).await;
    assert_eq!(frames.len(), 1);
    assert_eq!(
        frames[0].returned.as_ref().unwrap().returned.outcome,
        "done"
    );
}

/// THE FRAME'S OWN READINESS (backlog e922df39, the landed review of
/// d12a3b84): completing a frame step through the step door readies the
/// frame steps that wait on it, judged by the frame's pinned protocol over
/// its admitted step ids, and the role queue then offers the ready one.
/// The step door's readiness pass read only the packet's own protocol,
/// where a frame step pairs with nothing, so `finish` stayed pending; the
/// tests above never saw it because they complete `finish` from pending.
#[tokio::test(flavor = "multi_thread")]
async fn completing_a_frame_step_readies_the_frame_steps_that_wait_on_it() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, job).await);

    let finish = frame_step(&repo, job, "finish").await;
    assert_eq!(
        finish.status,
        StepStatus::Pending,
        "inspect is not done yet"
    );
    let queue = format!("/api/jobs/assignments?roles={ROLE}");
    let (status, before) = send(&app, "GET", queue.clone(), json!({})).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["data"], json!([]), "a pending step is no ready work");

    ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);

    for slug in ["finish", "refuse"] {
        assert_eq!(
            frame_step(&repo, job, slug).await.status,
            StepStatus::Ready,
            "`{slug}` waits on the frame's own inspect, now done"
        );
    }
    let (status, after) = send(&app, "GET", queue, json!({})).await;
    assert_eq!(status, 200, "{after}");
    let offered: Vec<&str> = after["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["step"]["id"].as_str())
        .collect();
    assert_eq!(offered, [finish.id.to_string().as_str()], "{after}");
    assert!(stack(&db, job).await[0].returned.is_none(), "still open");

    // Finished from READY, the frame returns exactly as before.
    ok(&complete(&app, job, finish.id).await);
    assert_eq!(
        slug(&repo, job, "admission").await.metadata["returned"],
        json!("done")
    );
    assert_eq!(slug(&repo, job, "accepted").await.status, StepStatus::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_return_takes_the_other_branch() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, job).await);

    ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);
    ok(&complete(&app, job, frame_step(&repo, job, "refuse").await.id).await);

    assert_eq!(
        slug(&repo, job, "admission").await.metadata["returned"],
        json!("refused")
    );
    assert_eq!(
        slug(&repo, job, "turned-away").await.status,
        StepStatus::Ready
    );
    assert_ne!(slug(&repo, job, "accepted").await.status, StepStatus::Ready);
}

#[tokio::test(flavor = "multi_thread")]
async fn handing_off_twice_is_one_admission() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    let first = handed(&app, &repo, job).await;
    ok(&first);
    let steps = repo.list_steps(&job).await.unwrap().len();

    let admission = slug(&repo, job, "admission").await;
    let (first_again, second_again) = tokio::join!(
        admit(&app, job, admission.id),
        admit(&app, job, admission.id)
    );
    ok(&first_again);
    ok(&second_again);
    assert_eq!(first_again.1, first.1);
    assert_eq!(second_again.1, first.1);
    assert_eq!(repo.list_steps(&job).await.unwrap().len(), steps);
    assert_eq!(stack(&db, job).await.len(), 1);
}

/// Every fact staged for `job`, frame and step events alike.
async fn outbox_count(db: &TestDb, job: JobId) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE payload->>'job_id' = $1")
        .bind(job.to_string())
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// A RETRY AFTER THE RETURN (backlog 7546237f, the landed review of
/// d12a3b84): the return completes the hand-off step, so a caller retrying
/// its admission after a fast return found the step completed and got a
/// 409, which the dispatcher reads as a refusal the door never recorded.
/// The same admission replays its original receipt in that window too, and
/// stages nothing; a completed hand-off naming no frame of its own still
/// refuses.
#[tokio::test(flavor = "multi_thread")]
async fn handing_off_again_after_the_return_replays_the_one_admission() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    let first = handed(&app, &repo, job).await;
    ok(&first);
    ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);
    ok(&complete(&app, job, frame_step(&repo, job, "finish").await.id).await);
    let admission = slug(&repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Completed, "{admission:?}");
    let steps = repo.list_steps(&job).await.unwrap();
    let staged = outbox_count(&db, job).await;

    let again = admit(&app, job, admission.id).await;
    ok(&again);
    assert_eq!(again.1, first.1, "the original admission receipt");
    assert_eq!(repo.list_steps(&job).await.unwrap(), steps, "no step moved");
    assert_eq!(outbox_count(&db, job).await, staged, "no fact staged");
    let frames = stack(&db, job).await;
    assert_eq!(frames.len(), 1, "no second frame");
    assert!(frames[0].returned.is_some(), "the frame stays returned");

    // A completed hand-off whose frame is not its own push is no retry.
    sqlx::query("UPDATE steps SET metadata = metadata - 'frame_id' WHERE id = $1")
        .bind(*admission.id.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();
    let foreign = admit(&app, job, admission.id).await;
    assert_eq!(foreign.0, 409, "{foreign:?}");
    assert_eq!(
        outbox_count(&db, job).await,
        staged,
        "a refusal stages nothing"
    );
}

/// THIS ITEM'S FINISH LINE: one packet is routed to the station, the
/// station republishes its protocol, a second packet is routed; each is
/// handled by the version current at its admission, no sender row was
/// edited, and the log rebuilds both stacks.
#[tokio::test(flavor = "multi_thread")]
async fn a_republished_station_protocol_handles_only_new_arrivals() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    let stamp = stamp();

    let first = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, first).await);

    let mut next = station_protocol();
    next.steps[0].title_template = "Inspect from version two".into();
    workflows
        .create_draft(next.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    workflows
        .publish(&next.kind, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    let second = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, second).await);

    let (one, two) = (stack(&db, first).await, stack(&db, second).await);
    assert_eq!(one[0].admitted.workflow_version, 1);
    assert_eq!(two[0].admitted.workflow_version, 2);
    assert_ne!(
        frame_step(&repo, first, "inspect").await.title,
        "Inspect from version two"
    );
    assert_eq!(
        frame_step(&repo, second, "inspect").await.title,
        "Inspect from version two"
    );
    assert_eq!(
        workflows.get_active(PARENT).await.unwrap().version,
        protocol.version,
        "no sender row was edited"
    );

    // Each finishes on its own version, and the log rebuilds both stacks.
    for job in [first, second] {
        ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);
        ok(&complete(&app, job, frame_step(&repo, job, "finish").await.id).await);
        let frames = stack(&db, job).await;
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].returned.as_ref().unwrap().returned.outcome,
            "done"
        );
        assert_eq!(
            slug(&repo, job, "admission").await.metadata["returned"],
            json!("done")
        );
    }
}

/// A station that cannot take the packet is a recorded refusal: the step
/// stays ready with the reason, nothing is admitted, and asking again
/// records nothing new.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_with_no_protocol_or_a_trust_boundary_refuses_and_records_why() {
    for (station, said) in [
        (BARE, "declares no admits_with"),
        (GUARDED, "trust boundary"),
    ] {
        let db = TestDb::new().await;
        let repo = PgJobs::new(db.pool.clone());
        let protocol = world(&db, station).await;
        let app = app(&db);
        let job = packet(&repo, &protocol).await;

        let (status, body) = handed(&app, &repo, job).await;
        assert_eq!(status, 409, "{body}");
        assert!(body["refused"].as_str().unwrap().contains(said), "{body}");
        let admission = slug(&repo, job, "admission").await;
        assert_eq!(admission.status, StepStatus::Ready);
        assert!(
            admission.metadata["admission_refused"]["why"]
                .as_str()
                .unwrap()
                .contains(said)
        );
        assert!(stack(&db, job).await.is_empty(), "nothing admitted");
        let steps = repo.list_steps(&job).await.unwrap().len();

        let again = admit(&app, job, admission.id).await;
        assert_eq!(again.0, 409);
        assert_eq!(
            slug(&repo, job, "admission").await.metadata,
            admission.metadata,
            "the same reason is not written twice"
        );
        assert_eq!(repo.list_steps(&job).await.unwrap().len(), steps);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_station_admits_on_the_published_default() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, BARE).await;
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    let stamp = stamp();
    let mut default = station_protocol();
    default.kind = "default-station-admission".into();
    default.metadata.as_object_mut().unwrap().remove("owner");
    workflows
        .create_draft(default.clone(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();

    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    let (status, body) = handed(&app, &repo, job).await;
    assert_eq!(status, 409, "{body}");
    assert!(stack(&db, job).await.is_empty(), "draft admits nothing");

    workflows
        .publish(&default.kind, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let admission = slug(&repo, job, "admission").await;
    let (status, body) = admit(&app, job, admission.id).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["admitted"]["station"], BARE);
    assert_eq!(body["admitted"]["workflow_kind"], default.kind);
    let frames = stack(&db, job).await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].admitted.workflow_version, 1);
    assert_eq!(frames[0].admitted.step_ids.len(), default.steps.len());
    let active = slug(&repo, job, "admission").await;
    assert_eq!(active.status, StepStatus::Active);
    assert!(active.metadata.get("admission_refused").is_none());
    assert_eq!(admit(&app, job, admission.id).await, (status, body));
    assert_eq!(stack(&db, job).await, frames);
}

/// Backlog 6f709551 F3: a station that is not standing takes no default
/// frame. A packet handed to one stays where it is with the reason on its
/// step, as before the default was live, and the reason is not that none
/// is.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_that_is_not_standing_takes_no_frame_of_the_live_default() {
    for mode in [Some(StationMode::AdHoc), None] {
        let db = TestDb::new().await;
        let repo = PgJobs::new(db.pool.clone());
        let protocol = world(&db, BARE).await;
        let mut default = station_protocol();
        default.kind = "default-station-admission".into();
        let stamp = stamp();
        PgWorkflows::for_fixture(db.pool.clone())
            .bootstrap_reconcile(&[default], stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
        // An old row: no door publishes one with an id and no mode now.
        sqlx::query("UPDATE stations SET mode = $1 WHERE id = $2 AND status = 'active'")
            .bind(mode.map(|mode| mode.as_str()))
            .bind(BARE)
            .execute(&db.pool)
            .await
            .unwrap();

        let app = app(&db);
        let job = packet(&repo, &protocol).await;
        let steps = repo.list_steps(&job).await.unwrap().len();
        let (status, body) = handed(&app, &repo, job).await;
        assert_eq!(status, 409, "{mode:?}: {body}");
        assert!(stack(&db, job).await.is_empty(), "{mode:?}");
        assert_eq!(repo.list_steps(&job).await.unwrap().len(), steps);
        let admission = slug(&repo, job, "admission").await;
        assert_eq!(admission.status, StepStatus::Ready);
        let why = admission.metadata["admission_refused"]["why"]
            .as_str()
            .unwrap();
        assert!(
            why.contains("declares no admits_with") && why.contains("not a standing station"),
            "{mode:?}: {why}"
        );
    }
}

/// The staged default protocol, published, and a backlog item's protocol
/// that hands its packet to the station declaring none.
async fn default_world(db: &TestDb) -> (WorkflowSpec, WorkflowSpec) {
    world(db, BARE).await;
    let default = boss_jobs::seed_loader::load_workflows(
        boss_testing::repo_root()
            .join("infra/platform/station-protocols/default-station-admission.toml"),
    )
    .unwrap()
    .remove(0);
    let mut item = parent_protocol(BARE);
    item.kind = "backlog-item".into();
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    let stamp = stamp();
    workflows
        .bootstrap_reconcile(
            &[default.clone(), item.clone()],
            stamp.actor(),
            stamp.timestamp,
        )
        .await
        .unwrap();
    let item = workflows.get_active(&item.kind).await.unwrap();
    (default, item)
}

/// An open backlog item on `item`, its steps materialized.
async fn backlog_item(repo: &PgJobs, item: &WorkflowSpec, metadata: Value) -> JobId {
    backlog_item_with_opened_at(repo, item, metadata, None).await
}

async fn backlog_item_with_opened_at(
    repo: &PgJobs,
    item: &WorkflowSpec,
    metadata: Value,
    opened_at: Option<chrono::DateTime<Utc>>,
) -> JobId {
    let mut job = Job::new(
        &item.kind,
        Subject::new("custom", "hand-off"),
        "Hand-off",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.opened_at = opened_at;
    job.workflow_version = item.version;
    job.metadata = metadata;
    repo.create_job(&job).await.unwrap();
    for step in materialize_steps(item, &job.subject, job.id, &job.metadata, StepId::new) {
        repo.add_step(&step).await.unwrap();
    }
    job.id
}

/// Merge `answer` onto the packet's step `title` through the metadata
/// door, then ask the status door to complete it.
async fn answered(
    app: &Router,
    repo: &PgJobs,
    job: JobId,
    title: &str,
    answer: Value,
) -> (u16, Value) {
    let id = slug(repo, job, title).await.id;
    let uri = format!("/api/jobs/{job}/steps/{id}/metadata");
    ok(&send(app, "PATCH", uri, answer).await);
    complete(app, job, id).await
}

/// The staged default itself, through the real doors (631e65d8, 187ab077
/// D4 duty 3): a backlog item handed to a station that declares nothing
/// carries, on its frame's tag duty, which tag kinds it lacks. The finding
/// is in the step's own created event, so a rebuild holds it, it outlasts
/// the duty's completion, and the executor records its disposition from the finding.
#[tokio::test(flavor = "multi_thread")]
async fn the_default_frame_records_which_tag_kinds_its_packet_lacks() {
    const DUTY: &str = "check-priority-and-tags";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (default, item) = default_world(&db).await;
    let job = backlog_item(&repo, &item, json!({ "area": "jobs" })).await;
    let app = app(&db);
    ok(&handed(&app, &repo, job).await);
    let frames = stack(&db, job).await;
    assert_eq!(frames[0].admitted.workflow_kind, default.kind);

    let finding = |step: &Step| step.metadata["measured_at_admission"].clone();
    let duty = slug(&repo, job, DUTY).await;
    let recorded = finding(&duty);
    assert_eq!(duty.metadata["at"], BARE);
    // The number, as every read serves it (design 67f17da0 D5).
    assert_eq!(recorded["priority"], 200);
    assert_eq!(recorded["tag_kinds"]["read"], "judged");
    assert_eq!(
        recorded["tag_kinds"]["absent"],
        json!(["defect-class", "trust-area", "size", "source-lane"])
    );
    assert_eq!(
        recorded["tag_requirements"]["blocking"],
        json!(["source-lane"])
    );
    assert_eq!(duty.status, StepStatus::Pending);
    assert!(duty.metadata.get("disposition").is_none());
    let created: Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox
         WHERE kind = 'jobs.step.created' AND payload->>'id' = $1",
    )
    .bind(duty.id.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(created["metadata"]["measured_at_admission"], recorded);
    assert_eq!(created["metadata"]["at"], BARE);

    for (step, metadata) in [
        (
            "belongs-here",
            json!({"disposition": "here", "reason": "ours"}),
        ),
        (
            "find-duplicate",
            json!({"disposition": "unique", "evidence": "read"}),
        ),
        (
            DUTY,
            json!({"disposition": "missing", "evidence": "source-lane is required"}),
        ),
    ] {
        let id = slug(&repo, job, step).await.id;
        let uri = format!("/api/jobs/{job}/steps/{id}/metadata");
        ok(&send(&app, "PATCH", uri, metadata).await);
        ok(&complete(&app, job, id).await);
    }
    let duty = slug(&repo, job, DUTY).await;
    assert_eq!(duty.status, StepStatus::Completed);
    assert_eq!(duty.metadata["disposition"], "missing");
    assert_eq!(finding(&duty), recorded);
    assert_eq!(
        slug(&repo, job, "consider-bundle").await.status,
        StepStatus::Skipped
    );
    assert_eq!(
        slug(&repo, job, "record-return").await.status,
        StepStatus::Ready
    );
    let back = json!({"disposition": "return", "reason": "source-lane is required"});
    ok(&answered(&app, &repo, job, "record-return", back).await);
    let terminal = slug(&repo, job, "return-missing").await;
    assert_eq!(terminal.status, StepStatus::Ready);
    ok(&complete(&app, job, terminal.id).await);
    let returned = stack(&db, job).await.remove(0);
    assert_eq!(returned.returned.unwrap().returned.outcome, "missing");
    assert_eq!(
        slug(&repo, job, "admission").await.metadata["returned"],
        "missing"
    );
}

/// THE STATUS DOOR HOLDS THE TAG DUTY TO ITS FINDING (backlog 4c552c3d).
/// An answer that contradicts what the station measured is refused, and so
/// is a skip: the step stands as it stood.
#[tokio::test(flavor = "multi_thread")]
async fn the_tag_duty_is_refused_an_answer_its_finding_contradicts() {
    const DUTY: &str = "check-priority-and-tags";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    for (metadata, wrong, right) in [
        (json!({ "area": "jobs" }), "present", "missing"),
        (
            json!({ "area": "jobs", "input_channel": "design-resolution" }),
            "missing",
            "present",
        ),
    ] {
        let job = backlog_item(&repo, &item, metadata).await;
        ok(&handed(&app, &repo, job).await);
        let here = json!({"disposition": "here", "reason": "ours"});
        ok(&answered(&app, &repo, job, "belongs-here", here).await);
        let unique = json!({"disposition": "unique", "evidence": "read"});
        ok(&answered(&app, &repo, job, "find-duplicate", unique).await);

        let answer = json!({"disposition": wrong, "evidence": "judged"});
        let (status, body) = answered(&app, &repo, job, DUTY, answer).await;
        assert_eq!(status, 409, "{body}");
        assert!(
            body.to_string()
                .contains(&format!("requires disposition `{right}`")),
            "{body}"
        );
        let refused = slug(&repo, job, DUTY).await;
        assert_eq!(refused.status, StepStatus::Ready);
        assert!(refused.completed_by.is_none());

        // Skipped, the duty is refused even over the answer it asks for.
        let uri = format!("/api/jobs/{job}/steps/{}", refused.id);
        let answer = json!({"disposition": right, "evidence": "judged"});
        ok(&send(&app, "PATCH", format!("{uri}/metadata"), answer.clone()).await);
        let (status, body) = send(&app, "PUT", uri, json!({"status": "skipped"})).await;
        assert_eq!(status, 409, "{body}");
        assert_eq!(slug(&repo, job, DUTY).await.status, StepStatus::Ready);
        ok(&answered(&app, &repo, job, DUTY, answer).await);
    }
}

/// Every folded duplicate the packet's record holds.
async fn folded(repo: &PgJobs, job: JobId) -> Value {
    repo.get_job(&job).await.unwrap().unwrap().metadata["folded_duplicates"].clone()
}

/// D4 DUTY 2 (187ab077, backlog 631e65d8): the item a station returned as
/// a duplicate is evidence on the open item it matches, written with the
/// return and once, whatever is sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_returned_duplicate_is_evidence_on_the_item_it_matches() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    let tags = json!({ "area": "jobs" });
    let original = backlog_item(&repo, &item, tags.clone()).await;
    let mut duplicates = Vec::new();
    for nth in 1..=2 {
        let job = backlog_item(&repo, &item, tags.clone()).await;
        ok(&handed(&app, &repo, job).await);
        let here = json!({"disposition": "here", "reason": "ours"});
        ok(&answered(&app, &repo, job, "belongs-here", here).await);
        let said = json!({
            "disposition": "duplicate", "evidence": "the same defect",
            "duplicate_of": original.to_string(),
        });
        ok(&answered(&app, &repo, job, "find-duplicate", said).await);
        assert_eq!(
            folded(&repo, original).await["total"].as_u64().unwrap_or(0),
            nth - 1,
            "nothing is folded before the frame returns"
        );
        let back = json!({"disposition": "return", "reason": "a duplicate"});
        ok(&answered(&app, &repo, job, "record-return", back).await);
        let terminal = slug(&repo, job, "return-duplicate").await;
        assert_eq!(terminal.status, StepStatus::Ready);
        ok(&complete(&app, job, terminal.id).await);
        let returned = stack(&db, job).await.remove(0);
        assert_eq!(
            returned.returned.as_ref().unwrap().returned.outcome,
            "duplicate"
        );
        let judged = slug(&repo, job, "find-duplicate").await;
        duplicates.push(json!({
            "job_id": job, "title": "Hand-off", "station": BARE,
            "frame_id": returned.id, "step_id": judged.id,
            "decided_by": judged.completed_by, "decided_at": judged.completed_at,
        }));
        let held = json!({ "total": nth, "newest": duplicates });
        assert_eq!(folded(&repo, original).await, held);

        // The same return sent again finds it recorded.
        ok(&complete(&app, job, terminal.id).await);
        assert_eq!(folded(&repo, original).await, held);
        assert!(folded(&repo, job).await.is_null());
    }
    // The fact a rebuild replays carries it, beside what the item held.
    let recorded: Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox
         WHERE kind = 'jobs.job.updated' AND payload->>'id' = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(original.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(recorded["metadata"]["folded_duplicates"]["total"], 2);
    assert_eq!(recorded["metadata"]["area"], "jobs");

    // Only a return writes the list.
    let uri = format!("/api/jobs/{original}/metadata");
    let (status, body) = send(&app, "PATCH", uri, json!({ "folded_duplicates": null })).await;
    assert_eq!(status, 409, "{body}");
    let mut whole = serde_json::to_value(repo.get_job(&original).await.unwrap().unwrap()).unwrap();
    whole["metadata"] = json!({ "area": "jobs" });
    let (status, body) = send(&app, "PUT", format!("/api/jobs/{original}"), whole).await;
    assert!((200..300).contains(&status), "{status} {body}");
    assert_eq!(folded(&repo, original).await["total"], 2);
    // Nor is a packet filed with one: a list no door can repair would
    // refuse every return onto it.
    let mut filed = serde_json::to_value(repo.get_job(&original).await.unwrap().unwrap()).unwrap();
    filed["id"] = json!(JobId::new());
    filed["metadata"]["folded_duplicates"] = json!("hand-typed");
    let (status, body) = send(&app, "POST", "/api/jobs".into(), filed).await;
    assert_eq!(status, 422, "{body}");
    assert!(body.to_string().contains("folded_duplicates"), "{body}");
}

/// Every fact the outbox holds, counted.
async fn recorded(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM event_outbox")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// THE RETURN AND ITS EVIDENCE STAND OR FALL TOGETHER (631e65d8). A fold
/// the match cannot take leaves the frame open and the hand-off waiting,
/// writes nothing, and answers why; the same request sent again finishes
/// the return once the cause is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_fold_takes_the_return_back_until_its_cause_is_gone() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    let tags = json!({ "area": "jobs" });
    let original = backlog_item(&repo, &item, tags.clone()).await;
    let job = backlog_item(&repo, &item, tags.clone()).await;
    ok(&handed(&app, &repo, job).await);
    let here = json!({"disposition": "here", "reason": "ours"});
    ok(&answered(&app, &repo, job, "belongs-here", here).await);
    let said = json!({
        "disposition": "duplicate", "evidence": "the same defect", "duplicate_of": original,
    });
    ok(&answered(&app, &repo, job, "find-duplicate", said).await);
    let back = json!({"disposition": "return", "reason": "a duplicate"});
    ok(&answered(&app, &repo, job, "record-return", back).await);
    let terminal = slug(&repo, job, "return-duplicate").await.id;

    let held = |metadata: Value| {
        let pool = db.pool.clone();
        async move {
            sqlx::query("UPDATE jobs SET metadata = $2 WHERE id = $1")
                .bind(*original.inner().as_uuid())
                .bind(metadata)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    let others = async || {
        let mut steps = repo.list_steps(&job).await.unwrap();
        steps.retain(|step| step.id != terminal);
        steps
    };
    let packet = repo.get_job(&job).await.unwrap().unwrap();
    let steps = others().await;
    let admission = slug(&repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Active);
    let mut before = None;
    for (cause, metadata, status, why) in [
        (
            "a list no return wrote",
            Some(json!({ "area": "jobs", "folded_duplicates": "hand-typed" })),
            409,
            "no return wrote",
        ),
        (
            "a match past the event bound",
            Some(json!({ "area": "x".repeat(boss_jobs::packet_budget::BOUND) })),
            413,
            "event bound",
        ),
        ("no match", None, 409, "holds the evidence"),
    ] {
        match metadata.clone() {
            Some(metadata) => held(metadata).await,
            None => {
                for of in ["steps WHERE job_id", "jobs WHERE id"] {
                    sqlx::query(&format!("DELETE FROM {of} = $1"))
                        .bind(*original.inner().as_uuid())
                        .execute(&db.pool)
                        .await
                        .unwrap();
                }
            }
        }
        let (got, body) = complete(&app, job, terminal).await;
        assert_eq!(got, status, "{cause}: {body}");
        let body = body.to_string();
        assert!(body.contains(why), "{cause}: {body}");
        assert!(body.contains("was not returned"), "{cause}: {body}");

        let match_now = repo.get_job(&original).await.unwrap();
        assert_eq!(match_now.map(|kept| kept.metadata), metadata, "{cause}");
        assert_eq!(repo.get_job(&job).await.unwrap().unwrap(), packet);
        assert_eq!(
            slug(&repo, job, "return-duplicate").await.status,
            StepStatus::Completed
        );
        // The hand-off still waits, and every other step is as it was.
        assert_eq!(others().await, steps, "{cause}");
        assert!(stack(&db, job).await[0].returned.is_none(), "{cause}");
        // Only the terminal's own completion was recorded, the first time.
        let now = recorded(&db).await;
        assert_eq!(*before.get_or_insert(now), now, "{cause}");
    }

    let mut again = packet.clone();
    again.id = original;
    repo.create_job(&again).await.unwrap();
    ok(&complete(&app, job, terminal).await);
    let returned = stack(&db, job).await.remove(0);
    assert_eq!(returned.returned.unwrap().returned.outcome, "duplicate");
    let admission = slug(&repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Completed);
    assert_eq!(admission.metadata["returned"], "duplicate");
    let list = folded(&repo, original).await;
    assert_eq!(list["total"], 1);
    assert_eq!(list["newest"][0]["job_id"], json!(job));
    ok(&complete(&app, job, terminal).await);
    assert_eq!(folded(&repo, original).await, list);
}

/// ONE PACKET OF A MATCH STAYS (631e65d8). Were each returned as the
/// other's duplicate, directly or through a third, no packet would keep
/// the work, so the last to name its match is refused and may still
/// record that it is the one that stays.
#[tokio::test(flavor = "multi_thread")]
async fn packets_are_not_returned_as_duplicates_of_each_other() {
    const DUTY: &str = "find-duplicate";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    let mut packets = Vec::new();
    for _ in 0..3 {
        let job = backlog_item(&repo, &item, json!({ "area": "jobs" })).await;
        ok(&handed(&app, &repo, job).await);
        let here = json!({"disposition": "here", "reason": "ours"});
        ok(&answered(&app, &repo, job, "belongs-here", here).await);
        packets.push(job);
    }
    let [first, second, third] = packets[..] else {
        unreachable!("three packets")
    };
    let of = |named: JobId| json!({"disposition": "duplicate", "evidence": "read", "duplicate_of": named});
    let refused = async |job: JobId, named: JobId| {
        let (status, body) = answered(&app, &repo, job, DUTY, of(named)).await;
        assert_eq!(status, 409, "{body}");
        assert!(body.to_string().contains("duplicate of this one"), "{body}");
        assert_eq!(slug(&repo, job, DUTY).await.status, StepStatus::Ready);
    };

    ok(&answered(&app, &repo, first, DUTY, of(second)).await);
    refused(second, first).await;
    ok(&answered(&app, &repo, second, DUTY, of(third)).await);
    refused(third, second).await;
    refused(third, first).await;
    let stays = json!({"disposition": "unique", "evidence": "read", "duplicate_of": null});
    ok(&answered(&app, &repo, third, DUTY, stays).await);
}

/// The status door leaves an older packet's duty open and tells its
/// executor how to preserve the newer packet's ID as evidence.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_packet_names_a_newer_match_in_the_evidence() {
    const DUTY: &str = "find-duplicate";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    let tags = json!({"area": "jobs"});
    let at = Utc::now();
    let older = backlog_item_with_opened_at(
        &repo,
        &item,
        tags.clone(),
        Some(at - chrono::Duration::seconds(1)),
    )
    .await;
    let newer = backlog_item_with_opened_at(&repo, &item, tags, Some(at)).await;
    ok(&handed(&app, &repo, older).await);
    let here = json!({"disposition": "here", "reason": "ours"});
    ok(&answered(&app, &repo, older, "belongs-here", here).await);

    let duplicate = json!({"disposition": "duplicate", "evidence": "read", "duplicate_of": newer});
    let (status, body) = answered(&app, &repo, older, DUTY, duplicate).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(slug(&repo, older, DUTY).await.status, StepStatus::Ready);
    let body = body.to_string();
    assert!(body.contains("admitted later"), "{body}");
    assert!(
        body.contains("stays, so record this packet `unique` without `duplicate_of` and name"),
        "{body}"
    );
    assert!(body.contains(&format!("{newer} in `evidence`")), "{body}");

    let evidence = format!("same subject as newer packet {newer}");
    let stays = json!({"disposition": "unique", "evidence": evidence, "duplicate_of": null});
    ok(&answered(&app, &repo, older, DUTY, stays).await);
    let step = slug(&repo, older, DUTY).await;
    assert_eq!(step.status, StepStatus::Completed);
    assert_eq!(step.metadata["evidence"], evidence);
    assert_eq!(step.metadata.get("duplicate_of"), None);
}

/// A duplicate names the open packet it matches, or the duty stays open:
/// returned on a name nothing holds, it would be evidence nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn the_duplicate_duty_names_the_open_packet_it_matches() {
    const DUTY: &str = "find-duplicate";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (_, item) = default_world(&db).await;
    let app = app(&db);
    let tags = json!({ "area": "jobs" });
    let open = backlog_item(&repo, &item, tags.clone()).await;
    let closed = backlog_item(&repo, &item, tags.clone()).await;
    sqlx::query("UPDATE jobs SET status = 'closed' WHERE id = $1")
        .bind(*closed.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();
    let elsewhere = backlog_item(&repo, &item, tags.clone()).await;
    sqlx::query("UPDATE jobs SET partition = 'simulated' WHERE id = $1")
        .bind(*elsewhere.inner().as_uuid())
        .execute(&db.pool)
        .await
        .unwrap();
    let job = backlog_item(&repo, &item, tags).await;
    ok(&handed(&app, &repo, job).await);
    let here = json!({"disposition": "here", "reason": "ours"});
    ok(&answered(&app, &repo, job, "belongs-here", here).await);

    for (disposition, named) in [
        ("duplicate", json!(null)),
        ("duplicate", json!("631e65d8")),
        ("duplicate", json!(job)),
        ("duplicate", json!(JobId::new())),
        ("duplicate", json!(closed)),
        ("duplicate", json!(elsewhere)),
        ("unique", json!(open)),
    ] {
        let said = json!({"disposition": disposition, "evidence": "read", "duplicate_of": named});
        let (status, body) = answered(&app, &repo, job, DUTY, said).await;
        assert_eq!(status, 409, "{disposition} {named}: {body}");
        assert!(body.to_string().contains("duplicate_of"), "{body}");
        assert_eq!(slug(&repo, job, DUTY).await.status, StepStatus::Ready);
    }
    let id = slug(&repo, job, DUTY).await.id;
    let uri = format!("/api/jobs/{job}/steps/{id}");
    let unique = json!({"disposition": "unique", "duplicate_of": null});
    ok(&send(&app, "PATCH", format!("{uri}/metadata"), unique).await);
    let (status, body) = send(&app, "PUT", uri, json!({"status": "skipped"})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(slug(&repo, job, DUTY).await.status, StepStatus::Ready);

    let said = json!({"disposition": "duplicate", "evidence": "read", "duplicate_of": open});
    ok(&answered(&app, &repo, job, DUTY, said).await);
}

/// Nothing but the station's return completes a hand-off, and only a
/// ready `at-station` step hands off.
#[tokio::test(flavor = "multi_thread")]
async fn a_hand_off_is_completed_only_by_its_station_and_handed_only_when_ready() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;

    let admission = slug(&repo, job, "admission").await;
    assert_eq!(admission.status, StepStatus::Pending);
    let early = admit(&app, job, admission.id).await;
    assert_eq!(early.0, 409, "{early:?}");
    let start = slug(&repo, job, "start").await;
    let wrong = admit(&app, job, start.id).await;
    assert_eq!(wrong.0, 409, "{wrong:?}");

    ok(&handed(&app, &repo, job).await);
    let (status, body) = complete(&app, job, admission.id).await;
    assert_eq!(status, 409, "{body}");
    assert!(
        body.to_string().contains("station's frame returns"),
        "{body}"
    );
    assert_eq!(
        slug(&repo, job, "admission").await.status,
        StepStatus::Active
    );
}

/// The outbox rows of `kind` that name `step`, oldest first.
async fn markers(db: &TestDb, kind: &str, step: StepId) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM event_outbox
         WHERE kind = $1 AND payload->>'step_id' = $2 ORDER BY id",
    )
    .bind(kind)
    .bind(step.to_string())
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// THE RETURN COMPLETES THE HAND-OFF LIKE ANY COMPLETION (backlog
/// 7a49a749, the landed review of d12a3b84): the frame's return recorded
/// the hand-off step completed with only its state event, so no
/// `jobs.step.completed` and no `step.done.at-station` ever reached the
/// consumers the step door's completions reach — the step.done rules
/// (an agent run landing, a wait clearing, a notify) and the
/// jobs.step.completed handlers. Both now ride the first return's
/// transaction, built by the step door's own builder; a retried return
/// reads the recorded pop and adds neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_records_the_hand_offs_completion_markers_once() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = world(&db, STATION).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, job).await);
    let admission = slug(&repo, job, "admission").await;
    let done_kind = format!("step.done.{AT_STATION}");
    assert!(markers(&db, STEP_COMPLETED, admission.id).await.is_empty());
    assert!(markers(&db, &done_kind, admission.id).await.is_empty());

    ok(&complete(&app, job, frame_step(&repo, job, "inspect").await.id).await);
    let finish = frame_step(&repo, job, "finish").await;
    ok(&complete(&app, job, finish.id).await);

    let completed = markers(&db, STEP_COMPLETED, admission.id).await;
    assert_eq!(completed.len(), 1, "{completed:?}");
    assert_eq!(completed[0]["job_id"], json!(job.to_string()));
    let done = markers(&db, &done_kind, admission.id).await;
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0]["job_id"], json!(job.to_string()));
    assert_eq!(done[0]["kind"], json!(AT_STATION));
    assert_eq!(done[0]["subject_kind"], json!("custom"));
    assert_eq!(done[0]["subject_id"], json!("hand-off"));
    assert_eq!(done[0]["workflow_kind"], json!(PARENT));
    assert_eq!(done[0]["job_owner_id"], json!("emp-test"));
    assert_eq!(done[0]["spec_slug"], json!("admission"));
    assert_eq!(done[0]["notify_on_done"], json!(false));
    assert_eq!(done[0]["metadata"]["returned"], json!("done"));
    assert!(done[0]["completed_on"].is_string(), "{done:?}");

    // A retry, through the repository and through the step door's
    // re-send, reads the recorded pop and records no second completion.
    let again = repo
        .return_station_frame_at(&job, finish.id, &stamp())
        .await
        .unwrap()
        .expect("the recorded pop");
    assert_eq!(again.outcome, "done");
    ok(&complete(&app, job, finish.id).await);
    assert_eq!(markers(&db, STEP_COMPLETED, admission.id).await.len(), 1);
    assert_eq!(markers(&db, &done_kind, admission.id).await.len(), 1);
    assert_eq!(stack(&db, job).await.len(), 1);
}

/// A calendar that keeps holds keyed on the step that made them, and
/// can refuse its next release — the service's one rule for this test:
/// a release by reason cancels every live hold on that step.
#[derive(Default)]
struct HoldingCalendar {
    held: Mutex<Vec<(String, bool)>>,
    refuse_next_release: Mutex<bool>,
}

impl HoldingCalendar {
    fn hold(&self, step: StepId) {
        self.held.lock().unwrap().push((step.to_string(), true));
    }

    fn live(&self, step: StepId) -> usize {
        let id = step.to_string();
        self.held
            .lock()
            .unwrap()
            .iter()
            .filter(|(on, live)| *on == id && *live)
            .count()
    }
}

#[async_trait]
impl CalendarClient for HoldingCalendar {
    async fn reserve(&self, req: ReservationRequest) -> Result<ReservationId, CalendarClientError> {
        self.held.lock().unwrap().push((req.reason_ref_id, true));
        Ok(ReservationId::new())
    }

    async fn list(
        &self,
        _subject: &boss_core::job::Subject,
        _window: TimeWindow,
    ) -> Result<Vec<Reservation>, CalendarClientError> {
        Ok(Vec::new())
    }

    async fn cancel(&self, _id: ReservationId, _actor: &str) -> Result<(), CalendarClientError> {
        Ok(())
    }

    async fn cancel_by_reason(
        &self,
        reason_kind: &str,
        reason_ref_id: &str,
        _actor: &str,
    ) -> Result<usize, CalendarClientError> {
        if std::mem::take(&mut *self.refuse_next_release.lock().unwrap()) {
            return Err(CalendarClientError::Unreachable("refused once".into()));
        }
        assert_eq!(reason_kind, boss_core::calendar::reason::JOB_STEP);
        let mut held = self.held.lock().unwrap();
        let mut released = 0;
        for (on, live) in held.iter_mut() {
            if on == reason_ref_id && *live {
                *live = false;
                released += 1;
            }
        }
        Ok(released)
    }

    async fn get_business_calendar(
        &self,
        _code: &str,
    ) -> Result<Option<BusinessCalendar>, CalendarClientError> {
        Ok(None)
    }
}

/// A frame whose `refuse` step is ACTIVE and holding its executor's
/// time, beside a completed `inspect` that keeps its hold as the record
/// of past work and a hold on another step of the packet. Answers the
/// router, the packet and the frame's `finish` and `refuse`.
async fn a_frame_with_a_held_sibling(
    db: &TestDb,
    repo: &PgJobs,
    calendar: &Arc<HoldingCalendar>,
) -> (Router, JobId, Step, Step) {
    let protocol = world(db, STATION).await;
    let app = app_with_calendar(db, Some(calendar.clone() as Arc<dyn CalendarClient>));
    let job = packet(repo, &protocol).await;
    ok(&handed(&app, repo, job).await);
    let inspect = frame_step(repo, job, "inspect").await;
    ok(&complete(&app, job, inspect.id).await);
    // Started as the claim door starts a step; the hold is the one its
    // start would have placed.
    let mut refuse = frame_step(repo, job, "refuse").await;
    refuse.status = StepStatus::Active;
    repo.update_step(&refuse).await.unwrap();
    for step in [refuse.id, inspect.id, slug(repo, job, "start").await.id] {
        calendar.hold(step);
    }
    (app, job, frame_step(repo, job, "finish").await, refuse)
}

/// THE SKIPPED SIBLING'S TIME GOES BACK (backlog debd5560, review
/// eac65f9f of a93be1ef): the return skips the frame's open steps by
/// direct SQL, and the step door never ran the calendar half of those
/// skips, so an Active sibling's executor stayed booked for work that
/// would never happen. The return now releases the holds of the steps
/// it skipped, the way a step-door skip of an Active step does — and
/// only theirs.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_releases_the_holds_of_the_siblings_it_skips() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let calendar = Arc::new(HoldingCalendar::default());
    let (app, job, finish, refuse) = a_frame_with_a_held_sibling(&db, &repo, &calendar).await;
    let inspect = frame_step(&repo, job, "inspect").await;
    let start = slug(&repo, job, "start").await;

    ok(&complete(&app, job, finish.id).await);

    assert_eq!(
        frame_step(&repo, job, "refuse").await.status,
        StepStatus::Skipped
    );
    assert_eq!(calendar.live(refuse.id), 0, "the skipped sibling's hold");
    assert_eq!(calendar.live(inspect.id), 1, "a completed step keeps its");
    assert_eq!(
        calendar.live(start.id),
        1,
        "the packet's own step keeps its"
    );
    assert_eq!(stack(&db, job).await.len(), 1);
}

/// A release the calendar refused is owed, and the retry that re-sends
/// the completion settles it without a second pop.
#[tokio::test(flavor = "multi_thread")]
async fn a_retried_return_settles_a_release_the_calendar_refused() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let calendar = Arc::new(HoldingCalendar::default());
    let (app, job, finish, refuse) = a_frame_with_a_held_sibling(&db, &repo, &calendar).await;
    let inspect = frame_step(&repo, job, "inspect").await;
    *calendar.refuse_next_release.lock().unwrap() = true;

    ok(&complete(&app, job, finish.id).await);
    assert_eq!(calendar.live(refuse.id), 1, "the calendar refused it");

    ok(&complete(&app, job, finish.id).await);
    assert_eq!(calendar.live(refuse.id), 0, "the retry settled it");
    assert_eq!(calendar.live(inspect.id), 1);
    let frames = stack(&db, job).await;
    assert_eq!(frames.len(), 1);
    let pops: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE kind = $1 AND payload->>'job_id' = $2",
    )
    .bind(STATION_FRAME_POPPED)
    .bind(job.to_string())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(pops, 1, "one pop");
}

// ---------------------------------------------------------------------------
// What a frame's steps may wait on (backlog 4d416279, point (b))
// ---------------------------------------------------------------------------

const LINE_ROOT: &str = "line-root-id";
const LINE: &str = "line-id";
const TESTS: &str = "line-tests-id";
const WORKSHOP: &str = "line-workshop-id";
const DOCK: &str = "line-dock-id";

/// A station protocol of `steps` as (title, kind, ready_when); a step of
/// kind `outcome` is the terminal of that name.
fn line_protocol(owner: &str, steps: &[(&str, &str, &str)]) -> WorkflowSpec {
    let rows = steps
        .iter()
        .map(|(title, kind, ready_when)| StepSpec {
            title: (*title).into(),
            kind: (*kind).into(),
            ready_when: (*ready_when).into(),
            terminal: (*kind == "outcome").then(|| Terminal {
                outcome: (*title).into(),
            }),
            metadata_defaults: match *kind {
                "outcome" => json!({"outcome_kind": "completed"}),
                AT_STATION => json!({"station": TESTS}),
                _ => json!({}),
            },
            fields: match *title {
                "test" => vec![StepField {
                    required: true,
                    ..StepField::new("verdict", "green|red")
                }],
                _ => Vec::new(),
            },
            ..Default::default()
        })
        .collect();
    let mut spec = WorkflowSpec::platform_seed(
        format!("{owner}-intake"),
        "Line station",
        "test",
        vec!["custom".into()],
        rows,
    );
    let outcomes: Vec<Value> = steps
        .iter()
        .filter(|(_, kind, _)| *kind == "outcome")
        .map(|(title, _, _)| json!({"outcome": title}))
        .collect();
    spec.metadata = json!({
        "owner": owner,
        "returns": {"version": 1, "outcomes": outcomes}
    });
    spec
}

/// The line 4d416279's decision of 2026-12-17 describes, in its smallest
/// form: a station that routes among three children, tests that return
/// green or red, a workshop that repairs a red and lets a green go when
/// nothing holds it, and a dock that lets a packet go when a train takes
/// it. Each waits on a fact the packet already carries, so nobody
/// completes a step to repeat it.
async fn line(db: &TestDb) -> WorkflowSpec {
    let protocols = [
        line_protocol(
            LINE,
            &[
                ("intake", "task", "true"),
                ("enter", AT_STATION, "steps.intake.done"),
                (
                    "loaded",
                    "outcome",
                    "steps.enter.done AND job.returned.station = \"line-dock-id\" \
                     AND job.returned.outcome = \"boarded\"",
                ),
            ],
        ),
        line_protocol(
            TESTS,
            &[
                ("test", "task", "true"),
                (
                    "green",
                    "outcome",
                    "steps.test.done AND steps.test.metadata.verdict = \"green\"",
                ),
                (
                    "red",
                    "outcome",
                    "steps.test.done AND steps.test.metadata.verdict = \"red\"",
                ),
            ],
        ),
        line_protocol(
            WORKSHOP,
            &[
                ("intake", "task", "true"),
                (
                    "repair",
                    "task",
                    "steps.intake.done AND job.returned.outcome = \"red\"",
                ),
                ("repaired", "outcome", "steps.repair.done"),
                (
                    "cleared",
                    "outcome",
                    "steps.intake.done AND job.returned.outcome = \"green\" AND job.unheld",
                ),
            ],
        ),
        line_protocol(
            DOCK,
            &[
                ("intake", "task", "true"),
                (
                    "boarded",
                    "outcome",
                    "steps.intake.done AND job.metadata.train > \"\"",
                ),
            ],
        ),
        parent_protocol(LINE),
    ];
    publish_line(
        db,
        &protocols,
        &[
            (LINE_ROOT, None),
            (LINE, Some(LINE_ROOT)),
            (TESTS, Some(LINE)),
            (WORKSHOP, Some(LINE)),
            (DOCK, Some(LINE)),
        ],
        json!([
            {"from": TESTS, "outcome": "green", "to": WORKSHOP},
            {"from": TESTS, "outcome": "red", "to": WORKSHOP},
            {"from": WORKSHOP, "outcome": "repaired", "to": TESTS},
            {"from": WORKSHOP, "outcome": "cleared", "to": DOCK},
            {"from": DOCK, "outcome": "boarded", "to": "return", "as": "loaded"},
        ]),
    )
    .await
}

/// Publish the protocols, the stations that admit with them and the
/// routes of [`LINE`]. Answers the parent protocol as published.
async fn publish_line(
    db: &TestDb,
    protocols: &[WorkflowSpec],
    tree: &[(&str, Option<&str>)],
    rules: Value,
) -> WorkflowSpec {
    let stamp = stamp();
    for spec in protocols {
        let errors = boss_jobs::workflow_lint::validate_workflow(spec, &StepRegistry::v1());
        assert!(errors.is_empty(), "{}: {errors:?}", spec.kind);
    }
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    workflows
        .bootstrap_reconcile(protocols, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    for (id, parent) in tree {
        let row = StationSpec {
            id: Some((*id).into()),
            parent: parent.map(str::to_owned),
            admits_with: parent.map(|_| format!("{id}-intake")),
            mode: Some(StationMode::Standing),
            status: WorkflowStatus::Active,
            ..StationSpec::draft(
                *id,
                "Line station",
                StationKind::Group,
                StationPredicate::default(),
                stamp.timestamp,
            )
        };
        stations
            .publish_declared(row, stamp.actor(), stamp.timestamp)
            .await
            .unwrap();
    }
    let routes: StationRouteSet = serde_json::from_value(json!({
        "parent": LINE,
        "version": 1,
        "rules": rules,
    }))
    .unwrap();
    let staged = stations.stage_routing_draft(&routes, &stamp).await.unwrap();
    stations
        .publish_routing(LINE, 1, staged, &stamp)
        .await
        .unwrap();
    workflows.get_active(PARENT).await.unwrap()
}

/// What the dispatcher's two rules do, until neither has anything left: a
/// ready marker is completed and a ready hand-off is handed off. A
/// terminal that is ready before its time is completed here as it would
/// be live, and its frame's return is refused while another stands on it.
async fn run_rules(app: &Router, repo: &PgJobs, job: JobId) {
    loop {
        let steps = repo.list_steps(&job).await.unwrap();
        let Some(step) = steps.iter().find(|step| {
            step.status == StepStatus::Ready && matches!(step.kind.as_str(), "outcome" | AT_STATION)
        }) else {
            return;
        };
        let answer = if step.kind == AT_STATION {
            admit(app, job, step.id).await
        } else {
            complete(app, job, step.id).await
        };
        assert!(
            (200..300).contains(&answer.0),
            "{:?}: {answer:?}",
            step.spec_slug
        );
    }
}

async fn finish(app: &Router, repo: &PgJobs, job: JobId, title: &str, fields: Value) {
    let step = frame_step(repo, job, title).await;
    assert_eq!(step.status, StepStatus::Ready, "`{title}`");
    let uri = format!("/api/jobs/{job}/steps/{}/metadata", step.id);
    ok(&send(app, "PATCH", uri, fields).await);
    ok(&complete(app, job, step.id).await);
    run_rules(app, repo, job).await;
}

/// The stations whose frames stand open on the packet, outermost first.
async fn standing(db: &TestDb, job: JobId) -> Vec<String> {
    stack(db, job)
        .await
        .into_iter()
        .filter(|frame| frame.returned.is_none())
        .map(|frame| frame.admitted.station)
        .collect()
}

async fn mark_hold(app: &Router, repo: &PgJobs, job: JobId, hold: Value) {
    // The packet's own step, as a car's hold is on its own `review`.
    let step = slug(repo, job, "accepted").await;
    let uri = format!("/api/jobs/{job}/steps/{}/metadata", step.id);
    ok(&send(app, "PATCH", uri, json!({"hold": hold})).await);
    run_rules(app, repo, job).await;
}

/// A FRAME WAITS ON WHAT ITS PACKET CARRIES (backlog 4d416279). Nothing
/// but the packet's facts moves it: which station returned last and with
/// what, whether another of its steps is held, and its own metadata.
#[tokio::test(flavor = "multi_thread")]
async fn a_car_goes_round_its_line_on_the_facts_it_carries() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = line(&db).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, job).await);
    finish(&app, &repo, job, "intake", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, TESTS]);
    let loaded = frame_step(&repo, job, "loaded").await.id;

    // A red is repaired in the workshop and tested again.
    finish(&app, &repo, job, "test", json!({"verdict": "red"})).await;
    assert_eq!(standing(&db, job).await, [LINE, WORKSHOP]);
    let parent = repo.get_step(&loaded).await.unwrap().unwrap();
    assert_eq!(
        parent.status,
        StepStatus::Pending,
        "the parent's terminal waits for the return its route names"
    );
    finish(&app, &repo, job, "intake", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, WORKSHOP]);
    finish(&app, &repo, job, "repair", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, TESTS]);

    // A green on a held packet stays until the hold is released, and
    // the release is all it takes.
    mark_hold(&app, &repo, job, json!("waits for its review")).await;
    finish(&app, &repo, job, "test", json!({"verdict": "green"})).await;
    finish(&app, &repo, job, "intake", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, WORKSHOP]);
    assert_eq!(
        frame_step(&repo, job, "repair").await.status,
        StepStatus::Pending,
        "a green is not repaired"
    );
    mark_hold(&app, &repo, job, json!(false)).await;
    assert_eq!(standing(&db, job).await, [LINE, DOCK]);

    // The train's mark on the packet takes it off the dock, and the
    // parent returns in the same step, through its own terminal.
    finish(&app, &repo, job, "intake", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, DOCK]);
    let uri = format!("/api/jobs/{job}/metadata");
    ok(&send(&app, "PATCH", uri, json!({"train": "a-train"})).await);
    run_rules(&app, &repo, job).await;
    assert_eq!(standing(&db, job).await, Vec::<String>::new());
    assert_eq!(
        slug(&repo, job, "admission").await.metadata["returned"],
        json!("loaded")
    );
}

/// With no hold a green passes the workshop as soon as its intake is done.
#[tokio::test(flavor = "multi_thread")]
async fn an_unheld_green_leaves_the_workshop_at_once() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = line(&db).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    ok(&handed(&app, &repo, job).await);
    finish(&app, &repo, job, "intake", json!({})).await;
    finish(&app, &repo, job, "test", json!({"verdict": "green"})).await;
    finish(&app, &repo, job, "intake", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, DOCK]);
}

// ---------------------------------------------------------------------------
// Duties answered from the packet's own record (backlog 4d416279, (b1))
// ---------------------------------------------------------------------------

/// The staged default's five duties, each declaring what its answer may be
/// carried on, then a station's own `steps`.
fn duties_then(owner: &str, steps: &[(&str, &str, &str)]) -> WorkflowSpec {
    let path = boss_testing::repo_root()
        .join("infra/platform/station-protocols/default-station-admission.toml");
    let default = boss_jobs::seed_loader::load_workflows(path)
        .unwrap()
        .remove(0);
    let scope = json!(["/title", "/metadata/branch"]);
    let mut spec = line_protocol(owner, steps);
    let duties = default
        .steps
        .into_iter()
        .filter(|step| step.terminal.is_none())
        .map(|mut duty| {
            let (judged_at, passes, while_same) = match duty.title.as_str() {
                "belongs-here" => ("this-station", json!(["here"]), scope.clone()),
                "find-duplicate" => ("any-station", json!(["unique"]), scope.clone()),
                "check-priority-and-tags" => {
                    ("any-station", json!(["present"]), json!(["/priority"]))
                }
                "consider-bundle" => ("this-station", json!(["single"]), scope.clone()),
                "record-return" => ("any-station", json!(["admit"]), scope.clone()),
                other => panic!("the default has a duty `{other}` this does not judge"),
            };
            if !duty.metadata_defaults.is_object() {
                duty.metadata_defaults = json!({});
            }
            duty.metadata_defaults["answered_on_record"] =
                json!({"judged_at": judged_at, "passes": passes, "while_same": while_same});
            duty
        });
    spec.steps = duties.chain(spec.steps).collect();
    spec
}

const ADMITTED: &str = "steps.record-return.done AND steps.consider-bundle.done \
                        AND steps.record-return.metadata.disposition = \"admit\"";
const SENT_BACK: &str = "steps.record-return.done AND (NOT steps.consider-bundle.done \
                         OR steps.record-return.metadata.disposition = \"return\")";

/// A station whose packets are tested by a child and come back through a
/// workshop: the parent and the tests both open with the five duties.
async fn duty_line(db: &TestDb) -> WorkflowSpec {
    let entered = format!("{ADMITTED} AND steps.enter.done AND job.returned.outcome = \"green\"");
    let protocols = [
        duties_then(
            LINE,
            &[
                ("enter", AT_STATION, ADMITTED),
                ("loaded", "outcome", &entered),
                ("refused", "outcome", SENT_BACK),
            ],
        ),
        duties_then(
            TESTS,
            &[
                ("test", "task", ADMITTED),
                (
                    "green",
                    "outcome",
                    "steps.test.done AND steps.test.metadata.verdict = \"green\"",
                ),
                (
                    "red",
                    "outcome",
                    "steps.test.done AND steps.test.metadata.verdict = \"red\"",
                ),
                ("refused", "outcome", SENT_BACK),
            ],
        ),
        line_protocol(
            WORKSHOP,
            &[
                ("repair", "task", "true"),
                ("repaired", "outcome", "steps.repair.done"),
            ],
        ),
        parent_protocol(LINE),
    ];
    publish_line(
        db,
        &protocols,
        &[
            (LINE_ROOT, None),
            (LINE, Some(LINE_ROOT)),
            (TESTS, Some(LINE)),
            (WORKSHOP, Some(LINE)),
        ],
        json!([
            {"from": TESTS, "outcome": "green", "to": "return", "as": "loaded"},
            {"from": TESTS, "outcome": "red", "to": WORKSHOP},
            {"from": TESTS, "outcome": "refused", "to": WORKSHOP},
            {"from": WORKSHOP, "outcome": "repaired", "to": TESTS},
        ]),
    )
    .await
}

const DUTIES: [(&str, &str); 5] = [
    ("belongs-here", "here"),
    ("find-duplicate", "unique"),
    ("check-priority-and-tags", "present"),
    ("consider-bundle", "single"),
    ("record-return", "admit"),
];

/// What a judge records on a duty, in words of its own station's.
fn judgement(station: &str, duty: &str, said: &str) -> Value {
    let words = format!("{station} judged {duty}");
    match duty {
        "belongs-here" | "record-return" => json!({"disposition": said, "reason": words}),
        _ => json!({"disposition": said, "evidence": words}),
    }
}

/// The duties of the newest frame, each as its title, whether it is done,
/// and who completed it.
async fn duties(repo: &PgJobs, job: JobId) -> Vec<(&'static str, StepStatus, Option<String>)> {
    let mut read = Vec::new();
    for (duty, _) in DUTIES {
        let step = frame_step(repo, job, duty).await;
        read.push((
            duty,
            step.status,
            step.completed_by.map(|actor| actor.to_string()),
        ));
    }
    read
}

/// A DUTY JUDGED ONCE IS NOT BOUGHT AGAIN AT THE NEXT STATION (4d416279,
/// (b1)). What the parent judged and no station changes is answered from
/// its frame, what only the station itself can say is judged on its first
/// visit, and a second visit of the same change asks nobody.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_stations_duties_are_answered_from_the_frame_that_judged_them() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let protocol = duty_line(&db).await;
    let app = app(&db);
    let job = packet(&repo, &protocol).await;
    let about = |branch: &str| json!({"branch": branch});
    let uri = format!("/api/jobs/{job}/metadata");
    ok(&send(&app, "PATCH", uri.clone(), about("feat/a")).await);
    ok(&handed(&app, &repo, job).await);
    for (duty, said) in DUTIES {
        finish(&app, &repo, job, duty, judgement(LINE, duty, said)).await;
    }
    assert_eq!(standing(&db, job).await, [LINE, TESTS]);
    let judge = Some("emp-cto".to_string());
    let machine = Some("automation:jobs".to_string());
    let first = stack(&db, job).await[0].clone();

    // The station's own questions wait for a judge, the rest do not.
    let first_judged = frame_step(&repo, job, "belongs-here").await;
    assert_eq!(first_judged.status, StepStatus::Ready);
    let said = judgement(TESTS, "belongs-here", "here");
    finish(&app, &repo, job, "belongs-here", said).await;
    assert_eq!(
        duties(&repo, job).await[..4],
        [
            ("belongs-here", StepStatus::Completed, judge.clone()),
            ("find-duplicate", StepStatus::Completed, machine.clone()),
            (
                "check-priority-and-tags",
                StepStatus::Completed,
                machine.clone()
            ),
            ("consider-bundle", StepStatus::Ready, None),
        ]
    );
    // The copy says what was judged, where, by whom and when.
    let copy = frame_step(&repo, job, "find-duplicate").await;
    let origin = repo
        .get_step(&first.admitted.step_ids[1])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copy.metadata["disposition"], "unique");
    assert_eq!(
        copy.metadata["evidence"],
        format!("{LINE} judged find-duplicate")
    );
    assert_eq!(
        copy.metadata["answered_on_record"],
        json!({
            "station": LINE,
            "frame_id": first.id,
            "step_id": origin.id,
            "decided_by": "emp-cto",
            "decided_at": origin.completed_at,
        })
    );
    let said = judgement(TESTS, "consider-bundle", "single");
    finish(&app, &repo, job, "consider-bundle", said).await;
    assert_eq!(
        frame_step(&repo, job, "test").await.status,
        StepStatus::Ready
    );

    // A red, repaired: the second visit is answered whole, and the answers
    // name the judgements, never the copies.
    finish(&app, &repo, job, "test", json!({"verdict": "red"})).await;
    finish(&app, &repo, job, "repair", json!({})).await;
    assert_eq!(standing(&db, job).await, [LINE, TESTS]);
    let second = duties(&repo, job).await;
    assert!(
        second
            .iter()
            .all(|(_, status, by)| *status == StepStatus::Completed && *by == machine),
        "{second:?}"
    );
    for (duty, station) in [
        ("belongs-here", TESTS),
        ("find-duplicate", LINE),
        ("consider-bundle", TESTS),
    ] {
        let copy = frame_step(&repo, job, duty).await;
        assert_eq!(
            copy.metadata["answered_on_record"]["station"], station,
            "`{duty}`"
        );
        assert_eq!(copy.metadata["answered_on_record"]["decided_by"], "emp-cto");
    }

    // A change whose scope moved is judged again, and what does not depend
    // on that scope is still answered.
    finish(&app, &repo, job, "test", json!({"verdict": "red"})).await;
    ok(&send(&app, "PATCH", uri, about("feat/another")).await);
    finish(&app, &repo, job, "repair", json!({})).await;
    assert_eq!(
        duties(&repo, job).await[0],
        ("belongs-here", StepStatus::Ready, None)
    );
    let said = judgement(TESTS, "belongs-here", "here");
    finish(&app, &repo, job, "belongs-here", said).await;
    assert_eq!(
        duties(&repo, job).await[1],
        ("find-duplicate", StepStatus::Ready, None)
    );
    let said = judgement(TESTS, "find-duplicate", "unique");
    finish(&app, &repo, job, "find-duplicate", said).await;
    assert_eq!(
        duties(&repo, job).await[2],
        ("check-priority-and-tags", StepStatus::Completed, machine)
    );
}

/// A packet whose parent frame judged every duty, standing at [`TESTS`]
/// with that station's first duty open for a judge.
async fn at_the_second_station(db: &TestDb, app: &Router, evidence: &str) -> (PgJobs, JobId) {
    let repo = PgJobs::new(db.pool.clone());
    let job = packet(&repo, &duty_line(db).await).await;
    let uri = format!("/api/jobs/{job}/metadata");
    ok(&send(app, "PATCH", uri, json!({"branch": "feat/a"})).await);
    ok(&handed(app, &repo, job).await);
    for (duty, said) in DUTIES {
        let mut fields = judgement(LINE, duty, said);
        if duty == "find-duplicate" {
            fields["evidence"] = json!(evidence);
        }
        finish(app, &repo, job, duty, fields).await;
    }
    assert_eq!(standing(db, job).await, [LINE, TESTS]);
    let said = judgement(TESTS, "belongs-here", "here");
    let uri = format!(
        "/api/jobs/{job}/steps/{}/metadata",
        frame_step(&repo, job, "belongs-here").await.id
    );
    ok(&send(app, "PATCH", uri, said).await);
    (repo, job)
}

/// Wait until some backend is blocked by the one `holder` runs on.
async fn someone_waits_on(db: &TestDb, holder: i32) {
    for _ in 0..1_000 {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
             WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nobody came to wait on backend {holder}");
}

/// THE EVIDENCE IS JUDGED IN THE TRANSACTION THAT COPIES IT (review
/// 2f18e2a1 F1). The packet moves after the readiness pass has read it and
/// before the copy commits, in both ways that take an answer's ground
/// away: what the answer depends on changes, or the judgement it is copied
/// from is corrected. The duty stays open for a judge.
#[tokio::test(flavor = "multi_thread")]
async fn a_packet_that_moves_before_the_copy_commits_leaves_the_duty_open() {
    let mut answered = Vec::new();
    for corrected in [false, true] {
        let db = TestDb::new().await;
        let app = app(&db);
        let (repo, job) = at_the_second_station(&db, &app, "looked").await;
        let origin = stack(&db, job).await[0].admitted.step_ids[1];
        let duty = frame_step(&repo, job, "find-duplicate").await.id;
        let uri = format!("/api/jobs/{job}/steps/{duty}/metadata");
        let edit = if corrected {
            json!({"corrections": [{"step": origin.to_string(), "field": "evidence"}]})
        } else {
            json!({"branch": "feat/another"})
        };
        // Held, the duty opens and is not answered: lifting the hold is
        // what sends the readiness pass to the record.
        ok(&send(&app, "PATCH", uri.clone(), json!({"hold": "wait"})).await);
        let judged = frame_step(&repo, job, "belongs-here").await.id;
        ok(&complete(&app, job, judged).await);

        // Another writer edits the packet, and has not committed when the
        // pass reads it.
        let mut edits = db.pool.begin().await.unwrap();
        let editor: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *edits)
            .await
            .unwrap();
        sqlx::query("UPDATE jobs SET metadata = metadata || $2 WHERE id = $1")
            .bind(*job.inner().as_uuid())
            .bind(&edit)
            .execute(&mut *edits)
            .await
            .unwrap();
        let writer = tokio::spawn({
            let app = app.clone();
            async move { send(&app, "PATCH", uri, json!({"hold": null})).await }
        });
        someone_waits_on(&db, editor).await;
        edits.commit().await.unwrap();

        ok(&writer.await.unwrap());
        let duty = frame_step(&repo, job, "find-duplicate").await;
        if duty.status != StepStatus::Ready || duty.metadata.get("disposition").is_some() {
            answered.push(edit);
        }
    }
    assert_eq!(answered, Vec::<Value>::new());
}

/// A COPY MEETS THE BUDGET EVERY GROWING WRITE MEETS (review 2f18e2a1 F3).
/// An answer that does not fit leaves the duty for a judge, and the write
/// that opened it stands.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_over_the_packet_budget_leaves_the_duty_open() {
    let db = TestDb::new().await;
    let app = app(&db);
    let half = "x".repeat(400_000);
    let (repo, job) = at_the_second_station(&db, &app, &half).await;
    let duty = frame_step(&repo, job, "find-duplicate").await.id;
    let uri = format!("/api/jobs/{job}/steps/{duty}/metadata");
    ok(&send(&app, "PATCH", uri, json!({"note": half})).await);
    let judged = frame_step(&repo, job, "belongs-here").await.id;
    ok(&complete(&app, job, judged).await);
    let duty = frame_step(&repo, job, "find-duplicate").await;
    assert_eq!((duty.status, duty.completed_by), (StepStatus::Ready, None));
    assert!(duty.metadata.get("disposition").is_none());
}

/// Both adapters hold a copied completion to the whole record it was
/// judged on: the packet, every step of it, and the budget. Each refusal
/// leaves the step as it was, and the untouched record lets it land.
async fn a_copy_lands_only_on_the_record_it_was_judged_on(repo: &dyn JobsRepository) {
    let job = Job::new(
        PARENT,
        Subject::new("custom", "copy"),
        "Copy",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    repo.create_job(&job).await.unwrap();
    for (order, title) in ["judged", "duty"].into_iter().enumerate() {
        let step = Step::new(job.id, "task", title, i32::try_from(order).unwrap());
        repo.add_step(&step).await.unwrap();
    }
    let read = async || {
        let packet = repo.get_job(&job.id).await.unwrap().unwrap();
        let steps = repo.list_steps_versioned(&job.id).await.unwrap();
        (packet, steps)
    };
    let copy = async |(packet, steps): &(Job, Vec<(Step, StepVersion)>), words: &str| {
        let mut duty = steps[1].0.clone();
        duty.status = StepStatus::Completed;
        duty.metadata = json!({"disposition": words});
        let facts = [stamp().event(
            boss_jobs::events::STEP_UPDATED,
            boss_jobs::events::step_state_payload(&duty),
        )];
        let judged = JudgedOn {
            packet,
            steps: &steps.iter().map(|(step, at)| (step.id, *at)).collect(),
        };
        repo.complete_step_from_record_at(&duty, judged, Utc::now(), &facts)
            .await
    };
    let patch = json!({"note": "moved"}).as_object().cloned().unwrap();

    let old = read().await;
    repo.merge_job_metadata_at(&job.id, &patch, None, &stamp())
        .await
        .unwrap();
    let answer = copy(&old, "unique").await;
    assert!(
        matches!(answer, Err(JobsError::JobChanged { .. })),
        "{answer:?}"
    );

    let old = read().await;
    repo.merge_step_metadata_at(&old.1[0].0.id, &patch, &stamp())
        .await
        .unwrap();
    let answer = copy(&old, "unique").await;
    assert!(
        matches!(answer, Err(JobsError::StepChanged { .. })),
        "{answer:?}"
    );

    let now = read().await;
    let answer = copy(&now, &"x".repeat(800_000)).await;
    assert!(
        matches!(answer, Err(JobsError::OverBudget(_))),
        "{answer:?}"
    );

    assert_eq!(read().await, now, "a refusal writes nothing");
    copy(&now, "unique").await.unwrap();
    assert_eq!(read().await.1[1].0.status, StepStatus::Completed);
}

#[tokio::test(flavor = "multi_thread")]
async fn both_adapters_hold_a_copied_completion_to_its_record() {
    let db = TestDb::new().await;
    a_copy_lands_only_on_the_record_it_was_judged_on(&PgJobs::new(db.pool.clone())).await;
    a_copy_lands_only_on_the_record_it_was_judged_on(&boss_jobs::InMemoryJobs::new()).await;
}
