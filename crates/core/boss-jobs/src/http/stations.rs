//! Station read surfaces — the registry rows and the evaluated
//! queues (docs/design/station-tree.md).
//!
//! Reads pass through the SAME CurrentUser/policy path as the job
//! lists: the caller's read-scope Predicate on the `job` resource is
//! computed once and pushed into the packet query, so a station
//! queue can never show a caller a packet /api/jobs would hide. A
//! denied caller is REFUSED (403), and a read that could not be made
//! fails the answer (500 naming it) — neither is ever an empty 200,
//! which is what an idle network says (backlogs 8dcd28ce, c11e9d3c).

use super::*;

use std::collections::{BTreeMap, BTreeSet};

use axum::extract::{Path, Query};

use crate::JobsError;
use crate::lent_rank::LentRanks;
use crate::selection_phases::{Phase, PullEnd, PullLine};
use crate::station_claim::EmptyPullWrite;
use crate::station_projection::derived_stations;
use crate::station_queue::{StationQueue, evaluate_station_at};
use crate::station_routes::StationRouteSet;
use crate::stations::{StationError, StationRegistry, StationSpec};

// This macro is used only by the two native read-preparation surfaces.
// It preserves each port's ordinary result and never wraps COMMIT.
macro_rules! prepare_selection {
    ($ingress:expr, $read:expr) => {{
        match $ingress {
            Some(ingress) => match {
                #[cfg(test)]
                let mut trace = crate::selection_phases::SelectionPhase::start(
                    stringify!($read).to_string(),
                    ingress.started(),
                );
                let result = ingress.prepare($read).await;
                #[cfg(test)]
                trace.finish(if result.is_ok() {
                    "returned"
                } else {
                    "deadline"
                });
                result
            } {
                Ok(result) => result,
                Err(error) => {
                    return (axum::http::StatusCode::CONFLICT, error.to_string()).into_response();
                }
            },
            None => $read.await,
        }
    }};
}
pub(super) use prepare_selection;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClaimNextRequest {
    request_id: uuid::Uuid,
    /// Packets this pull's caller declines (backlog 96d3dd84): its
    /// dispatch door refused each one after an earlier claim of the same
    /// pull, so they do not compete for the head
    /// ([`crate::station_claim::TreePullInputs::declined`]). Absent is
    /// empty, the request every caller sent before this field.
    #[serde(default)]
    declined: std::collections::BTreeSet<uuid::Uuid>,
}

pub(super) async fn claim_next_at_station<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(name): Path<String>,
    CurrentUser(user): CurrentUser,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    ingress: Option<axum::Extension<crate::station_claim::AuthenticatedSelectionIngress>>,
    estate: Option<axum::Extension<boss_core::machine_gate::VerifiedEstate>>,
    mode: Option<axum::Extension<boss_core::machine_gate::RequestModeObservation>>,
    Json(request): Json<ClaimNextRequest>,
) -> Response {
    // A resolved runner keeps its credential-bound identity. Otherwise the
    // estate gate's actual match admits the named machine caller, whose
    // registry row and policy are consumed by the native owner below.
    let ingress = ingress.map(|extension| extension.0).or_else(|| {
        let estate = estate.as_ref()?;
        let mode = mode.as_ref()?;
        crate::station_claim::AuthenticatedSelectionIngress::from_machine(&user, &estate.0, mode.0)
    });
    // Held across the whole pull, so a caller that hangs up, whose handler
    // is dropped where it waits, leaves its line too (backlog 312c9917).
    let line = match &ingress {
        Some(ingress) => ingress.closing_line(request.request_id),
        None => PullLine::without_ingress(request.request_id),
    };
    let response = judge_claim_next(state, name, user, caller, ingress, request).await;
    line.answered(pull_outcome(&response));
    response
}

/// How the pull this answers ended. An answer that claimed a step, copied
/// an original or found the station empty is marked where it is made, in an
/// extension no wire carries; what is left is a refusal, told from a
/// failure by its status.
fn pull_outcome(response: &Response) -> PullEnd {
    match response.extensions().get::<PullEnd>() {
        Some(outcome) => *outcome,
        None if response.status().is_server_error() => PullEnd::Failed,
        None => PullEnd::Refused,
    }
}

async fn judge_claim_next<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: Arc<JobsApiState<R, B>>,
    name: String,
    mut user: boss_policy_client::types::User,
    caller: Option<axum::Extension<crate::field_writer::CredentialedCaller>>,
    ingress: Option<crate::station_claim::AuthenticatedSelectionIngress>,
    request: ClaimNextRequest,
) -> Response {
    if request.declined.len() > crate::station_claim::MAX_DECLINED {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "a pull may decline at most {} packets, and this one names {}",
                crate::station_claim::MAX_DECLINED,
                request.declined.len()
            ),
        )
            .into_response();
    }
    if state.jobs.native_selection_requires_ingress() && ingress.is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            "native selection requires server-authenticated ingress",
        )
            .into_response();
    }
    let admitted_ingress = ingress.clone();
    let preparation = admitted_ingress.as_ref();
    let enter = |phase| {
        if let Some(ingress) = preparation {
            ingress.enter(phase);
        }
    };
    enter(Phase::IdentityPolicyRead);
    let native_read = match ingress.as_ref() {
        Some(ingress) => match state
            .jobs
            .native_selection_read(ingress, request.request_id, &name)
            .await
        {
            Ok(read) => read,
            Err(error) => {
                let error = ingress.name_phases(error);
                return (StatusCode::CONFLICT, error.to_string()).into_response();
            }
        },
        None => None,
    };
    if let Some(read) = &native_read {
        user = read.user.clone();
        if let Some(original) = &read.original {
            return selection_receipt_response(original.clone(), PullEnd::Replayed);
        }
    }
    let scope = if let Some(read) = &native_read {
        read.scope.clone()
    } else {
        let predicate = match readable_predicate(&state, &user).await {
            Ok(predicate) => predicate,
            Err(response) => return response,
        };
        JobScope::from_predicate(&user, &predicate)
    };
    let original = if native_read.is_some() {
        Ok(None)
    } else {
        state.jobs.station_claim_receipt(request.request_id).await
    };
    match original {
        Ok(Some(receipt)) => {
            if let Err(error) =
                crate::station_claim::replay(&receipt, &user.id, &name, request.request_id)
            {
                return (StatusCode::CONFLICT, error.to_string()).into_response();
            }
            // An Empty original names no packet to judge scope by: the
            // replay identity above (actor, station, request) is its whole
            // bound, as at the receipt door (design ecc45bb1 Q1).
            if receipt.is_empty_pull() {
                return selection_receipt_response(receipt, PullEnd::Replayed);
            }
            let id = receipt
                .pointer("/selected/job_id")
                .and_then(serde_json::Value::as_str)
                .and_then(parse_job_id);
            let Some(id) = id else {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "selection receipt lacks its packet identity",
                )
                    .into_response();
            };
            return match state.jobs.get_job(&id).await {
                Ok(Some(job)) if scope.admits(&job) => {
                    selection_receipt_response(receipt, PullEnd::Replayed)
                }
                Ok(_) => (
                    StatusCode::FORBIDDEN,
                    "selection receipt packet is outside current read scope",
                )
                    .into_response(),
                Err(error) => {
                    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
                }
            };
        }
        Ok(None) => {}
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    }
    let mut native_authority = match ingress {
        Some(ingress) if native_read.is_some() => match state
            .jobs
            .prepare_native_selection(ingress, request.request_id, &name)
            .await
        {
            Ok(Some(observation)) if observation.user == user => Some(Arc::new(observation)),
            Ok(_) => {
                return (
                    StatusCode::CONFLICT,
                    "native selection preparation changed its read identity",
                )
                    .into_response();
            }
            Err(error) => {
                let error = match preparation {
                    Some(ingress) => ingress.name_phases(error),
                    None => error,
                };
                return (StatusCode::CONFLICT, error.to_string()).into_response();
            }
        },
        _ => None,
    };
    let prepared_policy = if native_authority.is_some() {
        None
    } else {
        Some(
            match crate::station_claim::PolicySelectionObservation::prepare(
                state.policy.clone(),
                user.clone(),
                request.request_id,
            ) {
                Ok(observation) => std::sync::Arc::new(observation),
                Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
            },
        )
    };
    let registry = match stations_or_503(&state) {
        Ok(registry) => registry,
        Err(response) => return response,
    };
    enter(Phase::StationRowRead);
    let row = match prepare_selection!(preparation, station_by_name(&state, registry, &name)) {
        Ok(row) => row,
        Err(response) => return response,
    };
    enter(Phase::ProtocolRowsRead);
    let Some(station) = row.bind_self(self_id(&user)) else {
        return (StatusCode::UNAUTHORIZED, "selection requires a bound actor").into_response();
    };
    let active = match &state.kind_registry {
        Some(registry) => match prepare_selection!(preparation, registry.list_active(None)) {
            Ok(rows) => rows
                .into_iter()
                .map(|row| (row.kind.clone(), row))
                .collect(),
            Err(error) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("selection protocol registry unreadable: {error}"),
                )
                    .into_response();
            }
        },
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "selection protocol registry not configured",
            )
                .into_response();
        }
    };
    enter(Phase::OpenPacketsRead);
    let population = match prepare_selection!(preparation, selection_population(&state, &scope)) {
        Ok(population) => population,
        Err(error) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response();
        }
    };
    // The claim checks these rows by version under its locks, and loads
    // again only those that moved (backlog 312c9917).
    if let (Some(authority), Population::Versioned(prepared)) =
        (native_authority.as_mut(), &population)
    {
        Arc::make_mut(authority).population = Some(prepared.clone());
    }
    let packets = population.packets();
    let mut tree_selection = if station.id.is_some() {
        enter(Phase::TreeInputsRead);
        let prepared = async {
            let stations = registry
                .list_active()
                .await
                .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
            let kinds = state.kind_registry.as_ref().ok_or_else(|| {
                JobsError::SelectionConflict("tree selection protocol owner unavailable".into())
            })?;
            let pins = packets
                .iter()
                .map(|(job, _)| (job.kind.clone(), job.workflow_version))
                .collect();
            let protocols = prepare_tree_protocols(kinds.as_ref(), pins).await?;
            let executor = if let Some(observation) = &native_authority {
                observation.pull_executor()
            } else {
                let owner = state.agent_budget.as_ref().ok_or_else(|| {
                    JobsError::SelectionConflict("tree selection actor owner unavailable".into())
                })?;
                let agents = owner
                    .agents
                    .list()
                    .await
                    .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
                crate::station_claim::PullExecutor::from_user(
                    &user,
                    agents
                        .iter()
                        .find(|row| row.id == user.id || row.aliases.contains(&user.id)),
                )
            };
            // The runs the candidate reviews' cars name, read once, so the
            // pull judges each review by its car's latest editor exactly as
            // the claim door does (backlog 74515a2c, design efb0e44d car 1):
            // a pull that offered a review its door refuses would end the
            // pull and hand the seat the same head next time.
            let review_cars = packets.iter().filter_map(|(job, steps)| {
                (job.kind == crate::regions::CAR_KIND
                    && steps.iter().any(|step| {
                        step.status == StepStatus::Ready && crate::eligibility::is_review(step)
                    }))
                .then_some(job)
            });
            let executor = crate::station_claim::PullExecutor {
                run_agents: Some(
                    review_run_agents(state.jobs.as_ref(), review_cars)
                        .await
                        .map_err(|error| JobsError::SelectionConflict(error.to_string()))?,
                ),
                repair_reviewers: repair_reviewers(&state, packets).await,
                ..executor
            };
            Ok::<_, JobsError>(crate::station_claim::TreeSelection {
                inputs: crate::station_claim::TreePullInputs {
                    stations,
                    protocols,
                    feed_stop: None,
                    declined: request.declined.clone(),
                },
                executor,
            })
        };
        match prepare_selection!(preparation, prepared) {
            Ok(tree) => Some(tree),
            Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
        }
    } else if !request.declined.is_empty() {
        // Only the tree selector reads the list, so a projected station
        // refuses it rather than hand back the packet it was told to pass
        // over (backlog 96d3dd84).
        return (
            StatusCode::CONFLICT,
            format!("`declined` narrows only a tree station's pull, and `{name}` has no tree id"),
        )
            .into_response();
    } else {
        None
    };
    enter(Phase::HeadChoice);
    // The instant a claim's stamp reads, minted the way the claim's own
    // stamp is: the adapter judges the head again at that stamp, under its
    // lock (design 11c82c25). Not the clock port, whose simulated time is
    // not the clock a recovery window's `recovered_at` was stamped on.
    let now = state
        .publisher
        .stamp_with_actor(state.publisher.default_actor())
        .await
        .timestamp;
    let selected = match &mut tree_selection {
        Some(tree) => {
            let select = |tree: &crate::station_claim::TreeSelection| {
                crate::station_claim::head_in_tree(
                    &station,
                    &scope,
                    &active,
                    packets,
                    &tree.inputs,
                    &tree.executor,
                    now,
                )
            };
            let first = select(tree);
            if native_authority.is_some() && matches!(first, Err(JobsError::WithheldForUrgent(_))) {
                // Pay for the compact runs only when urgency actually left
                // this native station with no offer. The locked transaction
                // will decide whether the feed still stops a fresh builder.
                let mut constraints = crate::station_feed::native_pull_constraints(
                    &scope,
                    &tree.inputs.stations,
                    &active,
                )
                .peekable();
                if constraints.peek().is_some()
                    && let Ok(runs) = prepare_selection!(preparation, open_runs(&state, &scope))
                {
                    tree.inputs.feed_stop = crate::station_feed::confirmed_pull_stop(
                        constraints,
                        &tree.inputs.stations,
                        &tree.inputs.protocols,
                        packets,
                        &runs,
                    );
                }
            }
            if tree.inputs.feed_stop.is_some() {
                select(tree)
            } else {
                first
            }
        }
        None => crate::station_claim::head(&station, &scope, &active, packets, now),
    };
    let candidate = match selected {
        Ok(Some(candidate)) => candidate,
        Ok(None) => {
            return empty_pull_response(
                &state,
                preparation,
                &station,
                &name,
                &user,
                request.request_id,
                &request.declined,
            )
            .await;
        }
        // 204 says the station is empty, and this one is not (review
        // 4467fdcf F1). A 409, not a 2xx: a CLI that predates the body
        // prints it and ends the pull, where any success it does not know
        // would pin its journal to a request that claimed nothing.
        Err(JobsError::WithheldForUrgent(withheld)) => {
            return (
                StatusCode::CONFLICT,
                axum::Extension(PullEnd::WithheldForUrgent),
                Json(withheld.answer(request.request_id)),
            )
                .into_response();
        }
        Err(error) => return (StatusCode::CONFLICT, error.to_string()).into_response(),
    };
    let context = crate::station_claim::SelectionContext {
        native_authority,
        actor_observation: None,
        prepared_policy,
        definition_fence: None,
        request_id: request.request_id,
        station,
        scope,
        active_workflows: active,
        tree_selection,
        validated_job: candidate.0,
        validated_step: candidate.1,
    };
    enter(Phase::ClaimChecks);
    super::steps::claim_step_with_selection(
        State(state),
        Path((
            context.validated_job.id.to_string(),
            context.validated_step.id.to_string(),
        )),
        CurrentUser(user),
        caller,
        axum::extract::Query(super::steps::ClaimQuery::from_station(name)),
        Some(context),
    )
    .await
}

/// A pull that found no ready step answers 204, and at a station that
/// serves an Empty recheck it first stores the Empty original under its
/// request (design ecc45bb1 Q1, item 2ae53ee2). Before this the store kept
/// nothing, the receipt door answered 404 and the pool runner, which
/// settles a pull only on its request's own original, pulled again on
/// every tick. A station serving no interval stores nothing and answers
/// 204 alone, as before ([`crate::station_claim::empty_pull`] says why).
///
/// 204 only once the original is stored: a pull whose receipt did not
/// commit answers 500, naming that nothing was claimed, because a 204
/// without its original is the unsettled answer this exists to end. One
/// whose budget ran out before the write could commit answers 409 with the
/// phases, as any expired pull does (review 0f96725c F4). A
/// request that already holds an original (a concurrent replay) answers
/// as that original does, under the replay identity rule.
async fn empty_pull_response<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    ingress: Option<&crate::station_claim::AuthenticatedSelectionIngress>,
    station: &crate::stations::StationSpec,
    name: &str,
    user: &boss_policy_client::types::User,
    request_id: uuid::Uuid,
    declined: &BTreeSet<uuid::Uuid>,
) -> Response {
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state.publisher.stamp_with_actor(actor).await;
    let (receipt, event) =
        match crate::station_claim::empty_pull(station, &user.id, request_id, declined, &stamp) {
            Ok(Some(written)) => written,
            Ok(None) => return empty_answer(PullEnd::Empty),
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!(
                        "`{name}` has no ready step for request {request_id}, and its Empty \
                         receipt could not be written: {error}; nothing was claimed"
                    ),
                )
                    .into_response();
            }
        };
    if let Some(ingress) = ingress {
        ingress.enter(Phase::EmptyReceiptWrite);
    }
    match state
        .jobs
        .record_empty_pull(ingress, request_id, receipt, event)
        .await
    {
        Ok(written) => {
            let (original, end) = match written {
                EmptyPullWrite::Recorded(receipt) => (receipt, PullEnd::Empty),
                EmptyPullWrite::Replayed(receipt) => (receipt, PullEnd::Replayed),
            };
            // Another answer committed under this request first. Its
            // packet's read scope is the receipt door's to judge.
            if !original.is_empty_pull() {
                return (
                    StatusCode::CONFLICT,
                    format!(
                        "request {request_id} already holds a claimed or refused original; read it at \
                         GET /api/stations/claims/{request_id}"
                    ),
                )
                    .into_response();
            }
            match crate::station_claim::replay(&original, &user.id, name, request_id) {
                Ok(()) => selection_receipt_response(original, end),
                Err(error) => (StatusCode::CONFLICT, error.to_string()).into_response(),
            }
        }
        Err(error) => {
            let error = match ingress {
                Some(ingress) => ingress.name_phases(error),
                None => error,
            };
            let status = match error {
                JobsError::SelectionConflict(_) => StatusCode::CONFLICT,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (
                status,
                format!(
                    "`{name}` has no ready step for request {request_id}, and its Empty receipt \
                     was not stored: {error}; nothing was claimed"
                ),
            )
                .into_response()
        }
    }
}

/// What a pull chooses its head from.
enum Population {
    /// From an adapter that says which version of each row it read.
    Versioned(Arc<crate::selection_population::PreparedPopulation>),
    /// From the list, by an adapter that keeps no row versions.
    Listed(Vec<crate::selection_population::Packet>),
}

impl Population {
    fn packets(&self) -> &[crate::selection_population::Packet] {
        match self {
            Self::Versioned(prepared) => prepared.packets(),
            Self::Listed(packets) => packets,
        }
    }
}

/// Every open packet `scope` admits, with its steps as stored.
async fn selection_population<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    scope: &JobScope,
) -> Result<Population, JobsError> {
    if let Some(prepared) = state.jobs.prepared_population(scope).await? {
        return Ok(Population::Versioned(Arc::new(prepared)));
    }
    resolved_open_packets(state, scope.clone(), &BTreeMap::new())
        .await
        .map(Population::Listed)
}

/// Every packet in the caller's scope that is worked above its own
/// priority, and for whom (backlog 95c4b516): what `boss dispatch`'s
/// urgent-first door ranks a packet by, so it cannot disagree with a pull.
pub(super) async fn lent_ranks<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let predicate = match readable_predicate(&state, &user).await {
        Ok(predicate) => predicate,
        Err(response) => return response,
    };
    let scope = JobScope::from_predicate(&user, &predicate);
    match LentRanks::read(state.jobs.as_ref(), &scope).await {
        Ok(lent) => Json(serde_json::json!({ "lent": lent })).into_response(),
        Err(error) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
    }
}

/// Read unassigned urgent work under the caller's job scope and step grant.
pub(super) async fn urgent_station_work<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let predicate = match readable_predicate(&state, &user).await {
        Ok(predicate) => predicate,
        Err(response) => return response,
    };
    let scope = JobScope::from_predicate(&user, &predicate);
    let update_scope = match state.policy.ask(&user, controls::UPDATE_STEP).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(error) => return error.into_response(),
    };
    let registry = match stations_or_503(&state) {
        Ok(registry) => registry,
        Err(response) => return response,
    };
    let read = async {
        let agents = state.agents.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("urgent station actor registry unavailable".into())
        })?;
        let rows = agents
            .list()
            .await
            .map_err(|e| JobsError::Storage(e.to_string()))?;
        let mut matches = rows
            .iter()
            .filter(|row| row.id == user.id || row.aliases.contains(&user.id));
        let Some(agent) = matches.next() else {
            // Native automation selection requires a registered model.
            return Ok(Vec::new());
        };
        if matches.next().is_some() || agent.default_model.trim().is_empty() {
            return Err(JobsError::SelectionConflict(
                "the caller's station eligibility cannot be resolved".into(),
            ));
        }
        let kinds = state.kind_registry.as_ref().ok_or_else(|| {
            JobsError::SelectionConflict("urgent station protocol registry unavailable".into())
        })?;
        let stations = registry
            .list_active()
            .await
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?;
        let active = kinds
            .list_active(None)
            .await
            .map_err(|error| JobsError::SelectionConflict(error.to_string()))?
            .into_iter()
            .map(|row| (row.kind.clone(), row))
            .collect();
        let population = selection_population(&state, &scope).await?;
        let packets = population.packets();
        let protocols = prepare_tree_protocols(
            kinds.as_ref(),
            packets
                .iter()
                .map(|(job, _)| (job.kind.clone(), job.workflow_version))
                .collect(),
        )
        .await?;
        let review_cars = packets.iter().filter_map(|(job, steps)| {
            (job.kind == crate::regions::CAR_KIND
                && steps.iter().any(|step| {
                    step.status == StepStatus::Ready && crate::eligibility::is_review(step)
                }))
            .then_some(job)
        });
        let executor = crate::station_claim::PullExecutor {
            run_agents: Some(review_run_agents(state.jobs.as_ref(), review_cars).await?),
            repair_reviewers: repair_reviewers(&state, packets).await,
            ..crate::station_claim::PullExecutor::from_user(&user, Some(agent))
        };
        let inputs = crate::station_claim::TreePullInputs {
            stations,
            protocols,
            feed_stop: None,
            declined: BTreeSet::new(),
        };
        crate::station_claim::unnamed_urgent_candidates(
            packets,
            &scope,
            &active,
            &inputs,
            &executor,
            &agent.stations,
            state
                .publisher
                .stamp_with_actor(state.publisher.default_actor())
                .await
                .timestamp,
            |job, step| step_writable(&user, &update_scope, Some(job), step),
        )
    };
    match tokio::time::timeout(crate::station_claim::SELECTION_PRE_COMMIT_BUDGET, read).await {
        Ok(Ok(data)) => Json(serde_json::json!({"actor": user.id, "data": data})).into_response(),
        Ok(Err(error)) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the urgent station candidate read exceeded its deadline",
        )
            .into_response(),
    }
}

/// The reviewers each ready repair in `packets` is barred from, by build
/// step id, read by the claim door's own reader (review 96385ebe of car
/// 8d5b521c). Only a step a CHANGES return left its note on costs a read.
/// One that cannot be judged is kept as unreadable and named in the log:
/// the door refuses it to every seat, and one bad note must not stop the
/// station for all of them.
async fn repair_reviewers<R, B>(
    state: &JobsApiState<R, B>,
    packets: &[crate::selection_population::Packet],
) -> BTreeMap<String, Option<Vec<String>>>
where
    R: JobsRepository + 'static,
    B: EventBus + 'static,
{
    let mut barred = BTreeMap::new();
    for (job, steps) in packets {
        for step in steps.iter().filter(|step| step.status == StepStatus::Ready) {
            match super::steps::changes_repair_reviewers(state, job, step).await {
                Ok(reviewers) if reviewers.is_empty() => {}
                Ok(reviewers) => {
                    barred.insert(step.id.to_string(), Some(reviewers));
                }
                Err(error) => {
                    tracing::warn!(
                        packet = %job.id, step = %step.id, %error,
                        "a station pull passes over a CHANGES repair whose reviewer cannot be verified"
                    );
                    barred.insert(step.id.to_string(), None);
                }
            }
        }
    }
    barred
}

/// The agent of the run each candidate review's car names, by car id
/// (backlog 74515a2c, design efb0e44d): the caller selects its review
/// cars; their runs are read in one batch. A run absent from that
/// successful batch contributes no editor fact.
pub(super) async fn review_run_agents<'a, R: JobsRepository + ?Sized>(
    jobs: &R,
    cars: impl IntoIterator<Item = &'a Job>,
) -> Result<BTreeMap<String, String>, JobsError> {
    let wanted: Vec<(String, boss_core::job::JobId)> = cars
        .into_iter()
        .filter_map(|job| {
            let run = crate::eligibility::car_run(job)?;
            let run = uuid::Uuid::parse_str(run).ok()?;
            Some((job.id.to_string(), boss_core::job::JobId::from_uuid(run)))
        })
        .collect();
    if wanted.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<boss_core::job::JobId> = wanted.iter().map(|(_, run)| *run).collect();
    let runs: BTreeMap<String, String> = jobs
        .get_jobs(&ids)
        .await?
        .into_iter()
        .filter_map(|run| {
            let agent = run.metadata.get("agent")?.as_str()?.trim().to_string();
            (!agent.is_empty()).then(|| (run.id.to_string(), agent))
        })
        .collect();
    Ok(wanted
        .into_iter()
        .filter_map(|(car, run)| runs.get(&run.to_string()).map(|agent| (car, agent.clone())))
        .collect())
}

/// The refusal body every door returns for `not-the-reviewer`, so the
/// claim and nomination doors say the same thing.
pub(super) fn reviewer_refusal_body(
    refused: crate::eligibility::ReviewerRefusal<'_>,
    step: &boss_core::job::Step,
    holder: &str,
) -> serde_json::Value {
    let mut body = match refused {
        crate::eligibility::ReviewerRefusal::IsTheReviewer { actor, run } => serde_json::json!({
            "error": "the seat that reviewed this car cannot hold its release",
            "reviewer": actor,
            "reviewer_run": run,
        }),
        crate::eligibility::ReviewerRefusal::NoReviewerRecorded => serde_json::json!({
            "error": "this car records no reviewer whose agent could be read, so no seat may \
                      hold its release",
        }),
    };
    body["step_id"] = serde_json::json!(step.id);
    body["holder"] = serde_json::json!(holder);
    body["rule"] = serde_json::json!("not-the-reviewer");
    body
}

/// The protocols a pull's packets are pinned to, in one read of the
/// registry. A known missing exact version leaves its packets ineligible.
async fn prepare_tree_protocols(
    kinds: &dyn WorkflowRegistry,
    pins: BTreeSet<(String, i32)>,
) -> Result<Vec<WorkflowSpec>, JobsError> {
    kinds
        .get_versions(&pins)
        .await
        .map_err(|error| JobsError::SelectionConflict(error.to_string()))
}

/// THE RECEIPT DOOR — what the store holds for one station pull's request
/// id, read and nothing else (backlog 614c2bb7, decided 2026-11-18). The
/// CLI journals each pull's request id and replays it until the server
/// answers for it, because a claim whose answer was lost may have
/// committed. A refused `claim-next` cannot settle that: the native read
/// expires "before commit dispatch" ahead of ever reading the store, so
/// the refusal says nothing about a receipt. And claim-next cannot read
/// the store after its refusal either — that is a second port read past
/// its ingress cut, which the native deadline tests forbid (car ebd06d09,
/// gate-run e8545c67). So the read is its own request.
///
/// 200 is the stored original, under the replay's identity rule (the
/// receipt's actor is the caller) and the caller's current read scope on
/// its packet; an Empty pull's original names no packet and goes to its
/// actor alone (design ecc45bb1). 404 says the store holds nothing for the id, and names the
/// id in a JSON body, so a server without this route — whose 404 is bare —
/// can never be read as "no receipt". A failed read is a 500. A committed
/// selection stores its receipt in its claim's transaction, so a 404
/// means nothing committed under the id as of this read.
pub(super) async fn station_claim_receipt_read<R: JobsRepository, B: EventBus>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(raw): Path<String>,
    CurrentUser(user): CurrentUser,
) -> Response {
    // Policy first, then the id: a typed path rejected a malformed id with
    // a 400 before policy was ever asked, and every jobs read asks policy
    // (every_jobs_read_asks_policy_or_is_named_public, gate-run 7f7bb6b5).
    let predicate = match readable_predicate(&state, &user).await {
        Ok(predicate) => predicate,
        Err(response) => return response,
    };
    let Ok(request_id) = uuid::Uuid::parse_str(&raw) else {
        return (
            StatusCode::BAD_REQUEST,
            format!("`{raw}` is not a selection request id"),
        )
            .into_response();
    };
    let receipt = match state.jobs.station_claim_receipt(request_id).await {
        Ok(Some(receipt)) => receipt,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"request_id": request_id, "receipt": null})),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("reading the selection receipt for {request_id}: {error}"),
            )
                .into_response();
        }
    };
    if receipt.get("actor").and_then(serde_json::Value::as_str) != Some(user.id.as_str()) {
        return (
            StatusCode::FORBIDDEN,
            "selection receipt belongs to another actor",
        )
            .into_response();
    }
    // An Empty pull's original names no packet whose read scope could
    // judge it (design ecc45bb1 Q1, item 2ae53ee2). The actor check above
    // already confines it to the caller that made the request, which is
    // no wider than a claimed receipt's reach.
    if receipt.is_empty_pull() {
        return (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            receipt.into_json(),
        )
            .into_response();
    }
    let Some(id) = receipt
        .pointer("/selected/job_id")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_job_id)
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            "selection receipt lacks its packet identity",
        )
            .into_response();
    };
    let scope = JobScope::from_predicate(&user, &predicate);
    match state.jobs.get_job(&id).await {
        Ok(Some(job)) if scope.admits(&job) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            receipt.into_json(),
        )
            .into_response(),
        Ok(_) => (
            StatusCode::FORBIDDEN,
            "selection receipt packet is outside current read scope",
        )
            .into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

pub(super) fn selection_receipt_response(
    receipt: crate::station_claim::SelectionReceipt,
    outcome: PullEnd,
) -> Response {
    // A replayed Empty original answers as its pull did, 204, so a pull
    // whose answer was lost ends where it would have; its original is the
    // receipt door's to serve (design ecc45bb1 Q1, item 2ae53ee2). A 201
    // would read as a claim to a CLI, which asks it for a claimed step.
    if receipt.is_empty_pull() {
        return empty_answer(outcome);
    }
    (
        if receipt["outcome"] == "resource-refused" {
            StatusCode::CONFLICT
        } else {
            StatusCode::CREATED
        },
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        axum::Extension(outcome),
        receipt.into_json(),
    )
        .into_response()
}

fn empty_answer(outcome: PullEnd) -> Response {
    (StatusCode::NO_CONTENT, axum::Extension(outcome)).into_response()
}

#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) fn stations_or_503<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
) -> Result<&Arc<dyn StationRegistry>, Response> {
    state.stations.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "station registry not configured",
        )
            .into_response()
    })
}

/// The ACTIVE Workflow row per kind — what a step's agent block
/// resolves against ([`crate::agent_spec::resolved`]) and what
/// `station_reach` measures drift from.
///
/// Best-effort, and the degraded answer is the pre-51aef4dd one: with
/// no registry wired, or a read that fails, nothing resolves and each
/// station answers from the packets' own projections, as it did before
/// — a queue that still holds everything it held, rather than a
/// refusal that holds nothing.
pub(super) async fn active_rows<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
) -> BTreeMap<String, crate::registry::WorkflowSpec> {
    match &state.kind_registry {
        Some(reg) => reg
            .list_active(None)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.kind.clone(), row))
            .collect(),
        None => BTreeMap::new(),
    }
}

/// The open packets `scope` reaches, each with its steps RESOLVED
/// against its kind's ACTIVE row — the one set every reader that
/// counts a station's members evaluates the predicate over. The load
/// and the yard's marshalling read (which the regions map and the
/// borders both take) each listed and resolved their own copy until
/// 2026-09-23, and the yard's copy never resolved: the agent station
/// read 213 in the load and 170 on the map (backlog 6c06ef65). One
/// definition, so the two cannot disagree again (CLAUDE.md §9a).
///
/// A step read that fails is an error, never an empty step list: a
/// packet with no steps matches no step clause, so it would drop out
/// of the count instead of failing the read.
pub(super) async fn resolved_open_packets<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    scope: crate::port::JobScope,
    active: &BTreeMap<String, crate::registry::WorkflowSpec>,
) -> Result<Vec<(boss_core::job::Job, Vec<boss_core::job::Step>)>, crate::port::JobsError> {
    Ok(state
        .jobs
        .open_packets(&scope)
        .await?
        .iter()
        .map(|packet| {
            let (job, steps) = packet.as_ref();
            let steps = crate::agent_spec::resolved_steps(steps, active.get(&job.kind));
            (job.clone(), steps)
        })
        .collect())
}

fn station_err_response(err: StationError) -> Response {
    match err {
        StationError::NotFound(msg) => (StatusCode::NOT_FOUND, msg).into_response(),
        StationError::Conflict(msg) => (StatusCode::CONFLICT, msg).into_response(),
        StationError::Invalid(msg) => (StatusCode::BAD_REQUEST, msg).into_response(),
        // 422, not 400: the spec parsed and is well-formed JSON — it
        // just describes a queue that cannot behave as declared. Body
        // is the same `{ok, problems}` shape `_validate` returns, so
        // the editor renders a refused publish exactly like a failed
        // dry run.
        StationError::Unviable(problems) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(lint_result_json(&problems)),
        )
            .into_response(),
        StationError::Storage(msg) => (StatusCode::INTERNAL_SERVER_ERROR, msg).into_response(),
    }
}

/// The lint result body — `{ok, problems}`. One definition shared by
/// the author-time dry run (200) and the publish refusal (422).
fn lint_result_json(problems: &[crate::station_lint::StationLintError]) -> serde_json::Value {
    serde_json::json!({
        "ok": problems.is_empty(),
        "problems": crate::station_lint::problems_json(problems),
    })
}

/// The caller's packet-read predicate, or the refusal every station
/// read owes a caller who may read no packets.
///
/// One definition for the four read surfaces, because the posture is
/// one decision. Until 2026-09-23 each answered a denied scope with
/// `{"data": [], "total": 0}` and a 200 — the same bytes an idle
/// network sends — so a caller who could read nothing was told there
/// was nothing, and a board rendered it as calm (backlog 8dcd28ce).
/// A refused scope refuses: 403, naming the caller.
///
/// Refused on the TRANSLATED scope, not only `Predicate::None`: a
/// `DepartmentIs` grant for another department also translates to
/// [`JobScope::None`], and the queue it produced was the same empty
/// 200 for the same reason.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
async fn readable_predicate<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<boss_policy_client::Predicate, Response> {
    let predicate = state
        .policy
        .scope_of(user, controls::READ_JOB)
        .await
        .map_err(|e| e.into_response())?;
    match JobScope::from_predicate(user, &predicate) {
        JobScope::None => Err((
            StatusCode::FORBIDDEN,
            format!(
                "{} (role {}) may read no packets, so no station can be evaluated for them",
                user.id, user.role
            ),
        )
            .into_response()),
        _ => Ok(predicate),
    }
}

/// Station authoring is a network-configuration change, so it is
/// gated on the `workflow` resource — the same privilege that governs
/// the other registries a protocol is assembled from. A reader who
/// may see queues still cannot redraw them.
async fn station_policy_check<R: JobsRepository, B: EventBus>(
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

/// Q's effective registry: the authored rows PLUS the stations the
/// active protocol set requires.
///
/// Two sources, one list, authored wins — the merge rule lives in
/// [`derived_stations`], which drops a projected row whose name is
/// already authored. Reading them together HERE rather than
/// materialising derived rows into the table is deliberate: a
/// projection persisted is a second copy that can go stale the moment
/// a protocol is published, and the whole reason the constraint
/// stations were never hand-authored is that keeping fifty-one rows in
/// step with the protocols is work nobody does.
///
/// A protocol-set read failure is an ERROR, not a fallback to the
/// authored rows. Serving four stations where there should be
/// fifty-five, with a 200 and no explanation, is the exact shape of
/// defect this whole change exists to remove.
pub(super) async fn effective_stations<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn StationRegistry>,
) -> Result<Vec<StationSpec>, Response> {
    station_listing(state, reg).await.map(|(rows, _)| rows)
}

// Keep the fallback beside the list. The station row is an authored
// declaration and is also read by clients that reject new row fields.
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum DefaultAdmission {
    Active { kind: &'static str, version: i32 },
    Absent,
    Unavailable,
}

async fn station_listing<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn StationRegistry>,
) -> Result<(Vec<StationSpec>, DefaultAdmission), Response> {
    use crate::station_frames::DEFAULT_ADMISSION_WORKFLOW;

    let authored = reg.list_active().await.map_err(station_err_response)?;

    // No workflow registry wired: the same explicit seam every other
    // optional adapter keeps. There are no protocols to project from,
    // so the authored rows ARE the registry — not a degraded view of it.
    let Some(kinds) = state.kind_registry.as_ref() else {
        return Ok((authored, DefaultAdmission::Unavailable));
    };
    let workflows = kinds.list_active(None).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot project stations — protocol set unreadable: {e}"),
        )
            .into_response()
    })?;

    let default_admission =
        crate::stations::active_admission_workflow(DEFAULT_ADMISSION_WORKFLOW, &workflows).map_or(
            DefaultAdmission::Absent,
            |workflow| DefaultAdmission::Active {
                kind: DEFAULT_ADMISSION_WORKFLOW,
                version: workflow.version,
            },
        );
    let names: Vec<String> = authored.iter().map(|s| s.name.clone()).collect();
    let now = boss_clock_client::now_from(&state.clock).await;
    let mut all = authored;
    all.extend(derived_stations(&workflows, &names, now));
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((all, default_admission))
}

/// One station by name, resolved the way EVERY reader of a station
/// must resolve one: the authored row first, then the projection the
/// listing serves — the same two sources in the same order.
///
/// It is a function because it was two (923b6571, 2026-09-19). The
/// queue read fell back to the projection and the CLAIM did not, so a
/// claim naming a DERIVED station answered 404 — and since every
/// `(role, model)` agent inbox is derived (nothing authors
/// `a.platform-admin.opus-5-1m`; it is projected from the protocols'
/// agent blocks), no agent could claim from its own queue. A queue
/// that renders but cannot be claimed from is a display, not a
/// station. §9a: one definition, because two lookups of the same fact
/// drifted.
pub(super) async fn station_by_name<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn StationRegistry>,
    name: &str,
) -> Result<StationSpec, Response> {
    match reg.get_active(name).await {
        Ok(s) => Ok(s),
        Err(StationError::NotFound(msg)) => effective_stations(state, reg)
            .await?
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| station_err_response(StationError::NotFound(msg))),
        Err(e) => Err(station_err_response(e)),
    }
}

/// `GET /api/stations` — every active station row. The registry rows
/// themselves carry no packet data; the policy gate is the one every
/// station read shares ([`readable_predicate`]: a caller who may read
/// no packets is refused, not shown an empty registry).
///
/// The envelope's `default_admission` names the active fallback for a
/// standing station with an id and no declared `admits_with` (631e65d8;
/// [`StationSpec::admission_kind`]). A draft leaves it absent, and an
/// unwired workflow registry leaves it unavailable. A configured registry
/// that fails to read still fails the request. This field does not decide
/// whether a hand-off is allowed.
///
/// `?under=<id or name>` is THE TREE READ (T2+T5 of design 4b27a65a,
/// backlog 3f58c823): see [`station_tree_read`].
pub(super) async fn list_stations<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<StationListQuery>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = readable_predicate(&state, &user).await {
        return r;
    }
    match station_listing(&state, reg).await {
        Ok((rows, default_admission)) => match query.under {
            Some(under) => station_tree_read(&state, &user, &rows, &under, default_admission).await,
            None => {
                let total = rows.len();
                Json(serde_json::json!({
                    "data": rows,
                    "total": total,
                    "default_admission": default_admission,
                }))
                .into_response()
            }
        },
        Err(r) => r,
    }
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct StationListQuery {
    under: Option<String>,
}

/// `GET /api/stations?under=<id or name>` — the subtree under one
/// station, root first then depth-first, each row with its ADDRESS
/// derived from the tree as the registry holds it now (never stored), its
/// depth and its children; and beside it the pools the subtree holds
/// from — every active pool when `under` is the root, which holds them
/// all — each `host:<node>` pool joined to its node read LIVE from the
/// estate registry, so the read serves the real boxes, not a copy.
///
/// Every gap is named, never filled: a pool list that cannot be read is
/// `pools_unavailable`, a host pool no estate row answers is
/// `host_unavailable` on that pool, an estate the caller may not read is
/// `hosts_unavailable`, and a live node no host pool declares is listed
/// in `hosts_without_pool`. Each node carries its `machines`, the
/// automation rows that name it, and an automation registry this read
/// cannot reach is `machines_unavailable`. `outside_tree` names the active rows (authored
/// or projected) that declare no `id`. 404 when no tree row is `under`.
async fn station_tree_read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    rows: &[StationSpec],
    under: &str,
    default_admission: DefaultAdmission,
) -> Response {
    // A station's machines are the automation rows that name it (backlog
    // 096a4354). A registry this read cannot reach is a named gap, and
    // every node's list is then empty rather than guessed.
    let (automations, machines_unavailable) = match state.agents.as_ref() {
        None => (
            Vec::new(),
            Some("the automation registry is not configured on this server".to_string()),
        ),
        Some(agents) => match agents.list_automations().await {
            Ok(rows) => (rows, None),
            Err(e) => (
                Vec::new(),
                Some(format!("the automation registry could not be read: {e}")),
            ),
        },
    };
    let nodes = match crate::station_tree::subtree(rows, &automations, under) {
        Ok(nodes) => nodes,
        Err(why) => return (StatusCode::NOT_FOUND, why).into_response(),
    };
    let is_root = nodes.first().is_some_and(|n| n.station.parent.is_none());
    let held: std::collections::BTreeSet<&str> = nodes
        .iter()
        .flat_map(|n| n.station.allocation.keys().map(String::as_str))
        .collect();
    let (pools, pools_unavailable) = match state.jobs.active_resource_pools().await {
        Ok(all) => (
            all.into_iter()
                .filter(|p| is_root || held.contains(p.name.as_str()))
                .collect::<Vec<_>>(),
            None,
        ),
        Err(e) => (
            Vec::new(),
            Some(format!("the pool registry could not be read: {e}")),
        ),
    };
    let (estate, hosts_unavailable) =
        match super::jobs::estate_read_refusal(state, user, "the estate registry").await {
            Some(_) => (
                None,
                Some("this caller may not read the estate registry".to_string()),
            ),
            None => match state.jobs.list_estate_nodes().await {
                Ok(nodes) => (Some(nodes), None),
                Err(e) => (
                    None,
                    Some(format!("the estate registry could not be read: {e}")),
                ),
            },
        };
    let pool_rows: Vec<serde_json::Value> = pools
        .iter()
        .map(|p| {
            let mut row = serde_json::json!({ "pool": p });
            if let Some(node) = crate::station_tree::host_of(&p.name) {
                match estate.as_ref().map(|e| e.iter().find(|n| n.id == node)) {
                    Some(Some(found)) => row["host"] = serde_json::json!(found),
                    Some(None) => {
                        row["host_unavailable"] =
                            serde_json::json!(format!("no estate node `{node}` is declared"))
                    }
                    None => row["host_unavailable"] = serde_json::json!(hosts_unavailable),
                }
            }
            row
        })
        .collect();
    let hosts_without_pool: Vec<&str> = if is_root {
        estate
            .iter()
            .flatten()
            .filter(|n| !n.retired)
            .filter(|n| {
                !pools
                    .iter()
                    .any(|p| crate::station_tree::host_of(&p.name) == Some(n.id.as_str()))
            })
            .map(|n| n.id.as_str())
            .collect()
    } else {
        Vec::new()
    };
    let outside_tree: Vec<&str> = rows
        .iter()
        .filter(|s| s.id.is_none())
        .map(|s| s.name.as_str())
        .collect();
    let total = nodes.len();
    Json(serde_json::json!({
        "under": nodes.first().map(|n| &n.station.name),
        "data": nodes,
        "total": total,
        "pools": pool_rows,
        "pools_unavailable": pools_unavailable,
        "hosts_unavailable": hosts_unavailable,
        "machines_unavailable": machines_unavailable,
        "hosts_without_pool": hosts_without_pool,
        "outside_tree": outside_tree,
        "default_admission": default_admission,
    }))
    .into_response()
}

/// `GET /api/stations/load` — every station's depth and the age of
/// the oldest packet waiting in it, in one call.
///
/// WHY IT EXISTS. Reading congestion across the network meant calling
/// each station's queue in turn: on 2026-08-17 that was 55 round
/// trips, each re-fetching an overlapping packet set. The flow board
/// (Q1: "the station is the unit") and M's matchmaking both want the
/// same answer, so it is one surface rather than two.
///
/// AGE, NOT DEPTH, IS THE SIGNAL (flow-board Q2). Depth is close to
/// meaningless without a drain rate — ten role queues each read
/// exactly 48 the day this was written and none was a bottleneck, they
/// were a bug. Age needs no rate to interpret. So `oldest_age_days` is
/// what the board sorts by; depth rides along because a reader wants both.
///
/// WHAT `oldest_age_days` ACTUALLY MEASURES, stated rather than
/// implied: the age of the oldest MEMBER PACKET, from its `opened_on`.
/// That is packet age, not time-in-this-queue — a packet that spent
/// eight days in review before arriving here reads as eight days old
/// on arrival. Station membership is a packet-level predicate, so a
/// packet-level age is the honest per-station figure; it over-reports
/// rather than under-reports, which is the safer direction for a
/// congestion signal. The STEP-level answer — how long has this
/// obligation waited, from the `became_ready_at` stamp — is the
/// queue-age lens, `GET /api/jobs/queue-age` (2a0b034e), and a row whose
/// predicate names a step carries its summary here: `ready_steps`, the
/// members READY at that step, and `oldest_ready_since` /
/// `oldest_ready_age_days`, the longest any of them has been ready (null
/// for a row that names no step; backlog 84d94505).
///
/// OPEN PACKETS ONLY. Stations with a `terminal_window_days` also hold
/// recently-departed packets so a filer can see an outcome; those are
/// not congestion and are excluded here, so a load figure can be lower
/// than the same station's queue length.
///
/// A ROW WITH A `feed_limit` CARRIES ITS FEED (backlog f8ae2894): the
/// builder runs in progress at the stations that feed it plus this row's
/// own `depth`, the limit, the room, and what each number counted, or why
/// it was not read ([`crate::station_feed`]). Every other row's `feed` is
/// null. It refuses nothing. Such a row's members, and so its `depth`, are
/// its queue's, predicate or tree address (backlog 98a38ff6); every other
/// row's are its predicate's alone.
///
/// Cost: paged packet reads plus one batched step read, shared across
/// every station's predicate evaluation, and the open runs with theirs
/// when a row declares a feed limit.
pub(super) async fn stations_load<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    // A caller who may read no packets is refused (403), not shown a
    // network with every depth at zero (backlog 8dcd28ce).
    let predicate = match readable_predicate(&state, &user).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let stations = match effective_stations(&state, reg).await {
        Ok(s) => s,
        Err(r) => return r,
    };

    let scope = JobScope::from_predicate(&user, &predicate);

    // The ACTIVE protocol per kind, read ONCE — the second half of the
    // omission question `station_reach` answers, and the row each
    // packet's agent block resolves against (backlog 51aef4dd), so the
    // depth here and the queue an agent reads count the same members.
    let active = active_rows(&state).await;

    // The runs BEFORE the packets, because a run leaves the feed's one
    // half for the other: it files its gate-run, then ends its building.
    // Read this way round, a hand-off between the two reads is counted at
    // both; the other way round it is counted at neither, and a count
    // that is short starts a build (backlog f8ae2894).
    let feed_runs = match stations.iter().any(|s| s.feed_limit.is_some()) {
        true => open_runs(&state, &scope).await,
        false => Ok(Vec::new()),
    };

    // Fetched ONCE and shared. Every constraint station matches on a
    // step, so per-station fetching would re-read the same rows 55
    // times.
    let packets = match resolved_open_packets(&state, scope.clone(), &active).await {
        Ok(p) => p,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    // The held cars owed a repair, which the feeds name beside their count
    // and never in it (6e5570d0), off the same packets (backlog f70c4726).
    let feed_owed = match stations.iter().any(|s| s.feed_limit.is_some()) {
        true => owed_repairs(&state, &scope, &packets).await,
        false => Ok(Vec::new()),
    };

    let now = boss_clock_client::now_from(&state.clock).await;
    let today = now.date_naive();
    // Membership first, rows second: a row's `also_elsewhere` needs every
    // station's members before any row can be written.
    //
    // A ROW THAT DECLARES A FEED LIMIT IS COUNTED AS ITS QUEUE COUNTS IT
    // (backlog 98a38ff6): its predicate OR its tree address
    // ([`at_station`]), because the limit is judged against this depth
    // and the feed says it read `GET /api/stations/<name>/queue`. The
    // review station's tagged predicate holds no packet, and a car stands
    // there by its step's address: on 2026-12-05 11:45Z its queue held 20
    // and this read served 0, which a limit of six reads as room for six.
    // Every other row keeps its predicate alone, which is cheap; placing
    // a packet by address reads its pinned protocol. A row whose members
    // cannot be placed keeps its predicate's count and its feed says why,
    // never a count of what could be placed.
    let mut memberships: Vec<(
        StationSpec,
        Vec<&(boss_core::job::Job, Vec<boss_core::job::Step>)>,
    )> = Vec::new();
    let mut unplaced: BTreeMap<String, String> = BTreeMap::new();
    let mut placing = Placing::default();
    // A per-actor station binds to the caller, exactly as its own queue
    // endpoint does; an unbindable one holds nothing rather than
    // everything.
    for bound in stations
        .iter()
        .filter_map(|spec| spec.bind_self(self_id(&user)))
    {
        let by_predicate = || -> Vec<_> {
            packets
                .iter()
                .filter(|(job, steps)| bound.predicate.matches(job, steps))
                .collect()
        };
        let members = match bound.feed_limit.is_some() && bound.id.is_some() {
            false => by_predicate(),
            true => match queue_members(&state, reg, &bound, &packets, &mut placing).await {
                Ok(members) => members,
                Err(why) => {
                    unplaced.insert(bound.name.clone(), why);
                    by_predicate()
                }
            },
        };
        memberships.push((bound, members));
    }
    // STATIONS OVERLAP, so the depths do not add up to the work. A
    // packet stands at every station whose predicate it matches: on
    // 2026-09-23 the marshalling sidings summed to 517 over 303 distinct
    // packets — all 213 in the agent station also stood in
    // q.platform-admin.task — and nothing on the board said so (backlog
    // 140a2222). How many stations each packet stands at, counted over
    // the rows this read returns, so `distinct_packets` and each row's
    // `also_elsewhere` are figures the server counted, not ones a reader
    // has to derive by joining N queue reads by id.
    let standings: BTreeMap<String, usize> = memberships
        .iter()
        .flat_map(|(_, members)| members.iter().map(|(job, _)| job.id.to_string()))
        .fold(BTreeMap::new(), |mut acc, id| {
            *acc.entry(id).or_insert(0) += 1;
            acc
        });
    // When each outstanding step went ready, off the queue-age lens's own
    // read, so a row dates its oldest READY step by the step's wait beside
    // the packet's age (backlog 84d94505).
    let ready_since: BTreeMap<String, chrono::DateTime<chrono::Utc>> =
        match state.jobs.queue_age(&scope).await {
            Ok(ages) => ages
                .into_iter()
                .map(|r| (r.step_id.to_string(), r.since))
                .collect(),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    let mut rows: Vec<serde_json::Value> = Vec::with_capacity(memberships.len());
    for (bound, members) in &memberships {
        let depth = members.len();
        let also_elsewhere = members
            .iter()
            .filter(|(job, _)| standings.get(&job.id.to_string()).is_some_and(|n| *n > 1))
            .count();
        let alarms = members
            .iter()
            .filter(|(job, _)| crate::alarm_items::is_alarm_item(job))
            .count();
        let oldest = members.iter().map(|(j, _)| j.opened_on).min();
        // The READY steps the predicate's own clause names, per member.
        // A station that names no step reads none: null, not a zero.
        let ready: Option<Vec<String>> = bound.predicate.step.as_ref().map(|clause| {
            members
                .iter()
                .flat_map(|(_, steps)| steps)
                .filter(|s| s.status == boss_core::job::StepStatus::Ready && clause.matches(s))
                .map(|s| s.id.to_string())
                .collect()
        });
        let oldest_ready = ready
            .iter()
            .flatten()
            .filter_map(|id| ready_since.get(id))
            .min();
        // A dead-end watch judges only whole views of queues whose step
        // predicate sees both ready work and current claims.
        let work_watch = whole(&scope).ok().and_then(|()| {
            if unplaced.contains_key(&bound.name) {
                return None;
            }
            body_for_work_watch(bound, members, &ready_since, &state.step_registry)
        });
        rows.push(serde_json::json!({
            "station": bound.name,
            "kind": bound.kind,
            // The Workflow kind the predicate holds, beside the STATION
            // kind above — what the Department Map links to the per-kind
            // drill-down (/it/operate/bottlenecks?kind=…). Null when the
            // predicate spans kinds (backlog c7c5c1de).
            "workflow_kind": bound.predicate.kind,
            "depth": depth,
            // Of `depth`, the backlog items an alarm rule filed, and what
            // is left without them (backlog 40cbb7ec, design 47c74967 D3).
            // `depth` itself stays the queue an agent reads here; the
            // backlog standing is the figure that leaves the alarms out,
            // so a firing watch never reads as the backlog growing.
            "alarms": alarms,
            "depth_less_alarms": depth - alarms,
            "oldest_opened_on": oldest,
            "oldest_age_days": oldest.map(|d| (today - d).num_days()),
            "ready_steps": ready.as_ref().map(Vec::len),
            "oldest_ready_since": oldest_ready,
            "oldest_ready_age_days": oldest_ready.map(|t| (now - *t).num_days().max(0)),
            "work_watch": work_watch,
            // Packets this station's own predicate CANNOT see — absent,
            // not deprioritised, because a projected key never reached
            // their step (backlog abda9ab4). `depth + unreachable` is
            // what depth should have been; zero on a network with no
            // drift, and zero for the stations that read no projected
            // key at all.
            "unreachable": crate::station_reach::unreachable_packets(bound, &packets, &active),
            // Members that also stand at another station in `data`.
            "also_elsewhere": also_elsewhere,
            "feed": crate::station_feed::read(
                bound,
                &stations,
                &feed_runs,
                whole(&scope).and_then(|()| match unplaced.get(&bound.name) {
                    Some(why) => Err(why.clone()),
                    None => Ok(members.as_slice()),
                }),
                &feed_owed,
                boss_clock_client::wall_now(),
            ),
        }));
    }
    let total = rows.len();
    Json(serde_json::json!({
        "as_of": now,
        "data": rows,
        "total": total,
        // Distinct packets across every row's members — what the depth
        // column sums to once each packet is counted once.
        "distinct_packets": standings.len(),
    }))
    .into_response()
}

/// One station's worker-eligible backlog. A missing ready stamp leaves
/// the age unread. A blocked or deferred packet is not eligible, and its
/// old wait cannot carry over a recent unblock. An active step counts
/// even if it is human work.
fn body_for_work_watch(
    station: &StationSpec,
    packets: &[&(boss_core::job::Job, Vec<boss_core::job::Step>)],
    ready_since: &BTreeMap<String, chrono::DateTime<chrono::Utc>>,
    step_types: &crate::step_registry::StepRegistry,
) -> Option<serde_json::Value> {
    use super::jobs::{ExpectedExecutor, expected_executor};
    use boss_core::actor::{ActorId, ExecutorKind};
    use boss_core::job::StepStatus::{Active, Ready};

    let matcher = station.predicate.step.as_ref()?;
    let statuses = &matcher.status_in;
    if !(statuses.is_empty() || statuses.contains(&Active) && statuses.contains(&Ready)) {
        return None;
    }
    let mut eligible_ready = 0;
    let mut active = 0;
    let mut oldest = None;
    let mut age_unread = false;
    for (job, steps) in packets {
        for step in steps.iter().filter(|step| matcher.matches(step)) {
            if step.status == Active && step.assignee_id.is_some() {
                active += 1;
            }
            if step.status != Ready
                || crate::block::withheld(job) != crate::block::Withheld::Open
                || crate::held_for_resources::held(step.status, &step.metadata).is_some()
                || step
                    .assignee_id
                    .as_ref()
                    .and_then(|id| id.parse::<ActorId>().ok())
                    .is_some_and(|actor| actor.executor_kind() == ExecutorKind::Human)
                || !matches!(
                    expected_executor(step, step_types.get(&step.kind)),
                    ExpectedExecutor::Agent | ExpectedExecutor::Automation
                )
            {
                continue;
            }
            eligible_ready += 1;
            match ready_since.get(&step.id.to_string()) {
                Some(ready_at) => {
                    let since = crate::block::resumed_at(&job.metadata)
                        .map_or(*ready_at, |unblocked_at| unblocked_at.max(*ready_at));
                    oldest = Some(oldest.map_or(since, |earlier| since.min(earlier)));
                }
                None => age_unread = true,
            }
        }
    }
    Some(serde_json::json!({
        "eligible_ready": eligible_ready,
        "active": active,
        "oldest_eligible_since": oldest.filter(|_| !age_unread),
    }))
}

/// The packets of `packets` standing at `spec` as its own queue counts
/// them, predicate or tree address ([`at_station`]), or why they could
/// not all be placed (backlog 98a38ff6). `placing` is kept across the
/// rows of one load read.
async fn queue_members<'p, R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn StationRegistry>,
    spec: &StationSpec,
    packets: &'p [(boss_core::job::Job, Vec<boss_core::job::Step>)],
    placing: &mut Placing,
) -> Result<Vec<&'p (boss_core::job::Job, Vec<boss_core::job::Step>)>, String> {
    let inside = match tree_addresses(reg, spec).await {
        Ok(inside) => inside,
        Err(refused) => {
            return Err(format!(
                "the station tree could not be read: {}",
                said(refused).await
            ));
        }
    };
    let mut members = Vec::new();
    for packet in packets {
        let (job, steps) = packet;
        match at_station(state, spec, inside.as_ref(), job, steps, placing).await {
            Ok(true) => members.push(packet),
            Ok(false) => {}
            Err(refused) => {
                return Err(format!(
                    "packet {} could not be placed: {}",
                    job.id,
                    said(refused).await
                ));
            }
        }
    }
    Ok(members)
}

/// What a refusal said, status and body, so the reason travels as text
/// into a field that is not itself a response.
async fn said(refused: Response) -> String {
    let status = refused.status();
    match axum::body::to_bytes(refused.into_body(), 64 * 1024).await {
        Ok(body) => format!("{status}: {}", String::from_utf8_lossy(&body)),
        Err(e) => format!("{status} (its body could not be read: {e})"),
    }
}

/// Whether `scope` reads every packet. A narrower one reads some of a
/// feed's runs and some of its depth, and nothing in either read says so.
fn whole(scope: &JobScope) -> Result<(), String> {
    match scope {
        JobScope::All => Ok(()),
        _ => Err("this caller does not read every packet".into()),
    }
}

/// Every open `agent-run` packet with its steps, for the feeds: whole, or
/// why it was not ([`crate::station_feed::read`]).
async fn open_runs<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    scope: &JobScope,
) -> Result<Vec<crate::station_feed::OpenFeedRun>, String> {
    whole(scope)?;
    state
        .jobs
        .open_feed_runs()
        .await
        .map_err(|error| error.to_string())
}

/// Every held car of `packets` the yard reads owed a repair
/// ([`crate::yard::held_car_owed`] on the run whose verdict stands), for
/// the feeds to name beside their count, never in it (backlogs f70c4726,
/// 6e5570d0): whole, or why it was not. A reviewer run the record does not
/// hold makes the list unread, never a car not owed.
async fn owed_repairs<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    scope: &JobScope,
    packets: &[(boss_core::job::Job, Vec<boss_core::job::Step>)],
) -> Result<Vec<crate::station_feed::OwedRepair>, String> {
    whole(scope)?;
    let held: Vec<(serde_json::Value, boss_core::job::JobId)> = packets
        .iter()
        .filter(|(job, _)| job.kind == crate::regions::CAR_KIND)
        .map(|(job, steps)| {
            serde_json::to_value(JobDetail::new(job.clone(), steps.clone()))
                .map_err(|e| format!("car {}: {e}", job.id))
        })
        .filter_map(|car| match car {
            Ok(car) if crate::car_release::held_review(&car).is_some() => {
                let run = crate::car_release::reviewer_of_record(&car).and_then(parse_job_id)?;
                Some(Ok((car, run)))
            }
            Ok(_) => None,
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<_, _>>()?;
    let ids: Vec<boss_core::job::JobId> = held.iter().map(|(_, run)| *run).collect();
    let runs: BTreeMap<String, serde_json::Value> = state
        .jobs
        .get_jobs(&ids)
        .await
        .map_err(|e| format!("the reviewer runs: {e}"))?
        .into_iter()
        .map(|job| {
            let id = job.id.to_string();
            serde_json::to_value(JobDetail::new(job, Vec::new()))
                .map(|run| (id, run))
                .map_err(|e| e.to_string())
        })
        .collect::<Result<_, _>>()?;
    let mut owed = Vec::new();
    for (car, run) in &held {
        let Some(car_id) = car.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let of_record = runs
            .get(&run.to_string())
            .ok_or_else(|| format!("car {car_id}: its reviewer run {run} is not in the record"))?;
        // This caller reads every packet ([`whole`]), so every run of the
        // car's review is readable. Only a run that ended without a verdict
        // costs the history read (backlog 44e257f0).
        let standing =
            super::release::standing_review_run(state.jobs.as_ref(), car, of_record, |_, _| true)
                .await
                .map_err(|e| format!("car {car_id}: its review history: {e:#}"))?;
        if crate::yard::held_car_owed(car, Some(&standing))
            == Some(crate::yard::HeldCarOwed::Repair)
        {
            owed.push(crate::station_feed::OwedRepair {
                car: car_id.to_string(),
                item: crate::car::build_packet(car).map(str::to_string),
                branch: car
                    .pointer("/metadata/branch")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            });
        }
    }
    Ok(owed)
}

/// The window `GET /api/stations/flow` counts over when the caller
/// names none. A day is the shortest window in which every queue on
/// this network has had a chance to be worked at least once, so a
/// shorter default would report "not draining" about queues that were
/// merely quiet overnight.
const DEFAULT_FLOW_WINDOW_HOURS: i64 = 24;
/// Thirty days. The window is a filter over the log, not a page, so
/// the cost of a wide one is a wider scan; this caps it.
const MAX_FLOW_WINDOW_HOURS: i64 = 720;

/// The default basis of `GET /api/stations/flow`: each station counted
/// over the step record's own two stamps ([`crate::station_window`]).
pub(super) const STEP_WINDOW_BASIS: &str = "step-window-v1";

#[derive(Debug, Deserialize, Default)]
pub(super) struct FlowQuery {
    window_hours: Option<i64>,
    basis: Option<String>,
}

/// The window's packets with every step resolved against its kind's
/// ACTIVE row, as [`resolved_open_packets`] resolves the open ones — one
/// definition of what a station holds, so its flow and its members are
/// counted over the same steps (backlog 6c06ef65). This door and the
/// IT map's marshalling read both count through it.
///
/// A packet no active row changes is handed on as it was read.
pub(super) fn resolved_window(
    packets: Vec<Arc<crate::station_window::WindowPacket>>,
    active: &BTreeMap<String, crate::registry::WorkflowSpec>,
) -> Vec<Arc<crate::station_window::WindowPacket>> {
    use crate::agent_spec::{resolved, resolves};
    packets
        .into_iter()
        .map(|packet| {
            let protocol = active.get(&packet.job.kind);
            if !packet.steps.iter().any(|s| resolves(&s.step, protocol)) {
                return packet;
            }
            Arc::new(crate::station_window::WindowPacket {
                job: packet.job.clone(),
                steps: packet
                    .steps
                    .iter()
                    .map(|s| crate::station_window::StampedStep {
                        step: resolved(&s.step, protocol),
                        ready_at: s.ready_at,
                    })
                    .collect(),
            })
        })
        .collect()
}

/// `GET /api/stations/flow` — arrivals and departures per station over
/// a window.
///
/// The default `step-window-v1` basis counts each station over the step
/// record, as the IT map's marshalling read counts it (design 7b8ed079,
/// "Station membership is read, not replayed", car 1): an ARRIVAL is a
/// step that became ready at the station in the window, a DEPARTURE a
/// step that completed there in it (`completed_at`), and what departed
/// is what was served — a skipped step records no completion and is
/// neither. The station's own predicate decides "there", bound to the
/// caller, over the caller's policy-scoped packets. Until this car the
/// default replayed the audit log into packet-membership spans, a
/// projection stale since 2026-10-30 (b3572a26) whose every station read
/// unavailable; nothing here reads it now.
///
/// The window is the clock port's, the instant the step stamps are
/// written on (`completed_at` and the ready flip both take the clock
/// port's `now`) and the one the map counts against.
///
/// ONE COUNT RULE (backlog 1d5a01be): a step is counted at either end
/// only where the record holds its whole stay, so `net` is the change in
/// the steps standing there; `unrecorded` is the moves the record holds
/// one end of. A row that declares its crossing marks (backlog 11fb5155)
/// is counted by them and says so in `counted_from`; its `net` is what
/// arrived less what departed, not a change in depth, because a packet can
/// leave such a station by neither mark.
///
/// `?basis=step-events` retains the distinct ready/done obligation cube
/// as a separate unit. Its global aggregate is unavailable to a narrow
/// grant; it never supplies fallback counts.
pub(super) async fn stations_flow<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(q): axum::extract::Query<FlowQuery>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    // Same read gate as every other station surface: a caller who may
    // read no packets is refused (403), never shown a calm network.
    let predicate = match readable_predicate(&state, &user).await {
        Ok(predicate) => predicate,
        Err(response) => return response,
    };
    let stations = match effective_stations(&state, reg).await {
        Ok(s) => s,
        Err(r) => return r,
    };

    let window_hours = q
        .window_hours
        .unwrap_or(DEFAULT_FLOW_WINDOW_HOURS)
        .clamp(1, MAX_FLOW_WINDOW_HOURS);
    if q.basis
        .as_deref()
        .is_some_and(|basis| basis != STEP_WINDOW_BASIS && basis != "step-events")
    {
        return (
            StatusCode::BAD_REQUEST,
            format!("flow basis must be {STEP_WINDOW_BASIS} or step-events"),
        )
            .into_response();
    }
    let scope = JobScope::from_predicate(&user, &predicate);
    if q.basis.as_deref() != Some("step-events") {
        return step_window_flow(&state, &user, &stations, scope, window_hours)
            .await
            .into_response();
    }
    // `wall_now()`, not `state.clock` — the sanctioned wall reading,
    // and the only correct one for THIS basis. The clock port answers
    // the BUSINESS question ("what day is it in this company's
    // timeline"), which on a demo deployment is the simulator's; the
    // cube counts the log's events, so its window has to be the same
    // instant the log's `created_at` is written on.
    let as_of = boss_clock_client::wall_now();
    let since = as_of - chrono::Duration::hours(window_hours);
    if scope != JobScope::All {
        let rows=stations.iter().map(|spec|serde_json::json!({"station":spec.name,"kind":spec.kind,
            "basis":"unavailable","arrived":null,"served":null,"net":null,
            "unavailable_reason":format!("the distinct-step cube is global; use {STEP_WINDOW_BASIS} for this authorized scope")})).collect::<Vec<_>>();
        return Json(
            serde_json::json!({"basis":"step-events","total":rows.len(),"data":rows,
            "window_hours":window_hours,"since":since,"as_of":as_of,"scope":scope}),
        )
        .into_response();
    }
    let cells = match state.jobs.step_flow_cube(since).await {
        Ok(c) => c,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    let rows: Vec<serde_json::Value> = stations
        .iter()
        .map(
            |spec| match crate::station_flow::station_flow(&spec.predicate, &cells) {
                Ok(flow) => serde_json::json!({
                    "station": spec.name,
                    "kind": spec.kind,
                    "basis": "step-events",
                    "arrived": flow.arrived,
                    "served": flow.served,
                    "net": flow.net(),
                    "unavailable_reason": serde_json::Value::Null,
                }),
                Err(blind) => serde_json::json!({
                    "station": spec.name,
                    "kind": spec.kind,
                    "basis": "unavailable",
                    "arrived": serde_json::Value::Null,
                    "served": serde_json::Value::Null,
                    "net": serde_json::Value::Null,
                    "unavailable_reason": blind.reason(),
                }),
            },
        )
        .collect();
    let total = rows.len();
    Json(serde_json::json!({
        "basis":"step-events",
        "data": rows,
        "total": total,
        "window_hours": window_hours,
        "since": since,
        "as_of": as_of,
    }))
    .into_response()
}

/// The `step-window-v1` answer: ONE read of the packets the window
/// touched, every station counted over it with its predicate bound to
/// the caller. A failed read is that failure on every station, never a
/// zero; a per-actor station this caller cannot bind (no identified
/// actor) says so rather than counting the unbound row.
///
/// A GROUP — a tree station with stations standing in it — is counted
/// over its subtree (backlog 42fed52a): the distinct steps any node's
/// bound predicate admits, or whose declared address is inside the
/// subtree ([`crate::station_queue::step_addressed_in`], the half of
/// [`at_station`] the queue read adds to the predicate). Until then a
/// group was its own predicate alone, and on 2026-11-21 engineering
/// (`tags_any: [station:engineering]`) read 0 arrived while gates inside
/// it read 179, so the live floor dashed every admission route. A LEAF
/// is counted as it always was, by its predicate alone. A per-actor node
/// this caller cannot bind contributes nothing — it has no queue for
/// them — and the address reads the kind's ACTIVE row, the same row the
/// steps are resolved against here, not the packet's pinned version.
async fn step_window_flow<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &boss_policy_client::User,
    stations: &[StationSpec],
    scope: JobScope,
    window_hours: i64,
) -> Json<serde_json::Value> {
    let as_of = boss_clock_client::now_from(&state.clock).await;
    let since = as_of - chrono::Duration::hours(window_hours);
    // ONE read of the protocol set. A leaf keeps its old reading of a
    // failed read (steps resolved against no row); a group is refused,
    // because its address half would answer "nothing addressed here".
    let (active, protocols_unread) = match &state.kind_registry {
        Some(reg) => match reg.list_active(None).await {
            Ok(rows) => (
                rows.into_iter()
                    .map(|row| (row.kind.clone(), row))
                    .collect::<BTreeMap<_, _>>(),
                None,
            ),
            Err(e) => (
                BTreeMap::new(),
                Some(format!(
                    "a group is counted over its subtree's addresses, and the protocol set is unreadable: {e}"
                )),
            ),
        },
        None => (BTreeMap::new(), None),
    };
    let packets = state
        .jobs
        .station_window_packets(since, &scope)
        .await
        .map(|packets| resolved_window(packets, &active))
        .map_err(|e| format!("the step-window read failed: {e}"));
    let in_window = |t: chrono::DateTime<chrono::Utc>| t >= since && t <= as_of;
    let unavailable = |spec: &StationSpec, why: &str| {
        serde_json::json!({"station": spec.name, "kind": spec.kind, "basis": "unavailable",
            "arrived": null, "departed": null, "served": null, "net": null, "unrecorded": null,
            "counted_from": null, "caller_binding": null, "unavailable_reason": why})
    };
    let counted = |spec: &StationSpec,
                   (arrived, departed): (u64, u64),
                   unrecorded: Option<u64>,
                   from: Option<String>| {
        serde_json::json!({
            "station": spec.name,
            "kind": spec.kind,
            "basis": STEP_WINDOW_BASIS,
            "arrived": arrived,
            "departed": departed,
            // What departed is what was served: a departure is a
            // completion (module header of `station_window`).
            "served": departed,
            "net": i128::from(arrived) - i128::from(departed),
            "unrecorded": unrecorded,
            "counted_from": from,
            "caller_binding": spec.predicate.binds_self().then(|| user.id.clone()),
            "unavailable_reason": serde_json::Value::Null,
        })
    };
    let rows: Vec<serde_json::Value> = stations
        .iter()
        .map(|spec| {
            let packets = match &packets {
                Ok(packets) => packets,
                Err(why) => return unavailable(spec, why),
            };
            let Some(bound) = spec.bind_self(self_id(user)) else {
                return unavailable(
                    spec,
                    "a per-actor station, and this caller is not an identified actor, so it has no queue here",
                );
            };
            let group = spec.id.is_some()
                && stations
                    .iter()
                    .any(|c| c.parent.is_some() && c.parent == spec.id && c.name != spec.name);
            // A leaf that declares its crossing marks is counted by them
            // (design 5704c7dc). They count packets of other kinds than its
            // members and entries of lists this caller may not read, so a
            // narrowed scope is told so, as the borders withhold their
            // records (0964ba80): a smaller figure would read as a fact.
            if let Some(marks) = spec.flow.as_ref().filter(|_| !group) {
                if scope != JobScope::All {
                    return unavailable(
                        spec,
                        "its crossings are recorded on packets of other kinds, and this caller's \
                         policy scope may not read every packet, so they are not counted for it",
                    );
                }
                return match crate::station_window::marked_flow(marks, packets, in_window) {
                    Ok(flow) => counted(
                        spec,
                        (flow.arrived, flow.departed),
                        None,
                        Some(marks.counted_from()),
                    ),
                    Err(why) => unavailable(spec, &why),
                };
            }
            let flow = if !group {
                crate::station_window::station_window_flow(&bound.predicate, packets, in_window)
            } else {
                if let Some(why) = &protocols_unread {
                    return unavailable(spec, why);
                }
                // Membership and predicates only: no node's machines are
                // read here, so no automation rows (backlog 096a4354).
                let nodes = match crate::station_tree::subtree(stations, &[], &spec.name) {
                    Ok(nodes) => nodes,
                    Err(why) => return unavailable(spec, &why),
                };
                let inside: std::collections::BTreeSet<String> = nodes
                    .iter()
                    .flat_map(|n| n.station.id.iter().chain(std::iter::once(&n.station.name)))
                    .cloned()
                    .collect();
                let predicates: Vec<_> = nodes
                    .iter()
                    .filter_map(|n| n.station.predicate.bind_self(self_id(user)))
                    .collect();
                crate::station_window::subtree_window_flow(
                    &predicates,
                    |packet, step| {
                        crate::station_queue::step_addressed_in(
                            &inside,
                            active.get(&packet.job.kind),
                            step,
                        )
                    },
                    packets,
                    in_window,
                )
            };
            counted(
                spec,
                (flow.arrived, flow.departed),
                Some(flow.unrecorded),
                None,
            )
        })
        .collect();
    Json(serde_json::json!({
        "basis": STEP_WINDOW_BASIS,
        "total": rows.len(),
        "data": rows,
        "window_hours": window_hours,
        "since": since,
        "as_of": as_of,
        "scope": scope,
        "caller": user.id,
    }))
}

/// The addresses a step may declare and still stand at this station:
/// the id and the name of every station in its subtree (5a2556fe).
/// `None` for a station off the tree, whose membership is its
/// predicate alone.
pub(super) struct TreeAddresses {
    members: std::collections::BTreeSet<String>,
    rows: Arc<Vec<StationSpec>>,
}

pub(super) async fn tree_addresses(
    reg: &Arc<dyn StationRegistry>,
    spec: &StationSpec,
) -> Result<Option<TreeAddresses>, Response> {
    if spec.id.is_none() {
        return Ok(None);
    }
    let rows = reg.list_active().await.map_err(station_err_response)?;
    addresses_among(&Arc::new(rows), spec)
}

/// [`tree_addresses`] over the active rows a caller has already read.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
fn addresses_among(
    rows: &Arc<Vec<StationSpec>>,
    spec: &StationSpec,
) -> Result<Option<TreeAddresses>, Response> {
    if spec.id.is_none() {
        return Ok(None);
    }
    // Membership only: the automation rows fill each node's machines,
    // which an address set never reads, so it hands none (backlog 096a4354).
    let nodes = crate::station_tree::subtree(rows, &[], &spec.name)
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e).into_response())?;
    Ok(Some(TreeAddresses {
        members: nodes
            .into_iter()
            .flat_map(|n| {
                n.station
                    .id
                    .into_iter()
                    .chain(std::iter::once(n.station.name))
            })
            .collect(),
        rows: rows.clone(),
    }))
}

/// IS THIS PACKET AT THIS STATION — the one answer the queue read and
/// the claim door both give (backlog 1e7f5372, CLAUDE.md 9a). A packet
/// stands at a station when the station's predicate matches it, OR,
/// for a tree station, when its current step is addressed inside the
/// station's subtree ([`crate::station_queue::addressed_here`]).
///
/// It is a function because it was two. The queue counted addressed
/// work and the claim door asked the predicate alone, so a station
/// refused "packet is not at this station" for a packet its own queue
/// listed, and the root — whose predicate matches nothing — refused
/// every claim that named it (measured by builder run 4d5a0c24, design
/// 6e42c6de). `dispatch --next` stopped sending `?station=` to get past
/// it (car 0a9e11d0).
///
/// `spec` is BOUND (the caller's `@me`); `steps` are resolved against
/// the active row as the predicate reads them. `placing` keeps what one read's
/// calls share, worked out only for a packet the predicate refuses — so a predicate member of a retired kind still
/// answers. A row that cannot be read is a 503 naming the packet,
/// never a quiet "not here".
pub(super) async fn at_station<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    spec: &StationSpec,
    inside: Option<&TreeAddresses>,
    job: &Job,
    steps: &[boss_core::job::Step],
    placing: &mut Placing,
) -> Result<bool, Response> {
    if spec.predicate.matches(job, steps) {
        return Ok(true);
    }
    let Some(inside) = inside else {
        return Ok(false);
    };
    let key = (job.kind.clone(), job.workflow_version);
    if let std::collections::btree_map::Entry::Vacant(entry) = placing.protocols.entry(key.clone())
    {
        let Some(registry) = &state.kind_registry else {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                "station addresses require the workflow registry",
            )
                .into_response());
        };
        let protocol = registry
            .get_version(&job.kind, job.workflow_version)
            .await
            .map_err(|e| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!(
                        "cannot locate packet {} at station {}: {e}",
                        job.id, spec.name
                    ),
                )
                    .into_response()
            })?;
        entry.insert(protocol);
    }
    let Placing {
        protocols,
        tree,
        claimed,
    } = placing;
    let protocol = &protocols[&key];
    Ok(crate::station_queue::matches_addresses(
        &inside.members,
        protocol,
        steps,
        || {
            let stands = claimed.entry(job.id).or_insert_with(|| {
                let (rows, places) = tree.get_or_insert_with(|| {
                    let places = crate::station_tree::ClaimPlaces::of(&inside.rows);
                    (inside.rows.clone(), places)
                });
                places.claimed(rows, protocol, job, steps)
            });
            stands.as_slice().into()
        },
    ))
}

/// What placing the packets of ONE read works out once, whichever station
/// asks ([`at_station`]): each pinned Workflow row, the tree's places with
/// the rows they were made from, and the stations each packet's steps stand
/// at. Never kept from one read to the next: a packet's steps move.
#[derive(Default)]
pub(super) struct Placing {
    protocols: BTreeMap<(String, i32), crate::registry::WorkflowSpec>,
    tree: Option<(Arc<Vec<StationSpec>>, crate::station_tree::ClaimPlaces)>,
    claimed: std::collections::HashMap<boss_core::job::JobId, Vec<String>>,
}

/// What a queue read may ask. Any other parameter is refused: `limit` was
/// ignored in silence until backlog 527fd56d, so a read for one row was
/// answered with all 1713 of the build station's, 8.7 MB.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QueueQuery {
    limit: Option<usize>,
}

/// `GET /api/stations/{name}/queue?limit=N` — the station's evaluated,
/// ordered queue: derived membership (the predicate, bound to the
/// caller, over their policy-scoped packets), data-declared
/// discipline, and the complete membership count in the envelope.
/// `limit` keeps the first N members and what is said of them; `total`
/// is the whole count either way. The dock's `release_phase` rows are
/// not members, so a limit does not cut them.
pub(super) async fn station_queue<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    Query(query): Query<QueueQuery>,
) -> Response {
    let mut read = match evaluate_queue(&state, &user, &name).await {
        Ok(read) => read,
        Err(r) => return r,
    };
    if let Some(limit) = query.limit {
        read.queue.keep_first(limit);
    }
    let role_steps = role_queue_steps(&read.spec, &read.queue, &read.steps, &state.step_registry);
    let held_for_resources = held_steps(&read.queue, &read.steps);
    let aboard = aboard_members(&read.queue);
    Json(QueueRead {
        queue: &read.queue,
        role_steps,
        held_for_resources,
        aboard,
        release_phase: read.release_phase,
    })
    .into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct SummaryQuery {
    head: Option<usize>,
}

/// `GET /api/stations/{name}/queue/summary?head=N` — the same queue, in
/// what a floor draws of it ([`crate::station_summary`], backlog
/// c66a9009): the whole read was 7.1 MB for the build station's 1366
/// packets on 2026-12-01, and the floor took one per part after every
/// burst of moves. The same membership, order, scope and refusals.
pub(super) async fn station_queue_summary<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    Query(query): Query<SummaryQuery>,
) -> Response {
    use crate::station_summary::{HEAD_DEFAULT, HEAD_LIMIT, summarize};
    let head = query.head.unwrap_or(HEAD_DEFAULT);
    if head > HEAD_LIMIT {
        return (
            StatusCode::BAD_REQUEST,
            format!("head={head}: a summary's head is at most {HEAD_LIMIT} members"),
        )
            .into_response();
    }
    match evaluate_queue(&state, &user, &name).await {
        Ok(read) => Json(summarize(&read.queue, &read.steps, head, read.now)).into_response(),
        Err(r) => r,
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct QueuesQuery {
    first: Option<usize>,
}

/// `GET /api/stations/queues?first=N` — every station's queue at once
/// (backlog 527fd56d): how many packets it holds, how many of those are
/// open, and its first N in its own order, as the summary draws a member. A
/// client that shows the whole floor made one read a station, 90 to 250 s a
/// pass on 2026-12-14. Each station is judged exactly as its own queue read
/// judges it, over one read of the open packets. One that cannot be judged
/// for this caller says why, and never counts zero.
pub(super) async fn stations_queues<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<QueuesQuery>,
) -> Response {
    use crate::station_summary::{HEAD_DEFAULT, HEAD_LIMIT, first_rows};
    let first = query.first.unwrap_or(HEAD_DEFAULT);
    if first > HEAD_LIMIT {
        return (
            StatusCode::BAD_REQUEST,
            format!("first={first}: each station gives at most its first {HEAD_LIMIT} members"),
        )
            .into_response();
    }
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(r) => return r,
    };
    let predicate = match readable_predicate(&state, &user).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let stations = match effective_stations(&state, reg).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    let mut reading = Reading::new(JobScope::from_predicate(&user, &predicate), now);
    let mut data = Vec::with_capacity(stations.len());
    for row in &stations {
        let unread = |why: String| {
            serde_json::json!({"station": row.name, "kind": row.kind, "total": null,
                "open": null, "rows": null, "unavailable_reason": why})
        };
        data.push(match row.bind_self(self_id(&user)) {
            None => unread("a per-actor station, and this request names no actor".into()),
            Some(spec) => match queue_of(&state, reg, spec, &mut reading).await {
                Err(refused) => unread(said(refused).await),
                Ok(read) => serde_json::json!({
                    "station": row.name,
                    "kind": row.kind,
                    "total": read.queue.total,
                    "open": read.queue.data.iter().filter(|j| j.status == JobStatus::Open).count(),
                    "rows": first_rows(&read.queue, &read.steps, first),
                    "unavailable_reason": null,
                }),
            },
        });
    }
    Json(serde_json::json!({"as_of": now, "total": data.len(), "data": data})).into_response()
}

/// One station's queue as this caller reads it: its members in order, and
/// each member's steps as recorded, where the station reads steps.
struct EvaluatedQueue {
    spec: StationSpec,
    queue: StationQueue,
    steps: BTreeMap<String, Vec<boss_core::job::Step>>,
    release_phase: Vec<crate::yard::DockReleaseRow>,
    now: chrono::DateTime<chrono::Utc>,
}

async fn evaluate_queue<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    name: &str,
) -> Result<EvaluatedQueue, Response> {
    let reg = stations_or_503(state)?;
    // Authored first, then the projection. A station that /api/stations
    // lists must have a queue that answers, or the registry advertises
    // doors that open onto nothing — so the lookup consults exactly the
    // same two sources the listing does, in the same order, through the
    // one resolver the claim door also uses.
    let row = station_by_name(state, reg, name).await?;
    let now = boss_clock_client::now_from(&state.clock).await;

    // Bind the self placeholder ONCE, here, before any packet is
    // compared — a per-actor station is one registry row whose queue
    // depends on who is asking. A caller with no identity is REFUSED
    // (401): there is nobody to bind `@me` to, so there is no queue to
    // answer with. It used to get the station's envelope with an empty
    // `data` and a 200 — the same bytes as "you have filed nothing",
    // a claim about the caller the server cannot make (backlog
    // c11e9d3c). It still never falls back to the unbound row.
    let Some(spec) = row.bind_self(self_id(user)) else {
        return Err((
            StatusCode::UNAUTHORIZED,
            format!(
                "station {name} is per-actor (@me) and this request names no actor to bind it to"
            ),
        )
            .into_response());
    };

    // One policy path with /api/jobs: scope predicate → JobScope,
    // pushed into the adapter query — and a scope that admits nothing
    // is refused, not evaluated into an empty queue.
    let predicate = readable_predicate(state, user).await?;
    let mut reading = Reading::new(JobScope::from_predicate(user, &predicate), now);
    queue_of(state, reg, spec, &mut reading).await
}

/// What the queues of one request share, each read once and only when a
/// station first asks for it: the whole floor is one read of the open
/// packets, not one a station (backlog 527fd56d).
struct Reading {
    scope: JobScope,
    now: chrono::DateTime<chrono::Utc>,
    rows: Option<Arc<Vec<StationSpec>>>,
    active: Option<BTreeMap<String, crate::registry::WorkflowSpec>>,
    open: Option<Vec<Arc<crate::selection_population::Packet>>>,
    placing: Placing,
    lent: Option<LentRanks>,
}

impl Reading {
    fn new(scope: JobScope, now: chrono::DateTime<chrono::Utc>) -> Self {
        Self {
            scope,
            now,
            rows: None,
            active: None,
            open: None,
            placing: Placing::default(),
            lent: None,
        }
    }

    /// The ranks lent over every open packet in scope, as the pulls take
    /// them (backlog 95c4b516), once. Off the open packets when this read
    /// already holds them; else off the few keys a loan is judged on, so a
    /// station whose queue reads only its own candidates still does.
    async fn lent<R: JobsRepository, B: EventBus>(
        &mut self,
        state: &JobsApiState<R, B>,
    ) -> Result<LentRanks, JobsError> {
        if let Some(lent) = &self.lent {
            return Ok(lent.clone());
        }
        let lent = match &self.open {
            Some(open) => LentRanks::over(open.iter().map(|packet| &packet.0)),
            None => LentRanks::read(state.jobs.as_ref(), &self.scope).await?,
        };
        Ok(self.lent.insert(lent).clone())
    }
}

/// One station's queue, its row already bound to the caller.
async fn queue_of<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    reg: &Arc<dyn StationRegistry>,
    spec: StationSpec,
    reading: &mut Reading,
) -> Result<EvaluatedQueue, Response> {
    let name = spec.name.as_str();
    let now = reading.now;
    let today = now.date_naive();
    // Tree stations hold addressed work as well as their declared
    // predicate queue. A container's legacy tag never described its
    // protocol steps (5a2556fe), so it cannot narrow this read in SQL.
    let inside = match (&spec.id, &reading.rows) {
        (None, _) => None,
        (Some(_), Some(rows)) => addresses_among(rows, &spec)?,
        (Some(_), None) => {
            let rows = reg.list_active().await.map_err(station_err_response)?;
            addresses_among(reading.rows.insert(Arc::new(rows)), &spec)?
        }
    };

    // Steps are fetched when the predicate reads step state, or when
    // the station's lens declares it needs them to draw the queue —
    // "where has this packet got to" is a fact about its steps, and a
    // surface without them can only render a list.
    let needs_steps = inside.is_some()
        || spec.predicate.needs_steps()
        || spec.lens.as_ref().is_some_and(|l| l.with_steps);
    // A step clause may read the agent block, which a packet admitted
    // before its kind declared one does not carry: resolve it against
    // the ACTIVE row before the predicate reads it (backlog 51aef4dd —
    // 47 page-audit packets sat three days absent from the agent
    // station). One registry read per queue, only when steps are read.
    if needs_steps && reading.active.is_none() {
        reading.active = Some(active_rows(state).await);
    }
    let population = queue_population(
        state,
        universe_reads(&spec, inside.is_some(), today, &reading.scope),
        needs_steps,
        &mut reading.open,
    )
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot evaluate station {name} — candidate packets unreadable: {e}"),
        )
            .into_response()
    })?;
    let mut packets = Vec::new();
    // The members' steps AS RECORDED, for a lens that draws them: the
    // resolution decides membership, it is never shown as what the packet
    // holds.
    let mut recorded: BTreeMap<String, Vec<boss_core::job::Step>> = BTreeMap::new();
    let mut release_phase = Vec::new();
    for packet in &population {
        let (job, steps) = packet.as_ref();
        if needs_steps
            && name == "loading-dock"
            && let Some(row) = crate::yard::dock_release_row_for(&spec.predicate, job, steps)
        {
            release_phase.push(row);
        }
        let protocol = reading.active.as_ref().and_then(|rows| rows.get(&job.kind));
        let resolved = crate::agent_spec::resolved_view(steps, protocol.filter(|_| needs_steps));
        // The claim door asks this same function (1e7f5372).
        if at_station(
            state,
            &spec,
            inside.as_ref(),
            job,
            &resolved,
            &mut reading.placing,
        )
        .await?
        {
            if needs_steps {
                recorded.insert(job.id.to_string(), steps.clone());
            }
            packets.push((job.clone(), resolved.into_owned()));
        }
    }

    // Membership was judged above; retain the shared window, discipline
    // and response construction without filtering twice.
    let mut membership = spec.clone();
    membership.predicate = Default::default();
    let lent = reading.lent(state).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("cannot rank station {name} — open packets unreadable: {e}"),
        )
            .into_response()
    })?;
    let mut queue = evaluate_station_at(&membership, packets, today, lent);
    for (id, steps) in &mut queue.steps {
        if let Some(as_recorded) = recorded.get(id) {
            steps.clone_from(as_recorded);
        }
    }
    Ok(EvaluatedQueue {
        spec,
        queue,
        steps: recorded,
        release_phase,
        now,
    })
}

#[derive(serde::Serialize)]
struct QueueRead<'a> {
    #[serde(flatten)]
    queue: &'a StationQueue,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    role_steps: BTreeMap<String, Vec<RoleQueueStep<'a>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    held_for_resources: BTreeMap<String, Vec<HeldStep<'a>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    aboard: BTreeMap<String, &'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    release_phase: Vec<crate::yard::DockReleaseRow>,
}

/// The member cars an open train carries, each with the train that has it
/// (backlog 5ea4b485), read through [`crate::car::aboard`], the predicate
/// both station pulls pass such a car over by. Boarding leaves a car's
/// review step ready, so without this the review station listed car
/// 5c8007d3 as ready review work for the 40 minutes train 8703d1b9
/// carried it (2026-12-14), and the review door refused it. Like a
/// resource hold it is a state, not a place: order and membership are
/// not touched, and a car the train leaves behind is named by none.
fn aboard_members(queue: &StationQueue) -> BTreeMap<String, &str> {
    queue
        .data
        .iter()
        .filter_map(|job| {
            let train = crate::car::aboard(&job.kind, &job.metadata)?;
            Some((job.id.to_string(), train))
        })
        .collect()
}

/// One ready step of a member that could not get its resources.
#[derive(serde::Serialize)]
struct HeldStep<'a> {
    step_id: String,
    spec_slug: Option<&'a str>,
    /// The step's `held_for_resources` as stored.
    held: &'a serde_json::Value,
}

/// The members' steps held for resources (design 44e1e770 C3), keyed by
/// packet: read off the steps this queue already loaded, so a queue that
/// reads no steps says nothing of them. Order and membership are not
/// touched: held is a state, not a place.
fn held_steps<'a>(
    queue: &'a StationQueue,
    recorded: &'a BTreeMap<String, Vec<boss_core::job::Step>>,
) -> BTreeMap<String, Vec<HeldStep<'a>>> {
    queue
        .data
        .iter()
        .filter_map(|job| {
            let id = job.id.to_string();
            let held: Vec<_> = recorded
                .get(&id)
                .or_else(|| queue.steps.get(&id))?
                .iter()
                .filter_map(|step| {
                    Some(HeldStep {
                        step_id: step.id.to_string(),
                        spec_slug: step.spec_slug.as_deref(),
                        held: crate::held_for_resources::held(step.status, &step.metadata)?,
                    })
                })
                .collect();
            (!held.is_empty()).then_some((id, held))
        })
        .collect()
}

#[derive(serde::Serialize)]
struct RoleQueueStep<'a> {
    step_id: String,
    spec_slug: Option<&'a str>,
    title: &'a str,
    status: boss_core::job::StepStatus,
    expected_executor: super::jobs::ExpectedExecutor,
}

/// Show just the steps that put each visible packet into the role
/// queue. Like assignments, describe the pinned step, since a block
/// inferred for routing is not a declaration the packet carries.
fn role_queue_steps<'a>(
    spec: &StationSpec,
    queue: &'a StationQueue,
    recorded: &'a BTreeMap<String, Vec<boss_core::job::Step>>,
    kinds: &crate::step_registry::StepRegistry,
) -> BTreeMap<String, Vec<RoleQueueStep<'a>>> {
    let Some(matcher) = spec.predicate.step.as_ref().filter(|_| {
        spec.kind == crate::stations::StationKind::Constraint && spec.name.starts_with("q.")
    }) else {
        return BTreeMap::new();
    };
    queue
        .data
        .iter()
        .filter_map(|job| {
            let id = job.id.to_string();
            let steps: Vec<_> = recorded
                .get(&id)
                .or_else(|| queue.steps.get(&id))?
                .iter()
                .filter(|step| matcher.matches(step))
                .map(|step| RoleQueueStep {
                    step_id: step.id.to_string(),
                    spec_slug: step.spec_slug.as_deref(),
                    title: &step.title,
                    status: step.status,
                    expected_executor: super::jobs::expected_executor(step, kinds.get(&step.kind)),
                })
                .collect();
            (!steps.is_empty()).then_some((id, steps))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Authoring — the runtime write path
// ---------------------------------------------------------------------------
//
// Stations are the substrate's routing table, and David's ratified
// answer (2026-08-13) was that they must be editable at run time:
// "stations need to be editable at run time. They should be data in a
// registry." The registry and the port already existed; without these
// routes the only way to redraw a queue was a SQL seed and a deploy,
// which is precisely the leak the three-layer reading calls out — a
// protocol that cannot be replaced without a deploy has leaked into
// the substrate.

/// `POST /api/stations` — append a draft version. Version numbering
/// is the registry's business (max+1); a draft is work in progress and
/// is deliberately NOT linted, matching the Workflow registry.
pub(super) async fn create_station<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(spec): Json<crate::stations::StationSpec>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = station_policy_check(&state, &user, controls::CREATE_WORKFLOW).await {
        return r;
    }
    let Some(actor) = user.ambient_actor() else {
        return (StatusCode::FORBIDDEN, "station drafts require an author").into_response();
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    match reg.create_draft(spec, &actor, now).await {
        Ok(stored) => (StatusCode::CREATED, Json(stored)).into_response(),
        Err(e) => station_err_response(e),
    }
}

/// Reserve an immutable version for a platform-admin seat. Resolve the
/// authenticated ingress identity against current registry rows before
/// asking policy. The caller's asserted role cannot reserve a version.
pub(super) async fn stage_station_routing_draft<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    estate: Option<axum::Extension<boss_core::machine_gate::VerifiedEstate>>,
    Json(draft): Json<StationRouteSet>,
) -> Response {
    let actor = match routing_admin_seat(&state, user, estate.is_some(), "routing drafts").await {
        Ok((actor, _)) => actor,
        Err(response) => return response,
    };
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    match reg.stage_routing_draft(&draft, &stamp).await {
        Ok(event_id) => {
            Json(serde_json::json!({"state": "draft", "event_id": event_id})).into_response()
        }
        Err(error) => station_err_response(error),
    }
}

/// The canonical actor, and the user its registry row makes it, of a
/// registered platform-admin seat over verified estate ingress with
/// unrestricted workflow update. The caller's asserted
/// role never counts: the seat's role is read from the current registry.
async fn routing_admin_seat<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: boss_policy_client::User,
    verified_estate: bool,
    what: &str,
) -> Result<(boss_core::actor::ActorId, boss_policy_client::User), Response> {
    use boss_core::actor::ActorId;
    use boss_core::role_of_record::RoleLookupError;
    use boss_core::roles::PLATFORM_ADMIN_ROLE;

    #[allow(
        clippy::result_large_err,
        reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
    )]
    let refuse = |status: StatusCode, why: String| Err((status, why).into_response());
    if !verified_estate {
        return refuse(
            StatusCode::UNAUTHORIZED,
            format!("{what} require verified estate ingress"),
        );
    }
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return refuse(
            StatusCode::FORBIDDEN,
            format!("{what} require a named seat"),
        );
    }
    let Some(roles) = &state.routing_draft_roles else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "routing role registry unavailable".into(),
        );
    };
    let record = match roles.role_for(&user.id).await {
        Ok(Some(record)) if record.role.as_deref() == Some(PLATFORM_ADMIN_ROLE) => record,
        Ok(_) | Err(RoleLookupError::Ambiguous(_)) => {
            return refuse(
                StatusCode::FORBIDDEN,
                format!("{what} require a registered platform-admin seat"),
            );
        }
        Err(error) => {
            tracing::warn!(%error, "could not read the routing author's registry role");
            return refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "routing role registry unavailable".into(),
            );
        }
    };
    let user = boss_policy_client::User {
        id: record.actor_id,
        role: PLATFORM_ADMIN_ROLE.into(),
        ..user
    };
    let Some(actor @ (ActorId::Human(_) | ActorId::RegisteredAgent(_))) = user.ambient_actor()
    else {
        return refuse(
            StatusCode::FORBIDDEN,
            format!("{what} require a human or agent seat"),
        );
    };
    match state.policy.ask(&user, controls::UPDATE_WORKFLOW).await {
        Ok(Decision::Allow {
            scope: boss_policy_client::Scope::All,
        }) => Ok((actor, user)),
        Ok(Decision::Allow { .. }) => refuse(
            StatusCode::FORBIDDEN,
            format!("{what} require unrestricted workflow update"),
        ),
        Ok(Decision::Deny { reason }) => refuse(StatusCode::FORBIDDEN, reason),
        Err(error) => Err(error.into_response()),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PublishStationRouting {
    draft_event: uuid::Uuid,
}

/// `POST /api/stations/routing-drafts/{parent}/{version}/publish` — a
/// registered platform-admin seat makes the exact draft its parent's live
/// route set (aae79d4d). A draft routing into a protected destination is
/// refused: only David's release activates it.
pub(super) async fn publish_station_routing<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    estate: Option<axum::Extension<boss_core::machine_gate::VerifiedEstate>>,
    Path((parent, version)): Path<(String, i32)>,
    Json(body): Json<PublishStationRouting>,
) -> Response {
    // `reader` carries the registry's role, never the one the caller asserted.
    let (actor, reader) =
        match routing_admin_seat(&state, user, estate.is_some(), "routing publications").await {
            Ok(seat) => seat,
            Err(response) => return response,
        };
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    match reg
        .publish_routing(&parent, version, body.draft_event, &stamp)
        .await
    {
        Ok(event_id) => Json(serde_json::json!({
            "state": "live",
            "event_id": event_id,
            "standing_without_route": standing_without_route(&state, &reader, &parent).await,
        }))
        .into_response(),
        Err(error) => station_err_response(error),
    }
}

/// What a route set that just went live answers about the packets
/// already standing at its parent with no route on (design a46cd727
/// points 3 and 4): the publication moved none of them, so the publisher
/// is told which. Read after the set is live, so a failed read cannot
/// take the publication back; it says the set is live and the read
/// failed, never that nobody stands there. Publishing routes is not
/// reading packets: the names go only to a caller who may read every
/// packet, and anyone else is told they were withheld (e8ff389d).
async fn standing_without_route<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    reader: &boss_policy_client::User,
    parent: &str,
) -> serde_json::Value {
    let whole = match state.policy.scope_of(reader, controls::READ_JOB).await {
        Ok(predicate) => JobScope::from_predicate(reader, &predicate) == JobScope::All,
        Err(error) => {
            return serde_json::json!({
                "read_failed": format!(
                    "the route set is live; what {} may read was not answered: {error}",
                    reader.id
                ),
            });
        }
    };
    if !whole {
        return serde_json::json!({
            "withheld": format!(
                "the route set is live; {} may not read every packet, so who stands at \
                 `{parent}` is not named here",
                reader.id
            ),
        });
    }
    match state.jobs.standing_without_route(parent).await {
        Ok(standing) => serde_json::to_value(standing).unwrap_or_else(|error| {
            serde_json::json!({"read_failed": format!("could not render the read: {error}")})
        }),
        Err(error) => serde_json::json!({
            "read_failed": format!(
                "the route set is live; the packets standing at `{parent}` were not read: {error}"
            ),
        }),
    }
}

/// `GET /api/stations/{parent}/routes` — the parent's live route set and
/// the receipt that published it; `live: null` when none was published.
/// `{parent}` is a station's id or its name, and the answer's `parent` is
/// the id. A 404 when it is neither, because "no live routes" about a
/// station that does not exist reads as a failed publication (25df920b).
pub(super) async fn live_station_routes<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(parent): Path<String>,
) -> Response {
    if let Err(response) = station_policy_check(&state, &user, controls::READ_WORKFLOW).await {
        return response;
    }
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    let stations = match reg.list_active().await {
        Ok(rows) => rows,
        Err(error) => return station_err_response(error),
    };
    let rows = crate::station_tree::tree_rows(&stations);
    let parent = match crate::station_tree::asked_for(&rows, &parent) {
        Ok(station) => station.id.clone().unwrap_or(parent),
        Err(why) => return (StatusCode::NOT_FOUND, why).into_response(),
    };
    match reg.live_routing(&parent).await {
        Ok(Some((event_id, live))) => Json(serde_json::json!({
            "parent": parent,
            "live": live,
            "event_id": event_id,
        }))
        .into_response(),
        Ok(None) => Json(serde_json::json!({"parent": parent, "live": null})).into_response(),
        Err(error) => station_err_response(error),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HoldStationRoutingPublication {
    draft_event: uuid::Uuid,
}

/// Record a protected publication for the exact draft under station
/// authoring policy. Only a held receipt is available through this door.
pub(super) async fn hold_station_routing_publication<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((parent, version)): Path<(String, i32)>,
    Json(body): Json<HoldStationRoutingPublication>,
) -> Response {
    if let Err(response) = station_policy_check(&state, &user, controls::UPDATE_WORKFLOW).await {
        return response;
    }
    let Some(actor) = user.ambient_actor() else {
        return (
            StatusCode::FORBIDDEN,
            "held routing publications need a named actor",
        )
            .into_response();
    };
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    match reg
        .hold_routing_publication(&parent, version, body.draft_event, &stamp)
        .await
    {
        Ok(event_id) => {
            Json(serde_json::json!({"state": "held", "event_id": event_id})).into_response()
        }
        Err(error) => station_err_response(error),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReleaseStationRoutingPublication {
    draft_event: uuid::Uuid,
    /// The `ops-request` whose `approve` step David's passkey signed for
    /// verb `release-held-parent-routing` and exactly this release.
    approval: uuid::Uuid,
}

/// `POST /api/stations/routing-drafts/{parent}/{version}/release` — make
/// a HELD route set live (D9(d) of design ac03ddee, aae79d4d). The
/// authority is the passkey on the named approval, judged in the write's
/// own transaction against `crate::publish_passkey::approvers()`, never
/// the caller: `x-boss-user` is asserted by any machine-token holder, so
/// the caller is held only to workflow update and recorded as the actor.
pub(super) async fn release_station_routing_publication<
    R: JobsRepository + 'static,
    B: EventBus + 'static,
>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((parent, version)): Path<(String, i32)>,
    Json(body): Json<ReleaseStationRoutingPublication>,
) -> Response {
    use crate::station_route_release::RoutingRelease;

    if let Err(response) = station_policy_check(&state, &user, controls::UPDATE_WORKFLOW).await {
        return response;
    }
    let reader = user.clone();
    let Some(actor) = user.ambient_actor() else {
        return (StatusCode::FORBIDDEN, "routing releases need a named actor").into_response();
    };
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    let approvers = crate::publish_passkey::approvers();
    match reg
        .release_routing_publication(
            &parent,
            version,
            body.draft_event,
            body.approval,
            &approvers,
            &stamp,
        )
        .await
    {
        Ok(RoutingRelease::Live {
            event_id,
            released_by,
        }) => Json(serde_json::json!({
            "state": "live",
            "event_id": event_id,
            "released_by": released_by,
            "standing_without_route": standing_without_route(&state, &reader, &parent).await,
        }))
        .into_response(),
        Ok(RoutingRelease::NotApproved(why)) => (
            StatusCode::FORBIDDEN,
            format!(
                "approval {} is not David's release of `{parent}` routing v{version}: {why}. \
                 A held route set goes live only on his passkey approval (D9(d)); nothing was \
                 written",
                body.approval
            ),
        )
            .into_response(),
        Err(error) => station_err_response(error),
    }
}

/// `POST /api/stations/_validate` — author-time dry run. Lints a spec
/// without persisting, using the same row viability check as publication.
///
/// The 200 carries the row problems a publish would answer with a 422.
/// A viable draft declaring a station id also gets an advisory
/// `tree_preview` from current station and pool registry reads: the tree
/// failures this row would ADD, which are the ones publish refuses (review
/// aee80c64, A1). A failure already standing is not this row's. The
/// writer checks row viability on the draft present in its transaction.
pub(super) async fn validate_station<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(spec): Json<crate::stations::StationSpec>,
) -> Response {
    // Gated like create — the dry run is an authoring affordance.
    if let Err(r) = station_policy_check(&state, &user, controls::CREATE_WORKFLOW).await {
        return r;
    }
    let reg = match stations_or_503(&state) {
        Ok(reg) => reg,
        Err(response) => return response,
    };
    // The edges are judged against the live rows, as publish judges them
    // (backlog 5b80b9f4), so a clean dry run still publishes cleanly.
    let active = match reg.list_active().await {
        Ok(rows) => rows,
        Err(e) => return station_err_response(e),
    };
    // And the automaton against the automations registry, as publish
    // judges it (backlog d0cf2cdc).
    let registered = match reg.registered_automatons(&spec).await {
        Ok(ids) => ids,
        Err(e) => return station_err_response(e),
    };
    let mut problems = crate::stations::gate_publish(&spec, &active, &registered)
        .err()
        .unwrap_or_default();
    if spec.admits_with.is_some() {
        match reg.admission_problem(&spec).await {
            Ok(problem) => problems.extend(problem),
            Err(e) => return station_err_response(e),
        }
    }
    let mut body = lint_result_json(&problems);
    if problems.is_empty() && spec.id.is_some() {
        body["tree_preview"] = station_tree_preview(&state, &user, &spec, &active).await;
    }
    (StatusCode::OK, Json(body)).into_response()
}

async fn station_tree_preview<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
    spec: &StationSpec,
    active: &[StationSpec],
) -> serde_json::Value {
    for control in [controls::READ_WORKFLOW, controls::READ_POOL] {
        if station_policy_check(state, user, control).await.is_err() {
            return serde_json::json!({
                "ok": null,
                "unavailable": "station tree preview requires read access to the active station and pool registries",
            });
        }
    }
    let Ok(pools) = state.jobs.active_resource_pools().await else {
        return serde_json::json!({
            "ok": null,
            "unavailable": "the active pool registry could not be read",
        });
    };
    let after = crate::stations::stations_after_publish(spec, active);
    let problems = crate::station_tree::added_failures(active, &after, &pools);
    serde_json::json!({"ok": problems.is_empty(), "problems": problems})
}

/// `GET /api/stations/{name}/versions` — every version of one name,
/// oldest first, drafts and retired included. The audit view: what
/// this queue used to be, and what is staged to replace it.
pub(super) async fn list_station_versions<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = station_policy_check(&state, &user, controls::READ_WORKFLOW).await {
        return r;
    }
    // A reader is served every version that was published and no draft
    // (backlog 1a4a4d03; the rule is `kinds::may_read_drafts`).
    let drafts = match super::kinds::may_read_drafts(&state, &user).await {
        Ok(d) => d,
        Err(r) => return r,
    };
    match reg.list_versions(&name).await {
        Ok(rows) => Json(
            rows.into_iter()
                .filter(|r| drafts || r.status != crate::registry::WorkflowStatus::Draft)
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => station_err_response(e),
    }
}

/// `GET /api/stations/{name}/versions/{version}` — one historical row.
pub(super) async fn get_station_version<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((name, version)): Path<(String, i32)>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = station_policy_check(&state, &user, controls::READ_WORKFLOW).await {
        return r;
    }
    match reg.get_version(&name, version).await {
        Ok(row) if row.status == crate::registry::WorkflowStatus::Draft => {
            match super::kinds::may_read_drafts(&state, &user).await {
                Ok(true) => Json(row).into_response(),
                Ok(false) => {
                    super::kinds::draft_refusal(&format!("station {name} v{version}"), &user)
                }
                Err(r) => r,
            }
        }
        Ok(row) => Json(row).into_response(),
        Err(e) => station_err_response(e),
    }
}

/// The tree check the seed, the pools door and the dry run's preview run,
/// asked of a publish or a retirement under its own write locks (backlog
/// 2e49ef93), with the pools that stand there: it answers for the failures
/// it adds and for no other. A pool that names the station leaving
/// ([`crate::pools::validate_pool_stations`]) is one of them.
fn tree_judge(
    before: &[StationSpec],
    after: &[StationSpec],
    pools: &[crate::pools::PoolSpec],
) -> Result<(), String> {
    let mut added = crate::station_tree::added_failures(before, after, pools);
    let standing = crate::pools::validate_pool_stations(pools, before);
    added.extend(
        crate::pools::validate_pool_stations(pools, after)
            .into_iter()
            .filter(|failure| !standing.contains(failure)),
    );
    if added.is_empty() {
        Ok(())
    } else {
        Err(added.join("; "))
    }
}

/// `POST /api/stations/{name}/versions/{version}/publish` — promote the
/// authenticated author's own draft, the newest version of the name, to
/// ACTIVE, retiring the incumbent. THE ONE STATION PUBLISH ROUTE (backlog
/// 2e49ef93): the latest-draft route beside it promoted whatever draft was
/// newest and let protected fields change.
///
/// Every guard runs inside the write, against the draft row the
/// transaction actually promotes — not against a copy re-read here, which
/// could race a concurrent author. A changed protected field and a row
/// the viability gate refuses (`stations::gate_publish`: the row's lint,
/// its edges against the active rows and its automaton against the
/// automations registry) leave as 422 + the problem list. The station
/// tree is judged in the same write ([`tree_judge`]), and a draft that
/// breaks it leaves as 409, as another author's draft does.
pub(super) async fn publish_station_version<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((name, version)): Path<(String, i32)>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = station_policy_check(&state, &user, controls::UPDATE_WORKFLOW).await {
        return r;
    }
    let Some(actor) = user.ambient_actor() else {
        return (
            StatusCode::FORBIDDEN,
            "station publication requires an author",
        )
            .into_response();
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    match reg
        .publish_draft_judged(&name, version, &actor, now, &tree_judge)
        .await
    {
        Ok(spec) => Json(spec).into_response(),
        Err(e) => station_err_response(e),
    }
}

/// `POST /api/stations/{name}/retire` — close the station. Idempotent:
/// retiring an already-retired name is a 204 that records nothing. A
/// station the tree still stands on, a child's parent or the station a pool
/// names, leaves as 409 and keeps its row ([`tree_judge`]).
pub(super) async fn retire_station<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
) -> Response {
    let reg = match stations_or_503(&state) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if let Err(r) = station_policy_check(&state, &user, controls::UPDATE_WORKFLOW).await {
        return r;
    }
    let (actor, now) = super::kinds::write_stamp(&state, &user).await;
    match reg.retire_judged(&name, &actor, now, &tree_judge).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => station_err_response(e),
    }
}

/// The packets `reads` name, each once, with their steps as recorded when
/// the queue judges or draws them (none otherwise). EVERY page of every
/// read, to the total: a queue once took one MAX_LIMIT page and dropped the
/// total, so past 1000 candidates it answered a smaller question in silence
/// (backlog f71d1e81). The read of every open packet is the one a tree
/// station and a role queue make for a handful of members, so it is the
/// kept one ([`JobsRepository::open_packets`], backlog 527fd56d). A failed
/// step read refuses the whole queue (c11e9d3c).
async fn queue_population<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    reads: Vec<JobFilter>,
    needs_steps: bool,
    open: &mut Option<Vec<Arc<crate::selection_population::Packet>>>,
) -> Result<Vec<Arc<crate::selection_population::Packet>>, JobsError> {
    let mut seen = std::collections::HashSet::new();
    let mut packets = Vec::new();
    for filter in reads {
        let read = if needs_steps && every_open_packet(&filter) {
            match open {
                Some(open) => open.clone(),
                None => open
                    .insert(state.jobs.open_packets(&filter.scope).await?)
                    .clone(),
            }
        } else {
            let jobs =
                crate::list_every::list_every(state.jobs.as_ref(), &filter, MAX_LIMIT).await?;
            let jobs: Vec<_> = jobs.into_iter().filter(|j| !seen.contains(&j.id)).collect();
            let rows = match needs_steps {
                true => super::yard::rows_with_steps(state.jobs.as_ref(), jobs).await?,
                false => jobs.into_iter().map(|job| (job, Vec::new())).collect(),
            };
            rows.into_iter().map(Arc::new).collect()
        };
        packets.extend(read.into_iter().filter(|packet| seen.insert(packet.0.id)));
    }
    Ok(packets)
}

/// Whether `filter`, one of [`universe_reads`]' own, narrows nothing but the
/// scope: every open packet.
fn every_open_packet(filter: &JobFilter) -> bool {
    filter.status == Some(JobStatus::Open)
        && filter.kind.is_none()
        && filter.metadata_contains.is_none()
        && filter.closed_since.is_none()
}

/// The reads that draw a station queue's evaluation universe: every
/// packet that could be a member, and as few others as the adapter can
/// be told to leave out. Membership is still judged afterwards, in
/// Rust; these only decide what gets paged and step-read.
///
/// The PREDICATE's read: in-flight packets, because stations hold
/// in-flight traffic. A station declaring a terminal window also wants
/// recently-departed packets, so its status filter opens up to "live OR
/// closed on/after the window's first day" — the adapter's
/// `closed_since`, the same rule `in_window` judges again in
/// `evaluate_station`, so the query only narrows what that keeps.
///
/// Kind and the bound `metadata_equals` push down into SQL so the pages
/// are drawn from the packets that can actually be members. Without the
/// metadata push-down, a per-actor station on a busy install would page
/// through every packet of the whole company to find the caller's own.
///
/// A TREE station also holds the work addressed to it (5a2556fe), of any
/// kind, so it reads a second, wider set: every OPEN packet in scope.
/// Open only, because `addressed_here` matches only ready or active
/// steps, and a departed packet holds none. Until backlog d650c8e6 that
/// widening replaced the predicate's read outright — no kind, no
/// metadata, and with a window no status either — so design-decided
/// paged all 149,049 packets ever filed and step-read each one: 297 s
/// for 145 rows, measured on 2026-11-10. Without a window the open read
/// already holds every open predicate member, so it is the only read.
fn universe_reads(
    spec: &StationSpec,
    tree: bool,
    today: chrono::NaiveDate,
    scope: &JobScope,
) -> Vec<JobFilter> {
    // Past the calendar's edge there is no first day to name, and the
    // window is still judged in `in_window` — the read is only wider.
    let closed_since = spec
        .terminal_window_days
        .and_then(|days| today.checked_sub_days(chrono::Days::new(u64::from(days))));
    let predicate = JobFilter {
        kind: spec.predicate.kind.clone(),
        status: spec
            .terminal_window_days
            .is_none()
            .then_some(JobStatus::Open),
        closed_since,
        metadata_contains: metadata_containment(&spec.predicate),
        scope: scope.clone(),
        ..Default::default()
    };
    if !tree {
        return vec![predicate];
    }
    let addressed = JobFilter {
        status: Some(JobStatus::Open),
        scope: scope.clone(),
        ..Default::default()
    };
    if spec.terminal_window_days.is_none() {
        return vec![addressed];
    }
    vec![predicate, addressed]
}

/// The `metadata_equals` clause of an already-BOUND predicate as a
/// containment document the adapter can push into SQL. `None` when the
/// predicate declares none.
///
/// Only ever built from a bound predicate: pushing an unbound `"@me"`
/// down would ask the database for packets that literally wrote the
/// placeholder.
fn metadata_containment(
    predicate: &crate::station_queue::StationPredicate,
) -> Option<serde_json::Value> {
    if predicate.metadata_equals.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(
        predicate
            .metadata_equals
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect(),
    ))
}

#[cfg(test)]
mod tree_pull_pin_tests {
    use super::*;

    #[tokio::test]
    async fn preparation_skips_an_absent_exact_version_but_refuses_an_unreadable_registry() {
        let kinds = crate::registry::InMemoryWorkflows::for_fixture();
        let active = WorkflowSpec::platform_seed("fixture", "Fixture", "test", vec![], vec![]);
        kinds.seed(active.clone()).unwrap();
        let pins = BTreeSet::from([
            (active.kind.clone(), active.version),
            (active.kind.clone(), active.version + 1),
        ]);
        assert_eq!(
            prepare_tree_protocols(&kinds, pins.clone()).await.unwrap(),
            vec![active.clone()],
        );

        // The same second pin now answers a storage error, after the
        // first one was successfully read. That is a refused preparation.
        kinds.fail_version_read_after(&active.kind, 1);
        assert!(matches!(
            prepare_tree_protocols(&kinds, pins).await,
            Err(JobsError::SelectionConflict(error)) if error.contains("unreadable")
        ));
    }
}

#[cfg(test)]
mod work_watch_tests {
    use super::*;
    use crate::station_queue::{StationPredicate, StepMatch};
    use boss_core::job::{Job, Priority, Step, StepStatus, Subject};

    /// A DEFERRED ITEM IS NOT ELIGIBLE WORK (backlog f1e06d91): the pulls
    /// pass over it, so counting it called a station undrained over work
    /// nobody may take. Its end dates the wait.
    #[test]
    fn a_deferred_item_is_not_eligible_and_its_end_dates_its_wait() {
        let instant = |at: &str| {
            at.parse::<chrono::DateTime<chrono::Utc>>()
                .expect("an instant")
        };
        let station = StationSpec::draft(
            "building",
            "Building",
            crate::stations::StationKind::Group,
            StationPredicate {
                step: Some(StepMatch {
                    slug: Some("build".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            chrono::DateTime::UNIX_EPOCH,
        );
        let steps = crate::step_registry::StepRegistry::v1();
        let watch = |priority, metadata| {
            let mut job = Job::new(
                "backlog-item",
                Subject::new("custom", "/engineering"),
                "Read a week",
                "emp-owner",
                priority,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 1).expect("a date"),
            );
            job.status = JobStatus::Open;
            job.metadata = metadata;
            let mut step = Step::new(job.id, "task", "Build", 0);
            step.spec_slug = Some("build".into());
            step.status = StepStatus::Ready;
            step.metadata = serde_json::json!({
                "agent_profile": "builder", "agent_model": "opus-5-5", "agent_effort": "high",
                "agent_budget_usd": 5.0,
            });
            let ready = BTreeMap::from([(step.id.to_string(), instant("2026-12-01T00:00:00Z"))]);
            body_for_work_watch(&station, &[&(job, vec![step])], &ready, &steps).expect("a watch")
        };
        let deferral = || {
            let at = "2026-12-02T00:00:00Z";
            crate::block::defer_patch("2027-01-05", "a week of readings", "a", None, "a", at)
        };
        assert_eq!(watch(Priority::Standard, deferral())["eligible_ready"], 0);
        assert_eq!(watch(Priority::Urgent, deferral())["eligible_ready"], 1);
        let mut ended = crate::block::end_deferral_patch(
            &deferral(),
            "read",
            None,
            "a",
            "2027-01-05T00:00:00Z",
        );
        ended
            .as_object_mut()
            .expect("an object")
            .remove(crate::block::WAITING_UNTIL);
        let ended = watch(Priority::Standard, ended);
        assert_eq!(ended["eligible_ready"], 1);
        let since = ended["oldest_eligible_since"].as_str().expect("a time");
        assert_eq!(instant(since), instant("2027-01-05T00:00:00Z"));
    }
}

#[cfg(test)]
mod universe_reads_tests {
    //! What a station queue reads, pinned without a database: the
    //! measured cost of getting it wrong was one queue read paging all
    //! 149,049 packets ever filed and reading their steps one packet at
    //! a time — design-decided took 297 s on 2026-11-10 (backlog
    //! d650c8e6), because a tree station dropped its push-down.
    use super::*;
    use crate::station_queue::{StationPredicate, StepMatch};
    use crate::stations::StationKind;

    fn today() -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()
    }

    fn tree(mut spec: StationSpec) -> StationSpec {
        spec.id = Some("ebbae18b-5bee-468e-8be7-53aa54a91e87".into());
        // Any parent makes it a tree row: engineering's design station,
        // design-decided's since the executive desk dissolved (878fd1e7).
        spec.parent = Some("cc856b32-3667-4e70-b6cd-667f6fe89007".into());
        spec
    }

    /// infra/platform/stations/design-decided.toml, in the words that
    /// decide its read: a kind, a step clause, a seven-day window.
    fn design_decided() -> StationSpec {
        let mut s = StationSpec::draft(
            "design-decided",
            "Decided designs",
            StationKind::Group,
            StationPredicate {
                kind: Some("design-doc".into()),
                step: Some(StepMatch {
                    slug: Some("review".into()),
                    status_in: vec![boss_core::job::StepStatus::Completed],
                    ..Default::default()
                }),
                ..Default::default()
            },
            chrono::DateTime::UNIX_EPOCH,
        );
        s.terminal_window_days = Some(7);
        s
    }

    /// infra/platform/stations/my-watchlist.toml, already BOUND to the
    /// caller — the handler binds `@me` before it plans a read.
    fn my_watchlist_bound_to(actor: &str) -> StationSpec {
        let mut s = StationSpec::draft(
            "my-watchlist",
            "My watchlist",
            StationKind::Actor,
            StationPredicate {
                metadata_equals: BTreeMap::from([("submitted_by".into(), actor.into())]),
                metadata_absent: vec!["watchlist_dismissed".into()],
                ..Default::default()
            },
            chrono::DateTime::UNIX_EPOCH,
        );
        s.terminal_window_days = Some(14);
        s
    }

    /// A read that names no kind, no metadata and no live-only status
    /// pages the whole company's history.
    fn unbounded(read: &JobFilter) -> bool {
        read.kind.is_none()
            && read.metadata_contains.is_none()
            && read.status != Some(JobStatus::Open)
            && read.closed_since.is_none()
    }

    #[test]
    fn a_terminal_window_tree_station_keeps_its_kind_and_window_push_down() {
        let reads = universe_reads(&tree(design_decided()), true, today(), &JobScope::default());
        assert!(
            !reads.iter().any(unbounded),
            "no read of a tree station may span every packet ever filed: {reads:?}"
        );
        let predicate = reads
            .iter()
            .find(|r| r.kind.as_deref() == Some("design-doc"))
            .unwrap_or_else(|| panic!("the predicate's read keeps its kind: {reads:?}"));
        assert_eq!(
            predicate.closed_since,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 3),
            "and its seven-day window, in the query rather than after it"
        );
        // The step-addressed half reads every kind, and only what is
        // open: `addressed_here` matches only ready or active steps,
        // which a departed packet does not hold.
        let addressed = reads
            .iter()
            .find(|r| r.kind.is_none())
            .unwrap_or_else(|| panic!("a tree station reads its addressed work: {reads:?}"));
        assert_eq!(addressed.status, Some(JobStatus::Open));
        assert_eq!(addressed.closed_since, None);
        assert_eq!(reads.len(), 2, "{reads:?}");
    }

    /// Only the read a tree station and a role queue make of the whole open
    /// population is the kept one: a read that names a kind, a caller's own
    /// metadata or a window would be answered with packets it left out.
    /// The flow counts over the steps the queue judges: a step pinned
    /// before its block is counted as the active row declares it, and a
    /// packet no row changes is the kept one, not a copy.
    #[test]
    fn a_window_packet_takes_the_active_rows_block_and_no_other_is_copied() {
        use crate::agent_spec::{AgentSpec, Effort, projected};
        use crate::station_window::{StampedStep, WindowPacket};
        let block = AgentSpec {
            executor_provenance: Default::default(),
            profile: "builder".into(),
            model: "opus-5[1m]".into(),
            budget_usd: 5.0,
            effort: Effort::High,
        };
        let build = crate::registry::StepSpec {
            title: "build".into(),
            kind: "task".into(),
            ready_when: "true".into(),
            agent: Some(block),
            ..Default::default()
        };
        let row = crate::registry::WorkflowSpec::platform_seed(
            "backlog-item",
            "Backlog item",
            "it",
            vec!["custom".into()],
            vec![build],
        );
        let ready_at = Some(chrono::DateTime::UNIX_EPOCH);
        let packet = |slug: &str| {
            let job = boss_core::job::Job::new(
                "backlog-item",
                boss_core::job::Subject::new("custom", "x"),
                "t",
                "emp-1",
                boss_core::job::Priority::Standard,
                today(),
            );
            let mut step = boss_core::job::Step::new(job.id, "task", slug, 0);
            step.spec_slug = Some(slug.into());
            step.metadata = serde_json::json!({});
            Arc::new(WindowPacket {
                job,
                steps: vec![StampedStep { step, ready_at }],
            })
        };
        let read = vec![packet("build"), packet("triage")];
        let active = BTreeMap::from([("backlog-item".to_owned(), row)]);
        let out = resolved_window(read.clone(), &active);
        assert!(projected(&out[0].steps[0].step.metadata).is_some());
        assert_eq!(out[0].steps[0].ready_at, ready_at);
        assert_eq!(out[0].job, read[0].job);
        assert!(Arc::ptr_eq(&out[1], &read[1]));
    }

    #[test]
    fn only_the_read_of_every_open_packet_is_the_kept_one() {
        let of = |spec: &StationSpec, tree: bool| -> Vec<bool> {
            universe_reads(spec, tree, today(), &JobScope::default())
                .iter()
                .map(every_open_packet)
                .collect()
        };
        let open = |predicate| {
            StationSpec::draft(
                "s",
                "S",
                StationKind::Constraint,
                predicate,
                chrono::DateTime::UNIX_EPOCH,
            )
        };
        assert_eq!(of(&tree(design_decided()), true), [false, true]);
        assert_eq!(
            of(&tree(my_watchlist_bound_to("emp-r")), true),
            [false, true]
        );
        assert_eq!(of(&open(StationPredicate::default()), false), [true]);
        let kind = StationPredicate {
            kind: Some("gate-run".into()),
            ..Default::default()
        };
        assert_eq!(of(&open(kind.clone()), false), [false]);
        assert_eq!(of(&open(kind), true), [true]);
        let mine = StationPredicate {
            metadata_equals: BTreeMap::from([("submitted_by".into(), "emp-r".into())]),
            ..Default::default()
        };
        assert_eq!(of(&open(mine), false), [false]);
    }

    #[test]
    fn a_per_actor_tree_station_keeps_its_metadata_push_down() {
        let reads = universe_reads(
            &tree(my_watchlist_bound_to("emp-r")),
            true,
            today(),
            &JobScope::default(),
        );
        assert!(!reads.iter().any(unbounded), "{reads:?}");
        let predicate = reads
            .iter()
            .find(|r| r.metadata_contains.is_some())
            .unwrap_or_else(|| panic!("the caller's own packets are found in SQL: {reads:?}"));
        assert_eq!(
            predicate.metadata_contains,
            Some(serde_json::json!({"submitted_by": "emp-r"}))
        );
        assert_eq!(
            predicate.closed_since,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 27)
        );
        let addressed = reads
            .iter()
            .find(|r| r.metadata_contains.is_none())
            .unwrap_or_else(|| panic!("{reads:?}"));
        assert_eq!(addressed.status, Some(JobStatus::Open));
    }

    #[test]
    fn a_tree_station_without_a_window_reads_open_packets_once() {
        // engineering's shape: its addressed work is every open packet
        // of every kind, which already holds the predicate's open
        // members, so a second read would only be paid for twice.
        let engineering = tree(StationSpec::draft(
            "engineering",
            "Engineering",
            StationKind::Group,
            StationPredicate {
                tags_any: vec!["station:engineering".into()],
                ..Default::default()
            },
            chrono::DateTime::UNIX_EPOCH,
        ));
        let reads = universe_reads(&engineering, true, today(), &JobScope::default());
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].status, Some(JobStatus::Open));
        assert_eq!(reads[0].kind, None);
        assert_eq!(reads[0].closed_since, None);
    }

    #[test]
    fn a_station_outside_the_tree_reads_its_predicate_alone() {
        let reads = universe_reads(&design_decided(), false, today(), &JobScope::default());
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].kind.as_deref(), Some("design-doc"));
        assert_eq!(
            reads[0].closed_since,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 3)
        );
    }

    #[test]
    fn every_read_carries_the_callers_scope() {
        let scope = JobScope::OwnerIs("emp-r".into());
        for read in universe_reads(&tree(design_decided()), true, today(), &scope) {
            assert_eq!(read.scope, scope);
        }
    }
}
