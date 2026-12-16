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
//! A caller that presents a launcher's credential BESIDE the observer's is
//! refused, as the launch route refuses it from its side. That is defence in
//! depth, not the separation: a program holding both credentials could
//! present the observer's alone and be believed. What keeps starting a seat
//! and reporting its end apart (design b1a57de0) is that no client pod holds
//! both Secrets, which the cars that build the observer's and the launcher's
//! pods must keep.
//!
//! WHAT A REQUEST CHOOSES: the attestation, and only its own observation.
//! Its `observer` must be the authenticated actor and its binding's adapter
//! the credential's adapter; everything else — grant, isolation, pinned
//! incarnation, freshness against the one declared age
//! (`super::LIFECYCLE_MAX_AGE_SECONDS`), replay and order — is judged
//! by the store inside the transaction that would retain it. Unknown never
//! supplies Running or Stopped, and nothing here releases, transfers or
//! expires ownership.
//!
//! A STOP IS FINAL (design 3c174524 D4, 2026-12-15). A Running for a root
//! whose stop is kept is refused, and that one refusal carries
//! `"refusal": "already-stopped"` and the evidence id it answers, so an
//! observer can tell "this root has stopped" from every other refusal
//! without reading prose. The filing door (`super::factory_pod::filing`)
//! does, since 2026-12-16. Its `outcome` stays `refused`: a door that does
//! not know the name still reads a refusal, where an outcome it did not know
//! would be unknown and have it file the same Running again.
//!
//! MOUNTED, AND NOTHING FILES HERE YET (as of 2026-12-15). boss-jobs-api
//! merges [`router`] inside the observer credential door. The machine gate
//! admits that credential, presented alone, on this path; it admits the
//! estate token here too, and the handler refuses a caller presenting only
//! that. No credential has been minted, so the observer pod (2026-12-16)
//! builds nothing and every
//! request is refused before the store is touched. Once a credential is minted, a filing no
//! grant covers reaches the store, which reads the grants in its transaction
//! and refuses it, retaining nothing. The first mint and the first grant are
//! each an act on David's passkey. No admission or ownership decision reads
//! what is retained here: the admission door is a later car of 7bfa8db1.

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

use super::postgres::{ATTESTED_KIND, PgAttestationStore};
use super::{Attestation, lifecycle_max_age};
use crate::launcher_credential::AuthenticatedLauncher;
use crate::observer_credential::AuthenticatedObserver;
use crate::root_invocation::OwnershipError;

/// Under `/api/jobs/` so every door that routes the jobs API by path
/// already reaches it. The route below spells it as a literal for the
/// request-latency inventory pin; the tests post to this constant. Defined
/// once, beside the observer's HTTP filing door that posts to it
/// (2026-12-14), so the two cannot disagree; the name of the one refusal it
/// tells apart is defined there too (2026-12-16).
pub use super::factory_pod::filing::{ALREADY_STOPPED, ATTESTATIONS_PATH};

pub struct AttestationIntakeState {
    pub pool: PgPool,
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
    launcher: Option<Extension<AuthenticatedLauncher>>,
    body: Result<Json<Attestation>, JsonRejection>,
) -> Response {
    let Some(Extension(observer)) = observer else {
        return refused(
            StatusCode::FORBIDDEN,
            "an attestation is filed only by a lifecycle observer presenting its adapter's \
             credential; no other identity stands in for it",
        );
    };
    // The launch route refuses the same caller from its side. Either check
    // sees only a caller presenting both credentials; see the module doc for
    // what keeps the two apart.
    if launcher.is_some() {
        return refused(
            StatusCode::FORBIDDEN,
            "this caller also presents a launcher's credential; the program that starts a seat \
             is never the one that reports its end. Nothing was retained",
        );
    }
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
    match store.retain(&attested, lifecycle_max_age(), &stamp).await {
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
        Err(OwnershipError::StopAttested) => (
            StatusCode::CONFLICT,
            Json(json!({
                "outcome": "refused",
                "refusal": ALREADY_STOPPED,
                "why": "this root's stop is already attested, and an executor that never \
                        restarts cannot run after it; nothing was retained",
                "evidence": evidence,
            })),
        )
            .into_response(),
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
