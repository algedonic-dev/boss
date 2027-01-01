use std::num::NonZeroU64;

use boss_core::actor::ActorId;
use boss_core::partition::Partition;
use boss_core::publisher::EventStamp;
use boss_jobs::agents::{AgentsError, PgAgents};
use boss_jobs::events::FACTORY_SEAT_DRAFT_SAVED;
use boss_jobs::factory_seats::{
    PgFactorySeatRevisions, RevisionReadError, SeatDraftError, SeatRevisionError,
};
use boss_jobs::{JobsRepository, PgJobs};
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

#[tokio::test(flavor = "multi_thread")]
async fn exact_draft_read_hashes_the_saved_document() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let mut input = revision(1, "fixture-b");
    input["seats"][0]["cli"] = json!({"codex": null});
    input["seats"][0]["pull"] = json!({"manual": null});
    let draft = store
        .save_draft(&input.to_string(), &stamp())
        .await
        .unwrap();

    assert_eq!(draft.document, revision(1, "fixture-b"));
    let saved = store
        .read_draft(NonZeroU64::MIN, &draft.digest)
        .await
        .unwrap();
    assert_eq!(saved, draft);
    assert_eq!(
        store
            .save_draft(&draft.document.to_string(), &stamp())
            .await
            .unwrap(),
        draft
    );
    assert!(matches!(
        store.read_draft(NonZeroU64::MIN, &"0".repeat(64)).await,
        Err(SeatDraftError::NotFound)
    ));
    assert!(matches!(
        store
            .read_draft(NonZeroU64::new(2).unwrap(), &draft.digest)
            .await,
        Err(SeatDraftError::NotFound)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn publication_holds_the_first_revision_and_changed_bindings() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let first = revision(1, "fixture-b");
    for field in [
        "launch_namespace",
        "authorized_controllers",
        "credential_boundary",
    ] {
        let mut outside_schema = first.clone();
        outside_schema["seats"][0][field] = json!("protected-fixture");
        assert!(matches!(
            store
                .save_draft(&outside_schema.to_string(), &stamp())
                .await,
            Err(SeatDraftError::Invalid(_))
        ));
    }
    assert!(draft_facts(&db.pool).await.is_empty());
    let draft = store
        .save_draft(&first.to_string(), &stamp())
        .await
        .unwrap();

    let denied = store
        .publish_draft(NonZeroU64::MIN, &draft.digest, None, &stamp())
        .await
        .unwrap_err();
    assert!(matches!(denied, SeatDraftError::ApprovalRequired { .. }));
    assert!(
        denied
            .to_string()
            .contains("platform owner's separate recorded approval")
    );
    assert!(
        store
            .read(NonZeroU64::MIN, &PgAgents::new(db.pool.clone()))
            .await
            .unwrap()
            .is_none()
    );

    place_revision(&db.pool, 1, first).await.unwrap();
    let mut rebound = revision(2, "fixture-b");
    rebound["seats"][0]["agent"] = json!("agent-seat-fixture-b");
    rebound["seats"][1]["agent"] = json!("agent-seat-fixture-a");
    let draft = store
        .save_draft(&rebound.to_string(), &stamp())
        .await
        .unwrap();
    let denied = store
        .publish_draft(NonZeroU64::new(2).unwrap(), &draft.digest, None, &stamp())
        .await
        .unwrap_err();
    assert!(matches!(denied, SeatDraftError::ApprovalRequired { .. }));
    assert!(denied.to_string().contains("executor binding"));
    assert_eq!(published_facts(&db.pool).await.len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_publish_checks_digest_and_version_then_records_one_revision_and_fact() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    place_revision(&db.pool, 1, revision(1, "fixture-b"))
        .await
        .unwrap();
    let skipped = store
        .save_draft(&revision(3, "fixture-b").to_string(), &stamp())
        .await
        .unwrap();
    let n3 = NonZeroU64::new(3).unwrap();
    assert!(matches!(
        store
            .publish_draft(n3, &skipped.digest, None, &stamp())
            .await,
        Err(SeatDraftError::OutOfSequence { newest: 1, .. })
    ));
    let mut updated = revision(2, "fixture-renamed");
    updated["seats"].as_array_mut().unwrap().reverse();
    let draft = store
        .save_draft(&updated.to_string(), &stamp())
        .await
        .unwrap();
    let n2 = NonZeroU64::new(2).unwrap();
    assert!(matches!(
        store
            .publish_draft(n2, &skipped.digest, None, &stamp())
            .await,
        Err(SeatDraftError::NotFound)
    ));
    assert_eq!(published_facts(&db.pool).await.len(), 0);

    let stamp = stamp();
    let (a, b) = tokio::join!(
        store.publish_draft(n2, &draft.digest, None, &stamp),
        store.publish_draft(n2, &draft.digest, None, &stamp)
    );
    let (winner, loser) = if a.is_ok() { (a, b) } else { (b, a) };
    assert_eq!(winner.unwrap(), draft);
    assert!(matches!(
        loser,
        Err(SeatDraftError::OutOfSequence { newest: 2, .. })
    ));
    let recorded: Value =
        sqlx::query_scalar("SELECT document FROM factory_seat_revisions WHERE revision = 2")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(recorded, updated);
    let facts = published_facts(&db.pool).await;
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["draft_event_id"], json!(draft.event_id));
    assert_eq!(facts[0]["digest"], json!(draft.digest));
    assert_eq!(facts[0]["document"], recorded);
    assert_eq!(facts[0]["_actor"], json!(author()));
}

/// THE READ EVERY SEAT CONSUMER SHARES (design 1bd241ef; backlog 37e71bb1).
/// The newest published revision is the active one, an older one is read by
/// its number, and each carries the digest its draft was approved under. A
/// draft is never answered here, and nothing published is said as that.
#[tokio::test(flavor = "multi_thread")]
async fn a_published_revision_is_read_newest_or_by_number() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let jobs = PgJobs::new(db.pool.clone());
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let draft = store
        .save_draft(&revision(1, "fixture-b").to_string(), &stamp())
        .await
        .unwrap();
    for number in [None, Some(NonZeroU64::MIN)] {
        let absent = jobs.read_published_factory_seats(number).await.unwrap_err();
        assert!(
            absent.to_string().contains("published"),
            "a draft is not a published revision: {absent}"
        );
        assert!(matches!(absent, SeatDraftError::Unpublished), "{absent:?}");
    }

    place_revision(&db.pool, 1, draft.document.clone())
        .await
        .unwrap();
    let second = store
        .save_draft(&revision(2, "fixture-renamed").to_string(), &stamp())
        .await
        .unwrap();
    let n2 = NonZeroU64::new(2).unwrap();
    store
        .publish_draft(n2, &second.digest, None, &stamp())
        .await
        .unwrap();
    assert_eq!(
        jobs.read_published_factory_seats(None).await.unwrap(),
        second
    );
    assert_eq!(
        jobs.read_published_factory_seats(Some(n2)).await.unwrap(),
        second
    );
    assert_eq!(
        jobs.read_published_factory_seats(Some(NonZeroU64::MIN))
            .await
            .unwrap(),
        draft
    );
    assert!(matches!(
        jobs.read_published_factory_seats(NonZeroU64::new(3)).await,
        Err(SeatDraftError::Unpublished)
    ));
}

/// A newest revision that no longer validates refuses the read, naming why;
/// it never answers with the revision before it.
#[tokio::test(flavor = "multi_thread")]
async fn an_invalid_newest_revision_never_falls_back_to_an_older_one() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let jobs = PgJobs::new(db.pool.clone());
    for (number, agent) in [(1, "agent-seat-fixture-a"), (2, "agent-seat-unregistered")] {
        let mut document = revision(number, "fixture-b");
        document["seats"][0]["agent"] = json!(agent);
        place_revision(&db.pool, number, document).await.unwrap();
    }
    let refused = jobs.read_published_factory_seats(None).await.unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("stored factory seat revision is invalid"),
        "{refused}"
    );
    assert_eq!(
        jobs.read_published_factory_seats(Some(NonZeroU64::MIN))
            .await
            .unwrap()
            .revision,
        1
    );
}

async fn published_facts(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE kind = 'jobs.factory_seat.published'",
    )
    .fetch_all(pool)
    .await
    .unwrap()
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
    // The table's CHECK compares numbers, so it would hold 4.0 as revision 4
    // and no reader could then read the row (backlog 5bd89f11).
    let fraction = revision(4, "fixture-b")
        .to_string()
        .replace("\"revision\":4", "\"revision\":4.0");
    assert!(fraction.contains("\"revision\":4.0"));
    assert!(matches!(
        store.stage_draft(&fraction, &stamp()).await,
        Err(SeatDraftError::Invalid(SeatRevisionError::InvalidDocument(
            _
        )))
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

const APPROVE_TITLE: &str = "Approve the plan: publish-factory-seats on forge";

fn request(verb: &str, args: Value) -> Value {
    json!({
        "plan": "publish a factory seat revision\n",
        "verb": verb,
        "host": "forge",
        "args": args,
        "rendered_plan_sha256": "0".repeat(64),
        "decision": "approved",
    })
}

/// An approval packet whose completed `approve` step holds `metadata`,
/// stamped by `by` with `assurance` over the shape of `signed`.
async fn approval_packet(
    pool: &PgPool,
    kind: &str,
    metadata: &Value,
    signed: &Value,
    by: &str,
    assurance: &str,
) -> Uuid {
    let job = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO jobs (id, kind, subject_kind, subject_id, title, owner_id, status, priority, opened_on)
         VALUES ($1, $2, 'custom', 'factory-seats', 'Publish factory seats', 'emp-david', 'open', 'standard', CURRENT_DATE)",
    )
    .bind(job)
    .bind(kind)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO steps (id, job_id, kind, title, status, spec_slug, assurance_required,
                            sign_offs_required, sign_offs, metadata)
         VALUES ($1, $2, 'sign-off', $3, 'completed', 'approve', 'presence',
                 '[\"platform-admin\"]'::jsonb, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(job)
    .bind(APPROVE_TITLE)
    .bind(json!([{
        "authority_id": by,
        "role": "platform-admin",
        "stamped_at": "2026-12-25T12:00:00Z",
        "shape_hash": boss_core::job::step_shape_hash(APPROVE_TITLE, signed),
        "assurance": assurance,
        "presence_nonce": "nonce-1",
    }]))
    .bind(metadata)
    .execute(pool)
    .await
    .unwrap();
    job
}

async fn owner_approval(pool: &PgPool, revision: &str, digest: &str) -> Uuid {
    let plan = request("publish-factory-seats", json!([revision, digest]));
    approval_packet(pool, "ops-request", &plan, &plan, "emp-david", "presence").await
}

async fn recorded_revisions(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM factory_seat_revisions")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// 1bd241ef Q1: the owner's passkey approval of this exact draft publishes
/// the first revision and a changed executor binding, and the fact names it.
#[tokio::test(flavor = "multi_thread")]
async fn the_owners_approval_publishes_the_first_revision_and_a_changed_binding() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let mut rebound = revision(2, "fixture-b");
    rebound["seats"][0]["agent"] = json!("agent-seat-fixture-b");
    rebound["seats"][1]["agent"] = json!("agent-seat-fixture-a");
    for (number, document) in [(1, revision(1, "fixture-b")), (2, rebound)] {
        let draft = store
            .save_draft(&document.to_string(), &stamp())
            .await
            .unwrap();
        let number = NonZeroU64::new(number).unwrap();
        let approval = owner_approval(&db.pool, &number.to_string(), &draft.digest).await;
        let published = store
            .publish_draft(number, &draft.digest, Some(approval), &stamp())
            .await
            .unwrap();
        assert_eq!(published, draft);
        let facts = published_facts(&db.pool).await;
        let fact = facts
            .iter()
            .find(|fact| fact["digest"] == json!(draft.digest))
            .unwrap();
        assert_eq!(
            fact["approval"],
            json!({"packet": approval, "approved_by": ["emp-david"]})
        );
        assert_eq!(fact["_actor"], json!(author()));
        // The same approval cannot publish a second time.
        assert!(matches!(
            store
                .publish_draft(number, &draft.digest, Some(approval), &stamp())
                .await,
            Err(SeatDraftError::OutOfSequence { .. })
        ));
    }
    assert_eq!(recorded_revisions(&db.pool).await, 2);
    assert_eq!(published_facts(&db.pool).await.len(), 2);
}

/// Every packet that is not the owner's passkey over this revision and
/// digest publishes nothing, and the refusal says which check failed.
#[tokio::test(flavor = "multi_thread")]
async fn no_other_packet_approves_a_factory_seat_publication() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let draft = store
        .save_draft(&revision(1, "fixture-b").to_string(), &stamp())
        .await
        .unwrap();
    let verb = "publish-factory-seats";
    let good = request(verb, json!(["1", draft.digest]));
    let mut rejected = good.clone();
    rejected["decision"] = json!("rejected");
    let other_verb = request("release-held-parent-routing", json!(["1", draft.digest]));
    let other_revision = request(verb, json!(["2", draft.digest]));
    let other_digest = request(verb, json!(["1", "0".repeat(64)]));
    let numeric = request(verb, json!([1, draft.digest]));
    let extra = request(verb, json!(["1", draft.digest, "more"]));
    let (ops, owner, passkey) = ("ops-request", "emp-david", "presence");
    for (kind, metadata, signed, by, assurance, want) in [
        (
            "backlog-item",
            &good,
            &good,
            owner,
            passkey,
            "not a ops-request",
        ),
        (ops, &rejected, &rejected, owner, passkey, "rejected"),
        (
            ops,
            &other_verb,
            &other_verb,
            owner,
            passkey,
            "requests verb",
        ),
        (
            ops,
            &other_revision,
            &other_revision,
            owner,
            passkey,
            "args",
        ),
        (ops, &other_digest, &other_digest, owner, passkey, "args"),
        (ops, &numeric, &numeric, owner, passkey, "args"),
        (ops, &extra, &extra, owner, passkey, "args"),
        // The request was edited onto this draft after another was signed.
        (
            ops,
            &good,
            &other_digest,
            owner,
            passkey,
            "not what was signed",
        ),
        (ops, &good, &good, owner, "session", "no passkey signed it"),
        (
            ops,
            &good,
            &good,
            "agent-claude",
            passkey,
            "not among the approvers",
        ),
    ] {
        let packet = approval_packet(&db.pool, kind, metadata, signed, by, assurance).await;
        let refused = store
            .publish_draft(NonZeroU64::MIN, &draft.digest, Some(packet), &stamp())
            .await
            .unwrap_err();
        assert!(
            matches!(&refused, SeatDraftError::NotApproved { packet: named, .. } if *named == packet),
            "{want}: {refused}"
        );
        assert!(refused.to_string().contains(want), "{want}: {refused}");
    }
    let absent = store
        .publish_draft(
            NonZeroU64::MIN,
            &draft.digest,
            Some(Uuid::new_v4()),
            &stamp(),
        )
        .await
        .unwrap_err();
    assert!(absent.to_string().contains("not on the record"), "{absent}");
    assert_eq!(recorded_revisions(&db.pool).await, 0);
    assert!(published_facts(&db.pool).await.is_empty());
}

/// A named approval is judged even where none is required, so the fact
/// never credits a packet that approved something else.
#[tokio::test(flavor = "multi_thread")]
async fn a_named_approval_is_judged_even_when_none_is_required() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    place_revision(&db.pool, 1, revision(1, "fixture-b"))
        .await
        .unwrap();
    let draft = store
        .save_draft(&revision(2, "fixture-renamed").to_string(), &stamp())
        .await
        .unwrap();
    let n2 = NonZeroU64::new(2).unwrap();
    let wrong = owner_approval(&db.pool, "1", &draft.digest).await;
    assert!(matches!(
        store
            .publish_draft(n2, &draft.digest, Some(wrong), &stamp())
            .await,
        Err(SeatDraftError::NotApproved { .. })
    ));
    store
        .publish_draft(n2, &draft.digest, None, &stamp())
        .await
        .unwrap();
    assert!(published_facts(&db.pool).await[0].get("approval").is_none());
}

/// The owner approves a document, not the registry it is read against: an
/// approved draft whose executor is no longer registered publishes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_draft_is_still_validated_against_the_registered_executors() {
    let db = TestDb::new().await;
    register_agents(&db.pool).await;
    let store = PgFactorySeatRevisions::new(db.pool.clone());
    let draft = store
        .save_draft(&revision(1, "fixture-b").to_string(), &stamp())
        .await
        .unwrap();
    let approval = owner_approval(&db.pool, "1", &draft.digest).await;
    sqlx::query("UPDATE agents SET id = 'agent-seat-fixture-c' WHERE id = 'agent-seat-fixture-b'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(matches!(
        store
            .publish_draft(NonZeroU64::MIN, &draft.digest, Some(approval), &stamp())
            .await,
        Err(SeatDraftError::Invalid(_))
    ));
    assert_eq!(recorded_revisions(&db.pool).await, 0);
}

/// A cancellation in flight is waited for. Committed, it withdraws the
/// approval and nothing is published; rolled back, the publication lands.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancellation_that_commits_first_withdraws_the_approval() {
    for commit in [true, false] {
        let db = TestDb::new().await;
        register_agents(&db.pool).await;
        let store = PgFactorySeatRevisions::new(db.pool.clone());
        let draft = store
            .save_draft(&revision(1, "fixture-b").to_string(), &stamp())
            .await
            .unwrap();
        let approval = owner_approval(&db.pool, "1", &draft.digest).await;
        let mut cancellation = db.pool.begin().await.unwrap();
        sqlx::query("UPDATE jobs SET status = 'cancelled' WHERE id = $1")
            .bind(approval)
            .execute(&mut *cancellation)
            .await
            .unwrap();
        let digest = draft.digest.clone();
        let publish = tokio::spawn(async move {
            store
                .publish_draft(NonZeroU64::MIN, &digest, Some(approval), &stamp())
                .await
        });
        until_a_lock_waits(&db.pool, &publish).await;
        if commit {
            cancellation.commit().await.unwrap();
            let refused = publish.await.unwrap().unwrap_err();
            assert!(
                matches!(refused, SeatDraftError::NotApproved { .. }),
                "{refused}"
            );
            assert_eq!(recorded_revisions(&db.pool).await, 0);
            assert!(published_facts(&db.pool).await.is_empty());
        } else {
            cancellation.rollback().await.unwrap();
            assert_eq!(publish.await.unwrap().unwrap(), draft);
            assert_eq!(recorded_revisions(&db.pool).await, 1);
        }
    }
}

/// Read from the server that a session waits on a lock, never from a sleep.
async fn until_a_lock_waits<T>(pool: &PgPool, writer: &tokio::task::JoinHandle<T>) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        assert!(!writer.is_finished(), "the publication did not wait");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no session waited on the pending cancellation");
}
