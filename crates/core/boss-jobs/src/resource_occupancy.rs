//! Current ledger quantities. These are allocation room, not an admission
//! promise: actor, model, budget and physical placement checks still apply.
use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{
    flow_resources::{self as flow, Amount, Claim, Level},
    pools::{PoolCapacity, PoolSpec},
    port::JobsError,
    resource_leases::StockObligation,
    stations::StationSpec,
};

pub(crate) const MAX_ROWS: usize = 4096;
pub(crate) const MAX_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn storage(error: impl std::fmt::Display) -> JobsError {
    JobsError::Storage(format!("current reservation ledger unavailable: {error}"))
}

pub(crate) fn check_rows(count: usize) -> Result<(), JobsError> {
    if count > MAX_ROWS {
        return Err(storage(format!(
            "{count} rows exceed {MAX_ROWS}; no partial total"
        )));
    }
    Ok(())
}

/// Count serialized bytes without first allocating an over-budget buffer.
fn bounded_bytes<T: Serialize + ?Sized>(value: &T) -> Result<(), JobsError> {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > MAX_BYTES.saturating_sub(self.0) {
                return Err(std::io::Error::other(
                    "serialized byte budget exceeded; no partial total",
                ));
            }
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget(0), value).map_err(storage)
}

pub(crate) fn bounded<T: Serialize>(rows: &[T]) -> Result<(), JobsError> {
    check_rows(rows.len())?;
    bounded_bytes(rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_snapshot_budget_counts_escaped_wire_bytes() {
        let fits = "\n".repeat(super::MAX_BYTES / 2 - 2);
        super::bounded(&[&fits]).unwrap();
        let exceeds = "\n".repeat(super::MAX_BYTES / 2);
        let refused = super::bounded(&[&exceeds]).unwrap_err().to_string();
        assert!(
            refused.contains("serialized byte budget exceeded"),
            "{refused}"
        );
        assert!(refused.contains("no partial total"), "{refused}");
    }
}

#[derive(Debug, Serialize)]
pub struct Holder {
    pub claim: Claim,
    pub run: Option<String>,
    pub run_basis: &'static str,
}

#[derive(Debug, Serialize)]
pub struct PoolRoom {
    pub pool_key: String,
    pub pool: Option<PoolSpec>,
    pub held: Amount,
    /// Configured capacity less all outstanding reservations, including stock.
    pub unreserved: Option<Amount>,
    pub unavailable: Option<&'static str>,
    /// Same station line and pure room calculation used by a claim decision.
    pub line: Vec<Level>,
    pub line_room: Option<Amount>,
}

#[derive(Debug, Serialize)]
pub struct Reading {
    pub basis: &'static str,
    pub consistency: &'static str,
    /// Wall time at assembly, not an audit head or a physical observation.
    pub read_finished_at: chrono::DateTime<chrono::Utc>,
    pub complete: bool,
    pub station: Option<String>,
    pub station_rows: Vec<StationSpec>,
    pub total_claims: usize,
    pub total_stock_obligations: usize,
    pub total_pools: usize,
    pub claims: Vec<Holder>,
    pub stock_obligations: Vec<StockObligation>,
    pub pools: Vec<PoolRoom>,
    /// No physical scheduler or executor availability is observed by this read.
    pub physical_use: Option<()>,
}

pub(crate) fn holder(claim: Claim, metadata: Option<&serde_json::Value>) -> Holder {
    let (run, run_basis) = if claim.workflow_kind == "agent-run" {
        (Some(claim.job_id.to_string()), "claim-packet")
    } else {
        match metadata
            .and_then(|m| m.get(crate::agent_runs::EDGE_KEY))
            .and_then(|v| v.as_str())
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        {
            Some(id) => (Some(id.to_string()), "step-edge"),
            None => (None, "not-recorded"),
        }
    };
    Holder {
        claim,
        run,
        run_basis,
    }
}

/// The adapter supplies exact `held` and `draws` from the same snapshot and
/// functions its claim writer uses. No projection or paginated holder list is
/// promoted to authority here.
pub(crate) fn assemble(
    consistency: &'static str,
    read_finished_at: chrono::DateTime<chrono::Utc>,
    declarations: Vec<PoolSpec>,
    stations: &[StationSpec],
    station: Option<&str>,
    claims: Vec<Holder>,
    stock_obligations: Vec<StockObligation>,
    quantities: BTreeMap<String, (Amount, Vec<flow::Draw>)>,
) -> Result<Reading, JobsError> {
    bounded(&declarations)?;
    bounded(stations)?;
    bounded(&claims)?;
    bounded(&stock_obligations)?;
    let selected = station
        .map(|name| {
            stations
                .iter()
                .find(|s| {
                    s.status == crate::registry::WorkflowStatus::Active
                        && s.id.is_some()
                        && (s.id.as_deref() == Some(name) || s.name == name)
                })
                .ok_or_else(|| storage(format!("station {name} is not an active tree row")))
        })
        .transpose()?;
    if let Some(row) = selected {
        let line = crate::station_tree::line_of(stations, row.id.as_deref());
        if line.first().map(|s| s.name.as_str()) != Some(row.name.as_str()) {
            return Err(storage("selected station does not reach the tree root"));
        }
    }
    let declarations: BTreeMap<_, _> = declarations
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect();
    let names: BTreeSet<_> = declarations
        .keys()
        .chain(quantities.keys())
        .cloned()
        .collect();
    check_rows(names.len())?;
    let mut pools = Vec::new();
    for name in names {
        let pool = declarations.get(&name).cloned();
        let (held, draws) = quantities
            .get(&name)
            .cloned()
            .unwrap_or_else(|| (Amount::zero(), Vec::new()));
        let (unreserved, unavailable, line, line_room) = match pool.as_ref().map(|p| &p.capacity) {
            Some(PoolCapacity::Configured { amount }) => {
                let capacity = amount.amount().map_err(storage)?;
                let unreserved = capacity.checked_sub(&held).ok();
                let line = flow::line_levels(
                    stations,
                    selected.and_then(|s| s.id.as_deref()),
                    &name,
                    &capacity,
                    &draws,
                )
                .map_err(storage)?;
                let line_room = if line.is_empty() {
                    None
                } else {
                    Some(flow::room(&line).map_err(storage)?)
                };
                let unavailable = if unreserved.is_none() {
                    Some("held-exceeds-capacity")
                } else if line.is_empty() {
                    Some("station-line-unavailable")
                } else {
                    None
                };
                (unreserved, unavailable, line, line_room)
            }
            Some(PoolCapacity::Unknown {}) => (None, Some("capacity-unknown"), Vec::new(), None),
            None => (None, Some("pool-declaration-unavailable"), Vec::new(), None),
        };
        pools.push(PoolRoom {
            pool_key: name,
            pool,
            held,
            unreserved,
            unavailable,
            line,
            line_room,
        });
    }
    let reading = Reading {
        basis: "current-reservation-ledger",
        consistency,
        read_finished_at,
        complete: true,
        station: selected.map(|s| s.name.clone()),
        station_rows: stations.to_vec(),
        total_claims: claims.len(),
        total_stock_obligations: stock_obligations.len(),
        total_pools: pools.len(),
        claims,
        stock_obligations,
        pools,
        physical_use: None,
    };
    bounded_bytes(&reading)?;
    Ok(reading)
}
