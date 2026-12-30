//! A claim an ended run left goes back to its station in ONE commit, under
//! the run and the claim it was held by (backlog ea0b576b; design a0951d90
//! Q2 and Q3, David).
//!
//! Until this door the return was two writes: the merge that takes the run
//! edge off, then the status PUT. A writer stopped between them left the
//! step ACTIVE, still held, and naming no run, and every rule that returns
//! a step finds it BY the run it names, so nothing ever offered it again.
//!
//! A review going back takes the same door (review a966ff88 F1 of car
//! bed7275c), keeping the run edge that names its last verdict. It states
//! every fact of the step its writer judged, and the door refuses one left
//! out as it does one that moved (review a3ecf73f F2).
//!
//! Every case runs on both adapters, through the real router.
#![cfg(feature = "postgres")]

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use boss_core::{
    event::Event,
    job::{Job, Priority, Step, StepId, StepStatus, Subject},
    port::EventBus,
    publisher::DomainPublisher,
};
use boss_jobs::{
    InMemoryJobs, JobsRepository, PgJobs,
    http::{JobsApiState, router},
    step_release::ReviewJudged,
};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const RUN: &str = "aaaaaaaa-1111-4111-8111-111111111111";
const NEWER_RUN: &str = "bbbbbbbb-2222-4222-8222-222222222222";
const KEY: &str = "released_on_run_close";

fn app<R: JobsRepository + 'static>(jobs: Arc<R>) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .build(),
    );
    router(JobsApiState::minimal(
        jobs,
        bus,
        publisher,
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ))
}

/// The item's build as an ended run leaves it, carrying a declared wait.
async fn seed<R: JobsRepository>(jobs: &R, run: &str) -> (Job, Step) {
    let job = Job::new(
        "backlog-item",
        Subject::new("custom", "bosspipeline"),
        "An item whose run ended",
        "emp-owner",
        Priority::Urgent,
        NaiveDate::from_ymd_opt(2026, 12, 17).unwrap(),
    );
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Build the change", 0);
    step.spec_slug = Some("build".into());
    step.status = StepStatus::Active;
    step.assignee_id = Some("agent-claude".into());
    step.metadata = json!({
        "agent_run": run, "agent_model": "opus-5-5",
        "claim_request": "dddddddd-4444-4444-8444-444444444444",
        "waiting_on": "another packet", "waiting_why": "its part lands first",
    });
    jobs.add_step(&step).await.unwrap();
    (job, step)
}

fn returned(run: &str) -> Value {
    json!({
        "run": run, "record_key": KEY,
        "record": { "from_run": run, "ended": "evidence-recorded",
                    "at": "2026-12-17T11:00:00Z", "report": "nothing to build" },
    })
}

async fn send(app: &Router, method: &str, uri: String, body: &Value) -> (StatusCode, Value) {
    send_judged(app, method, uri, body, None).await
}

/// [`send`], carrying the step metadata the writer judged.
async fn send_judged(
    app: &Router,
    method: &str,
    uri: String,
    body: &Value,
    judged: Option<&Value>,
) -> (StatusCode, Value) {
    let user = User {
        id: "automation:rule:a-closed-run-releases-its-unfinished-claims".into(),
        role: "platform-admin".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    };
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("x-boss-user", serde_json::to_string(&user).unwrap());
    if let Some(judged) = judged {
        request = request.header("x-boss-expect-metadata", judged.to_string());
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"text": String::from_utf8_lossy(&bytes)})),
    )
}

async fn give_back(app: &Router, job: &Job, step: &Step, body: &Value) -> (StatusCode, Value) {
    let uri = format!("/api/jobs/{}/steps/{}/return-claim", job.id, step.id);
    send(app, "POST", uri, body).await
}

/// The job's recorded events. Postgres serves them from the audit log, so
/// what its outbox holds is delivered there first.
async fn events<R: JobsRepository>(jobs: &R, pool: Option<&sqlx::PgPool>, job: &Job) -> Vec<Event> {
    if let Some(pool) = pool {
        let bus: Arc<dyn EventBus> = RecordingEventBus::new();
        boss_events::outbox::drain_outbox_once(pool, &bus, 100)
            .await
            .unwrap();
    }
    jobs.events_for_job(&job.id, 100).await.unwrap()
}

/// Ready, nobody's, the edge gone and with it the station request the claim
/// was made under, as every release leaves them; why on the step, the wait kept, and one
/// state event holding all of it. The same return again writes nothing and
/// answers the record that stands.
async fn once<R: JobsRepository + 'static>(jobs: Arc<R>, pool: Option<&sqlx::PgPool>) {
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    let app = app(jobs.clone());
    let before = events(jobs.as_ref(), pool, &job).await.len();
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");

    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Ready);
    assert_eq!(stored.assignee_id, None);
    assert!(stored.metadata.get("agent_run").is_none());
    assert!(stored.metadata.get("claim_request").is_none());
    assert_eq!(stored.metadata[KEY], returned(RUN)["record"]);
    assert_eq!(stored.metadata["waiting_on"], "another packet");
    assert_eq!(stored.metadata["waiting_why"], "its part lands first");

    let log = events(jobs.as_ref(), pool, &job).await;
    let moved: Vec<_> = log[before..]
        .iter()
        .filter(|event| event.kind == "jobs.step.updated")
        .collect();
    assert_eq!(moved.len(), 1, "one commit: {moved:?}");
    assert_eq!(moved[0].payload["status"], "ready");
    assert_eq!(moved[0].payload["metadata"][KEY]["from_run"], RUN);

    let after = log.len();
    let mut again = returned(RUN);
    again["record"]["at"] = json!("2026-12-17T11:15:00Z");
    let (status, answer) = give_back(&app, &job, &step, &again).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["outcome"], "already_returned");
    assert_eq!(answer["record"], returned(RUN)["record"]);
    assert_eq!(events(jobs.as_ref(), pool, &job).await.len(), after);
}

/// The old run's return arriving after a newer claim moves nothing: the
/// newer run keeps the step. It is answered as a replay only when the
/// record that stands is this run's own, not another's.
async fn late<R: JobsRepository + 'static>(jobs: Arc<R>, pool: Option<&sqlx::PgPool>) {
    let app = app(jobs.clone());
    const ANOTHER_RUN: &str = "cccccccc-3333-4333-8333-333333333333";
    for recorded in [ANOTHER_RUN, RUN] {
        let given_back_before = recorded == RUN;
        let (job, step) = seed(jobs.as_ref(), NEWER_RUN).await;
        let uri = format!("/api/jobs/{}/steps/{}/metadata", job.id, step.id);
        let first = json!({ KEY: returned(recorded)["record"] });
        let (status, answer) = send(&app, "PATCH", uri, &first).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
        let step = jobs.get_step(&step.id).await.unwrap().unwrap();
        let before = events(jobs.as_ref(), pool, &job).await.len();
        let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
        if given_back_before {
            assert_eq!(status, StatusCode::OK, "{answer}");
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{answer}");
            assert_eq!(answer["code"], "step_changed", "{answer}");
        }
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(stored.status, StepStatus::Active);
        assert_eq!(stored.assignee_id.as_deref(), Some("agent-claude"));
        assert_eq!(stored.metadata, step.metadata);
        assert_eq!(events(jobs.as_ref(), pool, &job).await.len(), before);
    }
}

/// A step that still names the run but is nobody's claim (a run filed and
/// not yet claimed) keeps the holder it is waiting for.
async fn unclaimed<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let (job, _) = seed(jobs.as_ref(), RUN).await;
    let mut step = Step::new(job.id, "task", "Build the change", 1);
    step.status = StepStatus::Ready;
    step.assignee_id = Some("agent-codex".into());
    step.metadata = json!({ "agent_run": RUN });
    jobs.add_step(&step).await.unwrap();
    let app = app(jobs.clone());
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.assignee_id.as_deref(), Some("agent-codex"));
    assert_eq!(stored.metadata, step.metadata);
}

/// A return that names no run of its own, a key no reader of an ended
/// claim looks under, or a record of another run is refused unread.
async fn malformed<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    let app = app(jobs.clone());
    for (field, value) in [
        ("run", json!(" ")),
        ("record_key", json!("agent_model")),
        ("record", json!({ "from_run": NEWER_RUN })),
        ("record", json!("freed")),
        (
            "record",
            json!({ "from_run": RUN, "report": "x".repeat(33 * 1024) }),
        ),
    ] {
        let mut body = returned(RUN);
        body[field] = value;
        let (status, answer) = give_back(&app, &job, &step, &body).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}: {answer}"
        );
    }
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
    assert_eq!(stored.metadata, step.metadata);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ended_runs_step_goes_back_once_in_one_commit() {
    let db = TestDb::new().await;
    once(Arc::new(InMemoryJobs::new()), None).await;
    once(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Some(&db.pool),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_return_from_the_old_run_moves_nothing() {
    let db = TestDb::new().await;
    late(Arc::new(InMemoryJobs::new()), None).await;
    late(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Some(&db.pool),
    )
    .await;
    unclaimed(Arc::new(InMemoryJobs::new())).await;
    unclaimed(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_return_that_names_no_claim_is_refused() {
    let db = TestDb::new().await;
    malformed(Arc::new(InMemoryJobs::new())).await;
    malformed(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}

/// Nothing of the return stands when its event cannot be recorded: the
/// step is still the claim it was, its edge on it, for the next firing.
#[tokio::test(flavor = "multi_thread")]
async fn a_return_whose_event_is_not_recorded_leaves_the_whole_claim() {
    let db = TestDb::new().await;
    let jobs = Arc::new(PgJobs::for_fixture(db.pool.clone()));
    let (job, step) = seed(jobs.as_ref(), RUN).await;
    sqlx::query("CREATE FUNCTION refuse_return_outbox() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'isolated outbox failure'; END $$")
        .execute(&db.pool).await.unwrap();
    sqlx::query("CREATE TRIGGER refuse_return_outbox BEFORE INSERT ON event_outbox FOR EACH ROW EXECUTE FUNCTION refuse_return_outbox()")
        .execute(&db.pool).await.unwrap();
    let app = app(jobs.clone());
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!(stored.status, StepStatus::Active);
    assert_eq!(stored.metadata, step.metadata);

    sqlx::query("DROP TRIGGER refuse_return_outbox ON event_outbox")
        .execute(&db.pool)
        .await
        .unwrap();
    let (status, answer) = give_back(&app, &job, &step, &returned(RUN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
}

const CAR: &str = "ship-a-change";

/// A step of a packet of `kind` as `status`, held by or named to
/// agent-claude-b, carrying `metadata`.
async fn seed_held<R: JobsRepository>(
    jobs: &R,
    kind: &str,
    status: StepStatus,
    metadata: Value,
) -> (Job, Step) {
    let job = Job::new(
        kind,
        Subject::new("custom", "bosspipeline"),
        "A car waiting for its review",
        "emp-owner",
        Priority::Urgent,
        NaiveDate::from_ymd_opt(2026, 12, 25).unwrap(),
    );
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Review the change", 1);
    step.status = status;
    step.assignee_id = Some("agent-claude-b".into());
    step.metadata = metadata;
    jobs.add_step(&step).await.unwrap();
    (job, step)
}

/// A review carrying none of the metadata a return is judged on.
fn bare() -> Value {
    json!({ "agent_profile": "reviewer" })
}

/// A held car's review as a repaired round leaves it, on the run whose
/// verdict the release door reads.
fn repaired() -> Value {
    json!({
        "agent_profile": "reviewer", "agent_run": RUN, "hold": "trust boundary",
        "hold_sha": "b",
        "nomination_requested": { "assignee_id": "agent-claude-b", "at": "2026-12-25T09:00:00Z" },
        "verdict_marked": { "run": RUN, "verdict": "changes" },
    })
}

/// A review carrying every one of them.
fn full() -> Value {
    let mut all = repaired();
    all["releaser"] = json!("agent-codex");
    all["operator_stop"] = json!({ "why": "look first" });
    all["returned_to_station"] = json!({ "reason": "unclaimed" });
    all["resource_claim"] = json!({ "id": "held" });
    all
}

/// Every fact a return states of its step, as this reader sees it.
fn judged(step: &Step) -> Value {
    let read = |pointer: &str| step.metadata.pointer(pointer).cloned();
    json!({
        "status": step.status, "holder": step.assignee_id,
        "nomination_requested": read("/nomination_requested"),
        "agent_run": read("/agent_run"), "verdict_marked": read("/verdict_marked"),
        "hold_sha": read("/hold_sha"), "hold": read("/hold"),
        "releaser": read("/releaser"), "operator_stop": read("/operator_stop"),
        "returned_to_station": read("/returned_to_station"),
        "resource_claim_id": read("/resource_claim/id"),
    })
}

fn review_return(judged: Value) -> Value {
    json!({
        "judged": judged, "returned_to_station": { "reason": "repaired" },
        "lapsed": { "rule": "changes-repaired" },
    })
}

/// `step` after another writer moved `fact`; to nothing, when `gone`.
fn moved(step: &Step, fact: &str, gone: bool) -> Step {
    let mut step = step.clone();
    let metadata = step.metadata.as_object_mut().unwrap();
    match fact {
        "status" if step.status == StepStatus::Active => step.status = StepStatus::Ready,
        "status" => step.status = StepStatus::Active,
        "holder" => step.assignee_id = Some("agent-claude".into()),
        "resource_claim_id" if gone => drop(metadata.remove("resource_claim")),
        "resource_claim_id" => {
            metadata.insert("resource_claim".into(), json!({ "id": "newer" }));
        }
        key if gone => drop(metadata.remove(key)),
        key => {
            metadata.insert(key.into(), json!("moved"));
        }
    }
    step
}

/// The return of `step` with this body is answered `expected`, naming
/// `why`, and the step stands as `stored`.
async fn refused<R: JobsRepository + 'static>(
    jobs: &Arc<R>,
    stored: &Step,
    body: &Value,
    expected: StatusCode,
    why: &str,
) {
    let uri = format!(
        "/api/jobs/{}/steps/{}/return-claim",
        stored.job_id, stored.id
    );
    let (sent, answer) = send(&app(jobs.clone()), "POST", uri, body).await;
    assert_eq!(sent, expected, "{why}: {answer} to {body}");
    assert!(answer.to_string().contains(why), "names {why}: {answer}");
    let race = expected == StatusCode::CONFLICT;
    assert_eq!(answer["code"] == "step_changed", race, "{why}: {answer}");
    let now = jobs.get_step(&stored.id).await.unwrap().unwrap();
    assert_eq!(
        (now.status, &now.assignee_id, &now.metadata),
        (stored.status, &stored.assignee_id, &stored.metadata),
        "{why}: nothing is written"
    );
}

/// THE FENCE, FACT BY FACT (review a3ecf73f F2). Each is refused by name
/// when it is left out, when it is stated absent and is not, when it moved
/// after it was read, and when it went away. The rows are the type's own
/// fields, so a fact added to it is judged here.
async fn each_fact<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let omitted = StatusCode::UNPROCESSABLE_ENTITY;
    let changed = StatusCode::CONFLICT;
    let fields = json!(ReviewJudged::read(StepStatus::Ready, None, &json!({})));
    let facts: Vec<&String> = fields.as_object().unwrap().keys().collect();
    assert_eq!(facts.len(), 11, "{facts:?}");
    for (metadata, status) in [
        (full(), StepStatus::Active),
        (full(), StepStatus::Ready),
        (bare(), StepStatus::Active),
        (bare(), StepStatus::Ready),
    ] {
        let (_, step) = seed_held(jobs.as_ref(), CAR, status, metadata).await;
        let read = judged(&step);
        for fact in &facts {
            let fact = fact.as_str();
            let mut without = read.clone();
            assert!(without.as_object_mut().unwrap().remove(fact).is_some());
            refused(&jobs, &step, &review_return(without), omitted, fact).await;

            if !read[fact].is_null() {
                let mut absent = read.clone();
                absent[fact] = Value::Null;
                // A step is always in some state and held by somebody.
                let answer = match fact {
                    "status" | "holder" => omitted,
                    _ => changed,
                };
                refused(&jobs, &step, &review_return(absent), answer, fact).await;
            }

            let carried = !matches!(fact, "status" | "holder") && !read[fact].is_null();
            for gone in [false, true].into_iter().take(1 + usize::from(carried)) {
                let mut newer = moved(&step, fact, gone);
                if fact == "resource_claim_id" {
                    // Only the server's own claim and exit move that key on
                    // a stored row, so the moved row is another step.
                    newer.id = StepId::new();
                    jobs.add_step(&newer).await.unwrap();
                } else {
                    jobs.update_step(&newer).await.unwrap();
                }
                refused(&jobs, &newer, &review_return(read.clone()), changed, fact).await;
            }
            jobs.update_step(&step).await.unwrap();
        }
    }
}

/// A body that is no whole return is refused by the part that is wrong:
/// no judgement, one under another name, the shape that stated only the
/// holder and left the rest to a header, or a record that is none.
async fn no_return<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let (_, step) = seed_held(jobs.as_ref(), CAR, StepStatus::Active, repaired()).await;
    let whole = review_return(judged(&step));
    let with = |pointer: &str, key: &str, to: Option<Value>| {
        let mut body = whole.clone();
        let part = body.pointer_mut(pointer).unwrap().as_object_mut().unwrap();
        match to {
            Some(value) => part.insert(key.into(), value),
            None => part.remove(key),
        };
        body
    };
    let huge = json!({ "reason": "x".repeat(33 * 1024) });
    for (body, why) in [
        (with("", "judged", None), "judged"),
        (with("", "judged", Some(json!({}))), "status"),
        (with("/judged", "station", Some(Value::Null)), "station"),
        (
            with("/judged", "status", Some(json!("completed"))),
            "judged.status",
        ),
        (with("/judged", "holder", Some(json!(" "))), "judged.holder"),
        (with("", "lapsed", None), "lapsed"),
        (with("", "lapsed", Some(json!("freed"))), "lapsed"),
        (
            with("", "returned_to_station", Some(huge)),
            "returned_to_station",
        ),
        (with("", "record_key", Some(json!(KEY))), "judged"),
    ] {
        refused(&jobs, &step, &body, StatusCode::UNPROCESSABLE_ENTITY, why).await;
    }
    let older = json!({
        "status": "active", "holder": "agent-claude-b",
        "returned_to_station": {}, "lapsed": {},
    });
    let header = json!({ "agent_run": RUN });
    let uri = format!("/api/jobs/{}/steps/{}/return-claim", step.job_id, step.id);
    let (sent, answer) = send_judged(&app(jobs.clone()), "POST", uri, &older, Some(&header)).await;
    assert_eq!(sent, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
    let now = jobs.get_step(&step.id).await.unwrap().unwrap();
    assert_eq!((now.status, now.metadata), (step.status, step.metadata));
}

/// Only a car's review goes back so. Another packet's reviewer step, and
/// a car's other steps, are refused though every fact agrees; its review
/// before it lands, the one owed after, and one that only declares the
/// predicate are each returned.
async fn only_a_review<R: JobsRepository + 'static>(jobs: Arc<R>) {
    let reviewer = || json!({ "agent_profile": "reviewer" });
    for (kind, slug, metadata, is_one) in [
        ("backlog-item", "review", reviewer(), false),
        (CAR, "build", json!({ "agent_profile": "builder" }), false),
        (
            CAR,
            "release",
            json!({ "eligibility": ["not-the-reviewer"] }),
            false,
        ),
        (CAR, "proven", json!({}), false),
        (CAR, "review", reviewer(), true),
        (CAR, "landed-review", reviewer(), true),
        (
            CAR,
            "review",
            json!({ "eligibility": ["not-latest-editor"] }),
            true,
        ),
    ] {
        for status in [StepStatus::Active, StepStatus::Ready] {
            let (_, mut step) = seed_held(jobs.as_ref(), kind, status, metadata.clone()).await;
            step.spec_slug = Some(slug.into());
            jobs.update_step(&step).await.unwrap();
            let body = review_return(judged(&step));
            if is_one {
                let uri = format!("/api/jobs/{}/steps/{}/return-claim", step.job_id, step.id);
                let (sent, answer) = send(&app(jobs.clone()), "POST", uri, &body).await;
                assert_eq!(sent, StatusCode::NO_CONTENT, "{kind} {slug}: {answer}");
            } else {
                let why = "not a car's review";
                refused(&jobs, &step, &body, StatusCode::UNPROCESSABLE_ENTITY, why).await;
            }
        }
    }
}

/// A claimed or a named review goes back in one commit: nobody's, its
/// nomination off, its run edge, mark and hold kept. Sent again it is
/// refused, for the step is no longer the one judged.
async fn a_review<R: JobsRepository + 'static>(jobs: Arc<R>, pool: Option<&sqlx::PgPool>) {
    let app = app(jobs.clone());
    for status in [StepStatus::Active, StepStatus::Ready] {
        let (job, step) = seed_held(jobs.as_ref(), CAR, status, repaired()).await;
        let before = events(jobs.as_ref(), pool, &job).await.len();
        let body = review_return(judged(&step));
        let (sent, answer) = give_back(&app, &job, &step, &body).await;
        assert_eq!(sent, StatusCode::NO_CONTENT, "{answer}");
        let stored = jobs.get_step(&step.id).await.unwrap().unwrap();
        assert_eq!(
            (stored.status, &stored.assignee_id),
            (StepStatus::Ready, &None)
        );
        let mut left = repaired();
        left.as_object_mut().unwrap().remove("nomination_requested");
        left["returned_to_station"] = body["returned_to_station"].clone();
        left["lapsed"] = body["lapsed"].clone();
        assert_eq!(stored.metadata, left);
        let log = events(jobs.as_ref(), pool, &job).await;
        let moved: Vec<_> = log[before..]
            .iter()
            .filter(|event| event.kind == "jobs.step.updated")
            .collect();
        assert_eq!(moved.len(), 1, "one commit: {moved:?}");
        assert_eq!(moved[0].payload["metadata"], stored.metadata);

        let (sent, answer) = give_back(&app, &job, &step, &body).await;
        assert_eq!(sent, StatusCode::CONFLICT, "{answer}");
        assert_eq!(answer["code"], "step_changed", "{answer}");
        assert_eq!(events(jobs.as_ref(), pool, &job).await.len(), log.len());
    }

    // The acquisition stated is the one the exit gives up: a claim holding
    // pool units passes the refusal a write that names none meets.
    let mut billed = repaired();
    billed["resource_claim"] = json!({ "id": "held" });
    let (job, step) = seed_held(jobs.as_ref(), CAR, StepStatus::Active, billed).await;
    let (_, answer) = give_back(&app, &job, &step, &review_return(judged(&step))).await;
    let exit = json!({ "text": boss_jobs::flow_resources::EXIT_REFUSAL });
    assert!(
        answer != exit && answer["code"] != "step_changed",
        "{answer}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_review_goes_back_in_one_commit_and_keeps_its_run() {
    let db = TestDb::new().await;
    a_review(Arc::new(InMemoryJobs::new()), None).await;
    a_review(
        Arc::new(PgJobs::for_fixture(db.pool.clone())),
        Some(&db.pool),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviews_return_states_every_fact_it_was_judged_on() {
    let db = TestDb::new().await;
    each_fact(Arc::new(InMemoryJobs::new())).await;
    each_fact(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
    no_return(Arc::new(InMemoryJobs::new())).await;
    no_return(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_cars_review_takes_a_reviews_return() {
    let db = TestDb::new().await;
    only_a_review(Arc::new(InMemoryJobs::new())).await;
    only_a_review(Arc::new(PgJobs::for_fixture(db.pool.clone()))).await;
}
