//! A GATE REQUEST IS BOUND TO ITS NODE AT SUBMISSION (design f0a10a23
//! car 2, as David amended it on 2026-12-10 ~01:45Z:
//! `amendment_20261210T0145Z_david_node_chosen_at_submission`; backlog
//! 739d417d, item 7b5756bf).
//!
//! A gate's request is immutable from the moment it is submitted: its
//! bytes are retained and hashed then, and the gates station's capacity
//! is taken later, at the send, against those same bytes
//! (`reservation::create_judged_on`). So the node cannot be chosen at the
//! send. It is chosen when the request is rendered: the declared gate
//! host with the most free capacity then, less the requests already
//! waiting for it (backlog 7fe00359), ties to the first declared
//! (w-1). The request carries it — a required `kubernetes.io/hostname`
//! match on every required node-selector term, and that host's claim on
//! the gate volume — and the reservation then takes only that host's
//! share of the station's capacity (the reservation module's claims).
//!
//! THE HOSTS ARE THE SHIPPED gates.toml's `[[station.gate_hosts]]` rows,
//! the launcher's own tree, CHECKED AGAINST THE RECORD (`hosts_on_row`):
//! a host counts only when the live gates row allocates `host:<node>`,
//! and only while the hosts so far fit the row's capacity. The seed
//! loader keeps the hosts off the published row (car 1), so the row says
//! which nodes and how much in all, and the file says how much each and
//! on which claim. A launcher older or newer than the row therefore uses
//! only the hosts both agree on, and a request with no host left is
//! rendered unbound, which is the request every gate made before this car.
//!
//! Each host's share is a RANGE of the one sequence of claim objects, in
//! declared order (w-1 0..3, then w-4 3..4), so the live claims 0..2 stay
//! w-1's and `infra/cluster/undeclared-objects.sh` still declares every
//! claim from `CLAIM_PREFIX`<index>. The node is recorded on the gate-run
//! instead of renamed into the claim.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The node label a binding matches.
pub(crate) const HOSTNAME_KEY: &str = "kubernetes.io/hostname";
/// The gate volume whose claim is the host's (gate-runner.yaml names it
/// `gate-disk`; the container is `gate`).
pub(crate) const GATE_VOLUME: &str = "gate-disk";

/// The container that runs `run.sh` and reads the host's disk env.
pub(crate) const GATE_CONTAINER: &str = "gate";
/// The env `run.sh` arms its gate-disk guard with (car 4).
pub(crate) const GATE_DISK_ENV: &str = "GATE_DISK";
/// A shared-scratch host's floor, as `run.sh`'s `gate_scratch_floor`
/// reads it (car 4); nothing else sets these names.
pub(crate) const FLOOR_ENV: [&str; 2] = ["GATE_HOST_MIN_FREE_GB", "GATE_HOST_KEEP_FREE_PCT"];

/// The disk a gate host's claim lives on, as its gates.toml row declares
/// it (`disk`, and a shared-scratch host's `min_free_gb`/`keep_free_pct`,
/// judged by the seed loader). The request carries it onto the gate
/// container's env (design f0a10a23 car 5): run.sh arms the device guard
/// that matches (`GATE_DISK`), and on a shared disk judges the host's
/// floor before it writes anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum HostDisk {
    /// The node's own gate drive (w-1): `GATE_DISK=required`, the value
    /// gate-runner.yaml already renders, so binding w-1 changes no env.
    #[default]
    Dedicated,
    /// A directory on the node's scratch filesystem, shared with builds
    /// (w-4): `GATE_DISK=shared-scratch` and the host row's floor.
    SharedScratch {
        min_free_gb: u32,
        keep_free_pct: u32,
    },
}

impl HostDisk {
    /// The `GATE_DISK` value run.sh's guard reads for this kind.
    pub(crate) const fn gate_disk(self) -> &'static str {
        match self {
            HostDisk::Dedicated => "required",
            HostDisk::SharedScratch { .. } => "shared-scratch",
        }
    }
}

/// One node's share of the gates station's capacity, as this launcher
/// may use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GateHost {
    pub(crate) node: String,
    pub(crate) claim: String,
    /// How many gates the host runs at once (its row's count).
    pub(crate) capacity: usize,
    /// The first index of this host's range of claim objects.
    pub(crate) first: usize,
    /// The disk its claim lives on, carried onto the gate's env.
    pub(crate) disk: HostDisk,
}

impl GateHost {
    pub(crate) fn range(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.capacity
    }
}

/// A host as the shipped gates.toml declares it: (node, claim, capacity,
/// disk), in declared order.
pub(crate) type DeclaredHost = (String, String, usize, HostDisk);

/// PURE: the declared hosts — (node, claim, capacity, disk), in declared
/// order — the gates row agrees on: allocated `host:<node>` on the row,
/// and within its `max` in all, each given its range of claim indices.
pub(crate) fn hosts_on_row(declared: &[DeclaredHost], row: &Value, max: usize) -> Vec<GateHost> {
    let allocated = |node: &str| {
        row.pointer("/allocation")
            .and_then(|a| a.get(format!("host:{node}")))
            .is_some_and(|q| match q {
                Value::String(s) => s.trim().parse::<f64>().is_ok_and(|n| n > 0.0),
                Value::Number(n) => n.as_f64().is_some_and(|n| n > 0.0),
                _ => false,
            })
    };
    let mut hosts = Vec::new();
    let mut first = 0;
    for (node, claim, capacity, disk) in declared {
        if !allocated(node) || first + capacity > max {
            continue;
        }
        hosts.push(GateHost {
            node: node.clone(),
            claim: claim.clone(),
            capacity: *capacity,
            first,
            disk: *disk,
        });
        first += capacity;
    }
    hosts
}

/// The ops verb whose recorded run proves a node's gate volume
/// (infra/ops/verbs/prove-gate-volume.json, infra/forge/prove-gate-volume.sh).
pub(crate) const PROOF_VERB: &str = "prove-gate-volume";

/// The read that finds every recorded run of [`PROOF_VERB`], on any node:
/// narrowed at the server by the containment door, url-encoded through
/// `job::QUERY_VALUE` like every other `metadata=` caller, and full so
/// each request carries its `execute` step. The door takes only flat
/// string values (`boss_jobs::metadata_containment`), so the node, an
/// element of `args`, is judged on the rows ([`proof_of`]).
pub(crate) fn proof_query() -> String {
    let doc = json!({"verb": PROOF_VERB}).to_string();
    format!(
        "/api/jobs?kind=ops-request&full=true&limit=200&metadata={}",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// PURE: the line that proves `node`'s gate volume, read off the record
/// [`proof_query`] answered (`body`), or why the record does not prove it.
///
/// A HOST IS PROVEN BY ONE RECORDED RUN THAT SHOWED ITS EFFECT (review
/// 44e711b4 A4): an ops-request of [`PROOF_VERB`] on exactly `node`,
/// whose `execute` step is completed and reads, through the one
/// classifier (`boss_jobs::ops_execution`), as an exit 0 with the
/// effect line the runner matched against the verb file's `effect`
/// pattern, that line naming `node`. The verb prints that line only
/// after it read the marker back, and a later failed or refused run
/// does not remove the marker, so one is enough — w-1's two (690b7fa7,
/// 4c56af06) prove it as before. Everything else fails closed: an
/// answer with no list, a page smaller than its total (a limit is not a
/// filter), rows for another node or, from a server that ignored
/// `metadata=`, another verb (re-read here), and an empty read, which a
/// denied read scope answers too.
pub(crate) fn proof_of(node: &str, body: Option<&Value>) -> std::result::Result<String, String> {
    use boss_jobs::ops_execution::{Effect, Execution, of_packet};
    let asked = format!("{PROOF_VERB} {node}");
    let body = body.ok_or_else(|| format!("the read of {asked}'s record answered nothing"))?;
    let rows = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("the read of {asked}'s record is not a list"))?;
    let total = body
        .get("total")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the read of {asked}'s record carries no total"))?;
    if usize::try_from(total).unwrap_or(usize::MAX) > rows.len() {
        return Err(format!(
            "the read of {asked}'s record holds {} of its {total} rows; a limit is not a filter",
            rows.len()
        ));
    }
    let effect = format!("{PROOF_VERB}: PROVEN {node} device ");
    rows.iter()
        .filter(|r| {
            r.pointer("/metadata/verb").and_then(Value::as_str) == Some(PROOF_VERB)
                && r.pointer("/metadata/args") == Some(&json!([node]))
        })
        .find_map(|r| match of_packet(r) {
            Some(Execution::Answered {
                effect: Effect::Shown(line),
            }) if line.starts_with(&effect) => Some(line),
            _ => None,
        })
        .ok_or_else(|| {
            format!(
                "no {asked} that showed its effect is recorded ({} row(s) read); \
                 run that ops verb before a gate is bound to {node}",
                rows.len()
            )
        })
}

/// PURE: the hosts a new request may be bound to, each judged by its
/// proof, in declared order and with its range kept; and a line naming
/// each host skipped and why.
pub(crate) fn offered(
    judged: Vec<(GateHost, std::result::Result<String, String>)>,
) -> (Vec<GateHost>, Vec<String>) {
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for (host, proof) in judged {
        match proof {
            Ok(_) => kept.push(host),
            Err(why) => skipped.push(format!(
                "gate host {} is not offered to this request: its gate volume is not proven \
                 by the record — {why}",
                host.node
            )),
        }
    }
    (kept, skipped)
}

const REQUIRED_TERMS: &str = "/spec/template/spec/affinity/nodeAffinity/\
    requiredDuringSchedulingIgnoredDuringExecution/nodeSelectorTerms";

fn is_hostname(expression: &Value) -> bool {
    expression.get("key").and_then(Value::as_str) == Some(HOSTNAME_KEY)
}

/// PURE: bind a rendered gate Job to `host`: every required node-selector
/// term also requires the host's node (terms are ORed, so one term without
/// it would let the pod land elsewhere), and the gate volume mounts the
/// host's claim, and the gate container carries the host's disk kind and,
/// on a shared disk, its floor (car 5: what car 4's run.sh reads). Refuses
/// a Job with no required term, no gate volume or no gate container
/// declaring `GATE_DISK`: it is not a gate request this binding
/// understands.
pub(crate) fn bind(job: &mut Value, host: &GateHost) -> Result<()> {
    let terms = job
        .pointer_mut(REQUIRED_TERMS)
        .and_then(Value::as_array_mut)
        .filter(|t| !t.is_empty())
        .context("the gate Job has no required node-selector term to bind a node to")?;
    for term in terms.iter_mut() {
        let term = term
            .as_object_mut()
            .context("a node-selector term is not an object")?;
        let expressions = term
            .entry("matchExpressions")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .context("a node-selector term's matchExpressions is not a list")?;
        if expressions.iter().any(is_hostname) {
            bail!("the gate Job is already bound to a node");
        }
        expressions.push(json!({"key": HOSTNAME_KEY, "operator": "In", "values": [host.node]}));
    }
    let slot = gate_claim_mut(job)
        .with_context(|| format!("the gate Job mounts no `{GATE_VOLUME}` claim"))?;
    *slot = json!(host.claim);
    bind_disk(job, host.disk)
}

/// The pod-spec lists a container may stand in: gate-runner.yaml renders
/// `gate` as an init container, after the postgres native sidecar.
const CONTAINER_LISTS: [&str; 2] = ["initContainers", "containers"];

fn is_gate(container: &Value) -> bool {
    container.get("name").and_then(Value::as_str) == Some(GATE_CONTAINER)
}

fn gate_env_mut(job: &mut Value) -> Option<&mut Vec<Value>> {
    let spec = job.pointer_mut("/spec/template/spec")?.as_object_mut()?;
    spec.iter_mut()
        .filter(|(list, _)| CONTAINER_LISTS.contains(&list.as_str()))
        .filter_map(|(_, cs)| cs.as_array_mut())
        .flat_map(|cs| cs.iter_mut())
        .find(|c| is_gate(c))?
        .get_mut("env")?
        .as_array_mut()
}

fn gate_env(job: &Value) -> Option<&Vec<Value>> {
    let spec = job.pointer("/spec/template/spec")?;
    CONTAINER_LISTS
        .iter()
        .filter_map(|list| spec.get(*list).and_then(Value::as_array))
        .flat_map(|cs| cs.iter())
        .find(|c| is_gate(c))?
        .get("env")?
        .as_array()
}

fn env_named<'a>(env: &'a [Value], name: &str) -> Option<&'a Value> {
    env.iter()
        .find(|e| e.get("name").and_then(Value::as_str) == Some(name))
}

/// The host's disk onto the gate container's env (design f0a10a23 car 5;
/// what car 4 left owed). `GATE_DISK` takes the host's kind — w-1's
/// `required` is the rendered value, so a w-1 binding leaves the env as
/// it was — and a shared-scratch host appends its floor, which the
/// rendered manifest never carries: run.sh holds no default of its own
/// and refuses a gate that reaches it without one.
fn bind_disk(job: &mut Value, disk: HostDisk) -> Result<()> {
    let env = gate_env_mut(job).with_context(|| {
        format!("the gate Job has no `{GATE_CONTAINER}` container env to carry its disk")
    })?;
    if let Some(name) = FLOOR_ENV.iter().find(|n| env_named(env, n).is_some()) {
        bail!("the gate Job already carries `{name}`; a host's floor is set by its binding alone");
    }
    let slot = env
        .iter_mut()
        .find(|e| e.get("name").and_then(Value::as_str) == Some(GATE_DISK_ENV))
        .with_context(|| {
            format!("the `{GATE_CONTAINER}` container declares no `{GATE_DISK_ENV}`")
        })?;
    *slot = json!({"name": GATE_DISK_ENV, "value": disk.gate_disk()});
    if let HostDisk::SharedScratch {
        min_free_gb,
        keep_free_pct,
    } = disk
    {
        for (name, value) in FLOOR_ENV.into_iter().zip([min_free_gb, keep_free_pct]) {
            env.push(json!({"name": name, "value": value.to_string()}));
        }
    }
    Ok(())
}

/// PURE: the node a gate Job is bound to — the one hostname every
/// required term names — or `None` for an unbound Job (every gate made
/// before this car, or by hand), which counts against every host.
pub(crate) fn bound_node(job: &Value) -> Option<String> {
    let mut node: Option<String> = None;
    for term in job.pointer(REQUIRED_TERMS)?.as_array()? {
        let named = term
            .get("matchExpressions")
            .and_then(Value::as_array)?
            .iter()
            .find(|e| is_hostname(e))?;
        let values = named.get("values").and_then(Value::as_array)?;
        let [one] = values.as_slice() else {
            return None;
        };
        let one = one.as_str()?.to_string();
        if named.get("operator").and_then(Value::as_str) != Some("In")
            || node.as_ref().is_some_and(|n| *n != one)
        {
            return None;
        }
        node = Some(one);
    }
    node
}

/// PURE: a request with its node's hostname matches taken out, for the
/// train gate's reuse comparison, which judges the environment a run is
/// given, not the node it was given it on (the amendment above). A
/// shared-scratch host's floor goes with it (car 5): no unbound request
/// carries one. The gate volume's claim and `GATE_DISK` are the rest of
/// a binding; they are aligned by [`align_claim`], because only the pair
/// says what the unbound values are.
pub(crate) fn unbind(job: &mut Value) {
    if let Some(env) = gate_env_mut(job) {
        env.retain(|e| {
            !e.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| FLOOR_ENV.contains(&n))
        });
    }
    if let Some(terms) = job
        .pointer_mut(REQUIRED_TERMS)
        .and_then(Value::as_array_mut)
    {
        for expressions in terms
            .iter_mut()
            .filter_map(|t| t.get_mut("matchExpressions").and_then(Value::as_array_mut))
        {
            expressions.retain(|e| !is_hostname(e));
        }
    }
}

fn gate_claim_mut(job: &mut Value) -> Option<&mut Value> {
    job.pointer_mut("/spec/template/spec/volumes")?
        .as_array_mut()?
        .iter_mut()
        .find(|v| v.get("name").and_then(Value::as_str) == Some(GATE_VOLUME))?
        .pointer_mut("/persistentVolumeClaim/claimName")
}

/// PURE: the claim a request's gate volume mounts — the host's own once
/// [`bind`] bound it, the manifest's (`gate`, w-1's) on an unbound one.
pub(crate) fn gate_claim(job: &Value) -> Option<&str> {
    job.pointer("/spec/template/spec/volumes")?
        .as_array()?
        .iter()
        .find(|v| v.get("name").and_then(Value::as_str) == Some(GATE_VOLUME))?
        .pointer("/persistentVolumeClaim/claimName")?
        .as_str()
}

/// PURE: when exactly one of a compared pair was bound to a node (`bound`
/// is that side, `unbound` the other, both as [`unbind`] left them), give
/// the bound side the unbound side's gate claim and `GATE_DISK` (car 5),
/// so the host's claim and disk kind are not read as a difference. A
/// claim or disk that differs between two unbound or two bound requests
/// is still a difference.
pub(crate) fn align_claim(bound: &mut Value, unbound: &Value) {
    let claim = unbound
        .pointer("/spec/template/spec/volumes")
        .and_then(Value::as_array)
        .and_then(|v| {
            v.iter()
                .find(|v| v.get("name").and_then(Value::as_str) == Some(GATE_VOLUME))
        })
        .and_then(|v| v.pointer("/persistentVolumeClaim/claimName"))
        .cloned();
    if let (Some(claim), Some(slot)) = (claim, gate_claim_mut(bound)) {
        *slot = claim;
    }
    let disk = gate_env(unbound)
        .and_then(|env| env_named(env, GATE_DISK_ENV))
        .cloned();
    if let (Some(disk), Some(env)) = (disk, gate_env_mut(bound))
        && let Some(slot) = env
            .iter_mut()
            .find(|e| e.get("name").and_then(Value::as_str) == Some(GATE_DISK_ENV))
    {
        *slot = disk;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(allocation: Value) -> Value {
        json!({"name": "gates", "version": 10, "allocation": allocation})
    }

    /// A fixture's floor, not w-4's (the row's are pinned against their
    /// sources in boss-jobs' platform_stations_bundle).
    const SHARED: HostDisk = HostDisk::SharedScratch {
        min_free_gb: 7,
        keep_free_pct: 30,
    };

    fn two() -> Vec<DeclaredHost> {
        vec![
            ("w-1".into(), "gate".into(), 3, HostDisk::Dedicated),
            ("w-4".into(), "gate-w-4".into(), 1, SHARED),
        ]
    }

    /// The shape gate-runner.yaml renders: one required term (no control
    /// plane), the gate volume on claim `gate`, and the gate container —
    /// an init container after the postgres sidecar — with
    /// GATE_DISK=required.
    fn job() -> Value {
        json!({"kind": "Job", "spec": {"template": {"spec": {
            "initContainers": [
                {"name": "postgres", "env": [{"name": "PGDATA", "value": "/pgdata"}]},
                {"name": "gate", "env": [
                    {"name": "GATE_DISK", "value": "required"},
                    {"name": "POD_NAME", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}}]}],
            "containers": [{"name": "seed-refresh", "env": []}],
            "affinity": {"nodeAffinity": {
                "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
                    {"matchExpressions": [{"key": "node-role.kubernetes.io/control-plane",
                        "operator": "DoesNotExist"}]}]},
                "preferredDuringSchedulingIgnoredDuringExecution": [{"weight": 100,
                    "preference": {"matchExpressions": [{"key": "boss.dev/purpose",
                        "operator": "In", "values": ["build"]}]}}]}},
            "volumes": [
                {"name": "gate-disk", "persistentVolumeClaim": {"claimName": "gate"}},
                {"name": "pgdata", "emptyDir": {"medium": "Memory"}}]}}}})
    }

    #[test]
    fn a_host_counts_only_where_the_row_allocates_its_node_and_within_its_capacity() {
        let declared = two();
        let ranges = |hosts: Vec<GateHost>| {
            hosts
                .into_iter()
                .map(|h| (h.node.clone(), h.range()))
                .collect::<Vec<_>>()
        };
        let both = row(json!({"host:w-1": "13", "host:w-4": "5"}));
        assert_eq!(
            ranges(hosts_on_row(&declared, &both, 4)),
            [("w-1".to_string(), 0..3), ("w-4".to_string(), 3..4)]
        );
        // The row has not converged w-4: only w-1, still 0..3.
        let old = row(json!({"host:w-1": "13"}));
        assert_eq!(
            ranges(hosts_on_row(&declared, &old, 3)),
            [("w-1".to_string(), 0..3)]
        );
        // Allocated but past the row's capacity: not used.
        assert_eq!(hosts_on_row(&declared, &both, 3).len(), 1);
        // Nothing allocated: no host, so the request stays unbound.
        assert!(hosts_on_row(&declared, &row(json!({})), 4).is_empty());
        // A zero is no allocation; the next host starts at 0.
        let w4_only = row(json!({"host:w-1": "0", "host:w-4": "5"}));
        assert_eq!(
            ranges(hosts_on_row(&declared, &w4_only, 4)),
            [("w-4".to_string(), 0..1)]
        );
    }

    #[test]
    fn a_bound_request_requires_its_node_on_every_term_and_mounts_its_hosts_claim() {
        let hosts = hosts_on_row(&two(), &row(json!({"host:w-1": "13", "host:w-4": "5"})), 4);
        let unbound = job();
        assert_eq!(bound_node(&unbound), None);
        let mut on_w4 = job();
        bind(&mut on_w4, &hosts[1]).unwrap();
        assert_eq!(bound_node(&on_w4).as_deref(), Some("w-4"));
        assert_eq!(
            on_w4.pointer("/spec/template/spec/volumes/0/persistentVolumeClaim/claimName"),
            Some(&json!("gate-w-4"))
        );
        // The control-plane exclusion is kept: the node is ANDed onto it.
        let first_term = format!("{REQUIRED_TERMS}/0/matchExpressions");
        assert_eq!(
            on_w4
                .pointer(&first_term)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(bind(&mut on_w4, &hosts[0]).is_err(), "bound once only");
        // w-1's binding keeps claim `gate`, and adds only the node.
        let mut on_w1 = job();
        bind(&mut on_w1, &hosts[0]).unwrap();
        assert_eq!(bound_node(&on_w1).as_deref(), Some("w-1"));
        // w-1's binding unbinds to the unbound request whole (its claim
        // is `gate`); w-4's differs only by its host's claim until that
        // is aligned to the unbound side's.
        let (mut a, mut b, mut c) = (on_w1, on_w4, job());
        unbind(&mut a);
        unbind(&mut b);
        unbind(&mut c);
        assert_eq!(a, c);
        assert_ne!(b, c);
        align_claim(&mut b, &c);
        assert_eq!(b, c);
        // A Job with no required term or no gate volume is refused.
        let mut bare = json!({"kind": "Job", "spec": {"template": {"spec": {}}}});
        assert!(bind(&mut bare, &hosts[0]).is_err());
    }

    fn gate_values(job: &Value) -> Vec<(String, String)> {
        gate_env(job)
            .unwrap()
            .iter()
            .filter_map(|e| Some((e["name"].as_str()?.into(), e["value"].as_str()?.into())))
            .collect()
    }

    /// DESIGN f0a10a23 CAR 5 (what car 4 left owed; backlog d20e2f1f): the
    /// request carries its host's disk onto the gate container. A w-4 gate
    /// runs run.sh with GATE_DISK=shared-scratch and its host row's floor,
    /// which run.sh reads and holds no default of; a w-1 gate's env is the
    /// rendered one, unchanged. The other containers are not touched.
    #[test]
    fn a_bound_request_carries_its_hosts_disk_and_floor_onto_the_gate_env() {
        let hosts = hosts_on_row(&two(), &row(json!({"host:w-1": "13", "host:w-4": "5"})), 4);
        assert_eq!(hosts[1].disk, SHARED);
        let mut on_w4 = job();
        bind(&mut on_w4, &hosts[1]).unwrap();
        let env = gate_values(&on_w4);
        assert_eq!(
            env,
            [
                ("GATE_DISK".to_string(), "shared-scratch".to_string()),
                ("GATE_HOST_MIN_FREE_GB".to_string(), "7".to_string()),
                ("GATE_HOST_KEEP_FREE_PCT".to_string(), "30".to_string()),
            ],
            "the gate's env (POD_NAME has no plain value, so it is not listed)"
        );
        for other in [
            "/spec/template/spec/initContainers/0",
            "/spec/template/spec/containers",
        ] {
            assert_eq!(
                on_w4.pointer(other),
                job().pointer(other),
                "{other} is not the gate"
            );
        }
        let mut on_w1 = job();
        bind(&mut on_w1, &hosts[0]).unwrap();
        assert_eq!(
            on_w1.pointer("/spec/template/spec/initContainers"),
            job().pointer("/spec/template/spec/initContainers"),
            "w-1's binding leaves the rendered env as it was"
        );
        // The train's comparison sets the whole binding aside: a w-4 gate
        // reads as the unbound request once unbound and aligned.
        let (mut b, mut c) = (on_w4, job());
        unbind(&mut b);
        unbind(&mut c);
        align_claim(&mut b, &c);
        assert_eq!(b, c);
        // No gate container declaring GATE_DISK, or a floor already in
        // the request: refused, not bound half-way.
        let mut no_disk = job();
        no_disk["spec"]["template"]["spec"]["initContainers"][1]["env"] = json!([]);
        assert!(bind(&mut no_disk, &hosts[1]).is_err());
        let mut typed = job();
        typed["spec"]["template"]["spec"]["initContainers"][1]["env"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "GATE_HOST_MIN_FREE_GB", "value": "1"}));
        assert!(bind(&mut typed, &hosts[1]).is_err());
    }

    /// The effect line ops-request 690b7fa7 recorded for w-1 on
    /// 2026-11-11, the shape the verb file's `effect` pattern matches.
    fn proven_line(node: &str) -> String {
        format!(
            "prove-gate-volume: PROVEN {node} device 66311 marker /gate-runs/.gate-volume — \
             Job gate-volume-proof completed on {node}, and its log reads the marker back: \
             proven 2026-11-11T20:11:50Z node={node}"
        )
    }

    /// One recorded run of the proof verb, as `GET /api/jobs?full=true`
    /// lists it: the request's metadata and its completed `execute` step.
    fn request(node: &str, execute: Value) -> Value {
        json!({
            "id": "690b7fa7-ed1e-4f14-ada8-64f1812b54a4",
            "kind": "ops-request",
            "status": "closed",
            "opened_at": "2026-11-11T20:11:39.922006Z",
            "metadata": {"verb": PROOF_VERB, "args": [node], "host": "forge"},
            "steps": [
                {"spec_slug": "filed", "status": "completed", "metadata": {}},
                {"spec_slug": "execute", "status": "completed", "metadata": execute},
            ],
        })
    }

    fn answered(effect: Value) -> Value {
        let mut md = json!({"disposition": "answered", "exit_code": "0", "output": "ran\n"});
        md.as_object_mut()
            .unwrap()
            .extend(effect.as_object().unwrap().clone());
        md
    }

    fn list(rows: Vec<Value>) -> Value {
        let total = rows.len();
        json!({"data": rows, "total": total})
    }

    /// REVIEW 44e711b4 A4 (car faf4418e, 2026-12-10): a host with a
    /// gates.toml row and a live allocation was offered whether or not its
    /// gate volume had been proven, so once car 5 adds w-4's row a gate
    /// could bind to w-4 before `prove-gate-volume w-4` runs, be refused
    /// red by run.sh (".gate-volume is absent"), and never move back to
    /// w-1. The proof is READ OFF THE RECORD — the verb's ops-request and
    /// the effect line its runner matched — never a local belief.
    #[test]
    fn a_host_is_proven_only_by_a_recorded_proof_that_showed_its_effect() {
        // w-1 as the record holds it today (690b7fa7, 4c56af06): proven.
        let w1 = list(vec![request(
            "w-1",
            answered(json!({"effect": proven_line("w-1")})),
        )]);
        assert_eq!(proof_of("w-1", Some(&w1)), Ok(proven_line("w-1")));

        // Nothing recorded for w-4 (an empty read, which a denied scope
        // also answers): not proven, and the reason names the verb.
        let none = proof_of("w-4", Some(&list(vec![]))).unwrap_err();
        assert!(none.contains("prove-gate-volume w-4"), "{none}");

        // A read that answered nothing, or no list, is not a proof.
        assert!(proof_of("w-4", None).is_err());
        assert!(proof_of("w-4", Some(&json!({"error": "denied"}))).is_err());

        // A server that ignored `metadata=` answers other verbs and other
        // nodes; the rows are re-read, so w-1's proof never proves w-4.
        let ignored = list(vec![
            request("w-1", answered(json!({"effect": proven_line("w-1")}))),
            {
                let mut other = request("w-4", answered(json!({"effect": proven_line("w-4")})));
                other["metadata"]["verb"] = json!("node-disk-usage");
                other
            },
        ]);
        assert!(proof_of("w-4", Some(&ignored)).is_err());

        // A page smaller than its total is refused rather than judged.
        let mut partial = list(vec![request(
            "w-4",
            answered(json!({"effect": proven_line("w-4")})),
        )]);
        partial["total"] = json!(51);
        let why = proof_of("w-4", Some(&partial)).unwrap_err();
        assert!(why.contains("51"), "{why}");

        // Runs that did not show the effect prove nothing: a failed proof,
        // a refusal, an exit 0 whose effect was unproven or undeclared,
        // an effect line naming another node, and one still executing.
        let failed = json!({"disposition": "answered", "exit_code": "1", "output": "FAILED\n"});
        let refused = json!({"disposition": "refused", "reason": "not allowlisted"});
        let unproven = answered(json!({"effect_unproven": "no effect line"}));
        let undeclared = answered(json!({}));
        let elsewhere = answered(json!({"effect": proven_line("w-1")}));
        for execute in [failed, refused, unproven, undeclared, elsewhere] {
            let body = list(vec![request("w-4", execute.clone())]);
            assert!(proof_of("w-4", Some(&body)).is_err(), "{execute}");
        }
        let mut running = request("w-4", answered(json!({"effect": proven_line("w-4")})));
        running["steps"][1]["status"] = json!("active");
        assert!(proof_of("w-4", Some(&list(vec![running]))).is_err());

        // One proof that showed its effect is enough beside failed ones:
        // the marker a proof writes is not removed by a later failure, and
        // run.sh still compares the devices on every gate.
        let mixed = list(vec![
            request(
                "w-4",
                json!({"disposition": "answered", "exit_code": "78", "output": "refused\n"}),
            ),
            request("w-4", answered(json!({"effect": proven_line("w-4")}))),
        ]);
        assert_eq!(proof_of("w-4", Some(&mixed)), Ok(proven_line("w-4")));
    }

    /// The read is narrowed to the verb by a document the containment
    /// door accepts: flat string values only, so the node is judged on
    /// the rows. (A first draft put `args: [node]` in it, and the door
    /// refused it 400 — fail closed, so w-1 went unoffered.)
    #[test]
    fn the_proof_read_is_narrowed_to_the_verb_by_a_document_the_door_accepts() {
        let q = proof_query();
        assert!(q.starts_with("/api/jobs?kind=ops-request&full=true&limit=200&metadata="));
        let doc = q.split("metadata=").nth(1).unwrap();
        let doc = percent_encoding::percent_decode_str(doc)
            .decode_utf8()
            .unwrap();
        let parsed = boss_jobs::metadata_containment::parse(&doc).unwrap();
        assert_eq!(Value::Object(parsed), json!({"verb": "prove-gate-volume"}));
    }

    /// A host without a recorded proof is skipped, with its reason, and
    /// the hosts kept keep their ranges: the bay is taken at the send
    /// against the unfiltered hosts, so a range must never shift.
    #[test]
    fn an_unproven_host_is_skipped_with_its_reason_and_ranges_are_kept() {
        let hosts = hosts_on_row(&two(), &row(json!({"host:w-1": "13", "host:w-4": "5"})), 4);
        let judged = vec![
            (hosts[0].clone(), Ok(proven_line("w-1"))),
            (
                hosts[1].clone(),
                Err("no prove-gate-volume w-4 is recorded".to_string()),
            ),
        ];
        let (kept, skipped) = offered(judged);
        assert_eq!(kept, vec![hosts[0].clone()]);
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("w-4"), "{}", skipped[0]);
        assert!(skipped[0].contains("no prove-gate-volume w-4 is recorded"));

        // w-1 unproven, w-4 proven: w-4 keeps 3..4, never renumbered to 0.
        let judged = vec![
            (hosts[0].clone(), Err("unreadable".to_string())),
            (hosts[1].clone(), Ok(proven_line("w-4"))),
        ];
        let (kept, skipped) = offered(judged);
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].node.as_str(), kept[0].range()), ("w-4", 3..4));
        assert!(skipped[0].contains("w-1") && skipped[0].contains("unreadable"));

        // Every host proven: every host offered, nothing said.
        let judged = hosts
            .iter()
            .map(|h| (h.clone(), Ok(proven_line(&h.node))))
            .collect();
        let (kept, skipped) = offered(judged);
        assert_eq!(kept, hosts);
        assert!(skipped.is_empty());
    }
}
