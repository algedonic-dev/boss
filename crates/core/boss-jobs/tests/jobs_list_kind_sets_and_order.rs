//! Generic inclusion/complement and server ordering preserve complete paged job scope.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_clock_client::{ClockClient, ClockNow, FixedClockClient};
use boss_core::job::{Job, JobId, JobStatus, Priority, Step, StepStatus, Subject};
use boss_core::partition::Partition;
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::InMemoryJobs;
use boss_jobs::JobsRepository;
use boss_jobs::http::{JobsApiState, router};
use boss_policy_client::{
    AccessTier, Action, FakePolicyClient, PolicyClient, Resource, Scope, User,
};
use boss_testing::RecordingEventBus;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
}

fn app() -> (Router, Arc<InMemoryJobs>) {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("ceo", Action::Read, Resource::job(), Scope::All)
            .allow("owner", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let clock: Arc<dyn ClockClient> = Arc::new(FixedClockClient::new(ClockNow {
        now: day(2026, 9, 14)
            .and_hms_opt(12, 0, 0)
            .expect("noon")
            .and_utc(),
        simulated: true,
        epoch_start: None,
        epoch_end: None,
        paused: false,
        restart_in_progress: false,
        warp_factor: None,
    }));
    let state = JobsApiState::minimal(jobs.clone(), bus, publisher, policy, clock);
    (router(state), jobs)
}

fn ceo() -> User {
    User {
        id: "emp-ceo".into(),
        role: "ceo".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

fn packet(n: u8, kind: &str, title: &str, metadata: serde_json::Value) -> Job {
    Job {
        id: JobId::from_uuid(
            Uuid::parse_str(&format!("00000000-0000-0000-0000-0000000000{n:02}")).expect("uuid"),
        ),
        status: JobStatus::Open,
        metadata,
        ..Job::new(
            kind,
            Subject::new("asset", "BOSSNET"),
            title,
            "emp-david",
            Priority::Standard,
            day(2026, 9, 1),
        )
    }
}

async fn get(app: &Router, query: &str) -> (StatusCode, String) {
    get_as(app, query, &ceo()).await
}

async fn get_as(app: &Router, query: &str, user: &User) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/jobs?{query}"))
                .header("x-boss-user", serde_json::to_string(user).expect("user"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    let status = resp.status();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn list(app: &Router, query: &str) -> serde_json::Value {
    let (status, body) = get(app, query).await;
    assert_eq!(status, StatusCode::OK, "GET /api/jobs?{query}: {body}");
    serde_json::from_str(&body).expect("json")
}

fn titles(body: &serde_json::Value) -> Vec<String> {
    body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|j| j["title"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn packet_budget_cohort_counts_only_the_authorized_open_page() {
    use boss_jobs::packet_budget::{BUDGET, WARN_AT};
    use serde_json::json;

    let (app, jobs) = app();
    let rows = [
        (1, JobStatus::Open, "emp-david", String::new()),
        (2, JobStatus::Open, "emp-david", "\n".repeat(WARN_AT / 2)),
        (
            3,
            JobStatus::Open,
            "emp-david",
            "\n".repeat((BUDGET - BUDGET / 20) / 2),
        ),
        (4, JobStatus::Open, "emp-david", "a".repeat(BUDGET)),
        (5, JobStatus::Open, "emp-other", "a".repeat(WARN_AT)),
        (6, JobStatus::Closed, "emp-david", "a".repeat(WARN_AT)),
        (7, JobStatus::Draft, "emp-david", "a".repeat(WARN_AT)),
    ];
    for (n, status, owner, evidence) in rows {
        let mut job = packet(
            n,
            "machine-a",
            "synthetic packet",
            json!({"evidence": evidence}),
        );
        job.status = status;
        job.owner_id = owner.into();
        jobs.create_job(&job).await.unwrap();
    }
    let owner = User {
        id: "emp-david".into(),
        role: "owner".into(),
        ..ceo()
    };
    let query = "kind=machine-a&budget_cohort=true&order=oldest";
    let (status, body) = get_as(&app, query, &owner).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cohort: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(cohort["status"], "open");
    assert_eq!(cohort["page"]["examined"], 4);
    assert_eq!(cohort["page"]["limit"], 32);
    assert_eq!(cohort["page"]["has_more"], false);
    assert_eq!(cohort["warning_band_from_bytes"], WARN_AT);
    assert_eq!(cohort["warning_band"], 1);
    assert_eq!(cohort["near_budget"], 1);
    assert_eq!(cohort["at_or_over_budget"], 1);
    assert_eq!(cohort["budget_bytes"], BUDGET);
    assert!(cohort.get("data").is_none());
    assert!(!body.contains("synthetic packet"));

    let (_, first) = get_as(&app, &format!("{query}&limit=2"), &owner).await;
    let (_, second) = get_as(&app, &format!("{query}&limit=2&offset=2"), &owner).await;
    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    let second: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(
        first["page"],
        json!({"offset": 0, "limit": 2, "examined": 2, "has_more": true})
    );
    assert_eq!(first["warning_band"], 1);
    assert_eq!(first["near_budget"], 0);
    assert_eq!(first["at_or_over_budget"], 0);
    assert_eq!(
        second["page"],
        json!({"offset": 2, "limit": 2, "examined": 2, "has_more": false})
    );
    assert_eq!(second["warning_band"], 0);
    assert_eq!(second["near_budget"], 1);
    assert_eq!(second["at_or_over_budget"], 1);

    let denied = User {
        role: "denied".into(),
        ..owner.clone()
    };
    assert_eq!(get_as(&app, query, &denied).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        get_as(&app, &format!("{query}&status=draft"), &owner)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get_as(&app, &format!("{query}&closed_within=30"), &owner)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn packet_budget_cohort_counts_only_the_explicit_closed_page() {
    use boss_jobs::packet_budget::{BUDGET, WARN_AT};
    use serde_json::json;

    let (app, jobs) = app();
    let rows = [
        (1, JobStatus::Closed, "emp-david", "a".repeat(WARN_AT)),
        (2, JobStatus::Closed, "emp-david", "a".repeat(BUDGET)),
        (3, JobStatus::Open, "emp-david", "a".repeat(BUDGET)),
        (4, JobStatus::Cancelled, "emp-david", "a".repeat(BUDGET)),
        (5, JobStatus::Closed, "emp-other", "a".repeat(BUDGET)),
    ];
    for (n, status, owner, evidence) in rows {
        let mut job = packet(
            n,
            "machine-a",
            "synthetic packet",
            json!({"evidence": evidence}),
        );
        job.status = status;
        job.owner_id = owner.into();
        jobs.create_job(&job).await.unwrap();
    }
    let owner = User {
        id: "emp-david".into(),
        role: "owner".into(),
        ..ceo()
    };
    let query = "kind=machine-a&budget_cohort=true&status=closed&order=oldest&limit=1";
    let (status, first) = get_as(&app, query, &owner).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, second) = get_as(&app, &format!("{query}&offset=1"), &owner).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    let second: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(first["status"], "closed");
    assert_eq!(
        first["page"],
        json!({"offset": 0, "limit": 1, "examined": 1, "has_more": true})
    );
    assert_eq!(first["warning_band"], 1);
    assert_eq!(first["at_or_over_budget"], 0);
    assert_eq!(second["status"], "closed");
    assert_eq!(
        second["page"],
        json!({"offset": 1, "limit": 1, "examined": 1, "has_more": false})
    );
    assert_eq!(second["warning_band"], 0);
    assert_eq!(second["at_or_over_budget"], 1);
    assert!(first.get("data").is_none());
    assert!(second.get("data").is_none());
    assert_eq!(
        get_as(&app, &format!("{query}&terminal=false"), &owner)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn kind_sets_and_their_complement_filter_before_count_and_page() {
    let (app, jobs) = app();
    for (n, kind) in [(1, "machine-a"), (2, "machine-b"), (3, "historic-unknown")] {
        jobs.create_job(&packet(n, kind, kind, serde_json::json!({})))
            .await
            .unwrap();
    }
    let included = list(
        &app,
        "kinds=%5B%22machine-a%22%2C%22machine-b%22%5D&limit=1",
    )
    .await;
    assert_eq!(included["total"], 2);
    assert_eq!(titles(&included).len(), 1);
    let other = list(
        &app,
        "exclude_kinds=%5B%22machine-a%22%2C%22machine-b%22%5D&limit=1",
    )
    .await;
    assert_eq!(other["total"], 1);
    assert_eq!(titles(&other), ["historic-unknown"]);
    assert_eq!(list(&app, "kinds=%5B%5D").await["total"], 0);
    assert_eq!(list(&app, "exclude_kinds=%5B%5D").await["total"], 3);
    let intersection = list(
        &app,
        "kinds=%5B%22machine-a%22%2C%22machine-b%22%5D&exclude_kinds=%5B%22machine-b%22%5D",
    )
    .await;
    assert_eq!(titles(&intersection), ["machine-a"]);
    assert_eq!(intersection["total"], 1);
}

#[tokio::test]
async fn malformed_kind_sets_and_unknown_order_are_refused() {
    let (app, _) = app();
    for query in [
        "kinds=machine-a",
        "kinds=%5B1%5D",
        "kinds=%5B%22%22%5D",
        "exclude_kinds=null",
        "exclude_kinds=%5B%22%20%22%5D",
        "order=sideways",
    ] {
        assert_eq!(get(&app, query).await.0, StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn oldest_order_is_applied_before_pagination() {
    let (app, jobs) = app();
    for n in 1..=3 {
        let mut job = packet(
            n,
            "arbitrary",
            &format!("packet-{n}"),
            serde_json::json!({}),
        );
        job.opened_at = Some(
            day(2026, 9, 1)
                .and_hms_opt(10, n.into(), 0)
                .unwrap()
                .and_utc(),
        );
        jobs.create_job_at(&job, job.opened_at.unwrap(), &[])
            .await
            .unwrap();
    }
    let oldest = list(&app, "order=oldest&limit=1").await;
    assert_eq!(titles(&oldest), ["packet-1"]);
    assert_eq!(oldest["total"], 3);
    assert_eq!(
        titles(&list(&app, "order=oldest&limit=1&offset=2").await),
        ["packet-3"]
    );
    assert_eq!(titles(&list(&app, "limit=1").await), ["packet-3"]);
}

#[tokio::test]
async fn unassigned_ready_step_filters_the_oldest_batch_and_its_total() {
    let (app, jobs) = app();
    // Older packets occupy the page unless eligibility is applied first.
    // The eligible pair ties on admission time and is inserted in reverse ID order.
    for (n, minute, status, slug, holder) in [
        (1, 0, StepStatus::Active, "triage", Some("another-agent")),
        (2, 1, StepStatus::Ready, "triage", Some("nominated-agent")),
        (3, 2, StepStatus::Ready, "build", None),
        (4, 3, StepStatus::Completed, "triage", None),
        (5, 4, StepStatus::Ready, "triage", None),
        (6, 5, StepStatus::Ready, "triage", None),
        (7, 6, StepStatus::Ready, "triage", None),
        (9, 7, StepStatus::Ready, "triage", None),
        (8, 7, StepStatus::Ready, "triage", None),
    ] {
        let mut job = packet(
            n,
            "backlog-item",
            &format!("item-{n}"),
            serde_json::json!({}),
        );
        let admitted = day(2026, 9, 1)
            .and_hms_opt(10, minute, 0)
            .unwrap()
            .and_utc();
        job.opened_at = Some(admitted);
        if n == 5 {
            job.owner_id = "other-owner".into();
        }
        if n == 6 {
            job.partition = Partition::Shadow;
        }
        if n == 7 {
            job.status = JobStatus::Closed;
        }
        jobs.create_job_at(&job, admitted, &[]).await.unwrap();
        let mut step = Step::new(job.id, "task", "A title is not an identity", 0);
        step.spec_slug = Some(slug.into());
        step.status = status;
        step.assignee_id = holder.map(str::to_owned);
        jobs.add_step_at(&step, admitted, &[]).await.unwrap();
    }
    let caller = User {
        id: "emp-david".into(),
        role: "owner".into(),
        ..ceo()
    };
    let query = "kind=backlog-item&status=open&partition=real&order=oldest&limit=1&unassigned_ready_step=triage";
    for (offset, expected) in [(0, vec!["item-8"]), (1, vec!["item-9"]), (2, vec![])] {
        let (status, body) = get_as(&app, &format!("{query}&offset={offset}"), &caller).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(titles(&body), expected);
        assert_eq!(body["total"], 2);
        assert_eq!(body["unassigned_ready_step"], "triage");
    }
    let (status, body) = get_as(
        &app,
        query,
        &User {
            role: "denied".into(),
            ..caller
        },
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        get(&app, "unassigned_ready_step=").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        list(&app, "unassigned_ready_step=no-such-step").await["total"],
        0
    );
}

#[tokio::test]
async fn an_absolute_step_completion_filter_ignores_domain_day_and_close_date() {
    let (app, jobs) = app();
    let cutoff = chrono::DateTime::parse_from_rfc3339("2026-10-17T00:00:00Z")
        .unwrap()
        .to_utc();
    for (n, title, completed) in [
        (
            1,
            "before",
            Some(cutoff - chrono::Duration::microseconds(1)),
        ),
        (2, "boundary", Some(cutoff)),
        (3, "future", Some(cutoff + chrono::Duration::hours(1))),
        (4, "undated", None),
    ] {
        let mut job = packet(n, "arbitrary", title, serde_json::json!({}));
        job.status = JobStatus::Closed;
        job.closed_on = None;
        jobs.create_job_at(&job, cutoff + chrono::Duration::seconds(n.into()), &[])
            .await
            .unwrap();
        let mut step = boss_core::job::Step::new(job.id, "task", "Legacy title without a slug", 0);
        step.status = boss_core::job::StepStatus::Completed;
        step.completed_at = completed;
        jobs.add_step_at(&step, cutoff, &[]).await.unwrap();
    }
    let query = "step_completed_since=2026-10-16T17:00:00-07:00&order=oldest&limit=1";
    let first = list(&app, query).await;
    assert_eq!(first["total"], 2);
    assert_eq!(titles(&first), ["boundary"]);
    let second = list(&app, &format!("{query}&offset=1")).await;
    assert_eq!(second["total"], 2);
    assert_eq!(titles(&second), ["future"]);
    for invalid in ["not-a-time", "null", ""] {
        assert_eq!(
            get(&app, &format!("step_completed_since={invalid}"))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
}
