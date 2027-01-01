//! A band that is full refuses one more (design fe4a08fc D2, D3; backlog
//! 0e13e3b4). [`crate::priority::enters`] says whether a write brings an
//! item into a limited band; this counts the band and answers for the
//! three doors that can: the filing, the priority door and the whole-job
//! PUT.
//!
//! The count is read before the write, not under its lock, so two raises
//! in the same instant can both land. The next is refused; the limit asks
//! people to choose, and being one over breaks nothing.

use std::collections::BTreeMap;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::actor::ActorId;
use boss_core::job::Job;
use boss_core::port::EventBus;
use boss_policy_client::User;

use super::{JobsApiState, job_read_scope};
use crate::policy_glue::scope_matches;
use crate::port::{JobFilter, JobsRepository};
use crate::priority::{Limited, OverBound};

/// The refusal's code, for a caller that must tell it from another 409.
pub(super) const CODE: &str = "priority-band-full";

/// The most items a refusal names. The band is meant to hold ten; one
/// flooded by alarms is still answered with a readable list.
const NAMED: usize = 50;

fn open_in(limited: &Limited, partition: boss_core::partition::Partition) -> JobFilter {
    JobFilter {
        kind: Some("backlog-item".into()),
        status: Some(boss_core::job::JobStatus::Open),
        priority_range: Some(limited.range),
        partition: Some(partition),
        ..Default::default()
    }
}

/// May `entering` more items join `limited`? `None` when there is room,
/// the excess when a machine is let in over it, and the 409 otherwise.
#[allow(
    clippy::result_large_err,
    reason = "idiomatic axum Response error; crate-wide Box<Response> cleanup tracked separately"
)]
pub(super) async fn admit<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &User,
    partition: boss_core::partition::Partition,
    limited: &Limited,
    entering: u64,
) -> Result<Option<OverBound>, Response> {
    let filter = open_in(limited, partition);
    let unread = |e: String| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("priority limit: {e}"),
        )
            .into_response()
    };
    let (_, open) = state
        .jobs
        .list_jobs(&filter, 0, 0)
        .await
        .map_err(|e| unread(e.to_string()))?;
    let count = u64::try_from(open).unwrap_or(0) + entering;
    if count <= u64::from(limited.max_open) {
        return Ok(None);
    }
    // A refused alarm is a silent alarm (D3). An unnamed caller is not a
    // machine: only an actor the log would record as one is let in.
    if matches!(user.ambient_actor(), Some(ActorId::Automation(_))) {
        return Ok(Some(OverBound {
            count,
            max_open: limited.max_open,
        }));
    }
    Err(refusal(state, user, limited, &filter, open).await)
}

/// The 409: the limit, the items whose lowering makes room, the one whose
/// priority was set longest ago first, and the verb that lowers one. An
/// item the caller may not read is counted and not named.
async fn refusal<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &User,
    limited: &Limited,
    filter: &JobFilter,
    open: i64,
) -> Response {
    let (label, name, max_open) = (&limited.band.label, &limited.band.name, limited.max_open);
    let mut rows: Vec<Job> = match job_read_scope(state, user).await {
        Ok(scope) => match state
            .jobs
            .list_jobs_keeping(
                filter,
                Some(&[crate::priority::PRIORITY_CHANGES_KEY]),
                1000,
                0,
            )
            .await
        {
            Ok((rows, _)) => rows
                .into_iter()
                .filter(|job| scope_matches(user, &scope, job))
                .collect(),
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("priority limit: {e}"),
                )
                    .into_response();
            }
        },
        Err(_) => Vec::new(),
    };
    let set_at = |job: &Job| crate::priority::last_set(&job.metadata, job.opened_at);
    rows.sort_by_key(|job| (set_at(job), job.id.to_string()));
    rows.truncate(NAMED);
    let ids: Vec<_> = rows.iter().map(|job| job.id).collect();
    // What moved last is a help in choosing, never a reason to fail.
    let moved: BTreeMap<String, _> = match state.jobs.list_steps_for_jobs(&ids).await {
        Ok(steps) => steps.into_iter().fold(BTreeMap::new(), |mut by, step| {
            let at = by.entry(step.job_id.to_string()).or_insert(None);
            *at = (*at).max(step.completed_at);
            by
        }),
        Err(_) => BTreeMap::new(),
    };
    let now = boss_clock_client::now_from(&state.clock).await;
    let candidates: Vec<_> = rows
        .iter()
        .map(|job| {
            let set = set_at(job);
            serde_json::json!({
                "id": job.id.to_string(),
                "title": job.title,
                "priority": job.priority,
                "set_at": set,
                "hours_since_set": set.map(|at| (now - at).num_hours()),
                "last_step_done_at": moved.get(&job.id.to_string()),
            })
        })
        .collect();
    let below = boss_core::priority::bands()
        .ok()
        .and_then(|bands| bands.below(limited.band))
        .map_or("a lower band", |b| b.name.as_str());
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": format!(
                "{label} holds at most {max_open} open backlog items and {open} are open: nothing was written"
            ),
            "code": CODE,
            "band": name,
            "max_open": max_open,
            "open": open,
            "hint": format!(
                "{} To make room, lower one of these: boss job priority <id> {below} --why '<reason>'. \
                 Or set this one {below}, which drains ahead of ordinary work.",
                limited.band.meaning
            ),
            "candidates": candidates,
        })),
    )
        .into_response()
}

/// The 500 for a band registry that could not be read.
pub(super) fn unreadable(why: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("priority limit: {why}"),
    )
        .into_response()
}
