//! `PgDepartments::publish` on a real database — the departments
//! registry's one write (backlog 7edf0e97, car 0 of design 8c3e9599).
//!
//! Measured before it existed (2026-09-25): the 13 rows migration
//! 20260919181324 seeds into every instance could not be changed —
//! no POST, no PUT, and the only write in the tree was a test's raw
//! SQL. These pin what the in-memory double cannot: the row, its
//! `department` Subject identity row and its fact commit together; a
//! retirement is stamped once and kept; a code the tenant does not
//! declare is left alone.

use boss_core::actor::ActorId;
use boss_core::port::EventBus;
use boss_core::publish::PublishMode;
use boss_core::publisher::EventStamp;
use boss_jobs::department::declare::DepartmentInput;
use boss_jobs::department::registry::{DepartmentRegistry, PgDepartments};
use boss_testing::{RecordingEventBus, TestDb};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

fn stamp() -> EventStamp {
    EventStamp::new("jobs", ActorId::Automation("tenant-seed".into()))
}

fn declared(code: &str, label: &str, function: &str, sort_order: i32) -> DepartmentInput {
    DepartmentInput {
        code: code.into(),
        display_name: label.into(),
        function: function.into(),
        sort_order,
        retired: false,
    }
}

async fn live(db: &TestDb) -> Vec<String> {
    PgDepartments::new(db.pool.clone())
        .list()
        .await
        .expect("the registry answers")
        .into_iter()
        .map(|d| d.code)
        .collect()
}

async fn facts(db: &TestDb, kind: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT payload FROM event_outbox WHERE kind = $1 ORDER BY id")
        .bind(kind)
        .fetch_all(&db.pool)
        .await
        .expect("outbox read")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_concurrent_insert_has_its_own_outcome_and_records_no_fact() {
    let db = TestDb::new().await;
    let mut winner = db.pool.begin().await.expect("begin fixture transaction");
    let winner_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *winner)
        .await
        .expect("read fixture backend");
    sqlx::query("INSERT INTO departments (id, label, function, sort_order) VALUES ('raced', 'Winner', 'operations', 5)")
        .execute(&mut *winner)
        .await
        .expect("insert but leave the winner uncommitted");

    let registry = PgDepartments::new(db.pool.clone());
    let loser = tokio::spawn(async move {
        registry
            .publish(
                &[declared("raced", "Loser", "operations", 5)],
                PublishMode::Take,
                &stamp(),
            )
            .await
            .expect("the losing publish answers")
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1 FROM pg_stat_activity
                    WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))
                )",
            )
            .bind(winner_pid)
            .fetch_one(&db.pool)
            .await
            .expect("observe the INSERT blocked by the fixture transaction");
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the loser planned an insert before the winner committed");
    winner.commit().await.expect("commit the fixture winner");
    let out = tokio::time::timeout(Duration::from_secs(10), loser)
        .await
        .expect("the loser finishes after the winner commits")
        .expect("join the losing publisher");
    let wire = serde_json::to_value(&out).expect("serialize the wire outcome");
    assert_eq!(
        wire["insert_conflicts"],
        serde_json::json!(["raced"]),
        "{wire}"
    );
    assert_eq!((out.received, out.inserted, out.unchanged), (1, 0, 0));
    assert!(out.kept.is_empty() && out.updated.is_empty(), "{out:?}");
    let listed = PgDepartments::new(db.pool.clone())
        .list()
        .await
        .expect("list");
    let row = listed
        .iter()
        .find(|d| d.code == "raced")
        .expect("winner row");
    assert_eq!(row.display_name, "Winner");
    assert!(facts(&db, "department.declared").await.is_empty());
    assert!(facts(&db, "department.updated").await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declared_roster_lands_with_its_identity_and_its_facts() {
    let db = TestDb::new().await;
    let registry = PgDepartments::new(db.pool.clone());
    let seeded = live(&db).await;
    assert!(
        seeded.contains(&"warehouse".to_string()) && !seeded.contains(&"product".to_string()),
        "the migration's roster is the control: {seeded:?}"
    );

    let out = registry
        .publish(
            &[
                declared("product", "Product", "operations", 5),
                declared("it", "IT", "operations", 1),
                declared("sales", "Sales (renamed)", "revenue", 40),
            ],
            PublishMode::InsertIfAbsent,
            &stamp(),
        )
        .await
        .expect("publish");
    assert_eq!(out.received, 3);
    assert_eq!(out.inserted, 1, "{out:?}");
    assert_eq!(
        out.unchanged, 1,
        "it is as the migration seeded it: {out:?}"
    );
    assert_eq!(out.kept.len(), 1, "{out:?}");
    assert_eq!(out.kept[0].id, "sales");
    assert_eq!(out.kept[0].differs, ["display_name"]);
    assert!(live(&db).await.contains(&"product".to_string()));

    let identity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM subjects WHERE kind = 'department' AND id = 'product'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("subjects read");
    assert_eq!(identity, 1, "a Job may be about the new department");
    let declared_facts = facts(&db, "department.declared").await;
    assert_eq!(declared_facts.len(), 1, "one fact per INSERTED row");
    assert_eq!(declared_facts[0]["code"], "product");
    assert_eq!(declared_facts[0]["declared_by"], "automation:tenant-seed");
    let label: String = sqlx::query_scalar("SELECT label FROM departments WHERE id = 'sales'")
        .fetch_one(&db.pool)
        .await
        .expect("label read");
    assert_eq!(label, "Sales", "the default keeps the instance's row");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_take_renames_the_existing_subject() {
    let db = TestDb::new().await;
    let registry = PgDepartments::new(db.pool.clone());
    let subject = || async {
        sqlx::query_as::<_, (String, chrono::DateTime<chrono::Utc>)>(
            "SELECT label, created_at FROM subjects WHERE kind = 'department' AND id = 'sales'",
        )
        .fetch_one(&db.pool)
        .await
        .expect("subject read")
    };
    let (before, created_at) = subject().await;
    assert_eq!(before, "Sales");
    let proposed = declared("sales", "Sales and Partnerships", "revenue", 40);

    let out = registry
        .publish(
            std::slice::from_ref(&proposed),
            PublishMode::InsertIfAbsent,
            &stamp(),
        )
        .await
        .expect("default publish");
    assert_eq!(out.kept.len(), 1);
    assert_eq!(subject().await, (before, created_at));
    assert!(facts(&db, "subjects.subject.relabelled").await.is_empty());

    let out = registry
        .publish(std::slice::from_ref(&proposed), PublishMode::Take, &stamp())
        .await
        .expect("take");
    assert_eq!(out.updated[0].id, "sales");
    assert_eq!(subject().await, (proposed.display_name.clone(), created_at));
    let updates = facts(&db, "department.updated").await;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["display_name"], proposed.display_name);
    let labels = facts(&db, "subjects.subject.relabelled").await;
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0]["id"], "sales");
    assert_eq!(labels[0]["subject_kind"], "department");
    assert_eq!(labels[0]["from"], "Sales");
    assert_eq!(labels[0]["label"], proposed.display_name);
    assert_eq!(labels[0]["_actor"], updates[0]["_actor"]);

    let bus = RecordingEventBus::new() as Arc<dyn EventBus>;
    boss_events::outbox::drain_outbox_once(&db.pool, &bus, 100)
        .await
        .expect("relay drain");
    boss_subject_kinds::subjects::rebuild_subjects(&db.pool)
        .await
        .expect("subjects rebuild");
    assert_eq!(subject().await.0, proposed.display_name);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_take_retires_once_and_leaves_an_undeclared_code_alone() {
    let db = TestDb::new().await;
    let registry = PgDepartments::new(db.pool.clone());
    let mut warehouse = declared("warehouse", "Warehouse", "operations", 100);
    warehouse.retired = true;

    let out = registry
        .publish(
            std::slice::from_ref(&warehouse),
            PublishMode::Take,
            &stamp(),
        )
        .await
        .expect("take");
    assert_eq!(out.updated.len(), 1, "{out:?}");
    assert_eq!(out.updated[0].id, "warehouse");
    let codes = live(&db).await;
    assert!(!codes.contains(&"warehouse".to_string()), "{codes:?}");
    assert!(
        codes.contains(&"distribution".to_string()),
        "a row the declaration does not name is never touched: {codes:?}"
    );
    let first: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT retired_at FROM departments WHERE id = 'warehouse'")
            .fetch_one(&db.pool)
            .await
            .expect("stamped");

    let again = registry
        .publish(
            std::slice::from_ref(&warehouse),
            PublishMode::Take,
            &stamp(),
        )
        .await
        .expect("take again");
    assert_eq!((again.updated.len(), again.unchanged), (0, 1));
    let second: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT retired_at FROM departments WHERE id = 'warehouse'")
            .fetch_one(&db.pool)
            .await
            .expect("still stamped");
    assert_eq!(first, second, "when it was withdrawn is a fact");
    let updated = facts(&db, "department.updated").await;
    assert_eq!(updated.len(), 1, "a no-op take records nothing");
    assert!(facts(&db, "subjects.subject.relabelled").await.is_empty());
    assert_eq!(updated[0]["changes"][0]["field"], "retired");
    assert_eq!(updated[0]["updated_by"], "automation:tenant-seed");

    // Un-retiring clears the stamp: the row is live again.
    let revived = declared("warehouse", "Warehouse", "operations", 100);
    registry
        .publish(&[revived], PublishMode::Take, &stamp())
        .await
        .expect("revive");
    assert!(live(&db).await.contains(&"warehouse".to_string()));
}
