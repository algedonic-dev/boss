//! The asset Parts tables rebuild from their facts (backlog bf2ca00a).
//!
//! Since backlog d2bea664 the two Parts writes stage
//! `assets.software_config.upserted` and `assets.accessory.attached`,
//! each carrying the row as written — and nothing read them back, so a
//! log-rooted rebuild onto a fresh database (migrations, then the log)
//! came back with empty `asset_software_configs` and `asset_accessories`
//! although every write's fact was in the log: closure and determinism
//! both failed. `rebuild_parts` folds the log onto the tables.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use boss_assets::PgAssets;
use boss_assets::asset_parts::{asset_parts_router, rebuild_parts};
use boss_assets::port::AssetsRepository;
use boss_assets::types::{AssetEvent, AssetEventId, AssetEventKind, AssetId, IntakeSource};
use boss_core::port::EventBus;
use boss_core::publisher::DomainPublisher;
use boss_policy_client::{Action, FakePolicyClient, Resource, Scope};
use boss_testing::{RecordingEventBus, TestDb, TestRequest};
use chrono::NaiveDate;
use sqlx::PgPool;

const TECH: &str = "field-tech";
const SERIAL: &str = "SN-PARTS-REBUILD-1";

/// A database holding one asset for the Parts rows to reference — what
/// the `assets` step of rebuild-all leaves before this one runs.
async fn db_with_an_asset() -> TestDb {
    let db = TestDb::new().await;
    PgAssets::new(db.pool.clone())
        .append(AssetEvent {
            id: AssetEventId::new("evt-parts-rebuild-received"),
            asset_id: AssetId::new(SERIAL),
            ts: NaiveDate::from_ymd_opt(2026, 4, 1).unwrap(),
            actor_id: boss_core::actor::ActorId::human("emp-intake"),
            kind: AssetEventKind::Received {
                sku: None,
                source: IntakeSource::new("oem-new"),
                oem_serial: None,
            },
        })
        .await
        .expect("seed the asset");
    db
}

fn app(pool: PgPool) -> Router {
    let bus = RecordingEventBus::new();
    let publisher = DomainPublisher::new(bus as Arc<dyn EventBus>, "assets");
    let policy = Arc::new(
        FakePolicyClient::builder()
            .allow(TECH, Action::Update, Resource::asset(), Scope::All)
            .allow(TECH, Action::Read, Resource::asset(), Scope::All)
            .build(),
    );
    asset_parts_router(pool, publisher, policy)
}

async fn post(app: &Router, path: &str, body: serde_json::Value) -> StatusCode {
    TestRequest::post(format!("/api/assets/assets/{SERIAL}/{path}"))
        .as_user("emp-tech", TECH)
        .json(&body)
        .send(app)
        .await
        .status
}

/// Copy `from`'s staged Parts facts into `to`'s audit_log, in order —
/// where the relay would have put them, and what a log-rooted rebuild
/// reads.
async fn import_log(from: &PgPool, to: &PgPool) {
    type Row = (
        String,
        String,
        String,
        chrono::DateTime<chrono::Utc>,
        serde_json::Value,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT event_id::text, kind, source, timestamp, payload FROM event_outbox \
          WHERE kind LIKE 'assets.%' ORDER BY id",
    )
    .fetch_all(from)
    .await
    .expect("outbox reads");
    for (event_id, kind, source, ts, payload) in rows {
        sqlx::query(
            "INSERT INTO audit_log (event_id, kind, source, timestamp, payload) \
             VALUES ($1::uuid, $2, $3, $4, $5)",
        )
        .bind(event_id)
        .bind(kind)
        .bind(source)
        .bind(ts)
        .bind(payload)
        .execute(to)
        .await
        .expect("import");
    }
}

/// Every Parts row, as text, in a fixed order.
async fn parts(pool: &PgPool) -> Vec<String> {
    let configs: Vec<(String,)> = sqlx::query_as(
        "SELECT concat_ws('|', asset_id, firmware_version, modules::text, license_tier, \
                last_updated_on::text, updated_at::text) \
           FROM asset_software_configs ORDER BY asset_id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let accessories: Vec<(String,)> = sqlx::query_as(
        "SELECT concat_ws('|', id::text, asset_id, accessory_kind, serial, installed_on::text, \
                removed_on::text, notes) \
           FROM asset_accessories ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    configs
        .into_iter()
        .chain(accessories)
        .map(|(row,)| row)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_database_rebuilds_the_parts_the_log_recorded() {
    let live = db_with_an_asset().await;
    let live_app = app(live.pool.clone());
    for (path, body) in [
        (
            "software-config",
            serde_json::json!({"firmware_version": "2.3.0", "modules": ["a"], "license_tier": "standard"}),
        ),
        (
            "accessories",
            serde_json::json!({"accessory_kind": "transceiver", "serial": "TX-001", "installed_on": "2026-04-02"}),
        ),
        (
            "software-config",
            serde_json::json!({"firmware_version": "2.3.1", "modules": ["a", "b"], "license_tier": "pro", "last_updated_on": "2026-04-03"}),
        ),
        (
            "accessories",
            serde_json::json!({"accessory_kind": "fan", "notes": "spare"}),
        ),
    ] {
        assert!(post(&live_app, path, body).await.is_success());
    }
    let written = parts(&live.pool).await;
    assert_eq!(
        written.len(),
        3,
        "one config and two accessories: {written:?}"
    );

    // The epoch / DR path: migrations, the assets step, then the log.
    let fresh = db_with_an_asset().await;
    import_log(&live.pool, &fresh.pool).await;
    assert!(parts(&fresh.pool).await.is_empty());

    let first = rebuild_parts(&fresh.pool).await.expect("rebuild");
    assert_eq!(first.events_processed, 4);
    assert_eq!(
        parts(&fresh.pool).await,
        written,
        "the rebuilt rows are the rows the writes left, the later config winning"
    );

    // Idempotent: a second run writes the same rows.
    let second = rebuild_parts(&fresh.pool).await.expect("second rebuild");
    assert_eq!(second.events_processed, 4);
    assert_eq!(parts(&fresh.pool).await, written);

    // The id sequence moved past the replayed rows, so the next attach
    // on the rebuilt database takes a new id rather than colliding.
    let fresh_app = app(fresh.pool.clone());
    assert_eq!(
        post(
            &fresh_app,
            "accessories",
            serde_json::json!({"accessory_kind": "cable"}),
        )
        .await,
        StatusCode::CREATED
    );
    assert_eq!(parts(&fresh.pool).await.len(), 4);
}

/// A fact naming an asset the database does not hold fails the rebuild
/// and names the audit row, rather than dropping the fact.
#[tokio::test(flavor = "multi_thread")]
async fn a_fact_for_an_unknown_asset_fails_naming_its_audit_row() {
    let live = db_with_an_asset().await;
    assert!(
        post(
            &app(live.pool.clone()),
            "software-config",
            serde_json::json!({"firmware_version": "1.0.0"}),
        )
        .await
        .is_success()
    );
    let empty = TestDb::new().await;
    import_log(&live.pool, &empty.pool).await;
    let err = rebuild_parts(&empty.pool)
        .await
        .expect_err("the asset is missing");
    assert!(err.contains("audit_log"), "{err}");
    assert!(parts(&empty.pool).await.is_empty(), "rolled back");
}
