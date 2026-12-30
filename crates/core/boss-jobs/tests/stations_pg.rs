//! Postgres-backed coverage for the station registry
//! (116-stations.sql, 118-watchlist-station.sql, 124-repair-station.sql):
//!
//! - the platform seed ships the SDLC batch stations and the filer's
//!   watchlist, active, with predicates the evaluator can actually
//!   parse (a seed row the Rust shape rejects would be a silent dead
//!   station);
//! - every registry write stages its event in `event_outbox` in the
//!   SAME transaction as the stations row (the workflow-registry
//!   posture; the InMemory contract is pinned in `stations::tests`);
//! - every `jobs.station.*` kind is registered in `event_kinds` so the
//!   audit trigger admits it. Deliberately an exact-set assertion
//!   rather than a contains-check: a marker emitted but never
//!   registered is rejected by the trigger at run time, which is the
//!   expensive place to find out.

mod unmarked_stations;

use boss_core::actor::ActorId;
use boss_jobs::agents::AgentsRegistry;
use boss_jobs::events::{
    STATION_CLAIMED, STATION_DRAFT_SAVED, STATION_PUBLISHED, STATION_QUARANTINED, STATION_RETIRED,
};
use boss_jobs::registry::WorkflowStatus;
use boss_jobs::station_queue::{StationPredicate, StepMatch};
use boss_jobs::stations::{LinkedStationVersion, StationError};
use boss_jobs::{
    InMemoryStations, PgStations, StationKind, StationMode, StationRegistry, StationSpec,
};
use boss_testing::TestDb;
use unmarked_stations::unmarked_stations;

fn author() -> ActorId {
    ActorId::Human("emp-cto".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn station_host_budgets_survive_publication() {
    let source = r#"
[[station]]
name = "budgeted-checks"
version = 1
status = "active"
title = "Budgeted checks"
kind = "group"
id = "budgeted-checks"
mode = "standing"
allocation = { "host:w-2" = 3 }

[station.host_budgets."host:w-2"]
memory_mib = 8192
ephemeral_storage_mib = 61440

[station.predicate]
kind = "ship-a-change"
"#;
    let spec = boss_jobs::seed_loader::parse_stations(source, "check budget fixture")
        .unwrap()
        .remove(0);
    let expected = serde_json::json!({
        "host:w-2": {"memory_mib": 8192, "ephemeral_storage_mib": 61440}
    });
    let budget = |spec: &StationSpec| serde_json::to_value(spec).unwrap()["host_budgets"].clone();
    assert_eq!(budget(&spec), expected);
    let mut unallocated = spec.clone();
    unallocated.allocation.clear();
    assert!(
        boss_jobs::station_lint::validate_station(&unallocated)
            .iter()
            .any(|error| error.field == "host_budgets" && error.reason.contains("host:w-2"))
    );
    assert!(
        boss_jobs::seed_loader::parse_stations(
            &source.replace("memory_mib = 8192", "memory_mib = 0"),
            "zero memory fixture",
        )
        .is_err()
    );

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    registry
        .create_draft(spec.clone(), &author(), spec.created_at)
        .await
        .unwrap();
    registry
        .publish(&spec.name, &author(), spec.created_at)
        .await
        .unwrap();
    assert_eq!(
        budget(&registry.get_version(&spec.name, 1).await.unwrap()),
        expected
    );

    let mut declared = spec;
    declared.version = 2;
    registry
        .publish_declared(declared.clone(), &author(), declared.created_at)
        .await
        .unwrap();
    assert_eq!(
        budget(&registry.get_active(&declared.name).await.unwrap()),
        expected
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn station_trust_boundary_survives_authored_versions_and_legacy_rows() {
    let scratch = boss_testing::scratch_dir("station-trust-boundary");
    let path = scratch.join("station.toml");
    let load = |boundary: &str| {
        boss_testing::write_file(
            &path,
            &format!(
                "[[station]]\nname = \"route-target\"\nversion = 1\nstatus = \"active\"\n\
                 title = \"Route target\"\nkind = \"group\"\ntrust_boundary = \"{boundary}\"\n\
                 [station.predicate]\nkind = \"ship-a-change\"\n"
            ),
        );
        boss_jobs::seed_loader::load_stations(&path)
    };

    let marked = |spec: StationSpec| serde_json::to_value(spec).unwrap()["trust_boundary"].clone();
    let mut declared = load("credentials").unwrap().remove(0);
    assert_eq!(marked(declared.clone()), "credentials");
    assert_eq!(marked(load("policy").unwrap().remove(0)), "policy");
    assert_eq!(marked(load("money").unwrap().remove(0)), "money");
    assert!(load("unknown").is_err());

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let legacy = StationSpec::draft(
        "an-unmarked-target",
        &declared.title,
        declared.kind,
        declared.predicate.clone(),
        declared.created_at,
    );
    let now = legacy.created_at;
    registry
        .create_draft(legacy.clone(), &author(), now)
        .await
        .unwrap();
    let active = registry
        .publish(&legacy.name, &author(), now)
        .await
        .unwrap();
    assert!(
        serde_json::to_value(active)
            .unwrap()
            .get("trust_boundary")
            .is_none()
    );

    let draft = registry
        .create_draft(declared.clone(), &author(), now)
        .await
        .unwrap();
    assert_eq!(draft.version, 1);
    assert_eq!(
        marked(registry.get_version(&declared.name, 1).await.unwrap()),
        "credentials"
    );
    registry
        .publish(&declared.name, &author(), now)
        .await
        .unwrap();
    assert_eq!(
        marked(registry.get_active(&declared.name).await.unwrap()),
        "credentials"
    );

    declared = load("money").unwrap().remove(0);
    declared.version = 2;
    registry
        .publish_declared(declared.clone(), &author(), now)
        .await
        .unwrap();
    assert_eq!(
        marked(registry.get_active(&declared.name).await.unwrap()),
        "money"
    );
    assert_eq!(
        marked(registry.get_version(&declared.name, 1).await.unwrap()),
        "credentials"
    );
    let raw: serde_json::Value = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM stations s WHERE name = $1 AND status = 'active'",
    )
    .bind(&declared.name)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(marked(serde_json::from_value(raw).unwrap()), "money");
}

#[tokio::test(flavor = "multi_thread")]
async fn admission_protocol_survives_pg_and_checks_the_active_owner() {
    use boss_jobs::registry::{PgWorkflows, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec};
    use boss_jobs::stations::StationMode;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut row = spec("admission-dock");
    row.created_at = chrono::DateTime::<chrono::Utc>::UNIX_EPOCH;
    row.id = Some("admission-dock-id".into());
    row.mode = Some(StationMode::Standing);
    row.admits_with = Some("dock-intake".into());
    let mut workflow = WorkflowSpec::platform_seed(
        "dock-intake",
        "Dock intake",
        "test",
        vec!["custom".into()],
        vec![
            StepSpec {
                title: "receive".into(),
                kind: "trigger".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "finished".into(),
                kind: "outcome".into(),
                ready_when: "steps.receive.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
        ],
    );
    workflow.metadata = serde_json::json!({"owner": "admission-dock-id"});
    let workflows = PgWorkflows::new(db.pool.clone());
    workflows
        .bootstrap_reconcile(&[workflow], &author(), row.created_at)
        .await
        .unwrap();

    let draft = registry
        .create_draft(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
    assert_eq!(registry.get_version(&row.name, 1).await.unwrap(), draft);
    let active = registry
        .publish(&row.name, &author(), row.created_at)
        .await
        .unwrap();
    assert_eq!(active.admits_with, row.admits_with);
    assert_eq!(registry.get_active(&row.name).await.unwrap(), active);

    row.version = 2;
    row.status = WorkflowStatus::Active;
    let declared = registry
        .publish_declared(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
    assert_eq!(declared.admits_with, row.admits_with);
    assert_eq!(registry.get_active(&row.name).await.unwrap(), declared);

    row.id = Some("other-dock".into());
    row.version = 3;
    let refused = registry
        .publish_declared(row.clone(), &author(), row.created_at)
        .await;
    assert!(matches!(refused, Err(StationError::Unviable(p)) if p[0].field == "admits_with"));
    assert_eq!(registry.get_active(&row.name).await.unwrap(), declared);
}

#[tokio::test(flavor = "multi_thread")]
async fn floor_coordinates_survive_pg() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut row = spec("department-roundtrip");
    row.floor = Some(boss_jobs::stations::FloorPlacement { row: 2, col: 5 });
    registry
        .create_draft(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
    let active = registry
        .publish(&row.name, &author(), row.created_at)
        .await
        .unwrap();
    assert_eq!(registry.get_active(&row.name).await.unwrap(), active);
    assert_eq!(active.floor, row.floor);
}

/// Pass item 4 of design ccfe87ff (backlog 1bb8c479): a station's edges
/// survive both writes — an authored draft published, and the seed's
/// declared publish — and a row that declares none reads back with none.
#[tokio::test(flavor = "multi_thread")]
async fn declared_edges_survive_pg_and_a_row_without_them_reads_none() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    // The declared row first: the authored publish judges its edge
    // against the active rows (backlog 5b80b9f4), so its target is live
    // before it publishes. The seed's declared publish judges no edge —
    // the seed asks that of the whole bundle before any row is written.
    let mut declared = spec("edges-declared");
    declared.status = WorkflowStatus::Active;
    declared.edges = vec!["edges-authored".into(), "edges-none".into()];
    registry
        .publish_declared(declared.clone(), &author(), declared.created_at)
        .await
        .unwrap();
    assert_eq!(
        registry.get_active("edges-declared").await.unwrap().edges,
        declared.edges
    );

    let mut authored = spec("edges-authored");
    authored.edges = vec!["edges-declared".into()];
    registry
        .create_draft(authored.clone(), &author(), authored.created_at)
        .await
        .unwrap();
    let active = registry
        .publish(&authored.name, &author(), authored.created_at)
        .await
        .unwrap();
    assert_eq!(active.edges, authored.edges);
    assert_eq!(registry.get_active(&authored.name).await.unwrap(), active);

    let none = spec("edges-none");
    registry
        .create_draft(none.clone(), &author(), none.created_at)
        .await
        .unwrap();
    let read = registry
        .publish(&none.name, &author(), none.created_at)
        .await
        .unwrap();
    assert!(read.edges.is_empty(), "{:?}", read.edges);
}

/// T2 of design 4b27a65a (backlog 3f58c823): the six tree fields survive
/// both writes and both reads (the typed SELECT and the claim path's
/// `to_jsonb`), and the ROLLBACK HALF: a row written by the column list a
/// build before this car INSERTs reads back outside the tree, and the
/// columns that build's SELECT names read a tree row unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn the_tree_fields_survive_pg_and_an_old_builds_row_reads_outside_the_tree() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut declared = spec("tree-declared");
    // Postgres keeps microseconds and the PG `publish_declared` hands back
    // the row it was given, so the fixture's clock is held to what the
    // column stores or `read == published` could never hold.
    declared.created_at = chrono::SubsecRound::trunc_subsecs(declared.created_at, 6);
    declared.status = WorkflowStatus::Active;
    declared.id = Some("tree-id-1".into());
    declared.parent = Some("tree-id-0".into());
    declared.mode = Some(boss_jobs::StationMode::Standing);
    declared.capacity = Some(2);
    // The rail's line (design c4854fd4, backlog 85cb2103): a column of its
    // own, written by both INSERTs and read by both reads.
    declared.line = Some("it".into());
    // Its place on the parent's floor (backlog e3a927c3): a JSONB column
    // of its own, written by both INSERTs and read by both reads.
    declared.placement = Some(boss_jobs::stations::StationPlacement {
        x: 590,
        y: 120,
        w: 230,
        h: 170,
    });
    declared.allocation.insert(
        "host:w-1".into(),
        boss_jobs::resources::Quantity::from(8_u64),
    );
    let published = registry
        .publish_declared(declared.clone(), &author(), declared.created_at)
        .await
        .unwrap();
    let read = registry.get_active("tree-declared").await.unwrap();
    assert_eq!(read, published);
    assert_eq!(read.line, declared.line, "the line survives the typed read");
    assert_eq!(
        read.placement, declared.placement,
        "the placement survives the typed read"
    );
    assert_eq!(
        (
            read.id,
            read.parent,
            read.mode,
            read.capacity,
            read.allocation
        ),
        (
            declared.id.clone(),
            declared.parent.clone(),
            declared.mode,
            declared.capacity,
            declared.allocation.clone()
        )
    );
    let jsonb: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM stations s WHERE name = 'tree-declared'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let via_jsonb: StationSpec = serde_json::from_value(jsonb).expect("the claim path's read");
    assert_eq!(via_jsonb.allocation, declared.allocation);
    assert_eq!(via_jsonb.parent, declared.parent);
    assert_eq!(via_jsonb.line, declared.line, "and the claim path's read");
    assert_eq!(
        via_jsonb.placement, declared.placement,
        "and the placement through the claim path's read"
    );

    // The INSERT a build before this car makes, column for column.
    sqlx::query(
        "INSERT INTO stations (name, version, status, title, kind, predicate, discipline,
             created_at, edges)
         VALUES ('tree-old-build', 1, 'active', 'Old', 'group',
                 '{\"kind\":\"ship-a-change\"}', '[\"priority\",\"age\"]', now(), '{}')",
    )
    .execute(&db.pool)
    .await
    .expect("an old build's insert still lands");
    let old = registry.get_active("tree-old-build").await.unwrap();
    assert!(
        old.id.is_none() && old.parent.is_none() && old.mode.is_none() && old.capacity.is_none(),
        "{old:?}"
    );
    assert!(old.allocation.is_empty());
    assert_eq!(old.placement, None, "a NULL placement reads as absent");
    let jsonb: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(s) FROM stations s WHERE name = 'tree-old-build'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    serde_json::from_value::<StationSpec>(jsonb).expect("NULL tree columns read as absent");

    // The SELECT a build before this car makes reads the tree row.
    let old_select: (String, i32, String, String, serde_json::Value, Vec<String>) = sqlx::query_as(
        "SELECT name, version, status, kind, predicate, edges FROM stations
             WHERE name = 'tree-declared'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(old_select.3, "group");
}

/// The seed is the one publish door a platform station row has, and it
/// refuses a station whose edge names a station no active row of the
/// bundle declares — naming both stations, before it opens a database
/// connection. The bundle is the real platform one plus one fixture
/// station; the URL names a host that cannot resolve, so a lint that let
/// the row through would fail on the connect instead, and that failure
/// names neither station.
#[tokio::test]
async fn the_seed_refuses_an_edge_to_an_undeclared_station_before_any_publish() {
    let scratch = boss_testing::scratch_dir("station-edge-seed-refusal");
    let workflow = scratch.join("workflow.toml");
    boss_testing::write_file(
        &workflow,
        r#"
[[workflow]]
kind="station-edge-seed-test"
label="Station edge seed test"
category="test"
subject_kinds=["custom"]
[[workflow.step]]
title="start"
kind="trigger"
ready_when="true"
[[workflow.step]]
title="done"
kind="outcome"
ready_when="steps.start.done"
terminal={outcome="done"}
"#,
    );
    let stations = unmarked_stations(&scratch);
    let row = |edges: &str| {
        format!(
            "[[station]]\nname='edge-fixture'\nversion=1\nstatus='active'\n\
             title='Edge fixture'\nkind='group'\nedges=[{edges}]\n\
             [station.predicate]\nkind='station-edge-seed-test'\n"
        )
    };
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
            .env(
                "BOSS_POSTGRES_URL",
                "postgres://boss@unreached.invalid/none",
            )
            .arg("--seed-path")
            .arg(&workflow)
            .arg("--stations-path")
            .arg(&stations)
            // The copied rows are the real tree, and they hold the real
            // pools: the seed judges the tree across both bundles (T2 of
            // design 4b27a65a), so it is handed the pool bundle too.
            .arg("--pools-path")
            .arg(boss_jobs::pools::platform_pools_path())
            .output()
            .expect("actual seed executable")
    };
    boss_testing::write_file(
        &stations.join("edge-fixture.toml"),
        &row("'no-such-station'"),
    );
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        // The station lint's own rendering since backlog 5b80b9f4: one
        // problem type for the seed and the publish door.
        stderr.contains("[edge-fixture]") && stderr.contains("`no-such-station`"),
        "the refusal names both stations: {stderr}"
    );
    // Codex R1 P2 on car 3eb6ecca: a KNOWN station named twice used to pass
    // here and reach the database, and the floor's reader then refused the
    // whole floor. The seed refuses it, naming the station and the target.
    boss_testing::write_file(
        &stations.join("edge-fixture.toml"),
        &row("'gates', 'gates'"),
    );
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("edge-fixture") && stderr.contains("`gates`"),
        "the refusal names the station and the repeated target: {stderr}"
    );
    assert!(!stderr.contains("connecting to Postgres"), "{stderr}");
    // A feed is the same kind of name (backlog 277df300): one into a
    // station that declares no limit refuses the run, naming both, before
    // any connect; the control, into the gates, goes on to the connect.
    for (feeds, refused) in [
        ("converge", true),
        ("no-such-station", true),
        ("gates", false),
    ] {
        boss_testing::write_file(
            &stations.join("edge-fixture.toml"),
            &format!(
                "[[station]]\nname='edge-fixture'\nversion=1\nstatus='active'\n\
                 title='Feed fixture'\nkind='group'\nfeeds=['{feeds}']\n\
                 id='00000000-0000-4000-8000-00000000feed'\n\
                 parent='4c5ddf6c-b8ed-4776-98d9-2f99553317c5'\nmode='standing'\n\
                 [station.predicate]\nkind='station-edge-seed-test'\n"
            ),
        );
        let output = run();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{feeds}: {stderr}");
        assert_eq!(
            stderr.contains("station feed lint failed before any publish")
                && stderr.contains("[edge-fixture]")
                && stderr.contains(&format!("`{feeds}`")),
            refused,
            "{feeds}: {stderr}"
        );
        assert_eq!(
            stderr.contains("connecting to Postgres"),
            !refused,
            "{feeds}: {stderr}"
        );
    }
    // The control: an edge to a declared station passes the lint and the
    // run goes on to the connect, which fails without naming an edge.
    boss_testing::write_file(&stations.join("edge-fixture.toml"), &row("'gates'"));
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "unreachable database: {stderr}");
    assert!(!stderr.contains("no-such-station"), "{stderr}");
    assert!(!stderr.contains("station edge lint"), "{stderr}");
    assert!(stderr.contains("connecting to Postgres"), "{stderr}");
}

/// Backlog 11fb5155 (design 5704c7dc D6): the seed holds both bundles, and
/// refuses the run over a crossing mark naming a kind, a step or a closing
/// outcome its workflow bundle does not declare, before it opens a
/// database connection. The stations are the real ones; the control, the
/// two workflows the dock's marks name, goes on to the connect.
#[tokio::test]
async fn the_seed_refuses_a_mark_naming_what_its_workflows_do_not_declare() {
    let scratch = boss_testing::scratch_dir("station-mark-seed-refusal");
    let workflow = |kind: &str, step: &str, outcome: &str| {
        format!(
            "[[workflow]]\nkind='{kind}'\nlabel='{kind}'\ncategory='test'\n\
             subject_kinds=['custom']\n\
             [[workflow.step]]\ntitle='{step}'\nkind='trigger'\nready_when='true'\n\
             [[workflow.step]]\ntitle='done'\nkind='outcome'\n\
             ready_when='steps.{step}.done'\nterminal={{outcome='{outcome}'}}\n"
        )
    };
    let car = workflow("ship-a-change", "gate", "merged");
    let train = workflow("pr-train", "collect", "arrived");
    let refused = "station crossing-mark lint failed before any publish";
    for (bundle, says) in [
        (car.clone(), Some("kind `pr-train`")),
        (train.clone(), Some("kind `ship-a-change`")),
        (
            workflow("ship-a-change", "gated", "merged") + &train,
            Some("step `gate`"),
        ),
        (
            car.clone() + &workflow("pr-train", "collect", "landed"),
            Some("outcome `arrived`"),
        ),
        (car + &train, None),
    ] {
        let file = scratch.join("workflow.toml");
        boss_testing::write_file(&file, &bundle);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
            .env(
                "BOSS_POSTGRES_URL",
                "postgres://boss@unreached.invalid/none",
            )
            .arg("--seed-path")
            .arg(&file)
            .arg("--stations-path")
            .arg(unmarked_stations::stations_admitting_with_nothing(&scratch))
            .arg("--pools-path")
            .arg(boss_jobs::pools::platform_pools_path())
            .output()
            .expect("actual seed executable");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{says:?}: {stderr}");
        match says {
            Some(says) => assert!(
                stderr.contains(refused)
                    && stderr.contains("[loading-dock]")
                    && stderr.contains(says)
                    && !stderr.contains("connecting to Postgres"),
                "{says}: {stderr}"
            ),
            None => assert!(
                !stderr.contains(refused) && stderr.contains("connecting to Postgres"),
                "{stderr}"
            ),
        }
    }
}

/// And the same seed refuses a station standing in the one that declares
/// marks, naming both, where no mark names anything missing.
#[tokio::test]
async fn the_seed_refuses_a_station_standing_in_one_with_marks() {
    let scratch = boss_testing::scratch_dir("station-mark-group-seed-refusal");
    let stations = scratch.join("stations");
    boss_testing::create_dir(&stations);
    let real = std::path::Path::new(boss_jobs::station_seed::platform_stations_path());
    for file in boss_jobs::seed_loader::bundle_files(real).expect("the real station bundle") {
        let name = file.file_name().expect("a file name");
        std::fs::copy(&file, stations.join(name)).expect("copy a real station row");
    }
    boss_testing::write_file(
        &stations.join("mark-fixture.toml"),
        "[[station]]\nname='mark-fixture'\nversion=1\nstatus='active'\n\
         title='Mark fixture'\nkind='group'\nid='00000000-0000-4000-8000-0000000f10e5'\n\
         parent='22b829b6-30d0-42b4-acf4-85617326aa89'\nmode='standing'\n\
         [station.predicate]\nkind='station-mark-seed-test'\n",
    );
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
        .env(
            "BOSS_POSTGRES_URL",
            "postgres://boss@unreached.invalid/none",
        )
        .arg("--seed-path")
        .arg(boss_testing::repo_root().join("infra/platform/workflows"))
        .arg("--stations-path")
        .arg(&stations)
        .output()
        .expect("actual seed executable");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("station crossing-mark lint failed before any publish")
            && stderr.contains("`mark-fixture` stands in `loading-dock`")
            && !stderr.contains("connecting to Postgres"),
        "{stderr}"
    );
}

#[test]
fn the_seed_refuses_an_admission_extension_missing_default_duties() {
    let platform = boss_testing::repo_root().join("infra/platform");
    let scratch = boss_testing::scratch_dir("station-admission-duties-seed");
    let workflow = scratch.join("bundle.toml");
    let marshal_path = platform.join("workflows/marshal-a-car.toml");
    let testing_path = platform.join("workflows/test-a-change.toml");
    let default_path = platform.join("workflows/default-station-admission.toml");
    let other_workflows = boss_jobs::seed_loader::bundle_files(&platform.join("workflows"))
        .expect("the platform workflow bundle")
        .into_iter()
        .filter(|path| ![&marshal_path, &testing_path, &default_path].contains(&path))
        .map(|path| std::fs::read_to_string(path).expect("read the workflow file"))
        .collect::<Vec<_>>()
        .join("\n");
    let marshal = std::fs::read_to_string(marshal_path).expect("the declared admission workflow");
    // The gates station's own (4d416279): the second declared extension.
    let testing = std::fs::read_to_string(testing_path).expect("the declared testing workflow");
    let staged = std::fs::read_to_string(default_path).expect("the default admission protocol");
    let run_seed = |source: &str| {
        boss_testing::write_file(&workflow, source);
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
            .arg("--database-url")
            .arg("invalid-url-for-admission-preflight")
            .arg("--seed-path")
            .arg(&workflow)
            .arg("--stations-path")
            .arg(platform.join("stations"))
            .arg("--pools-path")
            .arg(platform.join("pools"))
            .output()
            .expect("actual seed executable");
        assert!(!output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    let legacy = run_seed(&format!("{other_workflows}\n{marshal}\n{testing}"));
    assert!(legacy.contains("connecting to Postgres"), "{legacy}");

    // Both declared extensions ship the duties (631e65d8), so the bundle
    // carries the default as it stands.
    let complete = run_seed(&format!(
        "{other_workflows}\n{marshal}\n{testing}\n{staged}"
    ));
    assert!(complete.contains("connecting to Postgres"), "{complete}");

    // Testing's without two of them, and only Testing's is named.
    let testing = testing
        .replace("find-duplicate", "find-twin")
        .replace("record-return", "record-answer");
    let incomplete = run_seed(&format!(
        "{other_workflows}\n{marshal}\n{testing}\n{staged}"
    ));
    assert!(
        incomplete.contains("station admission protocol lint failed before any publish")
            && !incomplete.contains("[admission]")
            && !incomplete.contains("marshal-a-car")
            && incomplete.contains("[gates]")
            && incomplete.contains("test-a-change")
            && incomplete.contains("find-duplicate")
            && incomplete.contains("record-return")
            && !incomplete.contains("belongs-here")
            && !incomplete.contains("connecting to Postgres"),
        "{incomplete}"
    );
}

/// Backlog d0cf2cdc: the seed asks the publish door's question of every
/// station row — is an equipment station's automaton a REGISTERED
/// automation? — before it publishes anything. Registered is what
/// `automation_actors` holds once the run declares the automations
/// bundle, so the real stations pass against the real automations, and a
/// fixture station naming `automation:nobody` refuses the whole run,
/// naming the station and the automaton, with no station and no
/// automation written.
#[tokio::test(flavor = "multi_thread")]
async fn the_seed_refuses_an_equipment_automaton_no_registered_automation_answers_to() {
    let db = TestDb::new().await;
    let scratch = boss_testing::scratch_dir("station-automaton-seed-refusal");
    let workflow = scratch.join("workflow.toml");
    boss_testing::write_file(
        &workflow,
        r#"
[[workflow]]
kind="station-automaton-seed-test"
label="Station automaton seed test"
category="test"
subject_kinds=["custom"]
[[workflow.step]]
title="start"
kind="trigger"
ready_when="true"
[[workflow.step]]
title="done"
kind="outcome"
ready_when="steps.start.done"
terminal={outcome="done"}
"#,
    );
    let stations = unmarked_stations(&scratch);
    let row = |automaton: &str| {
        format!(
            "[[station]]\nname='kettle'\nversion=1\nstatus='active'\n\
             title='Kettle'\nkind='equipment'\nautomaton='{automaton}'\nbays=1\n\
             [station.predicate]\nkind='station-automaton-seed-test'\n"
        )
    };
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_boss-platform-workflow-seed"))
            .env("BOSS_POSTGRES_URL", db.url())
            .arg("--seed-path")
            .arg(&workflow)
            .arg("--stations-path")
            .arg(&stations)
            .arg("--pools-path")
            .arg(boss_jobs::pools::platform_pools_path())
            .arg("--automations-path")
            .arg(boss_jobs::agents::automations::platform_automations_path())
            .output()
            .expect("actual seed executable")
    };
    async fn count(pool: &sqlx::PgPool, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(pool)
            .await
            .expect("count rows")
    }
    const KETTLES: &str = "SELECT count(*) FROM stations WHERE name = 'kettle'";

    boss_testing::write_file(&stations.join("kettle.toml"), &row("automation:nobody"));
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("[kettle]") && stderr.contains("`automation:nobody`"),
        "the refusal names the station and the automaton: {stderr}"
    );
    assert_eq!(count(&db.pool, KETTLES).await, 0, "no station written");
    assert_eq!(
        count(&db.pool, "SELECT count(*) FROM automation_actors").await,
        0,
        "refused before any publish: {stderr}"
    );

    // The control: a registered automaton seeds, kettle and all.
    boss_testing::write_file(
        &stations.join("kettle.toml"),
        &row("automation:gate-runner"),
    );
    let output = run();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(count(&db.pool, KETTLES).await, 1, "{stderr}");
}

fn spec(name: &str) -> StationSpec {
    StationSpec::draft(
        name,
        format!("Test {name}"),
        StationKind::Group,
        StationPredicate {
            kind: Some("ship-a-change".into()),
            ..Default::default()
        },
        chrono::Utc::now(),
    )
}

async fn outbox_kinds(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar("SELECT kind FROM event_outbox ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .expect("read outbox kinds")
}

async fn linked_station_versions(
    registry: &dyn StationRegistry,
    now: chrono::DateTime<chrono::Utc>,
) -> [LinkedStationVersion; 2] {
    let mut stations = [spec("pair-parent"), spec("pair-child")];
    stations[0].id = Some("pair-parent".into());
    stations[1].id = Some("pair-child".into());
    stations[1].parent = stations[0].id.clone();
    for station in &mut stations {
        station.mode = Some(StationMode::Standing);
        station.version = 1;
        registry
            .publish_declared(station.clone(), &author(), now)
            .await
            .unwrap();
        station.version = 2;
    }
    stations[1].empty_recheck_minutes = Some(7);
    stations.map(|declaration| LinkedStationVersion {
        declaration,
        expected_active_version: 1,
    })
}

async fn linked_active_versions(registry: &dyn StationRegistry) -> Vec<i32> {
    registry
        .list_active()
        .await
        .unwrap()
        .into_iter()
        .filter(|row| matches!(row.name.as_str(), "pair-parent" | "pair-child"))
        .map(|row| row.version)
        .collect()
}

#[tokio::test]
async fn linked_station_publication_judges_both_rows_in_memory() {
    let registry = InMemoryStations::new();
    let now = chrono::Utc::now();
    let changes = linked_station_versions(&registry, now).await;
    let verdict = registry
        .publish_linked_pair_judged(changes, &author(), now, &|proposed| {
            assert_eq!(proposed.len(), 2);
            assert!(proposed.iter().all(|row| row.version == 2));
            Err("injected final tree refusal".into())
        })
        .await;
    assert!(
        verdict
            .unwrap_err()
            .to_string()
            .contains("injected final tree refusal")
    );
    assert_eq!(linked_active_versions(&registry).await, vec![1, 1]);
    assert_eq!(registry.recorded_events().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_station_publication_rolls_back_a_failure_in_the_second_row() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();
    let changes = linked_station_versions(&registry, now).await;
    let before = outbox_kinds(&db).await;
    sqlx::raw_sql(
        "CREATE FUNCTION fail_linked_station() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.name = 'pair-child' AND NEW.version = 2 THEN
             RAISE EXCEPTION 'injected second station write failure';
           END IF;
           RETURN NEW;
         END
         $$;
         CREATE TRIGGER fail_linked_station BEFORE INSERT ON stations
         FOR EACH ROW EXECUTE FUNCTION fail_linked_station()",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let result = registry
        .publish_linked_pair_judged(changes, &author(), now, &|_| Ok(()))
        .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("injected second station write failure")
    );
    assert_eq!(linked_active_versions(&registry).await, vec![1, 1]);
    assert_eq!(outbox_kinds(&db).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn linked_station_publication_is_invisible_until_commit_and_replays_exactly_once() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();
    let changes = linked_station_versions(&registry, now).await;
    let before = outbox_kinds(&db).await;
    let retry = |rows: &[StationSpec; 2]| {
        (*rows).clone().map(|declaration| LinkedStationVersion {
            declaration,
            expected_active_version: 1,
        })
    };
    sqlx::raw_sql(
        "CREATE FUNCTION pause_linked_station() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.name = 'pair-child' AND NEW.version = 2 THEN
             PERFORM pg_advisory_xact_lock(325326, 2);
           END IF;
           RETURN NEW;
         END
         $$;
         CREATE TRIGGER pause_linked_station BEFORE INSERT ON stations
         FOR EACH ROW EXECUTE FUNCTION pause_linked_station()",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let mut pause = db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(325326, 2)")
        .execute(&mut *pause)
        .await
        .unwrap();
    let actor = author();
    let (published, (versions, events)) = tokio::join!(
        registry.publish_linked_pair_judged(changes, &actor, now, &|_| Ok(())),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_locks
                         WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
                           AND locktype = 'advisory' AND classid = 325326 AND objid = 2 AND NOT granted)",
                    )
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
                    if waiting {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("writer must reach the second station insert");
            let during = (
                linked_active_versions(&registry).await,
                outbox_kinds(&db).await,
            );
            pause.rollback().await.unwrap();
            during
        }
    );
    assert_eq!(versions, vec![1, 1]);
    assert_eq!(events, before);
    let published = published.unwrap();
    assert_eq!(linked_active_versions(&registry).await, vec![2, 2]);
    assert_eq!(
        registry
            .get_active("pair-child")
            .await
            .unwrap()
            .empty_recheck_minutes,
        Some(7)
    );
    let after = outbox_kinds(&db).await;
    assert_eq!(
        after[before.len()..],
        [STATION_PUBLISHED, STATION_PUBLISHED]
    );

    let replay = registry
        .publish_linked_pair_judged(retry(&published), &actor, now, &|_| {
            panic!("a retry of both exact committed rows has no new write to judge")
        })
        .await
        .unwrap();
    // The database keeps microseconds, so read its stored stamps as the
    // authority for the replay instead of comparing to the caller's now.
    for (stored, written) in replay.iter().zip(&published) {
        assert_eq!(*stored, registry.get_active(&written.name).await.unwrap());
        assert!(boss_jobs::bundle_seed::differing_fields(stored, written).is_empty());
    }
    assert_eq!(outbox_kinds(&db).await, after);

    let mut stale = retry(&published);
    stale[0].expected_active_version = 2;
    stale[0].declaration.version = 3;
    stale[1].declaration.version = 3;
    assert!(matches!(
        registry
            .publish_linked_pair_judged(stale, &actor, now, &|_| Ok(()))
            .await,
        Err(StationError::Conflict(_))
    ));
    assert_eq!(linked_active_versions(&registry).await, vec![2, 2]);
    assert_eq!(outbox_kinds(&db).await, after);
}

/// THE GUARDS OF A LINKED WRITE, each refused by name on both adapters
/// with nothing written (review cd013fa8 A1, backlog 58ee2187): each could
/// be deleted and the three tests above still passed. A station whose id
/// or parent moves, a version at or under one the lineage already holds in
/// any status, and an admission protocol no active workflow declares.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_publication_is_refused_by_each_of_its_guards() {
    type Edit = fn(&mut [LinkedStationVersion; 2]);
    let edits: [(&str, Edit); 4] = [
        ("station id or parent", |pair| {
            pair[0].declaration.id = Some("moved".into());
            pair[1].declaration.parent = Some("moved".into());
        }),
        ("station id or parent", |pair| {
            pair[0].declaration.parent = Some("elsewhere".into());
        }),
        ("no-such-protocol", |pair| {
            pair[1].declaration.admits_with = Some("no-such-protocol".into());
        }),
        // Last: it leaves a draft of the child at v2 in the lineage.
        ("pair-child", |_| {}),
    ];
    let db = TestDb::new().await;
    let memory = InMemoryStations::new().with_admission_workflows(std::sync::Arc::new(
        boss_jobs::registry::InMemoryWorkflows::for_fixture(),
    ));
    let postgres = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();
    for (adapter, registry) in [
        ("memory", &memory as &dyn StationRegistry),
        ("postgres", &postgres),
    ] {
        let pair = linked_station_versions(registry, now).await;
        let [parent, child] = pair.map(|change| change.declaration);
        for (i, (names, edit)) in edits.iter().enumerate() {
            if i + 1 == edits.len() {
                // The draft takes v2, the version the pair declares.
                registry
                    .create_draft(child.clone(), &author(), now)
                    .await
                    .unwrap();
            }
            let events = || async {
                match adapter {
                    "memory" => memory.recorded_events().len(),
                    _ => outbox_kinds(&db).await.len(),
                }
            };
            let before = events().await;
            let mut changes =
                [parent.clone(), child.clone()].map(|declaration| LinkedStationVersion {
                    declaration,
                    expected_active_version: 1,
                });
            edit(&mut changes);
            let refused = registry
                .publish_linked_pair_judged(changes, &author(), now, &|_| Ok(()))
                .await
                .expect_err(names);
            assert!(
                matches!(
                    refused,
                    StationError::Conflict(_) | StationError::Unviable(_)
                ) && format!("{refused:?}").contains(names),
                "{adapter}, {names}: {refused:?}"
            );
            assert_eq!(linked_active_versions(registry).await, vec![1, 1]);
            assert_eq!(events().await, before, "{adapter}, {names}");
        }
    }
}

/// The fourth guard (A1): the pair waits for a station write in flight and
/// hands its judge the row that write commits, so nothing lands between
/// the tree it was judged in and the tree it leaves.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_publication_waits_for_a_station_write_in_flight() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();
    let changes = linked_station_versions(&registry, now).await;
    let mut other = db.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO stations (name, version, status, title, kind, predicate, id, parent, mode)
         VALUES ('sidecar', 1, 'active', 'Sidecar', 'group',
                 '{\"tags_any\": [\"station:sidecar\"]}', 'sidecar', 'pair-parent', 'standing')",
    )
    .execute(&mut *other)
    .await
    .unwrap();
    let publication = tokio::spawn(async move {
        registry
            .publish_linked_pair_judged(changes, &author(), now, &|proposed| {
                if proposed.iter().any(|row| row.name == "sidecar") {
                    Ok(())
                } else {
                    Err("judged without the row in flight".into())
                }
            })
            .await
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'
               AND query LIKE 'LOCK TABLE stations%'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waiting > 0 || publication.is_finished() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the pair neither waited nor finished"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    other.commit().await.unwrap();
    publication
        .await
        .unwrap()
        .expect("the pair is judged with the sidecar in its tree");
}

/// An authored publish waits for a station write in flight too (backlog
/// 2e49ef93), so two rows that each fit a pool alone cannot both land and
/// overdraw it: the second is judged beside the first.
#[tokio::test(flavor = "multi_thread")]
async fn an_authored_publication_is_judged_beside_the_station_write_in_flight() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();
    registry
        .create_draft(spec("authored"), &author(), now)
        .await
        .unwrap();
    let mut other = db.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO stations (name, version, status, title, kind, predicate)
         VALUES ('sidecar', 1, 'active', 'Sidecar', 'group',
                 '{\"tags_any\": [\"station:sidecar\"]}')",
    )
    .execute(&mut *other)
    .await
    .unwrap();
    let landing = async {
        lock_waiters(&db, "stations", "ShareRowExclusiveLock", 1).await;
        other.commit().await.unwrap();
    };
    let who = author();
    let judge =
        |before: &[StationSpec], after: &[StationSpec], _: &[boss_jobs::pools::PoolSpec]| {
            let beside = |tree: &[StationSpec]| tree.iter().any(|row| row.name == "sidecar");
            if beside(before) && beside(after) {
                Err("judged beside the row in flight".to_string())
            } else {
                Ok(())
            }
        };
    let publishing = registry.publish_draft_judged("authored", 1, &who, now, &judge);
    let (published, ()) = tokio::join!(publishing, landing);
    let refused = published.unwrap_err();
    assert!(
        matches!(&refused, StationError::Conflict(why)
            if why.contains("judged beside the row in flight")),
        "{refused}"
    );
    assert!(registry.get_active("authored").await.is_err());
}

/// An equipment row's automaton and bays survive the Pg adapter, and
/// the table refuses what the viability lint refuses even to a write
/// that never passes a door (item 0a78f8f8, register entry
/// an-equipment-station-declares-its-bays): the deleted `batch` kind,
/// an equipment row with no bays, a generic row with bays.
#[tokio::test(flavor = "multi_thread")]
async fn an_equipment_row_round_trips_and_the_table_refuses_what_the_lint_refuses() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut row = spec("test-equipment");
    row.kind = StationKind::Equipment;
    row.automaton = Some("automation:gate-runner".into());
    row.bays = Some(3);

    // Backlog d0cf2cdc: the door reads `automation_actors`, so an
    // automaton spelled as an automation id but held by no row is
    // refused, naming it, and nothing goes active.
    let mut stray = row.clone();
    stray.automaton = Some("automation:nobody".into());
    registry
        .create_draft(stray.clone(), &author(), stray.created_at)
        .await
        .expect("a draft may name any automaton");
    let refused = registry
        .publish(&stray.name, &author(), stray.created_at)
        .await
        .expect_err("an unregistered automaton is refused");
    let StationError::Unviable(problems) = &refused else {
        panic!("refused as unviable, not {refused}");
    };
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].field, "automaton");
    assert!(
        problems[0].reason.contains("`automation:nobody`"),
        "{problems:?}"
    );
    assert!(
        registry.get_active(&row.name).await.is_err(),
        "nothing went active"
    );
    assert!(
        registry
            .registered_automatons(&stray)
            .await
            .expect("the registry reads")
            .is_empty(),
        "the dry run's read finds no row either"
    );

    // Registered, the same row publishes.
    boss_jobs::agents::PgAgents::new(db.pool.clone())
        .declare_automations(
            &[boss_jobs::agents::AutomationActor {
                id: "automation:gate-runner".into(),
                role: "platform-admin".into(),
                description: "Runs the gates".into(),
                signs_for: None,
                access_tier: None,
                station: None,
            }],
            &boss_core::publisher::EventStamp::new("jobs", author()),
        )
        .await
        .expect("declare the gate runner");
    assert_eq!(
        registry
            .registered_automatons(&row)
            .await
            .expect("the registry reads"),
        vec!["automation:gate-runner".to_string()]
    );
    registry
        .create_draft(row.clone(), &author(), row.created_at)
        .await
        .expect("draft an equipment row");
    registry
        .publish(&row.name, &author(), row.created_at)
        .await
        .expect("publish an equipment row");
    let read = registry.get_active(&row.name).await.expect("read it back");
    assert_eq!(
        (read.kind, read.automaton.as_deref(), read.bays),
        (
            StationKind::Equipment,
            Some("automation:gate-runner"),
            Some(3)
        )
    );

    for (kind, automaton, bays, why) in [
        ("batch", None, None, "the deleted kind"),
        (
            "equipment",
            Some("automation:gate-runner"),
            None,
            "equipment without bays",
        ),
        ("equipment", None, Some(1), "equipment without an automaton"),
        (
            "equipment",
            Some("emp-david"),
            Some(1),
            "a person as the automaton",
        ),
        (
            "equipment",
            Some("automation:gate-runner"),
            Some(0),
            "zero bays",
        ),
        ("group", None, Some(2), "a generic row with bays"),
        (
            "group",
            Some("automation:gate-runner"),
            None,
            "a generic row with an automaton",
        ),
    ] {
        let refused = sqlx::query(
            "INSERT INTO stations (name, version, status, title, kind, predicate, automaton, bays) \
             VALUES ('raw-write', 1, 'draft', 'Raw', $1, '{}'::jsonb, $2, $3)",
        )
        .bind(kind)
        .bind(automaton)
        .bind(bays)
        .execute(&db.pool)
        .await;
        assert!(refused.is_err(), "the table admitted {why}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn platform_seed_ships_the_sdlc_batch_stations() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());

    let active = registry.list_active().await.expect("list_active");
    let names: Vec<&str> = active.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "design-review",
            "loading-dock",
            "my-watchlist",
            "q.platform-admin.task",
            "repair"
        ],
        "the platform SDLC batch stations seed active, plus the one \
         per-actor row (per-employee stations stay tenant data; \
         `my-watchlist` needs no roster because @me binds at read time), \
         plus the one constraint queue authored over its projection \
         (20260915023614: a machine-owned proof is not a person's task)"
    );

    // The repair queue (migration 124, David's bb86d687): red trains,
    // held on a fact that lives on the STEP. Asserting the clause
    // rather than just the name — the row is only useful if it reads
    // the conductor's verdict where the conductor writes it.
    let repair = registry.get_active("repair").await.expect("repair row");
    assert_eq!(repair.predicate.kind.as_deref(), Some("pr-train"));
    let ci = repair.predicate.step.as_ref().expect("ci-step clause");
    assert_eq!(ci.slug.as_deref(), Some("ci"));
    assert_eq!(
        ci.metadata_equals.get("result"),
        Some(&"failing".to_string())
    );
    assert_eq!(
        repair.discipline,
        vec![boss_jobs::station_queue::DisciplineKey::Age],
        "age alone — every train carries the same priority, so ordering \
         by it first would sort by nothing and then by age"
    );

    let dock = registry.get_active("loading-dock").await.expect("dock row");
    // The migrations alone hold the dock as `group`: the one that
    // deleted `batch` (20261103234537) relabels every stored batch row
    // by the rule the log's reader uses, and the dock's `equipment` row
    // is the bundle's v5, published by the seed this database never ran.
    assert_eq!(dock.kind, StationKind::Group);
    assert_eq!((&dock.automaton, dock.bays), (&None, None));
    assert_eq!(dock.status, WorkflowStatus::Active);
    // The dockRows predicate, ported to data: parked cars only.
    assert_eq!(dock.predicate.kind.as_deref(), Some("ship-a-change"));
    assert_eq!(dock.predicate.metadata_present, vec!["branch".to_string()]);
    assert_eq!(dock.predicate.metadata_absent, vec!["train".to_string()]);
    assert!(dock.predicate.step.is_some(), "review-step clause present");
    assert_eq!(
        dock.discipline,
        boss_jobs::station_queue::default_discipline(),
        "priority, then age"
    );

    let review = registry
        .get_active("design-review")
        .await
        .expect("review row");
    // `design-doc`, not `design-doc-review`: a design doc IS a packet
    // now, so the queue holds the docs themselves rather than a review
    // Job opened per markdown file. The live cluster published this as
    // station v3 through the API and the tree's seed never learned;
    // 202609101900 converged it, because with the corpus panel deleted
    // this predicate is the whole page.
    assert_eq!(review.predicate.kind.as_deref(), Some("design-doc"));
}

/// The design-review station's page context round-trips through the
/// `stations.lens` column (138-station-lens.sql).
///
/// Pinned because this row is what `/it/design` draws its header and
/// panel set from, so a seed that fails to parse is a page with no
/// name. The panel keys are the renderers `DesignReviewPage` ships —
/// a key nothing renders is a declared panel that never appears, which
/// is exactly what this assertion caught on 2026-09-10: the seed said
/// `["rejections", "corpus"]` and the bundle shipped neither any
/// longer, both panels having gone with the markdown corpus they
/// rendered.
#[tokio::test(flavor = "multi_thread")]
async fn the_design_review_lens_round_trips() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());

    let review = registry
        .get_active("design-review")
        .await
        .expect("review row");
    let lens = review.lens.expect("the review queue declares a lens");
    assert_eq!(lens.title, "Design review");
    assert_eq!(
        lens.eyebrow.as_deref(),
        Some("System Model · Design review")
    );
    assert_eq!(
        lens.panels,
        vec!["queue".to_string()],
        "one panel, and it renders this station's own packets"
    );

    // A station no page renders reads back as "none declared" rather
    // than as an empty page.
    let dock = registry.get_active("loading-dock").await.expect("dock row");
    assert_eq!(dock.lens, None);
}

/// An authored lens carries through the write path: the seed is data,
/// and so is every row published after it.
#[tokio::test(flavor = "multi_thread")]
async fn an_authored_lens_survives_draft_and_publish() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();

    let mut authored = spec("night-review");
    authored.lens = Some(boss_jobs::StationLens {
        eyebrow: None,
        title: "Night review".into(),
        subtitle: Some("What came in after hours".into()),
        panels: vec!["queue".into()],
        with_steps: false,
    });
    let expected = authored.lens.clone();
    registry
        .create_draft(authored, &author(), now)
        .await
        .expect("draft");
    let published = registry
        .publish("night-review", &author(), now)
        .await
        .expect("publish");
    assert_eq!(published.lens, expected);
    let read_back = registry.get_active("night-review").await.expect("active");
    assert_eq!(read_back.lens, expected);
}

/// The seeded watchlist row survives the round trip through the
/// `stations` columns AND evaluates — the seed is only as good as the
/// Rust shape's ability to read it back, and this row is the first to
/// use both new pieces (the `@me` placeholder in the predicate JSONB,
/// the `terminal_window_days` column).
#[tokio::test(flavor = "multi_thread")]
async fn the_watchlist_row_round_trips_and_binds() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());

    let row = registry
        .get_active("my-watchlist")
        .await
        .expect("watchlist row");
    assert_eq!(row.kind, StationKind::Actor);
    assert_eq!(row.terminal_window_days, Some(14));
    assert_eq!(
        row.discipline,
        vec![boss_jobs::station_queue::DisciplineKey::Recency],
        "newest activity first — a watchlist is read, not pulled from"
    );
    assert!(
        row.predicate.binds_self(),
        "the stored predicate still carries the placeholder; binding \
         happens at the read edge, per request"
    );

    // And it binds: one row, a concrete queue per actor.
    let bound = row.bind_self(Some("emp-r")).expect("an actor binds");
    assert_eq!(
        bound.predicate.metadata_equals.get("submitted_by"),
        Some(&"emp-r".to_string())
    );
    assert_eq!(row.bind_self(None), None, "no actor, no queue");
}

/// The push-down the watchlist reads through — `metadata @> $1` in
/// `list_jobs`. Without it a per-actor station pages through the whole
/// company's newest packets to find one person's, so this is a
/// correctness test, not an optimization one.
#[tokio::test(flavor = "multi_thread")]
async fn metadata_containment_narrows_in_sql() {
    use boss_core::job::{Job, JobStatus, Priority, Subject};
    use boss_jobs::port::{JobFilter, JobsRepository};

    let db = TestDb::new().await;
    let jobs = boss_jobs::PgJobs::new(db.pool.clone());
    let today = chrono::Utc::now().date_naive();

    for who in ["emp-r", "emp-r", "emp-s"] {
        let mut j = Job::new(
            "user-feedback",
            Subject::new("custom", "/ux/jobs"),
            "filed",
            who,
            Priority::Standard,
            today,
        );
        j.status = JobStatus::Open;
        j.metadata = serde_json::json!({ "submitted_by": who });
        jobs.create_job(&j).await.expect("create");
    }

    let filter = JobFilter {
        metadata_contains: Some(serde_json::json!({ "submitted_by": "emp-r" })),
        ..Default::default()
    };
    let (rows, total) = jobs.list_jobs(&filter, 100, 0).await.expect("list");
    assert_eq!(rows.len(), 2);
    assert_eq!(total, 2, "the count query filters identically");
    assert!(rows.iter().all(|j| j.metadata["submitted_by"] == "emp-r"));

    // Absent filter is not a filter — the existing callers are
    // untouched by the new bind.
    let (all, _) = jobs
        .list_jobs(&JobFilter::default(), 100, 0)
        .await
        .expect("list all");
    assert_eq!(all.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn pg_writes_stage_their_events_in_the_outbox() {
    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();

    registry
        .create_draft(spec("night-dock"), &author(), now)
        .await
        .expect("draft");
    registry
        .publish("night-dock", &author(), now)
        .await
        .expect("publish");
    registry
        .retire("night-dock", &author(), now)
        .await
        .expect("retire");
    // Idempotent second retire: no row touched, nothing staged.
    registry
        .retire("night-dock", &author(), now)
        .await
        .expect("retire again");

    assert_eq!(
        outbox_kinds(&db).await,
        vec![
            STATION_DRAFT_SAVED.to_string(),
            STATION_PUBLISHED.to_string(),
            STATION_RETIRED.to_string(),
        ],
        "each registry write stages exactly one outbox row, in write order"
    );

    // Versioning against the seeded loading-dock row: a new draft
    // appends the NEXT version and publish demotes the one before it.
    //
    // The numbers are 3 and 2, not 2 and 1, because
    // 133-dock-wip-limit.sql seeds an active v2 carrying the WIP limit.
    // Written as next/previous relative to what the seed leaves active
    // so the next migration that versions this station does not have to
    // come back and edit arithmetic — the only thing this test is about
    // is that a draft appends and a publish demotes.
    let seeded = registry
        .get_active("loading-dock")
        .await
        .expect("seeded active dock");
    let next = seeded.version + 1;
    let draft = registry
        .create_draft(seeded.clone(), &author(), now)
        .await
        .expect("draft the next version");
    assert_eq!(draft.version, next);
    registry
        .publish("loading-dock", &author(), now)
        .await
        .expect("publish the next version");
    let previous = registry
        .get_version("loading-dock", seeded.version)
        .await
        .expect("previously active row");
    assert_eq!(previous.status, WorkflowStatus::Retired);
    let active = registry.get_active("loading-dock").await.expect("active");
    assert_eq!(active.version, next);
}

/// The migration that gave the dock its brake, run against the state it
/// was actually written FOR.
///
/// A scratch database exercises only the easy half: the schema loads in
/// order and the clause lands. The live cluster is the hard half — its
/// `loading-dock` was at version 3, published through the API with no
/// migration behind it, while this tree's migrations produce version 2.
/// That is exactly the divergence that made hardcoding a version number
/// wrong, and nothing else in the suite can see it. So this test
/// reproduces it: publish an un-clause'd row on top of the seeded one
/// the way a hand edit would, re-run the migration, and require it to
/// heal.
///
/// Third run asserts the guard, not politeness: `migrate.sh` applies a
/// file once, but the guard is what lets the INSERT compute
/// `max(version) + 1` without stacking a new version every time anyone
/// loads the directory.
#[tokio::test(flavor = "multi_thread")]
async fn the_dock_brake_migration_lands_on_a_hand_published_row() {
    const MIGRATION: &str = include_str!(
        "../../../../infra/postgres/schema/20260910201453-a-held-car-is-not-at-the-dock.sql"
    );
    /// The clause the row must carry, by the only definition that
    /// matters — what the evaluator parses out of the column.
    fn brake(spec: &StationSpec) -> Vec<String> {
        spec.predicate
            .step
            .as_ref()
            .map(|s| s.metadata_unmarked.clone())
            .unwrap_or_default()
    }

    // This deliberately replays 20260910201453, so retain the schema it
    // ran against. Normal loads apply it before the later column drop;
    // migrate.sh's ledger never replays it after that drop (d2cb38af).
    let db = TestDb::new_without(&["the-station-upstream-column-is-dropped"]).await;
    let registry = PgStations::new(db.pool.clone());
    let now = chrono::Utc::now();

    // The seed's own answer, from the ordered schema load.
    let seeded = registry
        .get_active("loading-dock")
        .await
        .expect("seeded active dock");
    assert_eq!(
        brake(&seeded),
        vec!["hold".to_string()],
        "the migration is in the schema directory, so a fresh database \
         must already hold the brake"
    );

    // Now the live cluster's shape: a later version published by hand
    // that knows nothing about the clause. A draft may not change what
    // enters a live station (2e49ef93), so it lands as a declared row.
    let mut by_hand = StationSpec::draft(
        "loading-dock",
        "Loading dock — parked ship-a-change cars",
        StationKind::Group,
        StationPredicate {
            kind: Some("ship-a-change".into()),
            status: Some(boss_core::job::JobStatus::Open),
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
        now,
    );
    by_hand.version = seeded.version + 1;
    let hand_published = registry
        .publish_declared(by_hand, &author(), now)
        .await
        .expect("publish it");
    assert!(brake(&hand_published).is_empty(), "the hazard is set up");

    sqlx::raw_sql(MIGRATION)
        .execute(&db.pool)
        .await
        .expect("the migration applies to a cluster with a hand-published row");
    let healed = registry
        .get_active("loading-dock")
        .await
        .expect("one active row after the migration");
    assert_eq!(
        brake(&healed),
        vec!["hold".to_string()],
        "the migration must carry the brake onto whatever version is active, \
         not onto a version number it guessed"
    );
    assert_eq!(
        healed.version,
        hand_published.version + 1,
        "the new version follows the row it superseded"
    );

    sqlx::raw_sql(MIGRATION)
        .execute(&db.pool)
        .await
        .expect("a second application is legal");
    let again = registry
        .get_active("loading-dock")
        .await
        .expect("still exactly one active row");
    assert_eq!(
        again.version, healed.version,
        "re-applying must be a no-op, or the guard is not guarding and every \
         load of this directory appends a version"
    );
}

async fn routing_draft_fixture(
    registry: &PgStations,
) -> boss_jobs::station_routes::StationRouteSet {
    use boss_jobs::station_routes::{StationRoute, StationRouteSet};

    for (name, parent) in [
        ("route-draft-parent", None),
        ("route-draft-child", Some("route-draft-parent")),
    ] {
        let mut row = spec(name);
        row.status = WorkflowStatus::Active;
        row.id = Some(name.into());
        row.parent = parent.map(str::to_owned);
        row.mode = Some(boss_jobs::StationMode::Standing);
        registry
            .publish_declared(row.clone(), &author(), row.created_at)
            .await
            .unwrap();
    }
    StationRouteSet {
        parent: "route-draft-parent".into(),
        version: 1,
        rules: vec![StationRoute {
            from: "route-draft-child".into(),
            outcome: "done".into(),
            to: "route-draft-child".into(),
            returns_as: None,
        }],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_routing_reader_refuses_a_simulated_publication() {
    use boss_core::partition::Partition;
    use boss_core::publisher::EventStamp;
    use boss_jobs::events::STATION_ROUTING_PUBLISHED;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", author());
    let mut draft = routing_draft_fixture(&registry).await;
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let publication = registry
        .publish_routing(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();
    assert_eq!(
        registry.live_routing(&draft.parent).await.unwrap(),
        Some((publication, draft.clone()))
    );

    // A legitimate archived draft cannot make a simulated publication live.
    draft.version += 1;
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let mut simulated = stamp.with_partition(Partition::Simulated).event(
        STATION_ROUTING_PUBLISHED,
        serde_json::json!({"parent": draft.parent, "version": draft.version, "draft_event": draft_event}),
    );
    simulated.id = uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_URL,
        format!("urn:boss:jobs:station-routing-published:{draft_event}").as_bytes(),
    );
    let mut tx = db.pool.begin().await.unwrap();
    boss_events::outbox::record_event_in_tx(&mut tx, &simulated)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(matches!(
        registry.live_routing(&draft.parent).await,
        Err(StationError::Storage(why)) if why.contains(&simulated.id.to_string())
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_live_routing_reader_refuses_two_receipts_for_the_newest_version() {
    use boss_core::publisher::EventStamp;
    use boss_jobs::events::STATION_ROUTING_PUBLISHED;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", author());
    let draft = routing_draft_fixture(&registry).await;
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let publication = registry
        .publish_routing(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();

    // A relay can leave identical copies in both stores temporarily.
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload FROM event_outbox WHERE event_id = $1",
    )
    .bind(publication)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        registry.live_routing(&draft.parent).await.unwrap(),
        Some((publication, draft.clone()))
    );

    let conflicting = stamp.event(
        STATION_ROUTING_PUBLISHED,
        serde_json::json!({"parent": draft.parent, "version": draft.version, "draft_event": draft_event}),
    );
    let mut tx = db.pool.begin().await.unwrap();
    boss_events::outbox::record_event_in_tx(&mut tx, &conflicting)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(matches!(
        registry.live_routing(&draft.parent).await,
        Err(StationError::Storage(why)) if why.contains(&draft.parent) && why.contains("v1")
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn live_routing_blocks_station_retirement_until_replaced() {
    use boss_core::publisher::EventStamp;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", author());
    let now = chrono::Utc::now();
    let mut draft = routing_draft_fixture(&registry).await;
    let mut target = spec("route-draft-target");
    target.status = WorkflowStatus::Active;
    target.id = Some(target.name.clone());
    target.parent = Some(draft.parent.clone());
    target.mode = Some(boss_jobs::StationMode::Standing);
    registry
        .publish_declared(target, &author(), now)
        .await
        .unwrap();
    draft.rules[0].to = "route-draft-target".into();

    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let live_event = registry
        .publish_routing(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();
    sqlx::query(
        "WITH delivered AS (
             DELETE FROM event_outbox WHERE event_id = $1
             RETURNING event_id, timestamp, source, kind, payload
         )
         INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload FROM delivered",
    )
    .bind(live_event)
    .execute(&db.pool)
    .await
    .unwrap();

    // A new station version can move without rewriting the old
    // parent's immutable route set. The stable destination still counts.
    let mut new_parent = spec("route-draft-new-parent");
    new_parent.status = WorkflowStatus::Active;
    new_parent.id = Some(new_parent.name.clone());
    new_parent.mode = Some(boss_jobs::StationMode::Standing);
    registry
        .publish_declared(new_parent, &author(), now)
        .await
        .unwrap();
    let mut moved = registry.get_active("route-draft-target").await.unwrap();
    moved.version += 1;
    moved.parent = Some("route-draft-new-parent".into());
    registry
        .publish_declared(moved, &author(), now)
        .await
        .unwrap();

    let mut replacement = draft.clone();
    replacement.version += 1;
    replacement.rules.clear();
    let replacement_event = registry
        .stage_routing_draft(&replacement, &stamp)
        .await
        .unwrap();
    let before = outbox_kinds(&db).await;
    for name in [
        "route-draft-target",
        "route-draft-child",
        "route-draft-parent",
    ] {
        let refusal = registry.retire(name, &author(), now).await;
        assert!(
            matches!(refusal, Err(StationError::Conflict(ref why))
                if why.contains(name)
                    && why.contains("route-draft-parent")
                    && why.contains("v1")
                    && why.contains("done")),
            "the served rule still names {name}: {refusal:?}"
        );
        registry.get_active(name).await.unwrap();
    }
    assert_eq!(outbox_kinds(&db).await, before);

    registry
        .publish_routing(
            &replacement.parent,
            replacement.version,
            replacement_event,
            &stamp,
        )
        .await
        .unwrap();
    for name in [
        "route-draft-target",
        "route-draft-child",
        "route-draft-parent",
    ] {
        registry.retire(name, &author(), now).await.unwrap();
        assert!(matches!(
            registry.get_active(name).await,
            Err(StationError::NotFound(_))
        ));
    }
}

/// One publication marker the live reader cannot read refuses EVERY
/// retirement, whichever parent it sits on, so the refusal has to name
/// the station it stopped and the parent it stopped on, not only the
/// marker (backlog ed8edb17).
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_publication_refuses_retirement_naming_the_station_and_its_parent() {
    use boss_core::partition::Partition;
    use boss_core::publisher::EventStamp;
    use boss_jobs::events::STATION_ROUTING_PUBLISHED;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let stamp = EventStamp::new("jobs", author());
    let now = chrono::Utc::now();
    let draft = routing_draft_fixture(&registry).await;
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    registry
        .publish_routing(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();

    // No route names this station, so only the markers below stop it.
    let name = "route-draft-bystander";
    let mut bystander = spec(name);
    bystander.status = WorkflowStatus::Active;
    bystander.id = Some(name.into());
    bystander.mode = Some(boss_jobs::StationMode::Standing);
    registry
        .publish_declared(bystander, &author(), now)
        .await
        .unwrap();

    let parent = draft.parent.as_str();
    let simulated = stamp.clone().with_partition(Partition::Simulated);
    let marker = |stamp: &EventStamp, payload| stamp.event(STATION_ROUTING_PUBLISHED, payload);
    for (case, event, names) in [
        (
            "simulated",
            marker(
                &simulated,
                serde_json::json!({"parent": parent, "version": 2, "draft_event": draft_event}),
            ),
            vec![parent, "conflicts with the record"],
        ),
        (
            "competing",
            marker(
                &stamp,
                serde_json::json!({"parent": parent, "version": 1, "draft_event": draft_event}),
            ),
            vec![parent, "competing publication receipts"],
        ),
        // A missing version sorts ahead of the readable v1 and is refused.
        // Sorting it last would serve v1 and let the retirement through.
        (
            "versionless",
            marker(
                &stamp,
                serde_json::json!({"parent": parent, "draft_event": draft_event}),
            ),
            vec![parent, "has no version"],
        ),
        (
            "parentless",
            marker(
                &stamp,
                serde_json::json!({"version": 1, "draft_event": draft_event}),
            ),
            vec!["no valid parent id"],
        ),
    ] {
        let mut tx = db.pool.begin().await.unwrap();
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let before = outbox_kinds(&db).await;

        let refusal = registry.retire(name, &author(), now).await;
        let Err(StationError::Storage(why)) = &refusal else {
            panic!("{case}: an unreadable publication is a storage refusal: {refusal:?}");
        };
        for expected in names {
            assert!(why.contains(expected), "{case} names {expected:?}: {why}");
        }
        assert!(
            why.contains(&format!("cannot retire station `{name}`")),
            "{case} names the station it refused: {why}"
        );
        registry.get_active(name).await.unwrap();
        assert_eq!(outbox_kinds(&db).await, before, "{case}");

        sqlx::query("DELETE FROM event_outbox WHERE event_id = $1")
            .bind(event.id)
            .execute(&db.pool)
            .await
            .unwrap();
    }

    // Control: without a marker the same station retires.
    registry.retire(name, &author(), now).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn station_retirement_and_route_publication_cannot_both_commit() {
    use boss_core::publisher::EventStamp;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let author = author();
    let stamp = EventStamp::new("jobs", author.clone());
    let draft = routing_draft_fixture(&registry).await;
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let target = draft.rules[0].to.as_str();

    // Hold the first at its event append, its reference check made, until
    // the second waits for it: they take turns on `stations` (backlog
    // 0287007a), so the second must judge what the first commits.
    let mut barrier = db.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let release = async {
        sessions_waiting_for_a_lock(&db, 2).await;
        barrier.rollback().await.unwrap();
    };

    let (published, retired, ()) = tokio::join!(
        registry.publish_routing(&draft.parent, draft.version, draft_event, &stamp),
        registry.retire(target, &author, chrono::Utc::now()),
        release,
    );
    let live = registry.live_routing(&draft.parent).await.unwrap();
    let station = registry.get_active(target).await;
    match (published, retired) {
        (Ok(receipt), Err(_)) => {
            assert_eq!(live, Some((receipt, draft)));
            assert!(station.is_ok());
        }
        (Err(_), Ok(())) => {
            assert!(live.is_none());
            assert!(matches!(station, Err(StationError::NotFound(_))));
        }
        outcomes => panic!("expected one committed operation, saw {outcomes:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn routing_draft_door_requires_an_admin_seat_and_workflow_update() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    use boss_core::publisher::DomainPublisher;
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::role_reader::RegistryRoles;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope, UserOverride};
    use boss_testing::{RecordingEventBus, TestRequest};

    let db = TestDb::new().await;
    let registry = Arc::new(PgStations::new(db.pool.clone()));
    let draft = routing_draft_fixture(&registry).await;
    let roles = RegistryRoles::from_sources(
        serde_json::json!({"total": 1, "data": [
            {"id": "agent-codex", "role": "platform-admin", "aliases": ["codex@example.test"]}
        ]}),
        serde_json::json!({"total": 1, "data": [
            {"id": "automation:jobs", "role": "platform-admin"}
        ]}),
        serde_json::json!([
            {"id": "emp-cto", "role": "platform-admin", "status": "active"},
            {"id": "emp-editor", "role": "workflow-editor", "status": "active"},
            {"id": "emp-denied", "role": "platform-admin", "status": "active"}
        ]),
    )
    .unwrap();
    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        stations: Some(registry.clone()),
        routing_draft_roles: Some(Arc::new(roles)),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow(
                        "platform-admin",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .allow("reader", Action::Read, Resource::workflow(), Scope::All)
                    .allow(
                        "workflow-editor",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .with_override(UserOverride {
                        id: "routing-draft-denial".into(),
                        user_id: "emp-denied".into(),
                        action: Action::Update,
                        resource: Resource::workflow(),
                        scope: Scope::None,
                        reason: "fixture denies routing draft writes".into(),
                        expires_at: None,
                    })
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    const TEST_MACHINE_TOKEN: &str = "stations-pg-routing-draft-fixture";
    let app = gated(
        app,
        Arc::new(MachineGate::new(
            "jobs",
            &[],
            // The write door still needs a verified token in report mode.
            Reading::new(
                Mode::Report,
                Slots::new(Some(TEST_MACHINE_TOKEN.into()), None, None),
            ),
        )),
    );
    let stage = || {
        TestRequest::post("/api/stations/routing-drafts")
            .header(boss_core::machine_token::HEADER, TEST_MACHINE_TOKEN)
            .json(&draft)
    };

    TestRequest::post("/api/stations/routing-drafts")
        .as_user("agent-codex", "platform-admin")
        .json(&draft)
        .send(&app)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    let before = outbox_kinds(&db).await;
    for (seat, asserted_role) in [
        ("emp-editor", "workflow-editor"),
        ("emp-editor", "platform-admin"),
        ("emp-denied", "platform-admin"),
        ("agent-unregistered", "platform-admin"),
        ("automation:jobs", "platform-admin"),
        ("anonymous", "platform-admin"),
    ] {
        stage()
            .as_user(seat, asserted_role)
            .send(&app)
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }
    assert_eq!(outbox_kinds(&db).await, before);
    assert_eq!(
        registry
            .get_routing_draft(&draft.parent, draft.version)
            .await
            .unwrap(),
        None
    );

    let mut receipts = Vec::new();
    for seat in ["codex@example.test", "emp-cto"] {
        let response = stage().as_user(seat, "reader").send(&app).await;
        response.assert_status(StatusCode::OK);
        let body: serde_json::Value = response.assert_json();
        assert_eq!(body["state"], "draft");
        receipts.push(serde_json::from_value::<uuid::Uuid>(body["event_id"].clone()).unwrap());
    }
    assert_eq!(receipts[0], receipts[1]);
    let actor: String =
        sqlx::query_scalar("SELECT payload->>'_actor' FROM event_outbox WHERE event_id = $1")
            .bind(receipts[0])
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(actor, "agent-codex");
    assert_eq!(
        registry
            .get_routing_draft(&draft.parent, draft.version)
            .await
            .unwrap(),
        Some(draft)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_routing_draft_stages_return_the_recorded_version() {
    use boss_core::publisher::EventStamp;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut draft = routing_draft_fixture(&registry).await;
    let registry: &dyn StationRegistry = &registry;
    let stamp = EventStamp::new("jobs", author());
    for (same_version, same_declaration) in [(true, true), (true, false), (false, true)] {
        let mut competing = draft.clone();
        if !same_version {
            competing.version += 1;
        }
        if !same_declaration {
            competing.rules[0].outcome = "held".into();
        }
        // Both transactions read their version as absent before either can
        // insert. SHARE allows those reads and blocks the outbox writes.
        let mut blocker = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let unblock_writes = async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let waiting: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM pg_locks
                         WHERE relation = 'event_outbox'::regclass
                           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                           AND mode = 'RowExclusiveLock' AND NOT granted",
                    )
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
                    if waiting == 2 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("both writers should reach the outbox while the version is absent");
            blocker.commit().await.unwrap();
        };
        let (first, second, ()) = tokio::join!(
            registry.stage_routing_draft(&draft, &stamp),
            registry.stage_routing_draft(&competing, &stamp),
            unblock_writes,
        );
        if !same_version {
            let first = first.expect("the first independent draft must stage");
            let second = second.expect("the second independent draft must stage");
            assert_ne!(first, second);
            for (receipt, expected) in [(first, &draft), (second, &competing)] {
                assert_eq!(
                    registry
                        .get_routing_draft(&expected.parent, expected.version)
                        .await
                        .unwrap()
                        .as_ref(),
                    Some(expected)
                );
                let events: i64 =
                    sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE event_id = $1")
                        .bind(receipt)
                        .fetch_one(&db.pool)
                        .await
                        .unwrap();
                assert_eq!(events, 1, "each distinct draft stages one event");
            }
            continue;
        }
        let (receipt, expected) = match (same_declaration, first, second) {
            (true, Ok(first), Ok(second)) => {
                assert_eq!(first, second);
                (first, &draft)
            }
            (false, Ok(id), Err(StationError::Conflict(_))) => (id, &draft),
            (false, Err(StationError::Conflict(_)), Ok(id)) => (id, &competing),
            (_, first, second) => panic!("unexpected stage results: {first:?}, {second:?}"),
        };
        assert_eq!(
            registry
                .get_routing_draft(&draft.parent, draft.version)
                .await
                .unwrap()
                .as_ref(),
            Some(expected)
        );
        let events: i64 =
            sqlx::query_scalar("SELECT count(*) FROM event_outbox WHERE event_id = $1")
                .bind(receipt)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            events, 1,
            "only the winning declaration may append an event"
        );
        draft.version += 1;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn route_drafts_are_validated_and_append_by_parent_version() {
    use boss_core::publisher::EventStamp;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let draft = routing_draft_fixture(&registry).await;
    let registry: &dyn StationRegistry = &registry;
    let stamp = EventStamp::new("jobs", author());
    let receipt = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    assert_eq!(
        registry.get_routing_draft(&draft.parent, 1).await.unwrap(),
        Some(draft.clone())
    );
    assert_eq!(
        registry.stage_routing_draft(&draft, &stamp).await.unwrap(),
        receipt
    );
    let mut revised = draft.clone();
    revised.rules[0].outcome = "held".into();
    assert!(matches!(
        registry.stage_routing_draft(&revised, &stamp).await,
        Err(StationError::Conflict(_))
    ));
    revised.version = 2;
    revised.rules[0].to = "absent".into();
    assert!(matches!(
        registry.stage_routing_draft(&revised, &stamp).await,
        Err(StationError::Invalid(_))
    ));
    assert_eq!(
        registry.get_routing_draft(&draft.parent, 2).await.unwrap(),
        None
    );
    revised.rules[0].to = "route-draft-child".into();
    let next = registry
        .stage_routing_draft(&revised, &stamp)
        .await
        .unwrap();
    assert_ne!(next, receipt);

    let events: Vec<(uuid::Uuid, String, serde_json::Value)> = sqlx::query_as(
        "SELECT event_id, kind, payload FROM event_outbox
         WHERE event_id = ANY($1) ORDER BY id",
    )
    .bind(vec![receipt, next])
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 2);
    for ((id, kind, payload), (expected_id, expected)) in
        events.into_iter().zip([(receipt, draft), (next, revised)])
    {
        assert_eq!(id, expected_id);
        assert_eq!(kind, "jobs.station.routing_draft_saved");
        assert_eq!(
            payload["declaration"],
            serde_json::to_value(expected).unwrap()
        );
    }

    // The relay's audit copy becomes the only record after retention.
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload
         FROM event_outbox WHERE event_id = $1",
    )
    .bind(receipt)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM event_outbox WHERE event_id = $1")
        .bind(receipt)
        .execute(&db.pool)
        .await
        .unwrap();
    let archived = registry
        .get_routing_draft("route-draft-parent", 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        registry
            .stage_routing_draft(&archived, &stamp)
            .await
            .unwrap(),
        receipt
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE event_id = $1")
        .bind(receipt)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn routing_publication_preparation_uses_the_exact_draft_and_current_destination() {
    use boss_core::publisher::EventStamp;
    use boss_jobs::stations::StationTrustBoundary;

    let db = TestDb::new().await;
    let pg = PgStations::new(db.pool.clone());
    let mut draft = routing_draft_fixture(&pg).await;
    let registry: &dyn StationRegistry = &pg;
    let name = "route-draft-destination";
    let now = chrono::Utc::now();
    let mut destination = spec(name);
    destination.id = Some(name.into());
    destination.parent = Some(draft.parent.clone());
    destination.mode = Some(boss_jobs::StationMode::Standing);
    registry
        .publish_declared(destination, &author(), now)
        .await
        .unwrap();
    draft.rules[0].to = name.into();
    let stamp = EventStamp::new("jobs", author());
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let mut other = draft.clone();
    other.version += 1;
    other.rules[0].outcome = "other".into();
    registry.stage_routing_draft(&other, &stamp).await.unwrap();

    let prepared = registry
        .prepare_routing_publication(&draft.parent, draft.version)
        .await
        .unwrap();
    assert_eq!(prepared.draft, draft);
    assert_eq!(prepared.draft_event, draft_event);
    assert!(prepared.protected_destinations.is_empty());
    assert!(matches!(
        registry.prepare_routing_publication(&draft.parent, 3).await,
        Err(StationError::NotFound(_))
    ));

    let mut destination = registry.get_active(name).await.unwrap();
    destination.version += 1;
    destination.trust_boundary = Some(StationTrustBoundary::Money);
    registry
        .publish_declared(destination, &author(), now)
        .await
        .unwrap();

    let before = outbox_kinds(&db).await;
    let prepared = registry
        .prepare_routing_publication(&draft.parent, draft.version)
        .await
        .unwrap();
    assert_eq!(prepared.draft, draft);
    assert_eq!(prepared.draft_event, draft_event);
    assert_eq!(
        prepared.protected_destinations,
        std::collections::BTreeMap::from([(name.to_owned(), StationTrustBoundary::Money)])
    );
    assert_eq!(outbox_kinds(&db).await, before);

    registry.retire(name, &author(), now).await.unwrap();
    assert!(matches!(
        registry
            .prepare_routing_publication(&draft.parent, draft.version)
            .await,
        Err(StationError::Invalid(message)) if message.contains(name)
    ));
    assert_eq!(
        registry
            .get_routing_draft(&draft.parent, draft.version)
            .await
            .unwrap(),
        Some(draft)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn held_routing_publication_revalidates_the_exact_draft_and_records_once() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::publisher::{DomainPublisher, EventStamp};
    use boss_jobs::http::{JobsApiState, router};
    use boss_jobs::stations::StationTrustBoundary;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use boss_testing::{RecordingEventBus, TestRequest};

    let db = TestDb::new().await;
    let registry = Arc::new(PgStations::new(db.pool.clone()));
    let draft = routing_draft_fixture(&registry).await;
    let stamp = EventStamp::new("jobs", author());
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let mut next = draft.clone();
    next.version += 1;
    let next_event = registry.stage_routing_draft(&next, &stamp).await.unwrap();
    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        stations: Some(registry.clone()),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow(
                        "platform-admin",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .allow("reader", Action::Read, Resource::workflow(), Scope::All)
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let hold = |version, id| {
        TestRequest::post(format!(
            "/api/stations/routing-drafts/{}/{version}/hold",
            draft.parent
        ))
        .json(&serde_json::json!({"draft_event": id}))
    };
    let publish = |version, id| hold(version, id).as_user("emp-cto", "platform-admin");
    let before = outbox_kinds(&db).await;
    hold(draft.version, draft_event)
        .as_user("emp-reader", "reader")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
    publish(draft.version, next_event)
        .send(&app)
        .await
        .assert_status(StatusCode::CONFLICT);
    publish(draft.version, draft_event)
        .send(&app)
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(outbox_kinds(&db).await, before);

    let name = &draft.rules[0].to;
    let now = chrono::Utc::now();
    let mut destination = registry.get_active(name).await.unwrap();
    destination.version += 1;
    destination.trust_boundary = Some(StationTrustBoundary::Money);
    registry
        .publish_declared(destination, &author(), now)
        .await
        .unwrap();
    let before = outbox_kinds(&db).await;
    let (first, retry) = tokio::join!(
        publish(draft.version, draft_event).send(&app),
        publish(draft.version, draft_event).send(&app),
    );
    first.assert_status(StatusCode::OK);
    retry.assert_status(StatusCode::OK);
    let receipt: serde_json::Value = first.assert_json();
    let retried: serde_json::Value = retry.assert_json();
    assert_eq!(retried, receipt);
    assert_eq!(receipt["state"], "held");
    let event_id: uuid::Uuid = serde_json::from_value(receipt["event_id"].clone()).unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE event_id = $1 AND kind = 'jobs.station.routing_publication_held'",
    )
    .bind(event_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(payload["draft_event"], serde_json::json!(draft_event));
    assert_eq!(
        payload["protected_destinations"],
        serde_json::json!({name: "money"})
    );
    assert_eq!(payload["_actor"], "emp-cto");
    let mut expected = before;
    expected.push("jobs.station.routing_publication_held".into());
    assert_eq!(outbox_kinds(&db).await, expected);

    registry.retire(name, &author(), now).await.unwrap();
    // The audit record carries the held receipt after outbox retention.
    sqlx::query(
        "WITH delivered AS (
             DELETE FROM event_outbox WHERE event_id = $1
             RETURNING event_id, timestamp, source, kind, payload
         )
         INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload FROM delivered",
    )
    .bind(event_id)
    .execute(&db.pool)
    .await
    .unwrap();
    let before = outbox_kinds(&db).await;
    publish(next.version, next_event)
        .send(&app)
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    let historical = publish(draft.version, draft_event).send(&app).await;
    historical.assert_status(StatusCode::OK);
    assert_eq!(historical.assert_json::<serde_json::Value>(), receipt);
    assert_eq!(outbox_kinds(&db).await, before);
}

/// The publish answer names packets only to a seat whose REGISTERED role
/// reads every packet, whatever role it asserts, and says so otherwise;
/// a read that fails is said too. The set is live each time (e8ff389d).
#[tokio::test(flavor = "multi_thread")]
async fn who_stands_there_is_told_only_to_a_seat_that_reads_every_packet() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    use boss_core::publisher::{DomainPublisher, EventStamp};
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::role_reader::RegistryRoles;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use boss_testing::{RecordingEventBus, TestRequest};

    const TOKEN: &str = "stations-pg-standing-read-fixture";
    let shut = TestDb::new().await;
    shut.pool.close().await;
    // The role that reads packets, and the field the answer then holds.
    for (reads_jobs, answers) in [
        ("all-reader", "withheld"),
        ("platform-admin", "read_failed"),
    ] {
        let db = TestDb::new().await;
        let registry = Arc::new(PgStations::new(db.pool.clone()));
        let draft = routing_draft_fixture(&registry).await;
        let event = registry
            .stage_routing_draft(&draft, &EventStamp::new("jobs", author()))
            .await
            .unwrap();
        let roles = RegistryRoles::from_sources(
            serde_json::json!({"total": 0, "data": []}),
            serde_json::json!({"total": 0, "data": []}),
            serde_json::json!([{"id": "emp-cto", "role": "platform-admin", "status": "active"}]),
        )
        .unwrap();
        let bus = RecordingEventBus::new();
        let policy = FakePolicyClient::builder()
            .allow(
                "platform-admin",
                Action::Update,
                Resource::workflow(),
                Scope::All,
            )
            .allow(reads_jobs, Action::Read, Resource::job(), Scope::All)
            .build();
        let app = gated(
            router(JobsApiState {
                stations: Some(registry.clone()),
                routing_draft_roles: Some(Arc::new(roles)),
                ..JobsApiState::minimal(
                    Arc::new(boss_jobs::PgJobs::new(shut.pool.clone())),
                    bus.clone(),
                    DomainPublisher::new(bus, "jobs"),
                    Arc::new(policy),
                    Arc::new(boss_clock_client::WallClockClient),
                )
            }),
            Arc::new(MachineGate::new(
                "jobs",
                &[],
                Reading::new(Mode::Report, Slots::new(Some(TOKEN.into()), None, None)),
            )),
        );
        let response = TestRequest::post(format!(
            "/api/stations/routing-drafts/{}/{}/publish",
            draft.parent, draft.version
        ))
        .header(boss_core::machine_token::HEADER, TOKEN)
        .json(&serde_json::json!({"draft_event": event}))
        .as_user("emp-cto", "all-reader")
        .send(&app)
        .await;
        response.assert_status(StatusCode::OK);
        let receipt: serde_json::Value = response.assert_json();
        assert_eq!(receipt["state"], "live");
        let told = receipt["standing_without_route"].as_object().unwrap();
        assert_eq!(told.keys().collect::<Vec<_>>(), [answers], "{told:?}");
        assert!(
            registry
                .live_routing(&draft.parent)
                .await
                .unwrap()
                .is_some()
        );
    }
}

/// aae79d4d: a platform-admin seat publishes an ordinary parent route set
/// and it goes live; the parent serves its live set, a stale or older
/// version cannot replace it, and a set naming a protected destination is
/// refused here, because only David's release may activate it.
#[tokio::test(flavor = "multi_thread")]
async fn an_admin_seat_publishes_ordinary_parent_routes_and_they_go_live() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::machine_gate::{MachineGate, Mode, Reading, Slots, gated};
    use boss_core::publisher::{DomainPublisher, EventStamp};
    use boss_jobs::http::{JobsApiState, router};
    use boss_jobs::stations::StationTrustBoundary;
    use boss_policy_client::role_reader::RegistryRoles;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use boss_testing::{RecordingEventBus, TestRequest};

    let db = TestDb::new().await;
    let registry = Arc::new(PgStations::new(db.pool.clone()));
    let draft = routing_draft_fixture(&registry).await;
    let stamp = EventStamp::new("jobs", author());
    let mut drafts = Vec::new();
    for version in 1..=3 {
        let mut next = draft.clone();
        next.version = version;
        let event = registry.stage_routing_draft(&next, &stamp).await.unwrap();
        drafts.push((next, event));
    }
    let roles = RegistryRoles::from_sources(
        serde_json::json!({"total": 1, "data": [
            {"id": "agent-codex", "role": "platform-admin", "aliases": ["codex@example.test"]}
        ]}),
        serde_json::json!({"total": 0, "data": []}),
        serde_json::json!([
            {"id": "emp-cto", "role": "platform-admin", "status": "active"},
            {"id": "emp-editor", "role": "workflow-editor", "status": "active"}
        ]),
    )
    .unwrap();
    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        stations: Some(registry.clone()),
        routing_draft_roles: Some(Arc::new(roles)),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow(
                        "platform-admin",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                    .allow("reader", Action::Read, Resource::workflow(), Scope::All)
                    .allow(
                        "workflow-editor",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    const TEST_MACHINE_TOKEN: &str = "stations-pg-routing-publish-fixture";
    let app = gated(
        app,
        Arc::new(MachineGate::new(
            "jobs",
            &[],
            Reading::new(
                Mode::Report,
                Slots::new(Some(TEST_MACHINE_TOKEN.into()), None, None),
            ),
        )),
    );
    let parent = draft.parent.clone();
    let publish = |version: i32, id: uuid::Uuid| {
        TestRequest::post(format!(
            "/api/stations/routing-drafts/{parent}/{version}/publish"
        ))
        .header(boss_core::machine_token::HEADER, TEST_MACHINE_TOKEN)
        .json(&serde_json::json!({"draft_event": id}))
    };
    let live = || {
        let (app, parent) = (&app, &parent);
        async move {
            let response = TestRequest::get(format!("/api/stations/{parent}/routes"))
                .as_user("emp-reader", "reader")
                .send(app)
                .await;
            response.assert_status(StatusCode::OK);
            response.assert_json::<serde_json::Value>()
        }
    };

    // Before any publish the parent says it has no live routes.
    let before = live().await;
    assert_eq!(before["parent"], serde_json::json!(parent));
    assert_eq!(before["live"], serde_json::Value::Null);

    // Only a registered platform-admin seat over verified ingress publishes.
    let (v1, v1_event) = drafts[0].clone();
    let outbox = outbox_kinds(&db).await;
    TestRequest::post(format!("/api/stations/routing-drafts/{parent}/1/publish"))
        .as_user("agent-codex", "platform-admin")
        .json(&serde_json::json!({"draft_event": v1_event}))
        .send(&app)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    for (seat, asserted_role) in [
        ("emp-editor", "workflow-editor"),
        ("emp-editor", "platform-admin"),
        ("agent-unregistered", "platform-admin"),
        ("anonymous", "platform-admin"),
    ] {
        publish(1, v1_event)
            .as_user(seat, asserted_role)
            .send(&app)
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }
    // The draft event must be the exact one for this parent and version.
    publish(1, drafts[1].1)
        .as_user("emp-cto", "reader")
        .send(&app)
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(outbox_kinds(&db).await, outbox);
    assert_eq!(live().await["live"], serde_json::Value::Null);

    // An agent seat publishes v1; a concurrent retry by another admin
    // returns the one receipt, and v1 is live.
    let (first, retry) = tokio::join!(
        publish(1, v1_event)
            .as_user("codex@example.test", "reader")
            .send(&app),
        publish(1, v1_event).as_user("emp-cto", "reader").send(&app),
    );
    first.assert_status(StatusCode::OK);
    retry.assert_status(StatusCode::OK);
    let receipt: serde_json::Value = first.assert_json();
    assert_eq!(retry.assert_json::<serde_json::Value>(), receipt);
    assert_eq!(receipt["state"], "live");
    // The answer names the packets already standing at the parent with no
    // route (design a46cd727 point 4); this repository holds no frames.
    assert_eq!(
        receipt["standing_without_route"],
        serde_json::json!({"packets": [], "total": 0, "read_whole": true})
    );
    let mut expected = outbox.clone();
    expected.push("jobs.station.routing_published".into());
    assert_eq!(outbox_kinds(&db).await, expected);
    let event_id: uuid::Uuid = serde_json::from_value(receipt["event_id"].clone()).unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE event_id = $1 AND kind = 'jobs.station.routing_published'",
    )
    .bind(event_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(payload["draft_event"], serde_json::json!(v1_event));
    // The two publishes race, and either seat may commit first: train
    // c9ebccec (2026-12-07, red-train item 74e1afbf) saw emp-cto win under
    // a 2 s io stall and this line, which pinned agent-codex, went red. What
    // holds whichever wins is that ONE event names ONE of the two admin
    // seats, and the loser got that same receipt (asserted above).
    let actor = payload["_actor"].as_str().unwrap_or_default();
    assert!(
        ["agent-codex", "emp-cto"].contains(&actor),
        "the routing event names a seat that published: {actor:?}"
    );
    let served = live().await;
    assert_eq!(served["live"], serde_json::to_value(&v1).unwrap());
    assert_eq!(served["event_id"], serde_json::json!(event_id));

    // A newer version replaces it; an older one cannot come back.
    publish(3, drafts[2].1)
        .as_user("emp-cto", "reader")
        .send(&app)
        .await
        .assert_status(StatusCode::OK);
    assert_eq!(live().await["live"]["version"], 3);
    let response = publish(2, drafts[1].1)
        .as_user("emp-cto", "reader")
        .send(&app)
        .await;
    response.assert_status(StatusCode::CONFLICT);
    assert!(
        response.body_text().contains("v3 is live"),
        "{}",
        response.body_text()
    );
    assert_eq!(live().await["live"]["version"], 3);

    // A set routing into a protected destination is refused here, naming
    // the destination: only David's release may activate it.
    let name = &draft.rules[0].to;
    let mut destination = registry.get_active(name).await.unwrap();
    destination.version += 1;
    destination.trust_boundary = Some(StationTrustBoundary::Money);
    registry
        .publish_declared(destination, &author(), chrono::Utc::now())
        .await
        .unwrap();
    let mut guarded = draft.clone();
    guarded.version = 4;
    let guarded_event = registry
        .stage_routing_draft(&guarded, &stamp)
        .await
        .unwrap();
    let outbox = outbox_kinds(&db).await;
    let response = publish(4, guarded_event)
        .as_user("emp-cto", "reader")
        .send(&app)
        .await;
    response.assert_status(StatusCode::BAD_REQUEST);
    let why = response.body_text();
    assert!(
        why.contains(name.as_str()) && why.contains("held for David"),
        "{why}"
    );
    assert_eq!(outbox_kinds(&db).await, outbox);
    assert_eq!(live().await["live"]["version"], 3);

    // The live set survives outbox retention: it is read from the audit record.
    sqlx::query(
        "WITH delivered AS (
             DELETE FROM event_outbox WHERE kind = 'jobs.station.routing_published'
             RETURNING event_id, timestamp, source, kind, payload
         )
         INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload FROM delivered",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(live().await["live"]["version"], 3);
}

/// An ops-request approval packet on the TestDb whose `approve` step
/// requests `verb` with `args`, completed `approved` and stamped by `by`
/// with `assurance` over the step's own shape.
async fn routing_release_approval(
    pool: &sqlx::PgPool,
    verb: &str,
    args: serde_json::Value,
    by: &str,
    assurance: &str,
) -> uuid::Uuid {
    let title = "Approve the plan: release-held-parent-routing on forge";
    let metadata = serde_json::json!({
        "plan": "release a held parent route set\n",
        "verb": verb,
        "host": "forge",
        "args": args,
        "rendered_plan_sha256": "0".repeat(64),
        "decision": "approved",
    });
    let shape = boss_core::job::step_shape_hash(title, &metadata);
    let sign_offs = serde_json::json!([{
        "authority_id": by,
        "role": "platform-admin",
        "stamped_at": "2026-12-13T12:00:00Z",
        "shape_hash": shape,
        "assurance": assurance,
        "presence_nonce": "nonce-1",
    }]);
    let job = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, \
         opened_on, closed_on) VALUES ($1, 'ops-request', 'custom', 'route-draft-parent', \
         'Release held routes', 'emp-david', 'closed', 'standard', CURRENT_DATE, CURRENT_DATE)",
    )
    .bind(job)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO steps (id, job_id, kind, title, status, spec_slug, assurance_required, \
         sign_offs_required, sign_offs, metadata) VALUES ($1, $2, 'sign-off', $3, 'completed', \
         'approve', 'presence', '[\"platform-admin\"]'::jsonb, $4, $5)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(job)
    .bind(title)
    .bind(sign_offs)
    .bind(metadata)
    .execute(pool)
    .await
    .unwrap();
    job
}

/// aae79d4d finish line: a route set whose target is a trust-boundary
/// station stays held until a release by emp-david. The release goes live
/// only on an ops-request his passkey approved for exactly this parent,
/// version and draft; any caller's own word, an agent's stamp, a session
/// stamp or an approval of another draft leaves the parent with no live
/// routes and writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_route_set_goes_live_only_on_davids_passkey_release() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::publisher::{DomainPublisher, EventStamp};
    use boss_jobs::http::{JobsApiState, router};
    use boss_jobs::station_route_release::{RELEASE_VERB, release_args};
    use boss_jobs::stations::StationTrustBoundary;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use boss_testing::{RecordingEventBus, TestRequest};

    let db = TestDb::new().await;
    let registry = Arc::new(PgStations::new(db.pool.clone()));
    let draft = routing_draft_fixture(&registry).await;
    let name = draft.rules[0].to.clone();
    let mut destination = registry.get_active(&name).await.unwrap();
    destination.version += 1;
    destination.trust_boundary = Some(StationTrustBoundary::Money);
    registry
        .publish_declared(destination, &author(), chrono::Utc::now())
        .await
        .unwrap();
    let stamp = EventStamp::new("jobs", author());
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let mut unheld = draft.clone();
    unheld.version = 2;
    let unheld_event = registry.stage_routing_draft(&unheld, &stamp).await.unwrap();
    let held = registry
        .hold_routing_publication(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();

    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        stations: Some(registry.clone()),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow("platform-admin", Action::Read, Resource::job(), Scope::All)
                    .allow(
                        "platform-admin",
                        Action::Update,
                        Resource::workflow(),
                        Scope::All,
                    )
                    .allow("reader", Action::Read, Resource::workflow(), Scope::All)
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let parent = draft.parent.clone();
    let request = |version: i32, event: uuid::Uuid, approval: uuid::Uuid| {
        TestRequest::post(format!(
            "/api/stations/routing-drafts/{parent}/{version}/release"
        ))
        .json(&serde_json::json!({"draft_event": event, "approval": approval}))
    };
    let release = |version: i32, event: uuid::Uuid, approval: uuid::Uuid| {
        request(version, event, approval).as_user("runner-ops", "platform-admin")
    };
    let live = || {
        let (app, parent) = (&app, &parent);
        async move {
            let response = TestRequest::get(format!("/api/stations/{parent}/routes"))
                .as_user("emp-reader", "reader")
                .send(app)
                .await;
            response.assert_status(StatusCode::OK);
            response.assert_json::<serde_json::Value>()
        }
    };
    let args = release_args(&parent, 1, draft_event);
    let davids = routing_release_approval(
        &db.pool,
        RELEASE_VERB,
        args.clone(),
        "emp-david",
        "presence",
    )
    .await;

    // Held: the ordinary door still refuses it and nothing is live.
    assert_eq!(live().await["live"], serde_json::Value::Null);
    let outbox = outbox_kinds(&db).await;

    // The caller needs workflow update; its own role releases nothing.
    request(1, draft_event, davids)
        .as_user("emp-reader", "reader")
        .send(&app)
        .await
        .assert_status(StatusCode::FORBIDDEN);
    // An agent's stamp, a session stamp, another verb, another draft's
    // args, and a packet that is not on the record are not David's release.
    for refused in [
        routing_release_approval(
            &db.pool,
            RELEASE_VERB,
            args.clone(),
            "agent-claude",
            "presence",
        )
        .await,
        routing_release_approval(&db.pool, RELEASE_VERB, args.clone(), "emp-david", "session")
            .await,
        routing_release_approval(
            &db.pool,
            "grant-lifecycle-observer",
            args.clone(),
            "emp-david",
            "presence",
        )
        .await,
        routing_release_approval(
            &db.pool,
            RELEASE_VERB,
            release_args(&parent, 2, unheld_event),
            "emp-david",
            "presence",
        )
        .await,
        uuid::Uuid::new_v4(),
    ] {
        let response = release(1, draft_event, refused).send(&app).await;
        response.assert_status(StatusCode::FORBIDDEN);
        assert!(
            response.body_text().contains("not David's release"),
            "{}",
            response.body_text()
        );
    }
    // A draft no one held is not released, even on a valid approval of it.
    let unheld_approval = routing_release_approval(
        &db.pool,
        RELEASE_VERB,
        release_args(&parent, 2, unheld_event),
        "emp-david",
        "presence",
    )
    .await;
    let response = release(2, unheld_event, unheld_approval).send(&app).await;
    response.assert_status(StatusCode::BAD_REQUEST);
    assert!(
        response.body_text().contains("held"),
        "{}",
        response.body_text()
    );
    // The draft event must be the exact one for this parent and version.
    release(1, unheld_event, davids)
        .send(&app)
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(outbox_kinds(&db).await, outbox);
    assert_eq!(live().await["live"], serde_json::Value::Null);

    // David's passkey release goes live; a concurrent retry reads the one
    // receipt.
    let (first, retry) = tokio::join!(
        release(1, draft_event, davids).send(&app),
        release(1, draft_event, davids).send(&app),
    );
    first.assert_status(StatusCode::OK);
    retry.assert_status(StatusCode::OK);
    let receipt: serde_json::Value = first.assert_json();
    assert_eq!(retry.assert_json::<serde_json::Value>(), receipt);
    assert_eq!(receipt["state"], "live");
    assert_eq!(receipt["released_by"], serde_json::json!(["emp-david"]));
    assert_eq!(
        receipt["standing_without_route"],
        serde_json::json!({"packets": [], "total": 0, "read_whole": true})
    );
    let mut expected = outbox.clone();
    expected.push("jobs.station.routing_published".into());
    assert_eq!(outbox_kinds(&db).await, expected);
    let event_id: uuid::Uuid = serde_json::from_value(receipt["event_id"].clone()).unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE event_id = $1 AND kind = 'jobs.station.routing_published'",
    )
    .bind(event_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(payload["draft_event"], serde_json::json!(draft_event));
    assert_eq!(payload["released"]["held_event"], serde_json::json!(held));
    assert_eq!(payload["released"]["approval"], serde_json::json!(davids));
    assert_eq!(payload["released"]["by"], serde_json::json!(["emp-david"]));
    assert_eq!(
        payload["released"]["protected_destinations"],
        serde_json::json!({name.as_str(): "money"})
    );
    let served = live().await;
    assert_eq!(served["live"], serde_json::to_value(&draft).unwrap());
    assert_eq!(served["event_id"], serde_json::json!(event_id));
}

/// Review fd47f1be F1 (aae79d4d): David's approval names a draft, and the
/// draft's one held receipt names the protected destinations it was held
/// for. A release credits that scope and no other: when a destination's
/// mark changed after the hold (re-marked, or unmarked), the release is
/// stale and writes nothing, so a changed scope needs a new draft version
/// held and approved afresh. Once released, an exact retry reads the
/// original receipt whatever the marks say now.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_credits_only_the_scope_the_route_set_was_held_for() {
    use boss_core::publisher::EventStamp;
    use boss_jobs::station_route_release::{RELEASE_VERB, RoutingRelease, release_args};
    use boss_jobs::stations::StationTrustBoundary;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let draft = routing_draft_fixture(&registry).await;
    let name = draft.rules[0].to.clone();
    let mark = |boundary: Option<StationTrustBoundary>| {
        let (registry, name) = (&registry, &name);
        async move {
            let mut row = registry.get_active(name).await.unwrap();
            row.version += 1;
            row.trust_boundary = boundary;
            registry
                .publish_declared(row, &author(), chrono::Utc::now())
                .await
                .unwrap();
        }
    };
    mark(Some(StationTrustBoundary::Money)).await;
    let stamp = EventStamp::new("jobs", author());
    let draft_event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    let held = registry
        .hold_routing_publication(&draft.parent, draft.version, draft_event, &stamp)
        .await
        .unwrap();
    let davids = routing_release_approval(
        &db.pool,
        RELEASE_VERB,
        release_args(&draft.parent, draft.version, draft_event),
        "emp-david",
        "presence",
    )
    .await;
    let approvers = ["emp-david".to_string()];
    let release = || {
        registry.release_routing_publication(
            &draft.parent,
            draft.version,
            draft_event,
            davids,
            &approvers,
            &stamp,
        )
    };
    // Held for money; now policy, then unmarked: neither is the scope held.
    for drifted in [Some(StationTrustBoundary::Policy), None] {
        mark(drifted).await;
        let outbox = outbox_kinds(&db).await;
        match release().await {
            Err(StationError::Conflict(why)) => {
                assert!(why.contains("held for"), "{why}");
                assert!(why.contains(&held.to_string()), "{why}");
            }
            other => panic!("a release over a drifted scope must be stale: {other:?}"),
        }
        assert_eq!(outbox_kinds(&db).await, outbox);
        assert!(
            registry
                .live_routing(&draft.parent)
                .await
                .unwrap()
                .is_none()
        );
    }

    // The scope as held: live, crediting the held map.
    mark(Some(StationTrustBoundary::Money)).await;
    let receipt = release().await.unwrap();
    let RoutingRelease::Live { event_id, .. } = receipt.clone() else {
        panic!("David's release of the held scope goes live: {receipt:?}");
    };
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE event_id = $1 AND kind = 'jobs.station.routing_published'",
    )
    .bind(event_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        payload["released"]["protected_destinations"],
        serde_json::json!({name.as_str(): "money"})
    );

    // Drift after the release does not unmake it: the retry reads the receipt.
    mark(Some(StationTrustBoundary::Credentials)).await;
    assert_eq!(release().await.unwrap(), receipt);
}

/// Holder evidence for the guarded workflow doors: one platform-admin.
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

const CONTRACT_PARENT: &str = "contract-parent";
const CONTRACT_CHILD: &str = "contract-child";
const CONTRACT_SIBLING: &str = "contract-sibling";
const CONTRACT_KIND: &str = "contract-child-intake";

/// The child's protocol: one terminal per outcome of return contract
/// `version`.
fn contract_protocol(version: u32, outcomes: &[&str]) -> boss_jobs::registry::WorkflowSpec {
    use boss_jobs::registry::{StepSpec, Terminal, WorkflowSpec};

    let mut steps = vec![StepSpec {
        title: "receive".into(),
        kind: "trigger".into(),
        ready_when: "true".into(),
        ..Default::default()
    }];
    for outcome in outcomes {
        steps.push(StepSpec {
            title: format!("end {outcome}"),
            kind: "outcome".into(),
            ready_when: "steps.receive.done".into(),
            terminal: Some(Terminal {
                outcome: (*outcome).into(),
            }),
            ..Default::default()
        });
    }
    let mut spec = WorkflowSpec::platform_seed(
        CONTRACT_KIND,
        "Contract child intake",
        "test",
        vec!["custom".into()],
        steps,
    );
    spec.metadata = serde_json::json!({
        "owner": CONTRACT_CHILD,
        "returns": {
            "version": version,
            "outcomes": outcomes.iter().map(|o| serde_json::json!({"outcome": o})).collect::<Vec<_>>(),
        }
    });
    spec
}

/// A parent, its child admitting with return contract v1 (`done`,
/// `held`), and a sibling the parent routes to; the parent's routes v1
/// cover the child's current contract.
async fn contract_fixture(db: &TestDb) -> PgStations {
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};

    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(
            &[contract_protocol(1, &["done", "held"])],
            &author(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    let registry = PgStations::new(db.pool.clone());
    for (name, parent, admits_with) in [
        (CONTRACT_PARENT, None, None),
        (CONTRACT_CHILD, Some(CONTRACT_PARENT), Some(CONTRACT_KIND)),
        (CONTRACT_SIBLING, Some(CONTRACT_PARENT), None),
    ] {
        let mut row = spec(name);
        row.status = WorkflowStatus::Active;
        row.id = Some(name.into());
        row.parent = parent.map(str::to_owned);
        row.admits_with = admits_with.map(str::to_owned);
        row.mode = Some(boss_jobs::StationMode::Standing);
        registry
            .publish_declared(row.clone(), &author(), row.created_at)
            .await
            .unwrap();
    }
    publish_contract_routes(&registry, 1, &["done", "held"]).await;
    registry
}

/// Stage and publish the parent's routes `version`, sending each of the
/// child's `outcomes` to the sibling.
async fn publish_contract_routes(registry: &PgStations, version: i32, outcomes: &[&str]) {
    use boss_core::publisher::EventStamp;
    use boss_jobs::station_routes::{StationRoute, StationRouteSet};

    let stamp = EventStamp::new("jobs", author());
    let draft = StationRouteSet {
        parent: CONTRACT_PARENT.into(),
        version,
        rules: outcomes
            .iter()
            .map(|outcome| StationRoute {
                from: CONTRACT_CHILD.into(),
                outcome: (*outcome).into(),
                to: CONTRACT_SIBLING.into(),
                returns_as: None,
            })
            .collect(),
    };
    let staged = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    registry
        .publish_routing(CONTRACT_PARENT, version, staged, &stamp)
        .await
        .unwrap();
}

/// aae79d4d, build point (4): "a contract change (position 2) is refused
/// while the parent's rules do not cover its new outcomes". Until this,
/// every changed return contract was refused as awaiting acceptance,
/// whatever the parent's live routes said, so a child's contract could
/// never change (the frame-return tests swapped the child's protocol
/// kind instead). Now the parent's LIVE route set is the acceptance: the
/// change publishes once it routes every outcome of the new contract from
/// the child, and stays refused, naming the unrouted outcome, before.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_return_contract_goes_live_once_the_parents_live_routes_cover_it() {
    use boss_core::job::JobId;
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};

    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
    let next = contract_protocol(2, &["done", "refused"]);

    // The live routes v1 do not route `refused`: both doors refuse,
    // naming the parent, the child and the outcome, and write nothing.
    let refusal = workflows
        .publish_authored(next.clone(), JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains(CONTRACT_PARENT) && why.contains(CONTRACT_CHILD)
                && why.contains("`refused`")),
        "{refusal}"
    );
    workflows
        .create_draft(next.clone(), &author(), chrono::Utc::now())
        .await
        .unwrap();
    let refusal = workflows
        .publish(CONTRACT_KIND, &author(), chrono::Utc::now())
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why) if why.contains("`refused`")),
        "{refusal}"
    );
    let active = workflows.get_active(CONTRACT_KIND).await.unwrap();
    assert_eq!(active.metadata["returns"]["version"], 1);

    // The parent publishes routes v2 covering the forthcoming outcome
    // beside the current ones; the change is now accepted.
    publish_contract_routes(&stations, 2, &["done", "held", "refused"]).await;
    let published = workflows
        .publish(CONTRACT_KIND, &author(), chrono::Utc::now())
        .await
        .unwrap();
    assert_eq!(published.metadata["returns"]["version"], 2);
    assert_eq!(
        workflows.get_active(CONTRACT_KIND).await.unwrap(),
        published
    );
}

/// The race the acceptance opens: a route set judged against the old
/// contract and a contract change judged against the old routes must not
/// both commit, or the live routes leave a live outcome unrouted. A route
/// set goes live only behind the workflow publication fence, so it waits
/// while a workflow publication holds that fence.
#[tokio::test(flavor = "multi_thread")]
async fn a_route_set_waits_for_a_workflow_publication_in_progress() {
    use boss_core::publisher::EventStamp;
    use boss_jobs::station_routes::{StationRoute, StationRouteSet};

    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    let stamp = EventStamp::new("jobs", author());
    let draft = StationRouteSet {
        parent: CONTRACT_PARENT.into(),
        version: 2,
        rules: vec![
            StationRoute {
                from: CONTRACT_CHILD.into(),
                outcome: "done".into(),
                to: CONTRACT_SIBLING.into(),
                returns_as: None,
            },
            StationRoute {
                from: CONTRACT_CHILD.into(),
                outcome: "held".into(),
                to: CONTRACT_SIBLING.into(),
                returns_as: None,
            },
        ],
    };
    let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();

    // The fence a workflow publication takes (`publication_fence`).
    let mut fence = db.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE workflows, workflow_discarded_versions IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *fence)
        .await
        .unwrap();
    let publishing = stations.publish_routing(CONTRACT_PARENT, 2, staged, &stamp);
    tokio::pin!(publishing);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), &mut publishing)
            .await
            .is_err(),
        "a route set went live while a workflow publication held its fence"
    );
    fence.rollback().await.unwrap();
    publishing.await.unwrap();
    assert_eq!(
        stations
            .live_routing(CONTRACT_PARENT)
            .await
            .unwrap()
            .map(|(_, live)| live.version),
        Some(2)
    );
}

/// `spec` with a producer step before every terminal and `fields`
/// required on `outcome`, so the contract guarantees them (review
/// 154383f8's fixture).
fn with_required(
    mut spec: boss_jobs::registry::WorkflowSpec,
    outcome: &str,
    fields: &[&str],
) -> boss_jobs::registry::WorkflowSpec {
    use boss_core::job::StepField;
    use boss_jobs::registry::StepSpec;

    let mut producer = StepSpec {
        title: "inspect".into(),
        kind: "task".into(),
        ready_when: "steps.receive.done".into(),
        ..Default::default()
    };
    producer.fields = vec![
        serde_json::from_value::<StepField>(
            serde_json::json!({"name": "car", "field_type": "string", "required": true}),
        )
        .unwrap(),
    ];
    for step in spec.steps.iter_mut().skip(1) {
        step.ready_when = "steps.inspect.done".into();
    }
    spec.steps.insert(1, producer);
    for row in spec.metadata["returns"]["outcomes"].as_array_mut().unwrap() {
        if row["outcome"] == outcome {
            row["required_fields"] = serde_json::json!(fields);
        }
    }
    if !fields.is_empty() {
        spec.metadata["packet_outputs"] = serde_json::json!([
            {"step": "inspect", "field": "car", "packet_field": "return_output.car"}
        ]);
    }
    spec
}

/// Review 154383f8 F1 (blocking): a return contract is its outcomes AND
/// their required fields (D9 of design ac03ddee), agreed with the parent
/// that routes on it. A raised contract that keeps an outcome's name and
/// drops a field it guaranteed was accepted by whatever route set was
/// live, one published before that contract existed, with no act by the
/// parent: the next packet was routed to the sibling without the field.
/// It stays refused, naming the parent, the outcome and the field; the
/// road to withdraw one is a new outcome name, which the parent routes.
#[tokio::test(flavor = "multi_thread")]
async fn a_raised_contract_cannot_withdraw_a_field_its_parent_was_guaranteed() {
    use boss_core::job::JobId;
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};

    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));

    // v2 adds a guarantee on `done`; routes v1 route both outcomes.
    let guaranteed = with_required(
        contract_protocol(2, &["done", "held"]),
        "done",
        &["return_output.car"],
    );
    let v2 = workflows
        .publish_authored(guaranteed, JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap();
    assert_eq!(v2.metadata["returns"]["version"], 2);

    // v3 keeps the outcomes and drops the guarantee: refused.
    let withdrawn = with_required(contract_protocol(3, &["done", "held"]), "done", &[]);
    let refusal = workflows
        .publish_authored(withdrawn, JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains(CONTRACT_PARENT) && why.contains("`done`")
                && why.contains("`return_output.car`")),
        "{refusal}"
    );
    // Nothing was published: v2 stays the active row. (Compared by
    // version and metadata: the returned spec's created_at carries
    // nanoseconds the stored row truncates.)
    let active = workflows.get_active(CONTRACT_KIND).await.unwrap();
    assert_eq!(
        (active.version, &active.metadata),
        (v2.version, &v2.metadata)
    );

    // Withdrawing it under a new outcome name, once the parent routes
    // that name, is accepted.
    publish_contract_routes(&stations, 2, &["done", "held", "bare"]).await;
    let renamed = with_required(
        contract_protocol(3, &["done", "held", "bare"]),
        "done",
        &["return_output.car"],
    );
    let v3 = workflows
        .publish_authored(renamed, JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap();
    assert_eq!(v3.metadata["returns"]["version"], 3);
}

/// Backlog c9627c3a, the first road: a raise that drops an outcome and a
/// second that brings it back without its field left the parent's rows as
/// they were, and the next packet was routed without the field. The newest
/// version that returned the outcome is what the raise is judged by.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_cannot_be_withdrawn_in_two_raises() {
    for draft_door in [true, false] {
        let db = TestDb::new().await;
        let _stations = contract_fixture(&db).await;
        let field = &["return_output.car"];
        let v2 = with_required(contract_protocol(2, &["done", "held"]), "done", field);
        publish_by(&db, draft_door, v2).await.unwrap();
        publish_by(&db, draft_door, contract_protocol(3, &["held"]))
            .await
            .expect("an outcome may be dropped");

        let bare = with_required(contract_protocol(4, &["done", "held"]), "done", &[]);
        let refusal = publish_by(&db, draft_door, bare).await.unwrap_err();
        assert!(
            matches!(&refusal, boss_jobs::registry::WorkflowError::Conflict(why)
                if why.contains(CONTRACT_PARENT) && why.contains("`done`")
                    && why.contains("`return_output.car`")),
            "draft_door={draft_door}: {refusal}"
        );

        if !draft_door {
            let whole = with_required(contract_protocol(4, &["done", "held"]), "done", field);
            publish_by(&db, draft_door, whole)
                .await
                .expect("the outcome comes back as it was");
        }
    }
}

/// Backlog c9627c3a, the second road: a station row naming another protocol
/// whose outcome of the same name guarantees less. Straight from one to the
/// other, or with a version between them that admits with none.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_cannot_withdraw_a_field_by_naming_another_protocol() {
    for ad_hoc_between in [false, true] {
        let db = TestDb::new().await;
        let stations = contract_fixture(&db).await;
        let field = &["return_output.car"];
        let v2 = with_required(contract_protocol(2, &["done", "held"]), "done", field);
        publish_by(&db, false, v2).await.unwrap();
        for (kind, fields) in [("contract-weaker", &[][..]), ("contract-equal", field)] {
            let mut protocol = with_required(contract_protocol(1, &["done"]), "done", fields);
            protocol.kind = kind.into();
            live_protocol(&db, protocol).await;
        }
        let now = chrono::Utc::now();
        let mut row = stations.get_active(CONTRACT_CHILD).await.unwrap();
        if ad_hoc_between {
            row.version += 1;
            row.admits_with = None;
            row.mode = Some(boss_jobs::StationMode::AdHoc);
            stations
                .publish_declared(row.clone(), &author(), now)
                .await
                .unwrap();
            row.mode = Some(boss_jobs::StationMode::Standing);
        }
        row.version += 1;
        row.admits_with = Some("contract-weaker".into());
        let refusal = stations
            .publish_declared(row.clone(), &author(), now)
            .await
            .unwrap_err();
        assert!(
            matches!(&refusal, StationError::Conflict(why)
                if why.contains(CONTRACT_PARENT) && why.contains(CONTRACT_KIND)
                    && why.contains("`done`") && why.contains("`return_output.car`")),
            "ad_hoc_between={ad_hoc_between}: {refusal}"
        );

        row.admits_with = Some("contract-equal".into());
        stations
            .publish_declared(row, &author(), now)
            .await
            .expect("a protocol that keeps the field takes its place");
    }
}

/// Backlog c3a106b8, the two roads together: a station names a protocol that
/// does not return the outcome at all, and that protocol takes the outcome up
/// later, without the field. Neither step weakens it alone.
#[tokio::test(flavor = "multi_thread")]
async fn a_protocol_named_since_cannot_take_an_outcome_up_without_its_field() {
    for draft_door in [true, false] {
        let db = TestDb::new().await;
        let stations = contract_fixture(&db).await;
        let field = &["return_output.car"][..];
        let v2 = with_required(contract_protocol(2, &["done", "held"]), "done", field);
        publish_by(&db, false, v2).await.unwrap();
        let other = |version, outcomes: &[&str], fields: &[&str]| {
            let mut spec = with_required(contract_protocol(version, outcomes), "done", fields);
            spec.kind = "contract-other".into();
            spec
        };
        live_protocol(&db, other(1, &["held"], &[])).await;
        let mut row = stations.get_active(CONTRACT_CHILD).await.unwrap();
        row.version += 1;
        row.admits_with = Some("contract-other".into());
        stations
            .publish_declared(row, &author(), chrono::Utc::now())
            .await
            .expect("a protocol that returns less may be named");

        let bare = other(2, &["done", "held"], &[]);
        let refusal = publish_by(&db, draft_door, bare).await.unwrap_err();
        assert!(
            matches!(&refusal, boss_jobs::registry::WorkflowError::Conflict(why)
                if why.contains(CONTRACT_PARENT) && why.contains(CONTRACT_KIND)
                    && why.contains("`done`") && why.contains("`return_output.car`")),
            "draft_door={draft_door}: {refusal}"
        );
        if !draft_door {
            publish_by(&db, draft_door, other(2, &["done", "held"], field))
                .await
                .expect("the outcome is taken up as it was");
        }
    }
}

/// Design a46cd727 point 2, "a live row keeps its outcome" (aae79d4d): a
/// station's live `return` row names an outcome of its own contract, so
/// neither a raised contract nor another protocol may drop that outcome
/// while the row is live. Its parent's routes covering the new contract
/// do not excuse it: they answer for the station above, not for the row.
#[tokio::test(flavor = "multi_thread")]
async fn a_contract_keeps_the_outcome_a_live_return_row_names() {
    use boss_core::job::JobId;
    use boss_core::publisher::EventStamp;
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};
    use boss_jobs::station_routes::StationRouteSet;

    const INNER: &str = "contract-grandchild";
    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    let mut inner = contract_protocol(1, &["ok"]);
    inner.kind = "contract-grandchild-intake".into();
    inner.metadata["owner"] = serde_json::json!(INNER);
    let mut swapped = contract_protocol(1, &["done", "refused"]);
    swapped.kind = "contract-child-other".into();
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(
            &[inner.clone(), swapped.clone()],
            &author(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    let mut row = spec(INNER);
    row.status = WorkflowStatus::Active;
    row.id = Some(INNER.into());
    row.parent = Some(CONTRACT_CHILD.into());
    row.admits_with = Some(inner.kind);
    row.mode = Some(boss_jobs::StationMode::Standing);
    stations
        .publish_declared(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
    let stamp = EventStamp::new("jobs", author());
    let returns = |version: i32, named: &str| -> StationRouteSet {
        serde_json::from_value(serde_json::json!({
            "parent": CONTRACT_CHILD,
            "version": version,
            "rules": [{"from": INNER, "outcome": "ok", "to": "return", "as": named}],
        }))
        .unwrap()
    };
    let staged = stations
        .stage_routing_draft(&returns(1, "held"), &stamp)
        .await
        .unwrap();
    stations
        .publish_routing(CONTRACT_CHILD, 1, staged, &stamp)
        .await
        .unwrap();
    publish_contract_routes(&stations, 2, &["done", "held", "refused"]).await;

    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
    let publish = |spec| {
        let workflows = &workflows;
        async move {
            workflows
                .publish_authored(spec, JobId::new(), &author(), chrono::Utc::now())
                .await
        }
    };
    let refusal = publish(contract_protocol(2, &["done", "refused"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains("`held`") && why.contains(INNER) && why.contains(CONTRACT_CHILD)),
        "{refusal}"
    );
    let swap = || async {
        let mut child = stations.get_active(CONTRACT_CHILD).await.unwrap();
        child.version += 1;
        child.admits_with = Some("contract-child-other".into());
        stations
            .publish_declared(child.clone(), &author(), child.created_at)
            .await
    };
    let refusal = swap().await.unwrap_err().to_string();
    assert!(
        refusal.contains("`held`") && refusal.contains(INNER),
        "{refusal}"
    );
    assert_eq!(
        stations
            .get_active(CONTRACT_CHILD)
            .await
            .unwrap()
            .admits_with
            .as_deref(),
        Some(CONTRACT_KIND)
    );

    // Once the live row names another outcome, both changes are allowed.
    let staged = stations
        .stage_routing_draft(&returns(2, "done"), &stamp)
        .await
        .unwrap();
    stations
        .publish_routing(CONTRACT_CHILD, 2, staged, &stamp)
        .await
        .unwrap();
    publish(contract_protocol(2, &["done", "refused"]))
        .await
        .unwrap();
    swap().await.unwrap();
}

/// The newest `jobs.kind.published` payload of the contract child's kind.
async fn last_published(db: &TestDb) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT payload FROM event_outbox
          WHERE kind = 'jobs.kind.published' AND payload->>'kind' = $1
          ORDER BY id",
    )
    .bind(CONTRACT_KIND)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    rows.last().cloned().unwrap()
}

/// Review 154383f8 F2: the publication that a parent's live routes
/// accepted records which parent, route set version and publication
/// accepted it, as the frame pop pins them (`parent_route`); a reader no
/// longer infers it from event order and the station rows of that moment.
/// A publication that changes no contract records none.
#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_contract_change_records_the_routes_that_accepted_it() {
    use boss_core::job::JobId;
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};

    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
    publish_contract_routes(&stations, 2, &["done", "held", "refused"]).await;
    let (publication, _) = stations
        .live_routing(CONTRACT_PARENT)
        .await
        .unwrap()
        .unwrap();

    let next = contract_protocol(2, &["done", "refused"]);
    workflows
        .publish_authored(next.clone(), JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap();
    let event = last_published(&db).await;
    assert_eq!(event["metadata"]["returns"]["version"], 2);
    assert_eq!(
        event["_accepted_by"],
        serde_json::json!([{
            "parent": CONTRACT_PARENT,
            "children": [CONTRACT_CHILD],
            "routes": {"version": 2, "publication": publication.to_string()},
        }])
    );

    // The same contract again: nothing to accept, nothing recorded.
    workflows
        .publish_authored(next, JobId::new(), &author(), chrono::Utc::now())
        .await
        .unwrap();
    let event = last_published(&db).await;
    assert!(event.get("_accepted_by").is_none(), "{event}");
}

/// Backlog 96101597: what a parent's live routes accepted of the shared
/// default stays accepted. Its next route set is refused while it leaves
/// out an outcome the live default returns for a child that declares no
/// protocol, and the parent's first set routes them too. Until this the
/// set went live with no row for that child, and the packet the child
/// returned found no route. With no default live such a child is owed none:
/// the fixture's own first set leaves it out.
#[tokio::test(flavor = "multi_thread")]
async fn a_parents_next_routes_keep_every_outcome_of_the_live_default() {
    use boss_core::job::JobId;
    use boss_core::publisher::EventStamp;
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};
    use boss_jobs::station_routes::StationRouteSet;

    const LATE: &str = "contract-late";
    const LATE_CHILD: &str = "contract-late-child";
    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    standing_station(&stations, LATE, None).await;
    standing_station(&stations, LATE_CHILD, Some(LATE)).await;
    let default = |version: u32, outcomes: &[&str]| {
        let mut spec = contract_protocol(version, outcomes);
        spec.kind = boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW.into();
        spec.metadata.as_object_mut().unwrap().remove("owner");
        spec
    };
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[default(1, &["done"])], &author(), chrono::Utc::now())
        .await
        .unwrap();
    let route = |parent: &'static str,
                 version: i32,
                 rows: &'static [(&'static str, &'static str, &'static str)]| {
        let stations = &stations;
        async move {
            let rules: Vec<_> = rows
                .iter()
                .map(|(from, outcome, to)| {
                    serde_json::json!({"from": from, "outcome": outcome, "to": to})
                })
                .collect();
            let set: StationRouteSet = serde_json::from_value(
                serde_json::json!({"parent": parent, "version": version, "rules": rules}),
            )
            .unwrap();
            let stamp = EventStamp::new("jobs", author());
            let staged = stations.stage_routing_draft(&set, &stamp).await?;
            stations
                .publish_routing(parent, version, staged, &stamp)
                .await
        }
    };
    let whole: &'static [(&'static str, &'static str, &'static str)] = &[
        (CONTRACT_CHILD, "done", CONTRACT_SIBLING),
        (CONTRACT_CHILD, "held", CONTRACT_SIBLING),
        (CONTRACT_SIBLING, "done", CONTRACT_CHILD),
        (CONTRACT_SIBLING, "held", CONTRACT_CHILD),
    ];
    route(CONTRACT_PARENT, 2, whole).await.unwrap();
    PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin))
        .publish_authored(
            default(2, &["done", "held"]),
            JobId::new(),
            &author(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();

    for (parent, version, rows, child, outcome) in [
        // No row at all for the child, then one of its two outcomes.
        (CONTRACT_PARENT, 3, &whole[..2], CONTRACT_SIBLING, "`done`"),
        (CONTRACT_PARENT, 3, &whole[..3], CONTRACT_SIBLING, "`held`"),
        // The parent the raise did not wait for, having no routes.
        (LATE, 1, &[], LATE_CHILD, "`done`"),
    ] {
        let refusal = route(parent, version, rows).await.unwrap_err();
        assert!(
            matches!(&refusal, StationError::Invalid(why)
                if why.contains(parent) && why.contains(child) && why.contains(outcome)),
            "{refusal}"
        );
    }
    let live = stations.live_routing(CONTRACT_PARENT).await.unwrap();
    assert_eq!(live.unwrap().1.version, 2);

    // A refused draft was never saved, so its version is still free.
    route(CONTRACT_PARENT, 3, whole).await.unwrap();
    route(
        LATE,
        1,
        &[
            (LATE_CHILD, "done", LATE_CHILD),
            (LATE_CHILD, "held", LATE_CHILD),
        ],
    )
    .await
    .unwrap();
}

/// Backlog d2dd1fe0: the default protocol is shared, so a new outcome of
/// it is judged against EVERY station that declares no protocol. Each of
/// their parents that has live routes must route it; one that has
/// published none routes nothing today and is recorded so. Until this the
/// change was refused because no parent was found at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_outcome_of_the_shared_default_is_judged_against_every_parent_that_uses_it() {
    use boss_core::job::JobId;
    use boss_core::publisher::EventStamp;
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};
    use boss_jobs::station_routes::StationRouteSet;

    const KIND: &str = boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW;
    const OTHER: &str = "contract-other";
    const OTHER_CHILD: &str = "contract-other-child";
    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    standing_station(&stations, OTHER, None).await;
    standing_station(&stations, OTHER_CHILD, Some(OTHER)).await;
    let default = |version: u32, outcomes: &[&str]| {
        let mut spec = contract_protocol(version, outcomes);
        spec.kind = KIND.into();
        spec.metadata.as_object_mut().unwrap().remove("owner");
        spec
    };
    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[default(1, &["done"])], &author(), chrono::Utc::now())
        .await
        .unwrap();
    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
    let publish = |spec| {
        let workflows = &workflows;
        async move {
            workflows
                .publish_authored(spec, JobId::new(), &author(), chrono::Utc::now())
                .await
        }
    };
    let stamp = EventStamp::new("jobs", author());
    let route = |parent: &'static str, version: i32, rules: serde_json::Value| {
        let (stations, stamp) = (&stations, &stamp);
        async move {
            let set: StationRouteSet = serde_json::from_value(
                serde_json::json!({"parent": parent, "version": version, "rules": rules}),
            )
            .unwrap();
            let staged = stations.stage_routing_draft(&set, stamp).await.unwrap();
            stations
                .publish_routing(parent, version, staged, stamp)
                .await
                .unwrap()
        }
    };
    let to_child = |outcome: &str| serde_json::json!({"from": CONTRACT_SIBLING, "outcome": outcome, "to": CONTRACT_CHILD});
    let from_child = |outcome: &str| serde_json::json!({"from": CONTRACT_CHILD, "outcome": outcome, "to": CONTRACT_SIBLING});

    // The parent with live routes does not route the new outcome yet; the
    // one with none is not what the change waits for.
    let refusal = publish(default(2, &["done", "held"])).await.unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains(CONTRACT_PARENT) && why.contains(CONTRACT_SIBLING)
                && !why.contains(OTHER)),
        "{refusal}"
    );

    let publication = route(
        CONTRACT_PARENT,
        2,
        serde_json::json!([
            from_child("done"),
            from_child("held"),
            to_child("done"),
            to_child("held")
        ]),
    )
    .await;
    publish(default(2, &["done", "held"])).await.unwrap();
    let event: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM event_outbox
          WHERE kind = 'jobs.kind.published' AND payload->>'kind' = $1
          ORDER BY id DESC LIMIT 1",
    )
    .bind(KIND)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        event["_accepted_by"],
        serde_json::json!([
            {"parent": OTHER, "children": [OTHER_CHILD], "routes": null},
            {"parent": CONTRACT_PARENT, "children": [CONTRACT_SIBLING],
             "routes": {"version": 2, "publication": publication.to_string()}},
        ])
    );

    // Once the other parent routes too, both answer, and each that does
    // not route a new outcome is named.
    route(
        OTHER,
        1,
        serde_json::json!([
            {"from": OTHER_CHILD, "outcome": "done", "to": OTHER_CHILD},
            {"from": OTHER_CHILD, "outcome": "held", "to": OTHER_CHILD},
        ]),
    )
    .await;
    let refusal = publish(default(3, &["done", "held", "refused"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains("`contract-parent`") && why.contains("`contract-other`")),
        "{refusal}"
    );
}

async fn standing_station(registry: &PgStations, name: &str, parent: Option<&str>) {
    let mut row = spec(name);
    row.status = WorkflowStatus::Active;
    row.id = Some(name.into());
    row.parent = parent.map(str::to_owned);
    row.mode = Some(boss_jobs::StationMode::Standing);
    registry
        .publish_declared(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
}

/// Wait until `n` sessions wait for `mode` on `relation`.
async fn lock_waiters(db: &TestDb, relation: &str, mode: &str, n: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE relation = $1::regclass
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                   AND mode = $2 AND NOT granted",
            )
            .bind(relation)
            .bind(mode)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting >= n {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {n} waiter(s) for {mode} on {relation}"));
}

/// Wait until `n` sessions of this database wait for a lock of any kind.
async fn sessions_waiting_for_a_lock(db: &TestDb, n: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                  WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting >= n {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {n} session(s) waiting for a lock"));
}

/// Review 154383f8 F3: the authored door read the station roster from
/// the pool before it took the publication fence, and that roster names
/// the parent whose routes accept the contract. A child moved to another
/// parent while the publication waited was accepted on its OLD parent's
/// routes. The roster is now read inside the fence, as the draft door
/// reads it.
#[tokio::test(flavor = "multi_thread")]
async fn the_authored_door_judges_the_parent_it_reads_under_the_fence() {
    use boss_core::job::JobId;
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};

    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    publish_contract_routes(&stations, 2, &["done", "held", "refused"]).await;
    standing_station(&stations, "contract-other", None).await;
    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));

    let mut fence = db.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE workflows, workflow_discarded_versions IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *fence)
        .await
        .unwrap();
    let moving = async {
        lock_waiters(&db, "workflows", "ShareRowExclusiveLock", 1).await;
        let mut row = stations.get_active(CONTRACT_CHILD).await.unwrap();
        row.version += 1;
        row.parent = Some("contract-other".into());
        stations
            .publish_declared(row, &author(), chrono::Utc::now())
            .await
            .unwrap();
        fence.rollback().await.unwrap();
    };
    let actor = author();
    let publishing = workflows.publish_authored(
        contract_protocol(2, &["done", "refused"]),
        JobId::new(),
        &actor,
        chrono::Utc::now(),
    );
    let (published, ()) = tokio::join!(publishing, moving);
    let refusal = published.unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains("`contract-other`") && why.contains("no live route set")),
        "{refusal}"
    );
}

/// The shared default with one terminal per outcome of contract `version`.
fn default_protocol(version: u32, outcomes: &[&str]) -> boss_jobs::registry::WorkflowSpec {
    let mut spec = contract_protocol(version, outcomes);
    spec.kind = boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW.into();
    spec.metadata.as_object_mut().unwrap().remove("owner");
    spec
}

/// Make `spec` the first live version of its kind.
async fn live_protocol(db: &TestDb, spec: boss_jobs::registry::WorkflowSpec) {
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};

    PgWorkflows::for_fixture(db.pool.clone())
        .bootstrap_reconcile(&[spec], &author(), chrono::Utc::now())
        .await
        .unwrap();
}

/// Publish `spec` through the draft door or the authored one.
async fn publish_by(
    db: &TestDb,
    draft_door: bool,
    spec: boss_jobs::registry::WorkflowSpec,
) -> Result<boss_jobs::registry::WorkflowSpec, boss_jobs::registry::WorkflowError> {
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};

    let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
    let (actor, now) = (author(), chrono::Utc::now());
    if !draft_door {
        return workflows
            .publish_authored(spec, boss_core::job::JobId::new(), &actor, now)
            .await;
    }
    let kind = spec.kind.clone();
    workflows.create_draft(spec, &actor, now).await?;
    workflows.publish(&kind, &actor, now).await
}

/// Stage `parent`'s routes `version` from `(from, outcome, to)` rows and
/// make them live, answering the publication event.
async fn publish_route_rows(
    stations: &PgStations,
    parent: &str,
    version: i32,
    rows: &[(&str, &str, &str)],
) -> uuid::Uuid {
    let rules: Vec<_> = rows
        .iter()
        .map(|(from, outcome, to)| serde_json::json!({"from": from, "outcome": outcome, "to": to}))
        .collect();
    let set: boss_jobs::station_routes::StationRouteSet = serde_json::from_value(
        serde_json::json!({"parent": parent, "version": version, "rules": rules}),
    )
    .unwrap();
    let stamp = boss_core::publisher::EventStamp::new("jobs", author());
    let staged = stations.stage_routing_draft(&set, &stamp).await.unwrap();
    stations
        .publish_routing(parent, version, staged, &stamp)
        .await
        .unwrap()
}

const SHARED_PARENT: &str = "shared-parent";
const SHARED_FIRST: &str = "shared-a";
const SHARED_SECOND: &str = "shared-b";

/// The default at contract v1 (`outcomes`), and a parent whose live
/// routes send its one station on that default on by `done` and `held`.
async fn shared_default_fixture(db: &TestDb, outcomes: &[&str]) -> PgStations {
    let stations = PgStations::new(db.pool.clone());
    standing_station(&stations, SHARED_PARENT, None).await;
    standing_station(&stations, SHARED_FIRST, Some(SHARED_PARENT)).await;
    live_protocol(db, default_protocol(1, outcomes)).await;
    publish_route_rows(
        &stations,
        SHARED_PARENT,
        1,
        &[
            (SHARED_FIRST, "done", SHARED_FIRST),
            (SHARED_FIRST, "held", SHARED_FIRST),
        ],
    )
    .await;
    stations
}

/// Seat the second station `ad-hoc`, where it returns nothing, and give it
/// a row for the default's `done`: the road onto a parent whose routes are
/// live (backlog 0287007a).
async fn shared_second_is_routed(stations: &PgStations) {
    stations
        .publish_declared(
            child(
                SHARED_SECOND,
                SHARED_PARENT,
                1,
                boss_jobs::StationMode::AdHoc,
            ),
            &author(),
            chrono::Utc::now(),
        )
        .await
        .unwrap();
    publish_route_rows(
        stations,
        SHARED_PARENT,
        2,
        &[
            (SHARED_FIRST, "done", SHARED_FIRST),
            (SHARED_FIRST, "held", SHARED_FIRST),
            (SHARED_SECOND, "done", SHARED_FIRST),
        ],
    )
    .await;
}

/// Publish the next version of an `ad-hoc` station as a standing one, which
/// admits with the shared default.
async fn standing_from_ad_hoc(
    stations: &PgStations,
    name: &str,
) -> Result<StationSpec, StationError> {
    let mut row = stations.get_active(name).await.unwrap();
    row.version += 1;
    row.mode = Some(boss_jobs::StationMode::Standing);
    stations
        .publish_declared(row, &author(), chrono::Utc::now())
        .await
}

fn child(name: &str, parent: &str, version: i32, mode: boss_jobs::StationMode) -> StationSpec {
    let mut row = spec(name);
    row.status = WorkflowStatus::Active;
    row.id = Some(name.into());
    row.parent = Some(parent.into());
    row.version = version;
    row.mode = Some(mode);
    row
}

/// `refused` names the parent, the child and the outcome with no row.
fn names_the_missing_row(
    refused: &Result<StationSpec, StationError>,
    parent: &str,
    child: &str,
    outcome: &str,
) {
    assert!(
        matches!(refused, Err(StationError::Conflict(why))
            if why.contains(&format!("`{parent}` does not route outcome `{outcome}` from child `{child}`"))),
        "{:?}",
        refused.as_ref().map(|row| (&row.name, row.version))
    );
}

/// Backlog 0287007a: a parent's live routes were asked about every child
/// when the SET was published and about a raised contract when the
/// PROTOCOL was, and never when a STATION was, so a child added under them
/// went live with no row for anything it returns.
async fn an_added_child_is_refused(draft_door: bool) {
    let db = TestDb::new().await;
    let stations = shared_default_fixture(&db, &["done"]).await;
    let added = child(
        SHARED_SECOND,
        SHARED_PARENT,
        1,
        boss_jobs::StationMode::Standing,
    );
    let now = chrono::Utc::now();
    if draft_door {
        stations
            .create_draft(added.clone(), &author(), now)
            .await
            .unwrap();
    }
    let before = outbox_kinds(&db).await;
    let refused = if draft_door {
        stations
            .publish_draft(SHARED_SECOND, 1, &author(), now)
            .await
    } else {
        stations.publish_declared(added, &author(), now).await
    };
    names_the_missing_row(&refused, SHARED_PARENT, SHARED_SECOND, "done");
    assert!(stations.get_active(SHARED_SECOND).await.is_err());
    assert_eq!(outbox_kinds(&db).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_draft_door_refuses_a_child_live_routes_do_not_name() {
    an_added_child_is_refused(true).await;
}

/// The declared door, and then the road its refusal names: an `ad-hoc`
/// child returns nothing and is owed no row (34d5c47e), and once the
/// routes name it, it stands.
#[tokio::test(flavor = "multi_thread")]
async fn the_declared_door_refuses_a_child_live_routes_do_not_name() {
    an_added_child_is_refused(false).await;

    let db = TestDb::new().await;
    let stations = shared_default_fixture(&db, &["done"]).await;
    shared_second_is_routed(&stations).await;
    let standing = standing_from_ad_hoc(&stations, SHARED_SECOND)
        .await
        .unwrap();
    assert_eq!(standing.version, 2);
}

/// The same child, moved: it stood under a parent with no live routes,
/// which owes it no row, and is refused under one whose routes lack it.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_moved_under_live_routes_is_refused_until_they_name_it() {
    let db = TestDb::new().await;
    let stations = shared_default_fixture(&db, &["done"]).await;
    standing_station(&stations, "unrouted-parent", None).await;
    let now = chrono::Utc::now();
    let standing = boss_jobs::StationMode::Standing;
    stations
        .publish_declared(
            child(SHARED_SECOND, "unrouted-parent", 1, standing),
            &author(),
            now,
        )
        .await
        .expect("a parent with no live routes owes its child none");

    let refused = stations
        .publish_declared(
            child(SHARED_SECOND, SHARED_PARENT, 2, standing),
            &author(),
            now,
        )
        .await;
    names_the_missing_row(&refused, SHARED_PARENT, SHARED_SECOND, "done");
    let stands = stations.get_active(SHARED_SECOND).await.unwrap();
    assert_eq!(
        (stands.version, stands.parent.as_deref()),
        (1, Some("unrouted-parent"))
    );

    // Moved `ad-hoc`, named by the next routes, then standing.
    stations
        .publish_declared(
            child(
                SHARED_SECOND,
                SHARED_PARENT,
                2,
                boss_jobs::StationMode::AdHoc,
            ),
            &author(),
            now,
        )
        .await
        .unwrap();
    publish_route_rows(
        &stations,
        SHARED_PARENT,
        2,
        &[
            (SHARED_FIRST, "done", SHARED_FIRST),
            (SHARED_SECOND, "done", SHARED_FIRST),
        ],
    )
    .await;
    standing_from_ad_hoc(&stations, SHARED_SECOND)
        .await
        .unwrap();
}

/// A linked pair moves no station, and its rows may still name another
/// protocol (the station road of backlog c9627c3a): the child is judged as
/// the pair proposes it, and neither row lands on a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_given_another_protocol_is_judged_by_its_parents_live_routes() {
    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    for (kind, outcomes) in [
        ("contract-less", &["done"][..]),
        ("contract-other", &["done", "refused"]),
    ] {
        let mut protocol = contract_protocol(1, outcomes);
        protocol.kind = kind.into();
        live_protocol(&db, protocol).await;
    }
    let now = chrono::Utc::now();
    let parent = stations.get_active(CONTRACT_PARENT).await.unwrap();
    let standing = stations.get_active(CONTRACT_CHILD).await.unwrap();
    let naming = |kind: &str| {
        [&parent, &standing].map(|row| {
            let mut declaration = row.clone();
            declaration.version = 2;
            if declaration.name == CONTRACT_CHILD {
                declaration.admits_with = Some(kind.into());
            }
            LinkedStationVersion {
                expected_active_version: 1,
                declaration,
            }
        })
    };

    let refused = stations
        .publish_linked_pair_judged(naming("contract-other"), &author(), now, &|_| Ok(()))
        .await
        .map(|[_, child]| child);
    names_the_missing_row(&refused, CONTRACT_PARENT, CONTRACT_CHILD, "refused");
    let [_, alone] = naming("contract-other").map(|change| change.declaration);
    let refused = stations.publish_declared(alone, &author(), now).await;
    names_the_missing_row(&refused, CONTRACT_PARENT, CONTRACT_CHILD, "refused");
    for name in [CONTRACT_PARENT, CONTRACT_CHILD] {
        assert_eq!(
            stations.get_active(name).await.unwrap().version,
            1,
            "{name}"
        );
    }

    // Every outcome of this one is routed already.
    stations
        .publish_linked_pair_judged(naming("contract-less"), &author(), now, &|_| Ok(()))
        .await
        .unwrap();
}

/// Engineering as it stood when this landed (read live 2026-12-28): its
/// routes are live, the default is not, and standing children on the
/// default stand there unnamed. They return nothing, so one may still be
/// added; and once the default is live, the child already there keeps its
/// ordinary edits through every door, for it opens no gap.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_already_standing_unrouted_keeps_its_ordinary_edits() {
    let db = TestDb::new().await;
    let stations = contract_fixture(&db).await;
    standing_station(&stations, "added-before-the-default", Some(CONTRACT_PARENT)).await;
    let now = chrono::Utc::now();

    for (version, default_is_live) in [(2, false), (3, true)] {
        if default_is_live {
            live_protocol(&db, default_protocol(1, &["done"])).await;
        }
        for name in [CONTRACT_SIBLING, "added-before-the-default", CONTRACT_CHILD] {
            let mut row = stations.get_active(name).await.unwrap();
            row.version = version;
            row.title = format!("{name} v{version}");
            stations
                .publish_declared(row, &author(), now)
                .await
                .unwrap_or_else(|why| panic!("{name} v{version}: {why}"));
        }
    }

    let mut row = stations.get_active(CONTRACT_SIBLING).await.unwrap();
    row.version = 4;
    row.title = "by the draft door".into();
    stations.create_draft(row, &author(), now).await.unwrap();
    stations
        .publish_draft(CONTRACT_SIBLING, 4, &author(), now)
        .await
        .unwrap();

    let pair = [
        stations.get_active(CONTRACT_PARENT).await.unwrap(),
        stations.get_active(CONTRACT_SIBLING).await.unwrap(),
    ]
    .map(|row| LinkedStationVersion {
        expected_active_version: row.version,
        declaration: StationSpec {
            version: row.version + 1,
            title: "by the linked pair".into(),
            ..row
        },
    });
    stations
        .publish_linked_pair_judged(pair, &author(), now, &|_| Ok(()))
        .await
        .unwrap();

    // One more is another matter: the default now returns `done`.
    let refused = stations
        .publish_declared(
            child(
                "added-after-the-default",
                CONTRACT_PARENT,
                1,
                boss_jobs::StationMode::Standing,
            ),
            &author(),
            now,
        )
        .await;
    names_the_missing_row(&refused, CONTRACT_PARENT, "added-after-the-default", "done");
}

/// A station joining and a route set that does not name it cannot both go
/// live, whichever is first: each holds `stations` to its commit, and the
/// second judges what the first committed (backlog 0287007a).
#[tokio::test(flavor = "multi_thread")]
async fn a_station_joining_and_a_route_set_judge_what_the_other_committed() {
    for station_first in [true, false] {
        let db = TestDb::new().await;
        let stations = PgStations::new(db.pool.clone());
        standing_station(&stations, SHARED_PARENT, None).await;
        standing_station(&stations, SHARED_FIRST, Some(SHARED_PARENT)).await;
        live_protocol(&db, default_protocol(1, &["done"])).await;
        let set: boss_jobs::station_routes::StationRouteSet = serde_json::from_value(
            serde_json::json!({"parent": SHARED_PARENT, "version": 1, "rules": [
                {"from": SHARED_FIRST, "outcome": "done", "to": SHARED_FIRST}
            ]}),
        )
        .unwrap();
        let stamp = boss_core::publisher::EventStamp::new("jobs", author());
        let staged = stations.stage_routing_draft(&set, &stamp).await.unwrap();

        let mut barrier = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let joining = async {
            if !station_first {
                lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            }
            stations
                .publish_declared(
                    child(
                        SHARED_SECOND,
                        SHARED_PARENT,
                        1,
                        boss_jobs::StationMode::Standing,
                    ),
                    &author(),
                    chrono::Utc::now(),
                )
                .await
        };
        let routing = async {
            if station_first {
                lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            }
            stations
                .publish_routing(SHARED_PARENT, 1, staged, &stamp)
                .await
        };
        let release = async {
            sessions_waiting_for_a_lock(&db, 2).await;
            barrier.rollback().await.unwrap();
        };
        let (joined, routed, ()) = tokio::join!(joining, routing, release);
        if station_first {
            joined.unwrap();
            assert!(
                matches!(&routed, Err(StationError::Invalid(why))
                    if why.contains("`done`") && why.contains(SHARED_SECOND)),
                "the routes went live without the child that had joined: {routed:?}"
            );
        } else {
            routed.unwrap();
            names_the_missing_row(&joined, SHARED_PARENT, SHARED_SECOND, "done");
        }
    }
}

/// The same with a protocol: a station joining while the default raises
/// its contract is judged by the version that went live, not by the one it
/// replaced. (The other order is
/// `both_publication_doors_judge_the_station_write_in_flight`.)
#[tokio::test(flavor = "multi_thread")]
async fn a_station_joining_is_judged_by_the_contract_that_went_live_meanwhile() {
    let db = TestDb::new().await;
    let stations = shared_default_fixture(&db, &["done"]).await;
    shared_second_is_routed(&stations).await;

    let mut barrier = db.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let raising = publish_by(&db, false, default_protocol(2, &["done", "held"]));
    let joining = async {
        lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
        standing_from_ad_hoc(&stations, SHARED_SECOND).await
    };
    let release = async {
        sessions_waiting_for_a_lock(&db, 2).await;
        barrier.rollback().await.unwrap();
    };
    let (raised, joined, ()) = tokio::join!(raising, joining, release);
    raised.unwrap();
    names_the_missing_row(&joined, SHARED_PARENT, SHARED_SECOND, "held");
}

/// Backlog 57be6bf1 (review e0028684 F1): both publication doors read the
/// station roster before they waited for the station writes in flight, so
/// a station committing meanwhile was missed and its parent was neither
/// asked nor recorded. Each door, with a real station publication stopped
/// at its event append: a second station joining the shared default under
/// a parent that does not route it, and a child of its own protocol
/// moving to a parent with no routes while no default is live at all.
#[tokio::test(flavor = "multi_thread")]
async fn both_publication_doors_judge_the_station_write_in_flight() {
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};

    let mut missed = Vec::new();
    for (draft_door, shared) in [(false, true), (true, true), (false, false), (true, false)] {
        let db = TestDb::new().await;
        let (stations, next, asked) = if shared {
            let stations = shared_default_fixture(&db, &["done"]).await;
            shared_second_is_routed(&stations).await;
            (
                stations,
                default_protocol(2, &["done", "held"]),
                SHARED_PARENT,
            )
        } else {
            let stations = contract_fixture(&db).await;
            standing_station(&stations, "contract-other", None).await;
            (stations, contract_protocol(2, &["done"]), "contract-other")
        };
        let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
        if draft_door {
            workflows
                .create_draft(next.clone(), &author(), chrono::Utc::now())
                .await
                .unwrap();
        }

        let mut barrier = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let station = async {
            if shared {
                standing_from_ad_hoc(&stations, SHARED_SECOND)
                    .await
                    .unwrap();
            } else {
                let mut row = stations.get_active(CONTRACT_CHILD).await.unwrap();
                row.version += 1;
                row.parent = Some("contract-other".into());
                stations
                    .publish_declared(row, &author(), chrono::Utc::now())
                    .await
                    .unwrap();
            }
        };
        let publishing = async {
            lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            let (actor, now) = (author(), chrono::Utc::now());
            if draft_door {
                workflows.publish(&next.kind, &actor, now).await
            } else {
                workflows
                    .publish_authored(next.clone(), boss_core::job::JobId::new(), &actor, now)
                    .await
            }
        };
        // The station write waits for its event append, and the
        // publication for the station write: for its table, or, having
        // judged without it, for a row it holds or the same append.
        let release = async {
            sessions_waiting_for_a_lock(&db, 2).await;
            barrier.rollback().await.unwrap();
        };
        let ((), published, ()) = tokio::join!(station, publishing, release);
        let published = published.map(|spec| spec.version);
        if !matches!(&published, Err(WorkflowError::Conflict(why))
            if why.contains(&format!("parent station `{asked}`")))
        {
            missed.push(format!(
                "draft_door={draft_door} shared={shared}, `{asked}` not asked: {published:?}"
            ));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
}

/// Backlog 57be6bf1 (review e0028684 F4): one parent holds many stations
/// on the shared default, and answers for each. Routing the first is not
/// routing the second. Both doors, and each records both stations once
/// their parent routes them.
#[tokio::test(flavor = "multi_thread")]
async fn a_parent_answers_for_every_station_it_holds_on_the_default() {
    use boss_jobs::registry::WorkflowError;

    for draft_door in [false, true] {
        let db = TestDb::new().await;
        let stations = shared_default_fixture(&db, &["done"]).await;
        shared_second_is_routed(&stations).await;
        standing_from_ad_hoc(&stations, SHARED_SECOND)
            .await
            .unwrap();
        let next = default_protocol(2, &["done", "held"]);

        let refusal = publish_by(&db, draft_door, next.clone()).await.unwrap_err();
        assert!(
            matches!(&refusal, WorkflowError::Conflict(why)
                if why.contains(SHARED_PARENT) && why.contains(SHARED_SECOND)),
            "draft_door={draft_door}: {refusal}"
        );

        let mut rows = Vec::new();
        for child in [SHARED_FIRST, SHARED_SECOND] {
            rows.extend(["done", "held"].map(|outcome| (child, outcome, SHARED_FIRST)));
        }
        let publication = publish_route_rows(&stations, SHARED_PARENT, 3, &rows).await;
        publish_by(&db, draft_door, next).await.unwrap();
        let event: serde_json::Value = sqlx::query_scalar(
            "SELECT payload FROM event_outbox
              WHERE kind = 'jobs.kind.published' AND payload->>'kind' = $1
              ORDER BY id DESC LIMIT 1",
        )
        .bind(boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            event["_accepted_by"],
            serde_json::json!([{
                "parent": SHARED_PARENT,
                "children": [SHARED_FIRST, SHARED_SECOND],
                "routes": {"version": 3, "publication": publication.to_string()},
            }]),
            "draft_door={draft_door}"
        );
    }
}

/// Publish the first version of `spec` through the conditional door, the
/// one a `workflow-publish` step with `insert_if_absent` takes.
async fn publish_if_absent(
    db: &TestDb,
    spec: boss_jobs::registry::WorkflowSpec,
) -> Result<boss_jobs::registry::WorkflowSpec, boss_jobs::registry::WorkflowError> {
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};

    PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin))
        .publish_authored_if_absent(
            spec,
            boss_core::job::JobId::new(),
            &author(),
            chrono::Utc::now(),
        )
        .await
}

/// Two children standing on the default under one parent, and, when
/// `routed`, the parent's live routes naming the first of them only.
async fn a_parent_routing_one_child_of_two(db: &TestDb, routed: bool) -> PgStations {
    let stations = PgStations::new(db.pool.clone());
    standing_station(&stations, SHARED_PARENT, None).await;
    for child in [SHARED_FIRST, SHARED_SECOND] {
        standing_station(&stations, child, Some(SHARED_PARENT)).await;
    }
    if routed {
        let rows = [(SHARED_FIRST, "done", SHARED_FIRST)];
        publish_route_rows(&stations, SHARED_PARENT, 1, &rows).await;
    }
    stations
}

/// Backlog a1c64196: a protocol's FIRST return contract was published with
/// no parent asked, so the stations on it went live returning outcomes
/// their parent's live routes send nowhere. All three doors, and both ways
/// to a first contract: no version published yet, and one that declares
/// none (which the conditional door never replaces). A parent that has
/// published no routes is not asked, and is recorded as having none.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_return_contract_asks_the_parents_whose_routes_are_live() {
    use boss_jobs::registry::{PgWorkflows, WorkflowError, WorkflowRegistry};

    let kind = boss_jobs::station_frames::DEFAULT_ADMISSION_WORKFLOW;
    let mut wrong = Vec::new();
    for (door, published, routed) in [
        ("authored", false, true),
        ("draft", false, true),
        ("if-absent", false, true),
        ("authored", true, true),
        ("draft", true, true),
        ("authored", true, false),
        ("draft", false, false),
        ("if-absent", false, false),
    ] {
        let case = format!("door={door} published={published} routed={routed}");
        let db = TestDb::new().await;
        let stations = a_parent_routing_one_child_of_two(&db, routed).await;
        if published {
            let mut bare = default_protocol(1, &["done"]);
            bare.metadata.as_object_mut().unwrap().remove("returns");
            live_protocol(&db, bare).await;
        }
        let publish = async || {
            let first = default_protocol(1, &["done"]);
            match door {
                "if-absent" => publish_if_absent(&db, first).await,
                door => publish_by(&db, door == "draft", first).await,
            }
        };
        let mut routes = serde_json::Value::Null;
        if routed {
            let registry = PgWorkflows::for_fixture(db.pool.clone());
            let live = async || registry.get_active(kind).await.ok().map(|row| row.version);
            let before = live().await;
            assert_eq!(before.is_some(), published, "{case}");
            let judged = publish().await;
            let named = [SHARED_PARENT, SHARED_SECOND, "`done`"];
            if !matches!(&judged, Err(WorkflowError::Conflict(why))
                if named.iter().all(|name| why.contains(name)))
            {
                wrong.push(format!("{case}: {:?}", judged.map(|row| row.version)));
                continue;
            }
            assert_eq!(live().await, before, "{case}");

            let rows = [SHARED_FIRST, SHARED_SECOND].map(|child| (child, "done", SHARED_FIRST));
            let publication = publish_route_rows(&stations, SHARED_PARENT, 2, &rows).await;
            routes = serde_json::json!({"version": 2, "publication": publication.to_string()});
        }
        if let Err(why) = publish().await {
            panic!("{case}: {why}");
        }
        let event: serde_json::Value = sqlx::query_scalar(
            "SELECT payload FROM event_outbox
              WHERE kind = 'jobs.kind.published' AND payload->>'kind' = $1
              ORDER BY id DESC LIMIT 1",
        )
        .bind(kind)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let accepted = serde_json::json!([{
            "parent": SHARED_PARENT,
            "children": [SHARED_FIRST, SHARED_SECOND],
            "routes": routes,
        }]);
        if event["_accepted_by"] != accepted {
            wrong.push(format!("{case}: recorded {}", event["_accepted_by"]));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The first contract is judged by the station write in flight, as a
/// raised one is (backlog a1c64196): each door waits for a second child
/// that is joining, and then asks its parent about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_return_contract_judges_the_station_write_in_flight() {
    use boss_jobs::registry::WorkflowError;

    let mut missed = Vec::new();
    for door in ["authored", "draft", "if-absent"] {
        let db = TestDb::new().await;
        let stations = PgStations::new(db.pool.clone());
        standing_station(&stations, SHARED_PARENT, None).await;
        standing_station(&stations, SHARED_FIRST, Some(SHARED_PARENT)).await;
        let rows = [(SHARED_FIRST, "done", SHARED_FIRST)];
        publish_route_rows(&stations, SHARED_PARENT, 1, &rows).await;
        let first = default_protocol(1, &["done"]);
        let workflows = boss_jobs::registry::PgWorkflows::guarded(
            db.pool.clone(),
            std::sync::Arc::new(OneAdmin),
        );
        if door == "draft" {
            use boss_jobs::registry::WorkflowRegistry;
            workflows
                .create_draft(first.clone(), &author(), chrono::Utc::now())
                .await
                .unwrap();
        }

        let mut barrier = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let joiner = author();
        let joining = stations.publish_declared(
            child(
                SHARED_SECOND,
                SHARED_PARENT,
                1,
                boss_jobs::StationMode::Standing,
            ),
            &joiner,
            chrono::Utc::now(),
        );
        let publishing = async {
            use boss_jobs::registry::WorkflowRegistry;
            lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            match door {
                "draft" => {
                    workflows
                        .publish(&first.kind, &author(), chrono::Utc::now())
                        .await
                }
                "authored" => publish_by(&db, false, first.clone()).await,
                _ => publish_if_absent(&db, first.clone()).await,
            }
        };
        let release = async {
            sessions_waiting_for_a_lock(&db, 2).await;
            barrier.rollback().await.unwrap();
        };
        let (joined, published, ()) = tokio::join!(joining, publishing, release);
        joined.unwrap();
        if !matches!(&published, Err(WorkflowError::Conflict(why))
            if why.contains(SHARED_PARENT) && why.contains(SHARED_SECOND))
        {
            missed.push(format!("{door}: {:?}", published.map(|row| row.version)));
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
}

/// The platform seed is judged by no route (backlog a1c64196): it runs at
/// boot, before the stations it ships are there to ask, and a refusal
/// would stop the boot. The same rows a runtime door refuses are seeded.
#[tokio::test(flavor = "multi_thread")]
async fn the_platform_seed_publishes_a_first_contract_its_parent_does_not_route() {
    use boss_jobs::registry::PgWorkflows;

    let db = TestDb::new().await;
    a_parent_routing_one_child_of_two(&db, true).await;
    let first = default_protocol(1, &["done"]);
    publish_if_absent(&db, first.clone()).await.unwrap_err();

    let seed = PgWorkflows::for_bootstrap(db.pool.clone());
    let report = boss_jobs::workflow_seed::seed_workflows(
        &seed,
        &[first],
        &author(),
        chrono::Utc::now(),
        false,
    )
    .await
    .unwrap();
    assert!(report.to_string().contains(": inserted"), "{report}");
}

/// Backlog 57be6bf1 (review e0028684 F4): the default is shared, and a
/// field it guaranteed on an outcome is still not its parents' to give up
/// by routes that name only the outcome (review 154383f8 F1).
#[tokio::test(flavor = "multi_thread")]
async fn the_shared_default_cannot_withdraw_a_field_it_guaranteed() {
    use boss_jobs::registry::WorkflowError;

    let db = TestDb::new().await;
    shared_default_fixture(&db, &["done", "held"]).await;
    let fields = |version: u32, fields: &[&str]| {
        with_required(default_protocol(version, &["done", "held"]), "done", fields)
    };
    publish_by(&db, false, fields(2, &["return_output.car"]))
        .await
        .unwrap();
    let refusal = publish_by(&db, false, fields(3, &[])).await.unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains(SHARED_PARENT) && why.contains("`done`")
                && why.contains("`return_output.car`")),
        "{refusal}"
    );
}

/// Backlog 57be6bf1 (review e0028684 F4): a station on the shared default
/// that returns by a live row of its own keeps the outcome that row
/// names, as a station of its own protocol does (aae79d4d). Its parent
/// routes the new contract throughout.
#[tokio::test(flavor = "multi_thread")]
async fn the_shared_default_keeps_the_outcome_a_users_return_row_names() {
    use boss_core::publisher::EventStamp;
    use boss_jobs::registry::WorkflowError;

    const INNER: &str = "shared-inner";
    let db = TestDb::new().await;
    let stations = shared_default_fixture(&db, &["done", "held"]).await;
    let mut inner = contract_protocol(1, &["ok"]);
    inner.kind = "shared-inner-intake".into();
    inner.metadata["owner"] = serde_json::json!(INNER);
    live_protocol(&db, inner.clone()).await;
    let mut row = spec(INNER);
    row.status = WorkflowStatus::Active;
    row.id = Some(INNER.into());
    row.parent = Some(SHARED_FIRST.into());
    row.admits_with = Some(inner.kind);
    row.mode = Some(boss_jobs::StationMode::Standing);
    stations
        .publish_declared(row.clone(), &author(), row.created_at)
        .await
        .unwrap();
    let returns = |version: i32, named: &'static str| {
        let stations = &stations;
        async move {
            let set = serde_json::from_value(serde_json::json!({
                "parent": SHARED_FIRST,
                "version": version,
                "rules": [{"from": INNER, "outcome": "ok", "to": "return", "as": named}],
            }))
            .unwrap();
            let stamp = EventStamp::new("jobs", author());
            let staged = stations.stage_routing_draft(&set, &stamp).await.unwrap();
            stations
                .publish_routing(SHARED_FIRST, version, staged, &stamp)
                .await
                .unwrap();
        }
    };
    returns(1, "held").await;

    let dropped = default_protocol(2, &["done"]);
    let refusal = publish_by(&db, false, dropped.clone()).await.unwrap_err();
    assert!(
        matches!(&refusal, WorkflowError::Conflict(why)
            if why.contains("`held`") && why.contains(INNER) && why.contains(SHARED_FIRST)),
        "{refusal}"
    );

    // Leaving the default drops the outcome too: a row that is no longer
    // standing admits with no protocol (backlog 6f709551 F3).
    let mut row = stations.get_active(SHARED_FIRST).await.unwrap();
    row.version += 1;
    row.mode = Some(boss_jobs::StationMode::AdHoc);
    let refusal = stations
        .publish_declared(row, &author(), chrono::Utc::now())
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("`held`") && refusal.contains("no protocol"),
        "{refusal}"
    );

    returns(2, "done").await;
    publish_by(&db, false, dropped).await.unwrap();
}

/// Backlog 57be6bf1 (review e0028684 F3): when only top-level stations
/// use the default, no parent routes what it returns, so none has to
/// accept a new version. It was refused as "no admitting parent could be
/// read", for ever. A station under a parent that routes, but not it, is
/// asked for again.
#[tokio::test(flavor = "multi_thread")]
async fn a_default_only_top_level_stations_use_takes_a_new_version() {
    for draft_door in [false, true] {
        let db = TestDb::new().await;
        let stations = PgStations::new(db.pool.clone());
        standing_station(&stations, SHARED_PARENT, None).await;
        live_protocol(&db, default_protocol(1, &["done"])).await;
        publish_by(&db, draft_door, default_protocol(2, &["done", "held"]))
            .await
            .unwrap_or_else(|why| panic!("draft_door={draft_door}: {why}"));

        standing_station(&stations, SHARED_FIRST, Some(SHARED_PARENT)).await;
        publish_route_rows(
            &stations,
            SHARED_PARENT,
            1,
            &[
                (SHARED_FIRST, "done", SHARED_FIRST),
                (SHARED_FIRST, "held", SHARED_FIRST),
            ],
        )
        .await;
        let refusal = publish_by(
            &db,
            draft_door,
            default_protocol(3, &["done", "held", "late"]),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            refusal.contains(SHARED_PARENT) && refusal.contains("`late`"),
            "{refusal}"
        );
    }
}

/// Review 154383f8 F5: both orders of the race, with real publications
/// on each side stopped at their event append (judgement made, fence
/// held): the second must judge what the first COMMITTED, where
/// `a_route_set_waits_for_a_workflow_publication_in_progress` rolls its
/// holder back. A contract adding `refused` and a route set dropping it
/// cannot both commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_contract_change_and_a_route_set_judge_what_the_other_committed() {
    use boss_core::job::JobId;
    use boss_core::publisher::EventStamp;
    use boss_jobs::registry::{PgWorkflows, WorkflowRegistry};
    use boss_jobs::station_routes::{StationRoute, StationRouteSet};

    for workflow_first in [true, false] {
        let db = TestDb::new().await;
        let stations = contract_fixture(&db).await;
        publish_contract_routes(&stations, 2, &["done", "held", "refused"]).await;
        let workflows = PgWorkflows::guarded(db.pool.clone(), std::sync::Arc::new(OneAdmin));
        let stamp = EventStamp::new("jobs", author());
        let draft = StationRouteSet {
            parent: CONTRACT_PARENT.into(),
            version: 3,
            rules: ["done", "held"]
                .iter()
                .map(|outcome| StationRoute {
                    from: CONTRACT_CHILD.into(),
                    outcome: (*outcome).into(),
                    to: CONTRACT_SIBLING.into(),
                    returns_as: None,
                })
                .collect(),
        };
        let staged = stations.stage_routing_draft(&draft, &stamp).await.unwrap();

        let mut barrier = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE event_outbox IN SHARE MODE")
            .execute(&mut *barrier)
            .await
            .unwrap();
        let contract = async {
            if !workflow_first {
                lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            }
            workflows
                .publish_authored(
                    contract_protocol(2, &["done", "refused"]),
                    JobId::new(),
                    &author(),
                    chrono::Utc::now(),
                )
                .await
        };
        let routes = async {
            if workflow_first {
                lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            }
            stations
                .publish_routing(CONTRACT_PARENT, 3, staged, &stamp)
                .await
        };
        let release = async {
            lock_waiters(&db, "event_outbox", "RowExclusiveLock", 1).await;
            if workflow_first {
                lock_waiters(&db, "workflows", "ShareLock", 1).await;
            } else {
                lock_waiters(&db, "workflows", "ShareRowExclusiveLock", 1).await;
            }
            barrier.rollback().await.unwrap();
        };
        let (contract, routes, ()) = tokio::join!(contract, routes, release);
        assert_eq!(
            contract.is_ok(),
            workflow_first,
            "workflow_first={workflow_first}: {:?}",
            contract.map(|spec| spec.version)
        );
        assert_eq!(
            routes.is_ok(),
            !workflow_first,
            "workflow_first={workflow_first}: {routes:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn station_event_kinds_are_registered() {
    let db = TestDb::new().await;
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind_pattern FROM event_kinds WHERE kind_pattern LIKE 'jobs.station.%' ORDER BY kind_pattern",
    )
    .fetch_all(&db.pool)
    .await
    .expect("read event_kinds");
    assert_eq!(
        kinds,
        // Alphabetical, because the query is ORDER BY kind_pattern —
        // `claimed` sorts before `draft_saved`; `quarantined` sorts
        // between `published` and `retired`.
        //
        // This list is the second home of a fact that lives in the
        // event_kinds INSERTs of the station migrations (§9a's equality
        // test), and it did exactly its job: adding
        // `jobs.station.quarantined` in 120 reddened here, which is how
        // an unregistered marker gets caught before it reaches
        // production rather than after.
        vec![
            STATION_CLAIMED.to_string(),
            STATION_DRAFT_SAVED.to_string(),
            STATION_PUBLISHED.to_string(),
            boss_jobs::events::STATION_PULL_EMPTY.to_string(),
            STATION_QUARANTINED.to_string(),
            boss_jobs::events::STATION_RESOURCE_REFUSED.to_string(),
            STATION_RETIRED.to_string(),
            boss_jobs::events::STATION_ROUTING_DRAFT_SAVED.to_string(),
            boss_jobs::events::STATION_ROUTING_PUBLICATION_HELD.to_string(),
            boss_jobs::events::STATION_ROUTING_PUBLISHED.to_string(),
            boss_jobs::events::STATION_SELECTION_EVIDENCE.to_string(),
        ]
    );
}

/// The station door and the pools door over one database, as an operator
/// reaches them.
fn one_tree_doors(db: &TestDb) -> axum::Router {
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use std::sync::Arc;

    let bus = boss_testing::RecordingEventBus::new();
    router(JobsApiState {
        stations: Some(Arc::new(PgStations::new(db.pool.clone()))),
        pools: Some(Arc::new(boss_jobs::pools::PgPools::new(db.pool.clone()))),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::PgJobs::new(db.pool.clone())),
            bus.clone(),
            boss_core::publisher::DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow("ceo", Action::Update, Resource::workflow(), Scope::All)
                    .allow("ceo", Action::Publish, Resource::pool(), Scope::All)
                    .allow("ceo", Action::Retire, Resource::pool(), Scope::All)
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    })
}

fn tree_pool(name: &str, version: i32, amount: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "version": version, "status": "active", "unit": "slot",
        "kind": "flow", "capacity": {"state": "configured", "amount": amount},
        "capacity_from": "the one-tree fixture",
    })
}

/// A company holding `desk`, `desk` holding `shelf`, and `lone` beside
/// them; two pools of 5, one of which `desk` holds 2 of.
async fn one_tree(db: &TestDb) -> (PgStations, [StationSpec; 4]) {
    use boss_jobs::pools::PoolRegistry;

    let now = chrono::Utc::now();
    let pools = boss_jobs::pools::PgPools::new(db.pool.clone());
    for name in ["robots:held", "robots:spare"] {
        let spec = boss_jobs::pools::authored_row(&tree_pool(name, 1, "5")).unwrap();
        pools.publish_declared(spec, &author(), now).await.unwrap();
    }
    let stand = |name: &str, id: &str, parent: Option<&str>| StationSpec {
        id: Some(id.into()),
        parent: parent.map(Into::into),
        mode: Some(StationMode::Standing),
        version: 1,
        ..spec(name)
    };
    let company = "4e708191-8909-4ceb-863f-16a891b67695";
    let desk = "ff3884b7-0192-42b3-a8ff-9b74eb855b96";
    let mut rows = [
        stand("one-tree-company", company, None),
        stand("one-tree-desk", desk, Some(company)),
        stand(
            "one-tree-shelf",
            "095645c3-4d41-4237-b8ab-ee5297836cca",
            Some(desk),
        ),
        stand(
            "one-tree-lone",
            "0b1d8a36-1f5c-4a36-9c5e-6d8f0f3f2a11",
            Some(company),
        ),
    ];
    rows[1].allocation.insert(
        "robots:held".into(),
        boss_jobs::resources::Quantity::parse("2").unwrap(),
    );
    let registry = PgStations::new(db.pool.clone());
    for row in &rows {
        registry
            .publish_declared(row.clone(), &author(), now)
            .await
            .unwrap();
    }
    (registry, rows)
}

/// Send `request` while `beside`, another writer's open transaction, holds
/// what it wrote; commit that writer once the request waits for `mode` on
/// `relation`, or has answered without waiting; and hand back the answer.
async fn answered_beside(
    db: &TestDb,
    beside: sqlx::Transaction<'static, sqlx::Postgres>,
    relation: &str,
    mode: &str,
    request: boss_testing::TestRequest,
) -> boss_testing::TestResponse {
    let app = one_tree_doors(db);
    let answer = tokio::spawn(async move { request.as_user("emp-cto", "ceo").send(&app).await });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE relation = $1::regclass
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND mode = $2 AND NOT granted",
        )
        .bind(relation)
        .bind(mode)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        if waiting > 0 || answer.is_finished() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the write neither waited for {mode} on {relation} nor answered"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    beside.commit().await.unwrap();
    answer.await.unwrap()
}

/// Backlog 2e49ef93, review aee80c64 A2. The door read the pools before the
/// write's lock, so a pool retired beside the publish left a live station
/// holding a pool nobody declares. The pools are read under the lock now.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_publish_is_judged_by_the_pools_that_stand_when_it_lands() {
    let db = TestDb::new().await;
    let (registry, [_, _, _, lone]) = one_tree(&db).await;
    let mut third = lone.clone();
    third.name = "one-tree-third".into();
    third.id = Some("6b1b3a52-93b2-4d57-8a94-0d6f8c3a7b22".into());
    third.allocation.insert(
        "robots:spare".into(),
        boss_jobs::resources::Quantity::parse("1").unwrap(),
    );
    registry
        .create_draft(third.clone(), &author(), chrono::Utc::now())
        .await
        .unwrap();

    let mut other = db.pool.begin().await.unwrap();
    sqlx::query("UPDATE resource_pools SET status = 'retired' WHERE name = 'robots:spare'")
        .execute(&mut *other)
        .await
        .unwrap();
    let answer = answered_beside(
        &db,
        other,
        "resource_pools",
        "ShareLock",
        boss_testing::TestRequest::post("/api/stations/one-tree-third/versions/1/publish"),
    )
    .await;
    answer.assert_status(axum::http::StatusCode::CONFLICT);
    let said = answer.body_text();
    assert!(
        said.contains("`robots:spare`, which no active pool row declares"),
        "{said}"
    );
    assert!(registry.get_active("one-tree-third").await.is_err());
}

/// The mirror image, at both pool writes: the stations were read before the
/// pool's lock, so an allocation landing beside a pool change was left with
/// no pool, or with more of one than it has.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_change_is_judged_by_the_stations_that_stand_when_it_lands() {
    for (path, body, says) in [
        (
            "/api/pools/robots:spare/retire",
            None,
            "`robots:spare`, which no active pool row declares",
        ),
        (
            "/api/pools/robots:spare/publish",
            Some(tree_pool("robots:spare", 2, "1")),
            "robots:spare",
        ),
    ] {
        let db = TestDb::new().await;
        one_tree(&db).await;
        let mut other = db.pool.begin().await.unwrap();
        sqlx::query(
            "UPDATE stations SET allocation = '{\"robots:spare\": \"4\"}'
             WHERE name = 'one-tree-lone' AND status = 'active'",
        )
        .execute(&mut *other)
        .await
        .unwrap();
        let mut request = boss_testing::TestRequest::post(path);
        if let Some(body) = &body {
            request = request.json(body);
        }
        let answer = answered_beside(&db, other, "stations", "ShareLock", request).await;
        answer.assert_status(axum::http::StatusCode::CONFLICT);
        let said = answer.body_text();
        assert!(
            said.contains(says) && said.contains("one-tree-"),
            "{path}: {said}"
        );
        let live: Vec<i32> = sqlx::query_scalar(
            "SELECT version FROM resource_pools WHERE name = 'robots:spare' AND status = 'active'",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(live, [1], "{path}: nothing was written");
    }
}

/// A judged pool write waits for the stations BEFORE it takes its pool's
/// lineage. A native claim holds `stations` SHARE and then waits for a
/// pool's lineage, and a station publish waits for that claim: a pool write
/// holding the lineage while it queued behind the publish would close the
/// ring.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_write_waiting_for_the_stations_holds_no_lineage() {
    for (path, body) in [
        ("/api/pools/robots:spare/retire", None),
        (
            "/api/pools/robots:spare/publish",
            Some(tree_pool("robots:spare", 2, "4")),
        ),
    ] {
        let db = TestDb::new().await;
        one_tree(&db).await;
        let mut publisher = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE stations IN SHARE ROW EXCLUSIVE MODE")
            .execute(&mut *publisher)
            .await
            .unwrap();
        let app = one_tree_doors(&db);
        let mut request = boss_testing::TestRequest::post(path).as_user("emp-cto", "ceo");
        if let Some(body) = &body {
            request = request.json(body);
        }
        let answer = tokio::spawn(async move { request.send(&app).await });
        lock_waiters(&db, "stations", "ShareLock", 1).await;
        let free: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtext('resource_pools'), hashtext('robots:spare'))",
        )
        .fetch_one(&mut *publisher)
        .await
        .unwrap();
        assert!(
            free,
            "{path}: the lineage is held while the stations are awaited"
        );
        publisher.commit().await.unwrap();
        answer
            .await
            .unwrap()
            .assert_status(axum::http::StatusCode::OK);
    }
}

/// A retirement is judged against the tree as it stands when it lands
/// (backlog 2e49ef93): a child moved under the station beside it, or a pool
/// naming it, is seen, and the station keeps its row.
#[tokio::test(flavor = "multi_thread")]
async fn a_station_retirement_is_judged_by_the_tree_that_stands_when_it_lands() {
    for (write, relation, mode, says) in [
        (
            "UPDATE stations SET parent = '0b1d8a36-1f5c-4a36-9c5e-6d8f0f3f2a11'
             WHERE name = 'one-tree-shelf' AND status = 'active'",
            "stations",
            "ShareRowExclusiveLock",
            "station `one-tree-shelf` names parent",
        ),
        (
            "UPDATE resource_pools SET spec = spec || '{\"station\": \"one-tree-lone\"}'
             WHERE name = 'robots:spare' AND status = 'active'",
            "resource_pools",
            "ShareLock",
            "pool `robots:spare` names station `one-tree-lone`",
        ),
    ] {
        let db = TestDb::new().await;
        let (registry, _) = one_tree(&db).await;
        let mut other = db.pool.begin().await.unwrap();
        sqlx::query(write).execute(&mut *other).await.unwrap();
        let answer = answered_beside(
            &db,
            other,
            relation,
            mode,
            boss_testing::TestRequest::post("/api/stations/one-tree-lone/retire"),
        )
        .await;
        let said = answer.body_text();
        assert_eq!(answer.status, 409, "beside {write}: {said}");
        assert!(said.contains(says), "{said}");
        registry
            .get_active("one-tree-lone")
            .await
            .expect("a refused retirement writes nothing");
        assert!(
            !outbox_kinds(&db)
                .await
                .contains(&STATION_RETIRED.to_string())
        );
    }

    // Beside nothing, the same leaf retires.
    let db = TestDb::new().await;
    let (registry, _) = one_tree(&db).await;
    boss_testing::TestRequest::post("/api/stations/one-tree-lone/retire")
        .as_user("emp-cto", "ceo")
        .send(&one_tree_doors(&db))
        .await
        .assert_status(axum::http::StatusCode::NO_CONTENT);
    assert!(registry.get_active("one-tree-lone").await.is_err());
}

/// The routes door is asked by a station's id or its name, and refuses what
/// is neither (backlog 25df920b): asked for `engineering` by name it once
/// answered that no routes were live, seconds after they went live.
#[tokio::test]
async fn the_live_routes_door_takes_a_name_and_refuses_what_is_no_station() {
    use std::sync::Arc;

    use axum::http::StatusCode;
    use boss_core::publisher::{DomainPublisher, EventStamp};
    use boss_jobs::http::{JobsApiState, router};
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use boss_testing::{RecordingEventBus, TestRequest};

    let db = TestDb::new().await;
    let registry = Arc::new(PgStations::new(db.pool.clone()));
    let mut draft = routing_draft_fixture(&registry).await;
    let mut named = spec("a-named-parent");
    named.status = WorkflowStatus::Active;
    named.id = Some("7a1c0d52-named-parent-id".into());
    named.parent = Some(draft.parent.clone());
    named.mode = Some(boss_jobs::StationMode::Standing);
    let mut child = spec("a-named-child");
    child.status = WorkflowStatus::Active;
    child.id = Some("7a1c0d52-named-child-id".into());
    child.parent = named.id.clone();
    child.mode = Some(boss_jobs::StationMode::Standing);
    for row in [&named, &child] {
        registry
            .publish_declared(row.clone(), &author(), row.created_at)
            .await
            .unwrap();
    }
    draft.parent = named.id.clone().unwrap();
    for rule in &mut draft.rules {
        rule.from = child.id.clone().unwrap();
        rule.to = child.id.clone().unwrap();
    }
    let stamp = EventStamp::new("jobs", author());
    let event = registry.stage_routing_draft(&draft, &stamp).await.unwrap();
    registry
        .publish_routing(&draft.parent, draft.version, event, &stamp)
        .await
        .unwrap();

    let bus = RecordingEventBus::new();
    let app = router(JobsApiState {
        stations: Some(registry.clone()),
        ..JobsApiState::minimal(
            Arc::new(boss_jobs::InMemoryJobs::new()),
            bus.clone(),
            DomainPublisher::new(bus, "jobs"),
            Arc::new(
                FakePolicyClient::builder()
                    .allow("reader", Action::Read, Resource::workflow(), Scope::All)
                    .build(),
            ),
            Arc::new(boss_clock_client::WallClockClient),
        )
    });
    let ask = |parent: &str| {
        TestRequest::get(format!("/api/stations/{parent}/routes")).as_user("emp-reader", "reader")
    };
    let by_id = ask(&draft.parent).send(&app).await;
    by_id.assert_status(StatusCode::OK);
    let by_id = by_id.assert_json::<serde_json::Value>();
    assert_eq!(by_id["live"]["version"], serde_json::json!(draft.version));
    let by_name = ask("a-named-parent").send(&app).await;
    by_name.assert_status(StatusCode::OK);
    assert_eq!(by_name.assert_json::<serde_json::Value>(), by_id);
    ask("no-such-station")
        .send(&app)
        .await
        .assert_status(StatusCode::NOT_FOUND);
}
