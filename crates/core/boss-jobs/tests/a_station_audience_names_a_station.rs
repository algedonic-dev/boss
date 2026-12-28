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
//!
//! And WHERE A STEP STANDS (T6 of the station tree, backlog baac0b65;
//! docs/design/station-tree.md §8 rule 3): the same doors refuse a step
//! whose `at` names no active station or one outside its protocol's
//! owner's subtree. Until 2026-12-13 only a test over the platform
//! bundle asked that, so a row edited and published live could carry a
//! placement the claim door then resolves to no station
//! (`station_tree::resolve_claim_station`): the claim of a step that
//! bills a pool is refused, and any other claim records no station.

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

/// The tree id the platform bundle gives the station `name`.
fn station_id(name: &str) -> String {
    platform_stations()
        .into_iter()
        .find(|s| s.name == name)
        .and_then(|s| s.id)
        .unwrap_or_else(|| panic!("the bundle declares `{name}` with an id"))
}

/// [`spec_for`] with its work step standing at station `at`, under the
/// protocol owner `owner` when one is named.
fn placed_at(at: &str, owner: Option<&str>) -> WorkflowSpec {
    let mut spec = spec_for(None);
    spec.steps[0].metadata_defaults = serde_json::json!({ "at": at });
    if let Some(owner) = owner {
        spec.metadata = serde_json::json!({ "owner": owner });
    }
    spec
}

/// An id no station row carries.
const GHOST: &str = "00000000-0000-4000-8000-000000000000";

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
    let body = serde_json::json!({
        "kind": spec.kind, "steps": spec.steps, "metadata": spec.metadata,
    });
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

#[tokio::test]
async fn the_dry_run_names_the_step_placed_outside_its_owners_subtree() {
    let engineering = station_id("engineering");
    let (status, body) = validate(
        app(Some(station_registry())),
        &placed_at(&station_id("estate"), Some(&engineering)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"].as_bool(), Some(false), "{body}");
    let problems = body["problems"].as_array().expect("problems array");
    assert!(
        problems.iter().any(|p| p["step"] == "draft-brief"
            && p["message"]
                .as_str()
                .is_some_and(|m| m.contains("(estate)") && m.contains("outside"))),
        "the refusal names the step and the station: {body}"
    );

    // The control: a station inside the owner's subtree passes.
    let (status, body) = validate(
        app(Some(station_registry())),
        &placed_at(&station_id("build"), Some(&engineering)),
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

/// Where a step stands is judged at every door that can set a row
/// ACTIVE, not only over the bundle. A row naming no owner is judged
/// too: its `at` still has to be a station.
#[tokio::test]
async fn every_publish_door_refuses_a_step_standing_where_its_owner_holds_no_station() {
    let engineering = station_id("engineering");
    let estate = station_id("estate");
    let build = station_id("build");
    let both = {
        let mut spec = placed_at(&build, Some(&engineering));
        spec.steps[0].metadata_defaults["fulfilled_by"] = serde_json::json!("gate-run");
        spec
    };
    let blank = placed_at("  ", Some(&engineering));
    for door in 0..3 {
        for (spec, says) in [
            (placed_at(&estate, Some(&engineering)), "outside"),
            (placed_at(GHOST, Some(&engineering)), GHOST),
            (placed_at(GHOST, None), GHOST),
            (both.clone(), "names both"),
            (blank.clone(), "at must name a station id"),
        ] {
            let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
            let err = publish_through(door, &registry, spec)
                .await
                .expect_err("a step placed at no station of its owner's must not go active");
            assert!(
                matches!(&err, WorkflowError::Unviable(p)
                    if p.iter().any(|p| p.step == "draft-brief" && p.reason.contains(says))),
                "door {door}: the refusal names the step and says `{says}`: {err:?}"
            );
            assert!(registry.get_active("plan-a-campaign").await.is_err());
        }
        for spec in [
            placed_at(&build, Some(&engineering)),
            placed_at(&build, None),
        ] {
            let registry = InMemoryWorkflows::guarded(holders()).with_stations(station_registry());
            publish_through(door, &registry, spec)
                .await
                .unwrap_or_else(|e| panic!("door {door}: a placed step publishes: {e}"));
        }
        // A placement names a station, so a door that could not read the
        // roster refuses it, as it refuses an audience or an owner.
        let registry = InMemoryWorkflows::guarded(holders());
        let err = publish_through(door, &registry, placed_at(&build, None))
            .await
            .expect_err("no roster is no evidence");
        assert!(
            matches!(err, WorkflowError::StationsUnavailable(_)),
            "door {door}: {err:?}"
        );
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
    let stations = boss_jobs::PgStations::new(db.pool.clone());
    let bundle = platform_stations();
    // The row alone is an orphan: its parent is no active row, so a
    // claim at it would read line-unreadable, and the seed refuses it
    // before it writes (backlog 713cf842, review 315c3aba B1). This test
    // seeded it alone until then; gate e12964bb went red on it.
    let lone: Vec<StationSpec> = bundle
        .iter()
        .filter(|s| s.name == "design-review")
        .cloned()
        .collect();
    let refused =
        boss_jobs::station_seed::seed_stations(&stations, &lone, &[], &actor, now, false).await;
    assert!(
        matches!(
            &refused,
            Err(boss_jobs::station_seed::StationSeedError::Unordered { why, .. })
                if why.contains("design-review")
        ),
        "a lone row with no line to the root is refused: {refused:?}"
    );
    // So it seeds with the line it stands in: itself and every parent
    // up to the root, read off the bundle rather than named here.
    let line: Vec<StationSpec> =
        std::iter::successors(bundle.iter().find(|s| s.name == "design-review"), |s| {
            s.parent
                .as_deref()
                .and_then(|p| bundle.iter().find(|r| r.id.as_deref() == Some(p)))
        })
        .cloned()
        .collect();
    assert!(
        line.last().is_some_and(|root| root.parent.is_none()),
        "design-review's line reaches the root: {:?}",
        line.iter().map(|s| &s.name).collect::<Vec<_>>()
    );
    // A station that admits with a protocol is viable once that protocol
    // is live, so the ones the line names go first, as the seed orders it.
    let admits: Vec<WorkflowSpec> =
        boss_jobs::seed_loader::load_workflows(boss_jobs::registry::platform_bundle_path())
            .expect("the platform bundle parses")
            .into_iter()
            .filter(|row| {
                line.iter()
                    .any(|s| s.admits_with.as_ref() == Some(&row.kind))
            })
            .collect();
    boss_jobs::registry::PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&admits, &actor, now)
        .await
        .expect("the line's admission protocols publish");
    boss_jobs::station_seed::seed_stations(&stations, &line, &[], &actor, now, false)
        .await
        .expect("the design-review row seeds with its line");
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

/// The Postgres adapter reads its `stations` table for a row whose only
/// station is a step's `at`: with no owner and no station audience, such
/// a row named nothing the door looked for and was published unjudged.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_judges_where_a_step_stands_against_the_stations_table() {
    let db = boss_testing::TestDb::new().await;
    let actor = ActorId::Automation("station-audience-test".into());
    let now = chrono::Utc::now();
    let stations = boss_jobs::PgStations::new(db.pool.clone());
    let root: Vec<StationSpec> = platform_stations()
        .into_iter()
        .filter(|s| s.id.is_some() && s.parent.is_none())
        .collect();
    let [only] = root.as_slice() else {
        panic!("the bundle has one root: {root:?}");
    };
    let root_id = only.id.clone().expect("the root has an id");
    boss_jobs::station_seed::seed_stations(&stations, &root, &[], &actor, now, false)
        .await
        .expect("the root seeds alone");
    let registry = boss_jobs::registry::PgWorkflows::guarded(db.pool.clone(), holders());
    let mut astray = placed_at(GHOST, None);
    astray.kind = "stands-nowhere".into();
    registry.create_draft(astray, &actor, now).await.unwrap();
    let err = registry
        .publish("stands-nowhere", &actor, now)
        .await
        .expect_err("a step at no station must not go active");
    assert!(
        matches!(&err, WorkflowError::Unviable(p)
            if p.iter().any(|p| p.step == "draft-brief" && p.reason.contains(GHOST))),
        "{err:?}"
    );
    assert!(registry.get_active("stands-nowhere").await.is_err());

    let mut placed = placed_at(&root_id, None);
    placed.kind = "stands-at-the-root".into();
    registry.create_draft(placed, &actor, now).await.unwrap();
    registry
        .publish("stands-at-the-root", &actor, now)
        .await
        .unwrap_or_else(|e| panic!("a step at a seeded station publishes: {e}"));
}
