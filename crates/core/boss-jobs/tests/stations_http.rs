//! Station read surfaces + the claim-CAS capability gate
//! (docs/design/station-tree.md; Q1–Q4 ratified, in docs/architecture-decisions.md).
//!
//! - `GET /api/stations` lists the active registry rows; a caller
//!   whose job-read scope is None is REFUSED (403) on every station
//!   read, never answered an empty collection (backlog 8dcd28ce).
//! - `GET /api/stations/{name}/queue` evaluates the predicate over
//!   the caller's policy-scoped open Jobs and orders by the
//!   discipline; the envelope names the discipline.
//! - `POST .../claim?station=<name>` enforces the station's
//!   capability (Class-registry role vocabulary) and membership
//!   BEFORE the CAS; a claim without a station keeps today's
//!   behavior.

use boss_policy_client::types::{AccessTier, User};
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::{Job, JobStatus};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_jobs::JobsRepository;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{StepSpec, WorkflowSpec};
use boss_jobs::station_queue::{DisciplineKey, SELF, StationPredicate, StepMatch};
use boss_jobs::{
    InMemoryJobs, InMemoryStations, InMemoryWorkflows, StationCapability, StationKind,
    StationRegistry, StationSpec, WorkflowRegistry,
};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

// SERIALISE THE REAL TYPE, never a copy of its wire shape. A test
// that hand-builds the header is testing a copy: if a field loses its
// serde default or a new required one lands, a hand-built payload keeps
// passing here while production rejects it — the failure surfaces as a
// live 4xx instead of a red test, which is the wrong way round
// (7c3649e2).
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

fn car_kind() -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        "car-kind",
        "Car kind",
        "test",
        vec!["custom".into()],
        vec![StepSpec {
            title: "review".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: "Open for review".into(),
            ..Default::default()
        }],
    )
}

/// The dock, in miniature: open car-kind packets with a branch and no
/// train, whose review step is open.
fn dock_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "test-dock",
        "Test dock",
        StationKind::Group,
        StationPredicate {
            kind: Some("car-kind".into()),
            metadata_present: vec!["branch".into()],
            metadata_absent: vec!["train".into()],
            step: Some(StepMatch {
                slug: Some("review".into()),
                status_in: vec![
                    boss_core::job::StepStatus::Ready,
                    boss_core::job::StepStatus::Active,
                ],
                ..Default::default()
            }),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s
}

fn gated_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "brewer-gate",
        "Brewer-gated station",
        StationKind::Constraint,
        StationPredicate {
            kind: Some("car-kind".into()),
            step: Some(StepMatch {
                slug: Some("review".into()),
                ..Default::default()
            }),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s.capability = Some(StationCapability {
        roles: vec!["head-brewer".into()],
        ..Default::default()
    });
    s
}

#[tokio::test]
async fn a_role_queue_names_the_executor_of_its_matching_step() {
    let check = |slug: &str, role: &str, agent: bool, human_only: bool| StepSpec {
        title: slug.into(),
        kind: "checklist".into(),
        ready_when: "true".into(),
        title_template: slug.into(),
        authority_role: Some(role.into()),
        agent: agent.then(|| boss_jobs::agent_spec::AgentSpec {
            executor_provenance: Default::default(),
            profile: "analyst".into(),
            model: "opus-5-5".into(),
            budget_usd: 2.0,
            effort: boss_jobs::agent_spec::Effort::Medium,
        }),
        metadata_defaults: serde_json::json!({ "human_only": human_only }),
        ..Default::default()
    };
    let mut workflow = car_kind();
    workflow.steps = vec![
        check("review", "platform-admin", true, false),
        check("inspect", "platform-admin", false, false),
        check("approve", "platform-admin", true, true),
        StepSpec {
            assurance_required: Some(boss_core::job::Assurance::Presence),
            ..check("presence", "platform-admin", true, false)
        },
        StepSpec {
            sign_offs_required: vec!["platform-admin".into()],
            ..check("sign", "platform-admin", true, false)
        },
        StepSpec {
            ready_when: "steps.review.done".into(),
            ..check("pending", "platform-admin", true, false)
        },
        check("elsewhere", "head-brewer", true, false),
    ];
    let (app, _) = app_with_workflow(workflow);
    let id = post_car(&app, "test/role-work", "standard", "2026-11-28", false).await;
    let (status, queue) = get_json(
        &app,
        "/api/stations/q.platform-admin.checklist/queue",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(queue["total"], 1);
    let role_steps = queue["role_steps"][&id].as_array().expect("matched steps");
    let executors = |name: &str| {
        role_steps
            .iter()
            .find(|step| step["spec_slug"] == name)
            .map(|step| step["expected_executor"].clone())
    };
    assert_eq!(executors("review"), Some("agent".into()));
    assert_eq!(executors("inspect"), Some("unspecified".into()));
    assert_eq!(executors("approve"), Some("person".into()));
    assert_eq!(executors("presence"), Some("person".into()));
    assert_eq!(executors("sign"), Some("person".into()));
    assert_eq!(executors("pending"), None);
    assert_eq!(executors("elsewhere"), None);
    assert!(role_steps.iter().all(|step| step["step_id"].is_string()));

    let (status, rows) = get_json(
        &app,
        "/api/jobs/assignments?roles=platform-admin",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let assignments = rows["data"].as_array().expect("assignments");
    for role_step in role_steps {
        let assignment = assignments
            .iter()
            .find(|row| row["step"]["id"] == role_step["step_id"])
            .expect("same step in assignments");
        assert_eq!(
            assignment["step"]["expected_executor"],
            role_step["expected_executor"]
        );
    }
}

/// The filer's watchlist: the platform's one per-actor station row
/// (118-watchlist-station.sql). One row, every actor — `@me` binds to
/// whoever is asking — and a terminal window so a packet's outcome is
/// still there when the filer comes looking for it.
fn watchlist_station() -> StationSpec {
    let mut s = StationSpec::draft(
        "my-watchlist",
        "My watchlist — packets I filed",
        StationKind::Actor,
        StationPredicate {
            metadata_equals: BTreeMap::from([("submitted_by".into(), SELF.to_string())]),
            ..Default::default()
        },
        chrono::Utc::now(),
    );
    s.status = boss_jobs::registry::WorkflowStatus::Active;
    s.discipline = vec![DisciplineKey::Recency];
    s.terminal_window_days = Some(14);
    s
}

fn app() -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())))
}

fn app_with_agents(
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_workflow_and_agents(car_kind(), agents)
}

fn app_with_workflow(workflow: WorkflowSpec) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_workflow_and_agents(
        workflow,
        Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())),
    )
}

fn app_with_workflow_and_agents(
    workflow: WorkflowSpec,
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_policy_and_agents(workflow, agents, None)
}

fn app_with_policy_and_agents(
    workflow: WorkflowSpec,
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
    policy_override: Option<Arc<dyn PolicyClient>>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    app_with_rows(workflow, agents, policy_override, Vec::new())
}

/// The fixture with `rows` standing beside its own stations.
fn app_with_rows(
    workflow: WorkflowSpec,
    agents: Option<Arc<dyn boss_jobs::agents::AgentsRegistry>>,
    policy_override: Option<Arc<dyn PolicyClient>>,
    rows: Vec<StationSpec>,
) -> (axum::Router, Arc<InMemoryJobs>) {
    let tree_owner = workflow.metadata.get("owner").is_some();
    let kinds = Arc::new(InMemoryWorkflows::for_fixture());
    kinds.seed(workflow).unwrap();
    let stations = Arc::new(InMemoryStations::new());
    stations.seed(dock_station()).unwrap();
    stations.seed(gated_station()).unwrap();
    for row in rows {
        stations.seed(row).unwrap();
    }
    if tree_owner {
        // The live rows stand in the tree: my-watchlist and
        // design-decided both carry an id and a terminal window
        // (infra/platform/stations/), which is the shape that paged
        // every packet ever filed (backlog d650c8e6).
        let mut watchlist = watchlist_station();
        watchlist.id = Some("4feca45a-de46-4649-8569-f5a7262b8017".into());
        watchlist.parent = Some("4c5ddf6c-b8ed-4776-98d9-2f99553317c5".into());
        stations.seed(watchlist).unwrap();
        let mut decided = watchlist_station();
        decided.name = "decided".into();
        decided.kind = StationKind::Group;
        decided.id = Some("ebbae18b-5bee-468e-8be7-53aa54a91e87".into());
        decided.parent = Some("4c5ddf6c-b8ed-4776-98d9-2f99553317c5".into());
        decided.terminal_window_days = Some(7);
        decided.predicate = StationPredicate {
            kind: Some("user-feedback".into()),
            ..Default::default()
        };
        stations.seed(decided).unwrap();
    } else {
        stations.seed(watchlist_station()).unwrap();
    }
    if tree_owner {
        let mut engineering = dock_station();
        engineering.name = "engineering".into();
        engineering.id = Some("4c5ddf6c-b8ed-4776-98d9-2f99553317c5".into());
        engineering.parent = None;
        engineering.empty_recheck_minutes = Some(5);
        engineering.predicate = StationPredicate {
            tags_any: vec!["station:engineering".into()],
            ..Default::default()
        };
        stations.seed(engineering).unwrap();
        let mut gates = dock_station();
        gates.name = "gates".into();
        gates.id = Some("a426acd5-4c77-4ec9-9686-c96cd59b53d7".into());
        gates.parent = Some("4c5ddf6c-b8ed-4776-98d9-2f99553317c5".into());
        gates.predicate = StationPredicate {
            tags_any: vec!["station:gates".into()],
            ..Default::default()
        };
        stations.seed(gates).unwrap();
    }
    let jobs = Arc::new(InMemoryJobs::for_selection_fixture());
    let policy: Arc<dyn PolicyClient> = policy_override.unwrap_or_else(|| {
        Arc::new(
            FakePolicyClient::builder()
                .allow("ceo", Action::Create, Resource::job(), Scope::All)
                .allow("ceo", Action::Read, Resource::job(), Scope::All)
                .allow("ceo", Action::Update, Resource::step(), Scope::All)
                .allow("head-brewer", Action::Read, Resource::job(), Scope::All)
                .allow("head-brewer", Action::Update, Resource::step(), Scope::All)
                .allow("reporter", Action::Read, Resource::job(), Scope::All)
                // A guest that policy would let read everything: the only
                // thing standing between them and somebody's watchlist is
                // the placeholder failing to bind, which is what the guest
                // test below is actually asserting.
                .allow("guest", Action::Read, Resource::job(), Scope::All)
                .build(),
        )
    });
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let state = JobsApiState {
        agents: agents.clone(),
        agent_budget: agents.map(|agents| {
            Arc::new(boss_jobs::agent_budget::BudgetDoor {
                agents,
                runs: Arc::new(boss_jobs::agent_runs::InMemoryAgentRuns::new(vec![])),
            })
        }),
        stations: Some(stations as Arc<dyn StationRegistry>),
        kind_registry: Some(kinds as Arc<dyn WorkflowRegistry>),
        ..JobsApiState::minimal(
            jobs.clone(),
            bus,
            DomainPublisher::new(bus_dyn, "jobs"),
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    (router(state), jobs)
}

async fn post_car(
    app: &axum::Router,
    branch: &str,
    priority: &str,
    opened_on: &str,
    boarded: bool,
) -> String {
    let mut metadata = serde_json::json!({ "branch": branch });
    if boarded {
        metadata["train"] = serde_json::json!("t1");
    }
    let body = serde_json::json!({
        "kind": "car-kind",
        "subject": { "subject_kind": "custom", "id": branch },
        "title": format!("car {branch}"),
        "owner_id": "emp-ceo",
        "status": "open",
        "priority": priority,
        "opened_on": opened_on,
        "metadata": metadata,
        "tags": [],
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v["id"].as_str().unwrap().to_string()
}

async fn get_json(
    app: &axum::Router,
    path: &str,
    user: &str,
    role: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("x-boss-user", user_header(user, role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

#[tokio::test]
async fn list_stations_returns_active_rows() {
    let (app, _jobs) = app();
    let (status, v) = get_json(&app, "/api/stations", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["total"], 3);
    let names: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["brewer-gate", "my-watchlist", "test-dock"],
        "name-ordered"
    );
    // The rows carry the queue metadata a lens needs.
    assert_eq!(v["data"][2]["kind"], "group");
    assert_eq!(
        v["data"][2]["discipline"],
        serde_json::json!(["priority", "age"])
    );
    assert!(v["data"][2].get("wip_limit").is_none());
    // The per-actor row is a registry row like any other — the
    // placeholder is visible in the listing, unbound.
    assert_eq!(v["data"][1]["kind"], "actor");
    assert_eq!(v["data"][1]["terminal_window_days"], 14);
    assert_eq!(
        v["data"][1]["predicate"]["metadata_equals"]["submitted_by"],
        "@me"
    );
}

/// A refused scope refuses — on every station read surface.
///
/// Until 2026-09-23 each of these answered `{"data": [], "total": 0}`
/// with a 200, which is word for word what an idle network says. A
/// caller who may read nothing was told there was nothing, and a
/// surface rendering it drew an empty board with no hint that the read
/// had been denied (backlog 8dcd28ce; CLAUDE.md, "a wrong target
/// answers instead of erroring").
#[tokio::test]
async fn a_denied_caller_is_refused_by_every_station_read() {
    let (app, _jobs) = app();
    post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    // "intern" holds no job-read grant: scope predicate is None.
    for path in [
        "/api/stations",
        "/api/stations/load",
        "/api/stations/flow",
        "/api/stations/test-dock/queue",
        "/api/stations/queues",
    ] {
        let (status, v) = get_json(&app, path, "emp-x", "intern").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} answered {v}");
        // Control: the same read by a caller who may see packets is a
        // 200, so the 403 is the scope and not a broken route.
        let (status, _) = get_json(&app, path, "emp-ceo", "ceo").await;
        assert_eq!(status, StatusCode::OK, "{path} as ceo");
    }
}

/// The default flow basis counts the step stamps (design 7b8ed079, car
/// 1): every station answers a count, never the replay's unknown span,
/// and the step-events cube stays a separate, named unit.
#[tokio::test]
async fn the_default_flow_is_counted_over_the_steps_and_keeps_step_basis_separate() {
    let (app, _jobs) = app();
    let (status, value) = get_json(&app, "/api/stations/flow", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["basis"], "step-window-v1");
    let rows = value["data"].as_array().unwrap();
    assert!(!rows.is_empty(), "{value}");
    assert!(
        rows.iter().all(|r| r["basis"] == "step-window-v1"
            && r["arrived"].is_u64()
            && r["departed"].is_u64()
            && r["served"] == r["departed"]
            && r.get("unknown").is_none()),
        "{value}"
    );
    let (status, _) = get_json(
        &app,
        "/api/stations/flow?basis=packet-membership-v1",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "the replay basis is retired"
    );
    let (status, steps) = get_json(
        &app,
        "/api/stations/flow?basis=step-events",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(steps["basis"], "step-events");
    assert!(
        steps["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["basis"] == "step-events" || r["basis"] == "unavailable")
    );
    let (status, _) = get_json(
        &app,
        "/api/stations/flow?basis=an-unmatched-basis",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn legacy_distinct_step_cube_cannot_be_a_global_aggregate_for_a_narrow_reader() {
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow("owner", Action::Read, Resource::job(), Scope::Self_)
            .build(),
    );
    let mut workflow = car_kind();
    workflow.steps[0].authority_role = Some("operator".into());
    let (app, _) = app_with_policy_and_agents(workflow, None, Some(policy));
    let (status, value) = get_json(
        &app,
        "/api/stations/flow?basis=step-events",
        "alice",
        "owner",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        value["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["station"] == "q.operator.task")
    );
    assert!(
        value["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["arrived"].is_null() && r["served"].is_null()),
        "{value}"
    );
}

#[tokio::test]
async fn queue_is_evaluated_ordered_without_retired_advisories() {
    let (app, _jobs) = app();
    // Three parked cars + one boarded (not a member): the queue
    // orders by priority then age and reports its discipline.
    let standard_old = post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    let urgent_new = post_car(&app, "feat/b", "critical", "2026-08-10", false).await;
    let urgent_old = post_car(&app, "feat/c", "critical", "2026-08-03", false).await;
    let _boarded = post_car(&app, "feat/d", "critical", "2026-08-01", true).await;

    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["station"], "test-dock");
    assert_eq!(v["discipline"], serde_json::json!(["priority", "age"]));
    assert_eq!(v["total"], 3, "the boarded car is not a member");
    let order: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        vec![
            urgent_old.as_str(),
            urgent_new.as_str(),
            standard_old.as_str()
        ],
        "priority first, then age"
    );
    assert!(v.get("wip_limit").is_none());
    assert!(v.get("over_limit").is_none());
}

/// THE URGENT BAND DRAINS FIRST, AS SERVED (backlog 8756ed61; design
/// 374a5dac Q1 answered A by David 2026-12-12, which retires design
/// 3f6b579f D1 rule 3's cross-band lift). Measured 2026-12-12 ~20:30Z on
/// the live `GET /api/stations/build/queue`: 37 STANDARD items whose build
/// a CHANGES verdict had returned stood at rows 3-46, lifted to urgent
/// rank, ahead of every fresh urgent build, so a free builder's pull took
/// a standard repair first. Pinned through the route, not only the sort,
/// in the measured shape: a standard CHANGES repair older than a fresh
/// urgent build, and a fresh standard build older than both. The repair
/// still heads the fresh work of its own band (backlog 205ce78a's lanes).
#[tokio::test]
async fn the_served_queue_drains_urgent_work_before_a_standard_repair() {
    let (app, jobs) = app();
    let fresh_standard = post_car(&app, "feat/fresh", "standard", "2026-07-01", false).await;
    let repair = post_car(&app, "feat/repair", "standard", "2026-08-01", false).await;
    let fresh_urgent = post_car(&app, "feat/urgent", "critical", "2026-08-10", false).await;
    let mut step = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(repair.parse().unwrap()))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(step.status, boss_core::job::StepStatus::Ready);
    step.metadata[boss_jobs::station_queue::RETURNED_FOR_CHANGES] =
        serde_json::json!({"review": "5eed5eed", "car": "c0ffee00"});
    jobs.update_step(&step).await.unwrap();

    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let order: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        vec![
            fresh_urgent.as_str(),
            repair.as_str(),
            fresh_standard.as_str()
        ],
        "the urgent build first; then the standard repair ahead of the older fresh standard \
         build: {v}"
    );
}

#[tokio::test]
async fn a_tree_station_lists_packets_at_its_steps_without_a_legacy_tag() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, _) = app_with_workflow(workflow);
    let id = post_car(&app, "feat/at-build", "standard", "2026-08-01", false).await;
    let (status, queue) = get_json(&app, "/api/stations/engineering/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert_eq!(
        queue["total"], 1,
        "a ready step of an owned protocol stands at its station: {queue}"
    );
    assert_eq!(queue["data"][0]["id"], id);
}

/// The queue says which of its ready steps could not get their resources
/// (design 44e1e770 C3), and it is a STATE: the packet keeps its place and
/// its membership, and a claimed step is not reported.
#[tokio::test]
async fn a_queue_names_the_ready_steps_held_for_resources_and_moves_none() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, jobs) = app_with_workflow(workflow);
    let older = post_car(&app, "feat/older", "standard", "2026-08-01", false).await;
    let newer = post_car(&app, "feat/newer", "standard", "2026-08-02", false).await;
    let read = || get_json(&app, "/api/stations/engineering/queue", "emp-ceo", "ceo");
    let (_, before) = read().await;
    assert!(before.get("held_for_resources").is_none(), "{before}");
    let mut step = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(older.parse().unwrap()))
        .await
        .unwrap()
        .remove(0);
    let record = serde_json::json!({"pool": "host:w-1", "needs": "2.5",
        "asked_of": "engineering", "since": "2026-12-01T01:00:00Z"});
    step.metadata["held_for_resources"] = record.clone();
    jobs.update_step(&step).await.unwrap();
    let (_, held) = read().await;
    assert_eq!(
        held["held_for_resources"],
        serde_json::json!({ (older.as_str()): [{
            "step_id": step.id.to_string(), "spec_slug": "review", "held": record,
        }] }),
        "{held}"
    );
    assert_eq!(held["data"], before["data"], "{newer} keeps its place too");
    step.status = boss_core::job::StepStatus::Active;
    jobs.update_step(&step).await.unwrap();
    let (_, active) = read().await;
    assert!(active.get("held_for_resources").is_none(), "{active}");
}

/// The queue says which train collected a member car (backlog 5ea4b485):
/// boarding leaves the car's review step ready, so the review station
/// listed car 5c8007d3 as ready review work for the 40 minutes train
/// 8703d1b9 carried it (2026-12-14), and the review door refused it. Like
/// a resource hold it is a STATE: the car keeps its place, and a car the
/// train leaves behind (its stamp cleared) is named by no train again.
#[tokio::test]
async fn a_queue_names_the_train_that_collected_a_car_and_moves_none() {
    const TRAIN: &str = "8703d1b9-4ee1-4b09-9c17-6235b709fc4e";
    let mut workflow = car_kind();
    workflow.kind = boss_jobs::regions::CAR_KIND.into();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, jobs) = app_with_workflow(workflow);
    let body = serde_json::json!({
        "kind": boss_jobs::regions::CAR_KIND,
        "subject": { "subject_kind": "custom", "id": "fix/collected" },
        "title": "car fix/collected",
        "owner_id": "emp-ceo",
        "status": "open",
        "priority": "standard",
        "opened_on": "2026-08-01",
        "metadata": { "branch": "fix/collected" },
        "tags": [],
    });
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/jobs")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = boss_core::job::JobId::from_uuid(created["id"].as_str().unwrap().parse().unwrap());
    let read = || get_json(&app, "/api/stations/engineering/queue", "emp-ceo", "ceo");
    let (status, before) = read().await;
    assert_eq!(status, StatusCode::OK, "{before}");
    assert_eq!(before["total"], 1, "{before}");
    assert!(before.get("aboard").is_none(), "{before}");

    let mut car = jobs.get_job(&id).await.unwrap().unwrap();
    car.metadata["train"] = serde_json::json!(TRAIN);
    jobs.update_job(&car).await.unwrap();
    let (_, collected) = read().await;
    assert_eq!(
        collected["aboard"],
        serde_json::json!({ (id.to_string()): TRAIN }),
        "{collected}"
    );
    assert_eq!(collected["total"], 1, "the collected car keeps its place");
    assert_eq!(collected["data"][0]["id"], before["data"][0]["id"]);

    car.metadata["train"] = serde_json::Value::Null;
    jobs.update_job(&car).await.unwrap();
    let (_, left_behind) = read().await;
    assert!(left_behind.get("aboard").is_none(), "{left_behind}");
}

#[tokio::test]
async fn a_tree_queue_includes_descendants_and_respects_explicit_addresses() {
    for (at, expected) in [
        ("a426acd5-4c77-4ec9-9686-c96cd59b53d7", 1),
        ("another-station", 0),
    ] {
        let mut workflow = car_kind();
        workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
        workflow.steps[0].metadata_defaults = serde_json::json!({"at": at});
        let (app, _) = app_with_workflow(workflow);
        post_car(&app, "feat/explicit", "standard", "2026-08-01", false).await;
        let (status, queue) =
            get_json(&app, "/api/stations/engineering/queue", "emp-ceo", "ceo").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(queue["total"], expected, "{at}: {queue}");
        let (status, _) =
            get_json(&app, "/api/stations/engineering/queue", "nobody", "denied").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

/// A station lets you claim what its own queue lists (backlog
/// 1e7f5372). The queue counts a packet whose current step is
/// ADDRESSED in the station's subtree as well as one its predicate
/// matches; the claim door judged `?station=` by the predicate alone,
/// so it refused "packet is not at this station" for a packet the same
/// station had just listed — and the root, whose predicate matches
/// nothing, refused every claim that named it. Measured by builder run
/// 4d5a0c24 (design 6e42c6de), and the reason `dispatch --next` stopped
/// sending `?station=` at all. Both doors now ask one function, so each
/// case below is read through both: listed exactly when claimable.
#[tokio::test]
async fn a_station_admits_a_claim_on_exactly_what_its_queue_lists() {
    const ENGINEERING: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
    const GATES: &str = "a426acd5-4c77-4ec9-9686-c96cd59b53d7";
    for (station, at, member) in [
        // The root's predicate matches nothing here (no tag); the step
        // is addressed to its child, so it stands in the root's queue.
        ("engineering", GATES, true),
        // The child's own address.
        ("gates", GATES, true),
        // Addressed to the parent: not in the child's subtree, and the
        // child's predicate does not match it either.
        ("gates", ENGINEERING, false),
        // Addressed outside the tree: neither station holds it.
        ("engineering", "another-station", false),
    ] {
        let mut workflow = car_kind();
        workflow.metadata = serde_json::json!({ "owner": ENGINEERING });
        workflow.steps[0].metadata_defaults = serde_json::json!({ "at": at });
        let (app, _) = app_with_workflow(workflow);
        let job_id = post_car(&app, "feat/addressed", "standard", "2026-08-01", false).await;
        let step_id = first_step_id(&app, &job_id).await;

        let (status, queue) = get_json(
            &app,
            &format!("/api/stations/{station}/queue"),
            "emp-ceo",
            "ceo",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{station} at {at}: {queue}");
        let listed = queue["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|j| j["id"] == job_id.as_str()));
        assert_eq!(listed, member, "{station}'s queue, step at {at}: {queue}");

        let claimed = claim(
            &app,
            &job_id,
            &step_id,
            &format!("?station={station}"),
            "emp-ceo",
            "ceo",
        )
        .await;
        let expected = if member {
            StatusCode::OK
        } else {
            StatusCode::CONFLICT
        };
        assert_eq!(
            claimed, expected,
            "a claim naming {station} for a step at {at} must answer what its queue \
             answered (listed: {listed})"
        );
    }
}

#[test]
fn addressed_work_prefers_active_steps_and_never_guesses_past_a_declaration() {
    use boss_core::job::{JobId, Step, StepStatus};
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "engineering"});
    let inside = std::collections::BTreeSet::from(["engineering".into(), "gates".into()]);
    let mut ready = Step::new(JobId::new(), "task", "ready", 1);
    ready.status = StepStatus::Ready;
    let mut active = ready.clone();
    active.status = StepStatus::Active;
    active.metadata = serde_json::json!({"at": "outside"});
    assert!(!boss_jobs::station_queue::addressed_here(
        &inside,
        &workflow,
        &[active.clone(), ready.clone()]
    ));
    for (declaration, expected) in [
        (serde_json::json!({"at": "gates"}), true),
        (serde_json::json!({"at": 42}), false),
        (serde_json::json!({"fulfilled_by": "child"}), false),
        (serde_json::json!({"executor": "equipment:gates"}), true),
        (
            serde_json::json!({"audience": {"station": "outside"}}),
            false,
        ),
    ] {
        active.metadata = declaration;
        assert_eq!(
            boss_jobs::station_queue::addressed_here(&inside, &workflow, &[active.clone()]),
            expected
        );
    }
    ready.status = StepStatus::Completed;
    assert!(!boss_jobs::station_queue::addressed_here(
        &inside,
        &workflow,
        &[ready]
    ));
}

/// The queue's summary (backlog c66a9009): the head in the station's own
/// order, every member being worked wherever it stands, the count per
/// priority, and every member's id under its age, with none of the
/// metadata and none of the steps that made the whole read megabytes.
#[tokio::test]
async fn a_queue_summary_reads_the_head_the_working_members_and_the_ages() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, jobs) = app_with_workflow(workflow);
    let urgent = post_car(&app, "feat/urgent", "critical", "2026-08-10", false).await;
    let older = post_car(&app, "feat/older", "standard", "2026-08-01", false).await;
    let worked = post_car(&app, "feat/worked", "standard", "2026-08-02", false).await;
    let newer = post_car(&app, "feat/newer", "standard", "2026-08-03", false).await;
    let mut step = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(worked.parse().unwrap()))
        .await
        .unwrap()
        .remove(0);
    step.status = boss_core::job::StepStatus::Active;
    jobs.update_step(&step).await.unwrap();

    let path = "/api/stations/engineering/queue/summary?head=1";
    let (status, summary) = get_json(&app, path, "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    let (_, queue) = get_json(&app, "/api/stations/engineering/queue", "emp-ceo", "ceo").await;
    assert_eq!(summary["station"], "engineering");
    assert_eq!(summary["total"], 4);
    assert_eq!(summary["total"], queue["total"]);
    let ids = |rows: &serde_json::Value| -> Vec<String> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect()
    };
    // The whole queue's order, cut to the head and to what is worked.
    let expected: Vec<String> = ids(&queue["data"])
        .into_iter()
        .filter(|id| [&urgent, &worked].contains(&id))
        .collect();
    assert_eq!(ids(&summary["rows"]), expected, "{summary}");
    assert_eq!(
        summary["by_priority"],
        serde_json::json!({"standard": 3, "urgent": 1})
    );
    let bands = summary["age_bands"].as_array().unwrap();
    let mut aged: Vec<&str> = bands
        .iter()
        .flat_map(|b| {
            let ids = b["ids"].as_array().unwrap();
            assert_eq!(b["count"], ids.len());
            ids.iter().map(|id| id.as_str().unwrap())
        })
        .collect();
    aged.sort_unstable();
    let mut all = [&urgent, &older, &worked, &newer].map(String::as_str);
    all.sort_unstable();
    assert_eq!(aged, all, "every member stands in exactly one band");
    assert_eq!(bands.len(), 4);
    for row in summary["rows"].as_array().unwrap() {
        assert!(row.get("metadata").is_none(), "{row}");
        assert!(row["opened_at"].is_string() && row["moved_at"].is_string());
    }

    // The queue's own policy and refusals, and a bounded head.
    let (status, _) = get_json(&app, path, "nobody", "denied").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for (path, refused) in [
        ("/api/stations/no-such/queue/summary", StatusCode::NOT_FOUND),
        (
            "/api/stations/engineering/queue/summary?head=101",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, why) = get_json(&app, path, "emp-ceo", "ceo").await;
        assert_eq!(status, refused, "{path}: {why}");
    }
}

/// A queue read's `limit` keeps the first members in the station's own
/// order and leaves `total` whole; a parameter it does not know is refused
/// (backlog 527fd56d).
#[tokio::test]
async fn a_queue_limit_cuts_the_rows_and_never_the_total() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, _) = app_with_workflow(workflow);
    for (branch, opened) in [
        ("a", "2026-08-01"),
        ("b", "2026-08-02"),
        ("c", "2026-08-03"),
    ] {
        post_car(&app, branch, "standard", opened, false).await;
    }
    let base = "/api/stations/engineering/queue";
    let (_, whole) = get_json(&app, base, "emp-ceo", "ceo").await;
    let rows = whole["data"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{whole}");
    for limit in [0, 1, 2, 3, 50] {
        let (status, cut) =
            get_json(&app, &format!("{base}?limit={limit}"), "emp-ceo", "ceo").await;
        assert_eq!(status, StatusCode::OK, "{limit}: {cut}");
        assert_eq!(cut["total"], 3, "{limit}");
        assert_eq!(
            cut["data"].as_array().unwrap()[..],
            rows[..limit.min(3)],
            "{limit}"
        );
    }
    for unknown in ["first=1", "limit=many", "limit=1&offset=1"] {
        let (status, _) = get_text(&app, &format!("{base}?{unknown}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{unknown}");
    }
}

/// One read answers every station as its own queue read answers it
/// (backlog 527fd56d): the same count, the same first members in the same
/// order. A station the caller cannot be bound to says why.
#[tokio::test]
async fn one_read_answers_every_station_as_its_own_queue_does() {
    let (app, jobs) = app();
    for (n, priority) in ["standard", "critical", "standard"].into_iter().enumerate() {
        post_car(&app, &format!("feat/{n}"), priority, "2026-08-01", false).await;
    }
    for closed in [None, Some((1, "done"))] {
        let mine = filed_packet("emp-ceo", "mine", 3, closed);
        jobs.create_job(&mine).await.unwrap();
    }
    let (status, all) = get_json(&app, "/api/stations/queues?first=2", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let (_, listed) = get_json(&app, "/api/stations", "emp-ceo", "ceo").await;
    let names = |v: &serde_json::Value, key: &str| -> Vec<String> {
        let rows = v["data"].as_array().unwrap().iter();
        rows.map(|r| r[key].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(names(&all, "station"), names(&listed, "name"));
    for row in all["data"].as_array().unwrap() {
        let name = row["station"].as_str().unwrap();
        let (_, own) = get_json(
            &app,
            &format!("/api/stations/{name}/queue"),
            "emp-ceo",
            "ceo",
        )
        .await;
        assert_eq!(row["total"], own["total"], "{name}");
        let ids = |rows: &serde_json::Value| -> Vec<serde_json::Value> {
            let rows = rows.as_array().unwrap().iter().take(2);
            rows.map(|r| r["id"].clone()).collect()
        };
        assert_eq!(ids(&row["rows"]), ids(&own["data"]), "{name}");
    }
    let of = |v: &serde_json::Value, name: &str| -> serde_json::Value {
        let mut rows = v["data"].as_array().unwrap().iter();
        rows.find(|r| r["station"] == name).unwrap().clone()
    };
    assert_eq!(of(&all, "test-dock")["total"], 3);
    assert_eq!(of(&all, "test-dock")["rows"].as_array().unwrap().len(), 2);
    let watchlist = of(&all, "my-watchlist");
    assert_eq!(
        (&watchlist["total"], &watchlist["open"]),
        (&2.into(), &1.into())
    );

    for refused in ["?limit=2", "?first=101", "?first=x"] {
        let (status, _) = get_text(&app, &format!("/api/stations/queues{refused}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }
}

/// Work addressed to a child stands at the child and at its parent, and
/// the one read counts it at both: the tree is read once for all of them.
#[tokio::test]
async fn one_read_counts_addressed_work_at_each_station_of_the_tree() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    workflow.steps[0].metadata_defaults =
        serde_json::json!({"at": "a426acd5-4c77-4ec9-9686-c96cd59b53d7"});
    let (app, _) = app_with_workflow(workflow);
    post_car(&app, "feat/addressed", "standard", "2026-08-01", false).await;
    let (status, all) = get_json(&app, "/api/stations/queues", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{all}");
    for name in ["engineering", "gates"] {
        let mut rows = all["data"].as_array().unwrap().iter();
        let row = rows.find(|r| r["station"] == name).unwrap();
        assert_eq!(row["total"], 1, "{name}: {row}");
    }
}

/// Where a packet's step stands does not depend on the station asking, so a
/// read of the whole floor works it out once a packet, not once a station
/// (backlog 527fd56d: 48 stations over 1900 packets took 13 s). Forty
/// stations asked together cost less than a quarter of forty asked alone,
/// the best of three, and each still counts what its own queue counts.
#[tokio::test]
async fn a_floor_read_places_each_packet_once() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "a426acd5-4c77-4ec9-9686-c96cd59b53d7"});
    let bays = (0..40).map(|n| {
        let mut bay = dock_station();
        bay.name = format!("bay-{n:02}");
        bay.id = Some(format!("00000000-0000-4000-8000-0000000000{n:02}"));
        bay.parent = Some("4c5ddf6c-b8ed-4776-98d9-2f99553317c5".into());
        bay.predicate = StationPredicate {
            tags_any: vec![format!("station:bay-{n:02}")],
            ..Default::default()
        };
        bay
    });
    let (app, _) = app_with_rows(workflow, None, None, bays.collect());
    for n in 0..60 {
        post_car(&app, &format!("feat/{n}"), "standard", "2026-08-01", false).await;
    }
    let (mut together, mut alone) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..3 {
        let began = std::time::Instant::now();
        let (status, all) = get_json(&app, "/api/stations/queues?first=0", "emp-ceo", "ceo").await;
        together = together.min(began.elapsed());
        assert_eq!(status, StatusCode::OK, "{all}");
        for row in all["data"].as_array().unwrap() {
            let holds = match row["station"].as_str().unwrap() {
                "engineering" | "gates" => 60,
                bay if bay.starts_with("bay-") => 0,
                _ => continue,
            };
            assert_eq!(row["total"], holds, "{row}");
        }
        let began = std::time::Instant::now();
        let (_, own) = get_json(&app, "/api/stations/bay-00/queue?limit=0", "emp-ceo", "ceo").await;
        alone = alone.min(began.elapsed());
        assert_eq!(own["total"], 0, "{own}");
    }
    eprintln!("together {together:?}, one alone {alone:?}");
    assert!(
        together < alone * 10,
        "together {together:?}, one alone {alone:?}"
    );
}

#[tokio::test]
async fn queue_of_unknown_station_is_404() {
    let (app, _jobs) = app();
    let (status, _) = get_json(&app, "/api/stations/no-such/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A packet whose steps cannot be read is not a packet with no steps.
///
/// The dock's predicate reads step state, so the handler reads each
/// candidate's steps. It answered a failed read with
/// `unwrap_or_default()` — an empty list — and the step clause then
/// could not match, so the packet fell out of the queue and the 200
/// said the queue was one shorter than it was (backlog c11e9d3c). The
/// read that could not be made must fail the whole answer, loudly,
/// naming the packet it could not read.
#[tokio::test]
async fn a_failed_steps_read_fails_the_queue_rather_than_dropping_the_packet() {
    let (app, jobs) = app();
    let id = post_car(&app, "feat/a", "standard", "2026-08-01", false).await;

    // Control: readable, the packet is a member.
    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["total"], 1);

    jobs.fail_steps_read(&boss_core::job::JobId::from_uuid(id.parse().unwrap()));
    let resp = get_text(&app, "/api/stations/test-dock/queue").await;
    assert_eq!(resp.0, StatusCode::INTERNAL_SERVER_ERROR, "{}", resp.1);
    assert!(resp.1.contains(&id), "names the packet: {}", resp.1);
}

/// The same defect on the one-call congestion read: a depth computed
/// over a packet whose steps were silently empty is a smaller number,
/// not an error (backlog c11e9d3c). Written with 59c34790 and left out
/// of that car because it needs 6c06ef65's `resolved_open_packets`,
/// which answers a failed read with a 500; restored once both were on
/// main, since nothing else pinned the load's answer (f6c97006).
#[tokio::test]
async fn a_failed_steps_read_fails_the_load_rather_than_shrinking_a_depth() {
    let (app, jobs) = app();
    let id = post_car(&app, "feat/a", "standard", "2026-08-01", false).await;

    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    let dock = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["station"] == "test-dock")
        .cloned()
        .unwrap();
    assert_eq!(dock["depth"], 1, "control: readable, the dock holds it");

    jobs.fail_steps_read(&boss_core::job::JobId::from_uuid(id.parse().unwrap()));
    let resp = get_text(&app, "/api/stations/load").await;
    assert_eq!(resp.0, StatusCode::INTERNAL_SERVER_ERROR, "{}", resp.1);
    assert!(resp.1.contains(&id), "names the packet: {}", resp.1);
}

/// Stations overlap, and the load says by how much.
///
/// A packet stands at every station whose predicate it matches, so the
/// depths do not add up to a packet count. On 2026-09-23 the
/// Marshalling Yard's sidings summed to 517 over 303 distinct packets —
/// all 213 in the agent station also stood in q.platform-admin.task —
/// and nothing on the board said so; a reader adding the depth column
/// overstated the work by 214 (backlog 140a2222). The load now carries
/// the distinct count over the rows it returns, and each row how many
/// of its members also stand at another of them, so the overlap is a
/// figure the server counted, not one the reader has to guess at.
#[tokio::test]
async fn the_load_states_how_many_distinct_packets_its_depths_hold() {
    let (app, _jobs) = app();
    // Two parked cars stand at BOTH the dock and the brewer gate (which
    // holds every car-kind packet); the boarded one only at the gate.
    post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    post_car(&app, "feat/b", "standard", "2026-08-02", false).await;
    post_car(&app, "feat/c", "standard", "2026-08-03", true).await;

    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = |name: &str| {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} row in {v}"))
    };
    assert_eq!(row("test-dock")["depth"], 2);
    assert_eq!(row("brewer-gate")["depth"], 3);
    assert_eq!(row("my-watchlist")["depth"], 0);

    // 2 + 3 + 0 = 5 standings over 3 packets.
    assert_eq!(v["distinct_packets"], 3, "{v}");
    assert_eq!(
        row("test-dock")["also_elsewhere"],
        2,
        "both dock cars are also at the gate"
    );
    assert_eq!(
        row("brewer-gate")["also_elsewhere"],
        2,
        "the boarded car stands only here"
    );
    assert_eq!(row("my-watchlist")["also_elsewhere"], 0);
}

/// A row whose station reads a step counts the members READY at that
/// step, and says since when the longest-waiting of them has been ready
/// (backlog 84d94505: how many folds are ready, and how old the oldest
/// is). It is the step's own wait, where `oldest_age_days` is the
/// packet's: a car opened in August whose review went ready today has
/// waited no days there. An ACTIVE step is a member and not a ready one,
/// and a station whose predicate names no step reads no ready count.
#[tokio::test]
async fn a_load_row_counts_the_ready_steps_and_dates_the_oldest() {
    let (app, jobs) = app();
    post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    let worked = post_car(&app, "feat/b", "standard", "2026-08-02", false).await;
    let worked = boss_core::job::JobId::from_uuid(worked.parse().unwrap());
    let mut review = jobs
        .list_steps(&worked)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.spec_slug.as_deref() == Some("review"))
        .unwrap();
    review.status = boss_core::job::StepStatus::Active;
    jobs.update_step(&review).await.unwrap();

    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = |name: &str| {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} row in {v}"))
    };
    let dock = row("test-dock");
    assert_eq!(dock["depth"], 2, "both cars stand at the dock");
    assert_eq!(dock["ready_steps"], 1, "and one review is ready: {dock}");
    let (_, lens) = get_json(&app, "/api/jobs/queue-age", "emp-ceo", "ceo").await;
    let since = lens["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["status"] == "ready" && r["spec_slug"] == "review")
        .unwrap_or_else(|| panic!("the lens dates the ready review: {lens}"))["since"]
        .clone();
    assert_eq!(dock["oldest_ready_since"], since, "the lens's own instant");
    assert_eq!(dock["oldest_ready_age_days"], 0, "the step's wait: {dock}");
    assert!(
        dock["oldest_age_days"].as_i64().is_some_and(|d| d != 0),
        "the packet's age is the other figure: {dock}"
    );
    assert!(row("my-watchlist")["ready_steps"].is_null());
    assert!(row("my-watchlist")["oldest_ready_since"].is_null());
}

/// The ready ages are a read like the steps: one that fails fails the
/// load, and is not a station whose oldest ready step is unknown.
#[tokio::test]
async fn a_failed_queue_age_read_fails_the_load() {
    let (app, jobs) = app();
    jobs.fail_queue_age();
    let resp = get_text(&app, "/api/stations/load").await;
    assert_eq!(resp.0, StatusCode::INTERNAL_SERVER_ERROR, "{}", resp.1);
}

/// The load counts alarm-filed backlog items as their own figure
/// (design 47c74967 D3, backlog 40cbb7ec). `depth` stays the queue an
/// agent reads at the station; `alarms` is how many of its members an
/// alarm rule filed, and `depth_less_alarms` the backlog left, so a
/// firing watch never reads as the backlog growing. The filing rule
/// decides, never the title.
#[tokio::test]
async fn the_load_counts_alarm_filed_items_apart_from_the_backlog() {
    let (app, jobs) = app();
    let filed = |title: &str, by: &str, lane: &str| {
        let mut j = filed_packet("emp-ceo", title, 1, None);
        j.kind = "backlog-item".into();
        j.metadata["opened_by"] = serde_json::json!(by);
        j.metadata["input_channel"] = serde_json::json!(lane);
        j
    };
    let rule = "automation:rule:an-unheld-ready-review-past-its-bound-is-alarmed";
    for j in [
        filed("a quiet title", rule, "telemetry/monitoring"),
        filed(
            "UNHELD REVIEW: named by hand",
            "agent-claude",
            "telemetry/monitoring",
        ),
        filed("a rule's ordinary work", rule, "roadmap"),
    ] {
        jobs.create_job(&j).await.unwrap();
    }
    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = |name: &str| {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} row in {v}"))
    };
    let mine = row("my-watchlist");
    assert_eq!(mine["depth"], 3, "the queue is whole: {mine}");
    assert_eq!(mine["alarms"], 1, "{mine}");
    assert_eq!(mine["depth_less_alarms"], 2, "{mine}");
    let dock = row("test-dock");
    assert_eq!((&dock["depth"], &dock["alarms"]), (&0.into(), &0.into()));
}

/// Each load row names the Workflow kind its station's predicate holds,
/// apart from the station's own kind — so the Department Map can link a
/// siding to the per-kind drill-down at /it/operate/bottlenecks
/// (backlog c7c5c1de). The row's `kind` is the STATION kind (batch,
/// constraint, actor): the page audit read it as the Workflow kind, and
/// a link built on it would have opened the Bottlenecks page on
/// `?kind=batch`, which is no kind at all. A station whose predicate
/// spans kinds names none — `null`, not a guess.
#[tokio::test]
async fn a_load_row_names_the_workflow_kind_its_station_holds() {
    let (app, _jobs) = app();
    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let row = |name: &str| {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["station"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name} row in {v}"))
    };
    assert_eq!(row("test-dock")["kind"], "group", "the station's own kind");
    assert_eq!(row("test-dock")["workflow_kind"], "car-kind", "{v}");
    assert_eq!(row("brewer-gate")["workflow_kind"], "car-kind");
    assert!(
        row("my-watchlist")["workflow_kind"].is_null(),
        "a predicate naming no kind names none: {v}"
    );
}

/// Past one page, the load and the queue still count every packet.
///
/// Both read the open packets through one `list_jobs` call of
/// `MAX_LIMIT` (1000, `http/mod.rs`) rows and bound the total as
/// `_total`, so past 1000 open packets a station silently undercounted
/// — a limit is not a filter (backlog f71d1e81; 465 open on
/// 2026-09-27, so latent). 1001 parked cars stand at the dock: the
/// load's depth, the queue's total and the rows the queue returns must
/// all say 1001.
#[tokio::test]
async fn the_load_and_the_queue_count_every_open_packet_past_one_page() {
    let (app, _jobs) = app();
    const PAST_ONE_PAGE: usize = 1001;
    for i in 0..PAST_ONE_PAGE {
        post_car(&app, &format!("feat/{i}"), "standard", "2026-08-01", false).await;
    }

    let (status, v) = get_json(&app, "/api/stations/load", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    let dock = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["station"] == "test-dock")
        .cloned()
        .unwrap();
    assert_eq!(dock["depth"], PAST_ONE_PAGE, "the load's depth");
    assert_eq!(
        v["distinct_packets"], PAST_ONE_PAGE,
        "the load's distinct count"
    );

    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["total"], PAST_ONE_PAGE, "the queue's total");
    assert_eq!(
        v["data"].as_array().map(Vec::len),
        Some(PAST_ONE_PAGE),
        "the queue's rows"
    );
}

/// The raw body as text, read as the ceo — an error body is prose,
/// not JSON, and the test needs the words.
async fn get_text(app: &axum::Router, path: &str) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------------------
// The filer's watchlist — the per-actor station read
// ---------------------------------------------------------------------------

/// A filed packet, seeded straight into the repository so the test can
/// place it at an exact point in its life (open, or closed with an
/// outcome N days ago) without driving a Workflow to get there.
fn filed_packet(who: &str, title: &str, opened_days_ago: i64, closed: Option<(i64, &str)>) -> Job {
    let today = chrono::Utc::now().date_naive();
    let mut j = Job::new(
        "user-feedback",
        boss_core::job::Subject::new("custom", "/ux/jobs"),
        title,
        who,
        boss_core::job::Priority::Standard,
        today - chrono::Duration::days(opened_days_ago),
    );
    j.status = JobStatus::Open;
    j.metadata = serde_json::json!({ "submitted_by": who, "message": "…" });
    if let Some((days_ago, outcome)) = closed {
        // What `close_job_on_terminal` leaves behind.
        j.status = JobStatus::Closed;
        j.closed_on = Some(today - chrono::Duration::days(days_ago));
        j.metadata["outcome"] = serde_json::json!(outcome);
    }
    j
}

async fn get_json_anonymous(app: &axum::Router, path: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn a_watchlist_holds_my_open_and_recently_closed_packets() {
    let (app, jobs) = app();
    let mine_open = filed_packet("emp-r", "Column picker forgets my choice", 9, None);
    let mine_closed = filed_packet("emp-r", "Dark mode contrast", 20, Some((1, "completed")));
    let mine_stale = filed_packet("emp-r", "Ancient gripe", 90, Some((30, "declined")));
    let theirs = filed_packet("emp-other", "Not mine", 1, None);
    for j in [&mine_open, &mine_closed, &mine_stale, &theirs] {
        jobs.create_job(j).await.unwrap();
    }

    let (status, v) = get_json(
        &app,
        "/api/stations/my-watchlist/queue",
        "emp-r",
        "reporter",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["station"], "my-watchlist");
    assert_eq!(v["discipline"], serde_json::json!(["recency"]));
    assert_eq!(
        v["terminal_window_days"], 14,
        "the envelope names the window, so a reader can see why a \
         closed packet is in a queue"
    );
    assert_eq!(
        v["total"], 2,
        "mine, open and recently closed — not theirs, not the one that aged out"
    );

    // Newest activity first: the packet that closed yesterday leads the
    // one opened nine days ago, even though both are standard priority
    // and the closed one is the older Job.
    let titles: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["Dark mode contrast", "Column picker forgets my choice"]
    );

    // The terminal state travels WITH the packet — it is the whole
    // reason a closed entry is still on the list.
    assert_eq!(v["data"][0]["status"], "closed");
    assert_eq!(v["data"][0]["metadata"]["outcome"], "completed");
}

#[tokio::test]
async fn one_row_serves_every_actor_and_no_actor_sees_another_s() {
    let (app, jobs) = app();
    jobs.create_job(&filed_packet("emp-r", "Mine", 1, None))
        .await
        .unwrap();
    jobs.create_job(&filed_packet("emp-s", "Theirs", 1, None))
        .await
        .unwrap();

    for (who, expected) in [("emp-r", "Mine"), ("emp-s", "Theirs")] {
        let (status, v) = get_json(&app, "/api/stations/my-watchlist/queue", who, "reporter").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["total"], 1, "{who} sees exactly their own filing");
        assert_eq!(v["data"][0]["title"], expected);
    }
}

/// A per-actor station asked by nobody is refused, not answered empty.
///
/// `@me` has nothing to bind to, so there is no queue to evaluate. The
/// handler used to answer the station's envelope with an empty `data`
/// and a 200 — the same bytes as "you have filed nothing", which is a
/// claim about the caller the server cannot make (backlog c11e9d3c).
/// The binding still never falls back to the literal placeholder: the
/// refusal carries no packet at all.
#[tokio::test]
async fn a_guest_is_refused_the_watchlist_rather_than_shown_an_empty_one() {
    let (app, jobs) = app();
    jobs.create_job(&filed_packet("emp-r", "Mine", 1, None))
        .await
        .unwrap();
    // A packet whose metadata literally holds the placeholder. If the
    // self clause ever went unbound, this is what would leak.
    jobs.create_job(&filed_packet("@me", "Literal placeholder", 1, None))
        .await
        .unwrap();

    let (status, v) = get_json_anonymous(&app, "/api/stations/my-watchlist/queue").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no actor to bind @me to: refused, answered {v}"
    );
    assert!(
        !v.to_string().contains("Literal placeholder"),
        "the refusal carries no packet: {v}"
    );

    // Among every station at once it says why, and counts nothing.
    let (status, v) = get_json_anonymous(&app, "/api/stations/queues").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let rows = v["data"].as_array().unwrap();
    let mine = rows.iter().find(|r| r["station"] == "my-watchlist");
    let mine = mine.expect("every station has a line");
    let why = mine["unavailable_reason"].as_str().unwrap();
    assert!(why.contains("names no actor"), "{why}");
    for held in ["total", "open", "rows"] {
        assert!(mine[held].is_null(), "{held}: {mine}");
    }
}

/// A windowed tree station reads what its predicate could hold plus
/// the OPEN packets that could be addressed to it — never the whole
/// history. Measured on 2026-11-10: design-decided paged all 149,049
/// packets ever filed and took 297 s, because every tree station
/// dropped its kind and metadata push-down and a terminal window
/// dropped the status filter with them (backlog d650c8e6).
///
/// The departed packet below is of a kind no registry row describes,
/// filed by somebody else and closed long ago. A queue that READS it
/// must look up its protocol to ask whether its steps are addressed
/// here, finds none, and fails the answer — so a 200 is the evidence
/// it was never read.
#[tokio::test]
async fn a_windowed_tree_station_never_reads_a_departed_packet_it_cannot_hold() {
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, jobs) = app_with_workflow(workflow);
    let mut departed = filed_packet("emp-other", "Long settled", 400, Some((300, "completed")));
    departed.kind = "a-kind-long-retired".into();
    let mine_open = filed_packet("emp-r", "Column picker forgets my choice", 9, None);
    let mine_closed = filed_packet("emp-r", "Dark mode contrast", 20, Some((1, "completed")));
    let mine_stale = filed_packet("emp-r", "Ancient gripe", 90, Some((30, "declined")));
    for j in [&departed, &mine_open, &mine_closed, &mine_stale] {
        jobs.create_job(j).await.unwrap();
    }

    for station in ["my-watchlist", "decided"] {
        let (status, v) = get_json(
            &app,
            &format!("/api/stations/{station}/queue"),
            "emp-r",
            "reporter",
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{station} read a departed packet: {v}"
        );
        let titles: Vec<&str> = v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|j| j["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            titles,
            vec!["Dark mode contrast", "Column picker forgets my choice"],
            "{station}: open and recently closed members, not the one that aged out"
        );
    }
}

#[tokio::test]
async fn a_station_without_a_window_still_holds_only_in_flight_packets() {
    // The regression guard on the widened universe: the dock is
    // unchanged by any of this — closed packets have departed the
    // network and a routing station has nothing to say about them.
    let (app, jobs) = app();
    let id = post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["total"], 1);
    assert_eq!(v["terminal_window_days"], serde_json::Value::Null);

    let (all, _) = jobs
        .list_jobs(&boss_jobs::port::JobFilter::default(), 100, 0)
        .await
        .unwrap();
    let mut job = all
        .into_iter()
        .find(|j| j.id.to_string() == id)
        .expect("job exists");
    job.status = JobStatus::Closed;
    job.closed_on = Some(chrono::Utc::now().date_naive());
    jobs.update_job(&job).await.unwrap();

    let (_, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(v["total"], 0, "the packet left the dock when it closed");
}

async fn claim(
    app: &axum::Router,
    job_id: &str,
    step_id: &str,
    query: &str,
    user: &str,
    role: &str,
) -> StatusCode {
    app.clone()
        .oneshot(
            Request::post(format!("/api/jobs/{job_id}/steps/{step_id}/claim{query}"))
                .header("x-boss-user", user_header(user, role))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

async fn first_step_id(app: &axum::Router, job_id: &str) -> String {
    let (_, detail) = get_json(app, &format!("/api/jobs/{job_id}"), "emp-ceo", "ceo").await;
    detail["steps"][0]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn claim_gate_enforces_the_station_capability() {
    let (app, _jobs) = app();
    let job_id = post_car(&app, "feat/a", "standard", "2026-08-01", false).await;
    let step_id = first_step_id(&app, &job_id).await;

    // The ceo is not in the station's capability roles: 403, and the
    // step stays unclaimed (the gate runs before the CAS).
    let denied = claim(
        &app,
        &job_id,
        &step_id,
        "?station=brewer-gate",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(denied, StatusCode::FORBIDDEN);

    // A head-brewer is admitted; the CAS then decides as usual.
    let won = claim(
        &app,
        &job_id,
        &step_id,
        "?station=brewer-gate",
        "emp-hb",
        "head-brewer",
    )
    .await;
    assert_eq!(won, StatusCode::OK);
}

#[tokio::test]
async fn claim_from_a_station_the_packet_is_not_at_conflicts() {
    let (app, _jobs) = app();
    // Boarded car: has a train marker, so it is NOT at the dock.
    let job_id = post_car(&app, "feat/x", "standard", "2026-08-01", true).await;
    let step_id = first_step_id(&app, &job_id).await;

    let status = claim(
        &app,
        &job_id,
        &step_id,
        "?station=test-dock",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Unknown station names 404 rather than silently skipping the gate.
    let status = claim(
        &app,
        &job_id,
        &step_id,
        "?station=nowhere",
        "emp-ceo",
        "ceo",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A stationless claim keeps today's behavior: CAS only.
    let status = claim(&app, &job_id, &step_id, "", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK);
}

/// The native selection must conserve its actual choice on retry; it cannot
/// be a station GET followed by a specific-step claim chosen by the client.
#[tokio::test]
async fn station_claim_next_selects_priority_and_conserves_the_owned_receipt() {
    let (app, jobs) = app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())));
    let older = post_car(&app, "older-standard", "standard", "2026-10-01", false).await;
    let urgent = post_car(&app, "newer-urgent", "critical", "2026-10-04", false).await;
    let request = serde_json::json!({"request_id":"a1d3b6c8-0456-4789-8123-000000000001"});
    let mut receipts = Vec::new();
    let mut response_bytes = Vec::new();
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/stations/test-dock/claim-next")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header("emp-ceo", "ceo"))
                    .body(Body::from(serde_json::to_vec(&request).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::CREATED,
            "selection and owned claim must leave one copied receipt"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        response_bytes.push(body.to_vec());
        receipts.push(serde_json::from_slice::<serde_json::Value>(&body).unwrap());
    }
    assert_eq!(
        receipts[0], receipts[1],
        "retry must not acquire another packet"
    );
    assert_eq!(
        response_bytes[0], response_bytes[1],
        "the HTTP receipt is copied byte for byte"
    );
    assert_eq!(receipts[0]["selected"]["job_id"], urgent);
    assert_eq!(receipts[0]["station"]["name"], "test-dock");
    let old_steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(older.parse().unwrap()))
        .await
        .unwrap();
    let urgent_steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(urgent.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(old_steps[0].status, boss_core::job::StepStatus::Ready);
    assert_eq!(urgent_steps[0].status, boss_core::job::StepStatus::Active);
    assert_eq!(urgent_steps[0].assignee_id.as_deref(), Some("emp-ceo"));
}

#[tokio::test]
async fn consecutive_robot_station_pulls_leave_an_unheld_review_ready() {
    use boss_core::job::{Priority, Step, StepStatus, Subject};
    use boss_jobs::agents::{AgentInput, AgentsRegistry, InMemoryAgents};
    use boss_jobs::car::{LANDED_REVIEW_SLUG, REVIEW_SLUG};

    const ROBOT: &str = "agent-selector";
    const MODEL: &str = "gpt-6.1-sol";
    let agents = Arc::new(InMemoryAgents::new().with_rate_card([MODEL]));
    let stamp = boss_core::publisher::EventStamp::new(
        "test",
        boss_core::actor::ActorId::automation("registry-writer"),
    );
    agents
        .publish(
            &[AgentInput {
                factory_rotation: Some(true),
                id: ROBOT.into(),
                display_name: "Selector".into(),
                default_model: MODEL.into(),
                model_class: None,
                role: Some("ceo".into()),
                department: None,
                hourly_budget_usd_micros: None,
                max_concurrent_runs: None,
                stations: None,
                aliases: vec![],
            }],
            boss_core::publish::PublishMode::Take,
            &stamp,
        )
        .await
        .unwrap();

    let mut workflow = car_kind();
    workflow.kind = boss_jobs::regions::CAR_KIND.into();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    workflow.steps.push(StepSpec {
        title: LANDED_REVIEW_SLUG.into(),
        ..workflow.steps[0].clone()
    });
    let (app, jobs) = app_with_workflow_and_agents(workflow, Some(agents));
    let mut steps = Vec::new();
    for (title, slug, priority) in [
        ("At the dock", REVIEW_SLUG, Priority::Urgent),
        ("First landed car", LANDED_REVIEW_SLUG, Priority::Standard),
        ("Second landed car", LANDED_REVIEW_SLUG, Priority::Scheduled),
    ] {
        let mut job = Job::new(
            boss_jobs::regions::CAR_KIND,
            Subject::new("custom", title),
            title,
            "emp-ceo",
            priority,
            stamp.timestamp.date_naive(),
        );
        job.status = JobStatus::Open;
        // A car records who built it; one with no editor at all is offered
        // to nobody (design efb0e44d car 1).
        job.metadata = serde_json::json!({ boss_jobs::car::BUILT_BY: "agent-builder" });
        let mut step = Step::new(job.id, "task", title, 0);
        step.status = StepStatus::Ready;
        step.spec_slug = Some(slug.into());
        step.metadata = serde_json::json!({
            "agent_profile": "reviewer", "agent_model": MODEL,
            "agent_budget_usd": 5.0, "agent_effort": "high",
        });
        jobs.create_job(&job).await.unwrap();
        jobs.add_step(&step).await.unwrap();
        steps.push(step);
    }
    let unheld = &steps[0];
    let event_count = jobs.recorded_events().len();
    for expected in &steps[1..] {
        let request_id = uuid::Uuid::new_v4();
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/stations/engineering/claim-next")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header(ROBOT, "ceo"))
                    .body(Body::from(
                        serde_json::json!({"request_id": request_id}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&body)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(receipt["request_id"], serde_json::json!(request_id));
        assert_eq!(
            receipt["selected"]["step_id"],
            serde_json::json!(expected.id),
            "selected {}, expected {}",
            receipt["validated"]["step"]["title"],
            expected.title
        );
        let claimed = jobs.get_step(&expected.id).await.unwrap().unwrap();
        assert_eq!(claimed.status, StepStatus::Active);
        assert_eq!(claimed.assignee_id.as_deref(), Some(ROBOT));
        assert_eq!(
            jobs.get_step(&unheld.id).await.unwrap().as_ref(),
            Some(unheld)
        );
    }
    let events = jobs.recorded_events();
    let updated_steps: Vec<_> = events[event_count..]
        .iter()
        .filter(|event| event.kind == boss_jobs::events::STEP_UPDATED)
        .map(|event| &event.payload["id"])
        .collect();
    assert_eq!(
        updated_steps,
        [
            &serde_json::json!(steps[1].id),
            &serde_json::json!(steps[2].id)
        ]
    );
}

/// A STEP ITS PULL'S DISPATCH DOOR REFUSED IS NOT THE NEXT PULL'S HEAD
/// (backlog 68d70af5). A door judged after the native claim — the edit
/// level, a decided review, urgent-first — refuses the step the pull just
/// claimed, and `boss dispatch` hands the claim back with
/// `released.pull_refused`. Until 2026-12-04 nothing read it, so every
/// next pull claimed the same head and was refused again. The refused
/// step now sits out of every pull for the pass-over window; a
/// nomination re-admits it at once, and so does the window ending.
#[tokio::test]
async fn a_step_a_pull_refused_is_passed_over_until_nominated_or_its_window_ends() {
    use boss_core::job::{Priority, Step, StepStatus, Subject};
    use boss_jobs::agents::{AgentInput, AgentsRegistry, InMemoryAgents};
    use boss_jobs::car::LANDED_REVIEW_SLUG;

    const ROBOT: &str = "agent-selector";
    const MODEL: &str = "gpt-6.1-sol";
    let agents = Arc::new(InMemoryAgents::new().with_rate_card([MODEL]));
    let stamp = boss_core::publisher::EventStamp::new(
        "test",
        boss_core::actor::ActorId::automation("registry-writer"),
    );
    agents
        .publish(
            &[AgentInput {
                factory_rotation: Some(true),
                id: ROBOT.into(),
                display_name: "Selector".into(),
                default_model: MODEL.into(),
                model_class: None,
                role: Some("ceo".into()),
                department: None,
                hourly_budget_usd_micros: None,
                max_concurrent_runs: None,
                stations: None,
                aliases: vec![],
            }],
            boss_core::publish::PublishMode::Take,
            &stamp,
        )
        .await
        .unwrap();

    let mut workflow = car_kind();
    workflow.kind = boss_jobs::regions::CAR_KIND.into();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    workflow.steps.push(StepSpec {
        title: LANDED_REVIEW_SLUG.into(),
        ..workflow.steps[0].clone()
    });
    let (app, jobs) = app_with_workflow_and_agents(workflow, Some(agents));
    let now = chrono::Utc::now();
    let refused = |ago: chrono::TimeDelta| {
        serde_json::json!({
            "why": "boss dispatch claimed `landed-review` and refused before its run was created",
            "by": ROBOT, "at": (now - ago).to_rfc3339(), "from_run": null, "from": ROBOT,
            "pull_refused": true,
        })
    };
    let mut steps = Vec::new();
    for (title, priority, released, assignee) in [
        (
            "Refused ten minutes ago",
            Priority::Urgent,
            Some(refused(chrono::TimeDelta::minutes(10))),
            None,
        ),
        (
            "Refused, then nominated",
            Priority::Urgent,
            Some(refused(chrono::TimeDelta::minutes(10))),
            Some(ROBOT),
        ),
        ("Never refused", Priority::Standard, None, None),
        (
            "Refused a day ago",
            Priority::Scheduled,
            Some(refused(chrono::TimeDelta::hours(24))),
            None,
        ),
    ] {
        let mut job = Job::new(
            boss_jobs::regions::CAR_KIND,
            Subject::new("custom", title),
            title,
            "emp-ceo",
            priority,
            stamp.timestamp.date_naive(),
        );
        job.status = JobStatus::Open;
        // A car records who built it; one with no editor at all is offered
        // to nobody (design efb0e44d car 1).
        job.metadata = serde_json::json!({ boss_jobs::car::BUILT_BY: "agent-builder" });
        let mut step = Step::new(job.id, "task", title, 0);
        step.status = StepStatus::Ready;
        step.spec_slug = Some(LANDED_REVIEW_SLUG.into());
        step.assignee_id = assignee.map(str::to_owned);
        step.metadata = serde_json::json!({
            "agent_profile": "reviewer", "agent_model": MODEL,
            "agent_budget_usd": 5.0, "agent_effort": "high",
        });
        if let Some(released) = released {
            step.metadata["released"] = released;
        }
        jobs.create_job(&job).await.unwrap();
        jobs.add_step(&step).await.unwrap();
        steps.push(step);
    }
    let passed_over = &steps[0];
    let pull = || async {
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/stations/engineering/claim-next")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header(ROBOT, "ceo"))
                    .body(Body::from(
                        serde_json::json!({"request_id": uuid::Uuid::new_v4()}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body)
    };
    for expected in &steps[1..] {
        let (status, body) = pull().await;
        assert_eq!(
            status,
            StatusCode::CREATED,
            "{}",
            String::from_utf8_lossy(&body)
        );
        let receipt: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            receipt["selected"]["step_id"],
            serde_json::json!(expected.id),
            "selected {}, expected {}",
            receipt["validated"]["step"]["title"],
            expected.title
        );
        assert_eq!(
            jobs.get_step(&passed_over.id).await.unwrap().as_ref(),
            Some(passed_over),
            "the refused step is never claimed again inside its window"
        );
    }
    let (status, body) = pull().await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "only the refused step is left, and it is passed over: {}",
        String::from_utf8_lossy(&body)
    );
}

/// WORK WITHHELD FOR URGENT WORK IS NOT AN EMPTY STATION (review 4467fdcf
/// F1 and F2 of car 29ebb621, backlog 68d70af5). The build pool runner
/// pulls ONE named station and never asks the root, so a 204 there read
/// as an empty queue while standard work stood in it and the robot's own
/// urgent step waited elsewhere, named by nothing. The door answers 409
/// naming that step, and claims nothing. An urgent step no station can
/// offer (an `at` naming no row) is said at the root too, not skipped in
/// silence at every station.
///
/// Each pull also leaves its one closing line (backlog 312c9917). A
/// withheld one is not the refusal its 409 would read as; an adapter that
/// requires no ingress names no phase and still states the ending.
#[test]
fn a_pull_holding_urgent_work_is_told_so_and_never_reads_an_empty_station() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ((), logged) = boss_testing::log_capture::capture(tracing::Level::INFO, || {
        runtime.block_on(pulls_holding_urgent_work())
    });
    let ended: Vec<&str> = logged
        .lines()
        .filter_map(|line| line.split_once("station pull closed: "))
        .map(|(_, rest)| rest.split_once(" request_id=").unwrap().0)
        .collect();
    let withheld = "withheld-for-urgent";
    assert_eq!(
        ended,
        ["empty", withheld, withheld, withheld, "claimed", "claimed"],
        "{logged}"
    );
}

async fn pulls_holding_urgent_work() {
    use boss_core::job::{Priority, Step, StepStatus, Subject};
    use boss_jobs::agents::{AgentInput, AgentsRegistry, InMemoryAgents};

    const ROBOT: &str = "agent-selector";
    const MODEL: &str = "gpt-6.1-sol";
    let agents = Arc::new(InMemoryAgents::new().with_rate_card([MODEL]));
    let stamp = boss_core::publisher::EventStamp::new(
        "test",
        boss_core::actor::ActorId::automation("registry-writer"),
    );
    agents
        .publish(
            &[AgentInput {
                factory_rotation: Some(true),
                id: ROBOT.into(),
                display_name: "Selector".into(),
                default_model: MODEL.into(),
                model_class: None,
                role: Some("ceo".into()),
                department: None,
                hourly_budget_usd_micros: None,
                max_concurrent_runs: None,
                stations: None,
                aliases: vec![],
            }],
            boss_core::publish::PublishMode::Take,
            &stamp,
        )
        .await
        .unwrap();
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
    let (app, jobs) = app_with_workflow_and_agents(workflow, Some(agents));
    let file = async |title: &str, priority, tags: &[&str], assignee: Option<&str>| {
        let mut job = Job::new(
            "car-kind",
            Subject::new("custom", title),
            title,
            "emp-ceo",
            priority,
            stamp.timestamp.date_naive(),
        );
        job.status = JobStatus::Open;
        job.tags = tags.iter().map(|tag| tag.to_string()).collect();
        let mut step = Step::new(job.id, "task", title, 0);
        step.status = StepStatus::Ready;
        step.spec_slug = Some("review".into());
        step.assignee_id = assignee.map(str::to_owned);
        step.metadata = serde_json::json!({
            "agent_profile": "builder", "agent_model": MODEL,
            "agent_budget_usd": 5.0, "agent_effort": "high",
        });
        jobs.create_job(&job).await.unwrap();
        jobs.add_step(&step).await.unwrap();
        step
    };
    let pull = async |station: &str| {
        let request_id = uuid::Uuid::new_v4();
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/api/stations/{station}/claim-next"))
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header(ROBOT, "ceo"))
                    .body(Body::from(
                        serde_json::json!({"request_id": request_id}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let said = String::from_utf8_lossy(&body).into_owned();
        (
            request_id,
            status,
            serde_json::from_str(&said).unwrap_or(serde_json::Value::String(said)),
        )
    };

    // Urgent work alone withholds nothing: `gates` is a true empty queue.
    let mut urgent = file("Urgent elsewhere", Priority::Urgent, &[], Some(ROBOT)).await;
    let (_, status, body) = pull("gates").await;
    assert_eq!(status, StatusCode::NO_CONTENT, "control: {body}");

    let standard = file("At the gates", Priority::Standard, &["station:gates"], None).await;
    // Addressed to a station that does not exist: no pull can offer it.
    urgent.metadata["at"] = serde_json::json!("00000000-0000-4000-8000-00000000dead");
    jobs.update_step(&urgent).await.unwrap();
    for station in ["gates", "engineering"] {
        let (request_id, status, body) = pull(station).await;
        assert_eq!(status, StatusCode::CONFLICT, "{station}: {body}");
        assert_eq!(body["refused"], "urgent-first", "{station}: {body}");
        assert_eq!(body["request_id"], serde_json::json!(request_id));
        assert_eq!(body["station"], station);
        assert_eq!(body["withheld"], 1);
        assert_eq!(body["job_id"], serde_json::json!(urgent.job_id));
        assert_eq!(body["step_id"], serde_json::json!(urgent.id));
        let detail = body["detail"].as_str().unwrap_or_default();
        assert!(
            detail.contains("not an empty station")
                && detail.contains(&format!("boss dispatch {} --step review", urgent.job_id)),
            "the refusal names the urgent step and the command that starts it: {detail}"
        );
        assert!(
            jobs.station_claim_receipt(request_id)
                .await
                .unwrap()
                .is_none(),
            "a withheld pull records no selection"
        );
        for step in [&standard, &urgent] {
            let now = jobs.get_step(&step.id).await.unwrap().unwrap();
            assert_eq!(now.status, StepStatus::Ready, "nothing is claimed");
        }
    }

    // Addressed where a station stands, it is offered at the root.
    urgent.metadata.as_object_mut().unwrap().remove("at");
    jobs.update_step(&urgent).await.unwrap();
    let (_, status, body) = pull("gates").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (_, status, receipt) = pull("engineering").await;
    assert_eq!(status, StatusCode::CREATED, "{receipt}");
    assert_eq!(receipt["selected"]["step_id"], serde_json::json!(urgent.id));
    let (_, status, receipt) = pull("gates").await;
    assert_eq!(status, StatusCode::CREATED, "{receipt}");
    assert_eq!(
        receipt["selected"]["step_id"],
        serde_json::json!(standard.id),
        "with the urgent step taken, the station offers its own work"
    );
}

/// AN ORDINARY PULL LEAVES A WAITING RECOVERY WINDOW WHERE IT IS (design
/// 11c82c25, backlog 85940e9c). An urgent alarm the machine holds open for
/// its relapse window heads the queue, and a pull that took its READY step
/// made it ACTIVE, which the machine reads as work taking the item: the
/// hold ended and a triage closed it inside its window. The pull now takes
/// the work behind it, an empty station answers 204 rather than a refusal,
/// and the same packet is pulled once its recorded window has elapsed.
#[tokio::test]
async fn station_claim_next_passes_over_a_waiting_recovery_window_and_takes_an_elapsed_one() {
    let (app, jobs) = app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())));
    let held = post_car(&app, "held-urgent", "critical", "2026-10-04", false).await;
    let behind = post_car(&app, "older-standard", "standard", "2026-10-01", false).await;
    let held_id = boss_core::job::JobId::from_uuid(held.parse().unwrap());
    let mut job = jobs.get_job(&held_id).await.unwrap().unwrap();
    let recovered = chrono::Utc::now() - chrono::Duration::hours(1);
    job.metadata["recovered_at"] = serde_json::json!(recovered.to_rfc3339());
    job.metadata["held_days"] = serde_json::json!(7);
    jobs.update_job(&job).await.unwrap();
    let first = uuid::Uuid::new_v4();
    assert_eq!(
        claim_next_status(&app, "test-dock", first).await,
        StatusCode::CREATED
    );
    let receipt = jobs.station_claim_receipt(first).await.unwrap().unwrap();
    assert_eq!(receipt["selected"]["job_id"], behind);
    let step = jobs.list_steps(&held_id).await.unwrap().remove(0);
    assert_eq!(step.status, boss_core::job::StepStatus::Ready);
    assert_eq!(step.assignee_id, None);
    assert_eq!(
        claim_next_status(&app, "test-dock", uuid::Uuid::new_v4()).await,
        StatusCode::NO_CONTENT,
        "a station holding only a waiting window is empty, not refused"
    );
    let step = jobs.list_steps(&held_id).await.unwrap().remove(0);
    assert_eq!(step.status, boss_core::job::StepStatus::Ready);
    let mut job = jobs.get_job(&held_id).await.unwrap().unwrap();
    job.metadata["recovered_at"] =
        serde_json::json!((recovered - chrono::Duration::days(7)).to_rfc3339());
    jobs.update_job(&job).await.unwrap();
    assert_eq!(
        claim_next_status(&app, "test-dock", uuid::Uuid::new_v4()).await,
        StatusCode::CREATED,
        "an elapsed window competes again"
    );
    let step = jobs.list_steps(&held_id).await.unwrap().remove(0);
    assert_eq!(step.status, boss_core::job::StepStatus::Active);
}

/// A ROUTED STEP INSIDE THE WINDOW IS WORK TO HAND OUT (review 42570324
/// B1, car b44c0e94). A person triaged the held alarm to `build` inside
/// its window, which the completion fence admits, so its routed step is
/// READY. Passed over, it sat unpulled for up to seven days and the
/// machine then withdrew it as `stale` at the deadline. The pull takes it
/// ahead of the work behind it, as it would any urgent packet's.
#[tokio::test]
async fn station_claim_next_takes_a_step_routed_inside_a_waiting_recovery_window() {
    let (app, jobs) = app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())));
    let held = post_car(&app, "routed-urgent", "critical", "2026-10-04", false).await;
    post_car(&app, "older-standard", "standard", "2026-10-01", false).await;
    let held_id = boss_core::job::JobId::from_uuid(held.parse().unwrap());
    let mut job = jobs.get_job(&held_id).await.unwrap().unwrap();
    job.metadata["recovered_at"] =
        serde_json::json!((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
    job.metadata["held_days"] = serde_json::json!(7);
    jobs.update_job(&job).await.unwrap();
    let mut triage = boss_core::job::Step::new(held_id, "task", "Triage", 1);
    triage.spec_slug = Some("triage".into());
    triage.status = boss_core::job::StepStatus::Completed;
    triage.metadata = serde_json::json!({"disposition": "build"});
    jobs.add_step(&triage).await.unwrap();
    let request = uuid::Uuid::new_v4();
    assert_eq!(
        claim_next_status(&app, "test-dock", request).await,
        StatusCode::CREATED
    );
    let receipt = jobs.station_claim_receipt(request).await.unwrap().unwrap();
    assert_eq!(
        receipt["selected"]["job_id"], held,
        "the routed urgent packet heads the pull, the window notwithstanding"
    );
    let routed = jobs
        .list_steps(&held_id)
        .await
        .unwrap()
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some("review"))
        .unwrap();
    assert_eq!(routed.status, boss_core::job::StepStatus::Active);
}

#[tokio::test]
async fn station_claim_next_uses_the_same_derived_station_as_the_claim_door() {
    let mut workflow = car_kind();
    workflow.steps[0].authority_role = Some("head-brewer".into());
    let (app, jobs) = app_with_workflow_and_agents(
        workflow,
        Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())),
    );
    let id = post_car(&app, "derived-claim", "standard", "2026-10-04", false).await;
    let response = app
        .oneshot(
            Request::post("/api/stations/q.head-brewer.task/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-brewer", "head-brewer"))
                .body(Body::from(
                    r#"{"request_id":"a1d3b6c8-0456-4789-8123-000000000002"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(id.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(steps[0].assignee_id.as_deref(), Some("emp-brewer"));
}

#[tokio::test]
async fn derived_station_selection_refuses_two_eligible_steps_without_claiming_either() {
    let mut workflow = car_kind();
    workflow.steps[0].authority_role = Some("head-brewer".into());
    let mut second = workflow.steps[0].clone();
    second.title = "second".into();
    workflow.steps.push(second);
    let (app, jobs) = app_with_workflow(workflow);
    let id = post_car(&app, "ambiguous", "standard", "2026-10-04", false).await;
    let response = app
        .oneshot(
            Request::post("/api/stations/q.head-brewer.task/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-brewer", "head-brewer"))
                .body(Body::from(
                    r#"{"request_id":"a1d3b6c8-0456-4789-8123-000000000003"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(id.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        steps
            .iter()
            .all(|step| step.status == boss_core::job::StepStatus::Ready
                && step.assignee_id.is_none())
    );
}

#[tokio::test]
async fn station_selection_preserves_policy_and_station_capability_refusals() {
    let (app, jobs) = app();
    let id = post_car(&app, "refuse-owned-claim", "standard", "2026-10-04", false).await;
    for (station, actor, role, request_id) in [
        (
            "test-dock",
            "emp-guest",
            "guest",
            "a1d3b6c8-0456-4789-8123-000000000004",
        ),
        (
            "brewer-gate",
            "emp-ceo",
            "ceo",
            "a1d3b6c8-0456-4789-8123-000000000005",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::post(format!("/api/stations/{station}/claim-next"))
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header(actor, role))
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({"request_id":request_id})).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(
            jobs.station_claim_receipt(uuid::Uuid::parse_str(request_id).unwrap())
                .await
                .unwrap()
                .is_none()
        );
    }
    let steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(id.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(steps[0].status, boss_core::job::StepStatus::Ready);
    assert!(steps[0].assignee_id.is_none());
}

#[tokio::test]
async fn an_empty_station_or_an_active_only_station_returns_no_owned_receipt() {
    let (app, jobs) = app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())));
    for (request_id, expected) in [
        (
            "a1d3b6c8-0456-4789-8123-000000000006",
            StatusCode::NO_CONTENT,
        ),
        ("a1d3b6c8-0456-4789-8123-000000000007", StatusCode::CREATED),
        (
            "a1d3b6c8-0456-4789-8123-000000000008",
            StatusCode::NO_CONTENT,
        ),
    ] {
        if expected == StatusCode::CREATED {
            post_car(&app, "one-ready-packet", "standard", "2026-10-04", false).await;
        }
        let response = app
            .clone()
            .oneshot(
                Request::post("/api/stations/test-dock/claim-next")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header("emp-ceo", "ceo"))
                    .body(Body::from(
                        serde_json::to_vec(&serde_json::json!({"request_id":request_id})).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(
            jobs.station_claim_receipt(uuid::Uuid::parse_str(request_id).unwrap())
                .await
                .unwrap()
                .is_some(),
            expected == StatusCode::CREATED
        );
    }
}

/// The actual registry writer lands a revocation after the read copied its
/// prior row. This wrapper controls only the interleaving; both states and
/// the update event are produced by the real in-memory registry adapter.
struct RevokeAfterAgentRead {
    inner: boss_jobs::agents::InMemoryAgents,
    replacement: boss_jobs::agents::AgentInput,
    revoked: std::sync::atomic::AtomicBool,
    fail_after_consume: bool,
}

#[async_trait::async_trait]
impl boss_jobs::agents::AgentsRegistry for RevokeAfterAgentRead {
    fn lock_selection_rows(
        &self,
    ) -> Result<
        Box<dyn boss_jobs::agents::port::AgentSelectionRows + '_>,
        boss_jobs::agents::AgentsError,
    > {
        if self.fail_after_consume {
            Err(boss_jobs::agents::AgentsError::Storage(
                "owner could not complete its fence".into(),
            ))
        } else {
            self.inner.lock_selection_rows()
        }
    }
    async fn resolve_login(
        &self,
        login: &str,
    ) -> Result<Option<String>, boss_jobs::agents::AgentsError> {
        self.inner.resolve_login(login).await
    }
    async fn list(
        &self,
    ) -> Result<Vec<boss_jobs::agents::AgentRow>, boss_jobs::agents::AgentsError> {
        let copied = self.inner.list().await?;
        if !self.revoked.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let stamp = boss_core::publisher::EventStamp::new(
                "test",
                boss_core::actor::ActorId::automation("registry-writer"),
            );
            self.inner
                .publish(
                    std::slice::from_ref(&self.replacement),
                    boss_core::publish::PublishMode::Take,
                    &stamp,
                )
                .await?;
        }
        Ok(copied)
    }
    async fn publish(
        &self,
        rows: &[boss_jobs::agents::AgentInput],
        mode: boss_core::publish::PublishMode,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<boss_jobs::agents::AgentsBatchOutcome, boss_jobs::agents::AgentsError> {
        self.inner.publish(rows, mode, stamp).await
    }
    async fn list_automations(
        &self,
    ) -> Result<Vec<boss_jobs::agents::AutomationActor>, boss_jobs::agents::AgentsError> {
        self.inner.list_automations().await
    }
    async fn declare_automations(
        &self,
        rows: &[boss_jobs::agents::AutomationActor],
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<boss_jobs::agents::AutomationsSeedOutcome, boss_jobs::agents::AgentsError> {
        self.inner.declare_automations(rows, stamp).await
    }
}

#[tokio::test]
async fn an_actor_role_revoked_after_preflight_cannot_leave_a_selection_claim_or_receipt() {
    use boss_jobs::agents::AgentsRegistry;
    let registry = boss_jobs::agents::InMemoryAgents::new().with_rate_card(["gpt-6.1-sol"]);
    let original = boss_jobs::agents::AgentInput {
        factory_rotation: Some(true),
        id: "agent-selector".into(),
        display_name: "Selector".into(),
        default_model: "gpt-6.1-sol".into(),
        model_class: None,
        role: Some("head-brewer".into()),
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        stations: None,
        aliases: vec![],
    };
    let stamp = boss_core::publisher::EventStamp::new(
        "test",
        boss_core::actor::ActorId::automation("registry-writer"),
    );
    registry
        .publish(
            std::slice::from_ref(&original),
            boss_core::publish::PublishMode::Take,
            &stamp,
        )
        .await
        .unwrap();
    let mut replacement = original;
    replacement.role = None;
    let registry = Arc::new(RevokeAfterAgentRead {
        inner: registry,
        replacement,
        revoked: std::sync::atomic::AtomicBool::new(false),
        fail_after_consume: false,
    });
    let (app, jobs) = app_with_agents(Some(registry.clone()));
    let job_id = post_car(&app, "revoked-selector", "standard", "2026-10-04", false).await;
    let step_id = first_step_id(&app, &job_id).await;
    let step_id: boss_core::job::StepId =
        serde_json::from_value(serde_json::json!(step_id)).unwrap();
    let before = jobs.get_step(&step_id).await.unwrap().unwrap();
    let request_id = uuid::Uuid::new_v4();
    let response = app
        .oneshot(
            Request::post("/api/stations/brewer-gate/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("agent-selector", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        registry.inner.list().await.unwrap()[0].role,
        None,
        "the actual writer must have removed the role before the claim verdict"
    );
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "revoked capability must be rechecked under the commit fence: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(jobs.get_step(&step_id).await.unwrap().unwrap(), before);
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn unchanged_actor_owner_conserves_its_observation_and_original_replay() {
    use boss_jobs::agents::AgentsRegistry;
    let registry =
        Arc::new(boss_jobs::agents::InMemoryAgents::new().with_rate_card(["gpt-6.1-sol"]));
    let declared = boss_jobs::agents::AgentInput {
        factory_rotation: Some(true),
        id: "agent-selector".into(),
        display_name: "Selector".into(),
        default_model: "gpt-6.1-sol".into(),
        model_class: None,
        role: Some("head-brewer".into()),
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        stations: None,
        aliases: vec!["selector-login".into()],
    };
    let stamp = boss_core::publisher::EventStamp::new(
        "test",
        boss_core::actor::ActorId::automation("registry-writer"),
    );
    registry
        .publish(&[declared], boss_core::publish::PublishMode::Take, &stamp)
        .await
        .unwrap();
    let actual_row = registry.list().await.unwrap().remove(0);
    let (app, jobs) = app_with_agents(Some(registry));
    post_car(&app, "unchanged-selector", "standard", "2026-10-04", false).await;
    let request_id = uuid::Uuid::new_v4();
    let request = || {
        Request::post("/api/stations/brewer-gate/claim-next")
            .header("content-type", "application/json")
            .header("x-boss-user", user_header("agent-selector", "ceo"))
            .body(Body::from(
                serde_json::json!({"request_id": request_id}).to_string(),
            ))
            .unwrap()
    };
    let first = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(first.status(), StatusCode::CREATED);
    let first = first.into_body().collect().await.unwrap().to_bytes();
    let parsed: serde_json::Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(
        parsed["validated"]["actor_observation"]["row"],
        serde_json::json!(actual_row)
    );
    assert_eq!(
        parsed["validated"]["actor_observation"]["requested_user"]["id"],
        "agent-selector"
    );
    let prepared = &parsed["owner_consumption"]["policy"]["prepared_inputs"];
    assert_eq!(prepared["user"]["id"], "agent-selector");
    assert_eq!(
        prepared["rules"],
        parsed["owner_consumption"]["policy"]["rules"]
    );
    assert_eq!(
        prepared["overrides"],
        parsed["owner_consumption"]["policy"]["overrides"]
    );
    assert_eq!(prepared["request_id"], parsed["request_id"]);
    assert!(prepared["observed_at"].as_str().is_some());
    assert_eq!(
        prepared["source_binding"],
        "same native PolicyClient owner instance; actual writer guard"
    );
    assert_eq!(
        parsed["owner_consumption"]["actor"]["row"],
        serde_json::json!(actual_row)
    );
    assert_eq!(
        parsed["owner_consumption"]["policy"]["user"]["id"],
        "agent-selector"
    );
    assert_eq!(
        parsed["owner_consumption"]["policy"]["prepared_update"],
        serde_json::json!(boss_policy_client::Decision::Allow { scope: Scope::All })
    );
    assert_eq!(
        parsed["owner_consumption"]["policy"]["prepared_read_scope"],
        serde_json::json!(boss_jobs::port::JobScope::All)
    );
    assert!(
        parsed["owner_consumption"]["policy"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["resource"] == "step" && rule["action"] == "update")
    );
    assert_eq!(
        parsed["owner_consumption"]["policy"]["overrides"],
        serde_json::json!([])
    );
    assert!(
        parsed["owner_consumption"]["policy"]["linearized_at"]
            .as_str()
            .is_some()
    );
    assert_eq!(
        parsed["owner_consumption"]["definitions"]["workflows"],
        serde_json::json!(
            parsed["validated"]["workflows"]
                .as_object()
                .unwrap()
                .values()
                .cloned()
                .collect::<Vec<_>>()
        )
    );
    // No run population since backlog 3e927996: a robot is bounded by its
    // robots:<model> pool alone, and the receipt counts nothing else.
    assert!(parsed["owner_consumption"].get("run_population").is_none());
    let copied = boss_jobs::station_claim::SelectionReceipt::from_json(
        String::from_utf8(first.to_vec()).unwrap(),
    )
    .unwrap();
    assert_eq!(copied.json().as_bytes(), first.as_ref());
    let mut changed = parsed.clone();
    changed["owner_consumption"]["actor"]["row"]["default_model"] =
        serde_json::json!("changed-after-consumption");
    assert!(
        boss_jobs::station_claim::SelectionReceipt::from_json(changed.to_string()).is_err(),
        "copied owner inputs cannot be changed under the conserved digest"
    );
    let mut missing = parsed.clone();
    missing.as_object_mut().unwrap().remove("owner_consumption");
    assert!(
        boss_jobs::station_claim::SelectionReceipt::from_json(missing.to_string()).is_err(),
        "missing owner artifact cannot keep its digest"
    );
    let before = serde_json::to_value(jobs.recorded_events()).unwrap();
    let replay = app.oneshot(request()).await.unwrap();
    assert_eq!(replay.status(), StatusCode::CREATED);
    assert_eq!(
        replay.into_body().collect().await.unwrap().to_bytes(),
        first
    );
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before
    );
}

#[tokio::test]
async fn fresh_selection_without_an_actor_owner_refuses_without_writing() {
    let (app, jobs) = app_with_agents(None);
    let job_id = post_car(&app, "unowned-selector", "standard", "2026-10-04", false).await;
    let step_id = first_step_id(&app, &job_id).await;
    let step_id: boss_core::job::StepId =
        serde_json::from_value(serde_json::json!(step_id)).unwrap();
    let before = jobs.get_step(&step_id).await.unwrap().unwrap();
    let before_events = serde_json::to_value(jobs.recorded_events()).unwrap();
    let request_id = uuid::Uuid::new_v4();
    let response = app
        .oneshot(
            Request::post("/api/stations/test-dock/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "no native actor owner can fence this fresh selection: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(jobs.get_step(&step_id).await.unwrap().unwrap(), before);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before_events
    );
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

/// One `claim-next` for `request_id` at `station`, as emp-ceo.
async fn claim_next_status(
    app: &axum::Router,
    station: &str,
    request_id: uuid::Uuid,
) -> StatusCode {
    app.clone()
        .oneshot(
            Request::post(format!("/api/stations/{station}/claim-next"))
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

/// The receipt door's answer for `request_id`, read as `user`.
async fn receipt_door(
    app: &axum::Router,
    request_id: uuid::Uuid,
    user: &str,
) -> (StatusCode, String) {
    let response = app
        .clone()
        .oneshot(
            Request::get(format!("/api/stations/claims/{request_id}"))
                .header("x-boss-user", user_header(user, "ceo"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// THE RECEIPT DOOR ANSWERS A REFUSED REQUEST (backlog 614c2bb7). The CLI
/// journals each pull's request id and replays it until the server
/// answers for it, because a claim whose answer was lost may have
/// committed; a refusal alone cannot end it, since the native read can
/// expire before it reaches the store. The door reads the store for the
/// id, and its 404 names the id, so it cannot be mistaken for the bare
/// 404 of a server without the route — the only answer that ends a
/// journaled request (request ca07ee84 was replayed for two days).
#[tokio::test]
async fn the_receipt_door_says_a_refused_request_holds_no_receipt() {
    let (app, jobs) = app_with_agents(None);
    post_car(&app, "refused-selector", "standard", "2026-10-04", false).await;
    let request_id = uuid::Uuid::new_v4();
    assert_eq!(
        claim_next_status(&app, "test-dock", request_id).await,
        StatusCode::CONFLICT
    );
    let (status, body) = receipt_door(&app, request_id, "emp-ceo").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["request_id"], request_id.to_string());
    assert!(body["receipt"].is_null());
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

/// A malformed id is answered after policy is asked: 400 naming it for a
/// reader, 403 for a caller who may read no packets — the intern, whom
/// this fixture's policy grants no job read (gate-run 7f7bb6b5).
#[tokio::test]
async fn the_receipt_door_asks_policy_before_it_parses_the_id() {
    let (app, _) = app_with_agents(None);
    let (status, body) = get_text(&app, "/api/stations/claims/not-a-request").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("not-a-request"), "{body}");
    let (status, body) = get_json(
        &app,
        "/api/stations/claims/not-a-request",
        "emp-x",
        "intern",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a caller who may read nothing is refused before the id is read: {body}"
    );
}

/// The control: a request that DID commit is answered 200 with its stored
/// original, byte for byte as claim-next returned it, and only to its own
/// actor — another caller learns nothing that ends its journal.
#[tokio::test]
async fn the_receipt_door_returns_a_committed_original_to_its_own_actor_only() {
    let (app, jobs) = app_with_agents(Some(Arc::new(boss_jobs::agents::InMemoryAgents::new())));
    post_car(&app, "held-selector", "standard", "2026-10-04", false).await;
    let request_id = uuid::Uuid::new_v4();
    assert_eq!(
        claim_next_status(&app, "test-dock", request_id).await,
        StatusCode::CREATED
    );
    let stored = jobs
        .station_claim_receipt(request_id)
        .await
        .unwrap()
        .expect("the claim stored its receipt");
    let (status, body) = receipt_door(&app, request_id, "emp-ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        stored.json(),
        "the original is copied, not reserialized"
    );
    let (status, body) = receipt_door(&app, request_id, "emp-other").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "another actor is refused, never told 404: {body}"
    );
}

/// AN EMPTY ORIGINAL IS SERVED TO ITS OWN ACTOR (design ecc45bb1 Q1, item
/// 2ae53ee2). The station will record a pull that found no ready step as
/// an Empty receipt naming no packet, and the pool runner settles the
/// pull only on that receipt. Readers ship before the writer, so the
/// receipt is planted here: the door answered it 500, "lacks its packet
/// identity". It names no packet to judge scope by, so it goes to the
/// actor that made the request and to nobody else.
#[tokio::test]
async fn the_receipt_door_returns_an_empty_original_to_its_own_actor_only() {
    let (app, jobs) = app_with_agents(None);
    let request_id = uuid::Uuid::new_v4();
    let empty = boss_jobs::station_claim::SelectionReceipt::from_json(
        serde_json::json!({
            "version": 2,
            "event_id": uuid::Uuid::new_v4(),
            "request_id": request_id,
            "actor": "emp-ceo",
            "station": {"name": "build"},
            "outcome": "empty",
            "check_at": "2026-12-14T02:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    jobs.plant_station_receipt(request_id, empty.clone());
    let (status, body) = receipt_door(&app, request_id, "emp-ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        empty.json(),
        "the original is copied, not reserialized"
    );
    let (status, body) = receipt_door(&app, request_id, "emp-other").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The control: a receipt naming no packet that is not an Empty pull
    // is still a broken original, never served.
    let broken_id = uuid::Uuid::new_v4();
    let mut broken = empty.value().clone();
    broken["request_id"] = serde_json::json!(broken_id);
    broken["outcome"] = serde_json::json!("resource-refused");
    jobs.plant_station_receipt(
        broken_id,
        boss_jobs::station_claim::SelectionReceipt::from_value(broken).unwrap(),
    );
    let (status, body) = receipt_door(&app, broken_id, "emp-ceo").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.contains("lacks its packet identity"), "{body}");
}

/// A REPLAYED EMPTY PULL ANSWERS AS THE PULL DID (design ecc45bb1 Q1, item
/// 2ae53ee2). The station will store an Empty original under a pull's
/// request while that pull answers 204, and the CLI replays a request
/// whose answer it lost. The replay read the original's packet and
/// answered 500, "lacks its packet identity", so a lost 204 would pin the
/// request for good. It answers 204 again, the receipt door serves the
/// original, and the replay identity rule still refuses another actor or
/// station. Readers ship before the writer, so the original is planted.
#[tokio::test]
async fn a_replayed_empty_pull_answers_204_as_the_pull_did() {
    let (app, jobs) = app_with_agents(None);
    let empty = |request_id: uuid::Uuid, actor: &str| {
        boss_jobs::station_claim::SelectionReceipt::from_json(
            serde_json::json!({
                "version": 2,
                "event_id": uuid::Uuid::new_v4(),
                "request_id": request_id,
                "actor": actor,
                "station": {"name": "build"},
                "outcome": "empty",
                "check_at": "2026-12-14T02:00:00Z",
            })
            .to_string(),
        )
        .unwrap()
    };
    let own = uuid::Uuid::new_v4();
    jobs.plant_station_receipt(own, empty(own, "emp-ceo"));
    assert_eq!(
        claim_next_status(&app, "build", own).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        claim_next_status(&app, "build", own).await,
        StatusCode::NO_CONTENT,
        "every replay answers the same"
    );
    assert_eq!(
        claim_next_status(&app, "review", own).await,
        StatusCode::CONFLICT,
        "the request at another station is a reused identity"
    );
    let foreign = uuid::Uuid::new_v4();
    jobs.plant_station_receipt(foreign, empty(foreign, "emp-other"));
    assert_eq!(
        claim_next_status(&app, "build", foreign).await,
        StatusCode::CONFLICT,
        "another actor's request is a reused identity"
    );
}

/// Both the copied allow and its revocation come from the real policy
/// repository/evaluator; this wrapper controls only their interleaving.
struct RevokeAfterPolicyRead {
    repo: Arc<boss_policy_client::InMemoryPolicy>,
    engine: boss_policy_client::PolicyEngine<boss_policy_client::InMemoryPolicy>,
    revoke_rule: String,
    revoked: std::sync::atomic::AtomicBool,
}

#[tokio::test]
async fn an_agent_owner_failure_cannot_escape_as_a_durable_selection_effect() {
    let registry = Arc::new(RevokeAfterAgentRead {
        inner: boss_jobs::agents::InMemoryAgents::new(),
        replacement: boss_jobs::agents::AgentInput {
            factory_rotation: Some(true),
            id: "agent-unused".into(),
            display_name: "Unused".into(),
            default_model: "gpt-6.1-sol".into(),
            model_class: None,
            role: None,
            department: None,
            hourly_budget_usd_micros: None,
            max_concurrent_runs: None,
            stations: None,
            aliases: vec![],
        },
        revoked: std::sync::atomic::AtomicBool::new(true),
        fail_after_consume: true,
    });
    let (app, jobs) = app_with_agents(Some(registry));
    let job_id = post_car(
        &app,
        "failed-owner-selector",
        "standard",
        "2026-10-04",
        false,
    )
    .await;
    let step_id = first_step_id(&app, &job_id).await;
    let step_id: boss_core::job::StepId =
        serde_json::from_value(serde_json::json!(step_id)).unwrap();
    let before = jobs.get_step(&step_id).await.unwrap().unwrap();
    let before_events = serde_json::to_value(jobs.recorded_events()).unwrap();
    let request_id = uuid::Uuid::new_v4();
    let response = app
        .oneshot(
            Request::post("/api/stations/test-dock/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        jobs.get_step(&step_id).await.unwrap().unwrap(),
        before,
        "an owner error must precede every durable effect"
    );
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before_events
    );
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[async_trait::async_trait]
impl PolicyClient for RevokeAfterPolicyRead {
    fn lock_selection_rows(
        &self,
    ) -> Result<
        Box<dyn boss_policy_client::port::PolicySelectionRows + '_>,
        boss_policy_client::port::PolicyError,
    > {
        use boss_policy_client::PolicyRepository;
        self.repo.lock_selection_rows()
    }

    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<boss_policy_client::Decision, boss_policy_client::PolicyClientError> {
        use boss_policy_client::PolicyRepository;
        let copied = self
            .engine
            .check(user, action, resource.clone())
            .await
            .map_err(|e| boss_policy_client::PolicyClientError::Transport(e.to_string()))?;
        if action == Action::Update
            && resource == Resource::step()
            && !self.revoked.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            self.repo
                .deactivate_rule(&self.revoke_rule, "native-policy-writer")
                .await
                .map_err(|e| boss_policy_client::PolicyClientError::Transport(e.to_string()))?;
        }
        Ok(copied)
    }
    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<boss_policy_client::Predicate, boss_policy_client::PolicyClientError> {
        self.engine
            .scope_predicate(user, resource)
            .await
            .map_err(|e| boss_policy_client::PolicyClientError::Transport(e.to_string()))
    }
}

#[tokio::test]
async fn an_update_grant_revoked_after_preflight_cannot_leave_a_selection_claim_or_receipt() {
    use boss_policy_client::PolicyRepository;
    let update =
        boss_policy_client::PolicyRule::new("ceo", Resource::step(), Action::Update, Scope::All);
    let repo = Arc::new(boss_policy_client::InMemoryPolicy::with_rules([
        boss_policy_client::PolicyRule::new("ceo", Resource::job(), Action::Create, Scope::All),
        boss_policy_client::PolicyRule::new("ceo", Resource::job(), Action::Read, Scope::All),
        update.clone(),
    ]));
    let policy = Arc::new(RevokeAfterPolicyRead {
        engine: boss_policy_client::PolicyEngine::new(repo.clone()),
        repo: repo.clone(),
        revoke_rule: update.id.clone(),
        revoked: std::sync::atomic::AtomicBool::new(false),
    });
    let agents = Arc::new(boss_jobs::agents::InMemoryAgents::new());
    let (app, jobs) = app_with_policy_and_agents(car_kind(), Some(agents), Some(policy));
    let job_id = post_car(
        &app,
        "revoked-policy-selector",
        "standard",
        "2026-10-04",
        false,
    )
    .await;
    let step_id = first_step_id(&app, &job_id).await;
    let step_id: boss_core::job::StepId =
        serde_json::from_value(serde_json::json!(step_id)).unwrap();
    let before = jobs.get_step(&step_id).await.unwrap().unwrap();
    let before_events = serde_json::to_value(jobs.recorded_events()).unwrap();
    let request_id = uuid::Uuid::new_v4();
    let response = app
        .oneshot(
            Request::post("/api/stations/test-dock/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!repo.rule_for(&update.id).await.unwrap().unwrap().active);
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the native writer revoked the actual grant before commit: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(jobs.get_step(&step_id).await.unwrap().unwrap(), before);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before_events
    );
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_read_grant_revoked_after_selection_read_cannot_leave_a_selection_claim_or_receipt() {
    use boss_policy_client::PolicyRepository;
    let update =
        boss_policy_client::PolicyRule::new("ceo", Resource::step(), Action::Update, Scope::All);
    let read =
        boss_policy_client::PolicyRule::new("ceo", Resource::job(), Action::Read, Scope::All);
    let repo = Arc::new(boss_policy_client::InMemoryPolicy::with_rules([
        boss_policy_client::PolicyRule::new("ceo", Resource::job(), Action::Create, Scope::All),
        read.clone(),
        update.clone(),
    ]));
    let policy = Arc::new(RevokeAfterPolicyRead {
        engine: boss_policy_client::PolicyEngine::new(repo.clone()),
        repo: repo.clone(),
        revoke_rule: read.id.clone(),
        revoked: std::sync::atomic::AtomicBool::new(false),
    });
    let agents = Arc::new(boss_jobs::agents::InMemoryAgents::new());
    let (app, jobs) = app_with_policy_and_agents(car_kind(), Some(agents), Some(policy));
    let job_id = post_car(
        &app,
        "revoked-policy-selector",
        "standard",
        "2026-10-04",
        false,
    )
    .await;
    let step_id = first_step_id(&app, &job_id).await;
    let step_id: boss_core::job::StepId =
        serde_json::from_value(serde_json::json!(step_id)).unwrap();
    let before = jobs.get_step(&step_id).await.unwrap().unwrap();
    let before_events = serde_json::to_value(jobs.recorded_events()).unwrap();
    let request_id = uuid::Uuid::new_v4();
    let response = app
        .oneshot(
            Request::post("/api/stations/test-dock/claim-next")
                .header("content-type", "application/json")
                .header("x-boss-user", user_header("emp-ceo", "ceo"))
                .body(Body::from(
                    serde_json::json!({"request_id": request_id}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(!repo.rule_for(&read.id).await.unwrap().unwrap().active);
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the native writer revoked the actual grant before commit: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(jobs.get_step(&step_id).await.unwrap().unwrap(), before);
    assert_eq!(
        serde_json::to_value(jobs.recorded_events()).unwrap(),
        before_events
    );
    assert!(
        jobs.station_claim_receipt(request_id)
            .await
            .unwrap()
            .is_none()
    );
}

/// A pull's `declined` list (backlog 96d3dd84) narrows only the tree
/// selector, so a projected station refuses it rather than hand back the
/// packet the caller asked it to pass over; and the list is bounded,
/// because the receipt copies it. Either refusal claims nothing.
#[tokio::test]
async fn a_declined_list_is_refused_where_no_tree_selector_reads_it_and_past_its_bound() {
    let (app, jobs) = app();
    let car = post_car(&app, "declined-elsewhere", "standard", "2026-10-04", false).await;
    let ask = |declined: Vec<String>| {
        let app = app.clone();
        async move {
            let request_id = uuid::Uuid::new_v4();
            let response = app
                .oneshot(
                    Request::post("/api/stations/test-dock/claim-next")
                        .header("content-type", "application/json")
                        .header("x-boss-user", user_header("emp-ceo", "ceo"))
                        .body(Body::from(
                            serde_json::json!({"request_id": request_id, "declined": declined})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (status, body) = ask(vec![car.clone()]).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.contains("narrows only a tree station's pull"),
        "{body}"
    );
    let too_many = (0..=boss_jobs::station_claim::MAX_DECLINED)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect();
    let (status, body) = ask(too_many).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let steps = jobs
        .list_steps(&boss_core::job::JobId::from_uuid(car.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(steps[0].status, boss_core::job::StepStatus::Ready);
    // The request every caller sent before the field still selects.
    let (status, body) = ask(Vec::new()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}

/// THE PULL PASSES OVER WHAT ITS CALLER'S DOOR REFUSED, AND SAYS SO
/// (backlog 96d3dd84). Measured 2026-11-27: `boss dispatch --next` was
/// handed item 78576624 at least five times between 13:17Z and 14:35Z,
/// and each time the dispatch door refused it ALREADY A CAR (car
/// f2331744, held for review), handed the claim back, and pulled
/// nothing, so the seat could pull no work at all. At a tree station a
/// packet the request DECLINES does not compete, so the next eligible
/// one is claimed, and the receipt — the only record of why the pull
/// passed one over — names what it declined. A request declining
/// nothing selects the oldest as before and its receipt carries no
/// `declined` key. Pinned on the HTTP door rather than the selector's
/// private seam, whose signature held car b44c0e94 changes (review
/// 4e473be1 B1); this test also reads the hand-off from the request
/// into the selector and the receipt's copy of it (B2).
#[tokio::test]
async fn a_tree_pull_passes_over_a_declined_packet_and_records_it() {
    const ENGINEERING: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({ "owner": ENGINEERING });
    // The tree pull takes only a step an executor can be dispatched
    // onto, which is a step carrying an agent block.
    workflow.steps[0].agent = Some(boss_jobs::agent_spec::AgentSpec {
        profile: "builder".into(),
        model: "opus-5-5".into(),
        budget_usd: 5.0,
        effort: boss_jobs::agent_spec::Effort::High,
        executor_provenance: Default::default(),
    });
    let (app, jobs) = app_with_workflow(workflow);
    let older = post_car(&app, "carried-older", "standard", "2026-10-01", false).await;
    let newer = post_car(&app, "eligible-newer", "standard", "2026-10-04", false).await;
    let pull = |declined: Vec<String>| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::post("/api/stations/engineering/claim-next")
                        .header("content-type", "application/json")
                        .header("x-boss-user", user_header("emp-ceo", "ceo"))
                        .body(Body::from(
                            serde_json::json!({
                                "request_id": uuid::Uuid::new_v4(),
                                "declined": declined,
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_else(|_| {
                    serde_json::Value::String(String::from_utf8_lossy(&body).into_owned())
                }),
            )
        }
    };
    let step_of = |id: &str| {
        let jobs = jobs.clone();
        let id = boss_core::job::JobId::from_uuid(id.parse().unwrap());
        async move { jobs.list_steps(&id).await.unwrap().remove(0) }
    };

    let (status, receipt) = pull(vec![older.clone()]).await;
    assert_eq!(status, StatusCode::CREATED, "{receipt}");
    assert_eq!(
        receipt["selected"]["job_id"], newer,
        "the declined packet does not compete, so the next one heads the pull: {receipt}"
    );
    assert_eq!(
        receipt["declined"],
        serde_json::json!([older]),
        "the receipt names the packet the pull passed over: {receipt}"
    );
    assert_eq!(
        step_of(&older).await.status,
        boss_core::job::StepStatus::Ready,
        "a declined packet is left exactly as it was"
    );
    assert_eq!(
        step_of(&newer).await.assignee_id.as_deref(),
        Some("emp-ceo")
    );

    let (status, receipt) = pull(Vec::new()).await;
    assert_eq!(status, StatusCode::CREATED, "{receipt}");
    assert_eq!(
        receipt["selected"]["job_id"], older,
        "declining nothing selects the oldest, as every pull before the field: {receipt}"
    );
    assert!(
        receipt.get("declined").is_none(),
        "a receipt that declined nothing carries no declined key: {receipt}"
    );
}

/// An Empty original says what its pull declined (review 0f96725c F3), as
/// a claimed one does: a station whose only ready step was declined answers
/// 204 with that step still ready, and a receipt naming no declined packet
/// would say the station had none. A pull that declined nothing carries no
/// `declined` key.
#[tokio::test]
async fn an_empty_pull_records_what_it_declined() {
    const ENGINEERING: &str = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
    let mut workflow = car_kind();
    workflow.metadata = serde_json::json!({ "owner": ENGINEERING });
    workflow.steps[0].agent = Some(boss_jobs::agent_spec::AgentSpec {
        profile: "builder".into(),
        model: "opus-5-5".into(),
        budget_usd: 5.0,
        effort: boss_jobs::agent_spec::Effort::High,
        executor_provenance: Default::default(),
    });
    let (app, jobs) = app_with_workflow(workflow);
    let pull = |declined: Vec<String>| {
        let (app, jobs) = (app.clone(), jobs.clone());
        async move {
            let request_id = uuid::Uuid::new_v4();
            let response = app
                .oneshot(
                    Request::post("/api/stations/engineering/claim-next")
                        .header("content-type", "application/json")
                        .header("x-boss-user", user_header("emp-ceo", "ceo"))
                        .body(Body::from(
                            serde_json::json!({"request_id": request_id, "declined": declined})
                                .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            jobs.station_claim_receipt(request_id)
                .await
                .unwrap()
                .expect("the empty pull stored its original")
        }
    };
    let stored = pull(Vec::new()).await;
    assert!(stored.get("declined").is_none(), "{}", stored.json());

    let only = post_car(&app, "the-only-ready-one", "standard", "2026-10-01", false).await;
    let stored = pull(vec![only.clone()]).await;
    assert!(stored.is_empty_pull(), "{}", stored.json());
    assert_eq!(
        stored["declined"],
        serde_json::json!([only]),
        "{}",
        stored.json()
    );
    let id = boss_core::job::JobId::from_uuid(only.parse().unwrap());
    assert_eq!(
        jobs.list_steps(&id).await.unwrap().remove(0).status,
        boss_core::job::StepStatus::Ready,
        "the station still holds the step the pull declined"
    );
}

/// A returned repair at the head of the queue beside a fresh build, and
/// the two seats that may pull: `agent-reviewer` asked for the repair.
/// `note` is what the CHANGES return left on the repair's build step.
struct ReturnedRepair {
    app: axum::Router,
    jobs: Arc<InMemoryJobs>,
    repair: boss_core::job::Step,
    fresh: boss_core::job::Step,
}

impl ReturnedRepair {
    async fn standing(note: impl Fn(serde_json::Value) -> serde_json::Value) -> Self {
        use boss_core::job::{Priority, Step, StepStatus, Subject};
        use boss_jobs::agents::{AgentInput, AgentsRegistry, InMemoryAgents};

        const MODEL: &str = "gpt-6.1-sol";
        let agents = Arc::new(InMemoryAgents::new().with_rate_card([MODEL]));
        let stamp = boss_core::publisher::EventStamp::new(
            "test",
            boss_core::actor::ActorId::automation("registry-writer"),
        );
        let row = |id: &str, alias: &str| AgentInput {
            factory_rotation: Some(true),
            id: id.into(),
            display_name: id.into(),
            default_model: MODEL.into(),
            model_class: None,
            role: Some("ceo".into()),
            department: None,
            hourly_budget_usd_micros: None,
            max_concurrent_runs: None,
            stations: None,
            aliases: vec![alias.into()],
        };
        agents
            .publish(
                &[
                    row("agent-reviewer", "reviewer@example.test"),
                    row("agent-other", "other@example.test"),
                ],
                boss_core::publish::PublishMode::Take,
                &stamp,
            )
            .await
            .unwrap();
        let mut workflow = car_kind();
        workflow.kind = "backlog-item".into();
        workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
        workflow.steps[0].title = "build".into();
        let (app, jobs) = app_with_workflow_and_agents(workflow, Some(agents));
        let job = |kind: &str, title: &str, priority, status, metadata| {
            let mut job = Job::new(
                kind,
                Subject::new("custom", title),
                title,
                "emp-ceo",
                priority,
                stamp.timestamp.date_naive(),
            );
            job.status = status;
            job.metadata = metadata;
            job
        };
        let (open, closed) = (JobStatus::Open, JobStatus::Closed);
        let none = serde_json::json!({});
        // Urgent beside standard: a repair this seat may not take must not
        // hold it back from standard work either.
        let item = job(
            "backlog-item",
            "Returned",
            Priority::Urgent,
            open,
            none.clone(),
        );
        let other = job("backlog-item", "Fresh", Priority::Standard, open, none);
        let head = "1".repeat(40);
        let car = job(
            boss_jobs::regions::CAR_KIND,
            "Car",
            Priority::Standard,
            open,
            serde_json::json!({"partial_item": item.id.to_string(), "built_by": "agent-other"}),
        );
        let run = job(
            "agent-run",
            "Review",
            Priority::Standard,
            closed,
            serde_json::json!({
                "agent": "agent-reviewer", "packet": car.id.to_string(), "step": "review",
                "review": {"car": car.id.to_string(), "branch": "fix/x", "reviewed_sha": head,
                           "verdict": "changes", "findings": "F1", "at": "2026-12-24T00:00:00Z"},
            }),
        );
        for job in [&item, &other, &car, &run] {
            jobs.create_job(job).await.unwrap();
        }
        let mut review = Step::new(car.id, "task", "Open for review", 0);
        review.status = StepStatus::Active;
        review.spec_slug = Some("review".into());
        review.metadata = serde_json::json!({
            "hold": "waits", "hold_sha": head, "agent_run": run.id.to_string(),
        });
        jobs.add_step(&review).await.unwrap();
        let build = |job: &Job| {
            let mut step = Step::new(job.id, "task", "Build", 0);
            step.status = StepStatus::Ready;
            step.spec_slug = Some("build".into());
            step.metadata = serde_json::json!({
                "agent_profile": "builder", "agent_model": MODEL,
                "agent_budget_usd": 5.0, "agent_effort": "high",
            });
            step
        };
        let (mut repair, fresh) = (build(&item), build(&other));
        repair.metadata[boss_jobs::station_queue::RETURNED_FOR_CHANGES] = note(serde_json::json!({
            "review": run.id.to_string(), "car": car.id.to_string(), "head": head,
        }));
        for step in [&repair, &fresh] {
            jobs.add_step(step).await.unwrap();
        }
        Self {
            app,
            jobs,
            repair,
            fresh,
        }
    }

    async fn send(&self, who: &str, path: String, body: serde_json::Value) -> (StatusCode, String) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("content-type", "application/json")
                    .header("x-boss-user", user_header(who, "ceo"))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).to_string())
    }

    async fn pull(&self, who: &str) -> (StatusCode, String) {
        let request = serde_json::json!({"request_id": uuid::Uuid::new_v4()});
        self.send(who, "/api/stations/engineering/claim-next".into(), request)
            .await
    }

    /// The read a named dispatch makes, asked by the constant its caller
    /// asks it by: the router's literal and that constant are one path.
    async fn urgent_work(&self, who: &str, role: &str) -> (StatusCode, serde_json::Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::get(boss_jobs::urgent_first::STATION_CANDIDATES_PATH)
                    .header("x-boss-user", user_header(who, role))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&body)
            .unwrap_or_else(|_| String::from_utf8_lossy(&body).into_owned().into());
        (status, body)
    }

    async fn holder(&self, step: &boss_core::job::Step) -> Option<String> {
        let step = self.jobs.get_step(&step.id).await.unwrap().unwrap();
        step.assignee_id
    }
}

/// THE PULL PASSES OVER A REPAIR ITS DOOR REFUSES (review 96385ebe of car
/// 8d5b521c). The repair heads the queue and is named to nobody. Offered
/// it, its reviewer got the door's 403, which writes nothing, so the next
/// pull offered it again and the seat never reached the work behind it.
#[tokio::test]
async fn a_reviewers_pull_passes_over_the_repair_it_asked_for() {
    for reviewer in ["agent-reviewer", "reviewer@example.test"] {
        let line = ReturnedRepair::standing(|note| note).await;
        let (status, body) = line.pull(reviewer).await;
        assert_eq!(status, StatusCode::CREATED, "{reviewer}: {body}");
        assert!(line.holder(&line.fresh).await.is_some(), "{reviewer}");
        assert_eq!(line.holder(&line.repair).await, None, "{reviewer}");

        let (status, body) = line.pull("agent-other").await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert!(line.holder(&line.repair).await.is_some());
    }
}

/// THE NAMED DISPATCH'S READ OF UNNAMED URGENT WORK (backlog efe5454e).
/// It answers, naming its caller, the ready urgent steps nobody is named
/// on that this caller may take, and only those: none for the reviewer
/// the repair bars, for a caller no agents row names, or once the step is
/// taken. A caller with no grant to read is refused, never told "none".
#[tokio::test]
async fn the_urgent_station_work_read_answers_what_its_caller_may_take() {
    let line = ReturnedRepair::standing(|note| note).await;
    let steps = |body: &serde_json::Value| -> Vec<String> {
        body["data"]
            .as_array()
            .unwrap_or_else(|| panic!("a list: {body}"))
            .iter()
            .map(|row| row["step"]["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let repair = line.repair.id.to_string();
    for (who, offered) in [
        ("agent-other", vec![repair.clone()]),
        ("other@example.test", vec![repair]),
        ("agent-reviewer", vec![]),
        ("emp-ceo", vec![]),
    ] {
        let (status, body) = line.urgent_work(who, "ceo").await;
        assert_eq!(status, StatusCode::OK, "{who}: {body}");
        assert_eq!(body["actor"], who, "{body}");
        assert_eq!(steps(&body), offered, "{who}: {body}");
    }

    let (status, body) = line.urgent_work("agent-other", "no-such-role").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = line.pull("agent-other").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(line.holder(&line.repair).await.is_some());
    let (status, body) = line.urgent_work("agent-other", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(steps(&body).is_empty(), "taken work is not waiting: {body}");
}

/// THE RANKS WORK IS LENT, SERVED (backlog 95c4b516): the car that builds
/// part of an urgent item is urgent, and says for whom. A caller with no
/// grant to read is refused, never told that nothing is lent.
#[tokio::test]
async fn the_lent_ranks_are_served_to_a_reader() {
    let line = ReturnedRepair::standing(|note| note).await;
    let item = line.repair.job_id.to_string();
    let path = boss_jobs::lent_rank::LENT_RANKS_PATH;
    let (status, body) = get_json(&line.app, path, "agent-other", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lent = body["lent"].as_object().expect("an object");
    assert_eq!(lent.len(), 1, "{body}");
    let (car, loan) = lent.iter().next().unwrap();
    assert_ne!(car, &item);
    assert_eq!(loan["lent_by"], item, "{body}");

    let refused = line
        .app
        .clone()
        .oneshot(
            Request::get(path)
                .header("x-boss-user", user_header("agent-other", "no-such-role"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

/// The lender need not stand at the station: a queue ranks its members by
/// every open packet, and names the one that needs the work.
#[tokio::test]
async fn a_queue_ranks_a_member_by_the_packet_elsewhere_that_waits_on_it() {
    use boss_core::job::{Job, JobStatus, Priority, Subject};
    let (app, jobs) = app();
    let older = post_car(&app, "feat/older", "standard", "2026-07-01", false).await;
    let needed = post_car(&app, "feat/needed", "standard", "2026-08-01", false).await;
    let mut waiting = Job::new(
        "backlog-item",
        Subject::new("custom", "waiting"),
        "Waits",
        "emp-ceo",
        Priority::Urgent,
        chrono::NaiveDate::from_ymd_opt(2026, 8, 2).unwrap(),
    );
    waiting.status = JobStatus::Open;
    waiting.metadata = serde_json::json!({"waiting_on": needed});
    jobs.create_job(&waiting).await.unwrap();
    let (status, v) = get_json(&app, "/api/stations/test-dock/queue", "emp-ceo", "ceo").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let order: Vec<_> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| &j["id"])
        .collect();
    assert_eq!(order, [&needed, &older], "{v}");
    assert_eq!(v["lent"][&needed]["lent_by"], waiting.id.to_string(), "{v}");
    assert_eq!(v["lent"].as_object().unwrap().len(), 1, "{v}");
}

/// A return whose reviewer cannot be read is refused to EVERY seat, so a
/// pull that offered it would stop the station. The pull passes over it;
/// the claim door still says why.
#[tokio::test]
async fn a_pull_passes_over_a_repair_whose_reviewer_cannot_be_read() {
    let line = ReturnedRepair::standing(|mut note| {
        note["review"] = serde_json::json!(uuid::Uuid::new_v4());
        note
    })
    .await;
    let claim = format!(
        "/api/jobs/{}/steps/{}/claim",
        line.repair.job_id, line.repair.id
    );
    let (status, body) = line.send("agent-other", claim, serde_json::json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.contains("the return's review run was not found"),
        "{body}"
    );

    let (status, body) = line.pull("agent-other").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(line.holder(&line.fresh).await.is_some());
    assert_eq!(line.holder(&line.repair).await, None);
}

/// The bar is the standing CHANGES', not the note's: once the car is held
/// at another head, its repair is in, and the reviewer may take the build.
#[tokio::test]
async fn a_repaired_return_bars_nobody_from_the_pull() {
    let line = ReturnedRepair::standing(|mut note| {
        note["head"] = serde_json::json!("2".repeat(40));
        note
    })
    .await;
    let (status, body) = line.pull("agent-reviewer").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(line.holder(&line.repair).await.is_some());
}

/// A RE-REVIEW NAMED TO NOBODY IS OFFERED BY ELIGIBILITY (efe5454e). A
/// held car's review stands ready as the return of a repaired CHANGES
/// leaves it, its run edge still naming the first round's closed run. The
/// pull `boss dispatch --next` makes passes it over for the seat that
/// repaired the car, the latest editor, and hands it to either other seat,
/// the one that asked for the changes included.
#[tokio::test]
async fn an_unnamed_re_review_is_pulled_by_any_seat_but_the_cars_latest_editor() {
    use boss_core::job::{Priority, Step, StepStatus, Subject};
    use boss_jobs::agents::{AgentInput, AgentsRegistry, InMemoryAgents};

    const MODEL: &str = "gpt-6.1-sol";
    for eligible in ["agent-reviewer", "agent-other"] {
        let agents = Arc::new(InMemoryAgents::new().with_rate_card([MODEL]));
        let stamp = boss_core::publisher::EventStamp::new(
            "test",
            boss_core::actor::ActorId::automation("registry-writer"),
        );
        let rows = ["agent-repairer", "agent-reviewer", "agent-other"].map(|id| AgentInput {
            factory_rotation: Some(true),
            id: id.into(),
            display_name: id.into(),
            default_model: MODEL.into(),
            model_class: None,
            role: Some("ceo".into()),
            department: None,
            hourly_budget_usd_micros: None,
            max_concurrent_runs: None,
            stations: None,
            aliases: vec![],
        });
        agents
            .publish(&rows, boss_core::publish::PublishMode::Take, &stamp)
            .await
            .unwrap();
        let mut workflow = car_kind();
        workflow.kind = boss_jobs::regions::CAR_KIND.into();
        workflow.metadata = serde_json::json!({"owner": "4c5ddf6c-b8ed-4776-98d9-2f99553317c5"});
        let (app, jobs) = app_with_workflow_and_agents(workflow, Some(agents));
        let job = |kind: &str, status, metadata| {
            let mut job = Job::new(
                kind,
                Subject::new("custom", kind),
                kind,
                "emp-ceo",
                Priority::Standard,
                stamp.timestamp.date_naive(),
            );
            job.status = status;
            job.metadata = metadata;
            job
        };
        let repair = job(
            "agent-run",
            JobStatus::Closed,
            serde_json::json!({"agent": "agent-repairer"}),
        );
        let car = job(
            boss_jobs::regions::CAR_KIND,
            JobStatus::Open,
            serde_json::json!({
                boss_jobs::car::BUILT_BY: "agent-other", "agent_run": repair.id.to_string(),
            }),
        );
        let (reviewed, held) = ("a".repeat(40), "b".repeat(40));
        let first_round = job(
            "agent-run",
            JobStatus::Closed,
            serde_json::json!({
                "agent": "agent-reviewer",
                "review": {"car": car.id.to_string(), "verdict": "changes",
                           "reviewed_sha": reviewed},
            }),
        );
        for packet in [&repair, &first_round, &car] {
            jobs.create_job(packet).await.unwrap();
        }
        let mut review = Step::new(car.id, "task", "Open for review", 0);
        review.status = StepStatus::Ready;
        review.spec_slug = Some(boss_jobs::car::REVIEW_SLUG.into());
        review.metadata = serde_json::json!({
            "agent_profile": "reviewer", "agent_model": MODEL,
            "agent_budget_usd": 3.0, "agent_effort": "high",
            "hold": "trust boundary", "hold_sha": held,
            "agent_run": first_round.id.to_string(),
            "returned_to_station": {
                "reason": "repaired", "holder": "agent-reviewer", "actor": "agent-reviewer",
                "changes_run": first_round.id.to_string(),
                "reviewed_sha": reviewed, "hold_sha": held,
            },
        });
        jobs.add_step(&review).await.unwrap();
        for (who, expected) in [
            ("agent-repairer", StatusCode::NO_CONTENT),
            (eligible, StatusCode::CREATED),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/api/stations/engineering/claim-next")
                        .header("content-type", "application/json")
                        .header("x-boss-user", user_header(who, "ceo"))
                        .body(Body::from(
                            serde_json::json!({"request_id": uuid::Uuid::new_v4()}).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                status,
                expected,
                "{who}: {}",
                String::from_utf8_lossy(&body)
            );
            let holder = jobs
                .get_step(&review.id)
                .await
                .unwrap()
                .unwrap()
                .assignee_id;
            let taken = (status == StatusCode::CREATED).then_some(who);
            assert_eq!(holder.as_deref(), taken, "{who}");
        }
    }
}
