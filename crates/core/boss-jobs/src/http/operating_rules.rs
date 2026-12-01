use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, User, controls};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{JobsApiState, kinds::policy_check};
use crate::operating_rules::{Mutation, WriteError, validate};
use crate::port::JobsRepository;

pub(super) use crate::operating_rules::MAX_BODY_BYTES;

/// Author-time shape and content check. Publishing must also judge the
/// caller, approved bytes for held kinds, and the live version.
pub(super) async fn validate_operating_rule<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(row): Json<Value>,
) -> Response {
    if let Err(response) = policy_check(&state, &user, controls::CREATE_WORKFLOW).await {
        return response;
    }
    let problems = validate(row).err().into_iter().collect::<Vec<_>>();
    Json(json!({"ok": problems.is_empty(), "problems": problems})).into_response()
}

pub(super) async fn publish_operating_rule<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    Json(row): Json<Value>,
) -> Response {
    write_rule(&state, &user, &name, Mutation::Publish(row)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevertRequest {
    to: i32,
    over: i32,
    why: String,
}

pub(super) async fn revert_operating_rule<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(name): Path<String>,
    Json(RevertRequest { to, over, why }): Json<RevertRequest>,
) -> Response {
    write_rule(&state, &user, &name, Mutation::Revert { to, over, why }).await
}

async fn write_rule<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &User,
    name: &str,
    mutation: Mutation,
) -> Response {
    if let Err(response) = policy_check(state, user, controls::PUBLISH_WORKFLOW).await {
        return response;
    }
    let Some(actor) = user.ambient_actor() else {
        return (
            StatusCode::FORBIDDEN,
            "operating-rule publication needs a named actor",
        )
            .into_response();
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    match state
        .jobs
        .write_operating_rule(name, mutation, &stamp)
        .await
    {
        Ok(row) => Json(row).into_response(),
        Err(WriteError::Conflict { newest, reason }) => (
            StatusCode::CONFLICT,
            Json(json!({"newest_version": newest, "reason": reason})),
        )
            .into_response(),
        Err(error) => {
            let status = match error {
                WriteError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
                WriteError::Held(_) => StatusCode::FORBIDDEN,
                WriteError::NotFound { .. } => StatusCode::NOT_FOUND,
                WriteError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                WriteError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
                WriteError::Conflict { .. } => StatusCode::CONFLICT,
            };
            (status, Json(json!({"reason": error.to_string()}))).into_response()
        }
    }
}

#[cfg(test)]
mod tests;
