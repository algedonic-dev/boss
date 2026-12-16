//! HTTP-layer tests for the read-only ledger API.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_ledger::http::{LedgerApiState, router};
use boss_ledger::{FactRef, post_fact_in_tx};
use boss_testing::TestDb;
use chrono::NaiveDate;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

#[allow(dead_code)]
#[path = "support/reopening.rs"]
mod reopening;
#[allow(dead_code)]
#[path = "support/year_close.rs"]
mod year_close;

async fn seed_entry(
    db: &TestDb,
    kind: &str,
    happened_on: NaiveDate,
    payload: &Value,
    source_id: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    let mut tx = db.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO financial_facts (id, kind, happened_on, payload, source_table, source_id, created_by) \
         VALUES ($1, $2, $3, $4, 'invoices', $5, 'test')",
    )
    .bind(id)
    .bind(kind)
    .bind(happened_on)
    .bind(payload)
    .bind(source_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    post_fact_in_tx(
        &mut tx,
        &FactRef {
            id,
            kind,
            happened_on,
            payload,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

/// Seed opening cash so cash-crediting posts (payroll, bill payments,
/// tax remittance) don't trip the "1000 Cash must not go negative"
/// guard in `post_fact_in_tx`. Posts a balanced manual entry
/// DR 1000 Cash / CR 3000 Retained Earnings — the books' equivalent
/// of an opening capital injection on a fresh ledger.
async fn seed_opening_cash(db: &TestDb, cents: i64) {
    seed_entry(
        db,
        "finance.manual.entry",
        NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
        &json!({
            "lines": [
                {"account_code": "1000", "debit_cents": cents, "memo": "opening cash"},
                {"account_code": "3000", "credit_cents": cents, "memo": "opening capital"},
            ]
        }),
        "opening-cash",
    )
    .await;
}

async fn get(router: axum::Router, path: &str) -> (StatusCode, Value) {
    let resp = router
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, body)
}

#[tokio::test(flavor = "multi_thread")]
async fn health_is_ok() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn list_accounts_returns_seeded_chart() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/accounts").await;
    assert_eq!(status, StatusCode::OK);
    let accounts = body.as_array().unwrap();
    // The starter chart ships 31 active accounts. Recent additions:
    //   1010 Cash in Transit (two-phase bank settlement),
    //   2150 Payroll Liability + 6400 Payroll Taxes & Benefits (payroll),
    //   2200 Deferred Revenue (ASC 606 step 1),
    //   2300 Sales Tax Payable + 2310 Income Tax Payable (tax authorities),
    //   2320 Excise Tax Payable + 6550 Excise Tax Expense (federal beer excise),
    //   6500 Income Tax Expense (income-tax accrual),
    //   4140 Revenue — Distribution Contracts,
    //   5200 COGS — Packaging,
    //   6700 Bad Debt Expense,
    //   6900 Depreciation Expense,
    //   2110 Goods Received Not Invoiced (GR-IR capitalize-at-receive),
    //   2400 Keg Deposits Payable + 4150 Keg Deposit Forfeitures
    //     (93f936b9: full balance-sheet keg model).
    // When adding a new account, bump this count + add a presence
    // check below.
    assert_eq!(accounts.len(), 33);
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2110" && a["name"] == "Goods Received Not Invoiced"),
        "2110 GR-IR should be in the chart for capitalize-at-receive",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "1010" && a["name"] == "Cash in Transit"),
        "1010 Cash in Transit should be in the chart for the bank clearing flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2150" && a["name"] == "Payroll Liability"),
        "2150 Payroll Liability should be in the chart for the payroll flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2320" && a["name"] == "Excise Tax Payable"),
        "2320 Excise Tax Payable should be in the chart for the federal excise flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "6550" && a["name"] == "Excise Tax Expense"),
        "6550 Excise Tax Expense should be in the chart for the federal excise flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2300" && a["name"] == "Sales Tax Payable"),
        "2300 Sales Tax Payable should be in the chart for the tax-authorities flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2310" && a["name"] == "Income Tax Payable"),
        "2310 Income Tax Payable should be in the chart for the tax-authorities flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "6400" && a["name"] == "Payroll Taxes & Benefits"),
        "6400 Payroll Taxes & Benefits should be in the chart for the payroll flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "1100" && a["name"] == "Accounts Receivable"),
        "1100 A/R should be in the chart",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "2400" && a["name"] == "Keg Deposits Payable"),
        "2400 Keg Deposits Payable should be in the chart for the keg-deposit flow",
    );
    assert!(
        accounts
            .iter()
            .any(|a| a["code"] == "4150" && a["name"] == "Keg Deposit Forfeitures"),
        "4150 Keg Deposit Forfeitures should be in the chart for the keg-deposit flow",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn trial_balance_reflects_posted_entries() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    // Issue an invoice + pay it. Trial balance should show:
    //  A/R: 1000 debit, 1000 credit → balance 0
    //  Cash: 1000 debit → balance 1000
    //  Revenue Service: 1000 credit → balance 1000
    let p_issue = json!({"invoice_id": "i1", "amount_cents": 1_000, "line_items": [{"category": "taproom", "amount_cents": 1_000}]});
    let p_paid = json!({"invoice_id": "i1", "amount_cents": 1_000});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p_issue,
        "i1",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2026, 3, 20).unwrap(),
        &p_paid,
        "i1",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/trial-balance").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["balanced"], true);
    assert_eq!(body["total_debits_cents"], 2000);
    assert_eq!(body["total_credits_cents"], 2000);

    let rows = body["rows"].as_array().unwrap();
    let cash = rows.iter().find(|r| r["account_code"] == "1000").unwrap();
    assert_eq!(cash["debit_total_cents"], 1000);
    assert_eq!(cash["balance_cents"], 1000);
    let ar = rows.iter().find(|r| r["account_code"] == "1100").unwrap();
    assert_eq!(ar["debit_total_cents"], 1000);
    assert_eq!(ar["credit_total_cents"], 1000);
    assert_eq!(ar["balance_cents"], 0);
    let rev = rows.iter().find(|r| r["account_code"] == "4120").unwrap();
    assert_eq!(rev["credit_total_cents"], 1000);
    assert_eq!(rev["balance_cents"], 1000);
}

#[tokio::test(flavor = "multi_thread")]
async fn trial_balance_as_of_filters_by_date() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p1 = json!({"invoice_id": "i1", "amount_cents": 100, "line_items": [{"category": "taproom", "amount_cents": 100}]});
    let p2 = json!({"invoice_id": "i2", "amount_cents": 900, "line_items": [{"category": "taproom", "amount_cents": 900}]});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 10).unwrap(),
        &p1,
        "i1",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 4, 10).unwrap(),
        &p2,
        "i2",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    // As of end-of-March: only the $100 invoice is in scope.
    let (status, body) = get(r, "/api/ledger/trial-balance?as_of=2026-03-31").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total_debits_cents"], 100);
    assert_eq!(body["total_credits_cents"], 100);
}

#[tokio::test(flavor = "multi_thread")]
async fn entries_lookup_by_account_code() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p = json!({"invoice_id": "i1", "amount_cents": 500, "line_items": [{"category": "wholesale", "amount_cents": 500}]});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p,
        "i1",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/entries?account_code=4100").await;
    assert_eq!(status, StatusCode::OK);
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["fact_kind"], "finance.invoice.issued");
    assert_eq!(entries[0]["fact_source_id"], "i1");
}

#[tokio::test(flavor = "multi_thread")]
async fn entries_requires_account_or_fact_filter() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/entries").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, "one of account_code or fact_id is required");
}

#[tokio::test(flavor = "multi_thread")]
async fn entries_no_longer_filter_by_source_pair() {
    // The (source_table, source_id) filter was deleted with its one
    // caller, the web's loadEntryBySource (backlog 2349285d): the
    // pair is now an unknown parameter, so a query carrying only it
    // is refused exactly like an empty one.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(
        r,
        "/api/ledger/entries?source_table=invoices&source_id=i-src-1",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, "one of account_code or fact_id is required");
}

#[tokio::test(flavor = "multi_thread")]
async fn get_entry_detail_returns_lines() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p = json!({"invoice_id": "i1", "amount_cents": 500, "line_items": [{"category": "wholesale", "amount_cents": 500}]});
    let fact_id = seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p,
        "i1",
    )
    .await;

    // Resolve the entry id via the list endpoint, then fetch detail.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, list) = get(r, &format!("/api/ledger/entries?fact_id={fact_id}")).await;
    let entry_id = list[0]["id"].as_str().unwrap();

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, &format!("/api/ledger/entries/{entry_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["fact_kind"], "finance.invoice.issued");
    assert_eq!(body["fact_source_id"], "i1");
    assert_eq!(body["fact_payload"]["invoice_id"], "i1");
    let lines = body["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .any(|l| l["account_code"] == "1100" && l["debit_cents"] == 500)
    );
    assert!(
        lines
            .iter()
            .any(|l| l["account_code"] == "4100" && l["credit_cents"] == 500)
    );
}

async fn post_json(router: axum::Router, path: &str, body: Value) -> (StatusCode, Value) {
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, parsed)
}

/// `post_json`, signed by a finance controller: every ledger write door
/// names its caller and refuses an unsigned one 401 (backlog 34f0a954).
/// The routers here are permissive — which grant admits a door is
/// tests/a_ledger_write_asks_policy.rs's subject, not this file's.
async fn post_signed(router: axum::Router, path: &str, body: Value) -> (StatusCode, Value) {
    let user_json = json!({
        "id": "emp-controller",
        "role": "controller",
        "access_tier": "user",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "finance",
    })
    .to_string();
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("Content-Type", "application/json")
                .header("x-boss-user", user_json)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, parsed)
}

#[tokio::test(flavor = "multi_thread")]
async fn post_manual_entry_happy_path() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "posted_on": "2026-03-15",
            "memo": "Q1 rent accrual",
            "lines": [
                {"account_code": "6200", "debit_cents": 250_000, "memo": "April rent"},
                {"account_code": "2100", "credit_cents": 250_000},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert!(body["fact_id"].as_str().is_some());
    assert!(body["entry_id"].as_str().is_some());
    assert_eq!(body["posted_on"], "2026-03-15");

    // The fact landed as kind=finance.manual.entry, authored by the
    // signed caller (backlog 7bf42e2b; pinned in
    // tests/a_ledger_write_is_authored_by_its_signer.rs).
    let (kind, created_by): (String, String) = sqlx::query_as(
        "SELECT kind, created_by FROM financial_facts \
         WHERE id = $1::uuid",
    )
    .bind(body["fact_id"].as_str().unwrap())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(kind, "finance.manual.entry");
    assert_eq!(created_by, "emp-controller");

    // And the lines projected into the GL with the right codes + amounts.
    let lines: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT a.code, l.debit_cents, l.credit_cents \
         FROM gl_journal_lines l \
         JOIN gl_accounts a ON a.id = l.account_id \
         WHERE l.journal_entry_id = $1::uuid \
         ORDER BY l.sort_order",
    )
    .bind(body["entry_id"].as_str().unwrap())
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], ("6200".to_string(), 250_000i64, 0i64));
    assert_eq!(lines[1], ("2100".to_string(), 0i64, 250_000i64));
}

#[tokio::test(flavor = "multi_thread")]
async fn post_manual_entry_rejects_unbalanced() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "lines": [
                {"account_code": "6200", "debit_cents": 100},
                {"account_code": "2100", "credit_cents": 99},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn post_manual_entry_rejects_unknown_account() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "lines": [
                {"account_code": "9999", "debit_cents": 100},
                {"account_code": "2100", "credit_cents": 100},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn post_manual_entry_rejects_locked_period() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;

    // Lock January 2026 up-front so the manual entry dated inside it
    // must be rejected. boss_ledger::periods exposes the lock helper.
    let jan_period_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO gl_periods (id, kind, starts_on, ends_on, status) \
         VALUES ($1, 'month', '2026-01-01', '2026-01-31', 'open')",
    )
    .bind(jan_period_id)
    .execute(&db.pool)
    .await
    .unwrap();
    let stamp = boss_core::publisher::EventStamp::new(
        "ledger",
        boss_core::actor::ActorId::Automation("test".into()),
    )
    .with_timestamp(chrono::Utc::now());
    boss_ledger::periods::lock_period(&db.pool, jan_period_id, "test", &stamp, "test")
        .await
        .unwrap();

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "posted_on": "2026-01-15",
            "lines": [
                {"account_code": "6200", "debit_cents": 100},
                {"account_code": "2100", "credit_cents": 100},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// -------------------------------------------------------------------------
// Cash flow statement (indirect method)
// -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cash_flow_unpaid_invoice_produces_no_operating_cash() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    // Issue a service invoice but don't collect it. Revenue is
    // recognized (net_income = +1000), but no cash moves (the JE is
    // DR 1100 AR / CR revenue — nothing touches the cash pool), so
    // the cash-movement statement reports cash_from_operations = 0
    // and the Cash balance is unchanged → reconciliation_gap = 0.
    let payload = json!({
        "invoice_id": "cfo-1",
        "amount_cents": 1_000,
        "line_items": [{"category": "taproom", "amount_cents": 1_000}],
    });
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &payload,
        "cfo-1",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/cash-flow?from=2026-03-01&to=2026-03-31").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["net_income_cents"], 1000);
    // No cash JE for an uncollected invoice → zero operating cash.
    assert_eq!(body["cash_from_operations_cents"], 0);
    assert_eq!(body["net_change_in_cash_cents"], 0);
    assert_eq!(body["reconciled"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn cash_flow_paid_invoice_shows_cash_delta() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p_issue = json!({
        "invoice_id": "cfo-2",
        "amount_cents": 1_000,
        "line_items": [{"category": "taproom", "amount_cents": 1_000}],
    });
    let p_paid = json!({"invoice_id": "cfo-2", "amount_cents": 1_000});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 10).unwrap(),
        &p_issue,
        "cfo-2",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2026, 3, 20).unwrap(),
        &p_paid,
        "cfo-2",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/cash-flow?from=2026-03-01&to=2026-03-31").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["net_income_cents"], 1000);
    assert_eq!(body["cash_from_operations_cents"], 1000);
    assert_eq!(body["cash_from_investing_cents"], 0);
    assert_eq!(body["cash_from_financing_cents"], 0);
    assert_eq!(body["net_change_in_cash_cents"], 1000);
    assert_eq!(
        body["cash_end_cents"].as_i64().unwrap() - body["cash_start_cents"].as_i64().unwrap(),
        1000
    );
    assert_eq!(body["reconciled"], true);
}

// -------------------------------------------------------------------------
// Cash flow statement (direct method, ?method=direct)
// -------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn cash_flow_direct_sums_buckets_and_reconciles_against_cash_pool() {
    // Seed one fact per cash-event kind, then assert the direct
    // statement's four buckets AND the structural invariant: the
    // direct method's net_change_in_cash reconciles against the GL
    // cash-pool (1000 + 1010) delta over the same window.
    //
    //   payment.received  amount 10_000  → DR 1010 / CR 1100   pool +10_000
    //   payment.settled   amount 10_000  → DR 1000 / CR 1010   pool   0 (internal sweep)
    //   bill.paid         amount  3_000  → DR 2100 / CR 1000   pool  -3_000
    //   payroll.run       net     4_000  → CR 1000 (net)       pool  -4_000
    //   tax.remitted      amount  2_000  → DR 2300 / CR 1000   pool  -2_000
    //
    // Direct net change = 10_000 − 3_000 − 4_000 − 2_000 = +1_000.
    // GL cash-pool delta = +10_000 − 3_000 − 4_000 − 2_000 = +1_000.
    // → reconciled, gap = 0.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let d = |day: u32| NaiveDate::from_ymd_opt(2026, 4, day).unwrap();

    seed_entry(
        &db,
        "finance.payment.received",
        d(5),
        &json!({"invoice_id": "dcf-1", "amount_cents": 10_000}),
        "dcf-recv-1",
    )
    .await;
    seed_entry(
        &db,
        "finance.payment.settled",
        d(7),
        &json!({"settlement_id": "dcf-set-1", "amount_cents": 10_000}),
        "dcf-set-1",
    )
    .await;
    seed_entry(
        &db,
        "finance.bill.paid",
        d(10),
        &json!({"vendor_invoice_id": "dcf-bill-1", "amount_cents": 3_000}),
        "dcf-bill-1",
    )
    .await;
    seed_entry(
        &db,
        "finance.payroll.run",
        d(12),
        &json!({
            "run_id": "dcf-pr-1",
            "gross_cents": 5_000,
            "withheld_cents": 1_000,
            "employer_tax_cents": 0,
            "net_cents": 4_000,
            "employee_count": 1,
        }),
        "dcf-pr-1",
    )
    .await;
    seed_entry(
        &db,
        "finance.tax.remitted",
        d(15),
        &json!({
            "filing_id": "dcf-tf-1",
            "kind": "sales",
            "jurisdiction": "US-CA",
            "liability_account": "2300",
            "amount_cents": 2_000,
        }),
        "dcf-tf-1",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(
        r,
        "/api/ledger/cash-flow?method=direct&from=2026-04-01&to=2026-04-30",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["method"], "direct");
    assert_eq!(body["cash_in_from_customers_cents"], 10_000);
    assert_eq!(body["cash_out_to_vendors_cents"], 3_000);
    assert_eq!(body["cash_out_to_employees_cents"], 4_000);
    assert_eq!(body["cash_out_to_authorities_cents"], 2_000);
    assert_eq!(body["net_change_in_cash_cents"], 1_000);

    // Structural invariant: direct net change reconciles against the
    // GL cash-pool (1000 + 1010) net delta over the same window.
    assert_eq!(body["gl_cash_pool_delta_cents"], 1_000);
    assert_eq!(body["reconciliation_gap_cents"], 0);
    assert_eq!(body["reconciled"], true);
    // 1010 fully swept to 1000 → 1000-only delta equals the pool delta.
    assert_eq!(body["gl_cash_1000_delta_cents"], 1_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn cash_flow_direct_empty_period_returns_zeros() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(
        r,
        "/api/ledger/cash-flow?method=direct&from=2026-01-01&to=2026-01-31",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["method"], "direct");
    assert_eq!(body["cash_in_from_customers_cents"], 0);
    assert_eq!(body["cash_out_to_vendors_cents"], 0);
    assert_eq!(body["cash_out_to_employees_cents"], 0);
    assert_eq!(body["cash_out_to_authorities_cents"], 0);
    assert_eq!(body["net_change_in_cash_cents"], 0);
    assert_eq!(body["reconciled"], true);
}

async fn seed_invoice(db: &TestDb, invoice_id: &str, amount_cents: i64) {
    sqlx::query(
        "INSERT INTO invoices (id, account_id, issued_on, due_on, status, amount_cents, currency) \
         VALUES ($1, 'prac-1', '2026-03-15', '2026-04-14', 'outstanding', $2, 'USD') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(invoice_id)
    .bind(amount_cents)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn bank_settlement_create_and_settle_round_trip() {
    // The two-phase bank clearing path: POST a settlement to post
    // finance.payment.received (DR 1010 / CR 1100), then POST /settle
    // to post finance.payment.settled (DR 1000 / CR 1010). After both,
    // the trial balance shows Cash +amount, A/R -amount, Cash in Transit 0.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    // A/R needs a prior credit so it can drop — seed an invoice-issued fact.
    let p_issue = json!({
        "invoice_id": "inv-bank-1",
        "amount_cents": 5_000,
        "line_items": [{"category": "taproom", "amount_cents": 5_000}],
    });
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p_issue,
        "inv-bank-1",
    )
    .await;
    seed_invoice(&db, "inv-bank-1", 5_000).await;

    let r1 = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r1,
        "/api/ledger/bank-settlements",
        json!({
            "id": "set-1",
            "invoice_id": "inv-bank-1",
            "account_id": "prac-1",
            "amount_cents": 5_000,
            "currency": "USD",
            "received_on": "2026-03-20",
            "bank_provider": "chase",
            "payment_method": "ach",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "pending");
    assert_eq!(body["expected_settle_on"], "2026-03-21");

    // Trial balance: A/R drained into Cash in Transit, Cash untouched.
    let r2 = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r2, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("1010")["balance_cents"], 5_000);
    assert_eq!(row("1100")["balance_cents"], 0);
    assert_eq!(row("1000")["balance_cents"], 0);

    // Now settle.
    let r3 = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r3,
        "/api/ledger/bank-settlements/set-1/settle",
        json!({"settled_on": "2026-03-22"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "settled");
    assert_eq!(body["settled_on"], "2026-03-22");

    // Trial balance: Cash in Transit zeros out, Cash sees the gain.
    let r4 = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r4, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("1010")["balance_cents"], 0);
    assert_eq!(row("1000")["balance_cents"], 5_000);
    assert_eq!(row("1100")["balance_cents"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn bank_settlement_sweep_settles_only_due_rows() {
    // Two pending rows: one due today, one due tomorrow. Sweep with
    // as_of=today picks up only the first.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    for (inv_id, set_id) in [("inv-s1", "set-today"), ("inv-s2", "set-tomorrow")] {
        let p_issue = json!({
            "invoice_id": inv_id,
            "amount_cents": 1_000,
            "line_items": [{"category": "taproom", "amount_cents": 1_000}],
        });
        seed_entry(
            &db,
            "finance.invoice.issued",
            NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
            &p_issue,
            inv_id,
        )
        .await;
        seed_invoice(&db, inv_id, 1_000).await;
        let r = router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        });
        // set-today → expected_settle_on = 2026-03-20 (ach default = +1 day)
        // set-tomorrow → expected_settle_on = 2026-03-21
        let received = if set_id == "set-today" {
            "2026-03-19"
        } else {
            "2026-03-20"
        };
        let (status, _) = post_signed(
            r,
            "/api/ledger/bank-settlements",
            json!({
                "id": set_id,
                "invoice_id": inv_id,
                "account_id": "prac-1",
                "amount_cents": 1_000,
                "currency": "USD",
                "received_on": received,
                "bank_provider": "chase",
                "payment_method": "ach",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/bank-settlements/sweep?as_of=2026-03-20",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["swept"], 1);
    assert_eq!(body["ids"][0], "set-today");

    // Only the first row flipped.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, list) = get(r, "/api/ledger/bank-settlements").await;
    let rows = list.as_array().unwrap();
    let by_id = |id: &str| rows.iter().find(|r| r["id"] == id).cloned().unwrap();
    assert_eq!(by_id("set-today")["status"], "settled");
    assert_eq!(by_id("set-tomorrow")["status"], "pending");
}

#[tokio::test(flavor = "multi_thread")]
async fn bank_settlement_create_is_idempotent_on_id() {
    // Re-POST with the same id must not create a second fact or a second
    // journal entry.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p_issue = json!({
        "invoice_id": "inv-idem",
        "amount_cents": 2_000,
        "line_items": [{"category": "taproom", "amount_cents": 2_000}],
    });
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p_issue,
        "inv-idem",
    )
    .await;
    seed_invoice(&db, "inv-idem", 2_000).await;

    for _ in 0..2 {
        let r = router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        });
        let (status, _) = post_signed(
            r,
            "/api/ledger/bank-settlements",
            json!({
                "id": "set-dup",
                "invoice_id": "inv-idem",
                "account_id": "prac-1",
                "amount_cents": 2_000,
                "currency": "USD",
                "received_on": "2026-03-20",
                "bank_provider": "chase",
                "payment_method": "ach",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (n_facts,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM financial_facts \
         WHERE kind = 'finance.payment.received' AND source_id = 'set-dup'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n_facts, 1, "duplicate POSTs must collapse to one fact");

    // Trial balance unchanged from single post — only $20 moved into 1010.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let cash_in_transit = rows.iter().find(|r| r["account_code"] == "1010").unwrap();
    assert_eq!(cash_in_transit["balance_cents"], 2_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn cash_flow_empty_period_returns_zeros() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/cash-flow?from=2026-01-01&to=2026-01-31").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["net_income_cents"], 0);
    assert_eq!(body["cash_from_operations_cents"], 0);
    assert_eq!(body["net_change_in_cash_cents"], 0);
    assert_eq!(body["reconciled"], true);
    assert!(
        body["working_capital_adjustments"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

async fn seed_employee(db: &TestDb, id: &str, department: &str, role: &str) {
    sqlx::query(
        "INSERT INTO locations (id, name, kind, timezone) \
         VALUES ('loc-hq', 'HQ', 'hq', 'UTC') \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO employees \
            (id, name, email, role, department, hire_date, location, \
             employment_type, status) \
         VALUES ($1, $2, $3, $4, $5, '2025-01-01', 'loc-hq', 'full-time', 'active') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(format!("Test {id}"))
    .bind(format!("{id}@example.com"))
    .bind(role)
    .bind(department)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn payroll_run_posts_compound_journal_entry() {
    // Three employees, gross = 12,000 / withholding = 2,600 / employer
    // tax = 1,100. Net = 9,400. Journal entry should post:
    //   DR 6100  12,000 (gross)
    //   DR 6400   1,100 (employer tax)
    //   CR 2150   3,700 (withheld + employer tax)
    //   CR 1000   9,400 (net)
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 1_000_000).await;
    for (id, dept, role) in [
        ("emp-pay-1", "sales", "sales-rep"),
        ("emp-pay-2", "service", "service-tech"),
        ("emp-pay-3", "finance", "controller"),
    ] {
        seed_employee(&db, id, dept, role).await;
    }

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/payroll-runs",
        json!({
            "id": "pr-2026-04-15",
            "run_date": "2026-04-15",
            "period_start": "2026-04-01",
            "period_end": "2026-04-14",
            "employer_tax_cents": 110_000,
            "provider": "adp",
            "lines": [
                {"employee_id": "emp-pay-1", "gross_cents": 500_000, "withheld_cents": 110_000, "net_cents": 390_000, "department": "sales", "role": "sales-rep"},
                {"employee_id": "emp-pay-2", "gross_cents": 400_000, "withheld_cents":  85_000, "net_cents": 315_000, "department": "service", "role": "service-tech"},
                {"employee_id": "emp-pay-3", "gross_cents": 300_000, "withheld_cents":  65_000, "net_cents": 235_000, "department": "finance", "role": "controller"},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["status"], "posted");
    assert_eq!(body["gross_cents"], 1_200_000);
    assert_eq!(body["withheld_cents"], 260_000);
    assert_eq!(body["employer_tax_cents"], 110_000);
    assert_eq!(body["net_cents"], 940_000);
    assert_eq!(body["employee_count"], 3);

    // Trial balance: the compound entry landed against all four accounts.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("6100")["balance_cents"], 1_200_000);
    assert_eq!(row("6400")["balance_cents"], 110_000);
    assert_eq!(row("2150")["balance_cents"], 370_000);
    // Cash: 1,000,000 opening − 940,000 net payroll credit = 60,000.
    // (1000 is debit-normal; the payroll net is a credit reducing cash.)
    assert_eq!(row("1000")["balance_cents"], 60_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn payroll_run_is_idempotent_on_id() {
    // Re-POST the same run id; the second call returns the existing
    // row without posting a second journal entry or inserting a
    // duplicate fact.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 1_000_000).await;
    seed_employee(&db, "emp-idem-1", "finance", "controller").await;
    let body = json!({
        "id": "pr-idem",
        "run_date": "2026-04-15",
        "period_start": "2026-04-01",
        "period_end": "2026-04-14",
        "employer_tax_cents": 10_000,
        "provider": "adp",
        "lines": [
            {"employee_id": "emp-idem-1", "gross_cents": 100_000, "withheld_cents": 25_000, "net_cents": 75_000, "department": "finance", "role": "controller"},
        ],
    });

    for _ in 0..2 {
        let r = router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        });
        let (status, _) = post_signed(r, "/api/ledger/payroll-runs", body.clone()).await;
        assert_eq!(status, StatusCode::OK);
    }

    let (n_facts,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM financial_facts \
         WHERE kind = 'finance.payroll.run' AND source_id = 'pr-idem'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n_facts, 1);

    let (n_lines,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM payroll_run_lines WHERE run_id = 'pr-idem'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n_lines, 1);

    // Gross on 6100 should reflect a single $1,000 posting, not $2,000.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let gross = rows.iter().find(|r| r["account_code"] == "6100").unwrap();
    assert_eq!(gross["balance_cents"], 100_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn payroll_run_detail_returns_header_plus_lines() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 1_000_000).await;
    seed_employee(&db, "emp-det-1", "sales", "sales-rep").await;
    seed_employee(&db, "emp-det-2", "sales", "sales-rep").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/payroll-runs",
        json!({
            "id": "pr-det",
            "run_date": "2026-04-15",
            "period_start": "2026-04-01",
            "period_end": "2026-04-14",
            "employer_tax_cents": 20_000,
            "lines": [
                {"employee_id": "emp-det-1", "gross_cents": 200_000, "withheld_cents": 45_000, "net_cents": 155_000, "department": "sales", "role": "sales-rep"},
                {"employee_id": "emp-det-2", "gross_cents": 210_000, "withheld_cents": 47_000, "net_cents": 163_000, "department": "sales", "role": "sales-rep"},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/payroll-runs/pr-det").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], "pr-det");
    assert_eq!(body["employee_count"], 2);
    let lines = body["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    // Ordered by employee_id ASC.
    assert_eq!(lines[0]["employee_id"], "emp-det-1");
    assert_eq!(lines[1]["employee_id"], "emp-det-2");
}

#[tokio::test(flavor = "multi_thread")]
async fn payroll_run_rejects_line_arithmetic_mismatch() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_employee(&db, "emp-bad", "sales", "sales-rep").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/payroll-runs",
        json!({
            "id": "pr-bad",
            "run_date": "2026-04-15",
            "period_start": "2026-04-01",
            "period_end": "2026-04-14",
            "employer_tax_cents": 0,
            "lines": [
                // net should be gross - withheld = 75,000, but we wrote 90,000.
                {"employee_id": "emp-bad", "gross_cents": 100_000, "withheld_cents": 25_000, "net_cents": 90_000, "department": "sales", "role": "sales-rep"},
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// --- tax filings ----------------------------------------------------------

/// Accrue a sales-tax invoice directly (no commerce-side integration
/// test harness in this crate) so we can then remit it through
/// /api/ledger/tax-filings/{id}/remit and verify the journal entry.
async fn seed_sales_tax_accrual(db: &TestDb, source_id: &str, tax_cents: i64) {
    let payload = json!({
        "invoice_id": source_id,
        "amount_cents": 100_000 + tax_cents,
        "currency": "USD",
        "line_items": [
            {"category": "taproom", "amount_cents": 100_000, "currency": "USD"},
        ],
        "tax_lines": [
            {"account": "2300", "jurisdiction": "US-CA", "amount_cents": tax_cents},
        ],
    });
    seed_entry(
        db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &payload,
        source_id,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sales_tax_accrual_credits_2300() {
    // Issue an invoice with a sales-tax line; the ledger should credit
    // 2300 Sales Tax Payable for the tax amount + A/R for revenue+tax.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_sales_tax_accrual(&db, "inv-tax-1", 7_250).await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("1100")["balance_cents"], 107_250);
    assert_eq!(row("4120")["balance_cents"], 100_000);
    assert_eq!(row("2300")["balance_cents"], 7_250);
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_filing_remit_posts_finance_tax_remitted_and_drains_2300() {
    // Accrue → create filing → remit. Cash should drop by the tax
    // amount, 2300 should net to zero, and a `finance.tax.remitted`
    // fact should exist.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 100_000).await;
    seed_sales_tax_accrual(&db, "inv-rem-1", 10_000).await;
    seed_sales_tax_accrual(&db, "inv-rem-2", 5_000).await;

    // Create the filing row.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/tax-filings",
        json!({
            "id": "tf-sales-US-CA-2026-03",
            "kind": "sales",
            "jurisdiction": "US-CA",
            "period_start": "2026-03-01",
            "period_end": "2026-03-31",
            "due_on": "2026-04-20",
            "amount_cents": 15_000,
            "liability_account": "2300",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Remit.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/tax-filings/tf-sales-US-CA-2026-03/remit",
        json!({"filed_on": "2026-04-20"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["status"], "paid");

    // Trial balance.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    // 2300 credited 15k, debited 15k → net zero.
    assert_eq!(row("2300")["balance_cents"], 0);
    // Cash: 100,000 opening − 15,000 tax remittance = 85,000.
    assert_eq!(row("1000")["balance_cents"], 85_000);

    // Exactly one finance.tax.remitted fact exists.
    let (n_facts,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM financial_facts \
         WHERE kind = 'finance.tax.remitted' \
           AND source_id = 'tf-sales-US-CA-2026-03'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n_facts, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_filing_remit_is_idempotent() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 100_000).await;
    seed_sales_tax_accrual(&db, "inv-idem-1", 12_000).await;

    let body = json!({
        "id": "tf-idem",
        "kind": "sales",
        "jurisdiction": "US-CA",
        "period_start": "2026-03-01",
        "period_end": "2026-03-31",
        "due_on": "2026-04-20",
        "amount_cents": 12_000,
        "liability_account": "2300",
    });
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(r, "/api/ledger/tax-filings", body).await;
    assert_eq!(status, StatusCode::OK);

    // Remit twice — second call should short-circuit.
    for _ in 0..2 {
        let r = router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        });
        let (status, _) = post_signed(
            r,
            "/api/ledger/tax-filings/tf-idem/remit",
            json!({"filed_on": "2026-04-20"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let (n_facts,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM financial_facts \
         WHERE kind = 'finance.tax.remitted' AND source_id = 'tf-idem'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n_facts, 1);

    // 2300 still nets to zero (drained once, not twice).
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| rows.iter().find(|r| r["account_code"] == code).unwrap();
    assert_eq!(row("2300")["balance_cents"], 0);
    // Cash: 100,000 opening − 12,000 remittance = 88,000.
    assert_eq!(row("1000")["balance_cents"], 88_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_filing_upsert_is_idempotent_on_period() {
    // Two POSTs with different PK ids but the same
    // (kind, jurisdiction, period) must collapse onto one row.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let body1 = json!({
        "id": "tf-a",
        "kind": "sales",
        "jurisdiction": "US-TX",
        "period_start": "2026-03-01",
        "period_end": "2026-03-31",
        "due_on": "2026-04-20",
        "amount_cents": 1_000,
        "liability_account": "2300",
    });
    let body2 = json!({
        "id": "tf-b",
        "kind": "sales",
        "jurisdiction": "US-TX",
        "period_start": "2026-03-01",
        "period_end": "2026-03-31",
        "due_on": "2026-04-20",
        "amount_cents": 1_000,
        "liability_account": "2300",
    });

    for b in [body1, body2] {
        let r = router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        });
        let (status, _) = post_signed(r, "/api/ledger/tax-filings", b).await;
        assert_eq!(status, StatusCode::OK);
    }

    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM tax_filings \
         WHERE kind = 'sales' AND jurisdiction = 'US-TX' \
           AND period_start = '2026-03-01'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn income_tax_accrue_plus_remit_nets_2310_to_zero_and_lands_expense() {
    // Income-tax path: POST with accrue=true posts DR 6500 / CR 2310
    // alongside the tax_filings insert. Remit drains 2310 → Cash.
    // After both legs: 6500 debit-positive, 2310 zero, and Cash =
    // 1,000,000 opening − 500,000 remittance = 500,000.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 1_000_000).await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/tax-filings",
        json!({
            "id": "tf-income-US-FEDERAL-2026-Q1",
            "kind": "income",
            "jurisdiction": "US-FEDERAL",
            "period_start": "2026-01-01",
            "period_end": "2026-03-31",
            "due_on": "2026-04-15",
            "amount_cents": 500_000,
            "liability_account": "2310",
            "accrue": true,
            "expense_account": "6500",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // After accrual: 2310 credit = 500k, 6500 debit = 500k.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("2310")["balance_cents"], 500_000);
    assert_eq!(row("6500")["balance_cents"], 500_000);

    // Remit — drains 2310 to Cash.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/tax-filings/tf-income-US-FEDERAL-2026-Q1/remit",
        json!({"filed_on": "2026-04-15"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance").await;
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| rows.iter().find(|r| r["account_code"] == code).unwrap();
    assert_eq!(row("2310")["balance_cents"], 0);
    assert_eq!(row("6500")["balance_cents"], 500_000);
    assert_eq!(row("1000")["balance_cents"], 500_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_liability_summary_includes_accrued_and_next_due() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_sales_tax_accrual(&db, "inv-sum-1", 3_000).await;
    sqlx::query(
        "UPDATE gl_accounts SET description = 'Tenant sales obligation' WHERE code = '2300'",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, _) = post_signed(
        r,
        "/api/ledger/tax-filings",
        json!({
            "id": "tf-sum-CA",
            "kind": "sales",
            "jurisdiction": "US-CA",
            "period_start": "2026-03-01",
            "period_end": "2026-03-31",
            "due_on": "2026-04-20",
            "amount_cents": 3_000,
            "liability_account": "2300",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(r, "/api/ledger/tax-liability").await;
    assert_eq!(status, StatusCode::OK);
    // 2300 shows the 3k credit balance.
    let libs = body["liabilities"].as_array().unwrap();
    let sales = libs
        .iter()
        .find(|l| l["account_code"] == "2300")
        .expect("2300 row");
    assert_eq!(sales["balance_cents"], 3_000);
    assert_eq!(sales["account_description"], "Tenant sales obligation");
    assert!(
        libs.iter()
            .filter(|l| l["account_code"] != "2300")
            .all(|l| l["account_description"].is_null())
    );
    // Accrued filings list carries the row we just created; next_due is it.
    let accrued = body["accrued_filings"].as_array().unwrap();
    assert_eq!(accrued.len(), 1);
    assert_eq!(accrued[0]["id"], "tf-sum-CA");
    assert_eq!(body["next_due"]["id"], "tf-sum-CA");
}

// --- deferred revenue runoff ---------------------------------------------

async fn seed_runoff_account(db: &TestDb, id: &str) {
    sqlx::query(
        "INSERT INTO accounts \
            (id, name, director, city, state, tier, customer_since, territory_rep_id) \
         VALUES ($1, 'Runoff Clinic', 'Dr. Test', 'Austin', 'TX', 'silver', '2024-01-01', 'emp-001') \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn seed_revenue_schedule(
    db: &TestDb,
    id: &str,
    account_id: &str,
    total_cents: i64,
    start: NaiveDate,
    end: NaiveDate,
    next_recognition_date: NaiveDate,
) {
    sqlx::query(
        "INSERT INTO revenue_schedules \
             (id, source_kind, source_id, account_id, revenue_category, \
              revenue_account, deferred_account, total_cents, start_date, \
              end_date, frequency, recognized_to_date_cents, \
              next_recognition_date, status) \
         VALUES ($1, 'service_agreement', $1, $2, 'distribution', \
                 '4140', '2200', $3, $4, $5, 'monthly', 0, $6, 'active')",
    )
    .bind(id)
    .bind(account_id)
    .bind(total_cents)
    .bind(start)
    .bind(end)
    .bind(next_recognition_date)
    .execute(&db.pool)
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_revenue_runoff_projects_active_schedules() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_runoff_account(&db, "prac-runoff").await;
    // Two active schedules: a $1,200/12-month contract starting May 2026,
    // and a $600/6-month contract starting June 2026 with cursor pre-
    // advanced by 2 periods (so only 4 periods remain).
    seed_revenue_schedule(
        &db,
        "rs-a",
        "prac-runoff",
        120_000,
        NaiveDate::from_ymd_opt(2026, 5, 1).unwrap(),
        NaiveDate::from_ymd_opt(2027, 4, 30).unwrap(),
        NaiveDate::from_ymd_opt(2026, 5, 31).unwrap(),
    )
    .await;
    seed_revenue_schedule(
        &db,
        "rs-b",
        "prac-runoff",
        60_000,
        NaiveDate::from_ymd_opt(2026, 6, 1).unwrap(),
        NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(),
        NaiveDate::from_ymd_opt(2026, 8, 31).unwrap(),
    )
    .await;
    // Update rs-b's recognized_to_date to reflect the 2-period advance.
    sqlx::query("UPDATE revenue_schedules SET recognized_to_date_cents = $1 WHERE id = 'rs-b'")
        .bind(20_000i64)
        .execute(&db.pool)
        .await
        .unwrap();

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = get(
        r,
        "/api/ledger/deferred-revenue-runoff?as_of=2026-05-15&months=12",
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    assert_eq!(body["as_of"], "2026-05-15");
    assert_eq!(body["horizon_months"], 12);
    // rs-a contributes $100/mo × 12 = $1,200. rs-b contributes $100/mo
    // across 4 remaining periods (Sep, Oct, Nov + cursor starting Aug).
    // Wait — next_recognition_date above is Aug 31, and we advanced 2
    // periods (Jun, Jul), so remaining periods post Aug/Sep/Oct/Nov.
    // Total schedule-remaining = 120_000 + 40_000 = 160_000.
    assert_eq!(body["schedules_remaining_cents"], 160_000);
    let months = body["months"].as_array().unwrap();
    assert_eq!(months.len(), 12);
    // First bucket is 2026-05.
    assert_eq!(months[0]["month"], "2026-05-01");
    // Every bucket from May onward carries rs-a's $100; Aug–Nov adds
    // rs-b's $100 on top.
    let within: i64 = months
        .iter()
        .map(|m| m["amount_cents"].as_i64().unwrap())
        .sum();
    assert_eq!(within, 160_000);
    assert_eq!(body["beyond_horizon_cents"], 0);
    // No ledger activity means the deferred balance is zero and the
    // drift is exactly the negative of schedules_remaining_cents.
    assert_eq!(body["deferred_account_balance_cents"], 0);
    assert_eq!(body["drift_cents"], -160_000);
}

// --- year-end close ------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn close_yearly_period_posts_closing_entries_and_locks() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;

    // Seed some FY-2026 activity: $5,000 revenue + $2,000 expense.
    // Two revenue lines ($3k taproom + $2k wholesale) so we exercise
    // the multi-account path. Expense side uses the payroll rule
    // (DR 6100 gross + CR 2150 + 1000), but since that mingles cash
    // and payroll-liability, use manual entries for the expense so
    // we can control exactly which expense accounts light up.
    let invoice_payload = json!({
        "invoice_id": "inv-close-1",
        "amount_cents": 5_000,
        "line_items": [
            { "category": "taproom", "amount_cents": 3_000 },
            { "category": "wholesale", "amount_cents": 2_000 },
        ],
    });
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
        &invoice_payload,
        "inv-close-1",
    )
    .await;
    // Collect the invoice so Cash is funded before the rent JE below
    // credits it — the negative-cash guard refuses an overdraft. This
    // moves AR → Cash without touching revenue/expense/RE, so the
    // closing assertions below are unaffected.
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
        &json!({ "invoice_id": "inv-close-1", "amount_cents": 5_000 }),
        "inv-close-1",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "posted_on": "2026-06-15",
            "memo": "Rent expense test",
            "lines": [
                { "account_code": "6200", "debit_cents": 2_000, "credit_cents": 0, "memo": "rent" },
                { "account_code": "1000", "debit_cents": 0, "credit_cents": 2_000, "memo": "cash out" },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manual entry body={body:?}");

    // Create the yearly period for FY 2026.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(r, "/api/ledger/periods", json!({"year": 2026})).await;
    assert_eq!(status, StatusCode::OK, "create period body={body:?}");
    let period_id = body["id"].as_str().unwrap().to_string();
    assert_eq!(body["kind"], "year");

    // Close the period, on the founder's sign-off of its preview.
    let path = format!("/api/ledger/periods/{period_id}/close");
    let (status, body) = close_year_reviewed(&db, &period_id).await;
    assert_eq!(status, StatusCode::OK, "close body={body:?}");
    assert_eq!(body["status"], "locked");
    assert_eq!(body["revenue_closed_cents"], 5_000);
    assert_eq!(body["expense_closed_cents"], 2_000);
    assert_eq!(body["net_income_cents"], 3_000);
    assert!(!body["checksum"].as_str().unwrap().is_empty());

    // Trial balance as-of Dec 31 2026 must show revenue + expense
    // accounts zeroed and RE increased by net income.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance?as_of=2026-12-31").await;
    let rows = tb["rows"].as_array().unwrap();
    let balance = |code: &str| -> i64 {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .and_then(|r| r["balance_cents"].as_i64())
            .unwrap_or(0)
    };
    assert_eq!(balance("4100"), 0, "wholesale revenue closed");
    assert_eq!(balance("4120"), 0, "service revenue closed");
    assert_eq!(balance("6200"), 0, "rent expense closed");
    assert_eq!(balance("3000"), 3_000, "RE absorbed net income");

    // Idempotent — re-closing returns the existing checksum.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status2, body2) = post_as_operator(r, &path, json!({})).await;
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(body2["status"], "locked");
    assert_eq!(body2["checksum"], body["checksum"]);

    // No WIP activity was seeded, so the close reports a clean WIP.
    assert_eq!(body["wip_variance_cents"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn close_yearly_period_writes_off_wip_variance() {
    // The capstone-year shape in miniature: the year's production
    // flow leaves a residual balance on WIP (1310) that the close
    // must write off to retained earnings — 1310 ends the year at
    // zero, and the drained COGS account is NOT re-inflated.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;

    // Revenue $5,000 (issued + collected so cash is funded).
    let invoice_payload = json!({
        "invoice_id": "inv-wip-close-1",
        "amount_cents": 5_000,
        "line_items": [{ "category": "wholesale", "amount_cents": 5_000 }],
    });
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
        &invoice_payload,
        "inv-wip-close-1",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(),
        &json!({ "invoice_id": "inv-wip-close-1", "amount_cents": 5_000 }),
        "inv-wip-close-1",
    )
    .await;

    // Expense $2,000 (manual rent JE against the funded cash).
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "posted_on": "2026-06-15",
            "memo": "Rent expense",
            "lines": [
                { "account_code": "6200", "debit_cents": 2_000, "credit_cents": 0, "memo": "rent" },
                { "account_code": "1000", "debit_cents": 0, "credit_cents": 2_000, "memo": "cash out" },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rent entry body={body:?}");

    // Residual WIP: $250 sitting on 1310 at year-end (opening-WIP
    // shape — DR 1310 / CR 3000, no cash guard involved).
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(
        r,
        "/api/ledger/journal-entries",
        json!({
            "posted_on": "2026-11-30",
            "memo": "Opening WIP",
            "lines": [
                { "account_code": "1310", "debit_cents": 250, "credit_cents": 0, "memo": "wip residual" },
                { "account_code": "3000", "debit_cents": 0, "credit_cents": 250, "memo": "equity seed" },
            ],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "wip entry body={body:?}");

    // Create + close FY 2026 (default body → wip_account 1310).
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, body) = post_signed(r, "/api/ledger/periods", json!({"year": 2026})).await;
    assert_eq!(status, StatusCode::OK, "create period body={body:?}");
    let period_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = close_year_reviewed(&db, &period_id).await;
    assert_eq!(status, StatusCode::OK, "close body={body:?}");
    assert_eq!(body["status"], "locked");
    assert_eq!(body["net_income_cents"], 3_000);
    assert_eq!(body["wip_variance_cents"], 250);

    // Trial balance as-of Dec 31: WIP zeroed, P&L accounts zeroed,
    // RE = opening 250 + net income 3,000 − write-off 250 = 3,000.
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (_, tb) = get(r, "/api/ledger/trial-balance?as_of=2026-12-31").await;
    let rows = tb["rows"].as_array().unwrap();
    let balance = |code: &str| -> i64 {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .and_then(|r| r["balance_cents"].as_i64())
            .unwrap_or(0)
    };
    assert_eq!(balance("1310"), 0, "WIP written off at close");
    assert_eq!(balance("4100"), 0, "revenue closed");
    assert_eq!(balance("6200"), 0, "expense closed");
    assert_eq!(
        balance("5100"),
        0,
        "COGS not re-inflated by the WIP write-off"
    );
    assert_eq!(
        balance("3000"),
        3_000,
        "RE = NI; the WIP residual moved through, not into, RE"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn close_monthly_period_is_rejected() {
    // Only yearly periods can be closed via /close — monthly use /lock.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let p = json!({"invoice_id": "i-monthly", "amount_cents": 100, "line_items": [{"category": "taproom", "amount_cents": 100}]});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        &p,
        "i-monthly",
    )
    .await;
    let monthly_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM gl_periods WHERE kind = 'month' AND starts_on = '2026-03-01'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let path = format!("/api/ledger/periods/{monthly_id}/close");
    let (status, _) = post_as_operator(r, &path, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn deferred_revenue_runoff_clamps_horizon_and_handles_empty_db() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    // months=0 should clamp up to 1; months=999 should clamp down to 60.
    let (status, body) = get(r, "/api/ledger/deferred-revenue-runoff?months=999").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["horizon_months"], 60);
    assert_eq!(body["schedules_remaining_cents"], 0);
    assert_eq!(body["beyond_horizon_cents"], 0);
    let months = body["months"].as_array().unwrap();
    assert_eq!(months.len(), 60);
    assert!(
        months
            .iter()
            .all(|m| m["amount_cents"].as_i64().unwrap() == 0)
    );
}

/// Property test for /api/ledger/balance-sheet: for ANY valid
/// set of journal entries (where trial balance is balanced by
/// construction), the BS endpoint's response must satisfy
/// A = L + E. Closes the 2026-05-29 bug class structurally —
/// the previous hand-coded "current-fiscal-year start" date
/// filter on the YTD-net-income calc silently excluded
/// pre-Jan-1 activity, leaving the BS off by months of
/// revenue + expense on any tenant whose first year hadn't
/// closed yet. The kind-bucketed single-query refactor (no
/// date filter on revenue/expense — period close zeroes them
/// at the source) makes the property hold by construction;
/// this test locks it in.
#[tokio::test(flavor = "multi_thread")]
async fn balance_sheet_holds_across_periods() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;

    // Seed activity in TWO different calendar years so the
    // previous calendar-year-start filter would have orphaned
    // the older half. With the fix, both periods contribute
    // to unclosed net income.
    let p_issue_old = json!({
        "invoice_id": "old", "amount_cents": 5_000,
        "line_items": [{"category": "taproom", "amount_cents": 5_000}]
    });
    let p_paid_old = json!({"invoice_id": "old", "amount_cents": 5_000});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2025, 6, 15).unwrap(),
        &p_issue_old,
        "old",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2025, 7, 20).unwrap(),
        &p_paid_old,
        "old",
    )
    .await;

    let p_issue_new = json!({
        "invoice_id": "new", "amount_cents": 3_000,
        "line_items": [{"category": "taproom", "amount_cents": 3_000}]
    });
    let p_paid_new = json!({"invoice_id": "new", "amount_cents": 3_000});
    seed_entry(
        &db,
        "finance.invoice.issued",
        NaiveDate::from_ymd_opt(2026, 3, 10).unwrap(),
        &p_issue_new,
        "new",
    )
    .await;
    seed_entry(
        &db,
        "finance.invoice.paid",
        NaiveDate::from_ymd_opt(2026, 3, 12).unwrap(),
        &p_paid_new,
        "new",
    )
    .await;

    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });

    // Trial balance: every JE balances by construction (the
    // db-side trigger enforces it). So total_debits ==
    // total_credits across both periods.
    let (tb_status, tb_body) = get(r.clone(), "/api/ledger/trial-balance").await;
    assert_eq!(tb_status, StatusCode::OK);
    assert_eq!(tb_body["balanced"], true);

    // Balance sheet against an as_of that includes both periods
    // — and a couple of intermediate as_of points — must each
    // satisfy A = L + E. Pre-fix, the as_of=2026-05-29 case
    // would have computed YTD net income from 2026-01-01 only,
    // orphaning the 2025-06-15 revenue and 2025-07-20 cash
    // receipt's expense-side legs.
    for as_of in [
        "2025-08-01", // mid-prior-period
        "2026-01-15", // just after calendar rollover
        "2026-05-29", // matches the bug-finding date
    ] {
        let path = format!("/api/ledger/balance-sheet?as_of={as_of}");
        let (status, body) = get(r.clone(), &path).await;
        assert_eq!(status, StatusCode::OK, "as_of={as_of}");
        let a = body["total_assets_cents"].as_i64().unwrap();
        let l = body["total_liabilities_cents"].as_i64().unwrap();
        let e = body["total_equity_cents"].as_i64().unwrap();
        assert_eq!(
            a - (l + e),
            0,
            "BS endpoint A != L + E at as_of={as_of}: A={a}, L={l}, E={e}"
        );
    }
}

/// The sheet's net-income line shares its code with no chart account
/// (backlog b3b70d59). It was coded `3100`, which a tenant's chart may
/// declare — docs/tenant-contract.md's example declares it as Retained
/// earnings — and then two equity lines carried one code. Here the
/// chart holds EVERY equity code 3000-3999, each with a balance, and
/// each case is judged against the journal itself: every line but that
/// one is the account's own balance to the cent, and total equity is
/// those balances plus the unclosed net income.
#[tokio::test(flavor = "multi_thread")]
async fn the_net_income_line_shares_its_code_with_no_chart_account() {
    use boss_ledger::chart::{AccountInput, declare_accounts};
    use boss_ledger::error::LedgerError;

    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let stamp = boss_core::publisher::EventStamp::new(
        "ledger",
        boss_core::actor::ActorId::Automation("tenant-seed".into()),
    );
    let equity = |code: String| AccountInput {
        name: format!("Equity {code}"),
        code,
        description: None,
        kind: "equity".into(),
        normal_balance: "credit".into(),
        parent: None,
    };
    let chart: Vec<AccountInput> = (3001..=3999).map(|n| equity(n.to_string())).collect();
    declare_accounts(&db.pool, &chart, &stamp).await.unwrap();

    let day = |n: u32| NaiveDate::from_ymd_opt(2026, 1, n).unwrap();
    // Each account opens at its own code in cents, so no two are alike.
    let mut opening: Vec<Value> = (3000..=3999)
        .map(|n| json!({"account_code": n.to_string(), "credit_cents": n}))
        .collect();
    let cash: i64 = (3000..=3999).sum();
    opening.push(json!({"account_code": "1000", "debit_cents": cash}));
    seed_entry(
        &db,
        "finance.manual.entry",
        day(1),
        &json!({ "lines": opening }),
        "opening",
    )
    .await;

    let router = || {
        router(LedgerApiState {
            pool: db.pool.clone(),
            publisher: None,
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
            // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
            policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
        })
    };

    // (debit, credit, cents, the unclosed net income after it). The 3100
    // account goes up, to zero, and overdrawn; net income is none, a
    // profit, exactly nothing, a loss, and a one-cent profit.
    let cases = [
        ("1000", "3100", 900, 0),
        ("1000", "4120", 700, 700),
        ("6200", "1000", 700, 0),
        ("3100", "1000", 4_000, 0),
        ("6200", "1000", 250, -250),
        ("3100", "1000", 50, -250),
        ("1000", "4120", 251, 1),
        ("1000", "3100", 50, 1),
    ];
    let mut net_line_codes: Vec<String> = Vec::new();
    for (i, (debit, credit, cents, net)) in cases.into_iter().enumerate() {
        let on = day(i as u32 + 2);
        seed_entry(
            &db,
            "finance.manual.entry",
            on,
            &json!({"lines": [
                {"account_code": debit, "debit_cents": cents},
                {"account_code": credit, "credit_cents": cents},
            ]}),
            &format!("case-{i}"),
        )
        .await;

        // The oracle: the journal's own lines, not the rollup the sheet reads.
        let journal: Vec<(String, String, String, i64)> = sqlx::query_as(
            "SELECT a.kind, a.code, a.name, SUM(l.debit_cents - l.credit_cents)::bigint \
             FROM gl_journal_lines l JOIN gl_accounts a ON a.id = l.account_id \
             GROUP BY a.kind, a.code, a.name ORDER BY a.code",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        let of = |kind: &str, sign: i64, zeros: bool| -> Vec<(String, String, i64)> {
            journal
                .iter()
                .filter(|(k, _, _, cents)| k == kind && (zeros || *cents != 0))
                .map(|(_, code, name, cents)| (code.clone(), name.clone(), sign * cents))
                .collect()
        };

        let (status, body) = get(router(), &format!("/api/ledger/balance-sheet?as_of={on}")).await;
        assert_eq!(status, StatusCode::OK, "case {i}: {body}");
        let lines = |section: &str| -> Vec<(String, String, i64)> {
            body[section]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| {
                    (
                        l["account_code"].as_str().unwrap().to_string(),
                        l["account_name"].as_str().unwrap().to_string(),
                        l["amount_cents"].as_i64().unwrap(),
                    )
                })
                .collect()
        };
        let mut equity_lines = lines("equity");
        let chart_equity = of("equity", -1, true);
        assert_eq!(
            chart_equity.len(),
            1_000,
            "case {i}: the whole range is held"
        );
        let equity_total: i64 = chart_equity.iter().map(|l| l.2).sum();

        assert_eq!(lines("assets"), of("asset", 1, false), "case {i}");
        assert_eq!(lines("liabilities"), of("liability", -1, false), "case {i}");
        if net != 0 {
            let (code, name, amount) = equity_lines.pop().unwrap();
            assert_eq!(name, "Current-period net income", "case {i}");
            assert_eq!(amount, net, "case {i}");
            assert!(
                !journal.iter().any(|(_, c, _, _)| *c == code),
                "case {i}: the net-income line shares code {code:?} with a chart account"
            );
            net_line_codes.push(code);
        }
        assert_eq!(equity_lines, chart_equity, "case {i}");
        assert_eq!(
            body["total_equity_cents"].as_i64().unwrap(),
            equity_total + net,
            "case {i}"
        );
        assert_eq!(body["imbalance_cents"], 0, "case {i}");
        assert_eq!(body["balanced"], true, "case {i}");
    }

    // And no chart can come to hold it: the one door that writes an
    // account refuses the code, whatever the account's kind.
    assert_eq!(net_line_codes.len(), 5);
    net_line_codes.dedup();
    assert_eq!(net_line_codes, [""], "the code the page reads as none");
    for (kind, side) in [
        ("asset", "debit"),
        ("liability", "credit"),
        ("equity", "credit"),
        ("revenue", "credit"),
        ("expense", "debit"),
    ] {
        let mut row = equity(net_line_codes[0].clone());
        row.kind = kind.into();
        row.normal_balance = side.into();
        let refused = declare_accounts(&db.pool, &[row], &stamp).await;
        assert!(
            matches!(refused, Err(LedgerError::InvalidChart(_))),
            "{kind}: {refused:?}"
        );
    }
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM gl_accounts WHERE code = $1")
        .bind(&net_line_codes[0])
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(held, 0);
}

// --- ledger bills (general AP / OpEx) -------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn bills_approve_routes_by_category_then_pay_run_drains_ap() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_opening_cash(&db, 1_000_000).await;

    let state = || LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    };

    // Approve a rent bill (→ 6200) and a utilities bill (→ 6300). The free
    // `bill_category` routes the debit via bill_accounts.toml.
    let (s1, b1) = post_signed(
        router(state()),
        "/api/ledger/bills",
        json!({"id": "bill-rent", "vendor": "Acme Realty", "bill_category": "rent", "amount_cents": 120_000}),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED, "body: {b1}");
    let (s2, _) = post_signed(
        router(state()),
        "/api/ledger/bills",
        json!({"id": "bill-util", "vendor": "City Power", "bill_category": "utilities", "amount_cents": 80_000}),
    )
    .await;
    assert_eq!(s2, StatusCode::CREATED);

    // After approval: 6200 + 6300 carry the expense; 2100 A/P = 200_000.
    let (_, tb) = get(router(state()), "/api/ledger/trial-balance").await;
    assert_eq!(tb["balanced"], true);
    let rows = tb["rows"].as_array().unwrap();
    let row = |code: &str| {
        rows.iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(row("6200")["debit_total_cents"], 120_000);
    assert_eq!(row("6300")["debit_total_cents"], 80_000);
    assert_eq!(row("2100")["credit_total_cents"], 200_000);
    assert_eq!(row("2100")["balance_cents"], 200_000);

    // Pay-run settles every approved bill: A/P drains, Cash drops.
    let (s3, payrun) = post_signed(router(state()), "/api/ledger/bills/pay-run", json!({})).await;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(payrun["paid_count"], 2);
    assert_eq!(payrun["total_paid_cents"], 200_000);

    let (_, tb2) = get(router(state()), "/api/ledger/trial-balance").await;
    assert_eq!(tb2["balanced"], true);
    let rows2 = tb2["rows"].as_array().unwrap();
    let row2 = |code: &str| {
        rows2
            .iter()
            .find(|r| r["account_code"] == code)
            .cloned()
            .unwrap_or(Value::Null)
    };
    // A/P fully drained back to zero; Cash = opening 1_000_000 − 200_000.
    assert_eq!(row2("2100")["balance_cents"], 0);
    assert_eq!(row2("1000")["balance_cents"], 800_000);

    // The subledger now lists both, paid.
    let (_, listed) = get(router(state()), "/api/ledger/bills?status=paid").await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn bills_approve_is_idempotent_on_id() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let state = || LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    };
    let body =
        json!({"id": "bill-x", "vendor": "V", "bill_category": "rent", "amount_cents": 50_000});
    let (s1, _) = post_signed(router(state()), "/api/ledger/bills", body.clone()).await;
    assert_eq!(s1, StatusCode::CREATED);
    // Re-POST the same id: the bill is returned without a second posting.
    let (_, _) = post_signed(router(state()), "/api/ledger/bills", body).await;

    let (_, tb) = get(router(state()), "/api/ledger/trial-balance").await;
    assert_eq!(tb["balanced"], true);
    let rows = tb["rows"].as_array().unwrap();
    let rent = rows.iter().find(|r| r["account_code"] == "6200").unwrap();
    assert_eq!(rent["debit_total_cents"], 50_000); // not double-posted to 100_000
}

// --- keg deposit settlements (93f936b9: full balance-sheet keg model) ------

#[tokio::test(flavor = "multi_thread")]
async fn keg_deposit_settlement_books_both_legs_and_drains_the_liability() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let state = || LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    };
    let body = json!({
        "job_id": "job-keg-1",
        "account_id": "account-00042",
        "kegs_out": 10,
        "kegs_returned": 7,
        "kegs_lost": 3,
        "deposit_cents": 30_000,
        "shipped_on": "2026-03-01",
        "returned_on": "2026-03-15",
    });
    let (status, resp) = post_signed(
        router(state()),
        "/api/ledger/keg-deposit-settlements",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {resp}");

    // Charge leg: DR 1000 / CR 2400 at the fleet-out date.
    let charge_lines: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT a.code, l.debit_cents, l.credit_cents \
         FROM gl_journal_lines l \
         JOIN gl_journal_entries e ON e.id = l.journal_entry_id \
         JOIN gl_accounts a ON a.id = l.account_id \
         WHERE e.fact_id = $1::uuid ORDER BY l.sort_order",
    )
    .bind(resp["charge_fact_id"].as_str().unwrap())
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        charge_lines,
        vec![
            ("1000".to_string(), 30_000i64, 0i64),
            ("2400".to_string(), 0i64, 30_000i64),
        ]
    );
    let charge_date: chrono::NaiveDate =
        sqlx::query_scalar("SELECT posted_on FROM gl_journal_entries WHERE fact_id = $1::uuid")
            .bind(resp["charge_fact_id"].as_str().unwrap())
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(charge_date, NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());

    // Release leg: DR 2400 full deposit / CR 1000 refund + CR 4150
    // forfeiture, at the return date.
    let release_lines: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT a.code, l.debit_cents, l.credit_cents \
         FROM gl_journal_lines l \
         JOIN gl_journal_entries e ON e.id = l.journal_entry_id \
         JOIN gl_accounts a ON a.id = l.account_id \
         WHERE e.fact_id = $1::uuid ORDER BY l.sort_order",
    )
    .bind(resp["release_fact_id"].as_str().unwrap())
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        release_lines,
        vec![
            ("2400".to_string(), 30_000i64, 0i64),
            ("1000".to_string(), 0i64, 21_000i64),
            ("4150".to_string(), 0i64, 9_000i64),
        ]
    );

    // The liability drained exactly: 2400 nets to zero for this fleet.
    let (tb_status, tb) = get(router(state()), "/api/ledger/trial-balance").await;
    assert_eq!(tb_status, StatusCode::OK);
    let rows = tb["rows"].as_array().unwrap();
    let keg = rows.iter().find(|r| r["account_code"] == "2400").unwrap();
    assert_eq!(keg["debit_total_cents"], 30_000);
    assert_eq!(keg["credit_total_cents"], 30_000);

    // Redelivery: the same settlement re-POSTs as a no-op 200 — the
    // facts key on the job id, so nothing double-books.
    let (status2, resp2) =
        post_signed(router(state()), "/api/ledger/keg-deposit-settlements", body).await;
    assert_eq!(status2, StatusCode::OK, "body: {resp2}");
    let fact_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM financial_facts WHERE kind LIKE 'finance.keg_deposit.%'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(fact_count, 2, "redelivery must not mint new facts");
}

#[tokio::test(flavor = "multi_thread")]
async fn keg_deposit_settlement_rejects_non_conserving_counts_as_422() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    // 1 out, 1 returned AND 1 lost — the shape the free-field faker
    // used to produce (feedback 52f49cc7). Deterministic data error →
    // 422 so the dispatcher Terms instead of NAK-retrying.
    let (status, body) = post_signed(
        r,
        "/api/ledger/keg-deposit-settlements",
        json!({
            "job_id": "job-keg-bad",
            "kegs_out": 1,
            "kegs_returned": 1,
            "kegs_lost": 1,
            "deposit_cents": 3_000,
            "shipped_on": "2026-03-01",
            "returned_on": "2026-03-15",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "body: {body}");
    let nothing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM financial_facts WHERE kind LIKE 'finance.keg_deposit.%'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(nothing, 0, "a rejected settlement must book nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn keg_deposit_same_day_settlement_survives_a_rebuild() {
    // The nasty edge: a fleet reconciled the same day it shipped means
    // charge and release share `happened_on`, and both facts were
    // written in ONE transaction. The `clock_timestamp()` stamp on
    // `recorded_at` (keg_deposits.rs) is what pins the replay order —
    // without it the release could re-post before the charge it
    // drains, and the "1000 Cash must not go negative" guard would
    // abort the rebuild on an empty ledger.
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let r = router(LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        // The read gate is not this test's subject (tests/the_ledger_read_gate.rs).
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    });
    let (status, resp) = post_signed(
        r,
        "/api/ledger/keg-deposit-settlements",
        json!({
            "job_id": "job-keg-sameday",
            "kegs_out": 4,
            "kegs_returned": 3,
            "kegs_lost": 1,
            "deposit_cents": 12_000,
            "shipped_on": "2026-03-10",
            "returned_on": "2026-03-10",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {resp}");

    // Replay from facts alone: drop the projected entries and rebuild.
    let report = boss_ledger::rebuild(&db.pool).await.unwrap();
    assert!(report.is_balanced(), "{report:?}");
    let (debits, credits): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(l.debit_cents), 0)::bigint, COALESCE(SUM(l.credit_cents), 0)::bigint \
         FROM gl_journal_lines l JOIN gl_accounts a ON a.id = l.account_id \
         WHERE a.code = '2400'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(debits, 12_000, "liability drains on rebuild too");
    assert_eq!(credits, 12_000);
}

// ---------------------------------------------------------------------------
// POST /api/ledger/accounts/batch — the tenant declares its chart
// (backlog 41af5195; design 18cf4272).
// ---------------------------------------------------------------------------

/// The seed identity `boss tenant publish` signs with: operator tier.
async fn post_as_operator(router: axum::Router, path: &str, body: Value) -> (StatusCode, Value) {
    let user_json = json!({
        "id": "automation:tenant-seed",
        "role": "platform-admin",
        "access_tier": "operator",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "platform",
    })
    .to_string();
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("Content-Type", "application/json")
                .header("x-boss-user", user_json)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, parsed)
}

/// Close a fiscal year the way its protocol does (design c2820008 D5,
/// backlog d1ba720a): read the preview, the founder signs it, and the
/// close names that sign-off, which the router reads through its
/// approval port.
async fn close_year_reviewed(db: &TestDb, period_id: &str) -> (StatusCode, Value) {
    let (status, shown) = get(
        router(chart_state(db)),
        &format!("/api/ledger/periods/{period_id}/close-preview"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "preview: {shown}");
    let step = year_close::decision(&shown);
    let app = boss_ledger::http::router_with(
        chart_state(db),
        std::sync::Arc::new(boss_ledger::financial_accounts::InMemoryFinancialAccounts::default()),
        std::sync::Arc::new(reopening::Memory(step.clone())),
    );
    post_as_operator(
        app,
        &format!("/api/ledger/periods/{period_id}/close"),
        year_close::naming(&step, json!({})),
    )
    .await
}

fn chart_state(db: &TestDb) -> LedgerApiState {
    LedgerApiState {
        pool: db.pool.clone(),
        publisher: None,
        clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        policy: std::sync::Arc::new(boss_policy_client::PermissivePolicyClient),
    }
}

/// The real tenant's chart meets the starter chart: 1000 and 1010 are
/// starter codes (Cash, Cash in Transit) and are KEPT under the
/// starter's names with the difference named; the rest insert. One
/// `ledger.account.declared` per INSERTED row on the outbox, none for
/// a kept row; a second run inserts and records nothing.
#[tokio::test(flavor = "multi_thread")]
async fn chart_batch_inserts_if_absent_keeps_a_starter_code_and_names_the_difference() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let rows = json!([
        {"code": "1000", "name": "Bank", "kind": "asset", "normal_balance": "debit"},
        {"code": "1010", "name": "Cash in Transit", "kind": "asset", "normal_balance": "debit"},
        {"code": "4300", "name": "Hosting revenue", "description": "Authored revenue description", "kind": "revenue", "normal_balance": "credit"},
        {"code": "4310", "name": "Hosting revenue — managed", "kind": "revenue", "normal_balance": "credit", "parent": "4300"},
    ]);
    let (status, body) = post_as_operator(
        router(chart_state(&db)),
        "/api/ledger/accounts/batch",
        rows.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["received"], 4);
    assert_eq!(body["inserted"], 2);
    assert_eq!(
        body["kept"],
        json!([
            {"code": "1000", "differs": ["name"]},
            {"code": "1010", "differs": []},
        ]),
        "{body}"
    );

    // Kept as the starter registered it; the child hangs off its parent.
    let (name,): (String,) = sqlx::query_as("SELECT name FROM gl_accounts WHERE code = '1000'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        name, "Cash",
        "a colliding code is the SAME account, never renamed"
    );
    let (parent_code,): (String,) = sqlx::query_as(
        "SELECT p.code FROM gl_accounts a JOIN gl_accounts p ON p.id = a.parent_id WHERE a.code = '4310'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(parent_code, "4300");

    // The GET door lists the tenant's rows beside the starter's.
    let (status, listed) = get(router(chart_state(&db)), "/api/ledger/accounts").await;
    assert_eq!(status, StatusCode::OK);
    let codes: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["code"].as_str())
        .collect();
    assert!(
        codes.contains(&"4300") && codes.contains(&"4310"),
        "{codes:?}"
    );
    // ... and each row names its parent by CODE, the declaration's own
    // key, so `boss tenant export` can write the chart back in the
    // file's shape (backlog e618f3ac: the list carried only `parent_id`'s
    // absence — no parent at all — until 2026-09-18).
    let by_code = |code: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["code"] == code)
            .cloned()
            .unwrap()
    };
    assert_eq!(by_code("4310")["parent"], "4300");
    assert_eq!(by_code("4300")["parent"], Value::Null);
    assert_eq!(
        by_code("4300")["description"],
        "Authored revenue description"
    );
    assert_eq!(by_code("4310")["description"], Value::Null);

    // One fact per inserted row, staged on the outbox with the row and
    // declared_by = the actor the request signed with.
    let staged: Vec<(String, Value)> = sqlx::query_as(
        "SELECT source, payload FROM event_outbox WHERE kind = $1 ORDER BY payload->>'code'",
    )
    .bind(boss_ledger::chart::ACCOUNT_DECLARED)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(staged.len(), 2, "{staged:?}");
    assert!(staged.iter().all(|(s, _)| s == "ledger"), "{staged:?}");
    assert_eq!(staged[0].1["code"], "4300");
    assert_eq!(staged[0].1["name"], "Hosting revenue");
    assert_eq!(staged[0].1["description"], "Authored revenue description");
    assert_eq!(staged[0].1["normal_balance"], "credit");
    assert_eq!(staged[0].1["declared_by"], "automation:tenant-seed");
    assert_eq!(staged[1].1["code"], "4310");
    assert_eq!(staged[1].1["parent"], "4300");

    // Idempotent: the second run keeps all four and stages nothing.
    let (status, body) =
        post_as_operator(router(chart_state(&db)), "/api/ledger/accounts/batch", rows).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["inserted"], 0);
    assert_eq!(body["kept"].as_array().unwrap().len(), 4);
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM event_outbox WHERE kind = $1")
        .bind(boss_ledger::chart::ACCOUNT_DECLARED)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 2, "a kept row records nothing");
}

/// A row outside the table's constraints is refused as a caller error
/// naming the row — before ANY row is written, so a batch with one bad
/// row lands nothing.
#[tokio::test(flavor = "multi_thread")]
async fn chart_batch_refuses_an_invalid_kind_by_row_and_writes_nothing() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let rows = json!([
        {"code": "4300", "name": "Hosting revenue", "kind": "revenue", "normal_balance": "credit"},
        {"code": "6200", "name": "Infrastructure", "kind": "cost", "normal_balance": "debit"},
    ]);
    let (status, body) =
        post_as_operator(router(chart_state(&db)), "/api/ledger/accounts/batch", rows).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let text = body.as_str().unwrap_or_default().to_string();
    assert!(
        text.contains("account #2 (6200)") && text.contains("cost"),
        "{text}"
    );
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM gl_accounts WHERE code = '4300'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 0, "the good row before the bad one did not land");
}

#[tokio::test(flavor = "multi_thread")]
async fn chart_batch_refuses_the_external_auditor_403_and_an_anonymous_caller_401() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let rows = json!([
        {"code": "4300", "name": "Hosting revenue", "kind": "revenue", "normal_balance": "credit"},
    ]);
    // The external auditor as it ships: `audit-readonly` reads the
    // ledger by the core defaults and holds no write (backlog 432f0eb4;
    // this leg sent the role string "auditor", which no one carries,
    // past the permissive client).
    let defaults = boss_policy_client::FakePolicyClient::builder()
        .with_default_rules()
        .build();
    let (status, out) = post_as(
        router(policy_state(&db, defaults)),
        "/api/ledger/accounts/batch",
        rows.clone(),
        &caller("emp-audit", "audit-readonly", "user"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    let (status, _) = post_json(
        router(chart_state(&db)),
        "/api/ledger/accounts/batch",
        rows.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Backlog 85e7f10f: a sim chain is not an identity. Anonymous ON one
    // — what a forged `x-sim-origin` produced — is refused the same way.
    let (status, _) = boss_core::sim_origin::with_sim_chain(
        true,
        post_json(router(chart_state(&db)), "/api/ledger/accounts/batch", rows),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM gl_accounts WHERE code = '4300'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

// ---------------------------------------------------------------------------
// POST /api/ledger/tax/batch — the tenant declares its tax regime
// (backlog 7f163e58): kinds insert-if-absent by kind, rates by state,
// one fact per INSERTED row, a kept row named with what differs, and
// an account the chart does not hold refused by name before any row
// is written. GET /api/ledger/tax-kinds and /api/ledger/sales-tax-rates
// read the registry back in the declaration's shape.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn tax_batch_inserts_if_absent_keeps_a_migration_row_and_names_the_difference() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    // The starter chart holds 2300 and 6500; 2900 is the tenant's own.
    let (status, _) = post_as_operator(
        router(chart_state(&db)),
        "/api/ledger/accounts/batch",
        json!([{"code": "2900", "name": "Other tax payable", "kind": "liability", "normal_balance": "credit"}]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = json!({
        "tax_kind": [
            // The migration's row, declared with a different basis: kept, named.
            {"kind": "sales", "liability_account": "2300", "derive_basis": "monthly-sales-tax"},
            {"kind": "gross-receipts", "liability_account": "2900", "expense_account": "6500"},
        ],
        "sales_tax_rate": [
            {"state": "CA", "jurisdiction": "US-CA", "rate_bps": 700},
            {"state": "HI", "jurisdiction": "US-HI", "rate_bps": 400},
        ]
    });
    let (status, out) = post_as_operator(
        router(chart_state(&db)),
        "/api/ledger/tax/batch",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["received"], 4);
    assert_eq!(out["inserted"], 2);
    assert_eq!(
        out["kept"],
        json!([
            {"id": "tax_kind sales", "differs": ["derive_basis"]},
            {"id": "sales_tax_rate CA", "differs": ["rate_bps"]},
        ]),
        "{out}"
    );

    // Kept as the migration registered it.
    let (basis,): (Option<String>,) =
        sqlx::query_as("SELECT derive_basis FROM tax_kinds WHERE kind = 'sales'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(basis.as_deref(), Some("period-sales-tax"));
    let (bps,): (i32,) =
        sqlx::query_as("SELECT rate_bps FROM sales_tax_rate_by_state WHERE state = 'CA'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(bps, 725);

    // The GET doors list the tenant's rows beside the migration's, in
    // the declaration's shape.
    let (status, kinds) = get(router(chart_state(&db)), "/api/ledger/tax-kinds").await;
    assert_eq!(status, StatusCode::OK);
    let gross = kinds
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "gross-receipts")
        .unwrap_or_else(|| panic!("{kinds}"));
    assert_eq!(gross["liability_account"], "2900");
    assert_eq!(gross["expense_account"], "6500");
    assert!(gross.get("derive_basis").is_none(), "{gross}");
    let (status, rates) = get(router(chart_state(&db)), "/api/ledger/sales-tax-rates").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        rates
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["state"] == "HI" && r["rate_bps"] == 400),
        "{rates}"
    );

    // One fact per inserted row, on the outbox, declared_by the actor.
    let staged: Vec<(String, Value)> = sqlx::query_as(
        "SELECT kind, payload FROM event_outbox WHERE kind = $1 OR kind = $2 ORDER BY kind",
    )
    .bind(boss_ledger::tax_registry::TAX_KIND_DECLARED)
    .bind(boss_ledger::tax_registry::SALES_TAX_RATE_DECLARED)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(staged.len(), 2, "{staged:?}");
    assert_eq!(staged[0].0, "ledger.sales_tax_rate.declared");
    assert_eq!(staged[0].1["state"], "HI");
    assert_eq!(staged[0].1["declared_by"], "automation:tenant-seed");
    assert_eq!(staged[1].0, "ledger.tax_kind.declared");
    assert_eq!(staged[1].1["kind"], "gross-receipts");
    assert_eq!(staged[1].1["declared_by"], "automation:tenant-seed");

    // Idempotent: the second run keeps all four and stages nothing.
    let (status, out) =
        post_as_operator(router(chart_state(&db)), "/api/ledger/tax/batch", body).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(out["inserted"], 0);
    assert_eq!(out["kept"].as_array().unwrap().len(), 4);
    let (n,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM event_outbox WHERE kind LIKE 'ledger.%.declared'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        n, 3,
        "the chart's one row + the tax batch's two; a kept row records nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_batch_refuses_an_account_the_chart_does_not_hold_and_writes_nothing() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let body = json!({
        "tax_kind": [
            {"kind": "gross-receipts", "liability_account": "2900"},
        ],
        "sales_tax_rate": [{"state": "HI", "jurisdiction": "US-HI", "rate_bps": 400}]
    });
    let (status, out) =
        post_as_operator(router(chart_state(&db)), "/api/ledger/tax/batch", body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    let text = out.as_str().unwrap_or_default().to_string();
    assert!(
        text.contains("gross-receipts") && text.contains("`2900`") && text.contains("chart"),
        "{text}"
    );
    let (n,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM sales_tax_rate_by_state WHERE state = 'HI'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 0, "the good rate beside the bad kind did not land");

    // The door's own validation, by row.
    let (status, out) = post_as_operator(
        router(chart_state(&db)),
        "/api/ledger/tax/batch",
        json!({"sales_tax_rate": [{"state": "hi", "jurisdiction": "US-HI", "rate_bps": 400}]}),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{out}");
    assert!(
        out.as_str()
            .unwrap_or_default()
            .contains("sales tax rate #1 (hi)"),
        "{out}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tax_batch_refuses_the_external_auditor_403_and_an_anonymous_caller_401() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let body =
        json!({"sales_tax_rate": [{"state": "HI", "jurisdiction": "US-HI", "rate_bps": 400}]});
    // The external auditor as it ships: `audit-readonly` reads the
    // ledger by the core defaults and holds no write (backlog 432f0eb4;
    // this leg sent the role string "auditor", which no one carries,
    // past the permissive client).
    let defaults = boss_policy_client::FakePolicyClient::builder()
        .with_default_rules()
        .build();
    let (status, out) = post_as(
        router(policy_state(&db, defaults)),
        "/api/ledger/tax/batch",
        body.clone(),
        &caller("emp-audit", "audit-readonly", "user"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{out}");
    let (status, _) = post_json(
        router(chart_state(&db)),
        "/api/ledger/tax/batch",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Backlog 85e7f10f: anonymous on a sim chain is refused too.
    let (status, _) = boss_core::sim_origin::with_sim_chain(
        true,
        post_json(router(chart_state(&db)), "/api/ledger/tax/batch", body),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (n,): (i64,) =
        sqlx::query_as("SELECT count(*) FROM sales_tax_rate_by_state WHERE state = 'HI'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(n, 0);
}

// ---------------------------------------------------------------------------
// The chart and tax doors ask policy (backlog 59deda40, 2026-09-28): Create
// on `ledger-account` and on `tax-regime`, through the registry-write
// ladder, instead of the Operator tier alone.
// ---------------------------------------------------------------------------

/// POST `body` to `path` as the `x-boss-user` `user`.
async fn post_as(
    router: axum::Router,
    path: &str,
    body: Value,
    user: &Value,
) -> (StatusCode, Value) {
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(path)
                .header("Content-Type", "application/json")
                .header("x-boss-user", user.to_string())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed: Value = serde_json::from_slice(&bytes)
        .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, parsed)
}

/// `x-boss-user` for `id` at `role` and `tier`.
fn caller(id: &str, role: &str, tier: &str) -> Value {
    json!({
        "id": id,
        "role": role,
        "access_tier": tier,
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": "finance",
    })
}

/// The ledger surface asking `policy` — the core defaults plus whatever
/// the test adds, never the permissive client.
fn policy_state(db: &TestDb, policy: boss_policy_client::FakePolicyClient) -> LedgerApiState {
    LedgerApiState {
        policy: std::sync::Arc::new(policy),
        ..chart_state(db)
    }
}

/// A policy service that cannot be asked (the classes and calendar
/// doors' own double).
struct DarkPolicy;

#[async_trait::async_trait]
impl boss_policy_client::PolicyClient for DarkPolicy {
    async fn check(
        &self,
        _: &boss_policy_client::User,
        _: boss_policy_client::Action,
        _: boss_policy_client::Resource,
    ) -> Result<boss_policy_client::Decision, boss_policy_client::PolicyClientError> {
        Err(boss_policy_client::PolicyClientError::Unreachable(
            "dark".into(),
        ))
    }
    async fn scope_predicate(
        &self,
        _: &boss_policy_client::User,
        _: boss_policy_client::Resource,
    ) -> Result<boss_policy_client::Predicate, boss_policy_client::PolicyClientError> {
        Err(boss_policy_client::PolicyClientError::Unreachable(
            "dark".into(),
        ))
    }
}

fn one_account() -> Value {
    json!([{"code": "4300", "name": "Hosting revenue", "kind": "revenue", "normal_balance": "credit"}])
}

fn one_rate() -> Value {
    json!({"sales_tax_rate": [{"state": "HI", "jurisdiction": "US-HI", "rate_bps": 400}]})
}

async fn count(db: &TestDb, sql: &str) -> i64 {
    let (n,): (i64,) = sqlx::query_as(sql).fetch_one(&db.pool).await.unwrap();
    n
}

/// A caller the tier check refused — USER tier, a role the core defaults
/// grant nothing — declares a GL account and a tax rate once policy
/// rules grant it Create on `ledger-account` and `tax-regime` (and the
/// `ledger` read every ledger route asks), and each staged fact is
/// signed by it.
#[tokio::test(flavor = "multi_thread")]
async fn a_granting_rule_lets_a_non_admin_declare_the_chart_and_the_tax_regime() {
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let policy = || {
        FakePolicyClient::builder()
            .with_default_rules()
            .allow("bookkeeper", Action::Read, Resource::ledger(), Scope::All)
            .allow(
                "bookkeeper",
                Action::Create,
                Resource::ledger_account(),
                Scope::All,
            )
            .allow(
                "bookkeeper",
                Action::Create,
                Resource::tax_regime(),
                Scope::All,
            )
            .build()
    };
    let me = caller("emp-bookkeeper", "bookkeeper", "user");
    let (status, body) = post_as(
        router(policy_state(&db, policy())),
        "/api/ledger/accounts/batch",
        one_account(),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = post_as(
        router(policy_state(&db, policy())),
        "/api/ledger/tax/batch",
        one_rate(),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let staged: Vec<(String, Value)> = sqlx::query_as(
        "SELECT kind, payload FROM event_outbox WHERE kind = $1 OR kind = $2 ORDER BY kind",
    )
    .bind(boss_ledger::chart::ACCOUNT_DECLARED)
    .bind(boss_ledger::tax_registry::SALES_TAX_RATE_DECLARED)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(staged.len(), 2, "{staged:?}");
    for (kind, payload) in &staged {
        assert_eq!(
            payload["declared_by"], "emp-bookkeeper",
            "{kind}: {payload}"
        );
        assert_eq!(payload["_actor"], "emp-bookkeeper", "{kind}: {payload}");
    }
}

/// A platform-admin at operator tier — everything the tier check
/// admitted — is refused 403 at each door by a user override that denies
/// that door's resource, and nothing is written. And the rest of the
/// ladder: a header claiming the anonymous id with a platform role is no
/// caller (401), and a policy service that cannot answer is 503.
#[tokio::test(flavor = "multi_thread")]
async fn a_denying_override_refuses_a_platform_admin_at_each_door() {
    use boss_policy_client::{Action, FakePolicyClient, Resource, Scope, UserOverride};
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let admin_id = "claude@algedonic.dev";
    let deny = |resource: Resource| {
        FakePolicyClient::builder()
            .with_default_rules()
            .with_override(UserOverride {
                id: format!("deny-{resource}"),
                user_id: admin_id.into(),
                resource,
                action: Action::Create,
                scope: Scope::None,
                reason: "the books are frozen for the audit".into(),
                expires_at: None,
            })
            .build()
    };
    let admin = caller(admin_id, "platform-admin", "operator");
    for (path, body, resource) in [
        (
            "/api/ledger/accounts/batch",
            one_account(),
            Resource::ledger_account(),
        ),
        ("/api/ledger/tax/batch", one_rate(), Resource::tax_regime()),
    ] {
        let (status, out) = post_as(
            router(policy_state(&db, deny(resource))),
            path,
            body.clone(),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {out}");
        assert!(
            out.to_string().contains("frozen for the audit"),
            "{path}: {out}"
        );

        let forged = caller(
            boss_policy_client::User::ANONYMOUS_ID,
            "platform-admin",
            "operator",
        );
        let defaults = FakePolicyClient::builder().with_default_rules().build();
        let (status, out) = post_as(
            router(policy_state(&db, defaults)),
            path,
            body.clone(),
            &forged,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}: {out}");

        // A policy service that cannot be asked is not a gate that
        // passed: its own 503, for the same admin (backlog 05f61acf —
        // this docstring claimed the case before the body ran it).
        let dark = LedgerApiState {
            policy: std::sync::Arc::new(DarkPolicy),
            ..chart_state(&db)
        };
        let (status, out) = post_as(router(dark), path, body, &admin).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {out}");
    }
    assert_eq!(
        count(&db, "SELECT count(*) FROM gl_accounts WHERE code = '4300'").await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM sales_tax_rate_by_state WHERE state = 'HI'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM event_outbox WHERE kind LIKE 'ledger.%.declared'"
        )
        .await,
        0
    );
}

/// `boss tenant publish`'s own identity passes both doors on the core
/// defaults alone — the live caller that lands every tenant's chart and
/// tax regime must keep working.
#[tokio::test(flavor = "multi_thread")]
async fn the_tenant_seed_passes_both_doors_on_the_core_defaults() {
    use boss_policy_client::FakePolicyClient;
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let seed = caller("automation:tenant-seed", "platform-admin", "operator");
    for (path, body) in [
        ("/api/ledger/accounts/batch", one_account()),
        ("/api/ledger/tax/batch", one_rate()),
    ] {
        let defaults = FakePolicyClient::builder().with_default_rules().build();
        let (status, out) = post_as(router(policy_state(&db, defaults)), path, body, &seed).await;
        assert_eq!(status, StatusCode::OK, "{path}: {out}");
    }
}

// ---------------------------------------------------------------------------
// A read that failed is an error, never a number (backlog 10595eba)
// ---------------------------------------------------------------------------

/// Net income is the one read here that adds accounts together, so two
/// revenue accounts at the column's own maximum fail it alone: every
/// read before it sums one account, or none of these. The statement
/// answered that failure `200` with a net income of zero.
#[tokio::test(flavor = "multi_thread")]
async fn a_cash_flow_statement_whose_net_income_read_fails_is_an_error() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let path = "/api/ledger/cash-flow?from=2026-03-01&to=2026-03-31";
    let march = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
    seed_opening_cash(&db, 100_000).await;
    for (source_id, debit, credit, cents) in [
        ("sale", "1000", "4120", 10_000),
        ("cogs", "5100", "1000", 2_500),
        ("loss", "6200", "1000", 20_000),
        ("again", "1000", "4100", 12_500),
    ] {
        seed_entry(
            &db,
            "finance.manual.entry",
            march,
            &json!({"lines": [
                {"account_code": debit, "debit_cents": cents},
                {"account_code": credit, "credit_cents": cents},
            ]}),
            source_id,
        )
        .await;
    }

    // The control: the books net to exactly zero, so a zero the read
    // really returned is still drawn as one.
    let (status, body) = get(router(chart_state(&db)), path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["net_income_cents"], 0);
    assert_eq!(body["cash_start_cents"], 100_000);
    assert_eq!(body["reconciled"], true);

    // `credit_cents` alone: no cash moves, and no balance-sheet account.
    let poisoned = sqlx::query(
        "UPDATE gl_account_daily d SET credit_cents = 9223372036854775807 \
         FROM gl_accounts a WHERE a.id = d.account_id AND a.code IN ('4100', '4120')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(poisoned.rows_affected(), 2);

    let (status, body) = get(router(chart_state(&db)), path).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(
        body.as_str().is_some_and(|b| b.contains("out of range")),
        "the error names what failed, and no statement is drawn: {body}"
    );

    // The income statement draws the same figure from the same rollup.
    let (status, body) = get(
        router(chart_state(&db)),
        "/api/ledger/income-statement?from=2026-03-01&to=2026-03-31",
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
}

/// A tax filing takes its amount off the books. Each of the four
/// derivations read a failed query as zero, which is the "nothing on the
/// books yet" answer, so the filing was recorded for whatever amount the
/// caller had sent — and a filing is never recomputed. Nothing may land,
/// and the same POST afterwards books what the ledger holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_tax_filing_whose_books_cannot_be_read_is_refused_and_records_nothing() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let on = |m: u32| NaiveDate::from_ymd_opt(2026, m, 15).unwrap();
    // (kind, the entry its derivation reads, the amount it derives).
    let cases = [
        ("sales", on(5), "1100", "2300", 7_250, 7_250),
        ("payroll_941", on(5), "6400", "2150", 8_125, 8_125),
        ("excise", on(5), "6550", "2320", 9_375, 9_375),
        // 21% of the quarter before: 1,000,000 of revenue, nothing spent.
        ("income", on(2), "1100", "4120", 1_000_000, 210_000),
    ];
    for (kind, posted_on, debit, credit, cents, _) in cases {
        seed_entry(
            &db,
            "finance.manual.entry",
            posted_on,
            &json!({"lines": [
                {"account_code": debit, "debit_cents": cents},
                {"account_code": credit, "credit_cents": cents},
            ]}),
            kind,
        )
        .await;
    }
    let filing = |kind: &str| {
        json!({
            "id": format!("tf-{kind}"),
            "kind": kind,
            "jurisdiction": "US-FEDERAL",
            "period_start": "2026-04-01",
            "period_end": "2026-06-30",
            "due_on": "2026-07-20",
            "amount_cents": 1,
        })
    };
    let rename = async |from: &str, to: &str| {
        sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .execute(&db.pool)
            .await
            .unwrap();
    };

    for (kind, .., derived) in cases {
        rename("gl_journal_lines", "unreadable").await;
        let (status, body) = post_signed(
            router(chart_state(&db)),
            "/api/ledger/tax-filings",
            filing(kind),
        )
        .await;
        rename("unreadable", "gl_journal_lines").await;

        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM tax_filings WHERE amount_cents = 1"
            )
            .await,
            0,
            "{kind}: the caller's amount was recorded: {status} {body}"
        );
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{kind}: {body}");
        assert!(
            body.as_str()
                .is_some_and(|b| b.contains("gl_journal_lines")),
            "{kind}: the error names the read that failed: {body}"
        );
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT count(*) FROM event_outbox \
                     WHERE kind = 'ledger.tax.filing.created' \
                       AND payload::text LIKE '%tf-{kind}%'"
                )
            )
            .await,
            0,
            "{kind}"
        );

        let (status, body) = post_signed(
            router(chart_state(&db)),
            "/api/ledger/tax-filings",
            filing(kind),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {body}");
        assert_eq!(body["amount_cents"], derived, "{kind}");
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT count(*) FROM event_outbox \
                     WHERE kind = 'ledger.tax.filing.created' \
                       AND payload::text LIKE '%tf-{kind}%'"
                )
            )
            .await,
            1,
            "{kind}: the control the zero above is read against"
        );
    }
}

/// Which equity accounts the sheet draws: the ones anything has posted
/// to by its date, at zero too, and no others. The comment in
/// `balance_sheet` said every equity account is drawn; the query has
/// never done that, the page draws `(none)` for an empty section, and
/// no total turns on it.
#[tokio::test(flavor = "multi_thread")]
async fn the_balance_sheet_draws_the_equity_accounts_posted_to_by_its_date() {
    use boss_ledger::chart::{AccountInput, declare_accounts};

    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let stamp = boss_core::publisher::EventStamp::new(
        "ledger",
        boss_core::actor::ActorId::Automation("tenant-seed".into()),
    );
    let chart: Vec<AccountInput> = ["3500", "3600", "3700"]
        .map(|code| AccountInput {
            code: code.into(),
            name: format!("Equity {code}"),
            description: None,
            kind: "equity".into(),
            normal_balance: "credit".into(),
            parent: None,
        })
        .to_vec();
    declare_accounts(&db.pool, &chart, &stamp).await.unwrap();

    // 3500 is first posted to in March, 3600 never, and 3700 in and out
    // again within January, so it stands at zero.
    let post = async |month: u32, debit: &str, credit: &str, cents: i64| {
        seed_entry(
            &db,
            "finance.manual.entry",
            NaiveDate::from_ymd_opt(2026, month, 10).unwrap(),
            &json!({"lines": [
                {"account_code": debit, "debit_cents": cents},
                {"account_code": credit, "credit_cents": cents},
            ]}),
            &format!("{month}-{debit}-{credit}"),
        )
        .await;
    };
    post(1, "1000", "3000", 900).await;
    post(1, "1000", "3700", 400).await;
    post(1, "3700", "1000", 400).await;
    post(3, "1000", "3500", 50).await;

    let cases: [(&str, &[(&str, i64)]); 4] = [
        ("2025-12-31", &[]),
        ("2026-01-31", &[("3000", 900), ("3700", 0)]),
        ("2026-02-28", &[("3000", 900), ("3700", 0)]),
        ("2026-03-31", &[("3000", 900), ("3500", 50), ("3700", 0)]),
    ];
    for (as_of, equity) in cases {
        let path = format!("/api/ledger/balance-sheet?as_of={as_of}");
        let (status, body) = get(router(chart_state(&db)), &path).await;
        assert_eq!(status, StatusCode::OK, "{as_of}: {body}");
        let drawn: Vec<(&str, i64)> = body["equity"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| {
                (
                    l["account_code"].as_str().unwrap(),
                    l["amount_cents"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(drawn, equity, "{as_of}");
        let total: i64 = equity.iter().map(|l| l.1).sum();
        assert_eq!(body["total_equity_cents"], total, "{as_of}");
        assert_eq!(body["balanced"], true, "{as_of}");
    }
}

// ---------------------------------------------------------------------------
// A lookup that failed is not a "no" (backlog ef745735)
// ---------------------------------------------------------------------------

/// Every door that asks the books a question before it writes: while the
/// table it asks cannot be read, the answer is an error naming that
/// read, and nothing is written. Each read its own failure as "no" — the
/// kind is not registered, the row does not exist yet, the remittance is
/// not too large — and went on. Each request here is one the next step
/// answers in its own words when the lookup is skipped, and the control
/// after each is that answer, from a lookup that really read "no"; the
/// last one's is the row it writes.
#[tokio::test(flavor = "multi_thread")]
async fn a_lookup_that_fails_is_an_error_naming_the_read() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    seed_sales_tax_accrual(&db, "inv-1", 10_000).await;
    sqlx::query(
        "INSERT INTO tax_filings (id, kind, jurisdiction, period_start, period_end, due_on, \
                                  amount_cents, liability_account, status) \
         VALUES ('tf-over', 'sales', 'US-CA', '2026-03-01', '2026-03-31', '2026-04-20', \
                 15000, '2300', 'accrued')",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    let filing = |kind: &str| {
        json!({"id": "tf-1", "kind": kind, "jurisdiction": "US-OR",
               "period_start": "2026-03-01", "period_end": "2026-03-31",
               "due_on": "2026-04-20", "amount_cents": 1})
    };
    let payroll = json!({
        "id": "pr-1", "run_date": "2026-04-15",
        "period_start": "2026-04-01", "period_end": "2026-04-14",
        "employer_tax_cents": 0, "provider": "adp",
        "lines": [{"employee_id": "emp-1", "gross_cents": 100, "withheld_cents": 30,
                   "net_cents": 99, "department": "finance", "role": "controller"}],
    });
    let synthesize = json!({
        "run_date": "2026-04-15", "period_start": "2026-04-01", "period_end": "2026-04-14",
        "periods_per_year": 26, "withholding_bps": 2200, "employer_cost_bps": 1500,
    });
    let settlement = json!({
        "id": "set-1", "invoice_id": "inv-1", "account_id": "prac-1",
        "amount_cents": 2_000, "currency": "USD", "received_on": "2026-03-20",
        "bank_provider": "chase", "payment_method": "ach",
    });
    // (table, path, body, the read the error names, the control's answer)
    let cases = [
        (
            "tax_filings",
            "/api/ledger/tax-filings",
            filing("no-such-kind"),
            "tax filing `tf-1`",
            (StatusCode::BAD_REQUEST, "unknown tax kind `no-such-kind`"),
        ),
        (
            "tax_kinds",
            "/api/ledger/tax-filings",
            filing("no-such-kind"),
            "tax kind `no-such-kind`",
            (StatusCode::BAD_REQUEST, "unknown tax kind `no-such-kind`"),
        ),
        (
            "gl_journal_lines",
            "/api/ledger/tax-filings/tf-over/remit",
            json!({"filed_on": "2026-04-20"}),
            "the accrued balance of 2300",
            (StatusCode::CONFLICT, "exceeds accrued liability $100"),
        ),
        (
            "payroll_runs",
            "/api/ledger/payroll-runs",
            payroll,
            "payroll run `pr-1`",
            (StatusCode::BAD_REQUEST, "net (99) != gross (100)"),
        ),
        (
            "payroll_runs",
            "/api/ledger/payroll-runs/synthesize",
            synthesize,
            "payroll run `payroll-20260415`",
            (StatusCode::BAD_REQUEST, "no eligible employees"),
        ),
        (
            "bank_settlements",
            "/api/ledger/bank-settlements",
            settlement,
            "bank settlement `set-1`",
            (StatusCode::OK, "pending"),
        ),
    ];
    let rename = async |from: &str, to: &str| {
        sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .execute(&db.pool)
            .await
            .unwrap();
    };
    let written = "SELECT (SELECT count(*) FROM tax_filings) + (SELECT count(*) FROM event_outbox) \
                   + (SELECT count(*) FROM bank_settlements) + (SELECT count(*) FROM payroll_runs) \
                   + (SELECT count(*) FROM financial_facts)";
    let before = count(&db, written).await;

    let mut wrong = Vec::new();
    for (table, path, body, named, (answer, says)) in cases {
        rename(table, "unreadable").await;
        let (status, out) = post_signed(router(chart_state(&db)), path, body.clone()).await;
        rename("unreadable", table).await;
        let text = out.as_str().unwrap_or_default();
        if status != StatusCode::INTERNAL_SERVER_ERROR
            || !text.contains(&format!("could not read {named}"))
            || !text.contains(table)
        {
            wrong.push(format!("{path} without {table}: {status} {out}"));
        }

        assert_eq!(count(&db, written).await, before, "{path}: nothing landed");

        let (status, out) = post_signed(router(chart_state(&db)), path, body).await;
        assert_eq!(status, answer, "{path}, the control: {out}");
        assert!(out.to_string().contains(says), "{path}: {out}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    // A kind that exists is the caller the old answer misled, and the
    // same POST books once the registry reads.
    rename("tax_kinds", "unreadable").await;
    let (status, out) = post_signed(
        router(chart_state(&db)),
        "/api/ledger/tax-filings",
        filing("sales"),
    )
    .await;
    rename("unreadable", "tax_kinds").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
    let (status, out) = post_signed(
        router(chart_state(&db)),
        "/api/ledger/tax-filings",
        filing("sales"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

// ---------------------------------------------------------------------------
// One income definition (backlog 164f6f4c, f09d5a12)
// ---------------------------------------------------------------------------

async fn post_manual(db: &TestDb, on: (i32, u32, u32), debit: &str, credit: &str, cents: i64) {
    seed_entry(
        db,
        "finance.manual.entry",
        NaiveDate::from_ymd_opt(on.0, on.1, on.2).unwrap(),
        &json!({"lines": [
            {"account_code": debit, "debit_cents": cents},
            {"account_code": credit, "credit_cents": cents},
        ]}),
        &format!("{on:?}-{debit}-{credit}-{cents}"),
    )
    .await;
}

async fn income(db: &TestDb, from: &str, to: &str) -> Value {
    let path = format!("/api/ledger/income-statement?from={from}&to={to}");
    let (status, body) = get(router(chart_state(db)), &path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The cash flow statement's net income, the figure beside it.
async fn cash_flow_net(db: &TestDb, from: &str, to: &str) -> i64 {
    let path = format!("/api/ledger/cash-flow?from={from}&to={to}");
    let (status, body) = get(router(chart_state(db)), &path).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["net_income_cents"].as_i64().unwrap()
}

/// The amount an income-tax filing for the quarter starting `start` (its
/// first day, and last) derives from the quarter before it.
async fn income_tax(db: &TestDb, start: &str, end: &str) -> i64 {
    let (status, body) = post_signed(
        router(chart_state(db)),
        "/api/ledger/tax-filings",
        json!({"id": format!("tf-income-{start}"), "kind": "income",
               "jurisdiction": "US-FEDERAL", "period_start": start, "period_end": end,
               "due_on": end, "amount_cents": 1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["amount_cents"].as_i64().unwrap()
}

/// A chart whose codes do not follow its kinds. The cash flow statement
/// and the income tax went by code, so each read a different company
/// than the income statement beside it.
#[tokio::test(flavor = "multi_thread")]
async fn every_income_figure_goes_by_kind_on_a_chart_whose_codes_do_not() {
    use boss_ledger::chart::{AccountInput, declare_accounts};

    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    let stamp = boss_core::publisher::EventStamp::new(
        "ledger",
        boss_core::actor::ActorId::Automation("tenant-seed".into()),
    );
    let chart: Vec<AccountInput> = [
        ("8100", "revenue", "credit"),
        ("5900", "revenue", "credit"),
        ("4900", "expense", "debit"),
        ("7100", "expense", "debit"),
        ("5800", "asset", "debit"),
        ("6800", "liability", "credit"),
        ("4800", "equity", "credit"),
    ]
    .map(|(code, kind, side)| AccountInput {
        code: code.into(),
        name: format!("{kind} {code}"),
        description: None,
        kind: kind.into(),
        normal_balance: side.into(),
        parent: None,
    })
    .to_vec();
    declare_accounts(&db.pool, &chart, &stamp).await.unwrap();

    // Powers of ten apart, so a figure names the accounts it counted.
    let on = (2026, 2, 10);
    for (debit, credit, cents) in [
        ("1100", "4120", 10_000_000),
        ("1100", "8100", 1_000_000),
        ("1100", "5900", 2_000_000),
        ("4900", "2100", 300_000),
        ("7100", "2100", 40_000),
        ("5100", "2100", 5_000),
        ("6200", "2100", 600),
        // In and out again: a line at zero is not drawn.
        ("6300", "2100", 50_000_000),
        ("2100", "6300", 50_000_000),
        // Not income, whatever their codes say.
        ("5800", "2100", 70),
        ("1100", "6800", 8),
        ("1100", "4800", 9),
    ] {
        post_manual(&db, on, debit, credit, cents).await;
    }

    let net = 13_000_000 - 345_600;
    let body = income(&db, "2026-01-01", "2026-03-31").await;
    assert_eq!(body["total_revenue_cents"], 13_000_000);
    assert_eq!(body["total_cogs_cents"], 5_000);
    assert_eq!(body["gross_profit_cents"], 12_995_000);
    assert_eq!(body["total_operating_expenses_cents"], 340_600);
    assert_eq!(body["net_income_cents"], net);
    let drawn: Vec<(&str, &str, i64)> = ["revenue", "cogs", "operating_expenses"]
        .into_iter()
        .flat_map(|s| body[s].as_array().unwrap().iter().map(move |l| (s, l)))
        .map(|(s, l)| {
            (
                s,
                l["account_code"].as_str().unwrap(),
                l["amount_cents"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        drawn,
        [
            ("revenue", "4120", 10_000_000),
            ("revenue", "5900", 2_000_000),
            ("revenue", "8100", 1_000_000),
            ("cogs", "5100", 5_000),
            ("operating_expenses", "4900", 300_000),
            ("operating_expenses", "6200", 600),
            ("operating_expenses", "7100", 40_000),
        ]
    );

    let cash_flow = cash_flow_net(&db, "2026-01-01", "2026-03-31").await;
    let tax = income_tax(&db, "2026-04-01", "2026-06-30").await;
    let twenty_one_percent = (net as f64 * 0.21).round() as i64;
    assert_eq!((cash_flow, tax), (net, twenty_one_percent));
}

/// The trial balance draws the same accounts with a date as without one:
/// every account in the chart, an account with no activity by the date
/// at zero. The monthly close package tells its reader so ("present in
/// the trial balance for completeness", monthlyClose.ts), and it always
/// asks with a date.
#[tokio::test(flavor = "multi_thread")]
async fn the_trial_balance_draws_every_account_on_every_date() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    post_manual(&db, (2026, 1, 31), "1000", "3000", 900).await;
    post_manual(&db, (2026, 2, 1), "1100", "4120", 70).await;

    let rows = async |query: &str| {
        let path = format!("/api/ledger/trial-balance{query}");
        let (status, body) = get(router(chart_state(&db)), &path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["balanced"], true, "{query}");
        let rows: Vec<(String, i64)> = body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["account_code"].as_str().unwrap().to_string(),
                    r["balance_cents"].as_i64().unwrap(),
                )
            })
            .collect();
        (rows, body["total_debits_cents"].as_i64().unwrap())
    };
    let (undated, total) = rows("").await;
    assert_eq!(total, 970);
    assert_eq!(
        undated.len() as i64,
        count(&db, "SELECT count(*) FROM gl_accounts").await
    );

    let cases: [(&str, &[(&str, i64)], i64); 4] = [
        ("2025-12-31", &[], 0),
        ("2026-01-31", &[("1000", 900), ("3000", 900)], 900),
        (
            "2026-02-01",
            &[("1000", 900), ("1100", 70), ("3000", 900), ("4120", 70)],
            970,
        ),
        (
            "2027-01-01",
            &[("1000", 900), ("1100", 70), ("3000", 900), ("4120", 70)],
            970,
        ),
    ];
    for (as_of, moved, total) in cases {
        let (dated, debits) = rows(&format!("?as_of={as_of}")).await;
        assert_eq!(debits, total, "{as_of}");
        let codes =
            |rows: &[(String, i64)]| -> Vec<String> { rows.iter().map(|r| r.0.clone()).collect() };
        assert_eq!(codes(&dated), codes(&undated), "{as_of}");
        let standing: Vec<(&str, i64)> = dated
            .iter()
            .filter(|r| r.1 != 0)
            .map(|r| (r.0.as_str(), r.1))
            .collect();
        assert_eq!(standing, moved, "{as_of}");
    }
}

/// Closing a year moves its balances to retained earnings on its last
/// day. That is not activity: no income figure moves when a year closes,
/// over the year, over a window spanning its end, or after a rebuild.
/// The statement over the closed year read zero, and one spanning its
/// end lost the whole year. The balances the close exists to move do
/// move.
#[tokio::test(flavor = "multi_thread")]
async fn closing_a_year_moves_no_income_figure() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    for (on, debit, credit, cents) in [
        ((2026, 2, 10), "1100", "4120", 1_000_000),
        ((2026, 2, 10), "5100", "2100", 200_000),
        ((2026, 11, 10), "1100", "4100", 500_000),
        ((2026, 11, 10), "6200", "2100", 100_000),
        // Real activity on the closing date itself is still activity.
        ((2026, 12, 31), "1100", "4100", 30_000),
        ((2027, 1, 20), "1100", "4120", 40_000),
        ((2027, 1, 20), "5100", "2100", 5_000),
    ] {
        post_manual(&db, on, debit, credit, cents).await;
    }

    // (window, revenue, cogs, operating expenses)
    let windows = [
        ("2026-01-01", "2026-12-31", 1_530_000, 200_000, 100_000),
        ("2026-03-01", "2027-03-01", 570_000, 5_000, 100_000),
        ("2026-12-31", "2026-12-31", 30_000, 0, 0),
        ("2026-01-01", "2026-06-30", 1_000_000, 200_000, 0),
        ("2027-01-01", "2027-12-31", 40_000, 5_000, 0),
    ];
    let as_the_books_stand = async |when: &str| {
        for (from, to, revenue, cogs, opex) in windows {
            let body = income(&db, from, to).await;
            assert_eq!(
                (
                    body["total_revenue_cents"].as_i64(),
                    body["total_cogs_cents"].as_i64(),
                    body["total_operating_expenses_cents"].as_i64(),
                    body["net_income_cents"].as_i64(),
                    cash_flow_net(&db, from, to).await,
                ),
                (
                    Some(revenue),
                    Some(cogs),
                    Some(opex),
                    Some(revenue - cogs - opex),
                    revenue - cogs - opex,
                ),
                "{when}, {from} to {to}: {body}"
            );
        }
    };
    as_the_books_stand("before the close").await;

    let (status, year) = post_signed(
        router(chart_state(&db)),
        "/api/ledger/periods",
        json!({"year": 2026}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{year}");
    let (status, body) = close_year_reviewed(&db, year["id"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["net_income_cents"], 1_230_000);

    as_the_books_stand("after the close").await;

    // The close did what it is for, and the balance statements show it.
    let balances = async |when: &str| {
        let (_, tb) = get(
            router(chart_state(&db)),
            "/api/ledger/trial-balance?as_of=2026-12-31",
        )
        .await;
        let standing: Vec<(&str, i64)> = tb["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["account_code"].as_str().unwrap(),
                    r["balance_cents"].as_i64().unwrap(),
                )
            })
            .filter(|r| r.1 != 0)
            .collect();
        assert_eq!(
            standing,
            [("1100", 1_530_000), ("2100", 300_000), ("3000", 1_230_000)],
            "{when}"
        );
        let (_, bs) = get(
            router(chart_state(&db)),
            "/api/ledger/balance-sheet?as_of=2026-12-31",
        )
        .await;
        assert_eq!(bs["total_equity_cents"], 1_230_000, "{when}");
        assert_eq!(bs["balanced"], true, "{when}");
    };
    balances("after the close").await;

    // A rebuild with the year still locked leaves the closing entry where
    // it is, and one with the year reopened posts it again.
    boss_ledger::rebuild(&db.pool).await.unwrap();
    as_the_books_stand("rebuilt").await;
    balances("rebuilt").await;
    let reopened = sqlx::query("UPDATE gl_periods SET status = 'open' WHERE kind = 'year'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(reopened.rows_affected(), 1);
    boss_ledger::rebuild(&db.pool).await.unwrap();
    as_the_books_stand("rebuilt with the year reopened").await;
    balances("rebuilt with the year reopened").await;

    // 21% of the quarter before: 35,000 of 2027, and the 430,000 of the
    // quarter whose last day the close posts on. In that order, because
    // a filing accrues an expense of the quarter it is for.
    assert_eq!(
        income_tax(&db, "2027-04-01", "2027-06-30").await,
        7_350,
        "the quarter after the close"
    );
    assert_eq!(
        income_tax(&db, "2027-01-01", "2027-03-31").await,
        90_300,
        "the quarter the close ends"
    );
}

/// A superseded fact drops its entries at once and leaves the daily
/// rollup as it was until the next rebuild. A filing's amount is never
/// recomputed, so it goes by the entries.
#[tokio::test(flavor = "multi_thread")]
async fn an_income_tax_filing_leaves_a_superseded_fact_out_at_once() {
    let db = TestDb::new().await;
    db.declare_revenue_categories_of("brewery").await;
    post_manual(&db, (2026, 2, 10), "1100", "4120", 1_000_000).await;
    post_manual(&db, (2026, 2, 11), "1100", "4120", 500_000).await;
    // The quarter's first day is in it; the days either side are not.
    post_manual(&db, (2026, 1, 1), "1100", "4120", 100_000).await;
    post_manual(&db, (2025, 12, 31), "1100", "4120", 9_000_000).await;
    post_manual(&db, (2026, 4, 1), "1100", "4120", 7_000_000).await;

    let mut tx = db.pool.begin().await.unwrap();
    let outcome = boss_ledger::apply_supersede_in_tx(
        &mut tx,
        &boss_ledger::SupersedeRequest {
            kind: "finance.manual.entry".into(),
            source_table: Some("invoices".into()),
            source_id: Some("(2026, 2, 11)-1100-4120-500000".into()),
            reason: "entered twice".into(),
            superseded_by: None,
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(
            outcome,
            boss_ledger::SupersedeOutcome::Applied {
                entries_dropped: 1,
                ..
            }
        ),
        "{outcome:?}"
    );
    tx.commit().await.unwrap();

    assert_eq!(income_tax(&db, "2026-04-01", "2026-06-30").await, 231_000);
}
