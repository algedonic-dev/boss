use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::job::{Job, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::publisher::{DomainPublisher, EventStamp};
use boss_jobs::events::{JOB_CREATED, STEP_CREATED, step_state_payload};
use boss_jobs::gate_admission::{CONFLICT_CODE, FILING_PENDING};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::seedable_platform_workflows;
use boss_jobs::{Admission, InMemoryJobs, InMemoryWorkflows, JobsError, JobsRepository, PgJobs};
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn packet(branch: &str, head: &str) -> Job {
    let mut job = Job::new(
        "gate-run",
        Subject::new("custom", "bosspipeline"),
        "Gate admission fixture",
        "test-filer",
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 18).unwrap(),
    );
    job.metadata = json!({"branch": branch, "sha": head, FILING_PENDING: true});
    job.status = JobStatus::Open;
    job
}

async fn attempt(
    repo: &dyn JobsRepository,
    job: &Job,
    result: Option<(&str, &str)>,
) -> Result<Admission, JobsError> {
    let stamp = EventStamp::new("jobs", ActorId::Automation("gate-admission-fixture".into()));
    let mut step = Step::new(job.id, "gate-verdict", "Record the receipt", 0);
    step.spec_slug = Some("record-verdict".into());
    if let Some((verdict, gated_head)) = result {
        step.status = StepStatus::Completed;
        step.metadata = json!({
            "verdict": verdict,
            "receipt": json!({"head": gated_head}).to_string(),
        });
    }
    let job_event = stamp.event(JOB_CREATED, serde_json::to_value(job).unwrap());
    let step_event = stamp.event(STEP_CREATED, step_state_payload(&step));
    repo.create_job_with_steps_at(job, &[step], stamp.timestamp, &[job_event], &[step_event])
        .await
}

async fn one_packet(repo: &dyn JobsRepository) -> (Job, Job) {
    let first = packet("fix/race", "one");
    let second = packet("fix/race", "one");
    let (left, right) = tokio::join!(attempt(repo, &first, None), attempt(repo, &second, None));
    let (winner, loser) = match (left, right) {
        (Ok(Admission::Admitted), Err(JobsError::GateRunAlreadyOpen(id))) if id == first.id => {
            (first, second)
        }
        (Err(JobsError::GateRunAlreadyOpen(id)), Ok(Admission::Admitted)) if id == second.id => {
            (second, first)
        }
        outcomes => panic!("expected exactly one admitted run; got {outcomes:?}"),
    };
    assert!(repo.get_job(&loser.id).await.unwrap().is_none());
    assert!(repo.list_steps(&loser.id).await.unwrap().is_empty());
    assert_eq!(repo.list_steps(&winner.id).await.unwrap().len(), 1);
    assert_eq!(
        attempt(repo, &winner, None).await.unwrap(),
        Admission::AlreadyAdmitted
    );
    (winner, loser)
}

async fn distinct_identities(repo: &dyn JobsRepository) {
    let branch = "fix/legacy";
    let mut legacy = packet(branch, "one");
    legacy
        .metadata
        .as_object_mut()
        .unwrap()
        .remove(FILING_PENDING);
    assert_eq!(
        attempt(repo, &legacy, None).await.unwrap(),
        Admission::Admitted
    );
    assert!(matches!(
        attempt(repo, &packet(branch, "one"), None).await,
        Err(JobsError::GateRunAlreadyOpen(id)) if id == legacy.id
    ));
    let mut independent = legacy.clone();
    independent.id = packet(branch, "one").id;
    assert_eq!(
        attempt(repo, &independent, None).await.unwrap(),
        Admission::Admitted
    );

    let mut delta = packet("fix/delta", "one");
    delta.metadata["dock_delta"] = json!({"head": "one"});
    for job in [
        delta,
        packet("fix/delta", "one"),
        packet("fix/delta", "two"),
        packet("fix/other", "one"),
    ] {
        assert_eq!(
            attempt(repo, &job, None).await.unwrap(),
            Admission::Admitted
        );
    }

    for verdict in ["refused", "lost", "withdrawn"] {
        let branch = format!("fix/spent-{verdict}");
        assert_eq!(
            attempt(repo, &packet(&branch, "one"), Some((verdict, "one")))
                .await
                .unwrap(),
            Admission::Admitted
        );
        assert_eq!(
            attempt(repo, &packet(&branch, "one"), None).await.unwrap(),
            Admission::Admitted
        );
    }

    let branch = "fix/moved";
    let moved = packet(branch, "old");
    assert_eq!(
        attempt(repo, &moved, Some(("green", "new"))).await.unwrap(),
        Admission::Admitted
    );
    assert!(matches!(
        attempt(repo, &packet(branch, "new"), None).await,
        Err(JobsError::GateRunAlreadyOpen(id)) if id == moved.id
    ));
    assert_eq!(
        attempt(repo, &packet(branch, "old"), None).await.unwrap(),
        Admission::Admitted
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_gate_admission_fences_the_branch_and_head() {
    let db = TestDb::new().await;
    let repo = PgJobs::new(db.pool.clone());
    let (winner, loser) = one_packet(&repo).await;
    let ids = [winner.id.to_string(), loser.id.to_string()];
    let outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox
         WHERE (kind = 'jobs.job.created' AND payload->>'id' = ANY($1))
            OR (kind = 'jobs.step.created' AND payload->>'job_id' = ANY($1))",
    )
    .bind(&ids[..])
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(outbox, 2);
    distinct_identities(&repo).await;
}

#[tokio::test]
async fn memory_gate_admission_fences_the_branch_and_head() {
    let repo = InMemoryJobs::new();
    one_packet(&repo).await;
    distinct_identities(&repo).await;
}

async fn http_job(
    app: &Router,
    method: &str,
    path: &str,
    role: &str,
    body: Value,
) -> (StatusCode, Value) {
    let user = json!({"role": role, "id": "emp-filer", "access_tier": "operator"});
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", user.to_string())
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

#[tokio::test]
async fn http_gate_admission_names_the_readable_winner_and_leaves_no_loser() {
    let repo = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let policy = FakePolicyClient::builder()
        .allow(
            "platform-admin",
            Action::Create,
            Resource::job(),
            Scope::All,
        )
        .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
        .allow("filer", Action::Create, Resource::job(), Scope::All)
        .allow("scoped-filer", Action::Create, Resource::job(), Scope::All)
        .allow("scoped-filer", Action::Read, Resource::job(), Scope::Self_)
        .build();
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    for spec in seedable_platform_workflows() {
        kinds.seed(spec).unwrap();
    }
    let app = router(JobsApiState {
        kind_registry: Some(kinds),
        ..JobsApiState::minimal(
            repo.clone(),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(policy),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let branch = "fix/api-race";
    let head = "1111111111111111111111111111111111111111";
    let first = packet(branch, head);
    let second = packet(branch, head);
    let send = |job, role: &'static str| http_job(&app, "POST", "/api/jobs", role, job);
    let (left, right) = tokio::join!(
        send(serde_json::to_value(&first).unwrap(), "platform-admin"),
        send(serde_json::to_value(&second).unwrap(), "platform-admin")
    );
    let ((status, refused), winner, loser) = match (left, right) {
        ((StatusCode::CREATED, _), conflict) => (conflict, first, second),
        (conflict, (StatusCode::CREATED, _)) => (conflict, second, first),
        outcomes => panic!("expected a created gate-run and a conflict: {outcomes:?}"),
    };
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], CONFLICT_CODE);
    assert_eq!(refused["packet"], winner.id.to_string());
    let path = format!("/api/jobs/{}", winner.id);
    let (status, readback) = http_job(&app, "GET", &path, "platform-admin", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{readback}");
    assert_eq!(readback["id"], winner.id.to_string());
    assert_eq!(readback["metadata"][FILING_PENDING], true);
    assert!(repo.get_job(&loser.id).await.unwrap().is_none());
    assert!(repo.list_steps(&loser.id).await.unwrap().is_empty());

    for role in ["filer", "scoped-filer"] {
        let hidden = packet(branch, head);
        let (status, scoped) = send(serde_json::to_value(&hidden).unwrap(), role).await;
        assert_eq!(status, StatusCode::CONFLICT, "{role}: {scoped}");
        assert!(scoped.get("code").is_none(), "{role}: {scoped}");
        assert!(scoped.get("packet").is_none(), "{role}: {scoped}");
        assert!(
            !scoped.to_string().contains(&winner.id.to_string()),
            "{role}: {scoped}"
        );
        assert!(repo.get_job(&hidden.id).await.unwrap().is_none());
    }
}
