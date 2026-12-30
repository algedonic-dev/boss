//! Joined FLOW ledger operations. Caller owns the step lock and transaction.
use crate::{
    flow_resources::{self as flow, Amount, Capacity, Claim, Demand, Refusal},
    pools::{PoolCapacity, PoolKind, PoolSpec},
    port::JobsError,
    registry::WorkflowSpec,
};
use boss_core::{
    job::{Step, StepStatus},
    publisher::EventStamp,
};
use boss_events::statement_budget::{StatementBudget, refresh};
use serde_json::{Value, json};

fn storage(e: impl std::fmt::Display) -> JobsError {
    JobsError::Storage(e.to_string())
}

/// A bounded, read-only snapshot of the SAME tables and quantities the claim
/// transaction reads. No row locks, registry writes or claim decisions occur.
pub(crate) async fn occupancy(
    pool: &sqlx::PgPool,
    station: Option<&str>,
    lease_budget: crate::resource_leases_pg::LeaseBudget,
) -> Result<crate::resource_occupancy::Reading, JobsError> {
    use crate::resource_occupancy::{self as reading, storage};
    use std::collections::{BTreeMap, BTreeSet};
    let deadline = lease_budget.deadline();
    let budget = Some(StatementBudget::until(deadline));
    tokio::time::timeout_at(deadline, async {
        let mut tx = pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY").execute(&mut *tx).await.map_err(storage)?;
        // Count and size BEFORE fetching bodies. All observations stay in this
        // transaction, so concurrent reserve/release cannot tear the totals.
        for source in [
            "SELECT c.* FROM step_resource_claims c WHERE c.active",
            "SELECT a.* FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) WHERE c.active",
            "SELECT o.* FROM resource_stock_obligations o WHERE returned_by IS NULL",
            "SELECT p.* FROM resource_pools p WHERE status='active'",
            "SELECT s.* FROM stations s WHERE status='active'",
            "SELECT s.id,s.metadata FROM steps s WHERE s.id IN (SELECT step_id FROM step_resource_claims WHERE active)",
        ] {
            refresh(&mut tx, budget).await.map_err(storage)?;
            let query = format!("SELECT count(*)::bigint, COALESCE(sum(octet_length(to_jsonb(r)::text)),0)::bigint FROM ({source}) r");
            let (count, bytes): (i64, i64) = sqlx::query_as(&query).fetch_one(&mut *tx).await.map_err(storage)?;
            if count > reading::MAX_ROWS as i64 || bytes > reading::MAX_BYTES as i64 {
                return Err(storage(format!("snapshot has {count} rows/{bytes} bytes beyond budget; no partial total")));
            }
        }
        refresh(&mut tx, budget).await.map_err(storage)?;
        let bodies: Vec<Value> = sqlx::query_scalar("SELECT body FROM step_resource_claims WHERE active ORDER BY step_id").fetch_all(&mut *tx).await.map_err(storage)?;
        let claims: Vec<Claim> = bodies.into_iter().map(|v| serde_json::from_value(v).map_err(storage)).collect::<Result<_, _>>()?;
        refresh(&mut tx, budget).await.map_err(storage)?;
        let bodies: Vec<Value> = sqlx::query_scalar("SELECT body FROM resource_stock_obligations WHERE returned_by IS NULL ORDER BY acquisition,pool").fetch_all(&mut *tx).await.map_err(storage)?;
        let obligations: Vec<crate::resource_leases::StockObligation> = bodies.into_iter().map(|v| serde_json::from_value(v).map_err(storage)).collect::<Result<_, _>>()?;
        refresh(&mut tx, budget).await.map_err(storage)?;
        let bodies: Vec<sqlx::types::Json<Box<serde_json::value::RawValue>>> = sqlx::query_scalar("SELECT spec || jsonb_build_object('status',status) FROM resource_pools WHERE status='active' ORDER BY name").fetch_all(&mut *tx).await.map_err(storage)?;
        let declarations: Vec<PoolSpec> = bodies.into_iter().map(|raw| crate::resource_history::pool(raw.0.get()).map_err(storage)).collect::<Result<_, _>>()?;
        refresh(&mut tx, budget).await.map_err(storage)?;
        let stations = crate::stations::active_station_rows_in(&mut *tx).await.map_err(storage)?;
        refresh(&mut tx, budget).await.map_err(storage)?;
        let metadata: Vec<(uuid::Uuid, Value)> = sqlx::query_as("SELECT s.id,s.metadata FROM steps s WHERE s.id IN (SELECT step_id FROM step_resource_claims WHERE active)").fetch_all(&mut *tx).await.map_err(storage)?;
        let metadata: BTreeMap<_, _> = metadata.into_iter().map(|(id, m)| (id.to_string(), m)).collect();
        refresh(&mut tx, budget).await.map_err(storage)?;
        let allocation_pools: Vec<String> = sqlx::query_scalar("SELECT DISTINCT a.pool FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) WHERE c.active UNION SELECT pool FROM resource_stock_obligations WHERE returned_by IS NULL").fetch_all(&mut *tx).await.map_err(storage)?;
        let names: BTreeSet<_> = declarations.iter().map(|p| p.name.clone())
            .chain(claims.iter().flat_map(|c| c.allocations.iter().map(|a| a.pool.clone())))
            .chain(obligations.iter().map(|o| o.allocation.pool.clone())).chain(allocation_pools).collect();
        reading::check_rows(names.len())?;
        let mut quantities = BTreeMap::new();
        for name in names {
            quantities.insert(name.clone(), (held_in(&mut tx, &name, budget).await?, draws_in(&mut tx, &name, budget).await?));
        }
        let claims = claims.into_iter().map(|c| { let m = metadata.get(&c.step_id.to_string()); reading::holder(c, m) }).collect();
        let result = reading::assemble("read-only-repeatable-read; claim-ledger-and-registries-in-one-database", boss_clock_client::wall_now(), declarations, &stations, station, claims, obligations, quantities)?;
        // Read-only: there is no effect to commit or infer after a lost read.
        tx.rollback().await.map_err(storage)?;
        Ok(result)
    }).await.map_err(|_| storage("snapshot deadline exceeded; no partial total"))?
}

pub(crate) async fn finish_write<T>(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    outcome: Result<T, JobsError>,
    label: &str,
) -> Result<T, JobsError> {
    match outcome {
        Ok(written) => tx.commit().await.map(|()| written).map_err(|error| {
            storage(format!(
                "{label} COMMIT acknowledgement failed; effect uncertain: {error}"
            ))
        }),
        Err(original) => match tx.rollback().await {
            Ok(()) => Err(original),
            Err(rollback) => Err(storage(format!(
                "{original}; {label} rollback acknowledgement failed: {rollback}"
            ))),
        },
    }
}

/// What every active claim and unreturned stock obligation holds of
/// `pool`, read in the caller's transaction.
async fn held_in(
    tx: &mut sqlx::PgConnection,
    pool: &str,
    budget: Option<StatementBudget>,
) -> Result<Amount, JobsError> {
    refresh(tx, budget).await.map_err(storage)?;
    let held:String=sqlx::query_scalar("SELECT COALESCE(SUM(amount),0)::text FROM (SELECT a.amount FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) WHERE a.pool=$1 AND c.active UNION ALL SELECT amount FROM resource_stock_obligations WHERE pool=$1 AND returned_by IS NULL) held")
        .bind(pool).fetch_one(&mut *tx).await.map_err(storage)?;
    Amount::parse(&held).map_err(storage)
}

/// Every running draw on `pool`, at the station each stands at
/// ([`Claim::drawn_at`]): the active claims and the unreturned stock
/// obligations — the set [`held_in`] sums — read in the caller's
/// transaction (backlog 30c1efe8).
async fn draws_in(
    tx: &mut sqlx::PgConnection,
    pool: &str,
    budget: Option<StatementBudget>,
) -> Result<Vec<flow::Draw>, JobsError> {
    refresh(tx, budget).await.map_err(storage)?;
    let rows: Vec<(Value, String)> = sqlx::query_as(
        "SELECT c.body, a.amount::text FROM step_resource_allocations a \
         JOIN step_resource_claims c USING(step_id) WHERE a.pool=$1 AND c.active \
         UNION ALL SELECT body->'claim', amount::text FROM resource_stock_obligations \
         WHERE pool=$1 AND returned_by IS NULL",
    )
    .bind(pool)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage)?;
    rows.into_iter()
        .map(|(body, amount)| {
            let claim: Claim = serde_json::from_value(body).map_err(storage)?;
            Ok((
                claim.drawn_at(pool).map(str::to_owned),
                Amount::parse(&amount).map_err(storage)?,
            ))
        })
        .collect()
}

/// The books of `pool` along the claim station's line, read in the
/// caller's transaction; none where the capacity is unknown, which
/// [`flow::plan`] refuses before any line is read.
async fn levels_in(
    tx: &mut sqlx::PgConnection,
    rows: &[crate::stations::StationSpec],
    station: Option<&str>,
    pool: &str,
    capacity: &Capacity,
    budget: Option<StatementBudget>,
) -> Result<Vec<flow::Level>, JobsError> {
    let Capacity::Known(capacity) = capacity else {
        return Ok(Vec::new());
    };
    let draws = draws_in(tx, pool, budget).await?;
    flow::line_levels(rows, station, pool, capacity, &draws).map_err(|why| {
        JobsError::ResourceRefused(Refusal {
            pool: pool.into(),
            reason: format!("line-unreadable: {why}"),
            observed: Vec::new(),
            kept: None,
        })
    })
}

fn capacity_of(spec: Option<&PoolSpec>) -> Result<(i32, Capacity, bool), JobsError> {
    Ok(match spec {
        Some(spec) => (
            spec.version,
            match &spec.capacity {
                PoolCapacity::Unknown {} => Capacity::Unknown,
                PoolCapacity::Configured { amount } => {
                    Capacity::Known(amount.amount().map_err(storage)?)
                }
            },
            spec.kind == PoolKind::Stock,
        ),
        None => (0, Capacity::Unknown, false),
    })
}

/// `station` is the id of the claim station the door resolved, where the
/// claim is judged; none draws at the root (backlog 30c1efe8). The claim
/// door never sends none for a billed claim — it refuses it by name
/// (review 87c07f9c B1) — so none reaches here only from a direct caller.
pub(crate) async fn reserve_flow_vector_in_tx(
    tx: &mut sqlx::PgConnection,
    step: &Step,
    actor: &str,
    station: Option<&str>,
    budget: Option<StatementBudget>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Claim>, JobsError> {
    refresh(tx, budget).await.map_err(storage)?;
    let protocol:Option<sqlx::types::Json<Box<serde_json::value::RawValue>>>=sqlx::query_scalar("SELECT to_jsonb(w) FROM workflows w JOIN jobs j ON j.kind=w.kind AND j.workflow_version=w.version WHERE j.id=$1")
        .bind(*step.job_id.inner().as_uuid()).fetch_optional(&mut *tx).await.map_err(storage)?;
    let Some(protocol) = protocol else {
        return Ok(None);
    };
    let workflow: WorkflowSpec =
        crate::resource_history::workflow(protocol.0.get()).map_err(storage)?;
    let Some(bill) = workflow
        .steps
        .iter()
        .find(|s| Some(s.title.as_str()) == step.spec_slug.as_deref())
        .and_then(|s| s.resources.as_ref())
    else {
        return Ok(None);
    };
    bill.validate().map_err(storage)?;
    let mut requested = bill.pools();
    requested.sort_by(|a, b| a.0.cmp(&b.0));
    if requested
        .iter()
        .all(|(_, amount)| amount.amount().is_ok_and(|a| a.is_zero()))
    {
        return Ok(None);
    }
    refresh(tx, budget).await.map_err(storage)?;
    let open: bool =
        sqlx::query_scalar("SELECT status NOT IN ('closed','cancelled') FROM jobs WHERE id=$1")
            .bind(*step.job_id.inner().as_uuid())
            .fetch_one(&mut *tx)
            .await
            .map_err(storage)?;
    if !open {
        return Err(JobsError::ResourceRefused(Refusal {
            pool: "acquisition".into(),
            reason: "packet-not-open".into(),
            observed: Vec::new(),
            kept: None,
        }));
    }
    refresh(tx, budget).await.map_err(storage)?;
    let prior: Option<(i64, bool, Value, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        "SELECT generation,active,body,lease_until FROM step_resource_claims WHERE step_id=$1",
    )
    .bind(*step.id.inner().as_uuid())
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    if let Some((_, true, body, stored)) = &prior {
        let claim: Claim = serde_json::from_value(body.clone()).map_err(storage)?;
        claim.validate().map_err(storage)?;
        if claim.holder == actor
            && step.status == StepStatus::Active
            && step.metadata.get(flow::TOKEN_KEY) == Some(body)
        {
            if crate::resource_leases::live_deadline(&claim, *stored)
                .is_some_and(|until| until <= now)
            {
                return Err(crate::resource_leases::error("resource-lease-expired"));
            }
            return Ok(Some(claim));
        }
        return Err(JobsError::ResourceRefused(Refusal {
            pool: "acquisition".into(),
            reason: "active-generation-mismatch".into(),
            observed: Vec::new(),
            kept: None,
        }));
    }
    if step.status == StepStatus::Active {
        return Err(JobsError::ResourceRefused(Refusal {
            pool: "acquisition".into(),
            reason: "active-step-untracked".into(),
            observed: Vec::new(),
            kept: None,
        }));
    }
    // THE RUN'S OWN METADATA, READ ONCE (backlogs af5dd547, db88f6a9): a
    // from-run bill reads its `model` below, and a bill naming workerless
    // profiles reads its `profile` HERE, before the host is placed — a run
    // that binds no worker has no vCPU to place.
    let run: Option<Value> = if bill.takes_model_from_run()
        || !bill.workerless_profiles.is_empty()
        || !bill.kept_slot_profiles.is_empty()
    {
        refresh(tx, budget).await.map_err(storage)?;
        Some(
            sqlx::query_scalar("SELECT metadata FROM jobs WHERE id=$1")
                .bind(*step.job_id.inner().as_uuid())
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?,
        )
    } else {
        None
    };
    let (resolved, demands) =
        plan_bill(tx, bill, run.as_ref(), actor, station, budget, true).await?;
    reserve_planned(
        tx,
        step,
        actor,
        workflow,
        resolved,
        demands,
        prior.map(|p| p.0),
        budget,
        now,
    )
    .await
    .map(Some)
}

/// Whether some open packet waits for the kept slot
/// ([`flow::waits_for_kept_slot`]). A read that fails refuses the claim,
/// as every other read of the plan does: it is never "nobody waits". A
/// car's review history is read only behind a run that ended without a
/// verdict, and whole, since a part cannot say which verdict stands.
async fn kept_slot_awaited(
    tx: &mut sqlx::PgConnection,
    kept: &[String],
    budget: Option<StatementBudget>,
) -> Result<bool, JobsError> {
    /// A run as the standing-verdict judgement reads it.
    const RUN: &str = "jsonb_build_object('id',id,'kind',kind,'status',status,\
                       'opened_at',opened_at,'metadata',metadata)";
    refresh(tx, budget).await.map_err(storage)?;
    let packets: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',j.id,'kind',j.kind,'metadata',j.metadata,'steps',\
           (SELECT jsonb_agg(jsonb_build_object('id',x.id,'title',x.title,'spec_slug',x.spec_slug,\
                             'status',x.status,'metadata',x.metadata) ORDER BY x.sort_order,x.id)\
              FROM steps x WHERE x.job_id=j.id)) \
         FROM jobs j WHERE j.status NOT IN ('closed','cancelled') AND EXISTS (\
           SELECT 1 FROM steps s WHERE s.job_id=j.id AND s.status='ready' \
             AND s.metadata->>'agent_profile' = ANY($1))",
    )
    .bind(kept)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage)?;
    for packet in &packets {
        let run = match crate::car_release::reviewer_of_record(packet)
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
        {
            Some(id) => {
                refresh(tx, budget).await.map_err(storage)?;
                sqlx::query_scalar::<_, Value>(&format!("SELECT {RUN} FROM jobs WHERE id=$1"))
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(storage)?
            }
            None => None,
        };
        let car = packet["id"].as_str().unwrap_or_default();
        let history: Vec<Value> = match &run {
            Some(run) if crate::car_release::ended_without_verdict(run) => {
                refresh(tx, budget).await.map_err(storage)?;
                sqlx::query_scalar(&format!(
                    "SELECT {RUN} FROM jobs WHERE kind='agent-run' AND {}",
                    crate::postgres::review_car_sql(1)
                ))
                .bind(car)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?
            }
            _ => Vec::new(),
        };
        let standing = run
            .as_ref()
            .map(|run| crate::car_release::standing_run(car, run, &history));
        if flow::waits_for_kept_slot(kept, packet, standing) {
            return Ok(true);
        }
    }
    Ok(false)
}

// Advisory reads run the same planner in a read-only snapshot. The
// reservation path locks each pool and judges it on a fresh statement.
async fn plan_bill(
    tx: &mut sqlx::PgConnection,
    bill: &crate::resources::ResourceBill,
    metadata: Option<&Value>,
    actor: &str,
    station: Option<&str>,
    budget: Option<StatementBudget>,
    lock_pools: bool,
) -> Result<(flow::ResolvedBill, Vec<Demand>), JobsError> {
    let bill = &flow::waive_workerless(bill, metadata);
    let bill = &if bill.kept_slot_profiles.is_empty() {
        bill.clone()
    } else {
        let waits = kept_slot_awaited(tx, &bill.kept_slot_profiles, budget).await?;
        flow::keep_while_awaited(bill, waits)
    };
    // EVERY POOL IS JUDGED ON THE CLAIM STATION'S LINE (backlog 30c1efe8):
    // the station rows are read once here, and each pool's books along
    // the line are read beside its held amount.
    refresh(tx, budget).await.map_err(storage)?;
    let stations = crate::stations::active_station_rows_in(&mut *tx)
        .await
        .map_err(storage)?;
    // THE vCPU IS PLACED ON A HOST FIRST (backlog 5608c1a2): a from-run
    // bill billing vCPU reads the books of every host its claim station's
    // line may draw on and names the box with the most room; the chosen
    // pool is re-judged on that line under its lineage lock below, so a
    // racing claim that filled it is refused there, on the pool, by name.
    let mut candidates = Vec::new();
    if flow::draws_a_host(bill) {
        let line = crate::station_tree::line_of(&stations, station);
        refresh(tx, budget).await.map_err(storage)?;
        let specs: Vec<sqlx::types::Json<Box<serde_json::value::RawValue>>> = sqlx::query_scalar(
            "SELECT spec FROM resource_pools WHERE status='active' AND starts_with(name,$1)",
        )
        .bind(crate::station_tree::HOST_POOL_PREFIX)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let hosts = specs
            .iter()
            .map(|raw| crate::resource_history::pool(raw.0.get()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        for pool in flow::host_candidates(&line, hosts.iter().map(|p| p.name.clone())) {
            let (_, capacity, _) = capacity_of(hosts.iter().find(|p| p.name == pool))?;
            let levels = levels_in(tx, &stations, station, &pool, &capacity, budget).await?;
            candidates.push((pool, levels));
        }
    }
    let bill = &flow::resolve_host(bill, &candidates).map_err(JobsError::ResourceRefused)?;
    // THE CLASS IS THE CLAIMANT'S, ELSE READ OFF THE RUN (backlogs
    // 7750d37d, af5dd547): a from-run bill reads the claimant's agents
    // row, then this packet's `model` and the active robot pools that
    // list models; any other bill reads nothing more. An active account
    // row naming the claimant's agent comes before both (backlog
    // e97cb864). The pools are read before their lineage lock, so the one
    // chosen is re-judged under it below.
    let mut claimant_agent: Option<String> = None;
    let resolved = if bill.takes_model_from_run() {
        refresh(tx, budget).await.map_err(storage)?;
        let rows: Vec<sqlx::types::Json<Box<serde_json::value::RawValue>>> = sqlx::query_scalar(
            "SELECT spec FROM resource_pools WHERE status='active' \
             AND (starts_with(name,$1) OR starts_with(name,$2))",
        )
        .bind(crate::resources::ROBOTS_PREFIX)
        .bind(flow::ACCOUNT_POOL_PREFIX)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage)?;
        let pools = rows
            .iter()
            .map(|raw| crate::resource_history::pool(raw.0.get()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        // The claimant's recorded class decides before the run's model
        // (backlog 7750d37d): its agents row, by id or by an alias the
        // row carries, as the claim door reads it.
        refresh(tx, budget).await.map_err(storage)?;
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT id, model_class FROM agents WHERE id = $1 \
             OR id = (SELECT actor_id FROM actor_aliases WHERE alias = $1) LIMIT 1",
        )
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?;
        let claimant = row.as_ref().and_then(|(agent, class)| {
            let class = class.as_deref()?;
            Some(flow::Claimant { agent, class })
        });
        let resolved = flow::resolve_claim(bill, metadata, claimant, &pools)
            .map_err(JobsError::ResourceRefused)?;
        claimant_agent = row.map(|(agent, _)| agent);
        resolved
    } else {
        flow::ResolvedBill {
            bill: bill.clone(),
            run_model: None,
            account_pool: None,
        }
    };
    let mut requested = resolved.pools();
    requested.sort_by(|a, b| a.0.cmp(&b.0));
    let run_pool = resolved
        .run_model
        .as_ref()
        .and(resolved.bill.model.as_deref())
        .map(crate::resources::robot_pool);
    let mut demands = Vec::new();
    for (name, quantity) in requested {
        let amount = quantity.amount().map_err(storage)?;
        // Same lineage fence used by publication; a fresh statement after the
        // lock observes reservations committed by its previous holder.
        if lock_pools {
            crate::declared_version::lock_and_read_newest_with_budget(
                tx,
                "resource_pools",
                "name",
                &name,
                budget,
            )
            .await
            .map_err(storage)?;
        }
        refresh(tx, budget).await.map_err(storage)?;
        let spec: Option<sqlx::types::Json<Box<serde_json::value::RawValue>>> =
            sqlx::query_scalar("SELECT spec FROM resource_pools WHERE name=$1 AND status='active'")
                .bind(&name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(storage)?;
        let spec: Option<PoolSpec> = spec
            .map(|raw| crate::resource_history::pool(raw.0.get()))
            .transpose()
            .map_err(storage)?;
        // The pool a from-run bill chose must still meter the run's model
        // once its lineage is locked: a publish that dropped the model in
        // between moved the class, and the claim says so rather than
        // holding a slot no declaration now names.
        if let (Some(pool), Some(model), Some(spec)) = (&run_pool, &resolved.run_model, &spec)
            && *pool == name
            && !spec.models.iter().any(|served| served == model)
        {
            return Err(JobsError::ResourceRefused(Refusal {
                pool: name,
                reason: "run-model-class-moved".into(),
                observed: Vec::new(),
                kept: None,
            }));
        }
        // So must the account still be the claimant's own: a publish that
        // moved it to another agent in between is said, never billed.
        if resolved.account_pool.as_deref() == Some(name.as_str())
            && let Some(spec) = &spec
            && !claimant_agent
                .as_ref()
                .is_some_and(|agent| spec.draws.contains(agent))
        {
            return Err(JobsError::ResourceRefused(Refusal {
                pool: name,
                reason: "claimant-account-moved".into(),
                observed: Vec::new(),
                kept: None,
            }));
        }
        let held = held_in(tx, &name, budget).await?;
        let (version, capacity, stock) = capacity_of(spec.as_ref())?;
        let levels = levels_in(tx, &stations, station, &name, &capacity, budget).await?;
        demands.push(Demand {
            pool: name,
            version,
            amount,
            capacity,
            held,
            stock,
            share: None,
            levels,
        });
    }
    Ok((resolved, demands))
}

async fn reserve_planned(
    tx: &mut sqlx::PgConnection,
    step: &Step,
    actor: &str,
    workflow: WorkflowSpec,
    resolved: flow::ResolvedBill,
    demands: Vec<Demand>,
    previous_generation: Option<i64>,
    budget: Option<StatementBudget>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Claim, JobsError> {
    let allocations = flow::plan(&demands).map_err(JobsError::ResourceRefused)?;
    let generation = previous_generation
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| storage("resource generation exhausted"))?;
    let duration = flow::resolved_duration_ms(&workflow, step)?;
    let claim = Claim {
        version: resolved.claim_version(),
        id: uuid::Uuid::new_v4(),
        step_id: step.id,
        job_id: step.job_id,
        generation,
        holder: actor.into(),
        workflow_kind: workflow.kind,
        workflow_version: workflow.version,
        bill: resolved.bill,
        account_pool: resolved.account_pool,
        allocations,
        observed: demands,
        claimed_at: Some(now),
        resolved_duration_ms: Some(duration),
        lease_until: Some(flow::lease_until(now, duration)?),
    };
    claim.validate().map_err(storage)?;
    // Judged against the packet budget before the first claim row is
    // written (review 7f932036 P2); the refusal rolls the claim's
    // transaction back, so no step, claim or fact of it commits.
    flow::admit_claim(&claim, step, now)?;
    refresh(tx, budget).await.map_err(storage)?;
    sqlx::query("INSERT INTO step_resource_claims(step_id,job_id,generation,holder,active,body,lease_until) VALUES($1,$2,$3,$4,true,$5,$6) ON CONFLICT(step_id) DO UPDATE SET generation=EXCLUDED.generation,holder=EXCLUDED.holder,active=true,body=EXCLUDED.body,lease_until=EXCLUDED.lease_until")
        .bind(*step.id.inner().as_uuid()).bind(*step.job_id.inner().as_uuid()).bind(generation).bind(actor).bind(json!(claim)).bind(claim.lease_until).execute(&mut *tx).await.map_err(storage)?;
    refresh(tx, budget).await.map_err(storage)?;
    sqlx::query("DELETE FROM step_resource_allocations WHERE step_id=$1")
        .bind(*step.id.inner().as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    for row in &claim.allocations {
        refresh(tx, budget).await.map_err(storage)?;
        sqlx::query(
            "INSERT INTO step_resource_allocations(step_id,pool,amount) VALUES($1,$2,$3::numeric)",
        )
        .bind(*step.id.inner().as_uuid())
        .bind(&row.pool)
        .bind(row.amount.to_string())
        .execute(&mut *tx)
        .await
        .map_err(storage)?;
    }
    Ok(claim)
}

pub(crate) async fn observe_dispatch_demands(
    pool: &sqlx::PgPool,
    bill: &crate::resources::ResourceBill,
    metadata: &Value,
    actor: &str,
    station: Option<&str>,
    lease_budget: crate::resource_leases_pg::LeaseBudget,
) -> Result<Vec<Demand>, JobsError> {
    let deadline = lease_budget.deadline();
    let budget = Some(StatementBudget::until(deadline));
    tokio::time::timeout_at(deadline, async {
        let mut tx = pool.begin().await.map_err(storage)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        let planned = plan_bill(&mut tx, bill, Some(metadata), actor, station, budget, false).await;
        tx.rollback().await.map_err(storage)?;
        planned.map(|(_, demands)| demands)
    })
    .await
    .map_err(|_| storage("dispatch capacity snapshot deadline exceeded"))?
}

pub(crate) async fn record_flow_resource_refusal_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    step: &Step,
    reason: &Refusal,
    stamp: &EventStamp,
    budget: Option<StatementBudget>,
) -> Result<Step, JobsError> {
    let (refused, events) = flow::refused_step(step, reason, stamp)?;
    refresh(tx, budget).await.map_err(storage)?;
    crate::postgres::preserve_first_records(tx, &step.id, &refused.metadata).await?;
    refresh(tx, budget).await.map_err(storage)?;
    sqlx::query("UPDATE steps SET metadata=$2,updated_at=$3,sign_offs=$4 WHERE id=$1")
        .bind(*step.id.inner().as_uuid())
        .bind(&refused.metadata)
        .bind(stamp.timestamp)
        .bind(json!(refused.sign_offs))
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    for event in events {
        boss_events::outbox::record_event_with_budget_in_tx(tx, &event, budget)
            .await
            .map_err(storage)?;
    }
    Ok(refused)
}

pub(crate) async fn release(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    current: &Step,
    next: &Step,
    events: &[boss_core::event::Event],
    cancelled: bool,
) -> Result<(), JobsError> {
    flow::preserve_token(&current.metadata, &next.metadata)?;
    let body: Option<(Value, bool, Option<chrono::DateTime<chrono::Utc>>)> =
        sqlx::query_as("SELECT body,active,lease_until FROM step_resource_claims WHERE step_id=$1")
            .bind(*current.id.inner().as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage)?;
    let Some((body, active, stored)) = body else {
        return Ok(());
    };
    let claim: Claim = serde_json::from_value(body).map_err(storage)?;
    claim.validate().map_err(storage)?;
    // An inactive claim was already released — by an exit, or by the
    // lease sweep, whose expiry fact is the release (ad1c3af2).
    if !active {
        return Ok(());
    }
    if !flow::exit_required(&claim, current, next, cancelled)? {
        return Ok(());
    }
    let mut event = flow::exit_event(&claim, next, events, cancelled)?;
    flow::note_lapsed_lease(
        crate::resource_leases::live_deadline(&claim, stored),
        &mut event,
    );
    for allocation in &claim.allocations {
        crate::declared_version::lock_and_read_newest(
            tx,
            "resource_pools",
            "name",
            &allocation.pool,
        )
        .await
        .map_err(storage)?;
    }
    let obligations =
        crate::resource_leases_pg::collect_stock_obligations_in_tx(tx, &claim, None).await?;
    crate::resource_leases_pg::store_stock_obligations_in_tx(tx, &obligations, None).await?;
    event.payload["stock_obligations"] = json!(obligations);
    sqlx::query("UPDATE step_resource_claims SET active=false WHERE step_id=$1 AND generation=$2 AND holder=$3 AND active")
        .bind(*current.id.inner().as_uuid()).bind(claim.generation).bind(&claim.holder).execute(&mut **tx).await.map_err(storage)?;
    sqlx::query("DELETE FROM step_resource_allocations WHERE step_id=$1")
        .bind(*current.id.inner().as_uuid())
        .execute(&mut **tx)
        .await
        .map_err(storage)?;
    boss_events::outbox::record_event_in_tx(tx, &event)
        .await
        .map_err(storage)
}

pub(crate) async fn record_reserved(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    claim: &Claim,
    step: &Step,
    stamp: &EventStamp,
    budget: Option<StatementBudget>,
) -> Result<(), JobsError> {
    let event = stamp.event(
        flow::RESERVED,
        json!({"job_id":step.job_id,"step_id":step.id,"claim":claim,"step":step}),
    );
    boss_events::outbox::record_event_with_budget_in_tx(tx, &event, budget)
        .await
        .map_err(storage)
}

/// What `pool` holds right now: every active claim's allocation of it and
/// every stock obligation not yet returned. Read inside the caller's
/// transaction, under the lineage lock its publish or retire took.
pub(crate) async fn held(
    tx: &mut sqlx::PgConnection,
    pool: &str,
) -> Result<Amount, crate::pools::PoolError> {
    let held: String = sqlx::query_scalar("SELECT COALESCE(SUM(amount),0)::text FROM (SELECT a.amount FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) WHERE a.pool=$1 AND c.active UNION ALL SELECT amount FROM resource_stock_obligations WHERE pool=$1 AND returned_by IS NULL) held")
        .bind(pool)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| crate::pools::PoolError::Storage(e.to_string()))?;
    Amount::parse(&held).map_err(crate::pools::PoolError::Storage)
}

pub(crate) async fn publication_fence(
    tx: &mut sqlx::PgConnection,
    spec: &PoolSpec,
    roster_observation: bool,
) -> Result<(), crate::pools::PoolError> {
    let previous: Option<sqlx::types::Json<Box<serde_json::value::RawValue>>> =
        sqlx::query_scalar("SELECT spec FROM resource_pools WHERE name=$1 AND status='active'")
            .bind(&spec.name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| crate::pools::PoolError::Storage(e.to_string()))?;
    let previous = previous
        .map(|j| crate::resource_history::pool(j.0.get()).map_err(crate::pools::PoolError::Storage))
        .transpose()?;
    let contract_changed = previous.as_ref().is_some_and(|p| {
        (p.roster.is_some() || spec.roster.is_some())
            && !crate::pools::same_roster_contract(p, spec)
    });
    let qualified_observation = roster_observation
        && previous
            .as_ref()
            .is_some_and(|p| p.roster.is_some() && crate::pools::same_roster_contract(p, spec));
    let incompatible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM step_resource_allocations a JOIN step_resource_claims c USING(step_id) CROSS JOIN LATERAL jsonb_array_elements(c.body->'observed') d WHERE a.pool=$1 AND c.active AND d->>'pool'=$1 AND (d->>'stock')::boolean<>$2) OR EXISTS(SELECT 1 FROM resource_stock_obligations WHERE pool=$1 AND returned_by IS NULL AND (NOT $2 OR body->>'reclaimer' IS DISTINCT FROM $3))")
        .bind(&spec.name).bind(spec.kind==PoolKind::Stock).bind(&spec.reclaimer).fetch_one(&mut *tx).await.map_err(|e|crate::pools::PoolError::Storage(e.to_string()))?;
    let held = held(tx, &spec.name).await?;
    if !held.is_zero()
        && (incompatible
            || contract_changed
            || (!qualified_observation
                && match &spec.capacity {
                    PoolCapacity::Unknown {} => true,
                    PoolCapacity::Configured { amount } => {
                        amount.amount().map_err(crate::pools::PoolError::Storage)? < held
                    }
                }))
    {
        return Err(crate::pools::PoolError::Conflict(
            "publication cannot invalidate outstanding FLOW allocations".into(),
        ));
    }
    Ok(())
}
