//! Check the whole resource ledger before any rebuild wipe. Current rows are
//! derived from immutable acquisition/release facts, never retained as a cache.
use std::collections::{BTreeMap, HashMap};

use boss_core::job::{Step, StepStatus};
use boss_events::replay::ReplayEvent;

#[cfg(test)]
mod legacy_pool_tests {
    #[test]
    fn legacy_model_pool_history_rebuilds_without_reauthoring() {
        for class in ["opus", "sol"] {
            let payload = serde_json::json!({
                "name": format!("model-slot:{class}"), "version": 2,
                "status": "active", "unit": "slot", "kind": "flow",
                "capacity": {"state": "configured", "amount": "2"},
                "models": ["historical-model"]
            });
            let pool: crate::pools::PoolSpec = serde_json::from_value(payload.clone()).unwrap();
            assert!(pool.validate().is_err(), "new authoring stays strict");
            let event = super::ReplayEvent {
                raw_payload: Some(payload.to_string()),
                audit_id: 1,
                event_id: uuid::Uuid::new_v4(),
                kind: "jobs.pool.published".into(),
                ts: chrono::Utc::now(),
                payload,
            };
            assert!(
                super::reconstruct(&[event]).is_ok(),
                "legacy {class} publish must replay"
            );
        }
    }
}

#[cfg(test)]
mod account_claim_tests {
    use super::{Effect, ReplayEvent, Step, StepStatus, flow, reconstruct};
    use boss_core::job::JobId;
    use serde_json::{Value, json};

    fn slot_ledger(mut token: Value, pool: &str, pool_shape: &str) -> Vec<ReplayEvent> {
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-02T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let publication = json!({
            "name": pool, "version": 1, "status": "active", "unit": "slot",
            "kind": "flow", "shape": pool_shape,
            "capacity": {"state": "configured", "amount": "4"}
        });
        let observed = [flow::Demand::flow(
            pool,
            1,
            flow::Amount::parse("1").unwrap(),
            flow::Capacity::Known(flow::Amount::parse("4").unwrap()),
            flow::Amount::zero(),
        )];
        let mut step = Step::new(JobId::new(), "task", "Building", 0).with_assignee("agent-test");
        step.status = StepStatus::Active;
        let facts = json!({
            "id": uuid::Uuid::new_v4(), "step_id": step.id, "job_id": step.job_id,
            "generation": 1, "holder": "agent-test",
            "workflow_kind": "agent-run", "workflow_version": 1,
            "allocations": flow::plan(&observed).unwrap(), "observed": observed,
            "claimed_at": at, "resolved_duration_ms": 1_000,
            "lease_until": at + chrono::Duration::milliseconds(2_000)
        });
        token
            .as_object_mut()
            .unwrap()
            .extend(facts.as_object().unwrap().clone());
        step.metadata[flow::TOKEN_KEY] = token.clone();
        let active = json!(step);
        step.status = StepStatus::Ready;
        step.assignee_id = None;
        let ready = json!(step);
        let event = |kind: &str, payload: Value, audit_id| ReplayEvent {
            raw_payload: None,
            audit_id,
            event_id: uuid::Uuid::new_v4(),
            kind: kind.into(),
            ts: at,
            payload,
        };
        let reserve = event(
            flow::RESERVED,
            json!({
                "_actor": "agent-test", "job_id": step.job_id, "step_id": step.id,
                "step": active, "claim": token
            }),
            3,
        );
        let mut cause = ready.clone();
        cause["_actor"] = "agent-test".into();
        let exit = event(crate::events::STEP_UPDATED, cause, 4);
        let release = event(
            flow::RELEASED,
            json!({
                "_actor": "agent-test", "job_id": step.job_id, "step_id": step.id,
                "step": ready, "claim": token, "cause_event_id": exit.event_id, "reason": "released"
            }),
            5,
        );
        vec![
            event(crate::pools::PUBLISHED, publication, 1),
            event(crate::events::STEP_UPDATED, active, 2),
            reserve,
            exit,
            release,
        ]
    }

    #[test]
    fn an_account_token_replays_its_exact_slot_then_releases_it() {
        let events = slot_ledger(
            json!({"version": 4, "account_pool": "account:test:one", "bill": {}}),
            "account:test:one",
            "capacity",
        );
        let rebuilt = reconstruct(&events).unwrap();
        for (event, active) in [(&events[2], true), (&events[4], false)] {
            let Effect::Claim(entry) = &rebuilt[&event.event_id] else {
                panic!("expected an acquisition effect");
            };
            assert_eq!(entry.active, active);
            assert_eq!(json!(entry.claim), event.payload["claim"]);
            assert_eq!(entry.claim.allocations[0].pool, "account:test:one");
            assert!(entry.obligations.is_empty());
        }
    }

    #[test]
    fn a_legacy_token_replays_with_the_same_canonical_bytes() {
        let events = slot_ledger(
            json!({"version": 3, "bill": {"model": "sol"}}),
            "robots:sol",
            "capacity",
        );
        let rebuilt = reconstruct(&events).unwrap();
        for event in [&events[2], &events[4]] {
            let Effect::Claim(entry) = &rebuilt[&event.event_id] else {
                panic!("expected a legacy acquisition effect");
            };
            let read = serde_json::to_value(&entry.claim).unwrap();
            assert_eq!(
                serde_json::to_vec(&read).unwrap(),
                serde_json::to_vec(&event.payload["claim"]).unwrap()
            );
            assert!(read.get("account_pool").is_none());
        }
    }

    #[test]
    fn account_token_refuses_missing_wrong_dual_legacy_and_non_capacity_edges() {
        for (token, pool, shape) in [
            (
                json!({"version": 4, "bill": {}}),
                "account:test:one",
                "capacity",
            ),
            (
                json!({"version": 4, "account_pool": "account:test:two", "bill": {}}),
                "account:test:one",
                "capacity",
            ),
            (
                json!({"version": 4, "account_pool": "account:test:one", "bill": {"model": "sol"}}),
                "account:test:one",
                "capacity",
            ),
            (
                json!({"version": 3, "account_pool": "account:test:one", "bill": {}}),
                "account:test:one",
                "capacity",
            ),
            (
                json!({"version": 3, "account_pool": null, "bill": {"model": "sol"}}),
                "robots:sol",
                "capacity",
            ),
            (
                json!({"version": 4, "account_pool": "account:test:one", "bill": {}}),
                "account:test:one",
                "rate",
            ),
            (
                json!({"version": 4, "account_pool": "account::one", "bill": {}}),
                "account::one",
                "capacity",
            ),
            (
                json!({"version": 5, "account_pool": "account:test:one", "bill": {}}),
                "account:test:one",
                "capacity",
            ),
        ] {
            assert!(
                reconstruct(&slot_ledger(token.clone(), pool, shape)).is_err(),
                "{token} {shape}"
            );
        }
    }
}
use serde_json::Value;

use crate::flow_resources::{self as flow, Amount, Capacity, Claim};
use crate::pools::{PoolCapacity, PoolKind, PoolShape, PoolSpec};
use crate::resource_leases::{self as leases, IdentityBinding, StockObligation};

#[derive(Clone)]
pub(crate) struct Entry {
    pub claim: Claim,
    pub active: bool,
    pub obligations: Vec<StockObligation>,
    /// The row's `lease_until` as live leaves it: a reservation's frozen
    /// deadline, and on a release or expiry the LIVE one, because the live
    /// exit and expiry set only `active=false` and keep a renewed deadline
    /// (review 7d105f3f F2).
    pub lease_until: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone)]
pub(crate) enum Effect {
    Claim(Entry),
    Binding(IdentityBinding, uuid::Uuid),
    Returned(StockObligation),
    /// A live lease's deadline moved by its run's progress (4b7a304d D1).
    Renewed(uuid::Uuid, chrono::DateTime<chrono::Utc>),
}

fn held(
    rows: &BTreeMap<uuid::Uuid, Entry>,
    obligations: &BTreeMap<(uuid::Uuid, String), StockObligation>,
    pool: &str,
) -> Result<Amount, String> {
    Amount::sum(
        rows.values()
            .filter(|row| row.active)
            .flat_map(|row| &row.claim.allocations)
            .filter(|allocation| allocation.pool == pool)
            .map(|row| &row.amount)
            .chain(
                obligations
                    .values()
                    .filter(|o| o.allocation.pool == pool && o.returned_by.is_none())
                    .map(|o| &o.allocation.amount),
            ),
    )
}

pub(crate) fn reconstruct(events: &[ReplayEvent]) -> Result<HashMap<uuid::Uuid, Effect>, String> {
    let causes: HashMap<_, _> = events.iter().map(|event| (event.event_id, event)).collect();
    let mut originals: HashMap<uuid::Uuid, &ReplayEvent> = HashMap::new();
    let mut rows: BTreeMap<uuid::Uuid, Entry> = BTreeMap::new();
    let mut pools: BTreeMap<String, PoolSpec> = BTreeMap::new();
    let mut versions = BTreeMap::new();
    let mut identities: BTreeMap<uuid::Uuid, IdentityBinding> = BTreeMap::new();
    let mut obligations: BTreeMap<(uuid::Uuid, String), StockObligation> = BTreeMap::new();
    let mut returned_evidence = std::collections::BTreeSet::new();
    // Each active lease's live deadline, where a renewal moved it past the
    // claim's frozen one (design 4b7a304d D1).
    let mut renewed: BTreeMap<uuid::Uuid, chrono::DateTime<chrono::Utc>> = BTreeMap::new();
    let mut states: BTreeMap<uuid::Uuid, Step> = BTreeMap::new();
    let mut checked = HashMap::new();
    for event in events {
        if let Some(original) = originals.insert(event.event_id, event) {
            if original != event {
                return Err("one event identity carries different resource facts".into());
            }
            continue;
        }
        if matches!(
            event.kind.as_str(),
            crate::events::STEP_CREATED | crate::events::STEP_UPDATED
        ) {
            if let Ok(step) = serde_json::from_value::<Step>(event.payload.clone()) {
                states.insert(*step.id.inner().as_uuid(), step);
            }
            continue;
        }
        if event.kind == "jobs.pool.published" {
            let pool:PoolSpec=match event.raw_payload.as_deref() {
                Some(raw)=>crate::resource_history::pool(raw)?,
                None=>serde_json::from_value(event.payload.clone()).map_err(|error|format!("historical pool original raw amount unavailable; strict decode refused: {error}"))?,
            };
            pool.validate_history().map_err(|error| error.to_string())?;
            if let Some(previous) = pools.get(&pool.name)
                && (pool.version < previous.version
                    || pool.version == previous.version && pool != *previous)
            {
                return Err("resource pool version changed during replay".into());
            }
            versions.insert((pool.name.clone(), pool.version), pool.clone());
            pools.insert(pool.name.clone(), pool);
            continue;
        }
        if matches!(
            event.kind.as_str(),
            leases::IDENTITY_BOUND
                | leases::LEASE_EXPIRED
                | leases::LEASE_RENEWED
                | leases::STOCK_RETURNED
        ) {
            if event
                .payload
                .get("_actor")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err("resource lifecycle fact lacks attribution".into());
            }
            if event.kind == leases::STOCK_RETURNED {
                let after: StockObligation =
                    serde_json::from_value(event.payload["obligation"].clone())
                        .map_err(|e| e.to_string())?;
                let evidence: uuid::Uuid =
                    serde_json::from_value(event.payload["evidence"].clone())
                        .map_err(|e| e.to_string())?;
                let key = (after.claim.id, after.allocation.pool.clone());
                let before = obligations
                    .get(&key)
                    .ok_or("stock return has no outstanding obligation")?;
                let mut expected = before.clone();
                expected.returned_by = Some(evidence);
                if before.returned_by.is_some()
                    || before.identity.is_none()
                    || after != expected
                    || evidence.is_nil()
                    || !returned_evidence.insert(evidence)
                    || event.payload["job_id"] != serde_json::json!(after.claim.job_id)
                    || event.payload["step_id"] != serde_json::json!(after.claim.step_id)
                {
                    return Err(
                        "stock return changed its identity/amount/contract or reused evidence"
                            .into(),
                    );
                }
                obligations.insert(key, after.clone());
                checked.insert(event.event_id, Effect::Returned(after));
                continue;
            }
            let claim: Claim = serde_json::from_value(event.payload["claim"].clone())
                .map_err(|e| e.to_string())?;
            claim.validate()?;
            let previous = rows
                .get(claim.step_id.inner().as_uuid())
                .ok_or("resource lifecycle fact lacks its acquisition")?;
            if !previous.active
                || previous.claim != claim
                || event.payload["job_id"] != serde_json::json!(claim.job_id)
                || event.payload["step_id"] != serde_json::json!(claim.step_id)
            {
                return Err("resource lifecycle fact changed its current acquisition".into());
            }
            if event.kind == leases::IDENTITY_BOUND {
                let binding: IdentityBinding =
                    serde_json::from_value(event.payload["binding"].clone())
                        .map_err(|e| e.to_string())?;
                let observed: chrono::DateTime<chrono::Utc> =
                    serde_json::from_value(event.payload["observed_at"].clone())
                        .map_err(|e| e.to_string())?;
                if observed.timestamp_micros() != event.ts.timestamp_micros() {
                    return Err("binding clock differs from its audit timestamp".into());
                }
                leases::validate_binding(&claim, true, &claim.holder, &binding, observed)
                    .map_err(|e| e.to_string())?;
                if identities.insert(claim.id, binding.clone()).is_some() {
                    return Err("resource acquisition was bound twice".into());
                }
                checked.insert(
                    event.event_id,
                    Effect::Binding(binding, *claim.step_id.inner().as_uuid()),
                );
                continue;
            }
            let observed: chrono::DateTime<chrono::Utc> =
                serde_json::from_value(event.payload["observed_at"].clone())
                    .map_err(|e| e.to_string())?;
            let step = *claim.step_id.inner().as_uuid();
            if event.kind == leases::LEASE_RENEWED {
                let progress_at: chrono::DateTime<chrono::Utc> =
                    serde_json::from_value(event.payload["progress_at"].clone())
                        .map_err(|e| e.to_string())?;
                let until: chrono::DateTime<chrono::Utc> =
                    serde_json::from_value(event.payload["lease_until"].clone())
                        .map_err(|e| e.to_string())?;
                if observed.timestamp_micros() != event.ts.timestamp_micros()
                    || leases::live_deadline(&claim, renewed.get(&step).copied())
                        .is_none_or(|live| live > observed)
                {
                    return Err("resource renewal precedes its live deadline".into());
                }
                leases::validate_renewal(&claim, progress_at, until, observed)?;
                renewed.insert(step, until);
                checked.insert(event.event_id, Effect::Renewed(step, until));
                continue;
            }
            if leases::live_deadline(&claim, renewed.get(&step).copied())
                .is_none_or(|until| until > observed)
                || observed.timestamp_micros() != event.ts.timestamp_micros()
            {
                return Err("resource expiry predates its live deadline".into());
            }
            let expected = leases::obligations_for(
                &claim,
                identities.get(&claim.id).map(|b| b.identity.clone()),
                &versions.values().cloned().collect::<Vec<_>>(),
            )
            .map_err(|e| e.to_string())?;
            let recorded: Vec<StockObligation> =
                serde_json::from_value(event.payload["stock_obligations"].clone())
                    .map_err(|e| e.to_string())?;
            if expected != recorded {
                return Err("resource expiry did not conserve its physical stock".into());
            }
            for o in &recorded {
                if obligations
                    .insert((claim.id, o.allocation.pool.clone()), o.clone())
                    .is_some()
                {
                    return Err("stock obligation was created twice".into());
                }
            }
            let entry = Entry {
                lease_until: leases::live_deadline(&claim, renewed.remove(&step)),
                claim,
                active: false,
                obligations: recorded,
            };
            rows.insert(*entry.claim.step_id.inner().as_uuid(), entry.clone());
            checked.insert(event.event_id, Effect::Claim(entry));
            continue;
        }
        if !matches!(event.kind.as_str(), flow::RESERVED | flow::RELEASED) {
            continue;
        }
        let claim: Claim = serde_json::from_value(event.payload["claim"].clone())
            .map_err(|error| error.to_string())?;
        claim.validate()?;
        let step: Step = serde_json::from_value(event.payload["step"].clone())
            .map_err(|error| error.to_string())?;
        if event
            .payload
            .get("_actor")
            .and_then(Value::as_str)
            .is_none()
            || event.payload["job_id"] != serde_json::json!(claim.job_id)
            || event.payload["step_id"] != serde_json::json!(claim.step_id)
            || step.job_id != claim.job_id
            || step.id != claim.step_id
            || step.metadata.get(flow::TOKEN_KEY) != Some(&serde_json::json!(claim))
        {
            return Err("resource fact identity, actor, step or acquisition differs".into());
        }
        let active = event.kind == flow::RESERVED;
        let mut new_obligations = Vec::new();
        if active {
            // audit_log.ts is PostgreSQL microseconds; canonical claim and
            // observation fields retain the original clock's finer precision.
            if claim.version >= 2
                && claim.claimed_at.map(|at| at.timestamp_micros())
                    != Some(event.ts.timestamp_micros())
            {
                return Err("resource lease claim clock differs from its original fact".into());
            }
            if states.get(step.id.inner().as_uuid()) != Some(&step)
                || step.status != StepStatus::Active
                || step.assignee_id.as_deref() != Some(&claim.holder)
            {
                return Err("resource reservation lacks its exact active state fact".into());
            }
            let generation = match rows.get(step.id.inner().as_uuid()) {
                Some(previous) if previous.active => {
                    return Err("a second reservation replaced an active acquisition".into());
                }
                Some(previous) => previous
                    .claim
                    .generation
                    .checked_add(1)
                    .ok_or("resource generation overflow")?,
                None => 1,
            };
            if claim.generation != generation {
                return Err("resource generation is not the next acquisition".into());
            }
            for observed in &claim.observed {
                if observed.held != held(&rows, &obligations, &observed.pool)? {
                    return Err(
                        "resource decision held amount differs from prior immutable allocations"
                            .into(),
                    );
                }
                if observed.amount.is_zero() {
                    continue;
                }
                let pool = pools
                    .get(&observed.pool)
                    .ok_or("resource reservation lacks its published pool fact")?;
                if claim.account_pool.as_deref() == Some(observed.pool.as_str())
                    && (pool.kind != PoolKind::Flow
                        || pool.shape != Some(PoolShape::Capacity)
                        || pool.unit != "slot")
                {
                    return Err("account slot requires its published capacity pool".into());
                }
                let capacity = match &pool.capacity {
                    PoolCapacity::Unknown {} => Capacity::Unknown,
                    PoolCapacity::Configured { amount } => Capacity::Known(amount.amount()?),
                };
                if pool.status != crate::registry::WorkflowStatus::Active
                    || pool.version != observed.version
                    || capacity != observed.capacity
                    || (pool.kind == PoolKind::Stock) != observed.stock
                {
                    return Err("resource decision differs from its published pool version".into());
                }
            }
        } else {
            let previous = rows
                .get(step.id.inner().as_uuid())
                .ok_or("release has no prior acquisition")?;
            if !previous.active || previous.claim != claim {
                return Err("release changed an acquisition generation or holder".into());
            }
            let cause_id: uuid::Uuid =
                serde_json::from_value(event.payload["cause_event_id"].clone())
                    .map_err(|error| error.to_string())?;
            let cause = causes
                .get(&cause_id)
                .ok_or("resource release lost its state cause")?;
            if cause.ts != event.ts || cause.payload.get("_actor") != event.payload.get("_actor") {
                return Err("resource release provenance differs from its state cause".into());
            }
            match event.payload["reason"].as_str() {
                Some("job-cancelled")
                    if cause.kind == crate::events::JOB_UPDATED
                        && cause.payload["id"] == serde_json::json!(claim.job_id)
                        && cause.payload["status"] == "cancelled" => {}
                Some("job-closed")
                    if cause.kind == crate::events::JOB_UPDATED
                        && cause.payload["id"] == serde_json::json!(claim.job_id)
                        && cause.payload["status"] == "closed" => {}
                Some(reason)
                    if cause.kind == crate::events::STEP_UPDATED
                        && serde_json::from_value::<Step>(cause.payload.clone())
                            .is_ok_and(|actual| actual == step)
                        && match reason {
                            "completed" => step.status == StepStatus::Completed,
                            "skipped" => step.status == StepStatus::Skipped,
                            "released" => step.status != StepStatus::Active,
                            _ => false,
                        } => {}
                _ => return Err("resource release does not conserve its actual state cause".into()),
            }
            let expected = leases::obligations_for(
                &claim,
                identities.get(&claim.id).map(|b| b.identity.clone()),
                &versions.values().cloned().collect::<Vec<_>>(),
            )
            .map_err(|e| e.to_string())?;
            new_obligations = serde_json::from_value(
                event
                    .payload
                    .get("stock_obligations")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!([])),
            )
            .map_err(|e| e.to_string())?;
            if expected != new_obligations {
                return Err("resource exit did not conserve its physical stock".into());
            }
            for o in &new_obligations {
                if obligations
                    .insert((claim.id, o.allocation.pool.clone()), o.clone())
                    .is_some()
                {
                    return Err("stock obligation was created twice".into());
                }
            }
        }
        // A new generation starts from its own frozen lease: an earlier
        // claim's renewal is not this one's. A release keeps the deadline
        // its claim held when it ended, as the live exit leaves the row.
        let renewal = renewed.remove(step.id.inner().as_uuid());
        let entry = Entry {
            lease_until: if active {
                claim.lease_until
            } else {
                leases::live_deadline(&claim, renewal)
            },
            claim,
            active,
            obligations: new_obligations,
        };
        rows.insert(*step.id.inner().as_uuid(), entry.clone());
        checked.insert(event.event_id, Effect::Claim(entry));
    }
    Ok(checked)
}

pub(crate) async fn restore_flow_ledger_in_tx(
    conn: &mut sqlx::PgConnection,
    effect: &Effect,
) -> Result<(), String> {
    let entry = match effect {
        Effect::Claim(entry) => entry,
        Effect::Binding(binding, step) => {
            sqlx::query(
                "INSERT INTO resource_identity_bindings(acquisition,step_id,body) VALUES($1,$2,$3)",
            )
            .bind(binding.acquisition)
            .bind(step)
            .bind(serde_json::json!(binding))
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            return Ok(());
        }
        Effect::Returned(o) => {
            sqlx::query("UPDATE resource_stock_obligations SET returned_by=$3,body=$4 WHERE acquisition=$1 AND pool=$2").bind(o.claim.id).bind(&o.allocation.pool).bind(o.returned_by).bind(serde_json::json!(o)).execute(&mut *conn).await.map_err(|e|e.to_string())?;
            return Ok(());
        }
        Effect::Renewed(step, until) => {
            sqlx::query(
                "UPDATE step_resource_claims SET lease_until=$2 WHERE step_id=$1 AND active",
            )
            .bind(step)
            .bind(until)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
            return Ok(());
        }
    };
    let claim = &entry.claim;
    sqlx::query("INSERT INTO step_resource_claims(step_id,job_id,generation,holder,active,body,lease_until) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(step_id) DO UPDATE SET job_id=EXCLUDED.job_id,generation=EXCLUDED.generation,holder=EXCLUDED.holder,active=EXCLUDED.active,body=EXCLUDED.body,lease_until=EXCLUDED.lease_until")
        .bind(*claim.step_id.inner().as_uuid()).bind(*claim.job_id.inner().as_uuid()).bind(claim.generation).bind(&claim.holder).bind(entry.active).bind(serde_json::json!(claim)).bind(entry.lease_until).execute(&mut *conn).await.map_err(|error|error.to_string())?;
    sqlx::query("DELETE FROM step_resource_allocations WHERE step_id=$1")
        .bind(*claim.step_id.inner().as_uuid())
        .execute(&mut *conn)
        .await
        .map_err(|error| error.to_string())?;
    if entry.active {
        for allocation in &claim.allocations {
            sqlx::query("INSERT INTO step_resource_allocations(step_id,pool,amount) VALUES($1,$2,$3::numeric)")
            .bind(*claim.step_id.inner().as_uuid()).bind(&allocation.pool).bind(allocation.amount.to_string()).execute(&mut *conn).await.map_err(|error|error.to_string())?;
        }
    }
    crate::resource_leases_pg::store_stock_obligations_in_tx(conn, &entry.obligations, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}
