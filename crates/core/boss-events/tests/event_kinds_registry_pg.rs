//! The event-kind drift guard (registry 108, af1586e1 — Q3: warn +
//! a guard that NAMES the offender).
//!
//! Contracts: an exact row matches; a family pattern (`x.y.*`)
//! matches every suffix; an emitted kind nothing declares is
//! returned by name; the seeded registry covers a representative
//! sample of the live vocabulary.

use boss_core::session_claims::ELEVATION_SECONDS;
use boss_events::integrity::unregistered_kinds;
use boss_testing::TestDb;

async fn emit(pool: &sqlx::PgPool, kind: &str) {
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) \
         VALUES (gen_random_uuid(), NOW(), 'test', $1, '{}')",
    )
    .bind(kind)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_rows_families_and_strangers() {
    let db = TestDb::new().await;
    // The 108 seed is applied by TestDb. Emit: a seeded static kind,
    // two family members, and a stranger.
    emit(&db.pool, "jobs.job.created").await;
    emit(&db.pool, "step.done.brand-new-step-type").await;
    emit(&db.pool, "step.ready.task").await;
    emit(&db.pool, "totally.unknown.kind").await;

    let missing = unregistered_kinds(&db.pool).await.unwrap();
    assert_eq!(
        missing,
        vec!["totally.unknown.kind".to_string()],
        "exact + family matches pass; only the stranger is named"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_seed_is_not_empty_and_carries_the_families() {
    let db = TestDb::new().await;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM event_kinds")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(n >= 50, "the harvest seeded the live vocabulary, got {n}");
    let fams: i64 =
        sqlx::query_scalar("SELECT count(*) FROM event_kinds WHERE suffix_domain = 'step_types'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        fams, 3,
        "the three step families declare their suffix domain"
    );
}

/// The catalog names the bound the gateway writes into `expires_at`
/// (backlog eaaea606). Until car 884576a4 that field was the session's
/// own expiry and the row said so; the car made it the operator tier's
/// end and the row kept the old meaning. The words are tied to the
/// constant: an hour that changes fails here until a new migration says
/// the new one.
#[tokio::test(flavor = "multi_thread")]
async fn the_elevation_row_names_the_one_hour_bound() {
    let db = TestDb::new().await;
    let description: String = sqlx::query_scalar(
        "SELECT description FROM event_kinds WHERE kind_pattern = 'auth.session.elevated'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(ELEVATION_SECONDS, 3600, "the row spells this as one hour");
    let says = |what: &str| {
        assert!(
            description.contains(what),
            "the row does not say {what:?}: {description}"
        );
    };
    says("expires_at");
    says("the operator tier ends");
    says("one hour after the assertion");
    says("the session's own expiry if that is sooner");
    assert!(
        !description.contains("ends with the session"),
        "the row still gives the tier the session's life: {description}"
    );
}
