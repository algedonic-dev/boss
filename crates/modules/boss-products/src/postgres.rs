//! Postgres adapter for `ProductsRepository`.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::delta;
use crate::port::{
    InventoryDeltaResult, ProductsError, ProductsRepository, applied_elsewhere, refuse_nul,
    refuse_nul_in_product, unregistered,
};
use crate::types::{JeRecorded, Product, ProductInventory};

pub struct PgProducts {
    pool: PgPool,
}

impl PgProducts {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The answer to a produce or consume whose `source_id` was applied
    /// by another delivery: the row as it stands, and no GL move. The
    /// caller has dropped its transaction, so nothing it wrote remains.
    async fn already_applied(
        &self,
        sku: &str,
        location_id: &str,
        source_id: &str,
    ) -> Result<InventoryDeltaResult, ProductsError> {
        let inventory = self
            .inventory_for(sku)
            .await?
            .into_iter()
            .find(|r| r.location_id == location_id)
            .ok_or_else(|| applied_elsewhere(sku, location_id, source_id))?;
        Ok(InventoryDeltaResult {
            inventory,
            gl_move: None,
        })
    }
}

#[async_trait]
impl ProductsRepository for PgProducts {
    async fn append_sku_version(
        &self,
        row: &crate::sku::SkuVersion,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<bool, ProductsError> {
        crate::sku::validate(row)?;
        let payload =
            serde_json::to_value(row).map_err(|e| ProductsError::Storage(e.to_string()))?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        // The unique key arbitrates simultaneous appends. A losing
        // statement reads again after the winner commits, distinguishing
        // an identical redelivery from a conflicting version. No separate
        // unchecked read decides whether this transaction may insert.
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO product_sku_versions (sku, version, data, created_at) \
             SELECT $1, $2, $3, $4 WHERE $2::BIGINT::NUMERIC = \
             (SELECT COALESCE(MAX(version), 0)::NUMERIC + 1 FROM product_sku_versions WHERE sku = $1) \
             ON CONFLICT (sku, version) DO NOTHING RETURNING version",
        ).bind(&row.sku).bind(row.version).bind(&payload).bind(stamp.timestamp)
            .fetch_optional(&mut *tx).await.map_err(|e| ProductsError::Storage(e.to_string()))?.is_some();
        if !inserted {
            let old = sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT data FROM product_sku_versions WHERE sku = $1 AND version = $2",
            )
            .bind(&row.sku)
            .bind(row.version)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
            return if old.as_ref() == Some(&payload) {
                Ok(false)
            } else {
                Err(crate::sku::conflict(row))
            };
        }
        boss_subject_kinds::subjects::record_subject_in_tx(
            &mut tx,
            "product",
            &row.sku,
            Some(&row.name),
        )
        .await
        .map_err(ProductsError::Storage)?;
        let event = stamp.event(crate::events::SKU_VERSION_APPENDED, crate::sku::fact(row));
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(true)
    }

    async fn sku_versions(&self) -> Result<Vec<crate::sku::SkuVersion>, ProductsError> {
        let rows = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT data FROM product_sku_versions ORDER BY sku COLLATE \"C\", version",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        rows.into_iter()
            .map(|data| {
                serde_json::from_value(data)
                    .map_err(|e| ProductsError::Storage(format!("invalid SKU version: {e}")))
            })
            .collect()
    }

    async fn list_products(&self, active_only: bool) -> Result<Vec<Product>, ProductsError> {
        // Byte order of SKU, as the double: the database's locale put
        // `suite-ab` before `suite-B` (backlog be459ab9, found by the
        // adapters-agree suite; the class is 2987fb2d's).
        let rows: Vec<ProductRow> = if active_only {
            sqlx::query_as(
                "SELECT sku, name, product_kind, package_unit, description, metadata, active \
                 FROM products WHERE active = TRUE ORDER BY sku COLLATE \"C\"",
            )
            .fetch_all(&self.pool)
            .await
        } else {
            sqlx::query_as(
                "SELECT sku, name, product_kind, package_unit, description, metadata, active \
                 FROM products ORDER BY sku COLLATE \"C\"",
            )
            .fetch_all(&self.pool)
            .await
        }
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn get_product(&self, sku: &str) -> Result<Option<Product>, ProductsError> {
        // No stored SKU can hold a NUL byte, and binding one is an
        // encoding error Postgres answers as a 500 — so it is the miss
        // it is (backlog be459ab9, found by the adapters-agree suite).
        if sku.contains('\0') {
            return Ok(None);
        }
        let row: Option<ProductRow> = sqlx::query_as(
            "SELECT sku, name, product_kind, package_unit, description, metadata, active \
             FROM products WHERE sku = $1",
        )
        .bind(sku)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(row.map(Into::into))
    }

    async fn upsert_product(
        &self,
        product: &Product,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), ProductsError> {
        refuse_nul_in_product(product)?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        // Identity write-through (subject-model R1, Q1).
        boss_subject_kinds::subjects::record_subject_in_tx(
            &mut tx,
            "product",
            &product.sku,
            Some(&product.name),
        )
        .await
        .map_err(ProductsError::Storage)?;
        // Timestamps bind the stamp's instant (= the event's
        // audit_log.timestamp) instead of falling to the column
        // DEFAULT NOW() — the rebuilder binds ev.ts for the same
        // columns, so live and replayed rows agree byte-for-byte.
        sqlx::query(
            "INSERT INTO products (sku, name, product_kind, package_unit, description, metadata, active, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
             ON CONFLICT (sku) DO UPDATE SET \
                name = EXCLUDED.name, \
                product_kind = EXCLUDED.product_kind, \
                package_unit = EXCLUDED.package_unit, \
                description = EXCLUDED.description, \
                metadata = EXCLUDED.metadata, \
                active = EXCLUDED.active, \
                updated_at = EXCLUDED.updated_at",
        )
        .bind(&product.sku)
        .bind(&product.name)
        .bind(&product.product_kind)
        .bind(&product.package_unit)
        .bind(&product.description)
        .bind(&product.metadata)
        .bind(product.active)
        .bind(stamp.timestamp)
        .execute(&mut *tx)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        // OUTBOX (phase 2): the upsert event records with the row.
        let event = stamp.event(
            crate::events::PRODUCT_UPSERTED,
            serde_json::to_value(product).unwrap_or_default(),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(ProductsError::Storage)?;
        tx.commit()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn inventory_for(&self, sku: &str) -> Result<Vec<ProductInventory>, ProductsError> {
        // A NUL-keyed read is a miss, and the rows are in byte order of
        // location, as the double's (backlog be459ab9).
        if sku.contains('\0') {
            return Ok(Vec::new());
        }
        let rows: Vec<InventoryRow> = sqlx::query_as(
            "SELECT product_sku, location_id, on_hand, reserved, \
                    value_cents, production_cost_cents, updated_at \
             FROM finished_product_inventory WHERE product_sku = $1 \
             ORDER BY location_id COLLATE \"C\"",
        )
        .bind(sku)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn upsert_inventory(
        &self,
        row: &ProductInventory,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<(), ProductsError> {
        refuse_nul(&[
            ("product_sku", &row.product_sku),
            ("location_id", &row.location_id),
        ])?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        // updated_at = stamp.timestamp (the event's recorded instant),
        // not NOW() — the rebuilder binds ev.ts for the same column.
        // RETURNING the stored row: the fact carries what the write
        // produced (derived cost, the instant to the microsecond), not
        // what the caller sent (backlog 797b6168).
        let stored: InventoryRow = sqlx::query_as(
            "INSERT INTO finished_product_inventory \
                (product_sku, location_id, on_hand, reserved, value_cents, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (product_sku, location_id) DO UPDATE SET \
                on_hand = EXCLUDED.on_hand, \
                reserved = EXCLUDED.reserved, \
                value_cents = EXCLUDED.value_cents, \
                updated_at = EXCLUDED.updated_at \
             RETURNING product_sku, location_id, on_hand, reserved, \
                       value_cents, production_cost_cents, updated_at",
        )
        .bind(&row.product_sku)
        .bind(&row.location_id)
        .bind(row.on_hand)
        .bind(row.reserved)
        .bind(row.value_cents)
        .bind(stamp.timestamp)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| write_err(e, &row.product_sku))?;
        // OUTBOX (phase 2): the inventory event records with the row.
        let event = stamp.event(
            crate::events::PRODUCT_INVENTORY_UPSERTED,
            delta::inventory_upserted(&stored.into()),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(ProductsError::Storage)?;
        tx.commit()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(())
    }

    async fn record_inventory_je(
        &self,
        total_cost_cents: i64,
        debit_account: &str,
        credit_account: &str,
        memo: &str,
        source_table: &str,
        source_id: &str,
        happened_on: chrono::NaiveDate,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<JeRecorded, ProductsError> {
        if total_cost_cents <= 0 {
            return Err(ProductsError::Invalid(
                "total_cost_cents must be positive".to_string(),
            ));
        }
        refuse_nul(&[
            ("debit_account", debit_account),
            ("credit_account", credit_account),
            ("memo", memo),
            ("source_table", source_table),
            ("source_id", source_id),
        ])?;
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;

        // source_table folded in like the ledger movement endpoints do:
        // the emitted event must let rebuild reproduce the original
        // provenance tag (payload-authoritative source_table).
        let payload = delta::je_payload(
            total_cost_cents,
            debit_account,
            credit_account,
            memo,
            source_table,
            source_id,
            happened_on,
        );

        let inserted = insert_fact(
            &mut tx,
            "finance.inventory.transferred",
            happened_on,
            &payload,
            source_table,
            source_id,
        )
        .await?;

        // Read back the canonical fact_id so the journal entry posts
        // against the right row even if the INSERT was a no-op on the
        // ON CONFLICT path (rebuild replay / brewery_data_seed's
        // external opening-FG-JE call colliding with this atomic
        // post).
        let (fact_id,): (uuid::Uuid,) = sqlx::query_as(
            "SELECT id FROM financial_facts \
             WHERE kind = $1 AND source_table = $2 AND source_id = $3",
        )
        .bind("finance.inventory.transferred")
        .bind(source_table)
        .bind(source_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;

        // OUTBOX (phase 2): the event records ONLY when THIS call
        // inserted the fact — emit-once-on-`inserted`, structural in
        // the fact's own transaction (the HTTP handler used to gate
        // this on the returned bool).
        if inserted {
            let event = stamp.event(crate::events::LEDGER_INVENTORY_TRANSFERRED, payload.clone());
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(ProductsError::Storage)?;
        }

        tx.commit()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(JeRecorded {
            fact_id,
            inserted,
            payload,
        })
    }

    async fn produce(
        &self,
        sku: &str,
        location_id: &str,
        qty: i32,
        total_cost_cents: Option<i64>,
        now: chrono::DateTime<chrono::Utc>,
        source_id: String,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<InventoryDeltaResult, ProductsError> {
        if qty <= 0 {
            return Err(ProductsError::Invalid(format!(
                "produce qty must be positive, got {qty}"
            )));
        }
        refuse_nul(&[
            ("sku", sku),
            ("location_id", location_id),
            ("source_id", &source_id),
        ])?;
        // One tx wraps: (1) on_hand increment + the EXACT line total
        // landing on value_cents, (2) the matching
        // `finance.inventory.transferred` financial_fact sized at the
        // same total (DR 1320 FG / CR 1310 WIP) when the caller
        // supplies a cost. The caller passes a line TOTAL, not a unit
        // cost — the WIP drain allocated exact largest-remainder
        // shares, and posting them un-rounded is what retires the
        // ~qty/2-cents-per-line residual (#73). Model B's WIP→FG
        // half-step lands atomically with the physical move.
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;

        // updated_at binds the stamp's instant on both arms — the
        // `products.inventory.upserted` event this write emits is
        // replayed with ev.ts (= stamp.timestamp) in the same column,
        // so live and rebuilt rows agree byte-for-byte.
        let row: InventoryRow = match total_cost_cents {
            Some(total) if total > 0 => sqlx::query_as(
                "INSERT INTO finished_product_inventory \
                    (product_sku, location_id, on_hand, reserved, value_cents, updated_at) \
                 VALUES ($1, $2, $3, 0, $4, $5) \
                 ON CONFLICT (product_sku, location_id) DO UPDATE SET \
                    on_hand = finished_product_inventory.on_hand + EXCLUDED.on_hand, \
                    value_cents = finished_product_inventory.value_cents \
                                  + EXCLUDED.value_cents, \
                    updated_at = EXCLUDED.updated_at \
                 RETURNING product_sku, location_id, on_hand, reserved, \
                           value_cents, production_cost_cents, updated_at",
            )
            .bind(sku)
            .bind(location_id)
            .bind(qty)
            .bind(total)
            .bind(stamp.timestamp),
            _ => sqlx::query_as(
                "INSERT INTO finished_product_inventory \
                    (product_sku, location_id, on_hand, reserved, updated_at) \
                 VALUES ($1, $2, $3, 0, $4) \
                 ON CONFLICT (product_sku, location_id) DO UPDATE SET \
                    on_hand = finished_product_inventory.on_hand + EXCLUDED.on_hand, \
                    updated_at = EXCLUDED.updated_at \
                 RETURNING product_sku, location_id, on_hand, reserved, \
                           value_cents, production_cost_cents, updated_at",
            )
            .bind(sku)
            .bind(location_id)
            .bind(qty)
            .bind(stamp.timestamp),
        }
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| write_err(e, sku))?;

        // Idempotency guard — `on_hand += qty` is relative, so a
        // redelivered produce (at-least-once delivery) would double-count.
        // The WIP→FG fact is the proof-of-application; if it already
        // exists, undo the units added above and return the current row
        // unchanged. Sound for cost-bearing produces (the only ones that
        // write a fact); the brewery always derives a cost, so this
        // covers it. It runs AFTER the upsert because the upsert is what
        // takes the row's lock, and the only thing that does for a
        // product's first produce, which has no row to SELECT ... FOR
        // UPDATE: read before the lock, two deliveries of one source_id
        // at the same instant both found no fact and both added the
        // units (backlog 35bc4209; boss-inventory's was 33af9e59).
        if fact_exists(
            &mut tx,
            delta::TRANSFER_FACT,
            delta::PRODUCE_SOURCE,
            &source_id,
        )
        .await?
        {
            drop(tx);
            return self.already_applied(sku, location_id, &source_id).await;
        }

        // WIP→FG cost transfer, only when the caller knew the
        // standard cost per unit. When unit_cost_cents is None, FG
        // gets the units but the GL doesn't move — same shape as
        // a manual on_hand correction without a cost basis.
        let gl_move = if let Some(total) = total_cost_cents
            && total > 0
        {
            // The one WIP→FG move both adapters answer (delta.rs).
            let gl = delta::produced_move(sku, location_id, qty, total, now, source_id);
            // The insert waits for another delivery's uncommitted fact.
            // Not inserted = that delivery applied the move at another
            // location at this instant, so each held its own row and the
            // guard saw no fact. Undo this one.
            if !insert_fact(
                &mut tx,
                delta::TRANSFER_FACT,
                gl.happened_on,
                &gl.payload,
                delta::PRODUCE_SOURCE,
                &gl.source_id,
            )
            .await?
            {
                drop(tx);
                return self.already_applied(sku, location_id, &gl.source_id).await;
            }
            Some(gl)
        } else {
            None
        };

        // OUTBOX (phase 2): the post-delta inventory row + (when the
        // GL moved) the produced fact payload record in THIS tx. The
        // idempotency guard above means a redelivered produce never
        // reaches here — no duplicate events, same as no duplicate
        // on_hand.
        let inventory: ProductInventory = row.into();
        let event = stamp.event(
            crate::events::PRODUCT_INVENTORY_UPSERTED,
            delta::inventory_upserted(&inventory),
        );
        boss_events::outbox::record_event_in_tx(&mut tx, &event)
            .await
            .map_err(ProductsError::Storage)?;
        if let Some(gl) = &gl_move {
            let event = stamp.event(crate::events::PRODUCT_PRODUCED, gl.payload.clone());
            boss_events::outbox::record_event_in_tx(&mut tx, &event)
                .await
                .map_err(ProductsError::Storage)?;
        }

        tx.commit()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;
        Ok(InventoryDeltaResult { inventory, gl_move })
    }

    async fn consume(
        &self,
        sku: &str,
        location_id: &str,
        qty: i32,
        revenue_category: Option<&str>,
        now: chrono::DateTime<chrono::Utc>,
        source_id: String,
        stamp: &boss_core::publisher::EventStamp,
    ) -> Result<InventoryDeltaResult, ProductsError> {
        if qty <= 0 {
            return Err(ProductsError::Invalid(format!(
                "consume qty must be positive, got {qty}"
            )));
        }
        refuse_nul(&[
            ("sku", sku),
            ("location_id", location_id),
            ("source_id", &source_id),
            ("revenue_category", revenue_category.unwrap_or("")),
        ])?;
        // One tx wraps: (1) the proportional value drain + on_hand
        // decrement, (2) the matching `finance.cogs.recognized` JE
        // sized at exactly the drained value (DR 5100 COGS / CR 1320
        // FG). Every finished keg leaving inventory traces back to a
        // real COGS recognition at the cost it was produced at — now
        // to the cent: the drain is round(value × qty / on_hand) with
        // the final unit taking the remainder, so zero on_hand forces
        // zero value and balance(1320) == Σ value_cents holds by
        // construction.
        // Tag the payload with `revenue_category` when supplied so
        // the finance margin rollups can sum COGS by category
        // directly instead of pro-rating against the period revenue
        // mix.
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| ProductsError::Storage(e.to_string()))?;

        // Read under lock FIRST, then run the guard, as in produce: read
        // before the lock, two deliveries of one source_id at the same
        // instant both took the units, against one COGS fact (backlog
        // 35bc4209).
        let before: Option<(i32, i64)> = sqlx::query_as(
            "SELECT on_hand, value_cents FROM finished_product_inventory \
             WHERE product_sku = $1 AND location_id = $2 FOR UPDATE",
        )
        .bind(sku)
        .bind(location_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;

        // Idempotency guard — `on_hand -= qty` is relative, so a
        // redelivered consume would double-decrement (and could spuriously
        // fail the `on_hand >= qty` check once stock has fallen). The COGS
        // fact is the proof-of-application; if it exists, return the
        // current row unchanged. Sound for cost-bearing consumes (those
        // that write a fact); a zero-production-cost FG row (early starter
        // inventory with no basis) writes none and isn't guarded — no GL
        // impact, and the seeded brewery costs its opening FG.
        if fact_exists(&mut tx, delta::COGS_FACT, delta::CONSUME_SOURCE, &source_id).await? {
            drop(tx);
            return self.already_applied(sku, location_id, &source_id).await;
        }

        // Compute the exact drain once, from the row read under lock.
        let drained_cents = match before {
            Some((on_hand_before, value_before)) if on_hand_before >= qty => {
                delta::drained_cents(on_hand_before, value_before, qty)
            }
            _ => {
                drop(tx);
                return Err(ProductsError::Invalid(format!(
                    "consume failed: row missing or on_hand < {qty} for {sku} @ {location_id}"
                )));
            }
        };
        // updated_at = stamp.timestamp: same instant the emitted
        // `products.inventory.upserted` event records, same instant
        // the rebuilder binds at replay.
        let updated: Option<InventoryRow> = sqlx::query_as(
            "UPDATE finished_product_inventory \
                SET on_hand = on_hand - $3, \
                    value_cents = value_cents - $4, \
                    updated_at = $5 \
              WHERE product_sku = $1 AND location_id = $2 \
              RETURNING product_sku, location_id, on_hand, reserved, \
                        value_cents, production_cost_cents, updated_at",
        )
        .bind(sku)
        .bind(location_id)
        .bind(qty)
        .bind(drained_cents)
        .bind(stamp.timestamp)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ProductsError::Storage(e.to_string()))?;
        match updated {
            Some(row) => {
                // COGS recognition. Skip when the drain is zero — the
                // FG row was seeded without a cost basis (the
                // early-day starter inventory case). The on_hand still
                // moved so the physical-side story is intact; books
                // absorb the gap until the next produce lands value.
                let total_cost = drained_cents;
                let gl_move = if total_cost > 0 {
                    // The one COGS move both adapters answer (delta.rs).
                    let gl = delta::consumed_move(
                        sku,
                        location_id,
                        qty,
                        total_cost,
                        revenue_category,
                        now,
                        source_id,
                    );
                    // Not inserted = the same delivery applied at another
                    // location at this instant (the invoice handler picks
                    // the fullest row each time), so each held its own row
                    // and the guard saw no fact. Undo this one.
                    if !insert_fact(
                        &mut tx,
                        delta::COGS_FACT,
                        gl.happened_on,
                        &gl.payload,
                        delta::CONSUME_SOURCE,
                        &gl.source_id,
                    )
                    .await?
                    {
                        drop(tx);
                        return self.already_applied(sku, location_id, &gl.source_id).await;
                    }
                    Some(gl)
                } else {
                    None
                };
                // OUTBOX (phase 2): post-delta row + (on a GL move)
                // the consumed fact payload, in THIS tx. The
                // idempotency guard above keeps redeliveries from
                // reaching here — no duplicate events.
                let inventory: ProductInventory = row.into();
                let event = stamp.event(
                    crate::events::PRODUCT_INVENTORY_UPSERTED,
                    delta::inventory_upserted(&inventory),
                );
                boss_events::outbox::record_event_in_tx(&mut tx, &event)
                    .await
                    .map_err(ProductsError::Storage)?;
                if let Some(gl) = &gl_move {
                    let event = stamp.event(crate::events::PRODUCT_CONSUMED, gl.payload.clone());
                    boss_events::outbox::record_event_in_tx(&mut tx, &event)
                        .await
                        .map_err(ProductsError::Storage)?;
                }
                tx.commit()
                    .await
                    .map_err(|e| ProductsError::Storage(e.to_string()))?;
                Ok(InventoryDeltaResult { inventory, gl_move })
            }
            None => Err(ProductsError::Invalid(format!(
                "consume failed: row missing or on_hand < {qty} for {sku} @ {location_id}"
            ))),
        }
    }
}

/// A write's error, with the foreign key to `products(sku)` read as
/// the refusal it is: an inventory row for a SKU nobody registered.
/// Until the adapters-agree suite (backlog be459ab9) it was `Storage`,
/// a 500, while the double stored the row.
fn write_err(e: sqlx::Error, sku: &str) -> ProductsError {
    let fk = e
        .as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "23503");
    if fk {
        unregistered(sku)
    } else {
        ProductsError::Storage(e.to_string())
    }
}

/// Does a financial_fact with this natural key already exist? The
/// produce/consume idempotency guard: the fact a mutation writes is its
/// proof-of-application, so an existing fact means a redelivered
/// step-effect already applied the relative `on_hand ± qty`.
async fn fact_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: &str,
    source_table: &str,
    source_id: &str,
) -> Result<bool, ProductsError> {
    let row: Option<(uuid::Uuid,)> = sqlx::query_as(
        "SELECT id FROM financial_facts \
         WHERE kind = $1 AND source_table = $2 AND source_id = $3",
    )
    .bind(kind)
    .bind(source_table)
    .bind(source_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| ProductsError::Storage(e.to_string()))?;
    Ok(row.is_some())
}

/// Insert a `financial_facts` row in the given tx + project it
/// via the ledger's posting rules. Mirrors
/// `boss-inventory::postgres::insert_fact` — same idempotency
/// shape (unique on `(kind, source_table, source_id)`), same
/// post-fact-in-tx hand-off.
async fn insert_fact(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: &'static str,
    happened_on: chrono::NaiveDate,
    payload: &serde_json::Value,
    source_table: &str,
    source_id: &str,
) -> Result<bool, ProductsError> {
    let recorded = boss_ledger::record_fact_in_tx(
        tx,
        boss_ledger::FactWrite {
            kind,
            happened_on,
            payload,
            source_table: Some(source_table),
            source_id: Some(source_id),
            created_by: "products",
        },
    )
    .await
    .map_err(|e| ProductsError::Storage(e.to_string()))?;

    let fact_ref = boss_ledger::FactRef {
        id: recorded.id,
        kind,
        happened_on,
        payload,
    };
    boss_ledger::post_fact_in_tx(tx, &fact_ref)
        .await
        .map_err(|e| ProductsError::Storage(format!("ledger post failed: {e}")))?;
    Ok(recorded.inserted)
}

#[derive(sqlx::FromRow)]
struct ProductRow {
    sku: String,
    name: String,
    product_kind: String,
    package_unit: String,
    description: Option<String>,
    metadata: serde_json::Value,
    active: bool,
}

impl From<ProductRow> for Product {
    fn from(r: ProductRow) -> Self {
        Self {
            sku: r.sku,
            name: r.name,
            product_kind: r.product_kind,
            package_unit: r.package_unit,
            description: r.description,
            metadata: r.metadata,
            active: r.active,
        }
    }
}

#[derive(sqlx::FromRow)]
struct InventoryRow {
    product_sku: String,
    location_id: String,
    on_hand: i32,
    reserved: i32,
    value_cents: i64,
    production_cost_cents: i64,
    updated_at: DateTime<Utc>,
}

impl From<InventoryRow> for ProductInventory {
    fn from(r: InventoryRow) -> Self {
        Self {
            product_sku: r.product_sku,
            location_id: r.location_id,
            on_hand: r.on_hand,
            reserved: r.reserved,
            value_cents: r.value_cents,
            production_cost_cents: r.production_cost_cents,
            updated_at: Some(r.updated_at),
        }
    }
}
