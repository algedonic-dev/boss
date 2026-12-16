//! `/api/jobs/{id}/externalise` — the evidence repair door (backlog
//! 4f8783fb, design 6ab85352 point 5): a packet past its budget gives
//! back its large values' bytes, each kept whole in the file store and
//! named on the row by a reference to exactly its bytes.
//!
//! `GET` surveys the packet ([`crate::externalise::Survey`]): what it
//! weighs, the values the door would move, largest first, and the large
//! ones it would not, with why. `POST {"references": {key: {"$evidence":
//! …}}}` swaps them, and answers what moved and what the packet weighs
//! now. Nothing moved means every reference was already there.
//!
//! WHO STORES, WHO JUDGES. The caller stores each original and reads it
//! back (`boss job externalise`); this service has no file store (point
//! 3) and judges each reference's hash against the value on the row it
//! has locked. So no value leaves the row for a reference that names
//! other bytes, but a hand-made POST can name a file never stored. The
//! door cannot see that; the readers can (backlog 065b9d3c): the writer
//! reads every reference back before it reports, and the replay reads
//! each moved file from the store it is given
//! ([`crate::externalise::read_back`]), refuting a file the store does
//! not hold or holds other bytes under, and counting one it could not
//! read as unknown, never verified.
//!
//! Refusals, with nothing written: 401 an unnamed caller, 403 without
//! Update on this job, 404 no such packet, 409 the row moved since the
//! references were prepared or its workflow cannot be read, 413 the
//! shrunken row is still over the event bound, 422 everything the door
//! never moves. The packet BUDGET never refuses it: a move shrinks the
//! row or is refused, which is what makes an over-budget packet
//! repairable by construction.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, extract::rejection::JsonRejection};
use boss_core::job::Job;
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, Decision, controls};

use super::jobs::{
    persist_error_response, readable_path_job, resolve_path_job_id, with_size_warning,
};
use super::{JobsApiState, job_read_scope};
use crate::events;
use crate::externalise::{DoorRefusal, PinnedProtocol, survey};
use crate::policy_glue::scope_matches;
use crate::port::{JobsError, JobsRepository};

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    references: BTreeMap<String, serde_json::Value>,
}

fn refused(job: &Job, refusal: &DoorRefusal) -> Response {
    let status = if refusal.over_budget() {
        StatusCode::PAYLOAD_TOO_LARGE
    } else if refusal.row_moved() || matches!(refusal, DoorRefusal::NoProtocol) {
        StatusCode::CONFLICT
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    (
        status,
        Json(serde_json::json!({
            "error": refusal.to_string(),
            "job_id": job.id.to_string(),
            "hint": "nothing was written; GET the same path for what this packet can move",
        })),
    )
        .into_response()
}

/// `GET /api/jobs/{id}/externalise` — a packet read, scoped as one.
pub(super) async fn survey_externalisation<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    let job = match readable_path_job(&state, &user, &scope, &id).await {
        Ok(job) => job,
        Err(refusal) => return refusal,
    };
    let protocol = match state.kind_registry.as_ref() {
        Some(registry) => match registry.get_version(&job.kind, job.workflow_version).await {
            Ok(spec) => PinnedProtocol::of(&spec),
            Err(_) => None,
        },
        None => None,
    };
    let stamp = state
        .publisher
        .stamp_with_actor(
            user.ambient_actor()
                .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into())),
        )
        .await;
    match survey(protocol.as_ref(), &job, &stamp) {
        Ok(survey) => Json(survey).into_response(),
        Err(refusal) => refused(&job, &refusal),
    }
}

/// `POST /api/jobs/{id}/externalise`.
pub(super) async fn externalise_job<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    ask: Result<Json<Ask>, JsonRejection>,
) -> Response {
    if user.id.trim().is_empty() || user.id == boss_policy_client::User::ANONYMOUS_ID {
        return (
            StatusCode::UNAUTHORIZED,
            "an unnamed externalisation is refused: the record names who moved the evidence",
        )
            .into_response();
    }
    let scope = match state.policy.ask(&user, controls::UPDATE_JOB).await {
        Ok(Decision::Allow { scope }) => scope,
        Ok(Decision::Deny { reason }) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Err(e) => return e.into_response(),
    };
    let Json(ask) = match ask {
        Ok(ask) => ask,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "an externalise body is {{references: {{key: {{\"$evidence\": …}}}}}}: {e}"
                ),
            )
                .into_response();
        }
    };
    let job_id = match resolve_path_job_id(&state, &id).await {
        Ok(job_id) => job_id,
        Err(refusal) => return refusal,
    };
    let existing = match state.jobs.get_job(&job_id).await {
        Ok(Some(existing)) => existing,
        Ok(None) => return (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    if !scope_matches(&user, &scope, &existing) {
        return (StatusCode::FORBIDDEN, "job is outside your scope").into_response();
    }
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = state
        .publisher
        .stamp_with_actor(actor)
        .await
        .with_partition(existing.partition);
    // No readiness pass after it, and no `jobs.job.updated`: a key any
    // step's predicate reads is held, so no fact this packet's protocol
    // can see has moved.
    match state
        .jobs
        .externalise_job_evidence_at(&job_id, &ask.references, &stamp)
        .await
    {
        Ok(left) => {
            // Measured the way the survey measures (backlog b20ef71a),
            // so a survey after this answer agrees with it.
            let event = crate::externalise::at_widest(&stamp).event(
                events::JOB_UPDATED,
                serde_json::to_value(&left.job).unwrap_or_default(),
            );
            let answer = Json(serde_json::json!({
                "job_id": job_id.to_string(),
                "moved": left.moved,
                "event_bytes": boss_events::outbox::encoded_len(&event).ok(),
                "warn_at": crate::packet_budget::WARN_AT,
                "bound": crate::packet_budget::BOUND,
            }))
            .into_response();
            with_size_warning(answer, &event)
        }
        Err(JobsError::NotFound(_)) => (StatusCode::NOT_FOUND, "job not found").into_response(),
        Err(JobsError::Externalisation(refusal)) => refused(&existing, &refusal),
        Err(e) => persist_error_response(e),
    }
}
