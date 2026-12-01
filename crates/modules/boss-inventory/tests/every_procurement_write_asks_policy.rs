//! Every write the inventory service serves asks policy first and is
//! recorded as the caller that signed it, but the one named in
//! [`ASK_NO_POLICY_YET`] (backlogs bfc23f84, the vendor CRM; 134b88e6,
//! the rest, 2026-12-01).
//!
//! WHY IT EXISTS. The seven writes of `procurement/http.rs` took no
//! caller: any session that reached the service could write or remove a
//! vendor's contacts, interactions, account team and contracts. Two of
//! them then took WHO from the body — an interaction's author
//! (`actor_id`) and who removed one (`deleted_by`) — so a call could be
//! recorded as anyone's. The thirteen writes of `http.rs` took the
//! caller, asked nothing of it, and recorded an unsigned call as
//! `automation:platform`: vendors, orders, bills and their payment, stock
//! and the overhead entry were any session's to write.
//!
//! THE ROUTE LIST IS DERIVED, NOT TYPED (CLAUDE.md §9a): every method
//! but GET the two routers declare must be a row of [`WRITES`] or of
//! [`ASK_NO_POLICY_YET`], and every row of both is sent. A row of the
//! second that starts asking must leave it: until 134b88e6 that list was
//! held to the routes alone, so it stayed green while naming a door that
//! asked.
//!
//! TWO ADAPTERS. Refusals are judged over a store no connection reaches,
//! so a door that touched it first would answer 500; what is recorded is
//! read off Postgres (`TestDb`). The vendor CRM has no in-memory store
//! and no port — its handlers hold a `PgPool` — so only the rest of the
//! service is judged over `InMemoryInventory` as well.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_core::publisher::DomainPublisher;
use boss_inventory::http::{InventoryApiState, router};
use boss_inventory::procurement::http::{ProcurementApiState, router as crm_router};
use boss_inventory::types::{InventoryItem, PurchaseOrder, Vendor};
use boss_inventory::{InMemoryInventory, PgInventory};
use boss_policy_client::controls::{
    CREATE_LEDGER, CREATE_PURCHASE_ORDER, DELETE_PURCHASE_ORDER, UPDATE_PART, UPDATE_PURCHASE_ORDER,
};
use boss_policy_client::{
    Action, Decision, FakePolicyClient, Pair, PermissivePolicyClient, PolicyClient,
    PolicyClientError, Predicate, Resource, Scope, SimBypassPolicyClient, User,
};
use boss_testing::dark_port::{DarkPort, dark_port};
use boss_testing::{RecordingEventBus, TestDb};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// Who the seeded rows name, and the one employee the store holds.
const BUYER: &str = "emp-buyer-pin";
/// Carried by every seeded row, and by no refusal.
const MARK: &str = "mark-crm-pin";
/// The keys these doors were told an actor under.
const KEYS: [&str; 2] = ["actor_id", "deleted_by"];

struct Write {
    /// What the door asks — and, in [`ASK_NO_POLICY_YET`], would ask.
    pair: Pair,
    method: &'static str,
    /// The path the router declares.
    route: &'static str,
    /// The same path over the seeded rows.
    path: &'static str,
    body: fn() -> Value,
}

fn none() -> Value {
    Value::Null
}

/// In an order one store takes them all: the bill is posted before the
/// run that pays it.
const WRITES: &[Write] = &[
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendors/{id}/contacts",
        path: "/api/inventory/vendors/vnd-pin/contacts",
        body: || json!({ "id": "vc-new", "vendor_id": "", "name": "n", "role": "executive", "email": "n@example.com" }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendors/{id}/interactions",
        path: "/api/inventory/vendors/vnd-pin/interactions",
        body: || json!({ "id": "vi-new", "vendor_id": "", "kind": "call", "body": "written" }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendors/{id}/account-team",
        path: "/api/inventory/vendors/vnd-pin/account-team",
        body: || json!({ "id": "vat-new", "vendor_id": "", "employee_id": BUYER, "role": "primary" }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendors/{id}/contracts",
        path: "/api/inventory/vendors/vnd-pin/contracts",
        body: || json!({ "id": "vk-new", "vendor_id": "", "kind": "nda", "title": "t", "effective_on": "2026-01-01" }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "delete",
        route: "/api/inventory/vendors/{vendor_id}/interactions/{id}",
        path: "/api/inventory/vendors/vnd-pin/interactions/vi-pin",
        body: none,
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "delete",
        route: "/api/inventory/vendors/{vendor_id}/account-team/{role}",
        path: "/api/inventory/vendors/vnd-pin/account-team/backup",
        body: none,
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "delete",
        route: "/api/inventory/vendors/{vendor_id}/contacts/{id}",
        path: "/api/inventory/vendors/vnd-pin/contacts/vc-pin",
        body: none,
    },
    Write {
        pair: CREATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendors",
        path: "/api/inventory/vendors",
        body: || json!({ "id": "vnd-new", "name": "n" }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "put",
        route: "/api/inventory/vendors/{id}",
        path: "/api/inventory/vendors/vnd-pin",
        body: || json!({ "name": "renamed" }),
    },
    Write {
        pair: DELETE_PURCHASE_ORDER,
        method: "delete",
        route: "/api/inventory/vendors/{id}",
        path: "/api/inventory/vendors/vnd-gone",
        body: none,
    },
    Write {
        pair: CREATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/orders/create",
        path: "/api/inventory/orders/create",
        body: || json!({ "vendor": "vnd-pin", "lines": [{ "part_sku": "sku-pin", "qty": 2, "unit_cost_cents": 50, "currency": "USD" }] }),
    },
    Write {
        pair: CREATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/orders/batch",
        path: "/api/inventory/orders/batch",
        body: || json!([{ "id": "po-new", "vendor": "vnd-pin", "status": "submitted", "placed_on": "2026-04-01", "lines": [{ "part_sku": "sku-pin", "qty": 2, "unit_cost_cents": 50, "currency": "USD" }] }, { "id": "po-next", "vendor": "vnd-pin", "status": "submitted", "placed_on": "2026-04-01", "lines": [{ "part_sku": "sku-pin", "qty": 2, "unit_cost_cents": 50, "currency": "USD" }] }]),
    },
    Write {
        pair: CREATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendor-invoices",
        path: "/api/inventory/vendor-invoices",
        body: || json!({ "id": "bill-new", "po_id": "po-pin", "vendor": "vnd-pin", "vendor_invoice_no": "n-1", "amount_cents": 100, "received_on": "2026-04-10", "matched_on": "2026-04-11", "approved_on": "2026-04-12", "paid_on": null, "status": "approved", "discrepancy_cents": null, "discrepancy_kind": null }),
    },
    Write {
        pair: UPDATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendor-invoices/batch-pay",
        path: "/api/inventory/vendor-invoices/batch-pay",
        body: || json!({ "paid_on": "2026-04-20" }),
    },
    Write {
        pair: CREATE_PURCHASE_ORDER,
        method: "post",
        route: "/api/inventory/vendor-invoices/from-po/{po_id}",
        path: "/api/inventory/vendor-invoices/from-po/po-pin",
        body: || json!({}),
    },
    Write {
        pair: UPDATE_PART,
        method: "post",
        route: "/api/inventory/items/batch",
        path: "/api/inventory/items/batch",
        body: || json!([{ "part_sku": "sku-new", "bin": "A-01", "on_hand": 10, "allocated": 0, "reorder_point": 1, "reorder_qty": 5, "trailing_90d_usage": 0, "value_cents": 1000 }, { "part_sku": "sku-next", "bin": "A-01", "on_hand": 10, "allocated": 0, "reorder_point": 1, "reorder_qty": 5, "trailing_90d_usage": 0, "value_cents": 1000 }]),
    },
    Write {
        pair: UPDATE_PART,
        method: "post",
        route: "/api/inventory/items/{part_sku}/consume",
        path: "/api/inventory/items/sku-pin/consume",
        body: || json!({ "qty": 1 }),
    },
    Write {
        pair: UPDATE_PART,
        method: "post",
        route: "/api/inventory/items/{part_sku}/receive",
        path: "/api/inventory/items/sku-pin/receive",
        body: || json!({ "qty": 1, "unit_cost_cents": 50 }),
    },
    Write {
        pair: CREATE_LEDGER,
        method: "post",
        route: "/api/inventory/overhead-absorbed",
        path: "/api/inventory/overhead-absorbed",
        body: || json!({ "total_cost_cents": 100, "debit_account": "1310", "credit_account": "6100", "step_id": "step-pin" }),
    },
];

/// The writes that ask no policy yet, each with the reason. An order's
/// status is written by the Finance approvals tab, which draws its button
/// for roles that hold no `update` on `purchase-order`: gating it needs a
/// grant or a hidden button, which is David's to choose (134b88e6).
const ASK_NO_POLICY_YET: &[Write] = &[Write {
    pair: UPDATE_PURCHASE_ORDER,
    method: "put",
    route: "/api/inventory/orders/{id}/status",
    path: "/api/inventory/orders/po-pin/status",
    body: || json!({ "status": "in-transit" }),
}];

/// Where a request names who wrote it, and under which key.
#[derive(Clone, Copy, Debug)]
enum Claim<'a> {
    Nobody,
    Query(&'a str, &'a str),
    Body(&'a str, &'a Value),
}

impl Write {
    fn name(&self) -> String {
        format!("{} {}", self.method, self.route)
    }

    async fn send(
        &self,
        app: Router,
        user: Option<&str>,
        claim: Claim<'_>,
    ) -> (StatusCode, String) {
        let path = match claim {
            Claim::Query(key, who) => format!("{}?{key}={who}", self.path),
            _ => self.path.to_string(),
        };
        let mut req = Request::builder()
            .method(self.method.to_uppercase().as_str())
            .uri(path);
        if let Some(user) = user {
            req = req.header("x-boss-user", user);
        }
        let body = match (claim, (self.body)()) {
            (Claim::Body(key, who), Value::Null) => json!({ key: who }),
            (Claim::Body(key, who), mut body) => {
                let said = match &mut body {
                    Value::Array(elements) => elements.last_mut().expect("a batch of two"),
                    one => one,
                };
                said[key] = who.clone();
                body
            }
            (_, body) => body,
        };
        let body = if body.is_null() {
            Body::empty()
        } else {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        };
        let resp = app.oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }
}

/// Answers as `inner` does and keeps every question it is asked.
struct Recording {
    inner: FakePolicyClient,
    asked: Mutex<Vec<(Action, Option<Resource>)>>,
}

impl Recording {
    fn over(inner: FakePolicyClient) -> Arc<Self> {
        Arc::new(Self {
            inner,
            asked: Mutex::default(),
        })
    }

    /// Whether `pair` was asked, once, and nothing else was.
    fn asked_only(&self, pair: Pair) -> bool {
        *self.asked.lock().unwrap() == [(pair.action(), Some(pair.resource()))]
    }
}

#[async_trait]
impl PolicyClient for Recording {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<Decision, PolicyClientError> {
        let question = (action, Some(resource.clone()));
        self.asked.lock().unwrap().push(question);
        self.inner.check(user, action, resource).await
    }
    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<Predicate, PolicyClientError> {
        self.asked.lock().unwrap().push((Action::Read, None));
        self.inner.scope_predicate(user, resource).await
    }
}

/// A tenant role granted every other verb on what the door asks.
const READER: &str = "every-other-verb";
/// A tenant role granted the write, on some of the rows.
const SCOPED: &str = "some-rows-only";
/// A tenant role granted the same verb on the sibling resources.
const NEIGHBOUR: &str = "sibling-writer";

/// The core defaults, plus the tenant grants above, for a door asking
/// `pair`, the narrower of them at `scope`.
fn rules_at(pair: Pair, scope: Scope) -> FakePolicyClient {
    let verbs = [
        Action::Read,
        Action::Create,
        Action::Update,
        Action::Close,
        Action::SignOff,
        Action::Delete,
        Action::Publish,
        Action::Retire,
    ];
    let siblings = [
        Resource::purchase_order(),
        Resource::part(),
        Resource::ledger(),
        Resource::agreement(),
        Resource::account(),
        Resource::invoice(),
    ];
    let rules = FakePolicyClient::builder().with_default_rules().allow(
        SCOPED,
        pair.action(),
        pair.resource(),
        scope,
    );
    let rules = verbs
        .into_iter()
        .filter(|verb| *verb != pair.action())
        .fold(rules, |rules, verb| {
            rules.allow(READER, verb, pair.resource(), Scope::All)
        });
    siblings
        .into_iter()
        .filter(|sibling| *sibling != pair.resource())
        .fold(rules, |rules, sibling| {
            rules.allow(NEIGHBOUR, pair.action(), sibling, Scope::All)
        })
        .build()
}

fn rules(pair: Pair) -> FakePolicyClient {
    rules_at(pair, Scope::Team)
}

/// Both routers over one store, merged as the binary merges them.
fn app(pool: &PgPool, policy: Arc<dyn PolicyClient>, publisher: Option<DomainPublisher>) -> Router {
    let clock = Arc::new(boss_clock_client::WallClockClient);
    router(InventoryApiState {
        inventory: Arc::new(PgInventory::new(pool.clone())),
        publisher: publisher.clone(),
        clients: None,
        classes_client: None,
        clock: clock.clone(),
        policy: policy.clone(),
    })
    .merge(crm_router(ProcurementApiState {
        pool: pool.clone(),
        publisher,
        clock,
        policy,
    }))
}

/// The same over a store no connection reaches.
fn dark_app(dark: &DarkPort, policy: Arc<dyn PolicyClient>) -> Router {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(100))
        .connect_lazy(&format!("postgres://nobody@{}/none", dark.addr))
        .expect("a lazy pool opens nothing");
    app(&pool, policy, None)
}

/// A database holding one vendor and one of every record about it, one
/// placed order, one part and the cash a bill is paid from.
async fn store() -> TestDb {
    let db = TestDb::new().await;
    for sql in [
        "INSERT INTO locations (id, name, kind, timezone) VALUES ('loc-pin', 'HQ', 'hq', 'UTC')",
        "INSERT INTO employees (id, name, email, role, department, hire_date, location, \
         employment_type, status) VALUES ('emp-buyer-pin', 'Buyer', 'buyer-pin@boss.io', \
         'parts-buyer', 'finance', '2024-01-15', 'loc-pin', 'full-time', 'active')",
        "INSERT INTO vendors (id, name) VALUES ('vnd-pin', 'mark-crm-pin'), \
         ('vnd-gone', 'mark-crm-pin')",
        "INSERT INTO purchase_orders (id, vendor, status, placed_on, expected_on) \
         VALUES ('po-pin', 'vnd-pin', 'submitted', '2026-04-01', '2026-04-11')",
        "INSERT INTO purchase_order_lines (po_id, part_sku, qty, unit_cost_cents) \
         VALUES ('po-pin', 'sku-pin', 2, 50)",
        "INSERT INTO inventory_items (part_sku, bin, on_hand, allocated, reorder_point, \
         reorder_qty, trailing_90d_usage, value_cents) \
         VALUES ('sku-pin', 'mark-crm-pin', 100, 0, 1, 1, 0, 5000)",
        "INSERT INTO vendor_contacts (id, vendor_id, name, role, email) \
         VALUES ('vc-pin', 'vnd-pin', 'mark-crm-pin', 'sales-rep', 'm@example.com')",
        "INSERT INTO vendor_interactions (id, vendor_id, actor_id, kind, body) \
         VALUES ('vi-pin', 'vnd-pin', 'emp-buyer-pin', 'call', 'mark-crm-pin')",
        "INSERT INTO vendor_account_team (id, vendor_id, employee_id, role, notes) \
         VALUES ('vat-pin', 'vnd-pin', 'emp-buyer-pin', 'backup', 'mark-crm-pin')",
        "INSERT INTO vendor_contracts (id, vendor_id, kind, title, effective_on) \
         VALUES ('vk-pin', 'vnd-pin', 'nda', 'mark-crm-pin', '2026-01-01')",
    ] {
        sqlx::query(sql)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    seed_cash(&db.pool).await;
    db
}

/// Opening cash: the ledger refuses a payment that would take 1000 below
/// zero.
async fn seed_cash(pool: &PgPool) {
    let id = uuid::Uuid::new_v4();
    let kind = "finance.manual.entry";
    let happened_on = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let payload = json!({ "lines": [
        { "account_code": "1000", "debit_cents": 100_000, "memo": "opening cash" },
        { "account_code": "3000", "credit_cents": 100_000, "memo": "opening capital" },
    ]});
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO financial_facts (id, kind, happened_on, payload, source_table, source_id, \
         created_by) VALUES ($1, $2, $3, $4, 'manual_entries', 'opening-cash', 'test')",
    )
    .bind(id)
    .bind(kind)
    .bind(happened_on)
    .bind(&payload)
    .execute(&mut *tx)
    .await
    .unwrap();
    let fact = boss_ledger::FactRef {
        id,
        kind,
        happened_on,
        payload: &payload,
    };
    boss_ledger::post_fact_in_tx(&mut tx, &fact).await.unwrap();
    tx.commit().await.unwrap();
}

/// The header the gateway forwards for a session in `role`.
fn session(id: &str, role: &str) -> String {
    json!({
        "id": id,
        "role": role,
        "access_tier": "user",
        "territory_account_ids": [],
        "direct_report_ids": [BUYER],
        "department": "finance",
    })
    .to_string()
}

fn crate_file(rel: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every `<method> <path>` but the reads that `file`'s router declares.
fn writes_of(file: &str, signature: &str) -> BTreeSet<String> {
    let src = crate_file(file);
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("{file}: no `{signature}`"));
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").expect("the router closes")];
    let calls: Vec<&str> = body.split(".route(").skip(1).collect();
    // A route mounted any other way is one this reader cannot see.
    for unseen in [
        ".nest",
        ".merge(",
        "route_service(",
        ".fallback",
        "any(",
        "on(",
    ] {
        assert!(!body.contains(unseen), "{file}: the router calls {unseen}");
    }
    calls
        .iter()
        .flat_map(|call| {
            let lit = call
                .trim_start()
                .strip_prefix('"')
                .unwrap_or_else(|| panic!("{file}: a route path is not a literal: {call}"));
            let (path, rest) = lit.split_once('"').expect("the path closes");
            ["post(", "put(", "patch(", "delete("]
                .into_iter()
                .filter(move |m| {
                    rest.match_indices(m).any(|(i, _)| {
                        rest[..i]
                            .chars()
                            .next_back()
                            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
                    })
                })
                .map(move |m| format!("{} {path}", m.trim_end_matches('(')))
        })
        .collect()
}

#[test]
fn every_write_route_the_binary_serves_is_named() {
    let listed = || WRITES.iter().chain(ASK_NO_POLICY_YET);
    let rows: BTreeSet<String> = listed().map(Write::name).collect();
    assert_eq!(rows.len(), listed().count(), "a write is listed twice");
    let mut served = writes_of("src/procurement/http.rs", "pub fn router(");
    served.extend(writes_of("src/http.rs", "pub fn router<"));
    assert_eq!(
        served, rows,
        "left: the writes the two routers serve; right: the rows of WRITES and of \
         ASK_NO_POLICY_YET. A write asks signed_write first and has a row in WRITES that \
         sends it"
    );
    let bin = crate_file("src/bin/boss_inventory_api.rs");
    let main = &bin[..bin.find("#[cfg(test)]").expect("the test module")];
    assert_eq!(
        main.matches(".merge(").count() + main.matches(".route(").count(),
        2,
        "the binary serves the domain router, this one and the role report, and no other"
    );
}

/// The defect's first half: a caller with no grant is refused on every
/// door, one question asked and nothing else touched.
#[tokio::test]
async fn a_caller_the_policy_does_not_grant_writes_nothing() {
    let dark = dark_port();
    let callers = [
        ("no identity at all", None),
        (
            "a Basic guest",
            Some(session(
                boss_core::roles::GUEST_EMAIL,
                boss_core::roles::VISITOR_ROLE,
            )),
        ),
        (
            "a role granted nothing",
            Some(session(BUYER, "parts-buyer")),
        ),
        ("every other verb", Some(session(BUYER, READER))),
        ("the auditor", Some(session(BUYER, "audit-readonly"))),
        ("the smoke role", Some(session(BUYER, "smoke-tester"))),
        ("break-glass", Some(session(BUYER, "break-glass"))),
        ("a sibling's writer", Some(session(BUYER, NEIGHBOUR))),
        (
            "a sim on no sim chain",
            Some(session("automation:sim", "system-sim")),
        ),
    ];
    let mut failures = Vec::new();
    for (who, user) in &callers {
        for write in WRITES {
            for claim in [Claim::Nobody, Claim::Query("actor_id", BUYER)] {
                let policy = Recording::over(rules(write.pair));
                let (status, body) = write
                    .send(dark_app(&dark, policy.clone()), user.as_deref(), claim)
                    .await;
                let asked = policy.asked_only(write.pair);
                if status != StatusCode::FORBIDDEN || !asked || body.contains(MARK) {
                    failures.push(format!(
                        "{who}: {} answered {status}, asked its pair alone: {asked}: {body}",
                        write.name()
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} refusals were not made:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

/// No write here has a row predicate, so a narrower grant is refused
/// saying so rather than widened to every row.
#[tokio::test]
async fn a_grant_narrower_than_all_is_refused_saying_why() {
    let dark = dark_port();
    let user = session(BUYER, SCOPED);
    for write in WRITES {
        for scope in [
            Scope::Self_,
            Scope::Territory,
            Scope::Team,
            Scope::Department("finance".into()),
        ] {
            let policy = Arc::new(rules_at(write.pair, scope.clone()));
            let (status, body) = write
                .send(dark_app(&dark, policy), Some(&user), Claim::Nobody)
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}: {body}", write.name());
            let said = format!(
                "{} on {} is granted to role {SCOPED} only at scope {}; this door has no row \
                 predicate",
                write.pair.action().as_str(),
                write.pair.resource_name(),
                scope.to_db_string()
            );
            assert!(body.contains(&said), "{}: {body}", write.name());
        }
    }
}

/// The grant opens each door alone.
#[tokio::test(flavor = "multi_thread")]
async fn the_one_grant_a_door_asks_opens_it() {
    let db = store().await;
    let user = session(BUYER, "one-verb");
    for write in WRITES {
        let policy = FakePolicyClient::builder()
            .allow(
                "one-verb",
                write.pair.action(),
                write.pair.resource(),
                Scope::All,
            )
            .build();
        let (status, body) = write
            .send(
                app(&db.pool, Arc::new(policy), None),
                Some(&user),
                Claim::Nobody,
            )
            .await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
    }
}

/// A door named as asking nothing asks nothing: one that starts asking
/// leaves [`ASK_NO_POLICY_YET`] for [`WRITES`], where its refusals are
/// judged. What it still costs is on the record too: a call no one signed
/// is the platform's.
#[tokio::test(flavor = "multi_thread")]
async fn a_door_that_asks_policy_is_not_named_as_asking_none() {
    for write in ASK_NO_POLICY_YET {
        for user in [None, Some(session(BUYER, "platform-admin"))] {
            let db = store().await;
            let policy = Recording::over(rules(write.pair));
            let (status, body) = write
                .send(
                    app(&db.pool, policy.clone(), None),
                    user.as_deref(),
                    Claim::Nobody,
                )
                .await;
            let asked = policy.asked.lock().unwrap().clone();
            assert!(
                asked.is_empty(),
                "{} asks {asked:?}: move it to WRITES",
                write.name()
            );
            assert!(status.is_success(), "{} {status}: {body}", write.name());
            let actor = user.map_or("automation:platform", |_| BUYER);
            assert_eq!(
                actors_of(&new_facts(&db.pool, &mut 0).await),
                BTreeSet::from([actor.to_string()]),
                "{}",
                write.name()
            );
        }
    }
}

/// A policy service that cannot be asked refuses as an outage.
#[tokio::test]
async fn a_dark_policy_service_refuses_every_write() {
    let dark = dark_port();
    let user = session(BUYER, "platform-admin");
    for write in WRITES {
        let policy = Arc::new(boss_policy_client::ReqwestPolicyClient::new(
            "inventory",
            dark.base.clone(),
        ));
        let (status, body) = write
            .send(dark_app(&dark, policy), Some(&user), Claim::Nobody)
            .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}: {body}",
            write.name()
        );
        assert!(body.contains("policy"), "{}: {body}", write.name());
    }
}

/// The sim holds no grant: it is admitted at the boundary, on a sim
/// instance, on a sim chain — and recorded as it signs, as anyone is.
#[tokio::test(flavor = "multi_thread")]
async fn the_sim_writes_only_through_the_bypass_and_as_itself() {
    let dark = dark_port();
    let db = store().await;
    let wrapped = |on| SimBypassPolicyClient::wrap(Arc::new(FakePolicyClient::deny_all()), on);
    let sim = session("automation:sim", "system-sim");
    let buyer = json!(BUYER);
    let mut seen = 0;
    for write in WRITES {
        for (on, chain, claim, want) in [
            (false, true, Claim::Nobody, StatusCode::FORBIDDEN),
            (true, false, Claim::Nobody, StatusCode::FORBIDDEN),
            (
                true,
                true,
                Claim::Body("actor_id", &buyer),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ] {
            let (status, body) = boss_core::sim_origin::with_sim_chain(
                chain,
                write.send(dark_app(&dark, wrapped(on)), Some(&sim), claim),
            )
            .await;
            assert_eq!(status, want, "{on} {chain} {}: {body}", write.name());
        }
        let (status, body) = boss_core::sim_origin::with_sim_chain(
            true,
            write.send(
                app(&db.pool, wrapped(true), None),
                Some(&sim),
                Claim::Nobody,
            ),
        )
        .await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
        assert_eq!(
            actors_of(&new_facts(&db.pool, &mut seen).await),
            BTreeSet::from(["automation:sim".to_string()]),
            "{}",
            write.name()
        );
    }
}

/// The defect's second half: a caller granted the write names another as
/// its author, in the query or in the body, under either key. Every write
/// refuses it, after policy is asked and before anything else is.
#[tokio::test]
async fn a_write_naming_another_actor_is_refused() {
    let dark = dark_port();
    let user = session("emp-other-pin", "platform-admin");
    let bodies = [
        json!(BUYER),
        json!(""),
        json!(7),
        json!([BUYER]),
        json!(false),
    ];
    let queries = |key: &str| {
        [
            BUYER.to_string(),
            String::new(),
            format!("emp-other-pin&{key}={BUYER}"),
            format!("{BUYER}&{key}=emp-other-pin"),
        ]
    };
    let mut failures = Vec::new();
    for write in WRITES {
        for key in KEYS {
            let queries = queries(key);
            for claim in queries
                .iter()
                .map(|q| Claim::Query(key, q))
                .chain(bodies.iter().map(|b| Claim::Body(key, b)))
            {
                let policy = Recording::over(rules(write.pair));
                let (status, body) = write
                    .send(dark_app(&dark, policy.clone()), Some(&user), claim)
                    .await;
                let asked = policy.asked_only(write.pair);
                if status != StatusCode::UNPROCESSABLE_ENTITY
                    || !asked
                    || !body.contains(r#""signed_as":"emp-other-pin""#)
                    || !body.contains(&format!(r#""refused_keys":["{key}"]"#))
                {
                    failures.push(format!(
                        "{claim:?}: {} answered {status}, asked its pair alone: {asked}: {body}",
                        write.name()
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} writes were not refused:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

/// No one signed it, so there is no one to record: refused even where
/// policy would allow it (the hole backlog 0f9f8f64 names in the ledger).
#[tokio::test]
async fn a_write_no_one_signed_is_refused() {
    let dark = dark_port();
    for user in [
        None,
        Some(session(User::ANONYMOUS_ID, "platform-admin")),
        Some(session("", "platform-admin")),
        Some(session(" ", "platform-admin")),
    ] {
        for write in WRITES {
            let (status, body) = write
                .send(
                    dark_app(&dark, Arc::new(PermissivePolicyClient)),
                    user.as_deref(),
                    Claim::Nobody,
                )
                .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{user:?} {}: {body}",
                write.name()
            );
        }
    }
}

/// Every fact past `seen` the outbox holds, which moves `seen` on.
async fn new_facts(pool: &PgPool, seen: &mut i64) -> Vec<(String, Value)> {
    let facts: Vec<(i64, String, Value)> =
        sqlx::query_as("SELECT id, kind, payload FROM event_outbox WHERE id > $1 ORDER BY id")
            .bind(*seen)
            .fetch_all(pool)
            .await
            .unwrap();
    *seen = facts.last().map_or(*seen, |(id, ..)| *id);
    facts
        .into_iter()
        .map(|(_, kind, payload)| (kind, payload))
        .collect()
}

/// Every actor `facts` name: the stamp on each, an interaction's author
/// and the one who removed one. None is no write, and names no one.
fn actors_of(facts: &[(String, Value)]) -> BTreeSet<String> {
    facts
        .iter()
        .flat_map(|(kind, payload)| {
            let keys: &[&str] = match kind.as_str() {
                "inventory.vendor_interaction.recorded" => &["_actor", "actor_id"],
                "inventory.vendor_interaction.deleted" => &["_actor", "deleted_by"],
                _ => &["_actor"],
            };
            keys.iter().map(move |key| {
                payload[*key]
                    .as_str()
                    .unwrap_or_else(|| panic!("{kind} carries no {key}: {payload}"))
                    .to_string()
            })
        })
        .collect()
}

/// Every write is recorded as the caller that signed it — row, fact and
/// stamp, with a publisher wired and without one. Each signer is one the
/// request named in full, or did not name at all; two are no employee
/// (until migration 20261201110659 the columns could hold only one).
#[tokio::test(flavor = "multi_thread")]
async fn every_write_is_recorded_as_the_caller_that_signed_it() {
    for (id, recorded) in [
        (BUYER, BUYER),
        ("agent-claude-b", "agent-claude-b"),
        ("rule:seed-pin", "automation:rule:seed-pin"),
    ] {
        let user = session(id, "platform-admin");
        let (by_id, by_record, nobody) = (json!(id), json!(recorded), Value::Null);
        for (wired, claim) in [
            (false, Claim::Nobody),
            (true, Claim::Nobody),
            (false, Claim::Query("actor_id", id)),
            (false, Claim::Body("actor_id", &by_id)),
            (false, Claim::Body("deleted_by", &by_record)),
            (false, Claim::Body("actor_id", &nobody)),
        ] {
            let db = store().await;
            let mut seen = 0;
            for write in WRITES {
                let publisher = wired.then(|| {
                    let bus = RecordingEventBus::new();
                    DomainPublisher::new(bus as Arc<dyn boss_core::port::EventBus>, "inventory")
                });
                let (status, body) = write
                    .send(
                        app(&db.pool, Arc::new(rules(write.pair)), publisher),
                        Some(&user),
                        claim,
                    )
                    .await;
                assert!(
                    status.is_success(),
                    "{id} {claim:?} {} {status}: {body}",
                    write.name()
                );
                assert_eq!(
                    actors_of(&new_facts(&db.pool, &mut seen).await),
                    BTreeSet::from([recorded.to_string()]),
                    "{id} {claim:?} {} publisher wired: {wired}",
                    write.name()
                );
            }
            let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
                "SELECT id, actor_id, deleted_by FROM vendor_interactions ORDER BY id",
            )
            .fetch_all(&db.pool)
            .await
            .unwrap();
            assert_eq!(
                rows,
                [
                    ("vi-new".to_string(), recorded.to_string(), None),
                    (
                        "vi-pin".to_string(),
                        BUYER.to_string(),
                        Some(recorded.to_string())
                    ),
                ],
                "{id} {claim:?}"
            );
        }
    }
}

/// The write is idempotent on `id`, and a second write of one
/// interaction replaces what it says while its author stands — so from
/// anyone but the author it would put words under a name that did not
/// sign them. It is refused, and the row and the log stand as they were.
#[tokio::test(flavor = "multi_thread")]
async fn no_one_rewrites_an_interaction_another_recorded() {
    let db = store().await;
    let post = |id: &'static str, said: &'static str| {
        let app = app(&db.pool, Arc::new(rules(UPDATE_PURCHASE_ORDER)), None);
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/inventory/vendors/vnd-pin/interactions")
                .header("x-boss-user", session(id, "platform-admin"))
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "id": "vi-pin", "vendor_id": "vnd-pin", "kind": "call", "body": said })
                        .to_string(),
                ))
                .unwrap();
            app.oneshot(req).await.unwrap().status()
        }
    };
    let read = || async {
        let row: (String, String) =
            sqlx::query_as("SELECT actor_id, body FROM vendor_interactions WHERE id = 'vi-pin'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let facts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_outbox")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        (row.0, row.1, facts)
    };
    assert_eq!(post("emp-other-pin", "forged").await, StatusCode::CONFLICT);
    assert_eq!(read().await, (BUYER.into(), MARK.into(), 0));
    assert_eq!(post(BUYER, "corrected").await, StatusCode::OK);
    assert_eq!(read().await, (BUYER.into(), "corrected".into(), 1));
}

/// The check must not refuse everyone: the operator, a service, and the
/// two callers in the tree that hold a grant (2026-12-01) — a dispatcher
/// rule and the brewery's data seed, both platform-admin by the core
/// defaults, so no grant is added for them.
#[tokio::test(flavor = "multi_thread")]
async fn the_operator_and_a_service_still_write() {
    for user in [
        session("emp-read-pin", "platform-admin"),
        serde_json::to_string(&User::service("inventory")).unwrap(),
        session("rule:receive-inventory", "platform-admin"),
        session("automation:brewery-seed", "platform-admin"),
    ] {
        let db = store().await;
        for write in WRITES {
            let (status, body) = write
                .send(
                    app(&db.pool, Arc::new(rules(write.pair)), None),
                    Some(&user),
                    Claim::Nobody,
                )
                .await;
            assert!(
                status.is_success(),
                "{user} {} {status}: {body}",
                write.name()
            );
        }
    }
}

/// The rest of the service over its other adapter: refused before the
/// store is touched, and recorded as the signer when admitted.
#[tokio::test]
async fn the_in_memory_store_is_written_by_the_same_rule() {
    let domain = writes_of("src/http.rs", "pub fn router<");
    let vendor = |id: &str| -> Vendor {
        serde_json::from_value(json!({ "id": id, "name": MARK, "lead_time_days": 7 })).unwrap()
    };
    let item: InventoryItem = serde_json::from_value(json!({
        "part_sku": "sku-pin", "bin": MARK, "on_hand": 100, "allocated": 0, "reorder_point": 1,
        "reorder_qty": 1, "trailing_90d_usage": 0, "value_cents": 5000,
    }))
    .unwrap();
    let order: PurchaseOrder = serde_json::from_value(json!({
        "id": "po-pin", "vendor": "vnd-pin", "status": "submitted", "placed_on": "2026-04-01",
        "lines": [{ "part_sku": "sku-pin", "qty": 2, "unit_cost_cents": 50, "currency": "USD" }],
    }))
    .unwrap();
    let store = Arc::new(InMemoryInventory::with_vendors(
        vec![item],
        vec![order],
        vec![vendor("vnd-pin"), vendor("vnd-gone")],
    ));
    let app = |policy: Arc<dyn PolicyClient>| {
        router(InventoryApiState {
            inventory: store.clone(),
            publisher: None,
            clients: None,
            classes_client: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
            policy,
        })
    };
    let mut sent = 0;
    for write in WRITES.iter().filter(|w| domain.contains(&w.name())) {
        sent += 1;
        let policy = || Arc::new(rules(write.pair));
        let before = store.recorded_events().len();
        for (policy, user, want) in [
            (
                policy() as Arc<dyn PolicyClient>,
                Some(session(BUYER, READER)),
                StatusCode::FORBIDDEN,
            ),
            (
                policy(),
                Some(session(BUYER, SCOPED)),
                StatusCode::FORBIDDEN,
            ),
            (policy(), None, StatusCode::FORBIDDEN),
            (
                Arc::new(PermissivePolicyClient),
                None,
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let (status, body) = write
                .send(app(policy), user.as_deref(), Claim::Nobody)
                .await;
            assert_eq!(status, want, "{user:?} {}: {body}", write.name());
            assert_eq!(store.recorded_events().len(), before, "{}", write.name());
        }
        let user = session("rule:seed-pin", "platform-admin");
        let (status, body) = write.send(app(policy()), Some(&user), Claim::Nobody).await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
        let facts: Vec<(String, Value)> = store.recorded_events()[before..]
            .iter()
            .map(|e| (e.kind.clone(), e.payload.clone()))
            .collect();
        assert_eq!(
            actors_of(&facts),
            BTreeSet::from(["automation:rule:seed-pin".to_string()]),
            "{}",
            write.name()
        );
    }
    assert_eq!(sent, domain.len() - ASK_NO_POLICY_YET.len());
}

/// What no port-level test reaches: the binary hands both routers the
/// real engine behind the sim's bypass, installed by `from_env` and so
/// only on a sim instance, and no client that allows every write.
#[test]
fn the_inventory_api_binary_wires_the_policy_engine() {
    let bin = crate_file("src/bin/boss_inventory_api.rs");
    let main: String = bin[..bin.find("#[cfg(test)]").expect("the test module")]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| [l.trim(), " "])
        .collect();
    assert!(
        main.contains(
            "let policy = boss_policy_client::SimBypassPolicyClient::from_env(Arc::new( \
             boss_policy_client::ReqwestPolicyClient::new("
        ),
        "the binary builds no policy client over the real engine"
    );
    assert_eq!(
        main.matches("let policy").count(),
        1,
        "another client is built under its name"
    );
    assert!(
        main.contains("classes_client, clock, policy: policy.clone(), };"),
        "the rest of the service is not handed that client"
    );
    assert!(
        main.contains("clock: proc_clock, policy, }"),
        "the vendor CRM is not handed that client"
    );
    for open in ["PermissivePolicyClient", "FakePolicyClient", "allow_all"] {
        assert!(!main.contains(open), "the binary wires {open}");
    }
}
