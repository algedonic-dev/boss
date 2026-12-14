//! A fiscal year closes only on a reviewed packet, and posts exactly what
//! that packet previewed (design c2820008 D5, David 2026-10-31; backlog
//! d1ba720a).
//!
//! Measured at origin/main f9c5e319 (triage run 075e6919, 2026-12-05):
//! `POST /api/ledger/periods/{id}/close` asked policy for Close on
//! `ledger-period` and nothing else, then posted the year's closing
//! entries to retained earnings, wrote off WIP and locked the year. A
//! grant says who MAY write; design 98781bb9 says it is not the approval,
//! and D5 asks that the retained-earnings and WIP entries be previewed on
//! the packet before they post. So the close now reads the founder's
//! signed decision through the same port the month reopening reads
//! (`ReopenApprovals`), and that decision names the digest of one
//! preview: `GET /api/ledger/periods/{id}/close-preview` answers the
//! figures and the digest and writes nothing, and the close recomputes
//! both under the year's row lock and refuses when they differ.
//!
//! The last test is backlog 4371f91e (review F6 of ab273923): a year
//! close does not lock its months and posting checks only the month, so
//! a reviewed month reopening inside a closed year let new postings land
//! in a year whose closing entries were already posted.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::job::Step;
use boss_ledger::http::{LedgerApiState, router, router_with};
use boss_testing::TestDb;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

#[allow(dead_code)]
#[path = "support/reopening.rs"]
mod reopening;
#[allow(dead_code)]
#[path = "support/year_close.rs"]
mod year_close;

fn state(db: &TestDb) -> LedgerApiState {
    LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: Arc::new(boss_policy_client::PermissivePolicyClient),
    }
}

/// The production shape: the approval reader wired, answering `step`.
fn reviewed_app(db: &TestDb, step: Step) -> Router {
    router_with(
        state(db),
        Arc::new(boss_ledger::financial_accounts::InMemoryFinancialAccounts::default()),
        Arc::new(reopening::Memory(step)),
    )
}

async fn call(app: Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let user = json!({
        "id": "emp-cfo",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "finance",
    });
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-boss-user", user.to_string());
    let req = match body {
        Some(b) => req.body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    };
    let resp = app.oneshot(req.unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, parsed)
}

async fn create_year(db: &TestDb, year: i32) -> String {
    let (status, body) = call(
        router(state(db)),
        "POST",
        "/api/ledger/periods",
        Some(json!({"year": year})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create period: {body}");
    body["id"].as_str().expect("period id").to_string()
}

async fn book(db: &TestDb, on: &str, debit: &str, credit: &str, cents: i64) {
    let body = json!({
        "posted_on": on,
        "lines": [
            {"account_code": debit, "debit_cents": cents},
            {"account_code": credit, "credit_cents": cents},
        ],
    });
    let (status, resp) = call(
        router(state(db)),
        "POST",
        "/api/ledger/journal-entries",
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "book: {resp}");
}

async fn preview(db: &TestDb, year: &str, query: &str) -> Value {
    let (status, body) = call(
        router(state(db)),
        "GET",
        &format!("/api/ledger/periods/{year}/close-preview{query}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview: {body}");
    body
}

async fn year_status(db: &TestDb, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM gl_periods WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

async fn closing_facts(db: &TestDb) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM financial_facts WHERE kind = 'finance.period.closed' ORDER BY recorded_at",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

/// A body naming no packet is refused, and nothing is posted or locked.
#[tokio::test(flavor = "multi_thread")]
async fn a_year_close_without_a_reviewed_packet_posts_nothing() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2093).await;
    book(&db, "2093-06-15", "1000", "4100", 5_000).await;
    let (status, body) = call(
        router(state(&db)),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("approval"), "{body}");
    assert_eq!(year_status(&db, &year).await, "open");
    assert!(closing_facts(&db).await.is_empty());
}

/// The preview is a read: it answers the figures and their digest and
/// leaves the year open with nothing posted.
#[tokio::test(flavor = "multi_thread")]
async fn the_preview_answers_the_closing_figures_and_writes_nothing() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2092).await;
    book(&db, "2092-03-10", "1000", "4100", 7_000).await;
    book(&db, "2092-04-10", "6200", "1000", 2_000).await;
    let shown = preview(&db, &year, "").await;
    assert_eq!(shown["period_id"], json!(year), "{shown}");
    assert_eq!(shown["retained_earnings_account"], "3000", "{shown}");
    assert_eq!(shown["wip_account"], "1310", "{shown}");
    assert_eq!(shown["revenue_closed_cents"], 7_000, "{shown}");
    assert_eq!(shown["expense_closed_cents"], 2_000, "{shown}");
    assert_eq!(shown["net_income_cents"], 5_000, "{shown}");
    assert_eq!(shown["wip_variance_cents"], 0, "{shown}");
    assert!(
        shown["preview_digest"]
            .as_str()
            .is_some_and(|d| d.starts_with("sha256:")),
        "{shown}"
    );
    assert_eq!(
        preview(&db, &year, "").await["preview_digest"],
        shown["preview_digest"],
        "the same books preview to the same digest"
    );
    assert_eq!(year_status(&db, &year).await, "open");
    assert!(closing_facts(&db).await.is_empty());
}

/// The protocol's path: preview, the founder signs that preview, the
/// close posts it and records which packet approved it.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_preview_closes_the_year_and_the_fact_names_its_approval() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2091).await;
    book(&db, "2091-06-15", "1000", "4100", 5_000).await;
    let shown = preview(&db, &year, "").await;
    let step = year_close::decision(&shown);
    let (status, body) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&step, json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["net_income_cents"], shown["net_income_cents"]);
    assert_eq!(year_status(&db, &year).await, "locked");
    let facts = closing_facts(&db).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    let approval = &facts[0]["approval"];
    assert_eq!(approval["preview_digest"], shown["preview_digest"]);
    assert_eq!(approval["approver"], "emp-founder");
    assert_eq!(approval["job"], json!(step.job_id.inner().as_uuid()));
    assert_eq!(approval["step"], json!(step.id.inner().as_uuid()));
}

/// The books moved after the founder signed: the decision approved
/// figures the close would no longer post, so it is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_preview_of_other_books_is_refused() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2090).await;
    book(&db, "2090-06-15", "1000", "4100", 5_000).await;
    let step = year_close::decision(&preview(&db, &year, "").await);
    book(&db, "2090-07-15", "1000", "4100", 1_000).await;
    let (status, body) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&step, json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(year_status(&db, &year).await, "open");
    assert!(closing_facts(&db).await.is_empty());
}

/// The body may still name the accounts, but they are part of what was
/// previewed: a close onto accounts the founder did not see is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_onto_accounts_the_preview_did_not_name_is_refused() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2089).await;
    book(&db, "2089-06-15", "1000", "4100", 5_000).await;
    let step = year_close::decision(&preview(&db, &year, "").await);
    let (status, body) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(
            &step,
            json!({"retained_earnings_account": "3100"}),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(year_status(&db, &year).await, "open");
}

/// A sign-off on a month reopening is not a sign-off on a year close,
/// even one naming this year and this digest.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_decision_for_another_operation_is_refused() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2088).await;
    book(&db, "2088-06-15", "1000", "4100", 5_000).await;
    let mut step = year_close::decision(&preview(&db, &year, "").await);
    step.metadata["operation"] = json!("ledger-period-reopen");
    let (status, body) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&step, json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(year_status(&db, &year).await, "open");
}

/// Backlog 4371f91e: a locked month inside a closed year stays locked,
/// whatever the reopening request says. Reopening the year itself stays
/// refused (design c2820008 Q1), so reopening one of its months is too.
#[tokio::test(flavor = "multi_thread")]
async fn a_month_inside_a_closed_year_does_not_reopen() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2087).await;
    book(&db, "2087-06-15", "1000", "4100", 5_000).await;
    let june: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM gl_periods WHERE kind = 'month' AND starts_on = '2087-06-01'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "ledger",
        boss_core::actor::ActorId::Automation("test".into()),
    );
    boss_ledger::periods::lock_period(&db.pool, june, "emp-founder", &stamp, "test")
        .await
        .unwrap();
    let close = year_close::decision(&preview(&db, &year, "").await);
    let (status, body) = call(
        reviewed_app(&db, close.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&close, json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "close: {body}");

    let month = boss_ledger::periods::list_periods(&db.pool)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.id == june)
        .unwrap();
    let (request, reopen) = reopening::decision(&month);
    let (status, body) = call(
        reviewed_app(&db, reopen),
        "POST",
        &format!("/api/ledger/periods/{june}/unlock"),
        Some(serde_json::to_value(&request).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("closed fiscal year"), "{body}");
    assert_eq!(year_status(&db, &june.to_string()).await, "locked");
}

/// Review B1 of car 84767b8b (run 68d8a978): the month door locked a
/// year. One Close-grant `POST /lock` on a year answered 200, after
/// which `/close` with no packet answered "already closed", no closing
/// entry was ever posted, and every month of that year refused its
/// reviewed reopening — the state D5 says only the founder's reviewed
/// close may reach, with no door back out. A year is never sent to
/// /lock, as a month is never sent to /close: the refusal leaves the
/// year open, writes no lock event, and the reviewed close still runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_year_does_not_lock_through_the_month_door() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2086).await;
    book(&db, "2086-06-15", "1000", "4100", 5_000).await;
    let (status, body) = call(
        router(state(&db)),
        "POST",
        &format!("/api/ledger/periods/{year}/lock"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("/close"), "{body}");
    assert_eq!(year_status(&db, &year).await, "open");
    let locks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM event_outbox WHERE kind = 'ledger.period.locked' \
         AND payload->>'period_id' = $1",
    )
    .bind(&year)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(locks, 0, "a refused lock records no lock event");

    let (status, body) = call(
        router(state(&db)),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no packet: {body}");
    assert!(closing_facts(&db).await.is_empty());

    let step = year_close::decision(&preview(&db, &year, "").await);
    let (status, body) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&step, json!({}))),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the reviewed close still runs: {body}"
    );
    assert_eq!(closing_facts(&db).await.len(), 1);
}

/// Review N2 of car 84767b8b: a retry of a close that already ran writes
/// nothing and reads no approval, so it needs no body either. It
/// answered 400 because the body was demanded before the year was read.
#[tokio::test(flavor = "multi_thread")]
async fn a_bodyless_retry_of_a_closed_year_answers_already_closed() {
    let db = TestDb::new().await;
    let year = create_year(&db, 2085).await;
    book(&db, "2085-06-15", "1000", "4100", 5_000).await;
    let step = year_close::decision(&preview(&db, &year, "").await);
    let (status, closed) = call(
        reviewed_app(&db, step.clone()),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        Some(year_close::naming(&step, json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "close: {closed}");
    let (status, body) = call(
        router(state(&db)),
        "POST",
        &format!("/api/ledger/periods/{year}/close"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["note"], "already closed", "{body}");
    assert_eq!(body["checksum"], closed["checksum"], "{body}");
    assert_eq!(closing_facts(&db).await.len(), 1);
}
