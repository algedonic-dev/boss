//! The audited door that posts a logged event whose fact the ledger
//! refused, once the condition that refused it has changed (backlog
//! 63e667c6).
//!
//! The shape it answers: the owner put 1,000 USD into the company on
//! 2026-09-24 and recorded it on 2026-12-16, after September was locked.
//! The live projector rolled the fact back with the entry it could not
//! post and acknowledged the delivery, so reopening September posts
//! nothing: the event is in the log, and nothing re-runs it.
//!
//! Every act below goes through the HTTP route, so the caller, the
//! status and the recorded event are the ones an operator gets.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::publisher::EventStamp;
use boss_ledger::http::{LedgerApiState, router};
use boss_ledger::live_facts::project_live_event;
use boss_ledger::periods::{list_periods, lock_period, unlock_period};
use boss_ledger::rebuild_facts::ProjectionRules;
use boss_ledger::{FactDivergence, rebuild, rebuild_facts, replay_check_from_audit_log};
use boss_testing::TestDb;
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[allow(dead_code)]
#[path = "support/reopening.rs"]
mod reopening;

const DOOR: &str = "/api/ledger/financial-facts/post-logged-event";
const ASK: &str = "/api/ledger/financial-facts/would-post";
const CONTRIBUTION: &str = "finance.owner.contributed";
const REASON: &str = "September was locked when the owner recorded the deposit; it is open now";

/// The caller every act here is signed as. Who is admitted is
/// tests/a_ledger_write_asks_policy.rs's subject.
const SIGNER: &str = r#"{"id":"emp-controller","role":"controller","access_tier":"user","territory_account_ids":[],"direct_report_ids":[],"department":"finance"}"#;

/// The two rows the operating company publishes for an owner's
/// contribution, as the live registries hold them.
async fn db() -> TestDb {
    let db = TestDb::new().await;
    sqlx::query(
        "INSERT INTO gl_accounts (id, code, name, kind, normal_side) \
         VALUES ($1, '3200', 'Owner''s equity', 'equity', 'credit') ON CONFLICT (code) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gl_posting_rules (fact_kind, version, lines, basis, source) \
         VALUES ('finance.owner.contributed', 1, $1, 'cash', 'tenant:algedonic')",
    )
    .bind(json!([
        {"account_code": "1000", "side": "debit",  "amount_path": "/metadata/to_bank_cents", "memo": "Owner contribution"},
        {"account_code": "3200", "side": "credit", "amount_path": "/metadata/to_bank_cents"},
        {"account_code": "1010", "side": "debit",  "amount_path": "/metadata/to_stripe_cents"},
        {"account_code": "3200", "side": "credit", "amount_path": "/metadata/to_stripe_cents"},
    ]))
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gl_fact_projection_rules \
            (event_kind, fact_kind, source_table, source_id_path, happened_on_path, when_filter) \
         VALUES ('step.done.task', 'finance.owner.contributed', 'jobs', '/job_id', '/metadata/received_on', $1)",
    )
    .bind(json!({"/workflow_kind": "record-an-owner-contribution", "/spec_slug": "record"}))
    .execute(&db.pool)
    .await
    .unwrap();
    db
}

/// A record step's completion: money received on one day, recorded on
/// another.
fn contribution(job_id: &str, received_on: &str, to_bank_cents: Value) -> Event {
    let ts: DateTime<Utc> = "2026-12-16T03:26:18Z".parse().unwrap();
    Event::new(
        "jobs",
        "step.done.task",
        json!({
            "job_id": job_id, "step_id": Uuid::new_v4().to_string(), "kind": "task",
            "workflow_kind": "record-an-owner-contribution", "spec_slug": "record",
            "completed_on": "2026-12-16",
            "metadata": {"received_on": received_on, "to_bank_cents": to_bank_cents, "to_stripe_cents": "0"},
            "_actor": "emp-david",
        }),
        ts,
    )
}

async fn log(db: &TestDb, event: &Event) {
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(event.id)
    .bind(event.timestamp)
    .bind(&event.source)
    .bind(&event.kind)
    .bind(&event.payload)
    .execute(&db.pool)
    .await
    .unwrap();
}

/// The relay's audit row for an event, then what the live projector does
/// with the delivery: production's two halves. Returns what it refused.
async fn happen(db: &TestDb, event: &Event) -> Vec<String> {
    log(db, event).await;
    let mut tx = db.pool.begin().await.unwrap();
    let rules = ProjectionRules::load_in_tx(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    project_live_event(&db.pool, &rules, event).await.permanent
}

async fn call(db: &TestDb, body: Value) -> (StatusCode, String) {
    call_at(db, DOOR, body).await
}

async fn call_at(db: &TestDb, door: &str, body: Value) -> (StatusCode, String) {
    let app: Router = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: Arc::new(boss_clock_client::WallClockClient),
        policy: Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(door)
                .header("content-type", "application/json")
                .header("x-boss-user", SIGNER)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn post(db: &TestDb, event: &Event) -> (StatusCode, String) {
    call(db, json!({"event_id": event.id, "reason": REASON})).await
}

/// Every contribution's fact, whole: a rebuild must give the same bytes.
async fn facts(db: &TestDb) -> Vec<(Uuid, String, Value, String, String)> {
    sqlx::query_as(
        "SELECT id, happened_on::text, payload, source_id, created_by FROM financial_facts \
         WHERE kind = $1 ORDER BY source_id",
    )
    .bind(CONTRIBUTION)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// Every journal line on the books with the entry's fact, date and memo.
/// Entry ids are minted per insert and are no part of the identity.
type Line = (Uuid, String, Option<String>, String, i64, i64);
async fn lines(db: &TestDb) -> Vec<Line> {
    sqlx::query_as(
        "SELECT e.fact_id, e.posted_on::text, e.memo, a.code, l.debit_cents, l.credit_cents \
         FROM gl_journal_entries e \
         JOIN gl_journal_lines l ON l.journal_entry_id = e.id \
         JOIN gl_accounts a ON a.id = l.account_id \
         ORDER BY e.posted_on, e.fact_id, l.sort_order",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// The daily rollup the statements read.
async fn rollup(db: &TestDb) -> Vec<(String, String, i64, i64, i64)> {
    sqlx::query_as(
        "SELECT a.code, d.posted_on::text, d.debit_cents, d.credit_cents, d.cash_flow_cents \
         FROM gl_account_daily d JOIN gl_accounts a ON a.id = d.account_id \
         ORDER BY a.code, d.posted_on",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// What the door recorded, staged or relayed: the relay stamps an outbox
/// row delivered and keeps it.
async fn records(db: &TestDb) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM event_outbox WHERE kind = 'ledger.fact.posted_from_log' ORDER BY id",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

async fn drain(db: &TestDb) {
    boss_events::outbox::drain_outbox_once(
        &db.pool,
        &(boss_testing::RecordingEventBus::new() as Arc<dyn boss_core::port::EventBus>),
        100,
    )
    .await
    .unwrap();
}

fn stamp() -> EventStamp {
    EventStamp::new("ledger", ActorId::Automation("test".into())).with_timestamp(Utc::now())
}

async fn september(db: &TestDb) -> boss_ledger::periods::Period {
    list_periods(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.kind == "month" && p.starts_on.to_string() == "2026-09-01")
        .expect("September exists: an earlier contribution posted in it")
}

async fn lock_september(db: &TestDb) {
    lock_period(
        &db.pool,
        september(db).await.id,
        "emp-founder",
        &stamp(),
        "test",
    )
    .await
    .unwrap();
    drain(db).await;
}

/// Reopen September through the reviewed door the operator will use.
async fn reopen_september(db: &TestDb) {
    let period = september(db).await;
    unlock_period(
        &db.pool,
        period.id,
        &reopening::reviewed(&period),
        &stamp(),
        "test",
    )
    .await
    .unwrap();
    drain(db).await;
}

/// Production's shape: September holds an earlier entry and is locked,
/// then the deposit is recorded and the ledger refuses it.
async fn refused_deposit(db: &TestDb) -> Event {
    let earlier = contribution("job-earlier", "2026-09-02", json!("5000"));
    assert!(happen(db, &earlier).await.is_empty());
    lock_september(db).await;
    let deposit = contribution("job-deposit", "2026-09-24", json!("100000"));
    let refused = happen(db, &deposit).await;
    assert!(
        refused.len() == 1 && refused[0].contains("is locked"),
        "control: the live projector refuses it for the lock, {refused:?}"
    );
    // The person who dated it reads these words before they sign (design
    // a62c9eac D5): the month by name, and the way forward.
    assert!(
        refused[0].starts_with(
            "September 2026 is locked, so an entry dated 2026-09-24 would not post. \
             Reopen that month to put it on the books, and do not change the date"
        ),
        "{refused:?}"
    );
    assert_eq!(facts(db).await.len(), 1, "and leaves no fact behind");
    deposit
}

/// The finish line, end to end.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_event_posts_once_its_month_reopens_and_a_rebuild_agrees() {
    let db = db().await;
    let deposit = refused_deposit(&db).await;
    let before = (facts(&db).await, lines(&db).await, rollup(&db).await);

    // Locked: refused, and nothing is written.
    let (status, body) = post(&db, &deposit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("is locked"), "{body}");
    assert_eq!(
        (facts(&db).await, lines(&db).await, rollup(&db).await),
        before
    );
    assert!(records(&db).await.is_empty());

    // Reopening alone posts nothing, and the deep check says what is owed.
    reopen_september(&db).await;
    assert_eq!(lines(&db).await, before.1);
    let owed = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(
        matches!(owed.fact_divergences.as_slice(),
            [FactDivergence::OnlyInReplay { key, .. }] if key.2 == "job-deposit"),
        "control: {owed:?}"
    );

    // Open: one fact, under the id a rebuild derives, and one entry dated
    // the day the money moved.
    let (status, body) = post(&db, &deposit).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fact_id = boss_ledger::deterministic_fact_id(CONTRIBUTION, "jobs", "job-deposit");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["facts"][0]["fact_id"], json!(fact_id), "{answer}");
    let posted: Vec<Line> = lines(&db)
        .await
        .into_iter()
        .filter(|l| l.0 == fact_id)
        .collect();
    assert_eq!(
        posted
            .iter()
            .map(|l| (l.1.as_str(), l.3.as_str(), l.4, l.5))
            .collect::<Vec<_>>(),
        [
            ("2026-09-24", "1000", 100_000, 0),
            ("2026-09-24", "3200", 0, 100_000)
        ]
    );

    // Who called it, why, and what it wrote.
    let recorded = records(&db).await;
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    let record = &recorded[0];
    assert_eq!(record["_actor"], "emp-controller", "{record}");
    assert_eq!(record["reason"], REASON);
    assert_eq!(record["event_id"], json!(deposit.id));
    assert_eq!(
        record["facts"],
        json!([{"fact_id": fact_id, "kind": CONTRIBUTION, "source_table": "jobs",
                "source_id": "job-deposit", "happened_on": "2026-09-24"}])
    );

    // A second call changes nothing.
    let after = (facts(&db).await, lines(&db).await, rollup(&db).await);
    let (status, body) = post(&db, &deposit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body.contains(&fact_id.to_string()) && body.contains("already"),
        "{body}"
    );
    assert_eq!(
        (facts(&db).await, lines(&db).await, rollup(&db).await),
        after
    );
    assert_eq!(records(&db).await.len(), 1);

    // The deep check agrees, a real rebuild gives the same rows, and the
    // month locks again with the deposit in it.
    drain(&db).await;
    let open = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(open.is_ok(), "{open:?}");
    rebuild_facts(&db.pool).await.unwrap();
    let report = rebuild(&db.pool).await.unwrap();
    assert!(report.is_balanced(), "{report:?}");
    assert_eq!(
        (facts(&db).await, lines(&db).await, rollup(&db).await),
        after
    );
    lock_september(&db).await;
    let relocked = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(relocked.is_ok(), "{relocked:?}");
}

/// A fact that already stands is refused whatever it stands as, and the
/// refusal says which: a retired fact's entry must not come back, and a
/// fact a rebuild recorded while its month was locked is the rebuild's
/// to post.
#[tokio::test(flavor = "multi_thread")]
async fn a_standing_fact_is_refused_and_named_for_what_it_is() {
    let db = db().await;
    let deposit = refused_deposit(&db).await;

    // A rebuild under the lock records the fact and posts no entry.
    rebuild_facts(&db.pool).await.unwrap();
    rebuild(&db.pool).await.unwrap();
    assert_eq!(facts(&db).await.len(), 2);
    reopen_september(&db).await;
    let before = lines(&db).await;
    let (status, body) = post(&db, &deposit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("no journal entry"), "{body}");
    assert_eq!(lines(&db).await, before);

    // Retired: refused, with the reason it was retired for.
    let mut tx = db.pool.begin().await.unwrap();
    boss_ledger::apply_supersede_in_tx(
        &mut tx,
        &boss_ledger::SupersedeRequest {
            kind: CONTRIBUTION.into(),
            source_table: Some("jobs".into()),
            source_id: Some("job-deposit".into()),
            reason: "recorded twice".into(),
            superseded_by: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (status, body) = post(&db, &deposit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("recorded twice"), "{body}");
    assert_eq!(lines(&db).await, before, "the retraction stands");
    assert!(records(&db).await.is_empty());
}

/// One step completed twice gives two events and one fact, and a rebuild
/// keeps the first in the log. The door takes that one alone.
#[tokio::test(flavor = "multi_thread")]
async fn of_two_events_for_one_fact_only_the_first_posts() {
    let db = db().await;
    let first = refused_deposit(&db).await;
    let second = contribution("job-deposit", "2026-09-24", json!("90000"));
    assert_eq!(happen(&db, &second).await.len(), 1, "refused as well");
    reopen_september(&db).await;
    let before = lines(&db).await;

    let (status, body) = post(&db, &second).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains(&first.id.to_string()), "{body}");
    assert_eq!(lines(&db).await, before);
    assert!(records(&db).await.is_empty());

    let (status, body) = post(&db, &first).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = (facts(&db).await, lines(&db).await, rollup(&db).await);
    drain(&db).await;
    rebuild_facts(&db.pool).await.unwrap();
    rebuild(&db.pool).await.unwrap();
    assert_eq!(
        (facts(&db).await, lines(&db).await, rollup(&db).await),
        after
    );
}

/// Two calls at once post one entry.
#[tokio::test(flavor = "multi_thread")]
async fn two_calls_at_once_post_one_entry() {
    let db = db().await;
    let deposit = refused_deposit(&db).await;
    reopen_september(&db).await;
    let (a, b) = tokio::join!(post(&db, &deposit), post(&db, &deposit));
    let mut answers = [a.0, b.0];
    answers.sort();
    assert_eq!(
        answers,
        [StatusCode::OK, StatusCode::CONFLICT],
        "{a:?} {b:?}"
    );
    assert_eq!(lines(&db).await.len(), 4, "two entries of two lines");
    assert_eq!(records(&db).await.len(), 1);
}

/// One fact recorded by several writers at the same instant is recorded
/// once, and the others are told it stands (backlog 5b1ef4ed). The row's id
/// is derived from its key, so a writer can clash on either; when the insert
/// named only the key, the loser could be answered "duplicate key value
/// violates unique constraint" for a fact that was safely written. The
/// moment is narrow, so it is met many times over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_fact_from_many_writers_at_once_is_recorded_once() {
    // Fewer than the fixture pool holds, or the barrier would wait for ever.
    const WRITERS: usize = 4;
    const ROUNDS: usize = 1000;
    let db = db().await;
    let mut writers = Vec::new();
    let gate = Arc::new(tokio::sync::Barrier::new(WRITERS));
    for _ in 0..WRITERS {
        let (pool, gate) = (db.pool.clone(), gate.clone());
        writers.push(tokio::spawn(async move {
            let mut conn = pool.acquire().await.unwrap();
            let mut inserted = 0;
            let mut refused = Vec::new();
            for round in 0..ROUNDS {
                let source_id = format!("round-{round}");
                let mut tx = sqlx::Connection::begin(&mut *conn).await.unwrap();
                gate.wait().await;
                let recorded = boss_ledger::record_fact_in_tx(
                    &mut tx,
                    boss_ledger::FactWrite {
                        kind: CONTRIBUTION,
                        happened_on: "2026-10-02".parse().unwrap(),
                        payload: &json!({}),
                        source_table: Some("jobs"),
                        source_id: Some(&source_id),
                        created_by: "test",
                    },
                )
                .await;
                match recorded {
                    Ok(fact) => {
                        inserted += usize::from(fact.inserted);
                        tx.commit().await.unwrap();
                    }
                    Err(e) => refused.push(e.to_string()),
                }
            }
            (inserted, refused)
        }));
    }
    let mut inserted = 0;
    let mut refused = Vec::new();
    for writer in writers {
        let (n, said) = writer.await.unwrap();
        inserted += n;
        refused.extend(said);
    }
    assert!(
        refused.is_empty(),
        "{} refused: {}",
        refused.len(),
        refused[0]
    );
    assert_eq!(inserted, ROUNDS);
}

/// A lock that is being taken as the door is called wins: the door waits
/// for it and refuses. Judging the month without holding it would put an
/// entry in a month whose checksum was already taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_lock_in_flight_wins() {
    let db = db().await;
    let deposit = refused_deposit(&db).await;
    reopen_september(&db).await;
    let before = lines(&db).await;

    // `lock_period`'s own two statements, held before their commit.
    let month = september(&db).await.id;
    let mut locking = db.pool.begin().await.unwrap();
    for statement in [
        "SELECT 1 FROM gl_periods WHERE id = $1 FOR UPDATE",
        "UPDATE gl_periods SET status = 'locked', locked_at = NOW(), locked_by = 'test' WHERE id = $1",
    ] {
        sqlx::query(statement)
            .bind(month)
            .execute(&mut *locking)
            .await
            .unwrap();
    }
    let release = async {
        // Commit once the door is waiting on the row, seen in the
        // server's own view of it rather than assumed from a sleep.
        for _ in 0..200 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if waiting > 0 {
                locking.commit().await.unwrap();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("the door never waited on the month");
    };
    let ((status, body), ()) = tokio::join!(post(&db, &deposit), release);
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("is locked"), "{body}");
    assert_eq!(lines(&db).await, before);
    assert_eq!(facts(&db).await.len(), 1);
}

/// What the door will not run, each leaving the books as they were.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_what_the_log_does_not_owe_and_writes_nothing() {
    let db = db().await;
    let deposit = refused_deposit(&db).await;
    reopen_september(&db).await;
    let before = (facts(&db).await, lines(&db).await, rollup(&db).await);

    // An event the log does not hold.
    let unknown = contribution("job-unknown", "2026-09-24", json!("100000"));
    let (status, body) = post(&db, &unknown).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("audit_log holds no event"), "{body}");

    // An event in the log that no rule turns into a fact.
    let other = Event::new(
        "jobs",
        "step.done.task",
        json!({"job_id": "job-other", "workflow_kind": "close-a-period", "spec_slug": "record"}),
        Utc::now(),
    );
    log(&db, &other).await;
    let (status, body) = post(&db, &other).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("no projection rule"), "{body}");

    // An event whose date cannot be read: a rebuild makes no fact of it.
    let undated = contribution("job-undated", "24 September", json!("100000"));
    log(&db, &undated).await;
    let (status, body) = post(&db, &undated).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("24 September"), "{body}");

    // An event the active rules still cannot post: the fact goes back
    // with its entry.
    let unpostable = contribution("job-unpostable", "2026-09-24", json!("a lot"));
    log(&db, &unpostable).await;
    let (status, body) = post(&db, &unpostable).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // No reason, an unbounded one, and a body that claims an author.
    for reason in ["".to_string(), "  \n".to_string(), "x".repeat(2001)] {
        let (status, body) = call(&db, json!({"event_id": deposit.id, "reason": reason})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, body) = call(
        &db,
        json!({"event_id": deposit.id, "reason": REASON, "created_by": "emp-david"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    assert_eq!(
        (facts(&db).await, lines(&db).await, rollup(&db).await),
        before
    );
    assert!(records(&db).await.is_empty());
}

// --- would it post? (design a62c9eac D1, backlog 4aac7fa7) ----------------

/// Every row a post could leave behind, and every event it could record.
async fn footprint(db: &TestDb) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in [
        "financial_facts",
        "gl_journal_entries",
        "gl_journal_lines",
        "gl_account_daily",
        "gl_periods",
        "event_outbox",
        "audit_log",
    ] {
        counts.push(
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&db.pool)
                .await
                .unwrap(),
        );
    }
    counts
}

/// Ask, and hold the asking to its promise: nothing is left behind.
async fn ask(db: &TestDb, event: &Event) -> Value {
    let before = footprint(db).await;
    let (status, body) = call_at(db, ASK, json!(event)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(footprint(db).await, before, "asking wrote something");
    serde_json::from_str(&body).unwrap()
}

/// THE CASE (backlog 4aac7fa7): money received in a locked month. Each
/// refusal the live path gives is given first, in the same words.
#[tokio::test(flavor = "multi_thread")]
async fn asking_refuses_what_the_live_path_refuses_in_its_words() {
    let db = db().await;
    refused_deposit(&db).await;
    let mut no_amount = contribution("job-no-amount", "2026-11-02", json!("0"));
    no_amount.payload["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("to_bank_cents");
    for (event, names) in [
        (
            contribution("job-locked", "2026-09-24", json!("100000")),
            "is locked",
        ),
        (no_amount, "to_bank_cents"),
        (
            contribution("job-words", "2026-11-02", json!("a lot")),
            "to_bank_cents",
        ),
        (
            contribution("job-undated", "24 September", json!("100000")),
            "24 September",
        ),
    ] {
        let answer = ask(&db, &event).await;
        assert_eq!(answer["facts"], json!([]), "{answer}");
        let refused = happen(&db, &event).await;
        assert_eq!(answer["refused"], json!(refused), "the live path's words");
        assert!(
            refused.len() == 1 && refused[0].contains(names),
            "{refused:?}"
        );
    }
}

/// What would post is named whole, then posts exactly so; asked again it
/// stands. The month asked about has no period yet, and gains none.
#[tokio::test(flavor = "multi_thread")]
async fn asking_names_the_entry_the_live_path_then_writes() {
    let db = db().await;
    let deposit = contribution("job-open", "2026-11-02", json!("100000"));
    let answer = ask(&db, &deposit).await;
    assert_eq!(answer["refused"], json!([]));
    assert_eq!(answer["facts"][0]["standing"], json!(false));
    assert_eq!(answer["facts"][0]["happened_on"], json!("2026-11-02"));

    assert!(happen(&db, &deposit).await.is_empty());
    let posted: Vec<Value> = lines(&db)
        .await
        .into_iter()
        .map(|(_, _, _, account_code, debit_cents, credit_cents)| {
            json!({"account_code": account_code, "debit_cents": debit_cents, "credit_cents": credit_cents})
        })
        .collect();
    assert!(!posted.is_empty());
    assert_eq!(answer["facts"][0]["lines"], json!(posted));
    assert_eq!(answer["facts"][0]["fact_id"], json!(facts(&db).await[0].0));

    let again = ask(&db, &deposit).await;
    assert_eq!(again["facts"][0]["standing"], json!(true));
    assert_eq!(again["facts"][0]["lines"], json!(posted));

    // An event no rule projects posts nothing and is refused nothing.
    let mut other = deposit;
    other.payload["spec_slug"] = json!("thank");
    assert_eq!(ask(&db, &other).await, json!({"facts": [], "refused": []}));
}

/// A check that could not be made is an error, never a yes or a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn asking_a_dark_database_is_an_error() {
    let db = db().await;
    let deposit = contribution("job-dark", "2026-11-02", json!("100000"));
    db.pool.close().await;
    let (status, body) = call_at(&db, ASK, json!(deposit)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
}
