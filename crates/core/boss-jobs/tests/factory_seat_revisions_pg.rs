use std::num::NonZeroU64;

use boss_jobs::agents::{AgentsError, PgAgents};
use boss_jobs::factory_seats::{PgFactorySeatRevisions, RevisionReadError, SeatRevisionError};
use boss_testing::TestDb;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

const FIRST: &str = "00000000-0000-0000-0000-000000000001";
const SECOND: &str = "00000000-0000-0000-0000-000000000002";

fn revision(revision: u64, second_name: &str) -> Value {
    json!({
        "revision": revision,
        "default_seat": SECOND,
        "seats": [
            {"id": FIRST, "name": "fixture-a", "agent": "agent-seat-fixture-a", "cli": "codex", "pause_seconds": 60, "pull": "manual"},
            {"id": SECOND, "name": second_name, "agent": "agent-seat-fixture-b", "cli": "claude", "pause_seconds": 0, "pull": "next"}
        ]
    })
}

async fn register_agents(pool: &PgPool) {
    for id in ["agent-seat-fixture-a", "agent-seat-fixture-b"] {
        sqlx::query(
            "INSERT INTO agents (id, display_name, default_model) VALUES ($1, $1, 'opus-5')",
        )
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
}

// Only fixtures plant rows. A production publisher needs its own authority and fact.
async fn place_revision(pool: &PgPool, number: u64, document: Value) -> Result<(), sqlx::Error> {
    place_revision_as(pool, number, document, "fixture-publisher").await
}

async fn place_revision_as(
    pool: &PgPool,
    number: u64,
    document: Value,
    recorder: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO factory_seat_revisions (revision, document, recorded_by, recorded_at)
         VALUES ($1::text::numeric, $2, $3, now())",
    )
    .bind(number.to_string())
    .bind(document)
    .bind(recorder)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn read_pins_one_complete_revision_and_its_explicit_default() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    place_revision(&db.pool, 3, revision(3, "fixture-b"))
        .await
        .unwrap();
    place_revision(&db.pool, u64::MAX, revision(u64::MAX, "fixture-renamed"))
        .await
        .unwrap();

    let agents = PgAgents::new(db.pool.clone());
    let reader = PgFactorySeatRevisions::new(db.pool.clone());
    let old = reader
        .read(NonZeroU64::new(3).unwrap(), &agents)
        .await
        .unwrap()
        .expect("pinned revision");
    let new = reader
        .read(NonZeroU64::MAX, &agents)
        .await
        .unwrap()
        .expect("new revision");
    assert_eq!(old.revision(), 3);
    assert_eq!(new.revision(), u64::MAX);
    assert_eq!(old.default_seat().id, Uuid::parse_str(SECOND).unwrap());
    assert_eq!(old.default_seat().id, new.default_seat().id);
    assert_eq!(old.default_seat().name, "fixture-b");
    assert_eq!(new.default_seat().name, "fixture-renamed");
    assert!(
        reader
            .read(NonZeroU64::new(4).unwrap(), &agents)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_refuses_missing_defaults_and_noncanonical_executor_bindings() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    sqlx::query(
        "INSERT INTO actor_aliases (alias, actor_id)
         VALUES ('seat-fixture-a@example.test', 'agent-seat-fixture-a')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let mut missing_default = revision(3, "fixture-b");
    missing_default["default_seat"] = json!("00000000-0000-0000-0000-000000000003");
    place_revision(&db.pool, 3, missing_default).await.unwrap();
    let mut alias_binding = revision(4, "fixture-b");
    alias_binding["seats"][0]["agent"] = json!("seat-fixture-a@example.test");
    place_revision(&db.pool, 4, alias_binding).await.unwrap();

    let agents = PgAgents::new(db.pool.clone());
    let reader = PgFactorySeatRevisions::new(db.pool.clone());
    assert!(matches!(
        reader.read(NonZeroU64::new(3).unwrap(), &agents).await,
        Err(RevisionReadError::Invalid(
            SeatRevisionError::UnknownDefault
        ))
    ));
    assert!(matches!(
        reader.read(NonZeroU64::new(4).unwrap(), &agents).await,
        Err(RevisionReadError::Invalid(
            SeatRevisionError::InvalidAgent { .. }
        ))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_revision_cannot_be_replaced_or_rekeyed() {
    let db = TestDb::new().await;
    place_revision(&db.pool, 3, revision(3, "fixture-b"))
        .await
        .unwrap();
    assert!(
        place_revision(&db.pool, 3, revision(3, "fixture-renamed"))
            .await
            .is_err()
    );
    assert!(
        place_revision(&db.pool, 4, revision(3, "fixture-b"))
            .await
            .is_err()
    );
    assert!(
        sqlx::query(
            "UPDATE factory_seat_revisions SET recorded_by = 'fixture-other' WHERE revision = 3"
        )
        .execute(&db.pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM factory_seat_revisions WHERE revision = 3")
            .execute(&db.pool)
            .await
            .is_err()
    );
    let kept: String =
        sqlx::query_scalar("SELECT recorded_by FROM factory_seat_revisions WHERE revision = 3")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(kept, "fixture-publisher");
}

#[tokio::test(flavor = "multi_thread")]
async fn truncating_the_revision_table_is_refused() {
    let db = TestDb::new().await;
    place_revision(&db.pool, 3, revision(3, "fixture-b"))
        .await
        .unwrap();

    let error = sqlx::query("TRUNCATE TABLE factory_seat_revisions")
        .execute(&db.pool)
        .await
        .expect_err("an immutable revision table refuses TRUNCATE");
    assert_eq!(
        error.as_database_error().unwrap().message(),
        "factory seat revisions are immutable"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM factory_seat_revisions")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn document_size_is_bounded_in_bytes() {
    let db = TestDb::new().await;
    let mut document = revision(3, "fixture-b");
    document["padding"] = json!("");
    let empty_size: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
        .bind(&document)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let padding_size = 65_536 - usize::try_from(empty_size).unwrap();
    let padding = format!(
        "{}{}",
        "é".repeat(padding_size / 2),
        "x".repeat(padding_size % 2)
    );
    document["padding"] = json!(&padding);
    place_revision(&db.pool, 3, document.clone()).await.unwrap();
    let stored_size: i32 = sqlx::query_scalar(
        "SELECT octet_length(document::text) FROM factory_seat_revisions WHERE revision = 3",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(stored_size, 65_536);

    document["revision"] = json!(4);
    document["padding"] = json!(format!("{padding}x"));
    let error = place_revision(&db.pool, 4, document)
        .await
        .expect_err("a revision document one byte over the limit is refused");
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn recorder_size_is_bounded_in_bytes() {
    let db = TestDb::new().await;
    place_revision_as(&db.pool, 3, revision(3, "fixture-b"), &"é".repeat(128))
        .await
        .unwrap();
    for recorder in [String::new(), format!("{}x", "é".repeat(128))] {
        let error = place_revision_as(&db.pool, 4, revision(4, "fixture-b"), &recorder)
            .await
            .expect_err("the recorder must occupy between 1 and 256 bytes");
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unavailable_storage_and_registry_are_read_errors() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    place_revision(&db.pool, 3, revision(3, "fixture-b"))
        .await
        .unwrap();
    let number = NonZeroU64::new(3).unwrap();
    let agents = PgAgents::new(db.pool.clone());
    let reader = PgFactorySeatRevisions::new(db.pool.clone());
    assert!(reader.read(number, &agents).await.unwrap().is_some());

    let unavailable = PgPoolOptions::new().connect_lazy_with((*db.pool.connect_options()).clone());
    unavailable.close().await;
    let unavailable_registry = PgAgents::new(unavailable.clone());
    assert!(matches!(
        reader.read(number, &unavailable_registry).await,
        Err(RevisionReadError::Registry(AgentsError::Storage(_)))
    ));
    let unavailable_reader = PgFactorySeatRevisions::new(unavailable);
    assert!(matches!(
        unavailable_reader.read(number, &agents).await,
        Err(RevisionReadError::Storage(sqlx::Error::PoolClosed))
    ));
}
