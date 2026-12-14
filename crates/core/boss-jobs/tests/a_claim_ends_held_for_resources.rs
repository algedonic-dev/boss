//! A claim ends `held for resources`, and a refused one answers what it
//! needed (design 44e1e770 car C3, item d5df7700).
//!
//! `boss dispatch` records a ready step as held when the claim door
//! refuses its run for want of a pool. This file pins the store half
//! through the real router on BOTH adapters, because the drop is spelled
//! in SQL in one and in Rust in the other: every claim takes the record
//! off in its own write, whoever the step was assigned to, and moves
//! nothing else; the 409 carries what was needed. The claim's event is
//! pinned in `a_claim_records_the_run_edge_it_leaves.rs`, the writer
//! beside `boss dispatch`, the queue read in `stations_http.rs`.

use std::sync::Arc;

use axum::http::StatusCode;
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobId, Priority, Step, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::pools::{PgPools, PoolRegistry};
use boss_jobs::registry::{PgWorkflows, WorkflowRegistry, WorkflowSpec};
use boss_jobs::{JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb, TestRequest};
use serde_json::json;

struct Fixture<J> {
    jobs: Arc<J>,
    pools: Arc<dyn PoolRegistry>,
    workflows: Arc<dyn WorkflowRegistry>,
    /// The station registry the claim door resolves a billed claim's
    /// station from (review 87c07f9c B1): it holds no tree here, so the
    /// claim is judged on the pool alone.
    stations: Arc<dyn boss_jobs::StationRegistry>,
}

boss_testing::adapters_agree! {
    adapters {
        in_memory => {
            let pools=Arc::new(boss_jobs::pools::InMemoryPools::default());
            let workflows=Arc::new(boss_jobs::registry::InMemoryWorkflows::for_fixture());
            let jobs=Arc::new(boss_jobs::InMemoryJobs::new().with_workflows(workflows.clone()).with_resource_pools(pools.clone()));
            (Fixture{jobs,pools,workflows,stations:Arc::new(boss_jobs::InMemoryStations::new())},())
        },
        postgres => {
            let db=TestDb::new().await;
            (Fixture{jobs:Arc::new(PgJobs::new(db.pool.clone())),pools:Arc::new(PgPools::new(db.pool.clone())),workflows:Arc::new(PgWorkflows::for_fixture(db.pool.clone())),stations:Arc::new(boss_jobs::PgStations::new(db.pool.clone()))},db)
        },
    }
    cases {
        a_claim_drops_the_record_and_nothing_else,
        a_refused_claim_answers_the_need_the_job_records,
        a_claim_ends_a_pull_refusal_and_keeps_the_release,
    }
}

/// One pool, `vcpu`, of capacity 1, and a protocol whose `work` step
/// bills one unit of it.
async fn seed<J: JobsRepository>(f: &Fixture<J>) -> boss_core::publisher::EventStamp {
    let stamp = boss_core::publisher::EventStamp::new("jobs", ActorId::automation("held-test"));
    let spec: WorkflowSpec = serde_json::from_value(json!({"kind":"flow-contract","label":"Flow","category":"test","version":1,"status":"active","subject_kinds":["custom"],"owning_team":"platform","created_at":stamp.timestamp,
        "steps":[{"title":"start","kind":"trigger","ready_when":"true"},{"title":"work","kind":"task","duration_hours":1,"ready_when":"steps.start.done","resources":{"vcpu":"1"}},{"title":"done","kind":"outcome","ready_when":"steps.work.done","terminal":{"outcome":"done"}}]})).unwrap();
    f.workflows
        .publish_authored(spec, JobId::new(), stamp.actor(), stamp.timestamp)
        .await
        .unwrap();
    f.pools.publish_declared(serde_json::from_value(json!({"name":"vcpu","version":1,"status":"active","unit":"vCPU","kind":"flow","capacity":{"state":"configured","amount":"1"},"created_at":stamp.timestamp})).unwrap(),stamp.actor(),stamp.timestamp).await.unwrap();
    stamp
}

async fn ready_work<J: JobsRepository>(
    f: &Fixture<J>,
    stamp: &boss_core::publisher::EventStamp,
) -> Step {
    let job = Job::new(
        "flow-contract",
        Subject::new("custom", "flow-contract"),
        "Held test",
        "emp-owner",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    f.jobs
        .create_job_at(
            &job,
            stamp.timestamp,
            &[stamp.event(boss_jobs::events::JOB_CREATED, json!(job))],
        )
        .await
        .unwrap();
    let mut step = Step::new(job.id, "task", "Work", 1);
    step.spec_slug = Some("work".into());
    step.status = StepStatus::Ready;
    f.jobs
        .add_step_at(
            &step,
            stamp.timestamp,
            &[stamp.event(boss_jobs::events::STEP_CREATED, json!(step))],
        )
        .await
        .unwrap();
    step
}

fn app<J: JobsRepository + 'static>(f: &Fixture<J>) -> axum::Router {
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::step(),
                Scope::All,
            )
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    router(JobsApiState {
        kind_registry: Some(f.workflows.clone()),
        stations: Some(f.stations.clone()),
        ..JobsApiState::minimal(
            f.jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

async fn claim(app: &axum::Router, step: &Step, who: &str) -> (StatusCode, serde_json::Value) {
    let response = TestRequest::post(format!("/api/jobs/{}/steps/{}/claim", step.job_id, step.id))
        .as_user(who, "platform-admin")
        .send(app)
        .await;
    let body = serde_json::from_slice(&response.body_bytes).unwrap_or(serde_json::Value::Null);
    (response.status, body)
}

fn held() -> serde_json::Value {
    json!({"pool":"host:w-1","needs":"2.5","asked_of":"engineering","since":"2026-12-01T01:00:00Z"})
}

/// Nobody's, nominated to the claimant, and one declaring before-claim
/// records: the three shapes the claim's metadata write tells apart.
async fn a_claim_drops_the_record_and_nothing_else<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    let stamp = seed(f).await;
    let app = app(f);
    for (assignee, extra, kept) in [
        (None, json!({"agent_run": "before"}), json!({"note": 1})),
        (
            Some("emp-one"),
            json!({"agent_run": "before"}),
            json!({"note": 1, "agent_run": "before"}),
        ),
        (
            Some("emp-one"),
            json!({"records_before_claim": ["launch.model"]}),
            json!({"note": 1, "records_before_claim": ["launch.model"]}),
        ),
    ] {
        let job = Job::new(
            "flow-contract",
            Subject::new("custom", "flow-contract"),
            "Held test",
            "emp-owner",
            Priority::Standard,
            stamp.timestamp.date_naive(),
        );
        f.jobs
            .create_job_at(
                &job,
                stamp.timestamp,
                &[stamp.event(boss_jobs::events::JOB_CREATED, json!(job))],
            )
            .await
            .unwrap();
        // `start` bills nothing, so this is the job's own step, not the
        // step that draws on the pool.
        let mut step = Step::new(job.id, "task", "Start", 0);
        step.spec_slug = Some("start".into());
        step.status = StepStatus::Ready;
        step.assignee_id = assignee.map(str::to_string);
        step.metadata = extra;
        step.metadata["note"] = json!(1);
        step.metadata["held_for_resources"] = held();
        f.jobs
            .add_step_at(
                &step,
                stamp.timestamp,
                &[stamp.event(boss_jobs::events::STEP_CREATED, json!(step))],
            )
            .await
            .unwrap();
        let (status, body) = claim(&app, &step, "emp-one").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let row = f.jobs.get_step(&step.id).await.unwrap().unwrap();
        let mut metadata = row.metadata.clone();
        let closed = metadata
            .as_object_mut()
            .unwrap()
            .remove("records_before_claim_closed_at");
        assert_eq!(
            closed.is_some(),
            kept.get("records_before_claim").is_some(),
            "{}",
            row.metadata
        );
        assert_eq!(metadata, kept, "the claim drops the record and only it");
        assert_eq!(
            body["metadata"], row.metadata,
            "what the claim answered is the row"
        );
        assert!(boss_jobs::held_for_resources::held(row.status, &row.metadata).is_none());
    }
}

/// A CLAIM ENDS A PULL'S PASS-OVER (review 487bd417 B2, backlog
/// 68d70af5). A station pull's refused hand-back marks the step
/// `released.pull_refused`, and pulls pass it over for a window. A later
/// claim — a named `boss dispatch` — is the fresh fact the refusal did
/// not judge, so it takes the marker off in its own write, on both
/// adapters, and keeps the rest of the release. Without that, a run that
/// claim filed could end and return the step to READY through a writer
/// that never touches `released` (`returned_refused`, `reclaimed`), and
/// the old marker would hide it from every pull until its window ended.
async fn a_claim_ends_a_pull_refusal_and_keeps_the_release<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    let stamp = seed(f).await;
    let app = app(f);
    let job = Job::new(
        "flow-contract",
        Subject::new("custom", "flow-contract"),
        "Refused by a pull",
        "emp-owner",
        Priority::Standard,
        stamp.timestamp.date_naive(),
    );
    f.jobs
        .create_job_at(
            &job,
            stamp.timestamp,
            &[stamp.event(boss_jobs::events::JOB_CREATED, json!(job))],
        )
        .await
        .unwrap();
    let mut step = Step::new(job.id, "task", "Start", 0);
    step.spec_slug = Some("start".into());
    step.status = StepStatus::Ready;
    let released = json!({"why": "a pull's door refused", "by": "emp-one", "from": "emp-one",
        "at": stamp.timestamp.to_rfc3339(), "pull_refused": true});
    step.metadata = json!({"note": 1, "released": released});
    f.jobs
        .add_step_at(
            &step,
            stamp.timestamp,
            &[stamp.event(boss_jobs::events::STEP_CREATED, json!(step))],
        )
        .await
        .unwrap();
    assert!(
        boss_jobs::step_release::passed_over_until(None, &step.metadata, stamp.timestamp).is_some(),
        "the fixture is passed over before the claim"
    );
    let (status, body) = claim(&app, &step, "emp-one").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let row = f.jobs.get_step(&step.id).await.unwrap().unwrap();
    let mut kept = released.clone();
    kept.as_object_mut().unwrap().remove("pull_refused");
    assert_eq!(
        row.metadata,
        json!({"note": 1, "released": kept}),
        "the claim drops the marker and only it"
    );
    assert_eq!(
        body["metadata"], row.metadata,
        "what the claim answered is the row"
    );
    assert!(
        boss_jobs::step_release::passed_over_until(None, &row.metadata, stamp.timestamp).is_none(),
        "returned to READY by any writer, the step competes again"
    );
}

async fn a_refused_claim_answers_the_need_the_job_records<J: JobsRepository + 'static>(
    f: &Fixture<J>,
    _: &str,
) {
    let stamp = seed(f).await;
    let taken = ready_work(f, &stamp).await;
    let waiting = ready_work(f, &stamp).await;
    let app = app(f);
    assert_eq!(claim(&app, &taken, "emp-one").await.0, StatusCode::OK);
    let (status, body) = claim(&app, &waiting, "emp-two").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["held_for_resources"],
        json!({"pool": "vcpu", "needs": "1"}),
        "no tree stands here, so no station is named: {body}"
    );
}
