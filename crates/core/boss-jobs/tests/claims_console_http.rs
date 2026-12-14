//! The console is a scoped read of a materialized audit-sequence basis.
use std::sync::Arc;

use axum::http::StatusCode;
use boss_core::{port::EventBus, publisher::DomainPublisher};
use boss_jobs::{
    InMemoryJobs,
    http::{JobsApiState, router},
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestRequest};

/// A history whose head read never answers, so the route's outer deadline
/// is what is judged.
struct UnresponsiveHistory;
#[async_trait::async_trait]
impl boss_jobs::claims_console::ClaimsHistory for UnresponsiveHistory {
    async fn read(
        &self,
        _: i64,
        _: chrono::DateTime<chrono::Utc>,
    ) -> Result<boss_jobs::claims_console::ClaimsReading, boss_jobs::claims_console::ClaimsError>
    {
        std::future::pending().await
    }
}

/// The request-owned deadline trace outlived the cuts route it was built
/// for (backlog 81f8e468, 4bec011d): the head read still names the span it
/// interrupted.
#[tokio::test]
async fn a_claims_outer_deadline_names_the_active_adapter_and_elapsed_time() {
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let app = router(JobsApiState {
        claims_history: Some(Arc::new(UnresponsiveHistory)),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let response = TestRequest::get("/api/claims")
        .as_user("emp-console", "operator")
        .send(&app)
        .await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
    let body = String::from_utf8(response.body_bytes).unwrap();
    assert!(
        body.contains("outer deadline") && body.contains("adapter") && body.contains("elapsed_ms"),
        "{body}"
    );
}

#[tokio::test]
async fn packet_and_malformed_waits_keep_the_http_read_available_and_named() {
    use boss_jobs::claims_console::{
        ClaimsHistory, HistoryBatch, InMemoryClaimsHistory, SequencedFact,
    };
    use serde_json::json;
    let now = chrono::Utc::now();
    let job = uuid::Uuid::from_u128(1800);
    let history = Arc::new(InMemoryClaimsHistory::default());
    let values = [
        ("jobs.job.created", json!({"id":job,"status":"open"})),
        (
            "jobs.step.updated",
            json!({"id":uuid::Uuid::from_u128(1801),"job_id":job,"status":"ready","metadata":{"waiting_on":{"on":"packet","id":"6bc062b1-8d49-464f-abe1-6912c7d25fa3","since":now,"why":"dependency"}}}),
        ),
        (
            "jobs.step.updated",
            json!({"id":uuid::Uuid::from_u128(1802),"job_id":job,"status":"ready","metadata":{"waiting_on":17}}),
        ),
    ];
    let facts = values
        .into_iter()
        .enumerate()
        .map(|(i, (kind, payload))| SequencedFact {
            seq: i as i64 + 1,
            recorded_at: now,
            event_id: uuid::Uuid::new_v4(),
            event_at: now,
            source: "jobs".into(),
            kind: kind.into(),
            payload: payload.to_string(),
            original_group: None,
        })
        .collect();
    history
        .materialize(&HistoryBatch {
            through: 3,
            through_at: now,
            facts,
        })
        .await
        .unwrap();
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let app = router(JobsApiState {
        claims_history: Some(history),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let response = TestRequest::get("/api/claims")
        .as_user("emp-console", "operator")
        .send(&app)
        .await;
    response.assert_status(StatusCode::OK);
    let body: serde_json::Value = response.assert_json();
    assert_eq!(
        body["projection"]["other_waits"],
        json!([{"kind":"packet","count":1}])
    );
    assert_eq!(
        body["projection"]["wait_attention"][0]["step_id"],
        uuid::Uuid::from_u128(1802).to_string()
    );
}

#[tokio::test]
async fn an_unwired_claim_history_is_named_unavailable_instead_of_a_missing_route() {
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let app = router(JobsApiState::minimal(
        Arc::new(InMemoryJobs::new()),
        bus,
        DomainPublisher::new(events, "jobs"),
        policy,
        Arc::new(boss_clock_client::WallClockClient),
    ));
    let response = TestRequest::get("/api/claims")
        .as_user("emp-console", "operator")
        .send(&app)
        .await;
    assert_eq!(
        response.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a materialized history that was not wired is unread, never a healthy empty claims table"
    );
    assert!(
        String::from_utf8(response.body_bytes)
            .unwrap()
            .contains("materialized reader not configured")
    );
}

#[tokio::test]
async fn the_claims_route_names_its_actual_basis_and_refuses_narrow_or_future_reads() {
    use boss_jobs::claims_console::{ClaimsHistory, HistoryBatch, InMemoryClaimsHistory};
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("limited", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let history = Arc::new(InMemoryClaimsHistory::default());
    history
        .materialize(&HistoryBatch {
            through: 7,
            through_at: chrono::Utc::now(),
            facts: vec![],
        })
        .await
        .unwrap();
    let state = JobsApiState {
        claims_history: Some(history),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    let app = router(state);
    let observed = TestRequest::get("/api/claims?window=24h")
        .as_user("emp-console", "operator")
        .send(&app)
        .await;
    observed.assert_status(StatusCode::OK);
    let body: serde_json::Value = observed.assert_json();
    // `as_of` stays in the ANSWER: it is the head the reading stands at,
    // not the retired selector (backlog 4bec011d).
    assert_eq!(body["as_of"], 7);
    assert_eq!(body["claims"], serde_json::json!([]));
    assert_eq!(body["window_hours"], 24);
    TestRequest::get("/api/claims?window=999h")
        .as_user("emp-console", "operator")
        .send(&app)
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    TestRequest::get("/api/claims")
        .as_user("emp-console", "limited")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
    TestRequest::get("/api/claims")
        .as_user("emp-console", "ungranted")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn retention_uses_the_injected_record_clock_not_a_second_wall_read() {
    use boss_jobs::claims_console::{ClaimsHistory, HistoryBatch, InMemoryClaimsHistory};
    let now = chrono::DateTime::parse_from_rfc3339("2020-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let history = Arc::new(InMemoryClaimsHistory::default());
    history
        .materialize(&HistoryBatch {
            through: 7,
            through_at: now,
            facts: vec![],
        })
        .await
        .unwrap();
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .build(),
    );
    let record_clock = Arc::new(boss_clock_client::FixedClockClient::new(
        boss_clock_client::ClockNow {
            now,
            ..boss_clock_client::ClockNow::wall()
        },
    ));
    let state = JobsApiState {
        claims_history: Some(history),
        claims_history_clock: record_clock,
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    let response = TestRequest::get("/api/claims")
        .as_user("emp-console", "operator")
        .send(&router(state))
        .await;
    response.assert_status(StatusCode::OK);
    let body: serde_json::Value = response.assert_json();
    // The retention floor is the injected record clock's, 168 hours before
    // 2020-01-01 — a wall read would put it in the present.
    assert_eq!(body["retained_from"], "2019-12-25T00:00:00Z");
}

/// A materialized history at head 7, behind an operator with the full
/// job-read scope and a `limited` caller without it.
async fn head_seven_app() -> axum::Router {
    use boss_jobs::claims_console::{ClaimsHistory, HistoryBatch, InMemoryClaimsHistory};
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("limited", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let history = Arc::new(InMemoryClaimsHistory::default());
    history
        .materialize(&HistoryBatch {
            through: 7,
            through_at: chrono::Utc::now(),
            facts: vec![],
        })
        .await
        .unwrap();
    router(JobsApiState {
        claims_history: Some(history),
        ..JobsApiState::minimal(
            Arc::new(InMemoryJobs::new()),
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

/// Backlog 4bec011d: the console's time travel went with the scrubber
/// (7381cde96), and no caller passes `as_of`. Axum ignores a query key no
/// field names, so deleting the field alone would answer `?as_of=N` with
/// the HEAD and call it the past — the retired selector is refused by name
/// instead, whatever its value, and after policy like every jobs read.
#[tokio::test]
async fn the_as_of_selector_is_refused_as_retired() {
    let app = head_seven_app().await;
    for uri in [
        "/api/claims?as_of=7",
        "/api/claims?as_of=8&window=24h",
        "/api/claims?as_of=yesterday",
        "/api/claims?as_of=",
    ] {
        let refused = TestRequest::get(uri)
            .as_user("emp-console", "operator")
            .send(&app)
            .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{uri}");
        let body = String::from_utf8(refused.body_bytes).unwrap();
        assert!(
            body.contains("as_of") && body.contains("retired"),
            "{uri}: {body}"
        );
    }
    TestRequest::get("/api/claims?as_of=7")
        .as_user("emp-console", "limited")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

/// Backlog 4bec011d: the retained-cuts index had one reader, the review
/// screen's scrubber, removed in 7381cde96. The route is gone, not answered.
#[tokio::test]
async fn the_cuts_route_is_retired() {
    let app = head_seven_app().await;
    for uri in ["/api/claims/cuts", "/api/claims/cuts?buckets=8"] {
        let response = TestRequest::get(uri)
            .as_user("emp-console", "operator")
            .send(&app)
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

// -- the station page and the floor read their own subtree (backlog d05e29a7) --

/// A history whose head answers a fixed set of open claims, each at the
/// station it records (or none), so the route's narrowing is what is
/// judged and not the fold. The second list is the run each claim names,
/// by position (none past its end); the third the `(job, step)` each
/// claim stands on, by position (`j-<i>`, `s-<i>` past its end).
struct FixedClaims(
    Vec<Option<&'static str>>,
    Vec<Option<String>>,
    Vec<(String, String)>,
);
#[async_trait::async_trait]
impl boss_jobs::claims_console::ClaimsHistory for FixedClaims {
    async fn read(
        &self,
        window_hours: i64,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<boss_jobs::claims_console::ClaimsReading, boss_jobs::claims_console::ClaimsError>
    {
        use boss_jobs::claims_console::{ClaimsReading, OpenClaim, ProjectionBasis};
        Ok(ClaimsReading {
            projection: ProjectionBasis {
                generation: 0,
                through: 9,
                observed_audit_head: Some(9),
                source_observed_at: Some(now),
                sequence_distance: Some(0),
                source_unavailable_at: None,
                retention: Default::default(),
                unknown_kinds: vec![],
                other_waits: vec![],
                wait_attention: vec![],
            },
            as_of: 9,
            as_of_at: now,
            retained_from: now,
            retention_hours: 24,
            window_hours,
            claims: self
                .0
                .iter()
                .enumerate()
                .map(|(i, station)| OpenClaim {
                    step_id: self
                        .2
                        .get(i)
                        .map_or_else(|| format!("s-{i}"), |(_, step)| step.clone()),
                    job_id: self
                        .2
                        .get(i)
                        .map_or_else(|| format!("j-{i}"), |(job, _)| job.clone()),
                    holder: Some("agent-claude".into()),
                    executor_kind: None,
                    executor_kind_basis: None,
                    run: self.1.get(i).cloned().flatten(),
                    run_unavailable: None,
                    run_open: None,
                    held_for: None,
                    runless_claim_timing: None,
                    runless_claim_expiry: None,
                    station: station.map(str::to_owned),
                    station_id: None,
                    station_resolution: None,
                    station_resolution_reason: None,
                    station_unavailable: station.is_none().then(|| "not-recorded".into()),
                    packet_opened_at: None,
                    packet_opened_at_unavailable: None,
                    resource_acquisition: None,
                    allocations: vec![],
                    since: now,
                    lease_remaining: None,
                    lease_unavailable: "none".into(),
                    identity_binding: None,
                    lease_expired: false,
                    stock_obligations: vec![],
                })
                .collect(),
            waiting_on: vec![],
            pools: vec![],
            binding: None,
        })
    }
}

/// The platform station bundle, so the subtree is the real tree's.
fn tree_rows() -> Vec<boss_jobs::StationSpec> {
    boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
        .expect("the platform station bundle parses")
}

fn claims_app(with_stations: bool) -> axum::Router {
    claims_app_over(
        FixedClaims(
            vec![
                Some("gates"),
                Some("forge-ci"),
                Some("deploy"),
                None,
                Some("engineering"),
                Some("a-station-outside-the-tree"),
            ],
            vec![],
            vec![],
        ),
        Arc::new(InMemoryJobs::new()),
        with_stations,
    )
}

fn claims_app_over(
    history: FixedClaims,
    jobs: Arc<InMemoryJobs>,
    with_stations: bool,
) -> axum::Router {
    let registry = Arc::new(boss_jobs::InMemoryStations::new());
    for row in tree_rows() {
        registry.seed(row).expect("seed a station");
    }
    let bus = RecordingEventBus::new();
    let events: Arc<dyn EventBus> = bus.clone();
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("operator", Action::Read, Resource::job(), Scope::All)
            .allow("limited", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    router(JobsApiState {
        claims_history: Some(Arc::new(history)),
        stations: with_stations.then_some(registry as Arc<dyn boss_jobs::StationRegistry>),
        ..JobsApiState::minimal(
            jobs,
            bus,
            DomainPublisher::new(events, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

/// A CLAIM SAYS WHETHER ITS RUN IS OPEN (design 834c9d5e D3, item
/// 740b25b2). Read 2026-12-01 23:46Z: 56 open claims against 4 open runs,
/// and no field told work from leftovers, so every reader drew all 56 as
/// work. Each claim now says it, read from the run packets: `true` for a
/// run still open, `false` for one that closed, and `null` — never a
/// guess — for a claim naming no run, a run id that does not parse, or
/// one the jobs API holds no run packet for.
#[tokio::test]
async fn each_claim_says_whether_the_run_it_names_is_open() {
    use boss_core::job::{Job, JobStatus, Priority, Subject};
    use boss_jobs::port::JobsRepository;
    let jobs = Arc::new(InMemoryJobs::new());
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 2).expect("a day");
    let job = |kind, status| {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "bosspipeline"),
            "builder run",
            "emp-david",
            Priority::Standard,
            day,
        );
        job.status = status;
        job
    };
    let open = job("agent-run", JobStatus::Open);
    let closed = job("agent-run", JobStatus::Closed);
    let open_item = job("backlog-item", JobStatus::Open);
    let closed_item = job("backlog-item", JobStatus::Closed);
    jobs.create_job(&open).await.expect("the open run");
    jobs.create_job(&closed).await.expect("the closed run");
    jobs.create_job(&open_item).await.expect("the open item");
    jobs.create_job(&closed_item)
        .await
        .expect("the closed item");
    let app = claims_app_over(
        FixedClaims(
            vec![Some("engineering"); 7],
            vec![
                Some(open.id.to_string()),
                Some(closed.id.to_string()),
                Some(uuid::Uuid::new_v4().to_string()),
                None,
                Some("not-a-run".into()),
                Some(open_item.id.to_string()),
                Some(closed_item.id.to_string()),
            ],
            vec![],
        ),
        jobs,
        false,
    );
    let body = claims_at(&app, "/api/claims").await;
    let run_open: Vec<serde_json::Value> = body["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .map(|claim| claim["run_open"].clone())
        .collect();
    assert_eq!(
        run_open,
        vec![
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ],
        "{body}"
    );
}

/// A CLAIM ITS CLOSED RUN LEFT SAYS WHAT HOLDS IT (item 740b25b2,
/// evidence 20261207T2155Z). Read 2026-12-07 21:51Z: 19 claims named a
/// closed run, and every one stood on purpose — 8 car REVIEW steps whose
/// edge the dock reads for the standing verdict, 11 item BUILD steps an
/// open car carries — yet `run_open: false` alone read as 19 leftovers,
/// and the cockpit kept its own copy of the rule to tell them apart. The
/// claim now names its holder: `review-edge` for a car's review step,
/// `carried-by-car` with the car for a packet an open car carries (the
/// one rule the run-close release keeps it by), and nothing for a claim
/// nothing holds — a leftover the release has yet to reach. A claim
/// whose run is open, or names none, is work or unanswered, never held.
#[tokio::test]
async fn a_claim_its_closed_run_left_names_what_holds_it() {
    use boss_core::job::{Job, JobStatus, Priority, Step, Subject};
    use boss_jobs::port::JobsRepository;
    let jobs = Arc::new(InMemoryJobs::new());
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 8).expect("a day");
    let job = |kind: &str, status, metadata: serde_json::Value| {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "bosspipeline"),
            kind,
            "emp-david",
            Priority::Standard,
            day,
        );
        job.status = status;
        job.metadata = metadata;
        job
    };
    let step = |job: &Job, slug: &str| Step {
        spec_slug: Some(slug.into()),
        ..Step::new(job.id, "task", slug, 1)
    };
    let (open_run, closed_run) = (
        job("agent-run", JobStatus::Open, serde_json::json!({})),
        job("agent-run", JobStatus::Closed, serde_json::json!({})),
    );
    let carried = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let answered = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let loose = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let car = job(
        "ship-a-change",
        JobStatus::Open,
        serde_json::json!({
            "backlog_item": carried.id.to_string(),
            "also_answers": [answered.id.to_string()],
        }),
    );
    let landed = job(
        "ship-a-change",
        JobStatus::Closed,
        serde_json::json!({ "backlog_item": loose.id.to_string() }),
    );
    for job in [
        &open_run,
        &closed_run,
        &carried,
        &answered,
        &loose,
        &car,
        &landed,
    ] {
        jobs.create_job(job).await.expect("a job");
    }
    let (review, build, answer, leftover, working) = (
        step(&car, "review"),
        step(&carried, "build"),
        step(&answered, "build"),
        step(&loose, "build"),
        step(&carried, "build"),
    );
    for step in [&review, &build, &answer, &leftover] {
        jobs.add_step(step).await.expect("a step");
    }
    let at = |step: &Step| (step.job_id.to_string(), step.id.to_string());
    let app = claims_app_over(
        FixedClaims(
            vec![Some("engineering"); 6],
            vec![
                Some(closed_run.id.to_string()),
                Some(closed_run.id.to_string()),
                Some(closed_run.id.to_string()),
                Some(closed_run.id.to_string()),
                Some(open_run.id.to_string()),
                None,
            ],
            vec![
                at(&review),
                at(&build),
                at(&answer),
                at(&leftover),
                at(&working),
                at(&build),
            ],
        ),
        jobs,
        false,
    );
    let body = claims_at(&app, "/api/claims").await;
    let held_for: Vec<serde_json::Value> = body["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .map(|claim| claim["held_for"].clone())
        .collect();
    assert_eq!(
        held_for,
        vec![
            serde_json::json!({ "by": "review-edge" }),
            serde_json::json!({ "by": "carried-by-car", "car": car.id.to_string() }),
            serde_json::json!({ "by": "carried-by-car", "car": car.id.to_string() }),
            serde_json::Value::Null,
            serde_json::Value::Null,
            serde_json::Value::Null,
        ],
        "{body}"
    );
}

/// A RE-DISPATCH HOLDS A CLAIM ITS CLOSED RUN LEFT (item 740b25b2,
/// review f0961f0e F1). A re-dispatch files its run before it writes the
/// step's edge, so for a moment the edge still names the closed run
/// while an open run names the same packet and step — and the run-close
/// release keeps that claim (guard 5, backlog dd49f300). The read
/// answered `run_open: false` with no `held_for`, which its contract
/// calls a leftover. It now names the newer run, by the release's own
/// reading ([`boss_jobs::step_release::replaces_run`]). A run naming the
/// packet's OTHER step holds nothing here, and a genuine leftover beside
/// them still names nothing.
#[tokio::test]
async fn a_claim_a_newer_run_has_taken_names_that_run() {
    use boss_core::job::{Job, JobStatus, Priority, Step, Subject};
    use boss_jobs::port::JobsRepository;
    let jobs = Arc::new(InMemoryJobs::new());
    let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 9).expect("a day");
    let job = |kind: &str, status, metadata: serde_json::Value| {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "bosspipeline"),
            kind,
            "emp-david",
            Priority::Standard,
            day,
        );
        job.status = status;
        job.metadata = metadata;
        job
    };
    let step = |job: &Job, slug: &str| Step {
        spec_slug: Some(slug.into()),
        ..Step::new(job.id, "task", slug, 1)
    };
    let redispatched = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let elsewhere = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let loose = job("backlog-item", JobStatus::Open, serde_json::json!({}));
    let closed_run = job("agent-run", JobStatus::Closed, serde_json::json!({}));
    let newer = job(
        "agent-run",
        JobStatus::Open,
        serde_json::json!({ "packet": redispatched.id.to_string(), "step": "build" }),
    );
    let other_step = job(
        "agent-run",
        JobStatus::Open,
        serde_json::json!({ "packet": elsewhere.id.to_string(), "step": "triage" }),
    );
    for job in [
        &redispatched,
        &elsewhere,
        &loose,
        &closed_run,
        &newer,
        &other_step,
    ] {
        jobs.create_job(job).await.expect("a job");
    }
    let (taken, not_taken, leftover) = (
        step(&redispatched, "build"),
        step(&elsewhere, "build"),
        step(&loose, "build"),
    );
    for step in [&taken, &not_taken, &leftover] {
        jobs.add_step(step).await.expect("a step");
    }
    let at = |step: &Step| (step.job_id.to_string(), step.id.to_string());
    let app = claims_app_over(
        FixedClaims(
            vec![Some("engineering"); 3],
            vec![Some(closed_run.id.to_string()); 3],
            vec![at(&taken), at(&not_taken), at(&leftover)],
        ),
        jobs,
        false,
    );
    let body = claims_at(&app, "/api/claims").await;
    let held_for: Vec<serde_json::Value> = body["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .map(|claim| claim["held_for"].clone())
        .collect();
    assert_eq!(
        held_for,
        vec![
            serde_json::json!({ "by": "replaced-by-run", "run": newer.id.to_string() }),
            serde_json::Value::Null,
            serde_json::Value::Null,
        ],
        "{body}"
    );
}

async fn claims_at(app: &axum::Router, uri: &str) -> serde_json::Value {
    let response = TestRequest::get(uri)
        .as_user("emp-console", "operator")
        .send(app)
        .await;
    response.assert_status(StatusCode::OK);
    response.assert_json()
}

fn stations_of(body: &serde_json::Value) -> Vec<Option<String>> {
    body["claims"]
        .as_array()
        .expect("claims")
        .iter()
        .map(|c| c["station"].as_str().map(str::to_owned))
        .collect()
}

/// Backlog d05e29a7: the station page and the floor read `/api/claims`
/// whole on every load. `?station=<id or name>` answers the claims whose
/// recorded station stands in that station's subtree — and the claims
/// that record no station, which could be anywhere and which every
/// reader says so about rather than counting as zero. The root's subtree
/// is the whole company, so naming the root narrows nothing. The answer
/// names what it was narrowed to in `within`.
#[tokio::test]
async fn a_station_narrows_the_claims_to_its_subtree_and_says_so() {
    let app = claims_app(true);
    let whole = claims_at(&app, "/api/claims").await;
    assert_eq!(stations_of(&whole).len(), 6, "no station: every claim");
    assert_eq!(whole["within"], serde_json::Value::Null);
    assert_eq!(whole["truncated"], false);

    let engineering = claims_at(&app, "/api/claims?station=engineering").await;
    assert_eq!(
        stations_of(&engineering),
        vec![
            Some("gates".to_owned()),
            Some("forge-ci".to_owned()),
            None,
            Some("engineering".to_owned()),
        ],
        "the subtree's claims and the unplaced one, in the read's order"
    );
    assert_eq!(engineering["within"], "engineering");
    assert_eq!(engineering["truncated"], false);

    let id = tree_rows()
        .into_iter()
        .find(|s| s.name == "engineering")
        .and_then(|s| s.id)
        .expect("engineering stands in the tree");
    let by_id = claims_at(&app, &format!("/api/claims?station={id}")).await;
    assert_eq!(
        stations_of(&by_id),
        stations_of(&engineering),
        "an id or a name"
    );

    let root = tree_rows()
        .into_iter()
        .find(|s| s.id.is_some() && s.parent.is_none())
        .expect("the tree has a root");
    let company = claims_at(&app, &format!("/api/claims?station={}", root.name)).await;
    assert_eq!(stations_of(&company).len(), 6, "the root holds every claim");
    assert_eq!(company["within"], serde_json::Value::Null);

    let response = TestRequest::get("/api/claims?station=no-such-station")
        .as_user("emp-console", "operator")
        .send(&app)
        .await;
    response.assert_status(StatusCode::NOT_FOUND);

    // Policy is asked first, and the same Read: a narrower scope is
    // refused before any station is resolved.
    TestRequest::get("/api/claims?station=engineering")
        .as_user("emp-console", "limited")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);

    // A station named with no registry wired is a named 503, never the
    // whole read passed off as the subtree's.
    let response = TestRequest::get("/api/claims?station=engineering")
        .as_user("emp-console", "operator")
        .send(&claims_app(false))
        .await;
    response.assert_status(StatusCode::SERVICE_UNAVAILABLE);
}

/// `?limit=` bounds the claim rows, and the answer says it was bounded:
/// a reader that sums a truncated list must know it is short.
#[tokio::test]
async fn a_limit_bounds_the_claims_and_the_answer_says_it_was_bounded() {
    let app = claims_app(false);
    let two = claims_at(&app, "/api/claims?limit=2").await;
    assert_eq!(stations_of(&two).len(), 2);
    assert_eq!(two["truncated"], true);
    let all = claims_at(&app, "/api/claims?limit=6").await;
    assert_eq!(stations_of(&all).len(), 6);
    assert_eq!(
        all["truncated"], false,
        "a limit the rows fit in bounds nothing"
    );

    let app = claims_app(true);
    let one = claims_at(&app, "/api/claims?station=engineering&limit=1").await;
    assert_eq!(stations_of(&one), vec![Some("gates".to_owned())]);
    assert_eq!(
        one["truncated"], true,
        "the limit applies after the subtree"
    );
}
