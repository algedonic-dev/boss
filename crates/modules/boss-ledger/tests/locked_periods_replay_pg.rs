//! A locked period under the facts rebuild and the replay checks
//! (backlog 21f1f91b, e2fe746d).
//!
//! Both read only open periods until 2026-12-01. The rebuild's wipe
//! reached a locked month's entries and nothing re-posted them, and the
//! nightly check, with every month locked, compared nothing and said OK
//! while the log held a fact the books did not (eac2405c).

use boss_core::actor::ActorId;
use boss_core::publisher::EventStamp;
use boss_ledger::periods::{compute_period_checksum, lock_period};
use boss_ledger::{
    FactDivergence, FactRef, FactWrite, post_fact_in_tx, rebuild, rebuild_facts, record_fact_in_tx,
    replay_check, replay_check_from_audit_log,
};
use boss_testing::TestDb;
use chrono::NaiveDate;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "support/locked_year.rs"]
mod locked_year;

fn payload(id: &str, day: &str, cents: i64) -> Value {
    json!({
        "id": id,
        "issued_on": day,
        "amount_cents": cents,
        "account_id": "acct-A",
        "currency": "USD",
        "line_items": [{"description": "Setup", "amount_cents": cents, "category": "taproom"}],
    })
}

async fn db() -> TestDb {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    db
}

/// The event the log holds for an invoice.
async fn log_invoice(db: &TestDb, id: &str, day: &str, cents: i64) {
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) \
         VALUES ($1, '2026-09-30T12:00:00Z', 'commerce', 'commerce.invoice.created', $2)",
    )
    .bind(Uuid::new_v4())
    .bind(payload(id, day, cents))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// The fact a domain writer records for it, posted unless `posted` is
/// false.
async fn write_invoice(db: &TestDb, id: &str, day: &str, cents: i64, posted: bool) -> Uuid {
    let payload = payload(id, day, cents);
    let happened_on: NaiveDate = day.parse().unwrap();
    let mut tx = db.pool.begin().await.unwrap();
    let fact = record_fact_in_tx(
        &mut tx,
        FactWrite {
            kind: "finance.invoice.issued",
            happened_on,
            payload: &payload,
            source_table: Some("invoices"),
            source_id: Some(id),
            created_by: "commerce",
        },
    )
    .await
    .unwrap()
    .id;
    if posted {
        let fact_ref = FactRef {
            id: fact,
            kind: "finance.invoice.issued",
            happened_on,
            payload: &payload,
        };
        post_fact_in_tx(&mut tx, &fact_ref).await.unwrap();
    }
    tx.commit().await.unwrap();
    fact
}

/// Both halves of one invoice, as production leaves them.
async fn invoice(db: &TestDb, id: &str, day: &str, cents: i64) -> Uuid {
    log_invoice(db, id, day, cents).await;
    write_invoice(db, id, day, cents, true).await
}

async fn month(db: &TestDb, first: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM gl_periods WHERE kind = 'month' AND starts_on = $1")
        .bind(first.parse::<NaiveDate>().unwrap())
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// Lock the month and let the log hold the lock, as the relay would.
async fn lock(db: &TestDb, period: Uuid) {
    let stamp = EventStamp::new("ledger", ActorId::Automation("test".into()))
        .with_timestamp(chrono::Utc::now());
    lock_period(&db.pool, period, "emp-founder", &stamp, "test")
        .await
        .unwrap();
    drain(db).await;
}

/// Lock the year as its reviewed close leaves it: the month lock refuses
/// a year (review B1 of car 84767b8b), and this test's subject is the
/// lock, not the close.
async fn lock_year(db: &TestDb, year: Uuid) {
    locked_year::lock_as_closed(&db.pool, year).await;
    drain(db).await;
}

async fn drain(db: &TestDb) {
    boss_events::outbox::drain_outbox_once(
        &db.pool,
        &(boss_testing::RecordingEventBus::new() as std::sync::Arc<dyn boss_core::port::EventBus>),
        100,
    )
    .await
    .unwrap();
}

async fn checksum(db: &TestDb, period: Uuid) -> String {
    let mut tx = db.pool.begin().await.unwrap();
    let sum = compute_period_checksum(&mut tx, period).await.unwrap();
    tx.rollback().await.unwrap();
    sum
}

/// Every column of every entry and line of the period, and of the facts
/// under them, as text.
async fn rows(db: &TestDb, period: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT f::text || e::text || COALESCE(l::text, '') FROM gl_journal_entries e \
         JOIN financial_facts f ON f.id = e.fact_id \
         LEFT JOIN gl_journal_lines l ON l.journal_entry_id = e.id \
         WHERE e.period_id = $1 ORDER BY 1",
    )
    .bind(period)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// The rollup the statements read, which must agree with the journal.
async fn rollup(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar("SELECT d::text FROM gl_account_daily d ORDER BY 1")
        .fetch_all(&db.pool)
        .await
        .unwrap()
}

/// Backlog e2fe746d, the finish line.
#[tokio::test(flavor = "multi_thread")]
async fn a_facts_rebuild_leaves_a_locked_months_entries_as_they_were_locked() {
    let db = db().await;
    invoice(&db, "inv-sep-1", "2026-09-10", 100).await;
    invoice(&db, "inv-sep-2", "2026-09-11", 250).await;
    let september = month(&db, "2026-09-01").await;
    lock(&db, september).await;
    invoice(&db, "inv-nov", "2026-11-10", 700).await;
    // Open, and no event under it: the replay owes the books nothing here.
    write_invoice(&db, "inv-stray", "2026-11-11", 9, true).await;
    let (entries, sum) = (rows(&db, september).await, checksum(&db, september).await);
    assert_eq!(entries.len(), 4, "two entries of two lines: {entries:?}");

    let report = rebuild_facts(&db.pool).await.unwrap();
    assert_eq!(rows(&db, september).await, entries, "after rebuild_facts");
    assert_eq!(checksum(&db, september).await, sum);
    let after_facts = rollup(&db).await;

    rebuild(&db.pool).await.unwrap();
    assert_eq!(rows(&db, september).await, entries, "after rebuild");
    assert_eq!(checksum(&db, september).await, sum);

    // The rollup held September all along, and the open month was wiped
    // and replayed as it always is.
    assert_eq!(after_facts.len(), 4, "{after_facts:?}");
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT source_id FROM financial_facts ORDER BY source_id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(sources, ["inv-nov", "inv-sep-1", "inv-sep-2"]);
    assert_eq!(report.facts_written, 3);
    assert_eq!(report.locked_entries_kept, 2);
    let check = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(check.is_ok(), "{check:?}");
}

/// Backlog 21f1f91b, the shape that was green: the log owes a fact, the
/// live table never got one, and the only month is locked.
#[tokio::test(flavor = "multi_thread")]
async fn a_fact_the_log_owes_a_locked_month_is_reported() {
    let db = db().await;
    invoice(&db, "inv-posted", "2026-10-05", 100).await;
    log_invoice(&db, "inv-never-posted", "2026-10-19", 100).await;
    let october = month(&db, "2026-10-01").await;
    lock(&db, october).await;

    let report = replay_check_from_audit_log(&db.pool).await.unwrap();

    assert!(!report.is_ok(), "{report:?}");
    assert!(
        matches!(report.fact_divergences.as_slice(),
            [FactDivergence::OnlyInReplay { key, .. }] if key.2 == "inv-never-posted"),
        "{:?}",
        report.fact_divergences
    );
    assert!(report.entry_divergences.is_empty(), "{report:?}");
    assert_eq!(report.open_periods, 0, "nothing is open, as in production");
    assert_eq!((report.facts_in_live, report.facts_in_replay), (1, 2));
    let [october] = report.locked_periods.as_slice() else {
        panic!("{:?}", report.locked_periods);
    };
    assert!(october.is_ok(), "what was locked is as it was: {october}");
    let line = october.to_string();
    for part in [
        "month 2026-10-01 to 2026-10-31",
        "1 entries, as locked",
        "not re-posted",
    ] {
        assert!(line.contains(part), "`{part}` is in: {line}");
    }
}

/// The other half: the fact is in the books and its entry is not.
#[tokio::test(flavor = "multi_thread")]
async fn a_fact_of_a_locked_month_with_no_entry_is_reported() {
    let db = db().await;
    invoice(&db, "inv-posted", "2026-10-05", 100).await;
    log_invoice(&db, "inv-unposted", "2026-10-19", 100).await;
    write_invoice(&db, "inv-unposted", "2026-10-19", 100, false).await;
    let october = month(&db, "2026-10-01").await;
    lock(&db, october).await;

    let deep = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(!deep.is_ok(), "{deep:?}");
    assert!(
        deep.fact_divergences.is_empty(),
        "the facts agree: {deep:?}"
    );
    let shallow = replay_check(&db.pool).await.unwrap();
    assert!(!shallow.is_ok(), "{shallow:?}");
    for period in [&deep.locked_periods[0], &shallow.locked_periods[0]] {
        assert!(!period.drifted(), "{period}");
        assert!(
            period.to_string().contains("1 facts have NO entry"),
            "{period}"
        );
        assert_eq!(
            period.unposted,
            [(
                "finance.invoice.issued".to_string(),
                "invoices".to_string(),
                "inv-unposted".to_string()
            )]
        );
    }

    // A kind that posts nothing owes no entry, and neither does a
    // retired fact.
    sqlx::query(
        "UPDATE financial_facts SET supersede_reason = 'r' WHERE source_id = 'inv-unposted'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO financial_facts (id, kind, happened_on, payload, source_table, source_id, created_by) \
         VALUES ($1, 'finance.inventory.received', '2026-10-20', '{}', 'inventory_receipt', 'r-1', 'inventory')",
    )
    .bind(Uuid::new_v4())
    .execute(&db.pool)
    .await
    .unwrap();
    let shallow = replay_check(&db.pool).await.unwrap();
    assert!(shallow.is_ok(), "{shallow:?}");
}

/// A lock that recorded no checksum leaves its entries uncompared, and
/// the period's line says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_without_a_checksum_is_named_as_not_compared() {
    let db = db().await;
    invoice(&db, "inv-1", "2026-10-05", 100).await;
    sqlx::query("UPDATE gl_periods SET status = 'locked', locked_at = NOW()")
        .execute(&db.pool)
        .await
        .unwrap();

    let deep = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(deep.is_ok(), "the fact was compared with the log: {deep:?}");
    let line = deep.locked_periods[0].to_string();
    assert!(line.contains("NOT compared"), "{line}");
    let shallow = replay_check(&db.pool).await.unwrap();
    assert!(
        shallow.compared_nothing() && !shallow.is_ok(),
        "{shallow:?}"
    );
}

/// A year's closing entry is dated in December and owned by the year, so
/// it is the year's lock that keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_years_closing_entry_survives_while_december_is_open() {
    let db = db().await;
    invoice(&db, "inv-dec", "2025-12-30", 700).await;
    let close = json!({
        "period_id": "fy-2025",
        "period_end": "2025-12-31",
        "retained_earnings_account": "3000",
        "revenue_lines": [{"account_code": "4120", "balance_cents": 700}],
        "expense_lines": [],
    });
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) \
         VALUES ($1, '2026-01-02T00:00:00Z', 'ledger', 'ledger.period.closed', $2)",
    )
    .bind(Uuid::new_v4())
    .bind(&close)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut tx = db.pool.begin().await.unwrap();
    let happened_on: NaiveDate = "2025-12-31".parse().unwrap();
    let fact = record_fact_in_tx(
        &mut tx,
        FactWrite {
            kind: "finance.period.closed",
            happened_on,
            payload: &close,
            source_table: Some("gl_periods"),
            source_id: Some("fy-2025"),
            created_by: "ledger",
        },
    )
    .await
    .unwrap()
    .id;
    let fact_ref = FactRef {
        id: fact,
        kind: "finance.period.closed",
        happened_on,
        payload: &close,
    };
    post_fact_in_tx(&mut tx, &fact_ref).await.unwrap();
    tx.commit().await.unwrap();
    let year: Uuid = sqlx::query_scalar("SELECT id FROM gl_periods WHERE kind = 'year'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    lock_year(&db, year).await;
    let (entry, all) = (rows(&db, year).await, rollup(&db).await);

    rebuild_facts(&db.pool).await.unwrap();
    rebuild(&db.pool).await.unwrap();

    assert_eq!(rows(&db, year).await, entry);
    assert_eq!(
        rollup(&db).await,
        all,
        "the books read what they read before"
    );
    let check = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(check.is_ok(), "{check:?}");
}

/// An entry changed after the lock is drift the replay cannot see, since
/// it does not re-post a locked month. The lock's own checksum can.
#[tokio::test(flavor = "multi_thread")]
async fn an_entry_changed_after_the_lock_is_reported() {
    let db = db().await;
    invoice(&db, "inv-1", "2026-10-05", 100).await;
    let october = month(&db, "2026-10-01").await;
    lock(&db, october).await;
    assert!(
        replay_check_from_audit_log(&db.pool).await.unwrap().is_ok(),
        "control: as locked, it passes"
    );
    sqlx::query("UPDATE gl_journal_lines SET sort_order = sort_order + 10")
        .execute(&db.pool)
        .await
        .unwrap();

    let deep = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(!deep.is_ok(), "{deep:?}");
    let shallow = replay_check(&db.pool).await.unwrap();
    assert!(!shallow.is_ok(), "{shallow:?}");
    for period in [&deep.locked_periods[0], &shallow.locked_periods[0]] {
        assert!(period.drifted(), "{period}");
        assert!(
            period.to_string().contains("CHANGED since the lock"),
            "{period}"
        );
    }
    // The check wrote nothing: the lock still says what it said.
    assert_ne!(
        checksum(&db, october).await,
        deep.locked_periods[0].locked_checksum.clone().unwrap()
    );
}

/// Nothing to compare is not a pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_compared_nothing_is_not_ok() {
    let db = TestDb::new().await;
    let deep = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(deep.compared_nothing() && !deep.is_ok(), "{deep:?}");
    let shallow = replay_check(&db.pool).await.unwrap();
    assert!(
        shallow.compared_nothing() && !shallow.is_ok(),
        "{shallow:?}"
    );
}

/// What the nightly chore records is the binary's exit status.
#[tokio::test(flavor = "multi_thread")]
async fn the_binary_exits_by_what_it_compared() {
    let db = db().await;
    let dir = boss_testing::scratch_dir("ledger-replay-check");
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("boss-ledger-api.toml");
    let toml = format!(
        "postgres_url = \"{}\"\nhttp_bind = \"127.0.0.1:0\"\n",
        db.url()
    );
    std::fs::write(&config, toml).unwrap();
    let run = async |deep: bool| {
        let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_boss-ledger-replay-check"));
        cmd.arg("--config").arg(&config).env("RUST_LOG", "info");
        if deep {
            cmd.arg("--deep");
        }
        let out = cmd.output().await.unwrap();
        let said = [out.stdout, out.stderr].map(|b| String::from_utf8(b).unwrap());
        (out.status.code(), said.concat())
    };

    for deep in [true, false] {
        let (code, said) = run(deep).await;
        assert_eq!(code, Some(3), "{said}");
        assert!(said.contains("NOTHING COMPARED"), "{said}");
        assert!(!said.contains("OK —"), "{said}");
    }

    invoice(&db, "inv-1", "2026-10-05", 100).await;
    lock(&db, month(&db, "2026-10-01").await).await;
    for deep in [true, false] {
        let (code, said) = run(deep).await;
        assert_eq!(code, Some(0), "{said}");
        for part in [
            "locked month 2026-10-01 to 2026-10-31: 1 entries, as locked; not re-posted",
            "OK —",
        ] {
            assert!(said.contains(part), "`{part}` is in: {said}");
        }
    }

    log_invoice(&db, "inv-owed", "2026-10-19", 100).await;
    let (code, said) = run(true).await;
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("inv-owed"), "{said}");
    write_invoice(&db, "inv-owed", "2026-10-19", 100, false).await;
    for deep in [true, false] {
        let (code, said) = run(deep).await;
        assert_eq!(code, Some(1), "{said}");
        for part in [
            "LOCKED PERIOD: locked month 2026-10-01",
            "no entry: kind=finance.invoice.issued src=invoices/inv-owed",
        ] {
            assert!(said.contains(part), "`{part}` is in: {said}");
        }
    }
}
