use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::job::JobId;
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, Scope};
use uuid::Uuid;

use super::{JobsApiState, job_read_scope, readable_job};
use crate::agent_runs::evidence_only::{classify_delivery, is_open_builder};
use crate::port::JobsRepository;

pub(super) async fn get<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<Uuid>,
) -> Response {
    if user.is_anonymous() {
        return StatusCode::FORBIDDEN.into_response();
    }
    // A scoped read cannot certify the absence of a hidden car or
    // gate. Refuse before resolving the run or reading delivery records.
    let scope = match job_read_scope(&state, &user).await {
        Ok(Scope::All) => Scope::All,
        Ok(_) => {
            return (
                StatusCode::FORBIDDEN,
                "delivery evidence requires full packet read scope",
            )
                .into_response();
        }
        Err(response) => return response,
    };
    let run = match readable_job(&state, &user, &scope, &JobId::from_uuid(id)).await {
        Ok(run) if run.kind == crate::agent_budget::RUN_KIND => run,
        Ok(_) => return super::packet_not_found(),
        Err(response) => return response,
    };
    if !is_open_builder(&run) {
        return (
            StatusCode::CONFLICT,
            "delivery evidence requires an open builder run",
        )
            .into_response();
    }
    Json(classify_delivery(state.jobs.as_ref(), &run).await).into_response()
}
