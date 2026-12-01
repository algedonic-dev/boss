//! The operating-rule registry migration enforces the version envelope from
//! design e41d96c6 (D1). The existing fixture executable loads the real
//! schema into scratch databases, including on scoped gates.

use boss_testing::TestDb;
use serde_json::{Value, json};

async fn insert_version(
    db: &TestDb,
    version: i32,
    status: &str,
    value: Value,
    why: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO operating_rules (name, version, status, reader, kind, owner_station, value, why)
         VALUES ('review-parallelism', $1, $2, 'dispatcher', 'review-parallelism', 'algedonic', $3, $4)",
    )
    .bind(version)
    .bind(status)
    .bind(value)
    .bind(why)
    .execute(&db.pool)
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn one_active_version_coexists_with_draft_and_retired_history() {
    let db = TestDb::new().await;
    insert_version(
        &db,
        1,
        "retired",
        json!({"parallelism": 1}),
        "Initial bound",
    )
    .await
    .expect("insert retired v1");
    insert_version(
        &db,
        2,
        "active",
        json!({"parallelism": 2}),
        "Second review slot",
    )
    .await
    .expect("insert active v2");
    insert_version(
        &db,
        3,
        "draft",
        json!({"parallelism": 3}),
        "Proposed third slot",
    )
    .await
    .expect("insert draft v3");

    let duplicate_key = insert_version(&db, 3, "retired", json!({}), "Duplicate version")
        .await
        .expect_err("refuse a second row under the same name and version");
    let second_active = insert_version(&db, 4, "active", json!({}), "Second active version")
        .await
        .expect_err("refuse two simultaneously active versions");
    for error in [duplicate_key, second_active] {
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23505")
        );
    }

    let versions: Vec<(i32, String, Value)> = sqlx::query_as(
        "SELECT version, status, value FROM operating_rules
         WHERE name = 'review-parallelism' ORDER BY version",
    )
    .fetch_all(&db.pool)
    .await
    .expect("read full lineage");
    assert_eq!(
        versions,
        vec![
            (1, "retired".into(), json!({"parallelism": 1})),
            (2, "active".into(), json!({"parallelism": 2})),
            (3, "draft".into(), json!({"parallelism": 3})),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_version_envelopes_are_refused() {
    let db = TestDb::new().await;
    for (version, status, value, why) in [
        (0, "draft", json!({}), "Version zero"),
        (1, "paused", json!({}), "Unknown state"),
        (1, "draft", json!([]), "Value must be a table"),
        (1, "draft", json!({}), "\t \n"),
    ] {
        let error = insert_version(&db, version, status, value, why)
            .await
            .expect_err("refuse a malformed rule envelope");
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    }
}
