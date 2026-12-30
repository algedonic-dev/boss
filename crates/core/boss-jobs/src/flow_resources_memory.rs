//! In-memory implementation of the same locked whole-vector ledger contract.
use crate::{
    flow_resources::{self as flow, Amount, Capacity, Claim, Demand, Refusal},
    pools::{PoolCapacity, PoolKind, PoolSpec, State},
    port::JobsError,
    registry::WorkflowSpec,
};
use boss_core::job::{Step, StepStatus};

fn storage(e: impl std::fmt::Display) -> JobsError {
    JobsError::Storage(e.to_string())
}
pub(crate) fn held(state: &State, pool: &str) -> Result<Amount, String> {
    Amount::sum(
        state
            .claims
            .values()
            .filter(|(_, active)| *active)
            .flat_map(|(c, _)| &c.allocations)
            .filter(|a| a.pool == pool)
            .map(|row| &row.amount)
            .chain(
                state
                    .obligations
                    .values()
                    .filter(|o| o.allocation.pool == pool && o.returned_by.is_none())
                    .map(|o| &o.allocation.amount),
            ),
    )
}
/// Every running draw on `pool`, at the station each stands at
/// ([`Claim::drawn_at`]): the active claims and the stock obligations not
/// yet returned — the same set [`held`] sums (backlog 30c1efe8).
pub(crate) fn draws(state: &State, pool: &str) -> Vec<flow::Draw> {
    state
        .claims
        .values()
        .filter(|(_, active)| *active)
        .flat_map(|(c, _)| c.allocations.iter().map(move |a| (c, a)))
        .filter(|(_, a)| a.pool == pool)
        .map(|(c, a)| (c.drawn_at(pool).map(str::to_owned), a.amount.clone()))
        .chain(
            state
                .obligations
                .values()
                .filter(|o| o.allocation.pool == pool && o.returned_by.is_none())
                .map(|o| {
                    (
                        o.claim.drawn_at(pool).map(str::to_owned),
                        o.allocation.amount.clone(),
                    )
                }),
        )
        .collect()
}

pub(crate) fn publication_fence(
    state: &State,
    spec: &PoolSpec,
    roster_observation: bool,
) -> Result<(), String> {
    let held = held(state, &spec.name)?;
    let previous = state
        .rows
        .values()
        .find(|p| p.name == spec.name && p.status == crate::registry::WorkflowStatus::Active);
    let contract_changed = previous.is_some_and(|p| {
        (p.roster.is_some() || spec.roster.is_some())
            && !crate::pools::same_roster_contract(p, spec)
    });
    let qualified_observation = roster_observation
        && previous
            .is_some_and(|p| p.roster.is_some() && crate::pools::same_roster_contract(p, spec));
    if !held.is_zero()
        && (contract_changed
            || state.claims.values().filter(|(_, a)| *a).any(|(c, _)| {
                c.observed.iter().any(|d| {
                    d.pool == spec.name
                        && !d.amount.is_zero()
                        && d.stock != (spec.kind == PoolKind::Stock)
                })
            })
            || state.obligations.values().any(|o| {
                o.allocation.pool == spec.name
                    && o.returned_by.is_none()
                    && (spec.kind != PoolKind::Stock
                        || spec.reclaimer.as_deref() != Some(o.reclaimer.as_str()))
            })
            || (!qualified_observation
                && match &spec.capacity {
                    PoolCapacity::Unknown {} => true,
                    PoolCapacity::Configured { amount } => amount.amount()? < held,
                }))
    {
        return Err("publication cannot invalidate outstanding FLOW allocations".into());
    }
    Ok(())
}
pub(crate) fn prepare(
    state: &State,
    step: &Step,
    protocol: Option<&WorkflowSpec>,
    actor: &str,
    claimant: Option<flow::Claimant<'_>>,
    stations: &[crate::stations::StationSpec],
    station: Option<&str>,
    job: Option<&boss_core::job::Job>,
    awaited: &dyn Fn(&[String]) -> bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<Claim>, JobsError> {
    let Some(workflow) = protocol else {
        return Ok(None);
    };
    let Some(bill) = workflow
        .steps
        .iter()
        .find(|s| Some(s.title.as_str()) == step.spec_slug.as_deref())
        .and_then(|s| s.resources.as_ref())
    else {
        return Ok(None);
    };
    bill.validate().map_err(storage)?;
    let requested = bill.pools();
    if requested
        .iter()
        .all(|(_, amount)| amount.amount().is_ok_and(|a| a.is_zero()))
    {
        return Ok(None);
    }
    if !job.is_some_and(|job| {
        !matches!(
            job.status,
            boss_core::job::JobStatus::Closed | boss_core::job::JobStatus::Cancelled
        )
    }) {
        return Err(JobsError::ResourceRefused(Refusal {
            pool: "acquisition".into(),
            reason: "packet-not-open".into(),
            observed: Vec::new(),
            kept: None,
        }));
    }
    let prior = state.claims.get(&step.id.to_string());
    if let Some((claim, true)) = prior {
        claim.validate().map_err(storage)?;
        if claim.holder == actor
            && step.status == StepStatus::Active
            && step.metadata.get(flow::TOKEN_KEY) == Some(&serde_json::json!(claim))
        {
            if live_deadline(state, claim).is_some_and(|until| until <= now) {
                return Err(crate::resource_leases::error("resource-lease-expired"));
            }
            return Ok(Some(claim.clone()));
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
    let (resolved, mut demands) = plan_bill(
        state,
        bill,
        job.map(|job| &job.metadata),
        claimant,
        stations,
        station,
        awaited,
    )?;
    let allocations = flow::plan(&demands).map_err(JobsError::ResourceRefused)?;
    let generation = prior
        .map(|(c, _)| c.generation)
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| storage("resource generation exhausted"))?;
    demands.sort_by(|a, b| a.pool.cmp(&b.pool));
    let duration = flow::resolved_duration_ms(workflow, step)?;
    let claim = Claim {
        version: resolved.claim_version(),
        id: uuid::Uuid::new_v4(),
        step_id: step.id,
        job_id: step.job_id,
        generation,
        holder: actor.into(),
        workflow_kind: workflow.kind.clone(),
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
    // Judged against the packet budget before any write (review 7f932036
    // P2): the caller applies nothing until this returns.
    flow::admit_claim(&claim, step, now)?;
    Ok(Some(claim))
}

pub(crate) fn plan_bill(
    state: &State,
    bill: &crate::resources::ResourceBill,
    metadata: Option<&serde_json::Value>,
    claimant: Option<flow::Claimant<'_>>,
    stations: &[crate::stations::StationSpec],
    station: Option<&str>,
    awaited: &dyn Fn(&[String]) -> bool,
) -> Result<(flow::ResolvedBill, Vec<Demand>), JobsError> {
    // A claimant whose agent an active account row names draws that
    // account's slot (backlog e97cb864). For every other claim the class a
    // from-run bill holds is the claimant's recorded class
    // (backlog 7750d37d), else the one read off this packet (backlog
    // af5dd547), against the pools under this same lock; any other bill
    // is unchanged. The claim records the resolved bill.
    //
    // Its vCPU is placed first, on the host its claim station's line has
    // the most room on (backlogs 5608c1a2, 30c1efe8), while the bill still says
    // `from-run`; the slot's class is then named on that placed bill. A
    // run whose profile binds no worker has no vCPU to place (backlog
    // db88f6a9), so the waiver is read before anything else.
    let bill = &flow::waive_workerless(bill, metadata);
    let kept = &bill.kept_slot_profiles;
    let bill = &flow::keep_while_awaited(bill, !kept.is_empty() && awaited(kept));
    // Every pool is judged on the claim station's LINE (backlog 30c1efe8):
    // the station the door resolved and its parents, each pool's books
    // read off the station rows and the running draws under this lock.
    let levels = |pool: &str, capacity: &Capacity| -> Result<Vec<flow::Level>, JobsError> {
        let Capacity::Known(capacity) = capacity else {
            return Ok(Vec::new());
        };
        flow::line_levels(stations, station, pool, capacity, &draws(state, pool)).map_err(|why| {
            JobsError::ResourceRefused(Refusal {
                pool: pool.into(),
                reason: format!("line-unreadable: {why}"),
                observed: Vec::new(),
                kept: None,
            })
        })
    };
    let capacity_of = |pool: &str| -> Result<(i32, Capacity, bool), JobsError> {
        let spec = state
            .rows
            .values()
            .find(|p| p.name == pool && p.status == crate::registry::WorkflowStatus::Active);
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
    };
    let candidates = if flow::draws_a_host(bill) {
        let line = crate::station_tree::line_of(stations, station);
        let hosts = state
            .rows
            .values()
            .filter(|p| p.status == crate::registry::WorkflowStatus::Active)
            .map(|p| p.name.clone());
        flow::host_candidates(&line, hosts)
            .into_iter()
            .map(|pool| {
                let (_, capacity, _) = capacity_of(&pool)?;
                Ok((pool.clone(), levels(&pool, &capacity)?))
            })
            .collect::<Result<Vec<_>, JobsError>>()?
    } else {
        Vec::new()
    };
    let placed = flow::resolve_host(bill, &candidates).map_err(JobsError::ResourceRefused)?;
    let resolved = flow::resolve_claim(&placed, metadata, claimant, state.rows.values())
        .map_err(JobsError::ResourceRefused)?;
    let requested = resolved.pools();
    let mut demands = Vec::new();
    for (name, quantity) in requested {
        let (version, capacity, stock) = capacity_of(&name)?;
        demands.push(Demand {
            pool: name.clone(),
            version,
            levels: levels(&name, &capacity)?,
            capacity,
            stock,
            amount: quantity.amount().map_err(storage)?,
            held: held(state, &name).map_err(storage)?,
            share: None,
        });
    }
    Ok((resolved, demands))
}

pub(crate) fn attach(step: &mut Step, claim: Option<&Claim>) -> Result<bool, JobsError> {
    let Some(claim) = claim else { return Ok(false) };
    let body = serde_json::json!(claim);
    let fresh = step.metadata.get(flow::TOKEN_KEY) != Some(&body);
    let object = step
        .metadata
        .as_object_mut()
        .ok_or_else(|| storage("step metadata is not an object"))?;
    object.insert(flow::TOKEN_KEY.into(), body);
    object.remove("waiting_on");
    Ok(fresh)
}
/// The deadline the step's lease holds to now: the expiry index's entry,
/// which a renewal moved, else the claim's frozen `lease_until` (the Pg
/// adapter's `step_resource_claims.lease_until` column, design 4b7a304d).
pub(crate) fn live_deadline(state: &State, claim: &Claim) -> Option<chrono::DateTime<chrono::Utc>> {
    let key = claim.step_id.to_string();
    let indexed = state
        .lease_expiry
        .iter()
        .find(|(_, k)| *k == key)
        .map(|(until, _)| *until);
    crate::resource_leases::live_deadline(claim, indexed)
}

/// Move a live lease's deadline to `until` (a renewal by the sweep).
pub(crate) fn renew(state: &mut State, claim: &Claim, until: chrono::DateTime<chrono::Utc>) {
    let key = claim.step_id.to_string();
    state.lease_expiry.retain(|(_, k)| *k != key);
    state.lease_expiry.insert((until, key));
}

pub(crate) fn apply(state: &mut State, claim: &Claim) {
    let key = claim.step_id.to_string();
    // Every entry the step's earlier claim left, renewed or frozen.
    state.lease_expiry.retain(|(_, k)| *k != key);
    if let Some(until) = claim.lease_until {
        state.lease_expiry.insert((until, key));
    }
    state
        .claims
        .insert(claim.step_id.to_string(), (claim.clone(), true));
}

pub(crate) type PlannedRelease = (
    Claim,
    boss_core::event::Event,
    Vec<crate::resource_leases::StockObligation>,
);

pub(crate) fn exit_plan(
    state: &State,
    current: &Step,
    next: &Step,
    events: &[boss_core::event::Event],
    cancelled: bool,
) -> Result<Option<PlannedRelease>, JobsError> {
    flow::preserve_token(&current.metadata, &next.metadata)?;
    let Some((claim, active)) = state.claims.get(&current.id.to_string()) else {
        return Ok(None);
    };
    // An inactive claim was already released — by an exit, or by the
    // lease sweep, whose expiry fact is the release (ad1c3af2).
    if !active {
        return Ok(None);
    }
    if !flow::exit_required(claim, current, next, cancelled)? {
        return Ok(None);
    }
    let mut event = flow::exit_event(claim, next, events, cancelled)?;
    flow::note_lapsed_lease(live_deadline(state, claim), &mut event);
    let obligations = crate::resource_leases::obligations_for(
        claim,
        state.identities.get(&claim.id).map(|b| b.identity.clone()),
        &state.rows.values().cloned().collect::<Vec<_>>(),
    )?;
    event.payload["stock_obligations"] = serde_json::json!(obligations);
    Ok(Some((claim.clone(), event, obligations)))
}
pub(crate) fn release(
    state: &mut State,
    claim: &Claim,
    obligations: &[crate::resource_leases::StockObligation],
) {
    // The plan is fully checked before the first state write. Applying it is
    // infallible, so a failed parse cannot follow a partially stored step.
    for obligation in obligations {
        state.obligations.insert(
            (claim.id, obligation.allocation.pool.clone()),
            obligation.clone(),
        );
    }
    let key = claim.step_id.to_string();
    state.lease_expiry.retain(|(_, k)| *k != key);
    state
        .claims
        .insert(claim.step_id.to_string(), (claim.clone(), false));
}
