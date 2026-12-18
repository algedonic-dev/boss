//! A close that a re-send cannot settle does not ask for one
//! (backlog 0637287a, the landed review of car fc4965b0).
//!
//! A step write whose packet could not be closed answered every refusal
//! but one the same way: a 500 telling the caller to send the same
//! request again. A storage failure is settled by that. A recovery hold
//! and an immutable-metadata refusal are not — the store judges the same
//! row and refuses again — and a client that retries a 5xx spent its
//! whole budget on an answer that could not change. Those two are a 409
//! that says the step is recorded and what would change the answer.
//!
//! Every case here runs on both adapters, through the actual router. The
//! packet stands as a failed close leaves it: its deciding step already
//! completed, the packet open. The re-send of that step runs the settle
//! again, which is where the close is refused.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::port::JobsRepository;
use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};
use boss_jobs::{InMemoryJobs, InMemoryWorkflows, WorkflowRegistry};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

/// What every answer says when a re-send is the repair.
const RESEND: &str = "send the same request again";
/// Its only step is no terminal: the all-steps-terminal close ends it.
const CATCH_ALL: &str = "closes-by-catch-all";
/// Its first step is a declared terminal, its second stays open for the
/// close to skip.
const TERMINAL: &str = "closes-by-terminal";
/// Its protocol binds `outcome` to a conditional write, so no close may
/// record it.
const BOUND: &str = "closes-over-a-bound-outcome";

fn spec(kind: &str, steps: &[(&str, Option<&str>)]) -> WorkflowSpec {
    let steps = steps
        .iter()
        .map(|(title, outcome)| StepSpec {
            title: (*title).into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: (*title).into(),
            authority_role: Some("platform-admin".into()),
            terminal: outcome.map(|o| Terminal { outcome: o.into() }),
            ..Default::default()
        })
        .collect();
    let mut spec =
        WorkflowSpec::platform_seed(kind, kind, "platform", vec!["custom".into()], steps);
    spec.metadata = json!({ "owner_role": "platform-admin" });
    spec
}

fn bound() -> WorkflowSpec {
    let mut spec = spec(BOUND, &[("work", Some("done"))]);
    spec.metadata_schema = json!({ "conditional_fields": ["outcome"] });
    spec
}

struct World<R> {
    app: axum::Router,
    repo: Arc<R>,
    job: Job,
    done: StepId,
}

/// A packet of `kind` carrying `metadata`, open, with its first step
/// completed and every other step ready.
async fn unsettled<R: JobsRepository + 'static>(
    repo: Arc<R>,
    kind: &str,
    titles: &[&str],
    metadata: Value,
) -> World<R> {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds
        .seed(spec(CATCH_ALL, &[("work", None)]))
        .expect("seed the catch-all kind");
    kinds
        .seed(spec(TERMINAL, &[("work", Some("done")), ("note", None)]))
        .expect("seed the terminal kind");
    kinds.seed(bound()).expect("seed the bound kind");
    let role = "platform-admin";
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow(role, Action::Read, Resource::job(), Scope::All)
            .allow(role, Action::Update, Resource::job(), Scope::All)
            .allow(role, Action::Update, Resource::step(), Scope::All)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let port: Arc<dyn EventBus> = bus.clone();
    let app = router(JobsApiState {
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            repo.clone(),
            bus,
            DomainPublisher::new(port, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });

    let now = Utc::now();
    let mut job = Job::new(
        kind,
        Subject::new("custom", "/system/flow"),
        "A packet its close refuses",
        "emp-owner",
        Priority::Standard,
        now.date_naive(),
    );
    job.status = JobStatus::Open;
    job.opened_at = Some(now);
    job.metadata = metadata;
    repo.create_job_at(&job, now, &[]).await.expect("open it");
    let mut done = None;
    for (order, title) in titles.iter().enumerate() {
        let mut step = Step::new(job.id, "task", *title, i32::try_from(order).unwrap());
        step.status = StepStatus::Ready;
        if order == 0 {
            step.status = StepStatus::Completed;
            step.completed_on = Some(now.date_naive());
            done = Some(step.id);
        }
        repo.add_step(&step).await.expect("add a step");
    }
    World {
        app,
        repo,
        job,
        done: done.expect("a packet has a first step"),
    }
}

/// Send the completed step's completion again.
async fn resend<R>(w: &World<R>) -> (StatusCode, String) {
    let user = json!({
        "id": "emp-owner",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": null,
    });
    let request = Request::put(format!("/api/jobs/{}/steps/{}", w.job.id, w.done))
        .header("content-type", "application/json")
        .header("x-boss-user", user.to_string())
        .body(Body::from(json!({ "status": "completed" }).to_string()))
        .unwrap();
    let response = w.app.clone().oneshot(request).await.expect("answers");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn standing<R: JobsRepository>(w: &World<R>) -> Job {
    w.repo
        .get_job(&w.job.id)
        .await
        .expect("read")
        .expect("exists")
}

/// The answer to a close refused for good: a 409 naming the packet, that
/// the step stands, and never the retry that would be refused again.
fn refused_for_good(at: &str, w: &Job, status: StatusCode, body: &str) {
    assert_eq!(status, StatusCode::CONFLICT, "{at}: {body}");
    assert!(body.contains(&w.id.to_string()), "{at}: {body}");
    assert!(body.contains("the step is recorded"), "{at}: {body}");
    assert!(!body.contains(RESEND), "{at}: {body}");
}

fn hold(since: DateTime<Utc>) -> Value {
    json!({ "recovered_at": since.to_rfc3339(), "held_days": 7 })
}

/// A hold over each close: the catch-all's own write, and the skip of
/// the last open step that a declared terminal's close makes first.
async fn a_held_packet<R: JobsRepository + 'static>(repo: Arc<R>) {
    for (kind, titles) in [(CATCH_ALL, &["work"][..]), (TERMINAL, &["work", "note"])] {
        let since = Utc::now();
        let w = unsettled(repo.clone(), kind, titles, hold(since)).await;
        for attempt in ["first", "second"] {
            let at = format!("{kind}, {attempt}");
            let (status, body) = resend(&w).await;
            refused_for_good(&at, &w.job, status, &body);
            assert!(body.contains("recovery hold refused:"), "{at}: {body}");
            // When it lifts: the instant, and that a re-send closes it then.
            let until = (since + Duration::days(7)).format("%Y-%m-%d").to_string();
            assert!(body.contains(&until), "{at} names {until}: {body}");
            assert!(body.contains("until the hold lifts"), "{at}: {body}");
            assert_eq!(standing(&w).await.status, JobStatus::Open, "{at}");
        }

        // The hold lifted, the same request closes the packet.
        let mut lifted = standing(&w).await;
        lifted.metadata = hold(since - Duration::days(30));
        repo.update_job_at(&lifted, JobStatus::Open, Utc::now(), &[])
            .await
            .expect("the window moves");
        let (status, body) = resend(&w).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{kind}: {body}");
        assert_eq!(standing(&w).await.status, JobStatus::Closed, "{kind}");
    }
}

/// A terminal whose outcome the packet's protocol lets no close record.
async fn an_immutable_outcome<R: JobsRepository + 'static>(repo: Arc<R>) {
    let w = unsettled(repo, BOUND, &["work"], json!({})).await;
    for attempt in ["first", "second"] {
        let (status, body) = resend(&w).await;
        refused_for_good(attempt, &w.job, status, &body);
        assert!(
            body.contains("immutable metadata refused: outcome"),
            "{body}"
        );
        assert!(body.contains("the packet's metadata"), "{body}");
        let stands = standing(&w).await;
        assert_eq!(stands.status, JobStatus::Open);
        assert_eq!(stands.metadata, json!({}));
    }
}

/// The control: a close the store could not write is still a 500, and
/// its one repair is said once.
fn asks_once(at: &str, w: &Job, status: StatusCode, body: &str) {
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{at}: {body}");
    assert!(body.contains(&w.id.to_string()), "{at}: {body}");
    assert!(body.contains("the step is recorded"), "{at}: {body}");
    assert_eq!(body.matches(RESEND).count(), 1, "{at}: {body}");
}

#[tokio::test]
async fn memory_a_held_close_is_a_conflict_until_the_hold_lifts() {
    a_held_packet(Arc::new(InMemoryJobs::new())).await;
}

#[tokio::test]
async fn memory_a_close_over_an_immutable_record_is_a_conflict() {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(bound()).unwrap();
    an_immutable_outcome(Arc::new(InMemoryJobs::new().with_workflows(kinds))).await;
}

#[tokio::test]
async fn memory_a_storage_failure_asks_for_one_resend() {
    for (kind, titles) in [(CATCH_ALL, &["work"][..]), (TERMINAL, &["work", "note"])] {
        let repo = Arc::new(InMemoryJobs::new());
        let w = unsettled(repo.clone(), kind, titles, json!({})).await;
        repo.fail_job_close(&w.job.id);
        let (status, body) = resend(&w).await;
        asks_once(kind, &w.job, status, &body);
        repo.restore_job_close(&w.job.id);
        assert_eq!(resend(&w).await.0, StatusCode::NO_CONTENT, "{kind}");
        assert_eq!(standing(&w).await.status, JobStatus::Closed, "{kind}");
    }
}

/// The skip that could not be written said the re-send itself, and the
/// answer around it said it again.
#[tokio::test]
async fn memory_a_failed_skip_asks_for_one_resend() {
    let repo = Arc::new(InMemoryJobs::new());
    let w = unsettled(repo.clone(), TERMINAL, &["work", "note"], json!({})).await;
    let steps = repo.list_steps(&w.job.id).await.unwrap();
    let note = steps.iter().find(|s| s.title == "note").unwrap();
    repo.fault_step_write(&note.id, boss_jobs::in_memory::StepWriteFault::Refused);
    let (status, body) = resend(&w).await;
    asks_once("a failed skip", &w.job, status, &body);
    assert!(body.contains(&note.id.to_string()), "{body}");
    repo.restore_step_write(&note.id);
    assert_eq!(resend(&w).await.0, StatusCode::NO_CONTENT);
    assert_eq!(standing(&w).await.status, JobStatus::Closed);
}

/// The store reads the pinned protocol to judge a close. A read that
/// failed judged nothing, so it is not answered as a refusal for good.
#[tokio::test]
async fn memory_a_protocol_the_store_could_not_read_asks_for_one_resend() {
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(spec(CATCH_ALL, &[("work", None)])).unwrap();
    let repo = Arc::new(InMemoryJobs::new().with_workflows(kinds.clone()));
    let w = unsettled(repo, CATCH_ALL, &["work"], json!({})).await;
    kinds.fail_version_read_after(CATCH_ALL, 0);
    let (status, body) = resend(&w).await;
    asks_once("an unread protocol", &w.job, status, &body);
    kinds.restore_version_read(CATCH_ALL);
    assert_eq!(resend(&w).await.0, StatusCode::NO_CONTENT);
    assert_eq!(standing(&w).await.status, JobStatus::Closed);
}

#[cfg(feature = "postgres")]
mod pg {
    use super::*;
    use boss_jobs::PgJobs;

    #[tokio::test(flavor = "multi_thread")]
    async fn postgres_a_held_close_is_a_conflict_until_the_hold_lifts() {
        let db = boss_testing::TestDb::new().await;
        a_held_packet(Arc::new(PgJobs::new(db.pool.clone()))).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn postgres_a_close_over_an_immutable_record_is_a_conflict() {
        let db = boss_testing::TestDb::new().await;
        sqlx::query(
            "INSERT INTO workflows
                (kind, version, status, label, description, category,
                 subject_kinds, steps, metadata_schema, entitlements,
                 on_complete_create, owning_team, authoring_job_id,
                 created_by, created_at)
             VALUES ($1, 1, 'active', $1, NULL, 'platform',
                     '[\"custom\"]'::jsonb, '[]'::jsonb, $2, '{}'::jsonb,
                     '[]'::jsonb, 'platform', NULL, 'emp-owner', NOW())",
        )
        .bind(BOUND)
        .bind(bound().metadata_schema)
        .execute(&db.pool)
        .await
        .unwrap();
        an_immutable_outcome(Arc::new(PgJobs::new(db.pool.clone()))).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn postgres_a_storage_failure_asks_for_one_resend() {
        for (kind, titles) in [(CATCH_ALL, &["work"][..]), (TERMINAL, &["work", "note"])] {
            let db = boss_testing::TestDb::new().await;
            let repo = Arc::new(PgJobs::new(db.pool.clone()));
            let w = unsettled(repo, kind, titles, json!({})).await;
            sqlx::query("ALTER TABLE jobs ADD CONSTRAINT no_close CHECK (status <> 'closed')")
                .execute(&db.pool)
                .await
                .unwrap();
            let (status, body) = resend(&w).await;
            asks_once(kind, &w.job, status, &body);
            sqlx::query("ALTER TABLE jobs DROP CONSTRAINT no_close")
                .execute(&db.pool)
                .await
                .unwrap();
            assert_eq!(resend(&w).await.0, StatusCode::NO_CONTENT, "{kind}");
            assert_eq!(standing(&w).await.status, JobStatus::Closed, "{kind}");
        }
    }
}
