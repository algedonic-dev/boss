//! HTTP surface for the Vendor CRM. Mounted under `/api/inventory/vendors/:id/…`
//! so the vendor-scoped paths live alongside the existing vendor routes.
//!
//! Read endpoints return lists or single objects; write endpoints are
//! idempotent on `id` so sim scenarios and replays converge.

#![cfg(feature = "postgres")]

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use boss_clock_client::ClockClient;
use boss_core::publisher::DomainPublisher;
use boss_policy_client::{CurrentUser, Pair, PolicyClient, controls};
use serde::Deserialize;
use sqlx::PgPool;

use super::postgres::PgProcurement;
use super::signer::{Claimed, Claims, signed_write};
use super::types::{
    NewVendorAccountTeamMember, NewVendorContact, NewVendorContract, NewVendorInteraction,
};
use crate::http::require_purchase_order_read;
use crate::port::InventoryError;

/// What every write here asks: each record is part of the vendor's.
const CONTROL: Pair = controls::UPDATE_PURCHASE_ORDER;

#[derive(Clone)]
pub struct ProcurementApiState {
    pub pool: PgPool,
    /// Audit-log + NATS publisher. `None` allowed for tests that
    /// only exercise the projection write.
    pub publisher: Option<DomainPublisher>,
    /// Authoritative clock — every emit stamps from here so sim
    /// mode produces sim-dated audit_log rows. The trait is
    /// dyn-safe; brewery wires `ReqwestClockClient` against
    /// clock-api.
    pub clock: Arc<dyn ClockClient>,
    /// Purchase-order policy for vendor CRM reads and writes
    /// (backlogs cda177ef and bfc23f84).
    pub policy: Arc<dyn PolicyClient>,
}

pub fn router(state: ProcurementApiState) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route(
            "/api/inventory/vendors/{id}/contacts",
            get(list_contacts).post(upsert_contact),
        )
        .route(
            "/api/inventory/vendors/{vendor_id}/contacts/{id}",
            delete(delete_contact),
        )
        .route(
            "/api/inventory/vendors/{id}/interactions",
            get(list_interactions).post(insert_interaction),
        )
        .route(
            "/api/inventory/vendors/{vendor_id}/interactions/{id}",
            delete(soft_delete_interaction),
        )
        .route(
            "/api/inventory/vendors/{id}/account-team",
            get(list_account_team).post(upsert_account_team_member),
        )
        .route(
            "/api/inventory/vendors/{vendor_id}/account-team/{role}",
            delete(remove_account_team_member),
        )
        .route(
            "/api/inventory/vendors/{id}/contracts",
            get(list_contracts).post(upsert_contract),
        )
        .with_state(shared)
}

/// The stamp for in-tx event recording (outbox phase 2), by the actor
/// that signed the write — [`signed_write`]'s answer, so the fact's
/// `_actor` and the row name one caller whether or not a publisher is
/// wired. `_simulated` resolves via the publisher's clock probe when one
/// is.
async fn event_stamp(
    state: &ProcurementApiState,
    signer: &boss_core::actor::ActorId,
) -> boss_core::publisher::EventStamp {
    match &state.publisher {
        Some(p) => p.stamp_with_actor(signer.clone()).await,
        None => boss_core::publisher::EventStamp::new("inventory", signer.clone()),
    }
}

// --- contacts -----------------------------------------------------------

async fn list_contacts(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match PgProcurement::new(state.pool.clone())
        .list_contacts(&vendor_id)
        .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => err(e),
    }
}

async fn upsert_contact(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Claimed(mut body, claims): Claimed<NewVendorContact>,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    if body.vendor_id.is_empty() {
        body.vendor_id = vendor_id.clone();
    } else if body.vendor_id != vendor_id {
        return (
            StatusCode::BAD_REQUEST,
            "vendor_id in path does not match body",
        )
            .into_response();
    }
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .upsert_contact(body, &stamp)
        .await
    {
        Ok(c) => Json(c).into_response(),
        Err(e) => err(e),
    }
}

async fn delete_contact(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path((vendor_id, id)): Path<(String, String)>,
    claims: Claims,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .delete_contact(&vendor_id, &id, &stamp)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

// --- interactions -------------------------------------------------------

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default = "default_limit")]
    limit: i64,
}

fn default_limit() -> i64 {
    100
}

async fn list_interactions(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match PgProcurement::new(state.pool.clone())
        .list_interactions(&vendor_id, q.limit)
        .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => err(e),
    }
}

async fn insert_interaction(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Claimed(mut body, claims): Claimed<NewVendorInteraction>,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    if body.vendor_id.is_empty() {
        body.vendor_id = vendor_id.clone();
    } else if body.vendor_id != vendor_id {
        return (
            StatusCode::BAD_REQUEST,
            "vendor_id in path does not match body",
        )
            .into_response();
    }
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .insert_interaction(body, &stamp)
        .await
    {
        Ok(i) => Json(i).into_response(),
        Err(e) => err(e),
    }
}

async fn soft_delete_interaction(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path((_vendor_id, id)): Path<(String, String)>,
    claims: Claims,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .soft_delete_interaction(&id, &stamp)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

// --- account team -------------------------------------------------------

async fn list_account_team(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match PgProcurement::new(state.pool.clone())
        .list_account_team(&vendor_id)
        .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => err(e),
    }
}

async fn upsert_account_team_member(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Claimed(mut body, claims): Claimed<NewVendorAccountTeamMember>,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    if body.vendor_id.is_empty() {
        body.vendor_id = vendor_id.clone();
    } else if body.vendor_id != vendor_id {
        return (
            StatusCode::BAD_REQUEST,
            "vendor_id in path does not match body",
        )
            .into_response();
    }
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .upsert_account_team_member(body, &stamp)
        .await
    {
        Ok(m) => Json(m).into_response(),
        Err(e) => err(e),
    }
}

async fn remove_account_team_member(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path((vendor_id, role)): Path<(String, String)>,
    claims: Claims,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    // The prior assignment (who was unassigned) is captured by the
    // adapter INSIDE the delete tx, so the event payload can't race a
    // concurrent reassignment.
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .remove_account_team_member(&vendor_id, &role, &stamp)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => err(e),
    }
}

// --- contracts ----------------------------------------------------------

#[derive(Deserialize)]
struct ContractsQuery {
    #[serde(default)]
    status: Option<String>,
}

async fn list_contracts(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Query(q): Query<ContractsQuery>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match PgProcurement::new(state.pool.clone())
        .list_contracts(&vendor_id, q.status.as_deref())
        .await
    {
        Ok(list) => Json(list).into_response(),
        Err(e) => err(e),
    }
}

async fn upsert_contract(
    State(state): State<Arc<ProcurementApiState>>,
    CurrentUser(user): CurrentUser,
    Path(vendor_id): Path<String>,
    Claimed(mut body, claims): Claimed<NewVendorContract>,
) -> Response {
    let signer = match signed_write(state.policy.as_ref(), &user, CONTROL, &claims).await {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    if body.vendor_id.is_empty() {
        body.vendor_id = vendor_id.clone();
    } else if body.vendor_id != vendor_id {
        return (
            StatusCode::BAD_REQUEST,
            "vendor_id in path does not match body",
        )
            .into_response();
    }
    let stamp = event_stamp(&state, &signer).await;
    match PgProcurement::new(state.pool.clone())
        .upsert_contract(body, &stamp)
        .await
    {
        Ok(c) => Json(c).into_response(),
        Err(e) => err(e),
    }
}

// --- error mapping ------------------------------------------------------

fn err(e: InventoryError) -> Response {
    crate::http::error_response(e)
}
