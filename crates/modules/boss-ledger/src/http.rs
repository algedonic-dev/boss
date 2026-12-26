//! HTTP surface for the ledger. v1d ships read-only endpoints:
//!
//! - `GET /api/ledger/health`
//! - `GET /api/ledger/accounts` — full chart of accounts
//! - `POST /api/ledger/accounts/batch` — the tenant declares its chart,
//!   insert-if-absent by code (backlog 41af5195; `accounts` module)
//! - `POST /api/ledger/tax/batch` — the tenant declares its tax kinds
//!   and sales-tax rates, insert-if-absent (backlog 7f163e58;
//!   `tax_registry` module); `GET /api/ledger/tax-kinds` and
//!   `GET /api/ledger/sales-tax-rates` read them back
//! - `GET /api/ledger/trial-balance?as_of=YYYY-MM-DD` — per-account totals
//! - `GET /api/ledger/entries?account_code=XXXX&limit=N` — drill-down entries
//! - `GET /api/ledger/entries?fact_id=UUID` — entries for a specific fact
//! - `GET /api/ledger/entries/:id` — single entry with lines
//!
//! Posting is synchronous inside domain writes (see `postgres::post_fact_in_tx`),
//! so this service is a pure read layer.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use boss_policy::User;
use sqlx::PgPool;

mod accounts;
mod author;
mod bank_settlements;
mod bills;
mod entries;
mod facts;
mod income;
mod keg_deposits;
mod payroll;
mod periods;
mod posting_rules;
mod revenue;
mod statements;
mod tax;
mod tax_registry;

use accounts::*;
use bank_settlements::*;
use bills::*;
use entries::*;
use facts::*;
use keg_deposits::*;
use payroll::*;
use periods::*;
use posting_rules::*;
use revenue::*;
use statements::*;
use tax::*;
use tax_registry::*;

/// Who may write, asked of policy (backlog 34f0a954, 2026-09-28): a
/// declared control through the registry-write ladder
/// ([`boss_policy_client::writes::require_registry_write`], the classes
/// doors' since 553cf479) — no caller 401, a deny or a grant narrower
/// than `all` 403 (the books belong to no person and no department), a
/// policy service that cannot answer its own 503. Until then these doors
/// checked `reject_if_auditor` alone, so the router-wide `ledger` READ
/// grant was all a caller needed to post a journal entry, pay a bill or
/// file a tax return: the `smoke-tester` fixture role, which holds that
/// read by the shipped defaults and is not on the gateway's read-only
/// floor, wrote the ledger through every one of them. That check refused
/// the role string "auditor", which no seed, fixture or core role
/// carries, and was deleted once no door called it (backlog 432f0eb4).
///
/// The deploy superuser holds every action asked here from the platform
/// defaults — the finance page's operator, and what the dispatcher's
/// rules, `boss tenant publish` and a tenant engine's prepare sign as;
/// the simulator is admitted by the binary's
/// `SimBypassPolicyClient::from_env`; a tenant grants its finance leads
/// `ledger` in its own seed.
async fn require_write(
    parts: &mut axum::http::request::Parts,
    state: &Arc<LedgerApiState>,
    control: boss_policy_client::Pair,
) -> Result<User, Response> {
    use axum::extract::FromRequestParts;
    let boss_policy_client::CurrentUser(user) =
        boss_policy_client::CurrentUser::from_request_parts(parts, state).await?;
    boss_policy_client::writes::require_registry_write(state.policy.as_ref(), &user, control)
        .await?;
    Ok(user)
}

/// The caller of a door that ADDS a row to the books — a journal entry,
/// a settlement, a bill, a payroll run, a filing — admitted by
/// Create on `ledger` ([`require_write`]). An extractor rather
/// than a call in each handler so it runs before the body is read: a
/// refusal needs no well-formed body and says nothing about one.
pub(super) struct LedgerCreate(pub(super) User);

/// The caller of a door that CHANGES a row already on the books —
/// settling, sweeping, paying, remitting, superseding — admitted by
/// Update on `ledger` ([`require_write`]).
pub(super) struct LedgerUpdate(pub(super) User);

/// The caller of a door that publishes a posting or projection rule,
/// admitted by Create on `posting-rule` ([`require_write`], backlog
/// 432f0eb4). Not `ledger`: the posting path takes the NEWEST version of
/// a fact kind's rule (`load_newest_rule_in_tx`), so a holder of the
/// `ledger` grant a tenant gives its finance leads could publish version
/// N+1 and redirect every later automated posting without writing one
/// entry. The rules are the operating model's machinery, like the chart
/// (`ledger-account`) and the tax regime.
pub(super) struct PostingRuleCreate(pub(super) User);

/// The caller of the rate-schedule upsert, admitted by Create on
/// `tax-regime` ([`require_write`], backlog 432f0eb4) — the resource the
/// tenant's filing kinds and sales-tax rates are declared under. It rode
/// `ledger` Update until then; Create, because the door is an upsert and
/// a grant that may only change a row must not add one.
pub(super) struct TaxRegimeCreate(pub(super) User);

/// Each extractor above is one declared control asked through
/// [`require_write`]; the control is the whole difference between them.
macro_rules! asks {
    ($door:ident, $control:ident) => {
        impl axum::extract::FromRequestParts<Arc<LedgerApiState>> for $door {
            type Rejection = Response;

            async fn from_request_parts(
                parts: &mut axum::http::request::Parts,
                state: &Arc<LedgerApiState>,
            ) -> Result<Self, Response> {
                require_write(parts, state, boss_policy_client::controls::$control)
                    .await
                    .map(Self)
            }
        }
    };
}

asks!(LedgerCreate, CREATE_LEDGER);
asks!(LedgerUpdate, UPDATE_LEDGER);
asks!(PostingRuleCreate, CREATE_POSTING_RULE);
asks!(TaxRegimeCreate, CREATE_TAX_REGIME);

#[derive(Clone)]
pub struct LedgerApiState {
    pub pool: PgPool,
    /// Domain publisher for upstream `ledger.*` events. `None` in tests
    /// and when the binary launches without `nats_url`. Every
    /// fact-write site emits its corresponding `ledger.<thing>` event
    /// when this is `Some` so `rebuild_facts` has audit_log rows to
    /// project from.
    pub publisher: Option<Arc<boss_core::publisher::DomainPublisher>>,
    /// Authoritative clock. Every handler that stamps a date into a
    /// financial_fact or audit event reads `now` via
    /// `state.clock.now().await`. Production wires
    /// `ReqwestClockClient` pointing at the deployed `boss-clock-api`
    /// (wall mode); demo wires it pointing at the sim-mode
    /// clock-api. Services never inspect headers or env vars to
    /// learn whether time is sim or wall — the Clock decides.
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
    /// Policy engine for the read gate below. Required: until backlog
    /// 7048afa8 (2026-09-26) this was an `Option` and `None` let every
    /// read through — fail-open by configuration, guarded only by a
    /// comment. Now a surface cannot be built without a client, and a
    /// test that wants the gate out of its way says so by wiring
    /// `PermissivePolicyClient`. `boss-ledger-api` wires the real
    /// engine, pinned by `tests/the_ledger_api_wires_policy.rs`.
    pub policy: Arc<dyn boss_policy_client::PolicyClient>,
}

/// Router-wide gate on READING `/api/ledger/*`.
///
/// Everything here is the company's finances: the trial balance, all
/// three statements, every journal entry, tax liability, bills. None
/// of it had any read gate at all, so a caller who could reach the port
/// could read the whole ledger.
///
/// A layer rather than a per-handler check on purpose: a forgotten read
/// gate is invisible until it is someone else's incident, and a layer
/// cannot be forgotten by a new route. The WRITE gate is per door
/// ([`LedgerCreate`] / [`LedgerUpdate`]) because each door names its
/// own verb; `tests/a_ledger_write_asks_policy.rs` reads every write
/// route off this router and refuses one that admits a ledger reader.
///
/// `/health` is exempt: monitoring probes it without a session, and it
/// returns no financial data.
async fn require_ledger_read(
    State(state): State<Arc<LedgerApiState>>,
    boss_policy_client::CurrentUser(user): boss_policy_client::CurrentUser,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if req.uri().path().ends_with("/health") {
        return next.run(req).await;
    }
    match state
        .policy
        .ask(&user, boss_policy_client::controls::READ_LEDGER)
        .await
    {
        Ok(d) if d.is_allowed() => next.run(req).await,
        Ok(_) => (
            StatusCode::FORBIDDEN,
            "reading /api/ledger/* requires a `ledger` read grant",
        )
            .into_response(),
        Err(e) => {
            // Fail closed. An unreachable policy engine must not open
            // the company's books — and the refusal is the one every
            // door gives: 503 + Retry-After for an outage (backlog
            // fe9d212c).
            tracing::warn!(error = %e, "ledger read gate: policy check failed");
            e.into_response()
        }
    }
}

/// `GET /api/ledger/financial-accounts` — `{"as_of", "data": [account]}`,
/// each account projected at the clock's `now` (stale and unreadable
/// judged against it). A record that cannot be read is a 502 naming
/// why, never an empty list: no evidence is not a pass.
async fn financial_accounts(
    state: &LedgerApiState,
    accounts: &dyn crate::financial_accounts::FinancialAccounts,
) -> Response {
    let now = boss_clock_client::now_from(&state.clock).await;
    match accounts.accounts(now).await {
        Ok(rows) => Json(serde_json::json!({ "as_of": now, "data": rows })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
    }
}

/// The reader [`router`] wires when none is given: every read refused,
/// naming the omission.
struct Unwired;

#[async_trait::async_trait]
impl crate::financial_accounts::FinancialAccounts for Unwired {
    async fn accounts(
        &self,
        _now: chrono::DateTime<chrono::Utc>,
    ) -> Result<
        Vec<crate::financial_accounts::FinancialAccount>,
        crate::financial_accounts::FinancialAccountsError,
    > {
        Err(
            crate::financial_accounts::FinancialAccountsError::Unreachable(
                "this ledger surface was built without a financial-accounts reader \
                 (boss_ledger::http::router_with wires one)"
                    .into(),
            ),
        )
    }
}

/// Build the enrichment stamp for in-tx event recording (outbox
/// phase 2): the caller's actor + the authoritative timestamp, with
/// `_simulated` resolved by the publisher's clock probe when one is
/// wired. Fact-write handlers record their `ledger.*` events in the
/// DOMAIN TRANSACTION via this stamp (see
/// `events::record_ledger_event_in_tx`); nothing publishes them
/// post-commit anymore. The actor is [`author::signer`], the same one a
/// write records as its author (backlog 7bf42e2b).
pub(crate) async fn event_stamp(
    state: &LedgerApiState,
    user: &boss_policy_client::User,
) -> boss_core::publisher::EventStamp {
    stamp_as(state, author::signer(user)).await
}

/// [`event_stamp`] for a door that has already resolved who signs — the
/// registry-write ladder's actor (backlog 59deda40), which has no
/// fallback author on any path.
pub(crate) async fn stamp_as(
    state: &LedgerApiState,
    actor: boss_core::actor::ActorId,
) -> boss_core::publisher::EventStamp {
    match &state.publisher {
        Some(p) => p.stamp_with_actor(actor).await,
        None => boss_core::publisher::EventStamp::new("ledger", actor),
    }
}

/// The chart and tax doors' policy question (backlog 59deda40,
/// 2026-09-28): Create on the door's own registry, through the
/// registry-write ladder
/// ([`boss_policy_client::writes::require_registry_write`], the classes
/// doors' since 553cf479) — no caller 401, a deny or a grant narrower
/// than `all` 403, a policy service that cannot answer 503 — and on an
/// allow the stamp the door's facts are signed with. Until then both
/// doors checked the caller's access tier and never asked policy, so no
/// rule could widen or narrow who declares the chart or the tax regime.
/// The sim is admitted by the binary's `SimBypassPolicyClient::from_env`
/// (85e7f10f).
async fn authorize_declaration(
    state: &LedgerApiState,
    user: &User,
    control: boss_policy_client::Pair,
) -> Result<boss_core::publisher::EventStamp, Response> {
    let actor =
        boss_policy_client::writes::require_registry_write(state.policy.as_ref(), user, control)
            .await?;
    Ok(stamp_as(state, actor).await)
}

/// The surface with neither port wired: the Financial accounts route
/// answers 502 naming the omission, so a binary that forgot to wire one
/// is loud rather than an empty "no accounts", and a month reopening or
/// a year close answers 503 rather than trusting its body. Every test
/// that builds the ledger for another door takes this;
/// `boss-ledger-api` wires both real adapters through [`router_with`].
pub fn router(state: LedgerApiState) -> Router {
    router_with(
        state,
        Arc::new(Unwired),
        Arc::new(crate::reopening::UnavailableApprovals),
    )
}

/// [`router`] with its two ports given: `accounts`, the Financial
/// accounts reader (design 02894662, backlog e955e8e9), and `approvals`,
/// the reader of the signed packet a month reopening or a year close
/// consumes (backlogs e536e91a, d1ba720a). Two cars each added one port
/// by making `router` a wrapper over a function of their own (ab273923,
/// df0ec606), so either side of their merge dropped the other's; one
/// function holding every route takes both, and the carrier rides them
/// as one car (review f56f4f9e B1).
pub fn router_with(
    state: LedgerApiState,
    accounts: Arc<dyn crate::financial_accounts::FinancialAccounts>,
    approvals: Arc<dyn crate::reopening::ReopenApprovals>,
) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/ledger/health", get(health))
        // Money held outside BOSS as the world states it — the Stripe
        // balance, projected from its gauge sensor's newest reading
        // (design 02894662). A read like every other here, behind the
        // router-wide `ledger` read gate below.
        .route(
            "/api/ledger/financial-accounts",
            get(move |State(state): State<Arc<LedgerApiState>>| {
                let accounts = accounts.clone();
                async move { financial_accounts(&state, accounts.as_ref()).await }
            }),
        )
        .route("/api/ledger/accounts", get(list_accounts))
        .route(
            "/api/ledger/accounts/batch",
            axum::routing::post(declare_accounts_batch),
        )
        // The tenant's tax regime as registry data (backlog 7f163e58):
        // the door `boss tenant publish` sends seeds/tax.toml through,
        // insert-if-absent, and the two reads of what it landed.
        .route(
            "/api/ledger/tax/batch",
            axum::routing::post(declare_tax_batch),
        )
        .route("/api/ledger/tax-kinds", get(list_tax_kinds))
        .route("/api/ledger/sales-tax-rates", get(list_sales_tax_rates))
        .route("/api/ledger/trial-balance", get(trial_balance))
        .route("/api/ledger/income-statement", get(income_statement))
        .route("/api/ledger/balance-sheet", get(balance_sheet))
        .route("/api/ledger/cash-flow", get(cash_flow_statement))
        .route("/api/ledger/entries", get(list_entries))
        .route("/api/ledger/entries/{id}", get(get_entry))
        .route(
            "/api/ledger/periods",
            get(list_periods_handler).post(create_period_handler),
        )
        .route(
            "/api/ledger/periods/{id}/lock",
            axum::routing::post(lock_handler),
        )
        .route(
            "/api/ledger/periods/{id}/unlock",
            axum::routing::post(unlock_handler),
        )
        .route(
            "/api/ledger/periods/{id}/close",
            axum::routing::post(close_period_handler),
        )
        // What that close would post, written nowhere: the preview a
        // close packet's sign-off names by digest (design c2820008 D5,
        // backlog d1ba720a). A read, behind the read gate below.
        .route(
            "/api/ledger/periods/{id}/close-preview",
            get(close_preview_handler),
        )
        .route(
            "/api/ledger/journal-entries",
            axum::routing::post(create_manual_entry),
        )
        // Run a logged event the ledger refused again, now that the
        // condition has changed: its month reopened (backlog 63e667c6).
        .route(
            "/api/ledger/financial-facts/post-logged-event",
            axum::routing::post(post_logged_event_handler),
        )
        // Whether an event would post, asked before the step that emits
        // it completes (design a62c9eac D1). A read, behind the read gate.
        .route(
            "/api/ledger/financial-facts/would-post",
            axum::routing::post(would_post_handler),
        )
        .route(
            "/api/ledger/financial-facts/sum",
            axum::routing::post(financial_facts_sum_handler),
        )
        .route(
            "/api/ledger/financial-facts/{id}/supersede",
            axum::routing::post(supersede_fact_handler),
        )
        // The supersede door for a fact with no row: the log projects
        // it and the rules can never post it (backlog 4e87172f).
        .route(
            "/api/ledger/financial-facts/retire-unpostable",
            axum::routing::post(retire_unpostable_handler),
        )
        .route(
            "/api/ledger/bank-settlements",
            get(list_bank_settlements).post(create_bank_settlement),
        )
        .route(
            "/api/ledger/bank-settlements/from-paid-invoice",
            axum::routing::post(create_bank_settlement_from_paid_invoice),
        )
        .route(
            "/api/ledger/bank-settlements/{id}/settle",
            axum::routing::post(settle_bank_settlement),
        )
        .route(
            "/api/ledger/bank-settlements/sweep",
            axum::routing::post(sweep_bank_settlements),
        )
        .route(
            "/api/ledger/payroll-runs",
            get(list_payroll_runs).post(create_payroll_run),
        )
        .route(
            "/api/ledger/payroll-runs/synthesize",
            axum::routing::post(synthesize_payroll_run),
        )
        .route("/api/ledger/payroll-runs/{id}", get(get_payroll_run))
        .route(
            "/api/ledger/tax-filings",
            get(list_tax_filings).post(create_tax_filing),
        )
        .route("/api/ledger/tax-filings/{id}", get(get_tax_filing))
        .route(
            "/api/ledger/tax-filings/{id}/remit",
            axum::routing::post(remit_tax_filing),
        )
        .route(
            "/api/ledger/tax-accruals",
            axum::routing::post(create_tax_accrual),
        )
        .route(
            "/api/ledger/keg-deposit-settlements",
            axum::routing::post(create_keg_deposit_settlement),
        )
        // Graduated excise rates as registry data (brewery-fidelity Q4):
        // jurisdiction-keyed, effective-dated tier schedules the accrual
        // endpoint resolves instead of trusting a flat rule arg.
        .route(
            "/api/ledger/excise-rate-schedules",
            get(list_excise_rate_schedules).put(upsert_excise_rate_schedule),
        )
        .route("/api/ledger/tax-liability", get(tax_liability_summary))
        // Posting rules and event→fact projections as registry data
        // (backlog a40541cb): the doors `boss tenant publish` sends
        // seeds/posting_rules.toml and seeds/fact_projection_rules.toml
        // through, insert-if-absent, one `.declared` fact per landed row.
        .route("/api/ledger/posting-rules", get(list_posting_rules_handler))
        .route(
            "/api/ledger/posting-rules/batch",
            axum::routing::post(publish_posting_rules_handler),
        )
        .route(
            "/api/ledger/fact-projection-rules",
            get(list_projection_rules_handler),
        )
        .route(
            "/api/ledger/fact-projection-rules/batch",
            axum::routing::post(publish_projection_rules_handler),
        )
        .route(
            "/api/ledger/revenue-schedules",
            axum::routing::post(create_revenue_schedule),
        )
        .route(
            "/api/ledger/deferred-revenue-runoff",
            get(deferred_revenue_runoff),
        )
        .route(
            "/api/ledger/cogs-recognized",
            axum::routing::post(cogs_recognized_handler),
        )
        .route(
            "/api/ledger/inventory-transferred",
            axum::routing::post(inventory_transferred_handler),
        )
        .route(
            "/api/ledger/inventory-capitalized",
            axum::routing::post(inventory_capitalized_handler),
        )
        // General accounts-payable bills (rent, utilities, …) — routed to a
        // GL debit account by `bill_category`, decoupled from inventory POs.
        .route("/api/ledger/bills", get(list_bills).post(create_bill))
        .route(
            "/api/ledger/bills/pay-run",
            axum::routing::post(batch_pay_bills),
        )
        .route("/api/ledger/bills/{id}/pay", axum::routing::post(pay_bill))
        .layer(axum::middleware::from_fn_with_state(
            shared.clone(),
            require_ledger_read,
        ))
        .layer(axum::Extension(approvals))
        .with_state(shared)
}

// --- health ---------------------------------------------------------------

#[cfg(feature = "postgres")]
const STORAGE: &str = "postgres";
#[cfg(not(feature = "postgres"))]
const STORAGE: &str = "in-memory";

async fn health() -> Json<boss_core::startup::HealthResponse> {
    Json(boss_core::startup::health_response(
        "boss-ledger-api",
        env!("CARGO_PKG_VERSION"),
        STORAGE,
    ))
}

// --- shared helpers -------------------------------------------------------

fn default_currency() -> String {
    "USD".to_string()
}

fn ledger_err(e: crate::error::LedgerError) -> Response {
    use crate::error::LedgerError;
    let status = match &e {
        LedgerError::UnknownAccount(_)
        | LedgerError::InvalidPayload { .. }
        | LedgerError::Unbalanced { .. }
        | LedgerError::LockedPeriod { .. }
        | LedgerError::UnknownFactKind(_)
        | LedgerError::TaxKindNotRegistered { .. } => StatusCode::BAD_REQUEST,
        // A caller error naming the row (the classes door's 422 for an
        // unregistered kind), never a storage failure.
        LedgerError::InvalidChart(_) | LedgerError::InvalidTaxSeed(_) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        LedgerError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, e.to_string()).into_response()
}

fn storage_err(e: sqlx::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
}

/// A lookup a write turns on that failed. It is never the "no" it would
/// have answered (not there yet, not registered, not too large), so the
/// door stops here and names what it could not read (backlog ef745735).
fn unread(what: &str, e: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("could not read {what}: {e}"),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, header};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// Backlog fe9d212c: the read gate answered a policy outage as 503
    /// "policy engine unavailable" with no Retry-After, so a caller
    /// could not tell it apart from any other 503 or learn when to ask
    /// again. It answers through `PolicyClientError`'s one rendering
    /// now. The real adapter against a port nothing listens on; the
    /// pool is lazy and never reached, because the gate refuses first.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_read_gate_answers_a_policy_outage_as_503_with_retry_after() {
        // Held, not bound and released (review 465e723f F3).
        let dark = boss_testing::dark_port();
        let app = router(LedgerApiState {
            pool: PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap(),
            publisher: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
            policy: Arc::new(boss_policy_client::ReqwestPolicyClient::new(
                "ledger",
                dark.base.clone(),
            )),
        });
        let resp = app
            .oneshot(
                Request::get("/api/ledger/accounts")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some(
                boss_policy_client::POLICY_OUTAGE_RETRY_AFTER_SECS
                    .to_string()
                    .as_str()
            )
        );
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(String::from_utf8_lossy(&body), "policy-unreachable");
    }

    fn state_at(now: &str) -> LedgerApiState {
        let now = chrono::DateTime::parse_from_rfc3339(now)
            .unwrap()
            .with_timezone(&chrono::Utc);
        LedgerApiState {
            pool: PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap(),
            publisher: None,
            clock: Arc::new(boss_clock_client::FixedClockClient::new(
                boss_clock_client::ClockNow {
                    now,
                    simulated: false,
                    epoch_start: None,
                    epoch_end: None,
                    paused: false,
                    restart_in_progress: false,
                    warp_factor: None,
                },
            )),
            policy: Arc::new(boss_policy_client::PermissivePolicyClient),
        }
    }

    async fn get_json(app: Router, path: &str) -> (StatusCode, String) {
        let resp = app
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    /// One Stripe balance gauge for the door tests, observed and polled
    /// at `observed`, its newest reading `payload`. The payload carries
    /// what the poll stores (stripe_balance.rs): available, pending and
    /// `livemode` — a fixture without the flag is a reading the
    /// projection withholds, so it cannot stand in for a live one
    /// (gate 0884089e, backlog 445259a7).
    fn stripe_gauge(
        observed: chrono::DateTime<chrono::Utc>,
        payload: serde_json::Value,
    ) -> Arc<crate::financial_accounts::InMemoryFinancialAccounts> {
        use crate::financial_accounts::{
            GaugeState, InMemoryFinancialAccounts, LatestReading, account_source,
        };
        Arc::new(InMemoryFinancialAccounts::new(vec![GaugeState {
            sensor_id: "stripe-balance".into(),
            source: account_source("stripe-balance").unwrap(),
            every_minutes: 15,
            last_polled_at: Some(observed),
            latest: Some(LatestReading {
                observed_at: observed,
                payload,
            }),
        }]))
    }

    /// The Finance station's balance (design 02894662, backlog
    /// e955e8e9): the door serves every account the reader projects AT
    /// THE CLOCK'S NOW, so a reading 31 minutes old reads stale — and
    /// keeps its figure, because a stale balance is still the last one
    /// Stripe stated, drawn as trouble rather than erased.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_financial_accounts_door_projects_at_the_clocks_now() {
        let at = |s: &str| {
            chrono::DateTime::parse_from_rfc3339(s)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        let reader = stripe_gauge(
            at("2026-11-18T02:00:00Z"),
            serde_json::json!({
                "available": [{"currency": "usd", "amount_cents": 50_000}],
                "pending": [{"currency": "usd", "amount_cents": 0}],
                "livemode": true
            }),
        );
        let (status, body) = get_json(
            router_with(
                state_at("2026-11-18T02:10:00Z"),
                reader.clone(),
                Arc::new(crate::reopening::UnavailableApprovals),
            ),
            "/api/ledger/financial-accounts",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["data"][0]["id"], "stripe-balance", "{v}");
        assert_eq!(v["data"][0]["provider"], "stripe", "{v}");
        assert_eq!(
            v["data"][0]["balances"][0]["available_cents"], 50_000,
            "{v}"
        );
        assert_eq!(v["data"][0]["stale"], false, "{v}");
        assert_eq!(v["data"][0]["unreadable"], serde_json::Value::Null, "{v}");

        let (_, body) = get_json(
            router_with(
                state_at("2026-11-18T02:31:00Z"),
                reader,
                Arc::new(crate::reopening::UnavailableApprovals),
            ),
            "/api/ledger/financial-accounts",
        )
        .await;
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["data"][0]["stale"], true, "{v}");
        assert_eq!(
            v["data"][0]["balances"][0]["available_cents"], 50_000,
            "{v}"
        );
    }

    /// A test-mode key reads Stripe's sandbox, whose balance is not the
    /// company's money: the door serves the account with its
    /// observation time and the reason, and no amount (backlog e955e8e9,
    /// the live-mode rule in financial_accounts::project).
    #[tokio::test(flavor = "multi_thread")]
    async fn the_financial_accounts_door_serves_no_amount_from_a_test_mode_reading() {
        let observed = chrono::DateTime::parse_from_rfc3339("2026-11-18T02:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let reader = stripe_gauge(
            observed,
            serde_json::json!({
                "available": [{"currency": "usd", "amount_cents": 50_000}],
                "pending": [],
                "livemode": false
            }),
        );
        let (status, body) = get_json(
            router_with(
                state_at("2026-11-18T02:10:00Z"),
                reader,
                Arc::new(crate::reopening::UnavailableApprovals),
            ),
            "/api/ledger/financial-accounts",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["data"][0]["balances"], serde_json::json!([]), "{v}");
        assert_eq!(v["data"][0]["observed_at"], "2026-11-18T02:00:00Z", "{v}");
        assert!(
            v["data"][0]["unreadable"]
                .as_str()
                .is_some_and(|why| why.contains("test mode")),
            "{v}"
        );
    }

    /// The reopening reader a test hands the router: it refuses every
    /// packet, so an unlock that reaches it answers 403 naming the
    /// refusal, while one whose router never layered the reader in fails
    /// axum's extension extraction instead (500).
    struct RefusingApprovals;

    #[async_trait::async_trait]
    impl crate::reopening::ReopenApprovals for RefusingApprovals {
        async fn read(
            &self,
            _: uuid::Uuid,
            _: uuid::Uuid,
        ) -> Result<crate::reopening::ApprovalEvidence, crate::reopening::ApprovalError> {
            Err(crate::reopening::ApprovalError::Refused(
                "the test reader refuses every packet".into(),
            ))
        }
    }

    /// Review f56f4f9e B1: two cars each made `router` a wrapper over a
    /// function of their own, one taking the Financial accounts reader
    /// (df0ec606) and one the reopening approvals reader (ab273923), so
    /// either side of their merge dropped the other's port. ONE router
    /// serves both: the accounts read answers from the reader it was
    /// given, and an unlock on the same router reaches the approvals
    /// reader it was given (403, its refusal) rather than failing to find
    /// it (500).
    #[tokio::test(flavor = "multi_thread")]
    async fn one_router_serves_both_the_accounts_reader_and_the_reopening_reader() {
        let observed = chrono::DateTime::parse_from_rfc3339("2026-11-18T02:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let accounts = stripe_gauge(
            observed,
            serde_json::json!({
                "available": [{"currency": "usd", "amount_cents": 50_000}],
                "pending": [{"currency": "usd", "amount_cents": 0}],
                "livemode": true
            }),
        );
        let app = router_with(
            state_at("2026-11-18T02:10:00Z"),
            accounts,
            Arc::new(RefusingApprovals),
        );

        let (status, body) = get_json(app.clone(), "/api/ledger/financial-accounts").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["data"][0]["id"], "stripe-balance", "{v}");

        let user = serde_json::json!({
            "id": "emp-books", "role": "platform-admin", "access_tier": "user",
            "territory_account_ids": [], "direct_report_ids": [], "department": "finance",
        });
        let reopen = serde_json::json!({
            "approval_job": uuid::Uuid::new_v4(),
            "approval_step": uuid::Uuid::new_v4(),
            "reason": "Correct the bank reconciliation",
            "locked_at": "2026-11-01T00:00:00Z",
            "locked_checksum": "abc123",
        });
        let resp = app
            .oneshot(
                Request::post(format!(
                    "/api/ledger/periods/{}/unlock",
                    uuid::Uuid::new_v4()
                ))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-boss-user", user.to_string())
                .body(Body::from(reopen.to_string()))
                .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(
            body.contains("the test reader refuses every packet"),
            "{body}"
        );
    }

    /// A surface built with no reader refuses the read by name — never
    /// an empty list a page would draw as "no accounts".
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unwired_reader_is_a_502_naming_the_omission() {
        let (status, body) = get_json(
            router(state_at("2026-11-18T02:10:00Z")),
            "/api/ledger/financial-accounts",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert!(body.contains("router_with"), "{body}");
    }
}
