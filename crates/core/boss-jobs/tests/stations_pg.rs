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
use boss_jobs::stations::StationError;
use boss_jobs::{PgStations, StationKind, StationRegistry, StationSpec};
use boss_testing::TestDb;
use unmarked_stations::unmarked_stations;

fn author() -> ActorId {
    ActorId::Human("emp-cto".into())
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
            .arg(boss_jobs::station_seed::platform_stations_path())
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
        .create_draft(spec("loading-dock"), &author(), now)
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
    // that knows nothing about the clause.
    let by_hand = StationSpec::draft(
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
    registry
        .create_draft(by_hand, &author(), now)
        .await
        .expect("draft a hand-authored version");
    let hand_published = registry
        .publish("loading-dock", &author(), now)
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
        }],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_routing_draft_stages_return_the_recorded_version() {
    use boss_core::publisher::EventStamp;

    let db = TestDb::new().await;
    let registry = PgStations::new(db.pool.clone());
    let mut draft = routing_draft_fixture(&registry).await;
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
            STATION_QUARANTINED.to_string(),
            boss_jobs::events::STATION_RESOURCE_REFUSED.to_string(),
            STATION_RETIRED.to_string(),
            boss_jobs::events::STATION_ROUTING_DRAFT_SAVED.to_string(),
            boss_jobs::events::STATION_SELECTION_EVIDENCE.to_string(),
        ]
    );
}
