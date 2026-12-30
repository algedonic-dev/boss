//! The station tree — T2 of design 4b27a65a (backlog 3f58c823; the
//! handoff's §2 primitives and §3 rules, decided by David as one bundle
//! car on 2026-11-06, `bundle_decision_20261106_1944Z`).
//!
//! ONE STATION, DRAWN RECURSIVELY. The company is a station, a
//! department is a station, a gate's own room is a station: each row
//! names the station it stands in (`parent`, by the parent's stable
//! `id`), and a station's ADDRESS — `/<root>/engineering/gates` — is
//! the chain of names from the root down to it. The address is DERIVED
//! here and stored nowhere, so moving a station is one `parent` edit on
//! one row and every address beneath it follows (handoff §3 rule 9, §10).
//! No code names an address; the rows do.
//!
//! THE RULES THE TREE KEEPS, judged by [`validate_station_tree`] where the
//! platform seed (`boss-platform-workflow-seed`) and the station publish
//! doors write a row, each refused for what it adds ([`added_failures`]),
//! and pinned on the bundle by tests/station_tree.rs:
//!
//! - **one parent, one root** — a row has one `parent` field, so one
//!   parent is the shape; exactly one tree row names none;
//! - **every parent exists** — `parent` names the `id` of an active
//!   tree row;
//! - **no cycles** — following parents from any row reaches the root;
//! - **a child's allocation never exceeds its parent's** — per pool, the
//!   children's allocations summed are at most what the parent holds,
//!   and the root holds every pool whole, so the root's children are
//!   judged against the pool's own capacity. An unknown capacity cannot
//!   be allocated from: unknown is not zero, and it is not plenty either.
//!
//! What a row can be judged on alone (an id's shape, seats of at least
//! one) is the viability lint's ([`crate::station_lint`]), which every
//! publish door runs.
//!
//! A STATION'S MACHINES ARE NOT ON ITS ROW (backlog 096a4354). Each
//! automation row names the station it is provisioned in, so a station's
//! machines are the automation rows that name it ([`machines_at`]), and
//! [`validate_automation_stations`] holds every one to a standing station
//! of the tree.
//!
//! ADDITIVE ONLY. A row with no `id` is outside the tree — every row an
//! operator authored before this car, and every row a protocol projects
//! — and nothing here refuses it; the tree is the rows that declare one.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::pools::{PoolCapacity, PoolSpec};
use crate::registry::WorkflowStatus;
use crate::stations::StationSpec;

/// How a box's pool is named: `host:` and the estate node's id (handoff
/// §2: a pool is named by its box, never by a station). The one spelling
/// of the convention — the tree read joins a pool to its node by it, and
/// the pin `every_estate_node_has_its_host_pool_and_no_other` holds the
/// bundle's host pools to infra/estate/estate.toml by it.
pub const HOST_POOL_PREFIX: &str = "host:";

/// The estate node id a `host:<node>` pool is named for, or `None`.
pub fn host_of(pool: &str) -> Option<&str> {
    pool.strip_prefix(HOST_POOL_PREFIX)
        .filter(|n| !n.is_empty())
}

/// The active rows that stand in the tree: every active row declaring an
/// `id`, in the order given.
pub fn tree_rows(stations: &[StationSpec]) -> Vec<&StationSpec> {
    stations.iter().filter(|s| stands_in_the_tree(s)).collect()
}

/// Whether `station` is one of [`tree_rows`]: active, and declaring an
/// `id`. The station seed judges trees of borrowed rows by it (backlog
/// 713cf842), so the rule is said once.
pub fn stands_in_the_tree(station: &StationSpec) -> bool {
    station.status == WorkflowStatus::Active && station.id.is_some()
}

/// The tree row each id names. An id two rows declare names the first —
/// [`validate_station_tree`] refuses the pair, and a read must still end.
/// "First" is in the order given, which for every read of the registry
/// is [`crate::stations::row_order`]; the station seed walks its trees'
/// lines by it too, in that order (review 062313bc B1).
pub(crate) fn by_id<'a>(rows: &[&'a StationSpec]) -> BTreeMap<&'a str, &'a StationSpec> {
    let mut out = BTreeMap::new();
    for row in rows {
        if let Some(id) = row.id.as_deref() {
            out.entry(id).or_insert(*row);
        }
    }
    out
}

/// The tree row a caller means by `asked`: the one with that id, else the
/// one with that name.
pub(crate) fn asked_for<'a>(
    rows: &[&'a StationSpec],
    asked: &str,
) -> Result<&'a StationSpec, String> {
    rows.iter()
        .find(|r| r.id.as_deref() == Some(asked))
        .or_else(|| rows.iter().find(|r| r.name == asked))
        .copied()
        .ok_or_else(|| format!("no station of the tree has the id or name `{asked}`"))
}

/// An id more than one tree row declares, and the stations declaring it
/// in row order. An id names ONE station: a second active row at it makes
/// every read by id ambiguous (`lock_active_by_id` refuses it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedId<'a> {
    pub id: &'a str,
    pub names: Vec<&'a str>,
}

impl std::fmt::Display for SharedId<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "station id `{}` is declared by {}; an id names one station",
            self.id,
            self.names
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(" and ")
        )
    }
}

/// Every id more than one of `rows` declares. The one statement of the
/// rule: [`validate_station_tree`] refuses each, and the station seed
/// judges every tree between two of its writes by it (review 97b55cfe
/// B1 — its own copy keyed rows by id, so a collision vanished into the
/// map and no break was recorded).
pub fn shared_ids<'a>(rows: &[&'a StationSpec]) -> Vec<SharedId<'a>> {
    let mut seen: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for row in rows {
        if let Some(id) = row.id.as_deref() {
            seen.entry(id).or_default().push(row.name.as_str());
        }
    }
    seen.into_iter()
        .filter(|(_, names)| names.len() > 1)
        .map(|(id, names)| SharedId { id, names })
        .collect()
}

/// The chain from `start` up to the root, `start` first: `Ok` when it
/// reaches a row with no parent, `Err` with the chain walked when a
/// parent is missing (`None`) or a station repeats (`Some(name)`).
/// Bounded by the number of rows, so a cycle cannot hang a read. The
/// station seed judges every line by it, so the seed and the validator
/// follow one rule (review 062313bc B1).
#[allow(clippy::type_complexity)]
pub(crate) fn chain<'a>(
    start: &'a StationSpec,
    ids: &BTreeMap<&'a str, &'a StationSpec>,
) -> Result<Vec<&'a StationSpec>, (Vec<&'a StationSpec>, Option<&'a str>)> {
    let mut walked = vec![start];
    let mut at = start;
    while let Some(parent) = at.parent.as_deref() {
        let Some(next) = ids.get(parent).copied() else {
            return Err((walked, None));
        };
        if walked.iter().any(|w| std::ptr::eq(*w, next)) {
            return Err((walked, Some(next.name.as_str())));
        }
        walked.push(next);
        at = next;
    }
    Ok(walked)
}

fn address(chain: &[&StationSpec]) -> String {
    chain.iter().rev().map(|s| format!("/{}", s.name)).collect()
}

/// The ways `after` fails that `before` did not: what one write adds, and
/// so what that write answers for. A failure already standing is not its
/// to answer for; refusing on it would make every row unpublishable until
/// it is fixed, the row that fixes it included.
pub fn added_failures(
    before: &[StationSpec],
    after: &[StationSpec],
    pools: &[PoolSpec],
) -> Vec<String> {
    let standing = validate_station_tree(before, pools);
    validate_station_tree(after, pools)
        .into_iter()
        .filter(|failure| !standing.contains(failure))
        .collect()
}

/// Every way `stations` fails to make one tree, one refusal each, naming
/// the station (and the pool) it is about. Empty when the tree holds.
/// `pools` are the declared pools an allocation may name; only active
/// ones count, as only active station rows do.
pub fn validate_station_tree(stations: &[StationSpec], pools: &[PoolSpec]) -> Vec<String> {
    let rows = tree_rows(stations);
    let ids = by_id(&rows);
    let mut out = Vec::new();

    // An id names ONE station.
    out.extend(shared_ids(&rows).iter().map(ToString::to_string));

    // One root.
    let roots: Vec<&str> = rows
        .iter()
        .filter(|r| r.parent.is_none())
        .map(|r| r.name.as_str())
        .collect();
    match roots.len() {
        0 if !rows.is_empty() => out.push(
            "the station tree has no root: every tree row names a parent, so none is the company"
                .to_string(),
        ),
        0 | 1 => {}
        _ => out.push(format!(
            "the station tree has {} roots — {} — and holds one",
            roots.len(),
            roots
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }

    // Every parent exists; no cycles. A cycle is reported once, by the
    // set of stations on it, however many rows lead into it.
    let mut cycles: BTreeSet<Vec<String>> = BTreeSet::new();
    for row in &rows {
        if let Some(parent) = row.parent.as_deref()
            && !ids.contains_key(parent)
        {
            out.push(format!(
                "station `{}` names parent `{parent}`, which no active tree row declares as its id",
                row.name
            ));
            continue;
        }
        if let Err((walked, Some(repeated))) = chain(row, &ids) {
            let start = walked
                .iter()
                .position(|s| s.name == repeated)
                .unwrap_or_default();
            let mut members: Vec<String> = walked[start..].iter().map(|s| s.name.clone()).collect();
            members.sort();
            cycles.insert(members);
        }
    }
    out.extend(cycles.into_iter().map(|members| {
        format!(
            "the stations {} stand in a cycle: following their parents never reaches the root",
            members
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }));

    // Allocations: every pool named is declared, the root holds the pools
    // whole, and per parent and pool the children never exceed the parent.
    let active_pools: BTreeMap<&str, &PoolSpec> = pools
        .iter()
        .filter(|p| p.status == WorkflowStatus::Active)
        .map(|p| (p.name.as_str(), p))
        .collect();
    for row in &rows {
        // A provider keeps its own credit; the row only observes it, so no
        // station holds a share or borrows one (decision ba92070d Q1).
        for pool in row.allocation.keys().chain(row.borrow_limit.keys()) {
            if active_pools
                .get(pool.as_str())
                .is_some_and(|p| p.provider_grant.is_some())
            {
                out.push(format!(
                    "station `{}` reserves pool `{pool}`, a provider's credit: its balance is \
                     observed and never held",
                    row.name
                ));
            }
        }
        for pool in row.allocation.keys() {
            if !active_pools.contains_key(pool.as_str()) {
                out.push(format!(
                    "station `{}` holds pool `{pool}`, which no active pool row declares",
                    row.name
                ));
            }
        }
        if row.parent.is_none() && !row.allocation.is_empty() {
            out.push(format!(
                "station `{}` is the root and declares an allocation; the root holds every \
                 pool whole, so what it holds is each pool's capacity",
                row.name
            ));
        }
        // A borrow limit (backlog 30c1efe8) names a declared pool, is an
        // exact amount, and is never the root's: it has no parent to
        // borrow from.
        for (pool, limit) in &row.borrow_limit {
            if !active_pools.contains_key(pool.as_str()) {
                out.push(format!(
                    "station `{}` limits its borrowing of pool `{pool}`, which no active pool \
                     row declares",
                    row.name
                ));
            }
            if let Err(why) = limit.amount() {
                out.push(format!(
                    "station `{}` limits its borrowing of `{pool}`: {why}",
                    row.name
                ));
            }
        }
        if row.parent.is_none() && !row.borrow_limit.is_empty() {
            out.push(format!(
                "station `{}` is the root and declares a borrow limit; the root has no parent \
                 to borrow from",
                row.name
            ));
        }
    }
    for parent in &rows {
        let Some(id) = parent.id.as_deref() else {
            continue;
        };
        let children: Vec<&&StationSpec> = rows
            .iter()
            .filter(|c| c.parent.as_deref() == Some(id))
            .collect();
        let named: BTreeSet<&str> = children
            .iter()
            .flat_map(|c| c.allocation.keys().map(String::as_str))
            .collect();
        for pool in named {
            let Some(declared) = active_pools.get(pool) else {
                continue; // refused above, by the row that names it
            };
            let amounts: Vec<crate::flow_resources::Amount> = match children
                .iter()
                .filter_map(|c| c.allocation.get(pool))
                .map(|q| q.amount())
                .collect::<Result<_, _>>()
            {
                Ok(amounts) => amounts,
                Err(why) => {
                    out.push(format!(
                        "an allocation of `{pool}` under `{}`: {why}",
                        parent.name
                    ));
                    continue;
                }
            };
            let sum = match crate::flow_resources::Amount::sum(amounts.iter()) {
                Ok(sum) => sum,
                Err(why) => {
                    out.push(format!(
                        "the allocations of `{pool}` under `{}`: {why}",
                        parent.name
                    ));
                    continue;
                }
            };
            let holders = children
                .iter()
                .filter(|c| c.allocation.contains_key(pool))
                .map(|c| format!("`{}`", c.name))
                .collect::<Vec<_>>()
                .join(", ");
            let held = if parent.parent.is_none() {
                match &declared.capacity {
                    PoolCapacity::Configured { amount } => (amount.clone(), "capacity"),
                    PoolCapacity::Unknown {} => {
                        out.push(format!(
                            "{holders} hold `{pool}` from the root `{}`, and the pool's capacity \
                             is unknown — unknown is not zero, and it cannot be allocated from",
                            parent.name
                        ));
                        continue;
                    }
                }
            } else {
                match parent.allocation.get(pool) {
                    Some(amount) => (amount.clone(), "allocation"),
                    None => {
                        out.push(format!(
                            "{holders} hold `{pool}` from `{}`, which holds none of it",
                            parent.name
                        ));
                        continue;
                    }
                }
            };
            match held.0.amount() {
                Ok(limit) if sum > limit => out.push(format!(
                    "the stations in `{}` ({holders}) hold {sum} of `{pool}` together, more than \
                     the {} {} it holds",
                    parent.name, held.0, held.1
                )),
                Ok(_) => {}
                Err(why) => out.push(format!("`{}` holds `{pool}`: {why}", parent.name)),
            }
        }
    }
    out
}

/// THE LINE A CLAIM DRAWS ON (backlog 30c1efe8): the station whose `id`
/// is `station` and its parents up to the root, the station first. A
/// claim with no station, a station no active tree row declares, or one
/// whose parents do not reach a root draws at the root alone, on what
/// its children leave unreserved. Empty when the tree has no single
/// root: there is no tree to draw on.
pub fn line_of<'a>(stations: &'a [StationSpec], station: Option<&str>) -> Vec<&'a StationSpec> {
    let rows = tree_rows(stations);
    let ids = by_id(&rows);
    let mut roots = rows.iter().copied().filter(|r| r.parent.is_none());
    let (Some(root), None) = (roots.next(), roots.next()) else {
        return Vec::new();
    };
    station
        .and_then(|id| ids.get(id).copied())
        .and_then(|start| chain(start, &ids).ok())
        .filter(|line| line.last().is_some_and(|top| std::ptr::eq(*top, root)))
        .unwrap_or_else(|| vec![root])
}

/// The station's address — `/` and the names from the root down to it —
/// derived from the tree as `stations` hold it. `None` for a row outside
/// the tree, or one whose parents do not reach a root.
pub fn address_of(stations: &[StationSpec], name: &str) -> Option<String> {
    let rows = tree_rows(stations);
    let ids = by_id(&rows);
    let row = rows.iter().find(|r| r.name == name)?;
    chain(row, &ids).ok().map(|c| address(&c))
}

/// One station of a subtree as the tree read serves it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TreeNode {
    pub station: StationSpec,
    /// Derived, never stored.
    pub address: String,
    /// Steps from the root: the root is 0.
    pub depth: usize,
    /// The names of the stations standing directly in this one.
    pub children: Vec<String>,
    /// The software provisioned into this station, by the automation id
    /// each signs with: the automation rows whose `station` is this row's
    /// `id` ([`machines_at`]). Derived, never stored on the station row.
    pub machines: Vec<String>,
}

/// A station's machines: the automation rows that name `station` (an
/// `id`) as their host, by id in byte order. The automation row is the
/// machine and its `station` says where it is provisioned
/// (docs/design/station-tree.md §6, backlog 6ecb5480), so this is the one
/// place the list comes from; the `machines` list the station rows used
/// to carry was a second copy of the same fact, and partial (backlog
/// 096a4354).
pub fn machines_at(automations: &[crate::agents::AutomationActor], station: &str) -> Vec<String> {
    let mut ids: Vec<String> = automations
        .iter()
        .filter(|a| a.station.as_deref() == Some(station))
        .map(|a| a.id.clone())
        .collect();
    ids.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    ids
}

/// The subtree under the station whose `id` or `name` is `under`, root of
/// the subtree first, then depth-first with siblings in name order, each
/// node with the machines `automations` place in it. `Err` names why
/// there is none: no tree row is called that.
pub fn subtree(
    stations: &[StationSpec],
    automations: &[crate::agents::AutomationActor],
    under: &str,
) -> Result<Vec<TreeNode>, String> {
    #[cfg(test)]
    SUBTREE_READS.with(|reads| reads.set(reads.get() + 1));
    let rows = tree_rows(stations);
    let ids = by_id(&rows);
    let top = asked_for(&rows, under)?;
    let top_chain = chain(top, &ids).map_err(|(walked, _)| {
        format!(
            "station `{}` does not reach the root: its parents stop at `{}`",
            top.name,
            walked.last().map(|s| s.name.as_str()).unwrap_or_default()
        )
    })?;
    let children_of = |s: &StationSpec| -> Vec<&StationSpec> {
        let mut kids: Vec<&StationSpec> = rows
            .iter()
            .copied()
            .filter(|c| c.parent.is_some() && c.parent == s.id && !std::ptr::eq(*c, s))
            .collect();
        kids.sort_by(|a, b| a.name.cmp(&b.name));
        kids
    };
    // Depth-first, an explicit stack, and every row visited once: a cycle
    // below `under` cannot loop the read (the seed refuses one anyway).
    let mut out = Vec::new();
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<(&StationSpec, String, usize)> =
        vec![(top, address(&top_chain), top_chain.len() - 1)];
    while let Some((station, at, depth)) = stack.pop() {
        if !visited.insert(station.name.as_str()) {
            continue;
        }
        let kids = children_of(station);
        out.push(TreeNode {
            station: station.clone(),
            address: at.clone(),
            depth,
            children: kids.iter().map(|k| k.name.clone()).collect(),
            machines: station
                .id
                .as_deref()
                .map(|id| machines_at(automations, id))
                .unwrap_or_default(),
        });
        for kid in kids.into_iter().rev() {
            stack.push((kid, format!("{at}/{}", kid.name), depth + 1));
        }
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    pub(crate) static SUBTREE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// -- a protocol names its owner (T6, backlog baac0b65) -----------------------

/// The workflow-metadata key a protocol names its owner station under:
/// the stable `id` of a standing station, never its name or address
/// (docs/design/station-tree.md §4 and §8 rules 1-3).
pub const OWNER_KEY: &str = "owner";

/// The owner station id a workflow row names, if it names one.
pub fn protocol_owner(workflow: &crate::registry::WorkflowSpec) -> Option<&str> {
    workflow.metadata.get(OWNER_KEY).and_then(|v| v.as_str())
}

/// Every protocol names a standing station of the tree as its owner.
/// One line per row that does not, naming the kind and what it named.
/// An owner id resolves among the ACTIVE tree rows ([`tree_rows`]), the
/// set the parent validation reads: a retired row kept for its history
/// is no owner, and cannot mask an active successor listed after it.
pub fn validate_protocol_owners(
    workflows: &[crate::registry::WorkflowSpec],
    stations: &[StationSpec],
) -> Vec<String> {
    let active = by_id(&tree_rows(stations));
    workflows
        .iter()
        .filter_map(|w| {
            let Some(id) = protocol_owner(w) else {
                return Some(format!(
                    "{}: names no owner station (metadata.owner)",
                    w.kind
                ));
            };
            match active.get(id) {
                None => Some(format!(
                    "{}: owner {id} is no active station of the tree",
                    w.kind
                )),
                Some(s) if s.mode != Some(crate::stations::StationMode::Standing) => Some(format!(
                    "{}: owner {id} ({}) is not a standing station",
                    w.kind, s.name
                )),
                Some(_) => None,
            }
        })
        .collect()
}

/// Every automation names a standing station of the tree as its host
/// (backlog 6ecb5480; station-tree.md section 6). The id resolves among
/// the ACTIVE tree rows, as an owner does: a retired row is no host.
/// One line per row that does not, naming the automation and what it
/// named.
pub fn validate_automation_stations(
    automations: &[crate::agents::AutomationActor],
    stations: &[StationSpec],
) -> Vec<String> {
    validate_hosts(
        automations
            .iter()
            .map(|a| (a.id.as_str(), a.station.as_deref())),
        stations,
    )
}

/// Every `(row, station)` pair names a standing station of the tree as
/// its host: the one check behind both the automation rows and the
/// dispatcher rules (design 3d91184f D1), so the two registries cannot
/// disagree about what a host is. One line per row that does not.
pub fn validate_hosts<'a>(
    rows: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    stations: &[StationSpec],
) -> Vec<String> {
    let active = by_id(&tree_rows(stations));
    rows.into_iter()
        .filter_map(|(row, station)| {
            let Some(id) = station else {
                return Some(format!("{row}: names no host station (station)"));
            };
            match active.get(id) {
                None => Some(format!(
                    "{row}: station {id} is no active station of the tree"
                )),
                Some(s) if s.mode != Some(crate::stations::StationMode::Standing) => Some(format!(
                    "{row}: station {id} ({}) is not a standing station",
                    s.name
                )),
                Some(_) => None,
            }
        })
        .collect()
}

/// The machine among `machines` — `(row, host station)` pairs — that work
/// at `station` is attributed to: the one standing there, else the one at
/// its nearest ancestor that has one, the root's last (design 3d91184f D2,
/// backlog 096a4354). `None` stands at the root, as a rule naming no
/// station does (D1).
///
/// REFUSED, by name, wherever the walk cannot answer: a station no active
/// tree row declares, an id two rows declare, a tree with no single root,
/// a broken parent chain, two machines at one station, and a chain that
/// reaches the root with no machine on it — an empty or unread row list
/// among them. Never read as the root: an attribution nobody resolved is
/// not a record of anything.
pub fn nearest_host<'a>(
    station: Option<&str>,
    stations: &[StationSpec],
    machines: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
) -> Result<&'a str, String> {
    let rows = tree_rows(stations);
    if let Some(shared) = shared_ids(&rows).first() {
        return Err(shared.to_string());
    }
    let ids = by_id(&rows);
    let start = match station {
        Some(id) => *ids
            .get(id)
            .ok_or_else(|| format!("station {id} is no active station of the tree"))?,
        None => match rows
            .iter()
            .filter(|r| r.parent.is_none())
            .collect::<Vec<_>>()
            .as_slice()
        {
            [root] => **root,
            _ => return Err("the station tree has no single root".to_string()),
        },
    };
    let walked = chain(start, &ids)
        .map_err(|(walked, _)| format!("the chain above {} is broken", address(&walked)))?;
    let machines: Vec<(&'a str, &'a str)> = machines
        .into_iter()
        .filter_map(|(row, at)| at.map(|at| (row, at)))
        .collect();
    for here in &walked {
        let Some(id) = here.id.as_deref() else {
            continue;
        };
        match machines
            .iter()
            .filter(|(_, at)| *at == id)
            .map(|(row, _)| *row)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [] => continue,
            [one] => return Ok(one),
            many => {
                return Err(format!(
                    "{} machines stand at {}: {}",
                    many.len(),
                    here.name,
                    many.join(", ")
                ));
            }
        }
    }
    Err(format!(
        "no machine stands at {} or any station above it",
        address(&walked)
    ))
}

/// The step-metadata key a step stands at a station under: the stable
/// `id` of a station inside its protocol's owner's subtree (T6, backlog
/// baac0b65; station-tree.md §4 and §8 rule 3). Placement only: who may
/// claim the step is still its `audience` and `executor`.
pub const AT_KEY: &str = "at";

/// The step-metadata key a hand-off names the protocol that fulfils the
/// step under: a workflow kind, run under that kind's own owner
/// (station-tree.md §1 and §4). A step names a station or a hand-off,
/// never both.
pub const FULFILLED_BY_KEY: &str = "fulfilled_by";

/// A protocol names only stations in its owner's subtree, and every
/// hand-off names a protocol that exists. One line per step that does
/// not, naming the kind, the step and what it named.
pub fn validate_protocol_subtree(
    workflows: &[crate::registry::WorkflowSpec],
    stations: &[StationSpec],
) -> Vec<String> {
    let kinds: BTreeSet<&str> = workflows.iter().map(|w| w.kind.as_str()).collect();
    workflows
        .iter()
        .flat_map(|w| {
            placement_failures(w, stations, Some(&kinds))
                .into_iter()
                .map(|(step, why)| format!("{} step `{step}`: {why}", w.kind))
        })
        .collect()
}

/// Whether any step of the row declares a station it stands at, whatever
/// the value's shape: a malformed declaration is one to refuse, not one
/// to miss.
pub fn places_a_step(workflow: &crate::registry::WorkflowSpec) -> bool {
    workflow
        .steps
        .iter()
        .any(|s| s.metadata_defaults.get(AT_KEY).is_some())
}

/// The step placements of ONE row that do not hold, as `(step, why)`:
/// the judgement of [`validate_protocol_subtree`], which every publish
/// door asks of the row it is about to make live
/// (`workflow_lint::gate_active_at`). `kinds` is the protocols a hand-off
/// may name; a door holds one row and not the registry, so it passes
/// `None` and only the bundle's check judges that a hand-off's target
/// exists.
pub(crate) fn placement_failures(
    w: &crate::registry::WorkflowSpec,
    stations: &[StationSpec],
    kinds: Option<&BTreeSet<&str>>,
) -> Vec<(String, String)> {
    // The ACTIVE tree rows only, the set an owner resolves in: a retired
    // row is no place to stand and masks no active successor.
    let rows = tree_rows(stations);
    let by_id = by_id(&rows);
    // Whether `id` is `owner` or stands under it: the parent chain from
    // `id` reaches `owner`. Bounded by the row count, so a cycle (which
    // validate_station_tree names) ends rather than loops.
    let within = |id: &str, owner: &str| {
        let mut at = Some(id);
        for _ in 0..=rows.len() {
            match at {
                Some(here) if here == owner => return true,
                Some(here) => at = by_id.get(here).and_then(|s| s.parent.as_deref()),
                None => return false,
            }
        }
        false
    };
    let owner = protocol_owner(w);
    let mut failures = Vec::new();
    for step in &w.steps {
        let mut fail = |why: String| failures.push((step.title.clone(), why));
        let declared = |key: &str| step.metadata_defaults.get(key);
        // Both keys PRESENT, whatever their shape, is a step that
        // names both: the shape is the lesser error.
        if declared(AT_KEY).is_some() && declared(FULFILLED_BY_KEY).is_some() {
            fail(format!(
                "names both a station ({AT_KEY}) and a hand-off ({FULFILLED_BY_KEY}); a step is one or the other"
            ));
            continue;
        }
        // A PRESENT key that is no non-blank string is named, never
        // read as absent: absence would drop the declaration and pass
        // the check on it (Codex review of T6 car B, 2026-11-08).
        let mut named = |key: &str, what: &str| match declared(key) {
            None => None,
            Some(v) => match v.as_str().filter(|s| !s.trim().is_empty()) {
                Some(s) => Some(s),
                None => {
                    fail(format!("{key} must name {what}, not {v}"));
                    None
                }
            },
        };
        let at = named(AT_KEY, "a station id");
        let fulfilled_by = named(FULFILLED_BY_KEY, "a protocol kind");
        if let Some(id) = at {
            match (by_id.get(id), owner) {
                (None, _) => fail(format!("at {id} is no active station of the tree")),
                (Some(s), Some(owner)) if !within(id, owner) => fail(format!(
                    "at {id} ({}) is outside its owner's subtree ({owner}); move the station or make the step a {FULFILLED_BY_KEY} hand-off",
                    s.name
                )),
                _ => {}
            }
        }
        if let (Some(kind), Some(kinds)) = (fulfilled_by, kinds)
            && !kinds.contains(kind)
        {
            fail(format!("fulfilled_by {kind} is no protocol of the bundle"));
        }
    }
    failures
}

// -- the station a claim stands at (D1 of design 305cf4ce) -------------------

/// **The tree station a claim stands at** — the claim door's resolution
/// (D1 of design 305cf4ce, "Claims stand at stations", backlog 5662d4b6;
/// David 2026-11-12: "Work is supposed to sit at the admission queue of a
/// station now, not at a name or robot or executor"). Measured that day
/// on `GET /api/claims`: 0 of 97 claims at a tree station, 76 at
/// `a.platform-admin.opus-5-5`, 11 at `q.platform-admin.task`.
///
/// In order:
///
/// 1. **The step's [`AT_KEY`]** — the row's, else the default its
///    protocol step declares: the two places
///    [`crate::station_queue::addressed_here`] reads. A declared `at`
///    decides alone: one that names no active tree row is no placement,
///    and the claim records none rather than guess past a declaration.
/// 2. **Else the deepest tree station whose queue holds the packet on
///    this step's account**: its predicate matches the packet with this
///    step, or this step is addressed inside its subtree — the queue's own
///    membership (`http::stations::at_station`), asked of the one step
///    claimed, so a station holding the packet only for a sibling step is
///    not where this claim stands. A depth tie goes to the first station
///    by name.
///
/// Never a generated name
/// ([`crate::station_projection::in_derived_namespace`]): the projected
/// rows stand outside the tree, and a `q.`/`a.` row authored INTO it (as
/// `q.platform-admin.task` is, under executive) is skipped. Never a
/// per-actor row (`@me`, as `my-watchlist` is): where a claim stands is a
/// pure function of the tree (D7), not of who asks, so such a row, bound
/// to nobody, holds nothing here.
///
/// `protocol` is the version the packet is pinned to; without it only a
/// row's own `at` can answer, since no address can be judged. `step` is
/// the step claimed, resolved as the queue reads it (`agent_spec`). The
/// row, not its name, is answered, so a reader that records the id (car 2
/// of the design, `_station_id`) takes it from here.
pub fn claim_station<'a>(
    stations: &'a [StationSpec],
    protocol: Option<&crate::registry::WorkflowSpec>,
    job: &boss_core::job::Job,
    step: &boss_core::job::Step,
) -> Option<&'a StationSpec> {
    resolve_claim_station(stations, protocol, job, step).map(|resolved| resolved.station)
}

/// The row and the reason the claim stands there. A legacy fallback is
/// explicit evidence, so migration readers can count it without guessing
/// from a station name that can change.
pub struct ClaimStationResolution<'a> {
    pub station: &'a StationSpec,
    pub method: &'static str,
    pub reason: Option<&'static str>,
}

pub fn resolve_claim_station<'a>(
    stations: &'a [StationSpec],
    protocol: Option<&crate::registry::WorkflowSpec>,
    job: &boss_core::job::Job,
    step: &boss_core::job::Step,
) -> Option<ClaimStationResolution<'a>> {
    ClaimPlacing::over(stations).resolve(protocol, job, step)
}

/// Claim placement over one set of station rows. An explicit address is
/// answered directly. The first unaddressed step that needs the tree
/// builds it for the rest of the pull (backlog e404c09d).
pub(crate) struct ClaimPlacing<'a> {
    stations: &'a [StationSpec],
    places: std::cell::OnceCell<ClaimPlaces>,
}

impl<'a> ClaimPlacing<'a> {
    pub(crate) fn over(stations: &'a [StationSpec]) -> Self {
        Self {
            stations,
            places: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn resolve(
        &self,
        protocol: Option<&crate::registry::WorkflowSpec>,
        job: &boss_core::job::Job,
        step: &boss_core::job::Step,
    ) -> Option<ClaimStationResolution<'a>> {
        match declared_at(protocol, step) {
            Some(at) => resolve_declared_station(at, self.stations.iter().filter(|s| claim_row(s))),
            None => {
                let protocol = protocol?;
                self.places
                    .get_or_init(|| ClaimPlaces::of(self.stations))
                    .resolve_unaddressed(self.stations, protocol, job, step)
            }
        }
    }
}

fn declared_at<'a>(
    protocol: Option<&'a crate::registry::WorkflowSpec>,
    step: &'a boss_core::job::Step,
) -> Option<&'a serde_json::Value> {
    step.metadata.get(AT_KEY).or_else(|| {
        let slug = step.spec_slug.as_deref()?;
        let spec = protocol?.steps.iter().find(|s| s.title == slug)?;
        spec.metadata_defaults.get(AT_KEY)
    })
}

fn claim_row(station: &StationSpec) -> bool {
    stands_in_the_tree(station) && !crate::station_projection::in_derived_namespace(&station.name)
}

/// A declared address decides alone, including when it is malformed
/// or names no row a claim can stand at.
fn resolve_declared_station<'a>(
    at: &serde_json::Value,
    mut stations: impl Iterator<Item = &'a StationSpec>,
) -> Option<ClaimStationResolution<'a>> {
    let id = at.as_str()?;
    stations
        .find(|station| station.id.as_deref() == Some(id))
        .map(|station| ClaimStationResolution {
            station,
            method: "declared-at",
            reason: None,
        })
}

/// The tree as [`resolve_claim_station`] reads it, worked out once for one
/// set of station rows. Where a step stands is a pure function of those
/// rows, so a read that places many packets works this out once rather than
/// drawing every station's subtree again for each step: over the floor's
/// 48 stations and 1900 packets that took 13 s (backlog 527fd56d).
///
/// It holds positions in the rows it was made from, so every
/// [`ClaimPlaces::resolve`] is handed those same rows.
pub struct ClaimPlaces {
    /// The rows a declared `at` may name, in row order.
    named: Vec<usize>,
    /// The rows a queue can hold a step at, the deepest first and a tie by
    /// name: the first that holds the step is where it stands.
    holding: Vec<ClaimPlace>,
    /// The one root, where exactly one row names no parent.
    root: Option<usize>,
}

struct ClaimPlace {
    row: usize,
    predicate: crate::station_queue::StationPredicate,
    /// The id and name of every station in its subtree.
    inside: BTreeSet<String>,
}

impl ClaimPlaces {
    pub fn of(stations: &[StationSpec]) -> Self {
        let ids = by_id(&tree_rows(stations));
        let places: Vec<(usize, &StationSpec)> = stations
            .iter()
            .enumerate()
            .filter(|(_, s)| claim_row(s))
            .collect();
        let mut holding: Vec<(usize, &str, ClaimPlace)> = places
            .iter()
            .filter_map(|&(at, row)| {
                let depth = chain(row, &ids).ok()?.len();
                // Membership only: names and ids, never a node's machines,
                // so it hands no automation rows (backlog 096a4354).
                let inside = subtree(stations, &[], row.id.as_deref()?)
                    .ok()?
                    .into_iter()
                    .flat_map(|n| n.station.id.into_iter().chain([n.station.name]))
                    .collect();
                let predicate = row.predicate.bind_self(None)?;
                let place = ClaimPlace {
                    row: at,
                    predicate,
                    inside,
                };
                Some((depth, row.name.as_str(), place))
            })
            .collect();
        holding.sort_by(|(da, a, _), (db, b, _)| db.cmp(da).then_with(|| a.cmp(b)));
        let mut roots = places.iter().filter(|(_, row)| row.parent.is_none());
        let root = match (roots.next(), roots.next()) {
            (Some((at, _)), None) => Some(*at),
            _ => None,
        };
        Self {
            named: places.iter().map(|(at, _)| *at).collect(),
            holding: holding.into_iter().map(|(_, _, place)| place).collect(),
            root,
        }
    }

    /// [`resolve_claim_station`] over the rows this was made from.
    pub fn resolve<'a>(
        &self,
        stations: &'a [StationSpec],
        protocol: Option<&crate::registry::WorkflowSpec>,
        job: &boss_core::job::Job,
        step: &boss_core::job::Step,
    ) -> Option<ClaimStationResolution<'a>> {
        match declared_at(protocol, step) {
            Some(at) => {
                resolve_declared_station(at, self.named.iter().filter_map(|&row| stations.get(row)))
            }
            None => self.resolve_unaddressed(stations, protocol?, job, step),
        }
    }

    fn resolve_unaddressed<'a>(
        &self,
        stations: &'a [StationSpec],
        protocol: &crate::registry::WorkflowSpec,
        job: &boss_core::job::Job,
        step: &boss_core::job::Step,
    ) -> Option<ClaimStationResolution<'a>> {
        let this = std::slice::from_ref(step);
        let deepest = self.holding.iter().find(|place| {
            place.predicate.matches(job, this)
                || crate::station_queue::addressed_here(&place.inside, protocol, this)
        });
        if let Some(place) = deepest {
            return Some(ClaimStationResolution {
                station: stations.get(place.row)?,
                method: "deepest-queue",
                reason: None,
            });
        }
        // A broken explicit owner is not an unaddressed legacy packet.
        if protocol.metadata.get(OWNER_KEY).is_some() {
            return None;
        }
        Some(ClaimStationResolution {
            station: stations.get(self.root?)?,
            method: "root-fallback",
            reason: Some("unaddressed legacy packet"),
        })
    }

    /// The id of each station a ready or active step of `steps` stands at.
    pub(crate) fn claimed(
        &self,
        stations: &[StationSpec],
        protocol: &crate::registry::WorkflowSpec,
        job: &boss_core::job::Job,
        steps: &[boss_core::job::Step],
    ) -> Vec<String> {
        use boss_core::job::StepStatus;
        steps
            .iter()
            .filter(|step| matches!(step.status, StepStatus::Ready | StepStatus::Active))
            .filter_map(|step| self.resolve(stations, Some(protocol), job, step))
            .filter_map(|resolved| resolved.station.id.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pools::PoolKind;
    use crate::resources::Quantity;
    use crate::station_queue::StationPredicate;
    use crate::stations::{StationKind, StationMode};

    fn row(name: &str, id: &str, parent: Option<&str>) -> StationSpec {
        let mut s = StationSpec::draft(
            name,
            name,
            StationKind::Group,
            StationPredicate {
                tags_any: vec![format!("station:{name}")],
                ..Default::default()
            },
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        );
        s.status = WorkflowStatus::Active;
        s.id = Some(id.into());
        s.parent = parent.map(str::to_string);
        s.mode = Some(StationMode::Standing);
        s
    }

    fn holding(mut s: StationSpec, pool: &str, amount: u64) -> StationSpec {
        s.allocation.insert(pool.into(), Quantity::from(amount));
        s
    }

    fn pool(name: &str, capacity: Option<u64>) -> PoolSpec {
        PoolSpec {
            name: name.into(),
            version: 1,
            status: WorkflowStatus::Active,
            unit: "vCPU".into(),
            kind: PoolKind::Flow,
            shape: None,
            capacity: match capacity {
                Some(n) => PoolCapacity::Configured {
                    amount: Quantity::from(n),
                },
                None => PoolCapacity::Unknown {},
            },
            roster: None,
            reclaimer: None,
            reclaimer_kind: None,
            program: None,
            return_verifier: None,
            identity_pin_unenforced: None,
            department: None,
            models: Vec::new(),
            draws: Vec::new(),
            subscription_weekly_usage: None,
            provider_grant: None,
            api_credit_balance: None,
            capacity_from: None,
            station: None,
            keeper: None,
            created_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        }
    }

    /// The company, two departments and a room in one of them.
    fn company() -> Vec<StationSpec> {
        vec![
            row("acme", "id-root", None),
            holding(row("making", "id-making", Some("id-root")), "host:a", 24),
            row("running", "id-running", Some("id-root")),
            holding(row("bench", "id-bench", Some("id-making")), "host:a", 8),
        ]
    }

    fn pools() -> Vec<PoolSpec> {
        vec![pool("host:a", Some(32)), pool("people:boss", None)]
    }

    /// A borrow limit (backlog 30c1efe8) names a declared pool, and the
    /// root, which borrows from nothing, declares none.
    #[test]
    fn a_borrow_limit_names_a_declared_pool_and_is_never_the_roots() {
        let mut rows = company();
        rows[1]
            .borrow_limit
            .insert("host:a".into(), Quantity::from(0));
        assert_eq!(validate_station_tree(&rows, &pools()), Vec::<String>::new());
        rows[1]
            .borrow_limit
            .insert("host:nowhere".into(), Quantity::from(1));
        rows[0]
            .borrow_limit
            .insert("host:a".into(), Quantity::from(1));
        let refused = validate_station_tree(&rows, &pools());
        assert_eq!(refused.len(), 2, "{refused:?}");
        assert!(
            refused.iter().any(|r| r.contains("`host:nowhere`")),
            "{refused:?}"
        );
        assert!(
            refused.iter().any(|r| r.contains("is the root")),
            "{refused:?}"
        );
    }

    /// A provider's credit is observed here, never held (decision ba92070d
    /// Q1), so no station reserves a share of it or limits a borrowing.
    #[test]
    fn no_station_reserves_a_providers_credit() {
        let mut credit = pool("credits:example:agent", Some(200));
        credit.provider_grant = Some(crate::pools::ProviderGrant {
            account: "account:example:agent".into(),
            basis: "example plan".into(),
            granted_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            expires_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH + chrono::TimeDelta::days(30),
            evidence: "the provider's billing page".into(),
        });
        let mut declared = pools();
        declared.push(credit);
        let mut rows = company();
        assert_eq!(
            validate_station_tree(&rows, &declared),
            Vec::<String>::new()
        );
        rows[1] = holding(rows[1].clone(), "credits:example:agent", 50);
        rows[1]
            .borrow_limit
            .insert("credits:example:agent".into(), Quantity::from(0));
        let refused = validate_station_tree(&rows, &declared);
        assert_eq!(refused.len(), 2, "{refused:?}");
        assert!(
            refused.iter().all(|r| r.contains("credits:example:agent")),
            "{refused:?}"
        );
    }

    /// A claim's line is its station and the parents up to the root; a
    /// claim at no station, or at one outside the tree, stands at the
    /// root alone.
    #[test]
    fn a_claims_line_runs_from_its_station_to_the_root() {
        let rows = company();
        let names = |station: Option<&str>| -> Vec<String> {
            line_of(&rows, station)
                .iter()
                .map(|s| s.name.clone())
                .collect()
        };
        assert_eq!(names(Some("id-bench")), ["bench", "making", "acme"]);
        assert_eq!(names(None), ["acme"]);
        assert_eq!(names(Some("id-nowhere")), ["acme"]);
        assert!(
            line_of(&[], Some("id-bench")).is_empty(),
            "no tree, no line"
        );
    }

    #[test]
    fn a_tree_with_one_root_and_every_parent_declared_holds() {
        assert_eq!(
            validate_station_tree(&company(), &pools()),
            Vec::<String>::new()
        );
        assert_eq!(tree_rows(&company()).len(), 4);
    }

    #[test]
    fn the_address_is_the_chain_of_names_from_the_root() {
        let rows = company();
        assert_eq!(address_of(&rows, "acme").as_deref(), Some("/acme"));
        assert_eq!(
            address_of(&rows, "bench").as_deref(),
            Some("/acme/making/bench")
        );
        assert_eq!(address_of(&rows, "nowhere"), None);
    }

    /// Handoff §10: re-parenting is ONE field, and the address beneath
    /// follows — nothing stored had to be rewritten.
    #[test]
    fn re_parenting_is_one_field_and_the_address_follows() {
        let mut rows = company();
        rows[3].parent = Some("id-running".into());
        rows[3].allocation.clear();
        assert_eq!(validate_station_tree(&rows, &pools()), Vec::<String>::new());
        assert_eq!(
            address_of(&rows, "bench").as_deref(),
            Some("/acme/running/bench")
        );
    }

    #[test]
    fn a_second_root_is_refused_naming_both() {
        let mut rows = company();
        rows[2].parent = None;
        let refused = validate_station_tree(&rows, &pools());
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains("`acme`") && refused[0].contains("`running`"),
            "{}",
            refused[0]
        );
    }

    #[test]
    fn a_tree_with_no_root_is_refused() {
        let mut rows = company();
        rows[0].parent = Some("id-bench".into());
        let refused = validate_station_tree(&rows, &pools());
        assert!(refused.iter().any(|r| r.contains("no root")), "{refused:?}");
    }

    #[test]
    fn a_parent_no_tree_row_declares_is_refused_naming_it() {
        let mut rows = company();
        rows[2].parent = Some("id-gone".into());
        let refused = validate_station_tree(&rows, &pools());
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains("`running`") && refused[0].contains("`id-gone`"),
            "{}",
            refused[0]
        );
        // A retired row is not a parent.
        let mut rows = company();
        rows[1].status = WorkflowStatus::Retired;
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`bench`") && r.contains("`id-making`")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_cycle_is_refused_naming_its_stations() {
        let mut rows = company();
        rows.push(row("loop-a", "id-a", Some("id-b")));
        rows.push(row("loop-b", "id-b", Some("id-a")));
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("cycle") && r.contains("`loop-a`") && r.contains("`loop-b`")),
            "{refused:?}"
        );
        assert_eq!(address_of(&rows, "loop-a"), None, "a cycle has no address");
    }

    #[test]
    fn an_id_two_rows_declare_is_refused() {
        let mut rows = company();
        rows.push(row("twin", "id-bench", Some("id-root")));
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`id-bench`") && r.contains("`bench`") && r.contains("`twin`")),
            "{refused:?}"
        );
    }

    /// Handoff §3 rule 2 between two stations: the children's allocations,
    /// summed per pool, never exceed the parent's.
    #[test]
    fn children_holding_more_than_their_parent_are_refused_naming_the_pool() {
        let mut rows = company();
        rows.push(holding(
            row("bench-2", "id-bench-2", Some("id-making")),
            "host:a",
            17,
        ));
        let refused = validate_station_tree(&rows, &pools());
        assert_eq!(refused.len(), 1, "{refused:?}");
        let r = &refused[0];
        assert!(
            r.contains("`making`")
                && r.contains("`host:a`")
                && r.contains("25")
                && r.contains("24"),
            "names the parent, the pool, the sum and the holding: {r}"
        );
        // Exactly the parent's holding is not over it.
        let mut rows = company();
        rows.push(holding(
            row("bench-2", "id-bench-2", Some("id-making")),
            "host:a",
            16,
        ));
        assert_eq!(validate_station_tree(&rows, &pools()), Vec::<String>::new());
    }

    #[test]
    fn a_child_holding_a_pool_its_parent_does_not_is_refused() {
        let mut rows = company();
        rows[3] = holding(rows[3].clone(), "people:boss", 1);
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`making`") && r.contains("`people:boss`")),
            "{refused:?}"
        );
    }

    /// The root holds every pool whole: its children are judged against
    /// the pool's capacity, and an unknown capacity cannot be allocated.
    #[test]
    fn the_roots_children_are_judged_against_the_pool() {
        let mut rows = company();
        rows[1]
            .allocation
            .insert("host:a".into(), Quantity::from(33_u64));
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`host:a`") && r.contains("33") && r.contains("32")),
            "{refused:?}"
        );
        let mut rows = company();
        rows[2] = holding(rows[2].clone(), "people:boss", 1);
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`people:boss`") && r.contains("unknown")),
            "{refused:?}"
        );
        let mut rows = company();
        rows[2] = holding(rows[2].clone(), "host:undeclared", 1);
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`running`") && r.contains("`host:undeclared`")),
            "{refused:?}"
        );
    }

    #[test]
    fn the_root_declares_no_allocation_because_it_holds_the_pools() {
        let mut rows = company();
        rows[0] = holding(rows[0].clone(), "host:a", 32);
        let refused = validate_station_tree(&rows, &pools());
        assert!(
            refused
                .iter()
                .any(|r| r.contains("`acme`") && r.contains("root")),
            "{refused:?}"
        );
    }

    /// Rows with no id stand outside the tree and are not judged by it —
    /// additive only: every row before this car is one.
    #[test]
    fn a_row_outside_the_tree_is_not_judged_by_it() {
        let mut rows = company();
        let mut legacy = row("legacy", "unused", None);
        legacy.id = None;
        legacy.mode = None;
        rows.push(legacy);
        assert_eq!(validate_station_tree(&rows, &pools()), Vec::<String>::new());
        assert_eq!(tree_rows(&rows).len(), 4);
        assert_eq!(address_of(&rows, "legacy"), None);
        assert!(
            validate_station_tree(&[], &[]).is_empty(),
            "no tree is not a broken tree"
        );
    }

    #[test]
    fn a_subtree_is_its_root_then_its_descendants_depth_first() {
        let rows = company();
        let nodes = subtree(&rows, &[], "making").expect("making is a tree row");
        let walked: Vec<(&str, &str, usize)> = nodes
            .iter()
            .map(|n| (n.station.name.as_str(), n.address.as_str(), n.depth))
            .collect();
        assert_eq!(
            walked,
            vec![
                ("making", "/acme/making", 1),
                ("bench", "/acme/making/bench", 2)
            ]
        );
        assert_eq!(nodes[0].children, vec!["bench".to_string()]);
        let whole = subtree(&rows, &[], "id-root").expect("an id names a row too");
        let names: Vec<&str> = whole.iter().map(|n| n.station.name.as_str()).collect();
        assert_eq!(names, vec!["acme", "making", "bench", "running"]);
        assert!(
            subtree(&rows, &[], "nowhere")
                .unwrap_err()
                .contains("nowhere")
        );
    }

    // -- the station a claim stands at (D1 of design 305cf4ce) -------------

    const ROOT: &str = "id-company";
    const ENGINEERING: &str = "id-engineering";
    const BUILD: &str = "id-build";
    const REVIEW: &str = "id-review";

    /// The live shape in miniature: a company, its engineering station
    /// owning the protocol, a `build` station holding by predicate, a
    /// `review` station steps address by `at` — and, under `build` so
    /// each would be the DEEPEST holder, the two rows a claim never
    /// stands at: a generated-namespace row authored into the tree (as
    /// `q.platform-admin.task` is, under executive) and a per-actor lens
    /// (as `my-watchlist` is).
    fn claim_tree() -> Vec<StationSpec> {
        let mut build = row("build", BUILD, Some(ENGINEERING));
        build.predicate = StationPredicate {
            kind: Some("door-kind".into()),
            step: Some(crate::station_queue::StepMatch {
                slug: Some("build".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut generated = row("q.platform-admin.task", "id-q", Some(BUILD));
        generated.predicate = StationPredicate {
            step: Some(crate::station_queue::StepMatch {
                kind: Some("task".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut lens = row("my-watchlist", "id-mine", Some(BUILD));
        lens.predicate = StationPredicate {
            metadata_equals: BTreeMap::from([(
                "submitted_by".to_string(),
                crate::station_queue::SELF.to_string(),
            )]),
            ..Default::default()
        };
        vec![
            row("company", ROOT, None),
            row("engineering", ENGINEERING, Some(ROOT)),
            build,
            row("review", REVIEW, Some(ENGINEERING)),
            generated,
            lens,
        ]
    }

    /// `door-kind`, owned by engineering: `file` stands `at` review by
    /// its protocol default, `build` and `note` declare no placement.
    fn door_protocol() -> crate::registry::WorkflowSpec {
        let step = |title: &str, defaults: serde_json::Value| crate::registry::StepSpec {
            title: title.into(),
            kind: "task".into(),
            ready_when: "true".into(),
            title_template: title.into(),
            metadata_defaults: defaults,
            ..Default::default()
        };
        let mut wf = crate::registry::WorkflowSpec::platform_seed(
            "door-kind",
            "Door kind",
            "test",
            vec!["custom".into()],
            vec![
                step("build", serde_json::json!({})),
                step("file", serde_json::json!({ AT_KEY: REVIEW })),
                step("note", serde_json::json!({})),
            ],
        );
        wf.metadata = serde_json::json!({ OWNER_KEY: ENGINEERING });
        wf
    }

    fn door_packet() -> (boss_core::job::Job, Vec<boss_core::job::Step>) {
        let mut job = boss_core::job::Job::new(
            "door-kind",
            boss_core::job::Subject::new("custom", "door"),
            "A packet at the door",
            "agent-builder",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 13).expect("a date"),
        );
        job.status = boss_core::job::JobStatus::Open;
        job.metadata = serde_json::json!({ "submitted_by": "agent-builder" });
        let steps = ["build", "file", "note"]
            .into_iter()
            .map(|slug| {
                let mut s = boss_core::job::Step::new(job.id, "task", slug, 0);
                s.spec_slug = Some(slug.into());
                s.status = boss_core::job::StepStatus::Ready;
                s
            })
            .collect();
        (job, steps)
    }

    fn stands_at(
        tree: &[StationSpec],
        protocol: Option<&crate::registry::WorkflowSpec>,
        step: &boss_core::job::Step,
    ) -> Option<String> {
        let (job, _) = door_packet();
        claim_station(tree, protocol, &job, step).map(|s| s.name.clone())
    }

    #[test]
    fn unaddressed_legacy_claims_resolve_to_the_declared_company_root() {
        let tree = company();
        let mut protocol = door_protocol();
        protocol.metadata = serde_json::json!({});
        let (_, steps) = door_packet();
        assert_eq!(
            stands_at(&tree, Some(&protocol), &steps[0]).as_deref(),
            Some("acme")
        );
        let mut invalid = steps[0].clone();
        invalid.metadata = serde_json::json!({ AT_KEY: "undeclared" });
        assert_eq!(stands_at(&tree, Some(&protocol), &invalid), None);
        let mut ambiguous = tree.clone();
        ambiguous.push(row("other-company", "other-root", None));
        assert_eq!(stands_at(&ambiguous, Some(&protocol), &steps[0]), None);
        let (job, _) = door_packet();
        let resolution = resolve_claim_station(&tree, Some(&protocol), &job, &steps[0])
            .expect("the declared active root");
        assert_eq!(resolution.station.id.as_deref(), Some("id-root"));
        assert_eq!(resolution.method, "root-fallback");
        assert_eq!(resolution.reason, Some("unaddressed legacy packet"));
    }

    /// D1's order: the step's `at` first — on the row, else its protocol
    /// step's default — and only then the deepest tree station whose
    /// queue holds the packet on that step's account.
    #[test]
    fn a_claim_stands_at_its_steps_at_and_else_at_the_deepest_station_holding_it() {
        let (tree, wf) = (claim_tree(), door_protocol());
        let (_, steps) = door_packet();
        let [build, file, note] = [&steps[0], &steps[1], &steps[2]];
        // The protocol default's `at`, though `build`'s predicate holds
        // the packet deeper elsewhere would not apply to this step.
        assert_eq!(stands_at(&tree, Some(&wf), file).as_deref(), Some("review"));
        // The row's own `at` wins over the default and over a deeper
        // predicate holder (`build` holds the `build` step).
        let mut moved = build.clone();
        moved.metadata = serde_json::json!({ AT_KEY: ENGINEERING });
        assert_eq!(
            stands_at(&tree, Some(&wf), &moved).as_deref(),
            Some("engineering")
        );
        // No `at`: the deepest holder. `build` holds the build step by
        // its predicate (depth 2) below engineering and the company,
        // which hold it by the protocol's owner.
        assert_eq!(stands_at(&tree, Some(&wf), build).as_deref(), Some("build"));
        // `note` matches no predicate: the owner's address holds it, and
        // engineering is deeper than the company.
        assert_eq!(
            stands_at(&tree, Some(&wf), note).as_deref(),
            Some("engineering")
        );
    }

    #[test]
    fn explicit_claim_addresses_need_no_subtree_reads() {
        let mut tree = claim_tree();
        let wf = door_protocol();
        let (job, steps) = door_packet();
        // An inactive row with the same id must not mask the active row.
        let mut retired = row("retired-review", REVIEW, Some(ENGINEERING));
        retired.status = WorkflowStatus::Retired;
        tree.insert(0, retired);
        let bulk = ClaimPlaces::of(&tree);
        let before = SUBTREE_READS.get();
        for (metadata, expected) in [
            (serde_json::json!({}), Some("review")),
            (
                serde_json::json!({ AT_KEY: ENGINEERING }),
                Some("engineering"),
            ),
            (serde_json::json!({ AT_KEY: "id-q" }), None),
            (serde_json::json!({ AT_KEY: "missing" }), None),
            (serde_json::json!({ AT_KEY: 7 }), None),
            (serde_json::json!({ AT_KEY: null }), None),
        ] {
            let mut step = steps[1].clone();
            step.metadata = metadata;
            let resolved = resolve_claim_station(&tree, Some(&wf), &job, &step);
            let indexed = bulk.resolve(&tree, Some(&wf), &job, &step);
            for answer in [resolved, indexed] {
                assert_eq!(
                    answer.map(|answer| (answer.station.name.as_str(), answer.method)),
                    expected.map(|name| (name, "declared-at")),
                    "{:?}",
                    step.metadata
                );
            }
        }
        assert_eq!(SUBTREE_READS.get() - before, 0);
    }

    /// The answer is never a generated `q.`/`a.` name — not the rows the
    /// projection writes (outside the tree), and not one authored INTO the
    /// tree, which here holds every task step deeper than `build` — and
    /// never a per-actor lens, which, bound to nobody, holds nothing.
    #[test]
    fn a_claim_never_stands_at_a_generated_name_or_a_per_actor_lens() {
        let (tree, wf) = (claim_tree(), door_protocol());
        let (_, steps) = door_packet();
        for step in &steps {
            let at = stands_at(&tree, Some(&wf), step);
            assert!(
                at.as_deref()
                    .is_some_and(|n| !n.starts_with("q.") && !n.starts_with("a.")),
                "{:?} stands at {at:?}",
                step.spec_slug
            );
            assert_ne!(at.as_deref(), Some("my-watchlist"));
        }
        // An `at` naming the generated row is no placement: nothing is
        // recorded rather than a generated name or a guess past it.
        let mut generated = steps[0].clone();
        generated.metadata = serde_json::json!({ AT_KEY: "id-q" });
        assert_eq!(stands_at(&tree, Some(&wf), &generated), None);
        assert!(crate::station_projection::in_derived_namespace(
            &crate::station_projection::station_name(&crate::station_projection::Constraint {
                step_kind: "task".into(),
                role: "platform-admin".into(),
            })
        ));
        assert!(crate::station_projection::in_derived_namespace(
            &crate::station_projection::agent_station_name(
                &crate::station_projection::AgentConstraint {
                    role: "platform-admin".into(),
                    model: "opus-5[1m]".into(),
                }
            )
        ));
        assert!(!crate::station_projection::in_derived_namespace("build"));
    }

    /// A declared `at` decides alone: one that names no ACTIVE tree row,
    /// or is no string, records nothing rather than fall through to a
    /// station the step never named. Without the pinned protocol only a
    /// row's own `at` can answer — an address cannot be judged — and with
    /// no tree there is nothing to stand at.
    #[test]
    fn a_claim_records_nothing_it_cannot_resolve_from_the_tree() {
        let (tree, wf) = (claim_tree(), door_protocol());
        let (_, steps) = door_packet();
        for bad in [
            serde_json::json!("id-retired"),
            serde_json::json!(""),
            serde_json::json!(7),
        ] {
            let mut step = steps[0].clone();
            step.metadata = serde_json::json!({ AT_KEY: bad });
            assert_eq!(stands_at(&tree, Some(&wf), &step), None, "at {bad}");
        }
        let mut retired = tree.clone();
        if let Some(review) = retired.iter_mut().find(|s| s.name == "review") {
            review.status = WorkflowStatus::Retired;
        }
        assert_eq!(stands_at(&retired, Some(&wf), &steps[1]), None);
        assert_eq!(stands_at(&tree, None, &steps[0]), None);
        let mut placed = steps[0].clone();
        placed.metadata = serde_json::json!({ AT_KEY: REVIEW });
        assert_eq!(stands_at(&tree, None, &placed).as_deref(), Some("review"));
        assert_eq!(stands_at(&[], Some(&wf), &steps[0]), None);
    }

    /// Two stations holding the step at one depth: the first by name, so
    /// the record is a function of the tree and not of the order rows
    /// were read in.
    #[test]
    fn a_depth_tie_goes_to_the_first_station_by_name() {
        let wf = door_protocol();
        let (_, steps) = door_packet();
        let mut tree = claim_tree();
        let mut twin = tree
            .iter()
            .find(|s| s.name == "build")
            .cloned()
            .expect("build is in the tree");
        twin.name = "assembly".into();
        twin.id = Some("id-assembly".into());
        tree.push(twin);
        assert_eq!(
            stands_at(&tree, Some(&wf), &steps[0]).as_deref(),
            Some("assembly")
        );
        tree.reverse();
        assert_eq!(
            stands_at(&tree, Some(&wf), &steps[0]).as_deref(),
            Some("assembly")
        );
    }

    /// The machine a row is attributed to is the one standing at its
    /// station, else at the nearest station above it that has one, the
    /// root's last (design 3d91184f D2). A row naming no station starts
    /// at the root.
    #[test]
    fn the_nearest_machine_stands_at_the_station_or_the_nearest_above_it() {
        let tree = company();
        let machines = [("m-root", Some("id-root")), ("m-making", Some("id-making"))];
        assert_eq!(
            nearest_host(Some("id-making"), &tree, machines),
            Ok("m-making")
        );
        // bench has none of its own; making, its parent, does.
        assert_eq!(
            nearest_host(Some("id-bench"), &tree, machines),
            Ok("m-making")
        );
        // running has none and its parent is the root.
        assert_eq!(
            nearest_host(Some("id-running"), &tree, machines),
            Ok("m-root")
        );
        assert_eq!(nearest_host(None, &tree, machines), Ok("m-root"));
    }

    /// Every way the walk cannot answer is REFUSED by name, never read as
    /// the root: an unknown or retired station, two machines at one
    /// station, a tree with no root, a broken parent chain, and a chain
    /// that reaches the root with no machine at all (an empty or unread
    /// row list among them).
    #[test]
    fn a_walk_that_cannot_answer_is_refused_never_the_root() {
        let tree = company();
        let root_only = [("m-root", Some("id-root"))];
        let unknown = nearest_host(Some("id-nowhere"), &tree, root_only);
        assert_eq!(
            unknown,
            Err("station id-nowhere is no active station of the tree".to_string())
        );

        let mut retired = company();
        retired[1].status = WorkflowStatus::Retired;
        assert!(nearest_host(Some("id-making"), &retired, root_only).is_err());

        let twins = [("m-a", Some("id-making")), ("m-b", Some("id-making"))];
        let both = nearest_host(Some("id-bench"), &tree, twins).unwrap_err();
        assert!(both.contains("m-a") && both.contains("m-b"), "{both}");

        let mut rootless = company();
        rootless[0].parent = Some("id-bench".into());
        assert!(nearest_host(None, &rootless, root_only).is_err());

        let mut broken = company();
        broken[3].parent = Some("id-gone".into());
        assert!(nearest_host(Some("id-bench"), &broken, root_only).is_err());

        let none: [(&str, Option<&str>); 0] = [];
        let empty = nearest_host(Some("id-bench"), &tree, none).unwrap_err();
        assert!(empty.contains("no machine"), "{empty}");
        assert!(nearest_host(Some("id-bench"), &[], root_only).is_err());
    }
}
