//! Every read the commerce API serves asks policy or refuses its
//! caller, or is named public with a reason (backlog cda177ef,
//! 2026-11-30): the shipping API's pin
//! (`crates/modules/boss-shipping/tests/every_shipping_read_asks_policy_or_is_named_public.rs`)
//! in the same shape, for the next module read on the item's list.
//!
//! WHY IT EXISTS. The OSS README says a Basic guest, the `visitor`
//! role, reads only what policy grants it. The revenue lines, the
//! finance summary, the open receivables, the invoices and the service
//! agreements asked nobody, so that guest read every account's bills
//! and the company's margins. The five invoice reads now ask `Read` on
//! `invoice` and the agreements list asks `Read` on `agreement`, each
//! at scope `all`; this holds the NEXT read to the rule.
//!
//! THE ROUTE LIST IS DERIVED, NOT TYPED (CLAUDE.md §9a): every
//! `.route(` of the two routers the binary merges whose method router
//! carries a `get(`. The role-report door the binary also merges is
//! core's, asks `policy-rule`, and is pinned by its own test.
//!
//! THE JUDGEMENT IS MEASURED. Each route is requested with no identity
//! against a policy that denies everything and counts every question,
//! and as a Basic guest against the core default rules. And the check
//! must not refuse everyone: the operator, the auditor, a service and a
//! tenant role granted `all` read; a grant on the OTHER resource, or of
//! another verb, opens nothing; a narrower grant is refused saying why;
//! a dark policy service refuses as an outage.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_commerce::InMemoryCommerce;
use boss_commerce::agreements::agreements_router;
use boss_commerce::http::{CommerceApiState, router};
use boss_commerce::types::{Invoice, InvoiceStatus};
use boss_people_client::FakePeopleClient;
use boss_policy_client::{
    Action, Decision, FakePolicyClient, PolicyClient, PolicyClientError, Predicate, Resource,
    Scope, User,
};
use boss_testing::TestDb;
use sqlx::PgPool;
use tower::ServiceExt;

mod common;

/// Sessionless by design, on every instance.
const PUBLIC: &[(&str, &str)] = &[(
    "/api/commerce/health",
    "liveness; the machine gate exempts it for the same reason",
)];

const INVOICE: &str = "inv-read-pin";
/// The amount the seeded invoice and the seeded agreement both carry.
/// Every data read answers it and no refusal does, so a body is told
/// from a refusal by this one number, aggregates included.
const MARK: i64 = 7_654_321;

/// The reads that ask `invoice`, as a caller spells them.
const INVOICE_READS: [&str; 5] = [
    "/api/commerce/revenue",
    "/api/commerce/summary",
    "/api/commerce/open-ar",
    "/api/commerce/invoices",
    "/api/commerce/invoices/inv-read-pin",
];
/// The read that asks `agreement`.
const AGREEMENT_READS: [&str; 1] = ["/api/commerce/agreements"];

/// A tenant role granted both reads at `all`.
const READER: &str = "commerce-reader";
/// A tenant role granted both only at `team`, which no row here matches.
const SCOPED: &str = "team-reader";
/// A tenant role granted Read on `invoice` alone.
const INVOICE_ONLY: &str = "invoice-reader";
/// A tenant role granted Read on `agreement` alone.
const AGREEMENT_ONLY: &str = "agreement-reader";
/// A tenant role granted both writes of both resources, and no read.
const WRITER: &str = "commerce-writer";

// ---------------------------------------------------------------------------
// The route list, derived from the router sources the binary merges
// ---------------------------------------------------------------------------

fn crate_file(rel: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The body of `fn <name>` in `src`: from its signature to the first
/// line that closes a top-level item.
fn fn_body<'a>(src: &'a str, signature: &str, file: &str) -> &'a str {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("{file}: no `{signature}` — did the router move?"));
    let rest = &src[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("{file}: `{signature}` never closes"));
    &rest[..end]
}

/// Whether `text` calls `get(` as a method router rather than naming a
/// handler that starts `get_`.
fn has_get(text: &str) -> bool {
    text.match_indices("get(").any(|(i, _)| {
        text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// Every `(path, has GET)` a router fn body declares.
fn routes_in(body: &str, file: &str) -> Vec<(String, bool)> {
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
        out.push((path, has_get(&after[..end])));
        rest = &after[end..];
    }
    out
}

/// Every GET path the service binary serves from this crate's routers.
fn derived_get_routes() -> BTreeSet<String> {
    let bin = crate_file("src/bin/boss_commerce_api.rs");
    assert!(
        bin.contains("let app = router(state).merge(agreements_app).merge(wiring.inventory);"),
        "the binary no longer merges exactly the domain router, the agreements router and the \
         role-report door — re-derive this pin's sources"
    );
    [
        ("src/http.rs", "pub fn router<"),
        ("src/agreements.rs", "pub fn agreements_router("),
    ]
    .into_iter()
    .flat_map(|(file, signature)| {
        let src = crate_file(file);
        let routes = routes_in(fn_body(&src, signature, file), file);
        assert!(!routes.is_empty(), "{file}: read no routes from the router");
        routes
    })
    .filter(|(_, get)| *get)
    .map(|(p, _)| p)
    .collect()
}

#[test]
fn the_reader_finds_the_routes_the_binary_serves() {
    let gets = derived_get_routes();
    for known in [
        "/api/commerce/revenue",
        "/api/commerce/summary",
        "/api/commerce/open-ar",
        "/api/commerce/invoices",
        "/api/commerce/invoices/{id}",
        "/api/commerce/agreements",
    ] {
        assert!(gets.contains(known), "derived list lost {known}: {gets:#?}");
    }
    assert!(
        gets.len() >= 7,
        "only {} GET routes derived: {gets:#?}",
        gets.len()
    );
}

// ---------------------------------------------------------------------------
// The two routers, over one seeded invoice and one seeded agreement
// ---------------------------------------------------------------------------

/// Answers as `inner` does and counts every question it is asked.
struct Recording {
    inner: FakePolicyClient,
    asked: Arc<AtomicUsize>,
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

/// The core defaults, plus the tenant grants above.
fn default_rules() -> FakePolicyClient {
    let core = boss_policy_client::defaults::default_rules()
        .into_iter()
        .fold(FakePolicyClient::builder(), |b, r| {
            b.allow(r.role, r.action, r.resource, r.scope)
        })
        .allow(INVOICE_ONLY, Action::Read, Resource::invoice(), Scope::All)
        .allow(
            AGREEMENT_ONLY,
            Action::Read,
            Resource::agreement(),
            Scope::All,
        );
    [Resource::invoice(), Resource::agreement()]
        .into_iter()
        .fold(core, |b, r| {
            b.allow(READER, Action::Read, r.clone(), Scope::All)
                .allow(SCOPED, Action::Read, r.clone(), Scope::Team)
                .allow(WRITER, Action::Create, r.clone(), Scope::All)
                .allow(WRITER, Action::Update, r, Scope::All)
        })
        .build()
}

fn invoice() -> Invoice {
    let mut inv = common::invoice_fixture(INVOICE);
    inv.status = InvoiceStatus::OUTSTANDING.into();
    inv.amount_cents = MARK;
    inv.line_items[0].amount_cents = MARK;
    inv
}

/// A database holding the one seeded agreement.
async fn store() -> TestDb {
    let db = TestDb::new().await;
    sqlx::query(
        "INSERT INTO service_agreements (id, account_id, type, status, start_date, end_date, \
         annual_value_cents, currency, billing_frequency, auto_renew, covers_parts, covers_labor, \
         covers_travel, pm_visits_per_year, response_sla_hours, owner_id) \
         VALUES ('sa-read-pin', 'acc-read-pin', 'full-service', 'active', '2026-01-01', \
         '2026-12-31', $1, 'USD', 'monthly', true, true, true, false, 4, 8, 'emp-rep-001')",
    )
    .bind(MARK)
    .execute(&db.pool)
    .await
    .unwrap();
    db
}

/// Both routers as the binary merges them, over one policy client.
fn app(pool: &PgPool, policy: Arc<dyn PolicyClient>) -> Router {
    let clock: Arc<dyn boss_clock_client::ClockClient> =
        Arc::new(boss_clock_client::WallClockClient);
    router(CommerceApiState {
        commerce: Arc::new(InMemoryCommerce::new(vec![invoice()])),
        publisher: None,
        people_client: Arc::new(FakePeopleClient::new()),
        policy: policy.clone(),
        clock: clock.clone(),
        classes_client: None,
    })
    .merge(agreements_router(pool.clone(), None, clock, policy))
}

/// A request a route pattern answers: the seeded invoice for an id — so
/// an answer is data, never a 404 that would pass for a policy refusal.
fn concrete(pattern: &str) -> String {
    pattern
        .split('/')
        .map(
            |seg| match seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                Some(_) => INVOICE.to_string(),
                None => seg.to_string(),
            },
        )
        .collect::<Vec<_>>()
        .join("/")
}

/// The header the gateway forwards for a session in `role`.
fn session(id: &str, role: &str) -> String {
    serde_json::json!({
        "id": id,
        "role": role,
        "access_tier": "user",
        "territory_account_ids": [],
        "direct_report_ids": [],
        "department": null,
    })
    .to_string()
}

/// The header the gateway's `build_user_json` forwards for a guest
/// session on a Basic install.
fn basic_guest() -> String {
    session(
        boss_core::roles::GUEST_EMAIL,
        boss_core::roles::VISITOR_ROLE,
    )
}

async fn get(app: Router, path: &str, user: Option<&str>) -> (StatusCode, String) {
    let mut req = Request::builder().method("GET").uri(path);
    if let Some(user) = user {
        req = req.header("x-boss-user", user);
    }
    let resp = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn carries_data(body: &str) -> bool {
    body.contains(&MARK.to_string())
}

#[derive(Debug)]
struct Answer {
    anonymous: StatusCode,
    asked: usize,
    guest: StatusCode,
}

impl Answer {
    fn checked(&self) -> bool {
        (matches!(
            self.anonymous,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) || self.asked > 0)
            && !self.guest.is_success()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_commerce_read_asks_policy_or_is_named_public() {
    let db = store().await;
    let gets = derived_get_routes();
    let public: BTreeMap<&str, &str> = PUBLIC.iter().copied().collect();
    let mut failures = Vec::new();
    for name in public.keys() {
        if !gets.contains(*name) {
            failures.push(format!(
                "{name}: listed, but the routers serve no such GET — delete its row"
            ));
        }
    }
    for route in &gets {
        let asked = Arc::new(AtomicUsize::new(0));
        let deny: Arc<dyn PolicyClient> = Arc::new(Recording {
            inner: FakePolicyClient::deny_all(),
            asked: asked.clone(),
        });
        // No header of any kind: what a caller reaching the port
        // directly sends.
        let (anonymous, _) = get(app(&db.pool, deny), &concrete(route), None).await;
        let (guest, _) = get(
            app(&db.pool, Arc::new(default_rules())),
            &concrete(route),
            Some(&basic_guest()),
        )
        .await;
        let answer = Answer {
            anonymous,
            asked: asked.load(Ordering::SeqCst),
            guest,
        };
        match (answer.checked(), public.get(route.as_str())) {
            (true, None) | (false, Some(_)) => {}
            (true, Some(_)) => failures.push(format!(
                "{route}: asks policy now ({answer:?}) — it is not public; delete its PUBLIC row"
            )),
            (false, None) => failures.push(format!(
                "{route}: answered {answer:?} — a read must refuse a caller with no identity or \
                 ask policy, and must not answer a Basic guest on the core defaults \
                 (controls::READ_INVOICE or READ_AGREEMENT through require_on is the question); \
                 or name it PUBLIC with the reason it holds on every instance"
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} commerce-API GET routes break the rule:\n  {}",
        failures.len(),
        gets.len(),
        failures.join("\n  ")
    );
}

/// The other half: the check must not refuse everyone. A grant at `all`
/// reads each door; so do the core defaults' deploy superuser, which the
/// operator's session and a service signing as itself carry, and the
/// auditor, which a recorded probe's reader carries.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_at_all_reads_the_books_of_commerce() {
    let db = store().await;
    let callers = [
        session("emp-read-pin", READER),
        session("emp-read-pin", "platform-admin"),
        session("emp-read-pin", "audit-readonly"),
        serde_json::to_string(&User::service("commerce")).unwrap(),
    ];
    for user in &callers {
        for path in INVOICE_READS.iter().chain(&AGREEMENT_READS) {
            let policy = Arc::new(default_rules());
            let (status, body) = get(app(&db.pool, policy), path, Some(user)).await;
            assert_eq!(status, StatusCode::OK, "{user} {path}: {body}");
            assert!(carries_data(&body), "{user} {path}: {body}");
        }
    }
}

/// Each door asks its own question: the read of the other resource, or
/// the writes of both, opens none of them.
#[tokio::test(flavor = "multi_thread")]
async fn each_read_is_opened_by_its_own_grant_alone() {
    let db = store().await;
    for (role, opens_invoices, opens_agreements) in [
        (INVOICE_ONLY, true, false),
        (AGREEMENT_ONLY, false, true),
        (WRITER, false, false),
    ] {
        let user = session("emp-read-pin", role);
        let doors = INVOICE_READS
            .iter()
            .map(|p| (p, opens_invoices))
            .chain(AGREEMENT_READS.iter().map(|p| (p, opens_agreements)));
        for (path, opens) in doors {
            let policy = Arc::new(default_rules());
            let (status, body) = get(app(&db.pool, policy), path, Some(&user)).await;
            let want = if opens {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(status, want, "{role} {path}: {body}");
            assert_eq!(carries_data(&body), opens, "{role} {path}: {body}");
        }
    }
}

/// A grant narrower than `all` matches no row these reads could select,
/// so it is refused, saying so, rather than handed every invoice or an
/// empty list that reads as "no invoices".
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_narrower_than_all_is_refused_saying_why() {
    let db = store().await;
    let user = session("emp-scoped-pin", SCOPED);
    for path in INVOICE_READS.iter().chain(&AGREEMENT_READS) {
        let policy = Arc::new(default_rules());
        let (status, body) = get(app(&db.pool, policy), path, Some(&user)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert!(
            body.contains("only at scope team; this door has no row predicate")
                && !carries_data(&body),
            "{path}: the refusal names the scope it held and carries no row: {body}"
        );
    }
}

/// A policy service that cannot be asked refuses as an outage, and a
/// caller policy would have allowed is handed nothing meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_dark_policy_service_refuses_every_data_read() {
    let db = store().await;
    let dark = boss_testing::dark_port();
    let user = session("emp-read-pin", "platform-admin");
    for path in INVOICE_READS.iter().chain(&AGREEMENT_READS) {
        let policy = Arc::new(boss_policy_client::ReqwestPolicyClient::new(
            "commerce",
            dark.base.clone(),
        ));
        let (status, body) = get(app(&db.pool, policy), path, Some(&user)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert!(!carries_data(&body), "{path}: {body}");
    }
}
