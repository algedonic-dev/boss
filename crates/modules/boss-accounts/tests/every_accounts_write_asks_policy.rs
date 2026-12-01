//! Every write the accounts API serves asks policy before it does
//! anything else (backlog 00c4d687, 2026-12-01): the write half of
//! `every_accounts_read_asks_policy_or_is_named_public.rs`.
//!
//! WHY IT EXISTS. The reads took a caller and asked policy on 2026-11-30
//! (car 76169b5b); the eleven writes beside them took none, so any
//! signed-in session that was not read-only — a sales rep granted only
//! her own accounts, a bookkeeper granted none — could write or delete
//! every account, its contacts, team, notes and support cases.
//!
//! THE ROUTE LIST IS DERIVED, NOT TYPED (CLAUDE.md §9a): every method
//! but GET on every `.route(` of the routers the binary merges must be a
//! row of [`WRITES`], and every row is sent. So a write added without a
//! row fails here, and one added with a row and no check fails below.
//!
//! THE JUDGEMENT IS MEASURED, BEFORE ANY OTHER THING CAN ANSWER. A
//! refusal is judged with a store no connection reaches, a Class
//! registry holding no code and an account with open tickets: a door
//! that touched any of them first would answer 500, 400, 422 or 409
//! where this asks for 403.

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use boss_assets_client::FakeAssetsClient;
use boss_classes_client::FakeClassesClient;
use boss_policy_client::{
    Action, FakePolicyClient, PolicyClient, Resource, Scope, SimBypassPolicyClient, User,
};
use boss_testing::dark_port::{DarkPort, dark_port};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use support::{
    ACCOUNT, BIN, MARK, REP, Recording, app, app_over, basic_guest, crate_file, derived_routes,
    session, store,
};
use tower::ServiceExt;

struct Write {
    method: &'static str,
    /// The path the router declares.
    route: &'static str,
    /// The same path over the seeded rows.
    path: &'static str,
    /// What the door asks on `account`. Only the account itself is
    /// created or deleted; a contact, a team seat, a note or a case is
    /// part of the account's record, so writing or removing one updates
    /// the account — what a file attached to it already asks
    /// (boss-content files).
    asks: Action,
    body: fn() -> Value,
}

fn none() -> Value {
    Value::Null
}

/// Every write, in an order one seeded store admits from first to last:
/// the two that take the account's rows away come last.
const WRITES: &[Write] = &[
    Write {
        method: "post",
        route: "/api/people/accounts",
        path: "/api/people/accounts",
        asks: Action::Create,
        body: || json!({ "id": "acc-new-pin", "contacts": [] }),
    },
    Write {
        method: "put",
        route: "/api/people/accounts/{id}/contacts",
        path: "/api/people/accounts/acc-read-pin/contacts",
        asks: Action::Update,
        body: || {
            json!([{
                "id": "cc-new-pin",
                "account_id": ACCOUNT,
                "name": "n",
                "role": "buyer",
                "email": "n@example.com",
                "is_primary": true,
            }])
        },
    },
    Write {
        method: "post",
        route: "/api/people/accounts/{account_id}/account-team",
        path: "/api/people/accounts/acc-read-pin/account-team",
        asks: Action::Update,
        body: || json!({ "employee_id": REP, "role": "service-manager" }),
    },
    Write {
        method: "delete",
        route: "/api/people/accounts/{account_id}/account-team/{role}",
        path: "/api/people/accounts/acc-read-pin/account-team/service-manager",
        asks: Action::Update,
        body: none,
    },
    Write {
        method: "post",
        route: "/api/people/account-account-team/batch",
        path: "/api/people/account-account-team/batch",
        asks: Action::Update,
        body: || {
            json!([{
                "id": "cat-batch-pin",
                "account_id": ACCOUNT,
                "employee_id": REP,
                "role": "customer-success",
            }])
        },
    },
    Write {
        method: "post",
        route: "/api/people/accounts/{account_id}/notes",
        path: "/api/people/accounts/acc-read-pin/notes",
        asks: Action::Update,
        body: || json!({ "kind": "note", "body": "written" }),
    },
    Write {
        method: "delete",
        route: "/api/people/accounts/{account_id}/notes/{note_id}",
        path: "/api/people/accounts/acc-read-pin/notes/cn-pin",
        asks: Action::Update,
        body: none,
    },
    Write {
        method: "post",
        route: "/api/people/support-cases",
        path: "/api/people/support-cases",
        asks: Action::Update,
        body: || {
            json!({
                "id": "sc-new-pin",
                "account_id": ACCOUNT,
                "channel": "email",
                "category": "billing",
                "subject": "s",
                "body": "b",
                "opened_on": "2026-01-02",
                "status": "open",
            })
        },
    },
    Write {
        method: "put",
        route: "/api/people/support-cases/{id}",
        path: "/api/people/support-cases/sc-pin",
        asks: Action::Update,
        body: || json!({ "resolution_notes": "written" }),
    },
    Write {
        method: "put",
        route: "/api/people/accounts/{id}",
        path: "/api/people/accounts/acc-read-pin",
        asks: Action::Update,
        body: || json!({ "id": ACCOUNT, "contacts": [] }),
    },
    Write {
        method: "delete",
        route: "/api/people/accounts/{id}",
        path: "/api/people/accounts/acc-read-pin",
        asks: Action::Delete,
        body: none,
    },
];

const VERBS: [Action; 3] = [Action::Create, Action::Update, Action::Delete];

/// A tenant role granted only the read.
const READER: &str = "account-reader";
/// A tenant role granted every write, on the accounts in its own list.
const SCOPED: &str = "own-accounts-writer";
/// A tenant role granted every write of two sibling resources.
const NEIGHBOUR: &str = "customer-and-employee-writer";

impl Write {
    fn name(&self) -> String {
        format!("{} {}", self.method, self.route)
    }

    async fn send(&self, app: Router, user: Option<&str>) -> (StatusCode, String) {
        self.send_naming(app, user, Claim::Nobody).await
    }

    /// [`Self::send`], with the request naming an actor where `claim`
    /// says.
    async fn send_naming(
        &self,
        app: Router,
        user: Option<&str>,
        claim: Claim<'_>,
    ) -> (StatusCode, String) {
        let path = match claim {
            Claim::Query(who) => format!("{}?actor_id={who}", self.path),
            _ => self.path.to_string(),
        };
        let mut req = Request::builder()
            .method(self.method.to_uppercase().as_str())
            .uri(path);
        if let Some(user) = user {
            req = req.header("x-boss-user", user);
        }
        let body = match (claim, (self.body)()) {
            (Claim::Body(who), Value::Null) => json!({ "actor_id": who }),
            (Claim::Body(who), mut body) => {
                let target = if body.is_array() {
                    &mut body[0]
                } else {
                    &mut body
                };
                target["actor_id"] = who.clone();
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

/// Where a request names who wrote it. An array body names it in its
/// first element.
#[derive(Clone, Copy, Debug)]
enum Claim<'a> {
    Nobody,
    Query(&'a str),
    Body(&'a Value),
}

/// The routers over a store no connection reaches, a Class registry that
/// holds no code and an account with open tickets.
fn unreachable_app(dark: &DarkPort, policy: Arc<dyn PolicyClient>) -> Router {
    let pool: PgPool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(1))
        .connect_lazy(&format!("postgres://nobody@{}/none", dark.addr))
        .expect("a lazy pool opens nothing");
    app_over(
        &pool,
        policy,
        Arc::new(FakeAssetsClient::with_count(3)),
        Some(Arc::new(FakeClassesClient::with(vec![]))),
    )
}

/// The core defaults, plus the tenant grants above.
fn default_rules() -> FakePolicyClient {
    VERBS
        .into_iter()
        .fold(
            FakePolicyClient::builder().with_default_rules().allow(
                READER,
                Action::Read,
                Resource::account(),
                Scope::All,
            ),
            |b, verb| {
                b.allow(SCOPED, verb, Resource::account(), Scope::Territory)
                    .allow(NEIGHBOUR, verb, Resource::customer(), Scope::All)
                    .allow(NEIGHBOUR, verb, Resource::employee(), Scope::All)
            },
        )
        .build()
}

/// A route added to any of the routers, or to the binary, without a row
/// here is a write nothing below sends.
#[test]
fn every_write_route_the_binary_serves_is_a_row() {
    let served: BTreeSet<String> = derived_routes()
        .into_iter()
        .flat_map(|(path, methods)| {
            methods
                .into_iter()
                .filter(|m| !["get", "head", "options"].contains(m))
                .map(move |m| format!("{m} {path}"))
                .collect::<Vec<_>>()
        })
        .collect();
    let rows: BTreeSet<String> = WRITES.iter().map(Write::name).collect();
    assert_eq!(
        served, rows,
        "left: the writes the accounts API serves; right: the rows of WRITES. A write asks \
         policy first (gate::require) and has a row here that sends it"
    );
    assert_eq!(rows.len(), WRITES.len(), "a write is listed twice");
}

/// The defect: a caller with no grant on the write is refused on every
/// door, one question asked and nothing else touched.
#[tokio::test]
async fn a_caller_the_policy_does_not_grant_writes_nothing() {
    let dark = dark_port();
    let callers = [
        ("no identity at all", None),
        ("a Basic guest", Some(basic_guest())),
        ("a role granted nothing", Some(session(REP, "bookkeeper"))),
        ("the reader", Some(session(REP, READER))),
        ("the auditor", Some(session(REP, "audit-readonly"))),
        ("the smoke role", Some(session(REP, "smoke-tester"))),
        ("break-glass", Some(session(REP, "break-glass"))),
        ("a sibling's writer", Some(session(REP, NEIGHBOUR))),
        ("a sim on no sim chain", Some(sim())),
    ];
    let mut failures = Vec::new();
    for (who, user) in &callers {
        for write in WRITES {
            let asked = Arc::new(AtomicUsize::new(0));
            let policy = Arc::new(Recording {
                inner: default_rules(),
                asked: asked.clone(),
            });
            let (status, body) = write
                .send(unreachable_app(&dark, policy), user.as_deref())
                .await;
            let asked = asked.load(Ordering::SeqCst);
            if status != StatusCode::FORBIDDEN || asked != 1 || body.contains(MARK) {
                failures.push(format!(
                    "{who}: {} answered {status}, {asked} question(s): {body}",
                    write.name()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} refusals were not made:\n  {}",
        failures.len(),
        callers.len() * WRITES.len(),
        failures.join("\n  ")
    );
}

/// No write here has a row predicate, so a grant on the caller's own
/// accounts is refused saying so — the account in the session's list
/// included — rather than widened to every account.
#[tokio::test]
async fn a_grant_narrower_than_all_is_refused_saying_why() {
    let dark = dark_port();
    let user = session(REP, SCOPED);
    for write in WRITES {
        let policy = Arc::new(default_rules());
        let (status, body) = write
            .send(unreachable_app(&dark, policy), Some(&user))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}: {body}", write.name());
        let said = format!(
            "{} on account is granted to role {SCOPED} only at scope {}; this door has \
             no row predicate",
            write.asks.as_str(),
            Scope::Territory.to_db_string()
        );
        assert!(body.contains(&said), "{}: {body}", write.name());
    }
}

/// Each door asks its own verb: the other two, held together with the
/// read, open none of them, and the one it asks opens it alone.
#[tokio::test(flavor = "multi_thread")]
async fn each_write_is_opened_by_its_own_verb_and_no_other() {
    let dark = dark_port();
    let db = store().await;
    let user = session(REP, "one-verb");
    for write in WRITES {
        let others = VERBS
            .into_iter()
            .chain([Action::Read])
            .filter(|v| *v != write.asks)
            .fold(FakePolicyClient::builder(), |b, verb| {
                b.allow("one-verb", verb, Resource::account(), Scope::All)
            })
            .build();
        let (status, body) = write
            .send(unreachable_app(&dark, Arc::new(others)), Some(&user))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}: {body}", write.name());

        let own = FakePolicyClient::builder()
            .allow("one-verb", write.asks, Resource::account(), Scope::All)
            .build();
        let (status, body) = write.send(app(&db.pool, Arc::new(own)), Some(&user)).await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
    }
}

/// The check must not refuse everyone. Every caller in the tree that
/// writes an account today, as it signs, is admitted on the core default
/// rules: the operator's session, the gateway's inquiry door
/// (`passkey::sign_as_gateway`), the brewery seed
/// (`prepare/tenant_data.rs`) and a service signing as itself.
#[tokio::test(flavor = "multi_thread")]
async fn the_callers_the_tree_holds_still_write() {
    let callers = [
        session("emp-read-pin", "platform-admin"),
        session(boss_core::actor::GATEWAY_ACTOR_ID, "platform-admin"),
        session("automation:brewery-seed", "platform-admin"),
        serde_json::to_string(&User::service("accounts")).unwrap(),
    ];
    for user in &callers {
        let db = store().await;
        for write in WRITES {
            let policy = Arc::new(default_rules());
            let (status, body) = write.send(app(&db.pool, policy), Some(user)).await;
            assert!(
                status.is_success(),
                "{user} {} {status}: {body}",
                write.name()
            );
        }
    }
}

/// What boss-sim's `LiveApiOutput` signs every call with.
fn sim() -> String {
    session("automation:sim", "system-sim")
}

/// The sim holds no grant: it is admitted at the boundary, on a sim
/// instance, on a sim chain, as itself. Any one of the three missing and
/// its write is refused as anyone's is.
#[tokio::test(flavor = "multi_thread")]
async fn the_sim_writes_only_through_the_bypass() {
    let dark = dark_port();
    let db = store().await;
    let wrapped = |on| SimBypassPolicyClient::wrap(Arc::new(FakePolicyClient::deny_all()), on);
    for write in WRITES {
        for (who, on, chain) in [
            (sim(), false, true),
            (sim(), true, false),
            (session(REP, "bookkeeper"), true, true),
        ] {
            let (status, body) = boss_core::sim_origin::with_sim_chain(
                chain,
                write.send(unreachable_app(&dark, wrapped(on)), Some(&who)),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{who} {}: {body}",
                write.name()
            );
        }
        let (status, body) = boss_core::sim_origin::with_sim_chain(
            true,
            write.send(app(&db.pool, wrapped(true)), Some(&sim())),
        )
        .await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
    }
}

/// Who the sim writes for is the caller it SIGNS as: the simulated
/// employee's id under role `system-sim`, the identity
/// `boss_policy_client::is_sim_identity` reads and the workforce's step
/// claim is signed with. `automation:sim` naming an employee in the body
/// or the query is refused as anyone naming another is.
#[tokio::test(flavor = "multi_thread")]
async fn the_sim_names_an_employee_by_signing_as_one() {
    let dark = dark_port();
    let db = store().await;
    let admitted = || SimBypassPolicyClient::wrap(Arc::new(FakePolicyClient::deny_all()), true);
    let rep = json!(REP);
    for write in WRITES {
        for claim in [Claim::Query(REP), Claim::Body(&rep)] {
            let (status, body) = boss_core::sim_origin::with_sim_chain(
                true,
                write.send_naming(unreachable_app(&dark, admitted()), Some(&sim()), claim),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{claim:?} {}: {body}",
                write.name()
            );
        }
        let (status, body) = boss_core::sim_origin::with_sim_chain(
            true,
            write.send_naming(
                app(&db.pool, admitted()),
                Some(&session(REP, "system-sim")),
                Claim::Body(&rep),
            ),
        )
        .await;
        assert!(status.is_success(), "{} {status}: {body}", write.name());
    }
    assert_eq!(
        recorded_actors(&db.pool).await,
        BTreeSet::from([REP.into()])
    );
}

/// Every actor the outbox's facts name: the stamp on each, the author of
/// each note and the one who removed one.
async fn recorded_actors(pool: &PgPool) -> BTreeSet<String> {
    let facts: Vec<(String, Value)> =
        sqlx::query_as("SELECT kind, payload FROM event_outbox ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap();
    let kinds: BTreeSet<&str> = facts.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        BTreeSet::from([
            "accounts.account.created",
            "accounts.account.updated",
            "accounts.account.deleted",
            "accounts.account.team-assigned",
            "accounts.account.team-unassigned",
            "accounts.account.note-posted",
            "accounts.account.note-deleted",
            "accounts.support-case.opened",
            "accounts.support-case.updated",
        ]),
        "a kind of account fact was not recorded, so nothing below judged it"
    );
    facts
        .iter()
        .flat_map(|(kind, payload)| {
            let keys: &[&str] = match kind.as_str() {
                "accounts.account.note-posted" => &["_actor", "actor_id"],
                "accounts.account.note-deleted" => &["_actor", "deleted_by"],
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

/// Every write is recorded as the caller that signed it (backlog
/// af409641): the stamp on the fact, the note's author, the auto-posted
/// team note's author and who removed a note. Each signer here is one
/// the request named in full, or did not name at all; the last two are
/// no employee, and an automation's note is the automation's (until
/// migration 20261201095417 the column could hold only an employee).
#[tokio::test(flavor = "multi_thread")]
async fn every_write_is_recorded_as_the_caller_that_signed_it() {
    for (id, recorded) in [
        (REP, REP),
        ("agent-claude-b", "agent-claude-b"),
        ("rule:seed-pin", "automation:rule:seed-pin"),
    ] {
        let user = session(id, "platform-admin");
        let (by_id, by_record, nobody) = (json!(id), json!(recorded), Value::Null);
        for claim in [
            Claim::Nobody,
            Claim::Query(id),
            Claim::Body(&by_id),
            Claim::Body(&by_record),
            Claim::Body(&nobody),
        ] {
            let db = store().await;
            for write in WRITES {
                let (status, body) = write
                    .send_naming(app(&db.pool, Arc::new(default_rules())), Some(&user), claim)
                    .await;
                assert!(
                    status.is_success(),
                    "{id} {claim:?} {} {status}: {body}",
                    write.name()
                );
                if write.name().ends_with("notes/{note_id}") {
                    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                        "SELECT actor_id, deleted_by FROM account_notes ORDER BY deleted_by",
                    )
                    .fetch_all(&db.pool)
                    .await
                    .unwrap();
                    // cn-pin, seeded under REP and removed here; then the
                    // assign's note, the unassign's and the posted one.
                    let written = (recorded.to_string(), None);
                    assert_eq!(
                        rows,
                        [
                            (REP.to_string(), Some(recorded.to_string())),
                            written.clone(),
                            written.clone(),
                            written,
                        ],
                        "{id} {claim:?}"
                    );
                }
            }
            assert_eq!(
                recorded_actors(&db.pool).await,
                BTreeSet::from([recorded.to_string()]),
                "{id} {claim:?}"
            );
        }
    }
}

/// The defect (backlog af409641): a caller granted the write names
/// another as its author, in the query or in the body. Every write
/// refuses it, after policy is asked and before anything else is.
#[tokio::test]
async fn a_write_naming_another_actor_is_refused() {
    let dark = dark_port();
    let user = session("emp-other-pin", "platform-admin");
    let bodies = [json!(REP), json!(""), json!(7), json!([REP]), json!(false)];
    let claims = [
        Claim::Query(REP),
        Claim::Query(""),
        Claim::Query("emp-other-pin&actor_id=emp-rep-pin"),
        Claim::Query("emp-rep-pin&actor_id=emp-other-pin"),
    ];
    let mut failures = Vec::new();
    for write in WRITES {
        for claim in claims.into_iter().chain(bodies.iter().map(Claim::Body)) {
            let asked = Arc::new(AtomicUsize::new(0));
            let policy = Arc::new(Recording {
                inner: default_rules(),
                asked: asked.clone(),
            });
            let (status, body) = write
                .send_naming(unreachable_app(&dark, policy), Some(&user), claim)
                .await;
            let asked = asked.load(Ordering::SeqCst);
            if status != StatusCode::UNPROCESSABLE_ENTITY
                || asked != 1
                || !body.contains(r#""signed_as":"emp-other-pin""#)
            {
                failures.push(format!(
                    "{claim:?}: {} answered {status}, {asked} question(s): {body}",
                    write.name()
                ));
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

/// The claim in an array body is read from every element of it.
#[tokio::test]
async fn the_second_element_of_an_array_body_is_judged_too() {
    let dark = dark_port();
    for write in WRITES.iter().filter(|w| (w.body)().is_array()) {
        let element = (write.body)()[0].clone();
        let mut naming = element.clone();
        naming["actor_id"] = json!(REP);
        let req = Request::builder()
            .method(write.method.to_uppercase().as_str())
            .uri(write.path)
            .header("x-boss-user", session("emp-other-pin", "platform-admin"))
            .header("content-type", "application/json")
            .body(Body::from(json!([element, naming]).to_string()))
            .unwrap();
        let resp = unreachable_app(&dark, Arc::new(default_rules()))
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            write.name()
        );
    }
}

/// No one signed it, so there is no one to record: refused even where
/// policy would allow it — no header at all, or the anonymous id under a
/// role that holds every grant (the hole backlog 0f9f8f64 names in the
/// ledger).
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
                    unreachable_app(&dark, Arc::new(boss_policy_client::PermissivePolicyClient)),
                    user.as_deref(),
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

/// A policy service that cannot be asked refuses as an outage: a caller
/// policy would have allowed writes nothing meanwhile.
#[tokio::test]
async fn a_dark_policy_service_refuses_every_write() {
    let dark = dark_port();
    let user = session("emp-read-pin", "platform-admin");
    for write in WRITES {
        let policy = Arc::new(boss_policy_client::ReqwestPolicyClient::new(
            "accounts",
            dark.base.clone(),
        ));
        let (status, body) = write
            .send(unreachable_app(&dark, policy), Some(&user))
            .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}: {body}",
            write.name()
        );
        assert!(
            body.contains("policy"),
            "{}: the outage named is not policy's: {body}",
            write.name()
        );
    }
}

/// What no port-level test reaches: the binary hands the routers the
/// real engine, and no client that allows every write (the shape of
/// commerce's `the_commerce_api_wires_policy.rs`).
#[test]
fn the_accounts_api_binary_wires_the_policy_engine() {
    let source: String = crate_file(BIN)
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for wired in [
        "SimBypassPolicyClient::from_env(",
        "ReqwestPolicyClient::new(",
    ] {
        assert!(source.contains(wired), "{BIN} does not wire {wired}..)");
    }
    for open in ["PermissivePolicyClient", "FakePolicyClient"] {
        assert!(!source.contains(open), "{BIN} wires {open}");
    }
}
