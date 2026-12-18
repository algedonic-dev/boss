//! The audited door that retires a fact the log projects when it has no
//! row and can never post (backlog 4e87172f, design fcd30538 Q1).
//!
//! The shape it answers, measured on the nightly deep replay check every
//! night from 2026-12-02 to 2026-12-14: a `receive-a-sponsorship`
//! recognize step completed with no amount on it (job eac2405c). The live
//! projector rolled the fact back with the entry it could not post
//! (`live_facts::record_and_post`), the facts rebuild records the fact
//! alone, and the check reads `only-in-replay` for it. The supersede door
//! answers NotFound, because there is no row to mark. The retire door
//! inserts the row already retired and writes the `ledger.fact.superseded`
//! a rebuild replays, so live and rebuilt agree, and a month reopened to
//! book the money by hand can be checked again.

use boss_core::actor::ActorId;
use boss_core::event::Event;
use boss_core::publisher::EventStamp;
use boss_ledger::live_facts::project_live_event;
use boss_ledger::periods::{list_periods, lock_period, unlock_period};
use boss_ledger::rebuild_facts::ProjectionRules;
use boss_ledger::supersede::{
    RetireOutcome, RetireRefusal, RetireUnpostableRequest, retire_unpostable,
};
use boss_ledger::{
    FactDivergence, FactRef, FactWrite, LedgerError, post_fact_in_tx, record_fact_in_tx,
    replay_check_from_audit_log,
};
use boss_testing::TestDb;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

#[allow(dead_code)]
#[path = "support/reopening.rs"]
mod reopening;

const SPONSORSHIP: &str = "finance.sponsorship.received";

async fn publish_rules(db: &TestDb) {
    sqlx::query(
        "INSERT INTO gl_posting_rules (fact_kind, version, lines, basis, source) \
         VALUES ('finance.sponsorship.received', 1, $1, 'cash', 'tenant:algedonic')",
    )
    .bind(json!([
        {"account_code": "1010", "side": "debit",  "amount_path": "/metadata/amount_cents", "memo": "Sponsorship {/job_id}"},
        {"account_code": "4100", "side": "credit", "amount_path": "/metadata/amount_cents"},
    ]))
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO gl_fact_projection_rules \
            (event_kind, fact_kind, source_table, source_id_path, happened_on_path, when_filter) \
         VALUES ('step.done.task', 'finance.sponsorship.received', 'jobs', '/job_id', '/completed_on', $1)",
    )
    .bind(json!({"/workflow_kind": "receive-a-sponsorship", "/spec_slug": "recognize"}))
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn db() -> TestDb {
    let db = TestDb::new().await;
    publish_rules(&db).await;
    db
}

/// A recognize step's completion; `metadata` is what the step carried.
fn recognize(job_id: &str, day: &str, metadata: Value) -> Event {
    let ts: DateTime<Utc> = format!("{day}T03:18:00Z").parse().unwrap();
    Event::new(
        "jobs",
        "step.done.task",
        json!({
            "job_id": job_id, "step_id": Uuid::new_v4().to_string(), "kind": "task",
            "workflow_kind": "receive-a-sponsorship", "spec_slug": "recognize",
            "completed_on": day, "metadata": metadata, "_actor": "agent-claude",
        }),
        ts,
    )
}

fn funded() -> Value {
    json!({"amount_cents": "100"})
}

/// The October event: the step carried a note and no amount.
fn amountless() -> Value {
    json!({"journal_entry_id": "projected from this step"})
}

/// The relay's audit row for an event, then what the live projector
/// does with the delivery — production's two halves.
async fn happen(db: &TestDb, event: &Event) {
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
    let mut tx = db.pool.begin().await.unwrap();
    let rules = ProjectionRules::load_in_tx(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    project_live_event(&db.pool, &rules, event).await;
}

fn stamp() -> EventStamp {
    EventStamp::new("ledger", ActorId::Automation("test".into())).with_timestamp(Utc::now())
}

fn request(event: &Event, job_id: &str, reason: &str) -> RetireUnpostableRequest {
    RetireUnpostableRequest {
        event_id: event.id,
        kind: SPONSORSHIP.into(),
        source_table: "jobs".into(),
        source_id: job_id.into(),
        reason: reason.into(),
    }
}

const REASON: &str = "recognize completed with no amount; booked by a manual entry";

/// Every fact row of the kind, with its retirement, as text.
async fn facts(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT source_id || ' ' || COALESCE(supersede_reason, 'live') FROM financial_facts \
         WHERE kind = 'finance.sponsorship.received' ORDER BY source_id",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// The supersede events staged, relayed or not: the relay stamps an
/// outbox row delivered and keeps it.
async fn superseded_events(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox WHERE kind = 'ledger.fact.superseded'")
        .fetch_one(&db.pool)
        .await
        .unwrap()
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

async fn october(db: &TestDb) -> boss_ledger::periods::Period {
    list_periods(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.kind == "month" && p.starts_on.to_string() == "2026-10-01")
        .expect("October exists: the funded sponsorship posted in it")
}

async fn lock_october(db: &TestDb) {
    lock_period(
        &db.pool,
        october(db).await.id,
        "emp-founder",
        &stamp(),
        "test",
    )
    .await
    .unwrap();
    drain(db).await;
}

/// Reopen October through the reviewed door the operator will use.
async fn unlock_october(db: &TestDb) {
    let period = october(db).await;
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

/// The money booked by hand, as `POST /api/ledger/journal-entries`
/// leaves it: the fact, its entry and its event.
async fn manual_entry(db: &TestDb, day: &str, cents: i64) {
    let entry_id = Uuid::new_v4().to_string();
    let payload = json!({
        "entry_id": entry_id, "posted_on": day, "created_by": "emp-david",
        "memo": "Sponsorship eac2405c, booked by hand",
        "lines": [
            {"account_code": "1010", "debit_cents": cents, "credit_cents": 0, "memo": null},
            {"account_code": "4100", "debit_cents": 0, "credit_cents": cents, "memo": null},
        ],
    });
    let happened_on: NaiveDate = day.parse().unwrap();
    let mut tx = db.pool.begin().await.unwrap();
    let fact = record_fact_in_tx(
        &mut tx,
        FactWrite {
            kind: "finance.manual.entry",
            happened_on,
            payload: &payload,
            source_table: Some("manual_entries"),
            source_id: Some(&entry_id),
            created_by: "emp-david",
        },
    )
    .await
    .unwrap();
    post_fact_in_tx(
        &mut tx,
        &FactRef {
            id: fact.id,
            kind: "finance.manual.entry",
            happened_on,
            payload: &payload,
        },
    )
    .await
    .unwrap();
    boss_ledger::record_ledger_event_in_tx(
        &mut tx,
        &stamp(),
        "ledger.manual_entry.submitted",
        payload,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    drain(db).await;
}

/// The production shape: a funded sponsorship posted in October, the
/// amountless one that left no row, October locked.
async fn production(db: &TestDb) -> Event {
    happen(db, &recognize("job-funded", "2026-10-05", funded())).await;
    let owed = recognize("eac2405c", "2026-10-19", amountless());
    happen(db, &owed).await;
    assert_eq!(
        facts(db).await,
        ["job-funded live"],
        "the live projector rolled the amountless fact back with its entry"
    );
    lock_october(db).await;
    owed
}

#[tokio::test(flavor = "multi_thread")]
async fn it_inserts_the_row_retired_and_a_second_call_changes_nothing() {
    let db = db().await;
    let owed = production(&db).await;

    let first = retire_unpostable(&db.pool, &request(&owed, "eac2405c", REASON), &stamp())
        .await
        .unwrap();
    let RetireOutcome::Retired {
        fact_id,
        cannot_post,
    } = &first
    else {
        panic!("{first:?}");
    };
    assert_eq!(
        *fact_id,
        boss_ledger::deterministic_fact_id(SPONSORSHIP, "jobs", "eac2405c"),
        "the row a rebuild would write"
    );
    assert!(cannot_post.contains("amount"), "{cannot_post}");
    assert_eq!(
        facts(&db).await,
        [format!("eac2405c {REASON}"), "job-funded live".to_string()]
    );
    let entries: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM gl_journal_entries WHERE fact_id = $1")
            .bind(fact_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(entries, 0, "it moves no money");
    assert_eq!(superseded_events(&db).await, 1);

    let second = retire_unpostable(
        &db.pool,
        &request(&owed, "eac2405c", "another reason"),
        &stamp(),
    )
    .await
    .unwrap();
    assert_eq!(
        second,
        RetireOutcome::AlreadyRetired {
            fact_id: *fact_id,
            reason: REASON.into()
        }
    );
    assert_eq!(
        facts(&db).await,
        [format!("eac2405c {REASON}"), "job-funded live".to_string()]
    );
    assert_eq!(
        superseded_events(&db).await,
        1,
        "the second call staged nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_that_has_a_row() {
    let db = db().await;
    let funded = recognize("job-funded", "2026-10-05", funded());
    happen(&db, &funded).await;
    let outcome = retire_unpostable(&db.pool, &request(&funded, "job-funded", REASON), &stamp())
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            RetireOutcome::Refused(RetireRefusal::RowExists { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(facts(&db).await, ["job-funded live"]);
    assert_eq!(superseded_events(&db).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_the_active_rules_can_post() {
    let db = db().await;
    // The log holds a funded recognize the live projector never saw.
    let missed = recognize("job-missed", "2026-10-05", funded());
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(missed.id)
    .bind(missed.timestamp)
    .bind(&missed.source)
    .bind(&missed.kind)
    .bind(&missed.payload)
    .execute(&db.pool)
    .await
    .unwrap();
    let outcome = retire_unpostable(&db.pool, &request(&missed, "job-missed", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(outcome, RetireOutcome::Refused(RetireRefusal::CanPost));
    assert!(facts(&db).await.is_empty());
    assert_eq!(superseded_events(&db).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_no_event_projects() {
    let db = db().await;
    let owed = production(&db).await;
    // An event the log does not hold.
    let unknown = recognize("eac2405c", "2026-10-19", amountless());
    let outcome = retire_unpostable(&db.pool, &request(&unknown, "eac2405c", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(outcome, RetireOutcome::Refused(RetireRefusal::NoSuchEvent));
    // The event is in the log and projects another key.
    for (kind, table, id) in [
        (SPONSORSHIP, "jobs", "another-job"),
        (SPONSORSHIP, "invoices", "eac2405c"),
        ("finance.invoice.issued", "jobs", "eac2405c"),
    ] {
        let req = RetireUnpostableRequest {
            kind: kind.into(),
            source_table: table.into(),
            source_id: id.into(),
            ..request(&owed, "eac2405c", REASON)
        };
        let outcome = retire_unpostable(&db.pool, &req, &stamp()).await.unwrap();
        assert_eq!(
            outcome,
            RetireOutcome::Refused(RetireRefusal::NotProjected),
            "{kind} {table}/{id}"
        );
    }
    // An event in the log no rule matches: another workflow's step.
    let other = Event::new(
        "jobs",
        "step.done.task",
        json!({"job_id": "eac2405c", "workflow_kind": "close-the-month",
               "spec_slug": "recognize", "completed_on": "2026-10-19"}),
        Utc::now(),
    );
    sqlx::query(
        "INSERT INTO audit_log (event_id, timestamp, source, kind, payload) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(other.id)
    .bind(other.timestamp)
    .bind(&other.source)
    .bind(&other.kind)
    .bind(&other.payload)
    .execute(&db.pool)
    .await
    .unwrap();
    let outcome = retire_unpostable(&db.pool, &request(&other, "eac2405c", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(outcome, RetireOutcome::Refused(RetireRefusal::NotProjected));
    assert_eq!(facts(&db).await, ["job-funded live"]);
    assert_eq!(superseded_events(&db).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_an_empty_or_unbounded_reason() {
    let db = db().await;
    let owed = production(&db).await;
    for reason in ["", "   \n"] {
        let outcome = retire_unpostable(&db.pool, &request(&owed, "eac2405c", reason), &stamp())
            .await
            .unwrap();
        assert_eq!(outcome, RetireOutcome::Refused(RetireRefusal::EmptyReason));
    }
    let long = "x".repeat(boss_ledger::supersede::MAX_REASON_BYTES + 1);
    let outcome = retire_unpostable(&db.pool, &request(&owed, "eac2405c", &long), &stamp())
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            RetireOutcome::Refused(RetireRefusal::ReasonTooLong { .. })
        ),
        "{outcome:?}"
    );
    assert_eq!(facts(&db).await, ["job-funded live"]);
    assert_eq!(superseded_events(&db).await, 0);
}

/// A storage error is no verdict that the fact can never post: the rules
/// could not be read, so nothing is judged and nothing is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_storage_error_is_no_verdict() {
    let db = db().await;
    let owed = production(&db).await;
    sqlx::query("ALTER TABLE gl_posting_rules RENAME TO gl_posting_rules_unreadable")
        .execute(&db.pool)
        .await
        .unwrap();
    let outcome = retire_unpostable(&db.pool, &request(&owed, "eac2405c", REASON), &stamp()).await;
    assert!(
        matches!(outcome, Err(LedgerError::Storage(_))),
        "{outcome:?}"
    );
    assert_eq!(facts(&db).await, ["job-funded live"]);
    assert_eq!(superseded_events(&db).await, 0);
}

/// The finish line's rehearsal, in one test database: the month locked
/// with the amountless event, retire, unlock, the money booked by hand,
/// the deep check green with one open period, re-lock.
#[tokio::test(flavor = "multi_thread")]
async fn reopening_october_survives_replay_once_the_fact_is_retired() {
    let db = db().await;
    let owed = production(&db).await;

    let red = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(
        matches!(red.fact_divergences.as_slice(),
            [FactDivergence::OnlyInReplay { key, .. }] if key.2 == "eac2405c"),
        "control: production's red, {red:?}"
    );

    let outcome = retire_unpostable(&db.pool, &request(&owed, "eac2405c", REASON), &stamp())
        .await
        .unwrap();
    assert!(
        matches!(outcome, RetireOutcome::Retired { .. }),
        "{outcome:?}"
    );
    drain(&db).await;
    let locked = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(locked.is_ok(), "October still locked: {locked:?}");
    assert_eq!(locked.open_periods, 0);

    unlock_october(&db).await;
    manual_entry(&db, "2026-10-19", 100).await;
    let open = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(open.is_ok(), "{open:?}");
    assert_eq!(open.open_periods, 1);

    lock_october(&db).await;
    let relocked = replay_check_from_audit_log(&db.pool).await.unwrap();
    assert!(relocked.is_ok(), "{relocked:?}");
    assert_eq!(relocked.open_periods, 0);
}

/// The same road without the retire is red: the reopened month re-posts
/// every fact the log projects into it, and the amountless one cannot.
#[tokio::test(flavor = "multi_thread")]
async fn reopening_october_without_the_retire_is_red() {
    let db = db().await;
    production(&db).await;
    unlock_october(&db).await;
    manual_entry(&db, "2026-10-19", 100).await;
    match replay_check_from_audit_log(&db.pool).await {
        Ok(report) => assert!(!report.is_ok(), "{report:?}"),
        Err(e) => assert!(e.to_string().contains("amount"), "{e}"),
    }
}

// --- review ba72b5a9: a refusal that does not prove "never" -----------------
//
// The car's first head retired a fact on every rules' refusal but a
// storage error. Review ba72b5a9 (2026-12-15) retired a funded sponsorship
// whose posting rule was not published yet; publishing it afterwards
// posted nothing, and the deep check read green over money never booked.
// Each test below is one of its probes, asserting the refusal it asked for.

/// The sponsorship's projection rule alone: no posting rule published.
async fn projection_only(db: &TestDb) {
    publish_rules(db).await;
    sqlx::query("DELETE FROM gl_posting_rules WHERE fact_kind = 'finance.sponsorship.received'")
        .execute(&db.pool)
        .await
        .unwrap();
}

async fn publish_posting_rule(db: &TestDb, version: i32, path: &str) {
    sqlx::query(
        "INSERT INTO gl_posting_rules (fact_kind, version, lines, basis, source) \
         VALUES ('finance.sponsorship.received', $1, $2, 'cash', 'tenant:algedonic')",
    )
    .bind(version)
    .bind(json!([
        {"account_code": "1010", "side": "debit",  "amount_path": path},
        {"account_code": "4100", "side": "credit", "amount_path": path},
    ]))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// The live projector's second delivery of an event.
async fn redeliver(db: &TestDb, event: &Event) {
    let mut tx = db.pool.begin().await.unwrap();
    let rules = ProjectionRules::load_in_tx(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    project_live_event(&db.pool, &rules, event).await;
}

async fn entries(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM gl_journal_entries")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

async fn log_only(db: &TestDb, event: &Event) {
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

/// F1: "no posting rule yet" is not "never". The door refuses, naming
/// the missing rule, and publishing the rule then posts the money.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_whose_posting_rule_is_not_published_yet() {
    let db = TestDb::new().await;
    projection_only(&db).await;
    let funded = recognize("job-funded", "2026-10-05", funded());
    happen(&db, &funded).await;
    let outcome = retire_unpostable(&db.pool, &request(&funded, "job-funded", REASON), &stamp())
        .await
        .unwrap();
    let RetireOutcome::Refused(RetireRefusal::NoPostingRule { cannot_post }) = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(cannot_post.contains("no posting rule"), "{cannot_post}");
    assert!(facts(&db).await.is_empty());
    assert_eq!(superseded_events(&db).await, 0);

    publish_posting_rule(&db, 1, "/metadata/amount_cents").await;
    redeliver(&db, &funded).await;
    assert_eq!(facts(&db).await, ["job-funded live"]);
    assert_eq!(
        entries(&db).await,
        1,
        "the money posts once its rule is published"
    );
}

/// F1: a revenue category no Class declares, or one whose Class names no
/// account, is the tenant's to declare. Declaring it posts the invoice,
/// so the door refuses.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_whose_revenue_category_is_not_declared() {
    for declared_without_account in [false, true] {
        let db = TestDb::new().await;
        if declared_without_account {
            sqlx::query(
                "INSERT INTO classes (subject_kind, code, member_attribute, display_name, metadata) \
                 VALUES ('invoice', 'hosting-x', 'revenue_category', 'Hosting', '{}')",
            )
            .execute(&db.pool)
            .await
            .unwrap();
        }
        let invoice = Event::new(
            "commerce",
            "commerce.invoice.created",
            json!({"id": "inv-1", "issued_on": "2026-10-05", "amount_cents": 50000,
                   "account_id": "acct-A", "currency": "USD",
                   "line_items": [{"description": "x", "amount_cents": 50000, "category": "hosting-x"}]}),
            "2026-10-05T03:18:00Z".parse().unwrap(),
        );
        happen(&db, &invoice).await;
        let req = RetireUnpostableRequest {
            event_id: invoice.id,
            kind: "finance.invoice.issued".into(),
            source_table: "invoices".into(),
            source_id: "inv-1".into(),
            reason: REASON.into(),
        };
        let outcome = retire_unpostable(&db.pool, &req, &stamp()).await.unwrap();
        assert!(
            matches!(
                &outcome,
                RetireOutcome::Refused(RetireRefusal::NotProvenUnpostable { cannot_post })
                    if cannot_post.contains("hosting-x")
            ),
            "declared without an account: {declared_without_account}, {outcome:?}"
        );
        let retired: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM financial_facts WHERE supersede_reason IS NOT NULL",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(retired, 0);
        assert_eq!(superseded_events(&db).await, 0);
    }
}

/// F3: a published rule that reads the wrong path refuses a funded fact
/// with the same words as eac2405c. The fact carries an amount beside the
/// path the rule reads, so the door refuses and names where it is.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_that_carries_an_amount_the_rule_does_not_read() {
    let db = TestDb::new().await;
    projection_only(&db).await;
    publish_posting_rule(&db, 1, "/metadata/amount").await;
    let funded = recognize("job-funded", "2026-10-05", funded());
    happen(&db, &funded).await;
    let outcome = retire_unpostable(&db.pool, &request(&funded, "job-funded", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RetireOutcome::Refused(RetireRefusal::AmountElsewhere {
            path: "/metadata/amount".into(),
            found: vec!["/metadata/amount_cents".into()],
        })
    );
    assert!(facts(&db).await.is_empty());
    assert_eq!(superseded_events(&db).await, 0);

    // The corrected rule, as version 2, posts it.
    publish_posting_rule(&db, 2, "/metadata/amount_cents").await;
    redeliver(&db, &funded).await;
    assert_eq!(entries(&db).await, 1);
}

/// F2: the rebuild records the FIRST event in the log that projects a
/// key. Naming a later, amountless one is refused, naming the first.
#[tokio::test(flavor = "multi_thread")]
async fn it_judges_the_first_event_that_projects_the_key() {
    let db = db().await;
    let first = recognize("job-two", "2026-10-05", funded());
    let later = recognize("job-two", "2026-10-06", amountless());
    log_only(&db, &first).await;
    log_only(&db, &later).await;
    let outcome = retire_unpostable(&db.pool, &request(&later, "job-two", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RetireOutcome::Refused(RetireRefusal::NotFirstEvent { first: first.id })
    );
    assert!(facts(&db).await.is_empty());
    assert_eq!(superseded_events(&db).await, 0);
    let by_first = retire_unpostable(&db.pool, &request(&first, "job-two", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(by_first, RetireOutcome::Refused(RetireRefusal::CanPost));
}

// --- review f719f092: an amount anywhere, a funded event later ---------------
//
// Review f719f092 (2026-12-16) retired funded facts the head at 9941f75f
// judged unpostable, because it looked for an amount only in the object
// that would hold the path the rule reads. Each case below is one of its
// probes; the next rule version that reads the amount where it sits
// posts it, and no door undoes a retire, so the door refuses.

/// A posting rule whose debit and credit read different paths.
async fn publish_posting_lines(db: &TestDb, version: i32, debit: &str, credit: &str) {
    sqlx::query(
        "INSERT INTO gl_posting_rules (fact_kind, version, lines, basis, source) \
         VALUES ('finance.sponsorship.received', $1, $2, 'cash', 'tenant:algedonic')",
    )
    .bind(version)
    .bind(json!([
        {"account_code": "1010", "side": "debit",  "amount_path": debit},
        {"account_code": "4100", "side": "credit", "amount_path": credit},
    ]))
    .execute(&db.pool)
    .await
    .unwrap();
}

/// F1: an integer amount anywhere in the fact refuses the retire, wherever
/// the newest rule looks for it, and the refusal names where it is.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_a_fact_that_carries_an_amount_anywhere() {
    // (case, the step's metadata, the rule's debit path, its credit path,
    //  the pointer the refusal must name)
    let cases = [
        (
            // Live event 877b7625's shape, under a rule that moved both
            // amount paths to an object the fact does not have.
            "the deposit, its paths moved",
            json!({"to_bank_cents": "100000", "received_on": "2026-09-24"}),
            "/deposit/to_bank_cents",
            "/deposit/to_stripe_cents",
            "/metadata/to_bank_cents",
        ),
        (
            // The rule still reads the amount it carries, and adds a fee
            // line the fact lacks.
            "a fee line added",
            funded(),
            "/metadata/amount_cents",
            "/fees/wire_cents",
            "/metadata/amount_cents",
        ),
        (
            // The rule reads the top level; the amount is an integer one
            // object down.
            "the top level read",
            json!({"amount_cents": 100}),
            "/amount_cents",
            "/amount_cents",
            "/metadata/amount_cents",
        ),
        (
            // The amount is nested one object below the rule's path.
            "an amount nested",
            json!({"amount": {"cents": 100}}),
            "/metadata/amount_cents",
            "/metadata/amount_cents",
            "/metadata/amount/cents",
        ),
    ];
    for (case, metadata, debit, credit, named) in cases {
        let db = TestDb::new().await;
        projection_only(&db).await;
        publish_posting_lines(&db, 1, debit, credit).await;
        let event = recognize("job-funded", "2026-10-05", metadata);
        happen(&db, &event).await;
        let outcome = retire_unpostable(&db.pool, &request(&event, "job-funded", REASON), &stamp())
            .await
            .unwrap();
        let RetireOutcome::Refused(RetireRefusal::AmountElsewhere { found, .. }) = &outcome else {
            panic!("{case}: {outcome:?}");
        };
        assert!(found.iter().any(|p| p == named), "{case}: {found:?}");
        assert!(facts(&db).await.is_empty(), "{case}: nothing written");
        assert_eq!(superseded_events(&db).await, 0, "{case}");
    }
}

/// F1, the deposit's whole road: refused, then the rule version that reads
/// the amount where it sits posts it.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_deposit_posts_once_a_rule_reads_its_path() {
    let db = TestDb::new().await;
    projection_only(&db).await;
    publish_posting_lines(&db, 1, "/deposit/to_bank_cents", "/deposit/to_bank_cents").await;
    let deposit = recognize(
        "job-deposit",
        "2026-09-24",
        json!({"to_bank_cents": "100000", "received_on": "2026-09-24"}),
    );
    happen(&db, &deposit).await;
    let outcome = retire_unpostable(
        &db.pool,
        &request(&deposit, "job-deposit", REASON),
        &stamp(),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            outcome,
            RetireOutcome::Refused(RetireRefusal::AmountElsewhere { .. })
        ),
        "{outcome:?}"
    );
    publish_posting_lines(&db, 2, "/metadata/to_bank_cents", "/metadata/to_bank_cents").await;
    redeliver(&db, &deposit).await;
    assert_eq!(facts(&db).await, ["job-deposit live"]);
    assert_eq!(entries(&db).await, 1, "the money posts");
}

/// F3: the first event is amountless and a later one in the log carries
/// the money for the same key. Retiring the key would make the later
/// delivery post nothing, so the door refuses and names it.
#[tokio::test(flavor = "multi_thread")]
async fn it_refuses_when_a_later_event_funds_the_key() {
    let db = db().await;
    let first = recognize("job-three", "2026-10-05", amountless());
    let later = recognize("job-three", "2026-10-06", funded());
    log_only(&db, &first).await;
    log_only(&db, &later).await;
    let outcome = retire_unpostable(&db.pool, &request(&first, "job-three", REASON), &stamp())
        .await
        .unwrap();
    assert_eq!(
        outcome,
        RetireOutcome::Refused(RetireRefusal::FundedLater { later: later.id })
    );
    assert!(facts(&db).await.is_empty());
    assert_eq!(superseded_events(&db).await, 0);
    redeliver(&db, &later).await;
    assert_eq!(entries(&db).await, 1, "the later event posts the money");
}

/// A later event for the key that carries no amount either posts nothing
/// whether or not the key is retired, so it does not stand in the way;
/// nor does an event for another key.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_amountless_event_or_another_key_does_not_refuse() {
    let db = db().await;
    let first = recognize("job-four", "2026-10-05", amountless());
    log_only(&db, &first).await;
    log_only(&db, &recognize("job-four", "2026-10-06", amountless())).await;
    log_only(&db, &recognize("job-other", "2026-10-07", funded())).await;
    let outcome = retire_unpostable(&db.pool, &request(&first, "job-four", REASON), &stamp())
        .await
        .unwrap();
    assert!(
        matches!(outcome, RetireOutcome::Retired { .. }),
        "{outcome:?}"
    );
}

/// F4: the door's own HTTP answers, over the real router and database.
#[tokio::test(flavor = "multi_thread")]
async fn the_door_answers_over_http() {
    use axum::body::Body;
    use axum::http::Request;
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    use tower::ServiceExt;
    let db = db().await;
    let owed = production(&db).await;
    let ok = recognize("job-ok", "2026-10-07", funded());
    log_only(&db, &ok).await;
    let policy = FakePolicyClient::builder()
        .with_default_rules()
        .allow("finance-lead", Action::Read, Resource::ledger(), Scope::All)
        .allow(
            "finance-lead",
            Action::Update,
            Resource::ledger(),
            Scope::All,
        )
        .build();
    let app = boss_ledger::http::router(boss_ledger::http::LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        policy: std::sync::Arc::new(policy),
    });
    let long = "x".repeat(boss_ledger::supersede::MAX_REASON_BYTES + 1);
    let cases: Vec<(&str, &str, Uuid, &str, &str, u16)> = vec![
        ("reader", "smoke-tester", owed.id, "eac2405c", REASON, 403),
        (
            "auditor",
            "audit-readonly",
            owed.id,
            "eac2405c",
            REASON,
            403,
        ),
        ("empty", "finance-lead", owed.id, "eac2405c", " ", 400),
        ("long", "finance-lead", owed.id, "eac2405c", &long, 400),
        (
            "unknown event",
            "finance-lead",
            Uuid::new_v4(),
            "eac2405c",
            REASON,
            404,
        ),
        ("other key", "finance-lead", owed.id, "nope", REASON, 422),
        ("postable", "finance-lead", ok.id, "job-ok", REASON, 409),
        ("retire", "finance-lead", owed.id, "eac2405c", REASON, 200),
        ("again", "finance-lead", owed.id, "eac2405c", REASON, 409),
    ];
    let mut got = vec![];
    for (name, role, event, job, reason, want) in cases {
        let user = json!({"id": "emp-x", "role": role, "access_tier": "user",
            "territory_account_ids": [], "direct_report_ids": [], "department": "finance"});
        let body = json!({"event_id": event, "kind": SPONSORSHIP, "source_table": "jobs",
            "source_id": job, "reason": reason});
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/ledger/financial-facts/retire-unpostable")
                    .header("content-type", "application/json")
                    .header("x-boss-user", user.to_string())
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(resp.into_body())
            .await
            .unwrap()
            .to_bytes();
        got.push((
            name,
            status,
            want,
            String::from_utf8_lossy(&bytes).into_owned(),
        ));
    }
    assert!(got.iter().all(|(_, s, w, _)| s == w), "{got:#?}");
    let retired = &got.iter().find(|(n, ..)| *n == "retire").unwrap().3;
    assert!(retired.contains("\"cannot_post\""), "{retired}");
    assert_eq!(superseded_events(&db).await, 1);
}
