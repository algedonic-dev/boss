//! The flag door and the open-flags read (design 59728673 car 1, backlog
//! 274148b2). The rule is `crate::flags`; these handlers own the I/O.
//!
//! - `POST /api/jobs/{id}/flags` raises one flag: the job metadata
//!   merge's gate (`(Update, job)` plus the scope check), because the
//!   write lands in the job's metadata. The entry is appended under a
//!   compare-and-set on the row the handler judged, so a concurrent write
//!   is never undone; a lost race re-reads and judges again, at most
//!   [`ATTEMPTS`] times. The raised event is published after the write
//!   lands, and the answer says whether it was: the list is the record,
//!   so an unpublished event loses no flag, but a subscriber that missed
//!   it is told so rather than left to assume.
//! - `GET /api/flags[?open=true|false]` lists the flags on the packets
//!   the caller's job-read scope reads, oldest first. `open` defaults to
//!   true. Paged to the total, never a sample: a flag on an unread tail
//!   would read as none.
//! - `GET /api/flags/desk/{person}` (car 2) lists the open flags that
//!   reach that person's desk, by `crate::flag_desk`'s walk. Under the
//!   flags prefix, not `/api/people/{id}/…`: the gateway's people
//!   catch-all leaves no room for a parameter segment beside it.
//! - `POST /api/jobs/{id}/flags/{flag}/answer` (car 3) records a
//!   person's answer and clears the flag; see [`post_flag_answer`].

use axum::extract::{Path, Query};

use super::*;
use crate::flag_desk;
use crate::flags::{self, AnswerRequest, FlagRequest, Raise};

/// How many times the door re-reads and re-judges a job another writer
/// changed under it before answering 409.
const ATTEMPTS: usize = 3;

/// `POST /api/jobs/{id}/flags` — raise a flag for a person's decision.
/// Body `{question, context_md, proposal, why?}`; 201 with `{flag,
/// job_id, event_published}`. Refuses with 422 a missing or over-long
/// text, and with 409 a finished job, a job already holding the most
/// open flags or the most entries, and a stored `flags` key that is not
/// a list of flags.
pub(super) async fn post_job_flag<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(req): Json<FlagRequest>,
) -> Response {
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let mut job = match state.jobs.get_job(&job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => return e.into_response(),
    };
    if !scope_matches(&user, &scope, &job) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    // The station the job stands at: its live step's queue (`metadata.at`),
    // the start of car 2's walk up the line (D3). A job with no live step
    // records none here, and car 2 starts from its protocol's owner.
    let steps = match state.jobs.list_steps(&job_id).await {
        Ok(steps) => steps,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let station = steps
        .iter()
        .filter(|s| matches!(s.status, StepStatus::Ready | StepStatus::Active))
        .find_map(|s| s.metadata.get("at").and_then(serde_json::Value::as_str))
        .map(str::to_string);

    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let flag_id = uuid::Uuid::new_v4().to_string();
    for _ in 0..ATTEMPTS {
        if matches!(job.status, JobStatus::Closed | JobStatus::Cancelled) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "a finished job owes no decision: a flag is raised on a draft or open job",
                    "job_id": job_id.to_string(),
                })),
            )
                .into_response();
        }
        let stamp = state
            .publisher
            .stamp_with_actor(actor.clone())
            .await
            .with_partition(job.partition);
        let at = stamp.timestamp.to_rfc3339();
        let by = actor.to_string();
        let who = Raise {
            id: &flag_id,
            by: &by,
            at: &at,
            station: station.as_deref(),
        };
        let judged = flags::raised(&job.metadata, &req, &who)
            .and_then(|entry| Ok((flags::append_patch(&job.metadata, entry.clone())?, entry)));
        let (patch, entry) = match judged {
            Ok(both) => both,
            Err(refusal) => {
                let code = if refusal.is_conflict() {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                };
                return (
                    code,
                    Json(serde_json::json!({
                        "error": refusal.message(),
                        "job_id": job_id.to_string(),
                    })),
                )
                    .into_response();
            }
        };
        match state
            .jobs
            .merge_job_metadata_at(&job_id, &patch, Some(&job), &stamp)
            .await
        {
            Ok(_) => {
                let published = state
                    .publisher
                    .publish(stamp.event(
                        flags::RAISED,
                        serde_json::json!({ "job_id": job_id.to_string(), "flag": entry }),
                    ))
                    .await;
                return (
                    StatusCode::CREATED,
                    Json(serde_json::json!({
                        "job_id": job_id.to_string(),
                        "flag": entry,
                        "event_published": published,
                    })),
                )
                    .into_response();
            }
            // Another writer moved the row after it was judged: nothing
            // was written. Read it again and judge it again.
            Err(crate::port::JobsError::JobChanged { .. }) => {
                job = match state.jobs.get_job(&job_id).await {
                    Ok(Some(j)) => j,
                    Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
                    }
                };
            }
            Err(crate::port::JobsError::NotFound(_)) => {
                return (StatusCode::NOT_FOUND, "job not found").into_response();
            }
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": format!("the job changed under each of {ATTEMPTS} attempts and no flag was written: raise it again"),
            "job_id": job_id.to_string(),
        })),
    )
        .into_response()
}

/// `POST /api/jobs/{id}/flags/{flag}/answer` — the person answers a flag
/// (design 59728673 car 3, D6). Body `{kind: approve|choose|reply,
/// text?}`; 200 with `{job_id, decision_key, decision, flag,
/// event_published, event_staged}`. The event is staged for the relay;
/// this request does not wait for publication.
///
/// A PERSON'S DOOR. The caller must be a person by the one test the
/// human-only steps and file-an-ops-request use
/// (`crate::human_only::person_check`): the pod door signs as
/// `claude@algedonic.dev`, which resolves to the agent `agent-claude`, and
/// both are refused, as is every automation, whatever role it holds. A
/// roster that cannot answer refuses too (fail closed). As that door's
/// own note says, the machine door believes the id it is handed, so this
/// refuses an agent that says it is one, not a forged person; a person
/// answers through the web app's signed-in session, whose id the gateway
/// sets, until native sign-in exists (D6).
///
/// Then the job metadata merge's gate, `(Update, job)` plus scope, as the
/// raise door asks. The flags list and the decision key are written in
/// one merge under a compare-and-set on the row judged, retried like the
/// raise; the job's steps are never read or written. `jobs.flag.cleared`
/// is staged with the answer so relay delivery can outlive this request.
pub(super) async fn post_flag_answer<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path((id, flag_id)): Path<(String, String)>,
    CurrentUser(user): CurrentUser,
    Json(req): Json<AnswerRequest>,
) -> Response {
    let refuse = |code: StatusCode, body: serde_json::Value| (code, Json(body)).into_response();
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return refuse(
            StatusCode::UNAUTHORIZED,
            serde_json::json!({ "error": flags::ANSWER_RULE, "actor_id": user.id }),
        );
    }
    if let Err(why) = crate::human_only::person_check(state.roster.as_deref(), &user.id).await {
        return refuse(
            StatusCode::FORBIDDEN,
            serde_json::json!({
                "error": flags::ANSWER_RULE,
                "actor_id": user.id,
                "why": why.to_string(),
                "hint": "the person the flag reaches answers it, signed in as themselves on \
                         the web app; an agent that holds the job reads the answer and acts",
            }),
        );
    }
    let job_id = match super::jobs::resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let mut job = match state.jobs.get_job(&job_id).await {
        Ok(Some(j)) => j,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(Decision::Allow { scope }) => scope,
        Err(e) => return e.into_response(),
    };
    if !scope_matches(&user, &scope, &job) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    for _ in 0..ATTEMPTS {
        let stamp = state
            .publisher
            .stamp_with_actor(actor.clone())
            .await
            .with_partition(job.partition);
        let answered =
            match flags::answered(&job.metadata, &flag_id, &req, &user.id, stamp.timestamp) {
                Ok(answered) => answered,
                Err(refusal) => {
                    let code = StatusCode::from_u16(refusal.status())
                        .unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
                    let mut body = refusal.body();
                    body["job_id"] = job_id.to_string().into();
                    body["flag_id"] = flag_id.clone().into();
                    return refuse(code, body);
                }
            };
        let cleared = stamp.event(
            flags::CLEARED,
            serde_json::json!({
                "job_id": job_id.to_string(),
                "flag_id": flag_id,
                "decision_key": answered.key,
                "decision": answered.decision,
            }),
        );
        match state
            .jobs
            .merge_job_metadata_with_event_at(
                &job_id,
                &answered.patch,
                Some(&job),
                None,
                &stamp,
                Some(&cleared),
            )
            .await
        {
            Ok(_) => {
                return Json(serde_json::json!({
                    "job_id": job_id.to_string(),
                    "decision_key": answered.key,
                    "decision": answered.decision,
                    "flag": answered.flag,
                    "event_published": false,
                    "event_staged": true,
                }))
                .into_response();
            }
            // Another writer moved the row after it was judged: nothing
            // was written. Read it again and judge it again.
            Err(crate::port::JobsError::JobChanged { .. }) => {
                job = match state.jobs.get_job(&job_id).await {
                    Ok(Some(j)) => j,
                    Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
                    Err(e) => {
                        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
                    }
                };
            }
            Err(crate::port::JobsError::NotFound(_)) => {
                return (StatusCode::NOT_FOUND, "job not found").into_response();
            }
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    }
    refuse(
        StatusCode::CONFLICT,
        serde_json::json!({
            "error": format!("the job changed under each of {ATTEMPTS} attempts and the answer was not written: send it again"),
            "job_id": job_id.to_string(),
            "flag_id": flag_id,
        }),
    )
}

#[derive(Deserialize, Default)]
pub(super) struct FlagsQuery {
    /// `true` (the default): open flags only. `false`: every flag,
    /// cleared ones included.
    open: Option<bool>,
}

/// `GET /api/flags[?open=true|false]` — the flags on the packets the
/// caller's job-read scope reads, oldest first, each beside its job's id,
/// kind, title and status. A caller whose scope reads no packets is
/// refused, never answered an empty list.
pub(super) async fn list_flags<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(q): Query<FlagsQuery>,
) -> Response {
    let scope = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(p) => JobScope::from_predicate(&user, &p),
        Err(e) => return e.into_response(),
    };
    if matches!(scope, JobScope::None) {
        return (
            StatusCode::FORBIDDEN,
            "this caller's policy scope reads no packets, so no flag on one is read for it",
        )
            .into_response();
    }
    let filter = JobFilter {
        metadata_has: Some(flags::FLAGS_KEY.to_string()),
        scope,
        ..Default::default()
    };
    let packets = match crate::list_every::list_every(state.jobs.as_ref(), &filter, MAX_LIMIT).await
    {
        Ok(rows) => rows,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let only_open = q.open.unwrap_or(true);
    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for job in &packets {
        let Some(entries) = flags::stored(&job.metadata) else {
            unreadable.push(job.id.to_string());
            continue;
        };
        for flag in entries {
            if only_open && !flags::is_open(&flag) {
                continue;
            }
            rows.push(serde_json::json!({
                "job_id": job.id.to_string(),
                "job_kind": job.kind,
                "job_title": job.title,
                "job_status": job.status,
                "open": flags::is_open(&flag),
                "flag": flag,
            }));
        }
    }
    rows.sort_by(|a, b| {
        a["flag"]["at"]
            .as_str()
            .unwrap_or("")
            .cmp(b["flag"]["at"].as_str().unwrap_or(""))
    });
    Json(serde_json::json!({
        "count": rows.len(),
        "open_only": only_open,
        "flags": rows,
        // A stored key that is not a list of flags is named, never
        // silently read as holding none.
        "unreadable_jobs": unreadable,
    }))
    .into_response()
}

/// 503 naming the input a desk read could not have, so an unanswerable
/// read is never an empty desk (builder rule 21.2).
fn desk_unavailable(what: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "error": format!("the flag desk cannot be computed: {what}"),
        })),
    )
        .into_response()
}

/// `GET /api/flags/desk/{person}` — the open flags that reach this
/// person's desk (design 59728673 car 2, D3-D5), oldest first, each with
/// its age in seconds and how it was routed: `seat` (the person is seated
/// at the first station up the job's line with anyone seated) or
/// `fallback` (nobody is seated on the line, and the person holds
/// [`crate::flag_desk::FALLBACK_ROLE`]). Computed on every read from the
/// seating record; nothing is stored per job.
///
/// Read over the same packets as `GET /api/flags` — the caller's job-read
/// scope — so no desk shows a flag its reader could not read. A roster,
/// station tree or protocol registry that cannot answer is 503, never an
/// empty desk. Beside, not inside, d0a8ab3f's step desk (D5): a flag has
/// no step by construction.
pub(super) async fn desk_flags<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(person): Path<String>,
) -> Response {
    let scope = match state.policy.scope_of(&user, controls::READ_JOB).await {
        Ok(p) => JobScope::from_predicate(&user, &p),
        Err(e) => return e.into_response(),
    };
    if matches!(scope, JobScope::None) {
        return (
            StatusCode::FORBIDDEN,
            "this caller's policy scope reads no packets, so no flag on one is read for it",
        )
            .into_response();
    }
    let Some(roster) = state.roster.as_ref() else {
        return desk_unavailable("no people roster is wired to this service".into());
    };
    let Some(stations) = state.stations.as_ref() else {
        return desk_unavailable("no station registry is wired to this service".into());
    };
    let Some(workflows) = state.kind_registry.as_ref() else {
        return desk_unavailable("no protocol registry is wired to this service".into());
    };
    let seats = match roster.seated().await {
        Ok(seats) => seats,
        Err(e) => return desk_unavailable(format!("the people roster's seats: {e}")),
    };
    let fallback = match roster.active_holders(flag_desk::FALLBACK_ROLE).await {
        Ok(holders) => holders,
        Err(e) => {
            return desk_unavailable(format!(
                "the holders of `{}`: {e}",
                flag_desk::FALLBACK_ROLE
            ));
        }
    };
    let tree = match stations.list_active().await {
        Ok(rows) => rows,
        Err(e) => return desk_unavailable(format!("the station tree: {e}")),
    };
    if crate::station_tree::line_of(&tree, None).is_empty() {
        return desk_unavailable("the station tree has no single root to walk up to".into());
    }
    let filter = JobFilter {
        metadata_has: Some(flags::FLAGS_KEY.to_string()),
        scope,
        ..Default::default()
    };
    let packets = match crate::list_every::list_every(state.jobs.as_ref(), &filter, MAX_LIMIT).await
    {
        Ok(rows) => rows,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    // One owner read per protocol kind, not per job.
    let mut owners: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let mut rows: Vec<serde_json::Value> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for job in &packets {
        let Some(entries) = flags::stored(&job.metadata) else {
            unreadable.push(job.id.to_string());
            continue;
        };
        let open: Vec<serde_json::Value> = entries.into_iter().filter(flags::is_open).collect();
        if open.is_empty() {
            continue;
        }
        let steps = match state.jobs.list_steps(&job.id).await {
            Ok(steps) => steps,
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
        if !owners.contains_key(&job.kind) {
            let owner = match workflows.get_active(&job.kind).await {
                Ok(spec) => crate::station_tree::protocol_owner(&spec).map(str::to_string),
                // A kind with no active protocol row has no owner: its
                // walk starts at the root, as `line_of` does for none.
                Err(WorkflowError::NotFound(_)) => None,
                Err(e) => return desk_unavailable(format!("protocol `{}`: {e}", job.kind)),
            };
            owners.insert(job.kind.clone(), owner);
        }
        let owner = owners.get(&job.kind).and_then(Option::as_deref);
        let start = flag_desk::start_station(
            steps
                .iter()
                .filter(|s| matches!(s.status, StepStatus::Ready | StepStatus::Active))
                .map(|s| s.metadata.get("at").and_then(serde_json::Value::as_str)),
            owner,
        );
        let line = crate::station_tree::line_of(&tree, start);
        let to = flag_desk::recipients(&line, &seats, &fallback);
        if !to.people.contains(&person) {
            continue;
        }
        for flag in open {
            let age = flag["at"]
                .as_str()
                .and_then(|at| flag_desk::age_seconds(at, now));
            rows.push(serde_json::json!({
                "job_id": job.id.to_string(),
                "job_kind": job.kind,
                "job_title": job.title,
                "job_status": job.status,
                "age_seconds": age,
                "routed": {
                    "by": if to.by_fallback() { "fallback" } else { "seat" },
                    "seated_at": to.seated_at,
                    "walked_from": line.first().map(|s| s.name.clone()),
                },
                "flag": flag,
            }));
        }
    }
    rows.sort_by(|a, b| {
        a["flag"]["at"]
            .as_str()
            .unwrap_or("")
            .cmp(b["flag"]["at"].as_str().unwrap_or(""))
    });
    Json(serde_json::json!({
        "person": person,
        "read_at": now.to_rfc3339(),
        "count": rows.len(),
        "fallback_role": flag_desk::FALLBACK_ROLE,
        "flags": rows,
        "unreadable_jobs": unreadable,
    }))
    .into_response()
}
