//! THE BAY IS TAKEN BEFORE THE JOB EXISTS (backlog ac8d3157).
//!
//! Admission at the gate bound was a READ followed by a CREATE: count the
//! live gate Jobs, and if the count was under the bound, create one. Two
//! launchers that read the same free bay both started. Measured over three
//! days to 2026-10-17 (policy v7-v9, bound 3): 147 car launches broke the
//! bound four times, about 120 minutes at 4 and 8 at 5 — two cars started
//! in the same second at 2026-10-15 13:01:51, and cars b1e25027 and
//! 541a0b79 one second apart at 2026-10-17 06:02. No train was involved.
//!
//! A bay is now a NAMED object, `gate-bay-<i>` for `i` below the bound: a
//! suspended, podless Job carrying the packet it was taken for. The API
//! server refuses a second object of one name, so two launchers that pick
//! the same free bay cannot both have it — one CREATE answers
//! AlreadyExists and that launcher reads again. Only the holder of a bay
//! creates its gate Job, and only after re-reading that the bay is still
//! its own and the bound still holds. The claim is a Job because the
//! launchers' Role (`dev-session-gates`) already creates, lists and
//! deletes Jobs in the gate namespace; nothing is widened for it.
//!
//! A BAY FREES ONLY ON PROOF THE GATE ENDED: the gate Job carrying the
//! claim's packet exists and is terminal ([`job_live`]), or no gate Job
//! for it was ever made and the claim is older than [`PENDING_GRACE_SECS`]
//! — ten times past any create that could still land, because the create
//! follows the claim by one conditional write and is itself bounded to 45
//! seconds. An unreadable census, a claim with no packet or no creation
//! time, or a Job still counting active or terminating pods keeps the bay.
//! A free bay is retaken by deleting its claim with a UID precondition,
//! so a launcher holding a stale reading can never delete the bay someone
//! else just took.
//!
//! Every gate Job still counts against the bound whether or not it holds a
//! claim, so a launcher built before this car — or a gate created by hand —
//! is still seen; it is the one way past the claim, and it is outside it.
//!
//! A BAY IS A NODE'S (design f0a10a23 car 2, as amended 2026-12-10,
//! backlog 739d417d). A request bound to a node at submission
//! (`crate::gate::node_binding`) takes only that host's bays: the lowest
//! free index in the host's range of `gate-bay-<i>`, and only while fewer
//! than the host's bays are held on it as well as fewer than the bound in
//! all. What holds a bay on a host: a live gate Job bound to it, a live
//! UNBOUND gate Job (an older launcher's, or one made by hand, which
//! counts against every host because nothing says where it runs), an
//! orphan runner pod on it or not yet placed, and a pending claim in its
//! range. An unbound request — submitted before this car, or rendered
//! with no host offered — takes only the bays of the host whose claim it
//! mounts (w-1's, review 8ea8de65 F2: never index 3 on w-1's drive), and
//! across every index under the bound only when no host is declared.

use super::*;
use crate::gate::node_binding::{DeclaredHost, GateHost, HostDisk, bound_node};

/// The label every bay claim carries. Gate readers select `app=gate-runner`
/// and so never count a claim as a gate.
///
/// This line and `CLAIM_PREFIX`'s are READ AS TEXT by
/// infra/cluster/undeclared-objects.sh, which declares every live Job
/// carrying this label and a `<prefix><index>` name from them (backlog
/// 7b3b1263: the claims read as orphans on every dev-pod pre-flight). Keep
/// each a single `pub(crate) const NAME: &str = "...";` line; any other
/// shape makes that derivation refuse to answer rather than guess.
pub(crate) const CLAIM_APP: &str = "gate-bay-claim";
/// A bay's object name is this prefix and its index.
pub(crate) const CLAIM_PREFIX: &str = "gate-bay-";
/// The label naming the gate-run a claim, a gate Job, holds the bay for.
const PACKET_LABEL: &str = "boss.dev/packet";
/// How long a claim whose gate Job was never made keeps its bay.
pub(crate) const PENDING_GRACE_SECS: i64 = 600;

/// No bay could be taken: the bound is reached, or another launcher took
/// the last one first. A PLACE, NOT A FAULT — `boss gate --wait` takes its
/// place in the line again and the conductor keeps its train first.
#[derive(Debug)]
pub(crate) struct NoGateBay(pub(crate) String);

impl std::fmt::Display for NoGateBay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no gate bay is free: {}", self.0)
    }
}

impl std::error::Error for NoGateBay {}

/// The request is bound to a node that is no longer a gate host the gates
/// row allocates and this launcher declares. NOT A PLACE IN LINE (review
/// f5092a61 F3): the binding is in the request's immutable bytes, so no
/// bay can ever be taken for it, and the resident supervisor settles it
/// as never launching rather than retaining it on every pass.
#[derive(Debug)]
pub(crate) struct NotAGateHost {
    pub(crate) node: String,
}

impl std::fmt::Display for NotAGateHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the request is bound to node {}, which is not a gate host the gates row \
             allocates and this launcher declares; no bay is taken for it, and its bytes \
             are immutable, so it needs a new submission",
            self.node
        )
    }
}

impl std::error::Error for NotAGateHost {}

/// PURE: the host a request bound to `node` takes its bay on; none for an
/// unbound request, and [`NotAGateHost`] for a node `hosts` lacks.
pub(super) fn host_of<'a>(
    node: Option<&str>,
    hosts: &'a [GateHost],
) -> std::result::Result<Option<&'a GateHost>, NotAGateHost> {
    match node {
        None => Ok(None),
        Some(n) => hosts
            .iter()
            .find(|h| h.node == n)
            .map(Some)
            .ok_or_else(|| NotAGateHost {
                node: n.to_string(),
            }),
    }
}

/// PURE: the host whose bays a request takes: its bound node's
/// ([`host_of`]); for an UNBOUND request, the host whose claim its gate
/// volume mounts (review 8ea8de65 F2).
///
/// WHY NOT EVERY INDEX UNDER THE BOUND. A request is rendered unbound
/// when no host is offered at submission — no host the row and tree
/// agree on, every host unproven, or the proof read itself failed, which
/// skips w-1 as well as w-4 (`choose_on`). It still mounts the manifest's
/// claim, `gate`, the local PV on w-1's Micron drive, so it runs on w-1
/// whichever bay it holds. Under gates v11 the bound is four: reserving
/// across 0..max, with w-1's bays 0..2 held it took index 3, w-4's, and
/// ran a fourth gate on a drive whose bound is three. Matched by its
/// claim, it takes only w-1's range and waits when that is full. The
/// hosts and their ranges are the declared rows' own (no number here).
/// A claim no declared host owns, or no gate volume at all, is refused:
/// no host's bays are its to take. With no host at all — a row and tree
/// that agree on none — it plans across the bound, as every gate did
/// before design f0a10a23 car 2.
pub(super) fn request_host<'a>(job: &Value, hosts: &'a [GateHost]) -> Result<Option<&'a GateHost>> {
    if let Some(host) = host_of(bound_node(job).as_deref(), hosts)? {
        return Ok(Some(host));
    }
    if hosts.is_empty() {
        return Ok(None);
    }
    let claim = crate::gate::node_binding::gate_claim(job);
    hosts
        .iter()
        .find(|h| Some(h.claim.as_str()) == claim)
        .map(Some)
        .with_context(|| {
            format!(
                "the request is unbound and its gate volume mounts {}, which is no declared \
                 gate host's claim ({}); no bay is taken for it",
                claim.map_or("no claim".to_string(), |c| format!("claim `{c}`")),
                hosts
                    .iter()
                    .map(|h| format!("{} on {}", h.claim, h.node))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// The three reads a decision is taken from. Each is a complete list.
#[derive(Debug, Clone, Default)]
pub(super) struct Census {
    pub(super) gates: Vec<Value>,
    pub(super) pods: Vec<Value>,
    pub(super) claims: Vec<Value>,
}

impl Census {
    /// PURE: the gate-runs this reading already shows. A claim holds a bay
    /// for them, or their gate Job exists: a busy bay here, or an ended
    /// gate, whatever the packet says until its launch is recorded.
    pub(super) fn packets(&self) -> std::collections::HashSet<&str> {
        self.gates
            .iter()
            .chain(&self.claims)
            .filter_map(packet_of)
            .collect()
    }
}

/// PURE: the Job's terminal condition — `Complete` or `Failed`, status
/// `True` — when the cluster has set one. Read by [`job_live`] here and,
/// through it, by the conductor's recorder (`train::gate_jobs_from_json`),
/// which also takes its reason and time from it: ONE reading of a gate
/// Job's end, where the recorder's pod counts alone left a Job that failed
/// before any pod existed (`failed: 0`) running until its TTL (backlog
/// db6bdb4f).
pub(crate) fn terminal_condition(job: &Value) -> Option<&Value> {
    job.pointer("/status/conditions")
        .and_then(Value::as_array)?
        .iter()
        .find(|condition| {
            condition.get("status").and_then(Value::as_str) == Some("True")
                && matches!(
                    condition.get("type").and_then(Value::as_str),
                    Some("Complete" | "Failed")
                )
        })
}

/// PURE: whether a Job still holds its bay. Only a terminal condition
/// ends it, and only once no pod is active or still terminating: pod
/// counters do not terminate a Job, and retries can still create a runner.
pub(crate) fn job_live(job: &Value) -> bool {
    let count = |key: &str| {
        job.pointer(&format!("/status/{key}"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    count("active") > 0 || count("terminating") > 0 || terminal_condition(job).is_none()
}

fn pod_live(pod: &Value) -> bool {
    !matches!(
        pod.pointer("/status/phase").and_then(Value::as_str),
        Some("Succeeded" | "Failed")
    )
}

fn name_of(row: &Value) -> Option<&str> {
    row.pointer("/metadata/name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

pub(super) fn packet_of(row: &Value) -> Option<&str> {
    row.pointer("/metadata/labels")
        .and_then(|labels| labels.get(PACKET_LABEL))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn uid_of(row: &Value) -> Option<&str> {
    row.pointer("/metadata/uid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// What a claim is doing with its bay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClaimState {
    /// Its gate Job is live: the Job is what counts against the bound.
    Running,
    /// No gate Job for it yet, inside the grace — or a claim this reader
    /// cannot judge. Counts against the bound itself.
    Pending,
    /// Its gate ended, with proof. The bay may be retaken.
    Free,
}

/// PURE: a claim's standing, judged off the census.
pub(super) fn claim_state(
    claim: &Value,
    census: &Census,
    now: chrono::DateTime<chrono::Utc>,
) -> ClaimState {
    let Some(packet) = packet_of(claim) else {
        return ClaimState::Pending;
    };
    let gates: Vec<&Value> = census
        .gates
        .iter()
        .filter(|g| packet_of(g) == Some(packet))
        .collect();
    if !gates.is_empty() {
        return if gates.iter().any(|g| job_live(g)) {
            ClaimState::Running
        } else {
            ClaimState::Free
        };
    }
    let created = claim
        .pointer("/metadata/creationTimestamp")
        .and_then(Value::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    match created {
        Some(at) if (now - at).num_seconds() >= PENDING_GRACE_SECS => ClaimState::Free,
        _ => ClaimState::Pending,
    }
}

/// PURE: everything holding a bay, each named, so a refusal can say who.
/// Every live gate Job counts, claimed or not; a live runner pod whose Job
/// is gone counts; a claim whose gate Job does not exist yet counts.
pub(super) fn occupants(census: &Census, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    occupants_where(census, now, None)
}

/// PURE: what holds a bay on `host` (the module's head says what counts).
pub(super) fn occupants_on(
    census: &Census,
    host: &GateHost,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    occupants_where(census, now, Some(host))
}

/// PURE: the bays `host` has free on this reading.
pub(super) fn free_on(
    census: &Census,
    host: &GateHost,
    now: chrono::DateTime<chrono::Utc>,
) -> usize {
    host.capacity
        .saturating_sub(occupants_on(census, host, now).len())
}

/// PURE: the host a request is bound to at submission — David's rule on
/// design f0a10a23 (amended 2026-12-10), the most free bays, ties to the
/// first declared — with each host's free bays less the accepted requests
/// `waiting` for it.
///
/// WHY THE WAITING ONES COUNT (backlog 7fe00359). Bays alone say nothing
/// once all are busy: both hosts read zero free, so the whole line was
/// bound to w-1 however long it was, and w-4 emptied with nobody bound
/// to it. They are SUBTRACTED, one each, so a line with nobody in it
/// chooses exactly as his rule does (review fb5f7527 F1: a per-bay load
/// sent a request to an idle w-4 while w-1 still had bays free, a wider
/// rule than the one he decided).
///
/// `waiting` is none when that line could not be read. Nothing is guessed
/// from it then: the free bays alone choose, as before.
pub(super) fn choose<'h>(
    hosts: &'h [GateHost],
    census: &Census,
    waiting: Option<&[Value]>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<&'h GateHost> {
    let score = |host: &GateHost| {
        let queued = waiting
            .unwrap_or_default()
            .iter()
            .filter(|request| request_host(request, hosts).is_ok_and(|h| h == Some(host)));
        // Signed: a line longer than a host's free bays still ranks it.
        free_on(census, host, now) as i64 - queued.count() as i64
    };
    let mut best: Option<(&GateHost, i64)> = None;
    for host in hosts {
        let free = score(host);
        if best.is_none_or(|(_, most)| free > most) {
            best = Some((host, free));
        }
    }
    best.map(|(host, _)| host)
}

fn index_of(claim: &Value) -> Option<usize> {
    name_of(claim)?.strip_prefix(CLAIM_PREFIX)?.parse().ok()
}

fn occupants_where(
    census: &Census,
    now: chrono::DateTime<chrono::Utc>,
    host: Option<&GateHost>,
) -> Vec<String> {
    let on_host = |node: Option<String>| match (host, node) {
        (Some(h), Some(n)) => h.node == n,
        _ => true,
    };
    let mut held: Vec<String> = census
        .gates
        .iter()
        .filter(|g| job_live(g))
        .filter(|g| on_host(bound_node(g)))
        .map(|g| name_of(g).unwrap_or("an unnamed gate Job").to_string())
        .collect();
    let jobs: std::collections::BTreeSet<&str> = census.gates.iter().filter_map(name_of).collect();
    let orphans: std::collections::BTreeSet<&str> = census
        .pods
        .iter()
        .filter(|p| pod_live(p))
        .filter(|p| {
            on_host(
                p.pointer("/spec/nodeName")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            )
        })
        .filter_map(|p| {
            p.pointer("/metadata/labels/job-name")
                .and_then(Value::as_str)
                .or_else(|| name_of(p))
        })
        .filter(|job| !jobs.contains(job))
        .collect();
    held.extend(
        orphans
            .into_iter()
            .map(|job| format!("a runner pod of {job}")),
    );
    held.extend(
        census
            .claims
            .iter()
            .filter(|c| claim_state(c, census, now) == ClaimState::Pending)
            .filter(|c| host.is_none_or(|h| index_of(c).is_none_or(|i| h.range().contains(&i))))
            .map(|c| {
                format!(
                    "{} for {}",
                    name_of(c).unwrap_or("an unnamed claim"),
                    packet_of(c).map_or("no packet", |p| &p[..8.min(p.len())])
                )
            }),
    );
    held
}

pub(super) fn bay_name(index: usize) -> String {
    format!("{CLAIM_PREFIX}{index}")
}

/// What a reading allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Plan {
    /// Take bay `index`, first deleting the free claim named, by its UID.
    Take {
        index: usize,
        replace: Option<(String, String)>,
    },
    /// Nothing to take, and why.
    Full(String),
}

/// PURE: the lowest bay this reading may take, under `max`, for an
/// unbound request — what every reservation was before design f0a10a23
/// car 2; the launch reaches it as [`plan_on`] with no host.
#[cfg(test)]
pub(super) fn plan(census: &Census, max: usize, now: chrono::DateTime<chrono::Utc>) -> Plan {
    plan_on(census, max, None, now)
}

/// PURE: [`plan`] for a request bound to `host`: only its range, and only
/// while the host itself has a bay free as well as the bound.
pub(super) fn plan_on(
    census: &Census,
    max: usize,
    host: Option<&GateHost>,
    now: chrono::DateTime<chrono::Utc>,
) -> Plan {
    let held = occupants(census, now);
    if held.len() >= max {
        return Plan::Full(format!(
            "{} of {max} in use ({})",
            held.len(),
            held.join(", ")
        ));
    }
    let range = match host {
        None => 0..max,
        Some(h) => {
            let on = occupants_on(census, h, now);
            if on.len() >= h.capacity {
                return Plan::Full(format!(
                    "{} of {} bays on {} in use ({})",
                    on.len(),
                    h.capacity,
                    h.node,
                    on.join(", ")
                ));
            }
            h.range()
        }
    };
    for index in range {
        let name = bay_name(index);
        match census
            .claims
            .iter()
            .find(|c| name_of(c) == Some(name.as_str()))
        {
            None => {
                return Plan::Take {
                    index,
                    replace: None,
                };
            }
            Some(claim) if claim_state(claim, census, now) == ClaimState::Free => {
                let Some(uid) = uid_of(claim) else { continue };
                return Plan::Take {
                    index,
                    replace: Some((name, uid.to_string())),
                };
            }
            Some(_) => {}
        }
    }
    Plan::Full(format!(
        "every one of the {max} bay claims is held, though only {} gate(s) run",
        held.len()
    ))
}

/// The claim object for bay `index`: a suspended Job, so it never makes a
/// pod. `image` is the gate's own, so whatever admits the gate admits it.
pub(super) fn claim_document(index: usize, packet: &str, namespace: &str, image: &str) -> Value {
    json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": bay_name(index),
            "namespace": namespace,
            "labels": { "app": CLAIM_APP, PACKET_LABEL: packet },
        },
        "spec": {
            "suspend": true,
            "backoffLimit": 0,
            "template": {
                "metadata": { "labels": { "app": CLAIM_APP } },
                "spec": {
                    "restartPolicy": "Never",
                    "automountServiceAccountToken": false,
                    "containers": [{
                        "name": "claim",
                        "image": image,
                        "command": ["true"],
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "runAsNonRoot": true,
                            "runAsUser": 65534,
                            "capabilities": { "drop": ["ALL"] },
                            "seccompProfile": { "type": "RuntimeDefault" }
                        },
                        "resources": {
                            "requests": { "cpu": "1m", "memory": "1Mi" },
                            "limits": { "cpu": "1m", "memory": "8Mi" }
                        }
                    }]
                }
            }
        }
    })
}

/// The answer to a claim CREATE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Created {
    Made {
        uid: String,
    },
    /// AlreadyExists: another launcher has this bay.
    Taken,
}

/// The cluster, as a reservation needs it.
#[async_trait::async_trait]
pub(super) trait BayPort: Send + Sync {
    async fn census(&self) -> Result<Census>;
    async fn create(&self, claim: &Value) -> Result<Created>;
    /// Delete `name` only if it is still `uid`. `Ok(false)` when it is
    /// already gone or is another object now.
    async fn delete(&self, name: &str, uid: &str) -> Result<bool>;
    fn now(&self) -> chrono::DateTime<chrono::Utc>;
}

/// A bay this process holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Held {
    pub(super) name: String,
    pub(super) uid: String,
    /// Everything holding a bay on the re-read that confirmed this one,
    /// this claim included — what the gate-run records as the bays
    /// occupied when it took its own (backlog 3d2bc001).
    pub(super) occupants: Vec<String>,
}

/// Take a bay for `packet`, or say why none is free (`NoGateBay`). Any
/// other error is a census or a write that could not be judged, and no
/// bay is held for it beyond a claim's own grace.
///
/// Read, pick the lowest free bay, take it by NAME, then read again: the
/// bay must still be this claim (its UID) and the bound must still hold
/// with it counted. A launcher that lost the name reads again, so a race
/// costs one more read rather than a refusal while a bay is still free.
pub(super) async fn reserve(
    port: &dyn BayPort,
    packet: &str,
    namespace: &str,
    image: &str,
    max: usize,
    host: Option<&GateHost>,
) -> Result<Held> {
    if max == 0 {
        bail!("the gate bound is zero; no bay can be taken");
    }
    // Each lost name is one bay someone else now holds, so more than
    // `max` losses in one reservation is not a race this can win.
    for _ in 0..=max {
        let census = port.census().await?;
        let (index, replace) = match plan_on(&census, max, host, port.now()) {
            Plan::Full(why) => return Err(NoGateBay(why).into()),
            Plan::Take { index, replace } => (index, replace),
        };
        if let Some((name, uid)) = replace {
            // Gone already, or someone retook it: the CREATE says which.
            port.delete(&name, &uid).await?;
        }
        let uid = match port
            .create(&claim_document(index, packet, namespace, image))
            .await?
        {
            Created::Made { uid } => uid,
            Created::Taken => continue,
        };
        let held = Held {
            name: bay_name(index),
            uid,
            occupants: Vec::new(),
        };
        let after = match port.census().await {
            Ok(after) => after,
            Err(e) => {
                release(port, &held).await;
                return Err(e.context("re-reading the bay just taken"));
            }
        };
        let ours = after.claims.iter().any(|c| {
            name_of(c) == Some(held.name.as_str()) && uid_of(c) == Some(held.uid.as_str())
        });
        if !ours {
            bail!(
                "bay {} was taken (uid {}) but is not that claim on re-read; nothing is launched",
                held.name,
                held.uid
            );
        }
        let occupied = occupants(&after, port.now());
        if occupied.len() > max {
            release(port, &held).await;
            return Err(NoGateBay(format!(
                "{} of {max} in use once this bay was counted ({})",
                occupied.len(),
                occupied.join(", ")
            ))
            .into());
        }
        if let Some(h) = host {
            let on = occupants_on(&after, h, port.now());
            if on.len() > h.capacity {
                release(port, &held).await;
                return Err(NoGateBay(format!(
                    "{} of {} bays on {} in use once this bay was counted ({})",
                    on.len(),
                    h.capacity,
                    h.node,
                    on.join(", ")
                ))
                .into());
            }
        }
        return Ok(Held {
            occupants: occupied,
            ..held
        });
    }
    Err(NoGateBay(format!(
        "another launcher took each bay first, {} times",
        max + 1
    ))
    .into())
}

/// The live port: the same kubectl door, client flags and 45-second bound
/// every native create in this module goes through. Raw REST, so a list
/// keeps the server's own completeness markers and a refusal keeps the
/// server's own reason.
pub(super) struct NativeBays<'a> {
    pub(super) doors: &'a Doors<'a>,
    pub(super) namespace: &'a str,
    /// The launch's own clock, handed down (no wallclock read here). An
    /// older `now` only makes a claim look younger, so a stale clock keeps
    /// a bay longer — never frees one early.
    pub(super) now: chrono::DateTime<chrono::Utc>,
}

impl NativeBays<'_> {
    async fn list(&self, path: &str, selector: &str) -> Result<Vec<Value>> {
        let mut url = reqwest::Url::parse("http://native.invalid")?;
        url.set_path(path);
        url.query_pairs_mut().append_pair("labelSelector", selector);
        let raw = format!("--raw={}?{}", url.path(), url.query().unwrap_or_default());
        let out = native_read(self.doors, self.namespace, &["get", &raw]).await?;
        if !out.status.success() {
            bail!(
                "bay census: GET {path} ({selector}) refused: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let list: Value = serde_json::from_slice(&out.stdout)
            .with_context(|| format!("bay census: {path} did not answer JSON"))?;
        let partial = list
            .pointer("/metadata/continue")
            .and_then(Value::as_str)
            .is_some_and(|c| !c.is_empty())
            || list
                .pointer("/metadata/remainingItemCount")
                .and_then(Value::as_u64)
                .is_some_and(|n| n > 0);
        if partial {
            bail!(
                "bay census: {path} ({selector}) answered a partial list; no bay is judged from it"
            );
        }
        list.get("items")
            .and_then(Value::as_array)
            .cloned()
            .with_context(|| format!("bay census: {path} ({selector}) answered no items"))
    }

    fn jobs_path(&self) -> String {
        format!("/apis/batch/v1/namespaces/{}/jobs", self.namespace)
    }

    async fn send(&self, verb: &str, raw: &str, body: &[u8]) -> Result<std::process::Output> {
        let mut command = native_command(self.doors, self.namespace);
        command.args([verb, &format!("--raw={raw}"), "-f", "-"]);
        let (out, input_error) = native_output(native_create(command, body).await)?;
        if let Some(e) = input_error {
            bail!("bay {verb}: the request body was not delivered whole ({e}); outcome UNKNOWN");
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl BayPort for NativeBays<'_> {
    async fn census(&self) -> Result<Census> {
        let jobs = self.jobs_path();
        let pods = format!("/api/v1/namespaces/{}/pods", self.namespace);
        Ok(Census {
            gates: self.list(&jobs, "app=gate-runner").await?,
            pods: self.list(&pods, "app=gate-runner").await?,
            claims: self.list(&jobs, &format!("app={CLAIM_APP}")).await?,
        })
    }

    async fn create(&self, claim: &Value) -> Result<Created> {
        let raw = format!("{}?fieldValidation=Strict", self.jobs_path());
        let out = self
            .send("create", &raw, &serde_json::to_vec(claim)?)
            .await?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            if stderr.contains("(AlreadyExists)") {
                return Ok(Created::Taken);
            }
            bail!(
                "bay claim {} refused or UNKNOWN: {} — if it was made, it holds its bay for {}s",
                name_of(claim).unwrap_or("?"),
                stderr.trim(),
                PENDING_GRACE_SECS
            );
        }
        let made: Value =
            serde_json::from_slice(&out.stdout).context("bay claim CREATE did not answer JSON")?;
        let uid = uid_of(&made)
            .filter(|_| name_of(&made) == name_of(claim))
            .context("bay claim CREATE answered no uid for the name sent")?;
        Ok(Created::Made {
            uid: uid.to_string(),
        })
    }

    async fn delete(&self, name: &str, uid: &str) -> Result<bool> {
        let options = json!({
            "kind": "DeleteOptions",
            "apiVersion": "v1",
            "preconditions": { "uid": uid },
            "propagationPolicy": "Background",
        });
        let raw = format!("{}/{name}", self.jobs_path());
        let out = self
            .send("delete", &raw, &serde_json::to_vec(&options)?)
            .await?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            Ok(true)
        } else if stderr.contains("(NotFound)") || stderr.contains("(Conflict)") {
            Ok(false)
        } else {
            bail!("bay {name} DELETE refused or UNKNOWN: {}", stderr.trim())
        }
    }

    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        self.now
    }
}

/// The bound a reservation holds to: the `gates` equipment station's
/// `bays`, the TOTAL with trains in it (design 1e787fc2; the delivery
/// policy's `gate_max_concurrent` until item 0a78f8f8), and nothing
/// else: the env override that could tighten it is deleted (design
/// f0a10a23 car 1, backlog 33fbff95), so the row is its one home. With
/// it, the gate hosts this launcher's tree declares and the row agrees on
/// ([`shipped_hosts`]).
pub(super) async fn bound_on(doors: &Doors<'_>) -> Result<(Bound, Vec<GateHost>)> {
    let gates = staging::gates_on(doors).await?;
    let bound = bound_from(&gates)?;
    let hosts = shipped_hosts(&gates, bound.max)?;
    Ok((bound, hosts))
}

/// The gates station as this launcher's tree declares it (design f0a10a23
/// car 2: the hosts are read from the shipped file and checked against
/// the live row, `node_binding::hosts_on_row`).
const SHIPPED_GATES: &str = include_str!("../../../../../../infra/platform/stations/gates.toml");

/// PURE: the `[[station.gate_hosts]]` rows of a gates.toml, in order, as
/// (node, claim, bays, disk). The disk is the row's `disk` kind and, on a
/// shared-scratch host, its `min_free_gb`/`keep_free_pct` floor, which the
/// request carries onto the gate's env (design f0a10a23 car 5): a row
/// that declares a kind this launcher does not know, or a shared host
/// without its floor, refuses rather than binding a gate that run.sh
/// would refuse at its first line.
pub(super) fn declared_hosts(gates_toml: &str) -> Result<Vec<DeclaredHost>> {
    let doc: toml::Value = toml::from_str(gates_toml).context("gates.toml is not TOML")?;
    let Some(rows) = doc
        .get("station")
        .and_then(toml::Value::as_array)
        .and_then(|s| s.first())
        .and_then(|s| s.get("gate_hosts"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(Vec::new());
    };
    rows.iter()
        .map(|row| {
            let text = |key: &str| {
                row.get(key)
                    .and_then(toml::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .with_context(|| format!("a gate host names no {key}"))
            };
            let bays = row
                .get("bays")
                .and_then(toml::Value::as_integer)
                .and_then(|b| usize::try_from(b).ok())
                .filter(|b| *b > 0)
                .context("a gate host declares no positive bays")?;
            let node = text("node")?;
            let whole = |key: &str| {
                row.get(key)
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u32::try_from(n).ok())
                    .with_context(|| format!("shared-scratch gate host `{node}` declares no {key}"))
            };
            let disk = match text("disk")?.as_str() {
                "dedicated" => HostDisk::Dedicated,
                "shared-scratch" => {
                    let keep_free_pct = whole("keep_free_pct")?;
                    // run.sh refuses 100 or more, and so does the loader.
                    if keep_free_pct >= 100 {
                        bail!("gate host `{node}` declares keep_free_pct {keep_free_pct}, not below 100");
                    }
                    HostDisk::SharedScratch {
                        min_free_gb: whole("min_free_gb")?,
                        keep_free_pct,
                    }
                }
                other => bail!(
                    "gate host `{node}` declares disk `{other}`, a kind this launcher does not know"
                ),
            };
            Ok((node, text("claim")?, bays, disk))
        })
        .collect()
}

/// The hosts this launcher may bind a gate to, under the live gates row.
pub(super) fn shipped_hosts(row: &Value, max: usize) -> Result<Vec<GateHost>> {
    Ok(crate::gate::node_binding::hosts_on_row(
        &declared_hosts(SHIPPED_GATES)?,
        row,
        max,
    ))
}

/// The host a new request is bound to (the amendment of 2026-12-10):
/// none when no declared host is on the row, which renders the request
/// unbound as before; the one host without a census read when there is
/// one; else the host with the most free bays now, less the requests
/// waiting for it ([`choose`]), ties to the first.
///
/// THE REQUESTS ALREADY WAITING COUNT (backlog 7fe00359). They are read
/// through [`super::host_queue`]; a read that fails never refuses the
/// gate, it leaves the choice on the bays alone and says so.
///
/// ONLY A HOST WHOSE GATE VOLUME IS PROVEN BY THE RECORD IS OFFERED
/// (review 44e711b4 A4, backlog 739d417d). A gate bound to a host
/// run.sh then refuses (".gate-volume is absent") is red, and its bytes
/// are immutable, so it can never move back to w-1: a row and an
/// allocation are not enough. Each host's proof is read off the jobs
/// API (`node_binding::proof_of`); an unproven or unreadable one is
/// skipped, saying why, and the hosts kept keep their ranges, because
/// the bay is taken at the send against every host the row agrees on.
/// With none left the request renders unbound, the request every gate
/// made before car 2.
pub(super) async fn choose_on(
    doors: &Doors<'_>,
    namespace: &str,
    packet: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<GateHost>> {
    let (_, hosts) = bound_on(doors).await?;
    let hosts = offered_on(doors, hosts, now).await?;
    if hosts.len() < 2 {
        return Ok(hosts.into_iter().next());
    }
    // The census is judged by the clock handed in, as the send judges it
    // (`reserve_on`). Until backlog 8b3ee014 it was judged at the epoch, from
    // when this function was handed no clock: an abandoned claim then counted
    // as held, which read as costing one wait. It cost the host. Only a
    // request bound to a host retakes its stale claim, and none is bound
    // while the claim reads held: w-4's bay stood idle for 23 hours on
    // 2026-12-24. A claim whose gate Job may still be on its way keeps its
    // bay by its own grace (`claim_state`), and the send judges every claim
    // again, so a host misjudged here costs a wait, never a second bay.
    // The open gate-runs are read BEFORE the census: a request launched
    // between the two is then in both, and `host_queue` drops it by its
    // packet. The other order would count it in neither.
    let open = super::host_queue::open_gate_runs(doors, packet).await;
    let census = census_on(doors, namespace, now).await?;
    let waiting = match open {
        Ok(open) => {
            super::host_queue::waiting(doors, namespace, packet, &open, &census.packets()).await
        }
        Err(error) => Err(error),
    };
    let waiting = waiting
        .inspect_err(|error| {
            eprintln!(
                "boss gate: the gate requests already waiting could not be read ({error:#}); \
                 this request takes the host with the most free bays, not counting them"
            );
        })
        .ok();
    Ok(choose(&hosts, &census, waiting.as_deref(), now).cloned())
}

/// The hosts of `hosts` a request may be bound to now, in their order:
/// those proven by the record, less any the last disk reading puts below
/// its floor. [`choose_on`] says why.
pub(super) async fn offered_on(
    doors: &Doors<'_>,
    hosts: Vec<GateHost>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<GateHost>> {
    use crate::gate::node_binding;
    let read = if hosts.is_empty() {
        Ok(None)
    } else {
        api(
            doors,
            reqwest::Method::GET,
            &node_binding::proof_query(),
            None,
        )
        .await
        .map_err(|e| format!("the read of the proof record failed: {e:#}"))
    };
    let judged = hosts
        .into_iter()
        .map(|host| {
            let proof = match &read {
                Ok(body) => node_binding::proof_of(&host.node, body.as_ref()),
                Err(why) => Err(why.clone()),
            };
            (host, proof)
        })
        .collect();
    let (hosts, skipped) = node_binding::offered(judged);
    for line in &skipped {
        eprintln!("boss gate: {line}");
    }
    super::disk_floor::keep(doors, hosts, now).await
}

/// One complete reading of the bays, judged by the clock handed in.
pub(super) async fn census_on(
    doors: &Doors<'_>,
    namespace: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Census> {
    let port = NativeBays {
        doors,
        namespace,
        now,
    };
    port.census().await
}

/// The bound a bay was taken under, as the gate-run records it.
///
/// WHY IT IS RECORDED (backlog d777b20a). The gate capacity moved
/// 3->4->3->4->3 between 2026-09-28 and 10-07 while green car gates went
/// from a median 6.0 to 34.6 minutes, and no gate-run said which bound it
/// had queued behind: the bound was printed on the launcher's stderr and
/// nowhere else. `max` is the bound in force; `station_bays` is the
/// gates row's own (the same number since the env override was deleted,
/// design f0a10a23 car 1), and `station` names the row version that set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Bound {
    pub(super) max: usize,
    station_bays: usize,
    station: String,
    version: i64,
}

impl Bound {
    /// PURE: the `gate_bay` record for the bay `name` taken under it,
    /// with `occupants` — everything holding a bay on the re-read that
    /// confirmed it, this claim included.
    ///
    /// WHY THE OCCUPANCY IS RECORDED (backlog 3d2bc001). On 2026-11-04
    /// three gate-runs read as running on two bays, and gate-bay-1 as
    /// issued twice, because a completed `Gate launched` step closes when
    /// the packet is ACCEPTED into the line, not when its Job is made: a
    /// gate waiting for a bay looked like a gate in one. The gate Jobs'
    /// own creation and end times showed two at most all day. Each
    /// gate-run now says how many bays were occupied when it took its own
    /// and by whom, so that question is one read of one packet.
    ///
    /// `node` is the host the request was bound to at submission, null for
    /// an unbound request (design f0a10a23 car 2: `bay.node`).
    pub(super) fn record(&self, name: &str, node: Option<&str>, occupants: &[String]) -> Value {
        json!({
            "bay": name,
            "node": node,
            "bound": self.max,
            "station_bays": self.station_bays,
            "station": {"name": self.station, "version": self.version},
            "occupied": occupants.len(),
            "occupants": occupants,
        })
    }
}

/// PURE: the bound off the active `gates` station row. `max` and
/// `station_bays` are now the same number; both stay on the record so a
/// gate-run read before and after the override's deletion reads alike.
pub(super) fn bound_from(gates: &Value) -> Result<Bound> {
    let total =
        crate::gate::bays_of(gates).context("the gates station's bays are not a positive count")?;
    Ok(Bound {
        max: total,
        station_bays: total,
        station: gates
            .get("name")
            .and_then(Value::as_str)
            .context("the gates station row names no station")?
            .to_string(),
        version: gates
            .get("version")
            .and_then(Value::as_i64)
            .context("the gates station row carries no version")?,
    })
}

/// The gate's own image, so the claim is admitted by whatever admits the
/// gate. A request with none refuses: it is not a gate Job. Read from the
/// container that runs the gate, which on the judged-init layout is an
/// init container (backlog 3e2c8ddc) and not `containers/0`.
pub(super) fn gate_image(job: &Value) -> Result<String> {
    super::gate_executor(job)
        .ok()
        .and_then(|executor| job.pointer(&format!("{executor}/image")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .context("the gate Job names no container image; no bay is taken for it")
}

/// Take a bay through the live door, saying which.
pub(super) async fn reserve_on(
    doors: &Doors<'_>,
    namespace: &str,
    packet: &str,
    job: &Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Held, Value)> {
    let image = gate_image(job)?;
    let (bound, hosts) = bound_on(doors).await?;
    let max = bound.max;
    // A request bound at submission takes only its node's bays; a node
    // the row and this tree no longer agree on has none to take. An
    // unbound one takes only the bays of the host whose claim it mounts.
    let node = bound_node(job);
    let host = request_host(job, &hosts)?;
    let port = NativeBays {
        doors,
        namespace,
        now,
    };
    let held = reserve(&port, packet, namespace, &image, max, host).await?;
    eprintln!(
        "boss gate: bay {} on {} taken for {} (bound {max}; {} occupied counting it: {}) — it frees when this gate's Job ends",
        held.name,
        node.as_deref().unwrap_or("an unbound request"),
        &packet[..8.min(packet.len())],
        held.occupants.len(),
        held.occupants.join(", ")
    );
    let record = bound.record(&held.name, node.as_deref(), &held.occupants);
    Ok((held, record))
}

/// Give a bay back through the live door.
pub(super) async fn release_on(
    doors: &Doors<'_>,
    namespace: &str,
    held: &Held,
    now: chrono::DateTime<chrono::Utc>,
) {
    release(
        &NativeBays {
            doors,
            namespace,
            now,
        },
        held,
    )
    .await;
}

/// Give back a bay this process took and will not use. Best effort: a
/// claim left behind holds its bay only for [`PENDING_GRACE_SECS`].
pub(super) async fn release(port: &dyn BayPort, held: &Held) {
    match port.delete(&held.name, &held.uid).await {
        Ok(_) => {}
        Err(e) => eprintln!(
            "boss gate: could not give back bay {} ({e:#}) — it frees itself in {}s",
            held.name, PENDING_GRACE_SECS
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::sync::{Barrier, Mutex};

    const NOW: &str = "2026-10-17T06:02:30Z";

    fn t(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[tokio::test]
    async fn the_only_proven_gate_host_below_its_disk_floor_cannot_bind() {
        use axum::{Json, Router, routing::get};

        let gates = json!([{
            "name": "gates", "version": 1, "kind": "equipment", "status": "active", "bays": 1,
            "allocation": {"host:w-4": 5},
        }]);
        let proof = json!({"total": 1, "data": [{
            "id": "690b7fa7-ed1e-4f14-ada8-64f1812b54a4",
            "kind": "ops-request", "status": "closed",
            "opened_at": "2026-12-12T15:51:00Z",
            "metadata": {"verb": "prove-gate-volume", "args": ["w-4"], "host": "forge"},
            "steps": [{"spec_slug": "execute", "status": "completed", "metadata": {
                "disposition": "answered", "exit_code": "0", "output": "ran\n",
                "effect": "prove-gate-volume: PROVEN w-4 device 1234"
            }}],
        }]});
        let observed_at = "2026-12-12T19:45:00Z";
        let observations = json!({"data": [{"payload": {
            "scope": "kubernetes-nodes", "observer": "boss-estate-observe",
            "_actor": "automation:estate-observer", "observed_at": observed_at,
            "disk_free_source": {"scope": "talos-nodefs",
                "observer": "boss-estate-observe-nodefs", "observed_at": observed_at},
            "nodes": [{"id": "w-4", "disk_gb": 951, "disk_free_gb": 400}],
        }}]});
        let app = Router::new()
            .route(
                "/api/stations/gates/versions",
                get(|| async move { Json(gates) }),
            )
            .route("/api/jobs", get(|| async move { Json(proof) }))
            .route(
                "/api/estate/observations",
                get(|| async move { Json(observations) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http =
            crate::machine_http::MachineClient::unstamped(reqwest::Client::builder().no_proxy())
                .unwrap();
        let doors = Doors {
            http: &http,
            jobs_base: base.clone(),
            content_base: base,
            caller: None,
            native_args: vec![],
            create_program: None,
        };
        let error = choose_on(&doors, "boss-dev", "p", t("2026-12-12T19:50:00Z"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("w-4") && error.contains("400 GiB"),
            "{error}"
        );
    }

    fn gate(name: &str, packet: &str, live: bool) -> Value {
        let status = if live {
            json!({"active": 1})
        } else {
            json!({"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]})
        };
        json!({"metadata": {"name": name, "uid": format!("uid-{name}"),
            "labels": {"app": "gate-runner", PACKET_LABEL: packet}}, "status": status})
    }

    fn claim(index: usize, packet: &str, created: &str) -> Value {
        let mut c = claim_document(index, packet, "boss-dev", "img");
        c["metadata"]["uid"] = json!(format!("uid-bay-{index}-{packet}"));
        c["metadata"]["creationTimestamp"] = json!(created);
        c
    }

    /// backlog d777b20a: the record names the bound in force AND the
    /// gates row's own (an env override once tightened it; deleted in
    /// design f0a10a23 car 1). Since item
    /// 0a78f8f8 the bound is the gates station's bays, and the record
    /// names the station version that set it.
    #[test]
    fn the_bay_record_names_the_bound_in_force_and_the_station_that_set_it() {
        let gates = json!({"name": "gates", "version": 4, "kind": "equipment",
            "automaton": "automation:gate-runner", "bays": 3, "status": "active"});
        let plain = bound_from(&gates).unwrap();
        let alone = vec!["gate-bay-1 for p".to_string()];
        assert_eq!(
            plain.record("gate-bay-1", Some("w-1"), &alone),
            json!({"bay": "gate-bay-1", "node": "w-1", "bound": 3, "station_bays": 3,
                "station": {"name": "gates", "version": 4},
                "occupied": 1, "occupants": ["gate-bay-1 for p"]})
        );
        assert!(
            bound_from(&json!({"name": "gates", "bays": 3})).is_err(),
            "a row with no version cannot say which bound it set"
        );
        // The policy's old key is no bound at all: a delivery policy row
        // handed here (the pre-0a78f8f8 reader) is refused, never obeyed.
        assert!(
            bound_from(
                &json!({"name": "train-conductor", "version": 11, "gate_max_concurrent": 2})
            )
            .is_err()
        );
        for bays in [json!(0), json!(-1), json!(null)] {
            let mut row = gates.clone();
            row["bays"] = bays.clone();
            assert!(bound_from(&row).is_err(), "bays {bays} is no bound");
        }
    }

    /// The active row is read out of the gates station's lineage — the
    /// bare array the versions route answers, or a `data` envelope — and
    /// a lineage with no active row has no bound.
    #[test]
    fn the_gate_bound_is_the_active_gates_rows_bays() {
        let lineage = json!([
            {"name": "gates", "version": 1, "status": "retired", "bays": 3},
            {"name": "gates", "version": 2, "status": "active", "bays": 2},
            {"name": "gates", "version": 3, "status": "draft", "bays": 5},
        ]);
        let active = crate::gate::active_station_row(&lineage).unwrap();
        assert_eq!(active["version"], 2);
        assert_eq!(crate::gate::bays_of(active), Some(2));
        assert_eq!(
            crate::gate::active_station_row(&json!({"data": lineage}))
                .and_then(crate::gate::bays_of),
            Some(2)
        );
        assert!(crate::gate::active_station_row(&json!([])).is_none());
        assert_eq!(
            crate::gate::gates_versions_path(),
            "/api/stations/gates/versions"
        );
    }

    #[test]
    fn a_job_holds_its_bay_until_a_terminal_condition_with_no_pod_left() {
        assert!(job_live(&json!({"status": {"active": 1}})));
        assert!(job_live(&json!({"status": {}})), "no condition yet is live");
        assert!(job_live(&json!({"status": {"terminating": 1,
            "conditions": [{"type": "Failed", "status": "True"}]}})));
        assert!(!job_live(&json!({"status": {
            "conditions": [{"type": "Failed", "status": "True"}]}})));
        assert!(
            job_live(&json!({"status": {"failed": 1,
            "conditions": [{"type": "Failed", "status": "False"}]}})),
            "a pod counter is not an end"
        );
    }

    #[test]
    fn a_bay_frees_only_on_proof_its_gate_ended() {
        let now = t(NOW);
        let census = |gates: Vec<Value>, claims: Vec<Value>| Census {
            gates,
            pods: vec![],
            claims,
        };
        let c = claim(0, "p1", "2026-10-17T06:00:00Z");
        // The gate it was taken for is running.
        let running = census(vec![gate("gate-p1", "p1", true)], vec![c.clone()]);
        assert_eq!(claim_state(&c, &running, now), ClaimState::Running);
        // That gate ended.
        let ended = census(vec![gate("gate-p1", "p1", false)], vec![c.clone()]);
        assert_eq!(claim_state(&c, &ended, now), ClaimState::Free);
        // No gate yet, inside the grace: the create may still land.
        let pending = census(vec![], vec![c.clone()]);
        assert_eq!(claim_state(&c, &pending, now), ClaimState::Pending);
        // No gate ever, past the grace.
        let old = claim(0, "p1", "2026-10-17T05:50:00Z");
        assert_eq!(
            claim_state(&old, &census(vec![], vec![old.clone()]), now),
            ClaimState::Free
        );
        // A claim it cannot judge keeps its bay.
        let mut blind = old.clone();
        blind["metadata"]["creationTimestamp"] = json!("not a time");
        assert_eq!(
            claim_state(&blind, &census(vec![], vec![]), now),
            ClaimState::Pending
        );
        let mut nameless = old.clone();
        nameless["metadata"]["labels"] = json!({"app": CLAIM_APP});
        assert_eq!(
            claim_state(&nameless, &census(vec![], vec![]), now),
            ClaimState::Pending
        );
    }

    /// A CLAIM TAKEN AFTER THE WAITER STARTED STILL AGES OUT (backlog
    /// fc788e84). Another launcher took bay 0 a minute into this waiter's
    /// `boss gate --wait` and died before its gate Job existed. Eleven
    /// and a half minutes in, the waiter reaches the bay: on the clock it
    /// has reached the claim is past its grace and the bay is retaken; on
    /// the clock the waiter started with — the one `boss gate` handed
    /// `reservation::launch` — the claim is a minute in the future and
    /// holds its bay for as long as the waiter lives.
    #[test]
    fn a_claim_taken_after_the_waiter_started_frees_on_the_waiters_clock() {
        let started = t("2026-10-19T01:00:00Z");
        let abandoned = claim(0, "dead", "2026-10-19T01:01:00Z");
        let census = Census {
            gates: vec![gate("gate-a", "a", true)],
            claims: vec![abandoned.clone(), claim(1, "a", "2026-10-19T00:59:00Z")],
            ..Census::default()
        };
        let reached = started + chrono::Duration::seconds(690);
        assert_eq!(claim_state(&abandoned, &census, reached), ClaimState::Free);
        assert_eq!(
            plan(&census, 2, reached),
            Plan::Take {
                index: 0,
                replace: Some(("gate-bay-0".into(), "uid-bay-0-dead".into()))
            }
        );
        // The frozen clock: the same claim never crosses its grace.
        assert_eq!(
            claim_state(&abandoned, &census, started),
            ClaimState::Pending
        );
        assert!(matches!(plan(&census, 2, started), Plan::Full(_)));
    }

    #[test]
    fn every_live_gate_counts_claimed_or_not_and_a_running_pod_outlives_its_job() {
        let census = Census {
            gates: vec![
                gate("gate-a", "a", true),
                gate("gate-legacy-x1", "x", true),
                gate("gate-done", "d", false),
            ],
            pods: vec![
                json!({"metadata": {"name": "gate-gone-1", "labels": {"job-name": "gate-gone"}},
                    "status": {"phase": "Running"}}),
                json!({"metadata": {"name": "gate-done-1", "labels": {"job-name": "gate-done"}},
                    "status": {"phase": "Succeeded"}}),
            ],
            claims: vec![
                claim(0, "a", "2026-10-17T06:00:00Z"),
                claim(1, "p", "2026-10-17T06:02:00Z"),
            ],
        };
        let held = occupants(&census, t(NOW));
        assert_eq!(held.len(), 4, "{held:?}");
        assert!(
            held.iter().any(|h| h == "gate-legacy-x1"),
            "an unclaimed gate counts: {held:?}"
        );
        assert!(held.iter().any(|h| h.contains("gate-gone")), "{held:?}");
        assert!(
            held.iter().any(|h| h.starts_with("gate-bay-1 for p")),
            "{held:?}"
        );
    }

    #[test]
    fn the_plan_takes_the_lowest_free_bay_and_refuses_at_the_bound() {
        let now = t(NOW);
        let two = vec![gate("gate-a", "a", true), gate("gate-b", "b", true)];
        let empty = Census {
            gates: two.clone(),
            ..Census::default()
        };
        assert_eq!(
            plan(&empty, 3, now),
            Plan::Take {
                index: 0,
                replace: None
            }
        );
        let ended = claim(0, "z", "2026-10-17T05:00:00Z");
        let retake = Census {
            gates: [two.clone(), vec![gate("gate-z", "z", false)]].concat(),
            claims: vec![ended.clone(), claim(1, "a", "2026-10-17T05:00:00Z")],
            ..Census::default()
        };
        assert_eq!(
            plan(&retake, 3, now),
            Plan::Take {
                index: 0,
                replace: Some(("gate-bay-0".into(), "uid-bay-0-z".into()))
            }
        );
        let full = Census {
            gates: [two, vec![gate("gate-c", "c", true)]].concat(),
            ..Census::default()
        };
        match plan(&full, 3, now) {
            Plan::Full(why) => assert!(
                why.starts_with("3 of 3 in use (gate-a, gate-b, gate-c"),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// One shared API server: names are unique, as the real one keeps them.
    #[derive(Default)]
    struct Server {
        gates: Vec<Value>,
        claims: std::collections::BTreeMap<String, Value>,
        serial: u64,
    }

    /// One launcher's view of it. `barrier` holds this launcher's FIRST
    /// census until every launcher has taken one — the two reads of the
    /// same free bay that the measurement found.
    struct Launcher {
        server: Arc<Mutex<Server>>,
        barrier: Arc<Barrier>,
        first: Mutex<bool>,
    }

    #[async_trait::async_trait]
    impl BayPort for Launcher {
        async fn census(&self) -> Result<Census> {
            let census = {
                let s = self.server.lock().await;
                Census {
                    gates: s.gates.clone(),
                    pods: vec![],
                    claims: s.claims.values().cloned().collect(),
                }
            };
            let mut first = self.first.lock().await;
            if *first {
                *first = false;
                drop(first);
                self.barrier.wait().await;
            }
            Ok(census)
        }
        async fn create(&self, claim: &Value) -> Result<Created> {
            let mut s = self.server.lock().await;
            let name = name_of(claim).unwrap().to_string();
            if s.claims.contains_key(&name) {
                return Ok(Created::Taken);
            }
            s.serial += 1;
            let uid = format!("uid-{name}-{}", s.serial);
            let mut stored = claim.clone();
            stored["metadata"]["uid"] = json!(uid);
            stored["metadata"]["creationTimestamp"] = json!(NOW);
            s.claims.insert(name, stored);
            Ok(Created::Made { uid })
        }
        async fn delete(&self, name: &str, uid: &str) -> Result<bool> {
            let mut s = self.server.lock().await;
            match s.claims.get(name) {
                Some(c) if uid_of(c) == Some(uid) => {
                    s.claims.remove(name);
                    Ok(true)
                }
                _ => Ok(false),
            }
        }
        fn now(&self) -> chrono::DateTime<chrono::Utc> {
            t(NOW)
        }
    }

    /// Reserve, and on a bay create the gate Job — what create_on does.
    async fn launch(port: Arc<Launcher>, packet: &'static str, max: usize) -> Result<Held> {
        let held = reserve(port.as_ref(), packet, "boss-dev", "img", max, None).await?;
        port.server
            .lock()
            .await
            .gates
            .push(gate(&format!("gate-{packet}"), packet, true));
        Ok(held)
    }

    /// The two hosts design f0a10a23 declares at car 5: w-1 bays 0..3,
    /// w-4 bay 3.
    fn two_hosts() -> Vec<GateHost> {
        vec![
            GateHost {
                node: "w-1".into(),
                claim: "gate".into(),
                capacity: 3,
                first: 0,
                disk: HostDisk::Dedicated,
            },
            GateHost {
                node: "w-4".into(),
                claim: "gate-w-4".into(),
                capacity: 1,
                first: 3,
                disk: HostDisk::SharedScratch {
                    min_free_gb: 7,
                    keep_free_pct: 30,
                },
            },
        ]
    }

    /// DESIGN f0a10a23 CAR 5: the shipped gates.toml declares w-1 (claim
    /// `gate`, three bays, its own drive) and then w-4 (claim `gate-w-4`,
    /// one bay, shared scratch with its floor). Against today's live row,
    /// which allocates host:w-1 alone at a bound of three, the launcher
    /// still binds w-1 only: w-4 is used once the row it publishes reads
    /// host:w-4 and a bound of four AND the record proves w-4's gate
    /// volume, never before. And the manifest the
    /// request is rendered from has what `node_binding::bind` needs.
    #[test]
    fn the_shipped_gates_declare_w1_then_w4_and_w4_waits_for_the_row() {
        let shipped = declared_hosts(SHIPPED_GATES).unwrap();
        let shape = |d: &DeclaredHost| (d.0.clone(), d.1.clone(), d.2);
        assert_eq!(
            shipped.iter().map(shape).collect::<Vec<_>>(),
            [
                ("w-1".to_string(), "gate".to_string(), 3),
                ("w-4".to_string(), "gate-w-4".to_string(), 1)
            ]
        );
        assert_eq!(shipped[0].3, HostDisk::Dedicated);
        assert!(
            matches!(shipped[1].3, HostDisk::SharedScratch { .. }),
            "{:?}",
            shipped[1].3
        );
        let today = json!({"name": "gates", "allocation": {"host:w-1": "13"}});
        assert_eq!(
            shipped_hosts(&today, 3).unwrap(),
            [GateHost {
                node: "w-1".into(),
                claim: "gate".into(),
                capacity: 3,
                first: 0,
                disk: HostDisk::Dedicated,
            }]
        );
        let activated = json!({"name": "gates", "allocation": {"host:w-1": "13", "host:w-4": "5"}});
        let hosts = shipped_hosts(&activated, 4).unwrap();
        assert_eq!(
            hosts
                .iter()
                .map(|h| (h.node.as_str(), h.range(), h.disk))
                .collect::<Vec<_>>(),
            [
                ("w-1", 0..3, HostDisk::Dedicated),
                ("w-4", 3..4, shipped[1].3)
            ]
        );
        // DECLARED IS NOT ELIGIBLE (review fccc7983 F1, answered on main
        // by car 62d5884f): with this row live and the record holding no
        // prove-gate-volume w-4 — an empty read, as it reads today — the
        // launcher offers w-1 alone, so no gate can bind to w-4 before its
        // proof; prove-gate-volume reads this row, so the proof can follow
        // the declaration, and only a recorded PROVEN w-4 offers it.
        use crate::gate::node_binding;
        let none = json!({"data": [], "total": 0});
        let judged = |w4: std::result::Result<String, String>| {
            vec![
                (hosts[0].clone(), Ok("prove-gate-volume: PROVEN w-1".into())),
                (hosts[1].clone(), w4),
            ]
        };
        let (kept, skipped) =
            node_binding::offered(judged(node_binding::proof_of("w-4", Some(&none))));
        assert_eq!(kept, vec![hosts[0].clone()]);
        assert!(skipped[0].contains("prove-gate-volume w-4"), "{skipped:?}");
        let (kept, _) = node_binding::offered(judged(Ok("prove-gate-volume: PROVEN w-4".into())));
        assert_eq!(kept, hosts, "proven, w-4 keeps its range 3..4");
        let two = "[[station]]\nname = \"gates\"\n\
            [[station.gate_hosts]]\nnode = \"w-1\"\nclaim = \"gate\"\nbays = 3\n\
            disk = \"dedicated\"\n\
            [[station.gate_hosts]]\nnode = \"w-4\"\nclaim = \"gate-w-4\"\nbays = 1\n\
            disk = \"shared-scratch\"\nmin_free_gb = 7\nkeep_free_pct = 30\n";
        assert_eq!(
            declared_hosts(two).unwrap(),
            [
                (
                    "w-1".to_string(),
                    "gate".to_string(),
                    3,
                    HostDisk::Dedicated
                ),
                (
                    "w-4".to_string(),
                    "gate-w-4".to_string(),
                    1,
                    HostDisk::SharedScratch {
                        min_free_gb: 7,
                        keep_free_pct: 30
                    }
                )
            ]
        );
        for refused in [
            // no bay
            "node = \"w-1\"\nclaim = \"gate\"\nbays = 0\ndisk = \"dedicated\"\n",
            // no disk kind, or one this launcher does not know
            "node = \"w-1\"\nclaim = \"gate\"\nbays = 3\n",
            "node = \"w-1\"\nclaim = \"gate\"\nbays = 3\ndisk = \"tmpfs\"\n",
            // a shared host without its floor, or a floor run.sh refuses
            "node = \"w-4\"\nclaim = \"gate-w-4\"\nbays = 1\ndisk = \"shared-scratch\"\n\
             keep_free_pct = 30\n",
            "node = \"w-4\"\nclaim = \"gate-w-4\"\nbays = 1\ndisk = \"shared-scratch\"\n\
             min_free_gb = 7\n",
            "node = \"w-4\"\nclaim = \"gate-w-4\"\nbays = 1\ndisk = \"shared-scratch\"\n\
             min_free_gb = 7\nkeep_free_pct = 100\n",
        ] {
            let text = format!("[[station]]\n[[station.gate_hosts]]\n{refused}");
            assert!(declared_hosts(&text).is_err(), "{text}");
        }
        let manifest = include_str!("../../../../../../infra/gate-runner/gate-runner.yaml");
        assert!(
            manifest.contains("- {name: GATE_DISK, value: required}"),
            "the gate container renders GATE_DISK for the binding to set"
        );
        assert!(
            manifest
                .contains("- name: gate-disk\n          persistentVolumeClaim: {claimName: gate}")
        );
        assert!(manifest.contains(
            "requiredDuringSchedulingIgnoredDuringExecution:\n            nodeSelectorTerms:"
        ));
    }

    /// A live gate Job bound to `node` as `node_binding::bind` binds it.
    fn gate_on(name: &str, packet: &str, node: &str) -> Value {
        let mut g = gate(name, packet, true);
        g["spec"] = json!({"template": {"spec": {"affinity": {"nodeAffinity": {
            "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
                {"matchExpressions": [
                    {"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"},
                    {"key": "kubernetes.io/hostname", "operator": "In", "values": [node]}]}]}}}}}});
        g
    }

    /// A bound launch: reserve on `host`, then make a Job bound to it.
    async fn launch_on(
        port: Arc<Launcher>,
        packet: &'static str,
        max: usize,
        host: &GateHost,
    ) -> Result<Held> {
        let held = reserve(port.as_ref(), packet, "boss-dev", "img", max, Some(host)).await?;
        port.server
            .lock()
            .await
            .gates
            .push(gate_on(&format!("gate-{packet}"), packet, &host.node));
        Ok(held)
    }

    /// DESIGN f0a10a23 CAR 2 (amended 2026-12-10): a request bound to a
    /// node takes only that host's bays. w-1 full with three gates bound
    /// to it, a w-1 request waits — a place, not a fault — while a w-4
    /// request takes bay 3, w-4's range. A second w-4 request waits on
    /// w-4 even under a looser bound of five: the host's own bays hold.
    #[tokio::test]
    async fn a_bound_request_takes_only_its_nodes_bays() {
        let hosts = two_hosts();
        let server = Arc::new(Mutex::new(Server {
            gates: vec![
                gate_on("gate-a", "a", "w-1"),
                gate_on("gate-b", "b", "w-1"),
                gate_on("gate-c", "c", "w-1"),
            ],
            ..Server::default()
        }));
        let one = launchers(&server, 1);
        let refused = launch_on(one(), "w1", 4, &hosts[0]).await.unwrap_err();
        assert!(refused.downcast_ref::<NoGateBay>().is_some(), "{refused:#}");
        assert!(format!("{refused:#}").contains("on w-1"), "{refused:#}");
        let taken = launch_on(launchers(&server, 1)(), "w4", 4, &hosts[1])
            .await
            .unwrap();
        assert_eq!(taken.name, "gate-bay-3");
        assert_eq!(live_gates(&server).await, 4);
        // w-4 with its one bay held: a second w-4 request waits.
        let again = launch_on(launchers(&server, 1)(), "w4b", 5, &hosts[1])
            .await
            .unwrap_err();
        assert!(format!("{again:#}").contains("on w-4"), "{again:#}");
    }

    /// An UNBOUND live gate Job — an older launcher's, or a hand-made one —
    /// counts against every host, and an unbound request still reserves
    /// across every index as before.
    #[test]
    fn an_unbound_gate_counts_against_every_host_and_an_unbound_request_plans_as_before() {
        let hosts = two_hosts();
        let now = t(NOW);
        let census = Census {
            gates: vec![gate("gate-old", "old", true), gate_on("gate-a", "a", "w-1")],
            claims: vec![claim(3, "p4", "2026-10-17T06:02:00Z")],
            ..Census::default()
        };
        assert_eq!(occupants_on(&census, &hosts[0], now).len(), 2);
        // w-4: the unbound gate and its pending claim in its range.
        assert_eq!(occupants_on(&census, &hosts[1], now).len(), 2);
        assert_eq!(free_on(&census, &hosts[0], now), 1);
        assert_eq!(free_on(&census, &hosts[1], now), 0);
        assert_eq!(
            plan_on(&census, 4, None, now),
            Plan::Take {
                index: 0,
                replace: None
            }
        );
        assert_eq!(
            plan_on(&census, 4, Some(&hosts[0]), now),
            Plan::Take {
                index: 0,
                replace: None
            }
        );
        assert!(matches!(
            plan_on(&census, 4, Some(&hosts[1]), now),
            Plan::Full(_)
        ));
    }

    /// When the waiting requests could not be read, the node chosen is
    /// what it was before backlog 7fe00359: the host with the most free
    /// bays, ties to the first declared (w-1).
    #[test]
    fn an_unread_queue_chooses_the_host_with_the_most_free_bays_ties_to_the_first() {
        let hosts = two_hosts();
        let now = t(NOW);
        let empty = Census::default();
        assert_eq!(choose(&hosts, &empty, None, now).unwrap().node, "w-1");
        let w1_busy = Census {
            gates: vec![gate_on("gate-a", "a", "w-1"), gate_on("gate-b", "b", "w-1")],
            ..Census::default()
        };
        // w-1 one free, w-4 one free: a tie goes to w-1.
        assert_eq!(choose(&hosts, &w1_busy, None, now).unwrap().node, "w-1");
        let w1_full = Census {
            gates: vec![
                gate_on("gate-a", "a", "w-1"),
                gate_on("gate-b", "b", "w-1"),
                gate_on("gate-c", "c", "w-1"),
            ],
            ..Census::default()
        };
        assert_eq!(choose(&hosts, &w1_full, None, now).unwrap().node, "w-4");
        assert!(choose(&[], &empty, None, now).is_none());
        // Every bay busy: both read zero free, so w-1, whatever its line.
        assert_eq!(choose(&hosts, &busy(3, 1), None, now).unwrap().node, "w-1");
    }

    /// What a census already shows, so a request is never one load in it
    /// and another in the line (backlog 7fe00359): a live gate, an ended
    /// one, and a claim whose gate Job is not made yet.
    #[test]
    fn a_census_names_every_packet_it_already_shows() {
        let census = Census {
            gates: vec![gate("gate-a", "a", true), gate("gate-b", "b", false)],
            claims: vec![claim(0, "a", NOW), claim(1, "c", NOW)],
            ..Census::default()
        };
        assert_eq!(census.packets(), ["a", "b", "c"].into_iter().collect());
        assert!(Census::default().packets().is_empty());
    }

    /// A census of `w1` gates live on w-1 and `w4` on w-4.
    fn busy(w1: usize, w4: usize) -> Census {
        let on = |node: &'static str, count: usize| {
            (0..count).map(move |i| gate_on(&format!("gate-{node}-{i}"), "running", node))
        };
        Census {
            gates: on("w-1", w1).chain(on("w-4", w4)).collect(),
            ..Census::default()
        }
    }

    /// `choose` with `w1` requests waiting for w-1 and `w4` for w-4.
    fn chosen(census: &Census, w1: usize, w4: usize) -> String {
        let on = |node: &'static str, count: usize| {
            (0..count).map(move |_| gate_on("gate-waiting", "waiting", node))
        };
        let waiting: Vec<Value> = on("w-1", w1).chain(on("w-4", w4)).collect();
        choose(&two_hosts(), census, Some(&waiting), t(NOW))
            .unwrap()
            .node
            .clone()
    }

    /// A QUEUED GATE COUNTS IN ITS HOST'S LOAD (backlog 7fe00359). The
    /// choice read the bays in use and never the requests already
    /// waiting, so with every bay busy both hosts read zero free and the
    /// whole line was bound to w-1: for 380 separate minutes of the 52
    /// hours to 2026-12-14T20:26Z a request bound to w-1 waited while w-4
    /// ran no gate. A host's score is its free bays minus the requests
    /// waiting for it; the highest wins, ties to the first declared.
    #[test]
    fn a_queued_gate_counts_in_its_hosts_load() {
        let hosts = two_hosts();
        let now = t(NOW);
        let full = busy(3, 1);
        // The defect: one waits on w-1, none on w-4.
        assert_eq!(chosen(&full, 1, 0), "w-4");
        // The reverse load, and no line at all: the tie is w-1's.
        assert_eq!(chosen(&full, 0, 1), "w-1");
        assert_eq!(chosen(&full, 0, 0), "w-1");
        // One request each way is a tie, so w-1's; a second on w-1 sends
        // the next to w-4. A request is a request, whichever host it waits
        // for: weighing w-1's three bays against w-4's one was the wider
        // rule review fb5f7527 F1 refused without David's word.
        assert_eq!(chosen(&full, 1, 1), "w-1");
        assert_eq!(chosen(&full, 2, 1), "w-4");
        // w-1 with one bay free and w-4 full: one waiting for w-1 ties
        // them, so w-1; a second sends the next to w-4.
        assert_eq!(chosen(&busy(2, 1), 1, 0), "w-1");
        assert_eq!(chosen(&busy(2, 1), 2, 0), "w-4");
        // A host with a free bay and nobody waiting wins over a full one.
        assert_eq!(chosen(&busy(2, 1), 0, 0), "w-1");
        assert_eq!(chosen(&busy(3, 0), 0, 0), "w-4");
        assert_eq!(chosen(&Census::default(), 0, 0), "w-1");
        // An unbound request waits for the host whose claim it mounts.
        assert_eq!(
            choose(&hosts, &full, Some(&[request_mounting("gate")]), now)
                .unwrap()
                .node,
            "w-4"
        );
    }

    /// A READ LINE WITH NOBODY IN IT CHOOSES AS DAVID'S RULE DOES (review
    /// fb5f7527 F1). His amendment of 2026-12-10 on design f0a10a23 binds
    /// a request to the host with the most free bays, ties to w-1. The
    /// first cut of this car compared load per bay even when the line was
    /// read and empty, so with w-1 at one or two of three busy and w-4
    /// idle it sent the request to w-4, where his rule keeps it on w-1.
    /// An empty line changes nothing: in every occupancy of the two hosts
    /// the choice is the one made with the line unread.
    #[test]
    fn a_readable_empty_queue_chooses_the_host_with_the_most_free_bays() {
        let hosts = two_hosts();
        let now = t(NOW);
        // The review's two cases: w-1 two free against one, then one each.
        assert_eq!(chosen(&busy(1, 0), 0, 0), "w-1");
        assert_eq!(chosen(&busy(2, 0), 0, 0), "w-1");
        for w1 in 0..=3 {
            for w4 in 0..=1 {
                let census = busy(w1, w4);
                assert_eq!(
                    choose(&hosts, &census, Some(&[]), now).map(|h| &h.node),
                    choose(&hosts, &census, None, now).map(|h| &h.node),
                    "w-1 {w1} of 3 busy, w-4 {w4} of 1"
                );
            }
        }
        // Every bay busy and one already waiting for w-1: w-4 takes it.
        assert_eq!(chosen(&busy(3, 1), 1, 0), "w-4");
    }

    /// A REQUEST BOUND TO A NODE THAT IS NO LONGER A GATE HOST IS REFUSED
    /// BY NAME (review f5092a61 F3). Its bytes are immutable, so no bay of
    /// any host can ever be taken for it: the refusal is `NotAGateHost`,
    /// naming the node, never `NoGateBay` (a place in line it would wait
    /// in forever), so the resident supervisor settles it as never
    /// launching. A bound host and an unbound request take as before.
    #[test]
    fn a_request_bound_to_a_node_no_longer_a_gate_host_is_refused_by_name() {
        let hosts = two_hosts();
        assert_eq!(host_of(Some("w-4"), &hosts).unwrap(), Some(&hosts[1]));
        assert_eq!(host_of(None, &hosts).unwrap(), None);
        let w1_alone = &hosts[..1];
        let refused = host_of(Some("w-4"), w1_alone).expect_err("w-4 has left the row");
        assert_eq!(refused.node, "w-4");
        let error = anyhow::Error::from(refused).context("sending gate-run abc");
        assert!(
            error
                .chain()
                .any(|c| c.downcast_ref::<NotAGateHost>().is_some()),
            "{error:#}"
        );
        assert!(!crate::gate::no_gate_bay(&error), "{error:#}");
        assert!(
            format!("{error:#}").contains("bound to node w-4"),
            "{error:#}"
        );
    }

    /// A gate request as rendered, unbound, mounting `claim` on its gate
    /// volume (the shipped manifest's is `gate`, w-1's; pinned above).
    fn request_mounting(claim: &str) -> Value {
        json!({"spec": {"template": {"spec": {"volumes": [
            {"name": "gate-disk", "persistentVolumeClaim": {"claimName": claim}}]}}}})
    }

    /// AN UNBOUND REQUEST NEVER TAKES W-4'S BAY (review 8ea8de65 F2). A
    /// request is rendered unbound when no host is offered — including
    /// when the proof read fails at submission, which skips w-1 as well
    /// as w-4 — and it mounts the manifest's claim `gate`, w-1's Micron
    /// drive. With the bound at four and bays 0..2 held, a reservation
    /// across 0..max took index 3 and ran a fourth gate on that drive,
    /// whose bound is three. So it takes only the bays of the host whose
    /// claim it mounts — w-1, 0..3 — and waits when they are held; a
    /// claim no declared host owns is refused; and with no host the row
    /// and tree agree on, it plans across the bound as before.
    #[tokio::test]
    async fn an_unbound_request_takes_only_the_bays_of_the_host_whose_claim_it_mounts() {
        let hosts = two_hosts();
        let unbound = request_mounting("gate");
        let host = request_host(&unbound, &hosts).unwrap();
        assert_eq!(host, Some(&hosts[0]), "an unbound request is w-1's");
        let server = Arc::new(Mutex::new(Server::default()));
        for (index, packet) in [(0, "a"), (1, "b"), (2, "c")] {
            server
                .lock()
                .await
                .claims
                .insert(bay_name(index), claim(index, packet, NOW));
        }
        let port = launchers(&server, 1)();
        let refused = reserve(port.as_ref(), "d", "boss-dev", "img", 4, host)
            .await
            .unwrap_err();
        assert!(refused.downcast_ref::<NoGateBay>().is_some(), "{refused:#}");
        assert!(
            !server.lock().await.claims.contains_key(&bay_name(3)),
            "bay 3 is w-4's; an unbound request never takes it"
        );
        let elsewhere = request_host(&request_mounting("gate-x"), &hosts)
            .expect_err("a claim no declared host owns");
        assert!(format!("{elsewhere:#}").contains("gate-x"), "{elsewhere:#}");
        assert!(request_host(&json!({}), &hosts).is_err(), "no gate volume");
        assert_eq!(request_host(&unbound, &[]).unwrap(), None);
        // A bound request is its node's, whatever claim it mounts.
        let mut bound = request_mounting("gate-w-4");
        bound["spec"]["template"]["spec"]["affinity"] =
            gate_on("g", "p", "w-4")["spec"]["template"]["spec"]["affinity"].clone();
        assert_eq!(request_host(&bound, &hosts).unwrap(), Some(&hosts[1]));
    }

    /// THE ACCEPTANCE LINE (ac8d3157): two separate launchers racing for
    /// the last bay — 2 running, bound 3 — produce exactly one Job, and
    /// the other is told no bay is free. Each read the same free bay
    /// before either created anything, which is the shape the four
    /// breaches had.
    #[tokio::test]
    async fn two_launchers_racing_for_the_last_bay_make_exactly_one_job() {
        let server = Arc::new(Mutex::new(Server {
            gates: vec![gate("gate-a", "a", true), gate("gate-b", "b", true)],
            ..Server::default()
        }));
        let barrier = Arc::new(Barrier::new(2));
        let launcher = || {
            Arc::new(Launcher {
                server: server.clone(),
                barrier: barrier.clone(),
                first: Mutex::new(true),
            })
        };
        let (one, two) = tokio::join!(launch(launcher(), "c1", 3), launch(launcher(), "c2", 3));
        let s = server.lock().await;
        let live = s.gates.iter().filter(|g| job_live(g)).count();
        assert_eq!(live, 3, "exactly one more Job: {:?}", s.gates);
        assert!(
            one.is_ok() != two.is_ok(),
            "one launch, one refusal: {one:?} {two:?}"
        );
        let refused = one.err().or(two.err()).unwrap();
        assert!(refused.downcast_ref::<NoGateBay>().is_some(), "{refused:#}");
    }

    /// The same race over a bay that FREED: both read bay 0's gate as
    /// ended, both delete it by its old UID — one finds it gone — and only
    /// one claim of that name can be made. The loser reads again, finds
    /// the bound reached, and makes nothing; it never deletes the claim
    /// the winner just took, because that one has another UID.
    #[tokio::test]
    async fn two_launchers_retaking_one_ended_bay_make_exactly_one_job() {
        let mut ended = claim(0, "z", "2026-10-17T05:00:00Z");
        ended["metadata"]["uid"] = json!("uid-old-bay-0");
        let server = Arc::new(Mutex::new(Server {
            gates: vec![
                gate("gate-a", "a", true),
                gate("gate-b", "b", true),
                gate("gate-z", "z", false),
            ],
            claims: [("gate-bay-0".to_string(), ended)].into_iter().collect(),
            ..Server::default()
        }));
        let barrier = Arc::new(Barrier::new(2));
        let launcher = || {
            Arc::new(Launcher {
                server: server.clone(),
                barrier: barrier.clone(),
                first: Mutex::new(true),
            })
        };
        let (one, two) = tokio::join!(launch(launcher(), "c1", 3), launch(launcher(), "c2", 3));
        let s = server.lock().await;
        assert_eq!(
            s.gates.iter().filter(|g| job_live(g)).count(),
            3,
            "{:?}",
            s.gates
        );
        assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
        let won = one.as_ref().or(two.as_ref()).unwrap();
        assert_eq!(
            s.claims.get("gate-bay-0").and_then(uid_of),
            Some(won.uid.as_str())
        );
    }

    fn launchers(server: &Arc<Mutex<Server>>, racing: usize) -> impl Fn() -> Arc<Launcher> {
        let server = server.clone();
        let barrier = Arc::new(Barrier::new(racing));
        move || {
            Arc::new(Launcher {
                server: server.clone(),
                barrier: barrier.clone(),
                first: Mutex::new(true),
            })
        }
    }

    async fn live_gates(server: &Arc<Mutex<Server>>) -> usize {
        server
            .lock()
            .await
            .gates
            .iter()
            .filter(|g| job_live(g))
            .count()
    }

    /// THE ACCEPTANCE LINE OF BACKLOG 3d2bc001, in the shape of its
    /// 18:39Z reading (2026-11-04): gate-bay-1 is held by a car gate whose
    /// claim is long past its grace, and the conductor's train gate and a
    /// car gate both read ONE bay in use before either took anything.
    /// Exactly one gets a bay — gate-bay-0, never the held gate-bay-1 —
    /// and the other is told no bay is free, which is a place in the line
    /// (`NoGateBay`), not a fault. When the held gate ends, the waiter
    /// takes the bay it freed: still two, never three. Train gates and car
    /// gates are the same gate Jobs to the census, so they count inside
    /// the same bays.
    ///
    /// Measured the same day off every gate-run's own `launched_at` (the
    /// native Job's creationTimestamp) and its gate end: no two gate Jobs
    /// held one bay and none ran three wide after the bound became 2 on
    /// 2026-11-01. The "three wide" readings counted a completed `Gate
    /// launched` step, which closes when the packet is ACCEPTED into the
    /// line, as a running gate: 797d371b read launched at 18:39:19Z and its
    /// Job was made at 18:58:59Z, after 577e13e1's gate ended at 18:58:15Z.
    #[tokio::test]
    async fn two_launches_in_one_second_with_one_bay_held_issue_exactly_one_bay() {
        let server = Arc::new(Mutex::new(Server {
            gates: vec![gate("gate-held", "held", true)],
            claims: [(
                "gate-bay-1".to_string(),
                claim(1, "held", "2026-10-17T05:20:00Z"),
            )]
            .into_iter()
            .collect(),
            ..Server::default()
        }));
        let racer = launchers(&server, 2);
        let (train, car) = tokio::join!(launch(racer(), "train", 2), launch(racer(), "car", 2));
        assert!(train.is_ok() != car.is_ok(), "{train:?} {car:?}");
        let (won, lost, waiter) = match (&train, &car) {
            (Ok(won), Err(lost)) => (won, lost, "car"),
            (Err(lost), Ok(won)) => (won, lost, "train"),
            other => panic!("one bay, one place in the line: {other:?}"),
        };
        assert_eq!(won.name, "gate-bay-0", "a held bay is never issued");
        assert!(lost.downcast_ref::<NoGateBay>().is_some(), "{lost:#}");
        assert_eq!(live_gates(&server).await, 2);
        assert_eq!(
            server
                .lock()
                .await
                .claims
                .get("gate-bay-1")
                .and_then(uid_of),
            Some("uid-bay-1-held"),
            "the held bay's claim is untouched"
        );
        // The held gate ends; the waiter's next attempt takes ITS bay.
        server.lock().await.gates[0] = gate("gate-held", "held", false);
        let later = launch(launchers(&server, 1)(), waiter, 2).await.unwrap();
        assert_eq!(later.name, "gate-bay-1");
        assert_eq!(live_gates(&server).await, 2);
    }

    /// Three launches inside one second against two free bays: two bays,
    /// one each, and the third waits (backlog 3d2bc001).
    #[tokio::test]
    async fn three_launches_against_two_free_bays_take_two_and_the_third_waits() {
        let server = Arc::new(Mutex::new(Server::default()));
        let racer = launchers(&server, 3);
        let (a, b, c) = tokio::join!(
            launch(racer(), "a", 2),
            launch(racer(), "b", 2),
            launch(racer(), "c", 2)
        );
        let mut bays: Vec<String> = [&a, &b, &c]
            .iter()
            .filter_map(|r| r.as_ref().ok().map(|h| h.name.clone()))
            .collect();
        bays.sort();
        assert_eq!(bays, ["gate-bay-0", "gate-bay-1"], "{a:?} {b:?} {c:?}");
        let waiting: Vec<&anyhow::Error> = [&a, &b, &c]
            .into_iter()
            .filter_map(|r| r.as_ref().err())
            .collect();
        assert_eq!(waiting.len(), 1);
        assert!(
            waiting[0].downcast_ref::<NoGateBay>().is_some(),
            "{:#}",
            waiting[0]
        );
        assert_eq!(live_gates(&server).await, 2);
    }

    /// The gate-run says how many bays were occupied when it took its
    /// own, and by whom — this claim counted (backlog 3d2bc001). Without
    /// it, a reader who counts packets by their steps cannot tell a gate
    /// that ran beside two others from one that waited for a bay.
    #[tokio::test]
    async fn the_bay_record_says_how_many_bays_were_occupied_when_it_was_taken() {
        let server = Arc::new(Mutex::new(Server {
            gates: vec![gate("gate-held", "held", true)],
            claims: [(
                "gate-bay-1".to_string(),
                claim(1, "held", "2026-10-17T05:20:00Z"),
            )]
            .into_iter()
            .collect(),
            ..Server::default()
        }));
        let held = launch(launchers(&server, 1)(), "car", 2).await.unwrap();
        assert_eq!(held.occupants, ["gate-held", "gate-bay-0 for car"]);
        let gates = json!({"name": "gates", "version": 1, "kind": "equipment",
            "automaton": "automation:gate-runner", "bays": 2, "status": "active"});
        assert_eq!(
            bound_from(&gates)
                .unwrap()
                .record(&held.name, None, &held.occupants),
            json!({"bay": "gate-bay-0", "node": null, "bound": 2, "station_bays": 2,
                "station": {"name": "gates", "version": 1},
                "occupied": 2, "occupants": ["gate-held", "gate-bay-0 for car"]})
        );
    }

    /// A census that cannot be read takes no bay: fail closed.
    #[tokio::test]
    async fn an_unreadable_census_takes_no_bay() {
        struct Dark;
        #[async_trait::async_trait]
        impl BayPort for Dark {
            async fn census(&self) -> Result<Census> {
                bail!("kubectl get --raw refused")
            }
            async fn create(&self, _: &Value) -> Result<Created> {
                panic!("nothing may be created blind")
            }
            async fn delete(&self, _: &str, _: &str) -> Result<bool> {
                panic!("nothing may be deleted blind")
            }
            fn now(&self) -> chrono::DateTime<chrono::Utc> {
                t(NOW)
            }
        }
        let e = reserve(&Dark, "p", "boss-dev", "img", 3, None)
            .await
            .unwrap_err();
        assert!(
            e.downcast_ref::<NoGateBay>().is_none(),
            "a fault is not a place: {e:#}"
        );
    }

    #[test]
    fn a_claim_is_a_podless_job_the_gate_readers_do_not_select() {
        let c = claim_document(2, "p", "boss-dev", "registry/img:tag");
        assert_eq!(c["metadata"]["name"], "gate-bay-2");
        assert_eq!(c["spec"]["suspend"], true);
        assert_ne!(c["metadata"]["labels"]["app"], "gate-runner");
        assert_eq!(c["metadata"]["labels"][PACKET_LABEL], "p");
        assert_eq!(
            gate_image(&json!({"spec": {"template": {"spec": {
            "containers": [{"image": "registry/img:tag"}]}}}}))
            .unwrap(),
            "registry/img:tag"
        );
        assert!(gate_image(&json!({})).is_err());
    }
}
