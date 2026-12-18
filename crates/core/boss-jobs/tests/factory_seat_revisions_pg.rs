use std::num::NonZeroU64;

use boss_core::actor::ActorId;
use boss_core::partition::Partition;
use boss_core::publisher::EventStamp;
use boss_jobs::agents::{AgentsError, PgAgents};
use boss_jobs::events::FACTORY_SEAT_DRAFT_SAVED;
use boss_jobs::factory_seats::{
    PgFactorySeatRevisions, RevisionReadError, SeatDraftError, SeatRevisionError,
};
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
            {"id": FIRST, "name": "fixture-a", "agent": "agent-seat-fixture-a", "cli": "codex", "pause_seconds": 60, "pull": "manual", "interactive_twin": "fixture-a-tui"},
            {"id": SECOND, "name": second_name, "agent": "agent-seat-fixture-b", "cli": "claude", "pause_seconds": 0, "pull": "next", "interactive_twin": null}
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

fn author() -> ActorId {
    ActorId::Human("fixture-author".into())
}

fn stamp() -> EventStamp {
    EventStamp::new("jobs", author())
}

async fn draft_facts(pool: &PgPool) -> Vec<(Uuid, Value)> {
    sqlx::query_as("SELECT event_id, payload FROM event_outbox WHERE kind = $1 ORDER BY id")
        .bind(FACTORY_SEAT_DRAFT_SAVED)
        .fetch_all(pool)
        .await
        .unwrap()
}

// 37e71bb1: a draft is the recorded fact and nothing else, so no reader of
// the revision table can select one.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_one_audit_fact_and_never_a_readable_revision() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let document = revision(u64::MAX, "fixture-b");
    let id = store
        .stage_draft(&document.to_string(), &stamp())
        .await
        .unwrap();

    let facts = draft_facts(&db.pool).await;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].0, id);
    assert_eq!(facts[0].1["document"], document);
    assert_eq!(
        facts[0].1["_actor"],
        serde_json::to_value(author()).unwrap()
    );
    let declared: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_kinds WHERE kind_pattern = $1")
            .bind(FACTORY_SEAT_DRAFT_SAVED)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(declared, 1);
    let agents = PgAgents::new(db.pool.clone());
    assert!(
        store
            .read(NonZeroU64::MAX, &agents)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drafts_number_keeps_its_first_document() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let document = revision(3, "fixture-b").to_string();
    let id = store.stage_draft(&document, &stamp()).await.unwrap();
    assert_eq!(store.stage_draft(&document, &stamp()).await.unwrap(), id);
    assert!(matches!(
        store
            .stage_draft(&revision(3, "fixture-renamed").to_string(), &stamp())
            .await,
        Err(SeatDraftError::Conflict { revision: 3 })
    ));
    let next = store
        .stage_draft(&revision(4, "fixture-renamed").to_string(), &stamp())
        .await
        .unwrap();
    assert_ne!(next, id);
    assert_eq!(draft_facts(&db.pool).await.len(), 2);

    // The relay's audit copy becomes the only record after retention.
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload)
         SELECT event_id, timestamp, source, kind, payload
         FROM event_outbox WHERE event_id = $1",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM event_outbox WHERE event_id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(store.stage_draft(&document, &stamp()).await.unwrap(), id);
    assert_eq!(draft_facts(&db.pool).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_draft_records_nothing() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    place_revision(&db.pool, 3, revision(3, "fixture-b"))
        .await
        .unwrap();
    let store = PgFactorySeatRevisions::new(db.pool.clone());

    let mut unregistered = revision(4, "fixture-b");
    unregistered["seats"][0]["agent"] = json!("agent-seat-fixture-missing");
    assert!(matches!(
        store.stage_draft(&unregistered.to_string(), &stamp()).await,
        Err(SeatDraftError::Invalid(
            SeatRevisionError::InvalidAgent { .. }
        ))
    ));
    assert!(matches!(
        store
            .stage_draft(&revision(3, "fixture-renamed").to_string(), &stamp())
            .await,
        Err(SeatDraftError::AlreadyRecorded { revision: 3 })
    ));
    for refused in [
        EventStamp::new("people", author()),
        stamp().with_partition(Partition::Simulated),
        stamp().with_partition(Partition::Shadow),
    ] {
        assert!(matches!(
            store
                .stage_draft(&revision(4, "fixture-b").to_string(), &refused)
                .await,
            Err(SeatDraftError::Stamp)
        ));
    }
    assert!(draft_facts(&db.pool).await.is_empty());
}

// The draft's size bound and the table's CHECK are one rule written twice:
// a draft the table could not hold would be refused only at publication.
#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_held_to_the_revision_tables_size_bound() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let empty_size: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
        .bind(revision(3, ""))
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let fill = 65_536 - usize::try_from(empty_size).unwrap();

    let over = revision(3, &"x".repeat(fill + 1));
    assert!(matches!(
        store.stage_draft(&over.to_string(), &stamp()).await,
        Err(SeatDraftError::TooLarge)
    ));
    assert!(draft_facts(&db.pool).await.is_empty());
    assert!(place_revision(&db.pool, 3, over).await.is_err());

    let full = revision(3, &"x".repeat(fill));
    store
        .stage_draft(&full.to_string(), &stamp())
        .await
        .unwrap();
    place_revision(&db.pool, 3, full).await.unwrap();
}

// Two authors can stage one number at once. The loser waits on the
// outbox's unique event id, then answers from what the winner recorded.
#[tokio::test(flavor = "multi_thread")]
async fn a_concurrent_draft_answers_from_the_fact_that_won() {
    // A draft's id follows from its number, so one staged in another database
    // gives the fact the winner is about to commit here.
    let elsewhere = TestDb::new().await;
    register_agents(&elsewhere.pool).await;
    PgFactorySeatRevisions::new(elsewhere.pool.clone())
        .stage_draft(&revision(3, "fixture-b").to_string(), &stamp())
        .await
        .unwrap();
    let (id, payload) = draft_facts(&elsewhere.pool).await.remove(0);

    for second_name in ["fixture-b", "fixture-renamed"] {
        let db = TestDb::new().await;
        register_agents(&db.pool).await;
        let mut winner = db.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO event_outbox (event_id, timestamp, source, kind, payload)
             VALUES ($1, now(), 'jobs', $2, $3)",
        )
        .bind(id)
        .bind(FACTORY_SEAT_DRAFT_SAVED)
        .bind(&payload)
        .execute(&mut *winner)
        .await
        .unwrap();
        let pool = db.pool.clone();
        let document = revision(3, second_name).to_string();
        let loser = tokio::spawn(async move {
            PgFactorySeatRevisions::new(pool)
                .stage_draft(&document, &stamp())
                .await
        });
        let mut waiting = false;
        for _ in 0..200 {
            waiting = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock')",
            )
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waiting, "the second draft must reach the winner's event id");
        winner.commit().await.unwrap();
        let answer = loser.await.unwrap();
        if second_name == "fixture-b" {
            assert_eq!(answer.unwrap(), id);
        } else {
            assert!(matches!(
                answer,
                Err(SeatDraftError::Conflict { revision: 3 })
            ));
        }
        assert_eq!(draft_facts(&db.pool).await.len(), 1);
    }
}
