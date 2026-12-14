//! The launch route: `POST /api/jobs/root-launches`, where a factory seat's
//! launcher files the launch it saw the API server answer (design b1a57de0
//! decision 1, Q1 answered by David 2026-12-13 14:54Z: option A; backlog
//! 7bfa8db1, step 1 of its next_action).
//!
//! WHY. The rule (`judge_launch`) and the store that keeps a record with
//! its fact (`PgLaunchRecords`, car 8643d6b1) had landed, and nothing could
//! reach them: the store files as its stamp's actor, and only the launcher
//! may be that actor. This route is the join: it files as the launcher the
//! launcher credential door authenticated (`crate::launcher_credential`),
//! never as an id a request names.
//!
//! WHO MAY. Only a caller that door authenticated: an
//! [`AuthenticatedLauncher`] in the request's extensions, which only that
//! door inserts, after taking the header off. No `x-boss-user`, role,
//! scope, machine token, observer credential or body field stands in for
//! it: every agent door holds the machine token, the seat's own among
//! them. A caller that ALSO presents an observer credential is refused:
//! b1a57de0 kept the two powers apart (option B was declined because one
//! program would both start a seat and report its end), so one caller
//! holding both is a fault to name, not a launcher to believe.
//!
//! WHAT A REQUEST CHOOSES: the record, and nothing else. Its `launcher`
//! must be the authenticated actor and its binding's adapter the
//! credential's adapter; the rest (binding, pod name, non-nil UID, one
//! record per invocation and per pod, never changed) is `judge_launch`'s,
//! inside the transaction that would keep it.
//!
//! NOTHING CAN REACH IT YET (as of 2026-12-13). The jobs API mounts the
//! route and the door, but no launcher Secret exists, so no request carries
//! a credential the door resolves and every filing is refused before the
//! store is touched. The broker's handler for the launcher credential, the
//! Secret's mount, the launcher pod and its Role are later cars of
//! b1a57de0; the first mint is an act on David's passkey. It starts,
//! stops, adopts and deletes no pod.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use boss_core::publisher::EventStamp;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::postgres::{LAUNCH_RECORDED_KIND, PgLaunchRecords};
use super::{LaunchFiling, LaunchRecord, LaunchRefusal};
use crate::launcher_credential::AuthenticatedLauncher;
use crate::observer_credential::AuthenticatedObserver;

/// Under `/api/jobs/` so every door that routes the jobs API by path
/// already reaches it; defined beside the launch record so the launcher's
/// machine-gate door, built without PostgreSQL, opens the same path. The
/// route below spells it as a literal for the request-latency inventory
/// pin; the tests post to this constant, so the two cannot drift apart.
pub use super::LAUNCHES_PATH;

pub struct LaunchRecordsApiState {
    pub pool: PgPool,
}

pub fn router(state: LaunchRecordsApiState) -> Router {
    Router::new()
        .route("/api/jobs/root-launches", post(file_launch))
        .with_state(Arc::new(state))
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "outcome": "refused", "why": why }))).into_response()
}

/// Every refusal writes nothing; the one answer that cannot promise that,
/// a lost COMMIT acknowledgment, says so.
async fn file_launch(
    State(state): State<Arc<LaunchRecordsApiState>>,
    launcher: Option<Extension<AuthenticatedLauncher>>,
    observer: Option<Extension<AuthenticatedObserver>>,
    body: Result<Json<LaunchRecord>, JsonRejection>,
) -> Response {
    let Some(Extension(launcher)) = launcher else {
        return refused(
            StatusCode::FORBIDDEN,
            "a launch is filed only by a launcher presenting its adapter's credential; no \
             other identity stands in for it",
        );
    };
    if observer.is_some() {
        return refused(
            StatusCode::FORBIDDEN,
            "this caller also presents a lifecycle observer's credential; the program that \
             starts a seat is never the one that reports its end. Nothing was recorded",
        );
    }
    // The rejection's text quotes the body; nothing of it is echoed.
    let Ok(Json(record)) = body else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the body is one launch record {launcher, binding, pod_name, pod_uid} and nothing \
             else",
        );
    };
    // A credential speaks for its own adapter's launcher, and for that
    // adapter alone, before the rule is asked anything.
    if record.launcher != launcher.actor || record.binding.adapter != launcher.adapter {
        return refused(
            StatusCode::FORBIDDEN,
            &format!(
                "this credential authenticates {} and files launches of adapter {} only; \
                 nothing was recorded",
                launcher.actor, launcher.adapter
            ),
        );
    }
    let invocation = record.binding.invocation;
    let stamp = EventStamp::new("jobs", launcher.actor.clone());
    let answer = |status: StatusCode, outcome: &str| {
        (
            status,
            Json(json!({
                "outcome": outcome,
                "launcher": launcher.actor.to_string(),
                "adapter": launcher.adapter,
                "invocation": invocation,
                "pod_uid": record.pod_uid,
                "kind": LAUNCH_RECORDED_KIND,
            })),
        )
            .into_response()
    };
    match PgLaunchRecords::new(state.pool.clone())
        .record(&record, &stamp)
        .await
    {
        Ok(LaunchFiling::New) => answer(StatusCode::CREATED, "recorded"),
        Ok(LaunchFiling::AlreadyRecorded) => answer(StatusCode::OK, "already-recorded"),
        Err(LaunchRefusal::CommitUnknown(_)) => unknown(invocation),
        Err(LaunchRefusal::NotTheLauncher) => refused(
            StatusCode::FORBIDDEN,
            "a launch is filed by its adapter's launcher, naming itself; nothing was recorded",
        ),
        Err(LaunchRefusal::Conflicts) => refused(
            StatusCode::CONFLICT,
            "another launch is recorded for this invocation or this pod, and a launch record \
             never changes; nothing was recorded",
        ),
        Err(LaunchRefusal::Unavailable) => refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the launch record store could not be written; nothing was recorded",
        ),
        Err(
            refusal @ (LaunchRefusal::InvalidBinding
            | LaunchRefusal::UnsupportedAdapter
            | LaunchRefusal::WrongPodName
            | LaunchRefusal::NilPodUid),
        ) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("{refusal}; nothing was recorded"),
        ),
    }
}

/// The commit was not acknowledged: whether the record was kept is
/// unknown, and the launcher files the same record again: already-recorded
/// means it landed.
fn unknown(invocation: Uuid) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "outcome": "unknown",
            "why": "whether the launch was recorded is unknown; file the same record again: \
                    already-recorded means it landed",
            "invocation": invocation,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests;
