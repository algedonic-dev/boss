//! `GET /api/agent-runs/{id}/closure` — the adapter over
//! [`crate::agent_runs::closure`].

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use boss_core::job::JobId;
use boss_core::port::EventBus;
use boss_policy_client::CurrentUser;
use uuid::Uuid;

use super::{JobsApiState, job_read_scope, readable_job};
use crate::agent_runs::closure;
use crate::port::JobsRepository;

/// Under the run's own read scope, as its detail and its events are: the
/// answer is about this one packet and names no other. 200 carries an
/// ineligible answer too, so a reader finds the refusal in the body it
/// parses and never has to take an error page for one.
pub(super) async fn get<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<Uuid>,
) -> Response {
    let scope = match job_read_scope(&state, &user).await {
        Ok(scope) => scope,
        Err(refusal) => return refusal,
    };
    match readable_job(&state, &user, &scope, &JobId::from_uuid(id)).await {
        Ok(run) if run.kind == crate::agent_budget::RUN_KIND => {
            Json(closure::read(state.jobs.as_ref(), &run.id).await).into_response()
        }
        Ok(_) => super::packet_not_found(),
        Err(refusal) => refusal,
    }
}
