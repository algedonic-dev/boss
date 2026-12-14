//! A packet over its budget can use the repair door (backlog 4f8783fb,
//! design 6ab85352 point 5): `POST /api/jobs/{id}/externalise` swaps
//! named metadata values for references to exactly their bytes, in one
//! recorded event, and the packet takes ordinary writes again.
//!
//! Through the real router over BOTH adapters. The server has no file
//! store: what it judges is each reference's hash against the value on
//! the row it has locked, so the references here are the ones a writer
//! that had stored those bytes would send.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::{
    actor::ActorId,
    event::Event,
    evidence::{Encoding, EvidenceRef, JSON_MIME, sha256_hex},
    job::{Job, JobStatus, Priority, Step, StepStatus, Subject},
    port::EventBus,
    publisher::{DomainPublisher, EventStamp},
};
use boss_events::outbox::encoded_len;
use boss_jobs::externalise::Survey;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::packet_budget::{BOUND, BUDGET, WARN_AT};
use boss_jobs::port::JobsError;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{
    InMemoryJobs, InMemoryWorkflows, JobsRepository, PgJobs, PgWorkflows, WorkflowRegistry,
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::{DateTime, Timelike, Utc};
use http_body_util::BodyExt;
use serde_json::{Map, Value, json};
use tower::ServiceExt;

const KIND: &str = "evidence-heavy";
/// The refused write of 2026-10-15 on 6cd6c935, as it was recorded.
const SPECIMEN: usize = 983_662;
const AGENT: &str = r#"{"id":"agent-test","role":"platform-admin","access_tier":"user","territory_account_ids":[],"direct_report_ids":[]}"#;
const READER: &str = r#"{"id":"emp-reader","role":"reader","access_tier":"user","territory_account_ids":[],"direct_report_ids":[]}"#;
const NOBODY: &str = r#"{"id":"emp-nobody","role":"none","access_tier":"user","territory_account_ids":[],"direct_report_ids":[]}"#;

fn protocol() -> WorkflowSpec {
    WorkflowSpec {
        metadata_schema: json!({
            "properties": {"declared": {"type": "string"}},
            "immutable_fields": ["sealed"],
        }),
        ..WorkflowSpec::platform_seed(
            KIND,
            "Evidence heavy",
            "platform",
            vec!["custom".into()],
            vec![
                StepSpec {
                    title: "work".into(),
                    kind: "task".into(),
                    ready_when: "true".into(),
                    ..Default::default()
                },
                StepSpec {
                    title: "finish".into(),
                    kind: "task".into(),
                    ready_when: "steps.work.done AND job.metadata.questions.0.anchor = \"Q1\""
                        .into(),
                    terminal: Some(Terminal {
                        outcome: "done".into(),
                    }),
                    ..Default::default()
                },
            ],
        )
    }
}

fn day() -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
}

fn stamp() -> EventStamp {
    stamp_at(Utc::now())
}

/// `now` at the last nanosecond of its second, as the door measures
/// (`externalise::at_widest`): a stamp encodes 0, 3, 6 or 9 fraction
/// digits, so an event stamped on a whole microsecond was 3 bytes short
/// of the recorded size and a gate went red (backlog 238970a5).
fn stamp_at(now: DateTime<Utc>) -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("test".into()))
        .with_timestamp(now.with_nanosecond(999_999_999).unwrap())
}

fn updated(job: &Job) -> usize {
    encoded_len(&stamp().event(
        boss_jobs::events::JOB_UPDATED,
        serde_json::to_value(job).unwrap(),
    ))
    .unwrap()
}

struct App {
    router: axum::Router,
    jobs: Arc<dyn JobsRepository>,
}

fn app<R: JobsRepository + 'static>(jobs: Arc<R>, kinds: Arc<dyn WorkflowRegistry>) -> App {
    let mut policy = FakePolicyClient::builder();
    for action in [Action::Read, Action::Update] {
        policy = policy.allow("platform-admin", action, Resource::job(), Scope::All);
    }
    let policy: Arc<dyn PolicyClient> = Arc::new(
        policy
            .allow("reader", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus.clone() as Arc<dyn EventBus>, "jobs");
    App {
        router: router(JobsApiState {
            kind_registry: Some(kinds),
            ..JobsApiState::minimal(
                jobs.clone(),
                bus,
                publisher,
                policy,
                Arc::new(boss_clock_client::WallClockClient),
            )
        }),
        jobs,
    }
}

fn in_memory() -> App {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(protocol()).unwrap();
    let kinds: Arc<dyn WorkflowRegistry> = kinds;
    app(
        Arc::new(InMemoryJobs::new().with_workflows(kinds.clone())),
        kinds,
    )
}

async fn postgres(db: &TestDb) -> App {
    let kinds = PgWorkflows::for_fixture(db.pool.clone());
    let stats = kinds
        .bootstrap_reconcile(
            &[protocol()],
            &ActorId::Automation("bootstrap-reconciler".into()),
            chrono::Utc::now(),
        )
        .await
        .expect("seed the protocol");
    assert_eq!(stats.inserted, 1, "{stats:?}");
    app(Arc::new(PgJobs::new(db.pool.clone())), Arc::new(kinds))
}

async fn send(app: &App, user: &str, method: &str, id: &Job, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/jobs/{}/externalise", id.id))
        .header("content-type", "application/json")
        .header("x-boss-user", user)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (status, body)
}

async fn externalise(app: &App, job: &Job, references: Value) -> (StatusCode, Value) {
    send(app, AGENT, "POST", job, json!({ "references": references })).await
}

/// The reference a writer that stored `value` holds: its json-v1 bytes.
fn reference_to(value: &Value) -> Value {
    let bytes = serde_json::to_vec(value).unwrap();
    EvidenceRef {
        file_id: uuid::Uuid::new_v4(),
        sha256: sha256_hex(&bytes),
        size_bytes: bytes.len() as u64,
        mime: JSON_MIME.into(),
        encoding: Encoding::JsonV1,
    }
    .to_value()
}

fn shape(metadata: Value) -> Job {
    let mut job = Job::new(
        KIND,
        Subject::new("custom", "fixture"),
        "Evidence-heavy",
        "agent-test",
        Priority::Standard,
        day(),
    );
    job.status = JobStatus::Open;
    job.opened_at = Some("2026-12-01T05:00:00Z".parse().unwrap());
    job.metadata = metadata;
    job
}

/// A packet recorded whole, as the jobs API records it.
async fn recorded(app: &App, job: Job) -> Job {
    let created = stamp().event(
        boss_jobs::events::JOB_CREATED,
        serde_json::to_value(&job).unwrap(),
    );
    app.jobs
        .create_job_at(&job, chrono::Utc::now(), &[created])
        .await
        .expect("admitted");
    job
}

async fn stored(app: &App, job: &Job) -> Job {
    app.jobs.get_job(&job.id).await.unwrap().unwrap()
}

async fn note(app: &App, job: &Job, value: &str) -> Result<Job, JobsError> {
    let mut patch = Map::new();
    patch.insert("note".into(), json!(value));
    app.jobs
        .merge_job_metadata_at(&job.id, &patch, None, &stamp())
        .await
}

/// 6cd6c935's shape: single values of 146,766 / 94,561 / 83,526 bytes and
/// more, padded so that the one write adding `note` encodes to exactly
/// the recorded 983,662 bytes.
fn specimen(note: &str) -> Job {
    let mut metadata = json!({"kept": true, "pad": ""});
    for (i, bytes) in [146_766, 94_561, 83_526, 76_102, 73_139, 72_904]
        .into_iter()
        .enumerate()
    {
        metadata[format!("receipt_{i}")] = json!({"é": "\u{e9}".repeat(bytes / 2)});
    }
    let mut job = shape(metadata);
    let mut noted = job.clone();
    noted.metadata["note"] = json!(note);
    let pad = "p".repeat(SPECIMEN - updated(&noted));
    job.metadata["pad"] = json!(pad);
    noted.metadata["pad"] = json!(pad);
    assert_eq!(updated(&noted), SPECIMEN, "fixture: the recorded size");
    job
}

/// The specimen is refused at its recorded size whatever instant the
/// write is stamped at, a fraction that encodes short included.
#[tokio::test(flavor = "multi_thread")]
async fn the_specimen_is_its_recorded_size_at_every_instant() {
    let app = in_memory();
    let a_note = "n".repeat(700);
    let job = recorded(&app, specimen(&a_note)).await;
    let patch = Map::from_iter([("note".to_string(), json!(a_note))]);
    let mut refused_at = Vec::new();
    for at in [
        "2026-12-14T09:53:46Z",
        "2026-12-14T09:53:46.156Z",
        "2026-12-14T09:53:46.156545Z",
        "2026-12-14T09:53:46.156545881Z",
    ] {
        let stamp = stamp_at(at.parse().unwrap());
        match app
            .jobs
            .merge_job_metadata_at(&job.id, &patch, None, &stamp)
            .await
        {
            Err(JobsError::OverBudget(r)) => refused_at.push(r.event_bytes),
            other => panic!("the specimen refuses at {at}: {other:?}"),
        }
    }
    assert_eq!(refused_at, [SPECIMEN; 4]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_recorded_specimen_is_refused_then_repaired_and_replays() {
    let db = TestDb::new().await;
    let app = postgres(&db).await;
    let a_note = "n".repeat(700);
    let job = recorded(&app, specimen(&a_note)).await;
    let step = Step::new(job.id, "task", "work", 0);
    app.jobs
        .add_step_at(
            &step,
            chrono::Utc::now(),
            &[stamp().event(
                boss_jobs::events::STEP_CREATED,
                serde_json::to_value(&step).unwrap(),
            )],
        )
        .await
        .unwrap();

    // THE CAUSE: a short note, refused at the recorded size.
    match note(&app, &job, &a_note).await {
        Err(JobsError::OverBudget(r)) => {
            assert!(r.over_bound, "{r}");
            assert_eq!(r.event_bytes, SPECIMEN, "{r}");
        }
        other => panic!("the specimen refuses: {other:?}"),
    }

    // The survey names the values, largest first.
    let (status, body) = send(&app, AGENT, "GET", &job, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let survey: Survey = serde_json::from_value(body).unwrap();
    let live = stored(&app, &job).await;
    let keys: Vec<&str> = survey.movable.iter().map(|m| m.key.as_str()).collect();
    assert!(keys.contains(&"receipt_0"), "{keys:?}");
    assert!(
        survey.movable.windows(2).all(|w| w[0].bytes >= w[1].bytes),
        "largest first: {keys:?}"
    );
    for m in &survey.movable {
        let bytes = serde_json::to_vec(&live.metadata[&m.key]).unwrap();
        assert_eq!((m.bytes, &m.sha256), (bytes.len(), &sha256_hex(&bytes)));
    }
    let mut references = Map::new();
    for key in ["pad", "receipt_0", "receipt_1"] {
        references.insert(key.into(), reference_to(&live.metadata[key]));
    }
    // The prediction a writer stops on is the row's own arithmetic.
    let saves: usize = survey
        .movable
        .iter()
        .filter(|m| references.contains_key(&m.key))
        .map(|m| m.saves)
        .sum();

    let (status, body) = externalise(&app, &job, Value::Object(references.clone())).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the budget never refuses the repair: {body}"
    );
    assert_eq!(body["moved"], json!(["pad", "receipt_0", "receipt_1"]));
    let left = stored(&app, &job).await;
    assert_eq!(
        body["event_bytes"].as_u64().unwrap() as usize,
        survey.event_bytes - saves
    );
    assert!(survey.event_bytes - saves < WARN_AT, "{body}");
    for (key, reference) in &references {
        assert_eq!(&left.metadata[key], reference);
    }
    assert_eq!(left.metadata["receipt_2"], live.metadata["receipt_2"]);
    assert_eq!(left.metadata["kept"], json!(true));

    // A retry of the same call writes nothing.
    let (status, body) = externalise(&app, &job, Value::Object(references.clone())).await;
    assert_eq!(
        (status, &body["moved"]),
        (StatusCode::OK, &json!([])),
        "{body}"
    );

    // ORDINARY WRITES: the note, a step transition, the close.
    note(&app, &job, &a_note).await.expect("the note lands");
    let mut done = app.jobs.get_step(&step.id).await.unwrap().unwrap();
    done.status = StepStatus::Completed;
    app.jobs
        .update_step_at(
            &done,
            chrono::Utc::now(),
            &[stamp().event(
                boss_jobs::events::STEP_UPDATED,
                serde_json::to_value(&done).unwrap(),
            )],
        )
        .await
        .expect("the step moves");
    let markers = |_: &Job| -> Vec<Event> { Vec::new() };
    let mut outcome = Map::new();
    outcome.insert("outcome".into(), json!("done"));
    app.jobs
        .close_job_at(&job.id, day(), &outcome, &stamp(), &markers)
        .await
        .expect("the close lands")
        .expect("it was open");
    let closed = stored(&app, &job).await;
    assert_eq!(closed.status, JobStatus::Closed);

    // ONE event for the move, in its place, naming what it moved.
    let bus: Arc<dyn EventBus> = RecordingEventBus::new();
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 500)
        .await
        .expect("relay drain");
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM audit_log WHERE payload->>'id' = $1 ORDER BY id")
            .bind(job.id.to_string())
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        kinds,
        [
            "jobs.job.created",
            "jobs.job.evidence_externalised",
            "jobs.job.updated",
            "jobs.job.updated",
        ]
    );
    let event: Value = sqlx::query_scalar("SELECT payload FROM audit_log WHERE kind = $1")
        .bind(boss_jobs::events::JOB_EVIDENCE_EXTERNALISED)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(event["_actor"], json!("agent-test"), "who moved it");
    assert_eq!(
        event[boss_jobs::externalise::MOVED_KEY],
        json!(["pad", "receipt_0", "receipt_1"])
    );

    // Every original is in the log still, and is what its reference names.
    let first: Value =
        sqlx::query_scalar("SELECT payload FROM audit_log WHERE kind = 'jobs.job.created'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    for (key, reference) in &references {
        EvidenceRef::from_value(reference)
            .unwrap()
            .unwrap()
            .verify(&serde_json::to_vec(&first["metadata"][key]).unwrap())
            .unwrap_or_else(|e| panic!("{key}: {e}"));
        assert_eq!(first["metadata"][key], live.metadata[key]);
    }

    // FULL REPLAY reproduces the bounded row.
    let report = boss_jobs::rebuild_jobs_and_steps(&db.pool)
        .await
        .expect("rebuild");
    assert_eq!(report.externalisations_unverified, 0, "{report}");
    assert_eq!(stored(&app, &job).await, closed);
}

/// Every refusal, on one adapter: the answer, and nothing written.
async fn the_refusals(app: &App) {
    let big = |c: &str, bytes: usize| json!(c.repeat(bytes));
    let over = || {
        shape(json!({
            "bulk": "e".repeat(WARN_AT),
            "other": "o".repeat(40_000),
            "declared": "d".repeat(2_000),
            "questions": [{"anchor": "Q1", "proposal": "q".repeat(2_000)}],
            "corrections": ["c".repeat(2_000)],
            "regate_receipt": "r".repeat(2_000),
            "handoff": "h".repeat(2_000),
            "handoff_20261123T1405Z": "h".repeat(2_000),
            "david_order_20261124T171058Z": "o".repeat(2_000),
            "decided_2026-11-13_6ab85352": "d".repeat(2_000),
            "gate_settlement_b2cf8d80-cc28-4345-bce4-c038e8fcd2f9": "g".repeat(2_000),
            "occurrence_log": ["l".repeat(2_000)],
            "_stamp": "s".repeat(2_000),
            "scratch.notes": "n".repeat(2_000),
            "small": "s".repeat(1_000),
        }))
    };
    let job = recorded(app, shape(json!({}))).await;
    // `sealed` enters through the one door that may bind it; the rest is
    // an ordinary packet's growth.
    let bind = serde_json::from_value(json!({
        "contract_version": 1,
        "idempotency_key": uuid::Uuid::new_v4(),
        "expected": {"sealed": {"present": false}},
        "patch": {"sealed": "s".repeat(2_000)},
        "immutable_keys": ["sealed"],
    }))
    .unwrap();
    app.jobs
        .conditional_job_metadata_at(&job.id, &bind, None, &stamp())
        .await
        .expect("bound");
    app.jobs
        .merge_job_metadata_at(
            &job.id,
            over().metadata.as_object().unwrap(),
            None,
            &stamp(),
        )
        .await
        .expect("it grew while it could");
    let row = stored(app, &job).await;
    let of = |key: &str| reference_to(&row.metadata[key]);
    let events = app.jobs.events_for_job(&job.id, 100).await.unwrap().len();

    // Keys the door never moves, whoever asks.
    for key in [
        "declared",
        "sealed",
        "questions",
        "corrections",
        "regate_receipt",
        "handoff",
        "handoff_20261123T1405Z",
        "david_order_20261124T171058Z",
        "decided_2026-11-13_6ab85352",
        "gate_settlement_b2cf8d80-cc28-4345-bce4-c038e8fcd2f9",
        "occurrence_log",
        "_stamp",
        "scratch.notes",
        "small",
    ] {
        // Beside a key it would move: one refusal moves neither.
        let (status, body) =
            externalise(app, &job, json!({key: of(key), "bulk": of("bulk")})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{key}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains(key),
            "{key}: {body}"
        );
    }
    // A reference to other bytes, a key the row does not hold, and a
    // value that is no reference at all.
    for (references, expected) in [
        (
            json!({"bulk": reference_to(&big("x", WARN_AT))}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"absent": reference_to(&big("x", 4_000))}),
            StatusCode::CONFLICT,
        ),
        (
            json!({"bulk": "a smaller value"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!({"bulk": null}), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({}), StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let (status, body) = externalise(app, &job, references.clone()).await;
        assert_eq!(status, expected, "{references}: {body}");
    }
    // A body that is not one, an unnamed caller, and one with no Update.
    let sent = json!({"references": {"bulk": of("bulk")}});
    for (user, body, expected) in [
        (
            AGENT,
            json!({"bulk": of("bulk")}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (READER, sent.clone(), StatusCode::FORBIDDEN),
        (NOBODY, sent.clone(), StatusCode::FORBIDDEN),
    ] {
        let (status, answer) = send(app, user, "POST", &job, body).await;
        assert_eq!(status, expected, "{user}: {answer}");
    }
    let anonymous = AGENT.replace("agent-test", boss_policy_client::User::ANONYMOUS_ID);
    let (status, _) = send(app, &anonymous, "POST", &job, sent.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(app, NOBODY, "GET", &job, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = send(app, AGENT, "POST", &shape(json!({})), sent).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(stored(app, &job).await, row, "nothing was written");
    assert_eq!(
        app.jobs.events_for_job(&job.id, 100).await.unwrap().len(),
        events,
        "and nothing recorded"
    );

    // The survey, which a reader may ask, says the same of every key.
    let (status, body) = send(app, READER, "GET", &job, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let survey: Survey = serde_json::from_value(body).unwrap();
    let movable: Vec<&str> = survey.movable.iter().map(|m| m.key.as_str()).collect();
    assert_eq!(movable, ["bulk", "other"]);
    let held: Vec<&str> = survey.held.iter().map(|h| h.key.as_str()).collect();
    assert_eq!(
        held,
        [
            "_immutable_metadata",
            "_stamp",
            "corrections",
            "david_order_20261124T171058Z",
            "decided_2026-11-13_6ab85352",
            "declared",
            "gate_settlement_b2cf8d80-cc28-4345-bce4-c038e8fcd2f9",
            "handoff",
            "handoff_20261123T1405Z",
            "occurrence_log",
            "questions",
            "regate_receipt",
            "scratch.notes",
            "sealed",
        ]
    );

    // A packet under half the bound does not need the repair.
    let light = recorded(app, shape(json!({"bulk": "e".repeat(80_000)}))).await;
    let (status, body) = externalise(
        app,
        &light,
        json!({"bulk": reference_to(&light.metadata["bulk"])}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(stored(app, &light).await.metadata, light.metadata);
}

/// Concurrent writers, on one adapter. The hash against the locked row is
/// the guard: a moved value refuses, an unrelated key survives.
async fn the_concurrent_writers(app: &App) {
    // Over the bound itself — 044b189b's shape, which no ordinary write
    // could shrink without carrying the row it could not carry.
    let mut over = shape(json!({"bulk": "e".repeat(BOUND), "kept": "before"}));
    app.jobs.create_job(&over).await.unwrap();
    let stale = reference_to(&over.metadata["bulk"]);
    assert!(updated(&over) > BOUND);

    // An unrelated key moves between the read and the write: kept.
    over.metadata["kept"] = json!("a concurrent writer's value");
    app.jobs
        .update_job_at(&over, JobStatus::Open, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        externalise(app, &over, json!({ "bulk": stale })),
        externalise(app, &over, json!({ "bulk": stale })),
    );
    let mut moved: Vec<Value> = [a, b]
        .into_iter()
        .map(|(status, body)| {
            assert_eq!(status, StatusCode::OK, "{body}");
            body["moved"].clone()
        })
        .collect();
    moved.sort_by_key(|m| m.as_array().unwrap().len());
    assert_eq!(moved, [json!([]), json!(["bulk"])], "exactly one wrote");
    let left = stored(app, &over).await;
    assert_eq!(left.metadata["bulk"], stale);
    assert_eq!(left.metadata["kept"], json!("a concurrent writer's value"));
    note(app, &over, "a short note")
        .await
        .expect("writable again");

    // Another reference to the same bytes is another answer, not a retry.
    let (status, body) = externalise(
        app,
        &over,
        json!({"bulk": reference_to(&over.metadata["bulk"])}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored(app, &over).await.metadata["bulk"], stale);

    // The value itself moved after it was read: refused, value kept.
    let read = shape(json!({"bulk": "e".repeat(BUDGET), "other": "o".repeat(BUDGET / 8)}));
    let read = recorded(app, read).await;
    let mut newer = read.clone();
    newer.metadata["bulk"] = json!("n".repeat(BUDGET));
    app.jobs
        .update_job_at(&newer, JobStatus::Open, chrono::Utc::now(), &[])
        .await
        .unwrap();
    let (status, body) = externalise(
        app,
        &read,
        json!({
            "bulk": reference_to(&read.metadata["bulk"]),
            "other": reference_to(&read.metadata["other"]),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(stored(app, &read).await.metadata, newer.metadata);

    // The move itself would still be over the bound: refused, kept.
    let vast = shape(json!({"bulk": "e".repeat(BOUND), "other": "o".repeat(40_000)}));
    app.jobs.create_job(&vast).await.unwrap();
    let (status, body) = externalise(
        app,
        &vast,
        json!({"other": reference_to(&vast.metadata["other"])}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(stored(app, &vast).await.metadata, vast.metadata);
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_refuses_what_the_door_never_moves() {
    the_refusals(&in_memory()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_refuses_what_the_door_never_moves() {
    let db = TestDb::new().await;
    the_refusals(&postgres(&db).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn memory_lands_only_on_the_bytes_the_references_name() {
    the_concurrent_writers(&in_memory()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_lands_only_on_the_bytes_the_references_name() {
    let db = TestDb::new().await;
    the_concurrent_writers(&postgres(&db).await).await;
}

/// A packet whose workflow cannot be read: what it declares is unknown,
/// so the door moves nothing — and neither does a draft's declaration
/// stand in for a published one. (The in-memory adapter admits no such
/// packet.)
#[tokio::test(flavor = "multi_thread")]
async fn a_packet_whose_workflow_cannot_be_read_moves_nothing() {
    let db = TestDb::new().await;
    let app = postgres(&db).await;
    let mut adrift = shape(json!({"bulk": "e".repeat(BUDGET)}));
    adrift.kind = "no-such-protocol".into();
    app.jobs.create_job(&adrift).await.unwrap();
    let drafted = shape(json!({"bulk": "e".repeat(BUDGET)}));
    app.jobs.create_job(&drafted).await.unwrap();
    sqlx::query("UPDATE workflows SET status = 'draft' WHERE kind = $1")
        .bind(KIND)
        .execute(&db.pool)
        .await
        .unwrap();
    for job in [&adrift, &drafted] {
        let references = json!({"bulk": reference_to(&job.metadata["bulk"])});
        for (method, body) in [
            ("GET", json!({})),
            ("POST", json!({ "references": references })),
        ] {
            let (status, body) = send(&app, AGENT, method, job, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{method}: {body}");
            assert!(
                body["error"].as_str().unwrap().contains("workflow"),
                "{body}"
            );
        }
        assert_eq!(stored(&app, job).await.metadata, job.metadata);
    }
}
