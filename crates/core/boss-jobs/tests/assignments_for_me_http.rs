//! `GET /api/jobs/assignments?for=me` — the viewer's own queue, whoever
//! the registry says the viewer is (backlog 74569e94, design ea906603
//! Q2, decided by David 2026-09-27).
//!
//! Measured the day the item was filed: the bare read as
//! `claude@algedonic.dev` answered 0 while `assignee_id=agent-claude`
//! answered 199 — the same actor under two spellings — and the only
//! thing that knew both was `boss orient`, on the CLI. The top board's
//! NEEDS YOU row needs the same answer in a browser, so the expansion
//! moved into the jobs API. What this pins, through the real router:
//!
//! 1. `for=me` reads for the viewer AND every id the agents registry
//!    ties to it, plus the roles the viewer holds (the request's
//!    platform role and the registry row's), each row once — and says
//!    whom it read for, in `for`.
//! 2. A viewer nobody named is refused, never answered with an empty
//!    queue that reads as "nothing needs you".
//! 3. A registry that cannot be read is a 503, never the viewer read
//!    alone as if it had no aliases.
//! 4. A `for=` the endpoint does not know, or `for=me` beside an
//!    explicit selector, is a 400 — never silently the other read.

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepId, StepStatus, Subject};
use boss_core::port::EventBus;
use boss_core::publish::PublishMode;
use boss_core::publisher::DomainPublisher;
use boss_core::publisher::EventStamp;
use boss_jobs::agent_budget::BudgetDoor;
use boss_jobs::agent_runs::InMemoryAgentRuns;
use boss_jobs::agents::{
    AgentInput, AgentRow, AgentsBatchOutcome, AgentsError, AgentsRegistry, InMemoryAgents,
};
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::{InMemoryJobs, JobsRepository};
use boss_policy_client::types::{AccessTier, User};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use chrono::{DateTime, NaiveDate, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const AGENT: &str = "agent-claude";
const ALIAS: &str = "claude@algedonic.dev";

struct UnreadClock;

#[tokio::test]
async fn viewer_can_ask_why_their_review_is_not_independent() {
    let (app, jobs) = app(registry());
    let mut repair = Job::new(
        "agent-run",
        Subject::new("custom", "eligibility"),
        "Last repair",
        AGENT,
        Priority::Standard,
        NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
    );
    repair.metadata = json!({"agent": AGENT});
    jobs.create_job(&repair).await.unwrap();
    let earlier_repair_id = JobId::new();
    let earlier_repair = Job {
        id: earlier_repair_id,
        metadata: json!({"agent": "agent-other"}),
        ..repair.clone()
    };
    jobs.create_job(&earlier_repair).await.unwrap();
    for (title, metadata) in [
        (
            "Repaired by viewer",
            json!({"built_by": "agent-other", "agent_run": repair.id.to_string()}),
        ),
        (
            "Earlier editor",
            json!({"built_by": ALIAS, "agent_run": earlier_repair_id.to_string()}),
        ),
        ("No recorded editor", json!({})),
    ] {
        let mut car = Job::new(
            "ship-a-change",
            Subject::new("custom", "eligibility"),
            title,
            ALIAS,
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
        );
        car.metadata = metadata;
        car.status = JobStatus::Open;
        jobs.create_job(&car).await.unwrap();
        let mut step = Step::new(car.id, "task", "Review", 0).with_assignee(AGENT);
        step.status = StepStatus::Ready;
        step.spec_slug = Some("review".into());
        step.metadata = json!({
            "authority_role": "platform-admin",
            "agent_profile": "reviewer",
        });
        jobs.add_step(&step).await.unwrap();
    }

    let viewer = || Some(user_header(ALIAS, "platform-admin"));
    let (status, legacy) = get(&app, "/api/jobs/assignments?for=me", viewer()).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    let (status, body) = get(
        &app,
        "/api/jobs/assignments?for=me&review_independence=true&offset=0",
        viewer(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["review_independence"], 1);
    assert_eq!(body["total"], legacy["total"]);
    assert_eq!(body["total"], 3);
    assert!(legacy.get("review_independence").is_none());
    assert!(
        legacy["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.get("review_independence").is_none())
    );
    let rows = body["data"].as_array().unwrap();
    let reading = |title: &str| &rows.iter().find(|row| row["job_title"] == title).unwrap()["review_independence"];
    assert_eq!(
        reading("Repaired by viewer"),
        &json!({"state":"refused", "reason":"latest-editor"})
    );
    assert_eq!(reading("Earlier editor"), &json!({"state":"independent"}));
    assert_eq!(
        reading("No recorded editor"),
        &json!({"state":"refused", "reason":"no-editor-recorded"})
    );
    let (status, scoped) = get(
        &app,
        "/api/jobs/assignments?for=me&review_independence=true",
        Some(user_header(ALIAS, "sales")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{scoped}");
    assert_eq!(scoped["total"], 3);
    assert!(
        scoped["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["review_independence"] == json!({"state": "unread"}))
    );
    let (status, _) = get(
        &app,
        "/api/jobs/assignments?assignee_id=agent-claude&review_independence=true",
        viewer(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn assignments_expose_only_the_current_blocker_label() {
    let (app, jobs) = app(registry());
    for (title, metadata) in [
        (
            "step",
            json!({
                "waiting_on": "12345678-0000-4000-8000-000000000000",
                "waiting_on_step": "merged",
                "waiting_on_why": "not projected",
            }),
        ),
        ("packet", json!({"waiting_on": "87654321"})),
        (
            "cleared",
            json!({"waiting_on": "", "waiting_on_step": "merged"}),
        ),
        ("deferred", json!({})),
    ] {
        let priority = match title {
            "deferred" => Priority::Standard,
            _ => Priority::Urgent,
        };
        let job = Job {
            status: JobStatus::Open,
            metadata,
            ..Job::new(
                "backlog-item",
                Subject::new("custom", "blocks"),
                title,
                AGENT,
                priority,
                NaiveDate::from_ymd_opt(2026, 11, 29).unwrap(),
            )
        };
        jobs.create_job(&job).await.unwrap();
        if title == "deferred" {
            // No ordinary write may make a deferral, so this is its door.
            let (by, at) = ("automation:test", "2026-11-29T00:00:00Z");
            let why = "not projected";
            let patch = boss_jobs::block::defer_patch("2027-01-05", why, by, None, by, at);
            let key = uuid::Uuid::new_v4();
            let command = boss_jobs::block::guarded_deferral(&job.metadata, patch, key);
            let stamp = EventStamp::new("jobs", boss_core::actor::ActorId::automation("test"));
            jobs.conditional_job_metadata_at(&job.id, &command, None, &stamp)
                .await
                .unwrap();
        }
        let mut step = Step::new(job.id, "task", "Build", 0).with_assignee(AGENT);
        step.status = StepStatus::Ready;
        jobs.add_step(&step).await.unwrap();
    }

    let uri = "/api/jobs/assignments?for=me&held=own&offset=0&limit=20";
    let (status, body) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let rows = body["data"].as_array().unwrap();
    let row = |title| rows.iter().find(|row| row["job_title"] == title).unwrap();
    assert_eq!(row("step")["blocked_on"], "12345678:merged");
    assert_eq!(row("packet")["blocked_on"], "87654321");
    assert!(row("cleared").get("blocked_on").is_none());
    assert_eq!(row("deferred")["deferred"], "deferred until 2027-01-05");
    assert!(row("packet").get("deferred").is_none());
    assert_eq!(row("step")["step"]["status"], "ready");
    assert!(!body.to_string().contains("not projected"));
}

#[tokio::test]
async fn recovery_snapshot_changes_at_exact_observation_expiry() {
    let clock = Arc::new(boss_clock_client::InMemoryClockClient::new(
        boss_clock_client::ClockNow {
            now: t("2026-11-28T23:59:59.999999999Z"),
            simulated: false,
            epoch_start: None,
            epoch_end: None,
            paused: false,
            restart_in_progress: false,
            warp_factor: None,
        },
    ));
    let (app, jobs) = app_with_clock(registry(), None, clock.clone());
    let job = Job {
        status: JobStatus::Open,
        metadata: json!({"held_days":7,"recovered_at":"2026-11-22T00:00:00Z"}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "boundary"),
            "Exact boundary",
            AGENT,
            Priority::Scheduled,
            NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Triage", 0).with_assignee(AGENT);
    step.status = StepStatus::Ready;
    jobs.add_step(&step).await.unwrap();
    let uri = "/api/jobs/assignments?for=me&held=own&offset=0&limit=20";
    let (_, before) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
    use boss_clock_client::ClockClient;
    let mut reading = clock.now().await;
    reading.now = t("2026-11-29T00:00:00Z");
    clock.set(reading);
    let (_, after) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
    assert_eq!(before["data"][0]["recovery_window"]["state"], "waiting");
    assert_eq!(after["data"][0]["recovery_window"]["state"], "elapsed");
    assert_ne!(
        before["snapshot"], after["snapshot"],
        "pages must not silently mix different explanations"
    );
    assert_eq!(before["data"][0]["step"], after["data"][0]["step"]);
}

#[async_trait]
impl boss_clock_client::ClockClient for UnreadClock {
    async fn now(&self) -> boss_clock_client::ClockNow {
        panic!("recovery observation must use the fallible clock read")
    }
    async fn try_now(
        &self,
    ) -> Result<boss_clock_client::ClockNow, boss_clock_client::ClockClientError> {
        Err(boss_clock_client::ClockClientError::Transport(
            "fixture clock unavailable".into(),
        ))
    }
}

#[tokio::test]
async fn unread_recovery_clock_keeps_the_row_and_reports_unknown() {
    let (app, jobs) = app_with_clock(registry(), None, Arc::new(UnreadClock));
    let job = Job {
        status: JobStatus::Open,
        metadata: json!({"held_days":7,"recovered_at":"2000-01-01T00:00:00Z"}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "clock"),
            "Unread clock",
            AGENT,
            Priority::Scheduled,
            NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
        )
    };
    jobs.create_job(&job).await.unwrap();
    let mut step = Step::new(job.id, "task", "Triage", 0).with_assignee(AGENT);
    step.status = StepStatus::Ready;
    jobs.add_step(&step).await.unwrap();
    for uri in [
        "/api/jobs/assignments?for=me&held=own&offset=0&limit=20",
        "/api/jobs/assignments?all_assigned=true",
    ] {
        let (status, body) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], 1);
        assert_eq!(body["data"][0]["recovery_window"]["state"], "unknown");
        assert_eq!(body["data"][0]["step"]["status"], "ready");
    }
}

#[tokio::test]
async fn assignments_preserve_work_and_explain_the_recovery_observation() {
    let (app, jobs) = app(registry());
    for (title, metadata, status) in [
        (
            "waiting",
            json!({"recovered_at":"2099-01-01T00:00:00Z","held_days":7,"private_brief":"do not project"}),
            StepStatus::Ready,
        ),
        (
            "taken",
            json!({"recovered_at":"2099-01-01T00:00:00Z","held_days":7}),
            StepStatus::Active,
        ),
        (
            "unknown",
            json!({"recovered_at":"bad","held_days":7}),
            StepStatus::Ready,
        ),
        ("ordinary", Value::Null, StepStatus::Ready),
        (
            "elapsed",
            json!({"recovered_at":"2000-01-01T00:00:00Z","held_days":7}),
            StepStatus::Ready,
        ),
    ] {
        let job = Job {
            status: JobStatus::Open,
            metadata,
            ..Job::new(
                "backlog-item",
                Subject::new("custom", "recovery"),
                title,
                AGENT,
                Priority::Scheduled,
                NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(),
            )
        };
        jobs.create_job(&job).await.unwrap();
        let mut step = Step::new(job.id, "task", "Triage", 0).with_assignee(AGENT);
        step.status = status;
        jobs.add_step(&step).await.unwrap();
    }
    let uri = "/api/jobs/assignments?for=me&held=own&offset=0&limit=20";
    let (status, body) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 5);
    let rows = body["data"].as_array().unwrap();
    let row = |title| rows.iter().find(|row| row["job_title"] == title).unwrap();
    assert_eq!(row("waiting")["recovery_window"]["state"], "waiting");
    assert_eq!(
        row("waiting")["recovery_window"]["until"],
        "2099-01-08T00:00:00Z"
    );
    assert_eq!(row("taken")["step"]["status"], "active");
    assert_eq!(row("taken")["step"]["assignee_id"], AGENT);
    assert_eq!(row("unknown")["recovery_window"]["state"], "unknown");
    assert!(row("ordinary")["recovery_window"].is_null());
    assert_eq!(row("elapsed")["recovery_window"]["state"], "elapsed");
    assert!(!body.to_string().contains("do not project"));
    let (_, again) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
    assert_eq!(
        body["snapshot"], again["snapshot"],
        "clock sampling must not churn queue identity"
    );
    let (_, bulk) = get(
        &app,
        "/api/jobs/assignments?all_assigned=true",
        Some(user_header(ALIAS, "platform-admin")),
    )
    .await;
    assert_eq!(bulk["data"].as_array().unwrap().len(), 5);
    let waiting = bulk["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["job_title"] == "waiting")
        .unwrap();
    assert_eq!(
        waiting["recovery_window"]["state"], "waiting",
        "bulk read must use the same explanation"
    );
}

fn t(rfc3339: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(rfc3339).unwrap().into()
}

fn user_header(id: &str, role: &str) -> String {
    serde_json::to_string(&User {
        id: id.to_string(),
        role: role.to_string(),
        access_tier: AccessTier::Operator,
        territory_account_ids: Vec::new(),
        direct_report_ids: Vec::new(),
        department: Some("it".to_string()),
    })
    .expect("a User always serialises")
}

/// A registry that cannot answer.
struct DarkRegistry;

#[async_trait]
impl AgentsRegistry for DarkRegistry {
    async fn resolve_login(&self, _: &str) -> Result<Option<String>, AgentsError> {
        Err(AgentsError::Storage("registry dark".into()))
    }
    async fn list(&self) -> Result<Vec<AgentRow>, AgentsError> {
        Err(AgentsError::Storage("registry dark".into()))
    }
    async fn publish(
        &self,
        _: &[AgentInput],
        _: PublishMode,
        _: &EventStamp,
    ) -> Result<AgentsBatchOutcome, AgentsError> {
        Err(AgentsError::Storage("registry dark".into()))
    }
    async fn list_automations(
        &self,
    ) -> Result<Vec<boss_jobs::agents::AutomationActor>, AgentsError> {
        Err(AgentsError::Storage("registry dark".into()))
    }
    async fn declare_automations(
        &self,
        _: &[boss_jobs::agents::AutomationActor],
        _: &EventStamp,
    ) -> Result<boss_jobs::agents::AutomationsSeedOutcome, AgentsError> {
        Err(AgentsError::Storage("registry dark".into()))
    }
}

fn app(agents: Arc<dyn AgentsRegistry>) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_reporter(agents, None)
}

fn app_with_reporter(
    agents: Arc<dyn AgentsRegistry>,
    reporter: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_clock(
        agents,
        reporter,
        Arc::new(boss_clock_client::WallClockClient),
    )
}

fn app_with_clock(
    agents: Arc<dyn AgentsRegistry>,
    reporter: Option<Arc<boss_policy_client::role_guard::RoleGuardReporter>>,
    clock: Arc<dyn boss_clock_client::ClockClient>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
            .allow("guest", Action::Read, Resource::job(), Scope::All)
            // A NARROWED scope — its own packets only (backlog e2519eca
            // item 2): it cannot read the runs whole.
            .allow("sales", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        role_guards: reporter,
        agent_budget: Some(Arc::new(BudgetDoor {
            agents,
            runs: Arc::new(InMemoryAgentRuns::new(Vec::new())),
        })),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            clock,
        )
    };
    (router(state), jobs)
}

#[tokio::test]
async fn for_me_reports_role_selection_without_dropping_alias_work() {
    use boss_policy_client::role_guard::RoleGuardReporter;
    use boss_policy_client::role_reader::{RegistryRoles, RoleSnapshotClock, SnapshotRoleReader};
    use boss_policy_client::role_reporting::{ReportMode, ReportTally};
    use std::time::{Duration, Instant};
    struct Clock;
    impl RoleSnapshotClock for Clock {
        fn now(&self) -> Instant {
            Instant::now()
        }
    }
    let roles = Arc::new(SnapshotRoleReader::new(
        Duration::from_secs(30),
        Arc::new(Clock),
    ));
    let ticket = roles.begin_refresh();
    assert!(roles.finish_refresh(ticket, Ok(RegistryRoles::from_sources(
        json!({"data":[{"id":AGENT,"aliases":[ALIAS],"role":"engineering-agent"}], "total":1}),
        json!({"data":[], "total":0}), json!([]),
    ).unwrap())));
    let tally = Arc::new(ReportTally::new(20));
    let (app, jobs) = app_with_reporter(
        registry(),
        Some(Arc::new(RoleGuardReporter::new(
            roles,
            tally.clone(),
            Arc::new(ReportMode::Report),
        ))),
    );
    seed(&jobs).await;
    let (status, body) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(ALIAS, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(titles(&body), ["claimable", "on the alias", "on the id"]);
    assert_eq!(body["for"]["ids"], json!([ALIAS, AGENT]));
    let reports = tally.snapshot();
    let observations: Vec<_> = reports
        .rows
        .iter()
        .filter(|row| row.observation.resource == "assignments-for-me-roles")
        .collect();
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].observation.would_change_scope, Some(true));
    assert_eq!(observations[0].observation.would_deny, None);
}

fn registry() -> Arc<dyn AgentsRegistry> {
    Arc::new(InMemoryAgents::new().with_agent(AGENT, [ALIAS]))
}

/// One open packet with a step for each case: on the alias, on the
/// agent's id, claimable by the viewer's role, someone else's, and
/// claimable by a role the viewer does not hold.
async fn seed(jobs: &InMemoryJobs) {
    let job = Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "s"),
            "an item",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 9, 27).unwrap(),
        )
    };
    jobs.create_job_at(&job, t("2026-09-27T00:00:00Z"), &[])
        .await
        .unwrap();
    let step = |title: &str, order: i32, assignee: Option<&str>, status: StepStatus, md: Value| {
        let mut s = Step::new(job.id, "task", title, order);
        s.id = StepId::new();
        s.spec_slug = Some(title.replace(' ', "-"));
        s.assignee_id = assignee.map(str::to_string);
        s.status = status;
        s.metadata = md;
        s
    };
    for s in [
        step("on the alias", 0, Some(ALIAS), StepStatus::Ready, json!({})),
        step("on the id", 1, Some(AGENT), StepStatus::Active, json!({})),
        step(
            "claimable",
            2,
            None,
            StepStatus::Ready,
            json!({ "authority_role": "platform-admin" }),
        ),
        step("theirs", 3, Some("emp-david"), StepStatus::Ready, json!({})),
        step(
            "not my role",
            4,
            None,
            StepStatus::Ready,
            json!({ "authority_role": "brewer" }),
        ),
    ] {
        jobs.add_step_at(&s, t("2026-09-27T00:00:00Z"), &[])
            .await
            .unwrap();
    }
}

async fn get(app: &axum::Router, uri: &str, header: Option<String>) -> (StatusCode, Value) {
    let mut req = Request::get(uri);
    if let Some(h) = header {
        req = req.header("x-boss-user", h);
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
    (status, v)
}

fn titles(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data in {v}"))
        .iter()
        .filter_map(|r| r["step"]["title"].as_str().map(str::to_string))
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn for_me_reads_the_viewer_its_aliases_and_the_roles_it_holds() {
    let (app, jobs) = app(registry());
    seed(&jobs).await;
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        titles(&v),
        ["claimable", "on the alias", "on the id"],
        "{v}"
    );
    assert_eq!(v["total"], 3, "{v}");
    assert_eq!(
        v["for"],
        json!({ "ids": [AGENT, ALIAS], "roles": ["platform-admin"] }),
        "the read says whom it read for"
    );

    // Control on the same connection: the bare selector for the id
    // alone misses the alias's row — the gap `for=me` closes.
    let (_, bare) = get(
        &app,
        &format!("/api/jobs/assignments?assignee_id={AGENT}"),
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(titles(&bare), ["on the id"], "{bare}");
}

#[tokio::test]
async fn a_viewer_nobody_named_is_refused_not_answered_empty() {
    let (app, jobs) = app(registry());
    seed(&jobs).await;
    let (status, v) = get(&app, "/api/jobs/assignments?for=me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{v}");
}

#[tokio::test]
async fn a_dark_registry_is_a_503_not_the_viewer_read_alone() {
    let (app, jobs) = app(Arc::new(DarkRegistry));
    seed(&jobs).await;
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert!(v.to_string().contains("agents registry"), "{v}");
}

/// A CLAIM IN MY QUEUE SAYS WHETHER ANYONE IS ON IT (backlog e2519eca
/// item 2). The top board's OUTRANKS row names an active claim's run or
/// says it is STALLED (8e9d3723), but NEEDS YOU and MY WORK are this
/// read, which carried no run at all — so the same claim read as in
/// hand one section down. Each ACTIVE row an agent holds now carries
/// the reading the board computes, from the one predicate
/// (`boss_jobs::outranks::claim_run`): the run building it, or
/// `no-run`. A ready row carries none (nothing has claimed it), and a
/// caller who cannot read every packet is told `unread`, never `no-run`.
#[tokio::test]
async fn an_active_claim_in_my_queue_names_its_run_or_says_it_has_none() {
    let (app, jobs) = app(registry());
    let item = |title: &str| Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "s"),
            title,
            "emp-david",
            Priority::Urgent,
            NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(),
        )
    };
    let worked = item("worked");
    let stalled = item("stalled");
    let waiting = item("waiting");
    for (job, status) in [
        (&worked, StepStatus::Active),
        (&stalled, StepStatus::Active),
        (&waiting, StepStatus::Ready),
    ] {
        jobs.create_job_at(job, t("2026-10-09T00:00:00Z"), &[])
            .await
            .unwrap();
        let mut build = Step::new(job.id, "task", "Build", 0);
        build.id = StepId::new();
        build.spec_slug = Some("build".into());
        build.assignee_id = Some(AGENT.into());
        build.status = status;
        jobs.add_step_at(&build, t("2026-10-09T00:00:00Z"), &[])
            .await
            .unwrap();
    }
    let run = Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: json!({ "packet": worked.id.to_string(), "step": "build" }),
        ..Job::new(
            "agent-run",
            Subject::new("custom", "r"),
            "builder run: worked",
            AGENT,
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(),
        )
    };
    jobs.create_job_at(&run, t("2026-10-09T00:00:00Z"), &[])
        .await
        .unwrap();
    let mut building = Step::new(run.id, "task", "Building", 0);
    building.id = StepId::new();
    building.spec_slug = Some("building".into());
    building.status = StepStatus::Active;
    jobs.add_step_at(&building, t("2026-10-09T00:00:00Z"), &[])
        .await
        .unwrap();

    let run_of = |v: &Value, title: &str| {
        v["data"]
            .as_array()
            .unwrap_or_else(|| panic!("no data in {v}"))
            .iter()
            .find(|r| r["job_title"] == title)
            .unwrap_or_else(|| panic!("{title} in the queue: {v}"))
            .get("run")
            .cloned()
    };
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        run_of(&v, "worked"),
        Some(json!({ "state": "building", "run": run.id.to_string() })),
        "{v}"
    );
    assert_eq!(
        run_of(&v, "stalled"),
        Some(json!({ "state": "no-run" })),
        "{v}"
    );
    assert_eq!(run_of(&v, "waiting"), None, "a ready row has no claim: {v}");

    // A caller who reads only its own packets would not see the run
    // another actor owns, so judging it would be a confident wrong
    // "no-run". It is told the runs were not read.
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "sales")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        run_of(&v, "stalled"),
        Some(json!({ "state": "unread" })),
        "{v}"
    );
}

/// A REVIEWER THAT DELIVERED AND CLOSED IS NOT A STALLED CLAIM IN MY
/// QUEUE (backlog 06a6a11a). Orient's MY WORK printed car 4bfaa1f9's
/// review `STALLED: claimed, no open run` on 2026-11-17, though the run
/// its review step names (950a5222) had recorded CHANGES at the car's
/// head, reported and closed. Through the real router: the closed run
/// the step's `agent_run` edge names is read by id, its verdict at the
/// step's head reads `delivered`, and the same verdict once the hold has
/// moved to another head reads `no-run` again.
#[tokio::test]
async fn a_closed_reviewer_with_a_current_head_verdict_reads_delivered_not_no_run() {
    const H1: &str = "1152416e7552a88f91f19279218c052514873dcc";
    const H2: &str = "36370f8e517616a7d2ac9c9f6ac89831aa33154e";
    let (app, jobs) = app(registry());
    let day = NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
    let mut runs = Vec::new();
    for (title, hold_sha) in [("at the head", H1), ("moved on", H2)] {
        let car = Job {
            id: JobId::new(),
            status: JobStatus::Open,
            metadata: json!({}),
            ..Job::new(
                "ship-a-change",
                Subject::new("custom", "c"),
                title,
                "emp-david",
                Priority::Standard,
                day,
            )
        };
        jobs.create_job_at(&car, t("2026-11-17T00:00:00Z"), &[])
            .await
            .unwrap();
        let run = Job {
            id: JobId::new(),
            status: JobStatus::Closed,
            metadata: json!({
                "packet": car.id.to_string(), "step": "review",
                "review": {"car": car.id.to_string(), "verdict": "changes", "reviewed_sha": H1},
            }),
            ..Job::new(
                "agent-run",
                Subject::new("custom", "r"),
                "reviewer run",
                AGENT,
                Priority::Standard,
                day,
            )
        };
        jobs.create_job_at(&run, t("2026-11-17T00:00:00Z"), &[])
            .await
            .unwrap();
        let mut review = Step::new(car.id, "task", "Open for review", 0);
        review.id = StepId::new();
        review.spec_slug = Some("review".into());
        review.assignee_id = Some(AGENT.into());
        review.status = StepStatus::Active;
        review.metadata = json!({
            "hold": "adversarial review", "hold_sha": hold_sha, "agent_run": run.id.to_string(),
        });
        jobs.add_step_at(&review, t("2026-11-17T00:00:00Z"), &[])
            .await
            .unwrap();
        runs.push(run.id.to_string());
    }
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let run_of = |title: &str| {
        v["data"]
            .as_array()
            .unwrap_or_else(|| panic!("no data in {v}"))
            .iter()
            .find(|r| r["job_title"] == title)
            .unwrap_or_else(|| panic!("{title} in the queue: {v}"))
            .get("run")
            .cloned()
    };
    assert_eq!(
        run_of("at the head"),
        Some(json!({ "state": "delivered", "run": runs[0], "verdict": "changes", "head": H1 })),
        "{v}"
    );
    assert_eq!(
        run_of("moved on"),
        Some(json!({ "state": "no-run" })),
        "{v}"
    );
}

/// A NAMED RUN THAT COULD NOT BE READ IS UNREAD, NOT GONE (backlog
/// 06a6a11a, review run 5839100c CHANGES at 85beb6d2). The by-id read of
/// the runs a claim's `agent_run` edge names answered a storage failure
/// with no runs, so a claim pointing at a delivered current-head review
/// read `no-run` and the board printed it STALLED — the false alarm this
/// car exists to remove, back under a failed read. Through the real
/// router, one request, three claims: the run whose row read fails reads
/// `unread`; a run read successfully and not found stays `no-run`, the
/// abandoned claim it is; and the delivered review beside them still
/// reads `delivered` — one bad row unreads only its own claim.
#[tokio::test]
async fn a_named_run_that_could_not_be_read_is_unread_and_one_not_found_is_no_run() {
    const H1: &str = "1152416e7552a88f91f19279218c052514873dcc";
    let (app, jobs) = app(registry());
    let day = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
    let mut runs = std::collections::BTreeMap::new();
    for title in ["unreadable run", "run not found", "delivered beside them"] {
        let car = Job {
            id: JobId::new(),
            status: JobStatus::Open,
            metadata: json!({}),
            ..Job::new(
                "ship-a-change",
                Subject::new("custom", "c"),
                title,
                "emp-david",
                Priority::Standard,
                day,
            )
        };
        jobs.create_job_at(&car, t("2026-11-26T00:00:00Z"), &[])
            .await
            .unwrap();
        let run = Job {
            id: JobId::new(),
            status: JobStatus::Closed,
            metadata: json!({
                "packet": car.id.to_string(), "step": "review",
                "review": {"car": car.id.to_string(), "verdict": "changes", "reviewed_sha": H1},
            }),
            ..Job::new(
                "agent-run",
                Subject::new("custom", "r"),
                "reviewer run",
                AGENT,
                Priority::Standard,
                day,
            )
        };
        // The not-found claim names a run id that was never filed.
        if title != "run not found" {
            jobs.create_job_at(&run, t("2026-11-26T00:00:00Z"), &[])
                .await
                .unwrap();
        }
        if title == "unreadable run" {
            jobs.fail_job_read(&run.id);
        }
        let mut review = Step::new(car.id, "task", "Open for review", 0);
        review.id = StepId::new();
        review.spec_slug = Some("review".into());
        review.assignee_id = Some(AGENT.into());
        review.status = StepStatus::Active;
        review.metadata = json!({
            "hold": "adversarial review", "hold_sha": H1, "agent_run": run.id.to_string(),
        });
        jobs.add_step_at(&review, t("2026-11-26T00:00:00Z"), &[])
            .await
            .unwrap();
        runs.insert(title, run.id.to_string());
    }
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let run_of = |title: &str| {
        v["data"]
            .as_array()
            .unwrap_or_else(|| panic!("no data in {v}"))
            .iter()
            .find(|r| r["job_title"] == title)
            .unwrap_or_else(|| panic!("{title} in the queue: {v}"))
            .get("run")
            .cloned()
    };
    assert_eq!(
        run_of("unreadable run"),
        Some(json!({ "state": "unread" })),
        "a failed read is unread, never stalled: {v}"
    );
    assert_eq!(
        run_of("run not found"),
        Some(json!({ "state": "no-run" })),
        "a run read and not found is still an abandoned claim: {v}"
    );
    assert_eq!(
        run_of("delivered beside them"),
        Some(
            json!({ "state": "delivered", "run": runs["delivered beside them"],
                     "verdict": "changes", "head": H1 })
        ),
        "{v}"
    );
}

/// One open urgent item whose `build` step `who` holds ACTIVE.
async fn claimed_item(jobs: &InMemoryJobs, title: &str, who: &str) -> Job {
    let item = Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "s"),
            title,
            who,
            Priority::Urgent,
            NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(),
        )
    };
    jobs.create_job_at(&item, t("2026-10-09T00:00:00Z"), &[])
        .await
        .unwrap();
    let mut build = Step::new(item.id, "task", "Build", 0);
    build.id = StepId::new();
    build.spec_slug = Some("build".into());
    build.assignee_id = Some(who.into());
    build.status = StepStatus::Active;
    jobs.add_step_at(&build, t("2026-10-09T00:00:00Z"), &[])
        .await
        .unwrap();
    item
}

/// The `run` a titled row of a queue read carries, if any.
fn run_on(v: &Value, title: &str) -> Option<Value> {
    v["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data in {v}"))
        .iter()
        .find(|r| r["job_title"] == title)
        .unwrap_or_else(|| panic!("{title} in the queue: {v}"))
        .get("run")
        .cloned()
}

/// A PERSON'S OWN CLAIM CARRIES NO RUN, EVEN WHEN THE RUNS WERE NOT READ
/// (backlog 1927aca5, landed-review da21596d of car 181a77e3). A
/// `self`-scoped caller cannot read the runs whole, but the agents
/// registry IS read, so it is known that a person holds the step — and
/// a person's claim never has a run. It read `unread`, which `boss
/// orient` prints in NEEDS YOU and MY WORK as a run nobody could read.
#[tokio::test]
async fn a_persons_own_claim_carries_no_run_under_a_narrowed_scope() {
    let (app, jobs) = app(registry());
    claimed_item(&jobs, "mine", "emp-sam").await;
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header("emp-sam", "sales")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(run_on(&v, "mine"), None, "a person's claim has no run: {v}");
}

/// A CUT PAGE OF RUNS IS DISCARDED BEFORE ITS STEPS ARE READ (backlog
/// 1927aca5, landed-review da21596d finding 2). The queue judges a
/// claim only on a WHOLE read of the open runs, and the read fetched
/// every run's steps — up to a page of them, one sequential read each —
/// and only then dropped the page as cut, so past a page of open runs
/// every `for=me` with an active row paid a thousand reads to answer
/// `unread`. Measured here on the answer AND on the store: the claim
/// still reads `unread`, and no run's steps were read for it. The
/// in-memory store answers the assignments query itself by scanning
/// every open packet's steps (the port's default; Postgres is one
/// JOIN), so the measure is against a CONTROL — an open packet that is
/// not a run, which only that scan reads: each run's steps are read no
/// more often than the control's.
#[tokio::test]
async fn a_cut_page_of_runs_reads_unread_without_reading_any_runs_steps() {
    let (app, jobs) = app(registry());
    let item = claimed_item(&jobs, "claimed", AGENT).await;
    let control = Job {
        id: JobId::new(),
        status: JobStatus::Open,
        metadata: json!({}),
        ..Job::new(
            "backlog-item",
            Subject::new("custom", "c"),
            "control",
            "emp-david",
            Priority::Standard,
            NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(),
        )
    };
    jobs.create_job_at(&control, t("2026-10-09T00:00:00Z"), &[])
        .await
        .unwrap();
    let mut runs = Vec::new();
    // One more than the page the read takes (`MAX_LIMIT`, 1000).
    for n in 0..1001 {
        let run = Job {
            id: JobId::new(),
            status: JobStatus::Open,
            metadata: json!({ "packet": item.id.to_string(), "step": "build" }),
            ..Job::new(
                "agent-run",
                Subject::new("custom", "r"),
                format!("builder run {n}"),
                AGENT,
                Priority::Standard,
                NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(),
            )
        };
        jobs.create_job_at(&run, t("2026-10-09T00:00:00Z"), &[])
            .await
            .unwrap();
        runs.push(run.id);
    }
    // Only the request's reads count, not admission's.
    let before: Vec<usize> = runs.iter().map(|id| jobs.steps_reads(id)).collect();
    let control_before = jobs.steps_reads(&control.id);
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me",
        Some(user_header(AGENT, "platform-admin")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(run_on(&v, "claimed"), Some(json!({ "state": "unread" })));
    let scanned = jobs.steps_reads(&control.id) - control_before;
    let over: usize = runs
        .iter()
        .zip(before)
        .filter(|(id, was)| jobs.steps_reads(id) - was > scanned)
        .count();
    assert_eq!(
        over, 0,
        "runs whose steps were read for a page that was then discarded"
    );
}

#[tokio::test]
async fn an_unknown_for_or_one_beside_a_selector_is_refused() {
    let (app, _) = app(registry());
    let who = || Some(user_header(AGENT, "platform-admin"));
    let (status, v) = get(&app, "/api/jobs/assignments?for=everyone", who()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let (status, v) = get(
        &app,
        "/api/jobs/assignments?for=me&assignee_id=emp-david",
        who(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
}

/// Five packets, one ready step each: three nominated to the agent's id
/// opened first, then two nominated to its alias opened LAST — the
/// newest nominations, which sort past any cut (backlog 09074ada).
async fn seed_past_the_cut(jobs: &InMemoryJobs) {
    let nominations = [
        (AGENT, "2026-10-01"),
        (AGENT, "2026-10-02"),
        (AGENT, "2026-10-03"),
        (ALIAS, "2026-10-04"),
        (ALIAS, "2026-10-05"),
    ];
    for (n, (who, day)) in nominations.into_iter().enumerate() {
        let opened = NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
        let job = Job {
            id: JobId::new(),
            status: JobStatus::Open,
            metadata: json!({}),
            ..Job::new(
                "backlog-item",
                Subject::new("custom", "s"),
                format!("nomination {n}"),
                "emp-david",
                Priority::Standard,
                opened,
            )
        };
        let at = t(&format!("{day}T00:00:00Z"));
        jobs.create_job_at(&job, at, &[]).await.unwrap();
        let mut s = Step::new(job.id, "task", format!("nomination {n}"), 0);
        s.id = StepId::new();
        s.spec_slug = Some("build".into());
        s.assignee_id = Some(who.to_string());
        s.status = StepStatus::Ready;
        jobs.add_step_at(&s, at, &[]).await.unwrap();
    }
}

#[tokio::test]
async fn explicit_assignment_pages_reach_the_tail_and_bind_one_queue_snapshot() {
    let (app, jobs) = app(registry());
    seed_past_the_cut(&jobs).await;
    let who = || Some(user_header(ALIAS, "platform-admin"));
    let (status, first) = get(&app, "/api/jobs/assignments?for=me&limit=3&offset=0", who()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["offset"], 0);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["total"], 5);
    let (status, last) = get(&app, "/api/jobs/assignments?for=me&limit=3&offset=3", who()).await;
    assert_eq!(status, StatusCode::OK, "{last}");
    assert_eq!(titles(&last), vec!["nomination 3", "nomination 4"]);
    assert_eq!(last["offset"], 3);
    assert_eq!(last["has_more"], false);
    assert_eq!(last["snapshot"], first["snapshot"]);
    assert!(first["snapshot"].as_str().is_some_and(|s| s.len() == 64));
    let mut all = titles(&first);
    all.extend(titles(&last));
    assert_eq!(all.len(), 5);
    claimed_item(&jobs, "new queue member", AGENT).await;
    let (_, changed) = get(&app, "/api/jobs/assignments?for=me&limit=3&offset=0", who()).await;
    assert_ne!(changed["snapshot"], first["snapshot"]);
}

#[tokio::test]
async fn assignment_paging_refuses_bad_offsets_and_non_viewer_selectors() {
    let (app, _) = app(registry());
    for uri in [
        "/api/jobs/assignments?for=me&offset=-1",
        "/api/jobs/assignments?for=me&offset=50001",
        "/api/jobs/assignments?assignee_id=agent-claude&offset=0",
    ] {
        let (status, body) = get(&app, uri, Some(user_header(ALIAS, "platform-admin"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}

#[tokio::test]
async fn assignment_pages_include_rows_beyond_the_legacy_thousand_row_ceiling() {
    let (app, jobs) = app(registry());
    let job = claimed_item(&jobs, "large queue", AGENT).await;
    let at = t("2026-11-09T00:00:00Z");
    for n in 0..1001 {
        let mut step = Step::new(job.id, "task", format!("tail {n}"), n + 1);
        step.spec_slug = Some(format!("tail-{n}"));
        step.status = StepStatus::Ready;
        step.assignee_id = Some(AGENT.into());
        jobs.add_step_at(&step, at, &[]).await.unwrap();
    }
    let who = || Some(user_header(ALIAS, "platform-admin"));
    let (_, first) = get(
        &app,
        "/api/jobs/assignments?for=me&limit=1000&offset=0",
        who(),
    )
    .await;
    let (_, last) = get(
        &app,
        "/api/jobs/assignments?for=me&limit=1000&offset=1000",
        who(),
    )
    .await;
    assert_eq!(first["total"], 1002);
    assert_eq!(first["data"].as_array().unwrap().len(), 1000);
    assert_eq!(last["data"].as_array().unwrap().len(), 2);
    assert_eq!(last["has_more"], false);
    assert_eq!(first["snapshot"], last["snapshot"]);
    let (status, _) = get(
        &app,
        "/api/jobs/assignments?for=me&limit=1000&offset=0",
        Some(user_header(AGENT, "sales")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a scoped source cut is not a complete page"
    );
}

#[tokio::test]
async fn assignment_pages_preserve_the_viewers_narrowed_scope() {
    let (app, jobs) = app(registry());
    seed_past_the_cut(&jobs).await;
    claimed_item(&jobs, "another actors private claim", "agent-someone").await;
    let who = || Some(user_header(AGENT, "sales"));
    let (_, legacy) = get(&app, "/api/jobs/assignments?for=me&limit=1000", who()).await;
    let (_, first) = get(&app, "/api/jobs/assignments?for=me&limit=2&offset=0", who()).await;
    let (_, last) = get(&app, "/api/jobs/assignments?for=me&limit=2&offset=2", who()).await;
    let mut rows = titles(&first);
    rows.extend(titles(&last));
    rows.sort();
    assert_eq!(rows, titles(&legacy));
    assert!(!rows.iter().any(|s| s.contains("private claim")));
    assert_eq!(first["snapshot"], last["snapshot"]);
}

/// A for=me answer cut at its limit SAYS it was cut (backlog 09074ada).
/// Until then `total` was counted after the cut, so three rows of five
/// answered `total: 3` — indistinguishable from a whole queue — and the
/// alias's two newest nominations simply were not there. `boss dispatch
/// --next` read that as the caller's whole inbox and reported "none
/// nominated" past 1000 rows. The total is now counted before the cut,
/// and `truncated` names a cut answer; a whole answer says false.
#[tokio::test]
async fn a_for_me_answer_cut_at_its_limit_says_it_was_cut() {
    let (app, jobs) = app(registry());
    seed_past_the_cut(&jobs).await;
    let who = || Some(user_header(AGENT, "platform-admin"));

    let (status, cut) = get(&app, "/api/jobs/assignments?for=me&limit=3", who()).await;
    assert_eq!(status, StatusCode::OK, "{cut}");
    assert_eq!(cut["data"].as_array().map(Vec::len), Some(3), "{cut}");
    assert_eq!(
        titles(&cut),
        ["nomination 0", "nomination 1", "nomination 2"],
        "the oldest three survive the cut: {cut}"
    );
    assert_eq!(cut["total"], 5, "total counted before the cut: {cut}");
    assert_eq!(cut["truncated"], true, "a cut answer says so: {cut}");

    // A cut on ONE spelling's own read is a cut too: the agent's id
    // holds three rows, so at limit=2 that read alone was full.
    let (_, one) = get(&app, "/api/jobs/assignments?for=me&limit=2", who()).await;
    assert_eq!(one["truncated"], true, "{one}");
    assert!(
        one["total"].as_u64().is_some_and(|t| t > 2),
        "a cut total is never the rows handed back: {one}"
    );

    // Controls: exactly at the limit and above it, the answer is whole.
    for limit in [5, 10] {
        let (_, whole) = get(
            &app,
            &format!("/api/jobs/assignments?for=me&limit={limit}"),
            who(),
        )
        .await;
        assert_eq!(whole["data"].as_array().map(Vec::len), Some(5), "{whole}");
        assert_eq!(whole["total"], 5, "{whole}");
        assert_eq!(whole["truncated"], false, "limit={limit}: {whole}");
    }
}

/// `held=own` DROPS THE ROLE HALF OF `for=me`, AND SAYS SO (backlog
/// fa402f71). Measured 2026-11-21: agent-claude-b's `for=me` held 1452
/// rows, 930 of the first 1000 role-held by platform-admin and nobody's
/// in particular, while its own assignments were 60. The urgent-first
/// door counts only the caller's own rows, yet it had to page the whole
/// role queue — and a write to ANY of those 1452 steps between pages
/// drifted the snapshot, so every dispatch refused. `held=own` reads the
/// viewer's ids and aliases alone, whole and unpaged at that size, and
/// echoes `held: "own"` (with `roles: []`) in `for`, so a reader can
/// tell this answer from an older server's, which ignores the key and
/// answers the whole queue.
#[tokio::test]
async fn held_own_reads_only_the_viewers_own_rows_past_a_thousand_role_rows() {
    let (app, jobs) = app(registry());
    let job = claimed_item(&jobs, "a role-heavy queue", AGENT).await;
    let at = t("2026-11-09T00:00:00Z");
    for n in 0..1001 {
        let mut step = Step::new(job.id, "task", format!("role {n}"), n + 1);
        step.spec_slug = Some(format!("role-{n}"));
        step.status = StepStatus::Ready;
        step.metadata = json!({ "authority_role": "platform-admin" });
        jobs.add_step_at(&step, at, &[]).await.unwrap();
    }
    let mut alias = Step::new(job.id, "task", "on the alias", 2000);
    alias.spec_slug = Some("on-the-alias".into());
    alias.status = StepStatus::Ready;
    alias.assignee_id = Some(ALIAS.into());
    jobs.add_step_at(&alias, at, &[]).await.unwrap();
    let who = || Some(user_header(AGENT, "platform-admin"));

    // Control on the same connection: the whole queue is cut at 1000.
    let (status, whole) = get(&app, "/api/jobs/assignments?for=me&limit=1000", who()).await;
    assert_eq!(status, StatusCode::OK, "{whole}");
    assert_eq!(whole["truncated"], true, "the role queue passes the page");
    assert_eq!(whole["for"]["roles"], json!(["platform-admin"]));
    assert!(whole["for"].get("held").is_none(), "{}", whole["for"]);

    let (status, own) = get(
        &app,
        "/api/jobs/assignments?for=me&held=own&limit=1000",
        who(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(titles(&own), ["Build", "on the alias"], "{own}");
    assert_eq!(own["total"], 2, "{own}");
    assert_eq!(own["truncated"], false, "{own}");
    assert_eq!(
        own["for"],
        json!({ "ids": [AGENT, ALIAS], "roles": [], "held": "own" }),
        "the answer echoes the selector it honoured"
    );

    // Paged, every page carries the echo beside its snapshot.
    let (status, page) = get(
        &app,
        "/api/jobs/assignments?for=me&held=own&limit=1000&offset=0",
        who(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["for"]["held"], "own", "{page}");
    assert_eq!(page["total"], 2, "{page}");
    assert!(page["snapshot"].as_str().is_some_and(|s| s.len() == 64));

    // A `held` that is not `own`, or one without `for=me`, is refused —
    // never silently the whole queue.
    for uri in [
        "/api/jobs/assignments?for=me&held=role",
        "/api/jobs/assignments?held=own&assignee_id=agent-claude",
    ] {
        let (status, body) = get(&app, uri, who()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
}
