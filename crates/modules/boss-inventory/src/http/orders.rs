//! Purchase-order handlers.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use boss_policy_client::{CurrentUser, Decision, PolicyClient, Scope, User, controls};

use super::InventoryApiState;
use crate::port::{InventoryError, InventoryRepository};
use crate::procurement::signer::{Claimed, signed_write};
use crate::types::{PoStatus, PurchaseOrder, PurchaseOrderLine};

/// Purchase orders, vendors, their bills and the vendor CRM reads have no
/// ownership predicate (cda177ef).
pub(crate) async fn require_purchase_order_read(
    policy: &dyn PolicyClient,
    user: &User,
) -> Result<(), Response> {
    match policy.ask(user, controls::READ_PURCHASE_ORDER).await {
        Ok(Decision::Allow { scope: Scope::All }) => Ok(()),
        Ok(Decision::Allow { scope }) => Err((
            StatusCode::FORBIDDEN,
            format!(
                "read on purchase-order at scope {} has no implemented row predicate; scope all is required",
                scope.to_db_string(),
            ),
        )
            .into_response()),
        Ok(Decision::Deny { reason }) => Err((StatusCode::FORBIDDEN, reason).into_response()),
        Err(error) => Err(error.into_response()),
    }
}

pub(super) async fn list_orders<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match state.inventory.all_purchase_orders().await {
        Ok(orders) => Json(orders).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(super) async fn get_order<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    match state.inventory.purchase_order_by_id(&id).await {
        Ok(Some(order)) => Json(order).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            format!("no purchase order with ID {id}"),
        )
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct CreateOrderRequest {
    // Identity-first: a PO can be created as a bare Draft (id only) and
    // its vendor/lines filled in before it's placed.
    #[serde(default)]
    vendor: Option<String>,
    #[serde(default)]
    lines: Vec<CreateOrderLine>,
}

#[derive(Deserialize)]
pub(super) struct CreateOrderLine {
    part_sku: String,
    qty: u32,
    unit_cost_cents: i64,
    #[serde(default = "default_currency_http")]
    currency: String,
}

fn default_currency_http() -> String {
    "USD".to_string()
}

pub(super) async fn create_order<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Claimed(body, claims): Claimed<CreateOrderRequest>,
) -> Response {
    let signer = match signed_write(
        state.policy.as_ref(),
        &user,
        controls::CREATE_PURCHASE_ORDER,
        &claims,
    )
    .await
    {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    let po_id = format!(
        "PO-{}",
        uuid::Uuid::new_v4().as_simple().to_string()[..8].to_uppercase()
    );

    // Identity-first: this endpoint mints a Draft PO. A Draft isn't
    // placed, so it carries no placement dates yet — they're stamped
    // when the PO is placed (the auto-restock path posts a Submitted PO
    // with full data via /orders/batch). `validate_placement` is the
    // required-at-place gate; a Draft always passes it.
    let po = PurchaseOrder {
        id: po_id.clone(),
        vendor: body.vendor,
        status: PoStatus::new(PoStatus::DRAFT),
        placed_on: None,
        expected_on: None,
        received_on: None,
        lines: body
            .lines
            .into_iter()
            .map(|l| PurchaseOrderLine {
                part_sku: l.part_sku,
                qty: l.qty,
                unit_cost_cents: l.unit_cost_cents,
                currency: l.currency,
            })
            .collect(),
    };
    if let Err(reason) = po
        .validate_ordinary_costs()
        .and_then(|()| po.validate_placement())
    {
        return (StatusCode::BAD_REQUEST, reason).into_response();
    }
    // Outbox phase 2: PO_UPSERTED records inside the repository
    // transaction (header + lines + identity + event, atomically).
    let stamp = super::event_stamp(&state, signer).await;
    match state
        .inventory
        .create_purchase_order_at(&po, stamp.timestamp, &stamp)
        .await
    {
        Ok(()) => (
            StatusCode::CREATED,
            Json(serde_json::json!({"ok": true, "id": po_id})),
        )
            .into_response(),
        Err(e) => super::error_response(e),
    }
}

pub(super) async fn batch_create_orders<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Claimed(body, claims): Claimed<Vec<PurchaseOrder>>,
) -> Response {
    let signer = match signed_write(
        state.policy.as_ref(),
        &user,
        controls::CREATE_PURCHASE_ORDER,
        &claims,
    )
    .await
    {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    let mut inserted = 0usize;
    // Outbox phase 2: one stamp for the batch; PO_UPSERTED records
    // inside each repository transaction, and every row-touch column
    // binds the stamp's wall time so a rebuild reproduces it.
    let stamp = super::event_stamp(&state, signer).await;
    for po in &body {
        let now = stamp.timestamp;
        // The closed enum used to reject unknown statuses at
        // deserialization; the registry gate is that check now.
        if let Err(resp) = check_po_status(state.classes_client.as_ref(), po.status.as_str()).await
        {
            return resp;
        }
        // Required-at-place: a placed PO (status past Draft — the
        // auto-restock posts Submitted POs here) must carry vendor,
        // lines, and placed_on. A bare Draft passes.
        if let Err(reason) = po
            .validate_ordinary_costs()
            .and_then(|()| po.validate_placement())
        {
            return (StatusCode::BAD_REQUEST, reason).into_response();
        }
        if let Err(e) = state
            .inventory
            .create_purchase_order_at(po, now, &stamp)
            .await
        {
            return super::error_response(e);
        }
        inserted += 1;
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({"ok": true, "inserted": inserted})),
    )
        .into_response()
}

/// Validate a client-supplied PO status against the Class registry
/// (`subject_kind='purchase_order'`). Permissive when no registry is
/// wired (test path); fail-closed 503 when unreachable; 400 on an
/// unregistered code — the same contract as the shipping status
/// gate. This replaces the validation the closed PoStatus enum used
/// to do at deserialization time.
async fn check_po_status(
    classes_client: Option<&Arc<dyn boss_classes_client::ClassesClient>>,
    status: &str,
) -> Result<(), Response> {
    let Some(client) = classes_client else {
        return Ok(());
    };
    let class_ref = boss_core::primitives::ClassRef::new("purchase_order", status);
    match client.class_exists(&class_ref).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown PO status `{status}` — register it as a Class first \
                 (subject_kind='purchase_order')"
            ),
        )
            .into_response()),
        Err(e) => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            format!("classes registry unreachable: {e}"),
        )
            .into_response()),
    }
}

#[derive(Deserialize)]
pub(super) struct UpdateStatusRequest {
    status: String,
}

pub(super) async fn update_order_status<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    Path(id): Path<String>,
    CurrentUser(user): CurrentUser,
    Json(body): Json<UpdateStatusRequest>,
) -> Response {
    if let Err(resp) = check_po_status(state.classes_client.as_ref(), &body.status).await {
        return resp;
    }
    // Outbox phase 2: PO_UPSERTED (post-update row state, read back
    // in-tx) + the PO_STATUS_CHANGED marker record inside the
    // repository transaction.
    // The one write here that asks no policy yet (`procurement::signer`
    // says why), so the one that still records an unsigned call as the
    // platform's.
    let actor = user
        .ambient_actor()
        .unwrap_or_else(|| boss_core::actor::ActorId::Automation("platform".into()));
    let stamp = super::event_stamp(&state, actor).await;
    match state
        .inventory
        .update_po_status(&id, &body.status, &stamp)
        .await
    {
        Ok(()) => Json(serde_json::json!({"ok": true})).into_response(),
        Err(InventoryError::NotFound(id)) => {
            (StatusCode::NOT_FOUND, format!("PO not found: {id}")).into_response()
        }
        Err(e) => super::error_response(e),
    }
}
