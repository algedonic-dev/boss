//! Vendor-invoice three-way-match handlers + AP aging.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use boss_classes_client::ClassesClient;
use boss_core::primitives::ClassRef;
use boss_policy_client::{CurrentUser, controls};

use super::InventoryApiState;
use super::orders::require_purchase_order_read;
use crate::port::InventoryRepository;
use crate::procurement::signer::{Claimed, signed_write};
use crate::types::{BillLine, VendorInvoice, VendorInvoiceStatus};

pub(super) async fn ap_aging<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    // `today` comes from ClockClient so AP-aging buckets respect sim-time.
    let today = state.clock.now().await.now.date_naive();
    match state.inventory.ap_aging(today).await {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct ListVendorInvoicesQuery {
    status: Option<String>,
    limit: Option<i64>,
}

pub(super) async fn list_vendor_invoices<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Query(q): axum::extract::Query<ListVendorInvoicesQuery>,
) -> Response {
    if let Err(response) = require_purchase_order_read(state.policy.as_ref(), &user).await {
        return response;
    }
    let limit = q.limit.unwrap_or(500).clamp(1, 5000);
    match state
        .inventory
        .all_vendor_invoices(q.status.as_deref(), limit)
        .await
    {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Validate a vendor-invoice `discrepancy_kind` against the Class
/// registry under `(subject_kind='vendor-invoice')`. Same contract as
/// the catalog `check_category` gate: permissive when no registry is
/// wired, fail-closed (503) when it's unreachable, 400 on an
/// unregistered code. The caller is responsible for the optional-skip —
/// a `VendorInvoice` with no `discrepancy_kind` (a clean three-way
/// match) never reaches this function.
async fn check_discrepancy_kind(
    classes_client: Option<&Arc<dyn ClassesClient>>,
    kind: &str,
) -> Result<(), Response> {
    let Some(client) = classes_client else {
        return Ok(());
    };
    let class_ref = ClassRef::new("vendor-invoice", kind);
    match client.class_exists(&class_ref).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown discrepancy kind `{kind}` — register it as a Class first \
                 (subject_kind='vendor-invoice')"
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

/// Validate a client-supplied vendor-invoice status against the Class
/// registry under `(subject_kind='vendor-invoice')` — same contract as
/// [`check_discrepancy_kind`] (permissive when no registry is wired,
/// 503 fail-closed unreachable, 400 unregistered). Statuses and
/// discrepancy kinds share the vendor-invoice code namespace; their
/// `member_attribute` keeps them distinguishable in the registry.
async fn check_vi_status(
    classes_client: Option<&Arc<dyn ClassesClient>>,
    status: &str,
) -> Result<(), Response> {
    let Some(client) = classes_client else {
        return Ok(());
    };
    let class_ref = ClassRef::new("vendor-invoice", status);
    match client.class_exists(&class_ref).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown vendor-invoice status `{status}` — register it as a Class \
                 first (subject_kind='vendor-invoice')"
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

pub(super) async fn upsert_vendor_invoice<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Claimed(invoice, claims): Claimed<VendorInvoice>,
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
    // Optional-skip: only a *present* discrepancy_kind is validated.
    // A clean match (None) passes straight through.
    if let Some(kind) = &invoice.discrepancy_kind
        && let Err(resp) =
            check_discrepancy_kind(state.classes_client.as_ref(), kind.as_str()).await
    {
        return resp;
    }
    // The status rides the client body on this path (the enum lift
    // moved its vocabulary to the Class registry).
    if let Err(resp) = check_vi_status(state.classes_client.as_ref(), invoice.status.as_str()).await
    {
        return resp;
    }
    // Outbox phase 2: the full-row UPSERTED event + the approved/paid
    // transition events record inside the repository transaction
    // (transitions gated on their fact actually inserting).
    let stamp = super::event_stamp(&state, signer).await;
    match state
        .inventory
        .upsert_vendor_invoice_at(&invoice, stamp.timestamp, &stamp)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(invoice)).into_response(),
        Err(e) => super::error_response(e),
    }
}

/// Body for "a vendor posts its invoice for a PO". All fields optional —
/// the PO is the source of truth for vendor/lines/amount, so a bare `{}`
/// (or the simulator's webhook payload, whose extra fields serde ignores)
/// is a valid post.
#[derive(Deserialize, Default)]
pub(super) struct FromPoRequest {
    /// The date the invoice was received; defaults to the current sim day
    /// (the vendor posts on its own schedule, so post-time is the receipt).
    #[serde(default)]
    received_on: Option<chrono::NaiveDate>,
    /// Explicit vendor invoice number; defaults to `VI-{po_id}`.
    #[serde(default)]
    vendor_invoice_no: Option<String>,
}

/// A vendor "posts" its invoice for an existing PO — the automated
/// counterparty path. The simulator's per-vendor supplier chain routes
/// `inventory.vendor_invoice_received` here ~lead-time after the PO is
/// placed (the vendor's "API" responding); the human bill-approval step
/// later APPROVES it. The PO is the source of truth for the lines + amount
/// (the webhook only names the PO), so we resolve them from the PO row
/// rather than trusting the caller. Lands the invoice in **`received`**
/// state, idempotent on `vi-{po_id}` (the underlying upsert), so a
/// redelivered webhook is harmless.
pub(super) async fn create_vendor_invoice_from_po<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    axum::extract::Path(po_id): axum::extract::Path<String>,
    Claimed(req, claims): Claimed<FromPoRequest>,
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
    let id = format!("vi-{po_id}");
    // Guard: the vendor's post must never DOWNGRADE an invoice the human
    // bill-approval step already advanced (to approved/paid). If a row for
    // this PO already exists it's authoritative — no-op. (The human flow is
    // often faster than the vendor's lead time, so bill-approval can land
    // first; without this a late vendor post would strand the invoice back
    // at `received`, where batch-pay never settles it.)
    match state.inventory.vendor_invoice_by_id(&id).await {
        Ok(Some(_)) => {
            return (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "id": id, "existing": true })),
            )
                .into_response();
        }
        Ok(None) => {}
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
    let po = match state.inventory.purchase_order_by_id(&po_id).await {
        Ok(Some(po)) => po,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("PO {po_id} not found")).into_response();
        }
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let Some(vendor) = po.vendor.clone() else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("PO {po_id} has no vendor; cannot raise an invoice"),
        )
            .into_response();
    };
    let lines: Vec<BillLine> = po
        .lines
        .iter()
        .map(|l| BillLine {
            part_sku: l.part_sku.clone(),
            qty: l.qty as i64,
            unit_cost_cents: l.unit_cost_cents,
        })
        .collect();
    let amount_cents: i64 = lines.iter().map(|l| l.qty * l.unit_cost_cents).sum();
    let currency = po
        .lines
        .first()
        .map(|l| l.currency.clone())
        .unwrap_or_else(|| "USD".to_string());

    let now = boss_clock_client::now_from(&state.clock).await;
    let received_on = req.received_on.unwrap_or_else(|| now.date_naive());
    let invoice = VendorInvoice {
        id,
        po_id: po_id.clone(),
        vendor,
        vendor_invoice_no: req
            .vendor_invoice_no
            .unwrap_or_else(|| format!("VI-{po_id}")),
        amount_cents,
        currency,
        received_on,
        matched_on: None,
        approved_on: None,
        paid_on: None,
        status: VendorInvoiceStatus::new(VendorInvoiceStatus::RECEIVED),
        discrepancy_cents: None,
        discrepancy_kind: None,
        lines,
    };

    // Received state → the repository records only the full-row
    // UPSERTED event in-tx (no approved/paid transition yet; that's
    // the human step).
    let stamp = super::event_stamp(&state, signer).await;
    match state
        .inventory
        .upsert_vendor_invoice_at(&invoice, stamp.timestamp, &stamp)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(invoice)).into_response(),
        Err(e) => super::error_response(e),
    }
}

#[derive(Deserialize)]
pub(super) struct BatchPayRequest {
    /// Settlement date stamped onto each invoice.
    paid_on: chrono::NaiveDate,
    /// Cap how many invoices to settle in this run. Defaults to 500.
    max_count: Option<i64>,
}

#[derive(Serialize)]
pub(super) struct BatchPayResponse {
    paid_count: usize,
    total_paid_cents: i64,
    invoice_ids: Vec<String>,
}

/// Settle every `approved` vendor invoice with a single side-effect call.
/// Used by the daily `ap-payment-run` Workflow. Re-runnable: invoices
/// already in `paid` are skipped because the listing filter is `approved`.
pub(super) async fn batch_pay_vendor_invoices<R: InventoryRepository + 'static>(
    State(state): State<Arc<InventoryApiState<R>>>,
    CurrentUser(user): CurrentUser,
    Claimed(req, claims): Claimed<BatchPayRequest>,
) -> Response {
    let signer = match signed_write(
        state.policy.as_ref(),
        &user,
        controls::UPDATE_PURCHASE_ORDER,
        &claims,
    )
    .await
    {
        Ok(signer) => signer,
        Err(refused) => return refused,
    };
    let limit = req.max_count.unwrap_or(500).clamp(1, 5000);
    let approved = match state
        .inventory
        .all_vendor_invoices(Some("approved"), limit)
        .await
    {
        Ok(rows) => rows,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };

    // Outbox phase 2: each iteration's UPSERTED (full row at its new
    // state — what the rebuild path reads to re-derive vendor_invoices)
    // + PAID transition (drives the finance.bill.paid ledger
    // projection; payload identical to the old inline shape via
    // `bill_paid_payload`) record inside that upsert's transaction.
    let stamp = super::event_stamp(&state, signer).await;
    let mut paid_ids = Vec::with_capacity(approved.len());
    let mut total: i64 = 0;
    for mut invoice in approved {
        invoice.status = crate::types::VendorInvoiceStatus::new(VendorInvoiceStatus::PAID);
        invoice.paid_on = Some(req.paid_on);
        if let Err(e) = state
            .inventory
            .upsert_vendor_invoice_at(&invoice, stamp.timestamp, &stamp)
            .await
        {
            return super::error_response(e);
        }
        total += invoice.amount_cents;
        paid_ids.push(invoice.id);
    }

    Json(BatchPayResponse {
        paid_count: paid_ids.len(),
        total_paid_cents: total,
        invoice_ids: paid_ids,
    })
    .into_response()
}
