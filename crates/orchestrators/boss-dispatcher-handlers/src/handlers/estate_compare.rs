//! `estate.compare` — declared vs observed; the difference is the finding.
//!
//! THE OTHER HALF OF THE ESTATE SPLIT (59ef456a). The `nodes` registry
//! says what machines we MEANT to have; `jobs.estate.observed` records
//! what a look at the cluster FOUND. Neither writes the other — if the
//! observer updated the registry, the cluster would become the source
//! of truth for its own declaration and nothing could ever be found
//! MISSING, only silently added. This handler is the comparison the
//! split exists for: it reads both sides over HTTP and records what
//! disagrees.
//!
//! EVENTED, NOT ON CADENCE — a deliberate divergence from the packet's
//! "handler on cadence" sketch, and strictly simpler: the rule fires on
//! `jobs.estate.observed`, so the observation arrives IN
//! `ctx.event_payload` and there is no `/api/events/tail` read, no
//! two-surface handler, and no second clock. The comparison inherits
//! the observation's own daily cadence; if the observer never fires,
//! the missing comparison datapoint is the signal, same as the census.
//!
//! SCOPE IS LOAD-BEARING. The observer's scope is `kubernetes-nodes`:
//! it can only see machines that joined the cluster. The registry also
//! declares machines the observer can NEVER see — the forge host and
//! boss-gcp — and counting those as "missing" would cry wolf on two
//! rows every single run. A declared row participates in this
//! comparison iff its role names a cluster node (`talos-*`) and it is
//! not retired. An observation carrying any OTHER scope is recorded
//! with its findings marked unknown-scope rather than guessed at.
//!
//! REPORT FIRST, RAISE LATER (the census's Q2 posture, unchanged): one
//! POST to `/api/estate/comparison` per observation, recording counts
//! and findings as a measured series. No packet is opened here — the
//! base rate is unknown, and a noisy raiser trains people to ignore
//! it. The raiser comes later, calibrated against this series.
//!
//! HONEST LIMITS:
//! - **Units are compared, never converted.** Both sides state memory
//!   and disk in GiB rounded to nearest — the one rule, stated once
//!   (migration 202608301905). A 1 GiB disagreement here is a real
//!   finding, not arithmetic.
//! - **Disk drift is informational.** Observed `disk_gb` is Kubernetes
//!   ephemeral-storage capacity, which is a filesystem's view, not the
//!   hardware's; it lands in `disk_informational`, not `drift`.
//! - **Disk HEADROOM is hard, on both scopes** (a520737f). Capacity
//!   drifting from the declaration is a paperwork question; a machine
//!   running out of room stops the pipeline, so one floor
//!   ([`disk_tight_finding`]) is applied to every observed machine
//!   whatever scope it arrived under. It could not fire for a cluster
//!   node until the observer started reading free space, and w-1 — the
//!   node every gate compiles on — was the one that mattered.
//!   `disk_unmeasured` is how a node that stops reporting free space
//!   stays distinguishable from one that has plenty.
//! - **A NotReady node is present, not absent.** It appears in
//!   `not_ready` and still counts as observed — a sick machine is
//!   there, and "missing" must keep meaning missing.
//! - **A failed read fails the firing.** No partial comparison is
//!   recorded; the schedule of the series makes the missing datapoint
//!   visible, and the runner logs the failure loudly.
//!
//! RETAINED WHEN THE RECORD CANNOT TAKE IT (packet 6bf34846). Both the
//! reads and the write above go to the jobs API, which is the thing
//! this stage is part of watching — CLAUDE.md §Diagnosis, *an alarm
//! that reports through its subject dies with it*. A failing firing
//! NAKs for redelivery, but that budget is 8 deliveries across a ~98
//! second backoff (`boss-nats::durable`), so an outage of any real
//! length dead-lettered the observation and the comparison was simply
//! never made — a hole in the series, and with it a hole in the
//! evidence `estate.alarm` reads back to decide whether a hard finding
//! has persisted.
//!
//! So a firing the record refuses now RETAINS the observation and
//! replays it on the next firing the record answers, oldest first
//! (`super::spool`, the Rust half of the mechanism the host observer
//! already has in `infra/estate/observe-lib.sh`). What is kept is the
//! OBSERVATION, not the comparison: during an outage the declared-nodes
//! read fails too, so there is no comparison yet to keep, and replay
//! re-runs this same code over it. The replayed comparison carries the
//! observation's ORIGINAL `observed_at`, so the series afterwards shows
//! readings that arrived late rather than readings that never were.
//!
//! `estate.alarm` needs no spool of its own, and that is a conclusion
//! from its code rather than an omission: it holds no state (`the SoR
//! is the state; the handler stays stateless`), re-derives every
//! finding from this series on each firing, and fires on every
//! comparison. Give it back the comparisons and its raise re-derives
//! itself; a raise it could not file during an outage is re-computed
//! and filed on the next comparison after it, deduped by
//! `estate_finding` the way a re-raise always is.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value as Json, json};

use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext};

use super::common::{api_client, get_json, post_json, rows_or_refuse};
use super::spool::{PostFuture, Spool};

/// The cluster scope this comparator understands. The observer stamps
/// it; anything else known is routed below, and the rest is recorded
/// as unknown rather than compared wrongly.
pub(crate) const KNOWN_SCOPE: &str = "kubernetes-nodes";

/// The field every comparison names the ids it JUDGED in, per findings
/// field: `{"disk_tight": ["w-1", …], "not_ready": […], …}` (backlog
/// c11bfb77). A finding's absence says the condition is gone only where
/// the comparator looked; an id whose reading was unmeasured, unread or
/// simply not in the observation is not listed, and `estate.recover`
/// counts a comparison toward recovery only for a key listed here (or
/// present). Without it an `ops_credentials_absent` alarm on a host
/// whose credentials were never readable closed itself in three rows.
pub(crate) const EVALUATED: &str = "evaluated";

/// The ids of the observed nodes carrying both disk readings — the
/// ones the floor was applied to. The rest are `disk_unmeasured`.
fn disk_evaluated(observed: &[&Json]) -> Vec<Json> {
    observed
        .iter()
        .filter(|n| {
            n.get("disk_free_gb").and_then(Json::as_i64).is_some()
                && n.get("disk_gb").and_then(Json::as_i64).is_some()
        })
        .filter_map(|n| n.get("id").cloned())
        .collect()
}

/// The ids of the observed nodes carrying a `ready` reading — a node
/// without one was not judged ready or not.
fn ready_evaluated(observed: &[&Json]) -> Vec<Json> {
    observed
        .iter()
        .filter(|n| n.get("ready").and_then(Json::as_bool).is_some())
        .filter_map(|n| n.get("id").cloned())
        .collect()
}

/// The per-host scope (`observe-host.sh`). A host observation carries
/// ONE machine — the script reads its own /proc — so its comparison is
/// SELF-SCOPED: declared-vs-observed for exactly the ids in the
/// observation, never an absence sweep (comparing one host's POST
/// against every declared host would find all the others "missing" on
/// every firing). A host that stops posting entirely is a missing
/// datapoint in the series — `estate.alarm`'s silence sweep is what
/// notices it (a7a19a1a; it was a stated follow-up here until then).
pub(crate) const HOST_SCOPE: &str = "host";

/// The per-host unit scope (`observe-units.sh`, packet 729329c6). Like
/// HOST_SCOPE it is SELF-SCOPED — the observation names the units it
/// watched and their health; there is no declared-units registry to
/// sweep, so the comparison passes the observer's own verdicts through
/// as findings. Without this branch every five-minute unit observation
/// would dead-end as unknown_scope — the exact class the HOST_SCOPE
/// comment above records fixing (49a8d842).
pub(crate) const UNITS_SCOPE: &str = "host-units";

/// The door scope (`infra/estate/observe-door.sh`, backlog e6406701):
/// the estate's doors, probed from OUTSIDE what they open onto. The
/// dev pod's two ssh doors were dark ~36 hours from 2026-09-22T23:23Z
/// and a person found it (incident 55d001b0) — the pod judged its own
/// door once at boot, and nothing outside it ever looked again. Like
/// UNITS_SCOPE it is self-judged by the observation: there is no
/// declared-doors registry row to sweep, the observation carries both
/// what was probed and the band it is judged against
/// (`infra/estate/doors.toml`). Unlike the host scopes it is ONE
/// series for the whole scope — every door rides one observation — so
/// its comparisons carry no `host`, as the cluster's do not.
pub(crate) const DOOR_SCOPE: &str = "door";

/// The forge's reading of each cluster node's kubelet filesystem
/// through the Talos API (`infra/estate/observe-nodefs.sh`, backlog
/// eeac3d56). It exists because the in-cluster observer's own free-space
/// read went through the kubelet as `get nodes/proxy`, which is exec into
/// any pod; the reading moved outside the cluster and the grant went.
///
/// It is an INPUT, not a series judged here: the kubernetes-nodes
/// observer carries the newest reading's figures onto its own
/// observation, and the disk floor, `disk_unmeasured` and the blind-class
/// alarm are all judged THERE, once. So [`compare_nodefs`] records what
/// the reading held and names the nodes the forge could not read, and
/// raises no class of its own — a second judgement would file every
/// cluster disk alarm twice, under two series that recover separately.
pub(crate) const NODEFS_SCOPE: &str = "talos-nodefs";

/// The disk floor that turns a reading into a HARD finding (49a8d842:
/// the forge host — 228G, 83% full, "THE TIGHT ONE" — could fill and
/// the comparison would keep answering unknown_scope). Free below 16
/// GiB, or below 35% of capacity while also under the headroom ceiling
/// below, is `disk_tight` — the percentage rules in the middle of the
/// disk-size range and an absolute number rules at each end.
///
/// WHICH FILESYSTEM THE NUMBERS DESCRIBE — the thing that makes the
/// percentage mean one thing across two surfaces (a520737f). Both
/// `disk_gb` and `disk_free_gb` are total-and-available of ONE
/// filesystem, the one the work writes into on that machine, rounded to
/// nearest GiB by the one rule:
/// - **host scope** (`observe-host.sh`): `df -k /` — the root
///   filesystem, where the forge's docker store and CI checkouts live.
/// - **kubernetes-nodes scope** (`boss-estate-observe.yaml`): the
///   kubelet's root filesystem, "nodefs" — where the image store,
///   emptyDirs and the gate's warm target live. `disk_gb` is
///   `status.capacity.ephemeral-storage` and `disk_free_gb` is the
///   kubelet summary API's `node.fs.availableBytes`; the kubelet
///   derives the first from a statfs of the same filesystem the second
///   reports, so numerator and denominator describe one volume.
///   A cluster node's `/` is a read-only Talos squashfs and is NOT what
///   fills, which is why nodefs is the filesystem named here.
///
/// The trap this comment exists to keep shut: a volume seen from INSIDE
/// a pod is a third thing again, and reading one of those as a
/// node-level figure is how the gap this floor now closes stayed hidden.
///
/// WHY 35% (was 8%). The alarm is worth waking someone for only if it
/// arrives BEFORE the pipeline stops: the CI host's locomotive refuses
/// a run below 70 GB, the sweep keeps 100 GB, the conductor will not
/// board below 40 GB. On a 228 GB forge 8% was 18 GB — a packet that
/// would have landed hours after CI had gone red (2026-09-05: the
/// series ran 109 → 71 GB across eight trains with no finding at all).
/// 35% of 228 is 80 GB: above the locomotive's floor by the three
/// consecutive comparisons the raiser demands before it files. At 45 GB
/// and below 35% is under the 16 GiB minimum, which then rules — the
/// same reading as before for hosts that do less. (This said a 48 GB
/// bastion; 35% of 48 is 16.8, so there the percentage still rules by
/// one GB — found when the finding began stating its floor, e4ec8150.)
const DISK_TIGHT_FLOOR_GB: i64 = 16;
const DISK_TIGHT_FLOOR_PCT: i64 = 35;

/// WHY THE PERCENTAGE IS CAPPED — the clause the comment above reasoned
/// out for the SMALL end and not at all for the large one (8e425862).
/// Above this much free space the percentage is not consulted: the
/// effective floor is `max(16 GiB, min(35% of capacity, 200 GB))`.
///
/// The reason is that 35% of a big enough disk overshoots every absolute
/// floor the pipeline actually enforces. w-1, the 929 GB build node, sat
/// at 305 GB free = 32.8% on 2026-09-11 and was therefore `disk_tight`
/// while holding FOUR TIMES the highest of them; the raiser dedups per
/// host + condition, so alarm packet 290a5269 could never settle, and a
/// permanently-true alarm is the "a check nobody reads is a check that
/// is not running" failure from CLAUDE.md §Diagnosis — it teaches the
/// operator to discount `disk_tight` on the forge too, where the number
/// is real. Same raise (8 → 35) overshooting in the other direction.
///
/// DERIVED, NOT PICKED — twice the highest of the three absolute floors
/// this pipeline enforces, read out of the files that enforce them on
/// 2026-09-11:
/// - **40 GB** — the locomotive's run-START refusal,
///   `infra/forge/locomotive.sh` (`BOSS_CI_MIN_FREE_GB:-40`; 70 until
///   2026-09-16, when the floor caught up with the Rust build having
///   moved to the cluster gate — the file says why).
/// - **100 GB** — the disk sweep's floor,
///   `infra/forge/disk-floor-sweep.service`
///   (`Environment=BOSS_DISK_FLOOR_GB=100`; the script's own default is
///   40, raised here deliberately because a floor only buys headroom if
///   it is higher than the one it defends). The highest, so the ceiling
///   is 2 × 100.
/// - **40 GB** — the conductor's boarding refusal, delivery-policy
///   `ci_host_floor_gb` (compiled fallback
///   `boss-cli::delivery_policy::COMPILED_CI_HOST_FLOOR_GB`, live value a
///   registry row: `202609050500-the-ci-host-floor-is-forty.sql`).
///
/// §9a asks for a collapse, not a fourth number, and this is the honest
/// reason it is a constant: two of those three floors are shell and
/// systemd text, and the third is a `pub(crate)` compile-time fallback
/// for a value whose authority is a database row — none is reachable
/// from this crate. So the duplication is PINNED instead, by
/// `the_headroom_ceiling_is_pinned_to_the_floors_it_was_derived_from`,
/// which reads all three out of the tree and fails naming the one that
/// moved. A pin is a holding action: if these floors ever land in one
/// registry, this constant should read it and the pin should go.
///
/// The doubling is headroom for the gap between a floor and the work
/// that eats into it — the same argument the sweep's unit makes for
/// keeping 100 against CI's 70. At 2 × 100 on the 929 GB build node the
/// percentage stops ruling at 21.5%, which still leaves `disk_tight`
/// able to fire on w-1 with ~200 GB in hand: far earlier than any floor
/// that stops the pipeline, and no longer permanently.
const DISK_TIGHT_HEADROOM_CEILING_GB: i64 = 200;

/// Longhorn's `storage-minimal-available-percentage`: a disk with less
/// than this share of its maximum available takes no new replica.
/// Longhorn's default, live on this cluster (every Longhorn verb reads
/// it live, `infra/lib/longhorn-ledger.sh`; their fixtures carry 25).
///
/// WHY A CLUSTER NODE'S FLOOR ANSWERS TO IT (backlog 67e98635). Every
/// Talos node's Longhorn default disk is `/var/lib/longhorn` on EPHEMERAL
/// — the kubelet's nodefs, the very filesystem `disk_gb`/`disk_free_gb`
/// describe (node-disk-usage read Longhorn's `available` and nodefs'
/// both as 231.2 GiB on w-1). At 2026-10-19 14:50Z w-1 crossed 25% of
/// 928.9 GiB and every new dev-build worker volume provisioned and never
/// got a replica, while the floor above, capped at 200 GB, stayed clean:
/// on a disk of 727 GB and more the headroom ceiling sits UNDER
/// Longhorn's refusal, and an alarm that arrives after the pipeline stops
/// is the failure the 35% raise was made to prevent. So on the cluster
/// scope the floor is at least Longhorn's plus
/// [`LONGHORN_FLOOR_MARGIN_PCT`]. A host has no Longhorn disk, and its
/// floor is unchanged.
const LONGHORN_MINIMAL_AVAILABLE_PCT: i64 = 25;

/// How far above Longhorn's floor the alarm stands: within 10% of it is
/// `disk_tight` — 23 GB of warning on w-1, inside the three consecutive
/// readings the raiser wants at the rate images arrive (one ~0.9 GiB
/// boss-ci per train), and far from permanently true once the kubelet's
/// image GC (50/40 on every worker since 67e98635) holds the disk at
/// half full.
///
/// The dev pod's /scratch reclaim must act ABOVE a cluster node's whole
/// `disk_tight` floor, not at Longhorn's: its rule is the
/// `SCRATCH_RECLAIM_*` keys in `infra/build-floor.env`, pinned above
/// `disk_floor_gb(total).max(longhorn_alarm_gb(total))` at every disk
/// size from 100 GB to 10 TB by boss-testing's
/// `the_scratch_reclaim_floor_sits_above_the_estates_disk_tight_floor`
/// (backlog 4cc39798), which reads this pair and the three
/// `DISK_TIGHT_*` constants above out of this file — raise any of the
/// five past the reclaim's rule and that test names the disk.
const LONGHORN_FLOOR_MARGIN_PCT: i64 = 10;

/// Longhorn's own floor for a disk of `total_gb`, rounded UP as every
/// floor here is (free is whole GB, so `free < 232.25` is `free < 233`).
fn longhorn_floor_gb(total_gb: i64) -> i64 {
    (total_gb * LONGHORN_MINIMAL_AVAILABLE_PCT + 99) / 100
}

/// Longhorn's floor plus its margin, rounded up.
fn longhorn_alarm_gb(total_gb: i64) -> i64 {
    (total_gb * LONGHORN_MINIMAL_AVAILABLE_PCT * (100 + LONGHORN_FLOOR_MARGIN_PCT) + 9_999) / 10_000
}

/// Which surface a disk reading came from — what decides whether a
/// Longhorn disk shares its filesystem.
#[derive(Clone, Copy, PartialEq)]
enum DiskScope {
    /// `observe-host.sh`: a host's root filesystem; no Longhorn disk.
    Host,
    /// The kubernetes-nodes observation: a Talos node's nodefs, where
    /// Longhorn's default disk lives.
    ClusterNode,
}

/// The floor applied to one observed node — ONE definition, read by
/// both scopes (CLAUDE.md §9a: the floor is a fact, and a fact that
/// lives twice drifts). `None` when the node is fine OR when it carries
/// no usable pair of numbers; an unmeasured node is not a clean one, and
/// [`compare`] records that separately as `disk_unmeasured`.
fn disk_tight_finding(node: &Json, scope: DiskScope) -> Option<Json> {
    let id = node.get("id").and_then(Json::as_str)?;
    let free = node.get("disk_free_gb").and_then(Json::as_i64)?;
    let total = node.get("disk_gb").and_then(Json::as_i64)?;
    let floor = match scope {
        DiskScope::Host => disk_floor_gb(total),
        DiskScope::ClusterNode => disk_floor_gb(total).max(longhorn_alarm_gb(total)),
    };
    // The finding carries the floor it crossed (e4ec8150): the
    // comparison holds that number when it decides, and an alarm that
    // says `free_gb: 192` without it sends the reader to re-derive the
    // rule from this file — the reduce-before-storing class. A cluster
    // node's carries Longhorn's own floor too, the number the refusal
    // that stops volumes is made at (67e98635).
    (total > 0 && free < floor).then(|| {
        let mut finding = json!({ "id": id, "free_gb": free, "disk_gb": total, "floor_gb": floor });
        if scope == DiskScope::ClusterNode {
            finding["longhorn_floor_gb"] = json!(longhorn_floor_gb(total));
        }
        finding
    })
}

/// The effective floor for a disk of `total_gb`, in whole GB: free
/// strictly below it is `disk_tight`. It is the MAX of an absolute
/// minimum and a CAPPED percentage — `max(DISK_TIGHT_FLOOR_GB, min(pct
/// of capacity, DISK_TIGHT_HEADROOM_CEILING_GB))`. The cap is the clause
/// that was missing: a percentage alone rules at BOTH ends of the
/// disk-size range, and on a big enough disk 35% is more headroom than
/// anything in this pipeline asks for (8e425862). The percentage is
/// rounded UP: free is whole GB, so `free < 79.8` and `free < 80` are
/// the same test, and the stated floor is the one the test applies.
fn disk_floor_gb(total_gb: i64) -> i64 {
    let pct = (total_gb * DISK_TIGHT_FLOOR_PCT + 99) / 100;
    // Both bounds are consts with minimum < ceiling, so clamp's
    // max-below-min panic cannot arise.
    pct.clamp(DISK_TIGHT_FLOOR_GB, DISK_TIGHT_HEADROOM_CEILING_GB)
}

/// The self-scoped host comparison, pure: for each observed host that
/// is also declared, drift on the identity fields + the disk floor;
/// `not_ready` passes through; an observed host nobody declared is the
/// same w-1 class as the cluster scope.
pub(crate) fn compare_host(declared: &[Json], observation: &Json) -> Json {
    let observed: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let mut observed_not_declared: Vec<Json> = Vec::new();
    let mut drift: Vec<Json> = Vec::new();
    let mut disk_tight: Vec<Json> = Vec::new();
    let mut not_ready: Vec<Json> = Vec::new();
    let mut ops_absent: Vec<Json> = Vec::new();
    let mut ops_unmeasured: Vec<Json> = Vec::new();
    // Every declared host whose credentials were JUDGED: absent, present,
    // or owing none (a host that stopped declaring the role no longer
    // carries the claim). Never an unmeasured one — the forge's rows were
    // all unmeasured for a week (c11bfb77).
    let mut ops_evaluated: Vec<Json> = Vec::new();

    for node in &observed {
        let Some(id) = node.get("id").and_then(Json::as_str) else {
            continue;
        };
        if node.get("ready").and_then(Json::as_bool) == Some(false) {
            not_ready.push(json!(id));
        }
        if let Some(finding) = disk_tight_finding(node, DiskScope::Host) {
            disk_tight.push(finding);
        }
        let dec = declared
            .iter()
            .find(|d| d.get("id").and_then(Json::as_str) == Some(id));
        let Some(dec) = dec else {
            observed_not_declared.push(json!({
                "id": id,
                "address": node.get("address"),
                "cpu": node.get("cpu"),
                "memory_gb": node.get("memory_gb"),
            }));
            continue;
        };
        match ops_credentials_finding(dec, node) {
            Some(Ok(finding)) => {
                ops_absent.push(finding);
                ops_evaluated.push(json!(id));
            }
            Some(Err(unmeasured)) => ops_unmeasured.push(unmeasured),
            None => ops_evaluated.push(json!(id)),
        }
        let mut fields = serde_json::Map::new();
        for key in ["cpu", "memory_gb"] {
            let d = dec.get(key).cloned().unwrap_or(Json::Null);
            let o = node.get(key).cloned().unwrap_or(Json::Null);
            if !d.is_null() && d != o {
                fields.insert(key.into(), json!({ "declared": d, "observed": o }));
            }
        }
        if !fields.is_empty() {
            drift.push(json!({ "id": id, "fields": fields }));
        }
    }

    json!({
        // The series identity: a self-scoped comparison is one host's
        // reading, and the raiser keys persistence per (scope, host).
        // Without this stamp a CLEAN comparison is anonymous, so two
        // hosts interleaving one scope erase each other's persistence.
        "host": observed.first().and_then(|n| n.get("id")).cloned().unwrap_or(Json::Null),
        "counts": {
            "observed": observed.len(),
            "observed_not_declared": observed_not_declared.len(),
            "drift": drift.len(),
            "disk_tight": disk_tight.len(),
            // Counted as well as listed (ea5e0e8b): a reader that judges
            // counts — /it/estate's verdict — read a sick host as clean.
            "not_ready": not_ready.len(),
            "ops_credentials_absent": ops_absent.len(),
        },
        "findings": {
            "observed_not_declared": observed_not_declared,
            "drift": drift,
            "disk_tight": disk_tight,
            "not_ready": not_ready,
            "ops_credentials_absent": ops_absent,
            "ops_credentials_unmeasured": ops_unmeasured,
        },
        EVALUATED: {
            "not_ready": ready_evaluated(&observed),
            "disk_tight": disk_evaluated(&observed),
            "ops_credentials_absent": ops_evaluated,
        },
    })
}

/// The role whose declaration obliges a host to hold root material
/// under its ops directory (`infra/estate/roles.toml`, design 1bc4b4ed).
const CLUSTER_OPERATOR_ROLE: &str = "cluster-operator";

/// The tree's estate declaration, compiled in for credentials and
/// report-only PVC intent (design 32e7cf87). The
/// `[ops_credentials.<host>]` tables say which credentials each
/// cluster-operator holds and who brings each into being (design
/// 835c0c9c, decision 3; backlog f371c749). The shell check on the
/// hosts reads the same tables from the same file; a test in
/// boss-testing (a_host_declares_the_ops_credentials_it_holds) holds the
/// two readings equal, because two parsers of one spelling can still
/// disagree (CLAUDE.md §9a). The node rows themselves are the registry's
/// (`declared`, read over HTTP) and are not read from here.
const ESTATE_TOML: &str = include_str!("../../../../../infra/estate/estate.toml");

/// Who brings a declared credential into being — the whole of what the
/// alarm's act text turns on.
#[derive(Debug, Clone, PartialEq)]
enum Material {
    /// Cannot be minted from anything the estate holds: placing it is
    /// David's act.
    Root,
    /// Derivable, so the credential broker delivers it — never a hand
    /// placement (CLAUDE.md §Doors, the credential broker). `delivery`
    /// is the packet that builds or runs that delivery.
    Scoped {
        delivery: String,
        delivery_title: String,
    },
}

/// A talosconfig has no scoped form (design 835c0c9c, decision 3), so a
/// declaration that calls one scoped is refused rather than believed —
/// it would route Talos admin to a delivery that cannot narrow it.
const UNSCOPABLE: &str = "talosconfig";

/// Every host's declared credential set, by host id. A malformed
/// declaration is refused whole, naming the entry — never read in part.
fn ops_credential_sets(text: &str) -> Result<Vec<(String, Vec<(String, Material)>)>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let Some(sets) = table.get("ops_credentials") else {
        return Ok(Vec::new());
    };
    let sets = sets
        .as_table()
        .ok_or("[ops_credentials] is not a table of hosts")?;
    sets.iter()
        .map(|(host, creds)| {
            let creds = creds
                .as_table()
                .ok_or(format!("[ops_credentials.{host}] is not a table"))?;
            let parsed = creds
                .iter()
                .map(|(cred, spec)| {
                    let field = |k: &str| spec.get(k).and_then(toml::Value::as_str);
                    let material = match (field("material"), field("delivery"), field("delivery_title")) {
                        (Some("root"), None, None) => Material::Root,
                        (Some("scoped"), Some(d), Some(t)) if cred != UNSCOPABLE && !d.is_empty() => {
                            Material::Scoped {
                                delivery: d.to_string(),
                                delivery_title: t.to_string(),
                            }
                        }
                        _ => {
                            return Err(format!(
                                "ops_credentials.{host}.{cred}: want {{ material = \"root\" }} or \
                                 {{ material = \"scoped\", delivery, delivery_title }} (a {UNSCOPABLE} \
                                 is never scoped), got {spec}"
                            ));
                        }
                    };
                    Ok((cred.clone(), material))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok((host.clone(), parsed))
        })
        .collect()
}

/// The act that brings one declared credential into being, in words a
/// reader acts on. Root material names David; a scoped credential names
/// its broker delivery and never a person.
fn ops_credential_act(dir: &str, id: &str, cred: &str, material: &Material) -> String {
    match material {
        Material::Root => format!(
            "place {dir}/{cred} root:root 600 on {id} — root material, David's act \
             (design 835c0c9c)"
        ),
        Material::Scoped {
            delivery,
            delivery_title,
        } => format!(
            "{dir}/{cred} on {id} is a scoped credential the credential broker delivers \
             (backlog {delivery}: {delivery_title}) — never placed by hand"
        ),
    }
}

/// The declared credential set, judged (backlog 714bc71f). A host that
/// DECLARES `cluster-operator` is expected to hold the set its
/// `[ops_credentials.<id>]` table in estate.toml names ([`ESTATE_TOML`]):
/// the forge its admin kubeconfig and talosconfig, root material only
/// David can place; boss-gcp the scoped break-glass kubeconfig alone,
/// which the credential broker delivers (backlog f371c749 — until
/// 2026-09-29 every operator was judged against the forge's set, and the
/// act told David to hand-place a talosconfig on the public edge). The
/// converge records an absence as not-ready and must not fail over it —
/// no converge can repair it — so this is where the absence becomes
/// something a reader is interrupted by: a HARD finding `estate.alarm`
/// raises as one urgent packet per host, whose entry names, credential
/// by credential, the act that clears it.
///
/// The observation carries `ops_credentials: {dir, state}`, where
/// `state` is the one check's own words (`infra/estate/ops-credentials.sh`,
/// read by the converge too): `present`, `not ready: <cred>:<why> …`,
/// `unmeasured: …` or `undeclared: …`. Only `not ready` NAMING A
/// DECLARED CREDENTIAL is hard — it covers a file that is there with the
/// wrong owner or mode as well as one that is absent, and the entry
/// quotes which; a credential the host is not declared to hold is no
/// finding, whatever an older observer checked. A reading that is
/// missing, unmeasured or undeclared on a declared operator, or an
/// operator the tree declares no set for, is `Err` — informational,
/// never hard (a guess is the crying-wolf class), but never silently
/// clean either. `None` for a host that does not declare the role or
/// holds its set.
fn ops_credentials_finding(declared: &Json, node: &Json) -> Option<Result<Json, Json>> {
    let declares = declared
        .get("roles")
        .and_then(Json::as_array)
        .is_some_and(|r| r.iter().any(|x| x.as_str() == Some(CLUSTER_OPERATOR_ROLE)));
    if !declares {
        return None;
    }
    let id = node.get("id").and_then(Json::as_str).unwrap_or("");
    let set = match ops_credential_sets(ESTATE_TOML) {
        Ok(sets) => sets
            .into_iter()
            .find(|(host, _)| host == id)
            .map(|(_, s)| s),
        Err(why) => {
            return Some(Err(json!({
                "id": id,
                "state": format!("infra/estate/estate.toml's credential declaration does not parse: {why}"),
            })));
        }
    };
    let Some(set) = set.filter(|s| !s.is_empty()) else {
        return Some(Err(json!({
            "id": id,
            "state": format!(
                "{id} declares {CLUSTER_OPERATOR_ROLE}, but infra/estate/estate.toml declares no \
                 [ops_credentials.{id}] set, so there is nothing to judge its reading against"
            ),
        })));
    };
    let creds = node.get("ops_credentials");
    let state = creds
        .and_then(|c| c.get("state"))
        .and_then(Json::as_str)
        .unwrap_or("");
    if state == "present" {
        return None;
    }
    if !state.starts_with("not ready") {
        let why = if state.is_empty() {
            "the observation carries no ops_credentials reading"
        } else {
            state
        };
        return Some(Err(json!({ "id": id, "state": why })));
    }
    let dir = creds
        .and_then(|c| c.get("dir"))
        .and_then(Json::as_str)
        .unwrap_or("/etc/boss-ops");
    // The check writes each shortfall as ` <cred>:<why>`, so a declared
    // name preceded by a space and followed by a colon is one it named.
    let short: Vec<&(String, Material)> = set
        .iter()
        .filter(|(cred, _)| state.contains(&format!(" {cred}:")))
        .collect();
    if short.is_empty() {
        return None;
    }
    Some(Ok(json!({
        "id": id,
        "state": state,
        "credentials": short.iter().map(|(cred, _)| cred.as_str()).collect::<Vec<_>>(),
        "act": short
            .iter()
            .map(|(cred, material)| ops_credential_act(dir, id, cred, material))
            .collect::<Vec<_>>()
            .join("; "),
    })))
}

/// How long an UNRECORDED dead-letter stays a finding (8834804a). The
/// dispatcher's counters are monotonic for the process lifetime, so
/// "unrecorded > 0" alone would keep the finding present on every
/// comparison until the next deploy and re-raise the alarm after every
/// settle. Judged against the observation's own `observed_at`, never
/// the clock, so a replayed comparison answers as it would have when
/// the reading was taken. A day: long enough that the 15-minute series
/// carries it through the alarm's three consecutive readings many times
/// over, and for the operator to read the dispatcher's WARN (the only
/// other record) before the pod that holds it rolls.
pub(crate) const DEAD_LETTER_RECENT_S: i64 = 24 * 3600;

/// The id the dead-letter finding is keyed on. There is one dispatcher
/// per deployment and it is a service, not a node, so it does not
/// collide with any observed machine's id.
const DISPATCHER_ID: &str = "boss-dispatcher";

/// The dispatcher's dead-letter counters, read by the cluster observer
/// off `/api/dispatcher/readyz` and carried on the kubernetes-nodes
/// observation as `dispatcher`. Pure. Returns `(hard, unread)`: the
/// hard finding when an unrecorded dead-letter is recent, or the reason
/// the counters could not be read when they could not — never both,
/// never neither-and-zero. A body the counters are missing from (the
/// wrong surface answered 200) is UNREAD, not zero: the quiet answer is
/// the one this whole packet exists to refuse.
fn dead_letter_finding(observation: &Json) -> (Option<Json>, Option<String>) {
    let Some(dispatcher) = observation.get("dispatcher").filter(|d| !d.is_null()) else {
        let why = observation
            .get("dispatcher_unread")
            .and_then(Json::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "the observation carries no dispatcher reading".to_string());
        return (None, Some(why));
    };
    let Some(unrecorded) = dispatcher
        .get("dead_letters_unrecorded")
        .and_then(Json::as_u64)
    else {
        return (
            None,
            Some(
                "the dispatcher reading carries no numeric dead_letters_unrecorded — the wrong \
                 surface answered, or the dispatcher predates the counter"
                    .to_string(),
            ),
        );
    };
    if unrecorded == 0 {
        return (None, None);
    }
    let last_unrecorded = dispatcher
        .get("last_unrecorded_dead_letter_unix")
        .and_then(Json::as_i64)
        .unwrap_or(0);
    // Age against the observation's stamp. An unparseable stamp cannot
    // judge recency, so the count stands as the finding — loud, not quiet.
    let age_s = observation
        .get("observed_at")
        .and_then(Json::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp() - last_unrecorded);
    if age_s.is_some_and(|age| age > DEAD_LETTER_RECENT_S) {
        return (None, None);
    }
    (
        Some(json!({
            "id": DISPATCHER_ID,
            "dead_letters": dispatcher.get("dead_letters"),
            "dead_letters_unrecorded": unrecorded,
            "last_unrecorded_dead_letter_unix": last_unrecorded,
            "age_s": age_s,
        })),
        None,
    )
}

fn dispatcher_lag_finding(observation: &Json) -> (Option<Json>, Option<Json>) {
    use boss_dispatcher::rules::lag::{
        LAG_AGE_THRESHOLD_SECONDS, LAG_PENDING_THRESHOLD, LAG_SAMPLE_MAX_AGE_SECONDS,
    };
    let unread = |why: &str| (None, Some(json!({"id": DISPATCHER_ID, "reason": why})));
    let Some(lag) = observation.pointer("/dispatcher/rules_consumer_lag") else {
        return unread("dispatcher consumer lag was not observed");
    };
    let Some(now) = observation
        .get("observed_at")
        .and_then(Json::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|at| at.timestamp())
    else {
        return unread("observation time unavailable");
    };
    let Some(at) = lag.get("observed_at_unix").and_then(Json::as_i64) else {
        return unread("lag sample time unavailable");
    };
    if lag.get("status").and_then(Json::as_str) != Some("observed")
        || !now
            .checked_sub(at)
            .is_some_and(|age| (0..=LAG_SAMPLE_MAX_AGE_SECONDS).contains(&age))
    {
        return unread("consumer lag sample unavailable or stale");
    }
    let (Some(pending), Some(ack_pending)) = (
        lag.get("pending").and_then(Json::as_u64),
        lag.get("ack_pending").and_then(Json::as_u64),
    ) else {
        return unread("consumer lag counts unavailable");
    };
    let age = lag
        .get("oldest_unacked_published_unix")
        .and_then(Json::as_i64)
        .and_then(|published| now.checked_sub(published))
        .filter(|age| *age >= 0);
    if pending > LAG_PENDING_THRESHOLD || age.is_some_and(|age| age > LAG_AGE_THRESHOLD_SECONDS) {
        return (
            Some(
                json!({"id":DISPATCHER_ID, "pending":pending, "ack_pending":ack_pending,
            "oldest_unacked_age_seconds":age, "sample":lag,
            "pending_threshold":LAG_PENDING_THRESHOLD,"age_threshold_seconds":LAG_AGE_THRESHOLD_SECONDS}),
            ),
            None,
        );
    }
    if (pending > 0 || ack_pending > 0) && age.is_none() {
        return unread("backlog age unknown; counts alone cannot establish recovery");
    }
    (None, None)
}

#[cfg(test)]
mod dispatcher_lag_tests {
    use super::*;

    #[test]
    fn extreme_sample_times_are_unmeasured_not_a_comparator_panic() {
        for at in [i64::MIN, i64::MAX] {
            let observation = json!({"observed_at":"2026-10-30T14:00:00Z","nodes":[],"dispatcher":{
                "dead_letters_unrecorded":0,"rules_consumer_lag":{"status":"observed","observed_at_unix":at,
                    "pending":0,"ack_pending":0}}});
            assert_eq!(
                compare(&[], &observation)[EVALUATED]["dispatcher_lag"],
                json!([])
            );
        }
    }

    #[test]
    fn a_backlogged_but_bound_dispatcher_is_a_hard_estate_finding() {
        let observation = json!({"observed_at":"2026-10-30T14:00:00Z", "nodes":[],
            "dispatcher":{"dead_letters_unrecorded":0,
                "rules_consumer_lag":{"status":"observed", "observed_at_unix":1793368800,
                    "pending":1001,"ack_pending":12,"oldest_unacked_published_unix":1793368200}}});
        let comparison = compare(&[], &observation);
        assert_eq!(comparison["counts"]["dispatcher_lag"], 1);
        assert_eq!(
            comparison["findings"]["dispatcher_lag"][0]["id"],
            "boss-dispatcher"
        );
    }

    #[test]
    fn unread_stale_and_unknown_age_cannot_clear_a_lag_alarm() {
        let mut observation = json!({"observed_at":"2026-10-30T14:00:00Z", "nodes":[],
            "dispatcher":{"dead_letters_unrecorded":0}});
        for lag in [
            json!(null),
            json!({"status":"unavailable"}),
            json!({"status":"observed","observed_at_unix":1793368700,"pending":0,"ack_pending":0}),
            json!({"status":"observed","observed_at_unix":1793368800,"pending":1,"ack_pending":0}),
            json!({"status":"observed","observed_at_unix":1793368801,"pending":0,"ack_pending":0}),
        ] {
            observation["dispatcher"]["rules_consumer_lag"] = lag;
            let comparison = compare(&[], &observation);
            assert_eq!(comparison["counts"]["dispatcher_lag"], 0);
            assert_eq!(comparison[EVALUATED]["dispatcher_lag"], json!([]));
            assert_eq!(
                comparison["findings"]["dispatcher_lag_unmeasured"][0]["id"],
                DISPATCHER_ID
            );
        }
        observation["dispatcher"]["rules_consumer_lag"] =
            json!({"status":"observed","observed_at_unix":1793368800,"pending":0,"ack_pending":0});
        let comparison = compare(&[], &observation);
        assert_eq!(
            comparison[EVALUATED]["dispatcher_lag"],
            json!([DISPATCHER_ID])
        );
        assert_eq!(
            comparison["findings"]["dispatcher_lag_unmeasured"],
            json!([])
        );
    }

    #[test]
    fn age_detects_a_small_old_backlog_and_thresholds_are_strict() {
        let mut observation = json!({"observed_at":"2026-10-30T14:00:00Z","nodes":[],"dispatcher":{
            "dead_letters_unrecorded":0,"rules_consumer_lag":{"status":"observed","observed_at_unix":1793368800,
                "pending":1,"ack_pending":0,"oldest_unacked_published_unix":1793368499}}});
        assert_eq!(compare(&[], &observation)["counts"]["dispatcher_lag"], 1);
        observation["dispatcher"]["rules_consumer_lag"]["pending"] = json!(1000);
        observation["dispatcher"]["rules_consumer_lag"]["oldest_unacked_published_unix"] =
            json!(1793368500);
        assert_eq!(compare(&[], &observation)["counts"]["dispatcher_lag"], 0);
    }
}

/// A declared row participates in the kubernetes-nodes comparison iff
/// its role names a cluster node. conductor/forge roles never
/// participate — the observer cannot see them, so their absence is a
/// fact about the instrument, not the estate.
fn participates(declared: &Json) -> bool {
    let retired = declared
        .get("retired")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let role = declared.get("role").and_then(Json::as_str).unwrap_or("");
    !retired && role.starts_with("talos-")
}

/// The comparison, pure: declared registry rows vs one observation.
/// Returns the full findings payload minus the envelope fields the
/// handler adds (scope, observed_at, observer).
pub(crate) fn compare(declared: &[Json], observation: &Json) -> Json {
    let observed: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let observed_id = |n: &Json| n.get("id").and_then(Json::as_str).map(str::to_string);

    let mut observed_not_declared: Vec<Json> = Vec::new();
    let mut declared_not_observed: Vec<Json> = Vec::new();
    let mut drift: Vec<Json> = Vec::new();
    let mut disk_informational: Vec<Json> = Vec::new();
    let mut disk_tight: Vec<Json> = Vec::new();
    let mut disk_unmeasured: Vec<Json> = Vec::new();
    let mut not_ready: Vec<Json> = Vec::new();

    let participating: Vec<&Json> = declared.iter().filter(|d| participates(d)).collect();

    for node in &observed {
        let Some(id) = observed_id(node) else {
            continue;
        };
        if node.get("ready").and_then(Json::as_bool) == Some(false) {
            not_ready.push(json!(id));
        }
        // The floor, before the declared lookup — the same order the
        // host scope uses, and for the same reason: a machine nobody
        // declared is still a machine that can fill, and w-1 (the node
        // that compiles this repository) was undeclared for five days.
        if let Some(finding) = disk_tight_finding(node, DiskScope::ClusterNode) {
            disk_tight.push(finding);
        } else if node.get("disk_free_gb").and_then(Json::as_i64).is_none()
            || node.get("disk_gb").and_then(Json::as_i64).is_none()
        {
            // No free-space reading at all — the state this whole scope
            // was in until a520737f, in which `disk_tight` cannot fire
            // and a filling node is indistinguishable from a healthy
            // one. The observer's kubelet read is best-effort so the
            // rest of the observation survives losing it; this is where
            // losing it becomes visible. Informational, not hard —
            // `estate.alarm` does not read this key.
            disk_unmeasured.push(json!(id));
        }
        let Some(dec) = participating
            .iter()
            .find(|d| d.get("id").and_then(Json::as_str) == Some(id.as_str()))
        else {
            // The w-1 class: a machine nobody declared. The expensive
            // one — the node that compiles the repo was invisible for
            // five days.
            observed_not_declared.push(json!({
                "id": id,
                "address": node.get("address"),
                "cpu": node.get("cpu"),
                "memory_gb": node.get("memory_gb"),
                "purpose": node.get("purpose"),
            }));
            continue;
        };

        // Same machine on both sides: compare what the registry
        // declares against what the observer measured, field by field.
        let mut fields = serde_json::Map::new();
        for key in ["cpu", "memory_gb", "address"] {
            let d = dec.get(key).cloned().unwrap_or(Json::Null);
            let o = node.get(key).cloned().unwrap_or(Json::Null);
            if d != o {
                fields.insert(key.into(), json!({ "declared": d, "observed": o }));
            }
        }
        if !fields.is_empty() {
            drift.push(json!({ "id": id, "fields": fields }));
        }
        // Disk is informational: observed disk is ephemeral-storage,
        // a filesystem's view. Reported only when both sides claim one.
        let (dd, od) = (dec.get("disk_gb"), node.get("disk_gb"));
        if let (Some(dd), Some(od)) = (dd, od)
            && !dd.is_null()
            && !od.is_null()
            && dd != od
        {
            disk_informational.push(json!({ "id": id, "declared": dd, "observed": od }));
        }
    }

    for dec in &participating {
        let Some(id) = dec.get("id").and_then(Json::as_str) else {
            continue;
        };
        if !observed
            .iter()
            .any(|n| n.get("id").and_then(Json::as_str) == Some(id))
        {
            // Declared, not seen: a machine that died, was removed, or
            // never joined. The observer CAN see this class — that is
            // what the scope filter above guarantees.
            declared_not_observed.push(json!({
                "id": id,
                "role": dec.get("role"),
                "address": dec.get("address"),
            }));
        }
    }

    // The one non-machine reading on this scope (8834804a): the
    // dispatcher's dead-letter counters, carried by the same observer
    // because the cluster CronJob is the one actor that can reach the
    // dispatcher's in-cluster door AND sign a write to the record.
    let (dead_letters_unrecorded, dispatcher_unread) = dead_letter_finding(observation);
    let dead_letters_unrecorded: Vec<Json> = dead_letters_unrecorded.into_iter().collect();
    let (dispatcher_lag, dispatcher_lag_unmeasured) = dispatcher_lag_finding(observation);
    let lag_evaluated = dispatcher_lag_unmeasured.is_none();
    let dispatcher_lag: Vec<Json> = dispatcher_lag.into_iter().collect();
    let dispatcher_lag_unmeasured: Vec<Json> = dispatcher_lag_unmeasured.into_iter().collect();

    json!({
        "counts": {
            "observed": observed.len(),
            "participating_declared": participating.len(),
            "observed_not_declared": observed_not_declared.len(),
            "declared_not_observed": declared_not_observed.len(),
            "drift": drift.len(),
            "disk_tight": disk_tight.len(),
            "disk_unmeasured": disk_unmeasured.len(),
            // Counted as well as listed (ea5e0e8b): /it/estate's verdict
            // reads counts, so a finding with none rendered a NotReady
            // node as "no drift" — the 2026-09-11 cp-2 + w-1 class.
            "not_ready": not_ready.len(),
            "dead_letters_unrecorded": dead_letters_unrecorded.len(),
            "dispatcher_lag": dispatcher_lag.len(),
        },
        "findings": {
            "observed_not_declared": observed_not_declared,
            "declared_not_observed": declared_not_observed,
            "drift": drift,
            "disk_informational": disk_informational,
            "disk_tight": disk_tight,
            "disk_unmeasured": disk_unmeasured,
            "not_ready": not_ready,
            "dead_letters_unrecorded": dead_letters_unrecorded,
            "dispatcher_unread": dispatcher_unread,
            "dispatcher_lag": dispatcher_lag,
            "dispatcher_lag_unmeasured": dispatcher_lag_unmeasured,
        },
        EVALUATED: {
            "not_ready": ready_evaluated(&observed),
            // Every participating declared row is judged here: seen, or
            // declared and not seen.
            "declared_not_observed": participating
                .iter()
                .filter_map(|d| d.get("id").cloned())
                .collect::<Vec<_>>(),
            "disk_tight": disk_evaluated(&observed),
            // Judged only when the counters were read: an unread
            // dispatcher yields no finding AND no evaluation.
            "dead_letters_unrecorded": if dispatcher_unread.is_none() { vec![DISPATCHER_ID] } else { vec![] },
            "dispatcher_lag": if lag_evaluated { vec![DISPATCHER_ID] } else { vec![] },
        },
    })
}

/// Units retired BY DESIGN that a per-host observer still watches, so a
/// stale observation reports them unhealthy on every ~5-minute firing.
/// Keyed `(host, unit)` and matched host-scoped: a retired unit's
/// inevitable "inactive" is suppressed on ITS host only, while the same
/// unit name on any OTHER host still surfaces.
///
/// `boss-gcp` / `boss-train.service`: the conductor moved into the
/// cluster on 2026-09-04 (feat/conductor-cutover), and the boss-gcp node
/// registry `notes` say "boss-train.service here is retired by design."
/// boss-gcp's `observe-units.sh` still lists it in the default UNITS
/// set, so every unit observation flags it — a persistent false alarm
/// that masks real findings.
///
/// INTERIM. The durable fix is boss-gcp's per-host `observe-units`
/// config dropping the unit from what it watches; that needs boss-gcp to
/// converge, which it does not today. Remove this entry once it does.
const RETIRED_UNITS: &[(&str, &str)] = &[("boss-gcp", "boss-train.service")];

/// The self-scoped unit comparison, pure: every observed unit whose
/// observer did not stamp `healthy: true` is a finding. Deliberately
/// no recomputation from the raw states — the observer derived health
/// with the journal in hand, and a comparator that second-guesses its
/// instrument is a second instrument. A row without a healthy flag
/// counts as unhealthy: a malformed instrument must surface, not pass.
///
/// The journal excerpt is NOT copied into the finding — it rides the
/// observation row this comparison was computed from, and the
/// comparisons series is what the eventual raiser gets calibrated on
/// (report first, raise later), so it carries names and counts, not
/// twenty lines of log per unit per five minutes.
///
/// KNOWN-RETIRED units are suppressed by `RETIRED_UNITS` below — a unit
/// an observer still watches after it was retired by design reports
/// unhealthy forever, and that inevitability is noise, not a finding
/// (CLAUDE.md's "a check nobody reads" hazard: constant false alarms
/// train people to ignore the surface).
pub(crate) fn compare_units(observation: &Json) -> Json {
    let nodes: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let mut units = 0usize;
    let mut units_unhealthy: Vec<Json> = Vec::new();
    // `<host>/<unit>` for every unit this observation reported on — the
    // id the raiser keys a unit by. A unit the observer stopped watching
    // is no longer judged, so its alarm is not closed by its absence.
    let mut units_evaluated: Vec<Json> = Vec::new();
    // Running units outside the host's declared roster (backlog
    // 6647ac9a): the observer names them as `undeclared_units`, and they
    // are the paperwork class `observed_not_declared` already is for a
    // machine nobody declared — not HARD, so estate.alarm does not raise
    // on them. An observer that could not ask says `undeclared_unread`,
    // carried here so a zero count is never the only record of it.
    let mut observed_not_declared: Vec<Json> = Vec::new();
    let mut undeclared_unread: Vec<Json> = Vec::new();

    for node in &nodes {
        let host = node.get("id").and_then(Json::as_str).unwrap_or("");
        for u in node
            .get("undeclared_units")
            .and_then(Json::as_array)
            .map(|a| a.iter())
            .into_iter()
            .flatten()
        {
            observed_not_declared.push(json!({
                "host": host,
                "unit": u.get("unit"),
                "active_state": u.get("active_state"),
                "sub_state": u.get("sub_state"),
            }));
        }
        if let Some(reason) = node.get("undeclared_unread").and_then(Json::as_str) {
            undeclared_unread.push(json!({ "host": host, "reason": reason }));
        }
        for unit in node
            .get("units")
            .and_then(Json::as_array)
            .map(|a| a.iter())
            .into_iter()
            .flatten()
        {
            units += 1;
            if let Some(name) = unit.get("unit").and_then(Json::as_str)
                && !host.is_empty()
                && !name.is_empty()
            {
                units_evaluated.push(json!(format!("{host}/{name}")));
            }
            if unit.get("healthy").and_then(Json::as_bool) == Some(true) {
                continue;
            }
            // Suppress a KNOWN-RETIRED unit on ITS host: an observer still
            // watching a by-design-dead unit reports it inactive forever,
            // and that inevitability is noise, not a finding. Host-scoped
            // — the same unit name on any other host still surfaces — and
            // it stays counted in `units`, only kept out of the findings.
            let unit_name = unit.get("unit").and_then(Json::as_str).unwrap_or("");
            if RETIRED_UNITS
                .iter()
                .any(|&(h, u)| h == host && u == unit_name)
            {
                continue;
            }
            units_unhealthy.push(json!({
                "host": host,
                "unit": unit.get("unit"),
                "load_state": unit.get("load_state"),
                "active_state": unit.get("active_state"),
                "sub_state": unit.get("sub_state"),
                "result": unit.get("result"),
                "exec_main_status": unit.get("exec_main_status"),
            }));
        }
    }

    json!({
        // Same series stamp as compare_host, same reason: the raiser
        // must tell this host's five-minute series from its neighbor's.
        "host": nodes.first().and_then(|n| n.get("id")).cloned().unwrap_or(Json::Null),
        "counts": {
            "hosts": nodes.len(),
            "units": units,
            "units_unhealthy": units_unhealthy.len(),
            "observed_not_declared": observed_not_declared.len(),
        },
        "findings": {
            "units_unhealthy": units_unhealthy,
            "observed_not_declared": observed_not_declared,
            "undeclared_unread": undeclared_unread,
        },
        EVALUATED: {
            "units_unhealthy": units_evaluated,
        },
    })
}

/// The door comparison, pure (backlog e6406701): every half the
/// observer did not stamp `open: true` is dark, and a dark half is
/// judged against its door's declared band — dark for at least
/// `band_s` (the observation's `observed_at` minus the half's
/// `dark_since`) is `door_dark`, the HARD finding; less is
/// `door_dimming`, visible and never raised.
///
/// The observer, not this function, holds when a half first went dark:
/// it is the instrument that saw the transition, the way the cluster
/// watchdog counts its own dark checks. What this function adds is the
/// judgement, over nothing but the observation, so a replayed reading
/// is judged exactly as it was when it was taken.
///
/// NO EVIDENCE OF DURATION IS NOT A PASS: a dark half with no readable
/// `dark_since`, or a door with no `band_s`, is `door_dark` — a
/// malformed instrument surfaces, as a unit row with no healthy flag
/// does. A half with no `open` flag is dark for the same reason.
///
/// The doors ride the comparison whole (`doors`), so `boss orient`
/// prints the door from the judged record without a second read.
pub(crate) fn compare_door(observation: &Json) -> Json {
    let observed_at = observation
        .get("observed_at")
        .and_then(Json::as_str)
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
    let doors: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let mut halves = 0usize;
    let mut door_dark: Vec<Json> = Vec::new();
    let mut door_dimming: Vec<Json> = Vec::new();
    // `<door>/<half>` for every half probed, open or dark.
    let mut halves_evaluated: Vec<Json> = Vec::new();

    for door in &doors {
        let id = door.get("id").and_then(Json::as_str).unwrap_or("");
        let band_s = door.get("band_s").and_then(Json::as_i64);
        for half in door
            .get("halves")
            .and_then(Json::as_array)
            .map(|a| a.iter())
            .into_iter()
            .flatten()
        {
            halves += 1;
            let name = half.get("half").and_then(Json::as_str).unwrap_or("");
            halves_evaluated.push(json!(format!("{id}/{name}")));
            if half.get("open").and_then(Json::as_bool) == Some(true) {
                continue;
            }
            let dark_since = half.get("dark_since").and_then(Json::as_str);
            let dark_for_s = match (observed_at, dark_since) {
                (Some(at), Some(since)) => chrono::DateTime::parse_from_rfc3339(since)
                    .ok()
                    .map(|since| (at - since).num_seconds()),
                _ => None,
            };
            let entry = json!({
                "id": format!("{id}/{name}"),
                "door": id,
                "half": name,
                "target": half.get("target"),
                "reason": half.get("reason"),
                "dark_since": dark_since,
                "dark_for_s": dark_for_s,
                "band_s": band_s,
            });
            match (dark_for_s, band_s) {
                (Some(dark), Some(band)) if dark < band => door_dimming.push(entry),
                _ => door_dark.push(entry),
            }
        }
    }

    json!({
        "counts": {
            "doors": doors.len(),
            "halves": halves,
            "dark": door_dark.len(),
            "dimming": door_dimming.len(),
        },
        "findings": {
            "door_dark": door_dark,
            "door_dimming": door_dimming,
        },
        EVALUATED: {
            "door_dark": halves_evaluated,
        },
        "doors": doors,
    })
}

/// The talos-nodefs record, pure (see [`NODEFS_SCOPE`]): how many nodes
/// the reading held, and each one the forge could not read with the
/// reason it gave. Informational only — the judgement is the
/// kubernetes-nodes comparison's.
pub(crate) fn compare_nodefs(observation: &Json) -> Json {
    let nodes: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let unread: Vec<Json> = nodes
        .iter()
        .filter(|n| n.get("disk_free_gb").and_then(Json::as_i64).is_none())
        .map(|n| {
            json!({
                "id": n.get("id"),
                "why": n.get("unread").cloned().unwrap_or_else(|| json!("no free figure")),
            })
        })
        .collect();
    json!({
        "counts": {
            "nodes": nodes.len(),
            "unread": unread.len(),
        },
        "findings": {
            "nodefs_unread": unread,
        },
    })
}

/// The forge's reading of every PersistentVolumeClaim in the instance
/// namespaces (`infra/estate/observe-volumes.sh`, backlog 21ee3b4e).
///
/// WHY IT EXISTS (incident d3c0a67c, 2026-10-01). The system of
/// record's Postgres volume, `boss/pgdata-postgres-0`, filled and every
/// write failed with No space left on device. Nothing observed it: the
/// estate's disk floor judged hosts and cluster nodes, and a Longhorn
/// volume is neither — it is a filesystem of its own, inside a pod,
/// which is the "third thing again" [`DISK_TIGHT_FLOOR_GB`]'s comment
/// warned about. A builder found it through a 500, and the remedy was an
/// admin patch by hand.
///
/// ONE SERIES FOR THE SCOPE, like the door's and the cluster's: one
/// observation carries every volume, so its comparisons carry no `host`
/// and the alarm it raises carries none (3908d555). Each volume's id is
/// `<namespace>/<claim>` — a claim name alone is not unique, every
/// instance has a `pgdata-postgres-0` — so the alarm key is
/// `disk_tight:boss/pgdata-postgres-0`.
pub(crate) const VOLUMES_SCOPE: &str = "instance-volumes";

/// The volume floor, as David set it for this packet: free below 20% of
/// the claim's capacity, or below 4 GiB. Its own pair and not the
/// machines' ([`disk_floor_gb`]): those are derived from what stops the
/// pipeline on a host — a 70 GB CI floor — and 16 GiB of headroom is
/// more than most claims hold at all.
const VOLUME_FLOOR_PCT: i64 = 20;
const VOLUME_FLOOR_BYTES: i64 = 4 << 30;

/// The effective floor of a volume of `capacity` bytes: free strictly
/// below it is `disk_tight`.
///
/// `max(20% of capacity, min(4 GiB, half the capacity))`. The cap on
/// the absolute clause is the one change to the rule as stated, and the
/// reason is the host floor's own (8e425862): a floor at or above a
/// volume's capacity is true on every reading, and a permanently-true
/// alarm is a check nobody reads. `boss/boss-auth` is a 1 GiB claim
/// (infra/cluster/manifests/boss.yaml), so "free below 4 GiB" alone
/// would file it from the first reading for ever. Half the capacity
/// rules only below 8 GiB; from 8 to 20 GiB the 4 GiB clause rules, and
/// above 20 GiB the percentage does — 6 GiB on the 30 GiB database
/// volume. The percentage is rounded up, as the host floor's is.
fn volume_floor_bytes(capacity: i64) -> i64 {
    let pct = (capacity.saturating_mul(VOLUME_FLOOR_PCT) + 99) / 100;
    pct.max(VOLUME_FLOOR_BYTES.min(capacity / 2))
}

/// Bytes as GiB to one decimal — the unit a claim is requested in, and
/// precise enough to read a 0.5 GiB floor on a 1 GiB claim.
fn gib(bytes: i64) -> f64 {
    (bytes as f64 / 1_073_741_824.0 * 10.0).round() / 10.0
}

/// The volume comparison, pure: each volume read is judged against
/// [`volume_floor_bytes`]; each one that could NOT be read is
/// `disk_unmeasured`, carrying the observer's reason verbatim as its
/// `state` — a failed read says unread, never fine — and is not listed
/// as evaluated, so its absence from `disk_tight` is no evidence of
/// room (c11bfb77). `estate.alarm` raises `disk_tight:<ns>/<claim>`
/// after [`super::estate_alarm::PERSIST_N`] readings in a row, and
/// `blind:disk_tight/<ns>/<claim>` for a volume unread as long.
///
/// The finding names the claim, its namespace, the Longhorn volume
/// behind it and the existing read-only plan followed by the approved
/// expansion. The alarm quotes the entry cut at 400 characters, so the
/// entry stays short enough to arrive whole.
///
/// The reading rides the comparison whole and judged (`volumes`, each
/// row with its `floor_bytes` and `tight`), so /it/estate draws the
/// verdict this function reached rather than a second copy of the floor.
pub(crate) fn compare_volumes(observation: &Json) -> Json {
    let observed: Vec<&Json> = observation
        .get("nodes")
        .and_then(Json::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    let mut disk_tight: Vec<Json> = Vec::new();
    let mut disk_unmeasured: Vec<Json> = Vec::new();
    let mut evaluated: Vec<Json> = Vec::new();
    let mut volumes: Vec<Json> = Vec::new();
    let mut scheduled_failed: Vec<Json> = Vec::new();
    let mut scheduled_evaluated: Vec<Json> = Vec::new();
    let mut scheduled_unmeasured: Vec<Json> = Vec::new();
    let mut declaration_drift: Vec<Json> = Vec::new();
    let mut declaration_evaluated: Vec<Json> = Vec::new();
    let mut declaration_unmeasured: Vec<Json> = Vec::new();

    for v in &observed {
        let Some(id) = v.get("id").and_then(Json::as_str) else {
            continue;
        };
        let figures = (
            v.get("capacity_bytes").and_then(Json::as_i64),
            v.get("free_bytes").and_then(Json::as_i64),
        );
        let mut row = (*v).clone();
        // PVC status is readable even when no pod mounts its filesystem.
        // Keep this declaration disagreement separate from disk health.
        if let Some(declared) = v.get("standalone_declaration")
            && let (Some(ns), Some(claim)) = (
                v.get("namespace").and_then(Json::as_str),
                v.get("claim").and_then(Json::as_str),
            )
            && !ns.is_empty()
            && !claim.is_empty()
            && id == format!("{ns}/{claim}")
            && declared.get("namespace") == v.get("namespace")
            && declared.get("claim") == v.get("claim")
            && let (Some(wanted), Some(live), Some(file), Some(line)) = (
                declared.get("bytes").and_then(Json::as_i64),
                v.get("pvc_capacity_bytes").and_then(Json::as_i64),
                declared.get("file").and_then(Json::as_str),
                declared.get("line").and_then(Json::as_u64),
            )
            && wanted > 0
            && live > 0
            && line > 0
            && file
                .strip_prefix("infra/cluster/manifests/")
                .is_some_and(|name| !name.contains('/') && name.ends_with(".yaml"))
        {
            declaration_evaluated.push(json!(id));
            let is_drift = live > wanted
                && declared.get("storage_policy").and_then(Json::as_str) != Some("floor");
            if let Some(object) = row.as_object_mut() {
                object.insert(
                    "standalone_declaration_comparison".into(),
                    json!({
                        "verdict":if is_drift {"drift"} else {"covered"},
                        "namespace":ns,"claim":claim,"file":file,"line":line,
                        "declared_bytes":wanted,"live_bytes":live,
                    }),
                );
            }
            if is_drift {
                declaration_drift.push(json!({
                    "id":id, "namespace":ns, "claim":claim,
                    "declared_bytes":wanted, "live_bytes":live, "file":file, "line":line,
                    "fields":{"storage_bytes":{"declared":wanted,"observed":live}},
                    "entry":format!("{ns}/{claim}: {file}:{line} declares {wanted} bytes; live PVC capacity is {live}; tree write-back owed"),
                    "remedy":"write the already-expanded capacity back to the standalone manifest; do not shrink the claim",
                }));
            }
        } else if v.get("standalone_declaration").is_some()
            || v.get("standalone_declaration_unread").is_some()
        {
            if let Some(object) = row.as_object_mut() {
                object.insert("standalone_declaration_comparison".into(), json!({
                    "verdict":"unknown", "reason":"standalone declaration/live capacity provenance could not be evaluated",
                }));
            }
            declaration_unmeasured.push(json!({
                "id":id, "state":v.get("standalone_declaration_unread").or(v.get("pvc_capacity_unread")),
                "reason":"standalone declaration/live capacity provenance could not be evaluated",
            }));
        }
        if let Some(attempt) = v.get("scheduled_job")
            && let Some(producer) = attempt
                .get("id")
                .and_then(Json::as_str)
                .filter(|id| !id.is_empty())
        {
            match attempt.get("state").and_then(Json::as_str) {
                Some("failed") => {
                    scheduled_failed.push(attempt.clone());
                    scheduled_evaluated.push(json!(producer));
                }
                Some("succeeded") => scheduled_evaluated.push(json!(producer)),
                Some("unread") => scheduled_unmeasured.push(attempt.clone()),
                // Pending and unread do not clear a prior failure.
                _ => {}
            }
        }
        match figures {
            (Some(capacity), Some(free)) if capacity > 0 && free >= 0 => {
                let floor = volume_floor_bytes(capacity);
                let tight = free < floor;
                evaluated.push(json!(id));
                if tight {
                    let claim = v.get("claim").and_then(Json::as_str).unwrap_or(id);
                    let ns = v.get("namespace").and_then(Json::as_str).unwrap_or("?");
                    disk_tight.push(json!({
                        "id": id,
                        "namespace": ns,
                        "claim": claim,
                        "volume": v.get("volume"),
                        "free_gib": gib(free),
                        "capacity_gib": gib(capacity),
                        "floor_gib": gib(floor),
                        "remedy": format!(
                            "plan-an-instance-volume-expansion {ns} {claim} <size>, \
                             then approve expand-instance-volume to grow the claim"
                        ),
                    }));
                }
                if let Some(o) = row.as_object_mut() {
                    o.insert("floor_bytes".into(), json!(floor));
                    o.insert("tight".into(), json!(tight));
                }
            }
            _ => {
                let state = v
                    .get("unread")
                    .and_then(Json::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        "the reading carries no capacity or free figure for this claim, \
                         and no reason"
                            .to_string()
                    });
                disk_unmeasured.push(json!({ "id": id, "state": state }));
                if let Some(o) = row.as_object_mut() {
                    o.insert("tight".into(), Json::Null);
                    o.insert("unread".into(), json!(state));
                }
            }
        }
        volumes.push(row);
    }

    super::volume_intent::enrich(
        json!({
            "counts": {
                "volumes": observed.len(),
                "disk_tight": disk_tight.len(),
                "disk_unmeasured": disk_unmeasured.len(),
                "scheduled_job_failed": scheduled_failed.len(),
                "scheduled_job_unmeasured": scheduled_unmeasured.len(),
                "drift": declaration_drift.len(),
                "pvc_declaration_unmeasured": declaration_unmeasured.len(),
            },
            "findings": {
                "disk_tight": disk_tight,
                "disk_unmeasured": disk_unmeasured,
                "scheduled_job_failed": scheduled_failed,
                "scheduled_job_unmeasured": scheduled_unmeasured,
                "drift": declaration_drift,
                "pvc_declaration_unmeasured": declaration_unmeasured,
            },
            EVALUATED: {
                "disk_tight": evaluated,
                "scheduled_job_failed": scheduled_evaluated,
                "drift": declaration_evaluated,
            },
            "volumes": volumes,
        }),
        observation,
        ESTATE_TOML,
    )
}

/// The forge's reading of every cluster node's memory errors over the
/// last hour (`infra/estate/observe-memory.sh`, backlog a954fcb4).
///
/// ONE SERIES FOR THE SCOPE, like the volumes': one pass reads every
/// node, so its comparisons carry no `host`, and a finding is keyed by
/// the node's id.
pub(crate) const MEMORY_SCOPE: &str = "node-memory";

/// How many modules a finding names, and how much of each name: the
/// alarm quotes the entry cut at 400 characters, and it must arrive whole.
const MEMORY_MODULES_NAMED: usize = 3;
const MEMORY_MODULE_CHARS: usize = 60;

/// The memory comparison, pure. Any uncorrected error in the window is
/// `memory_uncorrected`; any corrected one is `memory_corrected`, because
/// the window moves, so a count above zero in it is a count still rising.
/// Each kind is judged by its own count (review aacabf22 F2): a log that
/// holds a corrected error and reaches back too short a time shows that
/// error, and shows nothing of uncorrected ones. So a kind with no count
/// is not listed as evaluated, and the node is `memory_unmeasured`, or
/// `memory_uncorrected_unmeasured` where only that kind is missing,
/// carrying the observer's reason as its `state`. A node read for neither
/// is in the first alone, so it is one alarm.
pub(crate) fn compare_memory(observation: &Json) -> Json {
    let nodes = observation.get("nodes").and_then(Json::as_array);
    let window = observation.get("window_minutes").and_then(Json::as_i64);
    let mut corrected: Vec<Json> = Vec::new();
    let mut uncorrected: Vec<Json> = Vec::new();
    let mut unmeasured: Vec<Json> = Vec::new();
    let mut uncorrected_unmeasured: Vec<Json> = Vec::new();
    let mut evaluated_corrected: Vec<Json> = Vec::new();
    let mut evaluated_uncorrected: Vec<Json> = Vec::new();
    let mut listed = 0;

    for node in nodes.into_iter().flatten() {
        let Some(id) = node.get("id").and_then(Json::as_str) else {
            continue;
        };
        listed += 1;
        let count = |kind: &str| node.get(kind).and_then(Json::as_u64);
        let (ce, ue) = (count("corrected"), count("uncorrected"));
        let blind = || {
            let state = node
                .get("unread")
                .and_then(Json::as_str)
                .unwrap_or("the reading carries no counts for this node, and no reason");
            json!({ "id": id, "state": state })
        };
        if ce.is_none() {
            unmeasured.push(blind());
        } else if ue.is_none() {
            uncorrected_unmeasured.push(blind());
        }
        let finding = |kind: &str, total: u64| {
            json!({
                "id": id,
                "count": total,
                "window_minutes": window,
                "modules": worst_modules(node, kind),
            })
        };
        if let Some(ce) = ce {
            evaluated_corrected.push(json!(id));
            if ce > 0 {
                corrected.push(finding("corrected", ce));
            }
        }
        if let Some(ue) = ue {
            evaluated_uncorrected.push(json!(id));
            if ue > 0 {
                uncorrected.push(finding("uncorrected", ue));
            }
        }
    }

    json!({
        "counts": {
            "nodes": listed,
            "memory_corrected": corrected.len(),
            "memory_uncorrected": uncorrected.len(),
            "memory_unmeasured": unmeasured.len(),
            "memory_uncorrected_unmeasured": uncorrected_unmeasured.len(),
        },
        "findings": {
            "memory_corrected": corrected,
            "memory_uncorrected": uncorrected,
            "memory_unmeasured": unmeasured,
            "memory_uncorrected_unmeasured": uncorrected_unmeasured,
        },
        EVALUATED: {
            "memory_corrected": evaluated_corrected,
            "memory_uncorrected": evaluated_uncorrected,
        },
    })
}

/// The modules with the most errors of `kind`, worst first, each as
/// `<module>: <count>`.
fn worst_modules(node: &Json, kind: &str) -> Vec<String> {
    let mut modules: Vec<(u64, &str)> = node
        .get("modules")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m.get(kind)?.as_u64()?, m.get("module")?.as_str()?)))
        .filter(|&(n, _)| n > 0)
        .collect();
    modules.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    modules
        .into_iter()
        .take(MEMORY_MODULES_NAMED)
        .map(|(n, name)| {
            let name: String = name.chars().take(MEMORY_MODULE_CHARS).collect();
            format!("{name}: {n}")
        })
        .collect()
}

/// The stage name, and therefore the subdirectory the retained
/// observations wait in under the one estate spool.
const STAGE: &str = "estate.compare";

/// Compare one observation and record the result — the whole of this
/// handler's work, as a free function so a REPLAYED observation goes
/// through exactly the same path a fresh one does. There is no
/// second, replay-shaped code path to drift from this one.
///
/// Both reads and the write go to the system of record, so any of them
/// failing is the same condition: the record cannot take this
/// observation right now.
async fn compare_and_record(
    client: &boss_core::machine_token::Client,
    base: &str,
    rule: &str,
    observation: &Json,
) -> Result<(), HandlerError> {
    let observation_id = observation
        .get("_observation_id")
        .and_then(Json::as_str)
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            HandlerError::Permanent(
                "retained observation identity is missing or unreadable; refusing to invent one"
                    .into(),
            )
        })?;
    let scope = observation
        .get("scope")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    let envelope = |body: Json| {
        let mut obj = body;
        if let Some(o) = obj.as_object_mut() {
            o.insert("scope".into(), json!(scope));
            o.insert("observation_id".into(), json!(observation_id));
            // The observation's OWN stamp, never the clock: a
            // comparison replayed after an outage must say when the
            // reading was taken, so the series shows a gap that filled
            // in late rather than one that never happened.
            o.insert(
                "observed_at".into(),
                observation
                    .get("observed_at")
                    .cloned()
                    .unwrap_or(Json::Null),
            );
            o.insert(
                "observer".into(),
                observation.get("observer").cloned().unwrap_or(Json::Null),
            );
        }
        obj
    };

    let declared = async {
        let nodes = get_json(client, &format!("{base}/api/estate/nodes"), rule).await?;
        rows_or_refuse::<Json>(&nodes, "GET /api/estate/nodes").map_err(HandlerError::Downstream)
    };

    let body = if scope == KNOWN_SCOPE {
        envelope(compare(&declared.await?, observation))
    } else if scope == HOST_SCOPE {
        // Self-scoped: one host posting its own /proc (49a8d842 —
        // until this branch, every host observation dead-ended as
        // unknown_scope and boss-gcp's 48G disk could fill with the
        // comparison still answering shrug).
        envelope(compare_host(&declared.await?, observation))
    } else if scope == UNITS_SCOPE {
        // Self-scoped like HOST_SCOPE, and simpler: no registry
        // read — the observation itself carries both what was
        // watched and what the observer concluded about it.
        envelope(compare_units(observation))
    } else if scope == DOOR_SCOPE {
        // Self-judged like UNITS_SCOPE: the observation carries what
        // was probed, when each half went dark, and the band it is
        // judged against (backlog e6406701).
        envelope(compare_door(observation))
    } else if scope == NODEFS_SCOPE {
        // An input to the kubernetes-nodes observation, recorded and
        // never judged here (backlog eeac3d56).
        envelope(compare_nodefs(observation))
    } else if scope == VOLUMES_SCOPE {
        // Filesystem floors and explicit requested-capacity intent are
        // judged independently, from this observation and the estate
        // declaration. No storage mutation follows either verdict.
        envelope(compare_volumes(observation))
    } else if scope == MEMORY_SCOPE {
        // Judged from the observation alone: the window is the
        // observer's, and any error inside it is a finding.
        envelope(compare_memory(observation))
    } else {
        // An observation from an instrument this comparator does
        // not understand. Guessing which declared rows it should
        // have seen would manufacture findings; saying so is the
        // honest record.
        envelope(json!({
            "counts": {},
            "findings": { "unknown_scope": scope },
        }))
    };

    post_json(
        client,
        &format!("{base}/api/estate/comparison"),
        &body,
        rule,
    )
    .await
}

pub struct EstateCompare {
    client: boss_core::machine_token::Client,
    jobs_base: String,
    spool: Spool,
}

impl EstateCompare {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Self::with_spool(jobs_base, Spool::for_stage(STAGE))
    }

    /// The same handler with an explicit spool — the seam a test binds
    /// so its retained observations go somewhere it owns instead of the
    /// host's one estate spool.
    pub(crate) fn with_spool(jobs_base: impl Into<String>, spool: Spool) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into(),
            spool,
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    /// A post function bound to this handler's client and record, for
    /// [`Spool::replay`] to drive over the retained observations.
    fn replayer(&self, rule: &str) -> impl FnMut(Json) -> PostFuture + use<> {
        let client = self.client.clone();
        let base = self.base().to_string();
        let rule = rule.to_string();
        move |observation: Json| {
            let (client, base, rule) = (client.clone(), base.clone(), rule.clone());
            Box::pin(async move {
                compare_and_record(&client, &base, &rule, &observation)
                    .await
                    .map_err(|e| e.to_string())
            })
        }
    }
}

#[async_trait]
impl Handler for EstateCompare {
    fn name(&self) -> &'static str {
        "estate.compare"
    }

    async fn invoke(
        &self,
        _args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = &ctx.rule_name;
        // Keep the source event identity in the retained input as well, so
        // spool replay and JetStream redelivery name the same observation.
        let mut input = ctx.event_payload.clone();
        if let Some(object) = input.as_object_mut() {
            let id = uuid::Uuid::parse_str(&ctx.triggering_event_id).map_err(|_| {
                HandlerError::Permanent("estate observation event id is not a UUID".into())
            })?;
            object.insert("_observation_id".into(), json!(id));
        }
        let observation = &input;

        // The record could not take this observation. RETAIN it, so
        // the outage shows up afterwards as a comparison that arrived
        // late instead of one that never existed at all — the file is
        // named by the observation's own time and immutable event ID,
        // so distinct facts at one instant remain distinct and a NAK'd
        // redelivery of the same observation lands on itself rather
        // than piling up. Returning the error keeps the redelivery
        // budget as the fast path; the spool is what is left when that
        // budget runs out (~98s) and the outage does not.
        if let Err(e) = compare_and_record(&self.client, self.base(), rule, observation).await {
            let observed_at = observation
                .get("observed_at")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let retained_key = format!("{observed_at}-{}", ctx.triggering_event_id);
            match self.spool.put(&retained_key, observation) {
                Ok(()) => tracing::warn!(
                    spool = %self.spool.dir().display(),
                    waiting = self.spool.waiting(),
                    observed_at,
                    error = %e,
                    "estate.compare: the system of record could not take this observation — retained for replay"
                ),
                // A spool that cannot write is the pre-fix behaviour,
                // not a new failure: say so and let the error stand.
                Err(io) => tracing::error!(
                    spool = %self.spool.dir().display(),
                    error = %io,
                    "estate.compare: could not retain the observation — this reading is lost"
                ),
            }
            return Err(e);
        }

        // The record answered, so anything retained during an outage
        // can go in now — oldest first, stopping at the first refusal
        // with the rest kept.
        let replayed = self.spool.replay(self.replayer(rule)).await;
        if let Some(stopped) = replayed.stopped {
            return Err(HandlerError::Downstream(format!(
                "estate.compare: this observation was recorded, but the replay of {} retained one(s) \
                 stopped after {} with {} still waiting in {}: {stopped}",
                replayed.posted + replayed.waiting,
                replayed.posted,
                replayed.waiting,
                self.spool.dir().display(),
            )));
        }
        if replayed.posted > 0 {
            tracing::info!(
                replayed = replayed.posted,
                "estate.compare: replayed retained observations — the gap in the series is filled, stamped when the readings were taken"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared_fixture() -> Vec<Json> {
        vec![
            json!({"id":"cp-1","role":"talos-control-plane","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"disk_gb":200,"retired":false}),
            json!({"id":"w-2","role":"talos-worker","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"disk_gb":110,"retired":false}),
            json!({"id":"boss-gcp","role":"conductor","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(40).to_string(),"disk_gb":48,"retired":false}),
            json!({"id":"forge","role":"forge","cpu":16,"memory_gb":30,"address":boss_testing::test_values::test_net_1(15).to_string(),"disk_gb":437,"retired":false}),
        ]
    }

    fn observed(nodes: Json) -> Json {
        json!({"observed_at":"2026-08-30T10:20:00Z","observer":"boss-estate-observe","scope":"kubernetes-nodes","nodes":nodes})
    }

    #[test]
    fn synthetic_declared_nodes_use_reserved_fixture_addresses() {
        for row in declared_fixture() {
            let address: std::net::Ipv4Addr = row["address"].as_str().unwrap().parse().unwrap();
            assert_eq!(&address.octets()[..3], &[192, 0, 2], "{row}");
        }
        assert_eq!(
            compare(
                &declared_fixture(),
                &observed(json!([
                    {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                    {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":true},
                ]))
            )["counts"]["drift"],
            0
        );
    }

    #[test]
    fn out_of_scope_rows_are_never_missing() {
        // The cry-wolf trap: boss-gcp and the forge are declared but
        // can never appear in a kubernetes-nodes observation.
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["declared_not_observed"], 0);
        assert_eq!(out["counts"]["observed_not_declared"], 0);
        assert_eq!(out["counts"]["drift"], 0);
        assert_eq!(out["counts"]["participating_declared"], 2);
    }

    #[test]
    fn an_undeclared_machine_is_the_finding() {
        // The w-1 class: in the cluster, in no registry.
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":true},
                {"id":"w-1","cpu":32,"memory_gb":63,"address":boss_testing::test_values::test_net_1(14).to_string(),"purpose":"build","ready":true},
            ])),
        );
        assert_eq!(out["counts"]["observed_not_declared"], 1);
        assert_eq!(out["findings"]["observed_not_declared"][0]["id"], "w-1");
    }

    #[test]
    fn a_declared_cluster_node_that_vanished_is_missing() {
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["declared_not_observed"], 1);
        assert_eq!(out["findings"]["declared_not_observed"][0]["id"], "w-2");
    }

    #[test]
    fn a_retired_row_does_not_participate() {
        let mut declared = declared_fixture();
        declared.push(json!({"id":"w-9","role":"talos-worker","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(99).to_string(),"retired":true}));
        let out = compare(
            &declared,
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["declared_not_observed"], 0);
    }

    #[test]
    fn equal_rounded_gib_is_not_drift_and_one_off_is() {
        // Both sides state GiB rounded to nearest by the one rule;
        // equal values must not drift, a 1-GiB difference must.
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":16,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["drift"], 1);
        assert_eq!(out["findings"]["drift"][0]["id"], "w-2");
        assert_eq!(
            out["findings"]["drift"][0]["fields"]["memory_gb"]["declared"],
            15
        );
    }

    #[test]
    fn disk_difference_is_informational_not_drift() {
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"disk_gb":199,"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"disk_gb":110,"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["drift"], 0);
        assert_eq!(out["findings"]["disk_informational"][0]["id"], "cp-1");
    }

    #[test]
    fn a_not_ready_node_is_present_not_missing() {
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
                {"id":"w-2","cpu":4,"memory_gb":15,"address":boss_testing::test_values::test_net_1(16).to_string(),"ready":false},
            ])),
        );
        assert_eq!(out["counts"]["declared_not_observed"], 0);
        assert_eq!(out["findings"]["not_ready"][0], "w-2");
        // Counted, not only listed (ea5e0e8b): /it/estate's verdict reads
        // counts, so a finding with no count rendered a sick node as
        // "5 observed, 5 declared — no drift" (the 2026-09-11 cp-2 + w-1
        // class).
        assert_eq!(out["counts"]["not_ready"], 1, "{out}");
    }

    #[test]
    fn a_not_ready_host_is_counted_on_the_host_scope_too() {
        // The same count on the self-scoped comparison (ea5e0e8b): the
        // host lines of /it/estate read the same verdict.
        let mut obs = host_obs("forge", 95, 228);
        obs["nodes"][0]["ready"] = json!(false);
        let body = compare_host(&[json!({"id": "forge", "role": "forge"})], &obs);
        assert_eq!(body["findings"]["not_ready"][0], "forge", "{body}");
        assert_eq!(body["counts"]["not_ready"], 1, "{body}");
        let well = compare_host(&[], &host_obs("forge", 95, 228));
        assert_eq!(well["counts"]["not_ready"], 0, "{well}");
    }

    #[test]
    fn nothing_declared_means_everything_observed_is_undeclared() {
        let declared = vec![json!({"id":"boss-gcp","role":"conductor","retired":false})];
        let out = compare(
            &declared,
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
            ])),
        );
        assert_eq!(out["counts"]["participating_declared"], 0);
        assert_eq!(out["counts"]["observed_not_declared"], 1);
    }

    // ----- the cluster scope's disk floor (a520737f) -----

    fn cluster_obs(id: &str, total: i64, free: Option<i64>) -> Json {
        let mut node = json!({
            "id": id, "cpu": 32, "memory_gb": 125, "address": boss_testing::test_values::test_net_1(21).to_string(),
            "disk_gb": total, "ready": true });
        if let Some(free) = free {
            node["disk_free_gb"] = json!(free);
        }
        observed(json!([node]))
    }

    #[test]
    fn a_cluster_node_below_the_floor_is_disk_tight() {
        // w-1 is THE BUILD NODE: every gate's warm target lives on its
        // nodefs and every gate Job prefers it by affinity. Measured
        // 2026-09-10 the kubernetes-nodes observation carried
        // `disk_gb: 929` and NO free figure, so `disk_tight` could never
        // fire for it — the build node could fill and nothing would say
        // so (a520737f).
        let declared = vec![
            json!({"id":"w-1","role":"talos-worker","cpu":32,"memory_gb":125,
            "address":boss_testing::test_values::test_net_1(21).to_string(),"disk_gb":929,"retired":false}),
        ];
        // 390 GiB free of 929 is 42% — the reading on the day the gap
        // was found, and correctly not tight.
        let fine = compare(&declared, &cluster_obs("w-1", 929, Some(390)));
        assert_eq!(fine["counts"]["disk_tight"], 0);
        // 150 of 929 is 16%: above the 16 GiB floor, under 35%, and
        // under the headroom ceiling — so a packet lands while the gate
        // can still run. This case USED to be 300 of 929, which read
        // tight on the percentage alone; 300 GB is more than four times
        // the highest floor the pipeline enforces, and saying so every
        // fifteen minutes is what kept alarm 290a5269 open forever
        // (8e425862, and the table in
        // `the_percentage_is_capped_by_the_headroom_ceiling`).
        let tight = compare(&declared, &cluster_obs("w-1", 929, Some(150)));
        assert_eq!(tight["counts"]["disk_tight"], 1);
        assert_eq!(tight["findings"]["disk_tight"][0]["id"], "w-1");
        assert_eq!(tight["findings"]["disk_tight"][0]["free_gb"], 150);
        assert_eq!(tight["findings"]["disk_tight"][0]["disk_gb"], 929);
    }

    #[test]
    fn the_percentage_is_capped_by_the_headroom_ceiling() {
        // THE TABLE, with the measured numbers (8e425862). A percentage
        // with no cap at the LARGE end made w-1 — the 929 GB build node
        // — `disk_tight` at 305 GB free: more than four times the
        // highest absolute floor anything in this pipeline enforces. The
        // raiser dedups per host + condition, so that packet stays open
        // forever and teaches the operator to discount `disk_tight`
        // everywhere, including on the forge where the number is real.
        // Both surfaces, because the floor is ONE definition (§9a).
        let dec = vec![json!({"id":"h","role":"talos-worker","retired":false})];
        let dec_host = vec![json!({"id":"h","role":"forge"})];
        for (free, total, want, why) in [
            // w-1 as the packet measured it, 2026-09-11 01:30Z.
            (305, 929, 0, "w-1, 305 of 929 = 32.8%"),
            // w-1 re-read live the same night: still under 35%, still
            // holding twice what the sweep keeps on the CI host.
            (275, 929, 0, "w-1, 275 of 929 = 29.6%"),
            // The forge, the host the 8 → 35 raise was FOR: clean on the
            // percentage alone at both readings, so the cap is not what
            // is keeping it clean.
            (101, 227, 0, "forge, 101 of 227 = 44%"),
            (92, 227, 0, "forge, 92 of 227 = 40.5%"),
            // A 228 GB host genuinely filling — below the ceiling, so
            // the percentage still rules and the raise still works.
            (60, 228, 1, "a filling 228 GB host, 60 of 228 = 26%"),
            // A 48 GB bastion: tight under either rule (its floor is 17,
            // the 16 GiB minimum rules only at 45 GB and below — see
            // `a_disk_finding_names_the_floor_it_crossed`). Unchanged by
            // the cap.
            (10, 48, 1, "a 48 GB bastion at 10 of 48"),
            // AT the ceiling is CLEAN, one GB under it is tight: every
            // comparison in this file is strict `<`, so "exactly at the
            // floor" is never a finding — the same reading as exactly 16
            // GiB free and exactly 35% free, both of which are clean.
            // On a 700 GB disk, where the ceiling still rules on both
            // scopes: on a cluster node of 727 GB and more the Longhorn
            // clause rules instead (67e98635,
            // `a_longhorn_disk_near_its_scheduling_floor_is_disk_tight`).
            (
                DISK_TIGHT_HEADROOM_CEILING_GB,
                700,
                0,
                "exactly at the ceiling",
            ),
            (
                DISK_TIGHT_HEADROOM_CEILING_GB - 1,
                700,
                1,
                "one GB under the ceiling",
            ),
        ] {
            assert_eq!(
                compare(&dec, &cluster_obs("h", total, Some(free)))["counts"]["disk_tight"],
                want,
                "cluster scope: {why}"
            );
            assert_eq!(
                compare_host(&dec_host, &host_obs("h", free, total))["counts"]["disk_tight"],
                want,
                "host scope: {why}"
            );
        }
    }

    #[test]
    fn a_disk_finding_names_the_floor_it_crossed() {
        // e4ec8150: alarm e1fea3b2 carried `free_gb: 192, disk_gb: 929`
        // for w-1 and nothing else, so a reader asking "tight against
        // WHAT?" had to re-derive `max(16, min(35% of 929, 200))` from
        // this file's constants. The comparison held the floor when it
        // decided and dropped it before storing — the reduce-before-
        // storing class. The finding now carries the number it crossed,
        // the way `disk-report.sh` already prints `free=… floor=…`.
        let dec = vec![json!({"id":"h","role":"talos-worker","retired":false})];
        let dec_host = vec![json!({"id":"h","role":"forge"})];
        for (free, total, floor, why) in [
            // The headroom ceiling rules — on 700 GB, because on w-1's 929
            // (the e1fea3b2 reading, 192 free) a cluster node's floor is
            // now the Longhorn clause's (67e98635), tested below.
            (
                192,
                700,
                DISK_TIGHT_HEADROOM_CEILING_GB,
                "a 700 GB disk, ceiling rules",
            ),
            // 35% of 228 is 79.8 GB; free is whole GB, so `free < 79.8`
            // is `free < 80` and the floor is stated as 80 — the same
            // figure the forge's disk report prints for this host.
            (60, 228, 80, "a 228 GB host, percentage rules"),
            // The absolute minimum rules only at 45 GB and below: 35% of
            // 48 is 16.8, so a 48 GB disk's floor is 17 — measured by
            // this test's first run, which is why the case is 40 GB.
            (10, 48, 17, "a 48 GB disk, percentage rules by one GB"),
            (10, 40, DISK_TIGHT_FLOOR_GB, "a 40 GB disk, minimum rules"),
        ] {
            let cluster = compare(&dec, &cluster_obs("h", total, Some(free)));
            let host = compare_host(&dec_host, &host_obs("h", free, total));
            for (scope, cmp) in [("cluster", &cluster), ("host", &host)] {
                let finding = &cmp["findings"]["disk_tight"][0];
                assert_eq!(finding["free_gb"], free, "{scope} scope: {why}");
                assert_eq!(finding["floor_gb"], floor, "{scope} scope: {why}");
            }
        }
    }

    #[test]
    fn a_longhorn_disk_near_its_scheduling_floor_is_disk_tight() {
        // backlog 67e98635, the 14:56Z census of 2026-10-19 (ops-request
        // c4331d4a, node-disk-usage w-1): nodefs 928.9 GiB, 231.2
        // available — and Longhorn's default disk is /var/lib/longhorn on
        // that same filesystem (its `available` read 231.2 too). Longhorn
        // places no replica on a disk under 25% available, 232.2 GiB here,
        // so every new worker volume provisioned and never attached. The
        // floor above (max 16, min(35%, 200)) said 200 and stayed clean.
        let declared = vec![json!({"id":"w-1","role":"talos-worker","retired":false})];
        let census = compare(&declared, &cluster_obs("w-1", 929, Some(231)));
        assert_eq!(census["counts"]["disk_tight"], 1, "{census}");
        let finding = &census["findings"]["disk_tight"][0];
        assert_eq!(finding["id"], "w-1");
        assert_eq!(finding["free_gb"], 231);
        // Named: the floor it crossed is Longhorn's plus 10%, and the
        // finding carries Longhorn's own floor beside it.
        assert_eq!(
            finding["longhorn_floor_gb"], 233,
            "ceil(25% of 929): {finding}"
        );
        assert_eq!(
            finding["floor_gb"], 256,
            "ceil(110% of 25% of 929): {finding}"
        );
        // Strict `<` at the margin, as every floor in this file.
        for (free, want) in [(256, 0), (255, 1), (390, 0)] {
            let out = compare(&declared, &cluster_obs("w-1", 929, Some(free)));
            assert_eq!(
                out["counts"]["disk_tight"], want,
                "w-1 at {free} free: {out}"
            );
        }
        // A host has no Longhorn disk: the forge's floor is unchanged.
        let dec_host = vec![json!({"id":"h","role":"forge"})];
        let host = compare_host(&dec_host, &host_obs("h", 231, 929));
        assert_eq!(host["counts"]["disk_tight"], 0, "{host}");
        // A small cluster disk: 35% already sits above Longhorn's margin,
        // and still rules (w-2, 110 GB: 39 against 31).
        let small = compare(&declared, &cluster_obs("w-1", 110, Some(35)));
        assert_eq!(
            small["findings"]["disk_tight"][0]["floor_gb"], 39,
            "{small}"
        );
        assert_eq!(
            small["findings"]["disk_tight"][0]["longhorn_floor_gb"], 28,
            "{small}"
        );
    }

    #[test]
    fn the_headroom_ceiling_is_pinned_to_the_floors_it_was_derived_from() {
        // §9a, the pin half: the ceiling is DERIVED from three absolute
        // floors that live in three other files, and two of them are
        // shell/systemd text no Rust constant can read. So this test is
        // what stands in for collapsing them — if any floor moves, it
        // names the file and says re-derive, instead of leaving a comment
        // asking the next person to keep four numbers in sync.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let int_after = |rel: &str, needle: &str| -> i64 {
            let text = std::fs::read_to_string(root.join(rel))
                .unwrap_or_else(|e| panic!("{rel} must be readable to pin the ceiling: {e}"));
            let at = text
                .find(needle)
                .unwrap_or_else(|| panic!("{rel} no longer contains `{needle}` — re-derive"));
            let digits: String = text[at + needle.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits
                .parse()
                .unwrap_or_else(|e| panic!("{rel}: `{needle}` is not followed by a number: {e}"))
        };
        let floors = [
            (
                "the locomotive's run-START refusal",
                40,
                int_after("infra/forge/locomotive.sh", "BOSS_CI_MIN_FREE_GB:-"),
            ),
            (
                "the disk sweep's floor",
                100,
                int_after(
                    "infra/forge/disk-floor-sweep.service",
                    "Environment=BOSS_DISK_FLOOR_GB=",
                ),
            ),
            (
                "the conductor's boarding refusal",
                40,
                int_after(
                    "crates/orchestrators/boss-cli/src/delivery_policy.rs",
                    "COMPILED_CI_HOST_FLOOR_GB: i64 = ",
                ),
            ),
        ];
        for (what, documented, found) in floors {
            assert_eq!(
                found, documented,
                "{what} moved to {found} GB — DISK_TIGHT_HEADROOM_CEILING_GB's doc comment \
                 still says {documented}, so re-derive the ceiling and update both"
            );
        }
        let highest = floors.iter().map(|f| f.2).max().expect("three floors");
        assert_eq!(
            DISK_TIGHT_HEADROOM_CEILING_GB,
            2 * highest,
            "the ceiling is twice the highest enforced floor ({highest} GB) — re-derive it"
        );
    }

    /// §9a, the pin half, for the THIRD reader of this floor: the
    /// `disk-report` ops verb (`infra/forge/disk-report.sh`) ends its
    /// output with a verdict judged by the same rule this comparator
    /// applies (backlog 970c0c94), so the disk-headroom sweep's Inspect
    /// step can be completed by rule when the reading is clean. A shell
    /// script cannot read a Rust `const`, so the three numbers live
    /// twice and this test names whichever moved. If the floor ever
    /// lands in one registry, both should read it and this pin should
    /// go.
    #[test]
    fn the_disk_report_judges_by_the_comparators_floor() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let rel = "infra/forge/disk-report.sh";
        let text = std::fs::read_to_string(root.join(rel))
            .unwrap_or_else(|e| panic!("{rel} must be readable to pin the floor: {e}"));
        let int_after = |needle: &str| -> i64 {
            let at = text.find(needle).unwrap_or_else(|| {
                panic!("{rel} no longer sets `{needle}` — the verdict lost its floor")
            });
            let digits: String = text[at + needle.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits
                .parse()
                .unwrap_or_else(|e| panic!("{rel}: `{needle}` is not followed by a number: {e}"))
        };
        for (name, here, there) in [
            (
                "DISK_TIGHT_FLOOR_GB",
                DISK_TIGHT_FLOOR_GB,
                int_after("\nDISK_TIGHT_FLOOR_GB="),
            ),
            (
                "DISK_TIGHT_FLOOR_PCT",
                DISK_TIGHT_FLOOR_PCT,
                int_after("\nDISK_TIGHT_FLOOR_PCT="),
            ),
            (
                "DISK_TIGHT_HEADROOM_CEILING_GB",
                DISK_TIGHT_HEADROOM_CEILING_GB,
                int_after("\nDISK_TIGHT_HEADROOM_CEILING_GB="),
            ),
        ] {
            assert_eq!(
                here, there,
                "{name} is {here} here and {there} in {rel} — the disk-report verdict and \
                 the estate comparator judge by one floor; move both"
            );
        }
    }

    #[test]
    fn the_floor_reads_the_same_on_both_surfaces() {
        // ONE definition of the floor, not two (CLAUDE.md §9a). The host
        // scope's 71-of-228 reading (the forge mid-build on 2026-09-05)
        // and the same ratio on a cluster node must both be tight, and
        // the same pair the other side of 35% must both be clean.
        let dec_host = vec![json!({"id":"h","role":"forge"})];
        let dec_node = vec![json!({"id":"h","role":"talos-worker"})];
        for (free, want) in [(71, 1), (80, 0)] {
            assert_eq!(
                compare_host(&dec_host, &host_obs("h", free, 228))["counts"]["disk_tight"],
                want,
                "host scope, {free} of 228"
            );
            assert_eq!(
                compare(&dec_node, &cluster_obs("h", 228, Some(free)))["counts"]["disk_tight"],
                want,
                "cluster scope, {free} of 228"
            );
        }
    }

    #[test]
    fn a_node_with_no_free_reading_is_unmeasured_not_clean() {
        // The kubelet stats read is best-effort BY DESIGN: losing it must
        // not cost the whole observation, because declared_not_observed,
        // not_ready and the alarm's silence sweep all ride the same POST.
        // So the blindness has to show somewhere, or the instrument can
        // go dark and read exactly like a healthy estate — which IS the
        // class this packet reports. Informational, not hard:
        // `estate.alarm` raises on `disk_tight`, `not_ready`,
        // `declared_not_observed` and `units_unhealthy`, so nothing new
        // wakes anyone.
        let declared = vec![json!({"id":"w-1","role":"talos-worker","retired":false})];
        let blind = compare(&declared, &cluster_obs("w-1", 929, None));
        assert_eq!(blind["counts"]["disk_tight"], 0);
        assert_eq!(blind["counts"]["disk_unmeasured"], 1);
        assert_eq!(blind["findings"]["disk_unmeasured"][0], "w-1");
        let seeing = compare(&declared, &cluster_obs("w-1", 929, Some(390)));
        assert_eq!(seeing["counts"]["disk_unmeasured"], 0);
        // And the blind node was not JUDGED, so its silence cannot close
        // a disk_tight alarm (c11bfb77); the seeing one was.
        assert_eq!(blind[EVALUATED]["disk_tight"], json!([]), "{blind}");
        assert_eq!(seeing[EVALUATED]["disk_tight"], json!(["w-1"]), "{seeing}");
        assert_eq!(blind[EVALUATED]["not_ready"], json!(["w-1"]), "{blind}");
    }

    #[test]
    fn a_vanished_node_is_judged_gone_and_nothing_else() {
        // w-2 is declared and not observed: the comparison judged its
        // absence, and could not have judged its disk or readiness — so
        // a disk_tight:w-2 alarm is not closed by the node disappearing.
        let out = compare(
            &declared_fixture(),
            &observed(json!([
                {"id":"cp-1","cpu":8,"memory_gb":15,"address":boss_testing::test_values::test_net_1(11).to_string(),"ready":true},
            ])),
        );
        assert_eq!(
            out[EVALUATED]["declared_not_observed"],
            json!(["cp-1", "w-2"])
        );
        assert_eq!(out[EVALUATED]["not_ready"], json!(["cp-1"]));
        assert_eq!(out[EVALUATED]["disk_tight"], json!([]), "no disk readings");
    }

    #[test]
    fn an_undeclared_node_that_is_tight_still_surfaces() {
        // w-1 was undeclared for five days. A machine nobody declared is
        // still a machine that can fill, so the floor is tested before
        // the declared lookup, exactly as the host scope tests it.
        let out = compare(&[], &cluster_obs("w-9", 929, Some(10)));
        assert_eq!(out["counts"]["observed_not_declared"], 1);
        assert_eq!(out["findings"]["disk_tight"][0]["id"], "w-9");
    }

    // ----- the dispatcher's dead-letter counters (8834804a) -----

    /// `observed_at` of every `observed(..)` fixture, as unix seconds.
    const OBSERVED_AT_UNIX: i64 = 1_788_085_200; // 2026-08-30T10:20:00Z

    fn with_dispatcher(dispatcher: Json) -> Json {
        let mut obs = cluster_obs("w-1", 929, Some(390));
        obs["dispatcher"] = dispatcher;
        obs
    }

    fn dispatcher(unrecorded: u64, unrecorded_age_s: i64) -> Json {
        json!({
            "ready": true,
            "dead_letters": unrecorded + 3,
            "dead_letters_unrecorded": unrecorded,
            "last_dead_letter_unix": OBSERVED_AT_UNIX - 60,
            "last_unrecorded_dead_letter_unix":
                if unrecorded == 0 { 0 } else { OBSERVED_AT_UNIX - unrecorded_age_s },
        })
    }

    #[test]
    fn a_recent_unrecorded_dead_letter_is_a_hard_finding() {
        // The packet's case: a handler failed past its budget and the
        // only record was a log line with a pod's lifetime — no packet
        // to annotate, or the annotation write itself failed. The
        // counter lives on the dispatcher's own surface and the
        // observer carried it here; this is where it becomes a finding
        // the alarm can raise on.
        let out = compare(&[], &with_dispatcher(dispatcher(2, 600)));
        assert_eq!(out["counts"]["dead_letters_unrecorded"], 1, "{out}");
        let f = &out["findings"]["dead_letters_unrecorded"][0];
        assert_eq!(f["id"], "boss-dispatcher", "{out}");
        assert_eq!(f["dead_letters_unrecorded"], 2, "{out}");
        assert_eq!(f["dead_letters"], 5, "{out}");
        assert_eq!(f["age_s"], 600, "the excerpt says how fresh: {out}");
        assert!(out["findings"]["dispatcher_unread"].is_null(), "{out}");
    }

    #[test]
    fn an_old_unrecorded_dead_letter_does_not_persist_forever() {
        // The counter is monotonic for the process lifetime, so without
        // a recency window one dead-letter from last week would keep
        // the finding present on every comparison and re-raise the
        // alarm after every settle. Judged against the OBSERVATION's
        // stamp, not the clock: a replayed comparison must answer the
        // way it would have when the reading was taken.
        let out = compare(
            &[],
            &with_dispatcher(dispatcher(2, DEAD_LETTER_RECENT_S + 1)),
        );
        assert_eq!(out["counts"]["dead_letters_unrecorded"], 0, "{out}");
        assert_eq!(
            out["findings"]["dead_letters_unrecorded"],
            json!([]),
            "{out}"
        );
        // Right at the window's edge is still recent.
        let edge = compare(&[], &with_dispatcher(dispatcher(2, DEAD_LETTER_RECENT_S)));
        assert_eq!(edge["counts"]["dead_letters_unrecorded"], 1, "{edge}");
    }

    #[test]
    fn a_recorded_dead_letter_is_not_this_finding() {
        // Dead-letters that landed on their packet are already durable
        // and already loud there (feat/a-dead-letter-lands-on-its-packet).
        // Only the UNRECORDED ones have nowhere else to be seen.
        let out = compare(&[], &with_dispatcher(dispatcher(0, 0)));
        assert_eq!(out["counts"]["dead_letters_unrecorded"], 0, "{out}");
        assert!(out["findings"]["dispatcher_unread"].is_null(), "{out}");
    }

    #[test]
    fn a_dispatcher_that_could_not_be_read_is_unread_not_clean() {
        // The same contract as disk_unmeasured: the read is best-effort
        // so it can never cost the node observation, and losing it must
        // be visible rather than read like zero dead-letters.
        // Informational, not hard — `estate.alarm` does not read it.
        let mut obs = with_dispatcher(Json::Null);
        obs["dispatcher_unread"] = json!("curl: (7) Failed to connect");
        let out = compare(&[], &obs);
        assert_eq!(out["counts"]["dead_letters_unrecorded"], 0, "{out}");
        assert_eq!(
            out["findings"]["dispatcher_unread"], "curl: (7) Failed to connect",
            "{out}"
        );
        // An observation with no dispatcher reading at all — an observer
        // that never looked — is unread too, and says so.
        let out = compare(&[], &cluster_obs("w-1", 929, Some(390)));
        assert!(out["findings"]["dispatcher_unread"].is_string(), "{out}");
        // A body with the counters missing (the wrong surface answered
        // 200) is unread, never zero.
        let out = compare(&[], &with_dispatcher(json!({"recorded": true})));
        assert!(out["findings"]["dispatcher_unread"].is_string(), "{out}");
        assert_eq!(out["counts"]["dead_letters_unrecorded"], 0, "{out}");
        // Unread is not judged: `dead_letters_unrecorded: []` here must
        // not read as a clean reading to recovery (c11bfb77).
        assert_eq!(
            out[EVALUATED]["dead_letters_unrecorded"],
            json!([]),
            "{out}"
        );
        let read = compare(&[], &with_dispatcher(dispatcher(0, 0)));
        assert_eq!(
            read[EVALUATED]["dead_letters_unrecorded"],
            json!([DISPATCHER_ID]),
            "{read}"
        );
    }

    // ----- the self-scoped host comparison (49a8d842) -----

    fn host_obs(id: &str, free: i64, total: i64) -> Json {
        json!({ "scope": "host", "nodes": [{
            "id": id, "cpu": 8, "memory_gb": 32,
            "disk_gb": total, "disk_free_gb": free, "ready": true }] })
    }

    #[test]
    fn a_host_below_the_floor_is_disk_tight_and_above_is_not() {
        let declared =
            vec![json!({"id": "boss-gcp-1", "role": "conductor", "cpu": 8, "memory_gb": 32})];
        // 12G free of 47: below the 16G floor.
        let tight = compare_host(&declared, &host_obs("boss-gcp-1", 12, 47));
        assert_eq!(tight["findings"]["disk_tight"][0]["id"], "boss-gcp-1");
        // 95G free of 228: above both floors (16G and 35% = 80G).
        let fine = compare_host(&declared, &host_obs("forge-host", 95, 228));
        assert_eq!(fine["findings"]["disk_tight"].as_array().unwrap().len(), 0);
        // 71G free of 228 (the forge at 16:57 on 2026-09-05, mid-build,
        // with the locomotive's 70G refusal one train away) is above the
        // GB floor but under 35% — tight, and a packet lands before CI
        // goes red instead of hours after.
        let pct = compare_host(&declared, &host_obs("forge-host", 71, 228));
        assert_eq!(pct["findings"]["disk_tight"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_self_scoped_comparison_names_its_host() {
        // The raiser keys persistence per (scope, host). Without this
        // stamp a CLEAN comparison carries no identity at all, so two
        // hosts interleaving one scope erase each other's persistence
        // and a host finding can never survive N consecutive rows.
        let body = compare_host(&[], &host_obs("boss-gcp-1", 30, 47));
        assert_eq!(body["host"], "boss-gcp-1");
        let units = compare_units(&units_obs(json!([])));
        assert_eq!(units["host"], "boss-gcp");
    }

    #[test]
    fn a_single_host_post_never_reports_other_declared_hosts_missing() {
        // The false-fire this scope exists to avoid: one host's POST
        // must not find every OTHER declared machine absent.
        let declared = vec![
            json!({"id": "boss-gcp-1", "role": "conductor"}),
            json!({"id": "forge-host", "role": "forge"}),
        ];
        let body = compare_host(&declared, &host_obs("boss-gcp-1", 30, 47));
        assert!(body["findings"].get("declared_not_observed").is_none());
        assert_eq!(
            body["findings"]["observed_not_declared"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn an_undeclared_host_is_the_w1_class() {
        let body = compare_host(&[], &host_obs("mystery-box", 30, 47));
        assert_eq!(
            body["findings"]["observed_not_declared"][0]["id"],
            "mystery-box"
        );
    }

    // ----- the declared credential set (backlog 714bc71f) -----

    fn host_obs_creds(id: &str, creds: Json) -> Json {
        let mut obs = host_obs(id, 95, 228);
        obs["nodes"][0]["ops_credentials"] = creds;
        obs
    }

    fn operator(id: &str) -> Json {
        json!({"id": id, "role": "forge", "roles": ["cluster-operator", "ops-runner"]})
    }

    #[test]
    fn a_declared_cluster_operator_without_its_root_material_is_the_finding() {
        // The forge declared cluster-operator and held neither file from
        // 2026-09-25 22:04Z on; the converge recorded it every tick and
        // nothing read it. The finding names the host, what was seen,
        // and the act only David can perform.
        let obs = host_obs_creds(
            "forge",
            json!({"dir": "/etc/boss-ops", "state": "not ready: talosconfig:absent kubeconfig:absent"}),
        );
        let body = compare_host(&[operator("forge")], &obs);
        let found = &body["findings"]["ops_credentials_absent"];
        assert_eq!(found.as_array().map(Vec::len), Some(1), "{body}");
        assert_eq!(found[0]["id"], "forge");
        assert_eq!(
            found[0]["state"],
            "not ready: talosconfig:absent kubeconfig:absent"
        );
        let act = found[0]["act"].as_str().unwrap_or("");
        assert!(
            act.contains("/etc/boss-ops/kubeconfig")
                && act.contains("/etc/boss-ops/talosconfig")
                && act.contains("root:root 600")
                && act.contains("David")
                && act.contains("forge"),
            "the finding names David's act: {act}"
        );
        assert_eq!(body["counts"]["ops_credentials_absent"], 1);
    }

    #[test]
    fn present_credentials_or_an_undeclared_role_are_no_finding() {
        let present = host_obs_creds("forge", json!({"dir": "/etc/boss-ops", "state": "present"}));
        let body = compare_host(&[operator("forge")], &present);
        assert_eq!(body["counts"]["ops_credentials_absent"], 0, "{body}");
        // A host that does not declare the role owes no root material:
        // the same reading is not a finding there.
        let absent = host_obs_creds(
            "w-host",
            json!({"dir": "/etc/boss-ops", "state": "not ready: talosconfig:absent kubeconfig:absent"}),
        );
        let plain = json!({"id": "w-host", "role": "conductor", "roles": ["ml-batch-host"]});
        let body = compare_host(&[plain], &absent);
        assert_eq!(body["counts"]["ops_credentials_absent"], 0, "{body}");
    }

    #[test]
    fn a_cluster_operator_whose_credentials_were_not_read_is_unmeasured_not_clean() {
        // An observer that predates the field, or that could not search
        // the directory, has not said the credentials are there. Not a
        // hard finding — a guess is the crying-wolf class — but not
        // silence either.
        for obs in [
            host_obs("forge", 95, 228),
            host_obs_creds(
                "forge",
                json!({"dir": "/etc/boss-ops", "state": "unmeasured: /etc/boss-ops is not searchable by david"}),
            ),
        ] {
            let body = compare_host(&[operator("forge")], &obs);
            assert_eq!(body["counts"]["ops_credentials_absent"], 0, "{body}");
            assert_eq!(
                body["findings"]["ops_credentials_unmeasured"][0]["id"], "forge",
                "{body}"
            );
            // Not judged, so not evidence the files arrived (c11bfb77) —
            // while disk and readiness on the same row still were.
            assert_eq!(
                body[EVALUATED]["ops_credentials_absent"],
                json!([]),
                "{body}"
            );
            assert_eq!(body[EVALUATED]["disk_tight"], json!(["forge"]), "{body}");
        }
        // Present, and a declared host that owes none, ARE judged.
        let present = host_obs_creds("forge", json!({"state": "present"}));
        let body = compare_host(&[operator("forge")], &present);
        assert_eq!(body[EVALUATED]["ops_credentials_absent"], json!(["forge"]));
        let plain = json!({"id": "forge", "role": "forge", "roles": []});
        let body = compare_host(&[plain], &host_obs("forge", 95, 228));
        assert_eq!(body[EVALUATED]["ops_credentials_absent"], json!(["forge"]));
    }

    fn edge_operator() -> Json {
        json!({"id": "boss-gcp", "role": "bastion", "roles": ["cluster-operator", "ops-runner"]})
    }

    /// boss-gcp's reading on 2026-09-27, -28 and -29, verbatim (backlog
    /// f371c749): an observer that checked the forge's set on every host.
    const EDGE_READING: &str = "not ready: talosconfig:absent kubeconfig:absent";

    #[test]
    fn a_scoped_credential_names_its_broker_delivery_and_never_a_talosconfig() {
        // Design 835c0c9c decision (3): boss-gcp is declared to hold the
        // SCOPED break-glass kubeconfig and nothing else — a talosconfig
        // has no scoped form, and a full one on the public edge is the
        // unbounded grant the scoping exists to avoid. The alarm this
        // replaces told David to place both by hand; obeying it would
        // have put Talos admin on the edge.
        let obs = host_obs_creds(
            "boss-gcp",
            json!({"dir": "/etc/boss-ops", "state": EDGE_READING}),
        );
        let body = compare_host(&[edge_operator()], &obs);
        let found = &body["findings"]["ops_credentials_absent"];
        assert_eq!(found.as_array().map(Vec::len), Some(1), "{body}");
        assert_eq!(found[0]["id"], "boss-gcp");
        assert_eq!(
            found[0]["state"], EDGE_READING,
            "the observer's words, kept"
        );
        assert_eq!(found[0]["credentials"], json!(["kubeconfig"]), "{body}");
        let act = found[0]["act"].as_str().unwrap_or("");
        assert!(
            act.contains("kubeconfig") && act.contains("broker") && act.contains("7336cb5f"),
            "a scoped credential names its broker delivery: {act}"
        );
        assert!(
            !act.contains("talosconfig"),
            "never a talosconfig on the public edge: {act}"
        );
        assert!(
            !act.contains("David") && !act.contains("root material"),
            "a derivable credential is the broker's, never a hand placement: {act}"
        );
    }

    #[test]
    fn an_absence_the_host_is_not_declared_to_hold_is_no_finding() {
        // What boss-gcp reads once its kubeconfig is delivered, from an
        // observer that still checks the forge's set: judged, and clean.
        let obs = host_obs_creds(
            "boss-gcp",
            json!({"dir": "/etc/boss-ops", "state": "not ready: talosconfig:absent"}),
        );
        let body = compare_host(&[edge_operator()], &obs);
        assert_eq!(body["counts"]["ops_credentials_absent"], 0, "{body}");
        assert_eq!(
            body[EVALUATED]["ops_credentials_absent"],
            json!(["boss-gcp"]),
            "{body}"
        );
    }

    #[test]
    fn root_material_stays_davids_act_one_credential_at_a_time() {
        let obs = host_obs_creds(
            "forge",
            json!({"dir": "/etc/boss-ops", "state": "not ready: kubeconfig:absent"}),
        );
        let body = compare_host(&[operator("forge")], &obs);
        let found = &body["findings"]["ops_credentials_absent"][0];
        assert_eq!(found["credentials"], json!(["kubeconfig"]), "{body}");
        let act = found["act"].as_str().unwrap_or("");
        assert!(
            act.contains("/etc/boss-ops/kubeconfig")
                && act.contains("root:root 600")
                && act.contains("David"),
            "{act}"
        );
        assert!(
            !act.contains("talosconfig"),
            "only what is missing is named: {act}"
        );
    }

    #[test]
    fn a_cluster_operator_with_no_declared_set_is_unmeasured_not_clean() {
        // A host that takes the role in the live registry before the tree
        // declares what it holds: nothing to judge against, so neither a
        // guess at the forge's set nor silence.
        let host = json!({"id": "w-new", "role": "talos-worker", "roles": ["cluster-operator"]});
        let obs = host_obs_creds("w-new", json!({"state": EDGE_READING}));
        let body = compare_host(&[host], &obs);
        assert_eq!(body["counts"]["ops_credentials_absent"], 0, "{body}");
        let why = body["findings"]["ops_credentials_unmeasured"][0]["state"]
            .as_str()
            .unwrap_or("");
        assert!(
            why.contains("w-new") && why.contains("estate.toml"),
            "names the missing declaration: {body}"
        );
        assert_eq!(body[EVALUATED]["ops_credentials_absent"], json!([]));
    }

    #[test]
    fn every_cluster_operator_in_the_tree_declares_its_credential_set() {
        // The tree's [[node]] rows that declare the role, against the
        // tables the comparator judges by — a host in one and not the
        // other would read unmeasured forever, or be judged by nothing.
        let table: toml::Table = toml::from_str(ESTATE_TOML).expect("estate.toml parses");
        let mut operators: Vec<String> = table["node"]
            .as_array()
            .expect("[[node]] rows")
            .iter()
            .filter(|n| {
                n.get("roles")
                    .and_then(toml::Value::as_array)
                    .is_some_and(|r| r.iter().any(|x| x.as_str() == Some(CLUSTER_OPERATOR_ROLE)))
            })
            .filter_map(|n| {
                n.get("id")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        operators.sort();
        let sets = ops_credential_sets(ESTATE_TOML).expect("the declaration parses");
        let mut declared: Vec<String> = sets.iter().map(|(h, _)| h.clone()).collect();
        declared.sort();
        assert_eq!(declared, operators);
        assert!(sets.iter().all(|(_, s)| !s.is_empty()), "{sets:?}");

        // Decision (3), pinned where the comparator reads it: the public
        // edge holds the scoped kubeconfig alone, delivered by the broker.
        let edge = &sets
            .iter()
            .find(|(h, _)| h == "boss-gcp")
            .expect("boss-gcp")
            .1;
        assert_eq!(edge.len(), 1, "{edge:?}");
        assert_eq!(edge[0].0, "kubeconfig");
        assert!(
            matches!(&edge[0].1, Material::Scoped { delivery, .. } if delivery == "7336cb5f"),
            "{edge:?}"
        );
        let forge = &sets.iter().find(|(h, _)| h == "forge").expect("forge").1;
        assert!(
            forge.iter().all(|(_, m)| *m == Material::Root) && forge.len() == 2,
            "{forge:?}"
        );
    }

    #[test]
    fn a_declaration_the_comparator_cannot_act_on_is_refused_by_name() {
        for (bad, names) in [
            (
                "[ops_credentials.edge]\ntalosconfig = { material = \"scoped\", delivery = \"x\", delivery_title = \"y\" }\n",
                "ops_credentials.edge.talosconfig",
            ),
            (
                "[ops_credentials.edge]\nkubeconfig = { material = \"scoped\" }\n",
                "ops_credentials.edge.kubeconfig",
            ),
            (
                "[ops_credentials.edge]\nkubeconfig = { material = \"root\", delivery = \"x\" }\n",
                "ops_credentials.edge.kubeconfig",
            ),
            (
                "[ops_credentials.edge]\nkubeconfig = \"root\"\n",
                "ops_credentials.edge.kubeconfig",
            ),
        ] {
            let why = ops_credential_sets(bad).expect_err(bad);
            assert!(why.contains(names), "{why}");
        }
        assert!(ops_credential_sets("sor_url = \"x\"\n").unwrap().is_empty());
    }

    // ----- the self-scoped unit comparison (729329c6) -----

    fn units_obs(units: Json) -> Json {
        units_obs_on("boss-gcp", units)
    }

    fn units_obs_on(host: &str, units: Json) -> Json {
        json!({ "scope": "host-units", "observer": "boss-estate-observe-units",
                "nodes": [{ "id": host, "healthy": true, "units": units }] })
    }

    #[test]
    fn an_unhealthy_unit_is_the_finding() {
        // The class the comparison exists for: a live unit dead while a
        // CI-green train sat unmerged for two hours with no signal. (The
        // original incident was boss-train.service, now retired by design
        // on boss-gcp and suppressed — see the RETIRED_UNITS tests below;
        // any non-retired unit still surfaces exactly like this.)
        let body = compare_units(&units_obs(json!([
            {"unit":"boss-jobs-api.service","load_state":"loaded","active_state":"inactive",
             "sub_state":"dead","result":"success","exec_main_status":0,"healthy":false,
             "journal":"Sep 02 08:15:00 boss-gcp systemd[1]: Stopped boss-jobs-api."},
            {"unit":"forgejo.service","load_state":"loaded","active_state":"active",
             "sub_state":"running","result":"success","exec_main_status":0,"healthy":true},
        ])));
        assert_eq!(body["counts"]["units"], 2);
        assert_eq!(body["counts"]["units_unhealthy"], 1);
        let finding = &body["findings"]["units_unhealthy"][0];
        assert_eq!(finding["host"], "boss-gcp");
        assert_eq!(finding["unit"], "boss-jobs-api.service");
        assert_eq!(finding["active_state"], "inactive");
        // The journal excerpt stays on the OBSERVATION row — copying
        // ~20 lines into every comparison would double the evidence's
        // storage without doubling the evidence.
        assert!(finding.get("journal").is_none());
    }

    #[test]
    fn a_retired_unit_on_its_host_is_not_a_finding() {
        // boss-gcp/boss-train.service: retired by design at the
        // 2026-09-04 conductor cutover, but boss-gcp's observer still
        // watches it and reports it inactive every ~5 minutes. The
        // comparison must NOT turn that inevitability into a finding —
        // but it stays counted as an observed unit (it was observed).
        let body = compare_units(&units_obs(json!([
            {"unit":"boss-train.service","load_state":"loaded","active_state":"inactive",
             "sub_state":"dead","result":"success","exec_main_status":0,"healthy":false},
            {"unit":"forgejo.service","load_state":"loaded","active_state":"active",
             "sub_state":"running","result":"success","exec_main_status":0,"healthy":true},
        ])));
        assert_eq!(body["counts"]["units"], 2);
        assert_eq!(body["counts"]["units_unhealthy"], 0);
        assert_eq!(
            body["findings"]["units_unhealthy"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Both were judged, the retired one included: its old alarm is
        // closed by evidence, not left open by the suppression.
        assert_eq!(
            body[EVALUATED]["units_unhealthy"],
            json!(["boss-gcp/boss-train.service", "boss-gcp/forgejo.service"])
        );
    }

    #[test]
    fn a_retired_unit_name_on_another_host_still_surfaces() {
        // The suppression is (host, unit)-scoped: boss-train.service is
        // retired only on boss-gcp. The SAME unit name unhealthy on any
        // other host is a real finding and must surface.
        let body = compare_units(&units_obs_on(
            "cp-1",
            json!([
                {"unit":"boss-train.service","load_state":"loaded","active_state":"inactive",
                 "sub_state":"dead","result":"success","exec_main_status":0,"healthy":false},
            ]),
        ));
        assert_eq!(body["counts"]["units_unhealthy"], 1);
        let finding = &body["findings"]["units_unhealthy"][0];
        assert_eq!(finding["host"], "cp-1");
        assert_eq!(finding["unit"], "boss-train.service");
    }

    #[test]
    fn a_non_retired_unhealthy_unit_still_surfaces_on_boss_gcp() {
        // The suppression touches ONLY the listed (host, unit) pairs:
        // any other unhealthy unit on boss-gcp is still a finding.
        let body = compare_units(&units_obs(json!([
            {"unit":"boss-dispatcher.service","load_state":"loaded","active_state":"failed",
             "sub_state":"failed","result":"exit-code","exec_main_status":1,"healthy":false},
            {"unit":"boss-train.service","load_state":"loaded","active_state":"inactive",
             "sub_state":"dead","result":"success","exec_main_status":0,"healthy":false},
        ])));
        assert_eq!(body["counts"]["units"], 2);
        assert_eq!(body["counts"]["units_unhealthy"], 1);
        let finding = &body["findings"]["units_unhealthy"][0];
        assert_eq!(finding["unit"], "boss-dispatcher.service");
    }

    #[test]
    fn an_all_healthy_post_reports_no_findings() {
        let body = compare_units(&units_obs(json!([
            {"unit":"boss-train.service","load_state":"loaded","active_state":"active",
             "sub_state":"running","result":"success","exec_main_status":0,"healthy":true},
        ])));
        assert_eq!(body["counts"]["units"], 1);
        assert_eq!(body["counts"]["units_unhealthy"], 0);
        assert_eq!(
            body["findings"]["units_unhealthy"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn a_unit_row_without_a_healthy_flag_is_unhealthy_not_invisible() {
        // A malformed row is a broken instrument, and a broken
        // instrument must surface as a finding, not pass as health.
        let body = compare_units(&units_obs(json!([
            {"unit":"forgejo.service","active_state":"active"},
        ])));
        assert_eq!(body["counts"]["units_unhealthy"], 1);
        assert_eq!(
            body["findings"]["units_unhealthy"][0]["unit"],
            "forgejo.service"
        );
    }

    #[test]
    fn a_running_unit_nobody_declared_is_observed_not_declared() {
        // Backlog 6647ac9a: the retired boss-ml-api.service ran on
        // boss-gcp from 2026-09-20 while every reading said "15 units
        // watched, all healthy" — the roster is the declaration, so it
        // was outside what the observer watched. The observer now names
        // what runs outside the roster, and the comparison counts it as
        // the paperwork class it already has for an undeclared machine.
        let mut obs = units_obs(json!([
            {"unit":"boss-gcp-converge.timer","load_state":"loaded","active_state":"active",
             "sub_state":"waiting","result":"success","healthy":true},
        ]));
        obs["nodes"][0]["undeclared_units"] = json!([
            {"unit":"boss-ml-api.service","active_state":"active","sub_state":"running"},
        ]);
        let body = compare_units(&obs);
        assert_eq!(body["counts"]["observed_not_declared"], 1);
        assert_eq!(
            body["findings"]["observed_not_declared"],
            json!([{"host":"boss-gcp","unit":"boss-ml-api.service",
                    "active_state":"active","sub_state":"running"}])
        );
        // Paperwork, not a sick unit: units_unhealthy (the HARD class
        // estate.alarm raises on) is untouched.
        assert_eq!(body["counts"]["units_unhealthy"], 0);
    }

    #[test]
    fn an_unread_enumeration_is_carried_never_counted_clean() {
        // An observer that could not ask systemd what runs says so; the
        // comparison carries the reason beside a zero count, so "none
        // undeclared" and "could not look" stay two different records.
        let mut obs = units_obs(json!([]));
        obs["nodes"][0]["undeclared_unread"] = json!("systemctl list-units exited 1");
        let body = compare_units(&obs);
        assert_eq!(body["counts"]["observed_not_declared"], 0);
        assert_eq!(
            body["findings"]["undeclared_unread"],
            json!([{"host":"boss-gcp","reason":"systemctl list-units exited 1"}])
        );
        let clean = compare_units(&units_obs(json!([])));
        assert_eq!(clean["findings"]["undeclared_unread"], json!([]));
    }

    // ----- the door scope (backlog e6406701) -----

    /// A `door` observation as `infra/estate/observe-door.sh` posts it:
    /// one node per declared door, its band, and one row per half.
    fn door_obs(halves: Json) -> Json {
        json!({
            "observed_at": "2026-09-24T12:00:00Z",
            "observer": "boss-door-observe",
            "scope": "door",
            "nodes": [{"id": "dev-ssh", "band_s": 900, "halves": halves}],
        })
    }

    fn open_lan() -> Json {
        json!({"half":"lan","target":format!("{}:22", boss_testing::test_values::test_net_1(35)),"open":true,"tcp":true,
               "keyscan":"ssh-ed25519","reason":null,"dark_since":null})
    }

    fn open_public() -> Json {
        json!({"half":"public","target":boss_testing::test_values::EXAMPLE_HOST,"open":true,
               "address":boss_testing::test_values::test_net_2(1).to_string(),"reason":null,"dark_since":null})
    }

    #[test]
    fn synthetic_door_halves_use_reserved_targets_without_changing_the_judgment() {
        assert_eq!(
            open_lan()["target"],
            format!("{}:22", boss_testing::test_values::test_net_1(35))
        );
        assert_eq!(
            open_public()["target"],
            boss_testing::test_values::EXAMPLE_HOST
        );
        let body = compare_door(&door_obs(json!([open_lan(), open_public()])));
        assert_eq!(body["counts"]["dark"], 0);
        assert_eq!(body["counts"]["halves"], 2);
    }

    #[test]
    fn a_door_whose_halves_answer_has_no_findings() {
        let body = compare_door(&door_obs(json!([open_lan(), open_public()])));
        assert_eq!(body["counts"]["doors"], 1);
        assert_eq!(body["counts"]["halves"], 2);
        assert_eq!(body["counts"]["dark"], 0);
        assert_eq!(body["findings"]["door_dark"], json!([]));
        assert_eq!(body["findings"]["door_dimming"], json!([]));
        // Both halves were probed, so both were judged (c11bfb77).
        assert_eq!(
            body[EVALUATED]["door_dark"],
            json!(["dev-ssh/lan", "dev-ssh/public"])
        );
        // The halves ride the comparison, so a reader of the judged
        // record (boss orient) prints the door without a second read.
        assert_eq!(body["doors"][0]["id"], "dev-ssh");
        assert_eq!(
            body["doors"][0]["halves"][1]["target"],
            boss_testing::test_values::EXAMPLE_HOST
        );
    }

    #[test]
    fn a_half_dark_past_its_band_is_the_finding_and_names_which_half() {
        // Dark since 11:40, observed 12:00 — 20 minutes against a
        // 15-minute band.
        let body = compare_door(&door_obs(json!([
            {"half":"lan","target":format!("{}:22", boss_testing::test_values::test_net_1(35)),"open":false,"tcp":false,
             "reason":"connection refused","dark_since":"2026-09-24T11:40:00Z"},
            open_public(),
        ])));
        let dark = &body["findings"]["door_dark"];
        assert_eq!(dark.as_array().unwrap().len(), 1, "{body}");
        assert_eq!(dark[0]["id"], "dev-ssh/lan");
        assert_eq!(dark[0]["door"], "dev-ssh");
        assert_eq!(dark[0]["half"], "lan");
        assert_eq!(
            dark[0]["target"],
            format!("{}:22", boss_testing::test_values::test_net_1(35))
        );
        assert_eq!(dark[0]["reason"], "connection refused");
        assert_eq!(dark[0]["dark_for_s"], 1200);
        assert_eq!(dark[0]["band_s"], 900);
        assert_eq!(body["findings"]["door_dimming"], json!([]));
        assert_eq!(body["counts"]["dark"], 1);
    }

    #[test]
    fn a_half_dark_inside_its_band_is_dimming_not_dark() {
        // Five minutes dark against fifteen: a pod roll restarts sshd
        // inside a minute, but this is still weather until the band.
        let body = compare_door(&door_obs(json!([
            open_lan(),
            {"half":"public","target":boss_testing::test_values::EXAMPLE_HOST,"open":false,
             "reason":"does not resolve","dark_since":"2026-09-24T11:55:00Z"},
        ])));
        assert_eq!(body["findings"]["door_dark"], json!([]));
        let dim = &body["findings"]["door_dimming"];
        assert_eq!(dim[0]["id"], "dev-ssh/public");
        assert_eq!(dim[0]["dark_for_s"], 300);
        assert_eq!(body["counts"]["dimming"], 1);
    }

    #[test]
    fn exactly_the_band_is_past_it() {
        let body = compare_door(&door_obs(json!([
            {"half":"lan","target":format!("{}:22", boss_testing::test_values::test_net_1(35)),"open":false,
             "reason":"timed out","dark_since":"2026-09-24T11:45:00Z"},
            open_public(),
        ])));
        assert_eq!(body["findings"]["door_dark"][0]["id"], "dev-ssh/lan");
    }

    #[test]
    fn a_dark_half_that_cannot_say_how_long_is_dark_not_dimming() {
        // No dark_since, or no band: no evidence of duration is not a
        // pass — a malformed instrument must surface, like a unit row
        // with no healthy flag.
        let mut obs = door_obs(json!([
            {"half":"lan","target":format!("{}:22", boss_testing::test_values::test_net_1(35)),"open":false,"reason":"refused"},
            {"half":"public","target":boss_testing::test_values::EXAMPLE_HOST},
        ]));
        let body = compare_door(&obs);
        let ids: Vec<&str> = body["findings"]["door_dark"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["dev-ssh/lan", "dev-ssh/public"]);

        obs["nodes"][0].as_object_mut().unwrap().remove("band_s");
        obs["nodes"][0]["halves"] = json!([
            {"half":"lan","target":format!("{}:22", boss_testing::test_values::test_net_1(35)),"open":false,
             "reason":"refused","dark_since":"2026-09-24T11:59:00Z"},
        ]);
        let body = compare_door(&obs);
        assert_eq!(body["findings"]["door_dark"][0]["id"], "dev-ssh/lan");
    }

    #[test]
    fn the_door_scope_is_its_own_series_with_no_host() {
        let body = compare_door(&door_obs(json!([open_lan(), open_public()])));
        // The door series is ONE series keyed by its scope, like the
        // cluster's: its rows carry no host, so the alarm it raises
        // carries none and `estate.recover` matches it (3908d555).
        assert!(body.get("host").is_none(), "{body}");
        assert_eq!(DOOR_SCOPE, "door");
    }

    // -----------------------------------------------------------------
    // Retain and replay, at the handler (packet 6bf34846). The unit
    // tests in `super::spool` pin the mechanism; these pin that THIS
    // stage uses it — measured at the consuming layer, against a stub
    // system of record that can be taken down and brought back.
    // -----------------------------------------------------------------

    /// A stub system of record: serves the declared-nodes read and the
    /// comparison write, refuses everything while `down`, and keeps
    /// every comparison it accepted.
    #[derive(Clone)]
    struct StubRecord {
        down: Arc<std::sync::atomic::AtomicBool>,
        recorded: Arc<std::sync::Mutex<Vec<Json>>>,
    }

    impl StubRecord {
        async fn start() -> (Self, String) {
            use axum::extract::State;
            use axum::response::IntoResponse;
            use axum::routing::{get, post};
            use axum::{Json as AxJson, Router};
            let me = Self {
                down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                recorded: Arc::new(std::sync::Mutex::new(Vec::new())),
            };
            fn refuse() -> axum::response::Response {
                (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    "the system of record is down",
                )
                    .into_response()
            }
            let app = Router::new()
                .route(
                    "/api/estate/nodes",
                    get(|State(s): State<StubRecord>| async move {
                        if s.is_down() {
                            return refuse();
                        }
                        AxJson(json!({ "data": declared_fixture() })).into_response()
                    }),
                )
                .route(
                    "/api/estate/comparison",
                    post(
                        |State(s): State<StubRecord>, AxJson(body): AxJson<Json>| async move {
                            if s.is_down() {
                                return refuse();
                            }
                            s.recorded.lock().expect("recorded lock").push(body);
                            axum::http::StatusCode::ACCEPTED.into_response()
                        },
                    ),
                )
                .with_state(me.clone());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            (me, format!("http://{addr}"))
        }

        fn is_down(&self) -> bool {
            self.down.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn set_down(&self, down: bool) {
            self.down.store(down, std::sync::atomic::Ordering::SeqCst);
        }
        fn stamps(&self) -> Vec<String> {
            self.recorded
                .lock()
                .expect("recorded lock")
                .iter()
                .map(|c| c["observed_at"].as_str().unwrap_or_default().to_string())
                .collect()
        }
    }

    fn firing(observation: Json) -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: "estate-compare-on-observation".into(),
            triggering_event_id: uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_OID,
                observation.to_string().as_bytes(),
            )
            .to_string(),
            triggering_topic: "jobs.estate.observed".into(),
            event_payload: observation,
        }
    }

    fn host_observation(at: &str) -> Json {
        json!({
            "scope": HOST_SCOPE,
            "observed_at": at,
            "observer": "automation:estate-observer-host",
            "nodes": [{"id":"forge","cpu":16,"memory_gb":30,"address":boss_testing::test_values::test_net_1(15).to_string(),"disk_gb":437,"disk_free_gb":300,"ready":true}],
        })
    }

    struct SpoolDir(std::path::PathBuf);
    impl SpoolDir {
        fn new(tag: &str) -> Self {
            // uid AND pid (307df975); the spool makes its own directory,
            // so it starts absent, as it always did.
            let p = boss_testing::scratch_dir(&format!("boss-estate-compare-test-{tag}"));
            let _ = std::fs::remove_dir(&p);
            Self(p)
        }
    }
    impl Drop for SpoolDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn an_observation_the_record_could_not_compare_is_retained_not_lost() {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("retain");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));

        record.set_down(true);
        let out = handler
            .invoke(&[], &firing(host_observation("2026-09-05T08:00:00Z")))
            .await;

        assert!(
            out.is_err(),
            "a firing the record refused must still fail, so the redelivery budget is spent first"
        );
        assert_eq!(
            handler.spool.waiting(),
            1,
            "the observation was dropped — the comparison series keeps a hole nobody can tell from a timer that never fired"
        );
        assert!(record.stamps().is_empty());
    }

    #[tokio::test]
    async fn the_next_firing_replays_the_gap_oldest_first_with_original_stamps() {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("replay");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));

        // Three observations arrive while the record is down. Each
        // fails and is retained.
        record.set_down(true);
        for at in [
            "2026-09-05T08:00:00Z",
            "2026-09-05T08:15:00Z",
            "2026-09-05T08:30:00Z",
        ] {
            assert!(
                handler
                    .invoke(&[], &firing(host_observation(at)))
                    .await
                    .is_err(),
                "a firing during the outage must fail"
            );
        }
        assert_eq!(handler.spool.waiting(), 3);

        // The record comes back and the next observation fires.
        record.set_down(false);
        handler
            .invoke(&[], &firing(host_observation("2026-09-05T08:45:00Z")))
            .await
            .expect("the firing the record answered");

        assert_eq!(
            record.stamps(),
            vec![
                // The live one is recorded first — it is what the
                // firing was for; the retained ones follow, oldest
                // first.
                "2026-09-05T08:45:00Z",
                "2026-09-05T08:00:00Z",
                "2026-09-05T08:15:00Z",
                "2026-09-05T08:30:00Z",
            ],
            "the gap was not filled in the order the readings were taken"
        );
        assert_eq!(
            handler.spool.waiting(),
            0,
            "the spool did not drain once the record answered"
        );
    }

    #[tokio::test]
    async fn a_redelivery_of_the_same_observation_retains_it_once() {
        // The runner NAKs a failed firing and JetStream redelivers it
        // up to MAX_DELIVER times. Eight redeliveries of one reading
        // must not become eight retained readings.
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("redeliver");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));

        record.set_down(true);
        let ctx = firing(host_observation("2026-09-05T08:00:00Z"));
        for _ in 0..8 {
            let _ = handler.invoke(&[], &ctx).await;
        }
        assert_eq!(handler.spool.waiting(), 1);
    }

    #[tokio::test]
    async fn differing_observation_ids_with_one_timestamp_retain_and_replay_both() {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("same-time-distinct-facts");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));
        let mut first = firing(host_observation("2026-09-05T08:00:00Z"));
        first.triggering_event_id = "00000000-0000-4000-8000-000000000001".into();
        let mut second = first.clone();
        second.triggering_event_id = "00000000-0000-4000-8000-000000000002".into();
        record.set_down(true);
        assert!(handler.invoke(&[], &first).await.is_err());
        assert!(handler.invoke(&[], &second).await.is_err());
        assert_eq!(
            handler.spool.waiting(),
            2,
            "distinct observation facts cannot overwrite each other at an identical timestamp"
        );
        record.set_down(false);
        let replayed = handler
            .spool
            .replay(handler.replayer("test-estate-compare"))
            .await;
        assert_eq!(replayed.posted, 2);
        assert_eq!(replayed.waiting, 0);
        let recorded = record.recorded.lock().unwrap();
        let ids: std::collections::BTreeSet<_> = recorded
            .iter()
            .map(|row| row["observation_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            std::collections::BTreeSet::from([
                first.triggering_event_id.as_str(),
                second.triggering_event_id.as_str()
            ])
        );
        assert!(
            recorded
                .iter()
                .all(|row| row["observed_at"] == "2026-09-05T08:00:00Z")
        );
    }

    #[tokio::test]
    async fn a_legacy_spooled_observation_without_identity_is_retained_and_refused() {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("legacy-no-identity");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));
        let original = host_observation("2026-09-05T08:00:00Z");
        handler
            .spool
            .put("2026-09-05T08:00:00Z", &original)
            .unwrap();
        let replay = handler
            .spool
            .replay(handler.replayer("test-estate-compare"))
            .await;
        assert_eq!(
            handler.spool.waiting(),
            1,
            "an unidentified historical input must remain retained"
        );
        assert!(
            record.recorded.lock().unwrap().is_empty(),
            "replay must not invent identity or append an unprotected comparison"
        );
        assert!(
            format!("{replay:?}").contains("observation identity"),
            "the refusal must name the missing fact: {replay:?}"
        );
    }

    // ----- the forge's talos-nodefs reading (backlog eeac3d56) -----

    fn nodefs_observation() -> Json {
        json!({
            "scope": NODEFS_SCOPE,
            "observed_at": "2026-09-29T12:00:00Z",
            "observer": "boss-estate-observe-nodefs",
            "mount": "/var",
            "nodes": [
                {"id":"w-1","address":boss_testing::test_values::test_net_1(21).to_string(),"disk_gb":929,"disk_free_gb":390},
                {"id":"cp-9","address":boss_testing::test_values::test_net_1(19).to_string(),"disk_gb":null,"disk_free_gb":null,
                 "unread":format!("talosctl -n {} mounts failed: connection refused", boss_testing::test_values::test_net_1(19))},
            ],
        })
    }

    #[tokio::test]
    async fn a_talos_nodefs_reading_is_recorded_as_an_input_not_an_unknown_scope() {
        // The forge posts one every fifteen minutes. Read as an unknown
        // scope, the comparison series would carry a shrug four times an
        // hour for a reading this comparator knows exactly: the INPUT the
        // kubernetes-nodes observer carries across, judged there.
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("nodefs");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));
        handler
            .invoke(&[], &firing(nodefs_observation()))
            .await
            .expect("the record takes the comparison");
        let recorded = record.recorded.lock().expect("recorded lock").clone();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let body = &recorded[0];
        assert_eq!(body["scope"], NODEFS_SCOPE);
        assert!(
            body["findings"].get("unknown_scope").is_none(),
            "a talos-nodefs reading was compared as an unknown scope: {body}"
        );
        assert_eq!(body["counts"]["nodes"], 2, "{body}");
        assert_eq!(body["counts"]["unread"], 1, "{body}");
        assert_eq!(body["findings"]["nodefs_unread"][0]["id"], "cp-9", "{body}");
        assert!(
            body["findings"]["nodefs_unread"][0]["why"]
                .as_str()
                .is_some_and(|w| w.contains("connection refused")),
            "the unread node's reason did not ride the comparison: {body}"
        );
    }

    #[test]
    fn a_talos_nodefs_reading_raises_nothing_of_its_own() {
        // The disk floor for a cluster node is judged ONCE, on the
        // kubernetes-nodes comparison its figures are carried onto. A
        // hard or blind class here as well would file every cluster disk
        // alarm twice, under two series that recover separately.
        let body = compare_nodefs(&nodefs_observation());
        let findings = body["findings"].as_object().expect("findings object");
        for (field, _) in super::super::estate_alarm::HARD_CLASSES
            .iter()
            .chain(super::super::estate_alarm::BLIND_CLASSES.iter())
        {
            assert!(
                !findings.contains_key(*field),
                "the talos-nodefs comparison carries `{field}`, which estate.alarm raises: {body}"
            );
        }
        assert!(
            body.get("host").is_none(),
            "one series for the scope: {body}"
        );
    }

    // ----- the instance volumes (backlog 21ee3b4e, incident d3c0a67c) -----

    const GIB: f64 = 1_073_741_824.0;

    /// One volume row as `infra/estate/observe-volumes.sh` records it.
    fn volume(ns: &str, claim: &str, pv: &str, capacity_gib: f64, free_gib: f64) -> Json {
        let cap = (capacity_gib * GIB) as i64;
        let free = (free_gib * GIB) as i64;
        json!({
            "id": format!("{ns}/{claim}"), "namespace": ns, "claim": claim, "volume": pv,
            "capacity_bytes": cap, "used_bytes": cap - free, "free_bytes": free,
        })
    }

    fn volumes_observation(rows: Vec<Json>) -> Json {
        json!({
            "scope": VOLUMES_SCOPE,
            "observed_at": "2026-10-01T16:00:00Z",
            "observer": "boss-estate-observe-volumes",
            "nodes": rows,
        })
    }

    #[test]
    fn scheduled_producer_failure_is_independent_of_live_disk_figures() {
        let mut row = volume("boss", "boss-backups", "pvc-backup", 20.0, 10.0);
        row["scheduled_job"] = json!({"id":"boss/boss-pg-backup", "state":"failed", "job_uid":"failed-uid", "cronjob_uid":"cron-uid", "reason":"BackoffLimitExceeded"});
        let body = compare_volumes(&volumes_observation(vec![row.clone()]));
        assert_eq!(
            body["findings"]["scheduled_job_failed"][0]["job_uid"], "failed-uid",
            "{body}"
        );
        assert_eq!(body["counts"]["disk_tight"], 0);
        for state in ["pending", "unread"] {
            row["scheduled_job"]["state"] = json!(state);
            let body = compare_volumes(&volumes_observation(vec![row.clone()]));
            assert_eq!(
                body["evaluated"]["scheduled_job_failed"],
                json!([]),
                "{body}"
            );
            if state == "unread" {
                assert_eq!(
                    body["findings"]["scheduled_job_unmeasured"][0]["id"], "boss/boss-pg-backup",
                    "{body}"
                );
            }
        }
        row["scheduled_job"]["state"] = json!("succeeded");
        let body = compare_volumes(&volumes_observation(vec![row]));
        assert_eq!(
            body["evaluated"]["scheduled_job_failed"],
            json!(["boss/boss-pg-backup"])
        );
    }

    #[test]
    fn pvc_capacity_intent_compares_request_not_filesystem_and_keeps_namespaces_distinct() {
        // 40 GiB since ops-request b018a106 (2026-10-07): the first growth
        // of this claim by BOSS's own verb, and the approve step David's
        // passkey signed is the assignment the declaration now names. The
        // design-review receipt it replaced (32e7cf87 Q1) assigned 30 GiB.
        let mut prod = volume("boss", "pgdata-postgres-0", "pvc-a", 39.15, 30.0);
        prod["requested"] = json!("40Gi");
        let mut playground = volume("boss-playground", "pgdata-postgres-0", "pvc-b", 20.0, 10.0);
        playground["requested"] = json!("20Gi");
        let body = compare_volumes(&volumes_observation(vec![prod, playground]));
        assert_eq!(body["volumes"][0]["capacity_intent"]["verdict"], "match");
        assert_eq!(
            body["volumes"][0]["capacity_intent"]["desired_bytes"],
            40_i64 << 30
        );
        assert_eq!(
            body["volumes"][0]["capacity_intent"]["assignment"]["packet"],
            "b018a106-a324-4d7a-a2b3-755df63ff8a3"
        );
        assert_eq!(
            body["volumes"][0]["capacity_intent"]["assignment"]["step"],
            "0e8a8ae8-ce9b-48b0-bdf7-e06ea62bf13d"
        );
        assert_eq!(body["volumes"][0]["tight"], false);
        assert_eq!(body["volumes"][1]["capacity_intent"]["verdict"], "unknown");
    }

    #[test]
    fn pvc_capacity_intent_reports_exact_drift_and_missing_request_without_guessing() {
        let mut row = volume("boss", "pgdata-postgres-0", "pvc-a", 20.0, 10.0);
        row["requested"] = json!("20Gi");
        let body = compare_volumes(&volumes_observation(vec![row.clone()]));
        assert_eq!(body["volumes"][0]["capacity_intent"]["verdict"], "drift");
        assert_eq!(
            body["volumes"][0]["capacity_intent"]["requested_bytes"],
            20_i64 << 30
        );
        assert_eq!(
            body["findings"]["capacity_drift"][0]["id"],
            "boss/pgdata-postgres-0"
        );
        row.as_object_mut().unwrap().remove("requested");
        let body = compare_volumes(&volumes_observation(vec![row]));
        assert_eq!(body["volumes"][0]["capacity_intent"]["verdict"], "unknown");
        assert!(
            body["volumes"][0]["capacity_intent"]["reason"]
                .as_str()
                .unwrap()
                .contains("request")
        );
    }

    #[test]
    fn pvc_capacity_intent_missing_claim_is_visible_and_duplicates_never_match() {
        let body = compare_volumes(&volumes_observation(vec![]));
        assert_eq!(body["volumes"][0]["id"], "boss/pgdata-postgres-0");
        assert_eq!(body["volumes"][0]["capacity_intent"]["verdict"], "unknown");
        assert_eq!(body["volumes"][0]["tight"], Json::Null);
        let mut row = volume("boss", "pgdata-postgres-0", "pvc-a", 30.0, 20.0);
        row["requested"] = json!("30Gi");
        let body = compare_volumes(&volumes_observation(vec![row.clone(), row]));
        assert!(
            body["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["capacity_intent"]["verdict"] == "unknown")
        );
    }

    fn ids(body: &Json, field: &str) -> Vec<String> {
        body["findings"][field]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn standalone_declaration_drift_is_visible_without_a_mounted_filesystem() {
        let row = json!({
            "id":"boss/files", "namespace":"boss", "claim":"files",
            "capacity_bytes":null, "free_bytes":null, "unread":"not mounted",
            "pvc_capacity_bytes":40_i64 << 30,
            "standalone_declaration":{
                "namespace":"boss", "claim":"files", "bytes":20_i64 << 30,
                "file":"infra/cluster/manifests/boss.yaml", "line":245
            }
        });
        let body = compare_volumes(&volumes_observation(vec![row.clone()]));
        assert_eq!(ids(&body, "drift"), vec!["boss/files"]);
        assert_eq!(
            body["counts"]["drift"], 1,
            "the existing estate verdict must not render no drift"
        );
        assert_eq!(
            body["findings"]["drift"][0]["fields"]["storage_bytes"]["observed"],
            40_i64 << 30
        );
        assert_eq!(ids(&body, "disk_unmeasured"), vec!["boss/files"]);
        assert!(ids(&body, "disk_tight").is_empty());
        let mut equal = row.clone();
        equal["pvc_capacity_bytes"] = json!(20_i64 << 30);
        assert!(ids(&compare_volumes(&volumes_observation(vec![equal])), "drift").is_empty());
        let mut floor = row.clone();
        floor["standalone_declaration"]["storage_policy"] = json!("floor");
        assert!(ids(&compare_volumes(&volumes_observation(vec![floor])), "drift").is_empty());
        let mut other = row;
        other["standalone_declaration"]["namespace"] = json!("other");
        assert!(ids(&compare_volumes(&volumes_observation(vec![other])), "drift").is_empty());
    }

    #[test]
    fn a_volume_under_its_floor_is_disk_tight_naming_its_claim_volume_and_remedy() {
        let body = compare_volumes(&volumes_observation(vec![
            // Incident d3c0a67c's volume, expanded to 30 GiB by hand and
            // filling again: 5 GiB free is under 20% (6 GiB).
            volume(
                "boss",
                "pgdata-postgres-0",
                "pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56",
                30.0,
                5.0,
            ),
            // 10 GiB with 3.9 free: under the 4 GiB absolute floor.
            volume("boss-playground", "jsdata-nats-0", "pvc-b", 10.0, 3.9),
            // 10 GiB with 4.5 free: above both.
            volume("boss", "jsdata-nats-0", "pvc-c", 10.0, 4.5),
            // 1 GiB with 0.6 free: the absolute floor cannot exceed half a
            // small volume, or boss-auth would be tight on every reading.
            volume("boss", "boss-auth", "pvc-d", 1.0, 0.6),
            // 1 GiB with 0.4 free: under that half.
            volume("boss-playground", "boss-auth", "pvc-e", 1.0, 0.4),
        ]));
        assert_eq!(
            ids(&body, "disk_tight"),
            [
                "boss/pgdata-postgres-0",
                "boss-playground/jsdata-nats-0",
                "boss-playground/boss-auth"
            ],
            "{body}"
        );
        assert_eq!(body["counts"]["disk_tight"], 3, "{body}");
        let pg = &body["findings"]["disk_tight"][0];
        assert_eq!(pg["claim"], "pgdata-postgres-0", "{pg}");
        assert_eq!(pg["namespace"], "boss", "{pg}");
        assert_eq!(
            pg["volume"], "pvc-93e11a6e-6999-41a8-9df3-622f36b7ff56",
            "{pg}"
        );
        assert_eq!(pg["capacity_gib"], 30.0, "{pg}");
        assert_eq!(pg["free_gib"], 5.0, "{pg}");
        assert_eq!(pg["floor_gib"], 6.0, "{pg}");
        assert!(
            pg["remedy"]
                .as_str()
                .is_some_and(|r| r.contains("plan-an-instance-volume-expansion")
                    && r.contains("pgdata-postgres-0")
                    && !r.contains("no ops verb")),
            "the finding names the act that relieves it: {pg}"
        );
        assert!(
            pg.to_string().chars().count() <= 400,
            "the alarm quotes the entry cut at 400 characters, so all of it must fit: {pg}"
        );
        let evaluated: Vec<&str> = body[EVALUATED]["disk_tight"]
            .as_array()
            .map(|a| a.iter().filter_map(Json::as_str).collect())
            .unwrap_or_default();
        assert_eq!(evaluated.len(), 5, "every volume read was judged: {body}");
        assert!(
            body.get("host").is_none(),
            "one series for the scope: {body}"
        );
        // The whole reading rides the comparison, judged, for the page.
        let rows = body["volumes"].as_array().expect("volumes ride whole");
        assert_eq!(rows.len(), 5, "{body}");
        assert_eq!(rows[0]["tight"], true, "{body}");
        assert_eq!(rows[2]["tight"], false, "{body}");
        assert_eq!(rows[2]["floor_bytes"], 4 * (1_i64 << 30), "{body}");
    }

    #[test]
    fn a_volume_that_could_not_be_read_is_unread_never_fine() {
        let mut unread = volume("boss", "boss-files", "pvc-f", 20.0, 0.0);
        unread["capacity_bytes"] = Json::Null;
        unread["used_bytes"] = Json::Null;
        unread["free_bytes"] = Json::Null;
        unread["unread"] = json!(
            "no running pod on any node reports this claim's filesystem; \
             the kubelet stats of w-2 could not be read: connection refused"
        );
        let bare = json!({"id": "boss/boss-backups", "namespace": "boss", "claim": "boss-backups"});
        let body = compare_volumes(&volumes_observation(vec![
            volume("boss", "pgdata-postgres-0", "pvc-a", 30.0, 20.0),
            unread,
            bare,
        ]));
        assert!(ids(&body, "disk_tight").is_empty(), "{body}");
        assert_eq!(
            ids(&body, "disk_unmeasured"),
            ["boss/boss-files", "boss/boss-backups"],
            "{body}"
        );
        assert_eq!(body["counts"]["disk_unmeasured"], 2, "{body}");
        let states: Vec<&str> = body["findings"]["disk_unmeasured"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v["state"].as_str()).collect())
            .unwrap_or_default();
        assert!(states[0].contains("connection refused"), "verbatim: {body}");
        assert!(
            states[1].contains("no capacity or free figure"),
            "a row with no figures and no reason says so: {body}"
        );
        let evaluated = body[EVALUATED]["disk_tight"].to_string();
        assert!(
            !evaluated.contains("boss-files") && !evaluated.contains("boss-backups"),
            "an unread volume was not judged, so its absence from disk_tight is no evidence: {body}"
        );
        let rows = body["volumes"].as_array().expect("volumes ride whole");
        assert!(
            rows[1]["tight"].is_null() && rows[1]["unread"].as_str().is_some(),
            "the page must say unread, never fine: {body}"
        );
    }

    #[tokio::test]
    async fn an_instance_volumes_reading_is_compared_not_an_unknown_scope() {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("volumes");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));
        handler
            .invoke(
                &[],
                &firing(volumes_observation(vec![volume(
                    "boss",
                    "pgdata-postgres-0",
                    "pvc-a",
                    30.0,
                    2.0,
                )])),
            )
            .await
            .expect("the record takes the comparison");
        let recorded = record.recorded.lock().expect("recorded lock").clone();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let body = &recorded[0];
        assert_eq!(body["scope"], VOLUMES_SCOPE, "{body}");
        assert!(body["findings"].get("unknown_scope").is_none(), "{body}");
        assert_eq!(
            ids(body, "disk_tight"),
            ["boss/pgdata-postgres-0"],
            "{body}"
        );
    }

    #[tokio::test]
    async fn pvc_capacity_intent_recording_and_replay_keep_exact_values_provenance_and_observation_time()
     {
        let (record, base) = StubRecord::start().await;
        let dir = SpoolDir::new("volume-intent-replay");
        let handler = EstateCompare::with_spool(&base, Spool::at(&dir.0, 10));
        let mut row = volume("boss", "pgdata-postgres-0", "pvc-a", 29.362, 20.0);
        row["requested"] = json!("20Gi");
        let mut observation = volumes_observation(vec![row]);
        observation["observed_at"] = json!("2026-10-03T00:00:00Z");
        let original = firing(observation);
        record.set_down(true);
        assert!(handler.invoke(&[], &original).await.is_err());
        assert!(handler.invoke(&[], &original).await.is_err());
        assert_eq!(handler.spool.waiting(), 1);
        record.set_down(false);
        handler
            .invoke(&[], &firing(volumes_observation(vec![])))
            .await
            .unwrap();
        assert_eq!(handler.spool.waiting(), 0);
        let recorded = record.recorded.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        let replayed = &recorded[1];
        assert_eq!(replayed["observed_at"], "2026-10-03T00:00:00Z");
        assert_eq!(replayed["observer"], "boss-estate-observe-volumes");
        assert_eq!(
            replayed["volumes"][0]["capacity_intent"]["verdict"],
            "drift"
        );
        assert_eq!(
            replayed["volumes"][0]["capacity_intent"]["requested_bytes"],
            20_i64 << 30
        );
        assert_eq!(
            replayed["volumes"][0]["capacity_intent"]["assignment"]["packet"],
            "b018a106-a324-4d7a-a2b3-755df63ff8a3"
        );
        assert_eq!(replayed["volumes"][0]["tight"], false);
    }
}

/// The memory-error comparison (backlog a954fcb4).
#[cfg(test)]
mod memory_tests {
    use super::*;

    fn node(id: &str, ce: u64, ue: u64, modules: Json) -> Json {
        json!({"id": id, "corrected": ce, "uncorrected": ue, "modules": modules})
    }

    #[test]
    fn each_kind_of_error_is_its_own_finding_naming_node_module_and_count() {
        let c = compare_memory(&json!({
        "scope": MEMORY_SCOPE, "window_minutes": 60, "nodes": [
            node("w-3", 41, 2, json!([
                {"module": "DIMM_B1", "corrected": 1, "uncorrected": 2},
                {"module": "DIMM_A1", "corrected": 40, "uncorrected": 0}])),
            node("cp-1", 0, 0, json!([])),
        ]}));
        assert_eq!(
            c["findings"]["memory_corrected"],
            json!([{"id": "w-3", "count": 41, "window_minutes": 60,
                    "modules": ["DIMM_A1: 40", "DIMM_B1: 1"]}])
        );
        assert_eq!(
            c["findings"]["memory_uncorrected"],
            json!([{"id": "w-3", "count": 2, "window_minutes": 60, "modules": ["DIMM_B1: 2"]}])
        );
        for class in ["memory_corrected", "memory_uncorrected"] {
            assert_eq!(c[EVALUATED][class], json!(["w-3", "cp-1"]), "{c}");
        }
    }

    #[test]
    fn an_unread_node_is_unmeasured_and_evaluated_for_neither_class() {
        let c = compare_memory(&json!({"scope": MEMORY_SCOPE, "nodes": [
            {"id": "w-3", "corrected": null, "uncorrected": null, "unread": "connection refused"},
            {"id": "w-4", "uncorrected": null},
        ]}));
        assert_eq!(c["findings"]["memory_uncorrected_unmeasured"], json!([]));
        assert_eq!(c["counts"]["nodes"], 2);
        assert_eq!(
            c["findings"]["memory_unmeasured"][0]["state"],
            "connection refused"
        );
        assert_eq!(c["findings"]["memory_unmeasured"][1]["id"], "w-4", "{c}");
        for class in ["memory_corrected", "memory_uncorrected"] {
            assert_eq!(c["findings"][class], json!([]), "{c}");
            assert_eq!(c[EVALUATED][class], json!([]), "{c}");
        }
    }

    /// A short log that holds one kind of error says nothing of the other,
    /// so three such readings cannot clear the other's alarm.
    #[test]
    fn a_kind_with_no_count_is_not_evaluated_whatever_the_other_shows() {
        let short = "its kernel log reaches back only to 19:30";
        let c = compare_memory(&json!({"scope": MEMORY_SCOPE, "nodes": [
            {"id": "w-3", "corrected": 4, "uncorrected": null, "unread": short},
            {"id": "w-4", "corrected": null, "uncorrected": 1, "unread": short},
        ]}));
        assert_eq!(c["findings"]["memory_corrected"][0]["id"], "w-3", "{c}");
        assert_eq!(c["findings"]["memory_uncorrected"][0]["id"], "w-4", "{c}");
        assert_eq!(c[EVALUATED]["memory_corrected"], json!(["w-3"]), "{c}");
        assert_eq!(c[EVALUATED]["memory_uncorrected"], json!(["w-4"]), "{c}");
        for (class, id) in [
            ("memory_uncorrected_unmeasured", "w-3"),
            ("memory_unmeasured", "w-4"),
        ] {
            assert_eq!(
                c["findings"][class],
                json!([{"id": id, "state": short}]),
                "{c}"
            );
        }
    }

    /// The alarm cuts the entry at 400 characters; the longest one fits.
    #[test]
    fn the_longest_finding_reaches_the_alarm_whole() {
        let modules: Vec<Json> = (0..16)
            .map(|i| json!({"module": format!("{i:02}{}", "x".repeat(118)), "corrected": 99_999}))
            .collect();
        let c = compare_memory(&json!({"scope": MEMORY_SCOPE, "window_minutes": 60,
            "nodes": [node("a-long-node-name", 1_599_984, 0, json!(modules))]}));
        let entry = c["findings"]["memory_corrected"][0].to_string();
        assert!(entry.chars().count() <= 400, "{} {entry}", entry.len());
    }
}
