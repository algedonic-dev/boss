//! A fresh estate observation can show that a proven shared-scratch host
//! has too little space before the gate request binds to it (f0a10a23 D4).
//! The runner still checks the claim's filesystem at start.

use super::{Doors, api};
use crate::gate::node_binding::{GateHost, HostDisk};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde_json::Value;

const NODEFS_OBSERVATIONS: &str = "/api/estate/observations?scope=kubernetes-nodes&limit=1";

pub(super) async fn keep(
    doors: &Doors<'_>,
    hosts: Vec<GateHost>,
    now: DateTime<Utc>,
) -> Result<Vec<GateHost>> {
    if !hosts.iter().any(|host| host.disk != HostDisk::Dedicated) {
        return Ok(hosts);
    }
    let observation = api(doors, reqwest::Method::GET, NODEFS_OBSERVATIONS, None).await;
    let rows = match &observation {
        Ok(body) => fresh_nodes(body.as_ref(), now),
        Err(error) => Err(anyhow::anyhow!("estate observation read failed: {error:#}")),
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!(
                "boss gate: shared-scratch space unverified ({error}); the runner checks its filesystem"
            );
            return Ok(hosts);
        }
    };
    filter(hosts, rows)
}

fn fresh_nodes(observation: Option<&Value>, now: DateTime<Utc>) -> Result<&[Value]> {
    let payload = observation
        .and_then(|body| body.pointer("/data/0/payload"))
        .context("the latest kubernetes-nodes observation is unavailable")?;
    // The in-cluster observer already checks the nodefs sample against
    // Kubernetes ephemeral-storage capacity before joining the numbers.
    ensure!(
        payload["scope"] == "kubernetes-nodes"
            && payload["observer"] == "boss-estate-observe"
            && payload["_actor"] == "automation:estate-observer"
            && payload["disk_free_source"]["scope"] == "talos-nodefs"
            && payload["disk_free_source"]["observer"] == "boss-estate-observe-nodefs",
        "the latest observation carries no verified Talos nodefs source"
    );
    // The projection may be new while its underlying sample is old.
    let measured = payload["disk_free_source"]["observed_at"]
        .as_str()
        .and_then(|value| value.parse::<DateTime<Utc>>().ok())
        .context("the Talos nodefs source timestamp is unreadable")?;
    ensure!(
        measured <= now && now - measured <= crate::host_readiness::max_observation_age(),
        "the Talos nodefs source timestamp {measured} is stale or in the future"
    );
    payload["nodes"]
        .as_array()
        .map(Vec::as_slice)
        .context("the latest observation carries no nodes")
}

fn filter(hosts: Vec<GateHost>, rows: &[Value]) -> Result<Vec<GateHost>> {
    let mut remaining = Vec::new();
    let mut skipped = Vec::new();
    for host in hosts {
        let HostDisk::SharedScratch {
            min_free_gb,
            keep_free_pct,
        } = host.disk
        else {
            remaining.push(host);
            continue;
        };
        match disk_gib(&host.node, rows) {
            Some((total, free)) if below_floor(total, free, min_free_gb, keep_free_pct) => {
                let reason = format!(
                    "gate host {} is not offered: the fresh nodefs sample reports {free} GiB free of {total} GiB, below its floor of {min_free_gb} GiB plus {keep_free_pct}% of the disk",
                    host.node
                );
                eprintln!("boss gate: {reason}");
                skipped.push(reason);
                continue;
            }
            None => eprintln!(
                "boss gate: shared-scratch space on {} is unverified in the latest observation; the runner checks its filesystem",
                host.node
            ),
            Some(_) => {}
        }
        remaining.push(host);
    }
    if remaining.is_empty() && !skipped.is_empty() {
        bail!(
            "no gate host can be bound above its disk floor: {}",
            skipped.join("; ")
        );
    }
    Ok(remaining)
}

fn disk_gib(node: &str, rows: &[Value]) -> Option<(u64, u64)> {
    let mut matches = rows.iter().filter(|row| row["id"] == node);
    let row = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let total = row["disk_gb"].as_u64()?;
    let free = row["disk_free_gb"].as_u64()?;
    (total > 0 && free <= total).then_some((total, free))
}

fn below_floor(total: u64, free: u64, min_free_gb: u32, keep_free_pct: u32) -> bool {
    // The free reading is rounded to whole GiB after Talos prints GB to
    // two decimal places. The projection's rounded total can also be
    // one GiB off the rounded Talos total. Allow one GiB above the shown
    // free figure and two below the shown total to prove a shortage even
    // at the favorable ends. The live KiB calculation decides close calls.
    let most_free = u128::from(free) + 1;
    let least_total = u128::from(total.saturating_sub(2));
    most_free * 100 < u128::from(min_free_gb) * 100 + least_total * u128::from(keep_free_pct)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn freshness_comes_from_the_nodefs_source_not_the_projection() {
        let now = "2026-12-12T20:00:00Z".parse().unwrap();
        let mut response = json!({"data": [{"payload": {
            "scope": "kubernetes-nodes", "observer": "boss-estate-observe",
            "_actor": "automation:estate-observer",
            "observed_at": "2026-12-12T19:59:59Z",
            "disk_free_source": {"scope": "talos-nodefs",
                "observer": "boss-estate-observe-nodefs", "observed_at": "2026-12-12T19:30:00Z"},
            "nodes": [{"id": "w-4", "disk_gb": 951, "disk_free_gb": 400}],
        }}]});
        assert_eq!(
            disk_gib("w-4", fresh_nodes(Some(&response), now).unwrap()),
            Some((951, 400))
        );
        for timestamp in ["2026-12-12T19:29:59Z", "2026-12-12T20:00:01Z", "invalid"] {
            response["data"][0]["payload"]["disk_free_source"]["observed_at"] = json!(timestamp);
            assert!(fresh_nodes(Some(&response), now).is_err(), "{timestamp}");
        }
        response["data"][0]["payload"]["disk_free_source"]["observed_at"] =
            json!("2026-12-12T19:40:00Z");
        response["data"][0]["payload"]["_actor"] = json!("someone-else");
        assert!(fresh_nodes(Some(&response), now).is_err());
        assert!(fresh_nodes(Some(&json!({"data": []})), now).is_err());
    }

    #[test]
    fn a_disk_read_applies_only_to_one_matching_node() {
        let valid = json!({"id": "w-4", "disk_gb": 951, "disk_free_gb": 400});
        let unread = json!({"id": "w-4", "disk_gb": 951, "disk_free_gb": null});
        let invalid = json!({"id": "w-4", "disk_gb": 10, "disk_free_gb": 400});
        assert_eq!(disk_gib("w-1", std::slice::from_ref(&valid)), None);
        assert_eq!(disk_gib("w-4", &[valid, unread.clone()]), None);
        assert_eq!(disk_gib("w-4", &[unread]), None);
        assert_eq!(disk_gib("w-4", &[invalid]), None);
    }

    #[test]
    fn the_floor_adds_both_terms_and_leaves_close_calls_to_the_runner() {
        assert!(below_floor(100, 30, 15, 20));
        assert!(!below_floor(100, 30, 15, 16));
        assert!(below_floor(100, 30, 35, 0));
        assert!(below_floor(100, 30, 0, 40));
        assert!(!below_floor(100, 31, 31, 0));
        assert!(!below_floor(u64::MAX, u64::MAX, u32::MAX, 99));
    }

    #[test]
    fn a_low_shared_disk_leaves_the_dedicated_host_and_its_range() {
        let dedicated = GateHost {
            node: "dedicated".into(),
            claim: "gate".into(),
            capacity: 3,
            first: 0,
            disk: HostDisk::Dedicated,
        };
        let shared = GateHost {
            node: "shared".into(),
            claim: "gate-shared".into(),
            capacity: 1,
            first: 3,
            disk: HostDisk::SharedScratch {
                min_free_gb: 12,
                keep_free_pct: 50,
            },
        };
        let hosts = vec![dedicated.clone(), shared.clone()];
        let low = json!({"id": "shared", "disk_gb": 100, "disk_free_gb": 50});
        let full = json!({"id": "dedicated", "disk_gb": 100, "disk_free_gb": 0});
        assert_eq!(filter(hosts.clone(), &[low, full]).unwrap(), [dedicated]);
        assert_eq!(filter(hosts.clone(), &[]).unwrap(), hosts);
        let roomy = json!({"id": "shared", "disk_gb": 100, "disk_free_gb": 80});
        assert_eq!(filter(hosts.clone(), &[roomy]).unwrap(), hosts);
    }
}
