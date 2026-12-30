//! HTTP surface for boss-policy-api.
//!
//! Two groups of endpoints:
//!   - hot path: POST /check
//!   - admin: list/upsert/deactivate rules + user-overrides
//!   - POST /changes: the one write a signed `change-a-privilege` packet
//!     allows, judged on what its signer holds (`crate::signed_change`)
//!
//! `check-batch` and `my-scope` were deleted with no caller left in the
//! tree (backlog 5a914364 S2).
//!
//! Every admin WRITE authorizes its caller against `policy-rule` and
//! records that caller as `changed_by` (backlog 42c25542; see
//! [`authorize`]), and is refused 409 when it would leave a control held
//! by no real person (`crate::guard`, car 3 of design 1c4e42e1). A rule
//! write that would leave the one rule every service's policy check is
//! answered on anything but active at scope all is refused 409 on the
//! row alone (`crate::service_read`, backlog 0028804f), and every 409 or
//! 503 a write door answers is said on the log (`crate::refusals`).

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use axum::Json;
use axum::Router;
use axum::extract::{ConnectInfo, Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;

use boss_policy_client::engine::PolicyEngine;
use boss_policy_client::port::{JudgedWrite, PolicyError, PolicyRepository, RestsOn, Written};
use boss_policy_client::privilege_change::{After, Before, Change, Op, WRITER};
use boss_policy_client::types::{
    Action, PolicyRule, Resource, Scope, User, UserOverride, refuse_ambiguous_role, rule_id,
};
use boss_policy_client::{CurrentUser, Pair, controls};

use crate::authority::{self, Holdings};
use crate::check_mode::{self, Arm, CheckMode, Mode};
use crate::coverage::CoverageSources;
use crate::guard::{self, Dark, PolicyWrite, Refusal, Standing};
use crate::refusals::{Announcer, Attempt};
use crate::service_read;
use crate::signed_change::{self, Ticket};
use boss_policy_client::coverage;

pub struct PolicyApiState<R: PolicyRepository> {
    pub repo: Arc<R>,
    pub engine: Arc<PolicyEngine<R>>,
    /// The roster, passkeys and workflows the lockout guard judges every
    /// write against (`crate::guard`) — the same reads the coverage read
    /// takes, so both answer "who holds this" the same way.
    pub sources: Arc<dyn CoverageSources>,
    /// What `/check` does with F7's two open arms — `off` as shipped
    /// (backlog b8e75382, design b08725c2 row D). The service binary
    /// mounts it from its file ([`CheckMode::mount`]); a router built in
    /// a test names its mode ([`CheckMode::fixed`]).
    pub check_mode: Arc<CheckMode>,
}

pub fn router<R: PolicyRepository + 'static>(state: PolicyApiState<R>) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/policy/health", get(health))
        .route("/api/policy/check", post(check::<R>))
        .route(check_mode::REFUSALS_PATH, get(check_refusals::<R>))
        .route(
            "/api/policy/rules",
            get(list_rules::<R>).post(post_rule::<R>),
        )
        .route(
            "/api/policy/rules/{id}",
            get(get_rule::<R>)
                .put(put_rule::<R>)
                .delete(deactivate_rule::<R>),
        )
        .route(
            "/api/policy/user-overrides",
            post(upsert_user_override::<R>),
        )
        .route(
            "/api/policy/user-overrides/{user_id}",
            get(list_user_overrides::<R>).delete(deactivate_user_override::<R>),
        )
        .route("/api/policy/changes", post(apply_change::<R>))
        .with_state(shared)
}

fn err_response(e: PolicyError) -> Response {
    match e {
        PolicyError::NotFound(m) => (StatusCode::NOT_FOUND, m).into_response(),
        PolicyError::Conflict(m) => (StatusCode::CONFLICT, m).into_response(),
        PolicyError::Refused(m) => (StatusCode::FORBIDDEN, m).into_response(),
        PolicyError::Storage(m) => (StatusCode::INTERNAL_SERVER_ERROR, m).into_response(),
    }
}

#[cfg(feature = "postgres")]
const STORAGE: &str = "postgres";
#[cfg(not(feature = "postgres"))]
const STORAGE: &str = "in-memory";

async fn health() -> Json<boss_core::startup::HealthResponse> {
    Json(boss_core::startup::health_response(
        "boss-policy-api",
        env!("CARGO_PKG_VERSION"),
        STORAGE,
    ))
}

// ----- who may ask about whom ---------------------------------------------
//
// Until backlog b8e75382's rule 7 (F7) the reads about a person answered
// any caller about any user, and an override's row and the deny it
// decides both carry its `reason` — free text an operator wrote about a
// person. The override list now answers the caller about itself, and
// anyone else only to a holder of Read on `policy-rule` at scope all,
// the authority to read the table those answers come from.
//
// `/check` takes the same bound WHENEVER the request is signed by a
// session (backlog 5a914364 S1): the gateway always sets `x-boss-user` on
// a session's request, so a session asking about someone else is judged
// like the list. Every service asked it through `ReqwestPolicyClient`
// with no `x-boss-user` of its own, so a bound there would have denied
// every policy check in the estate; since 2026-09-29 the client signs
// every check as its service (`User::service`, at platform-admin, which
// the signed arm admits — `a_check_signed_as_a_service_is_answered_about_anyone`).
// The two arms still answered about anyone — UNSIGNED, and a service the
// bound refuses — are F7 of b8e75382, and they ride the policy check's
// own mode word (`crate::check_mode`, design b08725c2 row D), shipped
// `off`, mounted `report` by the report-prep car (checklist F4) and
// `enforce` by row D's car:
// `an_unsigned_check_answers_about_anyone_while_the_check_mode_is_off`
// and `a_retired_policy_read_does_not_lock_the_services_out` hold `off` to
// the answer before the mode existed, and the `the_check_mode_*` tests
// pin `report` and `enforce`.
//
// The rule table (`GET /api/policy/rules`, `/rules/{id}`) is read only by
// a holder of Read on `policy-rule` at scope all — the authority to read
// the table itself, the same bound the override list's "anyone else" arm
// takes. It was left open with `/check` on the belief that the bootstrap
// read it headerless; measured on origin/main 1fccf703 (2026-09-26), every
// in-tree reader signs: `bootstrap::publish_policy_rules` sends its
// platform-admin `x-boss-user` on the GET as on the POST, tenant publish
// and export sign as the seed identity, and the policy page reaches this
// port through the gateway, which signs every session.

/// Allow a read about `id` (holding `role`, when the read names one),
/// or the refusal to return.
async fn may_read_for<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    caller: &User,
    id: &str,
    role: Option<&str>,
) -> Result<(), Response> {
    match read_for_refusal(state, caller, id, role).await? {
        None => Ok(()),
        Some(reason) => Err(forbidden(reason)),
    }
}

/// [`may_read_for`]'s judgement as data: `None` to allow, the reason to
/// refuse, and `Err` only when the engine could not be asked — so the
/// policy check's mode can report a refusal it does not make.
async fn read_for_refusal<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    caller: &User,
    id: &str,
    role: Option<&str>,
) -> Result<Option<String>, Response> {
    // Its own authority, as itself: a body naming the caller's id with
    // another role asks what that role would get, which is a question
    // about someone else.
    if caller.id == id && role.is_none_or(|r| r == caller.role) {
        return Ok(None);
    }
    let about = format!("{} asks about {id}", caller.id);
    // The guest session's role holds Read on policy-rule by shipped
    // default; the identity never reads another's authority (rule 5).
    if boss_core::roles::ANONYMOUS_VISITOR_IDS.contains(&caller.id.as_str()) {
        return Ok(Some(format!(
            "{about}; an anonymous visitor reads only its own authority"
        )));
    }
    let read = controls::READ_POLICY_RULE;
    let decision = state.engine.ask(caller, read).await.map_err(err_response)?;
    Ok(authority::may(&caller.role, read.action(), &decision)
        .err()
        .map(|reason| format!("{about}, and only reads its own: {reason}")))
}

// ----- check ---------------------------------------------------------------

#[derive(Deserialize)]
struct CheckBody {
    user: User,
    action: Action,
    resource: Resource,
}

/// A signed SESSION caller is judged by [`may_read_for`] in every mode
/// (5a914364 S1): the gateway replaces `x-boss-user` from the session, so
/// a session asking about someone else is refused like the override
/// list. Presence of the header is the test, not the id the extractor
/// defaults to, because a signed request may carry any id.
///
/// The two other arms — no header at all, and a service identity the
/// same bound refuses — are F7 of backlog b8e75382, and what they get is
/// the policy check's MODE ([`crate::check_mode`], design b08725c2 row
/// D), read from a mounted word rather than decided here:
///
/// * `off` (an absent key): answered, as they were. A SERVICE'S SIGNATURE IS
///   ATTRIBUTION, NOT A GATE (hold F1 of review b8e7, 2026-09-29): every
///   service's every check arrives signed, so refusing one that lacks
///   Read on `policy-rule` hangs the whole estate on one mutable grant —
///   retire `platform-admin:policy-rule:read`, or narrow
///   `automation:<svc>` with a scope-none override, and every request of
///   every user, the operator's included, is refused. So a refused
///   service is answered and the gap logged, and an unsigned check is not
///   judged at all.
/// * `report`: answered, and counted as what `enforce` would refuse — a
///   refused service's lapsed grant included, which the hourly
///   lapsed-grant alarm reads off the tally.
/// * `enforce` (mounted by boss.yaml since row D's car): refused, naming
///   the mode and the file that turns it back. A service arm that HOLDS
///   its grant is answered on its asserted id — proof of that id is the
///   machine token's, row C.
///
/// Why a mode and not a deploy: a misfire here denies every signed-in
/// write, so the car that reverts it might not be able to ride. The mode
/// is one word in a mounted file, re-read in seconds.
async fn check<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    CurrentUser(caller): CurrentUser,
    Json(body): Json<CheckBody>,
) -> Response {
    let signed = headers.contains_key("x-boss-user");
    if signed && !caller.is_service() {
        if let Err(refused) =
            may_read_for(&state, &caller, &body.user.id, Some(&body.user.role)).await
        {
            return refused;
        }
    } else {
        let arm = if signed { Arm::Service } else { Arm::Unsigned };
        let peer = peer.map(|Extension(ConnectInfo(addr))| addr.ip());
        if let Some(refused) = open_arm(&state, arm, &caller, &body.user, peer).await {
            return refused;
        }
    }
    match state
        .engine
        .check(&body.user, body.action, body.resource)
        .await
    {
        Ok(d) => Json(d).into_response(),
        Err(e) => err_response(e),
    }
}

/// What the policy check mode makes of a check through one of F7's two
/// open arms: `None` to answer it, or the refusal to return. `off` is
/// exactly the behaviour before the mode existed — an unsigned check is
/// not judged, a refused service is answered with its warn.
async fn open_arm<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    arm: Arm,
    caller: &User,
    subject: &User,
    peer: Option<std::net::IpAddr>,
) -> Option<Response> {
    let mode = state.check_mode.mode();
    if mode == Mode::Off && arm == Arm::Unsigned {
        return None;
    }
    let reason = match read_for_refusal(state, caller, &subject.id, Some(&subject.role)).await {
        Ok(None) => return None,
        Ok(Some(reason)) => reason,
        // The engine could not be asked whether the caller may read.
        // Only `enforce` refuses on that; below it, the check is answered
        // as it was, and says why it could not be judged.
        Err(failed) if mode == Mode::Enforce => return Some(failed),
        Err(failed) => {
            tracing::warn!(
                arm = arm.name(),
                caller = %caller.id,
                subject = %subject.id,
                status = %failed.status(),
                mode = mode.name(),
                "{}: could not judge whether this caller may read another's authority; \
                 answered, as mode {} answers",
                check_mode::SWITCH,
                mode.name()
            );
            return None;
        }
    };
    match mode {
        Mode::Off => {
            tracing::warn!(
                caller = %caller.id,
                role = %caller.role,
                subject = %subject.id,
                "a signed service check lacks Read on policy-rule at scope all; answered as an \
                 unsigned check while the policy check mode is off (F7 of backlog b8e75382; \
                 restore the grant: platform-admin:policy-rule:read, and no scope-none override \
                 on the service id)"
            );
            None
        }
        Mode::Report => {
            state.check_mode.record(arm, caller, peer);
            tracing::warn!(
                arm = arm.name(),
                caller = %caller.id,
                role = %caller.role,
                subject = %subject.id,
                "{}: mode `enforce` would refuse this check (F7 of backlog b8e75382): {reason}; \
                 answered, because the mode is `report`",
                check_mode::SWITCH
            );
            None
        }
        Mode::Enforce => {
            state.check_mode.record(arm, caller, peer);
            let file = state.check_mode.file();
            tracing::warn!(
                arm = arm.name(),
                caller = %caller.id,
                role = %caller.role,
                subject = %subject.id,
                "{}: refused by mode `enforce` (F7 of backlog b8e75382): {reason}",
                check_mode::SWITCH
            );
            Some(forbidden(format!(
                "{reason}; refused by the {} mode `enforce` ({} check, F7 of backlog b8e75382) \
                 — the way back is the word `report` in {file}",
                check_mode::SWITCH,
                arm.name(),
            )))
        }
    }
}

/// The policy check mode's tally: in `report`, what `enforce` would have
/// refused; in `enforce`, what it did. It names callers and addresses,
/// so it is read as the rule table is.
async fn check_refusals<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    CurrentUser(caller): CurrentUser,
) -> Response {
    if let Err(refused) = may_read_rules(&state, &caller).await {
        return refused;
    }
    Json(state.check_mode.refusals()).into_response()
}

// ----- rules admin ---------------------------------------------------------

/// Allow a read of the rule table, or the refusal to return. No header is
/// the locked-down `guest`, which holds nothing on `policy-rule`.
///
/// The anonymous visitor's ids are refused BEFORE the engine is asked,
/// as [`may_read_for`] refuses them (backlog 5763e52e). On an instance
/// that opts in to the audit read (`BOSS_GUEST_ACCESS=audit`) the guest
/// session carries `audit-readonly`, which holds Read on `policy-rule` at
/// scope all by shipped default — so a stranger read the whole authority
/// map, the one table that says which door opens for whom. The refusal
/// is by the identity and not the role: the seeded auditor login and a
/// recorded probe's reader (`boss-sor-read`) share `audit-readonly` and
/// still read the table.
async fn may_read_rules<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    caller: &User,
) -> Result<(), Response> {
    may_read_rule_table(&state.engine, caller).await
}

/// [`may_read_rules`] over the engine alone — the one judgement of who
/// reads the authority map, shared with the coverage read, whose holder
/// lists are that same map by person (review of design 1c4e42e1 car 1,
/// M1).
pub(crate) async fn may_read_rule_table<R: PolicyRepository + 'static>(
    engine: &PolicyEngine<R>,
    caller: &User,
) -> Result<(), Response> {
    if boss_core::roles::ANONYMOUS_VISITOR_IDS.contains(&caller.id.as_str()) {
        return Err(forbidden(format!(
            "{} may not read the policy rules: an anonymous visitor reads only its own authority",
            caller.id
        )));
    }
    let read = controls::READ_POLICY_RULE;
    let decision = engine.ask(caller, read).await.map_err(err_response)?;
    authority::may(&caller.role, read.action(), &decision).map_err(|reason| {
        forbidden(format!(
            "{} may not read the policy rules: {reason}",
            caller.id
        ))
    })
}

async fn list_rules<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    CurrentUser(caller): CurrentUser,
) -> Response {
    if let Err(refused) = may_read_rules(&state, &caller).await {
        return refused;
    }
    match state.repo.list_rules().await {
        Ok(rules) => Json(rules).into_response(),
        Err(e) => err_response(e),
    }
}

async fn get_rule<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    CurrentUser(caller): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(refused) = may_read_rules(&state, &caller).await {
        return refused;
    }
    match state.repo.rule_for(&id).await {
        Ok(Some(r)) => Json(r).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, format!("rule {id} not found")).into_response(),
        Err(e) => err_response(e),
    }
}

// ----- who may write the policy table ---------------------------------------
//
// Until backlog 42c25542 (2026-09-25) these four writes authorized nobody:
// each took the rule from the body and wrote it, and took `changed_by` from
// the body too. The gateway proxies `/api/policy/*` for any valid session —
// a guest session is one — so on a guest-enabled deployment an anonymous
// visitor could grant itself any authority at every policy-gated upstream,
// and sign the audit row with someone else's name.
//
// The caller is the gateway-set `x-boss-user` (the edge strips any client
// copy, role_headers.rs), read through the same `CurrentUser` extractor
// every other core service reads; no header is the locked-down `guest`.
// It is checked against `policy-rule` on THIS service's own engine — the
// policy service asking itself, so there is no network hop to fail open.
// A body may still carry `changed_by` (the SPA and older seeders send
// one); it is ignored, because an attribution the caller writes is a
// claim, and the audit row records who the request authenticated as.
//
// Authorizing the caller did not bound what it could write (backlog
// b8e75382): what an authorized writer may grant is `crate::authority`,
// judged by the adapter on the row the write changes, inside the write's
// transaction.

fn forbidden(reason: String) -> Response {
    (StatusCode::FORBIDDEN, reason).into_response()
}

/// Allow a deactivation of a rule, or the refusal to return. A missing
/// rule already denies, so retiring one only ever narrows: it is judged
/// as the Delete it is, whoever the caller.
async fn authorize<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: &User,
    control: Pair,
) -> Result<(), Response> {
    authority::refuse_anonymous_caller(&user.id, &user.role).map_err(forbidden)?;
    let decision = state
        .engine
        .ask(user, control)
        .await
        .map_err(err_response)?;
    authority::may(&user.role, control.action(), &decision).map_err(forbidden)
}

/// What the caller holds on `policy-rule` and on the action and resource
/// a write concerns. Read here, before the adapter opens the write's
/// transaction, because the judge inside it is synchronous — and a
/// caller's authority is about the caller, not about the row it writes.
async fn holdings<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: &User,
    action: Action,
    resource: &Resource,
) -> Result<Holdings, Response> {
    authority::refuse_anonymous_caller(&user.id, &user.role).map_err(forbidden)?;
    let mut policy_rule = Vec::with_capacity(authority::POLICY_WRITES.len());
    for control in authority::POLICY_WRITES {
        let decision = state
            .engine
            .ask(user, control)
            .await
            .map_err(err_response)?;
        policy_rule.push((control.action(), decision));
    }
    // With when it stops holding, because a grant made from it may last
    // no longer (H3 of the hold review of car a8becd52).
    let (decision, until) = state
        .engine
        .check_until(user, action, resource.clone())
        .await
        .map_err(err_response)?;
    Ok(Holdings {
        id: user.id.clone(),
        role: user.role.clone(),
        policy_rule,
        action,
        resource: resource.clone(),
        decision,
        until,
    })
}

#[derive(Deserialize)]
struct UpsertRuleBody {
    rule: PolicyRule,
}

/// A door's answer, said first when it is a refusal (`crate::refusals`,
/// review 1a73d5ce F2). Every write door answers through this at its own
/// exit, so a refusal added inside one is loud without remembering to
/// be. The answer itself is returned as it was: same status, same
/// headers, same text.
///
/// The announcer is the one the service layers over its router
/// ([`crate::refusals::recorded`], which the binary's own pin holds it
/// to). A router with none — one built in a test that reads no event —
/// still says every refusal on the log line.
async fn loud(
    refusals: Option<Extension<Arc<Announcer>>>,
    attempt: Attempt,
    answered: Response,
) -> Response {
    let status = answered.status();
    if !Announcer::announces(status) {
        return answered;
    }
    let refusals = refusals.map_or_else(Announcer::log_only, |Extension(mounted)| mounted);
    let (parts, body) = answered.into_parts();
    // A refusal's body is the door's own text, held in memory.
    let text = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    refusals
        .announce(&attempt, status, &String::from_utf8_lossy(&text))
        .await;
    Response::from_parts(parts, axum::body::Body::from(text))
}

async fn post_rule<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<UpsertRuleBody>,
) -> Response {
    let attempt = Attempt::on_rule("POST /api/policy/rules", &user, &body.rule.id);
    let answered = write_rule(&state, &user, body.rule, None).await;
    loud(refusals, attempt, answered).await
}

/// A PUT writes the one rule its path names (backlog b8e75382, F2).
async fn put_rule<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    Json(body): Json<UpsertRuleBody>,
) -> Response {
    if id != body.rule.id {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "the path names rule {id} and the body names rule {}; a PUT writes the one rule \
                 its path names",
                body.rule.id
            ),
        )
            .into_response();
    }
    let attempt = Attempt::on_rule("PUT /api/policy/rules/{id}", &user, &id);
    let answered = write_rule(&state, &user, body.rule, None).await;
    loud(refusals, attempt, answered).await
}

/// Refuse a rule write that would leave the service read as `left` —
/// anything but active at scope all (`crate::service_read`, backlog
/// 0028804f). The caller's authority is judged FIRST, on the row as it
/// stands and by the judge the write itself would meet, so a caller who
/// may not make this write is told 403 as before and never learns of
/// this refusal. Either way nothing is written: this returns before the
/// write's transaction is ever opened.
async fn keep_the_service_read<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    held: &Holdings,
    left: &PolicyRule,
) -> Response {
    let existing = match state.repo.rule_for(&left.id).await {
        Ok(row) => row,
        Err(e) => return err_response(e),
    };
    if let Err(refused) = authority::judge_rule(held, existing.as_ref(), left) {
        return forbidden(refused);
    }
    (StatusCode::CONFLICT, service_read::refusal(left)).into_response()
}

async fn write_rule<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: &User,
    rule: PolicyRule,
    packet: Option<&ForPacket<'_>>,
) -> Response {
    // The engine finds a rule ONLY by `role:resource:action`, and the
    // adapter's conflict key is the id, so an id the body chooses is a
    // grant displayed as one thing and enforced as another (F2) — and so
    // is a role that carries the separator, whose honestly derived id is
    // also another grant's (S1).
    if let Err(reason) = refuse_ambiguous_role(&rule.role) {
        return (StatusCode::UNPROCESSABLE_ENTITY, reason).into_response();
    }
    let derived = rule_id(&rule.role, &rule.resource, rule.action);
    if rule.id != derived {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "rule id {} is not {derived}, the role:resource:action it carries; the engine \
                 enforces a rule by its id, so the id is derived, never chosen",
                rule.id
            ),
        )
            .into_response();
    }
    let held = match holdings(state, user, rule.action, &rule.resource).await {
        Ok(held) => held,
        Err(refused) => return refused,
    };
    // The one rule every service's policy check is answered on stays
    // active at scope all (backlog 0028804f; review 1a73d5ce F1). The
    // body IS the row an upsert leaves — a rule has no optional field —
    // so it is judged here, on the row alone: before the lockout guard's
    // reads (a dark people or jobs API changes nothing), in every mode,
    // and for break-glass too: the one rule write it may make restores a
    // shipped rule exactly, which is never a narrowing of this one.
    if service_read::narrowed_by(&rule) {
        return keep_the_service_read(state, &held, &rule).await;
    }
    // Break-glass restores a rule core ships, exactly — the one rule
    // write `judge_rule` lets it make — and is the recovery of last
    // resort, so it is judged without the guard's reads (decision 4).
    //
    // The service read written exactly as it must stand is judged
    // without them too (backlog 0028804f). It is the repair of the one
    // lockout in which the guard's sources are dark BY CONSTRUCTION:
    // with that rule narrowed, `enforce` refuses the people and jobs
    // APIs' own policy checks, so the roster, the passkeys and the
    // workflows cannot be read and every guarded write — this repair
    // first — answered 503. It can take no one's hold: it only widens
    // one role's Read on `policy-rule` to the scope the door already
    // demands. The caller's authority is still judged, in the write.
    let restores_the_service_read = rule == service_read::rule();
    let standing = if held.role == boss_core::roles::BREAK_GLASS_ROLE || restores_the_service_read {
        None
    } else {
        match guard_standing(state, &held).await {
            Ok(s) => Some(s),
            Err(refused) => return refused,
        }
    };
    let taken = OnceLock::new();
    let judge = |existing: Option<&PolicyRule>| {
        still_rule(packet, existing)?;
        authority::judge_rule(&held, existing, &rule)?;
        standing.as_ref().map_or(Ok(()), |s| {
            guarded(
                &taken,
                s.judge_write(PolicyWrite::Rule {
                    existing,
                    written: &rule,
                }),
            )
        })
    };
    let written = write(state, &user.id, packet, JudgedWrite::Rule(&rule, &judge)).await;
    answer(
        written,
        &taken,
        (StatusCode::OK, Json(rule)).into_response(),
    )
}

async fn deactivate_rule<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    let attempt = Attempt::on_rule("DELETE /api/policy/rules/{id}", &user, &id);
    let answered = retire_rule(&state, user, id, None).await;
    loud(refusals, attempt, answered).await
}

async fn retire_rule<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: User,
    id: String,
    packet: Option<&ForPacket<'_>>,
) -> Response {
    if let Err(refused) = authorize(state, &user, controls::DELETE_POLICY_RULE).await {
        return refused;
    }
    // A retirement leaves the row under this id inactive, whatever else
    // it holds — and the one rule every service's policy check is
    // answered on stays active (backlog 0028804f; review 1a73d5ce F1).
    // Judged on the row the retirement would leave, after the caller's
    // authority and before the lockout guard's reads, in every mode. A
    // missing row falls through to the 404 it always was.
    match state.repo.rule_for(&id).await {
        Ok(Some(row)) => {
            let retired = PolicyRule {
                active: false,
                ..row
            };
            if service_read::narrowed_by(&retired) {
                return (StatusCode::CONFLICT, service_read::refusal(&retired)).into_response();
            }
        }
        Ok(None) => {}
        Err(e) => return err_response(e),
    }
    // The retirement is a judged write now (car 3 of design 1c4e42e1):
    // retiring the one grant a control rests on is the lockout the
    // triage of backlog 47aed706 found no judge looking at.
    let standing = match read_standing(state).await {
        Ok(s) => s,
        Err(refused) => return refused,
    };
    let taken = OnceLock::new();
    let judge = |existing: Option<&PolicyRule>| {
        still_rule(packet, existing)?;
        let Some(row) = existing else {
            return Ok(());
        };
        let retired = PolicyRule {
            active: false,
            ..row.clone()
        };
        guarded(
            &taken,
            standing.judge_write(PolicyWrite::Rule {
                existing,
                written: &retired,
            }),
        )
    };
    let retired = JudgedWrite::RetireRule(&id, &judge);
    let written = write(state, &user.id, packet, retired).await;
    answer(written, &taken, StatusCode::NO_CONTENT.into_response())
}

// ----- the lockout guard (car 3 of design 1c4e42e1) --------------------------

/// What the guard judges a write against, read before the write's
/// transaction — for a caller that holds some policy write at all, so a
/// caller the judge will refuse anyway sends no read to another service.
async fn guard_standing<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    held: &Holdings,
) -> Result<Standing, Response> {
    held.may_write_policy().map_err(forbidden)?;
    read_standing(state).await
}

/// A source the guard cannot read leaves the write unjudgeable: refused
/// 503, naming it, and nothing written — never passed on a guess.
async fn read_standing<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
) -> Result<Standing, Response> {
    Standing::read(state.repo.as_ref(), state.sources.as_ref())
        .await
        .map_err(|Dark(why)| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "the lockout guard cannot judge this write, so nothing was written: {why} \
                     (design 1c4e42e1 — a write that might take a control's last real holder \
                     away is not made on a guess)"
                ),
            )
                .into_response()
        })
}

/// The guard's verdict as a judge's: the refusal names each control (or
/// what could not be read), and is kept so the door answers 409 or 503
/// rather than 403.
fn guarded(kept: &OnceLock<Refusal>, verdict: Result<(), Refusal>) -> Result<(), String> {
    verdict.map_err(|refusal| {
        let why = match &refusal {
            Refusal::Taken(held) => coverage::refusal(held),
            Refusal::Blind(why) => {
                format!("the lockout guard cannot judge this write, so nothing was written: {why}")
            }
        };
        // Set once: the adapter asks a write's judge once.
        let _ = kept.set(refusal);
        why
    })
}

/// A judged write's answer: a control taken is a 409 — the write
/// conflicts with the table's coverage, and adding a holder first
/// resolves it — a blind guard a 503, every other refusal what it was.
fn answer(written: Result<(), PolicyError>, kept: &OnceLock<Refusal>, ok: Response) -> Response {
    match (written, kept.get()) {
        (Ok(()), _) => ok,
        (Err(PolicyError::Refused(why)), Some(Refusal::Taken(_))) => {
            (StatusCode::CONFLICT, why).into_response()
        }
        (Err(PolicyError::Refused(why)), Some(Refusal::Blind(_))) => {
            (StatusCode::SERVICE_UNAVAILABLE, why).into_response()
        }
        (Err(e), _) => err_response(e),
    }
}

// ----- user-overrides admin -----------------------------------------------

async fn list_user_overrides<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    CurrentUser(caller): CurrentUser,
    Path(user_id): Path<String>,
) -> Response {
    if let Err(refused) = may_read_for(&state, &caller, &user_id, None).await {
        return refused;
    }
    match state.repo.list_user_overrides(&user_id).await {
        Ok(ovs) => Json(ovs).into_response(),
        Err(e) => err_response(e),
    }
}

#[derive(Deserialize)]
struct UpsertOverrideBody {
    #[serde(rename = "override")]
    ov: UserOverride,
}

async fn upsert_user_override<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<UpsertOverrideBody>,
) -> Response {
    let about = format!(
        "{} ({} {} {})",
        body.ov.id,
        body.ov.user_id,
        body.ov.action.as_str(),
        body.ov.resource.as_str()
    );
    let attempt = Attempt::on_override("POST /api/policy/user-overrides", &user, &about);
    let answered = write_override(&state, user, body.ov, None).await;
    loud(refusals, attempt, answered).await
}

async fn write_override<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: User,
    ov: UserOverride,
    packet: Option<&ForPacket<'_>>,
) -> Response {
    let held = match holdings(state, &user, ov.action, &ov.resource).await {
        Ok(held) => held,
        Err(refused) => return refused,
    };
    if let Err(refused) = held.may_write_policy() {
        return forbidden(refused);
    }
    // The guard reads as its own identity; an override there — a deny on
    // `read workflow` made every guarded write unjudgeable, its own
    // repair included (review 782257de, B1) — is refused, whatever its
    // scope: that identity's reads come from its role, never an override.
    if guard::is_the_guards_reader(&ov) {
        return (
            StatusCode::CONFLICT,
            format!(
                "no override is written on {}: it is the identity the lockout guard and the \
                 coverage read read the roster, the passkeys and the workflows as, and an \
                 override there can blind the guard to every policy write (design 1c4e42e1); \
                 its reads come from its role",
                ov.user_id
            ),
        )
            .into_response();
    }
    // A service's Read on `policy-rule` is what its every policy check is
    // answered on (review 4bbb0f93, F1): narrowed, the policy check mode
    // `enforce` refuses that service's checks and every door it serves
    // answers 503 for everyone. The lockout guard below does not see it —
    // no real person loses a control — so the door refuses it here.
    if guard::narrows_a_services_policy_read(&ov) {
        return (
            StatusCode::CONFLICT,
            format!(
                "no override narrows Read on policy-rule for {}: it is a service identity, and \
                 the policy check answers that service's every check on this read — narrowed, \
                 the policy check mode `enforce` refuses them all and every door of the service \
                 answers 503 for everyone (review 4bbb0f93, F1; design b08725c2 row D). Its \
                 reads come from its role; to stop a service, stop the service",
                ov.user_id
            ),
        )
            .into_response();
    }
    let standing = match read_standing(state).await {
        Ok(s) => s,
        Err(refused) => return refused,
    };
    let taken = OnceLock::new();
    let judge = |existing: Option<&UserOverride>| {
        let now = boss_policy_client::engine::expiry_now();
        still_override(packet, existing, now)?;
        still_lasts(packet, &ov, now)?;
        authority::judge_override(&held, existing, Some(&ov), now)?;
        guarded(
            &taken,
            standing.judge_write(PolicyWrite::Override {
                existing,
                written: Some(&ov),
                now,
            }),
        )
    };
    let asked = JudgedWrite::Override(&ov, &judge);
    let written = write(state, &user.id, packet, asked).await;
    answer(
        written,
        &taken,
        (StatusCode::CREATED, Json(ov.clone())).into_response(),
    )
}

async fn deactivate_user_override<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    let attempt = Attempt::on_override("DELETE /api/policy/user-overrides/{id}", &user, &id);
    let answered = retire_override(&state, user, id, None).await;
    loud(refusals, attempt, answered).await
}

async fn retire_override<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    user: User,
    id: String,
    packet: Option<&ForPacket<'_>>,
) -> Response {
    if let Err(refused) = authority::refuse_anonymous_caller(&user.id, &user.role) {
        return forbidden(refused);
    }
    // What the override is ABOUT, so the right authority is read; its
    // user, resource and action never change once written. Whether
    // retiring it widens anyone's access is judged on the row itself,
    // inside the transaction.
    let about = match state.repo.user_override(&id).await {
        Ok(Some(ov)) => ov,
        Ok(None) => return err_response(PolicyError::NotFound(id)),
        Err(e) => return err_response(e),
    };
    let held = match holdings(state, &user, about.action, &about.resource).await {
        Ok(held) => held,
        Err(refused) => return refused,
    };
    // Retiring a deny takes no one's hold, so it reads nothing (review
    // 782257de, B1): the lockout it lifts may be the very thing that
    // darkened a source, and break-glass's one override power must owe
    // nothing to the people or jobs API. Any other retirement — break-
    // glass's included — is guarded like anyone's (decision 4). Which one
    // this is, is decided again inside the judge on the row as locked:
    // a concurrent rewrite can turn a deny into a grant.
    let standing = if about.scope == Scope::None {
        None
    } else {
        match guard_standing(state, &held).await {
            Ok(s) => Some(s),
            Err(refused) => return refused,
        }
    };
    let taken = OnceLock::new();
    let judge = |existing: Option<&UserOverride>| {
        let now = boss_policy_client::engine::expiry_now();
        still_override(packet, existing, now)?;
        authority::judge_override(&held, existing, None, now)?;
        if guard::retires_a_deny(existing, None) {
            return Ok(());
        }
        let verdict = match &standing {
            Some(s) => s.judge_write(PolicyWrite::Override {
                existing,
                written: None,
                now,
            }),
            None => Err(Refusal::Blind(format!(
                "override {id} was a deny when this retirement was read and is not one now; \
                 send it again so the guard reads what it now grants"
            ))),
        };
        guarded(&taken, verdict)
    };
    let retired = JudgedWrite::RetireOverride(&id, &judge);
    let written = write(state, &user.id, packet, retired).await;
    answer(written, &taken, StatusCode::NO_CONTENT.into_response())
}

// ----- the write a signed packet allows (design 71f1113a, 844aa03d) ----------

/// The packet a write is made for, and what the write found.
struct ForPacket<'a> {
    packet: &'a str,
    signed: &'a Before,
    /// The other rows the signed words rest on.
    rests_on: Vec<RestsOn>,
    /// Set when the live row was not the one that was signed, or the
    /// signed override has ended.
    stopped: OnceLock<String>,
    written: OnceLock<Written>,
}

impl ForPacket<'_> {
    fn moved(&self, live: &str) -> String {
        self.stopped(format!(
            "the row packet {} was signed over has changed: it is now {live}; nothing was \
             written, and a change to the row as it stands needs a packet of its own",
            self.packet
        ))
    }

    /// Why the change can no longer be made: the door's 409.
    fn stopped(&self, why: String) -> String {
        let _ = self.stopped.set(why.clone());
        why
    }
}

/// An approval, or the wait for the row, can outlast the grant it allows.
/// Asked like [`still_override`] by the write's own judge, at the instant
/// that judge read once it held the row: a write can queue behind another
/// after any earlier look (review f66108f8, F2).
fn still_lasts(
    packet: Option<&ForPacket<'_>>,
    ov: &UserOverride,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    match packet {
        Some(p) if !ov.is_active_at(now) => Err(p.stopped(format!(
            "the override for {} would have ended before it was written, so nothing was \
             written; it needs a packet of its own",
            ov.user_id
        ))),
        _ => Ok(()),
    }
}

fn row<T: serde::Serialize>(row: Option<&T>) -> String {
    row.map_or_else(
        || "no row".to_string(),
        |r| serde_json::json!(r).to_string(),
    )
}

/// The signer read one row; the write is made over that row or not at
/// all. Asked by the write's own judge, so the row is locked.
fn still_rule(packet: Option<&ForPacket<'_>>, live: Option<&PolicyRule>) -> Result<(), String> {
    match packet {
        Some(p) if !matches!(p.signed, Before::Rule { rule, .. } if rule.as_ref() == live) => {
            Err(p.moved(&row(live)))
        }
        _ => Ok(()),
    }
}

/// [`still_rule`] for an override. The signer was shown a live one or
/// none, so an expired row counts as none.
fn still_override(
    packet: Option<&ForPacket<'_>>,
    live: Option<&UserOverride>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    let live = live.filter(|o| o.is_active_at(now));
    match packet {
        Some(p) if !matches!(p.signed, Before::Override { row, .. } if row.as_ref() == live) => {
            Err(p.moved(&row(live)))
        }
        _ => Ok(()),
    }
}

/// The one place a judged write reaches the store, for a packet or not.
async fn write<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    by: &str,
    packet: Option<&ForPacket<'_>>,
    write: JudgedWrite<'_>,
) -> Result<(), PolicyError> {
    if let Some(p) = packet {
        let written = state
            .repo
            .write_for_packet(p.packet, by, &p.rests_on, write)
            .await?;
        let _ = p.written.set(written);
        return Ok(());
    }
    match write {
        JudgedWrite::Rule(rule, judge) => state.repo.upsert_rule_judged(rule, by, judge).await,
        JudgedWrite::RetireRule(id, judge) => {
            state.repo.deactivate_rule_judged(id, by, judge).await
        }
        JudgedWrite::Override(ov, judge) => {
            state.repo.upsert_user_override_judged(ov, by, judge).await
        }
        JudgedWrite::RetireOverride(id, judge) => {
            state
                .repo
                .deactivate_user_override_judged(id, by, judge)
                .await
        }
    }
}

/// `POST /api/policy/changes`: make the one change a signed packet
/// allows. Answers 200 with the audit row the write left, now or the
/// first time; any other answer wrote nothing.
async fn apply_change<R: PolicyRepository + 'static>(
    State(state): State<Arc<PolicyApiState<R>>>,
    refusals: Option<Extension<Arc<Announcer>>>,
    CurrentUser(user): CurrentUser,
    Json(ticket): Json<Ticket>,
) -> Response {
    if user.id != WRITER {
        return forbidden(format!(
            "only {WRITER} asks for a signed change to be written; the change is allowed by its \
             packet, and this caller is {}",
            user.id
        ));
    }
    let attempt = Attempt::on_packet(
        "POST /api/policy/changes",
        &user,
        &ticket.packet_id.to_string(),
    );
    let answered = match signed(&state, &ticket).await {
        Ok(written) => Json(written).into_response(),
        Err(refused) => refused,
    };
    loud(refusals, attempt, answered).await
}

async fn signed<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    ticket: &Ticket,
) -> Result<Written, Response> {
    let packet = ticket.packet_id.to_string();
    // First, so a write whose answer was lost is answered whatever has
    // happened to the packet, the signer or the row since.
    if let Some(done) = state
        .repo
        .written_for_packet(&packet)
        .await
        .map_err(err_response)?
    {
        return Ok(done);
    }
    let dark = |why: String| (StatusCode::SERVICE_UNAVAILABLE, why).into_response();
    let job = state
        .sources
        .packet(ticket.packet_id)
        .await
        .map_err(|e| {
            dark(format!(
                "the packet cannot be read, so nothing was written: {e}"
            ))
        })?
        .ok_or_else(|| {
            (StatusCode::CONFLICT, format!("there is no packet {packet}")).into_response()
        })?;
    let change = signed_change::approved(&job, ticket).map_err(IntoResponse::into_response)?;
    let signer = signer(state, &ticket.approver).await?;
    let made = ForPacket {
        packet: &packet,
        signed: &change.before,
        rests_on: rests_on(state, &change).await?,
        stopped: OnceLock::new(),
        written: OnceLock::new(),
    };
    let answered = match (change.op, &change.after, &change.before) {
        (Op::RuleRetire, After::Rule { rule }, _) => {
            retire_rule(state, signer, rule.id.clone(), Some(&made)).await
        }
        (_, After::Rule { rule }, _) => write_rule(state, &signer, rule.clone(), Some(&made)).await,
        (_, After::Override { row: Some(ov) }, _) => {
            write_override(state, signer, ov.clone(), Some(&made)).await
        }
        (_, After::Override { row: None }, Before::Override { row: Some(ov), .. }) => {
            retire_override(state, signer, ov.id.clone(), Some(&made)).await
        }
        _ => {
            return Err((
                StatusCode::CONFLICT,
                "the packet names no row to change".to_string(),
            )
                .into_response());
        }
    };
    if let Some(written) = made.written.into_inner() {
        return Ok(written);
    }
    // Two asks for one packet can pass the first read together. The one
    // that lost was refused over the row the other wrote, and that is not
    // a refusal of the change.
    if let Some(done) = state
        .repo
        .written_for_packet(&packet)
        .await
        .map_err(err_response)?
    {
        return Ok(done);
    }
    Err(match made.stopped.into_inner() {
        Some(why) => (StatusCode::CONFLICT, why).into_response(),
        None => answered,
    })
}

/// The person who signed, as the roster has them now. Whoever left, or
/// was never on it, allows nothing.
async fn signer<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    id: &str,
) -> Result<User, Response> {
    let roster = state.sources.roster().await.map_err(|e| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the roster cannot be read, so nothing was written: {e}"),
        )
            .into_response()
    })?;
    roster
        .into_iter()
        .find(|p| p.id == id && p.active)
        .and_then(|p| p.role)
        .map(|role| User {
            id: id.to_string(),
            role,
            access_tier: boss_policy_client::types::AccessTier::User,
            territory_account_ids: vec![],
            direct_report_ids: vec![],
            department: None,
        })
        .ok_or_else(|| {
            forbidden(format!(
                "{id} signed this change and is not an active employee with a role, so it \
                 allows nothing"
            ))
        })
}

/// The signed words also rest on facts the write does not touch. The rows
/// of this store, what the role answers without the person's override and
/// what stands on `job`, are named here and read by the store inside the
/// write's transaction ([`RestsOn`]). Which role the person has is in
/// another store, so no transaction here can hold it: it is read now, and
/// a change of role that commits between this and the write is not seen.
async fn rests_on<R: PolicyRepository + 'static>(
    state: &PolicyApiState<R>,
    change: &Change,
) -> Result<Vec<RestsOn>, Response> {
    let (resource, action, role, person, beside, every_kind) = match (&change.before, &change.after)
    {
        (Before::Rule { every_kind, .. }, After::Rule { rule }) => (
            &rule.resource,
            rule.action,
            Some(rule.role.as_str()),
            None,
            None,
            every_kind,
        ),
        (
            Before::Override {
                row,
                role,
                role_rule,
                every_kind,
            },
            After::Override { row: after },
        ) => {
            let Some(about) = row.as_ref().or(after.as_ref()) else {
                return Ok(vec![]);
            };
            let has = state.sources.role_of(&about.user_id).await.map_err(|e| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!(
                        "the role of {} cannot be read, so nothing was written: {e}",
                        about.user_id
                    ),
                )
                    .into_response()
            })?;
            if &has != role {
                return Err((
                    StatusCode::CONFLICT,
                    format!(
                        "the role of {} has changed since this change was signed, so its words \
                         no longer say what is allowed; nothing was written, and it needs a \
                         packet of its own",
                        about.user_id
                    ),
                )
                    .into_response());
            }
            (
                &about.resource,
                about.action,
                role.as_deref(),
                Some(about.user_id.as_str()),
                Some(role_rule),
                every_kind,
            )
        }
        _ => return Ok(vec![]),
    };
    let job = Resource::job();
    let rules = [
        beside.map(|signed| (resource, signed)),
        every_kind.as_ref().map(|e| (&job, &e.role_rule)),
    ];
    let mut facts: Vec<RestsOn> = rules
        .into_iter()
        .flatten()
        .filter_map(|(on, signed)| {
            Some(RestsOn::Rule {
                id: rule_id(role?, on, action),
                row: signed.clone(),
            })
        })
        .collect();
    if let (Some(person), Some(e)) = (person, every_kind) {
        facts.push(RestsOn::EveryKind {
            user_id: person.to_string(),
            action,
            row: e.row.clone(),
        });
    }
    Ok(facts)
}

#[cfg(test)]
mod tests {
    //! The policy table's write doors, driven through the router with the
    //! identity header the gateway sets (backlog 42c25542). Every caller
    //! is a real `x-boss-user` shape — or none at all, which is what a
    //! request that reached this port with no session carries.

    use super::*;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use boss_policy_client::InMemoryPolicy;
    use boss_policy_client::defaults::default_rules;
    use boss_policy_client::port::{Judge, ReconcileStats};
    use boss_policy_client::types::Scope;
    use tower::ServiceExt;

    /// The in-memory adapter plus a record of every write the port
    /// COMMITTED and the `changed_by` it carried — "nothing changed" is
    /// asserted on this, not inferred from a status code. Noted after
    /// the adapter answers, because since backlog b8e75382 a write can
    /// reach the port and be refused there, by its judge.
    #[derive(Default)]
    struct Recording {
        inner: InMemoryPolicy,
        writes: Mutex<Vec<(String, String)>>,
        /// Set to make the next ask for a packet the one that lost a race:
        /// it reads no write by the packet, and then meets the row the
        /// winner left.
        lost_race: Mutex<bool>,
        /// How long the next write for a packet waits before it is made, as
        /// one that queues behind another writer does.
        queued: Mutex<std::time::Duration>,
    }

    impl Recording {
        fn note(&self, op: &str, by: &str) {
            self.writes
                .lock()
                .expect("poisoned lock")
                .push((op.to_string(), by.to_string()));
        }
        fn writes(&self) -> Vec<(String, String)> {
            self.writes.lock().expect("poisoned lock").clone()
        }
    }

    #[async_trait]
    impl PolicyRepository for Recording {
        async fn list_rules(&self) -> Result<Vec<PolicyRule>, PolicyError> {
            self.inner.list_rules().await
        }
        async fn rule_for(&self, id: &str) -> Result<Option<PolicyRule>, PolicyError> {
            self.inner.rule_for(id).await
        }
        async fn upsert_rule_judged(
            &self,
            rule: &PolicyRule,
            by: &str,
            judge: Judge<'_, PolicyRule>,
        ) -> Result<(), PolicyError> {
            self.inner.upsert_rule_judged(rule, by, judge).await?;
            self.note("rule.upsert", by);
            Ok(())
        }
        async fn deactivate_rule_judged(
            &self,
            id: &str,
            by: &str,
            judge: Judge<'_, PolicyRule>,
        ) -> Result<(), PolicyError> {
            self.inner.deactivate_rule_judged(id, by, judge).await?;
            self.note("rule.deactivate", by);
            Ok(())
        }
        async fn list_user_overrides(
            &self,
            user_id: &str,
        ) -> Result<Vec<UserOverride>, PolicyError> {
            self.inner.list_user_overrides(user_id).await
        }
        async fn user_override(&self, id: &str) -> Result<Option<UserOverride>, PolicyError> {
            self.inner.user_override(id).await
        }
        async fn upsert_user_override_judged(
            &self,
            ov: &UserOverride,
            by: &str,
            judge: Judge<'_, UserOverride>,
        ) -> Result<(), PolicyError> {
            self.inner
                .upsert_user_override_judged(ov, by, judge)
                .await?;
            self.note("override.upsert", by);
            Ok(())
        }
        async fn deactivate_user_override_judged(
            &self,
            id: &str,
            by: &str,
            judge: Judge<'_, UserOverride>,
        ) -> Result<(), PolicyError> {
            self.inner
                .deactivate_user_override_judged(id, by, judge)
                .await?;
            self.note("override.deactivate", by);
            Ok(())
        }
        async fn write_for_packet(
            &self,
            packet: &str,
            by: &str,
            rests_on: &[RestsOn],
            write: JudgedWrite<'_>,
        ) -> Result<Written, PolicyError> {
            let queued = std::mem::take(&mut *self.queued.lock().expect("poisoned lock"));
            tokio::time::sleep(queued).await;
            let lost = std::mem::take(&mut *self.lost_race.lock().expect("poisoned lock"));
            if let (true, JudgedWrite::Rule(rule, judge)) = (lost, &write) {
                self.inner.upsert_rule_judged(rule, by, *judge).await?;
            }
            let written = self
                .inner
                .write_for_packet(packet, by, rests_on, write)
                .await?;
            self.note("packet", by);
            Ok(written)
        }
        async fn written_for_packet(&self, packet: &str) -> Result<Option<Written>, PolicyError> {
            if *self.lost_race.lock().expect("poisoned lock") {
                return Ok(None);
            }
            self.inner.written_for_packet(packet).await
        }
        async fn bootstrap_reconcile(
            &self,
            defaults: &[PolicyRule],
        ) -> Result<ReconcileStats, PolicyError> {
            self.inner.bootstrap_reconcile(defaults).await
        }
    }

    const SEEDED_OVERRIDE: &str = "ov-seeded";
    /// What a forger writes into the body's `changed_by`: a human's id.
    const FORGED: &str = "emp-david";

    /// Core's shipped rules, plus `extra`, plus one live override.
    async fn repo(extra: Vec<PolicyRule>) -> Arc<Recording> {
        let inner = InMemoryPolicy::with_rules(default_rules().into_iter().chain(extra));
        inner
            .upsert_user_override(
                &UserOverride {
                    id: SEEDED_OVERRIDE.to_string(),
                    user_id: "emp-cover".to_string(),
                    resource: Resource::job(),
                    action: Action::Close,
                    scope: Scope::All,
                    reason: "covering a leave".to_string(),
                    expires_at: None,
                },
                "seed",
            )
            .await
            .expect("seed override");
        Arc::new(Recording {
            inner,
            writes: Mutex::default(),
            lost_race: Mutex::default(),
            queued: Mutex::default(),
        })
    }

    /// The door as every authority test drives it: one real person who
    /// holds nothing, so every control is a gap before any write, the
    /// lockout guard has nothing to take, and these tests judge authority
    /// alone. The guard's own tests use [`guarded_app`].
    fn app(repo: &Arc<Recording>) -> Router {
        guarded_app(repo, crate::guard::fixtures::Fixed::bystander())
    }

    fn guarded_app(repo: &Arc<Recording>, sources: crate::guard::fixtures::Fixed) -> Router {
        router(PolicyApiState {
            repo: repo.clone(),
            engine: Arc::new(PolicyEngine::new(repo.clone())),
            sources: Arc::new(sources),
            check_mode: CheckMode::fixed(Mode::Off),
        })
    }

    fn app_in(repo: &Arc<Recording>, check_mode: &Arc<CheckMode>) -> Router {
        router(PolicyApiState {
            repo: repo.clone(),
            engine: Arc::new(PolicyEngine::new(repo.clone())),
            check_mode: Arc::clone(check_mode),
            sources: Arc::new(crate::guard::fixtures::Fixed::bystander()),
        })
    }

    fn user(id: &str, role: &str) -> String {
        serde_json::json!({"id": id, "role": role, "access_tier": "user"}).to_string()
    }

    /// Every write door, each shaped as an escalation: a drafter's role
    /// is granted policy authority, a rule is rewritten, the admin's own
    /// grant is deactivated, the drafter is handed an override, someone
    /// else's is retired. (Until backlog b8e75382 the grant and the
    /// override named the guest role and the anonymous id; those are now
    /// refused to every caller, the operator included, which
    /// `an_anonymous_identity_is_never_granted_policy_authority` pins.)
    fn writes() -> Vec<(Method, String, Option<serde_json::Value>)> {
        let grant_self = PolicyRule::new(
            "rule-drafter",
            Resource::policy_rule(),
            Action::Create,
            Scope::All,
        );
        let rewrite = PolicyRule::new("audit-readonly", Resource::job(), Action::Read, Scope::None);
        let elevate = UserOverride {
            id: "ov-escalate".to_string(),
            user_id: "emp-drafter".to_string(),
            resource: Resource::policy_rule(),
            action: Action::Create,
            scope: Scope::All,
            reason: "self-granted".to_string(),
            expires_at: None,
        };
        vec![
            (
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": grant_self, "changed_by": FORGED})),
            ),
            (
                Method::PUT,
                format!("/api/policy/rules/{}", rewrite.id),
                Some(serde_json::json!({"rule": rewrite, "changed_by": FORGED})),
            ),
            (
                Method::DELETE,
                format!("/api/policy/rules/platform-admin:policy-rule:update?changed_by={FORGED}"),
                None,
            ),
            (
                Method::POST,
                "/api/policy/user-overrides".to_string(),
                Some(serde_json::json!({"override": elevate, "changed_by": FORGED})),
            ),
            (
                Method::DELETE,
                format!("/api/policy/user-overrides/{SEEDED_OVERRIDE}?changed_by={FORGED}"),
                None,
            ),
        ]
    }

    async fn send(
        app: Router,
        method: Method,
        uri: &str,
        body: Option<&serde_json::Value>,
        caller: Option<&str>,
    ) -> StatusCode {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(c) = caller {
            req = req.header("x-boss-user", c);
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .expect("request");
        app.oneshot(req).await.expect("infallible").status()
    }

    async fn snapshot(repo: &Recording) -> (Vec<PolicyRule>, Vec<UserOverride>, Vec<UserOverride>) {
        let mut rules = repo.list_rules().await.expect("rules");
        rules.sort_by(|a, b| a.id.cmp(&b.id));
        (
            rules,
            repo.list_user_overrides("emp-cover").await.expect("ovs"),
            repo.list_user_overrides("emp-drafter").await.expect("ovs"),
        )
    }

    /// THE DEFECT (backlog 42c25542): a guest session, the read-only
    /// auditor, and a request carrying no identity at all could each
    /// rewrite the policy table. Every one is refused 403 at every write
    /// door, and nothing reaches the port.
    #[tokio::test]
    async fn a_caller_without_policy_authority_is_refused_every_write() {
        let guest = user("guest@algedonic.dev", "guest");
        let auditor = user("emp-audit", "audit-readonly");
        let callers: [(&str, Option<&str>); 3] = [
            ("guest session", Some(&guest)),
            ("audit-readonly", Some(&auditor)),
            ("no identity", None),
        ];
        for (who, caller) in callers {
            let repo = repo(vec![]).await;
            let before = snapshot(&repo).await;
            for (method, uri, body) in writes() {
                let status = send(app(&repo), method.clone(), &uri, body.as_ref(), caller).await;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{who}: {method} {uri} must be refused"
                );
            }
            assert_eq!(repo.writes(), vec![], "{who}: no write may reach the port");
            assert!(snapshot(&repo).await == before, "{who}: the table changed");
        }
    }

    /// The control: the operator still writes through every door, and
    /// each write is attributed to the AUTHENTICATED caller — the body's
    /// `changed_by` is a claim, and a forged one never lands.
    #[tokio::test]
    async fn an_operator_writes_every_door_as_itself() {
        let repo = repo(vec![]).await;
        let admin = user("emp-founder", "platform-admin");
        for (method, uri, body) in writes() {
            let status = send(
                app(&repo),
                method.clone(),
                &uri,
                body.as_ref(),
                Some(&admin),
            )
            .await;
            assert!(status.is_success(), "{method} {uri}: {status}");
        }
        let writes = repo.writes();
        assert_eq!(writes.len(), 5, "{writes:?}");
        for (op, by) in writes {
            assert_eq!(by, "emp-founder", "{op} was attributed to {by}");
        }
    }

    /// The action is the write's EFFECT, not its method: `POST` is an
    /// upsert, so a role granted `create` but not `update` must not
    /// overwrite a rule that already exists by POSTing it — the shape
    /// `jobs.rs` uses to take `close` for a cancel.
    ///
    /// Each body carries the forged `changed_by` the pre-42c25542 door
    /// REQUIRED, so on that tree the request deserializes and the test
    /// fails for the reason it names rather than on a missing field
    /// (backlog b8e75382, the review's nit). The drafter holds the job
    /// read it grants, because since b8e75382 a granter hands out only
    /// what it holds.
    #[tokio::test]
    async fn an_upsert_over_an_existing_rule_needs_update() {
        let creator = PolicyRule::new(
            "rule-drafter",
            Resource::policy_rule(),
            Action::Create,
            Scope::All,
        );
        let holds = PolicyRule::new("rule-drafter", Resource::job(), Action::Read, Scope::All);
        let repo = repo(vec![creator, holds]).await;
        let drafter = user("emp-drafter", "rule-drafter");

        let fresh = PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::Self_);
        let body = serde_json::json!({"rule": fresh, "changed_by": FORGED});
        let status = send(
            app(&repo),
            Method::POST,
            "/api/policy/rules",
            Some(&body),
            Some(&drafter),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "a new rule is a create");

        let existing =
            PolicyRule::new("audit-readonly", Resource::job(), Action::Read, Scope::None);
        let body = serde_json::json!({"rule": existing, "changed_by": FORGED});
        let status = send(
            app(&repo),
            Method::POST,
            "/api/policy/rules",
            Some(&body),
            Some(&drafter),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "overwriting a live rule is an update"
        );
        assert_eq!(repo.writes().len(), 1);
    }

    /// A policy rule has no owner, team, territory or department, so the
    /// only scope that contains one is `all` — the row-in-scope check
    /// every jobs write makes after its role check, applied to a row that
    /// belongs to the whole deployment.
    #[tokio::test]
    async fn a_grant_narrower_than_all_writes_no_policy() {
        let narrow = PolicyRule::new(
            "team-lead",
            Resource::policy_rule(),
            Action::Update,
            Scope::Team,
        );
        let repo = repo(vec![narrow]).await;
        let lead = user("emp-lead", "team-lead");
        let existing =
            PolicyRule::new("audit-readonly", Resource::job(), Action::Read, Scope::None);
        // `changed_by` for the same reason as the test above.
        let body = serde_json::json!({"rule": existing, "changed_by": FORGED});
        let uri = format!("/api/policy/rules/{}", existing.id);
        let status = send(app(&repo), Method::PUT, &uri, Some(&body), Some(&lead)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(repo.writes(), vec![]);
    }

    // ----- backlog b8e75382: what an authorized writer may write ---------
    //
    // The adversarial review of car e2209174 proved that authorizing the
    // caller was not enough: a caller holding one policy verb could grant
    // itself the rest, a rule id could disguise its grant, retiring a
    // deny widened access as a "delete", and nothing kept policy
    // authority from the identities anonymous visitors carry.

    async fn post_rule(repo: &Arc<Recording>, rule: &PolicyRule, caller: &str) -> StatusCode {
        let body = serde_json::json!({"rule": rule});
        send(
            app(repo),
            Method::POST,
            "/api/policy/rules",
            Some(&body),
            Some(caller),
        )
        .await
    }

    async fn post_override(repo: &Arc<Recording>, ov: &UserOverride, caller: &str) -> StatusCode {
        let body = serde_json::json!({"override": ov});
        send(
            app(repo),
            Method::POST,
            "/api/policy/user-overrides",
            Some(&body),
            Some(caller),
        )
        .await
    }

    async fn delete(repo: &Arc<Recording>, uri: &str, caller: &str) -> StatusCode {
        send(app(repo), Method::DELETE, uri, None, Some(caller)).await
    }

    fn grant(user_id: &str, resource: Resource, action: Action, scope: Scope) -> UserOverride {
        UserOverride {
            id: format!("ov-{user_id}-{}-{}", resource.as_str(), action.as_str()),
            user_id: user_id.to_string(),
            resource,
            action,
            scope,
            reason: "test".to_string(),
            expires_at: None,
        }
    }

    /// Rule 1 (F1). Create on policy-rule used to be enough to take
    /// everything: the reviewer's Create-only role granted itself
    /// Delete. A grant is now refused unless the caller's own decision
    /// on the same action and resource is an allow whose scope contains
    /// the one granted — and an override is a grant like a rule is.
    #[tokio::test]
    async fn a_granter_grants_nothing_it_does_not_hold() {
        let repo = repo(vec![
            PolicyRule::new(
                "rule-drafter",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new("rule-drafter", Resource::job(), Action::Read, Scope::Team),
        ])
        .await;
        let drafter = user("emp-drafter", "rule-drafter");

        let beyond = [
            // The proven escalation: Create alone minting Delete.
            PolicyRule::new(
                "rule-drafter",
                Resource::policy_rule(),
                Action::Delete,
                Scope::All,
            ),
            // A resource the drafter holds nothing on.
            PolicyRule::new("reviewer", Resource::ledger(), Action::Read, Scope::All),
            // Wider than the drafter's own team scope.
            PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::All),
        ];
        for rule in beyond {
            let status = post_rule(&repo, &rule, &drafter).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} must be refused", rule.id);
        }
        let mint = grant(
            "emp-drafter",
            Resource::policy_rule(),
            Action::Delete,
            Scope::All,
        );
        assert_eq!(
            post_override(&repo, &mint, &drafter).await,
            StatusCode::FORBIDDEN,
            "an override is a grant"
        );
        assert_eq!(repo.writes(), vec![], "nothing beyond reached the port");

        // Within what it holds: its own shape, and a narrower one.
        let within = [
            PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::Team),
            PolicyRule::new("intern", Resource::job(), Action::Read, Scope::Self_),
        ];
        for rule in within {
            let status = post_rule(&repo, &rule, &drafter).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{} is within the drafter's",
                rule.id
            );
        }
        assert_eq!(repo.writes().len(), 2);
    }

    /// Rule 2. Break-glass holds Create and Update on policy-rule for
    /// its auth-administration lever, and under rule 1 alone that would
    /// still let it mint what it holds. It repairs instead: a rule it
    /// writes must equal a row core ships, and deactivating stays a
    /// Delete, which it does not hold.
    #[tokio::test]
    async fn break_glass_restores_a_shipped_default_and_invents_nothing() {
        let repo = repo(vec![]).await;
        let shipped = default_rules()
            .into_iter()
            .find(|r| r.id == "platform-admin:policy-rule:update")
            .expect("core ships the operator's policy update");
        // The lockout the key exists for: the operator's grant, broken.
        let broken = PolicyRule {
            scope: Scope::None,
            ..shipped.clone()
        };
        repo.inner
            .upsert_rule(&broken, "emp-mistake")
            .await
            .expect("break it");
        let key = user("emp-oncall", "break-glass");

        let body = serde_json::json!({"rule": shipped});
        let uri = format!("/api/policy/rules/{}", shipped.id);
        let status = send(app(&repo), Method::PUT, &uri, Some(&body), Some(&key)).await;
        assert_eq!(status, StatusCode::OK, "restoring the shipped row");

        let invented = [
            // Itself, a verb the narrow role was never given.
            PolicyRule::new(
                "break-glass",
                Resource::policy_rule(),
                Action::Delete,
                Scope::All,
            ),
            // A shipped id with a scope core never shipped.
            PolicyRule::new(
                "platform-admin",
                Resource::ledger(),
                Action::Read,
                Scope::Self_,
            ),
            // Something it holds, which is still not a repair.
            PolicyRule::new("on-call", Resource::job(), Action::Read, Scope::All),
        ];
        for rule in invented {
            let status = post_rule(&repo, &rule, &key).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} is not a repair", rule.id);
        }
        let status = delete(&repo, "/api/policy/rules/platform-admin:ledger:read", &key).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "deactivating is a Delete");
        assert_eq!(repo.writes().len(), 1, "{:?}", repo.writes());
    }

    /// Rule 3 (F2). The engine finds a rule only by its id, and the
    /// adapter's conflict key is the id, so a row displayed as the
    /// auditor's job read but stored as `guest:ledger:read` granted
    /// guests the ledger. The id is derived from the row, never taken
    /// from it — and a PUT names one rule, in its path and its body.
    #[tokio::test]
    async fn a_rule_id_is_derived_never_trusted() {
        let repo = repo(vec![]).await;
        let admin = user("emp-founder", "platform-admin");

        let disguised = PolicyRule {
            id: "guest:ledger:read".to_string(),
            ..PolicyRule::new("audit-readonly", Resource::job(), Action::Read, Scope::All)
        };
        assert_eq!(
            post_rule(&repo, &disguised, &admin).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );

        let honest = PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::Self_);
        let body = serde_json::json!({"rule": honest});
        let status = send(
            app(&repo),
            Method::PUT,
            "/api/policy/rules/reviewer:job:update",
            Some(&body),
            Some(&admin),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "path and body differ"
        );
        assert_eq!(repo.writes(), vec![]);
    }

    /// Rule 4 (F3). Retiring a scope-none override lifts a deny: the
    /// user gets back whatever their role grants, which can be
    /// everything. That is a grant, judged as Create plus rule 1 against
    /// the widest access it can restore — the service does not know the
    /// user's role, so `all`. Retiring an `all` grant only narrows, and
    /// stays a Delete.
    #[tokio::test]
    async fn retiring_a_deny_override_is_judged_as_the_grant_it_restores() {
        let repo = repo(vec![
            PolicyRule::new(
                "override-clerk",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new(
                "override-clerk",
                Resource::policy_rule(),
                Action::Delete,
                Scope::All,
            ),
            // Holds the access the deny withholds, but not Create.
            PolicyRule::new(
                "finance-keeper",
                Resource::policy_rule(),
                Action::Delete,
                Scope::All,
            ),
            PolicyRule::new(
                "finance-keeper",
                Resource::ledger(),
                Action::Read,
                Scope::All,
            ),
        ])
        .await;
        let deny = UserOverride {
            id: "ov-deny".to_string(),
            scope: Scope::None,
            reason: "suspended from the books".to_string(),
            ..grant("emp-cover", Resource::ledger(), Action::Read, Scope::None)
        };
        repo.inner
            .upsert_user_override(&deny, "seed")
            .await
            .expect("seed deny");

        let clerk = user("emp-clerk", "override-clerk");
        let keeper = user("emp-keeper", "finance-keeper");
        let admin = user("emp-founder", "platform-admin");
        let uri = "/api/policy/user-overrides/ov-deny";
        assert_eq!(
            delete(&repo, uri, &clerk).await,
            StatusCode::FORBIDDEN,
            "the clerk holds nothing on the ledger"
        );
        assert_eq!(
            delete(&repo, uri, &keeper).await,
            StatusCode::FORBIDDEN,
            "lifting a deny is a Create, which the keeper does not hold"
        );
        assert_eq!(repo.writes(), vec![]);

        let seeded = format!("/api/policy/user-overrides/{SEEDED_OVERRIDE}");
        assert_eq!(
            delete(&repo, &seeded, &clerk).await,
            StatusCode::NO_CONTENT,
            "retiring an all-scope grant narrows"
        );
        assert_eq!(delete(&repo, uri, &admin).await, StatusCode::NO_CONTENT);
        assert_eq!(repo.writes().len(), 2);
    }

    /// Rule 4 (F5's first half). The adapter upserts on
    /// (user_id, resource, action) and revives an expired row there, but
    /// the door read live rows only, so the revival was judged a Create.
    /// A row that exists, live or expired, makes the write an Update.
    #[tokio::test]
    async fn rewriting_an_expired_override_is_an_update() {
        let repo = repo(vec![
            PolicyRule::new(
                "delegator",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new("delegator", Resource::job(), Action::Close, Scope::All),
        ])
        .await;
        let lapsed = UserOverride {
            expires_at: Some(chrono::Utc::now() - chrono::Duration::hours(1)),
            ..grant("emp-returning", Resource::job(), Action::Close, Scope::All)
        };
        repo.inner
            .upsert_user_override(&lapsed, "seed")
            .await
            .expect("seed lapsed");
        let delegator = user("emp-delegator", "delegator");

        let revive = UserOverride {
            id: "ov-revive".to_string(),
            ..grant("emp-returning", Resource::job(), Action::Close, Scope::All)
        };
        assert_eq!(
            post_override(&repo, &revive, &delegator).await,
            StatusCode::FORBIDDEN,
            "an expired row is still the row this write rewrites"
        );
        let fresh = grant("emp-new", Resource::job(), Action::Close, Scope::All);
        assert_eq!(
            post_override(&repo, &fresh, &delegator).await,
            StatusCode::CREATED
        );
        assert_eq!(repo.writes().len(), 1);
    }

    /// Rule 5 (F4). An override on `guest@algedonic.dev` let a guest
    /// session write rules. No rule grants policy authority to a role an
    /// anonymous visitor carries, no override grants it to an id one
    /// carries — whoever writes it — and a caller carrying one is
    /// refused even if such a grant reached the table some other way.
    #[tokio::test]
    async fn an_anonymous_identity_is_never_granted_policy_authority() {
        use boss_core::roles::{ANONYMOUS_USER_ID, GUEST_EMAIL};
        let table = repo(vec![]).await;
        let admin = user("emp-founder", "platform-admin");

        for role in ["guest", "audit-readonly"] {
            let rule = PolicyRule::new(role, Resource::policy_rule(), Action::Update, Scope::All);
            let status = post_rule(&table, &rule, &admin).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}", rule.id);
        }
        for id in [GUEST_EMAIL, ANONYMOUS_USER_ID] {
            let ov = grant(id, Resource::policy_rule(), Action::Create, Scope::All);
            let status = post_override(&table, &ov, &admin).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "an override on {id}");
        }
        assert_eq!(table.writes(), vec![]);

        // Reading the table stays the auditor's shipped default.
        let read = PolicyRule::new(
            "audit-readonly",
            Resource::policy_rule(),
            Action::Read,
            Scope::All,
        );
        assert_eq!(post_rule(&table, &read, &admin).await, StatusCode::OK);

        // A grant that reached the table anyway authorizes no guest.
        let planted = repo(vec![
            PolicyRule::new(
                "audit-readonly",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new("audit-readonly", Resource::job(), Action::Read, Scope::All),
        ])
        .await;
        planted
            .inner
            .upsert_user_override(
                &grant(
                    GUEST_EMAIL,
                    Resource::policy_rule(),
                    Action::Create,
                    Scope::All,
                ),
                "seed",
            )
            .await
            .expect("plant");
        let guest = user(GUEST_EMAIL, "audit-readonly");
        let rule = PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::Self_);
        assert_eq!(
            post_rule(&planted, &rule, &guest).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(planted.writes(), vec![]);
    }

    // ----- the hold review of car a8becd52 (2026-09-25) ------------------
    //
    // The car above was held with three findings a rewrite could walk
    // through (H1-H3) and two shapes the adapter or the door let pass
    // (S1, S2). Each test below failed on d63e2e45 for the reason it
    // names.

    fn expiring(ov: UserOverride, at: chrono::DateTime<chrono::Utc>) -> UserOverride {
        UserOverride {
            expires_at: Some(at),
            ..ov
        }
    }

    /// H1. Retiring a deny was a Create and a grant at `all`, but the
    /// same effect was on offer as an Update: re-POST the deny with an
    /// expiry a second away and it lapses into whatever the role grants.
    /// Ending a live narrowing override SOONER than it would have ended
    /// is retiring it early, and is judged as retiring it.
    #[tokio::test]
    async fn shortening_a_deny_override_is_judged_as_retiring_it() {
        let repo = repo(vec![
            PolicyRule::new(
                "override-clerk",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new(
                "override-clerk",
                Resource::policy_rule(),
                Action::Update,
                Scope::All,
            ),
        ])
        .await;
        let now = chrono::Utc::now();
        let deny = UserOverride {
            id: "ov-deny".to_string(),
            reason: "suspended from the books".to_string(),
            ..grant("emp-cover", Resource::ledger(), Action::Read, Scope::None)
        };
        let dated = UserOverride {
            id: "ov-dated".to_string(),
            ..expiring(
                grant("emp-other", Resource::ledger(), Action::Read, Scope::None),
                now + chrono::Duration::hours(4),
            )
        };
        for seed in [&deny, &dated] {
            repo.inner
                .upsert_user_override(seed, "seed")
                .await
                .expect("seed deny");
        }
        let clerk = user("emp-clerk", "override-clerk");

        let lapses = [
            // A permanent deny given an expiry a second away.
            expiring(deny.clone(), now + chrono::Duration::seconds(1)),
            // A dated deny brought forward.
            expiring(dated.clone(), now + chrono::Duration::minutes(1)),
            // A deny given an expiry already past.
            expiring(deny.clone(), now - chrono::Duration::seconds(1)),
        ];
        for ov in &lapses {
            assert_eq!(
                post_override(&repo, ov, &clerk).await,
                StatusCode::FORBIDDEN,
                "{} ending at {:?} lifts the deny early",
                ov.id,
                ov.expires_at
            );
        }
        assert_eq!(repo.writes(), vec![], "no lapse reached the table");

        // The control: a rewrite that ends the deny no sooner is the
        // Update it looks like.
        let reworded = UserOverride {
            reason: "suspended, pending the audit".to_string(),
            ..deny.clone()
        };
        let extended = expiring(dated.clone(), now + chrono::Duration::hours(8));
        for ov in [&reworded, &extended] {
            assert_eq!(
                post_override(&repo, ov, &clerk).await,
                StatusCode::CREATED,
                "{} narrows nothing it did not already",
                ov.id
            );
        }
        let admin = user("emp-founder", "platform-admin");
        assert_eq!(
            post_override(&repo, &lapses[0], &admin).await,
            StatusCode::CREATED,
            "the operator holds what the lapse restores"
        );
        assert_eq!(repo.writes().len(), 3);
    }

    /// H2. Rule 2 bounded the rules break-glass writes and nothing
    /// bounded its overrides: holding Create and Update on policy-rule
    /// at `all`, it could hand any user — itself included — a permanent
    /// grant of what it holds, outliving the emergency. An override is
    /// never a shipped row, so break-glass writes none; it may retire
    /// one, which returns that user to the role rules.
    #[tokio::test]
    async fn break_glass_writes_no_override_and_may_retire_one() {
        let repo = repo(vec![]).await;
        // The lockout: the operator denied its own policy updates.
        let lockout = UserOverride {
            id: "ov-lockout".to_string(),
            ..grant(
                "emp-founder",
                Resource::policy_rule(),
                Action::Update,
                Scope::None,
            )
        };
        repo.inner
            .upsert_user_override(&lockout, "emp-mistake")
            .await
            .expect("seed lockout");
        let key = user("emp-oncall", "break-glass");

        let minted = [
            // Itself, permanently, the policy verb it holds.
            grant(
                "emp-oncall",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            // Anyone, the platform stamp it holds.
            grant(
                "emp-friend",
                Resource::new("step-signoff:platform-admin"),
                Action::SignOff,
                Scope::All,
            ),
            // A narrowing is not a repair either.
            grant("emp-friend", Resource::job(), Action::Close, Scope::None),
        ];
        for ov in &minted {
            assert_eq!(
                post_override(&repo, ov, &key).await,
                StatusCode::FORBIDDEN,
                "{} is not a repair",
                ov.id
            );
        }
        assert_eq!(repo.writes(), vec![]);

        let status = delete(&repo, "/api/policy/user-overrides/ov-lockout", &key).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "lifting the lockout");
        assert_eq!(repo.writes().len(), 1);
    }

    /// Backlog 912da9b7 (re-review of car a8becd52): break-glass retired a
    /// deny override on anything it held — measured, a suspended
    /// operator's deny on `job close` came off 204 — while it cannot
    /// retire a plain grant (that is a Delete, which it never holds). An
    /// emergency key that widens and cannot narrow is not narrow. Its one
    /// override power is the lockout lever, a deny on `policy-rule`; every
    /// other retirement is refused, naming that lever, and the lever still
    /// lifts.
    #[tokio::test]
    async fn break_glass_retires_an_override_only_on_policy_rule() {
        let repo = repo(vec![]).await;
        // A suspension: denies on what break-glass itself holds.
        let suspension = [
            grant("emp-suspended", Resource::job(), Action::Close, Scope::None),
            grant(
                "emp-suspended",
                Resource::step(),
                Action::Update,
                Scope::None,
            ),
            grant(
                "emp-suspended",
                Resource::new("step-signoff:platform-admin"),
                Action::SignOff,
                Scope::None,
            ),
            // Narrowed rather than denied: its retirement is a grant too.
            grant(
                "emp-suspended",
                Resource::job(),
                Action::Create,
                Scope::Team,
            ),
        ];
        let lockout = grant(
            "emp-suspended",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        for ov in suspension.iter().chain([&lockout]) {
            repo.inner
                .upsert_user_override(ov, "emp-suspender")
                .await
                .expect("seed the suspension");
        }
        let key = user("emp-oncall", "break-glass");
        for ov in &suspension {
            let (status, text) = guarded(
                &repo,
                Fixed::founder_only(),
                Method::DELETE,
                &format!("/api/policy/user-overrides/{}", ov.id),
                None,
                &key,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{}: {text}", ov.id);
            assert!(text.contains("policy-rule"), "names the lever: {text}");
        }
        assert_eq!(repo.writes(), vec![], "{:?}", repo.writes());

        let (status, text) = guarded(
            &repo,
            Fixed::founder_only(),
            Method::DELETE,
            &format!("/api/policy/user-overrides/{}", lockout.id),
            None,
            &key,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "the lever lifts: {text}");
        assert_eq!(repo.writes().len(), 1, "{:?}", repo.writes());
    }

    /// H3. Rule 1 read the caller's decision through its own overrides,
    /// so an override expiring in an hour was authority for a permanent
    /// grant — to someone else, as a role rule, or to the caller itself
    /// by re-POSTing its own override with no expiry. A grant ends no
    /// later than the authority it is granted from.
    #[tokio::test]
    async fn a_grant_ends_no_later_than_the_authority_it_is_granted_from() {
        let repo = repo(vec![
            PolicyRule::new(
                "delegator",
                Resource::policy_rule(),
                Action::Create,
                Scope::All,
            ),
            PolicyRule::new(
                "delegator",
                Resource::policy_rule(),
                Action::Update,
                Scope::All,
            ),
            PolicyRule::new("delegator", Resource::job(), Action::Read, Scope::All),
        ])
        .await;
        let now = chrono::Utc::now();
        let until = now + chrono::Duration::hours(1);
        let cover = expiring(
            grant("emp-delegator", Resource::job(), Action::Close, Scope::All),
            until,
        );
        repo.inner
            .upsert_user_override(&cover, "seed")
            .await
            .expect("seed the temporary grant");
        let delegator = user("emp-delegator", "delegator");

        let laundered = [
            // Onward, with no expiry.
            grant("emp-other", Resource::job(), Action::Close, Scope::All),
            // Onward, past the delegator's own hour.
            expiring(
                grant("emp-other", Resource::job(), Action::Close, Scope::All),
                until + chrono::Duration::minutes(1),
            ),
            // Its own override, re-POSTed with no expiry.
            UserOverride {
                expires_at: None,
                ..cover.clone()
            },
        ];
        for ov in &laundered {
            assert_eq!(
                post_override(&repo, ov, &delegator).await,
                StatusCode::FORBIDDEN,
                "{} ending {:?} outlives {until}",
                ov.id,
                ov.expires_at
            );
        }
        let rule = PolicyRule::new("reviewer", Resource::job(), Action::Close, Scope::All);
        assert_eq!(
            post_rule(&repo, &rule, &delegator).await,
            StatusCode::FORBIDDEN,
            "a role rule never expires"
        );
        assert_eq!(repo.writes(), vec![]);

        // Within the hour, onward, is a delegation; and what the role
        // itself grants is not bounded by any override.
        let onward = expiring(
            grant("emp-other", Resource::job(), Action::Close, Scope::All),
            until - chrono::Duration::minutes(1),
        );
        assert_eq!(
            post_override(&repo, &onward, &delegator).await,
            StatusCode::CREATED
        );
        let read = PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::Team);
        assert_eq!(post_rule(&repo, &read, &delegator).await, StatusCode::OK);
        assert_eq!(repo.writes().len(), 2);
    }

    /// S1. A rule's id joins role, resource and action with `:`, and a
    /// resource may carry one (`step-signoff:<role>`), so a role that
    /// carries one derives the id of a different grant: the row below is
    /// displayed as role `reviewer:step-signoff` on `x`, and stored — and
    /// enforced — as `reviewer` on `step-signoff:x`.
    #[tokio::test]
    async fn a_role_carrying_the_id_separator_is_refused() {
        let repo = repo(vec![]).await;
        let admin = user("emp-founder", "platform-admin");
        let forged = PolicyRule::new(
            "reviewer:step-signoff",
            Resource::new("x"),
            Action::SignOff,
            Scope::All,
        );
        let enforced = PolicyRule::new(
            "reviewer",
            Resource::new("step-signoff:x"),
            Action::SignOff,
            Scope::All,
        );
        assert_eq!(forged.id, enforced.id, "the two derive one id");
        assert_eq!(
            post_rule(&repo, &forged, &admin).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(repo.writes(), vec![]);
    }

    // ----- backlog b8e75382 rule 7 (F7), and 5a914364: a read answers for
    // its caller ---------------------------------------------------------
    //
    // `/check` and the override list answered any caller about any user,
    // and an override's decision and row both carry its `reason` — free
    // text an operator wrote about a person. Rule 7 bounded the list (and
    // `check-batch` and `my-scope`, since deleted); its adversarial review
    // (5a914364, S1) showed `/check` still handed the same reason to any
    // session through the gateway, one question at a time. A SIGNED
    // `/check` now takes the same bound; an unsigned one stays open until
    // callers sign (e84de48e), and a pin below keeps that gap visible.

    /// A deny override's reason: what a read about emp-cover must not
    /// hand to a caller who may not read it.
    const DENY_REASON: &str = "suspended from the books";

    /// The shipped rules and the seeded grant, plus a deny on emp-cover
    /// whose decision carries [`DENY_REASON`].
    async fn reads_repo() -> Arc<Recording> {
        let repo = repo(vec![]).await;
        let deny = UserOverride {
            id: "ov-deny".to_string(),
            reason: DENY_REASON.to_string(),
            ..grant("emp-cover", Resource::ledger(), Action::Read, Scope::None)
        };
        repo.inner
            .upsert_user_override(&deny, "seed")
            .await
            .expect("seed deny");
        repo
    }

    /// The read doors about `id` holding `role`: the one question whose
    /// decision is emp-cover's deny, and the override list.
    fn reads_about(id: &str, role: &str) -> Vec<(Method, String, Option<serde_json::Value>)> {
        let who = serde_json::json!({"id": id, "role": role, "access_tier": "user"});
        vec![
            (
                Method::POST,
                "/api/policy/check".to_string(),
                Some(serde_json::json!({"user": who, "action": "read", "resource": "ledger"})),
            ),
            (
                Method::GET,
                format!("/api/policy/user-overrides/{id}"),
                None,
            ),
        ]
    }

    async fn ask(
        repo: &Arc<Recording>,
        method: Method,
        uri: &str,
        body: Option<&serde_json::Value>,
        caller: Option<&str>,
    ) -> (StatusCode, String) {
        ask_via(app(repo), method, uri, body, caller).await
    }

    async fn ask_via(
        app: Router,
        method: Method,
        uri: &str,
        body: Option<&serde_json::Value>,
        caller: Option<&str>,
    ) -> (StatusCode, String) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(c) = caller {
            req = req.header("x-boss-user", c);
        }
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .expect("request");
        let resp = app.oneshot(req).await.expect("infallible");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// THE DEFECT: a signed caller without Read on `policy-rule` — an
    /// employee drafting rules, a guest session (whose role holds that
    /// Read by shipped default, so the refusal is by the identity, rule
    /// 5) — learned another user's authority and the reason on their
    /// overrides, from `/check` as well as from the list (5a914364 S1).
    /// Each is refused, and no reason leaves in the refusal.
    #[tokio::test]
    async fn a_read_about_someone_else_is_refused_without_policy_read() {
        let repo = reads_repo().await;
        let drafter = user("emp-drafter", "rule-drafter");
        let guest = user("guest@algedonic.dev", "audit-readonly");
        for (who, caller) in [("a drafter", &drafter), ("a guest session", &guest)] {
            for (method, uri, body) in reads_about("emp-cover", "reviewer") {
                let (status, text) =
                    ask(&repo, method.clone(), &uri, body.as_ref(), Some(caller)).await;
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{who}: {method} {uri} must be refused: {text}"
                );
                assert!(!text.contains(DENY_REASON), "{who}: {text}");
                assert!(!text.contains("covering a leave"), "{who}: {text}");
            }
        }
        // The list has no service caller, so no identity is refused too.
        let (status, text) = ask(
            &repo,
            Method::GET,
            "/api/policy/user-overrides/emp-cover",
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    }

    /// A caller always reads its OWN authority — but as itself: the
    /// role in the body is the one the question is about, so naming
    /// its own id with a wider role is asking about someone else.
    #[tokio::test]
    async fn a_caller_reads_its_own_authority_and_only_as_itself() {
        let repo = reads_repo().await;
        let cover = user("emp-cover", "reviewer");
        for (method, uri, body) in reads_about("emp-cover", "reviewer") {
            let (status, text) =
                ask(&repo, method.clone(), &uri, body.as_ref(), Some(&cover)).await;
            assert_eq!(status, StatusCode::OK, "{method} {uri}: {text}");
            assert!(text.contains(DENY_REASON), "its own reason: {text}");
        }
        for (method, uri, body) in reads_about("emp-cover", "platform-admin") {
            if method == Method::GET {
                continue; // the override list names no role
            }
            let (status, text) =
                ask(&repo, method.clone(), &uri, body.as_ref(), Some(&cover)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {text}");
        }
    }

    /// The control: a holder of Read on `policy-rule` still reads
    /// anyone's — the operator, and the seeded auditor login, whose
    /// Read on override reasons design 2830b6b7 decides, not this car.
    #[tokio::test]
    async fn a_policy_reader_reads_anyones_authority() {
        let repo = reads_repo().await;
        let admin = user("emp-founder", "platform-admin");
        let auditor = user("emp-audit", "audit-readonly");
        for caller in [&admin, &auditor] {
            for (method, uri, body) in reads_about("emp-cover", "reviewer") {
                let (status, text) =
                    ask(&repo, method.clone(), &uri, body.as_ref(), Some(caller)).await;
                assert_eq!(status, StatusCode::OK, "{caller}: {method} {uri}: {text}");
                assert!(text.contains(DENY_REASON), "{text}");
            }
        }
    }

    /// The control for every service in the estate: `ReqwestPolicyClient`
    /// asks `/check` about the user it is serving, SIGNED as the service
    /// itself — [`User::service`], the identity the client presents on
    /// every check (backlog b8e75382 F7 / e84de48e). The signed arm
    /// judges that caller like any other, and it is answered, deny reason
    /// and all, about any user: a service asking policy about the person
    /// in front of it is the whole point of the port. Until this car the
    /// client sent no `x-boss-user`, and this control asked unsigned.
    #[tokio::test]
    async fn a_check_signed_as_a_service_is_answered_about_anyone() {
        let repo = reads_repo().await;
        let service = serde_json::to_string(&User::service("jobs")).expect("identity");
        for (id, role, expect) in [
            ("emp-founder", "platform-admin", "allow"),
            ("emp-cover", "reviewer", DENY_REASON),
        ] {
            let body = serde_json::json!({
                "user": {"id": id, "role": role, "access_tier": "user"},
                "action": "read",
                "resource": "ledger",
            });
            let (status, text) = ask(
                &repo,
                Method::POST,
                "/api/policy/check",
                Some(&body),
                Some(&service),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{id}: {text}");
            assert!(text.contains(expect), "{id}: {text}");
        }
    }

    /// HOLD F1 of the review of this car (b8e7, 2026-09-29): once services
    /// sign, every check in the estate hangs on ONE mutable grant — the
    /// service identity's Read on `policy-rule`. Retire
    /// `platform-admin:policy-rule:read`, or put a scope-none override on
    /// `automation:<svc>`, and the signed arm refused every service's
    /// every check (403), which the client read as a Deny: every request
    /// of every user, the operator's included, refused by one policy
    /// edit, where the unsigned check had answered. While the policy check
    /// mode is `off` (as shipped; F7's `enforce` is a mode word, design
    /// b08725c2 row D), a service's signature is ATTRIBUTION, not a gate: a
    /// service lacking the grant is answered about its subject exactly as
    /// an unsigned check is, and the gap is logged. Both edits, and the
    /// answer for a permitted and a denied subject after each.
    #[tokio::test]
    async fn a_retired_policy_read_does_not_lock_the_services_out() {
        let retired = reads_repo().await;
        retired
            .inner
            .deactivate_rule("platform-admin:policy-rule:read", "seed")
            .await
            .expect("retire the grant");
        let narrowed = reads_repo().await;
        narrowed
            .inner
            .upsert_user_override(
                &grant(
                    "automation:jobs",
                    Resource::policy_rule(),
                    Action::Read,
                    Scope::None,
                ),
                "seed",
            )
            .await
            .expect("seed the scope-none override");
        let service = serde_json::to_string(&User::service("jobs")).expect("identity");
        for (edit, repo) in [("retired", &retired), ("narrowed", &narrowed)] {
            for (id, role, expect) in [
                ("emp-founder", "platform-admin", "allow"),
                ("emp-cover", "reviewer", DENY_REASON),
            ] {
                let body = serde_json::json!({
                    "user": {"id": id, "role": role, "access_tier": "user"},
                    "action": "read",
                    "resource": "ledger",
                });
                let (status, text) = ask(
                    repo,
                    Method::POST,
                    "/api/policy/check",
                    Some(&body),
                    Some(&service),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{edit}: {id}: {text}");
                assert!(text.contains(expect), "{edit}: {id}: {text}");
            }
        }
    }

    /// THE GAP, PINNED (5a914364 S4): an unsigned `/check` answers about
    /// anyone, reason and all, WHILE THE POLICY CHECK MODE IS `off` — the
    /// mode this router ships in. Every browser session reaches this port
    /// through the gateway, which always signs, and since backlog
    /// b8e75382's service-identity car every `ReqwestPolicyClient` signs
    /// too, so the gap is only a caller that reaches the port directly
    /// with no header. F7 closes it behind its own mode (design b08725c2
    /// row D): `enforce` refuses it, which
    /// `the_check_mode_enforce_refuses_both_open_arms` pins; this pin
    /// holds `off` — an instance with no mode file, the OSS quickstart
    /// among them — to that answer.
    #[tokio::test]
    async fn an_unsigned_check_answers_about_anyone_while_the_check_mode_is_off() {
        let repo = reads_repo().await;
        let (method, uri, body) = reads_about("emp-cover", "reviewer").remove(0);
        let (status, text) = ask(&repo, method, &uri, body.as_ref(), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains(DENY_REASON), "{text}");
    }

    // ----- F7 of backlog b8e75382 (design b08725c2 row D): the two open
    // arms of `/check`, behind their own mode word ------------------------

    /// [`reads_repo`] with the `jobs` service's Read on `policy-rule`
    /// narrowed to nothing by a scope-none override: the one mutable edit
    /// that turns a signed service check into the service arm.
    async fn narrowed_repo() -> Arc<Recording> {
        let repo = reads_repo().await;
        repo.inner
            .upsert_user_override(
                &grant(
                    "automation:jobs",
                    Resource::policy_rule(),
                    Action::Read,
                    Scope::None,
                ),
                "seed",
            )
            .await
            .expect("seed the scope-none override");
        repo
    }

    fn check_about(id: &str, role: &str) -> serde_json::Value {
        serde_json::json!({
            "user": {"id": id, "role": role, "access_tier": "user"},
            "action": "read",
            "resource": "ledger",
        })
    }

    /// The two checks F7 closes, each about emp-cover, whose deny reason
    /// must not leave in a refusal: one unsigned, one signed as a service
    /// whose Read on `policy-rule` is narrowed away.
    async fn the_open_arms(mode: &Arc<CheckMode>) -> Vec<(&'static str, StatusCode, String)> {
        let repo = narrowed_repo().await;
        let service = serde_json::to_string(&User::service("jobs")).expect("identity");
        let body = check_about("emp-cover", "reviewer");
        let mut out = vec![];
        for (arm, caller) in [("unsigned", None), ("service", Some(service.as_str()))] {
            let (status, text) = ask_via(
                app_in(&repo, mode),
                Method::POST,
                "/api/policy/check",
                Some(&body),
                caller,
            )
            .await;
            out.push((arm, status, text));
        }
        out
    }

    /// `off` is the shipped mode, and it is today's answer to both arms:
    /// each is answered, reason and all, and nothing is tallied — the
    /// machine gate's `off` records nothing either.
    #[tokio::test]
    async fn the_check_mode_off_answers_both_open_arms_as_before() {
        let mode = CheckMode::fixed(Mode::Off);
        for (arm, status, text) in the_open_arms(&mode).await {
            assert_eq!(status, StatusCode::OK, "{arm}: {text}");
            assert!(text.contains(DENY_REASON), "{arm}: {text}");
        }
        assert!(mode.refusals().rows.is_empty());
    }

    /// `report` answers both arms exactly as `off` does, and counts each
    /// one `enforce` would refuse — the clean window the flip is earned
    /// on. A check `enforce` would still answer is not counted: a service
    /// holding its grant, a session about itself, and a session refused
    /// in every mode (it is already a refusal, not a would-be one).
    #[tokio::test]
    async fn the_check_mode_report_answers_both_open_arms_and_tallies_them() {
        let mode = CheckMode::fixed(Mode::Report);
        for (arm, status, text) in the_open_arms(&mode).await {
            assert_eq!(status, StatusCode::OK, "{arm}: {text}");
            assert!(text.contains(DENY_REASON), "{arm}: {text}");
        }
        let repo = reads_repo().await;
        let service = serde_json::to_string(&User::service("jobs")).expect("identity");
        let cover = user("emp-cover", "reviewer");
        let drafter = user("emp-drafter", "rule-drafter");
        let body = check_about("emp-cover", "reviewer");
        for (who, caller, want) in [
            ("a granted service", &service, StatusCode::OK),
            ("a session about itself", &cover, StatusCode::OK),
            ("a drafter", &drafter, StatusCode::FORBIDDEN),
        ] {
            let (status, text) = ask_via(
                app_in(&repo, &mode),
                Method::POST,
                "/api/policy/check",
                Some(&body),
                Some(caller),
            )
            .await;
            assert_eq!(status, want, "{who}: {text}");
        }
        let r = mode.refusals();
        assert_eq!(r.mode, Mode::Report);
        let rows: Vec<(Arm, &str, u64)> = r
            .rows
            .iter()
            .map(|row| (row.key.arm, row.key.caller.as_str(), row.count))
            .collect();
        assert_eq!(
            rows,
            vec![
                (Arm::Unsigned, User::ANONYMOUS_ID, 1),
                (Arm::Service, "automation:jobs", 1),
            ],
            "{r:?}"
        );
    }

    /// `enforce` refuses both arms 403, hands out no deny reason, and
    /// names the mode and the file that is the way back — a refusal that
    /// must be re-derived is not a refusal. Everything `enforce` still
    /// answers is answered: a service holding its grant, a session about
    /// itself, the operator about anyone, and an unsigned check about the
    /// identity-less caller itself.
    #[tokio::test]
    async fn the_check_mode_enforce_refuses_both_open_arms() {
        let mode = CheckMode::fixed(Mode::Enforce);
        for (arm, status, text) in the_open_arms(&mode).await {
            assert_eq!(status, StatusCode::FORBIDDEN, "{arm}: {text}");
            assert!(!text.contains(DENY_REASON), "{arm}: {text}");
            assert!(
                text.contains("mode `enforce`") && text.contains(&mode.file()),
                "{arm}: {text}"
            );
        }
        assert_eq!(mode.refusals().rows.len(), 2);

        let repo = reads_repo().await;
        let service = serde_json::to_string(&User::service("jobs")).expect("identity");
        let cover = user("emp-cover", "reviewer");
        let admin = user("emp-founder", "platform-admin");
        let about_cover = check_about("emp-cover", "reviewer");
        let about_nobody = check_about(User::ANONYMOUS_ID, User::ANONYMOUS_ROLE);
        for (who, caller, body) in [
            ("a granted service", Some(&service), &about_cover),
            ("a session about itself", Some(&cover), &about_cover),
            ("the operator", Some(&admin), &about_cover),
            ("an unsigned check about itself", None, &about_nobody),
        ] {
            let (status, text) = ask_via(
                app_in(&repo, &mode),
                Method::POST,
                "/api/policy/check",
                Some(body),
                caller.map(String::as_str),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{who}: {text}");
        }
        assert_eq!(
            mode.refusals().rows.len(),
            2,
            "answered checks are not counted"
        );
    }

    /// The tally names callers and their addresses, so it is read as the
    /// rule table is: by a holder of Read on `policy-rule` at scope all,
    /// never by the identity-less or a guest session.
    #[tokio::test]
    async fn the_check_refusal_tally_is_read_only_by_a_policy_reader() {
        let mode = CheckMode::fixed(Mode::Report);
        let _ = the_open_arms(&mode).await;
        let repo = reads_repo().await;
        let drafter = user("emp-drafter", "rule-drafter");
        let guest = user(boss_core::roles::GUEST_EMAIL, "audit-readonly");
        for (who, caller) in [
            ("no identity", None),
            ("a drafter", Some(&drafter)),
            ("the audit guest session", Some(&guest)),
        ] {
            let (status, text) = ask_via(
                app_in(&repo, &mode),
                Method::GET,
                check_mode::REFUSALS_PATH,
                None,
                caller.map(String::as_str),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {text}");
            assert!(!text.contains("automation:jobs"), "{who}: {text}");
        }
        let admin = user("emp-founder", "platform-admin");
        let (status, text) = ask_via(
            app_in(&repo, &mode),
            Method::GET,
            check_mode::REFUSALS_PATH,
            None,
            Some(&admin),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let r: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(r["mode"], "report", "{text}");
        assert_eq!(r["switch"], check_mode::SWITCH, "{text}");
        assert_eq!(r["rows"].as_array().map(Vec::len), Some(2), "{text}");
        // The wire carries the window's start and the one clean verdict
        // (enforce checklist F1/F2, review 1c2860f4), and each row when
        // it was last seen — what the lapsed-grant alarm reads (R3).
        assert!(r["recording_since"].is_string(), "{text}");
        assert!(r["clean_since"].is_null(), "two rows are not clean: {text}");
        assert!(r["not_clean"][0].is_string(), "{text}");
        assert!(r["rows"][0]["last_seen"].is_string(), "{text}");
    }

    /// THE DEFECT (backlog b8e75382, the rule reads folded into rule 7):
    /// `GET /api/policy/rules` and `/rules/{id}` authorized no caller, so
    /// a request with no identity, or a role holding nothing on
    /// `policy-rule`, read the whole authority matrix. Each is refused
    /// now and no rule leaves in the refusal; a holder of Read on
    /// `policy-rule` at scope all — the operator, the seeded auditor, the
    /// bootstrap and tenant publish, which sign as platform-admin — still
    /// reads both.
    #[tokio::test]
    async fn the_rule_table_is_read_only_by_a_policy_reader() {
        let repo = reads_repo().await;
        let id = "platform-admin:job:read";
        let doors = [
            "/api/policy/rules".to_string(),
            format!("/api/policy/rules/{id}"),
        ];
        let drafter = user("emp-drafter", "rule-drafter");
        // The guest session on an instance that opts in to the audit read
        // (`BOSS_GUEST_ACCESS=audit`) carries `audit-readonly`, whose
        // shipped Read on `policy-rule` is at scope all — so the refusal
        // is by the identity, as `may_read_for` refuses it (backlog
        // 5763e52e). The identity-less id is refused by the same list,
        // whatever role a header claims for it.
        let guest = user(boss_core::roles::GUEST_EMAIL, "audit-readonly");
        let nameless = user(boss_core::roles::ANONYMOUS_USER_ID, "audit-readonly");
        let refused: [(&str, Option<&str>); 4] = [
            ("no identity", None),
            ("a drafter", Some(&drafter)),
            ("the audit guest session", Some(&guest)),
            ("the identity-less id", Some(&nameless)),
        ];
        for (who, caller) in refused {
            for uri in &doors {
                let (status, text) = ask(&repo, Method::GET, uri, None, caller).await;
                let head = &text[..text.len().min(200)];
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{who}: GET {uri} must be refused: {head}"
                );
                assert!(!text.contains(id), "{who}: GET {uri} leaked a rule: {text}");
            }
        }
        // The control: the operator, the seeded auditor login, and a
        // recorded probe's reader (`boss-sor-read`, which signs as its own
        // named id with the same `audit-readonly` role) all still read it.
        let admin = user("emp-founder", "platform-admin");
        let auditor = user("emp-audit", "audit-readonly");
        let probe = user("automation:run-car-probe-reader", "audit-readonly");
        for caller in [&admin, &auditor, &probe] {
            for uri in &doors {
                let (status, text) = ask(&repo, Method::GET, uri, None, Some(caller)).await;
                assert_eq!(status, StatusCode::OK, "{caller}: GET {uri}: {text}");
                assert!(text.contains(id), "{caller}: GET {uri}: {text}");
            }
        }
    }

    /// F3 of the review behind backlog 5763e52e: a READ refused for its
    /// scope was told "only scope all writes one" — the write wording
    /// `authority::may` was first written for. A refused read says reads.
    #[tokio::test]
    async fn a_refused_rule_read_is_worded_as_a_read() {
        let repo = reads_repo().await;
        repo.inner
            .upsert_rule(
                &PolicyRule::new(
                    "dept-reader",
                    Resource::policy_rule(),
                    Action::Read,
                    Scope::Team,
                ),
                "seed",
            )
            .await
            .expect("seed a team-scoped read");
        let reader = user("emp-dept", "dept-reader");
        let (status, text) =
            ask(&repo, Method::GET, "/api/policy/rules", None, Some(&reader)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert!(text.contains("only scope all reads one"), "{text}");
        assert!(!text.contains("writes"), "a read is not a write: {text}");
    }

    /// `check-batch` and `my-scope` had no caller in the tree — the web
    /// stopped fetching `my-scope`, nothing ever sent `check-batch` — so
    /// they were deleted rather than guarded (5a914364 S2). A door that
    /// returns is a door someone must bound again.
    #[tokio::test]
    async fn the_uncalled_scope_reads_are_gone() {
        let repo = reads_repo().await;
        let admin = user("emp-founder", "platform-admin");
        for uri in ["/api/policy/check-batch", "/api/policy/my-scope"] {
            let body = serde_json::json!({"user": {"id": "emp-founder", "role": "platform-admin"}});
            let (status, text) = ask(&repo, Method::POST, uri, Some(&body), Some(&admin)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {text}");
        }
    }

    // ----- the lockout guard (car 3 of design 1c4e42e1; G1 of b08725c2) --
    //
    // The instance as it stands: one real person, the founder, holding
    // every pair a door asks for through platform-admin. So the founder's
    // own writes are the ones that can lock the policy table.

    use crate::guard::fixtures::Fixed;

    async fn guarded(
        repo: &Arc<Recording>,
        sources: Fixed,
        method: Method,
        uri: &str,
        body: Option<&serde_json::Value>,
        caller: &str,
    ) -> (StatusCode, String) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-boss-user", caller);
        let req = match body {
            Some(b) => req
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => {
                req = req.header("content-length", "0");
                req.body(Body::empty())
            }
        }
        .expect("request");
        let resp = guarded_app(repo, sources)
            .oneshot(req)
            .await
            .expect("infallible");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn founder() -> String {
        user("emp-founder", "platform-admin")
    }

    /// THE LOCKOUT the triage of backlog 47aed706 measured, at every
    /// write door: the founder narrowing, retiring or overriding away
    /// their own `policy-rule:update`. Each is refused 409 naming the
    /// control and whom it would be taken from, and nothing is written.
    #[tokio::test]
    async fn the_founder_cannot_take_the_policy_table_from_themselves() {
        let repo = repo(vec![]).await;
        let before = snapshot(&repo).await;
        let own = "platform-admin:policy-rule:update";
        let narrowed = PolicyRule::new(
            "platform-admin",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        let deny = UserOverride {
            id: "ov-lockout".into(),
            user_id: "emp-founder".into(),
            resource: Resource::policy_rule(),
            action: Action::Update,
            scope: Scope::None,
            reason: "a mistake".into(),
            expires_at: None,
        };
        let writes = [
            (
                Method::PUT,
                format!("/api/policy/rules/{own}"),
                Some(serde_json::json!({"rule": narrowed})),
            ),
            (
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": narrowed})),
            ),
            (Method::DELETE, format!("/api/policy/rules/{own}"), None),
            (
                Method::POST,
                "/api/policy/user-overrides".to_string(),
                Some(serde_json::json!({"override": deny})),
            ),
        ];
        for (method, uri, body) in writes {
            let (status, text) = guarded(
                &repo,
                Fixed::founder_only(),
                method.clone(),
                &uri,
                body.as_ref(),
                &founder(),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{method} {uri}: {text}");
            assert!(text.contains("policy:update:policy-rule"), "{text}");
            assert!(
                text.contains("emp-founder"),
                "whom it is taken from: {text}"
            );
            assert!(text.contains("second real person"), "the way past: {text}");
        }
        assert_eq!(repo.writes(), vec![], "no refused write reaches the table");
        assert!(snapshot(&repo).await == before, "the table changed");
    }

    /// The guard refuses only what takes a last holder: a write about a
    /// role no real person carries goes, and so does the repair of a
    /// lockout already in the table (decision 3).
    #[tokio::test]
    async fn a_write_that_leaves_every_holder_goes_and_a_repair_goes() {
        let repo = repo(vec![]).await;
        let clerk = PolicyRule::new("clerk", Resource::job(), Action::Read, Scope::Team);
        let (status, text) = guarded(
            &repo,
            Fixed::founder_only(),
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": clerk})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");

        // A lockout put there by a route no door judges — a seed, a
        // restore — is repaired through the door.
        let deny = UserOverride {
            id: "ov-lockout".into(),
            user_id: "emp-founder".into(),
            resource: Resource::policy_rule(),
            action: Action::Update,
            scope: Scope::None,
            reason: "restored from an old dump".into(),
            expires_at: None,
        };
        repo.inner
            .upsert_user_override(&deny, "restore")
            .await
            .expect("the lockout");
        let (status, text) = guarded(
            &repo,
            Fixed::founder_only(),
            Method::DELETE,
            "/api/policy/user-overrides/ov-lockout",
            None,
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "the repair: {text}");
    }

    /// A read the guard cannot trust is a refusal, never a pass: the
    /// people service down leaves the write unjudged, so unmade.
    #[tokio::test]
    async fn a_dark_source_refuses_the_write_and_names_it() {
        let repo = repo(vec![]).await;
        let dark = Fixed {
            roster: Err("GET /api/people: connection refused".into()),
            ..Fixed::founder_only()
        };
        let clerk = PolicyRule::new("clerk", Resource::job(), Action::Read, Scope::Team);
        let (status, text) = guarded(
            &repo,
            dark,
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": clerk})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert!(text.contains("connection refused"), "{text}");
        assert_eq!(repo.writes(), vec![]);
    }

    /// Break-glass, the recovery of last resort, restores a shipped rule
    /// with every guard source dark — it needs none of them — and its
    /// retirement of an override is still guarded.
    #[tokio::test]
    async fn break_glass_restores_without_the_guard_and_retires_under_it() {
        let repo = repo(vec![]).await;
        let shipped = default_rules()
            .into_iter()
            .find(|r| r.id == "platform-admin:policy-rule:update")
            .expect("core ships the operator's policy update");
        repo.inner
            .upsert_rule(
                &PolicyRule {
                    scope: Scope::None,
                    ..shipped.clone()
                },
                "emp-mistake",
            )
            .await
            .expect("break it");
        let key = user("emp-oncall", "break-glass");
        let all_dark = Fixed {
            roster: Err("down".into()),
            keys: Err("down".into()),
            workflows: Err("down".into()),
            ..Fixed::all_dark()
        };
        let uri = format!("/api/policy/rules/{}", shipped.id);
        let body = serde_json::json!({"rule": shipped});
        let (status, text) = guarded(&repo, all_dark, Method::PUT, &uri, Some(&body), &key).await;
        assert_eq!(status, StatusCode::OK, "{text}");

        let dark = Fixed {
            roster: Err("down".into()),
            ..Fixed::founder_only()
        };
        let (status, text) = guarded(
            &repo,
            dark,
            Method::DELETE,
            &format!("/api/policy/user-overrides/{SEEDED_OVERRIDE}"),
            None,
            &key,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "guarded, so unjudgeable: {text}"
        );
        assert_eq!(repo.writes().len(), 1, "{:?}", repo.writes());
    }

    /// Review 782257de, B1: retiring a deny override takes no one's hold,
    /// so it needs no read — with every guard source dark, the founder
    /// lifts their own lockout and break-glass lifts another, both 204.
    #[tokio::test]
    async fn retiring_a_deny_with_every_source_dark_goes_for_the_founder_and_break_glass() {
        let repo = repo(vec![]).await;
        for (id, who) in [("ov-lockout", "emp-founder"), ("ov-other", "emp-other")] {
            repo.inner
                .upsert_user_override(
                    &UserOverride {
                        id: id.into(),
                        ..grant(who, Resource::policy_rule(), Action::Update, Scope::None)
                    },
                    "restore",
                )
                .await
                .expect("the deny");
        }
        for (id, caller) in [
            ("ov-lockout", founder()),
            ("ov-other", user("emp-oncall", "break-glass")),
        ] {
            let (status, text) = guarded(
                &repo,
                Fixed::all_dark(),
                Method::DELETE,
                &format!("/api/policy/user-overrides/{id}"),
                None,
                &caller,
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{caller}: {text}");
        }
        assert_eq!(repo.writes().len(), 2, "{:?}", repo.writes());
    }

    /// Review 782257de, B1, the reviewer's reproduction: a deny on the
    /// guard's own reader for `read workflow` makes `/api/workflows`
    /// answer 403, so every guarded write reads dark. Its retirement
    /// still goes — 204 for the founder — and the door no longer accepts
    /// that override in the first place: 409, naming why.
    #[tokio::test]
    async fn a_deny_on_the_guards_reader_is_refused_and_one_already_there_is_retired() {
        use crate::coverage::COVERAGE_READER_ID;
        let repo = repo(vec![]).await;
        let blinding = UserOverride {
            id: "ov-blind".into(),
            ..grant(
                COVERAGE_READER_ID,
                Resource::workflow(),
                Action::Read,
                Scope::None,
            )
        };
        let (status, text) = guarded(
            &repo,
            Fixed::founder_only(),
            Method::POST,
            "/api/policy/user-overrides",
            Some(&serde_json::json!({"override": blinding})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{text}");
        assert!(text.contains(COVERAGE_READER_ID), "{text}");
        assert!(text.contains("guard"), "says why: {text}");
        assert_eq!(repo.writes(), vec![]);

        // Already in the table by a route no door judges.
        repo.inner
            .upsert_user_override(&blinding, "restore")
            .await
            .expect("the blinding deny");
        let blinded = Fixed {
            workflows: Err("GET /api/workflows answered 403 Forbidden".into()),
            ..Fixed::founder_only()
        };
        // Every other guarded write reads dark, as the reviewer found.
        let clerk = PolicyRule::new("clerk", Resource::job(), Action::Read, Scope::Team);
        let (status, _) = guarded(
            &repo,
            blinded,
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": clerk})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let blinded = Fixed {
            workflows: Err("GET /api/workflows answered 403 Forbidden".into()),
            ..Fixed::founder_only()
        };
        let (status, text) = guarded(
            &repo,
            blinded,
            Method::DELETE,
            "/api/policy/user-overrides/ov-blind",
            None,
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "the repair: {text}");
    }

    /// Review 782257de, N1, at the door: an empty roster is blind — a
    /// narrowing is refused 503 naming the roster — while the new rules a
    /// fresh instance's tenant publish posts still go.
    #[tokio::test]
    async fn an_empty_roster_refuses_a_narrowing_and_passes_a_new_rule() {
        let repo = repo(vec![]).await;
        let empty = || Fixed {
            roster: Ok(vec![]),
            ..Fixed::all_dark()
        };
        let own = "platform-admin:policy-rule:update";
        let narrowed = PolicyRule::new(
            "platform-admin",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        let (status, text) = guarded(
            &repo,
            empty(),
            Method::PUT,
            &format!("/api/policy/rules/{own}"),
            Some(&serde_json::json!({"rule": narrowed})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert!(text.contains("roster"), "{text}");
        let fresh = PolicyRule::new("ceo", Resource::job(), Action::Read, Scope::All);
        let (status, text) = guarded(
            &repo,
            empty(),
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": fresh})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
    }

    /// A caller with no policy write at all is refused before the guard
    /// sends a read to another service: every source here would fail the
    /// test if it were read.
    #[tokio::test]
    async fn a_caller_without_policy_authority_costs_no_guard_read() {
        let repo = repo(vec![]).await;
        let unread = Fixed {
            roster: Err("read for a caller the judge refuses".into()),
            ..Fixed::founder_only()
        };
        let clerk = PolicyRule::new("clerk", Resource::job(), Action::Read, Scope::Team);
        let (status, text) = guarded(
            &repo,
            unread,
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": clerk})),
            &user("emp-audit", "audit-readonly"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert!(!text.contains("read for a caller"), "{text}");
    }

    #[tokio::test]
    async fn a_rule_write_cannot_create_an_intermediate_expiry_gap() {
        for (deny_hours, expected) in [(2, StatusCode::CONFLICT), (1, StatusCode::OK)] {
            let repo = repo(vec![PolicyRule::new(
                "second-holder",
                Resource::policy_rule(),
                Action::Update,
                Scope::All,
            )])
            .await;
            let now = chrono::Utc::now();
            let mut founder_grant = grant(
                "emp-founder",
                Resource::policy_rule(),
                Action::Update,
                Scope::All,
            );
            founder_grant.expires_at = Some(now + chrono::Duration::hours(1));
            let mut second_deny = grant(
                "emp-second",
                Resource::policy_rule(),
                Action::Update,
                Scope::None,
            );
            second_deny.expires_at = Some(now + chrono::Duration::hours(deny_hours));
            repo.inner
                .upsert_user_override(&founder_grant, "fixture")
                .await
                .unwrap();
            repo.inner
                .upsert_user_override(&second_deny, "fixture")
                .await
                .unwrap();
            let mut sources = Fixed::founder_and_delegate();
            let person = &mut sources.roster.as_mut().unwrap()[1];
            person.id = "emp-second".into();
            person.role = Some("second-holder".into());
            sources.keys.as_mut().unwrap()[1].employee_id = "emp-second".into();
            let before = snapshot(&repo).await;
            let narrowed = PolicyRule::new(
                "platform-admin",
                Resource::policy_rule(),
                Action::Update,
                Scope::None,
            );
            let (status, text) = guarded(
                &repo,
                sources,
                Method::PUT,
                "/api/policy/rules/platform-admin:policy-rule:update",
                Some(&serde_json::json!({"rule": narrowed})),
                &founder(),
            )
            .await;
            assert_eq!(status, expected, "{text}");
            if expected == StatusCode::CONFLICT {
                assert!(text.contains("policy:update:policy-rule"), "{text}");
                assert!(
                    text.contains(&founder_grant.expires_at.unwrap().to_rfc3339()),
                    "{text}"
                );
                assert!(text.contains("emp-founder"), "{text}");
                assert_eq!(snapshot(&repo).await, before);
                assert!(repo.writes().is_empty());
            } else {
                assert_eq!(
                    repo.writes(),
                    vec![("rule.upsert".into(), "emp-founder".into())]
                );
                assert_eq!(
                    repo.inner
                        .rule_for("platform-admin:policy-rule:update")
                        .await
                        .unwrap()
                        .unwrap()
                        .scope,
                    Scope::None
                );
            }
            assert_eq!(
                repo.inner.list_user_overrides("emp-founder").await.unwrap(),
                vec![founder_grant]
            );
            assert_eq!(
                repo.inner.list_user_overrides("emp-second").await.unwrap(),
                vec![second_deny]
            );
        }
    }

    /// Table's live-snapshot contract also applies to the submitted row:
    /// an expired deny must not enter the future-expiry sweep and turn an
    /// ordinary write into a refusal (review of the temporal repair).
    #[tokio::test]
    async fn an_already_expired_override_does_not_create_a_future_refusal() {
        let repo = repo(vec![]).await;
        let before = snapshot(&repo).await;
        let mut expired = grant(
            "emp-founder",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        expired.expires_at = Some(chrono::Utc::now() - chrono::Duration::hours(1));
        let (status, text) = guarded(
            &repo,
            Fixed::founder_only(),
            Method::POST,
            "/api/policy/user-overrides",
            Some(&serde_json::json!({"override": expired})),
            &founder(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(snapshot(&repo).await, before);
        assert_eq!(
            repo.writes(),
            vec![("override.upsert".into(), "emp-founder".into())]
        );
        assert!(
            repo.inner
                .list_user_overrides("emp-founder")
                .await
                .unwrap()
                .is_empty()
        );
        let stored: UserOverride = serde_json::from_str(&text).unwrap();
        assert_eq!(stored.expires_at, expired.expires_at);
        assert_eq!(
            repo.inner
                .user_override(&stored.id)
                .await
                .unwrap()
                .unwrap()
                .expires_at,
            expired.expires_at
        );
    }

    // ----- row D's enforce flip (design b08725c2; checklist F3 of review
    // 1c2860f4): what the landed guard keeps, and what it does not --------

    /// A router with the guard's sources AND a named check mode: the two
    /// halves checklist F3 joins.
    fn guarded_app_in(repo: &Arc<Recording>, mode: &Arc<CheckMode>) -> Router {
        router(PolicyApiState {
            repo: repo.clone(),
            engine: Arc::new(PolicyEngine::new(repo.clone())),
            sources: Arc::new(Fixed::founder_only()),
            check_mode: Arc::clone(mode),
        })
    }

    async fn service_check(repo: &Arc<Recording>, mode: &Arc<CheckMode>, svc: &str) -> StatusCode {
        let service = serde_json::to_string(&User::service(svc)).expect("identity");
        ask_via(
            guarded_app_in(repo, mode),
            Method::POST,
            "/api/policy/check",
            Some(&check_about("emp-cover", "reviewer")),
            Some(&service),
        )
        .await
        .0
    }

    /// CHECKLIST F3, THE RULE HALF. Under `enforce` every service's every
    /// check hangs on ONE rule, `platform-admin:policy-rule:read` (each
    /// signs as `automation:<svc>` at platform-admin). Retiring or
    /// narrowing it is refused at every rule door by the door's own
    /// guard for that rule (`crate::service_read`, backlog 0028804f) — so
    /// the one edit that would 503 every door of every service at once
    /// cannot be written, and a service check is still answered after
    /// each attempt.
    ///
    /// CORRECTED 2026-10-08 (review 1a73d5ce, F1). This doc said the
    /// lockout guard (G1, 47aed706 car 3) refused it, "because it is also
    /// the founder's own Read on the table". That was true only of a
    /// ONE-READER roster, which is this test's: G1 refuses a write that
    /// takes a control from its last real person, so once the read had a
    /// second route — an override on the founder, or a second real
    /// person reading at `audit-readonly` — G1 passed the retirement and
    /// every narrowing, and every service check answered 403. The
    /// refusal no longer rests on the roster; the rosters G1 passed are
    /// held by `no_rule_write_leaves_the_service_read_anything_but_active_at_scope_all`
    /// and `an_override_on_the_founder_does_not_unlock_the_service_read`.
    #[tokio::test]
    async fn under_enforce_the_guard_keeps_the_rule_every_service_check_hangs_on() {
        let repo = repo(vec![]).await;
        let mode = CheckMode::fixed(Mode::Enforce);
        let own = "platform-admin:policy-rule:read";
        let narrowed = PolicyRule::new(
            "platform-admin",
            Resource::policy_rule(),
            Action::Read,
            Scope::None,
        );
        for (method, uri, body) in [
            (Method::DELETE, format!("/api/policy/rules/{own}"), None),
            (
                Method::PUT,
                format!("/api/policy/rules/{own}"),
                Some(serde_json::json!({"rule": narrowed})),
            ),
            (
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": narrowed})),
            ),
        ] {
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                method.clone(),
                &uri,
                body.as_ref(),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{method} {uri}: {text}");
            assert!(text.contains(own), "names the rule: {text}");
            assert_eq!(
                service_check(&repo, &mode, "jobs").await,
                StatusCode::OK,
                "{method} {uri}"
            );
        }
        assert_eq!(repo.writes(), vec![], "no refused write reaches the table");
    }

    /// CHECKLIST F3, THE HALF G1 DID NOT CLOSE, CLOSED AT THE DOOR (review
    /// 4bbb0f93, F1). A scope-none override on ONE service's id for Read
    /// on `policy-rule` takes no control from a real person, so the
    /// lockout guard passes it — and under `enforce` it turns that
    /// service's every check into a 403, which its client reads as
    /// policy-unreachable: every door of that service 503 for everyone
    /// (`automation:people` stops passkey sign-in, `automation:jobs` the
    /// system of record). Any holder of policy authority at scope all
    /// could write it. The override door now refuses it 409, naming the
    /// service and why — for a deny and for any scope narrower than all,
    /// with or without an expiry — writes nothing, and the service's
    /// check is still answered.
    #[tokio::test]
    async fn an_override_narrowing_a_services_read_on_policy_rule_is_refused() {
        let repo = repo(vec![]).await;
        let mode = CheckMode::fixed(Mode::Enforce);
        let soon = chrono::Utc::now() + chrono::Duration::hours(1);
        let deny = grant(
            "automation:jobs",
            Resource::policy_rule(),
            Action::Read,
            Scope::None,
        );
        let narrowed = grant(
            "automation:people",
            Resource::policy_rule(),
            Action::Read,
            Scope::Team,
        );
        let brief = expiring(deny.clone(), soon);
        for ov in [deny, narrowed, brief] {
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                Method::POST,
                "/api/policy/user-overrides",
                Some(&serde_json::json!({"override": ov})),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{ov:?}: {text}");
            assert!(text.contains(&ov.user_id), "names the service: {text}");
            assert!(text.contains("policy check"), "says why: {text}");
        }
        assert_eq!(repo.writes(), vec![], "no refused write reaches the table");
        for svc in ["jobs", "people"] {
            assert_eq!(service_check(&repo, &mode, svc).await, StatusCode::OK);
        }
    }

    /// THE CONTROL: the refusal is that one triple on a service id and
    /// nothing wider. The founder still writes every other override — the
    /// same triple at scope all (it narrows nothing), another resource or
    /// another action on a service id, and a deny of Read on
    /// `policy-rule` for a person, which is how a person's read of the
    /// table is taken away.
    #[tokio::test]
    async fn every_other_override_on_a_service_or_on_policy_read_is_still_written() {
        let repo = repo(vec![]).await;
        let mode = CheckMode::fixed(Mode::Enforce);
        for (n, ov) in [
            grant(
                "automation:jobs",
                Resource::policy_rule(),
                Action::Read,
                Scope::All,
            ),
            grant(
                "automation:jobs",
                Resource::ledger(),
                Action::Read,
                Scope::None,
            ),
            grant(
                "automation:jobs",
                Resource::policy_rule(),
                Action::Update,
                Scope::None,
            ),
            grant(
                "emp-cover",
                Resource::policy_rule(),
                Action::Read,
                Scope::None,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let ov = UserOverride {
                id: format!("ov-control-{n}"),
                ..ov
            };
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                Method::POST,
                "/api/policy/user-overrides",
                Some(&serde_json::json!({"override": ov})),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{ov:?}: {text}");
        }
        assert_eq!(service_check(&repo, &mode, "jobs").await, StatusCode::OK);
    }

    /// ONE ALREADY IN THE TABLE — by a route no door judges, or written
    /// before the door refused it — still stops that service under
    /// `enforce`, and only that service; it is bounded and repaired as
    /// before: the mode word is one way back, and retiring the deny needs
    /// no read (`retires_a_deny`), so the founder retires it through the
    /// policy door while the service is dark.
    #[tokio::test]
    async fn under_enforce_a_deny_already_on_a_service_id_stops_that_service_until_it_is_retired() {
        let repo = repo(vec![]).await;
        let mode = CheckMode::fixed(Mode::Enforce);
        let deny = UserOverride {
            id: "ov-svc".into(),
            reason: "a mistake".into(),
            ..grant(
                "automation:jobs",
                Resource::policy_rule(),
                Action::Read,
                Scope::None,
            )
        };
        repo.inner
            .upsert_user_override(&deny, "seed")
            .await
            .expect("seed the deny past the door");
        assert_eq!(
            service_check(&repo, &mode, "jobs").await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            service_check(&repo, &mode, "people").await,
            StatusCode::OK,
            "one service, not the estate"
        );
        assert_eq!(
            service_check(&repo, &CheckMode::fixed(Mode::Report), "jobs").await,
            StatusCode::OK,
            "the mode word is one way back"
        );
        let (status, text) = ask_via(
            guarded_app_in(&repo, &mode),
            Method::DELETE,
            "/api/policy/user-overrides/ov-svc",
            None,
            Some(&founder()),
        )
        .await;
        assert!(
            status.is_success(),
            "retiring the deny is the other: {text}"
        );
        assert_eq!(service_check(&repo, &mode, "jobs").await, StatusCode::OK);
    }

    /// THE ROLLBACK, REHEARSED as far as a tree can take it: the word in
    /// the mounted file is the whole road. One router, never rebuilt — no
    /// restart — over a switch reading a real file the way the service's
    /// re-read does (`read_mode`, then `observe`). `enforce` in the file
    /// refuses both open arms and names that file; `report` written over
    /// it answers both on the next reading, and the tally begins again so
    /// the refusals of the misfire are not carried into the next window.
    /// What the tree cannot rehearse is the hop before it — kubectl to
    /// the ConfigMap, kubelet to the mount — which is the manifest's.
    #[tokio::test]
    async fn the_word_report_in_the_mode_file_is_the_whole_way_back_from_enforce() {
        use boss_core::machine_gate::{ModeSwitch, read_mode};
        let dir = boss_testing::scratch_dir("policy-check-rollback");
        let file = dir.join("policy-check");
        std::fs::write(&file, "enforce\n").expect("the mounted word");
        let switch = Arc::new(ModeSwitch::new(
            check_mode::SWITCH,
            &file,
            read_mode(&file, check_mode::SWITCH),
        ));
        let mode = Arc::new(CheckMode::over(Arc::clone(&switch)));
        for (arm, status, text) in the_open_arms(&mode).await {
            assert_eq!(status, StatusCode::FORBIDDEN, "{arm}: {text}");
            assert!(
                text.contains(&file.display().to_string()),
                "the refusal names the way back: {text}"
            );
        }
        assert_eq!(mode.refusals().rows.len(), 2);

        std::fs::write(&file, "report\n").expect("the rollback");
        assert!(
            switch.observe(read_mode(&file, check_mode::SWITCH)),
            "the next reading moves the mode"
        );
        for (arm, status, text) in the_open_arms(&mode).await {
            assert_eq!(status, StatusCode::OK, "{arm}: {text}");
        }
        let after = mode.refusals();
        assert_eq!(after.mode, Mode::Report);
        assert_eq!(
            after.rows.len(),
            2,
            "only the two would-refuse checks made since the move: {after:?}"
        );
        assert!(after.rows.iter().all(|row| row.count == 1), "{after:?}");

        // An emptied or mistyped word is never `enforce` again, and never
        // silently `off`: unreadable is `report`, said with its reason.
        std::fs::write(&file, "reprot\n").expect("a typo under pressure");
        let (typo, why) = read_mode(&file, check_mode::SWITCH);
        assert_eq!(typo, Mode::Report);
        assert!(why.is_some(), "and it says so");
    }

    // ----- the service read, held at the rule doors (backlog 0028804f;
    // review 1a73d5ce, F1) -------------------------------------------------
    //
    // Every service signs its policy checks at ONE role and is answered on
    // ONE rule. G1 keeps that rule only while retiring it would take the
    // read from its LAST REAL PERSON, so a second route to the read — an
    // override on the founder, a second reader at another role — unlocked
    // it. These are the reviewer's two reproduced sequences, kept as the
    // red tests the refusal was built against.

    /// The rule every service check is answered on, spelled out so a test
    /// cannot inherit a wrong id from the code it tests.
    const SERVICE_READ: &str = "platform-admin:policy-rule:read";

    /// The founder and one more real person with a bound key.
    fn founder_and(id: &str, role: &str) -> Fixed {
        use boss_policy_client::coverage::{Key, Person};
        let person = |id: &str, role: &str| Person {
            id: id.into(),
            role: Some(role.into()),
            active: true,
            hire_date: None,
        };
        let key = |id: &str| Key {
            employee_id: id.into(),
            access_tier: boss_policy_client::types::AccessTier::User,
        };
        let mut me = Fixed::founder_only();
        me.roster = Ok(vec![
            person("emp-founder", "platform-admin"),
            person(id, role),
        ]);
        me.keys = Ok(vec![key("emp-founder"), key(id)]);
        me
    }

    fn guarded_over(repo: &Arc<Recording>, mode: &Arc<CheckMode>, sources: Fixed) -> Router {
        router(PolicyApiState {
            repo: repo.clone(),
            engine: Arc::new(PolicyEngine::new(repo.clone())),
            sources: Arc::new(sources),
            check_mode: Arc::clone(mode),
        })
    }

    /// The service read as the write would leave it.
    fn service_read(scope: Scope, active: bool) -> PolicyRule {
        PolicyRule {
            active,
            ..PolicyRule::new(
                "platform-admin",
                Resource::policy_rule(),
                Action::Read,
                scope,
            )
        }
    }

    /// Every write that leaves the service read anything but active at
    /// scope all: the retirement, each narrower scope through each of the
    /// two upsert doors, and the rule written inactive at scope all.
    fn service_read_narrowings() -> Vec<(String, Method, String, Option<serde_json::Value>)> {
        let own = format!("/api/policy/rules/{SERVICE_READ}");
        let mut shapes = vec![("DELETE".to_string(), Method::DELETE, own.clone(), None)];
        for scope in [
            Scope::None,
            Scope::Self_,
            Scope::Territory,
            Scope::Team,
            Scope::Department("platform".into()),
        ] {
            let body = serde_json::json!({"rule": service_read(scope.clone(), true)});
            let named = scope.to_db_string();
            shapes.push((
                format!("PUT {named}"),
                Method::PUT,
                own.clone(),
                Some(body.clone()),
            ));
            shapes.push((
                format!("POST {named}"),
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(body),
            ));
        }
        for scope in [Scope::All, Scope::None] {
            let body = serde_json::json!({"rule": service_read(scope.clone(), false)});
            let named = scope.to_db_string();
            shapes.push((
                format!("PUT inactive {named}"),
                Method::PUT,
                own.clone(),
                Some(body.clone()),
            ));
            shapes.push((
                format!("POST inactive {named}"),
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(body),
            ));
        }
        shapes
    }

    /// Every service check is still answered, judged under `enforce`
    /// whatever mode the write was made in: the rule state a write leaves
    /// is the one the mode word would meet the moment it flips.
    async fn every_service_is_still_answered(repo: &Arc<Recording>, why: &str) {
        let enforce = CheckMode::fixed(Mode::Enforce);
        for svc in ["jobs", "people", "gateway"] {
            assert_eq!(
                service_check(repo, &enforce, svc).await,
                StatusCode::OK,
                "{why}: automation:{svc}"
            );
        }
    }

    /// REPRODUCED SEQUENCE (b) of review 1a73d5ce, F1: a second real
    /// person who reads the table another way (`audit-readonly` holds the
    /// read by shipped default) satisfied G1's last-real-person test, so
    /// DELETE answered 204 and each narrowing 200, and every service
    /// check 403. Refused 409 at both rule doors, in EVERY mode — the
    /// state would lock the estate out the moment the word flipped — with
    /// nothing written, for every roster: the one G1 already refused
    /// (founder alone, two platform-admins) and the ones it passed.
    #[tokio::test]
    async fn no_rule_write_leaves_the_service_read_anything_but_active_at_scope_all() {
        for mode in [Mode::Off, Mode::Report, Mode::Enforce] {
            for (roster, sources) in [
                (
                    "founder + audit-readonly reader",
                    (|| founder_and("emp-auditor", "audit-readonly")) as fn() -> Fixed,
                ),
                ("founder only", Fixed::founder_only),
                ("two platform-admins", || {
                    founder_and("emp-two", "platform-admin")
                }),
            ] {
                for (shape, method, uri, body) in service_read_narrowings() {
                    let what = format!("{mode:?} | {roster} | {shape}");
                    let repo = repo(vec![]).await;
                    let mode = CheckMode::fixed(mode);
                    let (status, text) = ask_via(
                        guarded_over(&repo, &mode, sources()),
                        method,
                        &uri,
                        body.as_ref(),
                        Some(&founder()),
                    )
                    .await;
                    assert_eq!(status, StatusCode::CONFLICT, "{what}: {text}");
                    assert!(text.contains(SERVICE_READ), "{what} names the rule: {text}");
                    assert_eq!(repo.writes(), vec![], "{what}: nothing is written");
                    assert_eq!(
                        repo.rule_for(SERVICE_READ).await.expect("read"),
                        Some(service_read(Scope::All, true)),
                        "{what}: the row is as it was"
                    );
                    every_service_is_still_answered(&repo, &what).await;
                }
            }
        }
    }

    /// REPRODUCED SEQUENCE (a): the founder, alone on the roster, first
    /// gives THEMSELVES the read by an override (201 — a grant, which
    /// narrows no one), and is then no longer the rule's last real
    /// holder, so G1 passed the retirement (204) and every service check
    /// answered 403. Two writes by any holder of policy authority. The
    /// override is still written; the retirement and every narrowing
    /// after it are refused.
    #[tokio::test]
    async fn an_override_on_the_founder_does_not_unlock_the_service_read() {
        for (shape, method, uri, body) in service_read_narrowings() {
            let repo = repo(vec![]).await;
            let mode = CheckMode::fixed(Mode::Enforce);
            let own = grant(
                "emp-founder",
                Resource::policy_rule(),
                Action::Read,
                Scope::All,
            );
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                Method::POST,
                "/api/policy/user-overrides",
                Some(&serde_json::json!({"override": own})),
                Some(&founder()),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::CREATED,
                "the override is a grant: {text}"
            );
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                method,
                &uri,
                body.as_ref(),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{shape}: {text}");
            assert_eq!(
                repo.writes(),
                vec![("override.upsert".to_string(), "emp-founder".to_string())],
                "{shape}: only the override was written"
            );
            every_service_is_still_answered(&repo, &shape).await;
        }
    }

    /// THE REFUSAL OWES NOTHING TO ANOTHER SERVICE. With the roster, the
    /// passkeys and the workflows all dark — which is what they ARE once
    /// the people and jobs APIs cannot ask policy — every narrowing is
    /// still refused 409 by the row alone, not 503 by a guard that could
    /// not read.
    #[tokio::test]
    async fn the_service_read_is_kept_with_every_source_dark() {
        for (shape, method, uri, body) in service_read_narrowings() {
            let repo = repo(vec![]).await;
            let mode = CheckMode::fixed(Mode::Enforce);
            let (status, text) = ask_via(
                guarded_over(&repo, &mode, Fixed::all_dark()),
                method,
                &uri,
                body.as_ref(),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{shape}: {text}");
            assert_eq!(repo.writes(), vec![], "{shape}");
        }
    }

    /// A CALLER WHO MAY NOT MAKE THE WRITE IS TOLD 403, AS BEFORE, and
    /// never learns of this refusal: the read-only auditor, a signed
    /// caller with no policy authority, a request with no identity, and
    /// break-glass — whose one rule write restores a shipped rule
    /// exactly, which a narrowing is not.
    #[tokio::test]
    async fn a_caller_without_the_authority_is_refused_403_not_409() {
        for (who, caller) in [
            ("auditor", Some(user("emp-auditor", "audit-readonly"))),
            ("no authority", Some(user("emp-nobody", "reviewer"))),
            ("break-glass", Some(user("emp-founder", "break-glass"))),
            ("unsigned", None),
        ] {
            for (shape, method, uri, body) in service_read_narrowings() {
                let repo = repo(vec![]).await;
                let mode = CheckMode::fixed(Mode::Enforce);
                let (status, text) = ask_via(
                    guarded_app_in(&repo, &mode),
                    method,
                    &uri,
                    body.as_ref(),
                    caller.as_deref(),
                )
                .await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{who} | {shape}: {text}");
                assert!(
                    !text.contains("stays active"),
                    "{who} | {shape} is not told of the guard: {text}"
                );
                assert_eq!(repo.writes(), vec![], "{who} | {shape}");
            }
        }
    }

    /// THE GUARD IS THAT ONE ROW AND NOTHING WIDER. The rule written
    /// exactly as it stands is an ordinary update; any other rule on
    /// `policy-rule`, for platform-admin or for another role, is judged
    /// as it always was; and a retirement of a rule that is not there is
    /// the 404 it always was.
    #[tokio::test]
    async fn every_other_rule_write_is_judged_as_before() {
        let mode = CheckMode::fixed(Mode::Enforce);
        // The rule exactly as shipped, through both upsert doors.
        let kept = serde_json::json!({"rule": service_read(Scope::All, true)});
        for (method, uri) in [
            (Method::PUT, format!("/api/policy/rules/{SERVICE_READ}")),
            (Method::POST, "/api/policy/rules".to_string()),
        ] {
            let repo = repo(vec![]).await;
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                method,
                &uri,
                Some(&kept),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{uri}: {text}");
            every_service_is_still_answered(&repo, &uri).await;
        }
        // Another role's read of the table: narrowed and retired freely
        // (the founder still holds the read, so G1 has nothing to say).
        let repo = repo(vec![]).await;
        let other = "audit-readonly:policy-rule:read";
        let narrowed = PolicyRule::new(
            "audit-readonly",
            Resource::policy_rule(),
            Action::Read,
            Scope::None,
        );
        let (status, text) = ask_via(
            guarded_app_in(&repo, &mode),
            Method::PUT,
            &format!("/api/policy/rules/{other}"),
            Some(&serde_json::json!({"rule": narrowed})),
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let (status, text) = ask_via(
            guarded_app_in(&repo, &mode),
            Method::DELETE,
            &format!("/api/policy/rules/{other}"),
            None,
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
        every_service_is_still_answered(&repo, other).await;
        // The rule missing altogether: its retirement is NotFound.
        let without = Arc::new(Recording {
            inner: InMemoryPolicy::with_rules(
                default_rules().into_iter().filter(|r| r.id != SERVICE_READ),
            ),
            writes: Mutex::default(),
            lost_race: Mutex::default(),
            queued: Mutex::default(),
        });
        let (status, text) = ask_via(
            guarded_app_in(&without, &mode),
            Method::DELETE,
            &format!("/api/policy/rules/{SERVICE_READ}"),
            None,
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    }

    /// (c) NO OTHER SPELLING OF THE RULE REACHES A SERVICE'S READ. The
    /// engine finds a rule only by the id derived from the caller's role
    /// and the pair, reads `active` and `scope` off that one row, and
    /// knows no deny but scope none on it, no expiry and no precedence
    /// between rows. So a near-miss role or resource is ANOTHER row,
    /// written and inert; a body whose id is this rule's but whose role
    /// or pair is not is malformed (422); and a body with a field left
    /// out is not a rule (422) — the row an upsert leaves is the body,
    /// whole, so there is no omitted field for the guard to miss.
    #[tokio::test]
    async fn no_other_spelling_of_the_rule_narrows_a_services_read() {
        let mode = CheckMode::fixed(Mode::Enforce);
        // Near misses: each derives another id, is written, and is inert.
        for (role, resource) in [
            ("Platform-Admin", "policy-rule"),
            ("platform-admin ", "policy-rule"),
            (" platform-admin", "policy-rule"),
            ("platform-admin", "policy-rule "),
            ("platform-admin", "Policy-Rule"),
            ("platform_admin", "policy-rule"),
        ] {
            let repo = repo(vec![]).await;
            let near = PolicyRule::new(role, Resource::new(resource), Action::Read, Scope::None);
            assert_ne!(near.id, SERVICE_READ);
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                Method::POST,
                "/api/policy/rules",
                Some(&serde_json::json!({"rule": near})),
                Some(&founder()),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{role:?} {resource:?}: {text}");
            every_service_is_still_answered(&repo, &near.id).await;
        }
        // This rule's id on another role or pair, a path that names
        // another rule, and a body with a field left out or nulled.
        let disguised = PolicyRule {
            id: SERVICE_READ.to_string(),
            ..PolicyRule::new("reviewer", Resource::job(), Action::Read, Scope::None)
        };
        let whole = serde_json::json!({"rule": service_read(Scope::All, true)});
        let mut malformed = vec![
            (
                Method::POST,
                "/api/policy/rules".to_string(),
                serde_json::json!({"rule": disguised}),
            ),
            (
                Method::PUT,
                "/api/policy/rules/reviewer:job:read".to_string(),
                serde_json::json!({"rule": service_read(Scope::None, true)}),
            ),
        ];
        for field in ["active", "scope", "role", "resource", "action", "id"] {
            let mut left_out = whole.clone();
            left_out["rule"]
                .as_object_mut()
                .expect("a rule")
                .remove(field);
            let mut nulled = whole.clone();
            nulled["rule"][field] = serde_json::Value::Null;
            for body in [left_out, nulled] {
                malformed.push((
                    Method::PUT,
                    format!("/api/policy/rules/{SERVICE_READ}"),
                    body.clone(),
                ));
                malformed.push((Method::POST, "/api/policy/rules".to_string(), body));
            }
        }
        for (method, uri, body) in malformed {
            let repo = repo(vec![]).await;
            let (status, text) = ask_via(
                guarded_app_in(&repo, &mode),
                method.clone(),
                &uri,
                Some(&body),
                Some(&founder()),
            )
            .await;
            // 422 from the door or the extractor; a JSON null where a
            // scope belongs is the extractor's 400. Either way, no rule.
            assert!(
                status == StatusCode::UNPROCESSABLE_ENTITY || status == StatusCode::BAD_REQUEST,
                "{method} {uri} {body}: {status} {text}"
            );
            assert_eq!(repo.writes(), vec![], "{method} {uri} {body}");
            every_service_is_still_answered(&repo, &uri).await;
        }
    }

    /// The request the refusal names as the restore, read out of its
    /// text: `POST /api/policy/rules <json>`.
    fn restore_named_by(refusal: &str) -> serde_json::Value {
        let at = refusal
            .find("restore it with POST /api/policy/rules ")
            .unwrap_or_else(|| panic!("the refusal names no restore: {refusal}"));
        let json = &refusal[at + "restore it with POST /api/policy/rules ".len()..];
        serde_json::Deserializer::from_str(json)
            .into_iter::<serde_json::Value>()
            .next()
            .expect("a request body")
            .expect("which parses")
    }

    /// THE WAY OUT IS REQUESTS, AND EACH ONE WORKS. The refusal names
    /// three: deny the read on ONE person by an override, grant it to
    /// another role by a rule, and — if the rule is ever found in
    /// another state — the restore. The first two are sent as the text
    /// spells them and are written; neither touches a service's read.
    #[tokio::test]
    async fn the_way_out_the_refusal_names_is_written() {
        let repo = repo(vec![]).await;
        let mode = CheckMode::fixed(Mode::Enforce);
        let two = || founder_and("emp-two", "platform-admin");
        let (status, refusal) = ask_via(
            guarded_over(&repo, &mode, two()),
            Method::DELETE,
            &format!("/api/policy/rules/{SERVICE_READ}"),
            None,
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
        assert!(
            refusal.contains(
                "POST /api/policy/user-overrides {\"override\":{\"id\":\"<a new id>\",\
                 \"user_id\":\"<the person>\",\"resource\":\"policy-rule\",\"action\":\"read\",\
                 \"scope\":\"none\",\"reason\":\"<why>\",\"expires_at\":null}}"
            ),
            "{refusal}"
        );
        // Take the read from one person: the override the text spells.
        let deny = serde_json::json!({"override": {
            "id": "ov-take-the-read", "user_id": "emp-two", "resource": "policy-rule",
            "action": "read", "scope": "none", "reason": "moved teams", "expires_at": null,
        }});
        let (status, text) = ask_via(
            guarded_over(&repo, &mode, two()),
            Method::POST,
            "/api/policy/user-overrides",
            Some(&deny),
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        // Give it to another role: a rule for that role.
        let grant = PolicyRule::new(
            "rule-drafter",
            Resource::policy_rule(),
            Action::Read,
            Scope::All,
        );
        let (status, text) = ask_via(
            guarded_over(&repo, &mode, two()),
            Method::POST,
            "/api/policy/rules",
            Some(&serde_json::json!({"rule": grant})),
            Some(&founder()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        every_service_is_still_answered(&repo, "after both").await;
        assert_eq!(
            restore_named_by(&refusal),
            serde_json::json!({"rule": service_read(Scope::All, true)})
        );
    }

    /// THE RESTORE WORKS WHEN IT IS NEEDED — which is when every other
    /// service is dark. A row narrowed past the door (residue from
    /// before this guard, or a hand edit of the table) refuses every
    /// service's check under `enforce`, so the people and jobs APIs
    /// cannot ask policy and the lockout guard's roster, passkey and
    /// workflow reads all fail. The restore the refusal names is sent
    /// exactly as named, with every source dark, and is written: by the
    /// founder, and by break-glass. It reads nothing outside the policy
    /// table, because writing this rule as core ships it takes no one's
    /// hold.
    #[tokio::test]
    async fn the_restore_is_written_with_every_other_service_dark() {
        let restore = restore_named_by(&crate::service_read::refusal(&service_read(
            Scope::None,
            true,
        )));
        for residue in [
            service_read(Scope::None, true),
            service_read(Scope::Team, true),
            service_read(Scope::All, false),
        ] {
            for (who, caller) in [
                ("founder", founder()),
                ("break-glass", user("emp-founder", "break-glass")),
            ] {
                let what = format!("{who} restores {residue:?}");
                let repo = repo(vec![]).await;
                repo.inner
                    .upsert_rule(&residue, "emp-someone")
                    .await
                    .expect("seed the residue past the door");
                let enforce = CheckMode::fixed(Mode::Enforce);
                assert_eq!(
                    service_check(&repo, &enforce, "jobs").await,
                    StatusCode::FORBIDDEN,
                    "{what}: the lockout stands"
                );
                let (status, text) = ask_via(
                    guarded_over(&repo, &enforce, Fixed::all_dark()),
                    Method::POST,
                    "/api/policy/rules",
                    Some(&restore),
                    Some(&caller),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{what}: {text}");
                every_service_is_still_answered(&repo, &what).await;
            }
        }
    }

    // ----- a refused policy write is loud (review 1a73d5ce, F2) ----------

    use crate::refusals::fixtures::Kept;

    /// The doors as the service mounts them: with the announcer layered
    /// on, recording through `kept`.
    fn recorded_over(
        repo: &Arc<Recording>,
        mode: &Arc<CheckMode>,
        sources: Fixed,
        kept: &Arc<Kept>,
    ) -> Router {
        crate::refusals::recorded(guarded_over(repo, mode, sources), kept.clone())
    }

    /// EVERY REFUSAL AT A POLICY WRITE DOOR IS ONE EVENT, naming who
    /// asked, which door, which rule or override, the status and the
    /// refusal — the service-read guard's 409, the lockout guard's (G1)
    /// 409 at a rule door and at an override door, the override door's
    /// own refusal of an override on the guard's reader, and the 503 of a
    /// guard that could not read. And the caller's answer is exactly what
    /// it was without the announcer.
    #[tokio::test]
    async fn every_refused_policy_write_is_an_event_on_the_log() {
        let mode = CheckMode::fixed(Mode::Enforce);
        let own_update = PolicyRule::new(
            "platform-admin",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        let on_the_reader = grant(
            crate::coverage::COVERAGE_READER_ID,
            Resource::workflow(),
            Action::Read,
            Scope::None,
        );
        let own_deny = grant(
            "emp-founder",
            Resource::policy_rule(),
            Action::Update,
            Scope::None,
        );
        let cases: Vec<(
            &str,
            fn() -> Fixed,
            Method,
            String,
            Option<serde_json::Value>,
            StatusCode,
            &str,
            &str,
            String,
        )> = vec![
            (
                "the service read, retired",
                Fixed::founder_only,
                Method::DELETE,
                format!("/api/policy/rules/{SERVICE_READ}"),
                None,
                StatusCode::CONFLICT,
                "DELETE /api/policy/rules/{id}",
                "rule",
                SERVICE_READ.to_string(),
            ),
            (
                "the service read, narrowed by PUT",
                Fixed::founder_only,
                Method::PUT,
                format!("/api/policy/rules/{SERVICE_READ}"),
                Some(serde_json::json!({"rule": service_read(Scope::Team, true)})),
                StatusCode::CONFLICT,
                "PUT /api/policy/rules/{id}",
                "rule",
                SERVICE_READ.to_string(),
            ),
            (
                "the service read, written inactive by POST",
                Fixed::founder_only,
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": service_read(Scope::All, false)})),
                StatusCode::CONFLICT,
                "POST /api/policy/rules",
                "rule",
                SERVICE_READ.to_string(),
            ),
            (
                "G1 at a rule door",
                Fixed::founder_only,
                Method::PUT,
                format!("/api/policy/rules/{}", own_update.id),
                Some(serde_json::json!({"rule": own_update})),
                StatusCode::CONFLICT,
                "PUT /api/policy/rules/{id}",
                "rule",
                own_update.id.clone(),
            ),
            (
                "G1 at the rule retirement",
                Fixed::founder_only,
                Method::DELETE,
                format!("/api/policy/rules/{}", own_update.id),
                None,
                StatusCode::CONFLICT,
                "DELETE /api/policy/rules/{id}",
                "rule",
                own_update.id.clone(),
            ),
            (
                "G1 at the override door",
                Fixed::founder_only,
                Method::POST,
                "/api/policy/user-overrides".to_string(),
                Some(serde_json::json!({"override": own_deny})),
                StatusCode::CONFLICT,
                "POST /api/policy/user-overrides",
                "override",
                format!("{} (emp-founder update policy-rule)", own_deny.id),
            ),
            (
                "an override on the guard's reader",
                Fixed::founder_only,
                Method::POST,
                "/api/policy/user-overrides".to_string(),
                Some(serde_json::json!({"override": on_the_reader})),
                StatusCode::CONFLICT,
                "POST /api/policy/user-overrides",
                "override",
                format!(
                    "{} ({} read workflow)",
                    on_the_reader.id,
                    crate::coverage::COVERAGE_READER_ID
                ),
            ),
            (
                "a guard that cannot read",
                Fixed::all_dark,
                Method::DELETE,
                format!("/api/policy/rules/{}", own_update.id),
                None,
                StatusCode::SERVICE_UNAVAILABLE,
                "DELETE /api/policy/rules/{id}",
                "rule",
                own_update.id.clone(),
            ),
            (
                "retiring an override under a guard that cannot read",
                Fixed::all_dark,
                Method::DELETE,
                format!("/api/policy/user-overrides/{SEEDED_OVERRIDE}"),
                None,
                StatusCode::SERVICE_UNAVAILABLE,
                "DELETE /api/policy/user-overrides/{id}",
                "override",
                SEEDED_OVERRIDE.to_string(),
            ),
        ];
        for (what, sources, method, uri, body, expected, door, kind, target) in cases {
            let repo = repo(vec![]).await;
            let quiet = ask_via(
                guarded_over(&repo, &mode, sources()),
                method.clone(),
                &uri,
                body.as_ref(),
                Some(&founder()),
            )
            .await;
            let kept = Arc::new(Kept::default());
            // Twice through ONE mounted router: a repeat is counted on
            // the log line, not stated again.
            let mounted = recorded_over(&repo, &mode, sources(), &kept);
            let mut said = Vec::new();
            for _ in 0..2 {
                said.push(
                    ask_via(
                        mounted.clone(),
                        method.clone(),
                        &uri,
                        body.as_ref(),
                        Some(&founder()),
                    )
                    .await,
                );
            }
            assert_eq!(said[0].0, expected, "{what}: {}", said[0].1);
            assert_eq!(said[0], quiet, "{what}: the answer is what it was");
            assert_eq!(repo.writes(), vec![], "{what}: nothing is written");
            let events = kept.events();
            assert_eq!(events.len(), 1, "{what}: {events:?}");
            let event = &events[0];
            assert_eq!(event.kind, "policy.write.refused", "{what}");
            assert_eq!(event.source, "policy", "{what}");
            assert_eq!(event.payload["door"], door, "{what}");
            assert_eq!(event.payload["target_kind"], kind, "{what}");
            assert_eq!(event.payload["target"], target.as_str(), "{what}");
            assert_eq!(event.payload["caller"], "emp-founder", "{what}");
            assert_eq!(event.payload["role"], "platform-admin", "{what}");
            assert_eq!(event.payload["status"], expected.as_u16(), "{what}");
            assert_eq!(event.payload["refused"], said[0].1.as_str(), "{what}");
            assert_eq!(event.payload["_actor"], "emp-founder", "{what}");
        }
    }

    /// WHAT IS NOT ANNOUNCED: a write that is made, and every answer
    /// given BEFORE or INSTEAD of judging a holder of policy authority —
    /// a caller with none (403), an unsigned one (403), a malformed body
    /// (422), a rule that is not there (404). A stranger on the port
    /// cannot write to the log by being refused.
    #[tokio::test]
    async fn a_write_that_is_made_and_a_caller_without_authority_state_no_event() {
        let mode = CheckMode::fixed(Mode::Enforce);
        let narrowing = serde_json::json!({"rule": service_read(Scope::None, true)});
        let own = format!("/api/policy/rules/{SERVICE_READ}");
        let grant = PolicyRule::new(
            "rule-drafter",
            Resource::policy_rule(),
            Action::Read,
            Scope::All,
        );
        let mismatched = PolicyRule {
            id: "not:the:id".to_string(),
            ..grant.clone()
        };
        for (what, method, uri, body, caller, expected) in [
            (
                "made",
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": grant})),
                Some(founder()),
                StatusCode::OK,
            ),
            (
                "no authority",
                Method::PUT,
                own.clone(),
                Some(narrowing.clone()),
                Some(user("emp-nobody", "reviewer")),
                StatusCode::FORBIDDEN,
            ),
            (
                "no authority, retiring",
                Method::DELETE,
                own.clone(),
                None,
                Some(user("emp-auditor", "audit-readonly")),
                StatusCode::FORBIDDEN,
            ),
            (
                "unsigned",
                Method::DELETE,
                own.clone(),
                None,
                None,
                StatusCode::FORBIDDEN,
            ),
            (
                "malformed",
                Method::POST,
                "/api/policy/rules".to_string(),
                Some(serde_json::json!({"rule": mismatched})),
                Some(founder()),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                "not there",
                Method::DELETE,
                "/api/policy/rules/nobody:job:read".to_string(),
                None,
                Some(founder()),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let repo = repo(vec![]).await;
            let kept = Arc::new(Kept::default());
            let (status, text) = ask_via(
                recorded_over(&repo, &mode, Fixed::founder_only(), &kept),
                method,
                &uri,
                body.as_ref(),
                caller.as_deref(),
            )
            .await;
            assert_eq!(status, expected, "{what}: {text}");
            assert_eq!(kept.events().len(), 0, "{what}: {:?}", kept.events());
        }
    }

    // ----- the write a signed packet allows (design 71f1113a, 844aa03d) ------

    use crate::signed_change::fixtures as signed;

    /// The door, with `job` as what the jobs API answers and `emp-founder`
    /// a platform-admin on the roster.
    fn change_app(repo: &Arc<Recording>, job: &serde_json::Value) -> Router {
        let mut sources = crate::guard::fixtures::Fixed::founder_only();
        sources.packet = Some(job.clone());
        guarded_app(repo, sources)
    }

    async fn ask_change(app: Router, caller: &str, ticket: &serde_json::Value) -> (u16, String) {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/policy/changes")
            .header("x-boss-user", caller)
            .header("content-type", "application/json")
            .body(Body::from(ticket.to_string()))
            .expect("request");
        let resp = app.oneshot(req).await.expect("infallible");
        let status = resp.status().as_u16();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn the_rule() -> String {
        user(WRITER, "platform-admin")
    }

    /// The change is written as the SIGNER, once. A second ask is answered
    /// with the same audit row, even after another write moved the rule
    /// back to what the packet was signed over.
    #[tokio::test]
    async fn a_signed_change_is_written_once_as_its_signer() {
        let repo = repo(vec![]).await;
        let job = signed::packet(&signed::create(signed::rule()));
        let ticket = signed::ticket(&job);
        let (status, first) = ask_change(change_app(&repo, &job), &the_rule(), &ticket).await;
        assert_eq!(status, 200, "{first}");
        let said: serde_json::Value = serde_json::from_str(&first).expect("json");
        assert_eq!(said["changed_by"], signed::SIGNER);
        assert_eq!(said["before"], serde_json::Value::Null);
        assert_eq!(said["after"], serde_json::json!(signed::rule()));
        assert_eq!(
            repo.rule_for(&signed::rule().id).await.expect("read"),
            Some(signed::rule())
        );

        repo.inner
            .deactivate_rule(&signed::rule().id, "emp-other")
            .await
            .expect("retired since");
        let (status, again) = ask_change(change_app(&repo, &job), &the_rule(), &ticket).await;
        assert_eq!((status, again), (200, first));
        let live = repo.rule_for(&signed::rule().id).await.expect("read");
        assert!(
            !live.expect("the row").active,
            "a spent packet writes nothing"
        );
    }

    /// The rule that asks holds platform-admin in its header, and lends
    /// none of it: a signer whose role may not write policy is refused.
    #[tokio::test]
    async fn the_write_is_judged_on_what_the_signer_holds() {
        let repo = repo(vec![]).await;
        let job = signed::packet(&signed::create(signed::rule()));
        let ticket = signed::ticket(&job);
        for (role, active) in [("month-closer", true), ("platform-admin", false)] {
            let mut sources = crate::guard::fixtures::Fixed::founder_only();
            sources.packet = Some(job.clone());
            for p in sources.roster.as_mut().expect("roster") {
                p.role = Some(role.into());
                p.active = active;
            }
            let (status, why) = ask_change(guarded_app(&repo, sources), &the_rule(), &ticket).await;
            assert_eq!(status, 403, "{role}, active {active}: {why}");
        }
        assert_eq!(repo.rule_for(&signed::rule().id).await.expect("read"), None);
    }

    /// Nobody else may ask, whatever they hold.
    #[tokio::test]
    async fn only_the_apply_rule_asks_for_a_signed_change() {
        let repo = repo(vec![]).await;
        let job = signed::packet(&signed::create(signed::rule()));
        for caller in [
            user("emp-founder", "platform-admin"),
            user("automation:dispatcher", "platform-admin"),
        ] {
            let (status, why) =
                ask_change(change_app(&repo, &job), &caller, &signed::ticket(&job)).await;
            assert_eq!(status, 403, "{why}");
        }
        assert_eq!(repo.rule_for(&signed::rule().id).await.expect("read"), None);
    }

    /// The row the signer read is the row the write is made over.
    #[tokio::test]
    async fn a_row_that_moved_since_the_signature_is_not_written() {
        let mut now = signed::rule();
        now.scope = Scope::Team;
        let repo = repo(vec![now.clone()]).await;
        let job = signed::packet(&signed::create(signed::rule()));
        let (status, why) =
            ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
        assert_eq!(status, 409, "{why}");
        assert!(why.contains("has changed"), "{why}");
        assert_eq!(repo.rule_for(&now.id).await.expect("read"), Some(now));
    }

    /// The guards every other write meets are met here too: a signed
    /// packet cannot retire the rule every service's check is answered on.
    #[tokio::test]
    async fn a_signed_packet_does_not_pass_the_guards() {
        let repo = repo(vec![]).await;
        let held = service_read::rule();
        let change = Change {
            op: Op::RuleRetire,
            reason: "tidying".into(),
            before: Before::Rule {
                rule: Some(held.clone()),
                role_holders: vec![],
                role_holder_count: 0,
                every_kind: None,
            },
            after: After::Rule {
                rule: PolicyRule {
                    active: false,
                    ..held.clone()
                },
            },
        };
        let job = signed::packet(&change);
        let (status, why) =
            ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
        assert_eq!(status, 409, "{why}");
        assert_eq!(repo.rule_for(&held.id).await.expect("read"), Some(held));
    }

    /// An override is created and deleted through its own packets, and a
    /// role rule that moved since stops one: its words would be wrong.
    #[tokio::test]
    async fn an_override_is_written_while_its_words_still_hold() {
        let repo = repo(vec![]).await;
        let ov = UserOverride {
            id: "ov-signed".into(),
            user_id: "emp-closer".into(),
            resource: Resource::ledger(),
            action: Action::Read,
            scope: Scope::All,
            reason: "covering the close".into(),
            expires_at: None,
        };
        let make = |role_rule: Option<PolicyRule>| Change {
            op: Op::OverrideCreate,
            reason: ov.reason.clone(),
            before: Before::Override {
                row: None,
                role: Some("month-closer".into()),
                role_rule,
                every_kind: None,
            },
            after: After::Override {
                row: Some(ov.clone()),
            },
        };
        let mut narrow = signed::rule();
        narrow.scope = Scope::Team;
        let stale = signed::packet(&make(Some(narrow)));
        let (status, why) = ask_change(
            change_app(&repo, &stale),
            &the_rule(),
            &signed::ticket(&stale),
        )
        .await;
        assert_eq!(status, 409, "{why}");
        assert_eq!(repo.user_override(&ov.id).await.expect("read"), None);

        let job = signed::packet(&make(None));
        let (status, why) =
            ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
        assert_eq!(status, 200, "{why}");
        assert_eq!(repo.user_override(&ov.id).await.expect("read"), Some(ov));
    }

    /// A grant on one kind of job is signed with the grant on EVERY kind in
    /// view, which answers first. One that moved since stops the write, for
    /// a role and for a person.
    #[tokio::test]
    async fn a_change_to_one_kind_waits_for_what_every_kind_still_says() {
        use boss_policy_client::privilege_change::EveryKind;
        let one = Resource::job_of_kind("ship-a-change");
        let wide = PolicyRule::new("month-closer", Resource::job(), Action::Create, Scope::All);
        let rule = PolicyRule::new("month-closer", one.clone(), Action::Create, Scope::All);
        let saw = |role_rule: Option<PolicyRule>, row: Option<UserOverride>| {
            Some(EveryKind { row, role_rule })
        };
        let for_role = |seen: Option<PolicyRule>| {
            let mut change = signed::create(rule.clone());
            if let Before::Rule { every_kind, .. } = &mut change.before {
                *every_kind = saw(seen, None);
            }
            signed::packet(&change)
        };
        let own = |id: &str, resource: Resource| UserOverride {
            id: id.into(),
            user_id: "emp-closer".into(),
            resource,
            action: Action::Create,
            scope: Scope::All,
            reason: "covering a leave".into(),
            expires_at: None,
        };
        let for_person = |seen: Option<UserOverride>| {
            signed::packet(&Change {
                op: Op::OverrideCreate,
                reason: "covering a leave".into(),
                before: Before::Override {
                    row: None,
                    role: Some("month-closer".into()),
                    role_rule: None,
                    every_kind: saw(None, seen),
                },
                after: After::Override {
                    row: Some(own("ov-one-kind", one.clone())),
                },
            })
        };

        // The role gained every kind after the signature.
        let live = repo(vec![wide.clone()]).await;
        for job in [for_role(None), for_person(None)] {
            let (status, why) =
                ask_change(change_app(&live, &job), &the_rule(), &signed::ticket(&job)).await;
            assert_eq!(status, 409, "{why}");
            assert!(why.contains(&wide.id), "{why}");
        }
        assert_eq!(live.rule_for(&rule.id).await.expect("read"), None);

        // The person did.
        let live = repo(vec![]).await;
        live.upsert_user_override(&own("ov-every-kind", Resource::job()), "test")
            .await
            .expect("an override");
        let job = for_person(None);
        let (status, why) =
            ask_change(change_app(&live, &job), &the_rule(), &signed::ticket(&job)).await;
        assert_eq!(status, 409, "{why}");
        assert!(why.contains("emp-closer holds on every kind"), "{why}");
        assert_eq!(live.user_override("ov-one-kind").await.expect("read"), None);

        // Neither moved: both are written.
        let live = repo(vec![]).await;
        for job in [for_role(None), for_person(None)] {
            let (status, why) =
                ask_change(change_app(&live, &job), &the_rule(), &signed::ticket(&job)).await;
            assert_eq!(status, 200, "{why}");
        }
    }

    /// The words of a person's change name the role that answers without
    /// the override. A role that changed since, for an employee, an agent
    /// or an automation, stops the write; one that cannot be read stops it
    /// too, and says so rather than calling it changed.
    #[tokio::test]
    async fn an_override_waits_for_the_role_its_words_name() {
        let ov = UserOverride {
            id: "ov-signed".into(),
            user_id: "emp-closer".into(),
            resource: Resource::ledger(),
            action: Action::Read,
            scope: Scope::All,
            reason: "covering the close".into(),
            expires_at: None,
        };
        let job = signed::packet(&Change {
            op: Op::OverrideCreate,
            reason: ov.reason.clone(),
            before: Before::Override {
                row: None,
                role: Some("month-closer".into()),
                role_rule: None,
                every_kind: None,
            },
            after: After::Override {
                row: Some(ov.clone()),
            },
        });
        for (role, status) in [
            (Ok(Some("guest".to_string())), 409),
            (Ok(None), 409),
            (Err("GET /api/agents answered 502".to_string()), 503),
            (Ok(Some("month-closer".to_string())), 200),
        ] {
            let repo = repo(vec![]).await;
            let mut sources = crate::guard::fixtures::Fixed::founder_only();
            sources.packet = Some(job.clone());
            sources.role = role.clone();
            let app = guarded_app(&repo, sources);
            let (code, why) = ask_change(app, &the_rule(), &signed::ticket(&job)).await;
            assert_eq!(code, status, "{role:?}: {why}");
            let wrote = repo.user_override(&ov.id).await.expect("read").is_some();
            assert_eq!(wrote, status == 200, "{role:?}");
        }
    }

    /// The door judges the packet the jobs API holds, not the ticket: each
    /// of these is asked with a ticket that matches what was read, and
    /// writes nothing.
    #[tokio::test]
    async fn a_packet_that_allows_nothing_writes_nothing() {
        type Edit = fn(&mut serde_json::Value);
        let cases: [(&str, u16, Edit); 5] = [
            ("another kind", 409, |j| j["kind"] = "ops-request".into()),
            ("rejected", 409, |j| {
                j["steps"][0]["metadata"]["decision"] = "rejected".into();
                signed::stamp(j, signed::SIGNER, "platform-admin", "presence");
            }),
            ("a session's sign-off", 403, |j| {
                signed::stamp(j, signed::SIGNER, "platform-admin", "session")
            }),
            ("signed by its filer", 403, |j| {
                j["metadata"]["opened_by"] = signed::SIGNER.into()
            }),
            ("a word changed after the signature", 403, |j| {
                j["steps"][0]["metadata"]["headline"] = "Nobody gains anything".into()
            }),
        ];
        let repo = repo(vec![]).await;
        for (name, status, edit) in cases {
            let mut job = signed::packet(&signed::create(signed::rule()));
            edit(&mut job);
            let (code, why) =
                ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
            assert_eq!(code, status, "{name}: {why}");
        }
        let mut sources = crate::guard::fixtures::Fixed::founder_only();
        let ticket = signed::ticket(&signed::packet(&signed::create(signed::rule())));
        sources.packet = None;
        let (code, why) = ask_change(guarded_app(&repo, sources), &the_rule(), &ticket).await;
        assert_eq!(code, 409, "{why}");
        assert_eq!(repo.writes(), vec![]);
        assert_eq!(repo.rule_for(&signed::rule().id).await.expect("read"), None);
    }

    /// Two asks can both find nothing written. The loser is refused over
    /// the row the winner wrote, and is answered with the winner's audit
    /// row, because its own packet is what moved the row.
    #[tokio::test]
    async fn the_loser_of_two_racing_asks_is_answered_with_what_was_written() {
        let repo = repo(vec![]).await;
        let job = signed::packet(&signed::create(signed::rule()));
        let ticket = signed::ticket(&job);
        let (_, first) = ask_change(change_app(&repo, &job), &the_rule(), &ticket).await;
        *repo.lost_race.lock().expect("poisoned lock") = true;
        let (status, second) = ask_change(change_app(&repo, &job), &the_rule(), &ticket).await;
        assert_eq!((status, second), (200, first));
        assert_eq!(
            repo.writes(),
            vec![("packet".into(), signed::SIGNER.into())]
        );
    }

    /// An approval may wait longer than the grant it allows was to last.
    #[tokio::test]
    async fn an_override_that_has_already_ended_is_not_written() {
        let repo = repo(vec![]).await;
        let ov = UserOverride {
            id: "ov-signed".into(),
            user_id: "emp-closer".into(),
            resource: Resource::ledger(),
            action: Action::Read,
            scope: Scope::All,
            reason: "covering the close".into(),
            expires_at: Some("2026-01-01T00:00:00Z".parse().expect("an instant")),
        };
        let job = signed::packet(&Change {
            op: Op::OverrideCreate,
            reason: ov.reason.clone(),
            before: Before::Override {
                row: None,
                role: Some("month-closer".into()),
                role_rule: None,
                every_kind: None,
            },
            after: After::Override { row: Some(ov) },
        });
        let (status, why) =
            ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
        assert_eq!(status, 409, "{why}");
        assert!(why.contains("would have ended"), "{why}");
        assert_eq!(repo.writes(), vec![]);
    }

    /// Review f66108f8, F2: a write can queue behind another, and the
    /// override it was signed for can end while it waits. It is judged once
    /// it is its turn, so nothing is written and the packet is not spent;
    /// the same packet asked with nobody in the way is written.
    #[tokio::test]
    async fn an_override_that_ends_while_its_write_is_queued_is_not_written() {
        for queued in [true, false] {
            let repo = repo(vec![]).await;
            let lasts = std::time::Duration::from_secs(if queued { 2 } else { 600 });
            let ov = UserOverride {
                id: "ov-signed".into(),
                user_id: "emp-closer".into(),
                resource: Resource::ledger(),
                action: Action::Read,
                scope: Scope::All,
                reason: "covering the close".into(),
                expires_at: Some(chrono::Utc::now() + lasts),
            };
            let job = signed::packet(&Change {
                op: Op::OverrideCreate,
                reason: ov.reason.clone(),
                before: Before::Override {
                    row: None,
                    role: Some("month-closer".into()),
                    role_rule: None,
                    every_kind: None,
                },
                after: After::Override {
                    row: Some(ov.clone()),
                },
            });
            if queued {
                *repo.queued.lock().expect("poisoned lock") = lasts;
            }
            let (status, why) =
                ask_change(change_app(&repo, &job), &the_rule(), &signed::ticket(&job)).await;
            let packet = job["id"].as_str().expect("the packet's id");
            let spent = repo.written_for_packet(packet).await.expect("read");
            let row = repo.user_override(&ov.id).await.expect("read");
            if queued {
                assert_eq!(status, 409, "{why}");
                assert!(why.contains("would have ended"), "{why}");
                assert_eq!((row, spent.is_some()), (None, false));
            } else {
                assert_eq!(status, 200, "{why}");
                assert_eq!((row, spent.is_some()), (Some(ov), true));
            }
        }
    }
}
