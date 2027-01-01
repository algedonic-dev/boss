//! The live pools door (backlog f399458f, David 2026-11-08: "we should be
//! able to make these registry changes via a different protocol than the
//! code changes").
//!
//! Until this door a resource-pool row reached the registry only through
//! the platform seed on a converge, so a value change — `robots:opus` 4
//! to 6, item 89b17d21 — rode a code car, a gate and a train. The door is
//! the stations and cadence doors' shape over the existing registry
//! ([`crate::pools::PoolRegistry`]): append-only and versioned, every
//! write one fact in the same transaction, gated on the `pool` resource.
//!
//! - `GET  /api/pools` — the active rows, by name. The one door here that
//!   Read on `pool-active` also opens, for four named fields of each row
//!   and not the row (backlog 32258e45).
//! - `GET  /api/pools/{name}/versions` — the lineage, oldest first.
//! - `POST /api/pools/_validate` — the publish's lint without the write:
//!   always 200 with `{ok, problems}`.
//! - `POST /api/pools/{name}/publish` — body = the row in the bundle
//!   file's shape (`infra/platform/pools/<name>.toml`'s `[[pool]]` as
//!   JSON) at its DECLARED version, so the tree file and the live row can
//!   agree; 409 when that version is not above the lineage's newest (or
//!   the change would invalidate an outstanding allocation), 400 for a
//!   row the seed's loader would refuse, 422 + `{ok, problems}` for one
//!   the cross-registry lint refuses, 200 with the row written. With
//!   `?over=<version>` — the live version a signed approval's diff was
//!   taken against — the write is also held to that baseline INSIDE its
//!   transaction: a lineage whose newest is any other version is 409 and
//!   writes nothing (review R1 of car 4019ba69: the client's own read
//!   cannot hold the baseline still between its GET and its POST).
//! - `POST /api/pools/{name}/retire` — 200 with the row retired, 404 when
//!   nothing of the name is active (never a silent success), 409 while it
//!   holds an outstanding allocation, 422 when an active protocol's step
//!   still bills it.
//!
//! The lint is the seed's own, judged live: what a file publish would
//! check across the station and pool bundles, run here on the active
//! registries before and after the change, answering only what the change
//! breaks ([`crate::pools::registry_change_failures`]). A row that names
//! an agent is also held to the agents registry: one the claim door could
//! not move is refused ([`crate::pools::validate_draw_claimants`]).
//!
//! Every handler asks policy BEFORE it touches the port, so an unwired
//! registry never answers a caller the policy would refuse.

use super::*;
use axum::extract::Path;

use crate::pools::{PoolError, PoolRegistry, PoolSpec};

#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
fn pools_or_503<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
) -> Result<&Arc<dyn PoolRegistry>, Response> {
    state.pools.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "pool registry not configured",
        )
            .into_response()
    })
}

async fn pool_policy_check<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    control: Pair,
) -> Result<(), Response> {
    match state.policy.ask(user, control).await {
        Ok(Decision::Allow { .. }) => Ok(()),
        Ok(Decision::Deny { reason }) => Err((StatusCode::FORBIDDEN, reason).into_response()),
        Err(e) => Err(e.into_response()),
    }
}

/// How much of the active rows a caller of `GET /api/pools` is served.
enum ActiveRead {
    /// Read on `pool`: every row whole.
    Rows,
    /// Read on `pool-active` alone: [`ActivePoolMembership`] of each row.
    Membership,
}

/// Everything Read on `pool-active` serves of an active row: which version
/// is live and the models it lists (backlog 32258e45, design 5c5a76a2 Q1).
/// An allow-list of its own fields, never a `PoolSpec` with some taken out,
/// so a column added to the row reaches no narrow reader until someone
/// writes it here. A row also carries a provider's grant, credit balance
/// and weekly allowance, which this read has no decision to show.
#[derive(serde::Serialize)]
struct ActivePoolMembership {
    name: String,
    version: i32,
    status: crate::registry::WorkflowStatus,
    models: Vec<String>,
}

impl From<PoolSpec> for ActivePoolMembership {
    fn from(row: PoolSpec) -> Self {
        Self {
            name: row.name,
            version: row.version,
            status: row.status,
            models: row.models,
        }
    }
}

/// Which active read this caller holds. `pool` is asked first and decides
/// as it did before `pool-active` existed: its holder reads whole rows, and
/// one refused both is refused in `pool`'s words. A caller DENIED `pool`
/// who holds `pool-active` is served the membership and no more of the row:
/// no default rule grants that control, so holding it is a grant a person
/// made as well as the denial. To close the list to someone holding both,
/// take that grant back. A policy that did not answer is an error on either
/// leg, never a pass to the next.
async fn active_read<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<ActiveRead, Response> {
    let refused = match state.policy.ask(user, controls::READ_POOL).await {
        Ok(Decision::Allow { .. }) => return Ok(ActiveRead::Rows),
        Ok(Decision::Deny { reason }) => reason,
        Err(e) => return Err(e.into_response()),
    };
    match state.policy.ask(user, controls::READ_POOL_ACTIVE).await {
        Ok(Decision::Allow { .. }) => Ok(ActiveRead::Membership),
        Ok(Decision::Deny { .. }) => Err((StatusCode::FORBIDDEN, refused).into_response()),
        Err(e) => Err(e.into_response()),
    }
}

fn pool_err_response(err: PoolError) -> Response {
    match err {
        PoolError::Invalid(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
        PoolError::Conflict(msg) => (StatusCode::CONFLICT, msg).into_response(),
        PoolError::Storage(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response(),
    }
}

/// The lint body — `{ok, problems}`, shared by the dry run (200) and the
/// refused write (422), so an author sees one answer from both.
fn lint_body(problems: &[String]) -> serde_json::Value {
    serde_json::json!({"ok": problems.is_empty(), "problems": problems})
}

/// What a change is judged against: the active pools, and the active
/// station and protocol rows the seed's lints read. A port this wiring
/// does not hold contributes nothing; a port that fails to answer fails
/// the write, never a quieter lint.
async fn lint_context<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn PoolRegistry>,
) -> Result<
    (
        Vec<PoolSpec>,
        Vec<crate::stations::StationSpec>,
        Vec<WorkflowSpec>,
    ),
    Response,
> {
    let pools = reg.list_active().await.map_err(pool_err_response)?;
    let stations = match &state.stations {
        Some(stations) => stations.list_active().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the station rows the lint reads could not be read: {e}"),
            )
                .into_response()
        })?,
        None => Vec::new(),
    };
    let workflows = match &state.kind_registry {
        Some(kinds) => kinds.list_active(None).await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the protocols the lint reads could not be read: {e}"),
            )
                .into_response()
        })?,
        None => Vec::new(),
    };
    Ok((pools, stations, workflows))
}

/// The cross-registry lint, asked again under the write's own lock with the
/// stations that stand there (backlog 2e49ef93). The protocols are the ones
/// the door read, which no station write changes.
fn change_judge(
    workflows: &[WorkflowSpec],
) -> impl Fn(&[PoolSpec], &[PoolSpec], &[crate::stations::StationSpec]) -> Result<(), String>
+ Send
+ Sync
+ '_ {
    move |before, after, stations| match crate::pools::registry_change_failures(
        before, after, stations, workflows,
    ) {
        added if added.is_empty() => Ok(()),
        added => Err(added.join("; ")),
    }
}

/// Every problem a publish of `given` would be refused for: the row's
/// own (as the seed's loader reads a file), then the cross-registry lint.
/// With none, the protocols it was judged by, for [`change_judge`].
async fn publish_problems<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn PoolRegistry>,
    given: &serde_json::Value,
) -> Result<Result<Vec<WorkflowSpec>, Vec<String>>, Response> {
    let spec = match crate::pools::authored_row(given) {
        Ok(spec) => spec,
        Err(e) => return Ok(Err(vec![e.to_string()])),
    };
    let (active, stations, workflows) = lint_context(state, reg).await?;
    let mut failures = crate::pools::registry_change_failures(
        &active,
        &crate::pools::pools_after(&active, &spec.name, Some(&spec)),
        &stations,
        &workflows,
    );
    // The agents are read only for a row that names one (backlog
    // e97cb864), so every other publish owes the registry nothing.
    if !spec.draws.is_empty()
        && let Some(agents) = &state.agents
    {
        let agents = agents.list().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("the agents rows the lint reads could not be read: {e}"),
            )
                .into_response()
        })?;
        failures.extend(crate::pools::validate_draw_claimants(&spec, &agents));
    }
    Ok(if failures.is_empty() {
        Ok(workflows)
    } else {
        Err(failures)
    })
}

/// `GET /api/pools` — the active rows with available API credit observations,
/// or their membership alone for a caller holding only `pool-active`.
pub(super) async fn list_pools<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let read = match active_read(&state, &user).await {
        Ok(read) => read,
        Err(r) => return r,
    };
    let reg = match pools_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    match reg.list_active().await {
        Ok(rows) if matches!(read, ActiveRead::Membership) => Json(
            rows.into_iter()
                .map(ActivePoolMembership::from)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Ok(mut rows) => {
            // Provider grants expire in operational time, independent of tenant time.
            let now = state.claims_history_clock.now().await.now;
            for row in &mut rows {
                row.api_credit_balance = row
                    .api_credit_balance
                    .take()
                    .filter(|reading| reading.read_at <= now && now < reading.expires_at);
            }
            Json(rows).into_response()
        }
        Err(e) => pool_err_response(e),
    }
}

/// `GET /api/pools/{name}/versions` — every version, oldest first,
/// retired ones included: what the pool used to be.
pub(super) async fn list_pool_versions<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = pool_policy_check(&state, &user, controls::READ_POOL).await {
        return r;
    }
    let reg = match pools_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    match reg.list_versions(&name).await {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => pool_err_response(e),
    }
}

/// `POST /api/pools/_validate` — the publish's lint, nothing written.
/// Always 200: a lint failure is data, and its body is the one a refused
/// publish answers with.
pub(super) async fn validate_pool<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(given): Json<serde_json::Value>,
) -> Response {
    // Gated like the publish — the dry run is an authoring affordance.
    if let Err(r) = pool_policy_check(&state, &user, controls::PUBLISH_POOL).await {
        return r;
    }
    let reg = match pools_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    match publish_problems(&state, reg, &given).await {
        Ok(Ok(_)) => Json(lint_body(&[])).into_response(),
        Ok(Err(problems)) => Json(lint_body(&problems)).into_response(),
        Err(r) => r,
    }
}

/// The publish's query: `over`, the live version a signed approval's
/// diff was rendered against, which the write is held to inside its
/// transaction ([`PoolRegistry::publish_over`]). Absent, the publish is
/// bound only by the lineage's version floor. A value that is not an
/// integer is axum's 400, before anything is read.
#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct PublishQuery {
    over: Option<i32>,
}

/// `POST /api/pools/{name}/publish` — land the row at its declared
/// version over the active one, through [`PoolRegistry::publish_judged`],
/// whose transaction holds the version bound, the signed baseline `?over=`
/// names, the outstanding-allocation fence and the lint again, against the
/// stations as they stand when the row lands: 409 when that adds a failure
/// the lint above did not see.
pub(super) async fn publish_pool<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    axum::extract::Query(query): axum::extract::Query<PublishQuery>,
    Json(given): Json<serde_json::Value>,
) -> Response {
    if let Err(r) = pool_policy_check(&state, &user, controls::PUBLISH_POOL).await {
        return r;
    }
    let reg = match pools_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    // The row's own refusal is a 400, before the lint: it is the answer
    // the seed's loader gives the same file.
    let spec = match crate::pools::authored_row(&given) {
        Ok(spec) => spec,
        Err(e) => return pool_err_response(e),
    };
    if spec.name != name {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "the body declares `{}` but the path names `{name}`",
                spec.name
            ),
        )
            .into_response();
    }
    let workflows = match publish_problems(&state, reg, &given).await {
        Ok(Ok(workflows)) => workflows,
        Ok(Err(problems)) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(lint_body(&problems))).into_response();
        }
        Err(r) => return r,
    };
    let (actor, now) = super::kinds::write_stamp(&state, &user).await;
    match reg
        .publish_judged(spec, query.over, &actor, now, &change_judge(&workflows))
        .await
    {
        Ok(written) => Json(written).into_response(),
        Err(e) => pool_err_response(e),
    }
}

/// `POST /api/pools/{name}/retire` — take the active version out of
/// service. Refused (422) while an active protocol's step still bills the
/// pool: every claim of that step would then be refused.
pub(super) async fn retire_pool<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
) -> Response {
    if let Err(r) = pool_policy_check(&state, &user, controls::RETIRE_POOL).await {
        return r;
    }
    let reg = match pools_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let (active, stations, workflows) = match lint_context(&state, reg).await {
        Ok(context) => context,
        Err(r) => return r,
    };
    let problems = crate::pools::registry_change_failures(
        &active,
        &crate::pools::pools_after(&active, &name, None),
        &stations,
        &workflows,
    );
    if !problems.is_empty() {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(lint_body(&problems))).into_response();
    }
    let (actor, now) = super::kinds::write_stamp(&state, &user).await;
    match reg
        .retire_judged(&name, &actor, now, &change_judge(&workflows))
        .await
    {
        Ok(Some(retired)) => Json(retired).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            format!("no active pool named `{name}` — nothing retired"),
        )
            .into_response(),
        Err(e) => pool_err_response(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pools::{
        ApiCreditBalance, ApiCreditBalanceSource, PoolCapacity, PoolKind, PoolShape, ProviderGrant,
        RosterDeclaration, SubscriptionWeeklyUsage,
    };

    /// Review 712f2dfc F1: the narrow read's keys, exactly. The row is
    /// spelled with every field and no `..`, so a column added to
    /// `PoolSpec` does not compile until it is filled here, and is then
    /// held out of the narrow read by the equality below.
    #[test]
    fn the_membership_of_a_full_row_is_four_fields() {
        let at: chrono::DateTime<chrono::Utc> = "2026-12-28T00:00:00Z".parse().unwrap();
        let some = |text: &str| Some(text.to_string());
        let row = PoolSpec {
            name: "robots:full".into(),
            version: 9,
            status: crate::registry::WorkflowStatus::Active,
            unit: "slot".into(),
            kind: PoolKind::Flow,
            shape: Some(PoolShape::Capacity),
            capacity: PoolCapacity::Unknown {},
            roster: Some(RosterDeclaration {
                eligibility: Vec::new(),
                basis: None,
                unknown_reason: some("unread"),
            }),
            reclaimer: some("reclaimer"),
            reclaimer_kind: some("reclaimer-kind"),
            program: some("program"),
            return_verifier: some("verifier"),
            identity_pin_unenforced: some("pin"),
            department: some("department"),
            station: some("station"),
            keeper: some("keeper"),
            models: vec!["model-a".into()],
            draws: vec!["agent-a".into()],
            subscription_weekly_usage: Some(SubscriptionWeeklyUsage {
                used_percent: 1.0,
                resets_at: at,
                read_at: at,
            }),
            provider_grant: Some(ProviderGrant {
                account: "account:example:one".into(),
                basis: "plan".into(),
                granted_at: at,
                expires_at: at,
                evidence: "page".into(),
            }),
            api_credit_balance: Some(ApiCreditBalance {
                remaining: crate::resources::Quantity::parse("1").unwrap(),
                expires_at: at,
                read_at: at,
                source: ApiCreditBalanceSource::ProviderConsole,
            }),
            capacity_from: some("a sentence"),
            created_at: at,
        };
        let whole = serde_json::to_value(&row).unwrap();
        assert!(
            whole.as_object().unwrap().values().all(|v| !v.is_null()),
            "every field is filled: {whole}"
        );
        assert_eq!(
            serde_json::to_value(ActivePoolMembership::from(row)).unwrap(),
            serde_json::json!({
                "name": "robots:full", "version": 9, "status": "active",
                "models": ["model-a"]
            })
        );
    }
}
