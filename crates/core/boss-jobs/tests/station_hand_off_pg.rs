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

/// The staged default itself, through the real doors (631e65d8, 187ab077
/// D4 duty 3): a backlog item handed to a station that declares nothing
/// carries, on its frame's tag duty, which tag kinds it lacks. The finding
/// is in the step's own created event, so a rebuild holds it, it outlasts
/// the duty's completion, and the executor's decision stays the executor's.
#[tokio::test(flavor = "multi_thread")]
async fn the_default_frame_records_which_tag_kinds_its_packet_lacks() {
    const DUTY: &str = "check-priority-and-tags";
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    world(&db, BARE).await;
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

    let mut job = Job::new(
        &item.kind,
        Subject::new("custom", "hand-off"),
        "Hand-off",
        "emp-test",
        Priority::Standard,
        Utc::now().date_naive(),
    );
    job.status = JobStatus::Open;
    job.workflow_version = item.version;
    job.metadata = json!({ "area": "jobs" });
    repo.create_job(&job).await.unwrap();
    for step in materialize_steps(&item, &job.subject, job.id, &job.metadata, StepId::new) {
        repo.add_step(&step).await.unwrap();
    }
    let app = app(&db);
    let job = job.id;
    ok(&handed(&app, &repo, job).await);
    let frames = stack(&db, job).await;
    assert_eq!(frames[0].admitted.workflow_kind, default.kind);

    let finding = |step: &Step| step.metadata["measured_at_admission"].clone();
    let duty = slug(&repo, job, DUTY).await;
    let recorded = finding(&duty);
    // The number, as every read serves it (design 67f17da0 D5).
    assert_eq!(recorded["priority"], 200);
    assert_eq!(recorded["tag_kinds"]["read"], "judged");
    assert_eq!(
        recorded["tag_kinds"]["absent"],
        json!(["defect-class", "trust-area", "size", "source-lane"])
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
            json!({"disposition": "present", "evidence": "enough to sort by"}),
        ),
    ] {
        let id = slug(&repo, job, step).await.id;
        let uri = format!("/api/jobs/{job}/steps/{id}/metadata");
        ok(&send(&app, "PATCH", uri, metadata).await);
        ok(&complete(&app, job, id).await);
    }
    let duty = slug(&repo, job, DUTY).await;
    assert_eq!(duty.status, StepStatus::Completed);
    assert_eq!(duty.metadata["disposition"], "present");
    assert_eq!(finding(&duty), recorded);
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
    let stamp = stamp();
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
    for spec in &protocols {
        let errors = boss_jobs::workflow_lint::validate_workflow(spec, &StepRegistry::v1());
        assert!(errors.is_empty(), "{}: {errors:?}", spec.kind);
    }
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    workflows
        .bootstrap_reconcile(&protocols, stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    for (id, parent) in [
        (LINE_ROOT, None),
        (LINE, Some(LINE_ROOT)),
        (TESTS, Some(LINE)),
        (WORKSHOP, Some(LINE)),
        (DOCK, Some(LINE)),
    ] {
        let row = StationSpec {
            id: Some(id.into()),
            parent: parent.map(str::to_owned),
            admits_with: parent.map(|_| format!("{id}-intake")),
            mode: Some(StationMode::Standing),
            status: WorkflowStatus::Active,
            ..StationSpec::draft(
                id,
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
        "rules": [
            {"from": TESTS, "outcome": "green", "to": WORKSHOP},
            {"from": TESTS, "outcome": "red", "to": WORKSHOP},
            {"from": WORKSHOP, "outcome": "repaired", "to": TESTS},
            {"from": WORKSHOP, "outcome": "cleared", "to": DOCK},
            {"from": DOCK, "outcome": "boarded", "to": "return", "as": "loaded"},
        ]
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
