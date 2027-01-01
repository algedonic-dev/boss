//! The registries' recovery export over Postgres (backlog c26aacaa,
//! design 942dc0ac Q2) — the adapters the export binary reads with.
//!
//! The in-memory half lives beside the module
//! (`boss_jobs::registry_export` tests). This half pins what only the
//! database can: that each Pg adapter names every lineage its table
//! holds — the migrated rows a fresh deployment starts with, and a
//! lineage an operator retired, which `list_active` would miss and a
//! restore without it would let the next bootstrap re-insert.

use boss_core::actor::ActorId;
use boss_jobs::cadence::{CadenceRegistry, PgCadence};
use boss_jobs::pools::PgPools;
use boss_jobs::registry::{
    BOOTSTRAP_AUTHOR, StepSpec, Terminal, WorkflowRegistry, WorkflowSpec, WorkflowStatus,
};
use boss_jobs::registry_export::{Registries, RegistryExport, diff, export};
use boss_jobs::{PgStations, PgWorkflows};
use boss_testing::TestDb;
use chrono::{DateTime, Utc};

#[tokio::test(flavor = "multi_thread")]
async fn a_migrated_database_exports_every_lineage_and_names_what_moved_after() {
    let db = TestDb::new().await;
    let workflows = PgWorkflows::new(db.pool.clone());
    let stations = PgStations::new(db.pool.clone());
    let pools = PgPools::new(db.pool.clone());
    let cadence = PgCadence::new(db.pool.clone());
    let registries = Registries {
        workflows: &workflows,
        stations: &stations,
        pools: &pools,
        cadence: &cadence,
    };
    let now = DateTime::<Utc>::UNIX_EPOCH;

    let before = export(&registries, "testdb", now).await.expect("export");
    let reconcile = before
        .cadence_rules
        .iter()
        .find(|r| r.name() == "train-reconcile" && r.status == WorkflowStatus::Active)
        .expect("the migrated train-reconcile rule is exported")
        .version;
    assert!(
        before.stations.iter().any(|s| s.name == "loading-dock"),
        "the migrated loading-dock station is exported"
    );

    let again = export(
        &registries,
        "another label",
        now + chrono::Duration::days(1),
    )
    .await
    .expect("export again");
    assert_eq!(
        before.digest, again.digest,
        "an unchanged database exports to one digest"
    );

    let operator = ActorId::Human("emp-operator".into());
    cadence
        .retire("train-reconcile", &operator, now)
        .await
        .expect("retire")
        .expect("the rule was active");
    let after = export(&registries, "testdb", now)
        .await
        .expect("export after");
    let retired = after
        .cadence_rules
        .iter()
        .find(|r| r.name() == "train-reconcile" && r.version == reconcile)
        .expect("a RETIRED lineage is still exported");
    assert_eq!(retired.status, WorkflowStatus::Retired);
    let lines: Vec<String> = diff(&before, &after)
        .expect("diff")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        lines,
        vec![format!(
            "cadence_rules train-reconcile v{reconcile}: differs on status"
        )]
    );

    let text = serde_json::to_string(&after).expect("encode");
    let read: RegistryExport = serde_json::from_str(&text).expect("decode");
    let read = read.checked().expect("the file checks");
    assert!(diff(&read, &after).expect("diff").is_empty());
}

fn protocol(kind: &str, label: &str) -> WorkflowSpec {
    WorkflowSpec::platform_seed(
        kind,
        label.to_string(),
        "platform",
        vec!["asset".into()],
        vec![
            StepSpec {
                title: "start".into(),
                kind: "task".into(),
                ready_when: "true".into(),
                ..Default::default()
            },
            StepSpec {
                title: "finish".into(),
                kind: "task".into(),
                ready_when: "steps.start.done".into(),
                terminal: Some(Terminal {
                    outcome: "done".into(),
                }),
                ..Default::default()
            },
        ],
    )
}

/// Backlog 3a46c89b. `created_by` is what the boot reads before it
/// publishes a code default over a row, so this follows one operator's
/// protocol from its publish, through the export, to the boot that would
/// replace it if a restore lost its author.
#[tokio::test(flavor = "multi_thread")]
async fn an_operators_protocol_keeps_its_author_through_an_export() {
    let db = TestDb::new().await;
    let workflows = PgWorkflows::for_fixture(db.pool.clone());
    let stations = PgStations::new(db.pool.clone());
    let pools = PgPools::new(db.pool.clone());
    let cadence = PgCadence::new(db.pool.clone());
    let registries = Registries {
        workflows: &workflows,
        stations: &stations,
        pools: &pools,
        cadence: &cadence,
    };
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let boot = ActorId::Automation("platform-workflow-seed".into());
    let operator = ActorId::Human("emp-operator".into());
    let default = protocol("export-author", "As the code ships it");
    workflows
        .bootstrap_reconcile(std::slice::from_ref(&default), &boot, now)
        .await
        .expect("boot seeds v1");
    let edited = protocol("export-author", "As the operator wants it");
    workflows
        .create_draft(edited, &operator, now)
        .await
        .expect("draft v2");
    workflows
        .publish("export-author", &operator, now)
        .await
        .expect("publish v2");

    let out = export(&registries, "testdb", now).await.expect("export");
    let authors: Vec<(i32, String)> = out
        .workflow_authors
        .iter()
        .filter(|a| a.kind == "export-author")
        .map(|a| (a.version, a.created_by.clone()))
        .collect();
    assert_eq!(
        authors,
        vec![(1, BOOTSTRAP_AUTHOR.to_string()), (2, operator.to_string())]
    );

    // A boot leaves the operator's row alone, and the export still holds.
    let kept = workflows
        .bootstrap_reconcile(std::slice::from_ref(&default), &boot, now)
        .await
        .expect("boot again");
    assert_eq!((kept.preserved, kept.republished), (1, 0));

    // What a restore that lost the author would leave: the column's
    // default. The comparison names the row, and the next boot replaces
    // the protocol, which is why it has to be named.
    sqlx::query(
        "UPDATE workflows SET created_by = DEFAULT WHERE kind = 'export-author' AND version = 2",
    )
    .execute(&db.pool)
    .await
    .expect("lose the author");
    let lost = export(&registries, "testdb", now).await.expect("export");
    assert_ne!(out.digest, lost.digest);
    let lines: Vec<String> = diff(&out, &lost)
        .expect("diff")
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        lines,
        vec!["workflows export-author v2: differs on created_by".to_string()]
    );
    let replaced = workflows
        .bootstrap_reconcile(std::slice::from_ref(&default), &boot, now)
        .await
        .expect("boot over the lost author");
    assert_eq!((replaced.preserved, replaced.republished), (0, 1));
}
