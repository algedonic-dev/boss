//! cda177ef: derive both asset router GET rosters, then exercise their
//! real handlers. An ungranted reader must neither fetch data nor
//! subscribe to the asset stream. Private PostgreSQL fixtures cover the
//! Parts router; the main router uses the actual in-memory adapter.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::response::Response;
use boss_assets::InMemoryAssets;
use boss_assets::asset_parts::asset_parts_router;
use boss_assets::http::{AssetsApiState, InsightsClients, router};
use boss_assets::port::{AssetsError, AssetsRepository};
use boss_assets::sse::SseHub;
use boss_assets::types::{
    AssetCurrentState, AssetEvent, AssetEventId, AssetEventKind, AssetId, AssetsSummary,
    IntakeSource,
};
use boss_catalog_client::{CatalogClient, CatalogClientError, CatalogModelSummary, SparePart};
use boss_core::event::Event;
use boss_core::publisher::DomainPublisher;
use boss_inventory_client::{InventoryClient, InventoryClientError, PartStockLevel};
use boss_people_client::AlwaysExistsPeople;
use boss_policy_client::{
    Action, Decision, FakePolicyClient, PolicyClient, PolicyClientError, Predicate, Resource,
    Scope, User,
};
use boss_testing::{RecordingEventBus, TestDb};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use http_body_util::BodyExt;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

const ASSET: &str = "asset-read-a";
const OTHER: &str = "asset-read-b";
const ACCOUNT: &str = "account-read-fixture";
const SKU: &str = "asset-read-model";
const PRIVATE: &str = "private-asset-fixture-value";
const READER: &str = "asset-reader";
const STREAM: &str = "/api/assets/events/stream";
// Existing sessionless liveness surface, not an asset data exception.
const PUBLIC: &[(&str, &str)] = &[("/api/assets/health", "existing machine-gate liveness")];

fn source(path: &str) -> String {
    std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

fn router_gets(path: &str, signature: &str) -> BTreeSet<String> {
    let src = source(path);
    let start = src.find(signature).expect("router signature");
    let rest = &src[start..];
    let end = rest.find("\n}\n").expect("router closes");
    let mut rest = &rest[..end];
    let mut paths = BTreeSet::new();
    while let Some(at) = rest.find(".route(") {
        rest = &rest[at + ".route(".len()..];
        let literal = rest
            .trim_start()
            .strip_prefix('"')
            .expect("literal route path");
        let close = literal.find('"').unwrap();
        let path = &literal[..close];
        let tail = &literal[close + 1..];
        let mut depth = 1;
        let end = tail
            .char_indices()
            .find_map(|(i, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                (depth == 0).then_some(i)
            })
            .expect("route closes");
        if tail[..end].match_indices("get(").any(|(i, _)| {
            tail[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        }) {
            paths.insert(path.to_string());
        }
        rest = &tail[end..];
    }
    assert!(!paths.is_empty(), "{path}: no routes derived");
    paths
}

fn all_gets() -> BTreeSet<String> {
    let binary = source("src/bin/boss_assets_api.rs");
    assert!(binary.contains("router(state).merge(parts_app)"));
    assert!(binary.contains("asset_parts_router(pool.clone(), publisher, policy.clone())"));
    let mut paths = router_gets("src/http.rs", "pub fn router<");
    paths.extend(router_gets(
        "src/asset_parts.rs",
        "pub fn asset_parts_router(",
    ));
    paths
}

fn concrete(path: &str) -> String {
    path.replace("{asset_id}", ASSET)
        .replace("{account_id}", ACCOUNT)
        .replace("{sku}", SKU)
}

fn session(role: &str) -> String {
    serde_json::json!({"id":"asset-reader-fixture", "role":role, "access_tier":"user",
        "territory_account_ids":[ACCOUNT], "direct_report_ids":[], "department":"operations"})
    .to_string()
}

fn guest() -> String {
    serde_json::json!({"id":boss_core::roles::GUEST_EMAIL,
        "role":boss_core::roles::VISITOR_ROLE, "access_tier":"user"})
    .to_string()
}

fn defaults() -> FakePolicyClient {
    boss_policy_client::defaults::default_rules()
        .into_iter()
        .fold(FakePolicyClient::builder(), |b, r| {
            b.allow(r.role, r.action, r.resource, r.scope)
        })
        .build()
}

struct PolicyWitness {
    inner: Option<FakePolicyClient>,
    asks: AtomicUsize,
}

#[async_trait]
impl PolicyClient for PolicyWitness {
    async fn check(
        &self,
        user: &User,
        action: Action,
        resource: Resource,
    ) -> Result<Decision, PolicyClientError> {
        self.asks.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            (action, resource.clone()),
            (Action::Read, Resource::asset())
        );
        match &self.inner {
            Some(inner) => inner.check(user, action, resource).await,
            None => Err(PolicyClientError::Unreachable(
                "private-policy-detail".into(),
            )),
        }
    }
    async fn scope_predicate(&self, _: &User, _: Resource) -> Result<Predicate, PolicyClientError> {
        panic!("these handlers have no implemented scoped row predicate")
    }
}

// A witness around the actual adapter, not canned read answers.
struct AssetsWitness {
    inner: InMemoryAssets,
    reads: Arc<AtomicUsize>,
}

#[async_trait]
impl AssetsRepository for AssetsWitness {
    async fn append(&self, e: AssetEvent) -> Result<(), AssetsError> {
        self.inner.append(e).await
    }
    async fn record(&self, e: AssetEvent, at: DateTime<Utc>) -> Result<(), AssetsError> {
        self.inner.record(e, at).await
    }
    async fn events_for(&self, id: &AssetId) -> Result<Vec<AssetEvent>, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.events_for(id).await
    }
    async fn current_state(&self, id: &AssetId) -> Result<Option<AssetCurrentState>, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.current_state(id).await
    }
    async fn all_asset_ids(&self) -> Result<Vec<AssetId>, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.all_asset_ids().await
    }
    async fn list_asset_ids(
        &self,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<AssetId>, i64), AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.list_asset_ids(limit, offset).await
    }
    async fn list_assets(
        &self,
        limit: i64,
        offset: i64,
        account: Option<&str>,
    ) -> Result<(Vec<AssetCurrentState>, i64), AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.list_assets(limit, offset, account).await
    }
    async fn open_ticket_count_for_account(&self, id: &str) -> Result<u64, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.open_ticket_count_for_account(id).await
    }
    async fn active_asset_count_for_sku(&self, sku: &str) -> Result<u64, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.active_asset_count_for_sku(sku).await
    }
    async fn assets_summary(&self, today: NaiveDate) -> Result<AssetsSummary, AssetsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.assets_summary(today).await
    }
}

struct CatalogWitness(Arc<AtomicUsize>);
#[async_trait]
impl CatalogClient for CatalogWitness {
    async fn model_summary_by_sku(
        &self,
        sku: &str,
    ) -> Result<Option<CatalogModelSummary>, CatalogClientError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Some(CatalogModelSummary {
            sku: sku.into(),
            name: PRIVATE.into(),
            manufacturer: "fixture".into(),
            failure_modes: vec![],
            spare_parts: vec![SparePart {
                part_sku: "fixture-part".into(),
                name: PRIVATE.into(),
                lead_time_days: 1,
                high_usage: true,
            }],
        }))
    }
}
struct InventoryWitness(Arc<AtomicUsize>);
#[async_trait]
impl InventoryClient for InventoryWitness {
    async fn parts_stock_by_skus(
        &self,
        _: &User,
        _: &[String],
    ) -> Result<Vec<PartStockLevel>, InventoryClientError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
    }
}

struct Fixture {
    app: Router,
    reads: Arc<AtomicUsize>,
    hub: SseHub,
    _db: TestDb,
}

async fn fixture(policy: Arc<dyn PolicyClient>) -> Fixture {
    let day = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
    let event = |id: &str, asset: &str, kind: AssetEventKind| AssetEvent {
        id: AssetEventId::new(id),
        asset_id: AssetId::new(asset),
        ts: day,
        actor_id: boss_core::actor::ActorId::automation("asset-fixture"),
        kind,
    };
    let events = vec![
        event(
            "a-1",
            ASSET,
            AssetEventKind::Received {
                sku: Some(SKU.into()),
                source: IntakeSource::new("fixture"),
                oem_serial: Some(PRIVATE.into()),
            },
        ),
        event(
            "a-2",
            ASSET,
            AssetEventKind::Installed {
                holder_kind: "account".into(),
                holder_id: ACCOUNT.into(),
            },
        ),
        event(
            "a-3",
            ASSET,
            AssetEventKind::ServiceJobOpened {
                job_id: "fixture-job".into(),
                summary: PRIVATE.into(),
            },
        ),
        event(
            "b-1",
            OTHER,
            AssetEventKind::Registered {
                oem_serial: Some(PRIVATE.into()),
            },
        ),
    ];
    let reads = Arc::new(AtomicUsize::new(0));
    let assets = Arc::new(AssetsWitness {
        inner: InMemoryAssets::with_events(events).unwrap(),
        reads: reads.clone(),
    });
    let bus = RecordingEventBus::new();
    let hub = SseHub::new();
    let app = router(AssetsApiState {
        assets,
        bus: bus.clone(),
        people_client: Arc::new(AlwaysExistsPeople),
        classes_client: None,
        hub: hub.clone(),
        policy: policy.clone(),
        insights_clients: Some(InsightsClients {
            catalog: Arc::new(CatalogWitness(reads.clone())),
            inventory: Arc::new(InventoryWitness(reads.clone())),
        }),
        clock: Arc::new(boss_clock_client::WallClockClient),
    });
    let db = TestDb::new().await;
    boss_assets::PgAssets::new(db.pool.clone())
        .append(event(
            "parts-1",
            ASSET,
            AssetEventKind::Registered { oem_serial: None },
        ))
        .await
        .unwrap();
    // Seed through the fixture pool, so the counted pool measures only
    // handler acquisitions, including the Parts router's raw SQL reads.
    sqlx::query("INSERT INTO asset_software_configs (asset_id,firmware_version,modules,license_tier) VALUES ($1,$2,'[]'::jsonb,'fixture')")
        .bind(ASSET).bind(PRIVATE).execute(&db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO asset_accessories (asset_id,accessory_kind,serial) VALUES ($1,'fixture',$2)",
    )
    .bind(ASSET)
    .bind(PRIVATE)
    .execute(&db.pool)
    .await
    .unwrap();
    let counter = reads.clone();
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .before_acquire(move |_, _| {
            let counter = counter.clone();
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            })
        })
        .connect(&db.url())
        .await
        .unwrap();
    let publisher = DomainPublisher::new(bus, "assets");
    let app = app.merge(asset_parts_router(pool, publisher, policy));
    Fixture {
        app,
        reads,
        hub,
        _db: db,
    }
}

async fn response(app: &Router, path: &str, user: Option<&str>) -> Response {
    let mut request = Request::builder().uri(path);
    if let Some(user) = user {
        request = request.header("x-boss-user", user);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(
        axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

fn private_routes() -> Vec<String> {
    let routes = all_gets();
    for (path, reason) in PUBLIC {
        assert!(routes.contains(*path) && !reason.is_empty());
    }
    routes
        .into_iter()
        .filter(|p| !PUBLIC.iter().any(|(public, _)| p == public))
        .collect()
}

#[test]
fn the_asset_get_cohort_covers_both_routers() {
    assert_eq!(all_gets().len(), 12);
    assert_eq!(private_routes().len(), 11);
}

#[tokio::test]
async fn every_asset_get_refuses_ungranted_callers_before_data_access() {
    let mut failures = Vec::new();
    for inner in [defaults(), FakePolicyClient::deny_all()] {
        let policy = Arc::new(PolicyWitness {
            inner: Some(inner),
            asks: AtomicUsize::new(0),
        });
        let f = fixture(policy.clone()).await;
        let guest = guest();
        let ungranted = session("ungranted-role");
        for user in [None, Some(guest.as_str()), Some(ungranted.as_str())] {
            for route in private_routes() {
                let before = f.reads.load(Ordering::SeqCst);
                let asked = policy.asks.load(Ordering::SeqCst);
                let answer = response(&f.app, &concrete(&route), user).await;
                let status = answer.status();
                // A pre-fix stream must not block the RED by consuming
                // its unbounded body. Its successful status is the leak.
                let text = if route == STREAM && status.is_success() {
                    drop(answer);
                    String::new()
                } else {
                    body(answer).await
                };
                if status != StatusCode::FORBIDDEN
                    || f.reads.load(Ordering::SeqCst) != before
                    || policy.asks.load(Ordering::SeqCst) != asked + 1
                    || text.contains(PRIVATE)
                {
                    failures.push(format!(
                        "{route}: status={status}, data_reads={}, asks={}, body={text}",
                        f.reads.load(Ordering::SeqCst) - before,
                        policy.asks.load(Ordering::SeqCst) - asked
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} unguarded asset reads:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[tokio::test]
async fn unsupported_scopes_refuse_explicitly_without_fetching_or_false_empty() {
    for scope in [
        Scope::Self_,
        Scope::Team,
        Scope::Territory,
        Scope::Department("operations".into()),
        Scope::None,
    ] {
        let policy = Arc::new(PolicyWitness {
            inner: Some(
                FakePolicyClient::builder()
                    .allow(READER, Action::Read, Resource::asset(), scope.clone())
                    .build(),
            ),
            asks: AtomicUsize::new(0),
        });
        let f = fixture(policy).await;
        for route in private_routes() {
            let answer = response(&f.app, &concrete(&route), Some(&session(READER))).await;
            assert_eq!(answer.status(), StatusCode::FORBIDDEN, "{scope:?} {route}");
            let text = body(answer).await;
            assert!(!text.contains(PRIVATE), "{text}");
            if scope == Scope::None {
                assert!(text.contains("denied"), "{text}");
            } else {
                assert!(text.contains("scope all"), "{text}");
            }
        }
        assert_eq!(f.reads.load(Ordering::SeqCst), 0, "{scope:?} fetched data");
    }
}

#[tokio::test]
async fn unavailable_policy_refuses_before_any_data_access() {
    let f = fixture(Arc::new(PolicyWitness {
        inner: None,
        asks: AtomicUsize::new(0),
    }))
    .await;
    for route in private_routes() {
        let answer = response(&f.app, &concrete(&route), Some(&session(READER))).await;
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE, "{route}");
        assert_eq!(answer.headers()["retry-after"], "5");
        assert_eq!(body(answer).await, "policy-unreachable");
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn read_on_asset_at_all_preserves_rows_queries_details_and_parts() {
    for role in [READER, "platform-admin", "audit-readonly"] {
        let policy = if role == READER {
            FakePolicyClient::builder()
                .allow(READER, Action::Read, Resource::asset(), Scope::All)
                .build()
        } else {
            defaults()
        };
        let f = fixture(Arc::new(policy)).await;
        for route in private_routes().into_iter().filter(|r| r != STREAM) {
            let answer = response(&f.app, &concrete(&route), Some(&session(role))).await;
            assert_eq!(
                answer.status(),
                StatusCode::OK,
                "{role} {route}: {}",
                body(answer).await
            );
        }
        let answer = response(
            &f.app,
            &format!("/api/assets?account_id={ACCOUNT}&limit=1&offset=0"),
            Some(&session(role)),
        )
        .await;
        let page: serde_json::Value = serde_json::from_str(&body(answer).await).unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["limit"], 1);
        assert_eq!(page["offset"], 0);
        assert_eq!(page["data"][0]["asset_id"], ASSET);
        let answer = response(
            &f.app,
            &format!("/api/assets/{ASSET}"),
            Some(&session(role)),
        )
        .await;
        let detail: serde_json::Value = serde_json::from_str(&body(answer).await).unwrap();
        assert_eq!(detail["events"].as_array().unwrap().len(), 3);
        assert_eq!(detail["current_state"]["oem_serial"], PRIVATE);
        assert_eq!(
            response(&f.app, "/api/assets/no-such-fixture", Some(&session(role)))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}

fn stream_event() -> Event {
    Event::new(
        "assets",
        "asset.received",
        serde_json::json!({"private":PRIVATE}),
        Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap(),
    )
}

#[tokio::test]
async fn a_basic_guest_reads_assets_when_its_role_is_explicitly_granted_read_at_all() {
    let f = fixture(Arc::new(
        FakePolicyClient::builder()
            .allow(
                boss_core::roles::VISITOR_ROLE,
                Action::Read,
                Resource::asset(),
                Scope::All,
            )
            .build(),
    ))
    .await;
    for route in private_routes() {
        let answer = response(&f.app, &concrete(&route), Some(&guest())).await;
        assert_eq!(answer.status(), StatusCode::OK, "{route}");
    }
}

#[tokio::test]
async fn denied_stream_never_subscribes_while_an_all_grant_receives_events() {
    let f = fixture(Arc::new(FakePolicyClient::deny_all())).await;
    let answer = response(&f.app, STREAM, Some(&guest())).await;
    assert_eq!(
        f.hub.publish(stream_event()),
        0,
        "refused caller subscribed"
    );
    assert_eq!(answer.status(), StatusCode::FORBIDDEN);
    let f = fixture(Arc::new(
        FakePolicyClient::builder()
            .allow(READER, Action::Read, Resource::asset(), Scope::All)
            .build(),
    ))
    .await;
    let answer = response(&f.app, STREAM, Some(&session(READER))).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(answer.headers()["content-type"], "text/event-stream");
    assert_eq!(f.hub.publish(stream_event()), 1);
    let mut stream = answer.into_body();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), stream.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = std::str::from_utf8(frame.data_ref().unwrap()).unwrap();
    assert!(
        text.contains("asset.received") && text.contains(PRIVATE),
        "{text}"
    );
}

#[tokio::test]
async fn existing_health_stays_public_without_policy_or_data_reads() {
    let policy = Arc::new(PolicyWitness {
        inner: None,
        asks: AtomicUsize::new(0),
    });
    let f = fixture(policy.clone()).await;
    let answer = response(&f.app, "/api/assets/health", None).await;
    assert_eq!(answer.status(), StatusCode::OK);
    assert_eq!(policy.asks.load(Ordering::SeqCst), 0);
    assert_eq!(f.reads.load(Ordering::SeqCst), 0);
}
