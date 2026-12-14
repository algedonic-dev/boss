//! The attestation intake: `POST /api/jobs/root-attestations`, where a
//! lifecycle observer files what it read from a harness (design 89530c55
//! step 1b; design 38d4db5b Q1, answered as proposed by David 2026-12-08
//! 14:47Z; backlog 7bfa8db1).
//!
//! WHY. Every piece under it had landed and nothing joined them: the
//! judgement (`accept_attestation`, car fdbbd825), the store that judges and
//! retains inside one transaction (`PgAttestationStore`, 65af05ee), the grant
//! registry it reads under lock (a92df82b) and the credential door that
//! knows an observer by what it PRESENTS (`crate::observer_credential`,
//! fb0e8542). Design 89530c55 decided the jobs API authenticates the
//! observer PER ADAPTER and that an observation binds canonical actor,
//! work-session, invocation, harness incarnation, state and observation
//! time. This route is that join, and it adds the one check none of them
//! makes: a credential speaks only for its own adapter.
//!
//! WHO MAY. Only a caller the observer credential door authenticated — an
//! [`AuthenticatedObserver`] in the request's extensions, which only that
//! door inserts, after taking the header off. No `x-boss-user`, role, scope,
//! machine token or body field stands in for it: every agent door holds the
//! machine token, the executor's own among them, and an executor must never
//! file its own lifecycle (89530c55). The store files as that observer's
//! actor (`automation:observer:<adapter>`), exactly as the door spelt it, so
//! an alias never reaches the registry: there is no alias of a credential
//! actor to resolve (the alias question a4325899 part 2 left to this route).
//!
//! WHAT A REQUEST CHOOSES: the attestation, and only its own observation.
//! Its `observer` must be the authenticated actor and its binding's adapter
//! the credential's adapter; everything else — grant, isolation, pinned
//! incarnation, freshness against `max_age`, replay and order — is judged
//! by the store inside the transaction that would retain it. Unknown never
//! supplies Running or Stopped, and nothing here releases, transfers or
//! expires ownership.
//!
//! NOT MOUNTED (as of 2026-12-10). Nothing merges [`router`] into
//! boss-jobs-api, no observer Secret exists, no broker handler mints one and
//! no grant is recorded, so a request could not reach it, and if it did,
//! every attestation would be refused for want of a grant. Mounting it beside
//! the credential door, the `credential.rotate.lifecycle-observer` handler
//! and the adapters themselves are later cars of 7bfa8db1. The car that
//! mounts it also declares `max_age`, how long after reading a harness an
//! observer may still file what it read; the observer's read-and-file cycle
//! decides that, and none exists yet. The retention bound on attestation
//! rows (a4325899 part 1) is the store's, one row per root, and does not
//! depend on it.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use boss_core::publisher::EventStamp;
use chrono::Duration;
use serde_json::json;
use sqlx::PgPool;

use super::Attestation;
use super::postgres::{ATTESTED_KIND, PgAttestationStore};
use crate::observer_credential::AuthenticatedObserver;
use crate::root_invocation::OwnershipError;

/// Under `/api/jobs/` so every door that routes the jobs API by path
/// already reaches it. The route below spells it as a literal for the
/// request-latency inventory pin; the tests post to this constant. Defined
/// once, beside the observer's HTTP filing door that posts to it
/// (2026-12-14), so the two cannot disagree.
pub use super::factory_pod::filing::ATTESTATIONS_PATH;

pub struct AttestationIntakeState {
    pub pool: PgPool,
    /// How old an observation may be when it is filed. The mounting caller
    /// resolves it from its published contract; a request never chooses it.
    pub max_age: Duration,
}

pub fn router(state: AttestationIntakeState) -> Router {
    Router::new()
        .route("/api/jobs/root-attestations", post(attest))
        .with_state(Arc::new(state))
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, Json(json!({ "outcome": "refused", "why": why }))).into_response()
}

/// Every refusal writes nothing; the store's own errors say what they
/// guarantee (`PgAttestationStore::retain`), and the one answer that cannot
/// promise that — a lost COMMIT acknowledgment — says so.
async fn attest(
    State(state): State<Arc<AttestationIntakeState>>,
    observer: Option<Extension<AuthenticatedObserver>>,
    body: Result<Json<Attestation>, JsonRejection>,
) -> Response {
    let Some(Extension(observer)) = observer else {
        return refused(
            StatusCode::FORBIDDEN,
            "an attestation is filed only by a lifecycle observer presenting its adapter's \
             credential; no other identity stands in for it",
        );
    };
    // The rejection's text quotes the body; nothing of it is echoed.
    let Ok(Json(attested)) = body else {
        return refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the body is one attestation {observer, harness_incarnation, observation} and \
             nothing else",
        );
    };
    // A credential speaks for its own adapter's observer, and for that
    // adapter alone (89530c55: authenticated per adapter), whatever a grant
    // row may reach.
    if attested.observer != observer.actor
        || attested.observation.binding.adapter != observer.adapter
    {
        return refused(
            StatusCode::FORBIDDEN,
            &format!(
                "this credential authenticates {} and attests only adapter {}; nothing was \
                 retained",
                observer.actor, observer.adapter
            ),
        );
    }
    let store = PgAttestationStore::for_authenticated_observer(state.pool.clone(), &observer);
    let stamp = EventStamp::new("jobs", observer.actor.clone());
    let evidence = attested.observation.evidence;
    let answer = |status: StatusCode, outcome: &str| {
        (
            status,
            Json(json!({
                "outcome": outcome,
                "observer": observer.actor.to_string(),
                "adapter": observer.adapter,
                "evidence": evidence,
                "kind": ATTESTED_KIND,
            })),
        )
            .into_response()
    };
    match store.retain(&attested, state.max_age, &stamp).await {
        Ok(()) => answer(StatusCode::CREATED, "attested"),
        // The evidence id is retained already. Only the very attestation
        // retained is a reconcile (a filer whose commit went unanswered);
        // anything else under that id is refused, and an unread one is
        // unknown rather than assumed either way.
        Err(OwnershipError::ObservationReplayed) => match store.retained(evidence).await {
            Ok(Some(retained)) if retained == attested => {
                answer(StatusCode::OK, "already-attested")
            }
            Ok(Some(_)) => refused(
                StatusCode::CONFLICT,
                "another attestation is retained under this evidence id; a replay is not a new \
                 observation. Nothing was retained",
            ),
            Ok(None) | Err(_) => unknown(evidence),
        },
        Err(OwnershipError::CommitUnknown(_)) => unknown(evidence),
        Err(OwnershipError::ObserverUnauthorized) => refused(
            StatusCode::FORBIDDEN,
            "this observer holds no grant for the adapter; nothing was retained",
        ),
        Err(OwnershipError::ObserverNotIsolated) => refused(
            StatusCode::FORBIDDEN,
            "a lifecycle observer must be isolated from every root it could attest; nothing \
             was retained",
        ),
        Err(OwnershipError::LifecycleUnproved) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unproved, nothing retained: an unknown state, an observation stale or in the \
             future, or a harness incarnation other than the binding's pinned one",
        ),
        Err(OwnershipError::ObservationRegressed) => refused(
            StatusCode::CONFLICT,
            "a newer observation of this binding is retained; nothing was retained",
        ),
        Err(OwnershipError::Invalid) => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "an invalid binding or nil identity, or a grant registry that cannot be read as \
             exactly what it spells; nothing was retained",
        ),
        Err(OwnershipError::Unavailable) => refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "the attestation store could not be written; nothing was retained",
        ),
        Err(other) => {
            tracing::error!(error = %other, "an attestation answered an error the intake does not name");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the attestation was refused",
            )
        }
    }
}

/// The commit was not acknowledged, or a retained attestation could not be
/// read back: whether it landed is unknown, and the filer files the same
/// attestation again — `already-attested` means it landed.
fn unknown(evidence: uuid::Uuid) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "outcome": "unknown",
            "why": "whether the attestation was retained is unknown; file it again: \
                    already-attested means it landed",
            "evidence": evidence,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests;
