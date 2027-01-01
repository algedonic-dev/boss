use std::{num::NonZeroU64, sync::Arc};

use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use boss_core::port::EventBus;
use boss_policy_client::{CurrentUser, User, controls};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{JobsApiState, kinds};
use crate::factory_seats::{FactorySeatDraft, SeatDraftError};
use crate::port::JobsRepository;

pub(super) async fn save_draft<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    body: String,
) -> Response {
    if let Err(response) = kinds::policy_check(&state, &user, controls::CREATE_WORKFLOW).await {
        return response;
    }
    let Some(actor) = user.ambient_actor() else {
        return actor_required();
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    draft_response(state.jobs.save_factory_seat_draft(&body, &stamp).await)
}

pub(super) async fn read_draft<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    path: Result<Path<(NonZeroU64, String)>, PathRejection>,
) -> Response {
    match kinds::may_read_drafts(&state, &user).await {
        Ok(true) => (),
        Ok(false) => return kinds::draft_refusal("factory seat revision", &user),
        Err(response) => return response,
    }
    // Keep malformed revision responses behind draft-read authorization.
    let Path((revision, digest)) = match path {
        Ok(path) => path,
        Err(rejection) => return rejection.into_response(),
    };
    if let Err(response) = check_digest(&digest) {
        return response.into_response();
    }
    draft_response(state.jobs.read_factory_seat_draft(revision, &digest).await)
}

/// Admits a reader of a published revision, or answers why not. The document
/// names live executor bindings, so workflow Read, which a guest holds, is not
/// enough: it takes what reading a seat draft takes (review d6bcbb64 F1).
async fn may_read_published<R: JobsRepository, B: EventBus>(
    state: &JobsApiState<R, B>,
    user: &User,
) -> Result<(), Response> {
    if kinds::may_read_drafts(state, user).await? {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        format!(
            "a factory seat revision names live executor bindings, read only by who may author \
             one (Create, Update or Publish on workflow) or holds Read on workflow-draft; {} \
             (role {}) holds none of those",
            user.id, user.role
        ),
    )
        .into_response())
}

/// The newest published revision, for whoever may read a seat draft.
pub(super) async fn read_newest<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(response) = may_read_published(&state, &user).await {
        return response;
    }
    draft_response(state.jobs.read_published_factory_seats(None).await)
}

/// One published revision by its number, for the same readers.
pub(super) async fn read_revision<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    path: Result<Path<NonZeroU64>, PathRejection>,
) -> Response {
    if let Err(response) = may_read_published(&state, &user).await {
        return response;
    }
    match path {
        Ok(Path(revision)) => draft_response(
            state
                .jobs
                .read_published_factory_seats(Some(revision))
                .await,
        ),
        Err(rejection) => rejection.into_response(),
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishDraft {
    /// The `ops-request` whose `approve` step the platform owner signed for
    /// this revision and digest (`crate::factory_seats::approval`).
    #[serde(default)]
    approval: Option<Uuid>,
}

/// Publish on workflow admits the caller. A first revision or a changed
/// executor binding also needs `approval`, judged from the record: the
/// caller's own name approves nothing.
pub(super) async fn publish_draft<R: JobsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<JobsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path((revision, digest)): Path<(NonZeroU64, String)>,
    body: String,
) -> Response {
    if let Err(response) = kinds::policy_check(&state, &user, controls::PUBLISH_WORKFLOW).await {
        return response;
    }
    let Some(actor) = user.ambient_actor() else {
        return actor_required();
    };
    if let Err(response) = check_digest(&digest) {
        return response.into_response();
    }
    let request = if body.trim().is_empty() {
        PublishDraft::default()
    } else {
        match serde_json::from_str(&body) {
            Ok(request) => request,
            Err(_) => {
                return (
                    StatusCode::BAD_REQUEST,
                    "expected no body or {\"approval\": \"<ops-request uuid>\"}",
                )
                    .into_response();
            }
        }
    };
    let stamp = state.publisher.stamp_with_actor(actor).await;
    draft_response(
        state
            .jobs
            .publish_factory_seat_draft(revision, &digest, request.approval, &stamp)
            .await,
    )
}

fn check_digest(digest: &str) -> Result<(), (StatusCode, &'static str)> {
    if digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(())
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            "expected a lowercase SHA-256 digest",
        ))
    }
}

fn actor_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        "a factory seat registry write needs a named actor",
    )
        .into_response()
}

fn draft_response(result: Result<FactorySeatDraft, SeatDraftError>) -> Response {
    let error = match result {
        Ok(draft) => return Json(draft).into_response(),
        Err(error) => error,
    };
    let mut body = json!({"reason": error.to_string()});
    let status = match error {
        SeatDraftError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        SeatDraftError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        SeatDraftError::AlreadyRecorded { .. }
        | SeatDraftError::Conflict { .. }
        | SeatDraftError::StoredInvalid(_) => StatusCode::CONFLICT,
        // publish-factory-seats publishes again and reads this number to
        // prove its effect.
        SeatDraftError::OutOfSequence { newest, .. } => {
            body["newest"] = json!(newest);
            StatusCode::CONFLICT
        }
        SeatDraftError::NotFound | SeatDraftError::Unpublished => StatusCode::NOT_FOUND,
        SeatDraftError::ApprovalRequired { .. }
        | SeatDraftError::NotApproved { .. }
        | SeatDraftError::Stamp => StatusCode::FORBIDDEN,
        SeatDraftError::Unavailable | SeatDraftError::Registry(_) => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        unexpected => {
            tracing::error!(error = %unexpected, "factory seat registry request failed");
            body["reason"] = json!("factory seat registry write or read failed");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answered(error: SeatDraftError) -> (StatusCode, serde_json::Value) {
        let response = draft_response(Err(error));
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    /// Publishing a revision again is how `publish-factory-seats` reads its
    /// publication back, so the refusal names the newest revision as data.
    #[tokio::test]
    async fn an_out_of_sequence_publication_names_the_newest_revision() {
        let error = SeatDraftError::OutOfSequence {
            revision: 2,
            newest: 3,
        };
        let reason = error.to_string();
        assert_eq!(
            answered(error).await,
            (StatusCode::CONFLICT, json!({"reason": reason, "newest": 3}))
        );
        let (status, body) = answered(SeatDraftError::AlreadyRecorded { revision: 2 }).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.get("newest").is_none(), "{body}");
    }
}
