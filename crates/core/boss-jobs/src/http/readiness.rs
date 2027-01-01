//! Recovery after a writer committed its state but missed its readiness pass.
//! The clock invokes the same pinned protocol/CAS evaluator as ordinary writes.
//! GET is an interval audit, not a transaction-wide snapshot or a write.
//!
//! A READY MARKER IS RECOVERED TOO (backlog ee399c2c). A marker the system
//! completes itself (`StepType::completes_itself_when_ready`) is completed
//! by `complete-marker-on-step-ready` on its `step.ready` event, and only
//! there. Measured 2026-10-30 04:12-04:30Z: gate-run a2e19072's `green` sat
//! READY with no `completed_by` after its verdict, and the packet never
//! settled. A re-send of the verdict cannot re-emit a ready event for a
//! step already ready, and this sweep read only PENDING steps — so a lost
//! or timed-out event (the API was logging 35-60 statement timeouts per
//! ten minutes) left the packet open forever. Each pass now completes
//! every marker that was READY when it read the packet, through the same
//! step PUT the rule sends, credited to the rule that fired the pass.
//!
//! THE ENGINE IS THE ONE JUDGE (backlogs 7d75ba8f, 236cc51b). Which
//! moves a packet is owed is [`crate::registry::moves_owed`] — the engine
//! itself, run on a copy — so a lost SKIP is found as a lost promotion
//! is, and a state the engine ignores is counted, never an error: a kind
//! with no protocol row, and a pending step its protocol does not
//! describe (`POST /api/jobs/{id}/steps` makes one). One packet of either
//! shape answered 503 for the whole estate.
//!
//! A STATION FRAME'S STEPS ARE JUDGED TOO (backlog 71bfc9f7), each by the
//! protocol its frame pinned. They are in no packet's protocol, so this
//! sweep counted them as ungoverned, and a move lost on one stayed lost.
//!
//! AND SO IS THE RETURN ITSELF (backlog c0b63303). A frame's terminal can be
//! completed and its return refused, or never asked for by a writer that
//! stopped in between. No step is waiting then, so every pass called the
//! packet clean and it never came back. Each pass now asks for that return
//! again. One still refused is listed when the packet names what it waits
//! for, and otherwise fails the pass.
//!
//! A SETTLED PACKET COSTS NO READ OF ITS OWN (backlog 12faf9dc). Reading
//! each open packet alone was two or three statements a packet, 14 to 100
//! seconds a pass over 1,870 of them. The inventory now judges each page
//! from its own rows and one read of their steps, and only what it cannot
//! call settled is read alone, as before. Nothing is written on a page's
//! word: it can only leave a packet to the next pass.

use super::*;
use boss_core::actor::ActorId;
use boss_policy_client::{Predicate, Scope, User};
use std::collections::{HashMap, HashSet};

/// A ready marker a pass read, and what it did about it.
#[derive(Serialize)]
struct ReadyMarker {
    job_id: String,
    step_id: String,
    kind: String,
    /// `ready` — the audit writes nothing; `completed` — this pass
    /// completed it; `raced` — another writer (the event's own rule, or
    /// the close of a terminal this pass completed, which skips every
    /// open sibling) moved the row first, so this pass recorded nothing
    /// and the next one reads it afresh; `needs-a-person` — it owes a
    /// field only a person can fill, as `jobs.complete_step` says too.
    outcome: &'static str,
}

const PAGE: i64 = 500;
const MAX_JOBS: usize = 10_000;

#[derive(Serialize)]
struct Waiting {
    job_id: String,
    step_id: String,
    workflow_kind: String,
    workflow_version: i32,
    ready_when: String,
    /// What the engine would make of it: `ready`, or `skipped` for a
    /// branch that can no longer be taken.
    moves_to: StepStatus,
}

/// The innermost open frame of a packet, its terminal completed and its
/// return not made.
#[derive(Serialize)]
struct Unreturned {
    job_id: String,
    frame_id: String,
    station: String,
    step_id: String,
    /// What the return contract still asks of the packet, as the terminal
    /// records it ([`crate::station_returns::HELD_FOR_RETURN`]). Null when
    /// the packet names no wait: the return was lost, or was refused for
    /// another reason.
    waits_for: serde_json::Value,
}

/// What one packet showed a pass. Filled as the pass goes and reported
/// whether or not it then failed (backlog 86c5e295): a marker this pass
/// completed stays completed when the next thing on its packet errors,
/// and a report that dropped it named no completion it had made.
#[derive(Default)]
struct Found {
    owed: Vec<Waiting>,
    unreturned: Option<Unreturned>,
    markers: Vec<ReadyMarker>,
    ungoverned: usize,
    unclosed: bool,
}

#[derive(Serialize)]
struct Report {
    started_at: chrono::DateTime<chrono::Utc>,
    finished_at: chrono::DateTime<chrono::Utc>,
    complete: bool,
    global: bool,
    jobs_discovered: usize,
    jobs_scanned: usize,
    /// Pending steps the engine would move now, a skip counted with a
    /// promotion: `data.len()`. The name is older than the skips and the
    /// clock handler certifies on it.
    satisfied_pending: usize,
    /// Pending steps no predicate governs — the packet's kind has no
    /// protocol row, or neither its protocol nor an open station frame's
    /// describes the step. The engine never moves one, so none is owed
    /// anything.
    ungoverned_pending: usize,
    /// Open packets with every step finished, owed their close.
    unclosed: Vec<String>,
    data: Vec<Waiting>,
    /// Frames whose return is still owed when the pass ends.
    unreturned: Vec<Unreturned>,
    ready_markers: Vec<ReadyMarker>,
    errors: Vec<String>,
}

pub(super) async fn audit<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    run(state, user, false).await
}

pub(super) async fn reconcile<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    run(state, user, true).await
}

async fn run<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: Arc<JobsApiState<R, B>>,
    user: User,
    repair: bool,
) -> Response {
    let predicate = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    if matches!(predicate, Predicate::None) {
        return (
            StatusCode::FORBIDDEN,
            "readiness audit requires a readable job scope",
        )
            .into_response();
    }
    let mut write_scopes = Vec::new();
    if repair {
        for control in [controls::UPDATE_JOB, controls::UPDATE_STEP] {
            match state.policy.ask(&user, control).await {
                Ok(Decision::Allow { scope }) if !matches!(scope, Scope::None) => {
                    write_scopes.push(scope)
                }
                Ok(Decision::Allow { .. }) | Ok(Decision::Deny { .. }) => {
                    return (
                        StatusCode::FORBIDDEN,
                        "readiness repair requires job and step update authority",
                    )
                        .into_response();
                }
                Err(e) => return e.into_response(),
            }
        }
    }
    let actor = match user.ambient_actor() {
        Some(actor) => actor,
        None if !repair => ActorId::automation("readiness-audit"),
        None => {
            return (
                StatusCode::FORBIDDEN,
                "readiness repair requires an identified actor",
            )
                .into_response();
        }
    };
    let scope = JobScope::from_predicate(&user, &predicate);
    if matches!(scope, JobScope::None) {
        return (
            StatusCode::FORBIDDEN,
            "readiness audit scope admits no jobs",
        )
            .into_response();
    }
    let mut report = Report {
        started_at: boss_clock_client::wall_now(),
        finished_at: boss_clock_client::wall_now(),
        complete: false,
        global: matches!(scope, JobScope::All),
        jobs_discovered: 0,
        jobs_scanned: 0,
        satisfied_pending: 0,
        ungoverned_pending: 0,
        unclosed: Vec::new(),
        data: Vec::new(),
        unreturned: Vec::new(),
        ready_markers: Vec::new(),
        errors: Vec::new(),
    };
    let filter = JobFilter {
        status: Some(JobStatus::Open),
        scope: scope.clone(),
        oldest_first: true,
        ..Default::default()
    };
    // Finish discovery BEFORE any writes: a terminal transition must not move
    // the offset under our feet. A changing inventory refuses completeness.
    let mut ids: Vec<(boss_core::job::JobId, Option<usize>)> = Vec::new();
    let mut specs = HashMap::new();
    let mut seen = HashSet::new();
    let mut expected = None;
    loop {
        let (rows, total) = match state.jobs.list_jobs(&filter, PAGE, ids.len() as i64).await {
            Ok(read) => read,
            Err(e) => {
                report.errors.push(format!("open job inventory: {e}"));
                break;
            }
        };
        if total < 0 || total as usize > MAX_JOBS || expected.is_some_and(|old| old != total) {
            report.errors.push(format!("open job inventory changed or exceeds {MAX_JOBS} jobs: expected {expected:?}, got {total}"));
            break;
        }
        expected = Some(total);
        if rows.is_empty() && ids.len() < total as usize {
            report.errors.push(format!(
                "open job inventory ended at {} of {total}",
                ids.len()
            ));
            break;
        }
        if let Some(twice) = rows.iter().find(|job| !seen.insert(job.id.to_string())) {
            report
                .errors
                .push(format!("open job inventory repeated {}", twice.id));
            break;
        }
        let settled = settled(&state, &rows, &mut specs).await;
        ids.extend(rows.iter().map(|job| {
            let writable = !repair || write_scopes.iter().all(|s| scope_matches(&user, s, job));
            let settled = settled.get(&job.id.to_string()).copied();
            (job.id, settled.filter(|_| writable))
        }));
        if ids.len() > total as usize {
            report
                .errors
                .push("open job inventory returned more rows than its total".into());
        }
        if !report.errors.is_empty() || ids.len() >= total as usize {
            break;
        }
    }
    report.jobs_discovered = ids.len();
    if report.errors.is_empty() {
        for (id, settled) in ids {
            if let Some(ungoverned) = settled {
                report.jobs_scanned += 1;
                report.ungoverned_pending += ungoverned;
                continue;
            }
            let mut found = Found::default();
            match inspect(
                &state,
                &user,
                &scope,
                &write_scopes,
                &actor,
                &id,
                repair,
                &mut found,
            )
            .await
            {
                Ok(()) => report.jobs_scanned += 1,
                Err(e) => report.errors.push(format!("job {id}: {e}")),
            }
            report.data.extend(found.owed);
            report.unreturned.extend(found.unreturned);
            report.ready_markers.extend(found.markers);
            report.ungoverned_pending += found.ungoverned;
            if found.unclosed {
                report.unclosed.push(id.to_string());
            }
        }
    }
    report.satisfied_pending = report.data.len();
    report.complete = report.errors.is_empty();
    report.finished_at = boss_clock_client::wall_now();
    let status = if report.complete {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(report)).into_response()
}

/// The packets of a page that owe nothing, each with its pending steps no
/// predicate governs. Anything short of that is absent and is read alone:
/// a packet with a move, a marker, a return or a close to make, one that
/// may stand in a station frame, and every packet of a page whose steps
/// could not be read, so one unreadable packet stops only itself.
async fn settled<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    page: &[Job],
    specs: &mut HashMap<(String, i32), Option<WorkflowSpec>>,
) -> HashMap<String, usize> {
    let ids: Vec<_> = page.iter().map(|job| job.id).collect();
    let mut steps: HashMap<String, Vec<Step>> = HashMap::new();
    match state.jobs.list_steps_for_jobs(&ids).await {
        Ok(rows) => {
            for step in rows {
                steps.entry(step.job_id.to_string()).or_default().push(step);
            }
        }
        Err(_) => return HashMap::new(),
    }
    let mut settled = HashMap::new();
    for job in page {
        let id = job.id.to_string();
        let steps = steps.remove(&id).unwrap_or_default();
        let version = (job.kind.clone(), job.workflow_version);
        if !specs.contains_key(&version) {
            // A protocol that cannot be read is not kept: each of its
            // packets says so for itself.
            let Ok(spec) = pinned(state, job).await else {
                continue;
            };
            specs.insert(version.clone(), spec);
        }
        let spec = specs.get(&version).and_then(Option::as_ref);
        if steps.iter().any(|step| is_ready_marker(state, step)) || may_be_framed(spec, &steps) {
            continue;
        }
        let mut found = Found::default();
        if read(state, job, spec, steps, &mut found).await.is_ok()
            && found.owed.is_empty()
            && !found.unclosed
        {
            settled.insert(id, found.ungoverned);
        }
    }
    settled
}

/// A ready step the system completes itself.
fn is_ready_marker<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &JobsApiState<R, B>,
    step: &Step,
) -> bool {
    step.status == StepStatus::Ready
        && state
            .step_registry
            .get(&step.kind)
            .is_some_and(crate::step_registry::StepType::completes_itself_when_ready)
}

/// PURE: whether a waiting or completed step stands past the packet's own
/// protocol, where a station frame's steps stand.
fn may_be_framed(spec: Option<&WorkflowSpec>, steps: &[Step]) -> bool {
    let own = spec.map_or(0, |spec| spec.steps.len());
    steps.iter().any(|step| {
        (step.status == StepStatus::Pending
            || (spec.is_some() && step.status == StepStatus::Completed))
            && usize::try_from(step.sort_order).is_ok_and(|at| at >= own)
    })
}

#[allow(clippy::too_many_arguments)]
async fn inspect<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    read_scope: &JobScope,
    write_scopes: &[Scope],
    actor: &ActorId,
    id: &boss_core::job::JobId,
    repair: bool,
    found: &mut Found,
) -> Result<(), String> {
    let Some(mut job) = state.jobs.get_job(id).await.map_err(|e| e.to_string())? else {
        return Err("packet disappeared during audit".into());
    };
    if job.status != JobStatus::Open || !read_scope.admits(&job) {
        return Ok(());
    }
    if repair
        && write_scopes
            .iter()
            .any(|scope| !scope_matches(user, scope, &job))
    {
        return Err("packet is outside repair authority".into());
    }
    let mut steps = state.jobs.list_steps(id).await.map_err(|e| e.to_string())?;
    // The markers READY as this pass read the packet — never one this
    // pass promotes below: that one's own event is in flight, and the
    // next pass recovers it if the event is lost.
    for step in steps.iter().filter(|step| is_ready_marker(state, step)) {
        let outcome = if repair {
            complete_marker(state, user, actor, step).await?
        } else {
            "ready"
        };
        found.markers.push(ReadyMarker {
            job_id: job.id.to_string(),
            step_id: step.id.to_string(),
            kind: step.kind.clone(),
            outcome,
        });
    }
    // A completed terminal closes the packet; any other completion
    // settled its readiness, and a row another writer moved may be the
    // same two things done by it. Judge what is left from the rows now.
    if found
        .markers
        .iter()
        .any(|m| matches!(m.outcome, "completed" | "raced"))
    {
        job = match state.jobs.get_job(id).await.map_err(|e| e.to_string())? {
            Some(job) if job.status == JobStatus::Open => job,
            _ => return Ok(()),
        };
        steps = state.jobs.list_steps(id).await.map_err(|e| e.to_string())?;
    }
    // A packet with an open frame has an open step: its hand-off.
    let spec = if steps
        .iter()
        .any(|step| !matches!(step.status, StepStatus::Completed | StepStatus::Skipped))
    {
        pinned(state, &job).await?
    } else {
        None
    };
    read(state, &job, spec.as_ref(), steps, found).await?;
    if !repair || (found.owed.is_empty() && found.unreturned.is_none() && !found.unclosed) {
        return Ok(());
    }
    if found.unreturned.is_some() {
        // What a re-send of the terminal runs: the return, then the
        // readiness and the close it may lead to.
        let refused = super::steps::settle_finished(state, &job, actor)
            .await
            .err();
        job = match state.jobs.get_job(id).await.map_err(|e| e.to_string())? {
            Some(job) if job.status == JobStatus::Open => job,
            _ => {
                found.unreturned = None;
                found.owed.clear();
                found.unclosed = false;
                return Ok(());
            }
        };
        steps = state.jobs.list_steps(id).await.map_err(|e| e.to_string())?;
        read(state, &job, spec.as_ref(), steps, found).await?;
        if let Some(owed) = &found.unreturned
            && owed.waits_for.is_null()
        {
            return Err(format!(
                "station frame {} at {} has not returned through its completed step {}: {}",
                owed.frame_id,
                owed.station,
                owed.step_id,
                refused.as_deref().unwrap_or("nothing said why")
            ));
        }
    }
    if !std::mem::take(&mut found.owed).is_empty() {
        super::steps::reevaluate_reported(state, &job, actor).await?;
        super::steps::reevaluate_open_frames(state, &job, actor).await?;
        steps = state.jobs.list_steps(id).await.map_err(|e| e.to_string())?;
        read(state, &job, spec.as_ref(), steps, found).await?;
        if !found.owed.is_empty() {
            return Err(format!(
                "{} owed moves remain unmade after bounded reevaluation",
                found.owed.len()
            ));
        }
    }
    // The last open step was one a skip above finished — or an earlier
    // pass finished it and could not write this close.
    if found.unclosed {
        super::steps::settle_finished(state, &job, actor).await?;
        found.unclosed = false;
    }
    Ok(())
}

/// The packet's pinned protocol, `None` for a kind that has no row: the
/// engine's own reading (`reevaluate_reported`), where that packet has
/// nothing to judge. A registry that could not answer, or that is not
/// there at all, is an error — neither says the row is absent.
async fn pinned<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
) -> Result<Option<WorkflowSpec>, String> {
    let registry = state
        .kind_registry
        .as_ref()
        .ok_or("workflow registry is unavailable")?;
    match registry.get_version(&job.kind, job.workflow_version).await {
        Ok(spec) => Ok(Some(spec)),
        Err(crate::registry::WorkflowError::NotFound(_)) => Ok(None),
        Err(e) => Err(format!(
            "pinned workflow {} v{}: {e}",
            job.kind, job.workflow_version
        )),
    }
}

/// Complete one ready marker exactly as `jobs.complete_step` does: a
/// status-only step PUT, as the caller (the rule that fired this pass),
/// through the one write door — its judgement, its row-version CAS, its
/// settle. What the row says afterwards decides the outcome, because a
/// PUT of a step another writer already completed also answers 204 and
/// writes nothing.
async fn complete_marker<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    user: &User,
    actor: &ActorId,
    step: &Step,
) -> Result<&'static str, String> {
    let response = super::steps::update_step_with_condition(
        state.clone(),
        (step.job_id.to_string(), step.id.to_string()),
        user.clone(),
        axum::http::HeaderMap::new(),
        serde_json::json!({ "status": "completed" }),
        None,
        None,
    )
    .await;
    let status = response.status();
    let named = || format!("marker {} ({})", step.id, step.kind);
    let refusal = if status.is_success() {
        None
    } else {
        Some(
            axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default(),
        )
    };
    let now = state.jobs.get_step(&step.id).await.map_err(|e| {
        format!(
            "{} answered {status} ({}); reading it back: {e}",
            named(),
            refusal.as_deref().unwrap_or("no body")
        )
    })?;
    // The row is read BEFORE a refusal is judged (backlog 86c5e295): this
    // pass PUTs every marker that was ready when it read the packet, and
    // a terminal among them closes the packet, which skips the rest. The
    // PUT of a skipped row is refused 409 as a backwards move, or 400 for
    // a required field it will never owe, and both were judged by their
    // text alone — an error on a packet already settled, and a person
    // asked for a step that is over.
    //
    // ONLY those two statuses. A 500 is a write that LANDED and whose
    // packet was not settled after it, so a finished row under it is the
    // fault, not its excuse.
    let refused_as_moot = matches!(status, StatusCode::CONFLICT | StatusCode::BAD_REQUEST);
    match (now, refusal) {
        (Some(now), None) if now.status == StepStatus::Completed => {
            Ok(if now.completed_by.as_ref() == Some(actor) {
                "completed"
            } else {
                "raced"
            })
        }
        (Some(now), None) if now.status == StepStatus::Skipped => Ok("raced"),
        (_, None) => Err(format!(
            "{} answered {status} and is not completed",
            named()
        )),
        (Some(now), Some(_))
            if refused_as_moot
                && matches!(now.status, StepStatus::Completed | StepStatus::Skipped) =>
        {
            Ok("raced")
        }
        (Some(_), Some(body)) if crate::step_registry::needs_a_person(status.as_u16(), &body) => {
            Ok("needs-a-person")
        }
        // Moved by another writer and still open: the next pass reads it.
        (Some(_), Some(body))
            if status == StatusCode::CONFLICT
                && serde_json::from_str::<serde_json::Value>(&body)
                    .is_ok_and(|v| v["code"] == crate::step_metadata_write::STEP_CHANGED_CODE) =>
        {
            Ok("raced")
        }
        (_, Some(body)) => Err(format!("{} refused completion {status}: {body}", named())),
    }
}

/// PURE: the return `frame` owes: a completed terminal of its own pinned
/// protocol, the frame still open.
fn unreturned(
    job: &Job,
    frame: &crate::station_frames::StationFrame,
    spec: &WorkflowSpec,
    steps: &[Step],
) -> Option<Unreturned> {
    let admitted = &frame.admitted;
    let done = admitted
        .step_ids
        .iter()
        .zip(&spec.steps)
        .filter(|(_, expected)| expected.terminal.is_some())
        .filter_map(|(id, _)| steps.iter().find(|step| step.id == *id))
        .find(|step| step.status == StepStatus::Completed)?;
    let wait = done
        .metadata
        .get(crate::station_returns::HELD_FOR_RETURN)
        .filter(|wait| wait["frame"] == frame.id.to_string());
    Some(Unreturned {
        job_id: job.id.to_string(),
        frame_id: frame.id.to_string(),
        station: admitted.station.clone(),
        step_id: done.id.to_string(),
        waits_for: wait.cloned().unwrap_or(serde_json::Value::Null),
    })
}

/// What the packet's steps show as they stand: the moves the engine would
/// make, the pending steps it would never move, and whether the packet is
/// finished and not closed. Replaces what an earlier reading of the same
/// packet found.
///
/// The frames are read only for a waiting or completed step past the
/// packet's own protocol, as the engine reads them, and the steps are read again after
/// them: a frame admitted in between would otherwise name steps this pass
/// never saw, and fail the pass for the whole estate.
async fn read<R: JobsRepository + 'static, B: EventBus + 'static>(
    state: &Arc<JobsApiState<R, B>>,
    job: &Job,
    spec: Option<&WorkflowSpec>,
    mut steps: Vec<Step>,
    found: &mut Found,
) -> Result<(), String> {
    let mut frames = Vec::new();
    if may_be_framed(spec, &steps) {
        frames = state
            .jobs
            .station_frames(&job.id)
            .await
            .map_err(|e| format!("reading the station frames failed: {e}"))?;
        frames.retain(|frame| frame.returned.is_none());
        if !frames.is_empty() {
            steps = state
                .jobs
                .list_steps(&job.id)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    found.unclosed = compute_job_status(&steps) == JobStatus::Closed;
    found.ungoverned = steps
        .iter()
        .filter(|step| step.status == StepStatus::Pending)
        .filter(|step| {
            !frames
                .iter()
                .any(|frame| frame.admitted.step_ids.contains(&step.id))
        })
        .filter(|step| {
            spec.is_none_or(|spec| {
                crate::registry::read_step(spec, &steps, &job.subject, &job.metadata, &step.id)
                    == crate::registry::ProtocolReading::Unpaired
            })
        })
        .count();
    let waiting = |spec: &WorkflowSpec, owed: crate::registry::OwedMove| Waiting {
        job_id: job.id.to_string(),
        step_id: steps[owed.step].id.to_string(),
        workflow_kind: spec.kind.clone(),
        workflow_version: spec.version,
        ready_when: owed.ready_when,
        moves_to: owed.to,
    };
    found.owed = Vec::new();
    found.unreturned = None;
    if let Some(spec) = spec {
        let owed = crate::registry::moves_owed(spec, &steps, &job.subject, &job.metadata);
        found
            .owed
            .extend(owed.into_iter().map(|owed| waiting(spec, owed)));
    }
    if frames.is_empty() {
        return Ok(());
    }
    let registry = state
        .kind_registry
        .as_ref()
        .ok_or("workflow registry is unavailable")?;
    for frame in &frames {
        let spec = crate::step_protocol::of_frame(registry.as_ref(), frame)
            .await
            .map_err(|e| e.to_string())?;
        // Only the innermost open frame can return.
        if frames.last().is_some_and(|top| top.id == frame.id) {
            found.unreturned = unreturned(job, frame, &spec, &steps);
        }
        let owed = crate::registry::frame_moves_owed(job, frame, &spec, &steps)
            .map_err(|e| format!("station frame {}: {e}", frame.id))?;
        found
            .owed
            .extend(owed.into_iter().map(|owed| waiting(&spec, owed)));
    }
    Ok(())
}
