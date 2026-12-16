//! Axum HTTP handlers for the assets API.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use boss_catalog_client::CatalogClient;
use boss_classes_client::ClassesClient;
use boss_core::port::EventBus;
use boss_core::primitives::ClassRef;
use boss_inventory_client::{InventoryClient, InventoryClientError};

use boss_people_client::{PeopleClient, PeopleClientError};
use boss_policy::{Decision, Scope};
use boss_policy_client::{CurrentUser, PolicyClient, controls};
use serde::{Deserialize, Serialize};

use crate::asset_insights::build_asset_insights;
use crate::port::{AssetsError, AssetsRepository};
use crate::sse::SseHub;
use crate::types::{AssetCurrentState, AssetEvent, AssetEventKind, AssetId};

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 1000;

#[derive(Deserialize)]
struct Pagination {
    limit: Option<i64>,
    offset: Option<i64>,
    /// Scope the page to one account. Powers the unified
    /// account-detail view's Devices panel.
    /// Account-scoped filter: matches assets whose HOLDER is this
    /// account (holder_kind='account'). Location-held equipment never
    /// matches — by design (Q5).
    account_id: Option<String>,
}

impl Pagination {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }

    fn offset(&self) -> i64 {
        self.offset.unwrap_or(0).max(0)
    }
}

#[derive(Serialize)]
struct PaginatedResponse<T: Serialize> {
    data: Vec<T>,
    total: i64,
    limit: i64,
    offset: i64,
}

/// Cross-service clients the device-insights projection fans out to.
/// Bundled so the binary constructs once and passes a single Option;
/// tests that don't exercise the endpoint leave `insights_clients =
/// None` and the route responds 503.
pub struct InsightsClients {
    pub catalog: Arc<dyn CatalogClient>,
    pub inventory: Arc<dyn InventoryClient>,
}

pub struct AssetsApiState<R: AssetsRepository, B: EventBus> {
    pub assets: Arc<R>,
    pub bus: Arc<B>,
    pub people_client: Arc<dyn PeopleClient>,
    /// Optional Class registry for asset-event taxonomy validation.
    /// When configured, every ingested event has its taxonomy field(s)
    /// — `source` on `Received`, `coverage` on `WarrantyStarted`,
    /// `condition` on `Sold` — checked against the active Class set
    /// under `(subject_kind='asset')`. When `None`, the gate is
    /// permissive (test path; production always wires it, see the
    /// binary). Kept `Option` so tests pass `None`.
    pub classes_client: Option<Arc<dyn ClassesClient>>,
    pub hub: SseHub,
    /// Authorization for every data read and write here. Required: until
    /// backlog 2b49ab60 (2026-09-27) this was an `Option` and `None`
    /// let every write through — fail-open by configuration, guarded
    /// only by a comment and a source pin on the binary. Now no
    /// surface can be built without a client, the ledger's shape
    /// (7048afa8); a test that wants the gate out of its way says so
    /// by wiring `PermissivePolicyClient`.
    pub policy: Arc<dyn PolicyClient>,
    pub insights_clients: Option<InsightsClients>,
    /// Authoritative clock. See `boss-clock-client`.
    pub clock: Arc<dyn boss_clock_client::ClockClient>,
}

pub fn router<R: AssetsRepository + 'static, B: EventBus + 'static>(
    state: AssetsApiState<R, B>,
) -> Router {
    let shared = Arc::new(state);
    Router::new()
        .route("/api/assets/health", get(health))
        .route("/api/assets/summary", get(assets_summary::<R, B>))
        .route("/api/assets", get(list_assets::<R, B>))
        .route("/api/assets/ids", get(list_asset_ids::<R, B>))
        .route(
            "/api/assets/accounts/{account_id}/open-tickets/count",
            get(open_ticket_count_for_account::<R, B>),
        )
        .route(
            "/api/assets/kb/{sku}/active-count",
            get(active_asset_count_for_sku::<R, B>),
        )
        .route(
            "/api/assets/{asset_id}/insights",
            get(asset_insights::<R, B>),
        )
        .route("/api/assets/{asset_id}", get(get_asset::<R, B>))
        .route("/api/assets/events", post(post_event::<R, B>))
        .route("/api/assets/events/batch", post(batch_events::<R, B>))
        .route("/api/assets/events/stream", get(event_stream::<R, B>))
        .with_state(shared)
}

#[cfg(feature = "postgres")]
const STORAGE: &str = "postgres";
#[cfg(not(feature = "postgres"))]
const STORAGE: &str = "in-memory";

/// The status a store answer is returned with: a refusal is the
/// caller's (4xx), only a store that could not answer is a 500. Until
/// the adapters-agree suite (backlog be459ab9) the event door answered
/// EVERY store error 409 (a Postgres outage read as a conflict) and the
/// batch door every one 500 (an unknown model read as an outage).
fn refusal_status(e: &AssetsError) -> StatusCode {
    match e {
        AssetsError::UnknownSystem(_) => StatusCode::NOT_FOUND,
        AssetsError::DuplicateEvent(_) => StatusCode::CONFLICT,
        AssetsError::UnknownModel(_) => StatusCode::UNPROCESSABLE_ENTITY,
        AssetsError::Invalid(_) => StatusCode::BAD_REQUEST,
        AssetsError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn health() -> Json<boss_core::startup::HealthResponse> {
    Json(boss_core::startup::health_response(
        "boss-assets-api",
        env!("CARGO_PKG_VERSION"),
        STORAGE,
    ))
}

async fn assets_summary<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    // Source `today` from ClockClient so the warranty-expiring-30d
    // count respects sim-time.
    let today = state.clock.now().await.now.date_naive();
    match state.assets.assets_summary(today).await {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => (refusal_status(&e), e.to_string()).into_response(),
    }
}

async fn list_asset_ids<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(pagination): Query<Pagination>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    let limit = pagination.limit();
    let offset = pagination.offset();
    match state.assets.list_asset_ids(limit, offset).await {
        Ok((data, total)) => Json(PaginatedResponse {
            data,
            total,
            limit,
            offset,
        })
        .into_response(),
        Err(e) => (refusal_status(&e), e.to_string()).into_response(),
    }
}

async fn list_assets<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Query(pagination): Query<Pagination>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    let limit = pagination.limit();
    let offset = pagination.offset();
    match state
        .assets
        .list_assets(limit, offset, pagination.account_id.as_deref())
        .await
    {
        Ok((data, total)) => Json(PaginatedResponse {
            data,
            total,
            limit,
            offset,
        })
        .into_response(),
        Err(e) => (refusal_status(&e), e.to_string()).into_response(),
    }
}

#[derive(Serialize)]
struct AssetResponse {
    current_state: Option<AssetCurrentState>,
    events: Vec<AssetEvent>,
}

#[derive(Serialize)]
struct OpenTicketCountResponse {
    account_id: String,
    count: u64,
}

async fn open_ticket_count_for_account<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(account_id): Path<String>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    match state
        .assets
        .open_ticket_count_for_account(&account_id)
        .await
    {
        Ok(count) => Json(OpenTicketCountResponse { account_id, count }).into_response(),
        Err(e) => (refusal_status(&e), e.to_string()).into_response(),
    }
}

#[derive(Serialize)]
struct ActiveAssetCountResponse {
    sku: String,
    count: u64,
}

async fn active_asset_count_for_sku<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(sku): Path<String>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    match state.assets.active_asset_count_for_sku(&sku).await {
        Ok(count) => Json(ActiveAssetCountResponse { sku, count }).into_response(),
        Err(e) => (refusal_status(&e), e.to_string()).into_response(),
    }
}

/// `GET /api/assets/{asset_id}/insights` — backs the SR 360 + Device
/// 360 Insights sections. Fans out to catalog (failure modes + spare
/// parts BOM) and inventory (stock for high-usage parts). See
/// [`crate::asset_insights`] for the shape and aggregator rules.
async fn asset_insights<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(serial): Path<String>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    let Some(clients) = &state.insights_clients else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "device-insights requires catalog/inventory clients — not configured",
        )
            .into_response();
    };

    let asset_id = AssetId::new(serial.clone());
    let current_state = match state.assets.current_state(&asset_id).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            return (StatusCode::NOT_FOUND, format!("no asset with id {serial}")).into_response();
        }
        Err(e) => return (refusal_status(&e), e.to_string()).into_response(),
    };

    // Fetch the catalog model first so we know which SKUs to ask
    // inventory about. An unidentified asset (no sku yet — it was
    // Registered but not Identified) has no catalog model, so skip
    // the catalog call entirely; the model-derived panels render empty
    // until it's identified.
    let model_res = match &current_state.sku {
        Some(s) => clients.catalog.model_summary_by_sku(s).await,
        None => Ok(None),
    };
    let model = match model_res {
        Ok(m) => m,
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("catalog: {e}")).into_response(),
    };

    let stock = if let Some(m) = &model {
        let skus: Vec<String> = m
            .spare_parts
            .iter()
            .filter(|p| p.high_usage)
            .map(|p| p.part_sku.clone())
            .collect();
        match clients.inventory.parts_stock_by_skus(&user, &skus).await {
            Ok(s) => s,
            Err(InventoryClientError::UnexpectedStatus(403)) => {
                return (StatusCode::FORBIDDEN, "inventory stock read denied").into_response();
            }
            Err(InventoryClientError::UnexpectedStatus(503)) => {
                return boss_policy_client::PolicyClientError::Unreachable(
                    "inventory stock read".into(),
                )
                .into_response();
            }
            Err(e) => {
                return (StatusCode::BAD_GATEWAY, format!("inventory: {e}")).into_response();
            }
        }
    } else {
        Vec::new()
    };

    let insights = build_asset_insights(
        serial,
        model,
        stock,
        boss_clock_client::now_from(&state.clock).await,
    );
    Json(insights).into_response()
}

async fn get_asset<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Path(asset_id): Path<String>,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    let asset_id = AssetId::new(asset_id);
    let events = match state.assets.events_for(&asset_id).await {
        Ok(e) => e,
        Err(e) => return (refusal_status(&e), e.to_string()).into_response(),
    };
    if events.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            format!("no asset with id {}", asset_id.as_str()),
        )
            .into_response();
    }
    let current_state = match state.assets.current_state(&asset_id).await {
        Ok(s) => s,
        Err(e) => return (refusal_status(&e), e.to_string()).into_response(),
    };
    Json(AssetResponse {
        current_state,
        events,
    })
    .into_response()
}

async fn validate_actor_ids(
    people: &dyn PeopleClient,
    events: &[AssetEvent],
) -> Result<(), Response> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for event in events {
        // Only Human actors need existence-checking against the
        // employees table. The machine classes — Automation and Agent
        // — are named but not FK-backed (automation slugs and
        // `<mode>:<model>` agent ids are both free-form for now), so
        // they skip the check rather than 422 as an unknown employee.
        let boss_core::actor::ActorId::Human(id) = &event.actor_id else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let id = id.as_str();
        {
            match people.employee_exists(id).await {
                Ok(true) => {}
                Ok(false) => {
                    return Err((
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(serde_json::json!({
                            "error": "unknown actor",
                            "actor_id": id,
                        })),
                    )
                        .into_response());
                }
                Err(PeopleClientError::Unreachable(msg)) => {
                    return Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(serde_json::json!({
                            "error": "people service unreachable",
                            "detail": msg,
                        })),
                    )
                        .into_response());
                }
                Err(e) => {
                    return Err((
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(serde_json::json!({
                            "error": "actor existence check failed",
                            "detail": e.to_string(),
                        })),
                    )
                        .into_response());
                }
            }
        }
    }
    Ok(())
}

/// Validate a single asset taxonomy code against the Class registry.
///
/// `attribute` names the event field the code came from (e.g.
/// `"source"`) so the 400 message points the caller at the right
/// place. All three asset taxonomies key on `subject_kind='asset'`;
/// the attribute is metadata-only narration, not part of the
/// `ClassRef` key (`ClassRef` keys on `(subject_kind, code)`).
async fn check_asset_class(
    client: &Arc<dyn ClassesClient>,
    attribute: &str,
    code: &str,
) -> Result<(), Response> {
    let class_ref = ClassRef::new("asset", code);
    match client.class_exists(&class_ref).await {
        Ok(true) => Ok(()),
        Ok(false) => Err((
            StatusCode::BAD_REQUEST,
            format!(
                "unknown asset {attribute} `{code}` — register it as a Class first \
                 (subject_kind='asset')"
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

/// Gate an inbound `AssetEvent` against the Class registry before it is
/// persisted. The three asset taxonomies — `IntakeSource`,
/// `WarrantyCoverage`, `AssetCondition` — live inside `AssetEvent`
/// payload variants (JSONB), not flat columns, so there is no schema
/// CHECK to backstop them; this is the only enforcement point.
///
/// Inspects the event's variant and validates whichever taxonomy
/// field(s) it carries:
/// - `Received { source, .. }`   → `source`
/// - `WarrantyStarted { coverage, .. }` → `coverage`
/// - `Sold { condition, .. }`    → `condition`
///
/// Every other variant carries no taxonomy and passes straight
/// through. Permissive when `classes_client` is `None` (test path);
/// fail-closed 503 when the registry is unreachable; 400 on an
/// unregistered code. Called at the top of both `post_event` and
/// `batch_events` — there is no unvalidated ingest path.
async fn check_asset_classes(
    classes_client: Option<&Arc<dyn ClassesClient>>,
    event: &AssetEvent,
) -> Result<(), Response> {
    let Some(client) = classes_client else {
        return Ok(());
    };
    match &event.kind {
        AssetEventKind::Received { source, .. } => {
            check_asset_class(client, "source", source.as_str()).await
        }
        AssetEventKind::WarrantyStarted { coverage, .. } => {
            check_asset_class(client, "coverage", coverage.as_str()).await
        }
        AssetEventKind::Sold { condition, .. } => {
            check_asset_class(client, "condition", condition.as_str()).await
        }
        _ => Ok(()),
    }
}

/// Every asset data GET asks the existing Read grant before fetching a
/// row, aggregate, Parts record or stream (cda177ef). These handlers
/// implement no scoped row predicate: a holder filter is a query, not
/// an ownership or department mapping. Refuse narrower grants explicitly
/// until their predicates exist; never promote them to all or return an
/// empty result that claims there are no assets. Policy errors retain
/// the client's refusal response. Health remains the liveness surface.
pub(crate) async fn require_asset_read_on(
    policy: &dyn PolicyClient,
    user: &boss_policy_client::User,
) -> Result<(), Response> {
    match policy.ask(user, controls::READ_ASSET).await {
        Ok(Decision::Allow { scope: Scope::All }) => Ok(()),
        Ok(Decision::Allow { scope }) => Err((
            StatusCode::FORBIDDEN,
            format!(
                "read on asset at scope {} has no implemented row predicate in these handlers; \
                 only scope all is supported",
                scope.to_db_string(),
            ),
        )
            .into_response()),
        Ok(Decision::Deny { reason }) => Err((StatusCode::FORBIDDEN, reason).into_response()),
        Err(error) => Err(error.into_response()),
    }
}

/// Policy: appending an asset event mutates an asset row, so both
/// event doors ask Update on `Resource::asset()` — one question, asked
/// one way. Until backlog 6c0f6547 (2026-09-26) only the single-event
/// door asked; its batch twin asked nothing.
async fn require_asset_update<R: AssetsRepository, B: EventBus>(
    state: &AssetsApiState<R, B>,
    user: &boss_policy_client::User,
) -> Result<(), Response> {
    require_asset_update_on(state.policy.as_ref(), user).await
}

/// Ask `policy` for Update on `Resource::asset()` — the question every
/// asset write asks, the event doors here and the Parts writes in
/// `asset_parts` — answering the response that refuses. A Deny is 403;
/// a policy service that cannot answer refuses with the client error's
/// own response (503 + Retry-After), never a pass.
///
/// An Allow counts only at scope `all` (backlog f922edea, 2026-09-27).
/// These writes carry no row predicate — nothing reads a grant's team,
/// territory or department against the asset written — so an
/// `Allow { scope: Team }` used to pass as if it were `all`. Until a
/// row predicate exists, a narrower grant is refused, naming the scope
/// it held. Measured before refusing: no live policy rule grants a
/// write on asset at any scope but `all`.
pub(crate) async fn require_asset_update_on(
    policy: &dyn PolicyClient,
    user: &boss_policy_client::User,
) -> Result<(), Response> {
    match policy.ask(user, controls::UPDATE_ASSET).await {
        Ok(Decision::Allow { scope: Scope::All }) => Ok(()),
        Ok(Decision::Allow { scope }) => Err((
            StatusCode::FORBIDDEN,
            format!(
                "update on asset is granted to role {} only at scope {}; this write has no \
                 row predicate, so only scope all admits it",
                user.role,
                scope.to_db_string(),
            ),
        )
            .into_response()),
        Ok(Decision::Deny { reason }) => Err((StatusCode::FORBIDDEN, reason).into_response()),
        Err(e) => Err(e.into_response()),
    }
}

async fn post_event<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(event): Json<AssetEvent>,
) -> Response {
    // Policy first (backlog f922edea): a refused caller drives no
    // class-registry call, and cannot tell a registered taxonomy code
    // (403) from an unregistered one (400).
    if let Err(resp) = require_asset_update(&state, &user).await {
        return resp;
    }
    // Class-registry gate, before any persistence. The event's
    // taxonomy field(s) (source/coverage/condition) live in the JSONB
    // payload with no schema CHECK — this is the only enforcement
    // point. Permissive when no registry is wired (test path).
    if let Err(resp) = check_asset_classes(state.classes_client.as_ref(), &event).await {
        return resp;
    }
    if let Err(resp) =
        validate_actor_ids(state.people_client.as_ref(), std::slice::from_ref(&event)).await
    {
        return resp;
    }
    // The record stamp is wall time — sim time is retired from the
    // record (David, 2026-08-22, packet a7a4cae5). The AssetEvent's
    // `ts` stays in the payload as the business date, which is where
    // the sim timeline lives.
    let event_time = boss_clock_client::wall_now();
    // The asset and its fact commit in one transaction; the relay
    // carries the fact to the bus. Until 2026-11-10 this appended and
    // then published straight to the bus, so a dark bus logged ERROR
    // and dropped the fact (backlog 2e45840a, design ad9519bc part d).
    if let Err(e) = state.assets.record(event, event_time).await {
        return (refusal_status(&e), e.to_string()).into_response();
    }
    (StatusCode::CREATED, Json(serde_json::json!({"ok": true}))).into_response()
}

async fn batch_events<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
    Json(events): Json<Vec<AssetEvent>>,
) -> Response {
    // The single-event door's question, once for the whole batch, and
    // FIRST. It used to run after the per-event registry loop below,
    // so a refused caller fanned out one class-registry call per event
    // and learned which taxonomy codes are registered from 400-vs-403
    // (backlog f922edea).
    if let Err(resp) = require_asset_update(&state, &user).await {
        return resp;
    }
    // Class-registry gate, per event, before any persistence. The
    // batch is all-or-nothing (`batch_record`), so one unregistered
    // taxonomy code rejects the whole batch — there is no unvalidated
    // ingest path. Permissive when no registry is wired (test path).
    for event in &events {
        if let Err(resp) = check_asset_classes(state.classes_client.as_ref(), event).await {
            return resp;
        }
    }
    if let Err(resp) = validate_actor_ids(state.people_client.as_ref(), &events).await {
        return resp;
    }
    // One wall-clock record stamp for the whole batch (see
    // post_event); the client's per-event `ts` stays payload data. Each
    // stored event's fact is staged in the batch's own transaction.
    let event_time = boss_clock_client::wall_now();
    let stats = match state.assets.batch_record(events, event_time).await {
        Ok(s) => s,
        Err(e) => {
            return (
                refusal_status(&e),
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let inserted = stats.inserted;
    let duplicates = stats.duplicates;
    (
        StatusCode::OK,
        Json(serde_json::json!({"inserted": inserted, "duplicates": duplicates})),
    )
        .into_response()
}

async fn event_stream<R: AssetsRepository + 'static, B: EventBus + 'static>(
    State(state): State<Arc<AssetsApiState<R, B>>>,
    CurrentUser(user): CurrentUser,
) -> Response {
    if let Err(refused) = require_asset_read_on(state.policy.as_ref(), &user).await {
        return refused;
    }
    state.hub.sse_response().into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::in_memory::InMemoryAssets;
    use crate::types::{AssetEventId, AssetEventKind, IntakeSource};
    use axum::body::Body;
    use axum::http::Request;
    use boss_classes_client::FakeClassesClient;
    use boss_people_client::{AlwaysExistsPeople, FakePeopleClient};
    use boss_policy::{Action, Resource};
    use boss_testing::RecordingEventBus;
    use chrono::NaiveDate;
    use tower::ServiceExt;

    /// Build an assets router with the given (optional) Class registry.
    /// Permissive policy, permissive people client, recording bus,
    /// wall clock. Exercises the `check_asset_classes` ingest gate.
    fn app_with_classes(classes_client: Option<Arc<dyn ClassesClient>>) -> Router {
        app_with(classes_client, Arc::new(AlwaysExistsPeople))
    }

    fn app_with(
        classes_client: Option<Arc<dyn ClassesClient>>,
        people_client: Arc<dyn PeopleClient>,
    ) -> Router {
        app_over(
            classes_client,
            people_client,
            Arc::new(boss_policy_client::PermissivePolicyClient),
        )
        .0
    }

    /// The router plus the store behind it, so a test can read what a
    /// request left in it.
    fn app_over(
        classes_client: Option<Arc<dyn ClassesClient>>,
        people_client: Arc<dyn PeopleClient>,
        policy: Arc<dyn PolicyClient>,
    ) -> (Router, Arc<InMemoryAssets>) {
        let assets = Arc::new(InMemoryAssets::new());
        let state = AssetsApiState {
            assets: assets.clone(),
            bus: RecordingEventBus::new(),
            people_client,
            classes_client,
            hub: SseHub::new(),
            policy,
            insights_clients: None,
            clock: Arc::new(boss_clock_client::WallClockClient),
        };
        (router(state), assets)
    }

    #[tokio::test]
    async fn asset_insights_forward_the_stock_caller_and_preserve_policy_responses() {
        use boss_catalog_client::{CatalogClientError, CatalogModelSummary, SparePart};
        use boss_inventory_client::ReqwestInventoryClient;
        use boss_policy_client::User;

        struct ModelFixture;

        #[async_trait::async_trait]
        impl CatalogClient for ModelFixture {
            async fn model_summary_by_sku(
                &self,
                sku: &str,
            ) -> Result<Option<CatalogModelSummary>, CatalogClientError> {
                Ok(Some(CatalogModelSummary {
                    sku: sku.into(),
                    name: "fixture model".into(),
                    manufacturer: "fixture".into(),
                    failure_modes: vec![],
                    spare_parts: vec![SparePart {
                        part_sku: "fixture-part".into(),
                        name: "fixture part".into(),
                        lead_time_days: 1,
                        high_usage: true,
                    }],
                }))
            }
        }

        let caller = User {
            id: "fixture-insights-reader".into(),
            role: "fixture-insights-reader".into(),
            territory_account_ids: vec!["fixture-account".into()],
            ..User::anonymous()
        };
        let identity = serde_json::to_string(&caller).unwrap();
        for stock_status in [
            StatusCode::OK,
            StatusCode::FORBIDDEN,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let expected_caller = identity.clone();
            let stock = Router::new().route(
                "/api/inventory/items",
                get(move |headers: axum::http::HeaderMap| async move {
                    if headers
                        .get("x-boss-user")
                        .and_then(|value| value.to_str().ok())
                        != Some(expected_caller.as_str())
                    {
                        return StatusCode::BAD_REQUEST.into_response();
                    }
                    if stock_status != StatusCode::OK {
                        return stock_status.into_response();
                    }
                    Json(serde_json::json!([{"part_sku": "fixture-part", "on_hand": 12}]))
                        .into_response()
                }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                ReqwestInventoryClient::new(format!("http://{}", listener.local_addr().unwrap()));
            let (shutdown, stopped) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                axum::serve(listener, stock)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            });
            let mut received = received_event_with_source("fixture-insights", "fixture-source");
            if let AssetEventKind::Received { sku, .. } = &mut received.kind {
                *sku = Some("fixture-model".into());
            }
            let app = router(AssetsApiState {
                assets: Arc::new(InMemoryAssets::with_events(vec![received]).unwrap()),
                bus: RecordingEventBus::new(),
                people_client: Arc::new(AlwaysExistsPeople),
                classes_client: None,
                hub: SseHub::new(),
                policy: Arc::new(boss_policy_client::PermissivePolicyClient),
                insights_clients: Some(InsightsClients {
                    catalog: Arc::new(ModelFixture),
                    inventory: Arc::new(client),
                }),
                clock: Arc::new(boss_clock_client::WallClockClient),
            });
            let response = app
                .oneshot(
                    Request::builder()
                        .uri("/api/assets/SN-GATE-1/insights")
                        .header("x-boss-user", identity.as_str())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            shutdown.send(()).unwrap();
            server.await.unwrap();
            assert_eq!(response.status(), stock_status);
            if stock_status == StatusCode::SERVICE_UNAVAILABLE {
                assert_eq!(
                    response.headers()[axum::http::header::RETRY_AFTER],
                    boss_policy_client::POLICY_OUTAGE_RETRY_AFTER_SECS.to_string()
                );
            }
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            if stock_status == StatusCode::OK {
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["likely_failure_parts"][0]["stock"]["on_hand"], 12);
            } else if stock_status == StatusCode::SERVICE_UNAVAILABLE {
                assert_eq!(body.as_ref(), b"policy-unreachable");
            }
        }
    }

    /// Backlog 6c0f6547 (2026-09-26): the single-event door asked
    /// policy for Update on asset and its batch twin asked nothing, so
    /// a caller refused one event at a time could append any number of
    /// them at once. The batch now asks the same question, before it
    /// writes anything.
    #[tokio::test]
    async fn a_denied_caller_cannot_append_asset_events_through_the_batch_door() {
        let (app, assets) = app_over(
            None,
            Arc::new(AlwaysExistsPeople),
            Arc::new(boss_policy_client::FakePolicyClient::deny_all()),
        );
        let event = received_event_with_source("evt-batch-denied", "oem-new");
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/assets/events/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&vec![event.clone()]).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert!(
            assets.events_for(&event.asset_id).await.unwrap().is_empty(),
            "a refused batch must append nothing"
        );
    }

    /// A store refusal is the caller's 4xx and only a store that could
    /// not answer is a 500 (backlog be459ab9): the event door used to
    /// answer every store error 409, the batch door every one 500.
    #[test]
    fn a_store_refusal_is_a_4xx_and_only_a_storage_failure_is_a_500() {
        use crate::port::AssetsError;
        for (e, want) in [
            (
                AssetsError::DuplicateEvent("e".into()),
                StatusCode::CONFLICT,
            ),
            (
                AssetsError::UnknownModel("m".into()),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (AssetsError::Invalid("i".into()), StatusCode::BAD_REQUEST),
            (
                AssetsError::Storage("s".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ] {
            assert_eq!(refusal_status(&e), want, "{e:?}");
        }
    }

    /// An event carrying a NUL byte is refused 400 at both doors and
    /// stored at neither (backlog be459ab9; Postgres answered it as a
    /// 409 at one door and a 500 at the other).
    #[tokio::test]
    async fn a_nul_byte_is_refused_400_at_both_event_doors() {
        let (app, assets) = app_over(
            None,
            Arc::new(AlwaysExistsPeople),
            Arc::new(boss_policy_client::PermissivePolicyClient),
        );
        let event = received_event_with_source("evt-\0-nul", "oem-new");
        let resp = post_event_req(app.clone(), &event).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/assets/events/batch")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&vec![event.clone()]).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(assets.events_for(&event.asset_id).await.unwrap().is_empty());
    }

    /// A `Received` event whose intake `source` is the given code.
    fn received_event_with_source(id: &str, source: &str) -> AssetEvent {
        AssetEvent {
            id: AssetEventId::new(id),
            asset_id: AssetId::new("SN-GATE-1"),
            ts: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
            actor_id: boss_core::actor::ActorId::human("emp-gate"),
            kind: AssetEventKind::Received {
                sku: None,
                source: IntakeSource::new(source),
                oem_serial: None,
            },
        }
    }

    async fn post_event_req(app: Router, event: &AssetEvent) -> Response {
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/assets/events")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(event).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn post_event_rejects_unregistered_intake_source() {
        // Registry only knows `oem-new`; an event carrying a bogus
        // source is rejected at the ingest boundary with an actionable
        // 400 naming the attribute + subject_kind.
        let classes = Arc::new(FakeClassesClient::with(vec![ClassRef::new(
            "asset", "oem-new",
        )])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(Some(classes));
        let resp =
            post_event_req(app, &received_event_with_source("evt-bad", "not-a-source")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        assert!(
            body.contains("source") && body.contains("subject_kind='asset'"),
            "error must name the attribute and the registry shape, got: {body}"
        );
    }

    #[tokio::test]
    async fn post_event_accepts_registered_intake_source() {
        let classes = Arc::new(FakeClassesClient::with(vec![ClassRef::new(
            "asset", "oem-new",
        )])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(Some(classes));
        let resp = post_event_req(app, &received_event_with_source("evt-ok", "oem-new")).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn post_event_permissive_when_no_classes_client() {
        // No registry wired → the gate is a no-op; even a junk source
        // lands (the permissive path). Production always wires it.
        let app = app_with_classes(None);
        let resp = post_event_req(
            app,
            &received_event_with_source("evt-perm", "totally-bogus"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    /// The actor guard existence-checks Humans against the employees
    /// table. An agent id (`claude:fable`) used to parse as a Human
    /// and get 422'd as an "unknown actor"; as the third CPU class it
    /// is not FK-backed and must pass, exactly like an automation.
    #[tokio::test]
    async fn agent_and_automation_actors_are_exempt_from_the_employee_guard() {
        for (id, actor, wire) in [
            (
                "evt-agent",
                boss_core::actor::ActorId::agent("claude", "fable"),
                "claude:fable",
            ),
            (
                "evt-agent-2",
                boss_core::actor::ActorId::agent("claude", "opus-5"),
                "claude:opus-5",
            ),
            (
                "evt-automation",
                boss_core::actor::ActorId::automation("asset-intake"),
                "automation:asset-intake",
            ),
        ] {
            let event = AssetEvent {
                id: AssetEventId::new(id),
                asset_id: AssetId::new("SN-AGENT-1"),
                ts: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
                actor_id: actor,
                kind: AssetEventKind::PutAway { bin: "A-1".into() },
            };
            // The guard reads what came off the wire, so pin the wire
            // form too: the agent arrives as a bare `<mode>:<model>`.
            assert_eq!(serde_json::to_value(&event).unwrap()["actor_id"], wire);
            // Empty roster: any id the guard actually looks up 422s.
            let app = app_with(None, Arc::new(FakePeopleClient::new()));
            let resp = post_event_req(app, &event).await;
            assert_eq!(resp.status(), StatusCode::CREATED, "actor {wire}");
        }
    }

    /// The guard still bites for a human id that is not on the roster.
    #[tokio::test]
    async fn an_unknown_employee_actor_is_still_rejected() {
        let app = app_with(None, Arc::new(FakePeopleClient::new()));
        let event = AssetEvent {
            id: AssetEventId::new("evt-ghost"),
            asset_id: AssetId::new("SN-AGENT-2"),
            ts: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
            actor_id: boss_core::actor::ActorId::human("emp-ghost"),
            kind: AssetEventKind::PutAway { bin: "A-1".into() },
        };
        let resp = post_event_req(app, &event).await;
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn post_event_skips_gate_for_variants_without_taxonomy() {
        // A `PutAway` event carries no taxonomy field; even a
        // gate-to-empty registry must let it through.
        let classes = Arc::new(FakeClassesClient::with(vec![])) as Arc<dyn ClassesClient>;
        let app = app_with_classes(Some(classes));
        let event = AssetEvent {
            id: AssetEventId::new("evt-putaway"),
            asset_id: AssetId::new("SN-GATE-2"),
            ts: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
            actor_id: boss_core::actor::ActorId::human("emp-gate"),
            kind: AssetEventKind::PutAway { bin: "A-1".into() },
        };
        let resp = post_event_req(app, &event).await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    // ── Grant-shaped policy tests (backlog f922edea) ───────────────
    //
    // The deny-all test above passes whatever a door asks, so the
    // review of 6c0f6547 mutated the batch to ask Delete on invoice and
    // no test noticed. These grant one role exactly one question and
    // read which doors open.

    const TECH: &str = "field-tech";

    fn grant(rules: &[(Action, Resource, Scope)]) -> Arc<dyn PolicyClient> {
        let builder = rules
            .iter()
            .fold(boss_policy_client::FakePolicyClient::builder(), |b, r| {
                b.allow(TECH, r.0, r.1.clone(), r.2.clone())
            });
        Arc::new(builder.build())
    }

    async fn send_as_tech(app: Router, uri: &str, body: serde_json::Value) -> Response {
        let user = serde_json::json!({"id": "emp-gate", "role": TECH}).to_string();
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .header("x-boss-user", user)
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
    }

    /// (single-event door, batch door) statuses for a tech holding
    /// `rules`, each on a fresh store.
    async fn doors_under(rules: &[(Action, Resource, Scope)]) -> (StatusCode, StatusCode) {
        let event = received_event_with_source("evt-grant", "oem-new");
        let (app, _) = app_over(None, Arc::new(AlwaysExistsPeople), grant(rules));
        let single = send_as_tech(
            app,
            "/api/assets/events",
            serde_json::to_value(&event).unwrap(),
        )
        .await
        .status();
        let (app, _) = app_over(None, Arc::new(AlwaysExistsPeople), grant(rules));
        let batch = send_as_tech(
            app,
            "/api/assets/events/batch",
            serde_json::to_value(vec![event]).unwrap(),
        )
        .await
        .status();
        (single, batch)
    }

    #[tokio::test]
    async fn update_on_asset_opens_both_event_doors() {
        assert_eq!(
            doors_under(&[(Action::Update, Resource::asset(), Scope::All)]).await,
            (StatusCode::CREATED, StatusCode::OK)
        );
    }

    #[tokio::test]
    async fn another_verb_or_another_resource_opens_neither_event_door() {
        for rules in [
            vec![(Action::Update, Resource::invoice(), Scope::All)],
            vec![(Action::Delete, Resource::invoice(), Scope::All)],
            vec![(Action::Create, Resource::asset(), Scope::All)],
            vec![(Action::Delete, Resource::asset(), Scope::All)],
        ] {
            assert_eq!(
                doors_under(&rules).await,
                (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN),
                "{rules:?}"
            );
        }
    }

    /// No row predicate reads a grant's scope on these writes, so a
    /// grant narrower than `all` used to pass as `all`. Refused now.
    #[tokio::test]
    async fn update_on_asset_below_scope_all_opens_neither_event_door() {
        for scope in [Scope::Team, Scope::Self_, Scope::Territory] {
            assert_eq!(
                doors_under(&[(Action::Update, Resource::asset(), scope.clone())]).await,
                (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN),
                "{scope:?}"
            );
        }
    }

    /// A class registry that answers yes and counts every question.
    struct CountingClasses(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl ClassesClient for CountingClasses {
        async fn class_exists(
            &self,
            _class_ref: &ClassRef,
        ) -> Result<bool, boss_classes_client::ClassesClientError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(true)
        }
        async fn list_for_subject_kind(
            &self,
            _subject_kind: &str,
        ) -> Result<Vec<boss_core::primitives::Class>, boss_classes_client::ClassesClientError>
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![])
        }
    }

    /// Policy is asked before the class registry on both doors: a
    /// refused caller cannot fan out one registry call per event, nor
    /// read which codes are registered from 400-vs-403.
    #[tokio::test]
    async fn a_refused_caller_asks_the_class_registry_nothing() {
        let classes = Arc::new(CountingClasses(Default::default()));
        let events: Vec<AssetEvent> = (0..5)
            .map(|n| received_event_with_source(&format!("evt-fan-{n}"), "oem-new"))
            .collect();
        for (uri, body) in [
            (
                "/api/assets/events",
                serde_json::to_value(&events[0]).unwrap(),
            ),
            (
                "/api/assets/events/batch",
                serde_json::to_value(&events).unwrap(),
            ),
        ] {
            let (app, _) = app_over(
                Some(classes.clone() as Arc<dyn ClassesClient>),
                Arc::new(AlwaysExistsPeople),
                Arc::new(boss_policy_client::FakePolicyClient::deny_all()),
            );
            assert_eq!(
                send_as_tech(app, uri, body).await.status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            classes.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a refused caller must not reach the class registry"
        );
    }
}
