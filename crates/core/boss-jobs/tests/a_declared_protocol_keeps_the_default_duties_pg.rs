//! A declared admission protocol keeps the default's duties AT EVERY DOOR
//! (backlog 631e65d8, f141e0c4; design 187ab077 D1 and D4).
//!
//! Until 2026-12-16 only the platform bundle's own lint refused a station
//! protocol that drops a duty of `default-station-admission`, so a version
//! published through a live door could lose one. These tests put the same
//! broken declaration to each door that can make a station row or a
//! protocol live, in both adapters, and one race test holds the two
//! registries' publications apart.
//!
//! THE DEFAULT IS NOT PUBLISHED TODAY. While it is not, no door refuses
//! anything for a duty: one test runs the platform's own `admission` row
//! and `marshal-a-car` as it was live before it carried the five through
//! them, then the bundle's `marshal-a-car`, over which the default goes
//! live.

use std::sync::Arc;

use boss_core::actor::ActorId;
use boss_core::job::JobId;
use boss_jobs::registry::{
    InMemoryWorkflows, PgWorkflows, StepSpec, Terminal, WorkflowError, WorkflowRegistry,
    WorkflowSpec, WorkflowStatus,
};
use boss_jobs::station_queue::StationPredicate;
use boss_jobs::stations::{InMemoryStations, LinkedStationVersion, StationError};
use boss_jobs::workflow_seed::seed_workflows;
use boss_jobs::{PgStations, StationKind, StationMode, StationRegistry, StationSpec};
use boss_testing::TestDb;
use chrono::{DateTime, Utc};

const DEFAULT: &str = "default-station-admission";
const DOCK: &str = "duty-dock";
const ROOT: &str = "duty-root";
const PROTOCOL: &str = "duty-dock-intake";
/// The duty the broken protocol drops, and the one it keeps.
const DROPPED: &str = "find-duplicate";
const KEPT: &str = "belongs-here";

fn author() -> ActorId {
    ActorId::Human("emp-cto".into())
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(20_000)
}

/// Runtime publication asks who holds each role; one operator suffices.
struct OneAdmin;

#[async_trait::async_trait]
impl boss_policy_client::coverage::CoverageSnapshotSource for OneAdmin {
    async fn snapshot(&self) -> Result<boss_policy_client::coverage::CoverageSnapshot, String> {
        use boss_policy_client::coverage::{CoverageSnapshot, Key, Person};
        Ok(CoverageSnapshot {
            rules: boss_policy_client::defaults::default_rules(),
            overrides: vec![],
            roster: vec![Person {
                id: "emp-cto".into(),
                role: Some("platform-admin".into()),
                active: true,
                hire_date: None,
            }],
            keys: vec![Key {
                employee_id: "emp-cto".into(),
                access_tier: boss_policy_client::types::AccessTier::Operator,
            }],
        })
    }
}

/// A protocol of `duties` in a line, then one outcome.
fn protocol(kind: &str, owner: &str, duties: &[&str]) -> WorkflowSpec {
    let mut ready_when = "true".to_owned();
    let mut steps = Vec::new();
    for duty in duties {
        steps.push(StepSpec {
            title: (*duty).into(),
            kind: "task".into(),
            ready_when,
            ..Default::default()
        });
        ready_when = format!("steps.{duty}.done");
    }
    steps.push(StepSpec {
        title: "admitted".into(),
        kind: "outcome".into(),
        ready_when,
        terminal: Some(Terminal {
            outcome: "admitted".into(),
        }),
        ..Default::default()
    });
    let mut spec =
        WorkflowSpec::platform_seed(kind, "Duty fixture", "test", vec!["custom".into()], steps);
    spec.metadata = serde_json::json!({ "owner": owner });
    spec
}

fn the_default() -> WorkflowSpec {
    protocol(DEFAULT, ROOT, &[KEPT, DROPPED])
}

fn whole() -> WorkflowSpec {
    protocol(PROTOCOL, DOCK, &[KEPT, DROPPED, "own-step"])
}

fn broken() -> WorkflowSpec {
    protocol(PROTOCOL, DOCK, &[KEPT, "own-step"])
}

fn station(id: &str, parent: Option<&str>, admits_with: Option<&str>, version: i32) -> StationSpec {
    StationSpec {
        id: Some(id.into()),
        parent: parent.map(str::to_owned),
        mode: Some(StationMode::Standing),
        admits_with: admits_with.map(str::to_owned),
        version,
        status: WorkflowStatus::Active,
        ..StationSpec::draft(
            id,
            "Duty fixture",
            StationKind::Group,
            StationPredicate {
                kind: Some("custom".into()),
                ..Default::default()
            },
            now(),
        )
    }
}

/// What a refusal owes its reader: the station, the protocol, the duty it
/// drops and not the one it keeps, and how to repair it.
fn names_the_repair(why: &str) {
    for named in [DOCK, PROTOCOL, DROPPED, DEFAULT, "publish"] {
        assert!(why.contains(named), "`{named}` is missing from: {why}");
    }
    assert!(!why.contains(KEPT), "a kept duty is named: {why}");
}

fn station_refusal<T: std::fmt::Debug>(answer: Result<T, StationError>) {
    match answer {
        Err(StationError::Unviable(problems)) => {
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert_eq!(problems[0].field, "admits_with");
            names_the_repair(&problems[0].to_string());
        }
        other => panic!("expected a duty refusal, got {other:?}"),
    }
}

fn workflow_refusal<T: std::fmt::Debug>(answer: Result<T, WorkflowError>) {
    match answer {
        Err(WorkflowError::Conflict(why)) => names_the_repair(&why),
        other => panic!("expected a duty refusal, got {other:?}"),
    }
}

/// Every door that makes a station row live, and the dry run: the live
/// protocol drops a duty of the live default.
async fn station_doors_refuse(stations: &dyn StationRegistry) {
    let declaring = station(DOCK, Some(ROOT), Some(PROTOCOL), 2);

    let problem = stations
        .admission_problem(&declaring)
        .await
        .unwrap()
        .expect("the dry run names the dropped duty");
    names_the_repair(&problem.to_string());

    station_refusal(
        stations
            .publish_declared(declaring.clone(), &author(), now())
            .await,
    );
    station_refusal(
        stations
            .publish_linked_pair_judged(
                [
                    LinkedStationVersion {
                        expected_active_version: 1,
                        declaration: station(ROOT, None, None, 2),
                    },
                    LinkedStationVersion {
                        expected_active_version: 1,
                        declaration: declaring.clone(),
                    },
                ],
                &author(),
                now(),
                &|_| Ok(()),
            )
            .await,
    );
    let live = stations.get_active(DOCK).await.unwrap();
    assert_eq!((live.version, live.admits_with), (1, None));
    assert_eq!(stations.get_active(ROOT).await.unwrap().version, 1);

    // A draft may not change a live row's protocol at all (2e49ef93), so
    // the draft door is asked of a station's first version.
    let first = StationSpec {
        name: format!("{DOCK}-first"),
        ..declaring
    };
    stations
        .create_draft(first.clone(), &author(), now())
        .await
        .unwrap();
    station_refusal(stations.publish(&first.name, &author(), now()).await);
    assert!(stations.get_active(&first.name).await.is_err());
}

async fn undeclared_tree(stations: &dyn StationRegistry) {
    for row in [
        station(ROOT, None, None, 1),
        station(DOCK, Some(ROOT), None, 1),
    ] {
        stations
            .publish_declared(row, &author(), now())
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_station_door_refuses_a_protocol_that_drops_a_default_duty() {
    let db = TestDb::new().await;
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[the_default(), broken()], &author(), now())
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    undeclared_tree(&stations).await;
    station_doors_refuse(&stations).await;

    let workflows = InMemoryWorkflows::for_fixture();
    workflows.seed(the_default()).unwrap();
    workflows.seed(broken()).unwrap();
    let stations = InMemoryStations::new().with_admission_workflows(Arc::new(workflows));
    undeclared_tree(&stations).await;
    station_doors_refuse(&stations).await;
}

/// Every door that makes a protocol version live, against a station that
/// already admits with it under the live default.
async fn workflow_doors_refuse(workflows: &dyn WorkflowRegistry) {
    let live = workflows.get_active(PROTOCOL).await.unwrap().version;
    workflow_refusal(
        workflows
            .publish_authored(broken(), JobId::new(), &author(), now())
            .await,
    );
    // A version that names no owner reads no roster for its own sake; the
    // station admitting with it is still found.
    let mut unowned = broken();
    unowned.metadata = serde_json::json!({});
    workflow_refusal(
        workflows
            .publish_authored(unowned, JobId::new(), &author(), now())
            .await,
    );
    // An older version without the duty is put back by drafting it again:
    // the registry has no other rollback, and this door judges it.
    workflows
        .create_draft(broken(), &author(), now())
        .await
        .unwrap();
    workflow_refusal(workflows.publish(PROTOCOL, &author(), now()).await);
    assert_eq!(workflows.get_active(PROTOCOL).await.unwrap().version, live);

    // An ordinary edit that keeps the duties, and a protocol no station
    // admits with, publish as before.
    let mut relabelled = whole();
    relabelled.label = "Relabelled".into();
    workflows
        .publish_authored(relabelled, JobId::new(), &author(), now())
        .await
        .unwrap();
    let mut elsewhere = broken();
    elsewhere.kind = "nobody-admits-with-this".into();
    workflows
        .publish_authored(elsewhere, JobId::new(), &author(), now())
        .await
        .unwrap();
}

/// The station already admits with `live`; the default is not there yet.
async fn pg_world(live: WorkflowSpec) -> TestDb {
    let db = TestDb::new().await;
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[live], &author(), now())
        .await
        .unwrap();
    let stations = PgStations::new(db.pool.clone());
    for row in [
        station(ROOT, None, None, 1),
        station(DOCK, Some(ROOT), Some(PROTOCOL), 1),
    ] {
        stations
            .publish_declared(row, &author(), now())
            .await
            .unwrap();
    }
    db
}

fn memory_world(live: WorkflowSpec) -> InMemoryWorkflows {
    let stations = InMemoryStations::new();
    stations.seed(station(ROOT, None, None, 1)).unwrap();
    stations
        .seed(station(DOCK, Some(ROOT), Some(PROTOCOL), 1))
        .unwrap();
    let workflows = InMemoryWorkflows::for_fixture().with_stations(Arc::new(stations));
    workflows.seed(live).unwrap();
    workflows
}

#[tokio::test(flavor = "multi_thread")]
async fn every_workflow_door_refuses_a_version_that_drops_a_default_duty() {
    let db = pg_world(whole()).await;
    let workflows = PgWorkflows::guarded(db.pool.clone(), Arc::new(OneAdmin));
    workflows
        .publish_authored(the_default(), JobId::new(), &author(), now())
        .await
        .unwrap();
    workflow_doors_refuse(&workflows).await;

    let workflows = memory_world(whole());
    workflows
        .publish_authored(the_default(), JobId::new(), &author(), now())
        .await
        .unwrap();
    workflow_doors_refuse(&workflows).await;
}

/// The other order: the default goes live over a station whose protocol
/// lacks a duty. Each door that could do it refuses, so no live protocol
/// is ever in breach and no later edit of that station is refused for it.
async fn the_default_waits(workflows: &dyn WorkflowRegistry) {
    workflow_refusal(
        workflows
            .publish_authored(the_default(), JobId::new(), &author(), now())
            .await,
    );
    workflow_refusal(
        workflows
            .publish_authored_if_absent(the_default(), JobId::new(), &author(), now())
            .await,
    );
    let stats = workflows
        .bootstrap_reconcile(&[the_default()], &author(), now())
        .await
        .unwrap();
    assert_eq!((stats.inserted, stats.rejected), (0, 1));
    assert!(workflows.get_active(DEFAULT).await.is_err());

    workflows
        .publish_authored(whole(), JobId::new(), &author(), now())
        .await
        .unwrap();
    workflows
        .publish_authored_if_absent(the_default(), JobId::new(), &author(), now())
        .await
        .unwrap();
    // A later default that asks for more waits for the same reason.
    let more = protocol(DEFAULT, ROOT, &[KEPT, DROPPED, "weigh"]);
    let refusal = workflows
        .publish_authored(more, JobId::new(), &author(), now())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("`weigh`") && refusal.contains(DOCK) && !refusal.contains(DROPPED),
        "{refusal}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_default_goes_live_only_over_protocols_that_carry_its_duties() {
    let db = pg_world(broken()).await;
    the_default_waits(&PgWorkflows::guarded(db.pool.clone(), Arc::new(OneAdmin))).await;
    the_default_waits(&memory_world(broken())).await;
}

fn bundled(path: &str) -> std::path::PathBuf {
    boss_testing::repo_root().join("infra/platform").join(path)
}

/// `marshal-a-car` as it was live on 2026-12-16 (version 2): its own steps
/// and none of the default's duties.
fn without_the_duties(marshal: &WorkflowSpec, default: &WorkflowSpec) -> WorkflowSpec {
    let mut before = marshal.clone();
    before.steps.retain(|step| {
        !default
            .steps
            .iter()
            .any(|duty| duty.terminal.is_none() && duty.title == step.title)
    });
    for step in &mut before.steps {
        match step.title.as_str() {
            "sort" => step.ready_when = "true".into(),
            "refuse" => {
                step.ready_when =
                    r#"steps.sort.done AND steps.sort.metadata.result = "refused""#.into();
            }
            _ => {}
        }
    }
    before
}

/// `admission` admits with `marshal-a-car`, whose live version carries
/// none of the five duties, and the default is staged and not published.
/// Every edit of either goes through, and the seed's own door refuses the
/// staged default until the LIVE protocol has the duties: the seed inserts
/// a missing kind and never updates a present one, so the bundle's copy,
/// which has them, says nothing about the live one. Published, it lets the
/// default go live.
#[tokio::test(flavor = "multi_thread")]
async fn the_seed_holds_the_default_back_until_the_bundles_marshal_a_car_is_live() {
    let db = TestDb::new().await;
    let load = |path| {
        boss_jobs::seed_loader::load_workflows(bundled(path))
            .unwrap()
            .remove(0)
    };
    let shipped = load("workflows/marshal-a-car.toml");
    let staged = load("station-protocols/default-station-admission.toml");
    let marshal = without_the_duties(&shipped, &staged);
    let mut admission = boss_jobs::seed_loader::load_stations(bundled("stations/admission.toml"))
        .unwrap()
        .remove(0);
    let seed = PgWorkflows::for_bootstrap(db.pool.clone());
    seed_workflows(
        &seed,
        std::slice::from_ref(&marshal),
        &author(),
        now(),
        false,
    )
    .await
    .unwrap();

    let stations = PgStations::new(db.pool.clone());
    stations
        .publish_declared(admission.clone(), &author(), now())
        .await
        .unwrap();
    admission.version += 1;
    admission.title = "Admission, retitled".into();
    stations
        .publish_declared(admission.clone(), &author(), now())
        .await
        .unwrap();
    stations
        .create_draft(admission, &author(), now())
        .await
        .unwrap();
    stations
        .publish("admission", &author(), now())
        .await
        .unwrap();
    let mut edited = marshal.clone();
    edited.label = "Marshal, relabelled".into();
    let workflows = PgWorkflows::guarded(db.pool.clone(), Arc::new(OneAdmin));
    workflows
        .publish_authored(edited, JobId::new(), &author(), now())
        .await
        .unwrap();

    let refusal = seed_workflows(&seed, &[shipped.clone(), staged], &author(), now(), false)
        .await
        .unwrap_err()
        .to_string();
    for named in [
        "admission",
        "marshal-a-car",
        "belongs-here",
        "find-duplicate",
        "check-priority-and-tags",
        "consider-bundle",
        "record-return",
    ] {
        assert!(refusal.contains(named), "`{named}`: {refusal}");
    }
    assert!(seed.get_active(DEFAULT).await.is_err());

    workflows
        .publish_authored(shipped, JobId::new(), &author(), now())
        .await
        .unwrap();
    // The refused seed left its draft, and a kind with a row and none
    // active reads as retired to the seed, so it is published by its door,
    // which asks that its owner, the root, stand.
    let root = boss_jobs::seed_loader::load_stations(bundled("stations/algedonic.toml"))
        .unwrap()
        .remove(0);
    stations
        .publish_declared(root, &author(), now())
        .await
        .unwrap();
    workflows.publish(DEFAULT, &author(), now()).await.unwrap();
    assert!(seed.get_active(DEFAULT).await.is_ok());
}

/// Wait until one request for `mode` on `relation` is blocked.
async fn one_waits(db: &TestDb, relation: &str, mode: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks
                 WHERE relation = $1::regclass
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                   AND mode = $2 AND NOT granted",
            )
            .bind(relation)
            .bind(mode)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("nothing waits for {mode} on {relation}"));
}

/// The two registries' publications take turns, in both orders and at
/// both station doors: each first one is stopped at its event append, its
/// judgment made and nothing committed, and the second is judged against
/// what the first commits. Unfenced, both would go live and leave a live
/// protocol in breach of the live default.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_and_the_default_cannot_both_go_live_against_each_others_old_version() {
    for (default_first, declared_door) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let db = TestDb::new().await;
        PgWorkflows::for_fixture(db.pool.clone())
            .bootstrap_reconcile(&[broken()], &author(), now())
            .await
            .unwrap();
        let workflows = PgWorkflows::guarded(db.pool.clone(), Arc::new(OneAdmin));
        let stations = PgStations::new(db.pool.clone());
        let row = station(DOCK, Some(ROOT), Some(PROTOCOL), 2);
        if declared_door {
            undeclared_tree(&stations).await;
        } else {
            // A draft declares a protocol only as a first version.
            stations
                .publish_declared(station(ROOT, None, None, 1), &author(), now())
                .await
                .unwrap();
            stations
                .create_draft(row.clone(), &author(), now())
                .await
                .unwrap();
        }

        let mut barrier = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let default = async {
            if !default_first {
                one_waits(&db, "event_outbox", "RowExclusiveLock").await;
            }
            workflows
                .publish_authored(the_default(), JobId::new(), &author(), now())
                .await
        };
        let dock = async {
            if default_first {
                one_waits(&db, "event_outbox", "RowExclusiveLock").await;
            }
            if declared_door {
                stations.publish_declared(row, &author(), now()).await
            } else {
                stations.publish(DOCK, &author(), now()).await
            }
        };
        let release = async {
            one_waits(&db, "event_outbox", "RowExclusiveLock").await;
            // Both station doors wait for the one lock (backlog 2e49ef93).
            let mode = if default_first {
                "ShareRowExclusiveLock"
            } else {
                "ShareLock"
            };
            one_waits(&db, "stations", mode).await;
            barrier.rollback().await.unwrap();
        };
        let (default, dock, ()) = tokio::join!(default, dock, release);
        if default_first {
            default.unwrap();
            station_refusal(dock);
        } else {
            dock.unwrap();
            workflow_refusal(default);
        }
    }
}
