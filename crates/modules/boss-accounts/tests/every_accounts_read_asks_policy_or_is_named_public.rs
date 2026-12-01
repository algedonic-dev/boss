//! Every read the accounts API serves asks policy or refuses its
//! caller, or is named with a reason (backlog cda177ef, 2026-11-30): the
//! commerce API's pin
//! (`crates/modules/boss-commerce/tests/every_commerce_read_asks_policy_or_is_named_public.rs`)
//! in the same shape, for the next module read on the item's list.
//!
//! WHY IT EXISTS. The OSS README says a Basic guest, the `visitor`
//! role, reads only what policy grants it. The account directory, one
//! account with its contacts, the existence check, the facts, the
//! account team, the notes and the support cases asked nobody, so that
//! guest read every customer's people and every word written about
//! them. The seven now ask `Read` on `account` at scope `all`; this
//! holds the NEXT read to the rule.
//!
//! THE ROUTE LIST IS DERIVED, NOT TYPED (CLAUDE.md §9a): every
//! `.route(` of the six routers the binary merges, and of the binary
//! itself, whose method router carries a `get(`. The role-report door
//! the binary also merges is core's, asks `policy-rule`, and is pinned
//! by its own test.
//!
//! THE JUDGEMENT IS MEASURED. Each route is requested with no identity
//! against a policy that denies everything and counts every question,
//! and as a Basic guest against the core default rules. And the check
//! must not refuse everyone: each caller the tree holds, the auditor and
//! a tenant role granted `all` read; another resource's read, or the
//! writes of this one, opens nothing; a narrower grant is refused saying
//! why; a dark policy service refuses as an outage.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope, User};
use support::{ACCOUNT, MARK, REP, Recording, app, basic_guest, derived_routes, session, store};
use tower::ServiceExt;

const HEALTH: &str = "/api/accounts/health";

/// Sessionless by design, on every instance.
const PUBLIC: &[(&str, &str)] = &[(
    HEALTH,
    "liveness and build; the machine gate exempts it for the same reason",
)];

/// Reads that answer 200 to a caller they will show nothing: each
/// narrows by the CALLER in its own query, so a stranger's answer is an
/// empty list. `a_caller_narrowed_read_answers_its_owner_and_nobody_else`
/// measures that; a row here that started handing a stranger data fails
/// there.
const CALLER_NARROWED: &[(&str, &str)] = &[
    (
        "/api/people/accounts/{account_id}/next-actions",
        "answers [] to a caller with no relationship to the account and no broad account access; \
         an empty list on refusal is the false-empty class, reported on cda177ef, not changed here",
    ),
    (
        "/api/people/my-day/actions",
        "the caller's own: only accounts this caller is the rep or a team member of",
    ),
];

/// The reads that ask `account`, as a caller spells them.
const DATA_READS: [&str; 7] = [
    "/api/people/accounts",
    "/api/people/accounts/acc-read-pin",
    "/api/people/accounts/acc-read-pin/exists",
    "/api/people/accounts/acc-read-pin/facts",
    "/api/people/accounts/acc-read-pin/account-team",
    "/api/people/accounts/acc-read-pin/notes",
    "/api/people/support-cases",
];

/// A tenant role granted the read at `all`.
const READER: &str = "account-reader";
/// A tenant role granted it only at `team`, which no row here matches.
const SCOPED: &str = "team-reader";
/// A tenant role granted the two sibling reads an account's name is
/// closest to, and not this one.
const NEIGHBOUR: &str = "customer-and-ledger-reader";
/// A tenant role granted the writes of `account`, and no read.
const WRITER: &str = "account-writer";

// ---------------------------------------------------------------------------
// The route list, derived from the router sources the binary merges
// ---------------------------------------------------------------------------

/// Every GET path the service binary serves from this crate's routers.
fn derived_get_routes() -> BTreeSet<String> {
    derived_routes()
        .into_iter()
        .filter(|(_, methods)| methods.contains("get"))
        .map(|(p, _)| p)
        .collect()
}

#[test]
fn the_reader_finds_the_routes_the_binary_serves() {
    let gets = derived_get_routes();
    for known in [
        "/api/people/accounts",
        "/api/people/accounts/{id}",
        "/api/people/accounts/{id}/exists",
        "/api/people/accounts/{id}/facts",
        "/api/people/accounts/{account_id}/account-team",
        "/api/people/accounts/{account_id}/notes",
        "/api/people/accounts/risk-scores",
        "/api/people/support-cases",
        HEALTH,
    ] {
        assert!(gets.contains(known), "derived list lost {known}: {gets:#?}");
    }
    assert!(
        gets.len() >= 11,
        "only {} GET routes derived: {gets:#?}",
        gets.len()
    );
}

// ---------------------------------------------------------------------------
// The six routers, over one account and one of everything about it
// ---------------------------------------------------------------------------

/// The core defaults, plus the tenant grants above.
fn default_rules() -> FakePolicyClient {
    [Action::Create, Action::Update, Action::Delete]
        .into_iter()
        .fold(
            FakePolicyClient::builder()
                .with_default_rules()
                .allow(READER, Action::Read, Resource::account(), Scope::All)
                .allow(SCOPED, Action::Read, Resource::account(), Scope::Team)
                .allow(NEIGHBOUR, Action::Read, Resource::customer(), Scope::All)
                .allow(NEIGHBOUR, Action::Read, Resource::ledger(), Scope::All),
            |b, verb| b.allow(WRITER, verb, Resource::account(), Scope::All),
        )
        .build()
}

/// A request a route pattern answers: the seeded account for an id — so
/// an answer is data, never a 404 that would pass for a policy refusal.
fn concrete(pattern: &str) -> String {
    pattern
        .split('/')
        .map(|seg| if seg.starts_with('{') { ACCOUNT } else { seg })
        .collect::<Vec<_>>()
        .join("/")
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

/// The seeded mark, or the existence check's one fact.
fn carries_data(body: &str) -> bool {
    body.contains(MARK) || body.contains("\"exists\"")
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
async fn every_accounts_read_asks_policy_or_is_named_public() {
    let db = store().await;
    let gets = derived_get_routes();
    let named: BTreeMap<&str, &str> = PUBLIC.iter().chain(CALLER_NARROWED).copied().collect();
    let mut failures = Vec::new();
    for name in named.keys() {
        if !gets.contains(*name) {
            failures.push(format!(
                "{name}: listed, but the routers serve no such GET — delete its row"
            ));
        }
    }
    // The health read is the binary's own, named by path alone: no
    // router this test can build serves it.
    for route in gets.iter().filter(|r| r.as_str() != HEALTH) {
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
        match (answer.checked(), named.get(route.as_str())) {
            (true, None) | (false, Some(_)) => {}
            (true, Some(_)) => failures.push(format!(
                "{route}: refuses now ({answer:?}) — delete its row"
            )),
            (false, None) => failures.push(format!(
                "{route}: answered {answer:?} — a read must refuse a caller with no identity or \
                 ask policy, and must not answer a Basic guest on the core defaults \
                 (gate::read_accounts is the question); or name it PUBLIC with the reason \
                 it holds on every instance"
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} accounts-API GET routes break the rule:\n  {}",
        failures.len(),
        gets.len(),
        failures.join("\n  ")
    );
}

/// The other half: the check must not refuse everyone. A grant at `all`
/// reads each door; so do the auditor, which a recorded probe's reader
/// carries, and every caller the tree holds, each as it signs today: the
/// operator's session, the escalation router (`boss-jobs`
/// `escalation.rs`), the brewery seed (`prepare/tenant_data.rs`) and a
/// service signing as itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_at_all_reads_every_account_read() {
    let db = store().await;
    let callers = [
        session("emp-read-pin", READER),
        session("emp-read-pin", "platform-admin"),
        session("emp-read-pin", "audit-readonly"),
        session("automation:escalation-router", "platform-admin"),
        session("automation:brewery-seed", "platform-admin"),
        serde_json::to_string(&User::service("accounts")).unwrap(),
    ];
    for user in &callers {
        for path in DATA_READS {
            let policy = Arc::new(default_rules());
            let (status, body) = get(app(&db.pool, policy), path, Some(user)).await;
            assert_eq!(status, StatusCode::OK, "{user} {path}: {body}");
            assert!(carries_data(&body), "{user} {path}: {body}");
        }
    }
}

/// The door asks its own question: a sibling resource's read, or the
/// writes of this one, opens none of them — and neither does holding the
/// account in the session's own account ids.
#[tokio::test(flavor = "multi_thread")]
async fn no_other_grant_opens_an_account_read() {
    let db = store().await;
    for role in [NEIGHBOUR, WRITER, "ungranted"] {
        let user = session(REP, role);
        for path in DATA_READS {
            let policy = Arc::new(default_rules());
            let (status, body) = get(app(&db.pool, policy), path, Some(&user)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} {path}: {body}");
            assert!(!carries_data(&body), "{role} {path}: {body}");
        }
    }
}

/// A refused caller learns nothing of which ids exist: the seeded
/// account and one that never was are refused alike.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_does_not_say_whether_the_account_exists() {
    let db = store().await;
    let user = basic_guest();
    for path in &DATA_READS[1..6] {
        let absent = path.replace(ACCOUNT, "acc-never-was");
        let policy = Arc::new(default_rules());
        let held = get(app(&db.pool, policy.clone()), path, Some(&user)).await;
        let never = get(app(&db.pool, policy), &absent, Some(&user)).await;
        assert_eq!(held.0, StatusCode::FORBIDDEN, "{path}: {}", held.1);
        assert_eq!(held, never, "{path}");
    }
}

/// A grant narrower than `all` matches no row these reads could select,
/// so it is refused, saying so, rather than handed every account or an
/// empty list that reads as "no accounts".
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_narrower_than_all_is_refused_saying_why() {
    let db = store().await;
    let user = session("emp-scoped-pin", SCOPED);
    for path in DATA_READS {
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
    for path in DATA_READS {
        let policy = Arc::new(boss_policy_client::ReqwestPolicyClient::new(
            "accounts",
            dark.base.clone(),
        ));
        let (status, body) = get(app(&db.pool, policy), path, Some(&user)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}: {body}");
        assert!(!carries_data(&body), "{path}: {body}");
    }
}

/// The two reads named CALLER_NARROWED, measured: the account's own rep
/// is handed the seeded action, and a guest or a caller with no identity
/// is handed an empty list. Without the first half the second would pass
/// on a read that answers everyone nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_caller_narrowed_read_answers_its_owner_and_nobody_else() {
    let db = store().await;
    for (route, _) in CALLER_NARROWED {
        let path = concrete(route);
        let rep = session(REP, "service-tech");
        let (_, own) = get(app(&db.pool, Arc::new(default_rules())), &path, Some(&rep)).await;
        assert!(carries_data(&own), "{path}: the rep's own answer: {own}");
        for stranger in [None, Some(basic_guest())] {
            let (_, body) = get(
                app(&db.pool, Arc::new(default_rules())),
                &path,
                stranger.as_deref(),
            )
            .await;
            assert!(!carries_data(&body), "{path} {stranger:?}: {body}");
        }
    }
}
