//! A station audience names a station that exists (backlog e9bb77b3).
//!
//! Found by tenant run ad88fe8f (2026-11-13): a draft declaring
//! `audience = { station = "marketing" }` on four steps passed every
//! check, though no marketing station exists. `selectors_for` maps any
//! station name to a selector, so the publish lint's shape test never
//! fired; but a tree queue holds a step only where its station is inside
//! the queue's subtree (`station_queue::addressed_here`), and a name no
//! row carries is inside none, the root's included. The step had no
//! assignee, so `boss dispatch --next` never reached it either: a
//! published orphan, the case design f5ebd2e1 meant to make impossible.
//!
//! What these pin, at the doors that can set a row ACTIVE and at the
//! editor's dry run: a station audience naming no active station is
//! refused, naming the step and the station; an `owner` no active
//! standing station carries is refused, naming the owner; a door with
//! no station registry refuses a spec that names a station (503) rather
//! than pass it, and still judges a spec that names none.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_core::{actor::ActorId, job::JobId};
use boss_jobs::InMemoryJobs;
use boss_jobs::audience::Audience;
use boss_jobs::http::{JobsApiState, router};
use boss_jobs::registry::{
    InMemoryWorkflows, StepSpec, Terminal, WorkflowError, WorkflowRegistry, WorkflowSpec,
};
use boss_jobs::stations::{InMemoryStations, StationRegistry, StationSpec};
use boss_policy_client::coverage::{CoverageSnapshot, CoverageSnapshotSource, Key, Person};
use boss_policy_client::types::AccessTier;
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope, User};
use boss_testing::RecordingEventBus;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// The platform's own station rows — the bundle every deployment seeds.
fn platform_stations() -> Vec<StationSpec> {
    boss_jobs::seed_loader::load_stations(boss_jobs::station_seed::platform_stations_path())
        .expect("the platform station bundle parses")
}

fn station_registry() -> Arc<dyn StationRegistry> {
    let registry = InMemoryStations::new();
    for spec in platform_stations() {
        registry.seed(spec).expect("each bundle row seeds once");
    }
    Arc::new(registry)
}

/// A viable two-step protocol whose work step is for `audience`.
fn spec_for(audience: Option<Audience>) -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        "plan-a-campaign",
        "Plan a campaign",
        "platform",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "draft-brief".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                audience,
                ..Default::default()
            },
            StepSpec {
                title: "planned".into(),
                kind: "task".into(),
                ready_when: "steps.draft-brief.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
        ],
    )
}

fn station(name: &str) -> Option<Audience> {
    Some(Audience::Station(name.into()))
}

/// The tree's own rows pass the door they will be published through: every
/// platform protocol, judged against the platform's stations, so the new
/// refusal refuses nothing the deployment already runs.
#[test]
fn every_platform_protocol_passes_the_station_half_of_the_gate() {
    let stations = platform_stations();
    let workflows =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform workflow bundle parses");
    assert!(!workflows.is_empty());
    let refused: Vec<String> = workflows
        .iter()
        .filter_map(|w| boss_jobs::workflow_lint::gate_active_at(w, &stations).err())
        .flatten()
        .map(|e| e.to_string())
        .collect();
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

// ---- the editor's dry run: POST /api/workflows/_validate ------------------

fn cto() -> User {
    User {
        id: "emp-cto".into(),
        role: "cto".into(),
        access_tier: AccessTier::User,
        territory_account_ids: vec![],
        direct_report_ids: vec![],
        department: None,
    }
}

fn app(stations: Option<Arc<dyn StationRegistry>>) -> Router {
    let jobs = Arc::new(InMemoryJobs::new());
    let bus = RecordingEventBus::new();
    let bus_dyn: Arc<dyn EventBus> = bus.clone();
    let publisher = DomainPublisher::new(bus_dyn, "jobs");
    let policy: Arc<dyn PolicyClient> = Arc::new(
        FakePolicyClient::builder()
            .allow("cto", Action::Create, Resource::workflow(), Scope::All)
            .build(),
    );
    let state = JobsApiState {
        stations,
        ..JobsApiState::minimal(
            jobs,
            bus,
            publisher,
            policy,
            Arc::new(boss_clock_client::WallClockClient),
        )
    };
    router(state)
}

async fn validate(app: Router, spec: &WorkflowSpec) -> (StatusCode, serde_json::Value) {
    let body = serde_json::json!({ "kind": spec.kind, "steps": spec.steps });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/workflows/_validate")
                .header("x-boss-user", serde_json::to_string(&cto()).unwrap())
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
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
async fn the_dry_run_names_the_step_and_the_station_no_row_carries() {
    let (status, body) = validate(
        app(Some(station_registry())),
        &spec_for(station("marketing")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"].as_bool(), Some(false), "{body}");
    let problems = body["problems"].as_array().expect("problems array");
    assert!(
        problems.iter().any(|p| p["step"] == "draft-brief"
            && p["message"]
                .as_str()
                .is_some_and(|m| m.contains("`marketing`"))),
        "the refusal names the step and the station: {body}"
    );

    // The control: a station the registry holds passes the same door.
    let (status, body) = validate(
        app(Some(station_registry())),
        &spec_for(station("design-review")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"].as_bool(), Some(true), "{body}");
}

#[tokio::test]
async fn the_dry_run_with_no_station_registry_refuses_a_station_audience_rather_than_pass_it() {
    let (status, body) = validate(app(None), &spec_for(station("design-review"))).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "no roster is no evidence, and no evidence is not a pass: {body}"
    );
    // A spec naming no station makes no claim a roster could refute.
    let (status, body) = validate(
        app(None),
        &spec_for(Some(Audience::Role("platform-admin".into()))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"].as_bool(), Some(true), "{body}");
}

// ---- the three registry doors that set a row ACTIVE ------------------------

struct Fixed(CoverageSnapshot);
#[async_trait::async_trait]
impl CoverageSnapshotSource for Fixed {
    async fn snapshot(&self) -> Result<CoverageSnapshot, String> {
        Ok(self.0.clone())
    }
}

fn holders() -> Arc<dyn CoverageSnapshotSource> {
    Arc::new(Fixed(CoverageSnapshot {
        rules: boss_policy_client::defaults::default_rules(),
        overrides: vec![],
        roster: vec![Person {
            id: "emp-founder".into(),
            role: Some("platform-admin".into()),
            active: true,
            hire_date: None,
        }],
        keys: vec![Key {
            employee_id: "emp-founder".into(),
            access_tier: AccessTier::Operator,
        }],
    }))
}

/// Publish `spec` through door 0 (draft then publish), 1
/// (`publish_authored`) or 2 (`publish_authored_if_absent`).
async fn publish_through(
    door: usize,
    registry: &InMemoryWorkflows,
    spec: WorkflowSpec,
) -> Result<WorkflowSpec, WorkflowError> {
    let actor = ActorId::Automation("station-audience-test".into());
    let now = chrono::Utc::now();
    match door {
        0 => {
            let kind = spec.kind.clone();
            registry.create_draft(spec, &actor, now).await?;
            registry.publish(&kind, &actor, now).await
        }
        1 => {
            registry
                .publish_authored(spec, JobId::new(), &actor, now)
                .await
        }
        _ => {
            registry
                .publish_authored_if_absent(spec, JobId::new(), &actor, now)
                .await
        }
    }
}

#[tokio::test]
async fn every_publish_door_refuses_a_station_audience_naming_no_station() {
    for door in 0..3 {
        let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
        let err = publish_through(door, &registry, spec_for(station("marketing")))
            .await
            .expect_err("a step for a station no row carries must not go active");
        match &err {
            WorkflowError::Unviable(problems) => assert!(
                problems
                    .iter()
                    .any(|p| p.step == "draft-brief" && p.reason.contains("`marketing`")),
                "door {door}: the refusal names the step and the station: {problems:?}"
            ),
            other => panic!("door {door}: expected Unviable, got {other:?}"),
        }
        assert!(registry.get_active("plan-a-campaign").await.is_err());

        let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
        publish_through(door, &registry, spec_for(station("design-review")))
            .await
            .unwrap_or_else(|e| panic!("door {door}: a declared station publishes: {e}"));
    }
}

#[tokio::test]
async fn every_publish_door_refuses_an_owner_that_is_no_standing_station() {
    let ghost = "00000000-0000-4000-8000-000000000000";
    let engineering = platform_stations()
        .into_iter()
        .find(|s| s.name == "engineering")
        .and_then(|s| s.id)
        .expect("the bundle declares the engineering station with an id");
    for door in 0..3 {
        let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
        let mut spec = spec_for(None);
        spec.metadata = serde_json::json!({ "owner": ghost });
        let err = publish_through(door, &registry, spec)
            .await
            .expect_err("an owner no station carries must not go active");
        assert!(
            matches!(&err, WorkflowError::Unviable(p) if p.iter().any(|p| p.reason.contains(ghost))),
            "door {door}: the refusal names the owner: {err:?}"
        );

        let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
        let mut spec = spec_for(None);
        spec.metadata = serde_json::json!({ "owner": engineering });
        publish_through(door, &registry, spec)
            .await
            .unwrap_or_else(|e| panic!("door {door}: a standing owner publishes: {e}"));
    }
}

#[tokio::test]
async fn a_runtime_door_with_no_station_registry_refuses_a_station_rather_than_pass_it() {
    for door in 0..3 {
        let registry = InMemoryWorkflows::guarded(holders());
        let err = publish_through(door, &registry, spec_for(station("design-review")))
            .await
            .expect_err("no roster is no evidence");
        assert!(
            matches!(err, WorkflowError::StationsUnavailable(_)),
            "door {door}: {err:?}"
        );
        assert!(registry.get_active("plan-a-campaign").await.is_err());

        let registry = InMemoryWorkflows::guarded(holders());
        publish_through(
            door,
            &registry,
            spec_for(Some(Audience::Role("platform-admin".into()))),
        )
        .await
        .unwrap_or_else(|e| panic!("door {door}: a spec naming no station still publishes: {e}"));
    }
}

/// The Postgres adapter reads the roster from the `stations` table in
/// its own database, so a live publish needs nothing wired.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_judges_a_station_audience_against_the_stations_table() {
    let db = boss_testing::TestDb::new().await;
    let actor = ActorId::Automation("station-audience-test".into());
    let now = chrono::Utc::now();
    let design_review: Vec<StationSpec> = platform_stations()
        .into_iter()
        .filter(|s| s.name == "design-review")
        .collect();
    boss_jobs::station_seed::seed_stations(
        &boss_jobs::PgStations::new(db.pool.clone()),
        &design_review,
        &actor,
        now,
        false,
    )
    .await
    .expect("the design-review row seeds");
    for door in 0..3 {
        let registry = boss_jobs::registry::PgWorkflows::guarded(db.pool.clone(), holders());
        let mut spec = spec_for(station("marketing"));
        spec.kind = format!("plan-a-campaign-{door}");
        let result = match door {
            0 => {
                registry
                    .create_draft(spec.clone(), &actor, now)
                    .await
                    .unwrap();
                registry.publish(&spec.kind, &actor, now).await
            }
            1 => {
                registry
                    .publish_authored(spec.clone(), JobId::new(), &actor, now)
                    .await
            }
            _ => {
                registry
                    .publish_authored_if_absent(spec.clone(), JobId::new(), &actor, now)
                    .await
            }
        };
        assert!(
            matches!(&result, Err(WorkflowError::Unviable(p))
                if p.iter().any(|p| p.step == "draft-brief" && p.reason.contains("`marketing`"))),
            "door {door}: {result:?}"
        );
        assert!(registry.get_active(&spec.kind).await.is_err());

        let mut spec = spec_for(station("design-review"));
        spec.kind = format!("plan-a-campaign-held-{door}");
        let result = match door {
            0 => {
                registry
                    .create_draft(spec.clone(), &actor, now)
                    .await
                    .unwrap();
                registry.publish(&spec.kind, &actor, now).await
            }
            1 => {
                registry
                    .publish_authored(spec.clone(), JobId::new(), &actor, now)
                    .await
            }
            _ => {
                registry
                    .publish_authored_if_absent(spec.clone(), JobId::new(), &actor, now)
                    .await
            }
        };
        result.unwrap_or_else(|e| panic!("door {door}: a seeded station publishes: {e}"));
    }
}
