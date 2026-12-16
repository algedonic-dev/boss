//! The launch route: `POST /api/jobs/root-launches`, where a factory seat's
//! launcher files the launch it saw the API server answer (design b1a57de0
//! decision 1, Q1 answered by David 2026-12-13 14:54Z: option A; backlog
//! 7bfa8db1, step 1 of its next_action), and `GET` on the same path, where
//! the observer asks for one of them (THE READ, below).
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
//! THE READ (2026-12-15). `GET /api/jobs/root-launches?invocation=<uuid>`
//! answers the launch recorded for that one invocation. The observer's loop
//! looks the launch up before it reads a pod, and it is to run in a pod of
//! its own with no database access. Only an [`AuthenticatedObserver`] is
//! answered, and only about its own adapter; the estate token is told
//! nothing. A caller that also presents a launcher's credential is refused,
//! as a filing is. The invocation rides in the query, so the machine gate
//! opens one exact path and never a prefix. An answer that asked the store
//! names the invocation and what came of it: `recorded` with the record whole,
//! `not-recorded`, `malformed` (asking again will not change it) or
//! `unavailable`. So an outage never reads as a launch that was not made,
//! nor does a 404 from something in front of this route. It writes nothing.
//! The observer's cycle still judges the record it is given.
//!
//! THE LIST (design 3c174524 D1, 2026-12-15). `?list=unfinished` answers the
//! same caller, on the same terms, which of its adapter's launches still
//! need watching (`PgLaunchRecords::unfinished` says what that means):
//! `listed` with at most `MOST_UNFINISHED_LISTED` invocations, oldest first,
//! and whether it was `cut`. A cut list goes on with `&after=<the last
//! invocation listed>`, which the answer repeats, so one page is never taken
//! for another. It gives invocations and no more; each is then asked about
//! as above. An `after` with no launch of this adapter is refused, the same
//! whether it is unknown or another adapter's, and a store that cannot be
//! read is `unavailable`. Neither is ever an empty list.
//!
//! NOTHING CAN REACH EITHER YET (as of 2026-12-15). The jobs API mounts the
//! route and both doors, but no launcher or observer Secret exists, so no
//! request carries a credential a door resolves, and every filing and every
//! read is refused before the store is touched. The broker's handler for
//! the launcher credential, the Secret's mount, the launcher pod and its
//! Role are later cars of b1a57de0; each first mint is an act on David's
//! passkey. The observer's side of both reads is `super::http`, which only
//! its program builds, and nothing starts that yet. It starts, stops, adopts and deletes no pod.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use boss_core::publisher::EventStamp;
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::postgres::{LAUNCH_RECORDED_KIND, PgLaunchRecords, UnfinishedLaunches};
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
        .route(
            "/api/jobs/root-launches",
            post(file_launch).get(read_launch),
        )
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
        // `Unread` is a lookup's over HTTP; the store never answers it.
        Err(LaunchRefusal::Unavailable | LaunchRefusal::Unread(_)) => refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the launch record store could not be written; nothing was recorded",
        ),
        // Not 503: the launcher would file again, and be answered the same.
        Err(LaunchRefusal::Malformed) => refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "what is already stored for this invocation or this pod cannot be read as a launch \
             record; nothing was recorded, and filing again will not change that",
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

/// What a read asks: one invocation, or the list and where to go on from.
/// [`read_launch`] refuses every other combination.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LaunchAsked {
    invocation: Option<Uuid>,
    list: Option<ListAsked>,
    after: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ListAsked {
    Unfinished,
}

/// See the module's THE LIST.
async fn list_unfinished(pool: PgPool, adapter: &str, after: Option<Uuid>) -> Response {
    match PgLaunchRecords::new(pool).unfinished(adapter, after).await {
        Ok(UnfinishedLaunches::Listed { invocations, cut }) => Json(json!({
            "outcome": "listed",
            "adapter": adapter,
            "after": after,
            "unfinished": invocations,
            "cut": cut,
        }))
        .into_response(),
        Ok(UnfinishedLaunches::NoSuchLaunch) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "after names no launch of this adapter, so there is no place to go on from; \
             nothing was listed",
        ),
        // `Unavailable`: the list decodes no record, so it answers no other.
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "outcome": "unavailable",
                "why": "the launch record store could not be read; which launches are \
                        unfinished is unknown",
            })),
        )
            .into_response(),
    }
}

/// See the module's THE READ.
async fn read_launch(
    State(state): State<Arc<LaunchRecordsApiState>>,
    observer: Option<Extension<AuthenticatedObserver>>,
    launcher: Option<Extension<AuthenticatedLauncher>>,
    asked: Result<Query<LaunchAsked>, QueryRejection>,
) -> Response {
    let Some(Extension(observer)) = observer else {
        return refused(
            StatusCode::FORBIDDEN,
            "a launch is read only by a lifecycle observer presenting its adapter's \
             credential; no other identity stands in for it",
        );
    };
    if launcher.is_some() {
        return refused(
            StatusCode::FORBIDDEN,
            "this caller also presents a launcher's credential; the program that starts a seat \
             is never the one that reports its end. No launch was read",
        );
    }
    // The rejection's text quotes the query; nothing of it is echoed.
    let invocation = match asked {
        Ok(Query(LaunchAsked {
            invocation: Some(invocation),
            list: None,
            after: None,
        })) => invocation,
        Ok(Query(LaunchAsked {
            invocation: None,
            list: Some(ListAsked::Unfinished),
            after,
        })) => return list_unfinished(state.pool.clone(), &observer.adapter, after).await,
        _ => {
            return refused(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the query is exactly one invocation=<uuid>, or list=unfinished with at most \
                 one after=<uuid>, and nothing else",
            );
        }
    };
    let unread = |status: StatusCode, outcome: &str, why: &str| {
        (
            status,
            Json(json!({ "outcome": outcome, "invocation": invocation, "why": why })),
        )
            .into_response()
    };
    match PgLaunchRecords::new(state.pool.clone())
        .launch(invocation)
        .await
    {
        Ok(Some(record)) if record.binding.adapter != observer.adapter => refused(
            StatusCode::FORBIDDEN,
            &format!(
                "this credential authenticates {} and reads launches of adapter {} only",
                observer.actor, observer.adapter
            ),
        ),
        Ok(Some(record)) => Json(json!({
            "outcome": "recorded",
            "invocation": invocation,
            "launch": record,
        }))
        .into_response(),
        Ok(None) => unread(
            StatusCode::NOT_FOUND,
            "not-recorded",
            "no launch is recorded for this invocation",
        ),
        Err(LaunchRefusal::Malformed) => unread(
            StatusCode::INTERNAL_SERVER_ERROR,
            "malformed",
            "what is stored for this invocation cannot be read as a launch record; asking again \
             will not change it",
        ),
        // `Unavailable`; every other refusal judges a filing, and a read
        // answers none of them. Whatever it was, no launch was read.
        Err(_) => unread(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the launch record store could not be read; whether a launch is recorded is unknown",
        ),
    }
}

#[cfg(test)]
pub(super) mod tests;
