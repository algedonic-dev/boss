//! What the two door pins of this crate share: the route reader, the
//! six routers as the binary merges them, the seeded store and the
//! callers. Split out of
//! `every_accounts_read_asks_policy_or_is_named_public.rs` when the
//! writes got a pin of their own (backlog 00c4d687, 2026-12-01), so the
//! two read one route list.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::Router;
use boss_accounts::account_next_actions::next_actions_router;
use boss_accounts::account_notes::account_notes_router;
use boss_accounts::account_risk_scores::risk_scores_router;
use boss_accounts::account_team_members::account_team_router;
use boss_accounts::accounts::accounts_router;
use boss_accounts::support_cases::support_cases_router;
use boss_assets_client::{AssetsClient, FakeAssetsClient};
use boss_classes_client::ClassesClient;
use boss_policy_client::{
    Action, Decision, FakePolicyClient, PolicyClient, PolicyClientError, Predicate, Resource, User,
};
use boss_testing::TestDb;
use sqlx::PgPool;

pub const ACCOUNT: &str = "acc-read-pin";
pub const REP: &str = "emp-rep-pin";
/// Carried by every seeded row, and by no refusal.
pub const MARK: &str = "mark-read-pin";

pub fn crate_file(rel: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The body of `fn <name>` in `src`: from its signature to the first
/// line that closes a top-level item.
pub fn fn_body<'a>(src: &'a str, signature: &str, file: &str) -> &'a str {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("{file}: no `{signature}` — did the router move?"));
    let rest = &src[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("{file}: `{signature}` never closes"));
    &rest[..end]
}

/// The HTTP methods a method-router expression declares: each of
/// axum's method names it calls, as a call rather than as the start of a
/// handler's name (`get_account`).
fn methods_in(text: &str, file: &str) -> BTreeSet<&'static str> {
    let calls = |name: &str| {
        text.match_indices(&format!("{name}(")).any(|(i, _)| {
            text[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        })
    };
    for opaque in ["any", "on", "connect", "trace"] {
        assert!(
            !calls(opaque),
            "{file}: a route declares its methods with `{opaque}(`, which names no method these \
             pins can read — spell the method: {text}"
        );
    }
    let found: BTreeSet<&'static str> =
        ["get", "head", "options", "post", "put", "patch", "delete"]
            .into_iter()
            .filter(|m| calls(m))
            .collect();
    assert!(!found.is_empty(), "{file}: no method read from {text}");
    found
}

/// Every `(path, methods)` a router fn body declares.
fn routes_in(body: &str, file: &str) -> Vec<(String, BTreeSet<&'static str>)> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.find(".route(") {
        rest = &rest[i + ".route(".len()..];
        let trimmed = rest.trim_start();
        let lit = trimmed.strip_prefix('"').unwrap_or_else(|| {
            panic!(
                "{file}: a `.route(` whose path is not a string literal — this pin reads paths \
                 from the source; spell it as a literal or teach the pin: {}",
                &trimmed[..trimmed.len().min(80)]
            )
        });
        let close = lit.find('"').expect("unterminated path literal");
        let path = lit[..close].to_string();
        let after = &lit[close + 1..];
        let mut depth = 1usize;
        let mut end = after.len();
        for (j, c) in after.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = j;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push((path, methods_in(&after[..end], file)));
        rest = &after[end..];
    }
    out
}

pub const BIN: &str = "src/bin/boss_accounts_api.rs";

/// Each router the binary merges, and where its routes are declared.
const MERGED: [(&str, &str, &str); 6] = [
    (
        "accounts_router",
        "src/accounts.rs",
        "pub fn accounts_router(",
    ),
    (
        "account_team_router",
        "src/account_team_members.rs",
        "pub fn account_team_router(",
    ),
    (
        "account_notes_router",
        "src/account_notes.rs",
        "pub fn account_notes_router(",
    ),
    (
        "next_actions_router_with_reports",
        "src/account_next_actions.rs",
        "pub fn next_actions_router_with_reports(",
    ),
    (
        "risk_scores_router_with_reports",
        "src/account_risk_scores.rs",
        "pub fn risk_scores_router_with_reports(",
    ),
    (
        "support_cases_router",
        "src/support_cases.rs",
        "pub fn support_cases_router(",
    ),
];

/// Every route the service binary serves from this crate's routers, with
/// the methods each declares.
pub fn derived_routes() -> Vec<(String, BTreeSet<&'static str>)> {
    let bin = crate_file(BIN);
    let main = fn_body(&bin, "async fn main()", BIN);
    let merged: Vec<&str> = main
        .split(".merge(")
        .skip(1)
        .map(|rest| rest.split(['(', ')']).next().unwrap_or("").trim())
        .collect();
    let want: Vec<&str> = MERGED
        .iter()
        .map(|(name, _, _)| *name)
        .chain(["wiring.inventory"])
        .collect();
    assert_eq!(
        merged, want,
        "the binary no longer merges exactly these routers — re-derive this pin's sources"
    );
    let mut routes = routes_in(main, BIN);
    for (_, file, signature) in MERGED {
        let src = crate_file(file);
        let body = fn_body(&src, signature, file);
        // A route these would mount is one the reader below cannot see.
        for unseen in [
            ".nest",
            ".merge(",
            ".route_service(",
            ".fallback",
            "method_router",
        ] {
            assert!(
                !body.contains(unseen),
                "{file}: the router calls `{unseen}`, whose routes this reader does not derive"
            );
        }
        let of_file = routes_in(body, file);
        assert!(
            !of_file.is_empty(),
            "{file}: read no routes from the router"
        );
        routes.extend(of_file);
    }
    routes
}

/// Answers as `inner` does and counts every question it is asked.
pub struct Recording {
    pub inner: FakePolicyClient,
    pub asked: Arc<AtomicUsize>,
}

#[async_trait]
impl PolicyClient for Recording {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<Decision, PolicyClientError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.inner.check(user, action, resource).await
    }
    async fn scope_predicate(
        &self,
        user: &User,
        resource: Resource,
    ) -> Result<Predicate, PolicyClientError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.inner.scope_predicate(user, resource).await
    }
}

/// A database holding one account and one of every record about it.
pub async fn store() -> TestDb {
    let db = TestDb::new().await;
    for sql in [
        "INSERT INTO locations (id, name, kind, timezone) VALUES ('loc-pin', 'HQ', 'hq', 'UTC')",
        "INSERT INTO employees (id, name, email, role, department, hire_date, location, \
         employment_type, status) VALUES ('emp-rep-pin', 'Rep', 'rep-pin@boss.io', 'service-tech', \
         'service', '2024-01-15', 'loc-pin', 'full-time', 'active')",
        "INSERT INTO accounts (id, name, territory_rep_id) \
         VALUES ('acc-read-pin', 'mark-read-pin', 'emp-rep-pin')",
        "INSERT INTO account_contacts (id, account_id, name, role, email, is_primary) \
         VALUES ('cc-pin', 'acc-read-pin', 'mark-read-pin', 'buyer', 'm@example.com', true)",
        "INSERT INTO account_facts (id, account_id, fact_kind, occurred_at) \
         VALUES ('fact-pin', 'acc-read-pin', 'mark-read-pin', '2026-01-01')",
        "INSERT INTO account_team_members (id, account_id, employee_id, role, notes) \
         VALUES ('cat-pin', 'acc-read-pin', 'emp-rep-pin', 'service-manager', 'mark-read-pin')",
        "INSERT INTO account_notes (id, account_id, actor_id, kind, body) \
         VALUES ('cn-pin', 'acc-read-pin', 'emp-rep-pin', 'note', 'mark-read-pin')",
        "INSERT INTO support_cases (id, account_id, channel, category, subject, body, opened_on) \
         VALUES ('sc-pin', 'acc-read-pin', 'email', 'billing', 'mark-read-pin', 'b', '2026-01-01')",
        "INSERT INTO ml_models (id, name, kind, version) VALUES \
         ('mdl-next-action-contract-expiring-v1', 'next-action-pin', 'declarative-rule', 'pin') \
         ON CONFLICT DO NOTHING",
        "INSERT INTO ml_predictions (id, model_id, entity_type, entity_id, score, payload) VALUES \
         ('pred-pin', 'mdl-next-action-contract-expiring-v1', 'account', 'acc-read-pin', 1.0, \
         '{\"rule\":\"contract-expiring\",\"headline\":\"mark-read-pin\",\"deep_link\":\"/x\"}')",
    ] {
        sqlx::query(sql)
            .execute(&db.pool)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    db
}

/// The six routers as the binary merges them, over one policy client,
/// with nothing wired that could refuse ahead of it.
pub fn app(pool: &PgPool, policy: Arc<dyn PolicyClient>) -> Router {
    app_over(
        pool,
        policy,
        Arc::new(FakeAssetsClient::with_count(0)),
        None,
    )
}

/// [`app`], with the two services a write asks beside policy named.
pub fn app_over(
    pool: &PgPool,
    policy: Arc<dyn PolicyClient>,
    assets: Arc<dyn AssetsClient>,
    classes: Option<Arc<dyn ClassesClient>>,
) -> Router {
    let clock: Arc<dyn boss_clock_client::ClockClient> =
        Arc::new(boss_clock_client::WallClockClient);
    accounts_router(
        pool.clone(),
        None,
        assets,
        clock.clone(),
        classes.clone(),
        policy.clone(),
    )
    .merge(account_team_router(
        pool.clone(),
        None,
        clock.clone(),
        classes.clone(),
        policy.clone(),
    ))
    .merge(account_notes_router(
        pool.clone(),
        None,
        clock.clone(),
        classes,
        policy.clone(),
    ))
    .merge(next_actions_router(pool.clone(), clock.clone()))
    .merge(risk_scores_router(pool.clone()))
    .merge(support_cases_router(pool.clone(), None, clock, policy))
}

/// The header the gateway forwards for a session in `role`.
pub fn session(id: &str, role: &str) -> String {
    serde_json::json!({
        "id": id,
        "role": role,
        "access_tier": "user",
        "territory_account_ids": [ACCOUNT],
        "direct_report_ids": [],
        "department": null,
    })
    .to_string()
}

/// The header the gateway's `build_user_json` forwards for a guest
/// session on a Basic install.
pub fn basic_guest() -> String {
    session(
        boss_core::roles::GUEST_EMAIL,
        boss_core::roles::VISITOR_ROLE,
    )
}
