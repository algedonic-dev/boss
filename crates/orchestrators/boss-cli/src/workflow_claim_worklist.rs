//! Read-only station-stack migration worklist (backlog 0255baba).
//! The ledger, claim receipts and later packet reads have separate cuts.
//! Only the matching acquisition supplies a billed claim's recorded stand.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use boss_core::job::{Job, JobId, Step, StepId, StepStatus};
use boss_jobs::flow_resources::{Claim, held_claim_id};
use boss_jobs::registry::{WorkflowSpec, WorkflowStatus};
use boss_jobs::station_tree::{
    AT_KEY, line_of, protocol_owner, resolve_claim_station, subtree, tree_rows,
};
use boss_jobs::stations::{StationMode, StationSpec};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Deserialize)]
struct CapacitySnapshot {
    basis: String,
    consistency: String,
    read_finished_at: chrono::DateTime<chrono::Utc>,
    complete: bool,
    station: Option<String>,
    station_rows: Vec<StationSpec>,
    total_claims: usize,
    claims: Vec<Holder>,
}

#[derive(Deserialize)]
struct Holder {
    claim: Claim,
}

#[derive(Deserialize)]
struct ClaimReceipts {
    as_of: i64,
    truncated: bool,
    claims: Vec<ClaimReceipt>,
}

#[derive(Deserialize)]
struct ClaimReceipt {
    job_id: JobId,
    step_id: StepId,
    station: Option<String>,
    station_id: Option<String>,
    station_resolution: Option<String>,
    resource_acquisition: Option<Claim>,
}

#[derive(Deserialize)]
struct Packet {
    #[serde(flatten)]
    job: Job,
    steps: Vec<Step>,
}

type Version = (String, i32);
type WorkflowStep = (String, i32, String);

pub async fn run() -> Result<()> {
    let report = read_on(&crate::steps::Wire::live()?).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn get<T: serde::de::DeserializeOwned>(wire: &crate::steps::Wire, path: &str) -> Result<T> {
    let value = wire
        .call(Method::GET, path, None)
        .await?
        .with_context(|| format!("{path} returned no body"))?;
    serde_json::from_value(value).with_context(|| format!("decoding {path}"))
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "membership", rename_all = "kebab-case")]
enum Membership<'a> {
    Inside { station: &'a str },
    Outside { station: &'a str },
    Unknown { reason: &'static str },
}

struct StepPlacement<'a> {
    claim: Membership<'a>,
    pools: Vec<(&'a str, Membership<'a>)>,
}

enum StationRef<'a> {
    Id(&'a str),
    Name(&'a str),
}

impl StepPlacement<'_> {
    fn outside(&self) -> bool {
        matches!(self.claim, Membership::Outside { .. })
            || self
                .pools
                .iter()
                .any(|(_, place)| matches!(place, Membership::Outside { .. }))
    }
}

fn placement<'a>(
    stations: &[StationSpec],
    workflow: &WorkflowSpec,
    claim_station: Option<StationRef<'a>>,
    pools: impl IntoIterator<Item = (&'a str, Option<StationRef<'a>>)>,
) -> StepPlacement<'a> {
    let tree = tree_rows(stations);
    let owner = protocol_owner(workflow).and_then(|id| {
        tree.iter()
            .find(|row| row.id.as_deref() == Some(id) && row.mode == Some(StationMode::Standing))
            .and_then(|_| subtree(stations, &[], id).ok())
    });
    let classify = |station: Option<StationRef<'a>>| {
        let (Some(station), Some(owner)) = (station, &owner) else {
            return Membership::Unknown {
                reason: "station-or-owner-unresolved",
            };
        };
        let (station, row) = match station {
            StationRef::Id(id) => (id, tree.iter().find(|row| row.id.as_deref() == Some(id))),
            StationRef::Name(name) => (name, tree.iter().find(|row| row.name == name)),
        };
        let Some(row) = row.filter(|row| {
            line_of(stations, row.id.as_deref())
                .first()
                .is_some_and(|top| top.id == row.id)
        }) else {
            return Membership::Unknown {
                reason: "station-absent-from-current-tree",
            };
        };
        if owner.iter().any(|node| node.station.id == row.id) {
            Membership::Inside { station }
        } else {
            Membership::Outside { station }
        }
    };
    StepPlacement {
        claim: classify(claim_station),
        pools: pools
            .into_iter()
            .map(|(pool, place)| (pool, classify(place)))
            .collect(),
    }
}

async fn read_on(wire: &crate::steps::Wire) -> Result<Value> {
    let active: Vec<WorkflowSpec> = get(wire, "/api/workflows").await?;
    ensure!(
        !active.is_empty(),
        "the active workflow registry returned no rows"
    );
    ensure!(
        active
            .iter()
            .all(|row| row.status == WorkflowStatus::Active),
        "the active workflow registry returned a non-active row"
    );
    let snapshot: CapacitySnapshot = get(wire, "/api/claims/capacity").await?;
    ensure!(
        snapshot.basis == "current-reservation-ledger"
            && snapshot.complete
            && snapshot.station.is_none()
            && snapshot.total_claims == snapshot.claims.len()
            && !line_of(&snapshot.station_rows, None).is_empty(),
        "the capacity read did not return a complete, unscoped claim ledger and station tree"
    );
    let receipts: ClaimReceipts = get(wire, "/api/claims").await?;
    ensure!(
        !receipts.truncated,
        "the claim station receipt read was truncated"
    );

    let mut versions: BTreeMap<Version, WorkflowSpec> = BTreeMap::new();
    let mut active_versions = BTreeMap::new();
    for row in active {
        let key = (row.kind.clone(), row.version);
        ensure!(
            active_versions
                .insert(row.kind.clone(), row.version)
                .is_none(),
            "the workflow registry repeated an active kind"
        );
        versions.insert(key, row);
    }
    let mut by_step = BTreeMap::new();
    for holder in &snapshot.claims {
        let claim = &holder.claim;
        ensure!(
            by_step
                .insert(
                    *claim.step_id.inner().as_uuid(),
                    (claim.job_id, None, Some(claim))
                )
                .is_none(),
            "the ledger repeated step {}",
            claim.step_id
        );
    }
    for receipt in &receipts.claims {
        let entry = by_step
            .entry(*receipt.step_id.inner().as_uuid())
            .or_insert((receipt.job_id, None, None));
        ensure!(
            entry.0 == receipt.job_id && entry.1.is_none(),
            "conflicting claim receipts for step {}",
            receipt.step_id
        );
        entry.1 = Some(receipt);
    }

    let mut packets = BTreeMap::new();
    let mut observed: BTreeMap<WorkflowStep, Vec<Observation>> = BTreeMap::new();
    let mut unresolved = Vec::new();
    for (id, (job_id, receipt, allocation)) in by_step {
        if let std::collections::btree_map::Entry::Vacant(entry) =
            packets.entry(*job_id.inner().as_uuid())
        {
            let packet: Packet = get(wire, &format!("/api/jobs/{job_id}")).await?;
            ensure!(
                packet.job.id == job_id,
                "packet read answered a different id than {job_id}"
            );
            entry.insert(packet);
        }
        let packet = &packets[job_id.inner().as_uuid()];
        let step = packet
            .steps
            .iter()
            .find(|step| step.id.inner().as_uuid() == &id);
        let Some((step, slug)) = step.and_then(|step| Some((step, step.spec_slug.as_ref()?)))
        else {
            unresolved
                .push(json!({"job_id": job_id, "step_id": id, "reason": "step-slug-unrecorded"}));
            continue;
        };
        let key = allocation.map_or_else(
            || (packet.job.kind.clone(), packet.job.workflow_version),
            |claim| (claim.workflow_kind.clone(), claim.workflow_version),
        );
        if let std::collections::btree_map::Entry::Vacant(entry) = versions.entry(key.clone()) {
            let (kind, version) = &key;
            ensure!(
                !kind.is_empty()
                    && kind
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
                "the recorded workflow kind is not a valid path segment"
            );
            let row: WorkflowSpec =
                get(wire, &format!("/api/workflows/{kind}/versions/{version}")).await?;
            ensure!(
                row.kind == *kind && row.version == *version,
                "the version door answered a different row for {kind} v{version}"
            );
            entry.insert(row);
        }
        let workflow = &versions[&key];
        if !workflow.steps.iter().any(|spec| spec.title == *slug) {
            unresolved.push(json!({
                "job_id": job_id, "step_id": id, "workflow": key, "slug": slug,
                "reason": "step-slug-absent-from-version"
            }));
            continue;
        }
        let snapshot_match = match (receipt, allocation) {
            (Some(receipt), Some(claim)) => receipt
                .resource_acquisition
                .as_ref()
                .is_some_and(|token| token.id == claim.id && token.generation == claim.generation),
            (Some(receipt), None) => {
                receipt.resource_acquisition.is_none() && step.status == StepStatus::Active
            }
            _ => false,
        };
        let recorded = receipt.filter(|_| snapshot_match);
        let active_for_kind = active_versions
            .get(&key.0)
            .and_then(|version| versions.get(&(key.0.clone(), *version)));
        let current = current_resolution(
            &snapshot.station_rows,
            workflow,
            active_for_kind,
            packet,
            step,
            allocation,
        );
        let station = recorded.and_then(|r| {
            r.station_id
                .as_deref()
                .map(StationRef::Id)
                .or_else(|| r.station.as_deref().map(StationRef::Name))
        });
        let pools = allocation.into_iter().flat_map(|token| {
            token.allocations.iter().map(move |pool| {
                (
                    pool.pool.as_str(),
                    token.drawn_at(&pool.pool).map(StationRef::Name),
                )
            })
        });
        let places = placement(&snapshot.station_rows, workflow, station, pools);
        let pools = allocation.map(|token| {
            places.pools.iter().zip(&token.allocations).map(|((pool, place), amount)| {
                let demand = token.observed.iter().find(|demand| demand.pool == *pool);
                json!({
                    "pool": pool,
                    "draw_line_start": place,
                    "recorded_draw_at": token.drawn_at(pool),
                    "recorded_line": demand.map(|d| d.levels.iter().map(|level| &level.station).collect::<Vec<_>>()),
                    "amount": amount.amount,
                    "reserved": amount.reserved,
                    "borrowed": amount.borrowed
                })
            }).collect::<Vec<_>>()
        });
        observed.entry((key.0, key.1, slug.clone())).or_default().push(Observation {
            outside: places.outside(),
            detail: json!({
                "job_id": job_id,
                "step_id": id,
                "acquisition": allocation.map(|c| c.id),
                "workflow_version_basis": if allocation.is_some() { "acquisition" } else { "current-packet-pin" },
                "claim_station": places.claim,
                "recorded_station": recorded.and_then(|r| r.station.as_deref()),
                "recorded_station_id": recorded.and_then(|r| r.station_id.as_deref()),
                "station_resolution": recorded.and_then(|r| r.station_resolution.as_deref()),
                "current_resolution": current,
                "pool_evidence": if allocation.is_some() { "capacity-snapshot" } else { "no-acquisition-in-capacity-snapshot" },
                "pools": pools
            }),
        });
    }
    let mut steps = Vec::new();
    let mut outliers = Vec::new();
    for ((kind, version), row) in versions {
        for spec in &row.steps {
            let declared = spec.metadata_defaults.get(AT_KEY).and_then(Value::as_str);
            let declared_place = placement(
                &snapshot.station_rows,
                &row,
                declared.map(StationRef::Id),
                [],
            )
            .claim;
            let observations = observed
                .remove(&(kind.clone(), version, spec.title.clone()))
                .unwrap_or_default();
            let outside = matches!(declared_place, Membership::Outside { .. })
                || observations.iter().any(|o| o.outside);
            let step = json!({
                "workflow": kind, "version": version, "step": spec.title,
                "owner": protocol_owner(&row), "registry_status": row.status,
                "declared_at": declared, "declared_placement": declared_place,
                "resource_bill": spec.resources,
                "claim_observations": observations.into_iter().map(|o| o.detail).collect::<Vec<_>>()
            });
            if outside {
                outliers.push(step.clone());
            }
            steps.push(step);
        }
    }
    Ok(json!({
        "scope": "active workflow rows and versions matched to current claims; a step without observations has no measured draw; released stock is outside this scope",
        "placement_basis": "current station subtree; recorded claim placement and draw line start classify independently; current resolution is replay only",
        "draw_basis": "recorded first line or legacy share; missing line is unknown here even when the ledger accounts for it at root; recorded ancestor borrowing stays on the claim's line",
        "capacity_read_finished_at": snapshot.read_finished_at,
        "capacity_consistency": snapshot.consistency,
        "capacity_claim_count": snapshot.total_claims,
        "claim_receipt_as_of": receipts.as_of,
        "claim_receipt_count": receipts.claims.len(),
        "steps": steps, "outliers": outliers, "unresolved": unresolved
    }))
}

struct Observation {
    outside: bool,
    detail: Value,
}

fn current_resolution(
    stations: &[StationSpec],
    workflow: &WorkflowSpec,
    active: Option<&WorkflowSpec>,
    packet: &Packet,
    step: &Step,
    token: Option<&Claim>,
) -> Value {
    if step.status != StepStatus::Active
        || packet.job.workflow_version != workflow.version
        || packet.job.kind != workflow.kind
        || token.is_some_and(|claim| {
            held_claim_id(&step.metadata).and_then(|id| uuid::Uuid::parse_str(id).ok())
                != Some(claim.id)
        })
    {
        return Value::Null;
    }
    let step = boss_jobs::agent_spec::resolved(step, active);
    resolve_claim_station(stations, Some(workflow), &packet.job, &step)
        .map(|r| json!({"id": r.station.id, "station": r.station.name, "method": r.method}))
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn station(name: &str, parent: Option<&str>) -> StationSpec {
        serde_json::from_value(json!({
            "id": name, "name": name, "title": name, "version": 1,
            "parent": parent, "status": "active", "kind": "group", "mode": "standing",
            "predicate": {}, "created_at": "2026-12-03T00:00:00Z"
        }))
        .unwrap()
    }

    fn protocol(kind: &str) -> WorkflowSpec {
        let step = serde_json::from_value(json!({
            "title": "run", "kind": "task", "ready_when": "true"
        }))
        .unwrap();
        let mut workflow = WorkflowSpec::platform_seed(kind, kind, "test", Vec::new(), vec![step]);
        workflow.metadata = json!({"owner": "engineering"});
        workflow
    }

    #[test]
    fn worklist_names_only_the_step_with_an_outside_claim_and_pool() {
        let stations = vec![
            station("company", None),
            station("engineering", Some("company")),
            station("build", Some("engineering")),
            station("finance", Some("company")),
        ];
        let workflows = [protocol("inside"), protocol("outside")];
        let cases = [
            (&workflows[0], "build", "host:build"),
            (&workflows[1], "finance", "host:finance"),
        ];
        let placements: Vec<_> = cases
            .into_iter()
            .map(|(workflow, station, pool)| {
                (
                    workflow.kind.as_str(),
                    workflow.steps[0].title.as_str(),
                    placement(
                        &stations,
                        workflow,
                        Some(StationRef::Id(station)),
                        [(pool, Some(StationRef::Name(station)))],
                    ),
                )
            })
            .filter(|(_, _, placement)| placement.outside())
            .collect();
        assert_eq!(placements.len(), 1);
        let (kind, step, placement) = &placements[0];
        assert_eq!((*kind, *step), ("outside", "run"));
        let finance = Membership::Outside { station: "finance" };
        assert_eq!(placement.claim, finance);
        assert_eq!(placement.pools, [("host:finance", finance)]);
    }
}
