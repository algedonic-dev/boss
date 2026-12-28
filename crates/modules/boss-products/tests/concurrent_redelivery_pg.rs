//! Two deliveries of ONE produce or consume, at the same instant
//! (backlog 35bc4209) — boss-inventory's `concurrent_redelivery_pg.rs`
//! for finished goods, where the same fault stayed after 33af9e59.
//!
//! The redelivery guard is a READ of the proof fact the move writes. It
//! ran BEFORE the row lock, so two deliveries of one `source_id` both
//! read "no fact yet", queued on the row, and both applied; the fact
//! insert is `ON CONFLICT DO NOTHING`, so it refused the second fact and
//! never the second move. Of 100 kegs, one consume of 10 left 80.
//!
//! The race is forced, not hoped for: a third connection holds what both
//! deliveries need, and lets go only once Postgres reports both waiting.
//! It holds the stock row; or, where there is none yet, an uncommitted
//! insert of it; or, where the deliveries name two locations and so two
//! rows, an uncommitted insert of the fact itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use boss_products::port::{InventoryDeltaResult, ProductsError, ProductsRepository};
use boss_products::postgres::PgProducts;
use boss_products::types::Product;
use boss_testing::TestDb;
use chrono::Utc;
use sqlx::Connection;

const SKU: &str = "FP-RACE-1-2-BBL";
const COLD: &str = "loc-cold-room";
const TAP: &str = "loc-taproom";

const PRODUCED: (&str, &str) = ("finance.inventory.transferred", "products_produce");
const CONSUMED: (&str, &str) = ("finance.cogs.recognized", "products_consume");

fn stamp() -> boss_core::publisher::EventStamp {
    boss_core::publisher::EventStamp::new(
        "products-test",
        boss_core::actor::ActorId::Automation("test".into()),
    )
    .with_timestamp(Utc::now())
}

/// A store with the product registered and no stock.
async fn store(db: &TestDb) -> Arc<PgProducts> {
    let repo = Arc::new(PgProducts::new(db.pool.clone()));
    let product = Product {
        sku: SKU.into(),
        name: "Race Keg".into(),
        product_kind: "beer".into(),
        package_unit: "1/2-bbl-keg".into(),
        description: None,
        metadata: serde_json::json!({}),
        active: true,
    };
    repo.upsert_product(&product, &stamp()).await.unwrap();
    repo
}

/// 100 kegs worth 50,000 cents at `location`.
async fn stock(repo: &PgProducts, location: &str) {
    let source = format!("produce:opening:{location}");
    repo.produce(
        SKU,
        location,
        100,
        Some(50_000),
        Utc::now(),
        source,
        &stamp(),
    )
    .await
    .unwrap();
}

/// One delivery: a produce of `qty` worth 500 cents each, or a consume.
#[derive(Clone, Copy)]
struct Delivery {
    of: (&'static str, &'static str),
    location: &'static str,
    qty: i32,
    source: &'static str,
    /// Whether a produce says what the units cost.
    costed: bool,
}

type Answer = Result<InventoryDeltaResult, ProductsError>;

/// Start both deliveries while `blocker` holds what they need, let go
/// once both wait on it, and answer what each said. The second starts
/// once the first is waiting.
async fn race(
    db: &TestDb,
    repo: &Arc<PgProducts>,
    mut blocker: sqlx::PgConnection,
    deliveries: [Delivery; 2],
) -> Vec<Answer> {
    let mut running = Vec::new();
    for d in deliveries {
        let repo = Arc::clone(repo);
        running.push(tokio::spawn(async move {
            let (now, source) = (Utc::now(), d.source.to_string());
            if d.of == PRODUCED {
                let total = d.costed.then_some(i64::from(d.qty) * 500);
                repo.produce(SKU, d.location, d.qty, total, now, source, &stamp())
                    .await
            } else {
                repo.consume(SKU, d.location, d.qty, None, now, source, &stamp())
                    .await
            }
        }));
        wait_for_lock_waiters(&db.pool, running.len() as i64).await;
    }
    sqlx::query("ROLLBACK").execute(&mut blocker).await.unwrap();
    let mut answers = Vec::new();
    for r in running {
        answers.push(r.await.unwrap());
    }
    answers
}

/// How many deliveries applied; every one of them must answer Ok.
fn applied(answers: &[Answer]) -> usize {
    answers
        .iter()
        .map(|a| a.as_ref().expect("every delivery answers Ok"))
        .filter(|a| a.gl_move.is_some())
        .count()
}

/// Run `sql` in a transaction of its own connection's and leave it open.
async fn hold(db: &TestDb, sql: &str) -> sqlx::PgConnection {
    let mut conn = sqlx::PgConnection::connect(&db.url()).await.unwrap();
    sqlx::query("BEGIN").execute(&mut conn).await.unwrap();
    sqlx::query(sql).execute(&mut conn).await.unwrap();
    conn
}

async fn hold_stock_row(db: &TestDb) -> sqlx::PgConnection {
    hold(db, "SELECT 1 FROM finished_product_inventory FOR UPDATE").await
}

/// Where no stock row exists, an uncommitted insert of it is what both
/// first produces wait on.
async fn hold_first_stock_row(db: &TestDb) -> sqlx::PgConnection {
    let sql = format!(
        "INSERT INTO finished_product_inventory (product_sku, location_id) \
         VALUES ('{SKU}', '{COLD}')"
    );
    hold(db, &sql).await
}

async fn hold_fact(db: &TestDb, (kind, table): (&str, &str), source: &str) -> sqlx::PgConnection {
    let sql = format!(
        "INSERT INTO financial_facts \
            (id, kind, happened_on, payload, source_table, source_id, created_by) \
         VALUES (gen_random_uuid(), '{kind}', CURRENT_DATE, '{{}}', '{table}', '{source}', 'test')"
    );
    hold(db, &sql).await
}

/// Wait until `n` backends of this database are blocked on a lock.
/// Bounded, and a timeout names what it saw.
async fn wait_for_lock_waiters(pool: &sqlx::PgPool, n: i64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting >= n {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "only {waiting} of {n} deliveries reached the lock in 20s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The product's stock over every location: `(on_hand, value_cents)`.
async fn stock_now(db: &TestDb) -> (i64, i64) {
    sqlx::query_as(
        "SELECT COALESCE(SUM(on_hand), 0)::bigint, COALESCE(SUM(value_cents), 0)::bigint \
         FROM finished_product_inventory",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

/// The facts of these sources, the journal entries they posted and their
/// events on the outbox, each counted, then the cents the facts carry.
async fn recorded(db: &TestDb, of: (&str, &str), sources: &[&str]) -> (i64, i64, i64, i64) {
    let event = if of == PRODUCED {
        boss_products::events::PRODUCT_PRODUCED
    } else {
        boss_products::events::PRODUCT_CONSUMED
    };
    sqlx::query_as(
        "WITH f AS (SELECT id, payload FROM financial_facts \
                    WHERE kind = $1 AND source_table = $2 AND source_id = ANY($3)) \
         SELECT (SELECT count(*) FROM f), \
                (SELECT count(*) FROM gl_journal_entries WHERE fact_id IN (SELECT id FROM f)), \
                (SELECT count(*) FROM event_outbox \
                  WHERE kind = $4 AND payload->>'source_id' = ANY($3)), \
                (SELECT COALESCE(SUM((payload->>'total_cost_cents')::bigint), 0)::bigint FROM f)",
    )
    .bind(of.0)
    .bind(of.1)
    .bind(sources.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    .bind(event)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_deliveries_of_one_consume_take_the_units_once() {
    let db = TestDb::new().await;
    let repo = store(&db).await;
    stock(&repo, COLD).await;
    let one = Delivery {
        of: CONSUMED,
        location: COLD,
        qty: 10,
        source: "consume:race",
        costed: true,
    };
    let answers = race(&db, &repo, hold_stock_row(&db).await, [one, one]).await;
    assert_eq!(applied(&answers), 1);
    assert_eq!(stock_now(&db).await, (90, 45_000));
    assert_eq!(
        recorded(&db, CONSUMED, &["consume:race"]).await,
        (1, 1, 1, 5_000)
    );
}

/// The second delivery finds less stock than it asks for BECAUSE the
/// first took it, and still answers the replay, not a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_delivery_is_not_refused_for_the_stock_the_first_took() {
    let db = TestDb::new().await;
    let repo = store(&db).await;
    stock(&repo, COLD).await;
    let one = Delivery {
        of: CONSUMED,
        location: COLD,
        qty: 60,
        source: "consume:race",
        costed: true,
    };
    let answers = race(&db, &repo, hold_stock_row(&db).await, [one, one]).await;
    assert_eq!(applied(&answers), 1);
    assert_eq!(stock_now(&db).await, (40, 20_000));
    assert_eq!(
        recorded(&db, CONSUMED, &["consume:race"]).await,
        (1, 1, 1, 30_000)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_deliveries_of_one_produce_add_the_units_once() {
    let db = TestDb::new().await;
    let repo = store(&db).await;
    stock(&repo, COLD).await;
    let one = Delivery {
        of: PRODUCED,
        location: COLD,
        qty: 10,
        source: "produce:race",
        costed: true,
    };
    let answers = race(&db, &repo, hold_stock_row(&db).await, [one, one]).await;
    assert_eq!(applied(&answers), 1);
    assert_eq!(stock_now(&db).await, (110, 55_000));
    assert_eq!(
        recorded(&db, PRODUCED, &["produce:race"]).await,
        (1, 1, 1, 5_000)
    );
}

/// Each delivery works out the cost again, and one that cannot writes no
/// fact: only the guard, read under the row lock, stops it — with a
/// stock row to lock and, on a first produce, without one.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_delivery_that_lost_the_cost_adds_nothing() {
    let one = Delivery {
        of: PRODUCED,
        location: COLD,
        qty: 10,
        source: "produce:race",
        costed: true,
    };
    let uncosted = Delivery {
        costed: false,
        ..one
    };
    for stocked in [true, false] {
        let db = TestDb::new().await;
        let repo = store(&db).await;
        let mut after = (10, 5_000);
        if stocked {
            stock(&repo, COLD).await;
            after = (110, 55_000);
        }
        // Held at its fact, the costed delivery holds the stock row, and
        // the other waits on that: the costed one is the first served.
        let blocker = hold_fact(&db, PRODUCED, "produce:race").await;
        let answers = race(&db, &repo, blocker, [one, uncosted]).await;
        assert_eq!(applied(&answers), 1, "stocked {stocked}");
        assert_eq!(stock_now(&db).await, after, "stocked {stocked}");
        assert_eq!(
            recorded(&db, PRODUCED, &["produce:race"]).await,
            (1, 1, 1, 5_000),
            "stocked {stocked}"
        );
    }
}

/// A product's first produce has no stock row to lock.
#[tokio::test(flavor = "multi_thread")]
async fn two_deliveries_of_a_first_produce_add_the_units_once() {
    let db = TestDb::new().await;
    let repo = store(&db).await;
    let one = Delivery {
        of: PRODUCED,
        location: COLD,
        qty: 10,
        source: "produce:race",
        costed: true,
    };
    let answers = race(&db, &repo, hold_first_stock_row(&db).await, [one, one]).await;
    assert_eq!(applied(&answers), 1);
    assert_eq!(stock_now(&db).await, (10, 5_000));
    assert_eq!(
        recorded(&db, PRODUCED, &["produce:race"]).await,
        (1, 1, 1, 5_000)
    );
    for a in answers {
        assert_eq!(a.unwrap().inventory.on_hand, 10, "both answer the row");
    }
}

/// The invoice handler names the fullest location each time it runs, so
/// two deliveries of one consume can hold two different rows.
#[tokio::test(flavor = "multi_thread")]
async fn two_deliveries_naming_two_locations_apply_once() {
    for of in [CONSUMED, PRODUCED] {
        let db = TestDb::new().await;
        let repo = store(&db).await;
        stock(&repo, COLD).await;
        stock(&repo, TAP).await;
        let at = |location| Delivery {
            of,
            location,
            qty: 10,
            source: "race:two-places",
            costed: true,
        };
        let blocker = hold_fact(&db, of, "race:two-places").await;
        let answers = race(&db, &repo, blocker, [at(COLD), at(TAP)]).await;
        assert_eq!(applied(&answers), 1, "{of:?}");
        let after = if of == PRODUCED {
            (210, 105_000)
        } else {
            (190, 95_000)
        };
        assert_eq!(stock_now(&db).await, after, "{of:?}");
        assert_eq!(
            recorded(&db, of, &["race:two-places"]).await,
            (1, 1, 1, 5_000),
            "{of:?}"
        );
    }
}

/// The guard is the delivery's, not the row's: two movements waiting on
/// one row both apply.
#[tokio::test(flavor = "multi_thread")]
async fn two_different_movements_at_one_instant_both_apply() {
    for of in [CONSUMED, PRODUCED] {
        let db = TestDb::new().await;
        let repo = store(&db).await;
        stock(&repo, COLD).await;
        let from = |source| Delivery {
            of,
            location: COLD,
            qty: 10,
            source,
            costed: true,
        };
        let two = [from("race:one"), from("race:two")];
        let answers = race(&db, &repo, hold_stock_row(&db).await, two).await;
        assert_eq!(applied(&answers), 2, "{of:?}");
        let after = if of == PRODUCED {
            (120, 60_000)
        } else {
            (80, 40_000)
        };
        assert_eq!(stock_now(&db).await, after, "{of:?}");
        assert_eq!(
            recorded(&db, of, &["race:one", "race:two"]).await,
            (2, 2, 2, 10_000),
            "{of:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_different_first_produces_at_one_instant_both_apply() {
    let db = TestDb::new().await;
    let repo = store(&db).await;
    let from = |source| Delivery {
        of: PRODUCED,
        location: COLD,
        qty: 10,
        source,
        costed: true,
    };
    let two = [from("race:one"), from("race:two")];
    let answers = race(&db, &repo, hold_first_stock_row(&db).await, two).await;
    assert_eq!(applied(&answers), 2);
    assert_eq!(stock_now(&db).await, (20, 10_000));
    assert_eq!(
        recorded(&db, PRODUCED, &["race:one", "race:two"]).await,
        (2, 2, 2, 10_000)
    );
}
