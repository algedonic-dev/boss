//! The factory-wide aggregate is available only to the existing full job-read
//! scope. A narrower packet scope cannot authorize global capacity/holder data.
use super::*;
use crate::port::JobsError;

#[derive(Deserialize, Default)]
pub(super) struct CapacityQuery {
    station: Option<String>,
    as_of: Option<String>,
    limit: Option<String>,
    window: Option<String>,
}

/// Allocation room only. Every active claim and unreturned stock obligation
/// participates; unlike the history console this response never pages totals.
pub(super) async fn capacity<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<CapacityQuery>,
) -> Response {
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(predicate) => predicate,
        Err(error) => return error.into_response(),
    };
    if JobScope::from_predicate(&user, &predicate) != JobScope::All {
        return (
            StatusCode::FORBIDDEN,
            "current reservation quantities require the existing full job-read scope",
        )
            .into_response();
    }
    if query.as_of.is_some() || query.limit.is_some() || query.window.is_some() {
        return (StatusCode::BAD_REQUEST, "current reservation ledger reads are complete and current; as_of, limit and window are unsupported").into_response();
    }
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        state.jobs.resource_occupancy(query.station.as_deref()),
    )
    .await
    {
        Ok(Ok(reading)) => Json(reading).into_response(),
        Ok(Err(error @ JobsError::InvalidCapacityStation(_))) => {
            (StatusCode::BAD_REQUEST, error.to_string()).into_response()
        }
        Ok(Err(error)) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "current reservation ledger read deadline exceeded; no partial total",
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct WaitingQuery {
    pool: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct DispatchRoomQuery {
    holder: Option<String>,
    model: Option<String>,
    profile: Option<String>,
    step: Option<String>,
}

/// An advisory snapshot of the resources a prospective run would draw
/// on its building step's station line.
pub(super) async fn dispatch_room<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<DispatchRoomQuery>,
) -> Response {
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(predicate) => predicate,
        Err(error) => return error.into_response(),
    };
    if JobScope::from_predicate(&user, &predicate) != JobScope::All {
        return (
            StatusCode::FORBIDDEN,
            "dispatch capacity requires the existing full job-read scope",
        )
            .into_response();
    }
    let (Some(holder), Some(model), Some(profile), Some(step)) =
        (query.holder, query.model, query.profile, query.step)
    else {
        return (
            StatusCode::BAD_REQUEST,
            "name the holder, model, profile and step",
        )
            .into_response();
    };
    if [&holder, &model, &profile].into_iter().any(|value| {
        value.is_empty() || value.len() > 128 || value.chars().any(char::is_whitespace)
    }) {
        return (
            StatusCode::BAD_REQUEST,
            "invalid dispatch holder, model or profile",
        )
            .into_response();
    }
    let Ok(step) = uuid::Uuid::parse_str(&step) else {
        return (
            StatusCode::BAD_REQUEST,
            "dispatch capacity step must be a UUID",
        )
            .into_response();
    };
    let metadata = serde_json::json!({
        (crate::resources::RUN_MODEL_KEY): model,
        (crate::resources::RUN_PROFILE_KEY): profile,
    });
    let step = boss_core::job::StepId::from_uuid(step);
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        read_dispatch_room(&state, step, &holder, &metadata),
    )
    .await
    {
        Ok(Ok(reading)) => Json(reading).into_response(),
        Ok(Err(error)) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "dispatch capacity read deadline exceeded",
        )
            .into_response(),
    }
}

async fn read_dispatch_room<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    step_id: boss_core::job::StepId,
    holder: &str,
    metadata: &serde_json::Value,
) -> Result<serde_json::Value, JobsError> {
    use boss_core::job::{Priority, StepId, Subject};

    use crate::flow_resources;
    let source_step = state
        .jobs
        .get_step(&step_id)
        .await?
        .ok_or(JobsError::StepNotFound(step_id))?;
    let source_job = state
        .jobs
        .get_job(&source_step.job_id)
        .await?
        .ok_or(JobsError::NotFound(source_step.job_id))?;
    let workflows = state
        .kind_registry
        .as_ref()
        .ok_or_else(|| JobsError::Storage("workflow registry unavailable".into()))?;
    let run_spec = workflows
        .get_active("agent-run")
        .await
        .map_err(|error| JobsError::Storage(error.to_string()))?;
    let bill = run_spec
        .steps
        .iter()
        .find(|step| step.title == "building")
        .and_then(|step| step.resources.as_ref())
        .ok_or_else(|| JobsError::Storage("agent-run building resource bill unavailable".into()))?;
    bill.validate().map_err(JobsError::Storage)?;

    // Capacity is billed when the run claims building, which can stand
    // on a different line from the source step that dispatch first claims.
    let mut run = Job::new(
        &run_spec.kind,
        Subject::new("custom", "bosspipeline"),
        "",
        holder,
        Priority::Standard,
        source_job.opened_on,
    );
    run.status = JobStatus::Open;
    let building =
        crate::registry::materialize_steps(&run_spec, &run.subject, run.id, metadata, StepId::new)
            .into_iter()
            .find(|step| step.spec_slug.as_deref() == Some("building"))
            .ok_or_else(|| JobsError::Storage("agent-run building step unavailable".into()))?;
    let station = super::steps::tree_station(
        state,
        Some(&run),
        &building,
        Some(&run_spec),
        Some(&run_spec),
    )
    .await
    .map_err(|(_, why)| JobsError::Storage(why))?;
    // Without an explicit address, queue predicates could depend on
    // values added when the run is filed. Leave that case to the claim.
    if station.is_some() && building.metadata.get(crate::station_tree::AT_KEY).is_none() {
        return Err(JobsError::Storage(
            "agent-run building has no declared station before filing".into(),
        ));
    }
    let station = station
        .as_ref()
        .and_then(|value| value[crate::events::CLAIM_STATION_ID_KEY].as_str());
    let reading = match state
        .jobs
        .observe_dispatch_demands(bill, metadata, holder, station)
        .await
    {
        Ok(observed) => match flow_resources::plan(&observed) {
            Ok(_) => {
                return Ok(serde_json::json!({
                    "room": true, "pool": null, "why": null, "observed": observed,
                }));
            }
            Err(refusal) => refusal,
        },
        Err(JobsError::ResourceRefused(refusal)) => refusal,
        Err(error) => return Err(error),
    };
    Ok(serde_json::json!({
        "room": false, "pool": reading.pool, "why": reading.reason, "observed": reading.observed,
    }))
}

/// Where a step refused on `pool` now stands in that pool's line — the
/// `queued` half of a capacity refusal's answer (backlog 587f395a). A
/// line that cannot be read is said, never left out.
pub(super) async fn queued_for<R: JobsRepository + 'static>(
    jobs: &R,
    pool: &str,
    step: &boss_core::job::StepId,
) -> serde_json::Value {
    let line = jobs
        .resource_waiting_rows(pool)
        .await
        .map(crate::flow_resources::line)
        .map_err(|error| error.to_string());
    crate::flow_resources::queued_answer(pool, step, line)
}

/// `GET /api/claims/waiting?pool=<name>`: the pool's waiting line, oldest
/// wait first — the ready steps a capacity refusal left queued, each with
/// its position and the `waiting_on` it holds (backlog 587f395a). The
/// re-offer rule reads its head here when the pool frees. The same full
/// job-read scope as the claims console: the line names packets
/// factory-wide.
pub(super) async fn waiting<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<WaitingQuery>,
) -> Response {
    // Policy first: a caller with no identity is refused by policy, never
    // answered 400 by the parameter check below it (gate 41fa10c9, the
    // every-jobs-read pin).
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(predicate) => predicate,
        Err(error) => return error.into_response(),
    };
    if JobScope::from_predicate(&user, &predicate) != JobScope::All {
        return (
            StatusCode::FORBIDDEN,
            "a pool's waiting line requires the existing full job-read scope",
        )
            .into_response();
    }
    let Some(pool) = query.pool.filter(|p| !p.trim().is_empty()) else {
        return (StatusCode::BAD_REQUEST, "name the pool: ?pool=<name>").into_response();
    };
    match state.jobs.resource_waiting_rows(&pool).await {
        Ok(rows) => Json(serde_json::json!({
            "pool": pool,
            "line": crate::flow_resources::line(rows),
        }))
        .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the waiting line for {pool} could not be read: {error}"),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct Query {
    /// The retired time-travel selector, read only so it can be refused:
    /// axum ignores a key no field names, and `?as_of=N` would then answer
    /// the head as if it were the past (backlog 4bec011d). A string, so
    /// any value — a number, a word, nothing — meets the same refusal.
    as_of: Option<String>,
    window: Option<String>,
    /// The station, by `id` or name, whose subtree's claims to answer
    /// (backlog d05e29a7). Absent: every claim, as before.
    station: Option<String>,
    /// The most claim rows to answer; `truncated` says when it bit.
    limit: Option<usize>,
}

/// The claims read as `GET /api/claims` answers it: the reading, plus what
/// the request narrowed it to (backlog d05e29a7).
#[derive(serde::Serialize)]
struct Narrowed {
    #[serde(flatten)]
    reading: crate::claims_console::ClaimsReading,
    /// The station whose subtree `claims` holds; null when it holds every
    /// claim (no station named, or the root, whose subtree is the company).
    within: Option<String>,
    /// `limit` left claims out: a sum over this list is short.
    truncated: bool,
    /// Counts over every open claim in this scope, before the row limit.
    root_fallback_claims: usize,
    station_resolution_unrecorded_claims: usize,
}

/// The names and ids a claim's recorded station may match to stand in the
/// subtree under `station`, with the subtree's top name; `None` for the
/// root, which holds every claim. 404 for a station no tree row is, a
/// named 503 when no registry is wired — never the whole read passed off
/// as the subtree's.
async fn subtree_of<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    station: &str,
) -> Result<Option<(String, std::collections::BTreeSet<String>)>, Response> {
    let registry = super::stations::stations_or_503(state)?;
    let rows = registry.list_active().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the station registry could not be read: {error}"),
        )
            .into_response()
    })?;
    // Membership only: the names and ids below `station`. The automation
    // rows only fill each node's machines, which this read never looks
    // at, so it hands none rather than reading the agents registry.
    let nodes = crate::station_tree::subtree(&rows, &[], station)
        .map_err(|why| (StatusCode::NOT_FOUND, why).into_response())?;
    let Some(top) = nodes.first() else {
        return Err((
            StatusCode::NOT_FOUND,
            format!("no subtree under `{station}`"),
        )
            .into_response());
    };
    if top.station.parent.is_none() {
        return Ok(None);
    }
    let names = nodes
        .iter()
        .flat_map(|n| std::iter::once(n.station.name.clone()).chain(n.station.id.clone()))
        .collect();
    Ok(Some((top.station.name.clone(), names)))
}

/// Keep the claims whose recorded station stands in `within` — and those
/// that record none, which could stand anywhere: every reader says so
/// ("busy not recorded", "unplaced") rather than count them as zero, so
/// dropping them here would turn that sentence into a smaller figure.
/// Then bound the rows to `limit`, in the reading's own order.
fn narrow(
    mut reading: crate::claims_console::ClaimsReading,
    within: Option<(String, std::collections::BTreeSet<String>)>,
    limit: Option<usize>,
) -> Narrowed {
    let within = within.map(|(top, names)| {
        reading
            .claims
            .retain(|c| c.station.as_ref().is_none_or(|s| names.contains(s)));
        top
    });
    let truncated = limit.is_some_and(|limit| reading.claims.len() > limit);
    let root_fallback_claims = reading
        .claims
        .iter()
        .filter(|claim| claim.station_resolution.as_deref() == Some("root-fallback"))
        .count();
    let station_resolution_unrecorded_claims = reading
        .claims
        .iter()
        .filter(|claim| claim.station_resolution.is_none())
        .count();
    if let Some(limit) = limit {
        reading.claims.truncate(limit);
    }
    Narrowed {
        reading,
        within,
        truncated,
        root_fallback_claims,
        station_resolution_unrecorded_claims,
    }
}

/// D3 OF DESIGN 834c9d5e (item 740b25b2): each claim says whether the
/// run it names is open, read from the run packets themselves — one
/// `get_jobs` over the claims this answer holds (one `= ANY` on
/// Postgres), after the row limit, so the read is bounded by the page.
///
/// A failed read fails the answer, named, rather than leaving the field
/// null: null already says "names no run, or none the jobs API holds",
/// and an unread run is neither (builder rule 21.2). A run id that does
/// not parse, or names no packet, stays null.
async fn mark_open_runs<R: JobsRepository + ?Sized>(
    jobs: &R,
    claims: &mut [crate::claims_console::OpenClaim],
) -> Result<(), crate::claims_console::ClaimsError> {
    let key = |run: &str| {
        uuid::Uuid::parse_str(run.trim())
            .ok()
            .map(boss_core::job::JobId::from_uuid)
    };
    let ids: Vec<boss_core::job::JobId> = claims
        .iter()
        .filter_map(|claim| claim.run.as_deref().and_then(key))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let runs = jobs.get_jobs(&ids).await.map_err(|error| {
        crate::claims_console::ClaimsError::Unavailable(format!(
            "the runs the claims name could not be read: {error}"
        ))
    })?;
    let open: std::collections::HashMap<_, _> = runs
        .into_iter()
        .filter(|run| run.kind == crate::agent_budget::RUN_KIND)
        .map(|run| (run.id, run.status == boss_core::job::JobStatus::Open))
        .collect();
    for claim in claims.iter_mut() {
        claim.run_open = claim
            .run
            .as_deref()
            .and_then(key)
            .and_then(|id| open.get(&id).copied());
    }
    Ok(())
}

/// WHAT HOLDS A CLAIM ITS CLOSED RUN LEFT (item 740b25b2, evidence
/// 20261207T2155Z): of 19 closed-run claims read 2026-12-07 21:51Z, 8
/// were car review edges and 11 build steps an open car carried — each
/// kept on purpose by the run-close release — yet `run_open: false`
/// read as 19 leftovers. Each such claim now names its hold by the
/// release's own keeps, in its order: a car's `review` step is
/// `review-edge`; a step a newer open run names
/// ([`crate::step_release::replaces_run`], the release's guard 5; review
/// f0961f0e F1) is `replaced-by-run`; and a packet an open car carries
/// ([`crate::car::carries`]) is `carried-by-car`. Nothing is named for a
/// claim nothing holds.
///
/// One `get_jobs` and one steps read over the closed-run claims'
/// packets, and the open cars and open runs, each read whole by
/// [`open_board`] — the same board the release judges against. A failed
/// or incomplete read fails the answer, named — an unread hold is not
/// "nothing holds it" (F2).
async fn mark_held_for<R: JobsRepository + ?Sized>(
    jobs: &R,
    claims: &mut [crate::claims_console::OpenClaim],
) -> Result<(), crate::claims_console::ClaimsError> {
    use crate::claims_console::{ClaimsError, HeldFor};
    let unavailable = |what: &str, error: crate::port::JobsError| {
        ClaimsError::Unavailable(format!("{what}: {error}"))
    };
    let key = |id: &str| {
        uuid::Uuid::parse_str(id.trim())
            .ok()
            .map(boss_core::job::JobId::from_uuid)
    };
    let left: Vec<boss_core::job::JobId> = claims
        .iter()
        .filter(|claim| claim.run_open == Some(false))
        .filter_map(|claim| key(&claim.job_id))
        .collect();
    if left.is_empty() {
        return Ok(());
    }
    let packets = jobs.get_jobs(&left).await.map_err(|e| {
        unavailable(
            "the packets closed-run claims stand on could not be read",
            e,
        )
    })?;
    let steps = jobs
        .list_steps_for_jobs(&left)
        .await
        .map_err(|e| unavailable("the steps closed-run claims stand on could not be read", e))?;
    let cars: Vec<(String, serde_json::Value)> =
        open_board(jobs, crate::regions::alone::CAR_KIND, "the open cars")
            .await?
            .into_iter()
            .map(|car| {
                (
                    car.id.to_string(),
                    serde_json::json!({ "metadata": car.metadata }),
                )
            })
            .collect();
    // The open runs, as the release's board holds them, for the newer
    // run a re-dispatch filed before it wrote the step's edge (F1).
    let runs: Vec<serde_json::Value> =
        open_board(jobs, crate::agent_budget::RUN_KIND, "the open runs")
            .await?
            .into_iter()
            .map(|run| {
                serde_json::json!({
                    "id": run.id.to_string(),
                    "kind": run.kind,
                    "status": "open",
                    "metadata": run.metadata,
                })
            })
            .collect();
    let slugs: std::collections::HashMap<String, String> = steps
        .iter()
        .filter_map(|step| Some((step.id.to_string(), step.spec_slug.clone()?)))
        .collect();
    let car_ids: std::collections::HashSet<String> = packets
        .iter()
        .filter(|job| job.kind == crate::regions::alone::CAR_KIND)
        .map(|job| job.id.to_string())
        .collect();
    let review_steps: std::collections::HashSet<String> = steps
        .iter()
        .filter(|step| car_ids.contains(&step.job_id.to_string()))
        .filter(|step| step.spec_slug.as_deref() == Some(crate::car::REVIEW_SLUG))
        .map(|step| step.id.to_string())
        .collect();
    // The release's order: the review edge, then a newer run naming the
    // step (guard 5), then the car carrying the packet.
    for claim in claims.iter_mut().filter(|c| c.run_open == Some(false)) {
        let (job, step) = (claim.job_id.trim(), claim.step_id.trim());
        let ended = claim.run.as_deref().map(str::trim).unwrap_or_default();
        let slug = slugs.get(step).map(String::as_str);
        claim.held_for = if review_steps.contains(step) {
            Some(HeldFor::ReviewEdge)
        } else if let Some(run) = runs.iter().find(|run| {
            crate::step_release::replaces_run(run, crate::agent_budget::RUN_KIND, ended, job, slug)
        }) {
            run["id"]
                .as_str()
                .map(|id| HeldFor::ReplacedByRun { run: id.to_owned() })
        } else {
            cars.iter()
                .find(|(_, car)| crate::car::carries(car, job))
                .map(|(id, _)| HeldFor::CarriedByCar { car: id.clone() })
        };
    }
    Ok(())
}

/// THE OPEN PACKETS OF ONE KIND, READ WHOLE OR NOT AT ALL (review
/// f0961f0e F2). A page and its count are separate reads in the
/// PostgreSQL adapter, so a board that moves between them, or between
/// pages, can leave rows unread; the old walk stopped on an empty page
/// even with rows still owed, and an unread hold then read as "nothing
/// holds it". The walk advances by what each page drew, keeps each id
/// once, and fails, named, unless it read exactly the count it was told
/// and that count held still (builder rule 21.2).
async fn open_board<R: JobsRepository + ?Sized>(
    jobs: &R,
    kind: &str,
    what: &str,
) -> Result<Vec<boss_core::job::Job>, crate::claims_console::ClaimsError> {
    let filter = crate::port::JobFilter {
        kind: Some(kind.to_owned()),
        status: Some(boss_core::job::JobStatus::Open),
        ..Default::default()
    };
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let (mut offset, mut totals) = (0i64, Vec::new());
    loop {
        let (page, total) = jobs.list_jobs(&filter, 500, offset).await.map_err(|e| {
            crate::claims_console::ClaimsError::Unavailable(format!(
                "{what} could not be read: {e}"
            ))
        })?;
        totals.push(total);
        let drawn = page.len() as i64;
        offset += drawn;
        rows.extend(page.into_iter().filter(|job| seen.insert(job.id)));
        if drawn == 0 || offset >= total {
            break;
        }
    }
    match board_unaccounted(&totals, rows.len()) {
        Some(why) => Err(crate::claims_console::ClaimsError::Unavailable(format!(
            "{what} could not be read whole: {why}"
        ))),
        None => Ok(rows),
    }
}

/// PURE: why a paged walk that saw these counts and read `read` distinct
/// rows cannot stand for the whole board, if it cannot (F2).
fn board_unaccounted(totals: &[i64], read: usize) -> Option<String> {
    let first = *totals.first()?;
    let last = *totals.last()?;
    if totals.iter().any(|t| *t != first) {
        return Some(format!(
            "its count moved from {first} to {last} while it was paged"
        ));
    }
    (read as i64 != last).then(|| format!("{read} of the {last} it counts were read"))
}

/// The gate the claims read stands behind: the existing full job-read
/// scope, and a wired materialized reader. A narrower scope is 403, an
/// unwired reader is named 503, never a missing route.
async fn scoped_history<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<Arc<dyn crate::claims_console::ClaimsHistory>, Response> {
    let predicate = state
        .policy
        .scope_of(user, controls::READ_JOB)
        .await
        .map_err(|error| error.into_response())?;
    if JobScope::from_predicate(user, &predicate) != JobScope::All {
        return Err((
            StatusCode::FORBIDDEN,
            "claims console requires the existing full job-read scope",
        )
            .into_response());
    }
    state.claims_history.clone().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "claims history unavailable: materialized reader not configured",
        )
            .into_response()
    })
}

/// The claims read's answer shape: the 2 s deadline, Invalid 400,
/// everything else a named 503. The 410 for a cut outside retention went
/// with the historical read that was its only source (backlog 4bec011d).
async fn answer<T: serde::Serialize>(
    read: impl std::future::Future<Output = Result<T, crate::claims_console::ClaimsError>>,
    trace: crate::claims_console::ReadTrace,
) -> Response {
    match tokio::time::timeout(std::time::Duration::from_secs(2), read).await {
        Ok(Ok(reading)) => Json(reading).into_response(),
        Ok(Err(error @ crate::claims_console::ClaimsError::Invalid(_))) => {
            (StatusCode::BAD_REQUEST, error.to_string()).into_response()
        }
        Ok(Err(error)) => (StatusCode::SERVICE_UNAVAILABLE, error.to_string()).into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "claims history unavailable: outer deadline exhausted; {}",
                trace.describe()
            ),
        )
            .into_response(),
    }
}

pub(super) async fn read<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(query): axum::extract::Query<Query>,
) -> Response {
    let history = match scoped_history(&state, &user).await {
        Ok(history) => history,
        Err(refused) => return refused,
    };
    // After policy, like every jobs read: an unscoped caller learns
    // nothing about the parameters (the every-jobs-read pin).
    if query.as_of.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            "as_of is retired: the claims console's time travel went with its \
             scrubber (backlog 4bec011d); GET /api/claims answers the head only",
        )
            .into_response();
    }
    let hours = match crate::regions::parse_window(query.window.as_deref()) {
        Ok(hours) => hours,
        Err(why) => return (StatusCode::BAD_REQUEST, why).into_response(),
    };
    // The subtree is resolved before the history is read, so a station no
    // tree row is costs no claims read (backlog d05e29a7).
    let within = match query.station.as_deref() {
        Some(station) => match subtree_of(&state, station).await {
            Ok(within) => within,
            Err(refused) => return refused,
        },
        None => None,
    };
    // A request-owned trace, so a deadline names the statement it
    // interrupted (backlog 81f8e468).
    let trace = crate::claims_console::ReadTrace::default();
    let observer = trace.clone();
    answer(
        async {
            observer.start("clock");
            let now = state.claims_history_clock.now().await.now;
            observer.finish();
            let mut narrowed = history
                .read_traced(hours, now, observer.clone())
                .await
                .map(|reading| narrow(reading, within, query.limit))?;
            observer.start("runs");
            mark_open_runs(state.jobs.as_ref(), &mut narrowed.reading.claims).await?;
            observer.finish();
            observer.start("holds");
            mark_held_for(state.jobs.as_ref(), &mut narrowed.reading.claims).await?;
            observer.finish();
            Ok(narrowed)
        },
        trace,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::board_unaccounted;

    /// Review f0961f0e F2: a walk stands for the whole board only when it
    /// read exactly the count it was told, and that count held still.
    #[test]
    fn a_paged_board_walk_stands_only_when_it_read_the_count_it_was_told() {
        assert_eq!(board_unaccounted(&[31], 31), None);
        assert_eq!(board_unaccounted(&[700, 700], 700), None);
        assert_eq!(board_unaccounted(&[0], 0), None);
        // An empty page while rows were still owed (the old walk stopped here).
        assert!(board_unaccounted(&[700, 700], 500).is_some());
        // The count moved between pages: an admission or close mid-walk.
        assert!(board_unaccounted(&[700, 701], 701).is_some());
        // A page and its count read apart: more rows than it counts.
        assert!(board_unaccounted(&[31], 32).is_some());
    }
}
