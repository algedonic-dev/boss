//! `boss gate <branch>` — launching a gate is one verb, not seven steps.
//!
//! WHY THIS EXISTS (filed 51ca3405). Launching a gate by hand was:
//! write the gate-run packet JSON, POST it, `sed` three placeholders
//! into the runner manifest, split the Job document out of the
//! multi-doc YAML because it uses `generateName` and cannot be
//! `apply`-ed, delete the previous Job, create the new one, then
//! hand-roll a watcher. None of that is judgement; it is the same
//! sequence every time, and on 2026-08-26 it was performed nine times
//! in one afternoon.
//!
//! The tell that it should be a verb is not that it is tedious. It is
//! that doing it CORRECTLY by hand still produces orphans: two open
//! gate-run packets (1fcad667, 2267121b) exist against the same branch
//! because a run died and the single-use packet discipline meant filing
//! a fresh one. Only something that owns the packet's lifecycle can
//! avoid that, which is why this reuses an open packet for the same
//! branch and sha instead of filing a duplicate.
//!
//! ON CONCURRENCY. Gates run in PARALLEL since packet 28de3845: the
//! runner's workspace is a per-run emptyDir (seeded warm from the old
//! PVC, which survives as the seed + crate cache), so two gates cannot
//! see each other's tree and the 2026-08-24 crossed-receipts incident
//! is structurally impossible — proven shape: on 2026-08-26 six
//! emptyDir gates ran side by side and produced six correct
//! independent receipts. The old one-gate-per-shared-workspace refusal
//! (and the volumeattachment detach guard that served it) died in the
//! same car that made dying safe; the isolation contract is pinned by
//! boss-testing's gate_runner_parallel_workspace tests rather than
//! re-derived from the rendered manifest here.
//!
//! What remains bounded is the NODE, not correctness. Five parallel
//! gates put w-1 at 65% I/O pressure with CPU pressure at 0.00 and
//! stretched a 35-minute gate to 93 minutes — so this verb counts live
//! gate Jobs and holds at the gates station's bays, the sum of its
//! gate_hosts (design f0a10a23 D1), with [`DEFAULT_MAX_CONCURRENT`] the
//! fallback when the row cannot be read. The count is best-effort against a race
//! (two verbs counting at once can both see N-1), which is acceptable
//! now that over-admission costs minutes, not verdicts; the scheduler's
//! ephemeral-storage accounting is the hard backstop on the disk.
//!
//! ON THE BOUND: IT QUEUES, AND A REFUSAL FILES NOTHING (fd217c65).
//! Measured 2026-09-08: 24 green gates, 6 red — and 21 launches refused
//! at the bound. Each refusal had ALREADY filed its gate-run packet, so
//! it closed the packet with the only terminal the protocol offers a run
//! that produced no verdict: `lost`, whose label is "Gate lost
//! (environment died)". Nothing died; the node was busy. Twenty-one
//! phantom runs polluted the day's history and the yard's counts, and
//! five builders each hand-rolled a five-minute retry loop — two
//! collided on a shared script, and one outlived the session that made
//! it and re-gated an already-green branch into a twin car.
//!
//! Both halves are fixed here, and they are the same fix seen twice: a
//! station holds, it does not drop. [`admission`] decides Launch / Queue
//! / Refuse from observations taken BEFORE any packet exists, so a
//! refusal files nothing; and at the bound a `--wait` caller takes a
//! place in line ([`QUEUED_AT`]) that this process holds by heartbeat
//! until a slot frees, oldest first. The launcher is this verb, not the
//! conductor and not a dispatcher rule: creating a gate Job needs the
//! Kubernetes credential and the runner manifest, and the conductor
//! holds neither by design (`infra/cluster/manifests/boss-conductor.yaml`
//! — "RBAC: NONE"). "A slot is free" is also a CLUSTER fact that no BOSS
//! event announces — a gate Job can die without reporting — so an
//! event-driven launcher would stall the line permanently on exactly the
//! failure the queue exists to survive, where a poll re-derives it every
//! time. And a place held by a live process cannot outlive its
//! session, which is the second defect above, structurally.
//!
//! AND THE PRICE OF THAT CHOICE: A QUEUED RUN IS ONLY AS ALIVE AS ITS
//! WAITER (76d41004). The place expiring is the design working; the
//! PACKET outliving it is not. Measured 2026-09-10 22:41–22:51Z: a
//! `--wait` process was killed for memory while its run was queued, and
//! the open gate-run sat with no Job, no holder, and nothing that would
//! ever launch it — for ten minutes, and indefinitely if nobody looked,
//! rendered the whole time as a run patiently waiting its turn. That is
//! exactly what the `!wait` refusal above exists to prevent, reached by
//! any interruption of the client. Contrast 464309ee: a waiter killed
//! AFTER the launch costs nothing, because the `--park-*` intent is on
//! the packet where the dispatcher can read it. Intent recorded outside
//! the process survives; intent that IS the process does not.
//!
//! [`abandoned_places`] makes the strand a named, purely SoR-computable
//! fact (`boss orient` reports it), which turns an indefinite silence
//! into a line within [`QUEUE_PLACE_TTL_SECS`]. What it deliberately
//! does NOT do is relaunch. A resident launcher needs three things this
//! car cannot put in place: a Kubernetes credential for whatever process
//! holds it (the two arguments above still stand — and an unsupervised
//! launcher makes them sharper, not softer); a re-validation of the
//! branch at launch time, since an adopted place may have landed or
//! grown a green twin since it was taken; and, above all, an ATOMIC
//! claim on the packet. Today's exclusion is a cluster read
//! (`live_gate_for_packet`) plus clear-then-create, which is adequate
//! for one process launching its own place and NOT adequate for two
//! unsynchronised launchers — two Jobs for one packet is a worse failure
//! than the strand, because it crosses receipts. The existing primitive
//! with the right shape is the cadence loop's firing claim (a firing id
//! that is a pure function of its inputs, deduped by a primary key), so
//! a launcher should claim `(packet, window)` there rather than invent a
//! lock. Adoption by another WAITER is not the fix either: in the
//! measured incident the dead waiter was the only one in line.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::identity;
use crate::sor_client::{all_open_cars, api, api_at, jobs_base, stamp};
use boss_jobs::gate_admission;
// The ONE rows helper (backlog 7b7e0529): a body that is not a list
// refuses rather than reading as an empty yard. See `train::rows`.
use crate::train::rows;
mod contact;
mod marked_children;
pub(crate) mod measurement;
pub(crate) mod node_binding;
mod reservation;
pub(crate) use reservation::abort::{effect as abort_effect, run as abort_hung};
pub(crate) mod trial_arm;
mod workflow_scope;
pub(crate) use contact::lost_contact_exit;
pub(crate) use reservation::bay::NoGateBay;
/// The one reading of "the cluster ended this gate Job" (backlog db6bdb4f):
/// the bay frees on it and the conductor's recorder reads a Job finished on it.
pub(crate) use reservation::bay::{job_live, terminal_condition};
pub(crate) use reservation::gate_executor;
/// A car gate's age bound (backlog 7c2ad89b), read by orient's marker and
/// the dock's re-gate count; it lives with the line's order it decides.
pub(crate) use reservation::line_order::{GateQueueAge, gate_queue_age, past_the_bound};

/// PURE: whether a launch error is the bay reservation's refusal — the
/// bound reached at the moment of the create, a place in the line rather
/// than a fault (backlog ac8d3157).
pub(crate) fn no_gate_bay(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.downcast_ref::<NoGateBay>().is_some())
}

pub(crate) async fn guard_conductor_settlement(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    packet: &str,
    namespace: &str,
    receipt: &Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    reservation::guard_settlement_for_conductor(http, jobs, packet, namespace, receipt, now).await
}

pub(crate) async fn supervise_queue(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    checkout: &Path,
    manifest: &Path,
    namespace: &str,
    max: usize,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    match reservation::supervise_for_conductor(http, jobs, checkout, manifest, namespace, max, now)
        .await
    {
        Ok(observation) => observation,
        Err(error) => json!({"contract_version":1,"state":"unknown","reason":format!("{error:#}"),
            "observed_at":now,"source_build":crate::built_from::built_from()}),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlledLaunch {
    Started,
    Queued,
}

pub(crate) use reservation::line_order::queued_train;

/// The guarded conductor sender. It can submit a train request to the
/// resident when the bay check confirms that nothing can be sent yet.
pub(crate) async fn launch_controlled(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    packet: &str,
    namespace: &str,
    head: &str,
    mode: &str,
    manifest: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ControlledLaunch> {
    reservation::launch_for_conductor(http, jobs, packet, namespace, head, mode, manifest, now)
        .await
}

/// The conductor's own request for a place in the durable gate line: the
/// submission `boss gate` makes, for a gate the dock files (backlog
/// 09530543). Nothing is sent to the cluster; the resident supervisor
/// launches it in its turn.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn queue_controlled(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    packet: &str,
    namespace: &str,
    head: &str,
    mode: &str,
    manifest: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    reservation::queue_for_conductor(http, jobs, packet, namespace, head, mode, manifest, now).await
}

/// The car gate's side of the train-gate reuse comparison (backlog
/// bbc13a4e): the exact request bytes a gate-run's launch intent names,
/// verified against its sha256 and size.
pub(crate) async fn retained_launch_request(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    intent: &Value,
) -> Result<Vec<u8>> {
    reservation::retained_request_for_conductor(http, jobs, intent).await
}

/// The train gate's side: the request [`launch_controlled`] would submit
/// for this manifest and head, rendered by the same native path and never
/// sent.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn preview_launch_request(
    http: &crate::machine_http::MachineClient,
    jobs: &str,
    packet: &str,
    namespace: &str,
    branch: &str,
    head: &str,
    mode: &str,
    manifest: &str,
) -> Result<Vec<u8>> {
    reservation::preview_request_for_conductor(
        http, jobs, packet, namespace, branch, head, mode, manifest,
    )
    .await
}

/// The COMPILED fallback for how many gates run at once — the last
/// resort when the `gates` station cannot be read. It is not the source:
/// the bound is the `bays` of the `gates` equipment station, which the
/// seed loader derives as the sum of its `gate_hosts` rows' bays
/// (`infra/platform/stations/gates.toml`, design f0a10a23 D1), and this
/// verb fetches it the same way the conductor does — so the number an
/// operator tunes is a host row's `bays`, and raising the bound is a
/// station version bump, not a code car. This constant survives only so a gate
/// can still run when the registry is unreachable.
///
/// It IS the one compiled fallback, not a copy of it (CLAUDE.md §9a —
/// collapsed rather than pinned, twice): until 2026-09-30 this was a
/// second literal `4` held to nothing (backlog 461159e7), and until
/// 2026-11-03 it was the delivery policy's constant, held by a
/// cross-crate pin to the yard's (item 0a78f8f8). Both are now
/// `boss_jobs::stations::COMPILED_GATE_BAYS`, pinned to the gates row.
const DEFAULT_MAX_CONCURRENT: usize = boss_jobs::stations::COMPILED_GATE_BAYS as usize;

/// The placeholders the runner manifest carries.
const BRANCH_PLACEHOLDER: &str = "$GATE_BRANCH";
const PACKET_PLACEHOLDER: &str = "$GATE_RUN_JOB_ID";
const MODE_PLACEHOLDER: &str = "$GATE_MODE";
/// The branch, sanitized to DNS-label characters, so concurrent Jobs
/// are tellable apart: `gate-$GATE_NAME_HINT-<rand>`. Derived from the
/// branch by [`name_hint`] — never passed in.
const HINT_PLACEHOLDER: &str = "$GATE_NAME_HINT";

/// Every `$GATE_*` token the manifest mentions, longest form intact.
///
/// Hand-rolled rather than a regex because boss-cli does not carry one
/// and this is a five-line scan: find the sigil, take the run of
/// identifier characters after it. Taking the WHOLE run is the point —
/// it is what distinguishes `$GATE_MODE_OVERRIDE` from `$GATE_MODE`.
fn gate_tokens(manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = manifest.as_bytes();
    let mut i = 0;
    while let Some(pos) = manifest[i..].find("$GATE_") {
        let start = i + pos;
        let mut end = start + 1; // past the '$'
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        out.push(manifest[start..end].to_string());
        i = end;
    }
    out.sort();
    out.dedup();
    out
}

/// Does this rendered Job mount a PersistentVolumeClaim at
/// /gate-target — the PRE-PARALLEL manifest shape?
///
/// The shipped manifest's workspace is a per-run emptyDir (the seed
/// PVC mounts at /gate-seed), so a bare `contains("persistentVolumeClaim")`
/// stopped meaning "shared workspace" the day the seed shipped. But a
/// stale checkout, or `--manifest`, can still render the OLD shape
/// whose /gate-target IS the shared PVC — and for that shape the old
/// law still holds absolutely: two gates on one workspace disk cross
/// their receipts (2026-08-24; all three results discarded). So the
/// discriminator is the MOUNT, not the volume list: which volume backs
/// /gate-target, and is that volume a claim.
///
/// Reads both the inline mount style the manifests actually use
/// (`- {name: x, mountPath: /gate-target}`) and block-style entries —
/// a parser proven only against one spelling answers None against the
/// other and the guard silently never engages (da260655's shape).
///
/// A claim is per-run again when the mount carries a per-pod
/// `subPathExpr` (`runs/$(POD_NAME)`): since backlog 52ea56ac the
/// workspace is the pod's own directory of the gate claim on w-1's
/// second NVMe, because it must share the seed's filesystem for the
/// seeding copy to stay a reflink. A constant `subPath` is still one
/// directory every gate shares, and still serializes.
pub(crate) fn pvc_backed_workspace(job_yaml: &str) -> bool {
    let mount_is_gate_target = |line: &str| {
        line.split("mountPath:").nth(1).is_some_and(|rest| {
            rest.trim_start()
                .trim_end_matches('}')
                .split([',', ' '])
                .next()
                == Some("/gate-target")
        })
    };
    let per_pod = |text: &str| {
        text.split("subPathExpr:").nth(1).is_some_and(|rest| {
            rest.split([',', '}', '\n'])
                .next()
                .is_some_and(|v| v.contains("$("))
        })
    };
    // Which volume is mounted at /gate-target, and is it mounted per pod?
    let lines: Vec<&str> = job_yaml.lines().collect();
    let mut current_entry: Option<String> = None;
    let mut workspace: Option<String> = None;
    let mut workspace_per_pod = false;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("- name:") {
            current_entry = Some(rest.trim().to_string());
        }
        if t.contains("mountPath:") && mount_is_gate_target(t) {
            if t.contains("name:") {
                // Inline `- {name: x, mountPath: /gate-target, ...}`.
                workspace = t
                    .split("name:")
                    .nth(1)
                    .and_then(|a| a.trim_start().split([',', '}']).next())
                    .map(|s| s.trim().to_string());
                workspace_per_pod = per_pod(t);
            } else {
                // Block style: the entry opened by the last `- name:`,
                // whose keys run until the next list item.
                workspace = current_entry.clone();
                let indent = line.len() - t.len();
                workspace_per_pod = lines[i + 1..]
                    .iter()
                    .take_while(|l| {
                        let lt = l.trim_start();
                        !lt.is_empty() && l.len() - lt.len() == indent && !lt.starts_with("- ")
                    })
                    .any(|l| per_pod(l.trim_start()));
            }
        }
    }
    let Some(ws) = workspace else {
        return false;
    };
    if workspace_per_pod {
        return false;
    }
    // Is that volume claim-backed?
    let mut in_entry = false;
    for line in job_yaml.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("- name:") {
            in_entry = rest.trim() == ws;
            continue;
        }
        if in_entry && t.starts_with("persistentVolumeClaim") {
            return true;
        }
    }
    false
}

/// The branch, ground down to what a Kubernetes name/label value may
/// carry: lowercase alphanumerics and single dashes, at most 20 chars,
/// never starting or ending on a dash. `feat/gates-run-in-parallel`
/// becomes `feat-gates-run-in-pa`; a branch with no usable characters
/// falls back to `branch` rather than rendering an invalid manifest.
///
/// WHY: concurrent Jobs used to be `gate-8kx2p`, `gate-w6x6b` — a
/// refusal or a status line naming three of those names nothing. The
/// hint rides in `generateName: gate-<hint>-` (the API server still
/// appends its random suffix, which keeps names fresh) and in the
/// `boss.dev/branch` label.
pub(crate) fn name_hint(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(20);
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "branch".to_string()
    } else {
        out
    }
}

/// Where the gate capacity is read: every version of the `gates`
/// equipment station, of which the ACTIVE one carries the bays (item
/// 0a78f8f8). The lineage route rather than the queue, because the bays
/// are a fact about the row and the queue evaluates every open packet.
pub(crate) fn gates_versions_path() -> String {
    format!(
        "/api/stations/{}/versions",
        boss_jobs::stations::GATES_STATION
    )
}

/// PURE: the active row out of a station's lineage — the bare array
/// `GET /api/stations/{name}/versions` answers, or `{data: [...]}` —
/// or `None` when no version is active.
pub(crate) fn active_station_row(versions: &Value) -> Option<&Value> {
    versions
        .get("data")
        .unwrap_or(versions)
        .as_array()?
        .iter()
        .find(|row| row.get("status").and_then(Value::as_str) == Some("active"))
}

/// PURE: an equipment row's `bays` as a positive count, or `None`.
pub(crate) fn bays_of(row: &Value) -> Option<usize> {
    row.get("bays")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
}

/// The station leg of the source chain: the `bays` of the active
/// `gates` equipment station, or the compiled fallback when the registry
/// is unreachable, holds no active row, or a row without usable bays.
///
/// NEVER FAILS — a read that cannot answer must not stop a gate,
/// exactly as the conductor's `resolve_from` falls back rather than
/// wedging every train. A degraded read is warned about (one line) so
/// "the bound looks wrong" has a trail, then the compiled default
/// carries the gate.
async fn station_max_concurrent(http: &crate::machine_http::MachineClient) -> usize {
    let fetched = api(http, reqwest::Method::GET, &gates_versions_path(), None).await;
    let versions = match fetched {
        Ok(Some(v)) if !v.is_null() => v,
        // No row, a null answer, or an unreachable registry: the
        // compiled default is the honest fallback, and it says so — with
        // the env override gone this is the one path where the bound is
        // not the row's (review 160015ba F5).
        other => {
            let why = match other {
                Err(e) => format!("the registry could not be read ({e:#})"),
                _ => "the registry answered no gates station".to_string(),
            };
            eprintln!("boss gate: {why} — using the compiled bound of {DEFAULT_MAX_CONCURRENT}");
            return DEFAULT_MAX_CONCURRENT;
        }
    };
    match active_station_row(&versions).and_then(bays_of) {
        Some(bays) => bays,
        None => {
            eprintln!(
                "boss gate: the gates station has no active row with usable bays — \
                 using the compiled bound of {DEFAULT_MAX_CONCURRENT}"
            );
            DEFAULT_MAX_CONCURRENT
        }
    }
}

/// The concurrency bound in force: the gates station's bays (the sum of
/// its gate_hosts, design f0a10a23 D1) > compiled fallback. The env
/// override BOSS_GATE_MAX_CONCURRENT that once sat in front of both is
/// deleted (backlog 33fbff95): a number an env var can change is a
/// second home for the bound that no reader of the row can see.
pub(crate) async fn max_concurrent(http: &crate::machine_http::MachineClient) -> usize {
    station_max_concurrent(http).await
}

/// Who is asking the bound for a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Requester {
    /// A PR car's gate, filed by `boss gate` — as many as builders send.
    Car,
    /// A train's gate, filed by the conductor — REQUIRED for the CI
    /// verdict since design 128b5496, one per train, 2–10 min on a
    /// warm target.
    Train,
    /// Main's unscoped full gate, filed by the conductor after a
    /// converge (backlog 77596188). Its place is decided by
    /// `boss_jobs::full_gate_on_main::launch`. It runs in full.
    MainFull,
}

impl Requester {
    /// The gate mode this requester's launch runs: `--auto` for a car's
    /// and a train's gate, and the empty mode — a full gate, as
    /// `normalize_mode` spells it — for main's.
    pub(crate) const fn mode(self) -> &'static str {
        match self {
            Requester::Car | Requester::Train => "--auto",
            Requester::MainFull => "",
        }
    }
}

/// THE ONE DEFINITION OF ADMISSION AT THE GATE BOUND. `live` is the
/// count of running gate Jobs, whoever filed them; `max` is the `gates`
/// equipment station's `bays`, and
/// it is the TOTAL — trains included, nothing ever admitted at it
/// (design 1e787fc2, backlog 0f4224bc). `ahead` is the claims standing
/// in front of a car: waiting trains ([`trains_waiting`]), then the
/// dock's re-gates ([`dock_waiting`]), then the builder places before
/// it in line.
///
/// Until 2026-10-10 a train was admitted AT the bound, the bound+1th
/// Job, because a train held to the cars' test starved: on 2026-09-18
/// (backlog 48f7aba1) car gates refilled the bays between conductor
/// passes and train ccd8b08e sat two hours at CI. Composed with the
/// bound rising to four, that overage put a fifth runner on the
/// measured I/O cliff (65% pressure, a ~35-minute gate taking ~93,
/// 2026-08-26) twice on 2026-09-28, and a 7-minute train gate took 24+.
/// The starvation was never the shared bound — it was the train having
/// no PLACE. So the train is first in line instead: nothing stands
/// ahead of it, and every car counts a waiting train ahead of itself,
/// so the bay that frees while a train waits stays free for it (for
/// at most one conductor pass, about a minute). No reserved train bay:
/// it would idle about three quarters of the time.
pub(crate) const fn admits(live: usize, ahead: usize, max: usize, who: Requester) -> bool {
    match who {
        Requester::Car | Requester::MainFull => live + ahead < max,
        Requester::Train => live < max,
    }
}

pub(crate) fn main_gate_history_path() -> String {
    use boss_jobs::full_gate_on_main as full;
    let filter = json!({"branch": full::BRANCH}).to_string();
    let encoded = percent_encoding::utf8_percent_encode(&filter, crate::job::QUERY_VALUE);
    format!(
        "/api/jobs?kind=gate-run&full=true&limit={}&metadata={encoded}",
        full::PAGE
    )
}

pub(crate) fn arrived_train_history_path() -> String {
    let filter = json!({"outcome": "arrived"}).to_string();
    let encoded = percent_encoding::utf8_percent_encode(&filter, crate::job::QUERY_VALUE);
    format!(
        "/api/jobs?kind=pr-train&status=closed&full=true&limit={}&metadata={encoded}",
        boss_jobs::full_gate_on_main::ARRIVALS_PAGE,
    )
}

pub(crate) fn gate_priority_rows(body: Option<Value>, limit: usize) -> Result<Vec<Value>> {
    let total = body
        .as_ref()
        .and_then(|body| body["total"].as_u64())
        .context("gate priority history has no declared total")?;
    let rows = rows(body)?;
    if rows.len() as u64 != total.min(limit as u64) {
        bail!("gate priority history did not carry its declared window");
    }
    Ok(rows)
}

/// Read the overdue claim for a non-train launcher. Both lists carry
/// positive gate and merge observations. A failed read cannot prove the
/// place is free.
pub(crate) async fn overdue_main_now(
    http: &crate::machine_http::MachineClient,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Option<boss_jobs::full_gate_on_main::Overdue>> {
    use boss_jobs::full_gate_on_main as full;
    let mains = main_gate_history_path();
    let arrivals = arrived_train_history_path();
    let (mains, arrivals, open) = tokio::try_join!(
        api(http, reqwest::Method::GET, &mains, None),
        api(http, reqwest::Method::GET, &arrivals, None),
        crate::train::list_all_pages(|offset| async move {
            api(
                http,
                reqwest::Method::GET,
                &format!(
                    "/api/jobs?kind=pr-train&status=open&full=true&limit={}&offset={offset}",
                    crate::train::PAGE_LIMIT,
                ),
                None,
            )
            .await
        }),
    )
    .context("reading main's full-gate priority")?;
    let gates = gate_priority_rows(mains, full::PAGE)?;
    let mut trains = gate_priority_rows(arrivals, full::ARRIVALS_PAGE)?;
    trains.extend(open);
    Ok(full::overdue(&gates, &trains, now))
}

/// PURE: the open trains CLAIMING a gate bay, by title, alive or not —
/// each claims the FIRST place in the gate line (design 1e787fc2). The
/// claim is read off the system of record, never the conductor's
/// memory: a train the conductor found at the gate bound — or whose gate
/// ended without a usable verdict and is owed a relaunch, which keeps the
/// place it had — carries `train_gate_bound_wait` and no `train_gate_run`.
/// The conductor clears it the pass the gate is filed, the pass a launch
/// exhausts its launch retries, and the pass the train's ci step is judged
/// (a judged train launches no gate; review e536d148). A blank claim is
/// no claim. A train held for an unreadable gate census keeps its place;
/// one held structurally — a census that disagrees with its history,
/// which no freed bay resolves — never writes one (backlog a867ff42).
///
/// ONLY AN EXPLICIT PLACE COUNTS (backlogs 82071657, 812a6ed8). A retryable
/// unfiled fault keeps that place inside the existing launch budget;
/// exhaustion gives it up. The claim was read off
/// `train_gate_wait_reason` until 2026-10-10, which the conductor writes
/// on EVERY launch error — no kubectl, RBAC, a manifest that does not
/// render — so a train that could not use a bay held one from every
/// builder, under a message blaming a waiting train for the real fault.
///
/// ONE PLACE PER TRAIN (backlog 279a388e, af5a7cdb L2; design 942dc0ac Q4
/// phase 1). `gate_runs` are the open gate-runs the caller read. A train
/// whose ORIGINAL is among them — marked for it (`train_gate::packet_marks`)
/// and not retired by a relaunch (`train_gate_refusals`), the attempt the
/// conductor's recovery arm binds — already stands in the line as that
/// packet's native reservation, which the live census counts. Its metadata
/// is not a second place. Until 2026-11-15 a binding merge that failed after
/// the gate was filed and created left the train first in line ahead of
/// every car for one reconcile interval while its own gate Job was counted
/// live.
pub(crate) fn trains_claiming(trains: &[Value], gate_runs: &[Value]) -> Vec<String> {
    trains
        .iter()
        .filter(|t| claims_a_place(t, gate_runs))
        .map(train_queue_name)
        .collect()
}

fn train_queue_name(train: &Value) -> String {
    let title = train["title"].as_str().unwrap_or_default();
    let id = train["id"].as_str().unwrap_or_default();
    if title.is_empty() {
        format!("train {}", id.get(..8).unwrap_or(id))
    } else {
        title.to_string()
    }
}

/// PURE: the one predicate [`trains_claiming`] counts — an explicit unfiled
/// place, and no filed original standing for it.
fn claims_a_place(train: &Value, gate_runs: &[Value]) -> bool {
    let text = |k: &str| {
        train
            .pointer(&format!("/metadata/{k}"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    text(crate::train_gate::KEY_BOUND_WAIT)
        && !text(crate::train_gate::KEY_RUN)
        && !has_a_filed_original(train, gate_runs)
}

/// PURE: is an open gate-run in `gate_runs` this train's unretired
/// original? Read the way `launch_train_gate` recovers one: the packet's
/// own `train` and `train_gate` marks, less every `gate_run` the train's
/// refusal history retired.
fn has_a_filed_original(train: &Value, gate_runs: &[Value]) -> bool {
    let Some(id) = train
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let retired: Vec<&str> = train
        .pointer(&format!("/metadata/{}", crate::train_gate::KEY_REFUSALS))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("gate_run").and_then(Value::as_str))
        .collect();
    gate_runs.iter().any(|run| {
        let md = |k: &str| run.pointer(&format!("/metadata/{k}"));
        md("train").and_then(Value::as_str) == Some(id)
            && md("train_gate").and_then(Value::as_bool) == Some(true)
            && run
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|r| !r.is_empty() && !retired.contains(&r))
    })
}

/// The cadence rule whose pass retries a waiting train's gate — the one
/// process that will ever launch it, so the one whose last firing says
/// whether a train's claim is still held.
pub(crate) const TRAIN_RECONCILE_RULE: &str = "train-reconcile";

/// PURE: the trains whose claim stands ahead of every car, given the
/// reconcile rule's last firing — the dock's liveness ([`dock_waiting`]),
/// for the claim ahead of it. `Err` names why the claims are NOT counted.
///
/// A CLAIM LIVES WITH ITS CONDUCTOR (backlog 82071657). Until 2026-10-10
/// a train's claim counted for as long as the row did: a conductor
/// stopped while a train waited left every builder one bay short for
/// good, and at a bound of one, or with two such trains, no builder gate
/// launched at all — while the refusal said the train went first though
/// nothing would ever launch it. A stopped conductor stops firing, so its
/// trains' claims stop counting within the same TTL as the dock's.
///
/// The liveness is coarser than the conductor, and a LAPSE IS NOT A
/// STOPPED CONDUCTOR: a pass that gives up on the reconcile lock exits
/// non-zero, and one still in flight past the TTL reads as aged, so a
/// live conductor's claims can go uncounted for about one two-minute
/// window. Bounded and self-correcting — the next rc 0 firing restores
/// them, and the train's own admission never reads this.
pub(crate) fn trains_waiting(
    trains: &[Value],
    gate_runs: &[Value],
    reconcile: Option<&boss_jobs::cadence::LastFiring>,
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
) -> std::result::Result<Vec<String>, String> {
    let claiming = trains_claiming(trains, gate_runs);
    if claiming.is_empty() {
        return Ok(claiming);
    }
    let not_counted = format!("{} train claim(s) not counted", claiming.len());
    rule_keeps_claims(
        TRAIN_RECONCILE_RULE,
        "the trains' claims",
        reconcile,
        now,
        ttl_secs,
        &not_counted,
    )
    .map(|()| claiming)
}

/// PURE: whether `rule`'s last firing keeps the claims it owns alive —
/// fired inside `ttl_secs` with rc 0, or still in flight (rc none, the
/// cadence door's own reading, `LastFiring::rc`). `Err` says why not.
fn rule_keeps_claims(
    rule: &str,
    whose: &str,
    last: Option<&boss_jobs::cadence::LastFiring>,
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
    not_counted: &str,
) -> std::result::Result<(), String> {
    let Some(last) = last else {
        return Err(format!(
            "{rule} has no recorded firing, so nothing keeps {whose} current — {not_counted}"
        ));
    };
    let age = (now - last.fired_at).num_seconds();
    if age > ttl_secs {
        return Err(format!(
            "{rule} last fired {age}s ago, past the {ttl_secs}s a claim lives without it — \
             {not_counted}"
        ));
    }
    match last.rc {
        None | Some(0) => Ok(()),
        Some(rc) => Err(format!(
            "{rule}'s last firing ({}) exited {rc}, so it kept no claim current — {not_counted}",
            last.firing_id
        )),
    }
}

/// `rule`'s last firing, read now; `Ok(None)` when it has never fired.
async fn last_firing_now(
    http: &crate::machine_http::MachineClient,
    rule: &str,
) -> Result<Option<boss_jobs::cadence::LastFiring>> {
    let path = format!("/api/cadence/rules/{rule}/last-firing");
    api(http, reqwest::Method::GET, &path, None)
        .await
        .and_then(|v| match v {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value::<boss_jobs::cadence::LastFiring>(v)
                .map(Some)
                .context("parsing the last firing"),
        })
}

/// The waiting trains, read now. BEST-EFFORT, LOUDLY, exactly as the
/// dock's claims are ([`dock_waiting_now`]): a read that fails counts no
/// train ahead — a failed read never blocks a car forever — and the
/// `Err` says why for the caller to print. An open train's own gate-runs
/// distinguish a queued original from a bay that already has its Job.
pub(crate) async fn trains_waiting_now(
    http: &crate::machine_http::MachineClient,
    now: chrono::DateTime<chrono::Utc>,
) -> std::result::Result<Vec<String>, String> {
    let trains = api(
        http,
        reqwest::Method::GET,
        "/api/jobs?kind=pr-train&status=open&full=true&limit=100",
        None,
    )
    .await
    .and_then(rows)
    .map_err(|e| format!("could not read the open trains ({e:#}) — counting no train ahead"))?;
    let candidates: Vec<&str> = trains
        .iter()
        .filter(|t| {
            claims_a_place(t, &[])
                || crate::train::find_step(t, "ci", "CI verdict")
                    .is_some_and(|step| matches!(step["status"].as_str(), Some("ready" | "active")))
        })
        .filter_map(|t| t.get("id").and_then(Value::as_str))
        .collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    // Each candidate's own open gate-runs, so a train whose filed original
    // already holds a bay is not counted again (backlog 279a388e). Read
    // whole — a census, not a page — and only while some train claims.
    let mut gate_runs = Vec::new();
    for train in &candidates {
        let filter = json!({ "train": train }).to_string();
        let runs = crate::train::list_original_attempts(|offset| {
            let filter = &filter;
            async move {
                api(
                    http,
                    reqwest::Method::GET,
                    &format!(
                        "/api/jobs?kind=gate-run&status=open&full=true&limit={}&offset={offset}\
                         &metadata={}",
                        crate::train::PAGE_LIMIT,
                        percent_encoding::utf8_percent_encode(filter, crate::job::QUERY_VALUE)
                    ),
                    None,
                )
                .await
            }
        })
        .await
        .map_err(|e| {
            format!(
                "could not read the open gate-runs of {} waiting train(s) ({e:#}) — counting no \
                 train ahead",
                candidates.len()
            )
        })?;
        gate_runs.extend(runs);
    }
    // A durable original holds its place independently of a conductor
    // retry. The resident already orders these submissions itself.
    let queued: Vec<_> = trains
        .iter()
        .filter(|train| {
            gate_runs.iter().any(|run| {
                run["metadata"][boss_jobs::gate_reservation::INTENT].is_null()
                    && reservation::line_order::queued_train_matches(run, train)
            })
        })
        .map(train_queue_name)
        .collect();
    let claiming = trains_claiming(&trains, &gate_runs).len();
    if claiming == 0 {
        return Ok(queued);
    }
    let reconcile = last_firing_now(http, TRAIN_RECONCILE_RULE)
        .await
        .map_err(|e| {
            format!(
                "could not read {TRAIN_RECONCILE_RULE}'s last firing ({e:#}) — {claiming} train \
                 claim(s) not counted"
            )
        })?;
    let mut waiting = trains_waiting(
        &trains,
        &gate_runs,
        reconcile.as_ref(),
        now,
        QUEUE_PLACE_TTL_SECS,
    )?;
    waiting.extend(queued);
    Ok(waiting)
}

/// The waiting trains for an admission, with the reason printed when
/// none could be read.
fn trains_or_say(read: std::result::Result<Vec<String>, String>) -> Vec<String> {
    read.unwrap_or_else(|why| {
        eprintln!("boss gate: {why}");
        Vec::new()
    })
}

/// Why a gate at the concurrency bound is QUEUED, or None below it.
///
/// Pure, and it NAMES the running gates — the operator's next move is
/// to wait for or watch one of them, and a bound that says only "3
/// running" sends them off to run the kubectl this verb already ran.
/// It is a queue's reason, not a refusal: since the process-held waiter
/// was retired (7d9fdff2) a gate at the bound is filed and the resident
/// supervisor launches it when a bay frees. [`Admission::Queue`] carries
/// these words to the accepted line ([`accepted_line`]); until review
/// 19fde614 F1 admission dropped them and they reached only a test.
///
/// `trains` are the trains waiting for a bay ([`trains_waiting`]) and
/// `dock_waiting` the dock's claims on one ([`dock_waiting`]): a slot
/// either is waiting for is not free to a builder, and a train goes
/// before the dock (design 1e787fc2).
pub(crate) fn crowd_queue(
    live: &[String],
    trains: &[String],
    dock_waiting: usize,
    max: usize,
) -> Option<String> {
    if admits(live.len(), trains.len() + dock_waiting, max, Requester::Car) {
        return None;
    }
    let train = if trains.is_empty() {
        String::new()
    } else {
        format!(
            ", and {} waiting for the next bay and goes first (design 1e787fc2)",
            trains.join(", ")
        )
    };
    let dock = if dock_waiting == 0 {
        String::new()
    } else {
        format!(
            ", and {dock_waiting} parked car(s) the dock is waiting to re-gate on current main \
             go first (design 42279fb2)"
        )
    };
    Some(format!(
        "{n} gate(s) already running ({names}){train}{dock} — at the concurrency bound of {max}, \
         so this gate is QUEUED: the resident supervisor launches it when a bay frees, \
         oldest first.\n  Every workspace is per-run so the verdicts stay independent, but \
         the gates share one build node and one seed disk: at five concurrent, I/O pressure \
         hit 65% and a ~35-minute gate took ~93 (measured 2026-08-26). The bound is the \
         gates station's bays, the sum of its gate_hosts (infra/platform/stations/gates.toml).",
        n = live.len(),
        names = live.join(", "),
    ))
}

/// How long a place in line survives without a heartbeat, in seconds.
///
/// THE POINT OF THE WHOLE MECHANISM. A place is held by a LIVE process:
/// the waiting `boss gate` refreshes it every poll. On 2026-09-08 a
/// builder's session ended and its DETACHED retry loop kept running,
/// re-gating an already-green branch into a twin car. A place that stops
/// being refreshed is skipped, so the line behind a dead holder moves
/// instead of waiting on a ghost. Ten poll intervals of slack, which
/// comfortably absorbs an SoR roll.
pub(crate) const QUEUE_PLACE_TTL_SECS: i64 = 300;

/// The instant a place in line was taken — the queue's ordering key.
///
/// Defined in `boss_jobs::yard` and re-exported here because BOTH sides
/// need it and a fact that lives twice drifts (§9a): this verb writes it
/// and the yard reads it to keep a waiting run out of the gate bays.
pub(crate) use boss_jobs::yard::QUEUED_AT;

/// The heartbeat the holder of a place refreshes while it waits. Written
/// and read only here — the yard cares whether a run is queued, never
/// how recently its holder said so.
pub(crate) const QUEUE_HEARTBEAT_AT: &str = "queue_heartbeat_at";

/// Why the resident supervisor last kept a queued gate-run in line, on
/// the packet itself: `{reason, since}`, written when the reason changes
/// and deleted once the packet is no longer retained (backlog 9f510bcf).
/// The supervisor writes it; `boss orient` and the waiter print it
/// ([`retained_line`]).
pub(crate) const QUEUE_RETAINED: &str = "gate_queue_retained";

/// PURE: why the supervisor holds this request back and for how long, as
/// every reader says it; `None` when the packet carries no reason.
pub(crate) fn retained_line(md: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let retained = md.get(QUEUE_RETAINED)?;
    let reason = retained
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty())?;
    let since = retained.get("since").and_then(Value::as_str);
    let held = since
        .and_then(parse_instant)
        .map(|at| {
            let minutes = (now - at).num_minutes().max(0);
            format!(" ({})", boss_jobs::region_states::duration_text(minutes))
        })
        .unwrap_or_default();
    Some(format!(
        "RETAINED since {}{held}: {reason}",
        since.unwrap_or("an unrecorded time")
    ))
}

/// An RFC3339 stamp as an instant. `None` for anything that does not
/// parse: a stamp that cannot be read is no stamp, never a guess into
/// the head of the line.
fn parse_instant(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&chrono::Utc))
}

/// What the pre-flight observations say happens next.
///
/// EVERY REFUSAL IS A VALUE COMPUTED HERE, from observations taken
/// before any packet is filed — the whole of part 1 of fd217c65. The
/// gate-run now HAS a `refused` terminal (ff5b9634), and that is the
/// right home for a run that launched and then declined — but not for
/// this one, and the distinction is the whole reason no packet is filed
/// here: a refusal decided before any Job exists is not an outcome of a
/// run, it is the absence of one, and a packet recording it would be a
/// gate-run that never ran a gate. So: no packet until there is a
/// request the resident supervisor can launch.
#[derive(Debug)]
pub(crate) enum Admission {
    /// A slot is free: file the packet and submit it.
    Launch,
    /// At the bound: file the packet and submit it; the resident
    /// supervisor launches it when a bay frees, in acceptance order.
    /// Until 7d9fdff2 this was a place a live `--wait` process held, and
    /// a caller without one was refused here; every gate is durable now,
    /// so there is no process to require. It carries [`crowd_queue`]'s
    /// words, which the accepted line prints (review 19fde614 F1).
    Queue(String),
    /// NOTHING IS FILED. The reason is the operator's whole answer.
    Refuse(String),
}

/// The gate-queue ownership policy row, admitted only when it names the
/// resident owner (backlog 7d9fdff2). The legacy owner selected the
/// process-held waiter, which is retired; a row naming it is REFUSED
/// before anything is filed, because a submission stamped with a policy
/// that names an owner no code is would be a record contradicting the
/// thing it records.
pub(crate) fn resident_policy(row: Value) -> Result<Value> {
    match row.get("gate_queue_owner").and_then(Value::as_str) {
        Some("resident") => Ok(row),
        owner => bail!(
            "boss gate: REFUSED — delivery policy {} v{} names gate_queue_owner {}, and the \
             legacy queued waiter that owner selected was retired (backlog 7d9fdff2): every \
             gate is a durable submission the resident supervisor launches.\n  Publish a \
             policy version naming resident. Nothing was filed.",
            row.get("name")
                .and_then(Value::as_str)
                .unwrap_or("(unnamed)"),
            row.get("version")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            owner.unwrap_or("(absent)"),
        ),
    }
}

/// Launch, queue, or refuse — decided before a packet exists.
/// `dock_waiting` counts the dock's claims ahead of every builder
/// ([`dock_waiting`]); `trains` the waiting trains ahead of those
/// ([`trains_waiting`]).
pub(crate) fn admission(
    live: &[String],
    max: usize,
    pvc_workspace: bool,
    manifest: &str,
    dock_waiting: usize,
    trains: &[String],
) -> Admission {
    // LEGACY-MANIFEST GUARD, and it never queues. If the runner's
    // /gate-target is still a PVC (a stale checkout, or `--manifest` at
    // the pre-parallel runner), the old law holds absolutely: one gate
    // per shared workspace, because two on one disk cross their receipts
    // (2026-08-24: a receipt naming one branch's head reported under
    // another; all three results discarded). Queueing that would only
    // postpone the crossing to when the place comes due.
    if pvc_workspace && !live.is_empty() {
        return Admission::Refuse(format!(
            "{n} gate(s) already running ({names}) and {manifest} mounts a SHARED \
             workspace at /gate-target — the pre-parallel runner shape.\n  Two gates \
             on one disk cross their receipts (2026-08-24: a receipt naming one \
             branch's head reported under another; all three results discarded).\n  \
             Wait for the running gate, or update the checkout so the manifest's \
             workspace is a per-run emptyDir seeded from /gate-seed.",
            n = live.len(),
            names = live.join(", "),
        ));
    }
    match crowd_queue(live, trains, dock_waiting, max) {
        None => Admission::Launch,
        Some(why) => Admission::Queue(why),
    }
}

/// The line `boss gate` prints when its durable submission is accepted.
/// At the bound it goes on to say the gate is QUEUED and why, in
/// [`crowd_queue`]'s words — the running gates and the gates station's
/// gate_hosts — because an accepted packet with no word of the bound is
/// what a saturated operator saw until review 19fde614 F1.
pub(crate) fn accepted_line(
    packet: &str,
    applied_at: &str,
    actor: &str,
    queued: Option<&str>,
) -> String {
    let mut line = format!(
        "boss gate: durable submission {packet} accepted {applied_at} by {actor}; resident \
         supervisor owns progress"
    );
    if let Some(why) = queued {
        line.push_str("\nboss gate: QUEUED — ");
        line.push_str(why);
    }
    line
}

/// The line, oldest place first, dead places dropped.
///
/// THE ORDER BELONGS TO THE SYSTEM OF RECORD, not to whichever builder
/// polled first. Five hand-rolled retry loops on 2026-09-08 were five
/// different orderings racing, and two of them shared a script file and
/// logged one builder's attempts under another's.
pub(crate) fn queue_order(
    open: &[Value],
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
) -> Vec<String> {
    queue_places(open, now, ttl_secs)
        .into_iter()
        .map(|(_, id)| id)
        .collect()
}

/// [`queue_order`] with the instant each place was taken. Legacy
/// places only: no process has written one since the waiter that held
/// them was retired (7d9fdff2), so this reads residue for
/// [`abandoned_places`].
pub(crate) fn queue_places(
    open: &[Value],
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
) -> Vec<(chrono::DateTime<chrono::Utc>, String)> {
    let mut places: Vec<(chrono::DateTime<chrono::Utc>, String)> = open
        .iter()
        .filter_map(|j| {
            let md = j.get("metadata")?;
            if md[gate_admission::FILING_PENDING].as_bool() == Some(true)
                || boss_jobs::gate_reservation::durable_presence(md)
            {
                return None;
            }
            let taken = md
                .get(QUEUED_AT)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .and_then(parse_instant)?;
            // No heartbeat yet means the place was just taken: the stamp
            // that ordered it is also the first proof it is held.
            let beat = md
                .get(QUEUE_HEARTBEAT_AT)
                .and_then(Value::as_str)
                .and_then(parse_instant)
                .unwrap_or(taken);
            if (now - beat).num_seconds() > ttl_secs {
                return None;
            }
            let id = j.get("id").and_then(Value::as_str)?;
            Some((taken, id.to_string()))
        })
        .collect();
    // By instant, then id: two places taken in the same second still
    // order the same way for every reader.
    places.sort();
    places
}

/// THE DOCK'S PLACE AHEAD OF THE LINE (design 42279fb2 D3, backlog
/// 4890165b). The metadata key on a PARKED CAR that says the dock is
/// waiting for a gate bay to re-gate it on current main.
///
/// WHY THE DOCK GOES FIRST: the reason [`admits`] gives for trains — a
/// busy dock must not starve landing. A dock car is already reviewed and
/// already green; a builder gate that jumps it produces one more car
/// that cannot board either. Measured 2026-09-25 over ten trains: 42 of
/// 58 left-behind rows read "waiting for a gate slot", because a builder
/// holding a place re-polls every 30 s and the dock asked once a window.
///
/// NOTHING WRITES ONE SINCE BACKLOG 09530543. The dock's re-gate takes a
/// place in the gate-run line itself (`Conductor::queue_gate`), because a
/// claim on the car waited for a bay the line never left free. The readers
/// below count only the residue of an older conductor, which each walk of
/// the dock takes off (`dock_regate::claim_withdrawn`); their deletion is
/// a later car's.
///
/// WRITTEN ON CHANGE, READ ALIVE OFF THE REFRESH (design 38f3a488,
/// backlog b15b0f4e). The claim is `{main, since}`: set the pass a car
/// starts waiting, rewritten only when the main it waits on moves, and
/// deleted the pass it stops — each a real change of state, so each is
/// in the audit log and nothing else is. It used to be a heartbeat
/// (`at` re-stamped on every two-minute walk), which made every waiting
/// car a full job PUT and an audit event per pass: 7 cars waiting on the
/// evening of 2026-09-25 would have been 210 events an hour saying only
/// "still waiting", and the audit log records work, not liveness (David,
/// 2026-09-16).
///
/// Liveness is read instead off the conductor's own walk: a claim counts
/// only while [`DOCK_REFRESH_RULE`] has fired inside
/// [`QUEUE_PLACE_TTL_SECS`] with rc 0 or none yet ([`dock_waiting`]). A
/// stopped conductor stops firing, and every claim stops counting within
/// the same TTL as a builder's place, so the line never waits on a ghost.
/// A refresh held by a train on the track still fires, so the held pass
/// deletes the claims itself (`Conductor::refresh`): that train's merge
/// is about to replace the main they wait on. It keeps ONE (backlog
/// 6990037a), so one bay stays free for the dock's first clear walk —
/// with none kept, builders took every bay that freed while trains ran
/// back to back, and the dock launched nothing for three hours.
pub(crate) const DOCK_WAITING: &str = "regate_waiting";

/// The cadence rule that walks the dock every two minutes — the one
/// process that keeps a dock claim true, so the one whose last firing
/// says whether the claims are still held.
pub(crate) const DOCK_REFRESH_RULE: &str = "train-dock-refresh";

/// The claim an older conductor wrote (see [`DOCK_WAITING`]): the main it
/// waited to re-gate on, and when it began waiting for a bay on it.
#[cfg(test)]
pub(crate) fn dock_waiting_stamp(main: &str, since: chrono::DateTime<chrono::Utc>) -> Value {
    json!({ "main": main, "since": stamp(since) })
}

/// PURE: the claim a car carries — the main and the instant it began
/// waiting. `None` for no claim, the retired heartbeat shape (`at`), or
/// a `since` that does not parse: never a guess into the head of the
/// line.
pub(crate) fn dock_claim(car: &Value) -> Option<(&str, chrono::DateTime<chrono::Utc>)> {
    let claim = car.pointer(&format!("/metadata/{DOCK_WAITING}"))?;
    let main = claim.get("main").and_then(Value::as_str)?;
    let since = claim
        .get("since")
        .and_then(Value::as_str)
        .and_then(parse_instant)?;
    Some((main, since))
}

/// PURE: how many parked cars carry a claim, alive or not.
pub(crate) fn dock_claims(cars: &[Value]) -> usize {
    cars.iter().filter(|c| dock_claim(c).is_some()).count()
}

/// PURE: how many dock claims stand ahead of every builder place once
/// the track clears — or once the train on it has left its gate bay
/// ([`transit_defers_the_dock`]) — given the refresh rule's last firing
/// and the live gate Jobs by name. `Err` names why the claims the dock
/// carries are NOT counted — no firing, a stale one, a failed one — so
/// the caller can say it; with no claims there is nothing to judge.
///
/// `rc` none is a refresh still in flight, not a failure (the cadence
/// door's own reading, `LastFiring::rc`).
pub(crate) fn dock_waiting(
    cars: &[Value],
    trains: &[Value],
    live_gates: &[String],
    refresh: Option<&boss_jobs::cadence::LastFiring>,
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
) -> std::result::Result<usize, String> {
    // The retained claim is first in line only when the dock can use it.
    // Keep its identity/age through transit without idling a physical bay
    // for a re-gate that cannot launch yet (e8ecf9d1, 6990037a) — but not
    // past the moment the track train leaves its own bay (4ec28c34).
    if transit_defers_the_dock(trains, live_gates) {
        return Ok(0);
    }
    let claims = dock_claims(cars);
    if claims == 0 {
        return Ok(0);
    }
    let not_counted = format!("{claims} dock claim(s) not counted");
    rule_keeps_claims(
        DOCK_REFRESH_RULE,
        "the dock's claims",
        refresh,
        now,
        ttl_secs,
        &not_counted,
    )
    .map(|()| claims)
}

/// PURE: does a train on the track keep the dock's claims from counting?
/// Only while it may still use a gate bay (backlog 4ec28c34).
///
/// e8ecf9d1 counted no claim for the whole transit, so a bay would not
/// idle through a train's gate for a re-gate that cannot launch before
/// the merge. But the bay a train's OWN gate frees is freed seconds
/// before that train merges, and a builder took it every time it was
/// quicker than the dock's two-minute walk: car 2ea4db6f's claim stood
/// from 23:30Z to 02:21Z on 2026-11-05/06 while train gate d80f8dff gave
/// its verdict at 00:16:57, builder 539d124e launched at 00:17:18 and
/// the track cleared at 00:17:27 (again 01:26:10, 01:26:57, 01:27:03).
/// So a train whose gate ran on a bay and has left it defers nothing:
/// what remains of its transit is the merge. A train with no gate filed,
/// one waiting for a bay, or one carrying its car's receipt (`reused`,
/// which waits on forge CI and frees no bay) still defers, as before.
pub(crate) fn transit_defers_the_dock(trains: &[Value], live_gates: &[String]) -> bool {
    trains
        .iter()
        .filter(|t| crate::train::holds_the_track(t))
        .any(|t| !left_its_bay(t, live_gates))
}

/// PURE: did this train's own gate run on a bay it has since left? Read
/// off its `train_gate_run` and the live gate Jobs, by the name a
/// gate-run's Job is given (`reservation::job_name`). Fails closed: a
/// run that is blank or not a uuid has left nothing.
fn left_its_bay(train: &Value, live_gates: &[String]) -> bool {
    let md = |key: &str| train.pointer(&format!("/metadata/{key}"));
    let reused = md(crate::train_gate_reuse::KEY_REUSE)
        .and_then(|r| r.get("decision"))
        .and_then(Value::as_str)
        == Some("reused");
    !reused
        && md(crate::train_gate::KEY_RUN)
            .and_then(Value::as_str)
            .and_then(|run| reservation::job_name(run).ok())
            .is_some_and(|job| !live_gates.contains(&job))
}

/// The dock's claims, read now. BEST-EFFORT, LOUDLY: a builder must owe
/// nothing to the dock, so a read that fails — the dock's, or the
/// refresh rule's last firing — counts none, the line as it was before
/// design 42279fb2 D3, and the `Err` says why for the caller to print.
/// The firing is read only when some car carries a claim.
pub(crate) async fn dock_waiting_now(
    http: &crate::machine_http::MachineClient,
    live_gates: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> std::result::Result<usize, String> {
    let cars = api(
        http,
        reqwest::Method::GET,
        "/api/stations/loading-dock/queue",
        None,
    )
    .await
    .and_then(rows)
    .map_err(|e| format!("could not read the loading dock ({e:#})"))?;
    if dock_claims(&cars) == 0 {
        return Ok(0);
    }
    let trains = crate::train::list_original_attempts(|offset| async move {
        api(
            http,
            reqwest::Method::GET,
            &format!(
                "/api/jobs?kind=pr-train&status=open&full=true&limit={}&offset={offset}",
                crate::train::PAGE_LIMIT
            ),
            None,
        )
        .await
    })
    .await
    .map_err(|e| format!("could not read the track for dock priority ({e:#})"))?;
    let refresh = last_firing_now(http, DOCK_REFRESH_RULE)
        .await
        .map_err(|e| {
            format!(
                "could not read {DOCK_REFRESH_RULE}'s last firing ({e:#}) — {} dock claim(s) \
                 not counted",
                dock_claims(&cars)
            )
        })?;
    dock_waiting(
        &cars,
        &trains,
        live_gates,
        refresh.as_ref(),
        now,
        QUEUE_PLACE_TTL_SECS,
    )
}

/// The dock's claims for a builder's admission: a count, with the reason
/// printed when none could be counted.
fn dock_count_or_say(read: std::result::Result<usize, String>) -> usize {
    read.unwrap_or_else(|why| {
        eprintln!("boss gate: {why} — counting no dock re-gates ahead of this place");
        0
    })
}

/// The instant this process began launching a REUSED gate-run — a sign
/// of life the conductor's orphan judgement reads beside `opened_at` and
/// the queue stamps (`train::orphaned_gate_run`; review of car 2ca8c7e9,
/// backlog 137c176d). A reused packet was filed by an earlier run, so its
/// own stamps can be an hour old while this one rebases, judges and
/// admits before `kubectl create`; without a fresh stamp it reads as an
/// orphan through that whole gap.
pub(crate) const LAUNCHING_AT: &str = "launching_at";

/// Stamp a reused packet alive at launch. See [`LAUNCHING_AT`].
pub(crate) fn launching_patch(at: chrono::DateTime<chrono::Utc>) -> Value {
    json!({ LAUNCHING_AT: stamp(at) })
}

/// The instant a gate-run's Job was created — defined in
/// `boss_jobs::yard`, which reads it, and re-exported here, which writes
/// it (§9a; backlog 4d088a7e).
pub(crate) use boss_jobs::yard::LAUNCHED_AT;

/// Stamp the run launched: its Job exists as of `at`. See [`LAUNCHED_AT`].
pub(crate) fn launched_patch(at: chrono::DateTime<chrono::Utc>) -> Value {
    json!({ LAUNCHED_AT: stamp(at) })
}

/// Why a launch must NOT go onto this packet, read just before
/// `kubectl create` — `None` when it is still open with its verdict owed.
///
/// WHY (backlog b24e29cb item 1, review of car dcdc6c64). The conductor
/// settles an orphaned gate-run `lost` with no atomic claim on it
/// (76d41004: none exists), so a REUSED packet can be closed between the
/// [`launching_patch`] this verb writes and the Job it creates. A runner
/// launched onto that packet was not refused loudly: its report met a
/// completed step and died as one line in a pod log (run.sh), and the
/// waiter read `lost` with a receipt saying the cluster held no Job while
/// one ran. Re-read here, minutes after the stamp, a settle that judged
/// the packet before the stamp landed has already written — so it is
/// seen, and the launch refuses instead of racing it.
pub(crate) fn launch_target_refusal(packet: &str, job: &Value) -> Option<String> {
    let status = job.get("status").and_then(Value::as_str).unwrap_or("");
    let verdict = crate::train::find_step(job, "record-verdict", "Record the gate verdict");
    let settled = crate::train::step_done(verdict);
    // A WITHDRAWN packet was stood down on purpose (backlog 8d7d0a2b), so
    // the advice below — re-run and file a fresh one — is the advice that
    // would undo it. Say what happened and stop.
    let withdrawn = verdict
        .and_then(|s| s.pointer("/metadata/verdict"))
        .and_then(Value::as_str)
        == Some(WITHDRAWN_VERDICT);
    if withdrawn {
        let why = verdict
            .and_then(|s| s.pointer("/metadata/receipt"))
            .and_then(Value::as_str)
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|r| r.get("withdrawn_because").cloned())
            .and_then(|w| w.as_str().map(str::to_string))
            .unwrap_or_else(|| "no reason recorded".to_string());
        return Some(format!(
            "gate-run packet {packet} was WITHDRAWN while this launch was being prepared \
             ({why}). No Job was created, and none is owed: read the packet before gating \
             this head again."
        ));
    }
    (status != "open" || settled).then(|| {
        format!(
            "gate-run packet {packet} was closed (status {status:?}, verdict step {}) while this \
             launch was being prepared — most likely settled lost by the conductor's orphan \
             reconcile. No Job was created. re-run `boss gate` with the same flags: a closed \
             packet is not reused, so it files a fresh one.",
            if settled { "completed" } else { "open" }
        )
    })
}

/// A place in the gate queue that NO LIVE PROCESS HOLDS — a gate-run
/// that is marked queued, has no Job behind it, and has nothing left
/// that would ever launch it.
///
/// WHY THIS IS A TYPE AND NOT A NUMBER (76d41004). Measured 2026-09-10
/// 22:41–22:51Z: a `boss gate --wait` was killed for memory while its
/// run was queued at the bound. The place expired on schedule and the
/// line behind it moved — that half works — but the PACKET stayed open,
/// and since the waiter was the only thing that launched a queued
/// run (retired with it, 7d9fdff2), nothing was left to start it. Ten minutes, and it would have
/// been indefinite. Every surface rendered it as a run patiently waiting
/// its turn, which is CLAUDE.md §Diagnosis inverted: a troubled packet
/// must look troubled. So the report carries what an operator needs to
/// act — which branch, which packet, how long nobody has held it, and
/// whether a car is owed on green.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AbandonedPlace {
    /// The gate-run packet still open with no launcher.
    pub packet: String,
    pub branch: String,
    /// The head the place was queued at — the packet's `sha`, verbatim
    /// (empty when it records none). `boss orient` asks main about THIS
    /// head before it advises a re-gate, because the branch a train
    /// landed is usually deleted by then and reads Unknown by name
    /// (backlog e9cdd83f).
    pub sha: String,
    /// The place's ordering stamp, verbatim — including a stamp that
    /// does not parse, which is itself a reason the run is stranded.
    pub queued_at: String,
    /// Seconds since anything said it was held, from the heartbeat or,
    /// failing that, from the place itself. `None` when neither stamp
    /// parses: an age that cannot be read is never guessed.
    pub idle_secs: Option<i64>,
    /// The flags that restate the car this run owes ([`car_flags`]), when
    /// it carries a `--park-*` intent: the strand is then also an unfiled
    /// car, whose text a re-gate deletes unless its command states it
    /// again (backlog 94b19ac0). `None` when no car is owed.
    pub owed_car: Option<String>,
}

/// PURE: a saved car, as the flags that state it again beside a
/// `--park-file`. The file takes prose and a wait and nothing else, and
/// the gate refuses a car with no item answer before it looks for the
/// packet, so the recovery names the saved answer, whether it closes the
/// item, is one piece of it or answers none; what rides beside it; and a
/// recorded hold (review da52a9fb). A packet that saved no answer is
/// asked for one.
pub(crate) fn car_flags(md: &Value) -> String {
    use crate::twin::sh_quote;
    let saved = |key: &str| {
        md.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    let flag = |(flag, key): (&str, &str)| Some(format!("{flag} {}", sh_quote(saved(key)?)));
    let answer = [
        ("--park-backlog-item", PARK_BACKLOG_ITEM),
        ("--park-partial-item", PARK_PARTIAL_ITEM),
        ("--park-no-item", PARK_NO_ITEM),
    ]
    .into_iter()
    .find_map(flag)
    .unwrap_or_else(|| {
        "<one of --park-backlog-item ID, --park-partial-item ID, --park-no-item REASON>".into()
    });
    let waits = (md.get(PARK_ITEM_WAITS) == Some(&Value::Bool(true)))
        .then(|| "--park-item-waits".to_string());
    let listed = |key: &str| md.get(key).and_then(Value::as_array).into_iter().flatten();
    let also = listed(PARK_ALSO_ANSWERS)
        .filter_map(Value::as_str)
        .map(|id| format!("--park-also-answers {}", sh_quote(id)));
    let leaves = listed(PARK_BUNDLE_LEAVES).filter_map(|leave| {
        let (member, reason) = (leave["member"].as_str()?, leave["reason"].as_str()?);
        let leave = sh_quote(&format!("{member}|{reason}"));
        Some(format!("--park-bundle-leaves {leave}"))
    });
    std::iter::once(answer)
        .chain(waits)
        .chain(also)
        .chain(leaves)
        .chain(flag(("--park-after", PARK_BOARDS_AFTER)))
        .chain(flag(("--hold", "hold")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The legacy queued runs nobody holds, oldest first. Marked filings
/// keep their claims and are reported through [`unsubmitted_filing_line`].
///
/// THE COMPLEMENT OF [`queue_order`], DELIBERATELY (CLAUDE.md §9a).
/// "In line" has exactly one definition — live heartbeat inside the TTL,
/// readable ordering stamp — and this is every marked run that
/// definition excludes. Written as a complement rather than as a second
/// predicate so the two cannot disagree about the same run: a change to
/// the TTL, to the stamp parsing, or to the heartbeat fallback moves
/// runs across the line and keeps the sum.
///
/// READS THE SYSTEM OF RECORD ONLY — no cluster access needed, which is
/// what lets `boss orient` (and anything else that can read the jobs
/// API) report it. A run that LAUNCHES has its queue keys cleared before
/// its Job is created (the retired waiter's release, 7d9fdff2 — on a reused packet too,
/// whose marker may be a dead waiter's: until 33e49b7d that path kept it
/// and three running gates read as abandoned here), so "still marked
/// queued" is already "has no Job",
/// and the narrow window between the clear and the create leaves a
/// packet with no marker at all — a different residue class, not this
/// one.
pub(crate) fn abandoned_places(
    open: &[Value],
    now: chrono::DateTime<chrono::Utc>,
    ttl_secs: i64,
) -> Vec<AbandonedPlace> {
    let in_line = queue_order(open, now, ttl_secs);
    let mut out: Vec<(Option<chrono::DateTime<chrono::Utc>>, AbandonedPlace)> = open
        .iter()
        .filter_map(|j| {
            let id = j.get("id").and_then(Value::as_str)?;
            let md = j.get("metadata")?;
            if md[gate_admission::FILING_PENDING].as_bool() == Some(true)
                || boss_jobs::gate_reservation::durable_presence(md)
            {
                return None;
            }
            // The queued MARKER, the same reading the yard's gate bays
            // make: a blank string is no marker (boss_jobs::yard).
            let queued_at = md
                .get(QUEUED_AT)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            if in_line.iter().any(|held| held == id) {
                return None;
            }
            let last_seen = md
                .get(QUEUE_HEARTBEAT_AT)
                .and_then(Value::as_str)
                .and_then(parse_instant)
                .or_else(|| parse_instant(queued_at));
            Some((
                last_seen,
                AbandonedPlace {
                    packet: id.to_string(),
                    branch: md
                        .get("branch")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    sha: md
                        .get("sha")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    queued_at: queued_at.to_string(),
                    idle_secs: last_seen.map(|at| (now - at).num_seconds()),
                    owed_car: boss_jobs::stranded::park_intent(md).then(|| car_flags(md)),
                },
            ))
        })
        .collect();
    // Oldest first, and an unreadable stamp (`None`) first of all — it
    // is the one that has been stranded longest by construction, since
    // no launcher could ever order it. Packet id breaks a tie so two
    // readers list them the same way.
    out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.packet.cmp(&b.1.packet)));
    out.into_iter().map(|(_, p)| p).collect()
}

/// Substitute the runner manifest's placeholders and return the single
/// document that is the Job.
///
/// The manifest is multi-document on purpose (it carries the PVC and
/// RBAC beside the Job) and the Job uses `generateName`, which
/// `kubectl apply` rejects — so the Job has to be separated out and
/// `create`-ed. Doing that with `sed` and a hand-written splitter is
/// four of the seven steps this verb replaces.
/// Refuse a manifest carrying a `$GATE_*` placeholder this verb cannot
/// fill — BEFORE substituting, because substitution destroys the
/// evidence. `$GATE_MODE` is a prefix of `$GATE_MODE_OVERRIDE`, so a
/// plain replace would rewrite the first half of an unknown placeholder
/// and leave something that no longer looks wrong: the manifest would
/// render "cleanly" and the Job would run with a mangled value.
///
/// Split out of [`render_job`] so `run` can refuse a bad manifest in its
/// pre-flight, where a refusal costs a line of output rather than a
/// filed packet (fd217c65). Same order as always — validate before
/// acting — one step earlier.
pub(crate) fn check_placeholders(manifest: &str) -> Result<()> {
    let known = [
        BRANCH_PLACEHOLDER,
        PACKET_PLACEHOLDER,
        MODE_PLACEHOLDER,
        HINT_PLACEHOLDER,
    ];
    for token in gate_tokens(manifest) {
        if !known.contains(&token.as_str()) {
            bail!(
                "runner manifest uses {token}, which `boss gate` does not know how to fill. \
                 Teach this verb the placeholder rather than letting it render a Job with a \
                 half-substituted value."
            );
        }
    }
    if !job_carries_packet_label(&job_document(manifest)?) {
        bail!(
            "runner manifest's Job does not carry the label `{PACKET_LABEL}: \
             {PACKET_PLACEHOLDER}` on its own metadata. Every reader that asks the cluster \
             whether a gate-run is being gated selects on it — the attach check, and the \
             conductor's orphan settle, which would settle this Job's run `lost` under it \
             fifteen minutes in. A pod-template label does not label the Job."
        );
    }
    Ok(())
}

/// The label that ties a gate Job to its gate-run packet. Selected on by
/// [`live_gate_for_packet`], [`gate_jobs_for_packet`] and the estate
/// observer's Failed-Job pass.
const PACKET_LABEL: &str = "boss.dev/packet";

/// The `app` label every gate Job carries (infra/gate-runner/gate-runner.yaml,
/// on the Job's own metadata). A bay claim carries the same packet label
/// under `app=gate-bay-claim` (`reservation::bay::CLAIM_APP`).
const GATE_APP: &str = "gate-runner";

/// WHICH GATE JOB CARRIES THIS PACKET — the one spelling of that question
/// (backlog 5e07d2a0). The packet label alone is not a gate's identity:
/// every bay claim carries it too, so a census on it counted the claim and
/// the gate as two Jobs and refused "multiple native Jobs carry this
/// packet", retaining gate-runs 2af1a5eb, c0763429 and c4e2ae93 live on
/// 2026-11-14 with two of the three bays held and no verdict moving. Every
/// reader that asks for this packet's gate Job selects with this.
pub(crate) fn gate_identity_selector(packet: &str) -> String {
    format!("app={GATE_APP},{PACKET_LABEL}={packet}")
}

/// Does the Job document label ITSELF with its packet — the label on the
/// top-level `metadata:` block, flow or block style, not in a comment and
/// not on the pod template (review of car 2ca8c7e9, backlog 137c176d).
/// Hand-scanned for the same reason as the workspace-shape guard: no
/// YAML parser in this crate, and the shape needed is one block deep.
fn job_carries_packet_label(job: &str) -> bool {
    let wanted = format!("{PACKET_LABEL}: {PACKET_PLACEHOLDER}");
    let mut in_metadata = false;
    job.lines().any(|line| {
        let top_level = !line.starts_with([' ', '\t', '#']) && !line.trim().is_empty();
        if top_level {
            in_metadata = line.starts_with("metadata:");
        }
        let code = line.split(" #").next().unwrap_or_default();
        in_metadata
            && !code.trim_start().starts_with('#')
            && code.replace(['"', '\''], "").contains(&wanted)
    })
}

/// The `kind: Job` document of the multi-document runner manifest.
///
/// Split out of [`render_job`] for the same reason as
/// [`check_placeholders`]: the workspace-shape guard now runs before a
/// packet exists, so it has no packet id to substitute — and it needs
/// none. Substitution fills values inside `generateName` and `args`; it
/// never touches a volume or a mount, which is all
/// [`pvc_backed_workspace`] reads. ONE splitter, so the guard and the
/// launch cannot disagree about which document is the Job (§9a).
pub(crate) fn job_document(manifest: &str) -> Result<String> {
    manifest
        .split("\n---")
        .find(|doc| doc.contains("kind: Job"))
        .map(str::to_string)
        .context("runner manifest contains no `kind: Job` document")
}

pub(crate) fn render_job(
    manifest: &str,
    branch: &str,
    packet_id: &str,
    mode: &str,
) -> Result<String> {
    check_placeholders(manifest)?;
    let filled = manifest
        .replace(BRANCH_PLACEHOLDER, branch)
        .replace(PACKET_PLACEHOLDER, packet_id)
        .replace(HINT_PLACEHOLDER, &name_hint(branch))
        .replace(MODE_PLACEHOLDER, mode);
    job_document(&filled)
}

/// The variable a gate Job is handed the instance's edit level in: the
/// edit-level door's own answer, as JSON, read ONCE by the launcher.
/// `infra/lint/a-car-stays-under-the-edit-level.sh` judges it and makes
/// no request (backlog 934ccad1).
pub(crate) const EDIT_LEVEL_ENV: &str = "BOSS_EDIT_LEVEL_ANSWER";
pub(crate) const EDIT_LEVEL_BASE_ENV: &str = "BOSS_EDIT_LEVEL_BASE";

/// The manifest line the handed variable is rendered after: the gate
/// container's carrier variable. A manifest without it is from a branch
/// cut before the runner stopped writing — its lint reads the door
/// itself and would not look at a handed answer — so nothing is handed.
const CARRIER_ENV_LINE: &str = "- {name: GATE_VERDICT_CARRIER, value: pod-log}";

/// PURE: the rendered Job with the edit-level door's answer handed to
/// its gate container — or the Job unchanged when there is nothing to
/// hand, or nowhere to hand it.
///
/// WHY THE LAUNCHER READS IT. The gate pod runs a car's branch and holds
/// no machine token (design c395e62c), so the lint's own read of
/// `/api/tenant/edit-level` was a tokenless request from every gate —
/// refused, and the gate with it, once the machine door enforces. The
/// launcher holds the token and runs no branch code.
///
/// NOT A PLACEHOLDER, deliberately. A `$GATE_…` token in the manifest
/// is refused by every `boss` that does not know it
/// ([`check_placeholders`]), and the manifest is the launcher's TREE
/// while `boss` is the cluster's binary: the car that added the token
/// could never have been gated by the binary it was landing over. An
/// env line added here needs nothing of the manifest but the line it
/// follows.
///
/// ONLY THE DOOR'S OWN SHAPE is handed — an object stating `edit_level`
/// (a tier name, or null for "declares none"). Anything else is not
/// handed, and the lint then says so and reads the door itself.
pub(crate) fn hand_edit_level(job: &str, answer: Option<&Value>) -> String {
    let Some(answer) = handable_edit_level(answer) else {
        return job.to_string();
    };
    // YAML can treat these Unicode characters as line breaks. Escape
    // them in JSON so the gate's decoder restores the answer (456726fa N3).
    let answer = answer
        .replace('\u{0085}', r"\u0085")
        .replace('\u{2028}', r"\u2028")
        .replace('\u{2029}', r"\u2029");
    hand_gate_env(job, EDIT_LEVEL_ENV, &answer)
}

/// Freeze a lighter train's base in its admitted Job so the recorder can
/// compare its delivery plan against the native launch rather than a live ref.
pub(crate) fn hand_edit_level_base(job: &str, base: &str) -> String {
    hand_gate_env(job, EDIT_LEVEL_BASE_ENV, base)
}

fn hand_gate_env(job: &str, name: &str, value: &str) -> String {
    // A YAML single-quoted scalar uses doubled apostrophes.
    let value = value.replace('\'', "''");
    let mut handed = false;
    let mut out = String::with_capacity(job.len() + value.len() + 80);
    for line in job.split_inclusive('\n') {
        out.push_str(line);
        if !handed && line.trim() == CARRIER_ENV_LINE {
            let indent = &line[..line.len() - line.trim_start().len()];
            if !line.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("{indent}- {{name: {name}, value: '{value}'}}\n"));
            handed = true;
        }
    }
    out
}

/// PURE: the edit-level door's answer as the one string a launcher
/// hands down — the door's own object, compact — or `None` when there is
/// nothing of the door's shape to hand. ONE predicate for every launcher
/// that hands it: the gate Job's env line ([`hand_edit_level`]) and the
/// consist worker's argument (`train::consist_job`, backlog 37742794),
/// so the lint is handed the same answer, or the same nothing, whichever
/// pod runs it.
pub(crate) fn handable_edit_level(answer: Option<&Value>) -> Option<String> {
    answer
        .filter(|a| a.is_object() && a.get("edit_level").is_some())
        .map(Value::to_string)
}

/// The edit-level door's answer, for [`hand_edit_level`]. NEVER FATAL
/// and never a guess: a door that cannot be read hands nothing, the
/// launch goes on, and the lint in the pod says no level was handed.
pub(crate) async fn edit_level_answer(http: &crate::machine_http::MachineClient) -> Option<Value> {
    match api(
        http,
        reqwest::Method::GET,
        crate::dispatch::EDIT_LEVEL_PATH,
        None,
    )
    .await
    {
        Ok(answer) => answer,
        Err(e) => {
            eprintln!(
                "boss gate: the instance's edit level could not be read to hand to the gate \
                 ({e:#}) — none is handed; the gate's own lint will say so"
            );
            None
        }
    }
}

/// The body that files a gate-run packet.
///
/// PURE, AND TESTED, BECAUSE THE API IS PICKIER THAN IT LOOKS. This
/// shipped without `tags` and the jobs API refuses that outright —
/// `422 invalid job body: missing field 'tags'` — so `boss gate` could
/// never file a packet and therefore never ran a gate. The gate that
/// merged it was green and its unit tests passed: nothing in the tree
/// exercised the one call that talks to the API. Found on 2026-08-27 by
/// running the verb rather than by reading it, which is what a
/// proven-in-prod step is for.
///
/// Every field `Job` declares without a serde default has to be here:
/// `kind`, `subject`, `title`, `owner_id`, `status`, `priority`,
/// `metadata`, `tags`. `opened_on` is deliberately **not** — the create
/// handler stamps it from the authoritative (sim-aware) clock precisely
/// so operator-initiated creates inherit it rather than guessing.
pub(crate) fn gate_run_body(
    branch: &str,
    sha: &str,
    manifest: &str,
    delivery_channel: Option<&str>,
    owner: &str,
) -> Value {
    let mut metadata = json!({
        "branch": branch,
        "sha": sha,
        "runner": manifest,
    });
    // The delivery channel this change ships on (data/config/software/
    // infra), derived from what it touches. Stamped so the car and the
    // channel-gated delivery can branch on it without re-deriving; absent
    // when the branch had no forge diff to classify.
    if let Some(dc) = delivery_channel {
        metadata["delivery_channel"] = json!(dc);
    }
    json!({
        "kind": "gate-run",
        "title": format!("Gate: {branch}"),
        "subject": {"subject_kind": "custom", "id": "bosspipeline"},
        // Who answers for the gate-run: the platform owner as the
        // registry answers it (backlog 3c23662d), or nobody, which the
        // jobs API resolves from the kind's owner_role — never a
        // literal person.
        "owner_id": owner,
        "priority": "standard",
        "status": "open",
        "tags": [],
        "metadata": metadata,
    })
}

/// The park prose a gate carries so the auto-park handler can file the
/// car VERBATIM on green — the input half of the auto-park loop. Stamped
/// as `park_*` keys on the gate-run metadata by the `--park-*` flags;
/// absent means a plain gate that will not auto-park. The four fields a
/// receipt needs (summary/excludes/test/verified) are required together,
/// so a stamped intent is always enough to file a valid car; a
/// `backlog_item` edge is optional, and so is the PROOF the car will
/// carry: a `probe` + `expect` pair (the same shape `boss prove`
/// records, run by `boss prove --from-car` or by the arrival rule once
/// the car lands) or, for a car only an event can prove, a
/// `proof_event` line saying which event and how (backlog 28ac45ab).
#[derive(Debug, Clone, Default)]
pub struct ParkIntent {
    pub summary: Option<String>,
    pub excludes: Option<String>,
    pub test: Option<String>,
    pub verified: Option<String>,
    pub backlog_item: Option<String>,
    /// The item this car is ONE PIECE of: the edge is recorded for
    /// provenance and the item is NOT closed when the car lands.
    pub partial_item: Option<String>,
    /// Beside `partial_item`: nothing more can be built on that item until
    /// this car lands, so the pull passes it over meanwhile
    /// (`boss_jobs::car::ITEM_WAITS`, backlog 88ae3d3c).
    pub item_waits: bool,
    /// Why this car answers no item at all.
    pub no_item: Option<String>,
    /// The DESIGN whose plan this car builds — how a design's car names
    /// its item, since the builder has the design in hand and the item
    /// is one edge away (`design-doc.answers`). Resolved to
    /// `backlog_item` at launch and never stamped itself, so nothing
    /// downstream learns a new word (backlog de6f28d6).
    pub design: Option<String>,
    /// The car this one must land BEHIND — `--park-after`. Written on the
    /// car as the declared `boards_after` job edge, which the conductor's
    /// boarding filter reads (`boss_jobs::car::BOARDS_AFTER`).
    pub boards_after: Option<String>,
    /// Every OTHER item this car answers — `--park-also-answers`,
    /// repeatable. Stamped as the list [`PARK_ALSO_ANSWERS`], which the
    /// auto-park handler writes onto the car as the declared
    /// `also_answers` edge; the arrival rule then closes each one as it
    /// closes `backlog_item` (backlog a994f533). Rides BESIDE an item
    /// answer, never as one.
    pub also_answers: Vec<String>,
    /// Each bundle member this car deliberately LEAVES open, with why —
    /// `--park-bundle-leaves '<member>|<reason>'`, repeatable (design
    /// 8d6eff86 D1, backlog 3347506e). Stamped as
    /// [`boss_jobs::item_bundle::PARK_BUNDLE_LEAVES`], a list of
    /// `{member, reason}`, which the auto-park handler writes onto the
    /// car as `bundle_leaves`; the closure judgement counts a left member
    /// as accounted for. A leave closes nothing.
    pub bundle_leaves: Vec<String>,
    pub probe: Option<String>,
    pub expect: Option<String>,
    pub proof_event: Option<String>,
    /// The wait this car's probe declares — `--park-waits-on*`, or the
    /// park file's `[waits_on]` table (backlog e9b164a1 piece 3).
    /// Stamped whole as [`PARK_WAITS_ON`]; empty is no declaration.
    pub waits_on: crate::car::WaitsOnFields,
}

/// WHICH PROBES ARE LEGAL — borrowed, not restated. The two rules this
/// door applies to a `--park-probe` (the forge's absence manifest, and
/// the unidentified read of the system of record) are `boss_jobs::probe`
/// now, because `boss prove` and the arrival rule are doors onto the
/// same recorded text and a rule enforced at one door only is the defect
/// 23b2dffa filed: the gate refused both shapes, the hand verb refused
/// neither, and the rule's only trace at the second door was a comment
/// describing this one. Re-exported under their local names so this
/// module's callers and tests read unchanged. The git-date rule
/// (c0ac92b8) joined them the same way: predicate and evidence in
/// `boss_jobs::probe`, the refusal's wording at each door.
pub use boss_jobs::probe::{
    SOR_READER, SOR_USER_VAR, changes_directory as probe_changes_directory,
    names_an_actor as probe_names_an_actor, needs_absent_tool as probe_needs_absent_tool,
    reads_git_time_with_an_offset as probe_reads_git_time_with_an_offset,
    reads_the_sor_unidentified as probe_reads_the_sor_unidentified,
};

use boss_jobs::car::PARK_PROBE_UNPRODUCED;
/// The gate-run key each proof flag stamps. The auto-park handler
/// reads these and writes the car's `proof_*` keys
/// (`boss_jobs::car::PROOF_*`).
pub use boss_jobs::car::{PARK_EXPECT, PARK_PROBE, PARK_PROOF_EVENT, PARK_WAITS_ON};

/// The gate-run keys the two non-closing item answers stamp. The
/// auto-park handler copies them onto the car as
/// `boss_jobs::car::PARTIAL_ITEM` / `NO_ITEM_REASON` — NEVER as
/// `backlog_item`, which is the one key the arrival rule follows.
pub use boss_jobs::car::{PARK_ITEM_WAITS, PARK_NO_ITEM, PARK_PARTIAL_ITEM};

/// The gate-run key `--park-after` stamps. The auto-park handler copies
/// it onto the car as the declared `boss_jobs::car::BOARDS_AFTER` edge,
/// which is what the conductor's boarding filter reads.
///
/// WHY THE GATE IS WHERE A CAR SAYS THIS. It is where every other fact
/// about a car is already stated — its summary, its boundary, its item,
/// its proof — so an ordering constraint said here costs the builder one
/// flag on a command they are already typing. The alternatives were
/// measured worse: four cars on 2026-09-10 stated theirs by a human
/// holding the dock, and `--hold` (which stays, as the escape hatch)
/// states only "not yet", never "after what".
///
/// Borrowed from core rather than spelled here: the reader is a
/// dispatcher handler in a crate this one cannot import, and a key that
/// agreed by coincidence would be a hold nothing enforces (§9a).
pub use boss_jobs::car::{
    PARK_ALSO_ANSWERS, PARK_BACKLOG_ITEM, PARK_BOARDS_AFTER, PARK_EXCLUDES, PARK_SUMMARY,
    PARK_TEST, PARK_VERIFIED,
};
/// The gate-run key `--park-bundle-leaves` stamps; auto-park copies it to
/// the car's `bundle_leaves` (design 8d6eff86 D1, backlog 3347506e).
pub use boss_jobs::item_bundle::PARK_BUNDLE_LEAVES;

impl ParkIntent {
    /// True when no `--park-*` flag was given: a plain gate.
    pub fn is_empty(&self) -> bool {
        self.summary.is_none()
            && self.excludes.is_none()
            && self.test.is_none()
            && self.verified.is_none()
            && self.backlog_item.is_none()
            && self.partial_item.is_none()
            && !self.item_waits
            && self.no_item.is_none()
            && self.design.is_none()
            && self.boards_after.is_none()
            && self.also_answers.is_empty()
            && self.bundle_leaves.is_empty()
            && self.probe.is_none()
            && self.expect.is_none()
            && self.proof_event.is_none()
            && self.waits_on.is_empty()
    }

    /// Refuse a PARTIAL intent. Auto-park files a car with a full
    /// receipt, so if any park flag is given the four a receipt needs
    /// must all be given — better a refusal here than a car filed with an
    /// empty boundary or an unproven `verified` line.
    ///
    /// The proof flags have their own two rules, checked first because
    /// they are the cheaper mistake: `--park-probe` and `--park-expect`
    /// go together (a probe with no expectation is `echo hi`, and
    /// `boss prove` refuses that shape too), and a car is EITHER probed
    /// or event-bound — a probe next to a `--park-proof-event` says the
    /// builder did not decide which.
    /// THE SHAPE WARNINGS ON A `--park-probe` (backlog 4fccc595, and
    /// 0df3af1c for the third).
    ///
    /// This door is where the probe that cost 18 hours was ADMITTED, and
    /// the moment a builder is still typing it is the only moment the
    /// shape is cheap to fix — by the time the arrival rule runs the
    /// text, unattended on the forge, nothing there reads a warning. So
    /// the same findings `boss prove`'s `admit` says are said here,
    /// from the one definition in `boss_jobs::probe`. They WARN rather
    /// than refuse, for the reason argued at that door: every detector is
    /// a coarse text scan a false refusal would be too expensive for.
    /// FOUR of the six also fail closed, so the worst they do is strand
    /// a car; the two added by e7cf78c6 — a counted page, a grep for a
    /// bare name — can record a FALSE GREEN, and warn anyway only
    /// because the text cannot tell them from the correct probes that
    /// share their shape. Their wording says so, since that is what a
    /// reader decides on. A seventh joined them on that same footing
    /// (ce72aea9): a caller cleared by counting the machine gate's logged
    /// facts alone, which this door admitted nine times in three days —
    /// and which [`Self::require_complete`] now REFUSES before this list
    /// is read (5605c2b5), so it is never said here.
    pub fn probe_warnings(&self) -> Vec<String> {
        match &self.probe {
            None => Vec::new(),
            Some(probe) => crate::prove::shape_warnings(probe)
                .map(|w| format!("{LAUNCH_WARNING_LEAD}--park-probe {w}"))
                .collect(),
        }
    }

    /// A BARE-NUMBER `--park-expect`, said at the door (421b3032) with
    /// the lead every launch warning carries — `boss prove`'s own text,
    /// minus its speaker, because this line is `boss gate`'s.
    pub fn expect_warning(&self) -> Option<String> {
        let w = self
            .expect
            .as_deref()
            .and_then(crate::prove::bare_number_warning)?;
        let w = w.strip_prefix("boss prove: ").unwrap_or(&w);
        Some(format!("{LAUNCH_WARNING_LEAD}--park-expect {w}"))
    }

    /// THE SHAPE ONLY THE TREE CAN SHOW, said on a `--park-probe`
    /// (backlog 8ac42ee5): a grep whose every match in the file it reads
    /// is a comment. `read` answers a path at the car's own tip, `at`
    /// names that tip — because the comment that defeats a removal probe
    /// is written by the car that does the removing, and this is the
    /// last moment anyone reads a warning about it before an hourly NOT
    /// YET that never clears.
    pub fn tree_warnings(&self, at: &str, read: impl Fn(&str) -> Option<String>) -> Vec<String> {
        self.probe
            .as_deref()
            .and_then(|probe| crate::prove::prose_only_warning(probe, at, read))
            .map(|w| format!("{LAUNCH_WARNING_LEAD}--park-probe {w}"))
            .into_iter()
            .collect()
    }

    /// THE WAIT A PARK DECLARES IS A WHOLE ONE (backlog e9b164a1). Six
    /// cars on 2026-09-23 had waits written after their park with `seen`
    /// null — a declaration nothing observes, which silences the starved
    /// label for good. So a park that declares a wait names its event,
    /// gives the check that sees it, and has a probe whose not-yet it
    /// explains; the field rules (a one-token owner, a `seen` the forge
    /// will run, a positive patience) are the verb's, borrowed whole.
    fn require_an_observed_wait(&self) -> Result<()> {
        let w = &self.waits_on;
        if w.is_empty() {
            return Ok(());
        }
        if w.on.is_none() {
            anyhow::bail!(
                "--park-waits-on-* without --park-waits-on '<event>': a wait must say what \
                 it waits on."
            );
        }
        if w.seen.is_none() {
            anyhow::bail!(
                "--park-waits-on needs --park-waits-on-seen '<shell that exits 0 once the \
                 event is in the record>': a wait nothing observes can never be contradicted, \
                 so it silences the starved label for good (backlog e9b164a1)."
            );
        }
        if self.probe.is_none() {
            anyhow::bail!(
                "--park-waits-on without --park-probe: a declared wait explains a probe's \
                 not-yet, and this car records no probe to say one."
            );
        }
        w.update()
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("--park-waits-on: {e}"))
    }

    pub fn require_complete(&self) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        match (&self.probe, &self.expect) {
            (Some(_), None) => anyhow::bail!(
                "--park-probe needs --park-expect '<string the probe must print>': a probe \
                 asserting nothing is `echo hi`, which exits 0 too. Say what the probe \
                 prints when the change is in production."
            ),
            (None, Some(_)) => anyhow::bail!(
                "--park-expect without --park-probe: there is no command for that string \
                 to come out of. Give --park-probe '<command run against production>'."
            ),
            _ => {}
        }
        self.require_an_observed_wait()?;
        if self.probe.is_some() && self.proof_event.is_some() {
            anyhow::bail!(
                "--park-probe and --park-proof-event together: a car is proven by a probe \
                 the machine can run, OR it waits for an event only a person can observe. \
                 Pick one — if the probe exists, the car is not event-bound."
            );
        }
        if let Some(event) = &self.proof_event
            && let Some((command, place)) =
                boss_jobs::car_qualification::reads_outside_a_worker(event)
        {
            anyhow::bail!(
                "--park-proof-event asks its reader to run `{command}`, which reads {place}, and \
                 nobody can prove a car that way: the proof of an event is recorded only from a \
                 qualification run, in a worker that cannot read {place}.\n\n{roads}\n\n\
                 Measured 2026-12-28 (backlog 5e88f096): car ef74fcf6 landed with such an event, \
                 and the hand door refused it to everyone.",
                roads = boss_jobs::car_qualification::PROOF_ROADS,
            );
        }
        if let Some(probe) = &self.probe
            && let Some(tool) = probe_needs_absent_tool(probe)
        {
            anyhow::bail!(
                "--park-probe invokes `{tool}`, which the FORGE HOST does not have.\n\n\
                 A recorded probe does not run here. It runs on the forge host, as the \
                 low-privilege account boss-probe, in a read-only view of the converged \
                 checkout, when this car's train arrives \
                 (boss prove --from-car --unattended, run by the ops-runner) — a machine \
                 outside the cluster with no \
                 kubeconfig. Measured 2026-09-09 (f9304366): the first two cars ever to \
                 record a probe both used `kubectl`, both were right from this pod, and \
                 both came back as an exit code with empty streams.\n\n\
                 Give a probe the forge can run — the system of record through the reader \
                 the runner puts on the probe's PATH (`{SOR_READER} /api/...`), the forge's \
                 own journal, the converged checkout.\n\n{roads}\n\n\
                 The absence list is infra/forge/host-absent-tools.txt.",
                roads = boss_jobs::car_qualification::PROOF_ROADS,
            );
        }
        if let Some(probe) = &self.probe
            && let Some(verb) = probe_changes_directory(probe)
        {
            anyhow::bail!(
                "--park-probe runs `{verb}`, and a recorded probe does not move: the door \
                 places it in the converged checkout of main.\n\n\
                 It runs on the forge host, as the low-privilege account boss-probe, with \
                 cwd already a read-only view of that checkout \
                 (boss prove --from-car --unattended) — not on this pod, whose checkout \
                 paths the forge does not have. Measured 2026-09-22 (4bb6797c): two cars \
                 recorded `cd /work/boss && git show HEAD:… | grep -q …`, both claims \
                 were true in the converged tree, and both came back as exit 1 with \
                 `cd: /work/boss: No such file or directory`, TROUBLED in the shed.\n\n\
                 Drop the `{verb}`: `git show HEAD:<path>` reads the converged tree from \
                 where the door put you, and a relative path already resolves there.\n\n\
                 The rule is stated with the forge's tool list, \
                 infra/forge/host-absent-tools.txt."
            );
        }
        if let Some(probe) = &self.probe
            && let Some(var) = probe_names_an_actor(probe)
        {
            anyhow::bail!(
                "--park-probe assigns `{var}`, which would name an actor for the `boss` \
                 verbs it runs — and a probe proves, it does not act.\n\n\
                 The forge runs a recorded probe with NO actor in its env, on purpose: the \
                 CLI there refuses an unnamed write by its own rule, and that refusal is \
                 what keeps a probe a read. A `boss` READ needs no actor — it goes out \
                 signed operator:unidentified under the platform's own read role, \
                 {reader_role}, the same one the probe's reader carries (one stderr line \
                 says so). Drop the assignment; if the claim needs a write to be observed, \
                 it is not a probe but an event — record the car as --park-proof-event.\n\n\
                 The rule is stated with the forge's tool list, \
                 infra/forge/host-absent-tools.txt (the `boss` block).",
                reader_role = identity::READER_ROLE
            );
        }
        // THE OTHER HALF OF THE SAME FACT (backlog 371b0443): the forge
        // runs a recorded probe as nobody, so a probe that reads the
        // caller's own queue rehearses as the builder and answers as
        // nobody. Refused here, where re-parking is free.
        if let Some(probe) = &self.probe
            && let Some(marker) = boss_jobs::probe::reads_the_callers_own_queue(probe)
        {
            anyhow::bail!(
                "--park-probe reads `{marker}` — the queue of WHOEVER RUNS IT, so its answer \
                 depends on WHO RUNS IT, not on the change.\n\n\
                 You rehearsed it as yourself. The forge runs a recorded probe with NO actor in \
                 its env (a `boss` read goes out as {unidentified}), so the same text there \
                 reads a different queue — usually an empty one.\n\n\
                 {evidence}\n\n\
                 The rule is boss_jobs::probe::reads_the_callers_own_queue (`{rule}`), and \
                 `boss prove --probe` refuses the same text.",
                unidentified = identity::UNIDENTIFIED,
                evidence = boss_jobs::probe::CALLERS_OWN_QUEUE_EVIDENCE,
                rule = boss_jobs::probe::CALLERS_OWN_QUEUE_RULE,
            );
        }
        // A PROOF IS THE ARTIFACT THAT OBSERVES THE CLAIM (backlog
        // 490acf06): the probe is judged against the sentence it will be
        // recorded as proof of, here, where re-parking is free.
        if let (Some(probe), Some(verified)) = (&self.probe, &self.verified)
            && let Some(words) =
                boss_jobs::probe::a_tree_read_under_a_production_claim(probe, verified)
        {
            anyhow::bail!(
                "--park-verified claims a production behaviour (`{words}`), and --park-probe \
                 reads only the converged tree — so the proof this car would record is a fact \
                 about the source, filed under a sentence about production that nothing \
                 observed.\n\n\
                 {evidence}\n\n\
                 The rule is boss_jobs::probe::a_tree_read_under_a_production_claim (`{rule}`), \
                 and `boss prove --probe` refuses the same pair.",
                evidence = boss_jobs::probe::PRODUCTION_CLAIM_EVIDENCE,
                rule = boss_jobs::probe::PRODUCTION_CLAIM_RULE,
            );
        }
        if let Some(probe) = &self.probe
            && let Some(client) = probe_reads_the_sor_unidentified(probe)
        {
            anyhow::bail!(
                "--park-probe reads the system of record with `{client}` and NO identity, so \
                 it reads as operator:unidentified — and an unidentified reader is answered \
                 with a NARROWER WORLD, silently.\n\n\
                 {}\n\n\
                 Read it as a named reader instead. Any of these is fine:\n  \
                 {SOR_READER} /api/yard/status | grep -q '\"dock_depth\":1'\n  \
                 curl -fsS -H \"x-boss-user: ${SOR_USER_VAR}\" $BOSS_JOBS_URL/api/...\n  \
                 {SOR_READER} /api/yard/status | jq -e '.boarding.dock_depth == 1' \
                 >/dev/null && echo claim:ok\n\n\
                 THE READER DOES THE READ; ANYTHING MAY PARSE ITS STDOUT. `jq` and \
                 `python3` on the right of that pipe are parsers, not readers, and this \
                 check no longer refuses them (5dc5159d) — so reach for the shape that \
                 reads the claim precisely rather than bending it into a `grep -q`, which \
                 is line-based and cannot match a phrase that wraps. Use {SOR_READER} and \
                 not `boss-api` in a PARKED probe: this text runs on the forge, where \
                 {SOR_READER} is in the converged tree and boss-api has never been \
                 measured present (infra/forge/host-absent-tools.txt).\n\n\
                 {SOR_READER} is infra/forge/probe-bin/{SOR_READER}, first on the probe's \
                 PATH in the converged checkout; it is GET-only and signs as a read-scoped \
                 actor the runner supplies (audit-readonly — Read everywhere, write \
                 nowhere).",
                boss_jobs::probe::UNIDENTIFIED_READ_EVIDENCE,
            );
        }
        if let Some(probe) = &self.probe
            && let Some(token) = probe_reads_git_time_with_an_offset(probe)
        {
            anyhow::bail!(
                "--park-probe reads a git date with `{token}`, which carries the committer's \
                 UTC offset — and a probe that compares that string against the system of \
                 record's UTC timestamps lies in BOTH directions.\n\n\
                 {}\n\n\
                 This check refuses the TOKEN, not the compare: whether the string reaches a \
                 `[ ... \\> ... ]` would take a shell parser to know honestly, and the fix is \
                 the same either way. Read the commit time as an epoch (`git log -1 \
                 --format=%ct`), turn the other side into one (`date -u -d \"$ts\" +%s`) \
                 after guarding the empty case, and compare the two integers with `-gt`.\n\n\
                 The rule is boss_jobs::probe::reads_git_time_with_an_offset, and `boss prove` \
                 refuses the same text.",
                boss_jobs::probe::GIT_TIME_STRING_EVIDENCE,
            );
        }
        // THE GATE-LOG-ALONE CLEARANCE, REFUSED HERE (backlog 5605c2b5).
        // It was a warning at this door (ce72aea9), on the argument that a
        // presence claim shares the absence claim's text. Measured: all
        // ten false proofs were parked past that warning, and the
        // unattended door now refuses the shape (d3312446) — so a car
        // parked with it can never be proven by the machine, and this is
        // the last moment re-parking is free. The predicate and rule id
        // are the unattended door's own (§9a).
        if let Some(probe) = &self.probe
            && let Some(kind) = boss_jobs::probe::clears_a_caller_from_the_gate_log_alone(probe)
        {
            anyhow::bail!(
                "--park-probe {heading} — {reading}.\n\n\
                 {evidence}\n\n\
                 The unattended door refuses this text under the rule `{rule}`, so a car \
                 parked with it would never be proven by the machine; this refusal says so \
                 while re-parking is still free. Add the live reading above, with its \
                 coverage, and gate again.\n\n\
                 If the claim is a PRESENCE — the gate DID state this caller, which the log \
                 answers correctly — it is still a probe: assert that the fact is there, and \
                 read the live tally beside it as above, which this rule admits. A \
                 --park-proof-event is no way round: the worker that judges one cannot read \
                 the system of record.",
                heading = boss_jobs::probe::gate_log_alone_heading(kind),
                reading = boss_jobs::probe::gate_log_alone_reading(kind),
                evidence = boss_jobs::probe::GATE_LOG_ALONE_EVIDENCE,
                rule = boss_jobs::probe::GATE_LOG_ALONE_RULE,
            );
        }
        // A PROBE THAT PINS BYTES (backlog 2770eba8): a blob id or digest
        // compared to a literal answers FAILING on correct code after any
        // squash that meets another car's edit to the file. It fails in
        // the false-RED direction and the car can only be re-parked here.
        if let Some(probe) = &self.probe
            && let Some(tool) = boss_jobs::probe::pins_file_bytes(probe)
        {
            anyhow::bail!(
                "--park-probe PINS A FILE'S BYTES — it reads a content id with `{tool}` and \
                 compares it to a literal, so it proves which bytes were checked out, not \
                 that the change works, and any later edit to that file — a rebase, the \
                 train's squash, the next car — turns it red on correct code.\n\n\
                 {evidence}\n\n\
                 The rule is boss_jobs::probe::pins_file_bytes (`{rule}`).",
                evidence = boss_jobs::probe::PINNED_BYTES_EVIDENCE,
                rule = boss_jobs::probe::PINNED_BYTES_RULE,
            );
        }
        let missing: Vec<&str> = [
            ("--park-summary", self.summary.is_none()),
            ("--park-excludes", self.excludes.is_none()),
            ("--park-test", self.test.is_none()),
            ("--park-verified", self.verified.is_none()),
        ]
        .into_iter()
        .filter(|(_, m)| *m)
        .map(|(f, _)| f)
        .collect();
        if missing.is_empty() {
            // Whether the car will carry a proof is judged by
            // `require_provable`, once the car this park lands on has been
            // read (backlog 92a51856) — the flags alone cannot say.
            Ok(())
        } else {
            anyhow::bail!(
                "auto-park needs a full receipt: {} not set. Pass all of \
                 --park-summary / --park-excludes / --park-test / --park-verified, or none.",
                missing.join(", ")
            )
        }
    }

    /// A COMPLETE RECEIPT IS NOT A PROVABLE CAR (backlog 031a3ca9): 65 of
    /// 81 landed cars owed a proof on 2026-11-08 carried neither a probe
    /// nor an event, and this was the door that let them through.
    ///
    /// JUDGED ON THE CAR IT LANDS ON (backlog 92a51856). Until 2026-11-16
    /// this asked `unproven_park` of the flags alone, while the auto-park
    /// handler asked it of the car the green refreshes — so the repair
    /// CLAUDE.md §Doors names, a park-flagged re-gate of a car whose
    /// branch moved, was refused for a car that already carried its probe
    /// unless the probe was typed again. `cars` is the open-car read the
    /// launch guards already take; an unreadable read is empty, which
    /// refuses an unprobed intent — the safe direction.
    pub fn require_provable(&self, cars: &[Value], branch: &str) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let proof = boss_jobs::car::proof_intent(
            self.probe.as_deref(),
            self.expect.as_deref(),
            self.proof_event.as_deref(),
        );
        let car = boss_jobs::car::car_a_park_lands_on(cars, branch);
        // The reader is launching this gate, so its own flags are the
        // remedy and no second verb is named (backlog 6aba2abd).
        match boss_jobs::car::unproven_park(car, &proof, boss_jobs::car::ProofDoor::ThisGate) {
            Some(why) => anyhow::bail!("{why}"),
            None => Ok(()),
        }
    }

    /// Confirm a new explicit early build's answer before spending a
    /// gate. Legacy cars keep their existing park reconciliation.
    pub(crate) fn require_build_answer(&self, cars: &[Value], branch: &str) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        for car in cars.iter().filter(|car| {
            car.pointer("/metadata/branch").and_then(Value::as_str) == Some(branch)
                && !boss_jobs::car::is_landed(car)
        }) {
            crate::car::require_build_answer(
                car,
                &crate::car::ItemAnswer {
                    backlog_item: self.backlog_item.clone(),
                    partial_item: self.partial_item.clone(),
                    no_item: self
                        .no_item
                        .as_ref()
                        .map(|reason| reason.trim().to_string()),
                },
            )?;
        }
        Ok(())
    }

    /// WHICH ITEM DOES THIS CAR FIX — refuse park intent that does not
    /// say. Exactly one answer, and the refusal is syntactic: it reads
    /// the flags given, never the branch name or the diff.
    ///
    /// THE GAP (e1325456, measured 2026-09-10). The edge that closes a
    /// backlog item when its fix lands was optional, so it was omitted:
    /// of 19 open cars only SIX carried `metadata.backlog_item`, and the
    /// thirteen without one left their items open after the fix was live
    /// in production. Nothing detected it — no gate-run carried the link
    /// either (all 619 read), because the flag was simply never typed —
    /// so the residue surfaced as a future session reading an open item
    /// it could not tell was already shipped. That is the re-derivation
    /// CLAUDE.md §Engineering Session Startup step 4 exists to warn
    /// about, and on 2026-09-01 it cost a landed fix rebuilt from a
    /// stale base. Meanwhile the mechanism WORKS when used: two cars
    /// gated with `--park-backlog-item` that evening had their items
    /// close by themselves, with no operator action, while eight others
    /// were closed by hand.
    ///
    /// WHY MORE THAN ONE ANSWER. A refusal that admitted only
    /// `--park-backlog-item` would pressure a builder into linking an
    /// item that should not be linked, and the failure mode would flip
    /// from residue a human notices to a silent premature close:
    ///
    /// - `--park-backlog-item <id>` — this car IS the item's build. The
    ///   arrival rule routes its triage and completes its build, which
    ///   closes it.
    /// - `--park-partial-item <id>` — this car is ONE PIECE of the item.
    ///   The edge is recorded for provenance under its own key, which no
    ///   rule follows, so the item stays open for its other pieces.
    /// - `--park-no-item <reason>` — no item, and which kind of item-less
    ///   car this is.
    /// - `--park-design <id>` — this car builds that DESIGN's plan; the
    ///   item is the one the design's `answers` edge names, read at
    ///   launch and stamped as `backlog_item`. Not a fourth SEMANTICS:
    ///   the same closing edge, named through the packet the builder
    ///   actually has in hand (de6f28d6).
    ///
    /// THE COST OF THE REFUSAL is seconds at the builder's terminal, and
    /// the thing it prevents costs a future session a read — the same
    /// calculus `infra/forge/host-absent-tools.txt` applies to a probe
    /// naming a tool the forge lacks. Its own rule is that a guess which
    /// refuses is worse than the failure it prevents, which is why there
    /// is no heuristic here: title-matching was measured useless on this
    /// very data (car "A red gate receipt names the failing TEST" vs item
    /// "…the failing CHECK", sharing a prefix and differing in the word
    /// that matters), so the builder states the answer or the gate does
    /// not launch.
    pub fn require_item_answer(&self) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let given: Vec<&str> = [
            ("--park-backlog-item", self.backlog_item.is_some()),
            ("--park-partial-item", self.partial_item.is_some()),
            ("--park-no-item", self.no_item.is_some()),
            ("--park-design", self.design.is_some()),
        ]
        .into_iter()
        .filter(|(_, g)| *g)
        .map(|(f, _)| f)
        .collect();
        match given.as_slice() {
            [] => anyhow::bail!(
                "auto-park needs to know WHICH item this car fixes. Pass exactly one of:\n  \
                 --park-backlog-item <id>    this car IS that item's build — the item CLOSES \
                 when the car lands\n  \
                 --park-partial-item <id>    this car is ONE PIECE of that item — the edge is \
                 recorded, the item stays open\n  \
                 --park-no-item \"<reason>\"   this car answers no item — say which kind (asked \
                 for in conversation, found while building something else)\n  \
                 --park-design <id>          this car builds that DESIGN's plan — the item is \
                 the one the design answers, read off the design and closed like the first\n\n\
                 Measured 2026-09-10 (e1325456): 13 of 19 open cars named no item, so the \
                 arrival rule had nothing to route and each item stayed open after its fix was \
                 live in production — the residue CLAUDE.md §Engineering Session Startup step 4 \
                 sends the next session to re-derive by hand."
            ),
            [one] if self.item_waits && *one != "--park-partial-item" => anyhow::bail!(
                "--park-item-waits goes with --park-partial-item, not {one}: it says the \
                 item's other pieces cannot be built until this car lands, and only a partial \
                 car leaves an item with other pieces."
            ),
            [_] => {}
            many => anyhow::bail!(
                "{} together — pass exactly one. Which one decides whether the item CLOSES \
                 when this car lands, so there is nothing to rank: a car is an item's build, \
                 or one piece of it, or answers no item. --park-design is the FIRST of those, \
                 named through the design, so it never rides beside another.",
                many.join(" and ")
            ),
        }
        if let Some(reason) = &self.no_item
            && reason.trim().is_empty()
        {
            anyhow::bail!(
                "--park-no-item needs a reason: which kind of item-less car is this? \
                 \"David asked for it in conversation\", \"found while building <x>\". The \
                 reason IS the answer — without it this is the silent omission again, just \
                 with a flag in front of it."
            );
        }
        for (flag, id) in [
            ("--park-backlog-item", &self.backlog_item),
            ("--park-partial-item", &self.partial_item),
        ] {
            if let Some(id) = id
                && id.trim().is_empty()
            {
                anyhow::bail!(
                    "{flag} names no item: a blank id passes the ref check as \"no claim to \
                     check\" (migration 104) and records nothing. Give the item's id, or \
                     --park-no-item \"<reason>\"."
                );
            }
        }
        // A blank design has its OWN refusal, because it fails a step
        // earlier than a blank item: there is no packet to read the
        // `answers` edge off, so the car would launch having answered
        // the item question with nothing.
        if let Some(design) = &self.design
            && design.trim().is_empty()
        {
            anyhow::bail!(
                "--park-design names no design: there is no packet to read the answered item \
                 off, so this car would launch having answered the item question with \
                 nothing. Give the design-doc's id, or name the item directly with \
                 --park-backlog-item <id>."
            );
        }
        // The ordering edge gets its own refusal, because a blank one
        // fails DIFFERENTLY from a blank item: the ref check reads `''`
        // as "no claim to check" (104), so the car would be filed with a
        // constraint the dock cannot see and the builder would believe it
        // was held. A hold nobody enforces is worse than no hold.
        if let Some(after) = &self.boards_after
            && after.trim().is_empty()
        {
            anyhow::bail!(
                "--park-after names no car: a blank id passes the ref check as \"no claim to \
                 check\" (migration 104), so this car would be filed with an ordering \
                 constraint the dock cannot see and would board in the next window. Give the \
                 car's id, or drop the flag."
            );
        }
        self.require_also_answers_fit()?;
        self.require_bundle_leaves_fit()
    }

    /// `--park-bundle-leaves` (design 8d6eff86 D1, backlog 3347506e), each
    /// '<full member id>|<reason>'. Refused here rather than an hour later
    /// on a dispatcher run: auto-park re-checks every leave with
    /// `checked_park_coverage`, which reads only a canonical full id and a
    /// reason of 1–`WHY_MAX_CHARS` characters. Beside `--park-no-item` a
    /// leave has no parent to belong to.
    fn require_bundle_leaves_fit(&self) -> Result<()> {
        if self.bundle_leaves.is_empty() {
            return Ok(());
        }
        if self.no_item.is_some() {
            anyhow::bail!(
                "--park-bundle-leaves beside --park-no-item: a leave is a member of the bundle \
                 this car's item heads, and --park-no-item names no item. Name the bundle's \
                 parent with --park-backlog-item."
            );
        }
        let max = boss_jobs::item_bundle::WHY_MAX_CHARS;
        for (raw, (member, reason)) in self.bundle_leaves.iter().zip(self.leave_entries()) {
            let full = uuid::Uuid::try_parse(&member)
                .ok()
                .filter(|id| id.hyphenated().to_string() == member);
            if full.is_none() {
                anyhow::bail!(
                    "--park-bundle-leaves '{raw}' names no full member id: write \
                     '<full member id>|<reason>'. Auto-park reads only a canonical full id, so \
                     a short one would be refused on green, an hour from now."
                );
            }
            if reason.is_empty() || reason.chars().count() > max {
                anyhow::bail!(
                    "--park-bundle-leaves '{raw}' needs a reason of 1–{max} characters after \
                     the '|': why this member stays open is the record the next triage reads \
                     (design 8d6eff86 D2)."
                );
            }
        }
        Ok(())
    }

    /// `--park-bundle-leaves` read as `(member, reason)`, each trimmed, in
    /// the order given; the first '|' divides them, so a reason may hold
    /// one. An entry with no '|' reads as a member with no reason.
    pub fn leave_entries(&self) -> Vec<(String, String)> {
        self.bundle_leaves
            .iter()
            .map(|leave| {
                let (member, reason) = leave.split_once('|').unwrap_or((leave.as_str(), ""));
                (member.trim().to_string(), reason.trim().to_string())
            })
            .collect()
    }

    /// `--park-also-answers` beside the item answer (a994f533). Three
    /// shapes are refused, each for a reason the arrival would otherwise
    /// act on silently: beside `--park-no-item` the car says it answers
    /// no item while closing one; a blank id passes the ref check as "no
    /// claim to check" (migration 104) and records nothing; and the car's
    /// own item listed again is either a repeat of the closing edge or,
    /// against `--park-partial-item`, a contradiction of "leave it open".
    fn require_also_answers_fit(&self) -> Result<()> {
        if self.also_answers.is_empty() {
            return Ok(());
        }
        if self.no_item.is_some() {
            anyhow::bail!(
                "--park-also-answers beside --park-no-item: the car would say it answers no \
                 item while the arrival rule closes the ones listed. Name the item this car \
                 builds with --park-backlog-item (or --park-partial-item) instead."
            );
        }
        if self.also_answers.iter().any(|id| id.trim().is_empty()) {
            anyhow::bail!(
                "--park-also-answers names no item: a blank id passes the ref check as \
                 \"no claim to check\" (migration 104) and records nothing. Give each \
                 item's id."
            );
        }
        let own = [&self.backlog_item, &self.partial_item];
        if let Some(id) = self
            .also_answers
            .iter()
            .find(|id| own.iter().any(|o| o.as_deref() == Some(id.as_str())))
        {
            anyhow::bail!(
                "--park-also-answers {id} is already this car's own item: list only the \
                 OTHER items it answers. Against --park-partial-item it would also close \
                 the item that flag says to leave open."
            );
        }
        // THE BUNDLE'S SIZE (backlog c6e4d75e): the car's own item, by
        // whichever answer named it, plus each listed id ONCE — the car's
        // edge keeps each id once (`boss_jobs::car::also_answers`), so a
        // repeat is no extra member.
        let own = usize::from(
            self.backlog_item.is_some() || self.partial_item.is_some() || self.design.is_some(),
        );
        let listed = self
            .also_answers
            .iter()
            .map(|id| id.trim())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let max = boss_jobs::car::BUNDLE_MAX_ITEMS;
        if own + listed > max {
            anyhow::bail!(
                "--park-also-answers: this car would carry {} items, and a car carries at most \
                 {max} (boss_jobs::car::BUNDLE_MAX_ITEMS, backlog c6e4d75e). A bundle is gated \
                 once and reviewed once, member by member; split it into cars of at most {max} \
                 items, each gated on its own.",
                own + listed
            );
        }
        Ok(())
    }

    /// Every packet id a park intent names, with the flag that named it:
    /// the item this car closes or is a piece of, the design whose plan
    /// it builds, and the car it boards behind. Each is a reference the auto-park handler will write as a
    /// job edge ON GREEN — an hour after this terminal, where a bad id is
    /// a refused edge on a dispatcher run and not a word to the builder.
    /// So the launcher resolves them now: `unresolvable` returns the ones
    /// `exists` cannot find, and the caller refuses before a slot is
    /// spent. Measured 2026-09-12: a builder passed a `--park-backlog-item`
    /// id they had typed rather than read; the gate launched, and only a
    /// read of the packet afterwards caught it (CLAUDE.md memory: never
    /// write a sha you did not read — an id is a sha).
    /// Replace a named ref with the id the system of record resolved it
    /// to — the full id the auto-park handler's routing requires.
    pub fn set_named_ref(&mut self, flag: &str, full: String) {
        match flag {
            "--park-backlog-item" => self.backlog_item = Some(full),
            "--park-partial-item" => self.partial_item = Some(full),
            "--park-design" => self.design = Some(full),
            "--park-after" => self.boards_after = Some(full),
            _ => {}
        }
    }

    /// The `--park-also-answers` twin of [`Self::set_named_ref`]: that
    /// flag names several packets, so the one to replace is found by the
    /// id TYPED rather than by the flag.
    pub fn set_also_answer(&mut self, typed: &str, full: String) {
        if let Some(slot) = self.also_answers.iter_mut().find(|id| id.as_str() == typed) {
            *slot = full;
        }
    }

    pub fn named_refs(&self) -> Vec<(&'static str, &str)> {
        [
            ("--park-backlog-item", self.backlog_item.as_deref()),
            ("--park-partial-item", self.partial_item.as_deref()),
            ("--park-design", self.design.as_deref()),
            ("--park-after", self.boards_after.as_deref()),
        ]
        .into_iter()
        .chain(
            self.also_answers
                .iter()
                .map(|id| ("--park-also-answers", Some(id.as_str()))),
        )
        .filter_map(|(f, v)| v.map(|v| (f, v)))
        .filter(|(_, v)| !v.trim().is_empty())
        .collect()
    }

    /// The ITEMS this car names — [`Self::named_refs`] without
    /// `--park-after`, which names a car to board behind. These are the
    /// members a bundle's trust-area guard judges (backlog c6e4d75e).
    pub fn item_members(&self) -> Vec<(&'static str, &str)> {
        self.named_refs()
            .into_iter()
            .filter(|(flag, _)| *flag != "--park-after")
            .collect()
    }

    /// The items this car CLOSES when it lands, each once, with the words
    /// that named it: its own item (`--park-backlog-item`, or the design
    /// `design` that resolved to it) and every `--park-also-answers` id,
    /// which the arrival rule closes the same way. `--park-partial-item`
    /// closes nothing (backlog 1674441a, review 61b4080b finding 1).
    pub fn closing_items(&self, design: Option<&str>) -> Vec<(String, &str)> {
        let own = self.backlog_item.as_deref().map(|id| {
            let words = match design {
                Some(design) => format!("--park-design {design}"),
                None => format!("--park-backlog-item {}", id.trim()),
            };
            (words, id.trim())
        });
        let also = self
            .also_answers
            .iter()
            .map(|id| (format!("--park-also-answers {}", id.trim()), id.trim()));
        let mut closes: Vec<(String, &str)> = Vec::new();
        for (words, id) in own.into_iter().chain(also) {
            if !id.is_empty() && !closes.iter().any(|(_, seen)| *seen == id) {
                closes.push((words, id));
            }
        }
        closes
    }

    pub fn unresolvable(&self, exists: impl Fn(&str) -> bool) -> Vec<(&'static str, String)> {
        self.named_refs()
            .into_iter()
            .filter(|(_, id)| !exists(id))
            .map(|(f, id)| (f, id.to_string()))
            .collect()
    }

    /// The metadata patch to MERGE onto the gate-run — only the fields
    /// set, keyed `park_*` so the auto-park handler reads them on green.
    pub fn metadata_patch(&self) -> Result<Value> {
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: &Option<String>| {
            if let Some(v) = v {
                m.insert(k.to_string(), json!(v));
            }
        };
        put(PARK_SUMMARY, &self.summary);
        put(PARK_EXCLUDES, &self.excludes);
        put(PARK_TEST, &self.test);
        put(PARK_VERIFIED, &self.verified);
        put(PARK_BACKLOG_ITEM, &self.backlog_item);
        put(PARK_PARTIAL_ITEM, &self.partial_item);
        put(PARK_NO_ITEM, &self.no_item);
        put(PARK_BOARDS_AFTER, &self.boards_after);
        put(PARK_PROBE, &self.probe);
        put(PARK_EXPECT, &self.expect);
        put(PARK_PROOF_EVENT, &self.proof_event);
        if !self.waits_on.is_empty() {
            let w = self
                .waits_on
                .update()
                .context("serializing park-file waits_on")?;
            m.insert(PARK_WAITS_ON.to_string(), w);
        }
        if self.item_waits {
            m.insert(PARK_ITEM_WAITS.to_string(), json!(true));
        }
        if !self.also_answers.is_empty() {
            m.insert(PARK_ALSO_ANSWERS.to_string(), json!(self.also_answers));
        }
        // A gate that declares the car's members states its leaves too,
        // an empty list when it leaves none: auto-park copies the leaves
        // only when this key is stamped, so omitting it let a re-gate
        // answering every member keep a displaced leave on the car (review
        // fe7a7ddc on 82cea0a5). No member declared stamps no key, and a
        // legacy receipt keeps what the car holds.
        if !self.bundle_leaves.is_empty() || !self.also_answers.is_empty() {
            // The shape auto-park copies to the car's `bundle_leaves` and
            // `checked_park_coverage` reads: exactly `member` and `reason`.
            let leaves: Vec<Value> = self
                .leave_entries()
                .into_iter()
                .map(|(member, reason)| json!({ "member": member, "reason": reason }))
                .collect();
            m.insert(PARK_BUNDLE_LEAVES.to_string(), Value::Array(leaves));
        }
        Ok(Value::Object(m))
    }

    /// The patch that REMOVES park intent from a gate-run: every
    /// `park_*` key set to null, which the metadata door deletes. Applied
    /// to a reused packet when its branch has landed, so intent stamped
    /// before the landing cannot survive it (610537b2).
    pub fn clear_patch() -> Value {
        json!({
            "park_summary": Value::Null,
            "park_excludes": Value::Null,
            "park_test": Value::Null,
            "park_verified": Value::Null,
            "park_backlog_item": Value::Null,
            PARK_PARTIAL_ITEM: Value::Null,
            PARK_ITEM_WAITS: Value::Null,
            PARK_NO_ITEM: Value::Null,
            PARK_BOARDS_AFTER: Value::Null,
            PARK_PROBE: Value::Null,
            PARK_PROBE_UNPRODUCED: Value::Null,
            PARK_EXPECT: Value::Null,
            PARK_PROOF_EVENT: Value::Null,
            PARK_WAITS_ON: Value::Null,
            PARK_ALSO_ANSWERS: Value::Null,
            PARK_BUNDLE_LEAVES: Value::Null,
        })
    }
}

/// Read only the fixed, bounded jobs-list sample as the gate caller.
/// The supplied probe and its query are never executed or forwarded.
async fn park_probe_key_sample(
    http: &crate::machine_http::MachineClient,
    park: &ParkIntent,
) -> Option<Value> {
    use boss_jobs::probe::{KEY_SAMPLE_ROWS, record_kinds_read, unproduced_keys};

    let Some(probe) = park.probe.as_deref() else {
        return park.proof_event.is_some().then(|| json!([]));
    };
    let kinds = record_kinds_read(probe);
    if kinds.is_empty() {
        eprintln!("boss gate: probe key check not applicable (no literal kind= job-list read)");
    }
    let mut samples = Vec::new();
    for kind in &kinds {
        let path = format!("/api/jobs?kind={kind}&order=newest&limit={KEY_SAMPLE_ROWS}&full=true");
        let reply = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            api(http, reqwest::Method::GET, &path, None),
        )
        .await;
        if let Ok(Ok(Some(body))) = reply
            && body
                .get("data")
                .and_then(Value::as_array)
                .is_some_and(|rows| {
                    rows.iter()
                        .all(|row| row.get("kind").and_then(Value::as_str) == Some(kind.as_str()))
                })
        {
            samples.push((kind.as_str(), body));
        }
    }
    let readable: Vec<_> = samples.iter().map(|(kind, value)| (*kind, value)).collect();
    let findings = unproduced_keys(probe, &readable);
    for finding in &findings {
        match &finding.key {
            Some(key) => eprintln!(
                "{LAUNCH_WARNING_LEAD}--park-probe names key {key}, absent from all {} sampled {} packets",
                finding.sampled, finding.kind
            ),
            None => eprintln!("boss gate: probe key sample for {} is unread", finding.kind),
        }
    }
    Some(json!(findings))
}

/// A CAR THAT CLOSES A BUNDLE'S PARENT NAMES EVERY MEMBER (backlog
/// 1674441a, design 8d6eff86 D1).
///
/// `boss bundle` records the members on the parent and blocks each on
/// it, and the parent's car is meant to carry them on
/// `--park-also-answers`, which the arrival rule closes on merge. Nothing
/// read the record back against the car: car 98c4dd89 named only bundle
/// 2ac825b9, parked clean, merged in #2096 and closed the parent, and the
/// wait-clear lifted member a4710bb8 onto the build-ready backlog with
/// nothing to close it. Thirteen members stood that way on 2026-12-02.
/// The gate is the first place that holds both the approval (the
/// parent's `bundle`) and the delivery claim (the car's links), so it
/// refuses here, before anything is filed.
///
/// EVERY ITEM THE CAR CLOSES, by whichever flag named it (review 61b4080b
/// finding 1). The arrival rule closes `also_answers` exactly as it
/// closes `backlog_item`, so a parent riding `--park-also-answers` beside
/// its lead member strands the rest the same way; and a member still
/// waiting on its open parent, closed by a car that names no parent, is
/// pointed at the parent's car. A member whose wait has already cleared
/// (its parent closed) stands alone, and its own car may close it.
/// `--park-partial-item` closes nothing, so a car that does not answer
/// every member names the parent there: the parent and its members stay
/// open for the car that does. This gate records no leave.
///
/// ONE DEFINITION (CLAUDE.md §9a). The coverage judgement is
/// `boss_jobs::item_bundle::checked_park_coverage`, the one auto-park
/// reads a declaration with (car 911af426): a member is answered only by
/// its own id on the car's edge (the parent's close delivers none, D5).
/// A record it cannot read, and a closing item it did not read, are
/// refused rather than read as no bundle.
pub fn bundle_closure_refusal(
    park: &ParkIntent,
    design: Option<&str>,
    read: &std::collections::BTreeMap<String, Value>,
) -> Option<String> {
    let named: Vec<&str> = park
        .item_members()
        .into_iter()
        .map(|(_, id)| id.trim())
        .collect();
    let findings = bundle_closure_findings(
        &park.closing_items(design),
        &named,
        &park.leave_entries(),
        read,
    );
    (!findings.is_empty()).then(|| {
        format!(
            "boss gate: REFUSED — this car would close a bundle parent without each member, \
             or a member without its parent:\n{}\n  When a parent closes, each member's wait \
             lifts, and a member the car does not close stays open with nothing to close it \
             (backlog 1674441a: bundle 2ac825b9 left a4710bb8 that way). Name each member this \
             car answers on --park-also-answers beside the parent, and the arrival rule closes \
             it on merge; a member already closed another way rides there too, and the car \
             records that it answers it. A member this car deliberately leaves open rides \
             --park-bundle-leaves '<member>|<reason>' instead (design 8d6eff86 D1): it stays \
             open with its reason on the car. A car that answers none of them names the parent \
             with --park-partial-item: the parent and its members stay open for the car that \
             does.",
            bullets(&findings)
        )
    })
}

/// `boss park`'s half of [`bundle_closure_refusal`] (review 61b4080b
/// finding 2), judged on the car AS IT WILL STAND (review a1f77195 N1,
/// N2): `closes` is every item that car closes on merge, with the words
/// that name it — the `--backlog-item` a car it files carries, or the
/// `backlog_item` and `also_answers` a car it finishes or refreshes
/// already carries, since this verb writes no item onto an existing car.
/// `named` is every item the car names, closing or not; `read` the
/// metadata of each closing item read, keyed by its full id.
pub fn park_bundle_closure_refusal(
    closes: &[(String, &str)],
    named: &[&str],
    leaves: &[(String, String)],
    read: &std::collections::BTreeMap<String, Value>,
) -> Option<String> {
    let findings = bundle_closure_findings(closes, named, leaves, read);
    (!findings.is_empty()).then(|| {
        format!(
            "boss park: REFUSED — this car would close a bundle parent without each member, \
             or a member without its parent:\n{}\n  This verb writes no also_answers: a car \
             it files carries only its --backlog-item, and a car it finishes or refreshes \
             keeps the edges it already carries. A member the car does not close stays open \
             with nothing to close it once the parent closes (backlog 1674441a). Park it \
             through boss gate instead, whose --park-also-answers writes each member the car \
             answers onto this car, or whose --park-partial-item leaves the parent open for \
             the car that does.",
            bullets(&findings)
        )
    })
}

fn bullets(lines: &[String]) -> String {
    lines
        .iter()
        .map(|line| format!("  - {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The pure judgement both doors share: for each item the car closes
/// (`closes`, with the words that named it), what strands a member.
/// `named` is every item the car names, closing or not; `leaves` the
/// members the car deliberately leaves open, `(member, reason)` (design
/// 8d6eff86 D1, backlog 3347506e); `read` is the metadata of each packet
/// read, keyed by its full id. Each leave goes to the parent whose bundle
/// holds it, judged there by `checked_park_coverage` (exactly once, a
/// reason, a member); one that no closing parent holds is a finding.
fn bundle_closure_findings(
    closes: &[(String, &str)],
    named: &[&str],
    leaves: &[(String, String)],
    read: &std::collections::BTreeMap<String, Value>,
) -> Vec<String> {
    use boss_jobs::item_bundle::{BUNDLE, bundled_into, closing_parent_coverage, members};
    let same = |a: &str, b: &str| a == b || (a.len() >= 8 && b.starts_with(a));
    let mut findings = Vec::new();
    let mut placed = vec![false; leaves.len()];
    let close_ids: Vec<&str> = closes.iter().map(|(_, id)| *id).collect();
    for (words, id) in closes {
        let Some(md) = read.get(*id) else {
            findings.push(format!(
                "{words}: this verb could not read it, and a record it could not read is not \
                 an item without a bundle"
            ));
            continue;
        };
        if md.get(BUNDLE).is_some() {
            let held = members(md).unwrap_or_default();
            if let Err(why) = closing_parent_coverage(id, md, &close_ids, leaves, &mut placed) {
                let listed = md[BUNDLE]["members"].as_array().map_or(0, Vec::len);
                let missing: Vec<&str> = held
                    .iter()
                    .copied()
                    .filter(|m| !closes.iter().any(|(_, c)| c == m))
                    .filter(|m| !leaves.iter().any(|(left, _)| left == m))
                    .collect();
                findings.push(if held.len() == listed && !missing.is_empty() {
                    format!(
                        "{words} closes bundle parent {id}; members this car does not close \
                         ({})",
                        missing.join(", ")
                    )
                } else if held.len() == listed {
                    // Every member is named, but not as the record allows:
                    // twice, or left without a reason.
                    format!("{words} closes bundle parent {id}: {why}")
                } else {
                    format!(
                        "{words} closes bundle parent {id}, whose record cannot be judged: {why}"
                    )
                });
            }
        }
        if let Some(parent) = bundled_into(md)
            && boss_jobs::block::waits_on(md).is_some_and(|edge| same(edge, parent))
            && !named.iter().any(|n| same(n, parent) || same(parent, n))
        {
            findings.push(format!(
                "{words} is a member of bundle {parent} and still waits on it; close it on the \
                 parent's car: --park-backlog-item {parent} with {id} on --park-also-answers"
            ));
        }
    }
    // A leave no closing parent holds records a reason against nothing
    // (D1: the gate "refuses a leave naming a non-member").
    for ((member, _), placed) in leaves.iter().zip(placed) {
        if !placed {
            findings.push(format!(
                "--park-bundle-leaves {member}: not a member of any bundle parent this car \
                 closes. A leave names a member of the parent the car closes; this car closes \
                 none whose bundle holds it."
            ));
        }
    }
    findings
}

/// The id a read packet carries (a prefix resolves to its full id),
/// keyed to its metadata, for [`bundle_closure_refusal`]. Every named
/// packet goes in, whichever flag named it (review 61b4080b finding 3).
pub fn record_read(
    read: &mut std::collections::BTreeMap<String, Value>,
    typed: &str,
    packet: &Value,
) {
    let id = packet
        .get("data")
        .unwrap_or(packet)
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(typed);
    read.insert(id.to_string(), packet_metadata(packet));
}

/// A packet's metadata, whether the jobs API wrapped the job in `data` or
/// not — the same unwrapping `item_a_design_answers` reads through.
pub(crate) fn packet_metadata(packet: &Value) -> Value {
    packet
        .get("data")
        .unwrap_or(packet)
        .get("metadata")
        .cloned()
        .unwrap_or(Value::Null)
}

/// THE ITEM A DESIGN'S CAR CLOSES — read off the design, not typed
/// (backlog de6f28d6).
///
/// A design's plan is built by cars, and the builder of one has the
/// DESIGN in hand, not the item that routed to it. So the two cars
/// measured on 2026-09-19 (2ef08389 for design 0524fc95, 6ca4cb63 for
/// 01c3cc3f) were parked `--park-no-item` naming the design, and the
/// items those designs answered — e38693d2 and ba429e7f — stayed at
/// `build (ready)` after the change landed in #472 and #474, with no
/// open car naming them. An operator completed both build steps by
/// hand. Nothing was missing from the record: `design-doc.answers` is a
/// declared, ref-checked job edge (migration
/// 20260915023329-a-design-doc-names-the-feedback-it-answers) pointing
/// at exactly that packet. It was never read at park time.
///
/// ONE RESOLUTION, NO NEW RULE. This returns the item, the launcher
/// stamps it as `park_backlog_item`, and the merged rule
/// (`complete-feedback-branch-on-car-merged`) closes it the way it
/// closes every other linked item. The alternative — the design's
/// `Settled` step completing the answered item once every car in its
/// plan merged — needs a second rule, a notion of "every car in the
/// plan" that nothing records, and fires at a moment no car owns.
///
/// SINGULAR, because the edge is. `design-doc.answers` is declared
/// `job_id`, not `job_id_list`, and measured 2026-09-22 across all 46
/// design-doc packets: 18 carry one id, 28 carry none, none carries a
/// list. A design answers at most one packet, so this returns at most
/// one item and the flag needs no iteration.
pub fn item_a_design_answers(given: &str, packet: &Value) -> Result<String> {
    let job = packet.get("data").unwrap_or(packet);
    match job.get("kind").and_then(Value::as_str) {
        Some("design-doc") => {}
        Some(other) => bail!(
            "--park-design {given} is a {other} packet, not a design-doc. The flag names the \
             DESIGN whose plan this car builds; to name the item itself, pass \
             --park-backlog-item {given}."
        ),
        None => bail!("--park-design {given}: the system of record answered a packet with no kind"),
    }
    match crate::design::answers_edge(job) {
        Some(item) => Ok(item.to_string()),
        // 28 of 46 designs are in this shape, so it is the ordinary
        // answer and not a malformed packet: say which flag takes over.
        None => bail!(
            "--park-design {given} answers no packet: it was filed without --answers, so \
             nothing ties its plan to a backlog item and there is no item for this car to \
             close. Name the item with --park-backlog-item <id>, or say \
             --park-no-item \"<reason>\"."
        ),
    }
}

/// The env var a dispatched builder exports so the gate it launches
/// names the run that launched it (`boss dispatch` prints the id).
pub(crate) const AGENT_RUN_ENV: &str = boss_jobs::car_release::AGENT_RUN_ENV;

/// The key the run's id rides under on the gate-run — the `link` the
/// landing rule's `jobs.complete_linked_step` follows. Defined ONCE,
/// in core, because the step PUT now carries the same key forward
/// (backlog b91a2103) and a second spelling here could drift from the
/// one the server protects (CLAUDE.md §9a — collapse, do not pin).
pub(crate) const AGENT_RUN_KEY: &str = boss_jobs::agent_runs::EDGE_KEY;

/// PURE: the park keys a submission writes: what THIS command states, and
/// a null for every key it does not, so nothing a reused packet had saved
/// is carried into the gate.
fn submitted_park(park_patch: &Value) -> serde_json::Map<String, Value> {
    let mut patch = ParkIntent::clear_patch()
        .as_object()
        .cloned()
        .unwrap_or_default();
    patch.extend(park_patch.as_object().cloned().unwrap_or_default());
    patch
}

/// PURE: why this launch may not test the car waiting at the Testing
/// station: it states no park intent (`car::bare_test_refusal`).
///
/// ONLY THE COMMAND'S OWN INTENT COUNTS (review 6d40afb6 F1). A reused
/// packet may hold intent an earlier launch saved, but the submission
/// clears it ([`submitted_park`]) and [`car_into_gate`] binds the step on
/// the command's, so admitting on the saved one bought a green that left
/// the station's visit open. A packet already submitted, or with a Job,
/// returned before this is asked: following a gate needs no intent.
fn unstated_test_refusal(park: &ParkIntent, open_cars: &[Value], branch: &str) -> Option<String> {
    if !park.is_empty() {
        return None;
    }
    crate::car::bare_test_refusal(open_cars, branch)
}

/// THE CAR STANDS AT ITS GATE WHILE THE GATE HOLDS IT (backlog 68a8726e,
/// design 689d1f7f car 1). A launch that carries a park intent — the
/// gate whose green will finish the branch's car — moves that car from
/// `build` into `gate` (`crate::car::into_gate`): build handed in with
/// the stated test, gate stamped with this gate-run and claimed. A plain
/// gate moves nothing, because its green finishes no car and would leave
/// one standing in a gate that had ended.
///
/// BEST EFFORT, like every record a launch makes: the gate is the work,
/// and a car that could not be moved is still finished by the green.
async fn car_into_gate(
    branch: &str,
    packet: &str,
    sha: &str,
    park: &ParkIntent,
    agent_run: Option<&Value>,
    now: chrono::DateTime<chrono::Utc>,
) {
    if park.is_empty() {
        return;
    }
    let test = park
        .test
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "handed to gate-run {packet} at {sha}; no test was stated at launch (the \
                 gate's receipt names every check it ran)"
            )
        });
    let run = agent_run
        .and_then(|v| v.get(AGENT_RUN_KEY))
        .and_then(Value::as_str);
    // The change this gate builds — what tells a repair's launch (another
    // run, the same item) from a stranger's on a car it does not own.
    let item = park
        .backlog_item
        .as_deref()
        .or(park.partial_item.as_deref());
    let door = match jobs_base().and_then(|base| crate::steps::Wire::at(base, identity::caller())) {
        Ok(door) => door,
        Err(e) => {
            eprintln!(
                "boss gate: the branch's car was not moved into the gate ({e:#}) — the gate runs \
                 anyway, and its green still finishes the car"
            );
            return;
        }
    };
    let moved = crate::car::into_gate(&door, branch, packet, sha, &test, run, item, now).await;
    match moved {
        Ok(Some(car)) => {
            println!(
                "boss gate: car {} for {branch} is at its gate, held by gate-run {}",
                &car[..8.min(car.len())],
                &packet[..8.min(packet.len())]
            );
            gate_run_fulfils(&door, &car, packet).await;
        }
        Ok(None) => {}
        Err(e) => eprintln!(
            "boss gate: the branch's car was not moved into the gate ({e:#}) — the gate runs \
             anyway, and its green still finishes the car"
        ),
    }
}

/// THE GATE-RUN IS ADMITTED AS THE CHILD OF THE CAR'S GATE STEP (design
/// 689d1f7f car 2, backlog a3a367e4). Once the car reads back carrying
/// this launch's stamp, the gate-run records the R8 edge to that step
/// (`boss_jobs::fulfils`), and its verdict follows the edge to the step
/// instead of scanning every open car for the branch.
///
/// READ BACK, NOT ASSUMED: the edge is derived from the car as it reads
/// now (`car::gate_edge`), so a stamp that lost to an ending or a newer
/// launch writes no edge. BEST EFFORT, like the move itself: a gate-run
/// without the edge is exactly a gate-run launched before this car, and
/// its verdict still finds the car by the scan (the cutover path).
async fn gate_run_fulfils(door: &crate::steps::Wire, car: &str, packet: &str) {
    match crate::car::fulfils_from_read_back(door, car, packet).await {
        Ok(true) => println!(
            "boss gate: gate-run {} fulfils car {}'s gate step — its verdict completes or hands \
             back that step",
            &packet[..8.min(packet.len())],
            &car[..8.min(car.len())]
        ),
        Ok(false) => eprintln!(
            "boss gate: car {} no longer reads as held by gate-run {} — no edge written; the \
             verdict finds the car by its branch",
            &car[..8.min(car.len())],
            &packet[..8.min(packet.len())]
        ),
        Err(e) => eprintln!(
            "boss gate: the gate-run's edge to car {} was not written ({e:#}) — the verdict \
             finds the car by its branch instead",
            &car[..8.min(car.len())]
        ),
    }
}

/// The merging PATCH that records the run, or `None` when nothing
/// names one. A blank value is nothing: an `export BOSS_AGENT_RUN=`
/// must not stamp an empty edge the handler would refuse as unusable.
///
/// A NON-UUID IS A REFUSAL, not a stamp (car 3, backlog cb78818d —
/// car 2's loose end). The landing handler skips a link that is not a
/// full Job id with a warn in the dispatcher's journal, which the
/// builder never reads: the gate would go green, the run would sit at
/// `building` until the silence rule aged it out as died, and nothing
/// would say the export was the 8-character prefix the prompt's
/// `boss dispatch:` line prints. The shape here is the handler's own
/// (`jobs_complete_linked_step::unusable_link`), and the refusal is
/// raised before any packet is filed.
/// The warning a park-intent gate leaves when NO run claims it.
///
/// WHY (backlog c8703bee). A gate carrying `--park-*` flags is an
/// agent's car by construction — a hand gate does not park one. When
/// `BOSS_AGENT_RUN` is unset, the gate-run records `agent_run` none,
/// `agent-run-lands-on-gate-green` has no edge to follow, and the run
/// sits at `building` until the silence rule ages it out as **died** —
/// recording successful work as a failure and losing its cost from the
/// table the claim door reads. Measured on three runs (25b148a2,
/// f9d658dc, c6d8060a): all three built cars whose gates went green,
/// all three gate-runs carry `agent_run` none. One builder said so in
/// its own handback; the other two would have died silently.
///
/// A MALFORMED export is already refused above. ABSENCE was silent,
/// which is the harder half: nothing distinguishes "hand gate, no run
/// exists" from "dispatched run whose id never reached the shell".
///
/// A WARNING, NOT A REFUSAL. Hand-gating a car with park flags is
/// legitimate — an operator repairing someone else's work does exactly
/// that — and the refusal one function down already says "or unset it
/// for a hand gate". So this says what will happen and lets it happen.
pub(crate) fn no_run_warning(has_park_intent: bool, run: Option<&Value>) -> Option<String> {
    if !has_park_intent || run.is_some() {
        return None;
    }
    Some(format!(
        "boss gate: WARNING — this gate parks a car and no run claims it \
         ({AGENT_RUN_ENV} is unset). The gate-run will record `{AGENT_RUN_KEY}` none, so \
         a dispatched run cannot land on the green and ages into `died` at the silence \
         bound — successful work recorded as a failure (backlog c8703bee). If you were \
         dispatched, the id is in the `== THE RUN ==` section of your prompt; export it \
         and gate again. If you are hand-gating, this is expected and nothing is wrong."
    ))
}

pub(crate) fn agent_run_patch(env: Option<String>) -> Result<Option<Value>> {
    let Some(id) = env.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    if uuid::Uuid::try_parse(&id).is_err() || id.len() != 36 {
        anyhow::bail!(
            "{AGENT_RUN_ENV}={id:?} is not a full agent-run id ({} chars): the landing \
             rule follows `{AGENT_RUN_KEY}` only when it is the 36-character id `boss \
             dispatch` printed under THE RUN — export that, or unset it for a hand gate",
            id.len()
        );
    }
    Ok(Some(json!({ AGENT_RUN_KEY: id })))
}

/// The run this gate was launched for, and the merging PATCH that records
/// on it that its car was HANDED TO THE GATE — `None` for a hand gate,
/// which names no run (backlog a99dd722).
///
/// Built from the server's receipt of the durable submission, never from
/// this process's own idea of what it sent: the record is the receipt
/// copied ([`boss_jobs::gate_handoff::record`]), so a receipt that is not
/// an exact acceptance naming this run is an `Err` and records nothing.
/// The run then keeps its slot against the concurrent-run cap until it
/// closes, which is today's behaviour and the direction that refuses.
pub(crate) fn hand_off(
    agent_run: Option<&Value>,
    receipt: &boss_jobs::conditional_metadata::Receipt,
) -> Option<std::result::Result<(String, Value), String>> {
    let run = agent_run?.get(AGENT_RUN_KEY)?.as_str()?;
    Some(boss_jobs::gate_handoff::record(run, receipt).map(|stamp| {
        (
            run.to_string(),
            json!({ boss_jobs::gate_handoff::KEY: stamp }),
        )
    }))
}

/// Where a gate's source claim records the id of the robots:<class>
/// claim the run's `building` held when the source was read
/// (`gate/reservation/source_claim.rs`) — the id [`building_exit`] ends
/// that claim by at the hand-off (backlog 87d1ae40).
pub(crate) const BUILDING_CLAIM: &str = "building_claim";

/// THE BUILDER STATION LETS GO OF ITS ROBOT AT THE HAND-OFF (backlog
/// 87d1ae40; David 2026-11-08: "A station never needs to worry about
/// what happens next. It should just be able to finish its work and send
/// the job on ... so that resources can be reallocated").
///
/// Measured that evening on GET /api/claims: robots:opus 6 of 6 held
/// while ONE robot was building — five runs had handed their cars to the
/// gate and held a slot through a 30-80 minute bay wait, and a dispatch
/// was refused 'exhausted'. The slot bought nothing on red: a red
/// restarts as a fresh run with a fresh claim.
///
/// What ends `run`'s `building` as `handed` — its id, the evidence the
/// completion carries and the claim id it exits — or `Ok(None)` when it
/// is already ended (a re-gate under a run already handed), or why
/// nothing is written. The exit names the claim id the gate's source claim READ
/// with the claim that authorized the gate, as the accepted submission
/// receipted it — never a fresh read here, which a release and re-claim
/// in between would make another executor's — and the step must still
/// hold exactly that claim. Only a run whose protocol version carries
/// `verdict` is ended: one admitted before keeps its slot to the
/// verdict, because its terminals still hang off `building`. The gate's
/// own packet is never written; the verdict that ends the run is still
/// the gate's (agent-run-lands-on-gate-green / -is-refused-on-gate-red
/// complete `verdict`).
pub(crate) fn building_exit(
    run: &Value,
    receipt: &boss_jobs::conditional_metadata::Receipt,
    agent_run: Option<&Value>,
) -> std::result::Result<Option<(String, Value, String)>, String> {
    let run_id = agent_run
        .and_then(|r| r.get(AGENT_RUN_KEY))
        .and_then(Value::as_str)
        .ok_or("this gate names no run")?;
    let submission = boss_jobs::gate_reservation::acceptance(&receipt.job, receipt)?;
    let source = &submission.source;
    let claim = source
        .get("gate_source_claim")
        .ok_or("the accepted submission carries no source claim")?;
    if claim.get("run").and_then(Value::as_str) != Some(run_id) {
        return Err(format!(
            "the accepted source claim does not name run {run_id}"
        ));
    }
    let step_id = claim
        .get("building_step")
        .and_then(Value::as_str)
        .ok_or("the accepted source claim names no building step")?;
    let steps = crate::envelope::steps(run);
    let slug = |s: &Value| {
        s.get("spec_slug")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let building = steps
        .iter()
        .find(|s| {
            s.get("id").and_then(Value::as_str) == Some(step_id)
                && slug(s).as_deref() == Some(crate::dispatch::BUILDING_SLUG)
        })
        .ok_or_else(|| format!("run {run_id} has no building step {step_id}"))?;
    match building.get("status").and_then(Value::as_str) {
        Some("active") => {}
        Some("completed" | "skipped") => return Ok(None),
        other => return Err(format!("`building` is {}", other.unwrap_or("unreadable"))),
    }
    let Some(verdict) = steps
        .iter()
        .find(|s| slug(s).as_deref() == Some(boss_jobs::gate_handoff::VERDICT_SLUG))
    else {
        return Err(format!(
            "it was admitted under an agent-run version with no `{}` step, so it keeps its \
             slot until its verdict, as before",
            boss_jobs::gate_handoff::VERDICT_SLUG
        ));
    };
    if verdict.get("status").and_then(Value::as_str) != Some("pending") {
        return Err(format!(
            "its `{}` step is already {}",
            boss_jobs::gate_handoff::VERDICT_SLUG,
            verdict
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unreadable")
        ));
    }
    let claim_id = claim
        .get(BUILDING_CLAIM)
        .and_then(Value::as_str)
        .ok_or("its gate's source claim read no robot claim on `building`")?;
    let held = building
        .get("metadata")
        .and_then(boss_jobs::flow_resources::held_claim_id);
    if held != Some(claim_id) {
        return Err(format!(
            "`building` holds claim {} and its gate's source read {claim_id}: it was released \
             and claimed again, and that claim is not this hand-off's to end",
            held.unwrap_or("none")
        ));
    }
    let building_id = building
        .get("id")
        .and_then(Value::as_str)
        .ok_or("`building` has no id")?
        .to_string();
    use boss_jobs::gate_handoff::EVIDENCE_ID;
    let patch = json!({
        "result": boss_jobs::gate_handoff::HANDED,
        // The shape the green writes under the same key, so every reader
        // of a run's branch and worktree (`run_branch`, the scratch
        // target, the report's post_fill) reads a handed run the same way.
        // The gate-run is named as one, never as the run's car (backlog
        // 65d7de09).
        "gate_run": {
            EVIDENCE_ID: receipt.job_id.to_string(),
            "branch": source.get("branch").cloned().unwrap_or(Value::Null),
            "sha": source.get("sha").cloned().unwrap_or(Value::Null),
            "worktree": source.get(WORKTREE_KEY).cloned().unwrap_or(Value::Null),
            "by": "boss gate hand-off",
        },
    });
    Ok(Some((building_id, patch, claim_id.to_string())))
}

/// THE HAND-OFF IS ONE WRITE (review R1 of car d6f24cc7, Codex run
/// 15925e15). It used to be two: `result = handed` and `gate_run`
/// through the merge door, then the exiting PUT. A gate verdict landing
/// between them found `building` still open and already stamped with its
/// own gate's `gate_run.car`, so `jobs.complete_linked_step` read the
/// stamp as its own completion already applied (its guard 3) and wrote
/// nothing; the PUT then completed `building` as handed and opened
/// `verdict`, whose verdict had already been spent — the run waited
/// forever, and a green also exempted it from the verdict clock.
///
/// So the evidence, the completion and the claim's exit ride ONE
/// conditional completion (`POST .../complete-if`), judged against the
/// step row exactly as `read` (the step's versioned read) saw it: still
/// active, still held by the same executor, still holding the claim the
/// gate's source read. A verdict that lands first moves the row and the
/// completion is refused with nothing written — the verdict ended
/// `building` itself; a verdict that lands after finds `verdict` open.
/// There is no instant at which `building` reads handed but open. The
/// exit names no claim id: the server accepts the exact versioned
/// expectation in its place (`boss_jobs::flow_resources::EXIT_REFUSAL`).
pub(crate) fn handed_completion(
    read: &Value,
    claim: &str,
    evidence: Value,
    operation: uuid::Uuid,
) -> std::result::Result<Value, String> {
    let step = read
        .get("step")
        .ok_or("the versioned read carries no step")?;
    let version = read
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or("the versioned read carries no version")?;
    match step.get("status").and_then(Value::as_str) {
        Some("active") => {}
        other => {
            return Err(format!(
                "`building` is {} by the time its versioned read came back",
                other.unwrap_or("unreadable")
            ));
        }
    }
    let held = step
        .get("metadata")
        .and_then(boss_jobs::flow_resources::held_claim_id);
    if held != Some(claim) {
        return Err(format!(
            "`building` holds claim {} and its gate's source read {claim}",
            held.unwrap_or("none")
        ));
    }
    Ok(json!({
        "operation_id": operation,
        "expected": {
            "status": "active",
            "assignee_id": step.get("assignee_id").cloned().unwrap_or(Value::Null),
            "version": version,
        },
        "evidence": evidence,
    }))
}

/// Apply [`building_exit`] to `run` (backlog 87d1ae40). Best effort, like
/// every stamp after an accepted submission: the gate runs either way, and
/// a run whose exit is not written keeps its slot until its verdict, which
/// is the behaviour before this. ONE write ([`handed_completion`]): a
/// refused completion wrote nothing, so there is nothing to take back.
async fn exit_building(
    http: &crate::machine_http::MachineClient,
    base: &str,
    run: &str,
    actor: &str,
    receipt: &boss_jobs::conditional_metadata::Receipt,
    agent_run: Option<&Value>,
) {
    let short = &run[..8.min(run.len())];
    let call = |method: reqwest::Method, path: String, body: Option<Value>| async move {
        crate::sor_client::api_at_signed(
            http,
            base,
            method,
            &path,
            body,
            identity::Signature::As(actor.to_string()),
        )
        .await
    };
    let row = match call(reqwest::Method::GET, format!("/api/jobs/{run}"), None).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            eprintln!(
                "boss gate: run {short} read back empty — it keeps its robot slot until its verdict"
            );
            return;
        }
        Err(e) => {
            eprintln!(
                "boss gate: could not read run {short} ({e:#}) — it keeps its robot slot until \
                 its verdict"
            );
            return;
        }
    };
    let (sid, evidence, claim) = match building_exit(&row, receipt, agent_run) {
        Ok(Some(exit)) => exit,
        Ok(None) => return,
        Err(why) => {
            eprintln!("boss gate: run {short} keeps its robot slot until its verdict — {why}");
            return;
        }
    };
    let path = format!("/api/jobs/{run}/steps/{sid}");
    let read = match call(reqwest::Method::GET, format!("{path}/version"), None).await {
        Ok(read) => read.unwrap_or(Value::Null),
        Err(e) => {
            eprintln!(
                "boss gate: could not read run {short}'s `building` with its version ({e:#}) — \
                 it keeps its robot slot until its verdict"
            );
            return;
        }
    };
    let request = match handed_completion(&read, &claim, evidence, uuid::Uuid::new_v4()) {
        Ok(request) => request,
        Err(why) => {
            eprintln!("boss gate: run {short} keeps its robot slot until its verdict — {why}");
            return;
        }
    };
    match call(
        reqwest::Method::POST,
        format!("{path}/complete-if"),
        Some(request),
    )
    .await
    {
        Ok(_) => println!(
            "boss gate: run {short}'s `building` ended `{}` — its robot slot is free for the next \
             dispatch; the run waits on `{}` and its gate's verdict still lands it",
            boss_jobs::gate_handoff::HANDED,
            boss_jobs::gate_handoff::VERDICT_SLUG
        ),
        Err(e) => eprintln!(
            "boss gate: run {short}'s `building` was not ended ({e:#}) — nothing was written; it \
             keeps its robot slot until its verdict (a verdict that landed first ended it)"
        ),
    }
}

/// The key a run's gate records the worktree it was launched from
/// under — and the key the landing rule carries onto the run's
/// `building` evidence (backlog a3355e14).
pub(crate) const WORKTREE_KEY: &str = "worktree";

/// The run's edge, plus the worktree this gate was launched from.
///
/// WHY (backlog a3355e14). The run packet recorded `boss dispatch`'s
/// own cwd as its `worktree` — the DISPATCHER's session, `/work/boss`,
/// a property of a different run. The builder's worktree is known to
/// exactly one party: the gate it launches, from inside it. So it rides
/// here, on a run-stamped gate only (a hand gate has no run to say it
/// of), and the green carries it onto the run.
pub(crate) fn with_worktree(patch: Option<Value>, toplevel: Option<String>) -> Option<Value> {
    let mut patch = patch?;
    if let (Some(map), Some(wt)) = (
        patch.as_object_mut(),
        toplevel
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty()),
    ) {
        map.insert(WORKTREE_KEY.to_string(), json!(wt));
    }
    Some(patch)
}

/// A created gate-run's body with the run's fields (`agent_run`,
/// `worktree`) in its metadata — the packet is BORN naming its run
/// (backlog aaf5cafa). The silence clock's progress guard
/// (`jobs.age_out_step`, `born_linked`) counts a gate as its run's work
/// only when the `jobs.job.created` event carried the link: the later
/// metadata PATCH below goes through the same door a hand binding uses,
/// so it says only that someone bound it. A hand gate (no run) is
/// unchanged.
pub(crate) fn born_with_run(mut body: Value, agent_run: Option<&Value>) -> Value {
    if let (Some(md), Some(fields)) = (
        body.get_mut("metadata").and_then(Value::as_object_mut),
        agent_run.and_then(Value::as_object),
    ) {
        md.extend(fields.clone());
    }
    body
}

/// THE HAND-OFF RETIRES THE RUN'S WORKER (backlog 0c55e31d, allocation
/// item 4 of design 012822ea). Called once the durable submission naming
/// the run is accepted: from then on the car is the gate's, and a red
/// restarts as a fresh run with a fresh claim (decided 20261106_1507Z
/// (2)), so the worker the run bound at `--started` has no more work.
/// Measured on afa6db72e: it retired only at `--report`, after the gate's
/// verdict, while the run's hold on its actor's capacity ended elsewhere —
/// a worker standing with no work under it, on a storage budget that
/// admits a bounded number of them. Allocation item 3 (a99dd722) ends the
/// run's slot at this same acceptance; THE REMAINING TIE is that its
/// hand-off record is written from here too, and the pin
/// `the_worker_retires_where_the_run_stops_holding_its_slot` refuses the
/// tree in which it is written anywhere else. A hand gate names no run and
/// retires nothing. BEST EFFORT, like every run stamp after an accepted
/// submission: the gate runs either way, and a worker this misses is
/// retired by `--report`, as before.
///
/// THE TIE, MADE (a99dd722 with 0c55e31d). The slot goes first: the
/// server's `receipt` of the submission is copied onto the run as its
/// hand-off record ([`hand_off`]), which the jobs API's merge door
/// verifies against the gate-run and its retained receipt before it takes
/// it, and which the concurrent-run cap then reads. The worker goes
/// second. Both are signed by the one signer and sent to the one base, so
/// the slot and the station are given up at the same acceptance. A lost
/// record leaves the run counted until it closes, as before item 3.
pub(crate) async fn hand_to_gate(
    workers: &dyn crate::dispatch_worker::Workers,
    http: &crate::machine_http::MachineClient,
    base: &str,
    agent_run: Option<&Value>,
    receipt: &boss_jobs::conditional_metadata::Receipt,
    signer: Result<String>,
) {
    let Some(run) = agent_run
        .and_then(|r| r.get(AGENT_RUN_KEY))
        .and_then(Value::as_str)
    else {
        return;
    };
    let short = &run[..8.min(run.len())];
    let actor = match signer {
        Ok(actor) => actor,
        Err(e) => {
            eprintln!(
                "boss gate: no signer for run {short}'s hand-off ({e:#}) — the gate runs \
                 anyway; the run keeps its slot until it closes and --report retires its worker"
            );
            return;
        }
    };
    match hand_off(agent_run, receipt) {
        None => {}
        Some(Ok((run, body))) => match crate::sor_client::api_at_signed(
            http,
            base,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{run}/metadata"),
            Some(body),
            identity::Signature::As(actor.clone()),
        )
        .await
        {
            Ok(_) => println!(
                "boss gate: car handed to the gate — run {short} no longer holds a slot \
                 against the concurrent-run cap; its verdict still lands it"
            ),
            Err(e) => eprintln!(
                "boss gate: could not record the hand-off on run {run} ({e:#}) — the gate \
                 runs anyway, but the run keeps its slot against the concurrent-run cap until \
                 it closes."
            ),
        },
        Some(Err(why)) => eprintln!(
            "boss gate: no hand-off recorded on run {short} ({why}) — it keeps its slot \
             against the concurrent-run cap until it closes."
        ),
    }
    // The robot goes with the station (backlog 87d1ae40): `building`, the
    // step that bills the run's robots:<class> slot, ends `handed` here,
    // at the same acceptance that ends its cap slot and its worker.
    exit_building(http, base, run, &actor, receipt, agent_run).await;
    let retired = crate::dispatch_worker::retire_at(workers, http, base, run, &actor).await;
    match retired {
        Ok(Some(_)) => println!(
            "boss gate: car handed to the gate — run {short}'s worker is retired and its \
             receipt read back on the run; a red restarts as a fresh run"
        ),
        Ok(None) => {}
        Err(e) => eprintln!(
            "boss gate: could not retire run {short}'s worker at the hand-off ({e:#}) — the \
             gate runs anyway; --report retires it"
        ),
    }
}

/// This checkout's top level, as git reports it — the worktree `boss
/// gate` runs in. `None` when git cannot say.
fn launch_toplevel() -> Option<String> {
    std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// What a green frees, read off the gate-run's own record: the run it
/// names (a full id, the landing rule's shape), the worktree it was
/// launched from, and the branch. `None` unless all of the first two
/// are there — a hand gate, or one stamped before the worktree was.
pub(crate) fn green_frees(job: &Value) -> Option<(String, PathBuf, String)> {
    let md = job.get("metadata")?;
    let run = md
        .get(AGENT_RUN_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| r.len() == 36 && uuid::Uuid::try_parse(r).is_ok())?;
    let worktree = md
        .get(WORKTREE_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|w| !w.is_empty())?;
    let branch = md
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or("(branch unrecorded)");
    Some((run.to_string(), PathBuf::from(worktree), branch.to_string()))
}

/// THE REPLAY IS RECORDED ON ITS CAR (backlog aedf1a8d). A review is
/// bound to the head it read, so this verb's own `--rebase` used to throw
/// it away: car acfe5331, reviewed RELEASE at 71a42f4e and replayed to
/// cf581ca2, waited for a second review of the same commits. The jobs
/// API has no git, so the fact the release door judges is computed here,
/// where both heads are in the clone: the ordered patch-ids of the car's
/// commits at the head it left and at the head it made, recorded on the
/// car beside the two heads ([`boss_jobs::review_carry::replay_patch`]).
/// Best effort, like every stamp this verb writes: a replay not recorded
/// is a review not carried, which is what every replay was before, and
/// the line says so.
async fn record_replay(
    http: &crate::machine_http::MachineClient,
    cars: &[Value],
    branch: &str,
    done: &crate::freshness::Rebased,
    at: chrono::DateTime<chrono::Utc>,
) -> String {
    let (from, to) = (&done.old_head, &done.new_head);
    let (from8, to8) = (&from[..8.min(from.len())], &to[..8.min(to.len())]);
    let not = |why: &str| {
        format!(
            "boss gate: the replay {from8} → {to8} is not recorded ({why}), so a review of \
             {from8} is not carried to {to8}"
        )
    };
    let Some(car) = boss_jobs::car::open_car_for(cars, branch) else {
        return not(&format!("no open car carries {branch}"));
    };
    let car_id = car.get("id").and_then(Value::as_str).unwrap_or_default();
    let repo = Path::new(".");
    let (ids_from, ids_to) = match done.replay_patch_ids(repo) {
        Ok(lists) => lists,
        Err(why) => return not(&why),
    };
    let at = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let body = match boss_jobs::review_carry::replay_patch(
        car,
        from,
        to,
        &ids_from,
        &ids_to,
        "boss gate --rebase",
        &at,
    ) {
        Ok(body) => body,
        Err(why) => return not(&why),
    };
    let same = if ids_from == ids_to {
        "the same ordered patch-ids at both heads: a RELEASE review of the old head is a candidate for the dock's independent replay check"
    } else {
        "the patch-ids DIFFER: a review of the old head does not carry"
    };
    match api(
        http,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{car_id}/metadata"),
        Some(body),
    )
    .await
    {
        Ok(_) => format!(
            "boss gate: recorded the replay {from8} → {to8} on car {} ({} commit(s); {same})",
            &car_id[..8.min(car_id.len())],
            ids_to.len()
        ),
        Err(e) => not(&format!("the write was refused: {e:#}")),
    }
}

/// THE GREEN FREES THE RUN'S SCRATCH TARGET (backlog a3355e14). The
/// waiter is the one party on the dev pod that sees the green — the
/// scratch is an emptyDir no other pod can reach, so the dispatcher's
/// green handler cannot — and the gate-run names the run and the
/// worktree. So the builder's cargo target (tens of GB) goes here, and
/// the record rides the run as `scratch_target`, the same key and
/// guards `boss dispatch --report` uses ([`crate::scratch_target`]).
/// A green is one car's, not the worktree's, so a target a build still
/// holds — another car of the run, or another run in the same tree — is
/// KEPT and the record says so (backlog 94cd0c23, 0c18deed).
/// Best effort, like every stamp this verb writes: the verdict is the
/// deliverable, and a target left behind is the hourly reclaim's.
async fn free_at_green(
    http: &crate::machine_http::MachineClient,
    job: &Value,
    now: chrono::DateTime<chrono::Utc>,
) {
    let Some((run, worktree, branch)) = green_frees(job) else {
        return;
    };
    let short = &run[..8];
    let settled = tokio::task::spawn_blocking(move || {
        let (root, seed_override) = crate::scratch_target::roots_from_env();
        crate::scratch_target::settle_at_green(
            &worktree,
            &branch,
            &root,
            seed_override.as_deref(),
            now,
        )
    })
    .await;
    let Ok((said, record)) = settled else {
        eprintln!(
            "boss gate: run {short}'s scratch target pass did not finish — the hourly reclaim takes it"
        );
        return;
    };
    println!("boss gate: run {short} {said}");
    if let Err(e) = api(
        http,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{run}/metadata"),
        Some(json!({ "scratch_target": record })),
    )
    .await
    {
        eprintln!(
            "boss gate: WARNING — run {short}'s scratch_target could not be recorded on the \
             packet ({e:#}); the line above is the only copy"
        );
    }
}

/// The park flags that name an ITEM this car answers — every one
/// [`ParkIntent::named_refs`] reads but `--park-after`, which names a
/// car to board behind.
const ITEM_FLAGS: [&str; 4] = [
    "--park-backlog-item",
    "--park-partial-item",
    "--park-design",
    "--park-also-answers",
];

/// The trust-boundary mark on a packet the park intent names as an item
/// (backlog 486dde37), with the packet's own full id — the prefix typed
/// is resolved by the read, and the refusal names what was read.
pub(crate) fn trust_mark(
    flag: &'static str,
    packet: &Value,
) -> Option<(&'static str, String, crate::trust_boundary::Mark)> {
    if !ITEM_FLAGS.contains(&flag) {
        return None;
    }
    let mark = crate::trust_boundary::declared(packet)?;
    let id = packet
        .get("data")
        .unwrap_or(packet)
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string();
    Some((flag, id, mark))
}

/// The HOLD a gate carries: `--hold <reason>` stamps `hold: <reason>`
/// on the gate-run so its green reads HELD (a brake deliberately on)
/// rather than stranded (a green someone forgot) — in `boss orient`,
/// the stranded-green alarm and the yard, which all read that one key
/// (69daaba2: a boss-dev manifest car waiting for a David-timed roll
/// was indistinguishable from a forgotten one). An empty reason is
/// refused — the marker IS the reason, and "held: (blank)" tells the
/// next reader nothing.
///
/// WITH PARK INTENT, THE HOLD IS THE CAR'S (backlog 486dde37). The pair
/// used to be refused, because auto-park would file the car on green and
/// board it. That left a trust-boundary car — one that must wait for an
/// adversarial review — two bad doors: park unheld and race the dock
/// (it boards on depth within minutes of the green) for the operator's
/// `boss hold`, or gate held and park by hand after the review through
/// `boss park`, which carries no probe and no partial item. Three such
/// cars hit it on 2026-09-26. Now `jobs.auto-park` files the car as it
/// always has and writes this reason onto the car's review step BEFORE
/// the gate step completes, so the car stands at the dock HELD from the
/// instant it can board, and `boss release` is the one door out.
pub fn hold_guard(hold: Option<&str>, _park: &ParkIntent) -> Result<Option<String>> {
    let Some(reason) = hold else {
        return Ok(None);
    };
    let reason = reason.trim();
    if reason.is_empty() {
        anyhow::bail!("--hold needs a reason: what is this green waiting for?");
    }
    Ok(Some(reason.to_string()))
}

/// What is already known about a branch's landing, gathered BEFORE a
/// gate-run is filed or reused: the git verdict (`boss merged`'s rules,
/// called as a library — never re-derived here, see 26b3d203) and the
/// system of record's landed car, when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Landing {
    /// Which signal answered, in words a refusal can print.
    pub how: String,
    /// `car <id8> merged as <ref> on train <id8>` from the landed car —
    /// the name the operator needs to find where the change went.
    pub landed_as: Option<String>,
    /// The head IS on main (an ancestor of it), so the branch adds no
    /// commit over its merge-base — exactly the tree gate.sh's `--auto`
    /// refuses as "no change at all against origin/main". A squash- or
    /// content-landed branch still has commits over its merge-base and
    /// so still has a diff to scope (backlog 7c833bd5).
    pub on_main: bool,
}

/// PURE: has THIS head's content already landed on main?
///
/// Git answers first — ancestry, patch-id, or content, exactly as
/// `boss merged` decides. The car is consulted for the name of the
/// landing, and answers alone only when it boarded this exact head: a
/// landed car whose boarded head differs is a branch reused after its
/// landing, and the new commits are gateable. A stale clone that cannot
/// see main's objects reads Unknown from git and the car fills in.
pub(crate) fn landing(
    v: &crate::merged::Verdict,
    cars: &[Value],
    branch: &str,
    sha: &str,
) -> Option<Landing> {
    use crate::merged::{How, Verdict};
    let car = boss_jobs::car::landed_car_for(cars, branch);
    let md = |c: &Value, k: &str| {
        c.pointer(&format!("/metadata/{k}"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let boarded_this_head = car.and_then(|c| md(c, "boarded_head")).is_some_and(|h| {
        !h.is_empty() && !sha.is_empty() && (h.starts_with(sha) || sha.starts_with(&h))
    });
    let how = match v {
        Verdict::Merged(How::Ancestor) => "its head is an ancestor of main",
        Verdict::Merged(How::PatchesPresent) => "main already carries every patch on it",
        Verdict::Merged(How::ContentPresent) => {
            "main already holds its version of every file it changed"
        }
        _ if boarded_this_head => "its car boarded this exact head and merged",
        _ => return None,
    };
    let landed_as = car.map(|c| {
        let id = c.get("id").and_then(Value::as_str).unwrap_or("?");
        let train = md(c, "train").unwrap_or_else(|| "?".into());
        format!(
            "car {} merged as {} on train {}",
            &id[..8.min(id.len())],
            md(c, "merge_ref").unwrap_or_else(|| "?".into()),
            &train[..8.min(train.len())]
        )
    });
    Some(Landing {
        how: how.to_string(),
        landed_as,
        on_main: matches!(v, Verdict::Merged(How::Ancestor)),
    })
}

/// What `boss gate` does about a branch that already landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandedGuard {
    /// Nothing landed (or the guard was forced on an unlanded branch,
    /// which is harmless): gate as usual.
    Proceed,
    /// Landed, and the operator said why to gate it anyway — the note
    /// to print. Park intent is never carried through this door.
    Forced(String),
    /// Landed: the message, and no gate.
    Refuse(String),
}

/// PURE: never re-gate a branch whose content already landed — unless
/// told to, with a reason, and never with park intent.
///
/// The measured failure (610537b2): re-gating a landed branch reused its
/// old gate-run, which still carried park intent, and the green filed a
/// twin car that boarded an empty diff. The re-gate had a purpose (to
/// close a dead packet), so a reasoned `--force-regate` keeps that door;
/// `--park-*` on a landed branch has no purpose at all and is refused
/// outright. A landed branch's next step is deletion, and the refusal
/// says so.
///
/// NOR CAN A FORCED `--mode auto` GATE A HEAD ALREADY ON MAIN (backlog
/// 7c833bd5). `mode` is the normalised runner argument. gate.sh's
/// `--auto` scopes to the diff over the merge-base with origin/main, and
/// a head that is an ancestor of main has none, so the runner can only
/// answer "--auto found no change at all" — after the run has held a
/// bay (gate-run 14415eee, 2026-10-20, head bb75debe = main's head).
/// Both facts are known here, so the pairing is refused before a packet
/// is filed; a full gate of the same head still runs, since it checks a
/// tree rather than a diff.
pub(crate) fn landed_guard(
    branch: &str,
    sha: &str,
    landing: Option<&Landing>,
    force_reason: Option<&str>,
    park: &ParkIntent,
    mode: &str,
) -> LandedGuard {
    let Some(l) = landing else {
        return LandedGuard::Proceed;
    };
    let short = &sha[..7.min(sha.len())];
    let landed_as = l
        .landed_as
        .as_deref()
        .map(|a| format!("; {a}"))
        .unwrap_or_default();
    match force_reason {
        None => LandedGuard::Refuse(format!(
            "boss gate: REFUSED — {branch}@{short} already landed on main ({}{landed_as}).\n  \
             Re-gating landed content files nothing useful and, with park intent, files a \
             twin car that boards an empty diff (2026-09-08, train #261). Delete the branch \
             instead: git push origin --delete {branch}\n  \
             To gate it anyway (e.g. to close a dead gate-run packet), pass \
             --force-regate \"<reason>\" — without any --park-* flag.",
            l.how
        )),
        Some(_) if !park.is_empty() => LandedGuard::Refuse(format!(
            "boss gate: REFUSED — {branch}@{short} already landed on main ({}{landed_as}), \
             and --force-regate cannot carry park intent: a landed branch has nothing to \
             park, and a car for it is a twin. Drop the --park-* flags.",
            l.how
        )),
        Some(_) if l.on_main && mode == "--auto" => LandedGuard::Refuse(format!(
            "boss gate: REFUSED — {branch}@{short} is already on main ({}{landed_as}), \
             and --force-regate with --mode auto cannot gate it: the runner's --auto \
             scopes to the diff over origin/main, finds no change at all, and refuses — \
             after holding a bay (gate-run 14415eee waited 32 min for that, backlog \
             7c833bd5).\n  \
             To check this tree anyway, omit --mode for a full gate; otherwise delete the \
             branch: git push origin --delete {branch}",
            l.how
        )),
        Some(reason) => LandedGuard::Forced(format!(
            "boss gate: {branch}@{short} already landed on main ({}{landed_as}) — gating \
             anyway because: {reason}. Any park intent a reused packet carries is cleared, \
             so this green cannot file a twin.",
            l.how
        )),
    }
}

/// What `boss gate` does about a branch that is already gated green and
/// already carries a car.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GatedGuard {
    /// Nothing to stop: no live car, no current green, or a head that
    /// has moved since the receipt was written.
    Proceed,
    /// Gating anyway, with the operator's reason — the note to print.
    Forced(String),
    /// A car carries a current green for this head but stands neither
    /// in the loading-dock queue nor aboard a train: the wedge (backlog
    /// 64d417ca). Gating proceeds — the note to print names the wedge
    /// and how it clears.
    Wedged(String),
    /// The message, and no gate.
    Refuse(String),
}

/// PURE: never re-gate a head that is ALREADY green and already has a
/// car — unless told to, with a reason.
///
/// The measured failure (02165b1d): the builder session that owned
/// feat/a-human-only-step-refuses-an-agent ended, but its detached retry
/// loop kept gating. Car d08a6418 boarded train #274 at 20:30:54; at
/// 20:31:20 the duplicate gate went green and auto-park filed twin car
/// ad54e95c, which sat on the dock until it was abandoned by hand. The
/// landed guard could not see it — the branch was green and in transit,
/// not merged. Both halves are fixed: the handler files nothing for a
/// branch with a live car, and this refuses the pointless launch that
/// starts it, one step earlier and without spending a gate slot.
///
/// The receipt test is `boss receipt`'s, not a second one: the car's
/// receipt (`regate_receipt` first, else the gate step) read against the
/// head about to be gated. A moved head is a real re-gate and proceeds;
/// a red or absent receipt proceeds; only "this exact head is already
/// green, and a car already carries it" is refused.
pub(crate) fn gated_car_guard(
    branch: &str,
    sha: &str,
    cars: &[Value],
    force_reason: Option<&str>,
) -> GatedGuard {
    let Some(Vouch {
        car, where_it_is, ..
    }) = vouching_car(branch, sha, cars)
    else {
        return GatedGuard::Proceed;
    };
    let id = &car[..8.min(car.len())];
    let short = &sha[..7.min(sha.len())];
    // THE REFUSAL IS FOR A CAR ON THE LINE (backlog 64d417ca). Measured
    // 2026-11-10, car 88645b17: a lost gate-run's relaunch went green
    // while the car's gate step still named the lost run, so the green
    // moved nothing; `boss rerail --finish` then copied it onto the car
    // as `regate_receipt`, and from there this guard refused every gate
    // of the unchanged head "parked at the dock" — of a car that never
    // stood in the loading-dock queue. Checked before `--rebase` runs, so
    // the only way out was a new head; the car sat about 20 hours. A
    // green that did not move its car is not a twin to prevent.
    let on_the_line = boss_jobs::car::open_car_for(cars, branch)
        .is_some_and(|c| boss_jobs::car::is_boarded(c) || boss_jobs::car::is_parked(c));
    if !on_the_line {
        return GatedGuard::Wedged(format!(
            "boss gate: {branch}@{short} already has a CURRENT green receipt, but car {id} \
             carrying it is {where_it_is}: a green that never moved its car (backlog \
             64d417ca). That is a wedge, not a twin, so this head is gated anyway. A gate \
             launched WITH its --park-* flags (or --park-file) binds the car's gate step to \
             the new gate-run, and its green moves the car to the dock; a bare gate moves \
             nothing."
        ));
    }
    match force_reason {
        Some(reason) => GatedGuard::Forced(format!(
            "boss gate: {branch}@{short} is already green and car {id} carries it \
             ({where_it_is}) — gating anyway because: {reason}."
        )),
        None => GatedGuard::Refuse(format!(
            "boss gate: REFUSED — {branch}@{short} already has a CURRENT green receipt, \
             and car {id} ({where_it_is}) carries it.\n  \
             Re-gating an unchanged head files nothing useful: the second green repeats \
             the receipt the car already holds, and with park intent it files a TWIN car \
             that sits on the dock while the first one rides (2026-09-08, cars \
             d08a6418/ad54e95c, backlog 02165b1d).\n  \
             Push a new head and gate that, or — to re-gate this exact head anyway \
             (re-running a check that load-flaked, say) — pass \
             --force-regate \"<reason>\".\n  \
             A gate-run already QUEUED for this head has nothing left to decide: \
             `boss gate --withdraw <gate-run>` closes it `withdrawn` (backlog 8d7d0a2b)."
        )),
    }
}

/// A car that already vouches for one exact head: open, carrying a
/// GREEN receipt whose head is that head and whose standing is current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Vouch {
    /// The car's full id.
    pub car: String,
    /// The head its receipt names — the head asked about.
    pub head: String,
    /// "parked at the dock", or "aboard train <id8>".
    pub where_it_is: String,
}

/// PURE: the car that already vouches for `branch@sha`, or `None`.
///
/// ONE QUESTION, THREE READERS (backlog 8d7d0a2b, b1c82a82). The
/// twin-car guard above refuses a re-gate on it; `boss orient` names the
/// withdraw door instead of a recovery on it; the conductor's orphan
/// settle withdraws a queued run on it rather than calling it lost. On
/// 2026-09-28 the first reader answered it and the second did not ask,
/// so orient printed a recovery for gate-run 8c2f644a that the verb then
/// refused. Asked once, here, it cannot answer two ways.
///
/// The receipt test is `boss receipt`'s, not a second one: the car's
/// receipt (`regate_receipt` first, else the gate step) read against the
/// head. A moved head, a red or absent receipt, or no open car vouches
/// for nothing.
pub(crate) fn vouching_car(branch: &str, sha: &str, cars: &[Value]) -> Option<Vouch> {
    let car = boss_jobs::car::open_car_for(cars, branch)?;
    let receipt = crate::receipt::select_receipt(car)?;
    let facts = crate::receipt::ReceiptFacts {
        gated_head: receipt
            .get("head")
            .and_then(Value::as_str)
            .map(str::to_string),
        branch_head: Some(sha.to_string()),
        // The head was resolved by the caller, so the ref is readable by
        // construction; `standing` needs to know that to answer at all.
        remote_readable: true,
        remote_said: None,
        verdict: receipt
            .get("verdict")
            .and_then(Value::as_str)
            .map(str::to_string),
        mode: receipt
            .get("mode")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    if facts.verdict.as_deref() != Some("green")
        || crate::receipt::standing(&facts) != crate::receipt::Standing::Current
    {
        return None;
    }
    let train = car
        .pointer("/metadata/train")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Said as it stands, never assumed: a car carrying a green that is
    // neither aboard nor at the dock is NOT there (backlog 64d417ca).
    let where_it_is = if boss_jobs::car::is_boarded(car) {
        format!("aboard train {}", &train[..8.min(train.len())])
    } else if boss_jobs::car::is_parked(car) {
        "parked at the dock".to_string()
    } else {
        let gate = boss_jobs::car::find_step(car, boss_jobs::car::GATE_SLUG, boss_jobs::car::GATE)
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unread");
        format!("NOT in the loading-dock queue (its gate step is {gate})")
    };
    Some(Vouch {
        car: car
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string(),
        head: sha.to_string(),
        where_it_is,
    })
}

/// The verdict a withdrawn gate-run records — `boss_jobs::yard`'s one
/// spelling, which the yard reads to keep a withdrawal out of the
/// garage and limbo (backlog 8d7d0a2b).
pub(crate) use boss_jobs::yard::WITHDRAWN_VERDICT;

/// PURE: why this packet cannot be withdrawn, or `None` when it can.
///
/// A WITHDRAWAL CLOSES AN OPEN GATE-RUN WHOSE VERDICT IS STILL OWED —
/// nothing else. A closed packet already says what happened, and a
/// verdict step already completed has a verdict a withdrawal would
/// contradict; anything but a gate-run is not this door's.
pub(crate) fn withdraw_refusal(packet: &str, job: &Value) -> Option<String> {
    let kind = job.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind != "gate-run" {
        return Some(format!(
            "boss gate --withdraw: {packet} is a {kind:?}, not a gate-run — this door \
             withdraws a gate-run and nothing else"
        ));
    }
    let status = job.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "open" {
        return Some(format!(
            "boss gate --withdraw: gate-run {packet} is already {status} — its record says \
             what happened, and a withdrawal would not replace it"
        ));
    }
    // Nothing to stand down, and — since a4a527d1 — nothing holding the
    // branch either: `reusable_packet` skips this run, so the refusal
    // names the re-gate that is admitted rather than leaving the car
    // with two refusals and no door.
    if let Some(said) = unjudged_verdict(job) {
        let branch = job
            .pointer("/metadata/branch")
            .and_then(Value::as_str)
            .unwrap_or("<branch>");
        return Some(format!(
            "boss gate --withdraw: gate-run {packet} has already recorded its verdict \
             ({said}), which judged nothing about the branch — there is nothing to stand \
             down, and nothing holds the branch: `boss gate {branch}` files a fresh run \
             beside it, and this packet closes on its own `{said}` outcome"
        ));
    }
    let verdict = crate::train::find_step(job, "record-verdict", "Record the receipt");
    if crate::train::step_done(verdict) {
        let said = verdict
            .and_then(|s| s.pointer("/metadata/verdict"))
            .and_then(Value::as_str)
            .unwrap_or("(none)");
        return Some(format!(
            "boss gate --withdraw: gate-run {packet} has already recorded its verdict \
             ({said}) — a runner reported, so there is nothing left to stand down"
        ));
    }
    let metadata = job.get("metadata");
    let no_child_candidate = metadata
        .and_then(|md| md.pointer("/gate_launch_attempt/state"))
        .and_then(Value::as_str)
        == Some("not_started");
    if metadata.is_some_and(|md| {
        md.get("gate_launch_observation").is_some()
            || !no_child_candidate
                && ["gate_launch_attempt", "gate_launch_intent"]
                    .iter()
                    .any(|key| md.get(*key).is_some())
    }) {
        return Some(format!(
            "boss gate --withdraw: {packet} carries a protected native attempt/intent/observation; \
            a later absence or pod-less Job cannot prove no effect. Retained for exact guarded/native reconciliation (UNKNOWN)."
        ));
    }
    if !admits_withdrawn(job) {
        return Some(format!(
            "boss gate --withdraw: gate-run {packet} was admitted under a gate-run version \
             whose verdict cannot say `withdrawn` (its step declares the enum it was filed \
             with), so the write would be refused after half of it landed. Nothing was \
             written. A gate-run whose verdict step declares the word can be withdrawn; \
             this one closes by its runner, or `lost` by the orphan settle."
        ));
    }
    None
}

/// Does this gate-run's verdict step accept `withdrawn`? Read off the
/// step's own `fields` — materialized at admission from the protocol
/// version the packet is pinned to, which is what the step API judges
/// the completion against. A step that carries no `fields` is not
/// judged here (`true`): the write itself is then the test, and a
/// refusal of it falls back rather than half-lands.
pub(crate) fn admits_withdrawn(job: &Value) -> bool {
    let Some(fields) = crate::train::find_step(job, "record-verdict", "Record the receipt")
        .and_then(|s| s.get("fields"))
        .and_then(Value::as_array)
    else {
        return true;
    };
    fields
        .iter()
        .find(|f| f.get("name").and_then(Value::as_str) == Some("verdict"))
        .and_then(|f| f.get("field_type").and_then(Value::as_str))
        .is_none_or(|ty| ty.split('|').any(|w| w.trim() == WITHDRAWN_VERDICT))
}

/// What one read of a gate-run shows after a `withdrawn` attempt
/// (backlogs 7905cb5d, f5d6460a).
///
/// DISTINCT STATES, BECAUSE THE DOOR USED TO HAVE TWO. It read the packet
/// once, straight after the writes, and called anything not `closed` a
/// protocol with no terminal, advising `boss workflow publish gate-run`
/// (v3). Measured on gate-runs 106a584e, 40aed194, 7e8088d1, 5286a359
/// and 80f7d03b: each was pinned to v6–v8, each carried the terminal,
/// and each closed 1.4–1.9 s after its verdict step completed — the
/// `withdrawn` outcome step completes after the verdict, not with it.
/// A recorded withdrawal waiting on that is not a missing terminal.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WithdrawalReadback {
    /// The packet is closed: the withdrawal is done.
    Closed,
    /// The verdict reads `withdrawn` and the packet carries its
    /// `withdrawn` outcome step, not completed yet: closure pending.
    ClosurePending { version: Option<i64> },
    /// The verdict reads `withdrawn` and the packet carries NO
    /// `withdrawn` outcome step: the protocol it is pinned to cannot
    /// close it on that word. Outcome steps are put on a packet at
    /// admission, so no later read changes this.
    MissingTerminal { version: Option<i64> },
    /// The step completed with a different word. That observed verdict
    /// cannot be replaced by a withdrawal or a fallback `lost` write.
    OtherVerdict { verdict: String },
    /// The read does not show the verdict step completed `withdrawn`
    /// (or shows no verdict step at all) — nothing can be judged from it.
    VerdictNotRead,
}

/// PURE: classify one read-back of a withdrawn gate-run.
pub(crate) fn withdrawal_readback(job: &Value) -> WithdrawalReadback {
    let verdict = crate::train::find_step(job, "record-verdict", "Record the receipt");
    let word = verdict
        .and_then(|s| s.pointer("/metadata/verdict"))
        .and_then(Value::as_str);
    // Read the step before the packet's close: a packet closed green
    // is not evidence that our withdrawal landed (backlog f5d6460a).
    if crate::train::step_done(verdict)
        && let Some(word) = word.filter(|word| *word != WITHDRAWN_VERDICT)
    {
        return WithdrawalReadback::OtherVerdict {
            verdict: word.to_string(),
        };
    }
    if job.get("status").and_then(Value::as_str) == Some("closed") {
        return WithdrawalReadback::Closed;
    }
    let recorded = crate::train::step_done(verdict) && word == Some(WITHDRAWN_VERDICT);
    if !recorded {
        return WithdrawalReadback::VerdictNotRead;
    }
    let version = job.get("workflow_version").and_then(Value::as_i64);
    let terminal = job
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|s| {
            s.get("spec_slug").and_then(Value::as_str) == Some(WITHDRAWN_VERDICT)
                || s.pointer("/metadata/outcome_kind").and_then(Value::as_str)
                    == Some(WITHDRAWN_VERDICT)
        });
    if terminal {
        WithdrawalReadback::ClosurePending { version }
    } else {
        WithdrawalReadback::MissingTerminal { version }
    }
}

/// PURE: what the door says when its last read-back is not `Closed` —
/// `None` when it is. `last` is the last read's classification, or the
/// error that read returned, whole; `reads` is how many reads were made.
///
/// Only [`WithdrawalReadback::MissingTerminal`] names a terminal, and it
/// names the version the packet IS pinned to. None of them advises a
/// publish: a publish moves no in-flight packet (CLAUDE.md §Jobs), so
/// it could not have closed one, and the advice sent a coordinator to a
/// version two behind the one the packet already ran.
pub(crate) fn withdrawal_readback_refusal(
    short: &str,
    packet: &str,
    last: &std::result::Result<WithdrawalReadback, String>,
    reads: u32,
) -> Option<String> {
    let pinned = |v: &Option<i64>| match v {
        Some(n) => format!("gate-run v{n}"),
        None => "the gate-run version it is pinned to (the read did not say which)".into(),
    };
    let reread = format!("re-read it with `boss-api GET /api/jobs/{packet}`");
    match last {
        Ok(WithdrawalReadback::Closed) => None,
        Ok(WithdrawalReadback::OtherVerdict { verdict }) => Some(format!(
            "gate-run {short}: the read-back shows the verdict step completed `{verdict}` — \
             left as written, not a recorded withdrawal. {reread}."
        )),
        Ok(WithdrawalReadback::ClosurePending { version }) => Some(format!(
            "gate-run {short} recorded `withdrawn`, and the packet carries the `withdrawn` \
             outcome step of {}, but after {reads} read(s) that step had not completed — \
             closure PENDING, not refused. Nothing more is owed from this door; {reread}.",
            pinned(version)
        )),
        Ok(WithdrawalReadback::MissingTerminal { version }) => Some(format!(
            "gate-run {short} recorded `withdrawn`, but {} put no `withdrawn` outcome step \
             on this packet, so nothing on it can close on that word. The verdict step reads \
             as written; {reread}.",
            pinned(version)
        )),
        Ok(WithdrawalReadback::VerdictNotRead) => Some(format!(
            "gate-run {short}: the verdict writes were accepted, but {reads} read(s) did not \
             show the verdict step completed `withdrawn` — UNKNOWN; {reread}."
        )),
        Err(e) => Some(format!(
            "gate-run {short}: the verdict writes were accepted, but the last of {reads} \
             read(s) failed — UNKNOWN, not refused: {e}. {reread}."
        )),
    }
}

/// How many reads a withdrawal makes of its packet, and how far apart,
/// before it reports a closure still pending. The measured lag from the
/// verdict step completing to the `withdrawn` terminal completing was
/// 1.39 s and 1.95 s (gate-runs 80f7d03b, 5286a359, 2026-10-17); thirty
/// reads a second apart is fifteen times the longer.
const WITHDRAW_READBACK_READS: u32 = 30;
const WITHDRAW_READBACK_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Read the withdrawn packet back through the jobs API at `base` until
/// it is [`WithdrawalReadback::Closed`] or
/// [`WithdrawalReadback::MissingTerminal`] or a different completed
/// verdict (none can be rewritten), or
/// `reads` reads have been made. Returns the last observation — a
/// failed read stays its error, never a classification — and how many
/// reads were made.
pub(crate) async fn read_back_withdrawal(
    http: &crate::machine_http::MachineClient,
    base: &str,
    packet: &str,
    reads: u32,
    every: std::time::Duration,
) -> (std::result::Result<WithdrawalReadback, String>, u32) {
    let path = format!("/api/jobs/{packet}");
    let mut last = Err("no read was made".to_string());
    for n in 1..=reads.max(1) {
        last = match api_at(http, base, reqwest::Method::GET, &path, None).await {
            Ok(Some(job)) => Ok(withdrawal_readback(&job)),
            Ok(None) => Err(format!("GET {path} returned no body")),
            Err(e) => Err(format!("{e:#}")),
        };
        if matches!(
            last,
            Ok(WithdrawalReadback::Closed
                | WithdrawalReadback::MissingTerminal { .. }
                | WithdrawalReadback::OtherVerdict { .. })
        ) || n >= reads
        {
            return (last, n);
        }
        tokio::time::sleep(every).await;
    }
    (last, reads.max(1))
}

/// PURE: the refusal once any runner pod exists for the packet's Jobs,
/// given each Job's name and how many pods it has — `None` when none
/// does, and every listed Job may be deleted.
///
/// "BEFORE ANY RUNNER POD HAS STARTED" IS READ AS "BEFORE ANY POD
/// EXISTS", on purpose. A pod that exists may be pulling, mounting,
/// cloning or judging, and those are not told apart reliably from the
/// session's reads; deleting its Job mid-run and recording that the gate
/// never ran would be the record lying. A Job whose pod never appeared
/// ran nothing, and deleting it is the dev session's own Role verb —
/// the one `boss gate` already uses to clear a previous Job.
pub(crate) fn pods_refusal(jobs: &[(String, usize)]) -> Option<String> {
    let (job, pods) = jobs.iter().find(|(_, pods)| *pods > 0)?;
    Some(format!(
        "boss gate --withdraw: REFUSED — gate Job {job} already has {pods} pod(s), so this \
         run may be cloning or judging now. A withdrawal records that the run never began, \
         and that would not be true. Let it report: its verdict is the record."
    ))
}

/// The receipt a withdrawal records, in the shape `refused_because`
/// set: the verdict word, an EMPTY head (this run gated no tree, so no
/// reader may take it for a verdict on one), why, and — when a car
/// already vouches for the head — what it defers to.
pub(crate) fn withdrawal_receipt(because: &str, vouch: Option<&Vouch>) -> Value {
    json!({
        "verdict": WITHDRAWN_VERDICT,
        "head": "",
        "mode": "",
        "fails": [],
        "withdrawn_because": because,
        "defers_to": vouch.map(|v| json!({
            "car": v.car,
            "head": v.head,
            "verdict": "green",
            "where": v.where_it_is,
        })),
    })
}

/// The reason a withdrawal gives when a car already vouches for the
/// head — the machine's words, so the conductor and the door write one
/// sentence for one fact.
pub(crate) fn vouched_reason(v: &Vouch) -> String {
    format!(
        "car {} ({}) already carries a CURRENT green receipt for {}, so this run has \
         nothing left to decide; a re-gate of that head is refused as a twin (02165b1d), \
         and its green would only repeat the receipt the car holds (backlog 8d7d0a2b)",
        &v.car[..8.min(v.car.len())],
        v.where_it_is,
        &v.head[..12.min(v.head.len())],
    )
}

/// PURE: the warning a gate owes when its green will strand a parked car.
///
/// WHY (backlog 539cad85, the durable half of bb49056b). A green refreshes
/// a car at the dock only when it carries park intent — the auto-park
/// handler reads the `park_*` keys and writes `regate_receipt` onto the
/// parked car (`ParkAction::Refresh`; observed on car 9972ae75,
/// 2026-09-19). A BARE re-gate goes green beside the car and changes
/// nothing on it, so the car keeps vouching for the head it was parked at
/// and every train refuses it as "gated, then changed". Measured twice:
/// car 179c1859 (2026-09-20) and car 817b1b84 (2026-09-21), the second
/// left behind by seventeen trains. CLAUDE.md said a bare re-gate was
/// enough, and correcting the document did not stop the verb accepting
/// one silently; this gate already holds both facts at launch.
///
/// A WARNING, NOT A REFUSAL: gating a branch without parking it is
/// legitimate (re-running a flaked check, a hand repair), so this says
/// what will not happen and names the call that does it. Only a car AT
/// THE DOCK is named — a boarded car is the conductor's, and a spent one
/// is history — by the same predicate the auto-park handler refreshes.
pub(crate) fn unrefreshed_car_warning(
    branch: &str,
    has_park_intent: bool,
    cars: &[Value],
) -> Option<String> {
    if has_park_intent {
        return None;
    }
    let car = boss_jobs::car::parked_car_for(cars, branch)?;
    let id = car.get("id").and_then(Value::as_str).unwrap_or("?");
    let id = &id[..8.min(id.len())];
    let vouches = crate::receipt::select_receipt(car)
        .and_then(|r| r.get("head").and_then(Value::as_str).map(str::to_string))
        .map(|h| format!("the head its receipt names, {}", &h[..12.min(h.len())]))
        .unwrap_or_else(|| "the receipt it was parked with".to_string());
    // AND IT KEEPS ITS PROBE (backlog 79a17c7a): `--finish` copies this
    // green's receipt, and a bare green states no probe, so the car keeps
    // the one its first gate stated — car bfb219b4 was proven FAILING on
    // correct code after a review fold rewrote the line its probe grepped.
    let kept = car
        .pointer(&format!("/metadata/{}", boss_jobs::car::PROOF_PROBE))
        .and_then(Value::as_str)
        .and_then(|p| p.lines().find(|l| !l.trim().is_empty()))
        .map(|first| {
            let first: String = first.chars().take(120).collect();
            format!(
                "\n  And the car keeps its probe, which a bare green cannot replace: {first}\n  \
                 If this head changed a line that probe reads, re-gate WITH --park-probe and \
                 --park-expect (or --park-file) instead: that green refreshes the car and its \
                 probe together."
            )
        })
        .unwrap_or_default();
    Some(format!(
        "boss gate: WARNING — car {id} is parked at the dock for {branch}, and this gate \
         carries no park intent, so a green here will NOT refresh it: the car keeps \
         vouching for {vouches}, and a train refuses it as \"gated, then changed\" if the \
         branch has moved (cars 179c1859, 817b1b84; backlog 539cad85).\n  \
         After this green, carry it onto the car with: boss rerail {id} --finish\n  \
         If you only meant to re-run a check, nothing is wrong.{kept}"
    ))
}

/// Gather the landing signals: a quiet fetch of main so the local
/// objects can answer the content comparison (a clone behind the forge
/// is how 26b3d203's wrong answers were made), then `boss merged`'s
/// observation, then the SoR's closed cars for the branch. Every probe
/// is allowed to fail; an unobservable signal is `None`, never a
/// landing.
async fn observe_landing(
    http: &crate::machine_http::MachineClient,
    branch: &str,
    sha: &str,
) -> Option<Landing> {
    let _ = crate::git_auth::command()
        .args(["fetch", "--quiet", "origin", "main"])
        .status();
    let v = crate::merged::verdict(&crate::merged::observe(".", "origin", branch));
    // BEST EFFORT, like every signal here: an unreadable list — a dark
    // door, or a 200 that is not a list, which `rows` refuses rather
    // than reading as "no closed car" (7b7e0529) — is judged without the
    // cars, and SAID, because silence would read as a clean guard.
    let cars = api(
        http,
        reqwest::Method::GET,
        &format!("/api/jobs?kind=ship-a-change&status=closed&subject_id={branch}&limit=20"),
        None,
    )
    .await
    .and_then(rows)
    .unwrap_or_else(|e| {
        eprintln!(
            "boss gate: could not read the closed cars for {branch} ({e:#}) — the landed \
             guard judges from git alone"
        );
        Vec::new()
    });
    landing(&v, &cars, branch, sha)
}

/// Close a just-registered gate-run whose setup FAILED after the packet
/// was filed, so the failure leaves no orphan (ed7f1355: a guard fired
/// after the packet was filed, the packet sat open with no runner to
/// ever complete it, closing it honestly meant hand-writing a receipt,
/// and that hand-written head then shadowed the real green in `boss
/// park`). Machine-written `lost` with an empty head — the launch never
/// resolved one, and an empty head is exactly what keeps this receipt
/// from ever matching a real one.
///
/// REACHED ONLY BY A GENUINE ENVIRONMENT FAILURE, since fd217c65: the
/// bound, the queue cap and the shared-workspace law are decided by
/// [`admission`] before a packet exists and file nothing. `lost` is the
/// truthful terminal for what is left here — a system of record that
/// went away mid-setup — and it was a lie for the 21 bounded refusals it
/// recorded on 2026-09-08.
///
/// Best-effort by design: the refusal is the primary fact and must
/// surface either way; a failed close is reported beside it rather than
/// replacing it.
/// The read behind a re-gate's stamp: closed gate-runs at exactly this
/// branch and head, narrowed at the server by the containment door
/// (`metadata=`, url-encoded the way `boss job list --where` sends it —
/// one encoder, `job::QUERY_VALUE`). Closed only: an open run at the
/// head is still running, and `reusable_packet` attaches to it instead.
/// A head is gated a handful of times at most, so the page is small.
pub(crate) fn prior_runs_query(branch: &str, sha: &str) -> String {
    let doc = json!({ "branch": branch, "sha": sha }).to_string();
    format!(
        "/api/jobs?kind=gate-run&status=closed&full=true&metadata={}&limit=20",
        percent_encoding::utf8_percent_encode(&doc, crate::job::QUERY_VALUE)
    )
}

/// WHAT THIS LAUNCH RE-GATES, if anything: the newest closed gate-run
/// at the same branch and sha, when it was not green —
/// `boss_jobs::flake::prior`, the one definition. Backlog
/// 36cc4913: 4 of 11 red gates in two days were not the branch's
/// fault, and each was recorded exactly like an author's red, so the
/// flakiest check was a memory. A re-gate at an UNCHANGED head is the
/// operator saying "the branch did not move; judge it again", and the
/// relationship between the two runs is what turns a flake into a
/// count — stamped here at launch as `regate_of`, and settled by the
/// verdict: a green stamps `flake_of` (the auto-park handler, which
/// reads every green), a red stamps nothing.
///
/// A PRIOR THAT REFUSED IS NOT A RED AND STAMPS NOTHING (backlog
/// bd4e8fb1). It judged nothing about the branch, so there is no red to
/// call a flake — the receipt says which it was, and `flake::prior`
/// reads it. Gate-run 924b4cbe recorded `failed` over an edit-level
/// lint that could not reach the registry; counted as a red, the green
/// behind it would have put that lint's name in the FLAKES tally.
///
/// Never an automatic retry: a retry hides the flake; a named re-gate
/// records it. BEST EFFORT: an unreadable record is `None` with a note,
/// never a refusal — this is a stamp, not a gate condition, and a dark
/// SoR must not stop a launch that `wait_for_verdict` is built to
/// survive.
async fn observe_prior(
    http: &crate::machine_http::MachineClient,
    base: &str,
    branch: &str,
    sha: &str,
) -> Option<boss_jobs::flake::Prior> {
    match api_at(
        http,
        base,
        reqwest::Method::GET,
        &prior_runs_query(branch, sha),
        None,
    )
    .await
    .and_then(rows)
    {
        Ok(runs) => boss_jobs::flake::prior(&runs, branch, sha),
        Err(e) => {
            eprintln!(
                "boss gate: could not read earlier gate-runs at this head ({e:#}) — the gate \
                 runs anyway; a green here will not be recorded as a flake of anything"
            );
            None
        }
    }
}

/// The verdict word that belongs on the step BESIDE a receipt.
///
/// THE RECEIPT DECIDES, the same way the runner decides (backlog
/// c67bdbae): `gate.sh` writes `verdict: refused` when it declined to
/// judge at all, and a step that says something else beside it makes
/// the packet contradict itself in one write. Until the protocol had
/// the word this verb could only write `lost` — true of the verdict's
/// fate, silent about the refusal, and indistinguishable from a runner
/// that died without saying anything (backlog ff5b9634).
///
/// A word the protocol does not declare — no receipt, a receipt that
/// would not parse, a verdict from some later tree — reads as `lost`:
/// the conservative answer for a run whose record cannot be read, and
/// never a guess the field validator would refuse.
fn step_verdict(receipt: &Value) -> &'static str {
    match receipt.get("verdict").and_then(Value::as_str) {
        Some("green") => "green",
        Some("failed") => "failed",
        Some("refused") => "refused",
        Some(WITHDRAWN_VERDICT) => WITHDRAWN_VERDICT,
        _ => "lost",
    }
}

/// The `record-verdict` step's metadata for a receipt: the receipt
/// itself as the JSON string `boss receipt` reads, and the one verdict
/// word it names. Both refusal paths in this verb write through here so
/// the two halves of the record cannot disagree — the failure mode
/// measured on gate-run d14b0768, where the uploaded receipt said
/// `refused` and the verdict beside it said something else.
fn verdict_metadata(receipt: &Value) -> Result<Value> {
    Ok(json!({
        "verdict": step_verdict(receipt),
        "receipt": serde_json::to_string(receipt)?,
    }))
}

/// The two writes that record a receipt on the verdict step, in order:
/// the verdict and receipt through the step's MERGE door, then a
/// status-only flip. Pure, so the shape is pinned without a socket.
///
/// Why two writes and not the one PUT this used to be (e39a9d2a, the
/// car after the gate-runner's, 2026-09-23): the step PUT REPLACES
/// `metadata` wholesale, and the registry materializes the step's
/// `metadata_defaults` onto it at admission — gate-run.toml gives the
/// verdict step `heartbeat_at` — so a fresh `{verdict, receipt}` body
/// deletes every stored key it does not name. The item's last car makes
/// the PUT refuse such a body outright; this verb would then fail to
/// close the very packets it exists to close. The merge door lands the
/// keys against the row as it stands and touches nothing else. It goes
/// FIRST because `verdict` is required at done and the flip is where
/// that is judged. The runner (infra/gate-runner/run.sh) writes the same
/// step the same way, so the record reads one way whichever side wrote.
fn verdict_writes(
    packet: &str,
    step_id: &str,
    receipt: &Value,
) -> Result<Vec<(reqwest::Method, String, Value)>> {
    Ok(vec![
        (
            reqwest::Method::PATCH,
            format!("/api/jobs/{packet}/steps/{step_id}/metadata"),
            verdict_metadata(receipt)?,
        ),
        (
            reqwest::Method::PUT,
            format!("/api/jobs/{packet}/steps/{step_id}"),
            json!({ "status": "completed" }),
        ),
    ])
}

/// Record `receipt` on the gate-run's `Record the receipt` step — the
/// one writer both refusal paths share, so neither can drift back to a
/// metadata-carrying PUT on its own.
async fn write_verdict(
    http: &crate::machine_http::MachineClient,
    packet: &str,
    receipt: &Value,
) -> Result<()> {
    let job = api(
        http,
        reqwest::Method::GET,
        &format!("/api/jobs/{packet}"),
        None,
    )
    .await?
    .ok_or_else(|| anyhow!("gate-run {packet} vanished"))?;
    let step_id = job
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("title").and_then(Value::as_str) == Some("Record the receipt"))
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("gate-run {packet} has no verdict step"))?
        .to_string();
    for (method, path, body) in verdict_writes(packet, &step_id, receipt)? {
        api(http, method, &path, Some(body)).await?;
    }
    Ok(())
}

/// Normalise `--mode` into what `gate.sh` actually accepts, or refuse.
///
/// THE HELP TEXT NAMED A VALUE THE RUNNER REJECTS. It said `e.g.
/// "auto"`; gate.sh accepts `--auto`; the mode travels through verbatim
/// as `$GATE_MODE`. So following the documentation produced
/// `gate.sh: unknown arg: auto` — and not at the command line. It
/// produced it after a packet was filed, a manifest rendered, a Job
/// created, a pod scheduled and the repo cloned. On 2026-08-27 that
/// cost a whole gate slot (job gate-w6x6b, packet 37af315b) for a typo.
///
/// Two changes, and the order is the point. The friendly spelling is
/// ACCEPTED, so `auto` now means what the help always claimed; and
/// anything unrecognised is refused HERE, before the cluster is
/// touched. That is the same shape as [`render_job`]'s placeholder
/// check — validate before acting, because acting destroys the evidence.
///
/// `-p <crate>` passes through unexamined, deliberately. gate.sh owns
/// whether a crate exists, and it already refuses a `-p` set that does
/// not cover what the tree changed; re-deciding that here would be a
/// second definition to drift from (CLAUDE.md §9a).
/// How a launch intent records a FULL gate: the empty runner argument is
/// spelled out, so the record never reads as a missing value. ONE
/// constant for the writer (`reservation::execution_mode`) and the reader
/// that requires a full car green (`train_gate_reuse::assess`): the first
/// cut of that reader required "" and so could never qualify a real car
/// (backlog bbc13a4e, measured 2026-10-19).
pub(crate) const RECORDED_FULL_MODE: &str = "full";

pub(crate) fn normalize_mode(mode: &str) -> Result<String> {
    let m = mode.trim();
    match m {
        "" => Ok(String::new()),
        "auto" | "--auto" => Ok("--auto".to_string()),
        _ if m.starts_with("-p ") && m.len() > 3 => Ok(m.to_string()),
        _ => bail!(
            "`--mode {m}` is not a gate mode. gate.sh accepts `--auto` (or plain \
             `auto`, which means the same here) and `-p <crate>`; omit --mode for a \
             full gate.\n  Refusing now rather than after a pod is scheduled and the \
             repo cloned — which is where this used to be discovered."
        ),
    }
}

/// The gate.sh flag that runs named lints and nothing else, against the
/// gated head merged with main — the dock's LINT DELTA (backlog
/// ce60b5c6, design 7c4024d8 Q2). Measured 2026-11-19: twelve dock
/// re-gates, a quarter of the day's bay time, all green, and four of them
/// answered #1850's one changed lint with a 41-minute full gate.
pub(crate) const LINTS_FLAG: &str = "--lints";

/// The receipt `mode` gate.sh writes for a `--lints` run. ONE spelling for
/// the gate's writer and every reader that must refuse such a receipt as
/// a car's gate (`park::receipt_for`). The dock accepted it as a delta
/// until backlog 40776aa6.
pub(crate) const LINTS_RECEIPT_MODE: &str = "lints";

/// PURE: the lints a `--lints` argument names, or `None` when it is not
/// one or names anything but top-level `infra/lint/<name>.sh` files. The
/// shape is checked HERE, before a pod is scheduled, and again by gate.sh,
/// which owns whether each lint exists on main.
pub(crate) fn lints_of_mode(mode: &str) -> Option<Vec<String>> {
    let list = mode.trim().strip_prefix(LINTS_FLAG)?.strip_prefix(' ')?;
    let lints: Vec<String> = list.split(',').map(str::to_string).collect();
    let well_formed = |p: &str| {
        p.strip_prefix("infra/lint/")
            .and_then(|n| n.strip_suffix(".sh"))
            .is_some_and(|stem| {
                !stem.is_empty()
                    && !stem.starts_with('.')
                    && stem
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
    };
    lints.iter().all(|p| well_formed(p)).then_some(lints)
}

/// `normalize_mode` for a LAUNCH — the one the conductor files and the
/// reservation binds (`reservation::execution_mode`): every CLI mode,
/// plus the dock's `--lints`. Kept apart from `normalize_mode` so `boss
/// gate --mode` can never ask for a lints-only green, which is not a
/// car's gate and must never carry a park intent.
pub(crate) fn normalize_launch_mode(mode: &str) -> Result<String> {
    let m = mode.trim();
    if m.starts_with(LINTS_FLAG) {
        return match lints_of_mode(m) {
            Some(_) => Ok(m.to_string()),
            None => bail!(
                "`{m}` is not a lint delta: {LINTS_FLAG} takes top-level \
                 infra/lint/<name>.sh paths, comma-separated"
            ),
        };
    }
    normalize_mode(m)
}

/// The head the runner actually gated, read off the receipt it reported
/// onto the packet's record-verdict step.
///
/// THE PACKET'S OWN `sha` CAN LIE (410bf724). This verb resolves the
/// branch with `ls-remote` and files that sha; the RUNNER then clones
/// from the forge and gates whatever head it finds. Move the branch in
/// between and the two differ — and only the receipt, written by the
/// process that ran the checks, says which tree the verdict is about.
///
/// The receipt travels as a JSON STRING inside the step metadata (the
/// same encoding `boss receipt` parses), so it needs a second parse. A
/// runner that died before a receipt reports prose in this field
/// ("runner died before a receipt: …"), which fails that parse and
/// correctly reads as "no gated head".
pub(crate) fn receipt_head(packet: &Value) -> Option<String> {
    let step = crate::train::find_step(
        packet,
        gate_admission::VERDICT_SLUG,
        gate_admission::VERDICT_TITLE,
    )?;
    gate_admission::receipt_head(step.get("metadata")?)
}

/// The metadata correction a packet is owed once its receipt lands.
///
/// `recorded` is the `sha` the packet carries (what this verb resolved
/// before launching); `gated` is the receipt's head (what the runner
/// checked out and ran the gate against). When they differ the packet
/// is lying about which tree its verdict covers, so the truthful head
/// takes over the `sha` field and the request survives as
/// `requested_head` — provenance, not a key. `None` means the packet
/// already tells the truth, or there is no receipt to correct it with.
pub(crate) fn truth_patch(recorded: &str, gated: Option<&str>) -> Option<Value> {
    let gated = gated?;
    (!gated.is_empty() && gated != recorded).then(|| {
        let mut patch = serde_json::Map::new();
        patch.insert("sha".into(), json!(gated));
        if !recorded.is_empty() {
            patch.insert("requested_head".into(), json!(recorded));
        }
        Value::Object(patch)
    })
}

/// The first words of every warning `boss gate` prints about a park
/// intent (backlog 39fd6363). The probe advisories are capitalised and
/// print before the launch line, and run bfeec18c read one as a refusal
/// and launched a second time while the first launch was still running.
/// A warning says what it is before it says anything else.
pub(crate) const LAUNCH_WARNING_LEAD: &str = "boss gate: WARNING (launching anyway): ";

/// What a launch says when the head it is about to file for gained an
/// open gate-run while it was being prepared — a second launch of the
/// same branch@sha (backlog 39fd6363: 6f84f4f2 and 2c0cc70a, filed
/// 0.93 s apart). It follows that run instead of filing another.
pub(crate) fn second_launch_line(id: &str, branch: &str, sha: &str) -> String {
    format!(
        "boss gate: gate-run {id} already owns {branch}@{sha} — not filing a second one \
         for the same head. Follow it with \
         `boss gate {id} --wait`."
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnsubmittedFiling {
    Pending,
    Expired,
    Unknown,
}

/// A read of filing liveness. Expiry never releases the claim on this
/// head (review 941bdcd5 F1). A launch or verdict record takes precedence
/// over the filing marker, even if it is incomplete.
pub(crate) fn unsubmitted_filing(
    row: &Value,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<UnsubmittedFiling> {
    use boss_jobs::gate_reservation as model;

    let md = row.get("metadata")?;
    if row["status"].as_str() != Some("open")
        || md[gate_admission::FILING_PENDING].as_bool() != Some(true)
        || model::unresolved_intent(md)
        || [
            model::OBSERVATION,
            LAUNCHING_AT,
            LAUNCHED_AT,
            "gate_orphan_claim",
        ]
        .iter()
        .any(|key| md.get(*key).is_some())
        || crate::train::find_step(
            row,
            gate_admission::VERDICT_SLUG,
            gate_admission::VERDICT_TITLE,
        )
        .is_some_and(|step| {
            crate::train::step_done(Some(step)) || step.pointer("/metadata/verdict").is_some()
        })
    {
        return None;
    }

    let last_seen = match model::read(md) {
        Ok(Some(reservation)) if reservation.consumed => return None,
        Ok(Some(reservation)) => model::instant(&reservation.heartbeat_at),
        Ok(None) => md
            .get(QUEUE_HEARTBEAT_AT)
            .or_else(|| md.get(QUEUED_AT))
            .or_else(|| row.get("opened_at"))
            .or_else(|| md.get("opened_at"))
            .and_then(Value::as_str)
            .and_then(model::instant),
        Err(_) => None,
    };
    Some(match last_seen {
        Some(at) if (now - at).num_seconds() > model::TTL_SECONDS => UnsubmittedFiling::Expired,
        Some(_) => UnsubmittedFiling::Pending,
        None => UnsubmittedFiling::Unknown,
    })
}

impl UnsubmittedFiling {
    fn line(self, packet: &str) -> String {
        match self {
            Self::Pending => format!("{packet} was filed; its durable submission is pending"),
            Self::Expired => format!(
                "gate-run {packet} still owns this head. Its filing heartbeat window expired \
                 without a durable submission. Wait for the conductor to settle it. If you are \
                 authorized and have confirmed the filer is inactive, use \
                 boss gate --withdraw {packet} --reason '<why>'."
            ),
            Self::Unknown => format!(
                "gate-run {packet} was filed without a durable submission. The filing's \
                 liveness could not be determined from its timestamps."
            ),
        }
    }
}

pub(crate) fn unsubmitted_filing_line(
    row: &Value,
    packet: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    unsubmitted_filing(row, now).map(|filing| filing.line(packet))
}

fn gate_attachment_refusal(
    packet: &str,
    launch_flags: &[&str],
    mode: Option<&str>,
    row: &Value,
) -> Option<String> {
    let mut discarded = launch_flags.to_vec();
    if mode.is_some_and(|mode| {
        row.pointer("/metadata/gate_submission/intent/mode")
            .and_then(Value::as_str)
            != Some(mode)
    }) {
        discarded.push("--mode");
    }
    let filing = unsubmitted_filing(row, boss_clock_client::wall_now());
    if filing == Some(UnsubmittedFiling::Expired) {
        let line = UnsubmittedFiling::Expired.line(packet);
        return Some(if discarded.is_empty() {
            line
        } else {
            format!("{} would be dropped. {line}", discarded.join(", "))
        });
    }
    (!discarded.is_empty()).then(|| {
        format!(
            "gate-run {packet} already owns the launch; {} would be dropped. \
             Reattach with boss gate {packet} --wait",
            discarded.join(", ")
        )
    })
}

async fn check_gate_attachment(
    http: &crate::machine_http::MachineClient,
    packet: &str,
    launch_flags: &[&str],
    mode: Option<&str>,
    row: &Value,
) -> Result<()> {
    if let Some(why) = gate_attachment_refusal(packet, launch_flags, mode, row) {
        bail!("{why}");
    }
    if row["metadata"][gate_admission::FILING_PENDING].as_bool() == Some(true)
        && row.pointer("/metadata/gate_submission").is_none()
    {
        // A filing without its durable receipt can be pinned to an
        // older protocol that cannot accept this submission.
        reservation::require_filing_protocol(http, row).await?;
    }
    Ok(())
}

enum GateFiling {
    Admitted(String),
    Occupied(String),
}

/// Only the admission fence's own conflict is an attachable answer.
/// An unrelated refusal, or a fence answer without its winner, stops here.
async fn file_gate_packet(
    http: &crate::machine_http::MachineClient,
    body: Value,
) -> Result<GateFiling> {
    let base = jobs_base()?;
    let method = reqwest::Method::POST;
    let path = "/api/jobs";
    let signature = crate::identity::signature_for(&method, path, crate::identity::caller());
    let (status, bytes) = crate::sor_client::api_response_at_signed_with(
        http,
        &base,
        method.clone(),
        path,
        Some(body),
        signature,
        &[],
    )
    .await?;
    if let Some(packet) = occupied_gate_packet(status, &bytes)? {
        return Ok(GateFiling::Occupied(packet));
    }
    if !status.is_success() {
        return Err(crate::sor_client::http_refusal(
            &crate::sor_client::service_at(&base),
            &method,
            path,
            status,
            &bytes,
        ));
    }
    let created: Value =
        serde_json::from_slice(&bytes).context("reading new gate-run admission")?;
    let packet = created
        .get("data")
        .unwrap_or(&created)
        .get("id")
        .and_then(Value::as_str)
        .context("jobs api did not return an id for the new gate-run packet")?;
    Ok(GateFiling::Admitted(packet.into()))
}

fn occupied_gate_packet(status: reqwest::StatusCode, bytes: &[u8]) -> Result<Option<String>> {
    if status != reqwest::StatusCode::CONFLICT {
        return Ok(None);
    }
    let Ok(row) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(None);
    };
    if row.get("code").and_then(Value::as_str) != Some(gate_admission::CONFLICT_CODE) {
        return Ok(None);
    }
    let packet = row
        .get("packet")
        .and_then(Value::as_str)
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .context("gate admission conflict did not name an exact gate-run packet")?;
    Ok(Some(packet.into()))
}

/// The gate-run packet for this exact branch and sha, if one is already
/// open.
///
/// Reuse rather than file-a-fresh-one is the whole reason this is a
/// verb: a died run leaves an open packet, and the by-hand discipline
/// of "one packet per run" turns that into a permanent orphan.
pub(crate) fn reusable_packet(open: &[Value], branch: &str, sha: &str) -> Option<String> {
    open.iter()
        .find(|j| {
            let verdict = crate::train::find_step(
                j,
                gate_admission::VERDICT_SLUG,
                gate_admission::VERDICT_TITLE,
            );
            let verdict = verdict
                .and_then(|step| step.get("metadata"))
                .map(|md| (md, crate::train::step_done(verdict)));
            gate_admission::occupies(&j["metadata"], verdict, branch, sha)
        })
        .and_then(|j| j.get("id").and_then(Value::as_str))
        .map(str::to_string)
}

/// The verdict this gate-run has RECORDED — its verdict step completed —
/// when that verdict judged no tree. A verdict merged
/// onto a step not yet completed is not recorded: its writer has not
/// finished, and the packet still owns its request.
pub(crate) fn unjudged_verdict(packet: &Value) -> Option<&str> {
    let step = crate::train::find_step(
        packet,
        gate_admission::VERDICT_SLUG,
        gate_admission::VERDICT_TITLE,
    )?;
    gate_admission::unjudged_verdict(step.get("metadata")?, crate::train::step_done(Some(step)))
}

/// What the forge (`origin`, as seen from `repo`) answered about
/// `refs/heads/<branch>` — a head, a clean absence, or no answer — read
/// by the one reading `boss receipt` uses (`receipt::read_lookup`).
pub(crate) fn look_up_forge_branch_in(repo: &Path, branch: &str) -> crate::receipt::BranchLookup {
    let refname = format!("refs/heads/{branch}");
    let ran = crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(["ls-remote", "origin", &refname])
        .output();
    crate::receipt::read_lookup(
        &format!("git -C {} ls-remote origin {refname}", repo.display()),
        &refname,
        ran,
    )
}

/// The forge as a refusal names it: `origin` and its URL, with any
/// credential in the URL's userinfo left out — the sentence is printed
/// to a terminal and quoted in transcripts. Just `origin` when the URL
/// cannot be read.
pub(crate) fn forge_named_in(repo: &Path) -> String {
    crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|u| !u.is_empty())
        .map_or_else(
            || "origin".to_string(),
            |u| format!("origin ({})", without_userinfo(&u)),
        )
}

/// `scheme://user:pass@host/path` → `scheme://host/path`; anything
/// without a `scheme://…@` authority is returned as given. The authority
/// ends at the first `/`, `?` or `#` (RFC 3986 §3.2), so an `@` after a
/// query or fragment is not read as userinfo: `http://a?@b/` connects to
/// `a`, and reading it as `b` would let a forge comparison be steered
/// (backlog 0ddc437f).
fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_string(),
    }
}

/// The file that spells the estate's forge (`forge_url`), read from the
/// launch tree as the runner manifest is (backlog 0ddc437f).
pub(crate) const ESTATE_FILE: &str = "infra/estate/estate.toml";

/// `forge_url` out of the estate file's text, read as TOML so a key that
/// merely begins with the name is not taken for it. None when absent,
/// empty or unparseable.
pub(crate) fn estate_forge_url(estate_toml: &str) -> Option<String> {
    toml::from_str::<toml::Table>(estate_toml)
        .ok()?
        .get("forge_url")?
        .as_str()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

/// The repository is a separate fact from the forge host (8456a6cc).
/// Missing or ambiguous paths cannot identify the runner's repository.
pub(crate) fn estate_forge_repository(estate_toml: &str) -> Option<String> {
    let forge = estate_forge_url(estate_toml)?;
    if forge.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let table = toml::from_str::<toml::Table>(estate_toml).ok()?;
    let repository = table.get("forge_repository")?.as_str()?;
    if repository.split('/').any(|part| {
        part.is_empty()
            || matches!(part, "." | "..")
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    }) {
        return None;
    }
    Some(format!("{}/{}", forge.trim_end_matches('/'), repository))
}

pub(crate) fn forge_repository_in(repo: &Path) -> Result<String> {
    let path = repo.join(ESTATE_FILE);
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    estate_forge_repository(&text).with_context(|| {
        format!(
            "{} must spell forge_url and a relative forge_repository path",
            path.display()
        )
    })
}

/// Match the repository itself, not a host prefix or a child path.
fn is_forge_repository(url: &str, forge: &str) -> bool {
    let url = without_userinfo(url.trim());
    let forge = without_userinfo(forge.trim());
    let forge = forge.trim_end_matches('/');
    !forge.is_empty() && url.trim_end_matches('/') == forge
}

/// The refusal for a launch whose working directory's `origin` is not the
/// estate's forge repository — or None when it is (0ddc437f, 8456a6cc).
///
/// WHY. The runner fetches every gated branch from the forge (FORGE_URL in
/// the script ConfigMap, derived from `forge_url` + `forge_repository`), while this verb
/// resolves the branch with `ls-remote origin` in the directory it is run
/// from. A clone whose origin is a mirror, the conductor's working clone
/// or a local path that HAS the branch therefore launched with no warning,
/// the runner's fetch failed and the run was recorded lost — and the
/// absent-branch refusal's `git push origin` advice pushed to the same
/// wrong place. Both the fetch and the push url are judged: `git push
/// origin` follows the push url. No origin, or no forge to compare it
/// with (`forge` is `Err` with the reason), is refused rather than
/// trusted, because then nothing says the runner can fetch the branch.
pub(crate) fn origin_refusal(
    fetch: Option<&str>,
    push: Option<&str>,
    forge: Result<&str, &str>,
) -> Option<String> {
    let forge = match forge {
        Ok(forge) => forge,
        Err(why) => {
            return Some(format!(
                "boss gate: REFUSED — the estate's forge could not be read from {ESTATE_FILE} \
                 ({why}), so whether this working directory's origin is the host the runner \
                 fetches from cannot be judged (backlog 0ddc437f).\n  Gate from the root of a \
                 checkout of the forge, whose {ESTATE_FILE} spells forge_url and forge_repository. Nothing was filed \
                 and no bay was taken."
            ));
        }
    };
    let forge_shown = without_userinfo(forge.trim());
    let Some(fetch) = fetch.map(str::trim).filter(|u| !u.is_empty()) else {
        return Some(format!(
            "boss gate: REFUSED — this working directory has no origin remote git can read, \
             and the runner fetches every gated branch from the forge, {forge_shown} \
             (forge_url + forge_repository in {ESTATE_FILE}); nothing says the branch is there (backlog \
             0ddc437f).\n  Gate from a clone of the forge: `git remote add origin \
             {forge_shown}`, push the branch to it, then gate again. \
             Nothing was filed and no bay was taken."
        ));
    };
    // `git remote get-url --push` answers the fetch url when no push url
    // is set, so an unread push url is judged as the fetch url.
    let push = push
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(fetch);
    if is_forge_repository(fetch, forge) && is_forge_repository(push, forge) {
        return None;
    }
    let (fetch_shown, push_shown) = (without_userinfo(fetch), without_userinfo(push));
    let origin = if fetch_shown == push_shown {
        format!("origin is {fetch_shown}")
    } else {
        format!("origin fetches from {fetch_shown} and pushes to {push_shown}")
    };
    Some(format!(
        "boss gate: REFUSED — this working directory's origin is not the estate's forge repository. \
         {origin}; the runner fetches every gated branch from the forge, {forge_shown} \
         (forge_url + forge_repository in {ESTATE_FILE}), so a branch resolved through this origin can launch \
         onto a runner whose fetch fails, and the run is recorded lost (backlog 0ddc437f).\n  \
         Gate from a clone of the forge, or point this one at it — `git remote set-url origin \
         {forge_shown}` (and `git remote set-url --push origin` if a \
         push url is set) — push the branch there, then gate again. Nothing was filed and no \
         bay was taken."
    ))
}

/// [`origin_refusal`] read where a launch reads it: `repo`'s own estate
/// file and its own `origin`, fetch and push url.
pub(crate) fn forge_origin_refusal_in(repo: &Path) -> Option<String> {
    let forge = forge_repository_in(repo).map_err(|e| format!("{e:#}"));
    let url = |push: bool| {
        let mut cmd = crate::git_auth::command();
        cmd.arg("-C").arg(repo).args(["remote", "get-url"]);
        if push {
            cmd.arg("--push");
        }
        cmd.arg("origin")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|u| !u.is_empty())
    };
    let (fetch, push) = (url(false), url(true));
    origin_refusal(
        fetch.as_deref(),
        push.as_deref(),
        forge.as_deref().map_err(String::as_str),
    )
}

/// The head a launch records, judged from one forge lookup — or the
/// refusal (backlog ec0ca63d).
///
/// THREE ANSWERS, NOT TWO. Until this, any lookup without a head fell
/// back to the symbolic `origin/<branch>` "rather than failing". That
/// fallback was written for a forge that could not be READ, and it also
/// swallowed a forge that was read and does not HAVE the branch: gate-run
/// 16a97558 (2026-10-11) launched on a branch that had never been pushed,
/// its runner's fetch printed "couldn't find remote ref", and it was
/// recorded `lost` — a submission error filed as an infrastructure death,
/// in the lost count the estate reads. So:
///
/// - a head → launch at it (`Ok`, no note);
/// - answered, no such head → REFUSED, naming the branch, the forge and
///   the push that is missing — nothing is filed, no bay is taken;
/// - no answer (forge unreachable, no `origin`) → the symbolic fallback is
///   kept, because "cannot read" is not "absent" and a forge blip must not
///   stop every launch — with a note saying which of the two happened and
///   git's own reason.
pub(crate) fn launch_head(
    branch: &str,
    forge: &str,
    lookup: &crate::receipt::BranchLookup,
) -> Result<(String, Option<String>), String> {
    if let Some(head) = lookup.head.as_deref().filter(|h| !h.is_empty()) {
        return Ok((head.to_string(), None));
    }
    if lookup.readable {
        return Err(format!(
            "boss gate: REFUSED — the forge has no branch {branch}. {forge} answered \
             `git ls-remote` successfully and carries no refs/heads/{branch}, so a runner \
             launched now could only fail its fetch and be recorded lost (backlog \
             ec0ca63d; only that exact ref counts — a glob or a tail match is not the \
             branch the runner fetches, 78d7a0c1).\n  The push is missing: `git push \
             origin HEAD:{branch}` from the worktree that holds the commit — origin there is the forge, held to forge_url in \
             {ESTATE_FILE} before this lookup (0ddc437f) — then gate again. Nothing was filed \
             and no bay was taken."
        ));
    }
    Ok((
        format!("origin/{branch}"),
        Some(format!(
            "boss gate: the forge could not be READ for {branch} (not an absence: {forge} \
             gave no answer — {}) — recording the symbolic ref origin/{branch}. The runner \
             resolves the branch itself; the receipt will not name a head.",
            lookup.said.as_deref().unwrap_or("no reason given")
        )),
    ))
}

fn expected_gate_base(
    repo: &Path,
    branch: &str,
    expected: &str,
    resolved: &str,
) -> Result<crate::freshness::BaseObservation> {
    use crate::freshness::{self, Base};

    if expected != resolved {
        bail!(
            "boss gate: REFUSED — expected {branch}@{expected}, but the forge carries {resolved}"
        );
    }
    let base = freshness::observe_with_head(repo, branch, Some(expected));
    match base.standing {
        Base::Current => Ok(base),
        Base::Behind => bail!(
            "boss gate: REFUSED — {branch}@{expected} is behind origin/main@{}; submit the new \
             expected head after updating the branch",
            base.main_head
        ),
        Base::Unanswered => bail!(
            "boss gate: REFUSED — could not confirm a current base for {branch}@{expected}: {}",
            base.unreadable.as_deref().unwrap_or("no reason recorded")
        ),
    }
}

/// `git ls-remote` the branch so a record carries a real head — for the
/// verbs that READ a car's head (`boss park`, `boss rerail --finish`),
/// which keep the symbolic `origin/<branch>` fallback for any lookup
/// without a head and say which kind it was. `boss gate`'s launch does
/// not come through here: it refuses an absent branch (`launch_head`).
pub(crate) fn resolve_sha(branch: &str) -> Result<String> {
    resolve_sha_in(Path::new("."), branch)
}

pub(crate) fn resolve_sha_in(here: &Path, branch: &str) -> Result<String> {
    if let Some(why) = forge_origin_refusal_in(here) {
        bail!("{why}");
    }
    let lookup = look_up_forge_branch_in(here, branch);
    if let Some(head) = lookup.head.clone().filter(|h| !h.is_empty()) {
        return Ok(head);
    }
    let forge = forge_named_in(here);
    let why = if lookup.readable {
        format!("{forge} answered and carries no refs/heads/{branch} — was it pushed?")
    } else {
        format!(
            "{forge} could not be read: {}",
            lookup.said.as_deref().unwrap_or("no reason given")
        )
    };
    eprintln!(
        "boss gate: could not resolve {branch} on the forge ({why}) — recording the \
         symbolic ref origin/{branch}. The receipt will not name a head."
    );
    Ok(format!("origin/{branch}"))
}

pub(crate) fn kubectl(namespace: &str) -> std::process::Command {
    let mut c = std::process::Command::new(crate::door_env::kubectl_program());
    c.args(["-n", namespace]);
    c
}

/// The gate Jobs matching a label selector, as a NAME/SUCCEEDED/FAILED
/// table — one kubectl shape shared by the per-packet attach check and
/// the concurrency count, so the two cannot drift in how they read a
/// Job's liveness.
///
/// FAILS CLOSED (bails on any kubectl failure), and the callers keep
/// it that way on purpose. The old pods-based count once degraded an
/// error to zero, and zero was exactly the value that satisfied the
/// guard it fed — an unreadable cluster read as "healthy and idle".
/// The stake today is smaller (over-admission wastes node-minutes, not
/// verdicts — workspaces are per-run) but kubectl is needed to CREATE
/// the Job anyway, so a cluster too sick to answer this was never
/// going to run the gate either.
fn gate_jobs_command(namespace: &str, selector: &str) -> std::process::Command {
    let mut command = kubectl(namespace);
    command.args([
        "get",
        "jobs",
        "-l",
        selector,
        "--no-headers",
        "-o",
        "custom-columns=NAME:.metadata.name,S:.status.succeeded,F:.status.failed",
    ]);
    command
}

fn gate_jobs_table(namespace: &str, selector: &str) -> Result<String> {
    let out = gate_jobs_command(namespace, selector)
        .output()
        .context("kubectl get jobs — is KUBECONFIG set and the cluster reachable?")?;
    if !out.status.success() {
        bail!(
            "kubectl get jobs -l {selector} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Every gate Job still live, by name. Jobs, not pods, deliberately:
/// a just-launched gate's pod sits Pending (scheduling, image pull,
/// volume attach) where a `status.phase=Running` field selector cannot
/// see it — two quick `boss gate` calls would each count zero and
/// together over-fill the node. A Job with neither `succeeded` nor
/// `failed` set is live from the moment `kubectl create` returns.
pub(crate) fn running_gates(namespace: &str) -> Result<Vec<String>> {
    Ok(live_gates(&gate_jobs_table(namespace, "app=gate-runner")?))
}

/// How many pods a gate Job has, by name. FAILS CLOSED: the act this
/// guards is deleting a Job and recording that its run never began, so
/// a pod list that cannot be read is never "no pods".
fn job_pod_count(namespace: &str, job: &str) -> Result<usize> {
    let selector = format!("job-name={}", job.trim_start_matches("job.batch/"));
    let out = kubectl(namespace)
        .args(["get", "pods", "-l", &selector, "-o", "name"])
        .output()
        .context("kubectl get pods — is KUBECONFIG set and the cluster reachable?")?;
    if !out.status.success() {
        bail!(
            "kubectl get pods -l {selector} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count())
}

/// `boss gate --withdraw <gate-run>` — close a gate-run whose purpose is
/// gone, before any runner pod exists, on the protocol's `withdrawn`
/// terminal (backlog 8d7d0a2b, with b1c82a82).
///
/// WHY A DOOR. Measured 2026-09-28 on gate-run 8c2f644a: queued for a
/// head an older gate had already taken green and parked as car
/// 59e1f436. `boss gate` had no cancel or withdraw flag, the protocol's
/// four terminals each needed a verdict that had not happened, and the
/// packet was closed `lost` by the orphan settle — a deliberate
/// stand-down on the record as a dead runner — while orient's printed
/// recovery was refused by the twin-car guard.
///
/// THE ORDER, each step checked rather than assumed: the packet is an
/// open gate-run with its verdict owed ([`withdraw_refusal`]); the
/// reason is given, or derived when a car already vouches for the head
/// ([`vouching_car`]) — never invented; the cluster is read and a pod
/// refuses ([`pods_refusal`]); a Job with no pod is deleted and the
/// cluster re-read until no Job carries the packet, because a delete's
/// exit status is a claim and the absence is the effect; only then is
/// the verdict written, through the same two writes every verdict takes
/// ([`write_verdict`]); and the packet is read back until it closes
/// ([`read_back_withdrawal`]) — a closure still pending, a read that
/// failed, and a packet with no `withdrawn` terminal each say which they
/// are ([`withdrawal_readback_refusal`], backlog 7905cb5d).
///
/// A WAITER STILL HOLDING THE PLACE is not stranded by this: its next
/// poll finds the packet gone from the line, re-reads it, and stops on
/// [`launch_target_refusal`]'s withdrawn line instead of retaking a
/// place nothing may launch.
pub async fn withdraw(
    packet_ref: &str,
    reason: Option<String>,
    namespace: &str,
    dry: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    let packet = crate::job::fetch_and_resolve(&http, packet_ref).await?;
    let short = &packet[..8.min(packet.len())];
    let job = api(
        &http,
        reqwest::Method::GET,
        &format!("/api/jobs/{packet}"),
        None,
    )
    .await?
    .ok_or_else(|| anyhow!("gate-run {packet} read returned no body"))?;
    if let Some(why) = withdraw_refusal(short, &job) {
        bail!("{why}");
    }
    let source = boss_jobs::gate_reservation::source_metadata(
        job.get("metadata")
            .context("withdraw target lacks metadata")?,
    )
    .map_err(anyhow::Error::msg)?;
    let md = |key: &str| {
        source
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (branch, sha) = (md("branch"), md("sha"));
    let cars = all_open_cars(&http).await?;
    let vouch = vouching_car(&branch, &sha, &cars);
    let because = match (reason, &vouch) {
        (Some(r), _) => r,
        (None, Some(v)) => vouched_reason(v),
        (None, None) => bail!(
            "boss gate --withdraw: say why — --reason '<why>' (single-quoted) or \
             --reason-file <path>. No car carries a current green for {branch}@{}, so \
             there is no reason this verb can derive, and a withdrawal without one is a \
             stand-down nobody can read back.",
            &sha[..12.min(sha.len())]
        ),
    };
    let jobs = gate_jobs_for_packet(namespace, &packet).with_context(|| {
        format!("cannot tell whether gate-run {short} has a runner — nothing was withdrawn")
    })?;
    let counted: Vec<(String, usize)> = jobs
        .iter()
        .map(|j| job_pod_count(namespace, j).map(|n| (j.clone(), n)))
        .collect::<Result<_>>()
        .with_context(|| {
            format!("cannot tell whether gate-run {short}'s Job has a pod — nothing was withdrawn")
        })?;
    if let Some(why) = pods_refusal(&counted) {
        bail!("{why}");
    }
    let receipt = withdrawal_receipt(&because, vouch.as_ref());
    if dry {
        println!(
            "boss gate --withdraw: DRY RUN — would delete {} pod-less Job(s) {:?} and close \
             gate-run {short} ({branch}) withdrawn with receipt {receipt}",
            jobs.len(),
            jobs
        );
        return Ok(());
    }
    reservation::guard_settlement(&http, &packet, namespace, &receipt, now)
        .await
        .context("claiming the exact negative decision before deletion or verdict")?;
    for j in &jobs {
        let out = kubectl(namespace)
            .args(["delete", "job", j, "--ignore-not-found", "--wait=true"])
            .output()
            .with_context(|| format!("kubectl delete job {j}"))?;
        if !out.status.success() {
            bail!(
                "kubectl delete job {j} failed: {} — gate-run {short} was NOT withdrawn",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    let left = gate_jobs_for_packet(namespace, &packet)?;
    if !left.is_empty() {
        bail!(
            "gate-run {short}: {left:?} still carry the packet after the delete — nothing was \
             written; the record says what the cluster says"
        );
    }
    // The refusal is the server's own words, kept whole under this line.
    // It advises no publish: the step's declared enum was read before any
    // write (`withdraw_refusal`), and a publish moves no in-flight packet
    // (backlog 7905cb5d).
    write_verdict(&http, &packet, &receipt)
        .await
        .with_context(|| {
            format!(
                "the verdict write was refused — gate-run {short} was not closed by this door; \
                 re-read it with `boss-api GET /api/jobs/{packet}` before acting"
            )
        })?;
    // READ UNTIL IT CLOSES, not once (backlog 7905cb5d): the `withdrawn`
    // outcome step completes a second or two AFTER the verdict step, so
    // a read straight after the write sees the packet open.
    let (last, reads) = read_back_withdrawal(
        &http,
        &jobs_base()?,
        &packet,
        WITHDRAW_READBACK_READS,
        WITHDRAW_READBACK_EVERY,
    )
    .await;
    if let Some(why) = withdrawal_readback_refusal(short, &packet, &last, reads) {
        bail!("{why}");
    }
    println!(
        "boss gate: WITHDRAWN  (packet {short}, {branch}) — status closed after {reads} \
         read(s); because {because}"
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run(
    branch: &str,
    mode: Option<String>,
    manifest: Option<PathBuf>,
    namespace: &str,
    wait: bool,
    submit: bool,
    dry: bool,
    mut park: ParkIntent,
    force_regate: Option<String>,
    stale_base_anyway: Option<String>,
    rebase: bool,
    hold: Option<String>,
    despite_hold: Option<String>,
    now: chrono::DateTime<chrono::Utc>,
    // One arm of the gate-width trial (`--trial` with `--arm`, backlog
    // 4d3550a8); `None` for every ordinary gate.
    trial: Option<trial_arm::TrialArm>,
    expected_head: Option<&str>,
    // Why this gate runs for its reading alone (`--measurement-only`,
    // backlog 68c9d3b7); `None` for every gate of a change.
    measurement_only: Option<&str>,
    // Ask the conductor to submit it, holding no cluster key (`--ask`,
    // backlog 7bfa8db1).
    ask: bool,
) -> Result<()> {
    // A full packet id is a read handle. Resolve it before looking at
    // the local branch/tree, runner manifest, process run marker or any
    // native door. A reader cannot renew, adopt, stamp or relaunch.
    if uuid::Uuid::parse_str(branch).is_ok() {
        if !wait
            || submit
            || ask
            || dry
            || mode.is_some()
            || manifest.is_some()
            || !park.is_empty()
            || force_regate.is_some()
            || stale_base_anyway.is_some()
            || rebase
            || hold.is_some()
            || despite_hold.is_some()
            || trial.is_some()
            || expected_head.is_some()
            || measurement_only.is_some()
        {
            bail!(
                "a gate packet handle accepts only --wait; submission modifiers cannot change the original request"
            );
        }
        let http = contact::client()?;
        return reservation::observe(&http, branch).await;
    }
    if let Some(expected) = expected_head {
        if !reservation::is_full_head(expected) {
            bail!("boss gate: REFUSED — --expected-head requires a full lowercase commit SHA");
        }
        if rebase {
            bail!("boss gate: REFUSED — --expected-head cannot be combined with --rebase");
        }
    }
    // Carries `now` forward to a stamp written later in this verb.
    let verb_started = std::time::Instant::now();
    let manifest_path =
        manifest.unwrap_or_else(|| PathBuf::from("infra/gate-runner/gate-runner.yaml"));
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading runner manifest {}", manifest_path.display()))?;

    // BEFORE the sha lookup, the packet, the manifest and kubectl —
    // a bad mode, a half-filled park intent, or a typo'd concurrency
    // bound should cost a line of output, not a gate slot.
    let mode_was_set = mode.is_some();
    let mode = normalize_mode(&mode.unwrap_or_default())?;
    let measured = measurement::declare(measurement_only, !park.is_empty(), hold.is_some())?;
    park.require_complete()?;
    // WHICH ITEM — refused here, with the receipt, because the edge is
    // the part of a car nothing downstream can recover: no gate-run of
    // the thirteen unlinked cars carried it either, so an omission at
    // this line is invisible until the item lingers (e1325456).
    park.require_item_answer()?;
    // The park expectation is the one the MACHINE will judge at
    // arrival, so it never passes through `boss prove`'s own
    // warning. Say it here instead, while the flag is still being
    // typed (421b3032).
    if let Some(w) = park.expect_warning() {
        eprintln!("{w}");
    }
    // And the SHAPE warnings on the probe itself, said here for the
    // same reason: this text is judged by a machine at arrival, hours
    // later, where no warning has a reader (4fccc595, 0df3af1c).
    for w in park.probe_warnings() {
        eprintln!("{w}");
    }
    let hold = hold_guard(hold.as_deref(), &park)?;
    let attachment_flags: Vec<_> = [
        ("--park-*", !park.is_empty()),
        ("--hold", hold.is_some()),
        ("--force-regate", force_regate.is_some()),
        ("--stale-base-anyway", stale_base_anyway.is_some()),
        ("--rebase", rebase),
        ("--measurement-only", measured.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, present)| present.then_some(flag))
    .collect();
    let attachment_mode = mode_was_set
        .then(|| reservation::execution_mode(&mode).map(|(mode, _)| mode))
        .transpose()?;
    // The run this gate belongs to, judged BEFORE any packet exists: a
    // malformed export is refused here rather than stamped and skipped
    // an hour later in a journal nobody reads.
    let agent_run = agent_run_patch(std::env::var(AGENT_RUN_ENV).ok())?;
    // With the worktree it is launched from, read once, here, before
    // anything moves (a3355e14).
    let toplevel = agent_run.is_some().then(launch_toplevel).flatten();
    // A RUN NEVER GATES FROM THE SHARED CHECKOUT (backlog 916fe290):
    // the harness drops a builder's leading `cd <worktree> &&`, so the
    // gate would read this tree's manifest and stamp it as the run's
    // worktree — the tree every door runs from. Refused before any
    // packet, read only when a run is named (a hand gate pays nothing).
    if agent_run.is_some() {
        let here = std::env::current_dir().ok();
        let checkout = here.as_deref().and_then(crate::shared_checkout::read);
        if let Some(why) = crate::shared_checkout::refusal(
            "boss gate",
            std::env::var(AGENT_RUN_ENV).ok().as_deref(),
            checkout.as_ref(),
        ) {
            bail!(why);
        }
    }
    let agent_run = measurement::run_for(with_worktree(agent_run, toplevel), measured.as_ref());
    if let Some(w) = no_run_warning(!park.is_empty(), agent_run.as_ref()) {
        eprintln!("{w}");
    }
    // A BRANCH THE FORGE DOES NOT HAVE IS NOT GATED (backlog ec0ca63d).
    // One `ls-remote`, read before the system of record is asked anything:
    // a branch never pushed is refused here, before a packet is filed or
    // reused and before a bay is taken, rather than launched onto a
    // runner whose fetch can only fail and is recorded `lost`. A forge
    // that cannot be READ keeps the symbolic fallback, said as such. The
    // base read below (`freshness::observe`) fetches the same branch, and
    // now only ever fetches one the forge just said it has.
    //
    // "The forge" is `origin` of this directory only once origin IS the
    // estate's forge (backlog 0ddc437f): a mirror, the conductor's clone
    // or a local path holding the branch would answer the lookup below
    // and launch a runner that fetches from the forge and fails. Judged
    // first, before the lookup, the packet and the bay.
    if let Some(why) = forge_origin_refusal_in(Path::new(".")) {
        bail!("{why}");
    }
    let mut sha = {
        let here = Path::new(".");
        let lookup = look_up_forge_branch_in(here, branch);
        if let Some(expected) = expected_head
            && !lookup.readable
        {
            bail!("boss gate: REFUSED — could not read the forge head for {branch}@{expected}");
        }
        let forge = if lookup.head.is_some() {
            String::new()
        } else {
            forge_named_in(here)
        };
        match launch_head(branch, &forge, &lookup) {
            Ok((sha, note)) => {
                if let Some(note) = note {
                    eprintln!("{note}");
                }
                sha
            }
            Err(why) => bail!("{why}"),
        }
    };
    // Check the fetched head and base before attaching to or updating a
    // packet. The durable submission keeps this exact head and the
    // resident supervisor checks it again before launch.
    let pinned_base = expected_head
        .map(|expected| expected_gate_base(Path::new("."), branch, expected, &sha))
        .transpose()?;
    let http = contact::client()?;
    // THE GATES HOLD (backlog 95401d82), read before anything is filed,
    // reused, replayed or pushed: a declared quiet window on the gate
    // volume refuses an operator's gate exactly as it defers the
    // automata's, unless `--despite-hold` says why this one cannot wait.
    // An unreadable hold is not a missing one: the verb stops and says so.
    let standing_hold = if dry {
        None
    } else {
        crate::gate_hold::standing(&crate::train::rows(
            api(&http, reqwest::Method::GET, &crate::gate_hold::path(), None)
                .await
                .context("reading the gates hold before launching (backlog 95401d82)")?,
        )?)
    };
    match crate::gate_hold::despite_guard(standing_hold.as_ref(), despite_hold.as_deref(), branch) {
        Ok(Some(note)) => eprintln!("{note}"),
        Ok(None) => {}
        Err(refused) => bail!("{refused}"),
    }
    let despite_stamp = standing_hold
        .as_ref()
        .zip(despite_hold.as_deref())
        .map(|(h, why)| crate::gate_hold::despite_patch(h, why));
    // EVERY GATE IS A DURABLE SUBMISSION (backlog 7d9fdff2). The policy
    // row is still read, whole and pinned, because the submission records
    // it; a row naming the retired legacy owner refuses before anything
    // is filed rather than being read as resident in silence.
    let ownership_policy = if dry {
        None
    } else {
        Some(resident_policy(
            reservation::ownership_policy(&http).await?,
        )?)
    };
    // The trust marks on the items the park intent names, once read
    // (never on a dry run, which reads no packet).
    let mut trust_marks: Option<Vec<(&'static str, String, crate::trust_boundary::Mark)>> = None;
    // EVERY PACKET THE PARK INTENT NAMES MUST EXIST, checked here at the
    // terminal. The auto-park handler writes these as job edges on
    // green, and the edge guard refuses an unresolvable id — an hour
    // from now, on a dispatcher run, as a dead letter the builder never
    // sees. An id typed rather than read is the whole failure mode
    // (2026-09-12, be793304's car launched with an invented suffix).
    if !dry {
        // What the SoR could find, by the id typed; `unresolvable` then
        // names the rest with their flags — the pure half the test
        // pins, the loop here only gathering the answers.
        let mut found: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut resolved: Vec<(&'static str, String, String)> = Vec::new();
        // Every item named here that is marked trust-boundary — read off
        // the same packets, so the refusal below costs no read of its
        // own (backlog 486dde37).
        let mut marks: Vec<(&'static str, String, crate::trust_boundary::Mark)> = Vec::new();
        // Every named packet's metadata, keyed by the id it carries, for
        // the bundle-closure refusal below (backlog 1674441a). Kept for
        // every flag, not picked by one: which items the car closes is
        // `ParkIntent::closing_items`'s to say (review 61b4080b).
        let mut read: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
        for (flag, id) in park.named_refs() {
            // `api` raises on every non-2xx; a 404 here is the answer,
            // not an error — the rest (unreachable, 5xx) still raise.
            match api(
                &http,
                reqwest::Method::GET,
                &format!("/api/jobs/{id}"),
                None,
            )
            .await
            {
                Ok(Some(packet)) => {
                    found.insert(id.to_string());
                    marks.extend(trust_mark(flag, &packet));
                    record_read(&mut read, id, &packet);
                    // STAMP WHAT WAS RESOLVED, not what was typed. The
                    // jobs API answers a unique prefix, so an 8-char id
                    // passes this check — and rode the gate-run as
                    // `park_backlog_item: "436a2e91"`, which the auto-park
                    // handler's routing refused ("not a full Job id") and
                    // left the item un-routed (2026-09-14). The car got
                    // its full link because the handler resolves the car
                    // side; the routing reads the stamp raw. Read the id
                    // off the packet the API returned.
                    if let Some(full) = packet
                        .get("data")
                        .unwrap_or(&packet)
                        .get("id")
                        .and_then(Value::as_str)
                        && full != id
                    {
                        resolved.push((flag, id.to_string(), full.to_string()));
                    }
                }
                Ok(None) => {}
                Err(e) if format!("{e:#}").contains("404") => {}
                Err(e) => {
                    return Err(e.context(format!(
                        "resolving {flag} {id} against the system of record"
                    )));
                }
            }
        }
        let missing = park.unresolvable(|id| found.contains(id));
        for (flag, typed, full) in &resolved {
            println!("boss gate: {flag} {typed} resolved to {full}");
            if *flag == "--park-also-answers" {
                park.set_also_answer(typed, full.clone());
            } else {
                park.set_named_ref(flag, full.clone());
            }
        }
        if !missing.is_empty() {
            let lines: Vec<String> = missing
                .iter()
                .map(|(f, id)| format!("  {f} {id} — no such packet"))
                .collect();
            bail!(
                "boss gate: REFUSED — the park intent names a packet the system of record \
                 does not have:\n{}\n  Read the id off the packet (boss-api GET /api/jobs?…) \
                 rather than typing it; an id is a sha.",
                lines.join("\n")
            );
        }
        // A DESIGN'S CAR RESOLVES TO ITS ITEM HERE — after the design is
        // known to exist, before anything is filed. The design is an
        // INPUT to the item question, not an answer of its own, so it
        // leaves as `backlog_item` and no rule, handler or gate-run key
        // learns a new word (de6f28d6).
        let resolved_design = park.design.clone();
        if let Some(design) = park.design.clone() {
            let packet = api(
                &http,
                reqwest::Method::GET,
                &format!("/api/jobs/{design}"),
                None,
            )
            .await
            .with_context(|| format!("reading design {design} for --park-design"))?
            .ok_or_else(|| anyhow::anyhow!("--park-design {design}: the SoR answered nothing"))?;
            let item = item_a_design_answers(&design, &packet)?;
            println!("boss gate: --park-design {design} answers item {item}");
            // The design's ITEM is where a triager marks the change, so
            // it is read for the mark too — the design's own read above
            // covers a mark placed on the design.
            let item_packet = api(
                &http,
                reqwest::Method::GET,
                &format!("/api/jobs/{item}"),
                None,
            )
            .await
            .with_context(|| format!("reading item {item}, which design {design} answers"))?;
            // An item that answered no body is left unread, and the
            // closure below refuses it rather than read it as no bundle
            // (review 61b4080b finding 6).
            if let Some(item_packet) = &item_packet {
                record_read(&mut read, &item, item_packet);
            }
            let item_packet = item_packet.unwrap_or(Value::Null);
            marks.extend(trust_mark("--park-design", &item_packet));
            park.design = None;
            park.backlog_item = Some(item);
        }
        // A CAR THAT CLOSES A BUNDLE'S PARENT NAMES EVERY MEMBER (backlog
        // 1674441a). Judged on every item the car closes once the design
        // has resolved to its item, before anything is filed. See
        // `bundle_closure_refusal`.
        if let Some(why) = bundle_closure_refusal(&park, resolved_design.as_deref(), &read) {
            bail!("{why}");
        }
        // A BUNDLE NEVER MIXES TRUST AREAS (backlog c6e4d75e). Judged on
        // every item the car names, the design's item included, and before
        // the hold: a bundle that mixes areas is not repaired by --hold.
        if let Some(why) = crate::trust_boundary::bundle_area_refusal(&park.item_members(), &marks)
        {
            bail!("{why}");
        }
        // A MARKED PIECE HOLDS THE CAR THAT NAMES ITS PARENT (backlog
        // 1f15b1c5): the marks of the open items that came from an
        // unmarked item count beside its own, for the refusal below.
        if let Some(item) = park.partial_item.as_deref()
            && !marks.iter().any(|(_, id, _)| id == item)
        {
            let children = marked_children::read(item, async |path: String| {
                api(&http, reqwest::Method::GET, &path, None).await
            })
            .await
            .with_context(|| format!("reading the marked items that came from {item}"))?;
            marks.extend(children);
        }
        // A TRUST-BOUNDARY ITEM'S CAR IS GATED HELD (backlog 486dde37).
        // Refused here, after every named item is read and before any
        // packet is filed: an unheld car boards on depth within minutes
        // of its green, before the adversarial review its item's mark
        // says it waits for.
        if let Some(why) = crate::trust_boundary::gate_refusal(hold.as_deref(), &marks) {
            bail!("{why}");
        }
        // Kept for the other half of option A, judged below once the
        // diff is read: a --hold that neither the mark nor the judge
        // requires (backlog bd331d38).
        trust_marks = Some(marks);
    }
    // The concurrency bound: the gates station's bays > compiled. Read
    // here, before the packet; the read never fails, it falls back.
    let max = max_concurrent(&http).await;
    // Read against the tip just resolved, which is the tree the car
    // carries; a sha this clone does not have reads as nothing, and the
    // warning is simply not said (8ac42ee5).
    for w in park.tree_warnings(&sha, crate::prove::git_show_reader(Path::new("."), &sha)) {
        eprintln!("{w}");
    }

    // A LANDED BRANCH IS NOT GATED. Before any packet is filed or
    // reused — a refusal here costs nothing to close. See `landed_guard`.
    let landed = observe_landing(&http, branch, &sha).await;
    match landed_guard(
        branch,
        &sha,
        landed.as_ref(),
        force_regate.as_deref(),
        &park,
        &mode,
    ) {
        LandedGuard::Proceed => {}
        LandedGuard::Forced(note) => println!("{note}"),
        LandedGuard::Refuse(why) => bail!("{why}"),
    }

    // NOR IS A HEAD THAT IS ALREADY GREEN AND ALREADY CARRIED. One step
    // earlier than the landed guard, and the same shape: read the SoR,
    // refuse before a packet or a gate slot is spent. This read also
    // confirms explicit early item answers: an unreadable list cannot
    // establish that no such declaration exists, so propagate its error.
    let open_cars = all_open_cars(&http).await?;
    park.require_build_answer(&open_cars, branch)?;
    match gated_car_guard(branch, &sha, &open_cars, force_regate.as_deref()) {
        GatedGuard::Proceed => {}
        GatedGuard::Forced(note) => println!("{note}"),
        GatedGuard::Wedged(note) => eprintln!("{note}"),
        GatedGuard::Refuse(why) => bail!("{why}"),
    }
    // A PARK THAT LEAVES ITS CAR UNPROVABLE IS REFUSED — judged on the
    // car it lands on, from the same read, before any packet is filed
    // (backlogs 031a3ca9, 92a51856).
    park.require_provable(&open_cars, branch)?;
    // A BARE RE-GATE LEAVES A PARKED CAR WHERE IT IS — said at launch,
    // from the same read, rather than left to a document (539cad85).
    if let Some(w) = unrefreshed_car_warning(branch, !park.is_empty(), &open_cars) {
        eprintln!("{w}");
    }

    // Reuse before filing. See `reusable_packet`.
    let open = rows(
        api(
            &http,
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&status=open&limit=100&full=true",
            None,
        )
        .await?,
    )?;
    // DECIDED ON THE HEAD AS FOUND, BEFORE `--rebase` MOVES IT. That
    // order is what `boss orient`'s recovery for an abandoned place
    // stands on: `boss gate <branch> --wait --rebase` matches the packet
    // at the head it queued at, then replays onto main, so the packet
    // and its `park_*` keys are the ones that run. A hand rebase first
    // matched nothing and filed a new packet with no intent (backlog
    // e9cdd83f, 2026-09-24: 91594262 and 03af83b4).
    let reuse = reusable_packet(&open, branch, &sha);
    // REUSE NEEDS THE SAME TRIAL IDENTITY (review d8454f22 finding 3):
    // branch@sha alone made an ordinary gate report an arm's packet as its
    // own, and an arm another arm's or an ordinary gate's.
    if let Some(id) = reuse.as_deref()
        && let Some(found) = open
            .iter()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(id))
        && let Some(why) = trial_arm::reuse_refusal(found, trial.as_ref())
            .or_else(|| measurement::reuse_refusal(found, measured.as_ref()))
    {
        bail!("{why}");
    }
    if let Some(id) = reuse.as_deref()
        && let Some(existing) = open
            .iter()
            .find(|row| row.get("id").and_then(Value::as_str) == Some(id))
        && (existing.pointer("/metadata/gate_submission").is_some()
            || existing["metadata"][gate_admission::FILING_PENDING].as_bool() == Some(true))
    {
        // The wait for an asked gate is taken up again before the filing
        // is judged: a request the conductor has yet to take is no dead one.
        if ask && reservation::was_asked(existing) {
            if !attachment_flags.is_empty() {
                bail!(
                    "gate-run {id} is already asked for; {} would be dropped. Go on waiting with \
                     boss gate {branch} --ask",
                    attachment_flags.join(", ")
                );
            }
            println!("boss gate: gate-run {id} is already asked for; waiting for its submission");
            let run = asked_by_this_run(existing, agent_run.as_ref());
            return finish_ask(&http, id, branch, &sha, &park, run, now, wait).await;
        }
        check_gate_attachment(
            &http,
            id,
            &attachment_flags,
            attachment_mode.as_deref(),
            existing,
        )
        .await?;
        println!(
            "boss gate: following existing packet {id}; no metadata or launch ownership changed"
        );
        return if wait {
            reservation::observe(&http, id).await
        } else {
            Ok(())
        };
    }

    // A REUSED PACKET MAY ALREADY BE GATING — and attaching to it is
    // neither a launch nor a refusal, so it is settled before admission.
    // This verb's own closing line used to send the operator straight
    // into the failure: run `boss gate <branch>`, then `boss gate
    // <branch> --wait` as instructed, and the second invocation reused
    // the open packet and created a SECOND Job against it. Both raced on
    // one gate-target, one died, and the survivor's green verdict was
    // recorded as `lost`. Attaching is what the advice always meant.
    if let Some(id) = reuse.as_deref()
        && !dry
        && !ask
        && let Some(name) = existing_gate_for_packet(namespace, id)?
    {
        let existing = open
            .iter()
            .find(|row| row["id"] == id)
            .context("reuse packet absent from its own read")?;
        check_gate_attachment(
            &http,
            id,
            &attachment_flags,
            attachment_mode.as_deref(),
            existing,
        )
        .await?;
        println!(
            "boss gate: packet {id} already has native Job {name} (including terminal evidence)"
        );
        if wait {
            println!("boss gate: attaching to it — a second Job would race it");
            return wait_for_verdict(&http, id, namespace, &name, now).await;
        }
        println!(
            "boss gate: not starting a second Job. Follow this one with \
             `boss gate {branch} --wait`, which attaches."
        );
        return Ok(());
    }

    // NOR IS A CHANGE WHOSE TESTING INTAKE IS UNFINISHED (79a93644), judged
    // on the cars read above, whose failed read already refused. After the
    // attach returns: it is about launching a gate, not following one.
    if let Some(why) = crate::car::intake_refusal(&open_cars, branch) {
        bail!("{why}");
    }
    // NOR IS A CAR AT THE TESTING STATION WITH NOTHING STATED FOR ITS GREEN
    // TO BRING (review cacf4b3c F1). A trial arm or a measurement moves no
    // car.
    if trial.is_none()
        && measured.is_none()
        && let Some(why) = unstated_test_refusal(&park, &open_cars, branch)
    {
        bail!("{why}");
    }

    // A filing owns this head while it awaits submission. Verify the
    // protocol can receive that submission before reserving a packet.
    if !dry {
        reservation::capability(&http).await?;
    }

    // A REUSED PACKET IS STAMPED ALIVE BEFORE ITS LAUNCH (review of car
    // 2ca8c7e9, backlog 137c176d). Its own stamps belong to the run that
    // filed it — an hour old, if that run's waiter died — and what follows
    // (the rebase, the bundle and prior reads, admission) can take minutes
    // before `kubectl create`. The conductor settles a gate-run `lost`
    // when no Job carries it and nothing has held it for
    // `train::ORPHAN_GATE_RUN_MINUTES`, so without this stamp a reconcile
    // in that gap closes the packet under a launch a second from its Job.
    // The stamp narrows that race and does not close it — a settle that
    // judged the packet before the stamp landed still writes — so the
    // packet is re-read just before `kubectl create` and a closed one is
    // refused there (`launch_target_refusal`, b24e29cb). Dated now, not at this verb's start: `now` advanced by the monotonic
    // time since (the no-wallclock rule). A refusal here files nothing —
    // the packet already exists and stays reusable — so it is a plain `?`.
    if let Some(id) = reuse.as_deref().filter(|_| !dry) {
        let at = now
            + chrono::Duration::from_std(verb_started.elapsed())
                .unwrap_or_else(|_| chrono::Duration::zero());
        api(
            &http,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{id}/metadata"),
            Some(launching_patch(at)),
        )
        .await
        .context("stamping the reused gate-run alive before launching it")?;
    }

    // NOR IS A BASE THAT IS NOT CURRENT. Same admission law as the two
    // guards above — decided before a packet is filed or a slot is taken —
    // but placed AFTER the attach return, because it is about LAUNCHING a
    // gate and not about following one: an operator running `boss gate
    // <branch> --wait` to watch a run that is already going should not be
    // refused for the base that run already has.
    //
    // A gate judges this branch's tree ALONE, so a green taken on a base
    // main has moved past vouches for a tree that will never exist. That
    // is how train #244 went red with two innocent cars aboard
    // (2026-09-07), and what nearly landed again on 2026-09-11 (31a28f49)
    // in the one window nothing covered: `boss orient`'s FRESHNESS reads
    // PARKED and stranded branches, and a car that is gating and
    // re-gating is neither.
    //
    // An unreadable base PROCEEDS with a note — "cannot answer" is not
    // "stale", and this is the single door every car passes through, so a
    // guard that failed closed on a forge blip would stop all delivery,
    // which is worse than the defect it guards.
    let mut base_obs =
        pinned_base.unwrap_or_else(|| crate::freshness::observe(Path::new("."), branch));
    // `--rebase`: the refusal below was always followed by the same three
    // hand steps (worktree, cherry-pick, force-with-lease — seven times on
    // 2026-09-12), so the verb does them, in a temporary worktree, and
    // gates the replayed head. A conflict refuses with the files named
    // and pushes nothing. The sha recorded on the gate-run is the NEW
    // head: it is resolved below, after this.
    if rebase && dry && base_obs.standing == crate::freshness::Base::Behind {
        println!(
            "boss gate: DRY RUN — --rebase would replay {branch} onto origin/main@{} (base {} is \
             {} commit(s) behind) and push with a lease; nothing is pushed in a dry run",
            &base_obs.main_head[..7.min(base_obs.main_head.len())],
            &base_obs.base[..7.min(base_obs.base.len())],
            base_obs.behind_by
        );
    } else if rebase && base_obs.standing == crate::freshness::Base::Behind {
        let done = crate::freshness::rebase_onto_main(std::path::Path::new("."), branch)?;
        // A commit main already holds (the predecessor car landed by
        // squash) replayed empty and was dropped: say which, and why,
        // one line each — the operator reads the count below against
        // the commits they know the branch carries (1cfab20e).
        for d in &done.dropped {
            println!("boss gate: {}", d.line());
        }
        println!("{}", done.line(branch));
        base_obs = crate::freshness::observe(std::path::Path::new("."), branch);
        // The packet records the head that is GATED — the replayed one.
        // First live use (2026-09-12, dfc747c5) recorded the pre-rebase
        // sha, because it was resolved before the guard ran.
        sha = done.new_head.clone();
        // A replay keeps a review only when it is recorded (backlog
        // aedf1a8d): a merge-forward is no replay, and records nothing.
        if !done.merged && done.new_head != done.old_head {
            // Dated as the launch stamp is: the clock-routed `now`
            // advanced by the monotonic time since (no-wallclock).
            let at = now
                + chrono::Duration::from_std(verb_started.elapsed())
                    .unwrap_or_else(|_| chrono::Duration::zero());
            println!(
                "{}",
                record_replay(&http, &open_cars, branch, &done, at).await
            );
        }
    }
    match crate::freshness::stale_base_guard(branch, &base_obs, stale_base_anyway.as_deref()) {
        crate::freshness::BaseGuard::Note(note) => println!("{note}"),
        crate::freshness::BaseGuard::Refuse(why) => bail!("{why}"),
    }

    // Preserve the exact source observation alongside the gate submission.
    // It establishes no published protocol attribution (design 52b65a31).
    let authored_scope = (!park.is_empty()).then(|| {
        let result = workflow_scope::read(Path::new("."), &base_obs.base, &sha);
        match &result {
            Ok(changes) if !changes.is_empty() => {
                eprintln!(
                    "boss gate: {} authored platform workflow declaration changes ({} → {})",
                    changes.len(),
                    base_obs.base,
                    sha
                );
                for change in changes {
                    for (side, declaration) in [
                        ("base", change.before.as_ref()),
                        ("head", change.after.as_ref()),
                    ] {
                        if let Some(declaration) = declaration {
                            let owner: String = declaration.owner.chars().take(128).collect();
                            let clipped = if owner.len() < declaration.owner.len() {
                                "…"
                            } else {
                                ""
                            };
                            eprintln!(
                                "  {side} {:?} owner {owner:?}{clipped} sha256 {}",
                                declaration.path, declaration.content_sha256
                            );
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(err) => eprintln!("boss gate: authored platform workflow scope unknown — {err:#}"),
        }
        workflow_scope::record_observation(&base_obs.base, &sha, result)
    });

    // NOR IS A BUNDLE ROW THE LIVE LINEAGE WILL NOT TAKE (5449111c).
    // The gate reads only files, so a version bumped from a file that
    // sits behind live gates green and lands with no effect — the
    // boarding cooldown, 3ec04168. Read here, after the sha and its base
    // are final, and only for rows the car changes; an unread lineage
    // proceeds, said. See `bundle_lineage::judge_car`.
    let bundles =
        crate::bundle_lineage::judge_car(&http, Path::new("."), &base_obs.base, &sha).await;
    for u in &bundles.unread {
        eprintln!("boss gate: bundle row not judged against its live lineage — {u}");
    }
    if !bundles.refused.is_empty() {
        bail!(
            "{}",
            crate::bundle_lineage::car_refusal(&sha, &bundles.refused)
        );
    }

    // A CAR THAT TOUCHES AN OPS VERB, WHAT A VERB RUNS, OR THE RUNNER
    // IS FILED HELD (backlog fdbb447e part 3). Read here, after the sha
    // and its base are final, off the car's own diff — not off the
    // item's trust-boundary mark, which an item nobody marked does not
    // carry, so its car parked unheld and boarded on depth before any
    // review. One predicate, the one `boss rerail --finish` and `boss
    // park` read too (`mutating_verb`). A given --hold keeps its words
    // and carries this reason after them.
    let (hold, hold_bound) = {
        let judged = crate::mutating_verb::judge(Path::new("."), &base_obs.base, &sha);
        // ONLY THE TWO RULES HOLD A CAR (backlog bd331d38, option A): a
        // --hold on a park whose item carries no mark and whose diff is
        // no finding is refused here, before any packet is filed. A dry
        // run read no item, so it has no marks to judge against.
        if let Some(why) = trust_marks.as_deref().and_then(|marks| {
            crate::trust_boundary::unrequired_hold_refusal(
                hold.as_deref(),
                !park.is_empty(),
                marks,
                &judged,
            )
        }) {
            bail!("{why}");
        }
        // A review hold — a --hold given, or a diff read and found — binds
        // to the head it judged; a hold that is only an unread diff does
        // not (backlog b7b02024, review F1).
        let bound = hold.is_some() || judged.is_finding();
        if let Some(reason) = judged.hold_reason() {
            match (&hold, park.is_empty()) {
                (Some(given), false) => println!(
                    "boss gate: this car {reason} — held by --hold ({given}), and this reason \
                     is appended to it"
                ),
                (None, false) => println!(
                    "boss gate: HELD — this car {reason}. On green it is filed at the dock \
                     held, and boards only after `boss release`"
                ),
                (_, true) => println!(
                    "boss gate: note — this branch {reason}. A car parked from this green is \
                     held for that review by `boss rerail --finish`; `boss park` refuses it"
                ),
            }
        }
        (
            crate::mutating_verb::gate_hold(hold, !park.is_empty(), &judged),
            bound,
        )
    };

    // A RE-GATE AT AN UNCHANGED HEAD RECORDS WHAT IT RE-GATES. Read
    // here, AFTER the sha is final (a `--rebase` moves it, and a moved
    // head is the author's fix, not a re-gate), and before the packet,
    // so the operator reads the line beside the launch. See
    // `observe_prior`.
    let prior = if dry {
        None
    } else {
        observe_prior(&http, &jobs_base()?, branch, &sha).await
    };
    // A REFUSAL SAYS SO AND STAMPS NOTHING; only a red carries forward.
    let prior_red = match &prior {
        Some(boss_jobs::flake::Prior::Red(p)) => {
            println!("{}", boss_jobs::flake::launch_line(&sha, p));
            Some(p)
        }
        Some(boss_jobs::flake::Prior::Refused { id, why }) => {
            println!("{}", boss_jobs::flake::refusal_line(&sha, id, why));
            None
        }
        None => None,
    };

    // EVERY REFUSAL IS DECIDED HERE, BEFORE A PACKET EXISTS (fd217c65).
    // The legacy-workspace law and an unfillable manifest (and, until
    // 7d9fdff2 retired the waiter, the bound and the queue cap of the
    // process-held line) all used to fire AFTER the packet was filed
    // and had to close what they had just opened — as `lost`, the only
    // terminal the gate-run protocol offers a run with no verdict, whose
    // label is "environment died". On 2026-09-08 that recorded 21
    // bounded refusals as catastrophes. `admission` answers from
    // observations alone; a Refuse from here files nothing at all.
    //
    // The count FAILS CLOSED (`running_gates` bails on an unreadable
    // cluster) and that is a plain `?` now: there is no packet to
    // orphan, and a cluster too sick to answer was never going to run
    // the gate either.
    check_placeholders(&manifest_text)?;
    //
    // `--ask` holds no cluster key: the conductor counts the gates, and
    // refuses a manifest it cannot run beside them, when it submits.
    let live = if ask {
        Vec::new()
    } else {
        running_gates(namespace)?
    };
    let queued = match admission(
        &live,
        max,
        pvc_backed_workspace(&job_document(&manifest_text)?),
        &manifest_path.display().to_string(),
        dock_count_or_say(dock_waiting_now(&http, &live, now).await),
        &trains_or_say(trains_waiting_now(&http, now).await),
    ) {
        Admission::Refuse(why) => bail!("{why}"),
        Admission::Queue(why) => Some(why),
        Admission::Launch => None,
    };
    // ONE ARM OF THE WIDTH TRIAL is judged here with every other refusal,
    // before a packet exists (backlog 4d3550a8; D5 as amended 2026-11-27):
    // a full gate, admitted while capacity is free, inside 06:00-14:00Z, of an open
    // protocol-experiment, while no other arm's gate-run is open. The Job
    // is handed its widths once here too, so a manifest it cannot hand
    // refuses now rather than after the packet is filed.
    if let Some(arm) = &trial {
        let trial_row = api(
            &http,
            reqwest::Method::GET,
            &format!("/api/jobs/{}", arm.trial),
            None,
        )
        .await?
        .map(|row| match row {
            Value::Object(mut o) if o.contains_key("data") => {
                o.remove("data").unwrap_or(Value::Null)
            }
            other => other,
        });
        let open = api(
            &http,
            reqwest::Method::GET,
            "/api/jobs?kind=gate-run&status=open&limit=200&full=true",
            None,
        )
        .await?;
        let total = open
            .as_ref()
            .and_then(|page| page.get("total"))
            .and_then(Value::as_u64);
        let open = rows(open)?;
        if let Some(why) = trial_arm::refusal(
            arm,
            now,
            &mode,
            queued.is_some(),
            !park.is_empty(),
            trial_row.as_ref(),
            &open,
            total,
        ) {
            bail!("{why}");
        }
        trial_arm::hand(
            &render_job(&manifest_text, branch, "trial-arm-check", &mode)?,
            arm,
        )?;
    }
    if queued.is_none() && !live.is_empty() {
        println!(
            "boss gate: {} gate(s) already running ({}) — workspaces are per-run, \
             verdicts stay independent; launching alongside",
            live.len(),
            live.join(", ")
        );
    }

    let park_patch = park.metadata_patch()?;
    let packet = match reuse {
        Some(id) => {
            println!(
                "boss gate: reusing open gate-run packet {}",
                &id[..8.min(id.len())]
            );
            id
        }
        None => {
            if dry {
                println!("boss gate: DRY would file a gate-run packet for {branch}@{sha}");
                "dry-run-packet".to_string()
            } else {
                // A SECOND LAUNCH FOR THIS HEAD ATTACHES (backlog 39fd6363).
                // `reuse` was decided off a read taken before the rebase,
                // the guards and admission — several round trips ago — so
                // a launch of the same branch@sha started in that window
                // read the same empty answer, and both filed: 6f84f4f2
                // and 2c0cc70a, 0.93 s apart. Re-read before filing to
                // follow work already visible. The API fences admission
                // for contenders that reach it before either is visible.
                let filed_meanwhile = rows(
                    api(
                        &http,
                        reqwest::Method::GET,
                        "/api/jobs?kind=gate-run&status=open&limit=100&full=true",
                        None,
                    )
                    .await?,
                )?;
                if let Some(id) = reusable_packet(&filed_meanwhile, branch, &sha) {
                    let found = filed_meanwhile
                        .iter()
                        .find(|row| row.get("id").and_then(Value::as_str) == Some(id.as_str()))
                        .context("reuse packet absent from its own read")?;
                    if let Some(why) = trial_arm::reuse_refusal(found, trial.as_ref())
                        .or_else(|| measurement::reuse_refusal(found, measured.as_ref()))
                    {
                        bail!("{why}");
                    }
                    check_gate_attachment(
                        &http,
                        &id,
                        &attachment_flags,
                        attachment_mode.as_deref(),
                        found,
                    )
                    .await?;
                    println!("{}", second_launch_line(&id, branch, &sha));
                    return if wait {
                        reservation::observe(&http, &id).await
                    } else {
                        Ok(())
                    };
                }
                let owner = crate::owner::for_filing_at(&jobs_base()?).await;
                let mut body = gate_run_body(
                    branch,
                    &sha,
                    &manifest_path.display().to_string(),
                    crate::channels::delivery_channel_for(branch).as_deref(),
                    &owner,
                );
                // The tiers the same diff touched (ba429e7f), beside the
                // channel: `software_tiers` + `software_tier`, which the
                // auto-park handler copies onto the car verbatim. Empty
                // when the diff would not resolve — nothing stamped.
                if let Some(md) = body.get_mut("metadata").and_then(Value::as_object_mut) {
                    md.extend(crate::channels::tier_stamps_for(branch));
                    md.insert(gate_admission::FILING_PENDING.into(), json!(true));
                    if let Some(arm) = &trial {
                        md.insert(trial_arm::KEY.into(), arm.record());
                    }
                    if let Some(declared) = &measured {
                        md.insert(
                            boss_jobs::stranded::MEASUREMENT_ONLY.into(),
                            declared.clone(),
                        );
                    }
                }
                let body = born_with_run(body, agent_run.as_ref());
                match file_gate_packet(&http, body).await? {
                    GateFiling::Admitted(packet) => packet,
                    GateFiling::Occupied(id) => {
                        let found = api(
                            &http,
                            reqwest::Method::GET,
                            &format!("/api/jobs/{id}"),
                            None,
                        )
                        .await?
                        .context("gate admission named a packet without a readable record")?;
                        if found["id"].as_str() != Some(id.as_str())
                            || found["kind"].as_str() != Some(gate_admission::KIND)
                            || found["status"].as_str() != Some("open")
                            || reusable_packet(std::slice::from_ref(&found), branch, &sha).is_none()
                        {
                            bail!("gate admission named {id}, which no longer owns {branch}@{sha}");
                        }
                        if let Some(why) = trial_arm::reuse_refusal(&found, trial.as_ref())
                            .or_else(|| measurement::reuse_refusal(&found, measured.as_ref()))
                        {
                            bail!("{why}");
                        }
                        check_gate_attachment(
                            &http,
                            &id,
                            &attachment_flags,
                            attachment_mode.as_deref(),
                            &found,
                        )
                        .await?;
                        println!("{}", second_launch_line(&id, branch, &sha));
                        return if wait {
                            reservation::observe(&http, &id).await
                        } else {
                            Ok(())
                        };
                    }
                }
            }
        }
    };

    // A DRY RUN STOPS AT THE SUBMISSION: it renders the Job, so an
    // unfillable manifest still refuses, and files nothing. Until the
    // waiter was retired (7d9fdff2) it said it would create a Job
    // itself; the resident supervisor is what launches one.
    if dry {
        render_job(&manifest_text, branch, &packet, &mode)?;
        if let Some(why) = &queued {
            println!("boss gate: DRY would be QUEUED — {why}");
        }
        println!("boss gate: DRY would submit a durable request for {branch} (packet {packet})");
        return Ok(());
    }
    let probe_key_sample = park_probe_key_sample(&http, &park).await;
    reservation::renew(&http, &packet, now)
        .await
        .with_context(|| format!("gate-run {packet} exists; its reservation was not confirmed"))?;
    let mut patch = submitted_park(&park_patch);
    if let Some(sample) = probe_key_sample {
        patch.insert(PARK_PROBE_UNPRODUCED.to_string(), sample);
    }
    patch.extend(
        crate::freshness::base_metadata(&base_obs, stale_base_anyway.as_deref())
            .as_object()
            .cloned()
            .unwrap_or_default(),
    );
    if let Some(fields) = agent_run.as_ref().and_then(Value::as_object) {
        patch.extend(fields.clone());
    }
    if let Some(observation) = authored_scope {
        patch.insert(workflow_scope::OBSERVATION_KEY.into(), observation);
    }
    if let Some((_, stamp)) = crate::mutating_verb::hold_stamp(hold.as_deref(), hold_bound, false) {
        patch.extend(stamp.as_object().cloned().unwrap_or_default());
    } else {
        patch.insert("hold".into(), Value::Null);
        patch.insert(boss_jobs::car::HOLD_UNBOUND.into(), Value::Null);
    }
    patch.insert("mode".into(), json!(reservation::execution_mode(&mode)?.0));
    // The arm and the widths it was handed, on the gate-run: what the
    // one-arm-at-a-time read above and the trial's receipts read.
    if let Some(arm) = &trial {
        patch.insert(trial_arm::KEY.into(), arm.record());
    }
    // This request's own word, or none: a marker someone merged onto the
    // packet before its submission is not the launcher's.
    patch.insert(
        boss_jobs::stranded::MEASUREMENT_ONLY.into(),
        measured.clone().unwrap_or_default(),
    );
    patch.insert(
        "gate_queue_policy".into(),
        ownership_policy
            .clone()
            .context("durable request lacks resolved ownership policy")?,
    );
    patch.insert(
        "gate_queue_selection".into(),
        json!(if submit {
            "explicit-submit"
        } else {
            "resident-default"
        }),
    );
    if let Some(reason) = &force_regate {
        patch.insert("force_regate_reason".into(), json!(reason));
    }
    // A request gated through the hold says so on the packet the
    // resident line reads: it is the one request that line launches
    // while the gates are held.
    if let Some(stamp) = despite_stamp.as_ref().and_then(Value::as_object) {
        patch.extend(stamp.clone());
    }
    if let Some(prior) = prior_red {
        patch.extend(
            boss_jobs::flake::regate_patch(prior, &sha)
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    if ask {
        reservation::ask(&http, &packet, &sha, &mode, &Value::Object(patch))
            .await
            .with_context(|| format!("asking for the existing gate-run {packet}"))?;
        println!(
            "boss gate: asked for gate-run {packet} ({branch}@{sha}); the conductor renders it \
             from its own runner manifest and submits it"
        );
        let run = agent_run.as_ref();
        return finish_ask(&http, &packet, branch, &sha, &park, run, now, wait).await;
    }
    let job = render_job(&manifest_text, branch, &packet, &mode)?;
    let job = hand_edit_level(&job, edit_level_answer(&http).await.as_ref());
    let job = match &trial {
        Some(arm) => trial_arm::hand(&job, arm)?,
        None => job,
    };
    let at = now
        + chrono::Duration::from_std(verb_started.elapsed())
            .unwrap_or_else(|_| chrono::Duration::zero());
    let (intent, _bytes) = reservation::prepare(&http, &packet, namespace, &sha, &mode, &job, at)
        .await
        .with_context(|| format!("preparing submission for the existing gate-run {packet}"))?;
    let receipt = reservation::submit(&http, &intent, &Value::Object(patch))
        .await
        .with_context(|| {
            format!("submission for gate-run {packet} was not confirmed; follow it with boss gate {packet} --wait")
        })?;
    // THE HAND-OFF (backlogs a99dd722 and 0c55e31d): the run's slot
    // and its worker are given up here, at the accepted submission,
    // in one call.
    hand_to_gate(
        &crate::dispatch_worker::Published,
        &http,
        &jobs_base()?,
        agent_run.as_ref(),
        &receipt,
        identity::sign(&reqwest::Method::PATCH, "/api/jobs"),
    )
    .await;
    car_into_gate(branch, &packet, &sha, &park, agent_run.as_ref(), now).await;
    println!(
        "{}",
        accepted_line(
            &packet,
            &receipt.applied_at.to_string(),
            &receipt.actor,
            queued.as_deref(),
        )
    );
    if wait {
        reservation::observe(&http, &packet).await
    } else {
        Ok(())
    }
}

/// PURE: the run this process gates for, when the request on `row` was made
/// for that same run. Another run's request is never handed over here.
fn asked_by_this_run<'a>(row: &Value, run: Option<&'a Value>) -> Option<&'a Value> {
    run.filter(|run| run.get(AGENT_RUN_KEY) == row.pointer("/metadata/agent_run"))
}

/// The second half of `--ask`: wait for the conductor's submission, then
/// give the run's slot and worker up at it, as an ordinary gate does.
#[allow(clippy::too_many_arguments)]
async fn finish_ask(
    http: &crate::machine_http::MachineClient,
    packet: &str,
    branch: &str,
    sha: &str,
    park: &ParkIntent,
    agent_run: Option<&Value>,
    now: chrono::DateTime<chrono::Utc>,
    wait: bool,
) -> Result<()> {
    let Some(receipt) = reservation::answered(http, packet).await? else {
        eprintln!(
            "boss gate: the conductor has not taken gate-run {packet} yet. The request stands; go \
             on waiting with boss gate {branch} --ask"
        );
        std::process::exit(reservation::NOT_TAKEN_EXIT);
    };
    hand_to_gate(
        &crate::dispatch_worker::Published,
        http,
        &jobs_base()?,
        agent_run,
        &receipt,
        identity::sign(&reqwest::Method::PATCH, "/api/jobs"),
    )
    .await;
    car_into_gate(branch, packet, sha, park, agent_run, now).await;
    let accepted = receipt.applied_at.to_string();
    println!("{}", accepted_line(packet, &accepted, &receipt.actor, None));
    if wait {
        reservation::observe(http, packet).await
    } else {
        Ok(())
    }
}

/// What a silent packet means, given what the Job is doing.
///
/// `None` = keep waiting. `Some(msg)` = stop, and here is why.
///
/// USER FEEDBACK cf0021ae: "A green gate reports Failed when the pod dies
/// after the receipt is written." A gate ran 30/30 checks green on w-1,
/// wrote its receipt, and then the node rebooted; `backoffLimit: 0` failed
/// the Job instantly and `kubectl get job` showed failed=1 for a GREEN
/// gate. The verdict was on the PVC the whole time and had to be recovered
/// by mounting the disk in a throwaway pod.
///
/// This is that defect seen from the waiter's side, and it was worse:
/// `--wait` polled the packet in an unbounded loop with no idea the Job
/// had died, so it waited forever, silently, for a verdict that was never
/// coming. Forty minutes of gate followed by an indefinite hang.
///
/// The Job status is a signal about the RUN and never about the CODE, so
/// it is not treated as a verdict here — it is only used to decide that
/// no verdict is coming, and to say where the answer actually lives.
/// How long a scheduled gate pod may sit without its containers
/// starting before the wait calls it an infrastructure refusal. A
/// warm image pull and a volume mount are seconds; a local PV whose
/// path the kubelet cannot see retries every two minutes forever.
pub(crate) const START_TOLERANCE: std::time::Duration = std::time::Duration::from_secs(300);

/// How far apart two unstarted reads of the SAME pod must be before the
/// wait refuses. One read is one answer from the API server, and on
/// 2026-10-09 one answer refused a gate whose containers had been
/// running for fourteen minutes (gate-run 124ee920, backlog 986843d1).
/// The poll is 30 s, so a refusal now costs two or three reads.
pub(crate) const START_CONFIRM: std::time::Duration = std::time::Duration::from_secs(60);

/// What the kubelet has to say about a gate pod that has a node but no
/// running containers — read off the pod, not the events (the session
/// could not read events until 27eacc14; conditions it always could).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PodStart {
    /// The pod this was read off (`metadata.name`), so a refusal names
    /// it — a Job can list more than one.
    pub pod: Option<String>,
    /// `PodScheduled=True` since this instant (RFC 3339), if at all.
    pub scheduled_at: Option<String>,
    /// The pod has started: any container (the postgres sidecar is an
    /// init container) is running, has terminated, or says
    /// `started: true`; or the phase is past Pending; or
    /// `PodReadyToStartContainers=True`. ANY ONE is enough. Until
    /// 986843d1 only the condition counted, so a read carrying running
    /// containers and no such condition read as never started.
    pub started: bool,
    /// The `PodReadyToStartContainers` status as read, or `absent` —
    /// the refusal says which, rather than asserting `False`.
    pub ready_condition: String,
    /// Each container's `state.waiting.reason` (ContainerCreating,
    /// ErrImagePull, …) and message, for the record.
    pub waiting: Vec<String>,
    /// What was judged, verbatim off the read: the pod's name, phase,
    /// conditions and both container-status lists. A refusal stores it,
    /// because the pod is deleted with the Job and 124ee920's refusal
    /// kept only its prose.
    pub judged: Value,
}

/// Has this pod been scheduled for longer than the tolerance without
/// getting to start? Pure: the caller supplies "now".
pub(crate) fn unstarted_too_long(
    start: &PodStart,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<i64> {
    if start.started {
        return None;
    }
    let since = start
        .scheduled_at
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())?;
    let waited = now.signed_duration_since(since.with_timezone(&chrono::Utc));
    (waited.num_seconds() >= START_TOLERANCE.as_secs() as i64).then(|| waited.num_minutes())
}

/// One unstarted read past the tolerance, held until a second confirms it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnstartedRead {
    pub at: chrono::DateTime<chrono::Utc>,
    pub start: PodStart,
}

/// What the wait does with this read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartJudgement {
    /// Started, not yet scheduled, or within the tolerance: nothing held.
    Clear,
    /// Unstarted past the tolerance, not yet confirmed: hold this read.
    Held(UnstartedRead),
    /// Two reads of the same pod, `START_CONFIRM` apart, both unstarted
    /// past the tolerance: refuse, carrying both.
    Refuse {
        minutes: i64,
        first: UnstartedRead,
        last: UnstartedRead,
    },
}

/// Judge one read against the one held from before. Pure: the caller
/// supplies "now". A started read clears what was held; a read of a
/// DIFFERENT pod starts the count again, because the two reads did not
/// look at the same thing.
pub(crate) fn judge_start(
    held: Option<UnstartedRead>,
    start: &PodStart,
    now: chrono::DateTime<chrono::Utc>,
) -> StartJudgement {
    let Some(minutes) = unstarted_too_long(start, now) else {
        return StartJudgement::Clear;
    };
    let this = UnstartedRead {
        at: now,
        start: start.clone(),
    };
    match held {
        Some(first) if first.start.pod == start.pod => {
            if now.signed_duration_since(first.at).num_seconds() >= START_CONFIRM.as_secs() as i64 {
                StartJudgement::Refuse {
                    minutes,
                    first,
                    last: this,
                }
            } else {
                StartJudgement::Held(first)
            }
        }
        _ => StartJudgement::Held(this),
    }
}

/// The receipt an unstarted gate records: a REFUSAL, the runner's own
/// shape for "declined before any check ran" (`verdict: refused`,
/// `refused_because`), so every reader that already spares the cars on a
/// refusal — train.rs `verdict_strikes_cars`, `red_verdict_detail` —
/// reads this one the same way. Before this, a pod that never started
/// sat silent until `activeDeadlineSeconds` (three hours) failed the
/// Job, and the wait then read that as a red (1661dd1e: the 9-hour
/// gate-seed mount, d42d4967, was found by a human looking at a pod).
pub(crate) fn unstarted_receipt(
    minutes: i64,
    first: &UnstartedRead,
    last: &UnstartedRead,
) -> Value {
    let start = &last.start;
    // NO STATE IS NOT A STATE. "no container state reported" read as
    // the kubelet's account when it was only what one read carried
    // (124ee920): say which it was.
    let waiting = if !start.waiting.is_empty() {
        start.waiting.join("; ")
    } else if start
        .judged
        .get("containerStatuses")
        .is_some_and(|v| !v.is_null())
    {
        "container statuses were read, none of them waiting, running or terminated".to_string()
    } else {
        "the read carried no container statuses".to_string()
    };
    let pod = start.pod.as_deref().unwrap_or("(unnamed)");
    let apart = last.at.signed_duration_since(first.at).num_seconds();
    let read = |r: &UnstartedRead| {
        json!({
            "read_at": r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "pod": r.start.judged,
        })
    };
    json!({
        "verdict": "refused",
        "head": "",
        "mode": "",
        "fails": [],
        "refused_because": format!(
            "the gate pod {pod} was scheduled {minutes} min ago and two reads {apart} s apart found \
             no container running or terminated (PodReadyToStartContainers={cond}) — a mount, \
             image or sandbox the node could not provide, not a verdict on the branch. \
             Container state: {waiting}. The pod as read rides this receipt under `pod_reads`.",
            cond = start.ready_condition,
        ),
        "pod_reads": [read(first), read(last)],
    })
}

/// One pod's start state, off one item of a pod list.
fn one_pod_start(pod: &Value) -> PodStart {
    let conds = pod
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cond = |ty: &str| {
        conds
            .iter()
            .find(|c| c.get("type").and_then(Value::as_str) == Some(ty))
    };
    let scheduled_at = cond("PodScheduled")
        .filter(|c| c.get("status").and_then(Value::as_str) == Some("True"))
        .and_then(|c| c.get("lastTransitionTime"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let ready_condition = cond("PodReadyToStartContainers")
        .and_then(|c| c.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("absent")
        .to_string();
    // The postgres sidecar is a native sidecar, so its status rides
    // initContainerStatuses; 124ee920's events show it Started first.
    let containers: Vec<&Value> = ["/status/initContainerStatuses", "/status/containerStatuses"]
        .iter()
        .filter_map(|p| pod.pointer(p).and_then(Value::as_array))
        .flatten()
        .collect();
    let container_started = |c: &&Value| {
        c.pointer("/state/running").is_some()
            || c.pointer("/state/terminated").is_some()
            || c.pointer("/lastState/terminated").is_some()
            || c.get("started").and_then(Value::as_bool) == Some(true)
    };
    let phase = pod
        .pointer("/status/phase")
        .and_then(Value::as_str)
        .unwrap_or("");
    let started = ready_condition == "True"
        || matches!(phase, "Running" | "Succeeded" | "Failed")
        || containers.iter().any(container_started);
    let waiting = containers
        .iter()
        .filter_map(|c| {
            let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
            let w = c.pointer("/state/waiting")?;
            let reason = w.get("reason").and_then(Value::as_str).unwrap_or("waiting");
            let msg = w.get("message").and_then(Value::as_str).unwrap_or("");
            Some(if msg.is_empty() {
                format!("{name}: {reason}")
            } else {
                format!("{name}: {reason} — {msg}")
            })
        })
        .collect();
    let name = pod
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let field = |p: &str| pod.pointer(p).cloned().unwrap_or(Value::Null);
    PodStart {
        judged: json!({
            "name": name,
            "phase": field("/status/phase"),
            "conditions": field("/status/conditions"),
            "initContainerStatuses": field("/status/initContainerStatuses"),
            "containerStatuses": field("/status/containerStatuses"),
        }),
        pod: name,
        scheduled_at,
        started,
        ready_condition,
        waiting,
    }
}

/// Parse `kubectl get pods -l job-name=<job> -o json` into the Job's
/// start state. Absent pods (none created yet) read as default:
/// unscheduled, so never "too long" — a pod that is not even scheduled
/// is the queue's business, not this guard's.
///
/// EVERY POD THE JOB LISTS, NOT THE FIRST. This read only `items[0]`
/// until 986843d1, so a list with a stale or replacement pod first
/// judged the wrong one. Any started pod makes the Job started; failing
/// that, the most recently scheduled pod is judged, because it has
/// waited least.
pub(crate) fn pod_start_from_json(pods: &Value) -> PodStart {
    let all: Vec<PodStart> = pods
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(one_pod_start)
        .collect();
    let scheduled = |s: &PodStart| {
        s.scheduled_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
    };
    all.iter()
        .find(|s| s.started)
        .or_else(|| all.iter().max_by_key(|s| scheduled(s)))
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn silent_packet_verdict(job_finished: bool, job_failed: bool) -> Option<String> {
    if !job_finished {
        return None;
    }
    if job_failed {
        return Some(
            "the gate Job failed without the packet ever reporting a verdict.\n               That is NOT the same as a red gate: the run died, or it finished and could not \
             record its verdict (exit 75 — the `gate-runner: UNREPORTED verdict=…` line), \
             and the code may well have passed. The workspace was per-run and died with the \
             pod, so the surviving copy of the receipt is the pod log — `kubectl logs \
             job/<job> -c gate` (the `gate-runner: receipt` line), kept for a day after the Job \
             ends. Read it rather than re-running 40 minutes of gate on the assumption this \
             was a failure."
                .to_string(),
        );
    }
    Some(
        "the gate Job finished but the packet never reported a verdict.\n           The run completed and echoed its receipt to stdout before reporting, so \
         `kubectl logs job/<job> -c gate` (the `gate-runner: receipt` line) holds the answer; \
         the reporting call is what went missing."
            .to_string(),
    )
}

/// How long after its Job finished a verdict-carrying gate's packet may
/// stay silent before the wait says so (backlog 934ccad1).
///
/// A runner of the pod-log layout writes nothing to the system of
/// record: the conductor records its verdict from the pod log on its next
/// reconcile, about two minutes apart, and a reconcile can be minutes
/// late behind a train it is merging or a jobs API that is rolling. So a
/// finished Job with a silent packet is the NORMAL state for a while —
/// where under the old layout, whose runner reported before it exited,
/// it meant the report was lost. Fifteen minutes is several reconciles
/// and still far short of a gate.
pub(crate) const RECORDER_TOLERANCE: std::time::Duration = std::time::Duration::from_secs(900);

/// What a silent packet means once a verdict-CARRYING Job has finished:
/// `None` while the conductor may still be on its way, and after
/// [`RECORDER_TOLERANCE`] the reason the wait stops — which is about the
/// recorder, never about the branch.
pub(crate) fn carried_silence(finished_for: std::time::Duration) -> Option<String> {
    if finished_for < RECORDER_TOLERANCE {
        return None;
    }
    Some(format!(
        "the gate Job finished over {} min ago and the conductor has not recorded its verdict.\n  \
         That is NOT a red gate. This runner writes nothing to the system of record: it \
         leaves its receipt in its pod log (`kubectl logs job/<job> -c gate` — the \
         `gate-runner: receipt` line and the `receipt-end` trailer after it, kept for a day) \
         and the conductor's reconcile records it. Read the conductor's journal for this \
         gate-run (`kubectl -n boss-dev logs deploy/boss-conductor`), and the packet again \
         later: the verdict is recorded for as long as the Job exists.",
        RECORDER_TOLERANCE.as_secs() / 60
    ))
}

/// The verdict recorded on THIS packet, or `None` while it is silent.
///
/// Refuses, by name, a body that belongs to another packet. The poller
/// asks the SoR for one id and has always trusted whatever came back;
/// a wrong target answers instead of erroring (CLAUDE.md §Doors), so
/// the id is checked when the body carries one. A body with no id is
/// read as before — absence is not evidence of a mix-up.
///
/// Backlog 9dd9993b: under three parallel gates a builder's console
/// showed a neighbour's `failed` beside its own `green`. The poll was
/// pinned to its packet the whole time (this verb creates the packet
/// and the Job and reads both by id/name); what was missing was any
/// mark on the verdict line saying whose it was — see [`verdict_line`].
pub(crate) fn own_verdict(packet: &str, body: &Value) -> Result<Option<String>> {
    if let Some(id) = body.get("id").and_then(Value::as_str)
        && id != packet
    {
        bail!(
            "asked the system of record for gate-run {} and it answered with {} — refusing \
             to read another packet's verdict as this one's",
            &packet[..8.min(packet.len())],
            &id[..8.min(id.len())]
        );
    }
    Ok(body
        .get("steps")
        .and_then(Value::as_array)
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some("record-verdict"))
        })
        .and_then(|s| s.get("metadata"))
        .and_then(|m| m.get("verdict"))
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// One verdict line, self-identifying: `boss gate: green  (packet
/// f451af16, fix/branch)`. Two `--wait` pollers sharing a console — the
/// normal case since gates run in parallel — must never print a line
/// the reader has to guess the owner of.
pub(crate) fn verdict_line(verdict: &str, packet: &str, body: &Value) -> String {
    let branch = body
        .pointer("/metadata/branch")
        .and_then(Value::as_str)
        .unwrap_or("<branch unrecorded>");
    format!(
        "boss gate: {verdict}  (packet {}, {branch})",
        &packet[..8.min(packet.len())]
    )
}

/// What a red verdict owes the operator who waited for it.
///
/// `--wait` used to end a red gate with `gate verdict: failed (packet …,
/// branch)` and nothing more, so the next move was always the same one:
/// go and read the receipt, or the pod log, to learn what broke. The
/// receipt already holds the answer — the failing checks in `checks`, and
/// since backlog 4a4d1227 the failing TEST names with the panic line and
/// its `file:line` in `fails` — and the verb that was holding the packet
/// open has no excuse for not saying it.
///
/// THE LADDER, most specific first. `fails` is the half a reader acts on.
/// `checks` covers receipts written before the runner carried detail, and
/// scoped runs where a check failed without naming a test.
/// `refused_because` covers a REFUSAL, which fails no check at all and
/// is not a statement about the branch (§Diagnosis: "an infrastructure
/// refusal is not a consist failure"). A refusal LEADS with it: since
/// 2026-09-18 a lint that cannot read the registry refuses the gate and
/// its receipt records that check as `refused`, which the checks rung
/// dressed as `<lint>: failed (this receipt names no test)` — a red's
/// shape on a verdict that judged nothing (backlog c7bea0e2). `None`
/// when there is no readable receipt — a runner that died before
/// writing one leaves the bare verdict line, and inventing a cause
/// would be worse than silence.
///
/// BOUNDED, WITH THE REMAINDER COUNTED. A console line is not a receipt,
/// so at most [`DETAIL_LINES`] entries are printed and what is left is
/// stated as a number — the receipt on the packet keeps all of it.
fn red_verdict_detail(body: &Value) -> Option<String> {
    /// Entries printed before the rest is counted instead.
    const DETAIL_LINES: usize = 8;

    let raw = body
        .get("steps")?
        .as_array()?
        .iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some("record-verdict"))?
        .pointer("/metadata/receipt")?
        .as_str()?;
    let receipt: Value = serde_json::from_str(raw).ok()?;

    let refused_because = receipt
        .get("refused_because")
        .and_then(Value::as_str)
        .map(|why| format!("the gate refused before any check ran: {why}"));
    if receipt.get("verdict").and_then(Value::as_str) == Some("refused")
        && let Some(why) = refused_because
    {
        return Some(format!("  {why}"));
    }

    let fails: Vec<String> = receipt
        .get("fails")
        .and_then(Value::as_array)
        .map(|f| {
            f.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut lines = if fails.is_empty() {
        // THE ONE PREDICATE (backlog 873c5746). This branch used to
        // carry its own `result != "pass"` filter, which counted a
        // REFUSED entry as a failure — and a refused check answered
        // nothing, so the name it carries is the lint's rather than
        // the branch's. It was safe only by adjacency: the whole-
        // verdict refusal returns above, so the duplicate never saw
        // one. A receipt whose verdict is `failed` while a single
        // check is `refused` reaches here and is exactly the case the
        // adjacency does not cover.
        //
        // `fails` is still PREFERRED over this (the branch above):
        // the two fields carry different things — `fails` holds the
        // detail lines naming the test and the assertion, `checks`
        // holds only a check name — and a console line wants the one
        // that says WHAT failed. So the collapse is of the predicate,
        // not of the precedence.
        boss_jobs::flake::failing_checks(&receipt)
            .unwrap_or_default()
            .into_iter()
            .map(|n| format!("{n}: failed (this receipt names no test)"))
            .collect()
    } else {
        fails
    };
    if lines.is_empty() {
        lines = refused_because.into_iter().collect();
    }
    if lines.is_empty() {
        return None;
    }

    let total = lines.len();
    if total > DETAIL_LINES {
        lines.truncate(DETAIL_LINES);
        lines.push(format!(
            "+ {} more on the receipt (`boss receipt <branch>`)",
            total - DETAIL_LINES
        ));
    }
    Some(
        lines
            .iter()
            .map(|l| format!("  {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Poll the PACKET, not the pod.
///
/// The runner self-reports its verdict onto the gate-run packet, and
/// the packet is the record that outlives the pod — a gate whose
/// container exited 0 can leave its pod `1/2 NotReady` for hours
/// because a sidecar never exits, so pod phase is the wrong thing to
/// How long the system of record may be absent before the absence is
/// the answer. A deploy rolls it for tens of seconds; three minutes is
/// far past that and still far short of a gate's runtime.
const ABSENCE_TOLERANCE: std::time::Duration = std::time::Duration::from_secs(180);

/// Is this the shape of error a restart produces, or a real one?
///
/// Deliberately takes the rendered message rather than the error, so
/// the rule is a pure string decision a test can state outright — the
/// alternative is matching on reqwest internals, which is both harder
/// to read and harder to pin.
pub(crate) fn is_transient(msg: &str) -> bool {
    // An answered status decides it: a 5xx is the service failing, not
    // deciding, whatever its body says (backlog 22c142af: a 500 whose body
    // was the API's own database lookup failing matched no phrase below
    // and ended two waits as red); any other status is an answer, even one
    // whose body quotes an outage.
    if let Some(status) = answered_status(msg) {
        return (500..600).contains(&status);
    }
    let m = msg.to_ascii_lowercase();
    m.contains("connection refused")
        || m.contains("reading the response body")
        || m.contains("tcp connect error")
        || m.contains("error sending request")
        || m.contains("connection reset")
        || m.contains("broken pipe")
        || m.contains("timed out")
        || m.contains("dns error")
        // The jobs API refusing because ITS policy client could not ask
        // while the policy service rolled — a 503 `policy-unreachable`
        // since 45553536 — the roll wait's predicate, not a second copy
        // (backlog 5d4ad086: this wait exited 1 on it at 21:35Z on
        // 2026-09-25 while the gate it watched went green). The 403 a
        // pre-#699 server sent for it is no longer read (9b8ab2a0).
        || crate::train::names_a_policy_outage(msg)
}

/// The HTTP status an error carries, as the one signed door spells it
/// (`sor_client::http_refusal`: `<service> <method> <path> -> <status>`).
fn answered_status(msg: &str) -> Option<u16> {
    let (_, answer) = msg.split_once(" -> ")?;
    answer.get(..3)?.parse().ok()
}

/// What the wait says it is waiting out, named off the error that
/// sent it there: a dark SoR, or a live one whose policy check is
/// failing closed. The two send an operator to different services.
fn absence_named(msg: &str) -> &'static str {
    if crate::train::names_a_policy_outage(msg) {
        "the jobs API is refusing reads because its policy service is failing \
         (a 503: policy-unreachable)"
    } else if answered_status(msg).is_some() {
        "the jobs API is answering with an error (a 5xx), not with the packet"
    } else {
        "system of record unreachable"
    }
}

/// watch. Reading the packet is also what any other actor would do.
async fn wait_for_verdict(
    http: &crate::machine_http::MachineClient,
    packet: &str,
    namespace: &str,
    job_name: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    // Wall time for the pod-start guard: the clock-routed `now` this
    // verb was handed, advanced by the monotonic time since — never a
    // fresh wallclock read (infra/lint/no-wallclock.sh says why).
    let started = std::time::Instant::now();
    let wall_now = || {
        now + chrono::Duration::from_std(started.elapsed())
            .unwrap_or_else(|_| chrono::Duration::zero())
    };
    // A MOMENTARY ABSENCE IS NOT A FAILURE.
    //
    // Every train deploy rolls the boss Deployment, and the jobs API
    // goes with it — so the system of record disappears for tens of
    // seconds on a schedule this verb cannot see. This loop used to
    // treat that as fatal: `Connection refused` ended the wait and
    // returned non-zero, which to a caller is indistinguishable from a
    // red gate. Nothing was actually lost — the gate JOB is unaffected
    // and keeps running — but an agent reading that as a failure
    // re-gates, spending another ~11 minutes of cluster time on a run
    // that was already healthy. Same reasoning as car 28662b18 one
    // level up: a dropped lookup does not red a train (de5f22b6).
    //
    // Observed on 2026-08-30: the SoR dropped mid-gate, this poller
    // died, and the gate it was watching went green on its own.
    let mut contact = contact::Contact::new(packet, ABSENCE_TOLERANCE);
    // When this wait first saw a verdict-carrying Job finished with its
    // packet still silent (934ccad1) — the conductor's turn, timed.
    let mut carried_since: Option<std::time::Instant> = None;
    // The conductor's note that it cannot read the gate Jobs, as last
    // printed here (backlog 06ae925a): said when it appears or changes.
    let mut recorder_blocked: Option<String> = None;
    // The first unstarted read past the tolerance, waiting for a second
    // to confirm it (986843d1).
    let mut unstarted_held: Option<UnstartedRead> = None;
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        let began = std::time::Instant::now();
        let read = api(
            http,
            reqwest::Method::GET,
            &format!("/api/jobs/{packet}"),
            None,
        )
        .await;
        let Some(fetched) = contact.judge(began, read)? else {
            continue;
        };
        let Some(job) = fetched else {
            continue;
        };
        let job = job.get("data").unwrap_or(&job).clone();
        if let Some(v) = own_verdict(packet, &job)? {
            record_gated_head(http, packet, &job).await;
            println!("{}", verdict_line(&v, packet, &job));
            if v != "green" {
                // The receipt is right here; a verdict someone must go
                // re-derive is not a verdict (backlog 4a4d1227).
                let detail = red_verdict_detail(&job)
                    .map(|d| format!("\n{d}"))
                    .unwrap_or_default();
                bail!(
                    "gate verdict: {v}  (packet {}, {}){detail}",
                    &packet[..8.min(packet.len())],
                    job.pointer("/metadata/branch")
                        .and_then(Value::as_str)
                        .unwrap_or("<branch unrecorded>")
                );
            }
            // A green that re-gated a red at the same head: say what the
            // record now holds, where the operator is looking (36cc4913).
            if let Some(note) = job.get("metadata").and_then(boss_jobs::flake::green_note) {
                println!("{note}");
            }
            // A run's green frees the run's worktree target, here, at
            // the one place on the pod the green is seen (a3355e14).
            free_at_green(http, &job, wall_now()).await;
            return Ok(());
        }
        // The packet is silent. Before sleeping again, find out whether
        // anything is still coming — an unbounded wait on a dead Job is
        // how this hung forever.
        let state = job_state(namespace, job_name);
        // THE RECORDER MAY BE THE ONE THAT IS STUCK. A conductor that
        // cannot read the gate Jobs says so on this packet; for a day it
        // said so only in its own pod log, and every waiter here timed
        // out blaming the gate (backlog 06ae925a).
        let blocked = crate::train::recorder_blocked_line(&job);
        if blocked.is_some() && blocked != recorder_blocked {
            eprintln!("boss gate: {}", blocked.as_deref().unwrap_or_default());
        }
        recorder_blocked = blocked;
        if state.carrier && state.finished {
            // THE CONDUCTOR'S TURN. This runner left its verdict in its
            // pod log and wrote nothing; the conductor records it. Said
            // once, then waited out — the old reading ("the Job finished
            // and the packet never reported") ended the wait here on
            // every gate of the new layout.
            if carried_since.is_none() {
                eprintln!(
                    "boss gate: the gate Job has finished; the conductor records its verdict \
                     from the pod log on its next reconcile (about two minutes) — still waiting"
                );
            }
            let since = *carried_since.get_or_insert_with(std::time::Instant::now);
            if let Some(why) = carried_silence(since.elapsed()) {
                bail!("{why}\n  Job: {job_name} (namespace {namespace}), packet: {packet}");
            }
            continue;
        }
        if let Some(why) = silent_packet_verdict(state.finished, state.failed) {
            bail!("{why}\n  Job: {job_name} (namespace {namespace}), packet: {packet}");
        }
        // A POD THAT NEVER STARTS IS A REFUSAL, WITHIN MINUTES. The Job
        // is live and the packet silent for one more reason than "still
        // running": the pod has a node and its containers never came up
        // — a volume the kubelet cannot mount, an image it cannot pull.
        // Left alone that sits until activeDeadlineSeconds (three
        // hours) fails the Job, which the branch then wears as a red.
        // On 2026-09-12 the gate seed's local PV was invisible to the
        // kubelet for nine hours and the only thing that noticed was a
        // human reading a pod (1661dd1e, d42d4967). Past the tolerance
        // the wait records the runner's own refusal shape on the packet,
        // frees the slot, and says what it is.
        //
        // ONE READ IS NOT A REFUSAL. On 2026-10-09 one read refused a
        // gate whose containers had run for fourteen minutes and deleted
        // it (124ee920, backlog 986843d1); a refusal now takes two
        // unstarted reads of the same pod START_CONFIRM apart, and
        // carries both.
        let start = pod_start(namespace, job_name);
        let judged = judge_start(unstarted_held.take(), &start, wall_now());
        if let StartJudgement::Held(read) = judged {
            unstarted_held = Some(read);
        } else if let StartJudgement::Refuse {
            minutes,
            first,
            last,
        } = judged
        {
            let receipt = unstarted_receipt(minutes, &first, &last);
            let why = receipt["refused_because"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            record_refusal(http, packet, &receipt).await;
            let _ = kubectl(namespace)
                .args(["delete", job_name, "--ignore-not-found", "--wait=false"])
                .output();
            println!(
                "boss gate: REFUSED  (packet {}, infrastructure — not the branch)",
                &packet[..8.min(packet.len())]
            );
            bail!(
                "gate refused: {why}\n  Job {job_name} deleted so the slot is free; the packet {packet} \
                 carries the refusal. Fix the node or the manifest and gate again — there is nothing \
                 here for the author of the change to edit."
            );
        }
    }
}

/// The start state of the gate Job's pod, read off the cluster. A read
/// that fails (kubectl absent, RBAC) is the default state — unscheduled
/// — which never trips the guard: this verb must not refuse a gate
/// because it could not see the pod.
fn pod_start(namespace: &str, job_name: &str) -> PodStart {
    let selector = format!("job-name={}", job_name.trim_start_matches("job.batch/"));
    let out = kubectl(namespace)
        .args(["get", "pods", "-l", &selector, "-o", "json"])
        .output();
    let Ok(o) = out else {
        return PodStart::default();
    };
    if !o.status.success() {
        return PodStart::default();
    }
    serde_json::from_slice::<Value>(&o.stdout)
        .map(|v| pod_start_from_json(&v))
        .unwrap_or_default()
}

/// Record an infrastructure refusal on the gate-run's receipt step —
/// the same step and the same shape the runner writes, so the record
/// reads one way whichever side declined. Best-effort, like
/// `close_refused`: a failure to write is said, not raised, because the
/// wait is about to end with the reason either way.
async fn record_refusal(http: &crate::machine_http::MachineClient, packet: &str, receipt: &Value) {
    // THE STEP SAYS WHAT THE RECEIPT SAYS. `verdict` is the
    // gate-run protocol's enum, and since ff5b9634 it carries
    // `refused` — so this no longer has to file an out-loud
    // refusal as `lost`, which meant "the environment died"
    // and read to every consumer as a dead runner. The refusal
    // still rides the receipt too (`verdict: refused`,
    // `refused_because`), exactly as gate.sh writes a headroom
    // refusal, so `red_verdict_detail` and the train's strike
    // rule read both the same way.
    if let Err(e) = write_verdict(http, packet, receipt).await {
        eprintln!(
            "boss gate: could not record the refusal on packet {packet}: {e:#}\n  \
             the packet stays open; the overdue alarm will find it."
        );
    }
}

/// Once the runner has reported, make the packet tell the runner's
/// truth (410bf724).
///
/// The packet's `sha` was resolved by this verb BEFORE the runner
/// cloned; the receipt's head is what the runner actually gated. When
/// the branch moved in between, the packet lies about which tree its
/// verdict covers — and [`reusable_packet`] used to key the next
/// relaunch on that lie. The correction goes through `PATCH
/// /api/jobs/{id}/metadata`, which MERGES top-level keys, so `sha`
/// takes the receipt's head and the request survives as
/// `requested_head`.
///
/// BEST-EFFORT, LOUDLY. The verdict is already known by the time this
/// runs, and failing the wait over an annotation would report a green
/// gate as red — the exact confusion cf0021ae exists about. But a
/// silent failure leaves the lie in place, so it warns with what the
/// packet still wrongly records.
async fn record_gated_head(http: &crate::machine_http::MachineClient, packet: &str, job: &Value) {
    let recorded = job
        .pointer("/metadata/sha")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(patch) = truth_patch(recorded, receipt_head(job).as_deref()) else {
        return;
    };
    let gated = patch["sha"].as_str().unwrap_or_default().to_string();
    match api(
        http,
        reqwest::Method::PATCH,
        &format!("/api/jobs/{packet}/metadata"),
        Some(patch),
    )
    .await
    {
        Ok(_) => println!(
            "boss gate: the branch moved between resolve and clone — packet {packet} \
             now records the head the runner gated ({gated}); the requested \
             {recorded} is kept as requested_head"
        ),
        Err(e) => eprintln!(
            "boss gate: could not correct packet {packet}'s head to the receipt's \
             {gated} — it still records {recorded}, which the runner did NOT gate. \
             The receipt on the record-verdict step is the truthful record.\n  {e:#}"
        ),
    }
}

/// Is the gate Job finished, and did it fail? `(false, _)` when the state
/// cannot be read — an unreadable Job is not evidence of anything, and
/// must not end the wait.
fn job_state(namespace: &str, job_name: &str) -> JobState {
    let out = kubectl(namespace)
        .args(["get", job_name, "-o", "json"])
        .output();
    let Ok(o) = out else {
        return JobState::default();
    };
    if !o.status.success() {
        return JobState::default();
    }
    serde_json::from_slice::<Value>(&o.stdout)
        .map(|j| job_state_from_json(&j))
        .unwrap_or_default()
}

/// What `--wait` reads off its gate Job: whether it has finished, how,
/// and whether its runner is of the layout that leaves its verdict in
/// the pod log for the conductor to record (backlog 934ccad1). A Job
/// that cannot be read is the default — still running, old layout —
/// which only ever keeps the wait waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct JobState {
    pub finished: bool,
    pub failed: bool,
    pub carrier: bool,
}

/// PURE: `kubectl get job/<name> -o json`, as [`JobState`].
///
/// JSON, not the two-column jsonpath this replaced: an unset
/// `.status.succeeded` printed as nothing, so a FAILED Job's `1` was
/// read as the first column and the wait called a dead runner finished.
pub(crate) fn job_state_from_json(job: &Value) -> JobState {
    let count = |p: &str| job.pointer(p).and_then(Value::as_i64).unwrap_or(0);
    let (succeeded, failed) = (count("/status/succeeded"), count("/status/failed"));
    JobState {
        finished: succeeded > 0 || failed > 0,
        failed: failed > 0,
        carrier: job
            .pointer("/metadata/labels")
            .and_then(|l| l.get(crate::train::CARRIER_LABEL))
            .and_then(Value::as_str)
            == Some(crate::train::CARRIER_POD_LOG),
    }
}

/// Which of these Jobs are still running?
///
/// Parses `kubectl get jobs -o custom-columns=NAME,SUCCEEDED,FAILED`
/// rows. A Job is LIVE when it has neither succeeded nor failed —
/// kubectl prints `<none>` for both while it runs, and `<none>` parses
/// to zero, which is the honest reading here: nothing has completed.
pub(crate) fn live_gates(rows: &str) -> Vec<String> {
    rows.lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let name = f.next()?;
            let count = |s: Option<&str>| s.unwrap_or("0").parse::<i32>().unwrap_or(0);
            let succeeded = count(f.next());
            let failed = count(f.next());
            (succeeded == 0 && failed == 0).then(|| name.to_string())
        })
        .collect()
}

/// Any retained Job owns this packet's native attempt, even after termination.
///
/// FAILS CLOSED (via [`gate_jobs_table`]): the dangerous act is
/// CREATING a second Job against the same packet — two Jobs racing to
/// report one verdict — so an unreadable cluster must not read as
/// "nothing is running".
fn existing_gate_for_packet(namespace: &str, packet: &str) -> Result<Option<String>> {
    let table = gate_jobs_table(namespace, &gate_identity_selector(packet)).with_context(|| {
        format!(
            "cannot tell whether packet {} is already being gated",
            &packet[..8.min(packet.len())]
        )
    })?;
    gate_rejoin_job(&table)
}

fn gate_rejoin_job(table: &str) -> Result<Option<String>> {
    let names = job_names(table);
    match names.as_slice() {
        [] => Ok(None),
        [name] => Ok(Some(name.clone())),
        _ => bail!(
            "gate rejoin UNKNOWN: multiple native Jobs carry this packet: {}; no Job created, deleted or selected; reconcile all original identities",
            names.join(", ")
        ),
    }
}

/// Every gate Job carrying this packet, in ANY state, by name — the
/// cluster half of an orphan (backlog 137c176d; `train::orphaned_gate_run`
/// is the record half). Live, Failed or Succeeded, a Job that exists
/// means the run is not an orphan: a live one is still gating and a
/// Failed one is settled by the estate observer from its condition.
///
/// FAILS CLOSED (via [`gate_jobs_table`]): the act it guards is writing
/// `lost`, and an unreadable cluster must never read as "no Job".
///
/// Gate Jobs only, never the bay claim ([`gate_identity_selector`]): a
/// claim is not a runner, so it must not hold off the orphan settle, and
/// `--withdraw` deletes what this returns BY NAME — a claim's name is its
/// bay's, which another launcher may already have retaken (5e07d2a0).
pub(crate) fn gate_jobs_for_packet(namespace: &str, packet: &str) -> Result<Vec<String>> {
    Ok(job_names(&gate_jobs_table(
        namespace,
        &gate_identity_selector(packet),
    )?))
}

/// The NAME column of a [`gate_jobs_table`], every row.
fn job_names(table: &str) -> Vec<String> {
    table
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A forge (a repository with one commit on `main`) and a clone of it
    /// whose `origin` is that forge — no network: the forge is a path.
    /// Returns the clone, the forge's path and main's head.
    fn forge_and_clone(name: &str) -> (std::path::PathBuf, String, String) {
        let root = boss_testing::scratch::scratch_dir(name);
        let forge = root.join("forge");
        let clone = root.join("clone");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let f = forge.to_str().unwrap();
        git(&["init", "-q", "-b", "main", f]);
        git(&[
            "-C",
            f,
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "t",
        ]);
        let head = git(&["-C", f, "rev-parse", "HEAD"]);
        git(&["clone", "-q", f, clone.to_str().unwrap()]);
        (clone, f.to_string(), head)
    }

    /// Backlog ec0ca63d. Gate-run 16a97558 (2026-10-11) was launched on a
    /// branch never pushed: `resolve_sha` read the forge's clean "no such
    /// head" as a failed lookup, recorded the symbolic `origin/<branch>`,
    /// and the runner died on "couldn't find remote ref" — recorded LOST.
    /// A forge that ANSWERED without the branch now refuses the launch,
    /// naming the branch, the forge and the missing push.
    #[test]
    fn a_branch_the_forge_does_not_have_is_refused_at_launch() {
        let (clone, forge_path, _) = forge_and_clone("gate-forge-absent");
        let branch = "fix/ec0ca63d-never-pushed";
        let lookup = look_up_forge_branch_in(&clone, branch);
        assert!(lookup.readable, "the forge answered: {lookup:?}");
        assert_eq!(lookup.head, None);
        let forge = forge_named_in(&clone);
        assert!(forge.contains(&forge_path), "names the forge: {forge}");
        let why = launch_head(branch, &forge, &lookup).expect_err("an absent branch is refused");
        assert!(why.contains("REFUSED"), "{why}");
        assert!(why.contains(&format!("no branch {branch}")), "{why}");
        assert!(why.contains(&forge_path), "names the forge it asked: {why}");
        assert!(
            why.contains(&format!("git push origin HEAD:{branch}")),
            "names the push that is missing: {why}"
        );
    }

    /// Backlog 78d7a0c1 (reviewer run db548695 of car 23b6cb6a). `git
    /// ls-remote origin refs/heads/<name>` matches the pattern as a glob
    /// and against a ref's TAIL, so on a forge holding `fix/real-one` and
    /// `other/refs/heads/ghost` the names `fix/real-*` and `ghost` both
    /// came back with a head and launched; the runner fetches
    /// `refs/heads/<name>` exactly and the run was recorded lost. Neither
    /// is the forge's branch, so each is refused at launch like any
    /// branch the forge lacks — before a packet is filed (the ordering is
    /// pinned by `run_judges_the_launch_head_before_any_sor_client`).
    #[test]
    fn a_glob_or_tail_matched_name_is_refused_at_launch() {
        let (clone, forge_path, head) = forge_and_clone("gate-forge-exact");
        for branch in ["fix/real-one", "other/refs/heads/ghost"] {
            let ok = std::process::Command::new("git")
                .args(["-C", &forge_path, "branch", branch])
                .status()
                .unwrap()
                .success();
            assert!(ok, "git branch {branch}");
        }
        for name in ["fix/real-*", "ghost"] {
            let lookup = look_up_forge_branch_in(&clone, name);
            assert!(lookup.readable, "the forge answered: {lookup:?}");
            let why = launch_head(name, &forge_named_in(&clone), &lookup)
                .expect_err("a name that is not the forge's branch is refused");
            assert!(why.contains(&format!("no branch {name}")), "{why}");
        }
        let lookup = look_up_forge_branch_in(&clone, "fix/real-one");
        assert_eq!(
            launch_head("fix/real-one", "origin", &lookup),
            Ok((head, None)),
            "the exact name still launches"
        );
    }

    /// The refusal above only protects a launch that consults it, before
    /// anything is filed: putting `let mut sha = resolve_sha(branch);`
    /// back into `run` kept every other test and the probe green
    /// (backlog 78d7a0c1). So `run`'s submission path judges the head
    /// through `launch_head` BEFORE its first system-of-record client —
    /// the earlier client is the packet-handle reader, which returns.
    #[test]
    fn run_judges_the_launch_head_before_any_sor_client() {
        let src = include_str!("gate.rs");
        let body = &src[src.find("pub async fn run(").expect("fn run")..];
        // `\x7d` is the closing brace at column 0 that ends `run`, spelled
        // escaped: a bare one in a literal unbalances the brace count the
        // no-wallclock lint uses to bound this `#[cfg(test)]` module.
        let body = &body[..body.find("\n\x7d\n").expect("end of fn run")];
        let reader = "return reservation::observe(&http, branch).await;";
        let submission = &body[body.find(reader).expect("the packet-handle reader")..];
        let judged = submission
            .find("launch_head(branch,")
            .expect("run judges the head through launch_head");
        let pinned = submission
            .find("expected_gate_base(")
            .expect("run checks the expected head against the freshness fetch");
        let client = submission
            .find("contact::client()")
            .expect("the submission's client");
        assert!(
            judged < pinned && pinned < client,
            "the head and freshness judgments precede the first SoR client"
        );
        assert!(
            !body.contains("resolve_sha("),
            "the launch does not take the fallback reader"
        );
    }

    /// THE CONTROL: a branch the forge carries launches at its head, with
    /// nothing said.
    #[test]
    fn a_branch_the_forge_has_launches_at_its_head() {
        let (clone, _, head) = forge_and_clone("gate-forge-present");
        let lookup = look_up_forge_branch_in(&clone, "main");
        assert_eq!(launch_head("main", "origin", &lookup), Ok((head, None)));
    }

    #[test]
    fn expected_gate_head_requires_the_same_head_in_the_freshness_fetch() {
        let (clone, forge, first_head) = forge_and_clone("gate-expected-head");
        let branch = "fix/expect-head";
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-C", &forge])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        git(&["branch", branch]);
        assert!(expected_gate_base(&clone, branch, &first_head, &first_head).is_ok());
        assert!(expected_gate_base(&clone, branch, &first_head, "origin/fix/expect-head").is_err());
        assert!(expected_gate_base(&clone, "fix/gone", &first_head, &first_head).is_err());

        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "next",
        ]);
        let why = expected_gate_base(&clone, branch, &first_head, &first_head).unwrap_err();
        assert!(why.to_string().contains("is behind origin/main"), "{why}");

        let new_head = git(&["rev-parse", "HEAD"]);
        git(&["branch", "-f", branch, "main"]);
        let why = expected_gate_base(&clone, branch, &first_head, &first_head).unwrap_err();
        assert!(why.to_string().contains(&first_head), "{why}");
        assert!(why.to_string().contains(&new_head), "{why}");
        assert!(expected_gate_base(&clone, branch, &new_head, &new_head).is_ok());
    }

    /// A forge that cannot be READ is not a forge without the branch: the
    /// symbolic fallback stays (a forge blip must not stop every launch),
    /// and the note says it was unreadable and carries git's own reason.
    #[test]
    fn an_unreadable_forge_keeps_the_symbolic_fallback_and_says_which() {
        let (clone, forge_path, _) = forge_and_clone("gate-forge-unreadable");
        let gone = format!("{forge_path}-gone");
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["remote", "set-url", "origin", &gone])
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let lookup = look_up_forge_branch_in(&clone, "fix/x");
        assert!(!lookup.readable, "{lookup:?}");
        let said = lookup.said.clone().expect("git's reason is carried");
        let forge = forge_named_in(&clone);
        let (sha, note) = launch_head("fix/x", &forge, &lookup).expect("not refused");
        assert_eq!(sha, "origin/fix/x");
        let note = note.expect("the fallback is said");
        assert!(note.contains("could not be READ"), "{note}");
        assert!(note.contains("not an absence"), "{note}");
        assert!(note.contains(&said), "carries git's reason: {note}");
        assert!(note.contains(&gone), "names the forge it asked: {note}");
    }

    /// The refusal is printed and quoted in transcripts, so a credential
    /// in the remote URL's userinfo never rides in it.
    #[test]
    fn a_forge_is_named_without_its_credentials() {
        assert_eq!(
            // `user:pass` is the no-secrets lint's own stand-in for a
            // URL's userinfo shape; a literal value here would be refused.
            without_userinfo("http://user:pass@10.20.0.15:3000/david/boss.git"),
            "http://10.20.0.15:3000/david/boss.git"
        );
        assert_eq!(
            without_userinfo("http://10.20.0.15:3000/david/boss.git"),
            "http://10.20.0.15:3000/david/boss.git"
        );
        assert_eq!(without_userinfo("/srv/forge"), "/srv/forge");
        assert_eq!(
            without_userinfo("git@host:david/boss.git"),
            "git@host:david/boss.git"
        );
    }

    /// Backlog 0ddc437f (review db548695 of car 23b6cb6a). The runner
    /// fetches every gated branch from the forge, but the launch asked
    /// `origin` of the working directory — so a clone whose origin is a
    /// mirror, the conductor's working clone or a local path that HAS the
    /// branch launched a gate whose fetch could only fail. An origin that
    /// is not the estate's forge is refused, naming both.
    #[test]
    fn an_origin_that_is_not_the_estate_forge_is_refused_naming_both() {
        let forge = "http://forge.example.test:3000/david/boss.git";
        // The forge's own repository, with or without a credential in it.
        for ok in [
            "http://forge.example.test:3000/david/boss.git",
            // `user:pass` is the no-secrets lint's stand-in for userinfo.
            "http://user:pass@forge.example.test:3000/david/boss.git",
        ] {
            assert_eq!(origin_refusal(Some(ok), Some(ok), Ok(forge)), None, "{ok}");
        }
        for (origin, shape) in [
            ("http://mirror.example.test/david/boss.git", "a mirror"),
            ("/work/boss", "a local path"),
            (
                "git@forge.example.test:david/boss.git",
                "the forge's host by another transport",
            ),
            (
                "http://forge.example.test:30001/david/boss.git",
                "a port that only begins with the forge's",
            ),
            (
                "http://forge.example.test:3000.mirror.example.test/david/boss.git",
                "a host that only begins with the forge's",
            ),
            (
                "http://mirror.example.test?@forge.example.test:3000/david/boss.git",
                "the forge after a query, where git connects to the mirror",
            ),
            (
                "http://mirror.example.test#@forge.example.test:3000/david/boss.git",
                "the forge after a fragment, where git connects to the mirror",
            ),
        ] {
            let why = origin_refusal(Some(origin), Some(origin), Ok(forge))
                .unwrap_or_else(|| panic!("{shape} is refused: {origin}"));
            assert!(why.contains("REFUSED"), "{shape}: {why}");
            assert!(why.contains(forge), "names the forge: {why}");
            assert!(
                why.contains(&without_userinfo(origin)),
                "names the origin: {why}"
            );
            assert!(
                why.contains(ESTATE_FILE),
                "names where the forge is read: {why}"
            );
            assert!(why.contains("Nothing was filed"), "{why}");
        }
    }

    /// The refusal is printed and quoted in transcripts: the origin's
    /// credential never rides in it.
    #[test]
    fn the_origin_refusal_carries_no_credential() {
        let origin = "http://user:pass@mirror.example.test/david/boss.git";
        let why = origin_refusal(
            Some(origin),
            Some(origin),
            Ok("http://forge.example.test:3000"),
        )
        .expect("a mirror is refused");
        assert!(!why.contains("user:pass"), "{why}");
        assert!(
            why.contains("http://mirror.example.test/david/boss.git"),
            "{why}"
        );
    }

    /// `git push origin` follows the PUSH url, so an origin that fetches
    /// from the forge and pushes to a mirror would send the refusal's own
    /// advice to the wrong host.
    #[test]
    fn an_origin_that_pushes_somewhere_else_is_refused() {
        let fetch = "http://forge.example.test:3000/david/boss.git";
        let push = "http://mirror.example.test/david/boss.git";
        let why = origin_refusal(Some(fetch), Some(push), Ok(fetch))
            .expect("a push url off the forge is refused");
        assert!(why.contains(push), "{why}");
    }

    /// No origin, or no forge to compare it with, is refused rather than
    /// trusted: either way nothing says the runner can fetch the branch.
    #[test]
    fn no_origin_or_no_estate_forge_is_refused_not_trusted() {
        let why = origin_refusal(None, None, Ok("http://forge.example.test:3000"))
            .expect("no origin is refused");
        assert!(why.contains("no origin"), "{why}");
        let fetch = "http://forge.example.test:3000/david/boss.git";
        let why = origin_refusal(Some(fetch), Some(fetch), Err("it spells no forge_url"))
            .expect("an unknown forge is refused");
        assert!(why.contains("it spells no forge_url"), "{why}");
        assert!(why.contains(ESTATE_FILE), "{why}");
    }

    /// `forge_url` is read as TOML, so a neighbouring key that merely
    /// begins with the name is not mistaken for it.
    #[test]
    fn the_estate_forge_is_the_forge_url_key_and_nothing_else() {
        assert_eq!(
            estate_forge_url("forge_url = \"http://forge.example.test:3000\"\n"),
            Some("http://forge.example.test:3000".to_string())
        );
        assert_eq!(estate_forge_url("forge_url_old = \"http://old\"\n"), None);
        assert_eq!(estate_forge_url("forge_url = \"\"\n"), None);
        assert_eq!(estate_forge_url("forge_url = ["), None);
    }

    /// The URL has one data source; the shell publisher and Rust reader
    /// must derive the same value from it (8456a6cc, CLAUDE.md 9a).
    #[test]
    fn the_runners_forge_is_under_the_estate_forge() {
        let root = boss_testing::repo_root();
        let estate = std::fs::read_to_string(root.join(ESTATE_FILE)).unwrap();
        let forge = estate_forge_repository(&estate).expect("estate declares the repository");
        let rendered = std::process::Command::new("python3")
            .arg("-B")
            .arg(root.join("infra/gate-runner/forge-repository.py"))
            .arg(root.join(ESTATE_FILE))
            .output()
            .unwrap();
        assert!(
            rendered.status.success(),
            "{}",
            String::from_utf8_lossy(&rendered.stderr)
        );
        assert_eq!(String::from_utf8(rendered.stdout).unwrap().trim(), forge);
        for script in ["infra/gate-runner/run.sh", "infra/gate-runner/bootstrap.sh"] {
            let text = std::fs::read_to_string(root.join(script)).unwrap();
            assert!(
                text.contains("/repo-script/forge-repository"),
                "{script} reads the derived data"
            );
            assert!(
                !text.contains(&forge),
                "{script} must not duplicate the repository URL"
            );
        }
    }

    /// A host match is insufficient when the repository differs.
    #[test]
    fn an_origin_at_another_repository_on_the_forge_is_refused() {
        let (clone, _, _) = forge_and_clone("gate-origin-wrong-repository");
        let estate = clone.join(ESTATE_FILE);
        std::fs::create_dir_all(estate.parent().unwrap()).unwrap();
        std::fs::write(&estate,
            "forge_url = \"http://forge.example.test:3000\"\nforge_repository = \"team/correct.git\"\n"
        ).unwrap();
        let set_origin = |url| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&clone)
                .args(["remote", "set-url", "origin", url])
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        set_origin("http://forge.example.test:3000/team/correct.git");
        assert_eq!(
            forge_origin_refusal_in(&clone),
            None,
            "correct repository control"
        );
        for wrong in [
            "http://forge.example.test:3000/team/other.git",
            "http://forge.example.test:3000/team/correct.git/other",
            "http://forge.example.test:3000/",
        ] {
            set_origin(wrong);
            let why =
                forge_origin_refusal_in(&clone).expect("same host is not the same repository");
            assert!(why.contains("team/correct.git"), "{why}");
            assert!(why.contains(wrong.trim_end_matches('/')), "{why}");
        }
    }

    #[test]
    fn receipt_heads_refuse_origins_outside_the_declared_repository() {
        let (clone, forge_path, head) = forge_and_clone("receipt-origin-repository");
        let forge = Path::new(&forge_path);
        let estate = clone.join(ESTATE_FILE);
        std::fs::create_dir_all(estate.parent().unwrap()).unwrap();
        std::fs::write(
            &estate,
            format!(
                "forge_url = \"{}\"\nforge_repository = \"{}\"\n",
                forge.parent().unwrap().display(),
                forge.file_name().unwrap().to_str().unwrap()
            ),
        )
        .unwrap();
        assert_eq!(resolve_sha_in(&clone, "main").unwrap(), head);
        // The other repository really has the same branch, so a bypass
        // would return a plausible head rather than an unreadable error.
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["remote", "set-url", "origin"])
            .arg(&clone)
            .output()
            .unwrap();
        assert!(out.status.success());
        let why = resolve_sha_in(&clone, "main").unwrap_err().to_string();
        assert!(
            why.contains("REFUSED") && why.contains(&forge_path),
            "{why}"
        );
    }

    #[test]
    fn repository_rendering_matches_the_origin_reader() {
        let root = boss_testing::repo_root();
        let dir = boss_testing::scratch::scratch_dir("forge-repository-renderer");
        let estate = dir.join("estate.toml");
        for path in [
            Some("team/repo.git"),
            Some(""),
            Some("/repo.git"),
            Some("team/../repo.git"),
            Some("team/repo.git/child"),
            Some("team/repo?x"),
            None,
        ] {
            let mut data = toml::Table::new();
            data.insert(
                "forge_url".into(),
                toml::Value::String("http://forge.example.test:3000".into()),
            );
            if let Some(path) = path {
                data.insert("forge_repository".into(), toml::Value::String(path.into()));
            }
            let text = toml::to_string(&data).unwrap();
            std::fs::write(&estate, &text).unwrap();
            let output = std::process::Command::new("python3")
                .arg("-B")
                .arg(root.join("infra/gate-runner/forge-repository.py"))
                .arg(&estate)
                .output()
                .unwrap();
            match estate_forge_repository(&text) {
                Some(expected) => {
                    assert!(
                        output.status.success(),
                        "{path:?}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
                }
                None => assert_eq!(output.status.code(), Some(78), "{path:?}"),
            }
        }
    }

    #[test]
    fn a_clone_whose_origin_is_not_its_estate_forge_is_refused() {
        let (clone, forge_path, _) = forge_and_clone("gate-origin-not-the-forge");
        let estate = clone.join(ESTATE_FILE);
        std::fs::create_dir_all(estate.parent().unwrap()).unwrap();
        let forge = Path::new(&forge_path);
        std::fs::write(
            &estate,
            format!(
                "forge_url = \"{}\"\nforge_repository = \"{}\"\n",
                forge.parent().unwrap().display(),
                forge.file_name().unwrap().to_str().unwrap()
            ),
        )
        .unwrap();
        assert_eq!(
            forge_origin_refusal_in(&clone),
            None,
            "the control launches"
        );
        std::fs::write(&estate, "forge_url = \"http://forge.example.test:3000\"\nforge_repository = \"team/correct.git\"\n").unwrap();
        let why = forge_origin_refusal_in(&clone).expect("an origin off the forge is refused");
        assert!(why.contains(&forge_path), "names the origin: {why}");
        assert!(
            why.contains("http://forge.example.test:3000"),
            "names the forge: {why}"
        );
        std::fs::remove_file(&estate).unwrap();
        let why = forge_origin_refusal_in(&clone).expect("no estate file is refused");
        assert!(why.contains(ESTATE_FILE), "{why}");
    }

    /// Backlog b24e29cb item 1. The conductor settles an orphan with no
    /// atomic claim on the packet, so a reused packet can be closed
    /// `lost` in the gap between this verb's `launching_at` stamp and its
    /// `kubectl create`. Launched anyway, the runner's report met a
    /// completed step, the waiter read `lost` with a receipt saying the
    /// cluster held no Job — while one ran — and the refusal was one line
    /// in a pod log. The launch now re-reads the packet and refuses one
    /// that is no longer open for a verdict.
    #[test]
    fn a_packet_closed_before_its_launch_is_not_launched_onto() {
        let packet = |status: &str, verdict: &str| {
            json!({
                "id": "p", "status": status,
                "steps": [{"spec_slug": "record-verdict", "title": "Record the gate verdict",
                           "status": verdict, "metadata": {}}]
            })
        };
        assert_eq!(
            launch_target_refusal("pkt-91594262", &packet("open", "ready")),
            None,
            "an open packet with its verdict owed is launched onto"
        );
        for closed in [
            packet("closed", "completed"),
            packet("open", "completed"),
            packet("closed", "ready"),
        ] {
            let why = launch_target_refusal("pkt-91594262", &closed)
                .unwrap_or_else(|| panic!("{closed} must refuse"));
            assert!(why.contains("re-run"), "{why}");
            assert!(why.contains("pkt-91594262"), "{why}");
        }
    }

    /// A PARK-INTENT GATE ON A TRUST-BOUNDARY ITEM CARRIES --hold (backlog
    /// 486dde37). Every packet the park intent names as an ITEM is read
    /// for its mark; `--park-after` names a car, not an item, so a car's
    /// mark there is not this car's. The id recorded is the packet's
    /// own, not the prefix typed.
    #[test]
    fn a_marked_item_the_park_intent_names_is_a_trust_mark() {
        let full = "486dde37-c136-43e1-934d-2b2d454f4e67";
        let marked = json!({ "data": { "id": full, "metadata": {
            "trust_boundary": { "area": "policy", "reason": "grants publish" } } } });
        for flag in [
            "--park-backlog-item",
            "--park-partial-item",
            "--park-design",
            "--park-also-answers",
        ] {
            let (f, id, m) = trust_mark(flag, &marked).unwrap_or_else(|| panic!("{flag}"));
            assert_eq!((f, id.as_str()), (flag, full));
            assert_eq!(m.area.as_deref(), Some("policy"));
        }
        assert!(
            trust_mark("--park-after", &marked).is_none(),
            "a car, not an item"
        );
        assert!(
            trust_mark(
                "--park-backlog-item",
                &json!({ "id": full, "metadata": {} })
            )
            .is_none()
        );
        // And the pair the refusal is built from refuses without --hold.
        let m = trust_mark("--park-partial-item", &marked).expect("marked");
        let why = crate::trust_boundary::gate_refusal(None, &[m]).expect("refused");
        assert!(
            why.contains("--park-partial-item") && why.contains("--hold '"),
            "{why}"
        );
    }

    /// The refusal is judged BEFORE anything is filed or launched: the
    /// item reads happen first, the design's item is read once it is
    /// known, and the refusal precedes the open-car read that leads to
    /// the packet. Read off `run` itself, where the order lives.
    #[test]
    fn the_trust_refusal_precedes_every_filing() {
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let end = start
            + src[start..]
                .find("\nasync fn wait_for_verdict(")
                .expect("the fn after run");
        let body = &src[start..end];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in fn run"))
        };
        let read = at("trust_mark(flag, &packet)");
        let design = at("trust_mark(\"--park-design\", &item_packet)");
        let refusal = at("crate::trust_boundary::gate_refusal(hold.as_deref(), &marks)");
        let filing = at("all_open_cars(&http)");
        assert!(read < design && design < refusal, "reads, then the refusal");
        assert!(refusal < filing, "the refusal precedes the filing");
        // Option A's half (backlog bd331d38): a --hold no rule requires is
        // judged once the diff is, and still before the packet is filed.
        let judge = at("crate::mutating_verb::judge(Path::new(\".\"), &base_obs.base, &sha)");
        let unrequired = at("crate::trust_boundary::unrequired_hold_refusal(");
        let packet = at("let packet = match reuse");
        assert!(
            refusal < judge && judge < unrequired && unrequired < packet,
            "marks read, diff judged, then the refusal, then the packet"
        );
    }

    /// A pod scheduled but never started is an infrastructure refusal
    /// after the tolerance, never before it, and never once it started
    /// (1661dd1e; the 9-hour gate-seed mount d42d4967 sat exactly like
    /// this, found by a human reading a pod).
    #[test]
    fn an_unstarted_pod_is_refused_only_past_the_tolerance() {
        let now = chrono::Utc::now();
        let at = |secs_ago: i64| {
            Some(
                (now - chrono::Duration::seconds(secs_ago))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            )
        };
        let stuck = PodStart {
            scheduled_at: at(600),
            waiting: vec!["gate: ContainerCreating".into()],
            ..PodStart::default()
        };
        assert_eq!(
            unstarted_too_long(&stuck, now),
            Some(10),
            "ten minutes, not started"
        );
        let fresh = PodStart {
            scheduled_at: at(90),
            ..stuck.clone()
        };
        assert_eq!(
            unstarted_too_long(&fresh, now),
            None,
            "90 s is a normal mount"
        );
        let started = PodStart {
            started: true,
            ..stuck.clone()
        };
        assert_eq!(
            unstarted_too_long(&started, now),
            None,
            "started: the run decides"
        );
        let unscheduled = PodStart::default();
        assert_eq!(
            unstarted_too_long(&unscheduled, now),
            None,
            "no pod yet is the queue's business"
        );
    }

    /// The receipt is the runner's own refusal shape, so every reader
    /// that spares the cars on `refused` spares these too.
    #[test]
    fn an_unstarted_gate_records_a_refusal_not_a_red() {
        let pods = json!({"items": [{
            "metadata": {"name": "gate-x-abcde"},
            "status": {
                "phase": "Pending",
                "conditions": [
                    {"type": "PodReadyToStartContainers", "status": "False"},
                    {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-09-12T04:21:30Z"}
                ],
                "containerStatuses": [
                    {"name": "gate", "state": {"waiting": {"reason": "ContainerCreating"}}}
                ]
            }
        }]});
        let start = pod_start_from_json(&pods);
        let t0 = chrono::Utc::now();
        let first = UnstartedRead {
            at: t0,
            start: start.clone(),
        };
        let last = UnstartedRead {
            at: t0 + chrono::Duration::seconds(60),
            start,
        };
        let r = unstarted_receipt(12, &first, &last);
        assert_eq!(r["verdict"], "refused");
        assert_eq!(r["fails"], json!([]), "a refusal fails no check");
        let why = r["refused_because"].as_str().unwrap();
        assert!(
            why.contains("12 min") && why.contains("two reads 60 s apart"),
            "{why}"
        );
        assert!(why.contains("gate-x-abcde"), "it names the pod: {why}");
        assert!(
            why.contains("PodReadyToStartContainers=False"),
            "the condition as read: {why}"
        );
        assert!(
            why.contains("gate: ContainerCreating"),
            "the container state rides the record: {why}"
        );
        assert!(why.contains("not a verdict on the branch"), "{why}");
        // THE POD AS JUDGED RIDES THE RECEIPT (986843d1): the pod dies
        // with the Job, so the receipt is the only copy of what was read.
        let reads = r["pod_reads"].as_array().expect("pod_reads");
        assert_eq!(reads.len(), 2, "both reads: {r}");
        assert_eq!(reads[1]["pod"]["name"], "gate-x-abcde");
        assert_eq!(
            reads[1]["pod"]["containerStatuses"][0]["state"]["waiting"]["reason"],
            "ContainerCreating"
        );
        assert_eq!(
            reads[0]["pod"]["conditions"][0]["type"],
            "PodReadyToStartContainers"
        );
    }

    /// A read that carried no container statuses says THAT — never "no
    /// container state reported", which read as the kubelet's account
    /// on 124ee920 when it was only what one read held — and an absent
    /// condition is named absent, not False.
    #[test]
    fn a_refusal_says_what_the_read_carried_not_what_it_lacked() {
        let pods = json!({"items": [{
            "metadata": {"name": "gate-y-fghij"},
            "status": {"conditions": [
                {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-09-12T04:21:30Z"}
            ]}
        }]});
        let start = pod_start_from_json(&pods);
        assert!(!start.started, "{start:?}");
        let read = UnstartedRead {
            at: chrono::Utc::now(),
            start,
        };
        let why = unstarted_receipt(9, &read, &read)["refused_because"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!why.contains("no container state reported"), "{why}");
        assert!(
            why.contains("the read carried no container statuses"),
            "{why}"
        );
        assert!(why.contains("PodReadyToStartContainers=absent"), "{why}");
    }

    /// ONE READ IS NOT A REFUSAL. A first unstarted read past the
    /// tolerance is held; a second read of the SAME pod START_CONFIRM
    /// later refuses; a started read in between clears the hold; a read
    /// of a different pod starts the count again (986843d1).
    #[test]
    fn an_unstarted_refusal_takes_two_reads_a_minute_apart() {
        let t0 = chrono::Utc::now();
        let stuck = |pod: &str| PodStart {
            pod: Some(pod.into()),
            scheduled_at: Some(
                (t0 - chrono::Duration::minutes(14))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ),
            ..PodStart::default()
        };
        let secs = chrono::Duration::seconds;
        let StartJudgement::Held(first) = judge_start(None, &stuck("a"), t0) else {
            panic!("the first unstarted read is held, not refused");
        };
        assert_eq!(first.at, t0);
        assert_eq!(
            judge_start(Some(first.clone()), &stuck("a"), t0 + secs(30)),
            StartJudgement::Held(first.clone()),
            "30 s later is not yet a confirmation, and the first read is kept"
        );
        let StartJudgement::Refuse {
            minutes,
            first: f,
            last,
        } = judge_start(Some(first.clone()), &stuck("a"), t0 + secs(60))
        else {
            panic!("a second read a minute later refuses");
        };
        assert_eq!((minutes, f.at, last.at), (15, t0, t0 + secs(60)));
        let running = PodStart {
            started: true,
            ..stuck("a")
        };
        assert_eq!(
            judge_start(Some(first.clone()), &running, t0 + secs(60)),
            StartJudgement::Clear,
            "a started read clears the hold"
        );
        let StartJudgement::Held(other) =
            judge_start(Some(first.clone()), &stuck("b"), t0 + secs(90))
        else {
            panic!("a different pod is a new first read");
        };
        assert_eq!(
            (other.at, other.start.pod.as_deref()),
            (t0 + secs(90), Some("b"))
        );
    }

    /// The wait refuses only through `judge_start`: no bare
    /// `unstarted_too_long` call may decide a refusal on one read again.
    #[test]
    fn the_wait_refuses_an_unstarted_pod_only_through_the_confirmation() {
        let src = include_str!("gate.rs");
        let start = src
            .find("\nasync fn wait_for_verdict(")
            .expect("fn wait_for_verdict");
        let end = start + src[start..].find("\nfn pod_start(").expect("fn after");
        let body = &src[start..end];
        assert!(body.contains("judge_start(unstarted_held.take()"), "{body}");
        assert!(
            !body.contains("unstarted_too_long("),
            "one read decides nothing"
        );
    }

    /// The kubelet's account is read off the pod's conditions and
    /// container states — the fields this session could always read.
    #[test]
    fn pod_start_is_read_off_conditions_and_container_states() {
        let pods = json!({"items": [{
            "status": {
                "conditions": [
                    {"type": "PodReadyToStartContainers", "status": "False", "lastTransitionTime": "2026-09-12T04:21:30Z"},
                    {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-09-12T04:21:30Z"}
                ],
                "containerStatuses": [
                    {"name": "gate", "state": {"waiting": {"reason": "ContainerCreating"}}},
                    {"name": "pg", "state": {"waiting": {"reason": "ContainerCreating"}}}
                ]
            }
        }]});
        let s = pod_start_from_json(&pods);
        assert_eq!(s.scheduled_at.as_deref(), Some("2026-09-12T04:21:30Z"));
        assert!(!s.started);
        assert_eq!(s.ready_condition, "False");
        assert_eq!(
            s.waiting,
            vec!["gate: ContainerCreating", "pg: ContainerCreating"]
        );
        assert_eq!(
            pod_start_from_json(&json!({"items": []})),
            PodStart::default()
        );
        let running = json!({"items": [{"status": {"conditions": [
            {"type": "PodReadyToStartContainers", "status": "True"},
            {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-09-12T04:21:30Z"}
        ]}}]});
        assert!(pod_start_from_json(&running).started);
    }

    /// ANY ONE SIGN IS THE START. A terminated container, a container
    /// saying `started: true` with no state yet, or a phase past Pending
    /// each mean the containers came up, with or without the condition.
    #[test]
    fn any_container_that_ran_is_the_start() {
        let pod = |status: Value| {
            json!({"items": [{"status": status.as_object().cloned().map(|mut m| {
                m.insert("conditions".into(), json!([
                    {"type": "PodScheduled", "status": "True", "lastTransitionTime": "2026-09-12T04:21:30Z"}
                ]));
                Value::Object(m)
            })}]})
        };
        let terminated = pod(json!({"containerStatuses": [
            {"name": "gate", "state": {"terminated": {"exitCode": 0}}}
        ]}));
        assert!(pod_start_from_json(&terminated).started, "terminated");
        let flagged = pod(json!({"containerStatuses": [
            {"name": "gate", "started": true, "state": {}}
        ]}));
        assert!(pod_start_from_json(&flagged).started, "started: true");
        let sidecar = pod(json!({"initContainerStatuses": [
            {"name": "postgres", "state": {"running": {"startedAt": "2026-10-09T00:12:54Z"}}}
        ]}));
        assert!(pod_start_from_json(&sidecar).started, "the sidecar ran");
        let phase = pod(json!({"phase": "Running"}));
        assert!(pod_start_from_json(&phase).started, "phase Running");
        let pending = pod(json!({"phase": "Pending", "containerStatuses": [
            {"name": "gate", "state": {"waiting": {"reason": "ContainerCreating"}}}
        ]}));
        assert!(!pod_start_from_json(&pending).started, "control: pending");
    }

    /// EVERY POD, NOT THE FIRST. A Job listing an unstarted pod first and
    /// a running one second is started, and the refusal names the pod it
    /// judged (986843d1: this read `items[0]` only).
    #[test]
    fn a_two_pod_job_is_judged_on_every_pod() {
        let sched =
            |t: &str| json!([{"type": "PodScheduled", "status": "True", "lastTransitionTime": t}]);
        let stuck = |name: &str, t: &str| json!({"metadata": {"name": name}, "status": {"phase": "Pending", "conditions": sched(t)}});
        let running = json!({"metadata": {"name": "gate-b"}, "status": {
            "conditions": sched("2026-10-09T00:12:50Z"),
            "containerStatuses": [{"name": "gate", "state": {"running": {}}}]
        }});
        let s = pod_start_from_json(&json!({"items": [
            stuck("gate-a", "2026-10-09T00:00:00Z"), running
        ]}));
        assert!(s.started, "{s:?}");
        assert_eq!(s.pod.as_deref(), Some("gate-b"));
        // Neither started: the most recently scheduled pod is judged,
        // because it has waited least.
        let s = pod_start_from_json(&json!({"items": [
            stuck("gate-new", "2026-10-09T00:20:00Z"), stuck("gate-old", "2026-10-09T00:00:00Z")
        ]}));
        assert_eq!(s.pod.as_deref(), Some("gate-new"));
        assert_eq!(s.judged["name"], "gate-new");
    }

    /// Gate-run 124ee920 (backlog 986843d1, 2026-10-09): the pod's own
    /// events said postgres Started 00:12:54Z and the gate container
    /// 00:13:00Z, and at 00:27Z the wait refused it as never started and
    /// deleted the Job — fourteen minutes of a running gate thrown away.
    /// The read it judged is lost; this is the shape that refuses it on
    /// origin/main: scheduled fourteen minutes ago, no
    /// PodReadyToStartContainers condition at all, both containers
    /// running. A running container is the start, whatever the
    /// conditions say.
    #[test]
    fn a_pod_whose_containers_run_is_started_without_the_condition() {
        let now = chrono::Utc::now();
        let scheduled = (now - chrono::Duration::minutes(14))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let pods = json!({"items": [{
            "metadata": {"name": "gate-fix-a-launched-harne-xvr9f-4lsld"},
            "status": {
                "phase": "Running",
                "conditions": [
                    {"type": "PodScheduled", "status": "True", "lastTransitionTime": scheduled}
                ],
                "initContainerStatuses": [
                    {"name": "postgres", "started": true,
                     "state": {"running": {"startedAt": "2026-10-09T00:12:54Z"}}}
                ],
                "containerStatuses": [
                    {"name": "gate", "started": true,
                     "state": {"running": {"startedAt": "2026-10-09T00:13:00Z"}}}
                ]
            }
        }]});
        let s = pod_start_from_json(&pods);
        assert_eq!(
            unstarted_too_long(&s, now),
            None,
            "a pod with running containers is never refused as unstarted: {s:?}"
        );
    }

    /// A complete park: the four receipt lines AND a probe, because a
    /// park with no proof is refused (backlog 031a3ca9). A test about an
    /// event-bound car clears the probe before it sets the event.
    fn park_full() -> ParkIntent {
        ParkIntent {
            summary: Some("does a thing. and more.".into()),
            excludes: Some("not that".into()),
            test: Some("ran the suite".into()),
            verified: Some("observed working".into()),
            probe: Some("boss-sor-read /api/jobs/x | grep -q PARK_PROBE_OK".into()),
            expect: Some("PARK_PROBE_OK".into()),
            ..Default::default()
        }
    }

    fn landed_car() -> Value {
        json!({
            "id": "670087f4-0000-0000-0000-000000000000",
            "status": "closed",
            "metadata": {
                "branch": "fix/boot", "merged": "true", "merge_ref": "b641f3adcf47",
                "outcome": "merged", "train": "3a476b50-7a3a-409f-a9bc-59266e44f331",
                "boarded_head": "a56b4a9deadbeef"
            }
        })
    }

    fn landed_by_content() -> Landing {
        landing(
            &crate::merged::Verdict::Merged(crate::merged::How::ContentPresent),
            &[landed_car()],
            "fix/boot",
            "a56b4a9deadbeef",
        )
        .expect("content on main is a landing")
    }

    /// THE FRONT DOOR (610537b2). A landed branch is refused, the
    /// refusal names where it went and what to do instead.
    #[test]
    fn a_landed_branch_is_refused_and_told_to_delete_itself() {
        let l = landed_by_content();
        match landed_guard(
            "fix/boot",
            "a56b4a9deadbeef",
            Some(&l),
            None,
            &ParkIntent::default(),
            "",
        ) {
            LandedGuard::Refuse(why) => {
                assert!(why.contains("fix/boot@a56b4a9"), "{why}");
                assert!(why.contains("b641f3adcf47"), "names the merge: {why}");
                assert!(why.contains("train 3a476b50"), "names the train: {why}");
                assert!(why.contains("--delete fix/boot"), "says to delete: {why}");
                assert!(why.contains("--force-regate"), "names the door: {why}");
            }
            other => panic!("a landed branch must be refused: {other:?}"),
        }
    }

    /// The re-gate that caused the incident had a purpose (closing a dead
    /// packet); a reasoned force keeps that door, without park intent.
    #[test]
    fn a_forced_regate_proceeds_with_its_reason_but_never_with_park_intent() {
        let l = landed_by_content();
        match landed_guard(
            "fix/boot",
            "a56b4a9",
            Some(&l),
            Some("closing dead gate-run 57f49a80"),
            &ParkIntent::default(),
            "",
        ) {
            LandedGuard::Forced(note) => assert!(note.contains("57f49a80"), "{note}"),
            other => panic!("a reasoned force gates: {other:?}"),
        }
        match landed_guard(
            "fix/boot",
            "a56b4a9",
            Some(&l),
            Some("why"),
            &park_full(),
            "",
        ) {
            LandedGuard::Refuse(why) => assert!(why.contains("twin"), "{why}"),
            other => panic!("park intent on a landed branch is a twin: {other:?}"),
        }
    }

    /// A HEAD ALREADY ON MAIN CANNOT BE AUTO-GATED (backlog 7c833bd5).
    /// Gate-run 14415eee: `--force-regate` with `--mode auto` on a branch
    /// whose head WAS main's head (bb75debe), so the runner's `--auto`
    /// found no change against origin/main and refused — after the run
    /// had held a bay. Both facts are in hand at launch, so the pairing
    /// is refused here, before a packet is filed; a full gate (no
    /// `--mode`) of the same head still runs, because it checks a tree
    /// rather than a diff.
    #[test]
    fn a_forced_auto_gate_of_a_head_already_on_main_is_refused_at_launch() {
        let on_main = landing(
            &crate::merged::Verdict::Merged(crate::merged::How::Ancestor),
            &[],
            "proof/an-alias-signed-gate-launches-live",
            "bb75debe702673f698dc09d15b246e3983b93ff6",
        )
        .expect("an ancestor of main is a landing");
        match landed_guard(
            "proof/an-alias-signed-gate-launches-live",
            "bb75debe702673f698dc09d15b246e3983b93ff6",
            Some(&on_main),
            Some("prove the alias-signed launch"),
            &ParkIntent::default(),
            "--auto",
        ) {
            LandedGuard::Refuse(why) => {
                assert!(why.contains("@bb75deb"), "names the head: {why}");
                assert!(why.contains("--mode auto"), "names the pairing: {why}");
                assert!(
                    why.contains("no change"),
                    "says what the runner does: {why}"
                );
                assert!(why.contains("omit --mode"), "names the full gate: {why}");
            }
            other => panic!("--force-regate --mode auto on main's head must refuse: {other:?}"),
        }
        // The same head gated in full is still the operator's call.
        match landed_guard(
            "proof/an-alias-signed-gate-launches-live",
            "bb75debe702673f698dc09d15b246e3983b93ff6",
            Some(&on_main),
            Some("prove the alias-signed launch"),
            &ParkIntent::default(),
            "",
        ) {
            LandedGuard::Forced(note) => assert!(note.contains("alias-signed"), "{note}"),
            other => panic!("a full forced gate of main's head proceeds: {other:?}"),
        }
        // A squash-landed branch still carries commits over its merge-base,
        // so the runner's --auto has a diff to scope: it is not refused.
        let squashed = landed_by_content();
        match landed_guard(
            "fix/boot",
            "a56b4a9deadbeef",
            Some(&squashed),
            Some("closing dead gate-run 57f49a80"),
            &ParkIntent::default(),
            "--auto",
        ) {
            LandedGuard::Forced(note) => assert!(note.contains("57f49a80"), "{note}"),
            other => panic!("a squash-landed branch still has a diff to auto-gate: {other:?}"),
        }
    }

    const TWIN_BRANCH: &str = "feat/a-human-only-step-refuses-an-agent";
    const TWIN_HEAD: &str = "cd0c4f7bdadf2306a589c922f240a7ff963f70a7";

    /// Car d08a6418 as it stood when the duplicate gate launched at
    /// 20:31:20 on 2026-09-08: green at TWIN_HEAD, aboard train #274.
    fn carried(train: Option<&str>) -> Value {
        let receipt = format!(
            "{{\"verdict\": \"green\", \"head\": \"{TWIN_HEAD}\", \"mode\": \"full\", \"fails\": []}}"
        );
        json!({
            "id": "d08a6418-e7af-484b-82bf-ab043229bfd6",
            "kind": "ship-a-change",
            "status": "open",
            "metadata": { "branch": TWIN_BRANCH, "train": train },
            "steps": [
                {"spec_slug": "gate", "title": boss_jobs::car::GATE, "status": "completed",
                 "metadata": {"receipt": receipt}},
                {"spec_slug": "review", "title": boss_jobs::car::REVIEW, "status": "ready"},
            ]
        })
    }

    /// THE SECOND FRONT DOOR (02165b1d). A head that is already green
    /// and already carried is not gated again: the refusal names the
    /// car, where it is, and the door out.
    #[test]
    fn a_head_already_green_and_already_carried_is_refused() {
        let aboard = [carried(Some("d72ecdb9-c5a1-4d16-8a00-d934fd565002"))];
        match gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &aboard, None) {
            GatedGuard::Refuse(why) => {
                assert!(why.contains("car d08a6418"), "names the car: {why}");
                assert!(why.contains("aboard train d72ecdb9"), "says where: {why}");
                assert!(why.contains("nothing useful"), "{why}");
                assert!(why.contains("--force-regate"), "names the door: {why}");
            }
            other => panic!("a carried green head must be refused: {other:?}"),
        }
        // Parked rather than boarded: same refusal, different location.
        let docked = [carried(None)];
        match gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &docked, None) {
            GatedGuard::Refuse(why) => assert!(why.contains("parked at the dock"), "{why}"),
            other => panic!("a parked car's green head is refused too: {other:?}"),
        }
    }

    /// `--force-regate` keeps working: a reason gates the same head
    /// anyway (unlike the landed guard, park intent is allowed — a
    /// parked car has somewhere for the fresh receipt to go).
    #[test]
    fn a_forced_regate_of_a_carried_head_still_gates() {
        let docked = [carried(None)];
        match gated_car_guard(
            TWIN_BRANCH,
            TWIN_HEAD,
            &docked,
            Some("re-running a flaked check"),
        ) {
            GatedGuard::Forced(note) => {
                assert!(note.contains("re-running a flaked check"), "{note}");
                assert!(note.contains("d08a6418"), "{note}");
            }
            other => panic!("a reasoned force gates: {other:?}"),
        }
    }

    /// A real re-gate proceeds. A moved head, no car, or a receipt that
    /// is not green are all normal — the guard fires only on the exact
    /// "nothing to gain" shape.
    #[test]
    fn a_moved_head_or_an_uncarried_branch_proceeds() {
        let aboard = [carried(Some("d72ecdb9"))];
        assert_eq!(
            gated_car_guard(
                TWIN_BRANCH,
                "9999999999999999999999999999999999999999",
                &aboard,
                None
            ),
            GatedGuard::Proceed,
            "a pushed head is a real re-gate"
        );
        assert_eq!(
            gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &[], None),
            GatedGuard::Proceed,
            "no car, nothing to twin"
        );
        assert_eq!(
            gated_car_guard("feat/other", TWIN_HEAD, &aboard, None),
            GatedGuard::Proceed,
            "another branch's car does not answer"
        );
        // A spent car (past review, no train) is history, not a carrier.
        let mut spent = carried(None);
        spent["steps"][1]["status"] = json!("completed");
        assert_eq!(
            gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &[spent], None),
            GatedGuard::Proceed
        );
        // A red receipt on a car is not a green to repeat.
        let mut red = carried(None);
        red["steps"][0]["metadata"]["receipt"] = json!(format!(
            "{{\"verdict\": \"failed\", \"head\": \"{TWIN_HEAD}\", \"mode\": \"full\"}}"
        ));
        assert_eq!(
            gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &[red], None),
            GatedGuard::Proceed
        );
    }

    /// The FRESH receipt decides. A re-gated car carries its current
    /// receipt in `metadata.regate_receipt` while the frozen gate step
    /// still names the old head — `boss receipt`'s rule, reused here, so
    /// the guard cannot disagree with the verb operators read.
    #[test]
    fn the_regate_receipt_is_the_one_that_counts() {
        let mut rerailed = carried(None);
        rerailed["metadata"]["regate_receipt"] = json!(
            "{\"verdict\": \"green\", \"head\": \"75e4d3c59387aaaaaaaaaaaaaaaaaaaaaaaaaaaa\", \
             \"mode\": \"full\", \"fails\": []}"
        );
        // The head the car actually stands on now: refused.
        let cars = [rerailed];
        assert!(matches!(
            gated_car_guard(
                TWIN_BRANCH,
                "75e4d3c59387aaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                &cars,
                None
            ),
            GatedGuard::Refuse(_)
        ));
        // The stale gate step's head: that tree is gone, so gating it is
        // not a repeat of anything.
        assert_eq!(
            gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &cars, None),
            GatedGuard::Proceed
        );
    }

    /// A GREEN THAT NEVER MOVED ITS CAR IS NOT A TWIN (backlog 64d417ca).
    /// Car 88645b17 as it stood on 2026-11-10: its gate step READY and
    /// still naming lost gate-run cdd2f3d9, review pending, and the
    /// relaunch's green copied on as `regate_receipt` by `boss rerail
    /// --finish`. The guard refused every gate of that head "parked at
    /// the dock" for a car that never stood in the loading-dock queue;
    /// now it names the wedge and how it clears, and the gate proceeds.
    #[test]
    fn a_green_car_off_the_dock_is_named_a_wedge_and_gated() {
        let receipt = format!(
            "{{\"verdict\": \"green\", \"head\": \"{TWIN_HEAD}\", \"mode\": \"full\", \"fails\": []}}"
        );
        let wedged = json!({
            "id": "88645b17-ed93-42fc-bb0a-5d32cbb5c8a7",
            "kind": "ship-a-change",
            "status": "open",
            "metadata": { "branch": TWIN_BRANCH, "train": null, "regate_receipt": receipt },
            "steps": [
                {"spec_slug": "build", "title": boss_jobs::car::BUILD, "status": "completed"},
                {"spec_slug": "gate", "title": boss_jobs::car::GATE, "status": "ready",
                 "metadata": {"gate_run": "cdd2f3d9-7483-444b-a2b8-64e461719b79",
                              "last_verdict": {"gate_run": "cdd2f3d9", "verdict": "lost"}}},
                {"spec_slug": "review", "title": boss_jobs::car::REVIEW, "status": "pending"},
            ]
        });
        let cars = [wedged];
        let v = vouching_car(TWIN_BRANCH, TWIN_HEAD, &cars).expect("it carries the green");
        assert_eq!(
            v.where_it_is, "NOT in the loading-dock queue (its gate step is ready)",
            "never 'parked at the dock' for a car that is not"
        );
        for force in [None, Some("re-running a flaked check")] {
            match gated_car_guard(TWIN_BRANCH, TWIN_HEAD, &cars, force) {
                GatedGuard::Wedged(note) => {
                    assert!(note.contains("car 88645b17"), "names the car: {note}");
                    assert!(note.contains("NOT in the loading-dock queue"), "{note}");
                    assert!(note.contains("wedge"), "names the wedge: {note}");
                    assert!(note.contains("--park-*"), "names how it clears: {note}");
                }
                other => panic!("a wedged car's head is gated, not refused: {other:?}"),
            }
        }
    }

    // -- withdrawal (backlog 8d7d0a2b, with b1c82a82) ----------------------

    /// THE ONE QUESTION THREE READERS ASK: does a car already vouch for
    /// this exact head with a current green? The twin-car guard refuses
    /// the re-gate on it, orient names the withdraw door on it, and the
    /// conductor's orphan settle withdraws on it — so it is one function,
    /// and the guard is now written through it.
    #[test]
    fn a_vouching_car_is_the_guards_own_answer() {
        let aboard = [carried(Some("d72ecdb9-c5a1-4d16-8a00-d934fd565002"))];
        let v = vouching_car(TWIN_BRANCH, TWIN_HEAD, &aboard).expect("green, current, carried");
        assert_eq!(v.car, "d08a6418-e7af-484b-82bf-ab043229bfd6");
        assert_eq!(v.head, TWIN_HEAD);
        assert_eq!(v.where_it_is, "aboard train d72ecdb9");
        let docked = [carried(None)];
        assert_eq!(
            vouching_car(TWIN_BRANCH, TWIN_HEAD, &docked).map(|v| v.where_it_is),
            Some("parked at the dock".to_string())
        );
        // Every shape the guard proceeds on vouches for nothing.
        let moved = "9999999999999999999999999999999999999999";
        assert_eq!(vouching_car(TWIN_BRANCH, moved, &aboard), None);
        assert_eq!(vouching_car(TWIN_BRANCH, TWIN_HEAD, &[]), None);
        assert_eq!(vouching_car("feat/other", TWIN_HEAD, &aboard), None);
        let mut red = carried(None);
        red["steps"][0]["metadata"]["receipt"] = json!(format!(
            "{{\"verdict\": \"failed\", \"head\": \"{TWIN_HEAD}\", \"mode\": \"full\"}}"
        ));
        assert_eq!(vouching_car(TWIN_BRANCH, TWIN_HEAD, &[red]), None);
    }

    /// A gate-run at its verdict step, open, for a withdrawal to read.
    #[test]
    fn protected_native_attempts_cannot_be_withdrawn_from_a_later_absence() {
        for field in [
            "gate_launch_attempt",
            "gate_launch_intent",
            "gate_launch_observation",
        ] {
            let mut row = withdrawable_run("open", "ready");
            row["metadata"][field] = json!({"unknown":"unbound or potentially effective"});
            let refusal = withdraw_refusal("packet", &row);
            assert!(
                refusal.is_some(),
                "{field} cannot authorize a negative verdict or deletion from a later absence"
            );
        }
    }

    fn withdrawable_run(status: &str, verdict_status: &str) -> Value {
        json!({
            "id": "8c2f644a-1b71-4a5a-bb46-cb2f340d59d4", "kind": "gate-run", "status": status,
            "metadata": {"branch": TWIN_BRANCH, "sha": TWIN_HEAD,
                         "queued_at": "2026-09-28T00:10:00Z"},
            "steps": [{"id": "s-v", "spec_slug": "record-verdict",
                       "title": "Record the receipt", "status": verdict_status,
                       "metadata": {"heartbeat_at": ""}}]
        })
    }

    /// ONLY AN OPEN GATE-RUN WITH ITS VERDICT OWED IS WITHDRAWN. A closed
    /// one already says what happened, and anything else is not a gate.
    #[test]
    fn only_an_open_gate_run_with_its_verdict_owed_can_be_withdrawn() {
        assert_eq!(
            withdraw_refusal("8c2f644a", &withdrawable_run("open", "ready")),
            None
        );
        for (run, word) in [
            (withdrawable_run("closed", "completed"), "closed"),
            (withdrawable_run("open", "completed"), "already recorded"),
        ] {
            let why = withdraw_refusal("8c2f644a", &run).unwrap_or_else(|| panic!("{run}"));
            assert!(why.contains(word), "{why}");
            assert!(why.contains("8c2f644a"), "names the packet: {why}");
        }
        // A RECORDED VERDICT THAT JUDGED NOTHING is still not withdrawn
        // — there is nothing to stand down — but the refusal names the
        // door that IS open: a fresh gate of the branch (a4a527d1).
        let mut lost = withdrawable_run("open", "completed");
        lost["steps"][0]["metadata"]["verdict"] = json!("lost");
        let why = withdraw_refusal("8c2f644a", &lost).expect("a recorded lost is not withdrawn");
        assert!(why.contains("already recorded"), "{why}");
        assert!(why.contains("judged nothing"), "{why}");
        assert!(
            why.contains(&format!("boss gate {TWIN_BRANCH}")),
            "names the re-gate that is admitted: {why}"
        );
        let mut green = withdrawable_run("open", "completed");
        green["steps"][0]["metadata"]["verdict"] = json!("green");
        let why = withdraw_refusal("8c2f644a", &green).expect("a recorded green is not withdrawn");
        assert!(!why.contains("judged nothing"), "{why}");
        let mut car = withdrawable_run("open", "ready");
        car["kind"] = json!("ship-a-change");
        let why = withdraw_refusal("8c2f644a", &car).expect("a car is not a gate-run");
        assert!(why.contains("ship-a-change"), "{why}");
    }

    /// A PACKET PINNED TO gate-run v2 CANNOT SAY IT. Its verdict step
    /// carries the enum it was admitted with, and the step API judges the
    /// completion against that — so the door refuses BEFORE writing,
    /// rather than landing `verdict: withdrawn` on a step that then
    /// refuses to complete.
    #[test]
    fn a_packet_whose_protocol_cannot_say_withdrawn_is_refused_before_any_write() {
        let with_fields = |ty: &str| {
            let mut r = withdrawable_run("open", "ready");
            r["steps"][0]["fields"] = json!([
                {"name": "verdict", "field_type": ty, "required": true},
                {"name": "receipt", "field_type": "string", "required": false},
            ]);
            r
        };
        let v2 = with_fields("green|failed|lost|refused");
        assert!(!admits_withdrawn(&v2));
        let why = withdraw_refusal("8c2f644a", &v2).expect("v2 refuses");
        assert!(why.contains("Nothing was written"), "{why}");
        // No publish advice and no dated version (backlog 847566e6): a
        // publish moves no in-flight packet, so it cannot help this one.
        assert!(why.contains("verdict step declares the word"), "{why}");
        assert!(!why.contains("publish") && !why.contains("(v3)"), "{why}");
        let v3 = with_fields("green|failed|lost|refused|withdrawn");
        assert!(admits_withdrawn(&v3));
        assert_eq!(withdraw_refusal("8c2f644a", &v3), None);
        assert!(
            admits_withdrawn(&withdrawable_run("open", "ready")),
            "no fields on the step: the write is the test"
        );
    }

    /// REFUSED ONCE A POD EXISTS. A runner that has a pod may already be
    /// cloning or judging; standing it down would be deleting a gate
    /// mid-run and calling it never started. A Job whose pod never
    /// appeared ran nothing, and is deleted by the door.
    #[test]
    fn a_withdrawal_is_refused_once_a_pod_exists() {
        assert_eq!(pods_refusal(&[]), None, "no Job at all: the queued case");
        assert_eq!(
            pods_refusal(&[("gate-feat-x-abcde".into(), 0)]),
            None,
            "a Job with no pod has run nothing"
        );
        let why = pods_refusal(&[
            ("gate-feat-x-abcde".into(), 0),
            ("gate-feat-x-fghij".into(), 1),
        ])
        .expect("a pod refuses");
        assert!(why.contains("gate-feat-x-fghij"), "names the Job: {why}");
        assert!(why.contains("pod"), "{why}");
    }

    /// THE RECEIPT SAYS WHY, AND WHAT IT DEFERS TO. The shape
    /// `refused_because` set — an empty head, because this run gated no
    /// tree — so no reader takes a withdrawal for a verdict on a head.
    #[test]
    fn a_withdrawal_receipt_names_why_and_the_green_it_defers_to() {
        let docked = [carried(None)];
        let v = vouching_car(TWIN_BRANCH, TWIN_HEAD, &docked).expect("vouched");
        let r = withdrawal_receipt("already carried", Some(&v));
        assert_eq!(r["verdict"], WITHDRAWN_VERDICT);
        assert_eq!(r["head"], "", "a withdrawn run gated no tree");
        assert_eq!(r["withdrawn_because"], "already carried");
        assert_eq!(
            r["defers_to"]["car"],
            "d08a6418-e7af-484b-82bf-ab043229bfd6"
        );
        assert_eq!(r["defers_to"]["head"], TWIN_HEAD);
        assert_eq!(r["defers_to"]["verdict"], "green");
        // The step records the same word the receipt carries.
        let md = verdict_metadata(&r).expect("metadata");
        assert_eq!(md["verdict"], "withdrawn");
        // Without a car, nothing to defer to — and the key says so.
        let bare = withdrawal_receipt("the branch was abandoned", None);
        assert!(bare["defers_to"].is_null(), "{bare}");
    }

    /// The reason the machine writes when a car already vouches: it names
    /// the car, the head, and why a re-gate is not the answer.
    #[test]
    fn a_vouched_withdrawal_says_which_car_carries_the_head() {
        let v = vouching_car(TWIN_BRANCH, TWIN_HEAD, &[carried(None)]).expect("vouched");
        let why = vouched_reason(&v);
        assert!(why.contains("car d08a6418"), "{why}");
        assert!(why.contains(&TWIN_HEAD[..12]), "{why}");
        assert!(why.contains("parked at the dock"), "{why}");
        assert!(why.contains("CURRENT green"), "{why}");
    }

    /// A launch onto a WITHDRAWN packet refuses without advising a re-gate:
    /// the packet was stood down on purpose, and "re-run with the same
    /// flags" is the advice that would undo it.
    #[test]
    fn a_launch_onto_a_withdrawn_packet_does_not_advise_a_regate() {
        let mut run = withdrawable_run("closed", "completed");
        run["steps"][0]["metadata"]["verdict"] = json!("withdrawn");
        let why = launch_target_refusal("pkt-8c2f644a", &run).expect("closed refuses");
        assert!(why.contains("WITHDRAWN"), "{why}");
        assert!(!why.contains("re-run"), "{why}");
    }

    /// A gate-run as read back AFTER the verdict writes were accepted:
    /// its verdict step in `verdict_status` saying `withdrawn`, and the
    /// `withdrawn` outcome step in `terminal` — or absent, when the
    /// protocol it is pinned to put none on the packet. Pinned v7, the
    /// shape gate-run 7e8088d1 read back closed under (backlog 7905cb5d).
    fn withdrawal_read(status: &str, verdict_status: &str, terminal: Option<&str>) -> Value {
        let mut run = withdrawable_run(status, verdict_status);
        run["workflow_version"] = json!(7);
        run["steps"][0]["metadata"]["verdict"] = json!(WITHDRAWN_VERDICT);
        if let Some(t) = terminal {
            run["steps"].as_array_mut().unwrap().push(json!({
                "id": "s-w", "spec_slug": "withdrawn", "kind": "outcome",
                "title": "Gate withdrawn before it ran — it judged nothing",
                "status": t, "metadata": {"outcome_kind": "withdrawn"}
            }));
        }
        run
    }

    /// RECORDED, CLOSURE PENDING, IS NOT A MISSING TERMINAL (backlog
    /// 7905cb5d). Measured four times: the verdict step completes, the
    /// `withdrawn` outcome step completes 1.4–1.9 s later, and the packet
    /// closes with it — so the read that follows the write at once sees
    /// it OPEN. That read used to answer exit 1 and "the live protocol
    /// has no terminal ... publish gate-run v3" against packets pinned to
    /// v6, v7 and v8, each of which carried the terminal.
    #[test]
    fn a_recorded_withdrawal_whose_terminal_has_not_completed_reads_pending() {
        for t in ["pending", "ready", "active"] {
            let read = withdrawal_readback(&withdrawal_read("open", "completed", Some(t)));
            assert_eq!(
                read,
                WithdrawalReadback::ClosurePending { version: Some(7) },
                "{t}"
            );
        }
        let why = withdrawal_readback_refusal(
            "8c2f644a",
            "8c2f644a-1b71-4a5a-bb46-cb2f340d59d4",
            &Ok(WithdrawalReadback::ClosurePending { version: Some(7) }),
            30,
        )
        .expect("pending at the deadline is not a verified close");
        assert!(why.contains("PENDING"), "{why}");
        assert!(
            why.contains("gate-run v7"),
            "names the pinned version: {why}"
        );
        assert!(why.contains("30 read"), "says how long it looked: {why}");
        assert!(
            why.contains("GET /api/jobs/8c2f644a-1b71-4a5a-bb46-cb2f340d59d4"),
            "names the read that settles it: {why}"
        );
        for invented in ["publish", "v3", "no terminal"] {
            assert!(!why.contains(invented), "{invented}: {why}");
        }
    }

    /// THE ACTUAL MISSING TERMINAL — the control. A packet whose pinned
    /// protocol put no `withdrawn` outcome step on it can never close on
    /// the word, however long the read waits, and says so naming the
    /// version it IS pinned to. It advises no publish: a publish moves no
    /// in-flight packet (CLAUDE.md §Jobs), so it cannot be the fix.
    #[test]
    fn a_packet_without_a_withdrawn_terminal_reads_missing_and_advises_no_publish() {
        let read = withdrawal_readback(&withdrawal_read("open", "completed", None));
        assert_eq!(
            read,
            WithdrawalReadback::MissingTerminal { version: Some(7) }
        );
        let why = withdrawal_readback_refusal("8c2f644a", "8c2f644a-full", &Ok(read), 1)
            .expect("a missing terminal refuses");
        assert!(why.contains("gate-run v7"), "{why}");
        assert!(why.contains("no `withdrawn` outcome step"), "{why}");
        assert!(!why.contains("publish"), "{why}");
        assert!(!why.contains("v3"), "{why}");
    }

    /// CLOSED IS THE ONLY PASS, and the verdict step not yet showing what
    /// was written, a read that does not show the steps, and a read that
    /// failed are each UNKNOWN — never a missing terminal.
    #[test]
    fn only_a_closed_read_passes_and_the_rest_stay_unknown() {
        let closed =
            withdrawal_readback(&withdrawal_read("closed", "completed", Some("completed")));
        assert_eq!(closed, WithdrawalReadback::Closed);
        assert_eq!(
            withdrawal_readback_refusal("8c2f644a", "p", &Ok(closed), 3),
            None
        );
        let unread = withdrawal_readback(&withdrawal_read("open", "ready", Some("pending")));
        assert_eq!(unread, WithdrawalReadback::VerdictNotRead);
        let stepless = withdrawal_readback(&json!({"status": "open", "workflow_version": 7}));
        assert_eq!(stepless, WithdrawalReadback::VerdictNotRead);
        for last in [
            Ok(unread),
            Err("jobs api GET /api/jobs/p -> 503 Service Unavailable".to_string()),
        ] {
            let why = withdrawal_readback_refusal("8c2f644a", "p", &last, 30)
                .expect("not a verified close");
            assert!(why.contains("UNKNOWN"), "{why}");
            assert!(!why.contains("terminal"), "{why}");
            assert!(!why.contains("publish"), "{why}");
        }
        let why = withdrawal_readback_refusal(
            "8c2f644a",
            "p",
            &Err("jobs api GET /api/jobs/p -> 503 Service Unavailable".to_string()),
            30,
        )
        .unwrap();
        assert!(
            why.contains("503 Service Unavailable"),
            "keeps the error whole: {why}"
        );
    }

    /// Backlog f5d6460a: the runner can finish between the orphan's
    /// snapshot and its refused withdrawal. Name the verdict actually read.
    #[test]
    fn a_withdrawal_read_with_another_completed_verdict_names_the_record() {
        for status in ["open", "closed"] {
            for word in ["green", "red", "lost", "future-verdict"] {
                let mut job = withdrawal_read(status, "completed", Some("pending"));
                job["steps"][0]["metadata"]["verdict"] = json!(word);
                let read = withdrawal_readback(&job);
                let why = withdrawal_readback_refusal("race", "race-full", &Ok(read), 1)
                    .expect("another completed verdict is not a confirmed withdrawal");
                assert!(why.contains(&format!("completed `{word}`")), "{why}");
                assert!(why.contains("left as written"), "{why}");
                assert!(!why.contains("UNKNOWN"), "{why}");
            }
        }
    }

    /// A BARE RE-GATE OF A PARKED CAR'S BRANCH SAYS IT WILL NOT REFRESH
    /// THE CAR (backlog 539cad85). Cars 179c1859 and 817b1b84 were each
    /// re-gated without `--park-*`, went green, and kept vouching for the
    /// old head — 817b1b84 through seventeen trains. The warning names
    /// the car and the one call that carries the green onto it.
    #[test]
    fn a_bare_regate_of_a_parked_cars_branch_says_the_car_is_not_refreshed() {
        let docked = [carried(None)];
        let w = unrefreshed_car_warning(TWIN_BRANCH, false, &docked)
            .expect("a parked car and no park intent is warned about");
        assert!(w.contains("car d08a6418"), "names the car: {w}");
        assert!(w.contains("NOT refresh"), "says what will not happen: {w}");
        assert!(
            w.contains("boss rerail d08a6418 --finish"),
            "names the call that does: {w}"
        );
        assert!(
            w.contains("cd0c4f7bdadf"),
            "names the head the car still vouches for: {w}"
        );
    }

    /// AND IT KEEPS ITS PROBE (backlog 79a17c7a). `boss rerail --finish`
    /// copies a bare green's receipt, and a bare green states no probe,
    /// so the car keeps the one its first gate stated — car bfb219b4
    /// was then proven FAILING on correct code. Said at launch, beside
    /// the refresh warning, naming the probe and the flags that replace
    /// it; a car with no probe has nothing to keep and says nothing.
    #[test]
    fn a_bare_regate_of_a_parked_car_says_the_car_keeps_its_old_probe() {
        let mut docked = carried(None);
        docked["metadata"]["proof_probe"] =
            json!("git show HEAD:infra/forge/converge.sh | grep -c 'mktemp -p'\necho done");
        let w = unrefreshed_car_warning(TWIN_BRANCH, false, &[docked]).expect("warned");
        assert!(w.contains("keeps its probe"), "{w}");
        assert!(
            w.contains("git show HEAD:infra/forge/converge.sh | grep -c 'mktemp -p'"),
            "names the kept probe by its first line: {w}"
        );
        assert!(
            w.contains("--park-probe"),
            "names the flags that replace it: {w}"
        );
        let bare = unrefreshed_car_warning(TWIN_BRANCH, false, &[carried(None)]).expect("warned");
        assert!(
            !bare.contains("keeps its probe"),
            "no probe, nothing kept: {bare}"
        );
    }

    /// Silent everywhere else. Park intent refreshes a parked car in
    /// place (the auto-park handler's `ParkAction::Refresh`, observed on
    /// car 9972ae75, 2026-09-19); a boarded or spent car is not at the
    /// dock; and another branch's car, or none, has nothing to strand.
    #[test]
    fn the_unrefreshed_car_warning_is_silent_unless_a_parked_car_is_left_behind() {
        let docked = [carried(None)];
        assert_eq!(
            unrefreshed_car_warning(TWIN_BRANCH, true, &docked),
            None,
            "park intent refreshes the car"
        );
        assert_eq!(unrefreshed_car_warning(TWIN_BRANCH, false, &[]), None);
        assert_eq!(
            unrefreshed_car_warning("feat/other", false, &docked),
            None,
            "another branch's car does not answer"
        );
        let aboard = [carried(Some("d72ecdb9"))];
        assert_eq!(
            unrefreshed_car_warning(TWIN_BRANCH, false, &aboard),
            None,
            "a car aboard a train is not at the dock"
        );
        let mut spent = carried(None);
        spent["steps"][1]["status"] = json!("completed");
        assert_eq!(unrefreshed_car_warning(TWIN_BRANCH, false, &[spent]), None);
    }

    #[test]
    fn an_unlanded_branch_proceeds_even_when_forced() {
        assert_eq!(
            landed_guard(
                "feat/new",
                "abc1234",
                None,
                Some("why"),
                &park_full(),
                "--auto"
            ),
            LandedGuard::Proceed
        );
    }

    /// Git decides; the car names. A car that boarded THIS head answers
    /// when git cannot; a car that boarded another head is a reused
    /// branch with new, gateable commits.
    #[test]
    fn landing_reads_git_first_and_the_car_for_the_name() {
        use crate::merged::{How, Verdict};
        let l = landed_by_content();
        assert_eq!(
            l.landed_as.as_deref(),
            Some("car 670087f4 merged as b641f3adcf47 on train 3a476b50")
        );
        assert!(l.how.contains("every file"), "{}", l.how);

        // Ancestry, with no car in the SoR: still a landing, unnamed.
        let anc = landing(&Verdict::Merged(How::Ancestor), &[], "fix/boot", "a56b4a9").unwrap();
        assert_eq!(anc.landed_as, None);

        // Git could not see (stale clone) but the car boarded this head.
        let unknown = Verdict::Unknown("stale".into());
        let by_car = landing(&unknown, &[landed_car()], "fix/boot", "a56b4a9deadbeef").unwrap();
        assert!(by_car.how.contains("exact head"), "{}", by_car.how);

        // New commits on a landed branch's name: not a landing.
        assert!(landing(&Verdict::NotMerged, &[landed_car()], "fix/boot", "0000000").is_none());
        assert!(landing(&unknown, &[], "fix/boot", "a56b4a9").is_none());
    }

    /// Review 6d40afb6 F1: an open gate-run nobody submitted, holding the
    /// intent an earlier launch saved, picked up again by a bare command
    /// while its car waits at the Testing station.
    #[test]
    fn a_bare_resume_may_not_test_a_waiting_car_on_the_packets_saved_intent() {
        let (branch, sha) = ("feat/tested", "0123456789abcdef0123456789abcdef01234567");
        let mut metadata = park_full().metadata_patch().unwrap();
        metadata["branch"] = json!(branch);
        metadata["sha"] = json!(sha);
        let saved = json!({"id": "gate-run", "kind": "gate-run", "status": "open",
            "metadata": metadata, "steps": []});
        assert_eq!(
            reusable_packet(std::slice::from_ref(&saved), branch, sha).as_deref(),
            Some("gate-run"),
            "the bare command picks this packet up"
        );
        assert!(boss_jobs::stranded::park_intent(&saved["metadata"]));

        // What the gate would be handed: every saved key deleted.
        let bare = ParkIntent::default();
        let sent = submitted_park(&bare.metadata_patch().unwrap());
        for key in park_full()
            .metadata_patch()
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
        {
            assert_eq!(sent.get(key), Some(&Value::Null), "{key}");
        }

        let car = |test: &str| {
            [
                json!({"id": "car", "kind": "ship-a-change", "status": "open",
            "metadata": {"branch": branch},
            "steps": [{"id": "t", "spec_slug": "test", "status": test, "sort_order": 9,
                "metadata": {"fulfilled_by": "gate-run"}}]}),
            ]
        };
        let why = unstated_test_refusal(&bare, &car("ready"), branch).expect("refused");
        assert!(why.contains("--park-file"), "{why}");
        // Stated on the command, it is what the gate is handed too.
        let stated = park_full();
        assert_eq!(unstated_test_refusal(&stated, &car("ready"), branch), None);
        let sent = submitted_park(&stated.metadata_patch().unwrap());
        assert!(boss_jobs::stranded::park_intent(&Value::Object(sent)));
        // No car waiting there: gated bare as before.
        assert_eq!(
            unstated_test_refusal(&bare, &car("completed"), branch),
            None
        );
        assert_eq!(unstated_test_refusal(&bare, &[], branch), None);
    }

    #[test]
    fn clearing_stale_intent_nulls_every_park_key() {
        let p = ParkIntent::clear_patch();
        let stamped = park_full().metadata_patch().unwrap();
        for k in stamped.as_object().unwrap().keys() {
            assert!(p[k].is_null(), "{k} must be nulled so the door deletes it");
        }
        // EVERY KEY AN INTENT CAN STAMP, AS A SET — because the two
        // halves of this are one fact living twice (CLAUDE.md §9a) and a
        // re-gate of a landed branch that inherited a stale key would be
        // silent. Exhaustive struct literal on purpose: a new `park_*`
        // field makes this line fail to COMPILE, which is a better pin
        // than the magic `10` that used to stand here and had to be
        // bumped by hand. Combinations the guards forbid are set together
        // deliberately — `metadata_patch` is pure and stamps what is set,
        // so it is the honest source for "every key that CAN be stamped".
        let everything = ParkIntent {
            summary: Some("does a thing. and more.".into()),
            excludes: Some("not that".into()),
            test: Some("ran it".into()),
            verified: Some("seen working".into()),
            backlog_item: Some("7c9e376d".into()),
            partial_item: Some("cf0f5e2d".into()),
            item_waits: true,
            no_item: Some("asked in chat".into()),
            // Stamps NOTHING — `--park-design` is resolved to
            // `backlog_item` at launch and never reaches the gate-run
            // under a key of its own, so there is no key for
            // `clear_patch` to clear either (de6f28d6). It is set here
            // only to keep this literal exhaustive.
            design: Some("0524fc95".into()),
            boards_after: Some("a1b2c3d4".into()),
            also_answers: vec!["5994de6d".into()],
            bundle_leaves: vec!["a4710bb8-0000-4000-8000-000000000002|kept open".into()],
            probe: Some("true".into()),
            expect: Some("x".into()),
            proof_event: Some("a red train".into()),
            waits_on: crate::car::WaitsOnFields {
                on: Some("an event".into()),
                ..Default::default()
            },
        };
        let mut stampable: std::collections::BTreeSet<String> = everything
            .metadata_patch()
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        // This observation is read by the launch door at park time,
        // after the builder's declared intent has been rendered.
        stampable.insert(PARK_PROBE_UNPRODUCED.to_string());
        let cleared: std::collections::BTreeSet<String> =
            p.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            cleared, stampable,
            "clear_patch and metadata_patch must name the same keys, or a re-gate of a \
             landed branch inherits stale intent under the key nobody cleared"
        );
        for k in &cleared {
            assert!(p[k].is_null(), "{k} must be nulled so the door deletes it");
        }
    }

    /// THE CAR CARRIES ITS PROBE (28ac45ab). A complete intent may add
    /// a probe + expect pair; both ride the gate-run under `park_*`
    /// keys so the auto-park handler copies them onto the car.
    ///
    /// The probe here reads the system of record through the reader the
    /// runner puts on the probe's PATH, because that is a probe the
    /// forge host can RUN and can be BELIEVED. It was written with
    /// `kubectl` once (the shape f9304366 measured unrunnable) and with
    /// a bare `curl $BOSS_JOBS_URL` after that — the shape 61085a9e
    /// measured reading a narrower world in silence. Both are refused
    /// below.
    #[test]
    fn a_probe_and_its_expectation_ride_the_park_intent_together() {
        let probe = "boss-sor-read /api/jobs/x | grep -q PARK_PROBE_OK";
        let mut p = park_full();
        p.probe = Some(probe.into());
        p.expect = Some("PARK_PROBE_OK".into());
        assert!(p.require_complete().is_ok());
        let m = p.metadata_patch().unwrap();
        assert_eq!(m[PARK_PROBE], probe);
        assert_eq!(m[PARK_EXPECT], "PARK_PROBE_OK");
        assert!(m.get(PARK_PROOF_EVENT).is_none());
    }

    /// A PARK WITH NO PROOF IS REFUSED AT THE DOOR (backlog 031a3ca9).
    /// Measured 2026-11-08: 65 of 81 landed cars owed a proof carried
    /// neither a probe nor an event, because a complete receipt was all
    /// this check asked for. The same intent through `--park-file` is
    /// the same `ParkIntent`, so one refusal covers both spellings; and
    /// an event-bound car still parks, which is the declared way to say
    /// that nothing mechanical can prove it.
    #[test]
    fn a_park_with_neither_a_probe_nor_a_proof_event_is_refused() {
        let mut bare = park_full();
        bare.probe = None;
        bare.expect = None;
        bare.proof_event = None;
        assert!(
            bare.require_complete().is_ok(),
            "the flags alone are complete; the proof is judged on the car (92a51856)"
        );
        let e = bare
            .require_provable(&[], TWIN_BRANCH)
            .unwrap_err()
            .to_string();
        for named in ["--park-probe", "--park-proof-event", "`proof_event`"] {
            assert!(e.contains(named), "the refusal names {named}: {e}");
        }
        assert_eq!(
            e,
            boss_jobs::car::UNPROVEN_PARK,
            "one text for every park door"
        );
        // The reader is launching a gate: its remedy is this gate's own
        // flags, never a second verb (backlog 6aba2abd).
        assert!(!e.contains("boss park"), "{e}");

        let mut event = bare.clone();
        event.proof_event = Some("event-bound — the next red train".into());
        assert!(
            event.require_provable(&[], TWIN_BRANCH).is_ok(),
            "{:?}",
            event.require_provable(&[], TWIN_BRANCH)
        );

        assert!(
            ParkIntent::default()
                .require_provable(&[], TWIN_BRANCH)
                .is_ok(),
            "a plain gate parks nothing and owes no proof"
        );
    }

    /// A PARK-FLAGGED RE-GATE OF A PROBED CAR NEEDS NO RESTATED PROBE
    /// (backlog 92a51856). CLAUDE.md §Doors names that re-gate as the
    /// repair for a car whose branch moved, and the auto-park handler
    /// judges it on the car it refreshes — while this door judged the
    /// flags alone, and refused a refresh of a car that already carried
    /// its probe unless the probe was typed again. Now both doors ask
    /// `unproven_park` of the same car: the one parked at the dock, or the
    /// one a builder opened. A car with no probe is still refused.
    #[test]
    fn a_park_flagged_regate_of_a_probed_car_needs_no_restated_probe() {
        let mut regate = park_full();
        regate.probe = None;
        regate.expect = None;

        let mut probed = carried(None);
        probed["metadata"]["proof_probe"] = json!("git show HEAD:x | grep -c y");
        probed["metadata"]["proof_expect"] = json!("1");
        assert!(
            regate.require_provable(&[probed], TWIN_BRANCH).is_ok(),
            "the parked car keeps its probe"
        );

        let mut opened = carried(None);
        opened["steps"][0]["status"] = json!("active");
        opened["steps"][1]["status"] = json!("pending");
        opened["metadata"]["proof_event"] = json!("a stalled train");
        assert!(
            regate.require_provable(&[opened], TWIN_BRANCH).is_ok(),
            "the car a builder opened keeps its event"
        );

        let e = regate
            .require_provable(&[carried(None)], TWIN_BRANCH)
            .unwrap_err()
            .to_string();
        assert_eq!(e, boss_jobs::car::UNPROVEN_PARK, "an unprobed car owes one");

        let mut elsewhere = carried(None);
        elsewhere["metadata"]["branch"] = json!("fix/another-branch");
        elsewhere["metadata"]["proof_probe"] = json!("echo ok");
        assert!(
            regate.require_provable(&[elsewhere], TWIN_BRANCH).is_err(),
            "another branch's probe proves nothing here"
        );
    }

    /// THE WAIT RIDES THE PARK, WHOLE (backlog e9b164a1 piece 3). Six
    /// cars on 2026-09-23 had their waits written after the park by
    /// hand, each with `seen` null — a declaration nothing observes,
    /// which silences the starved label for good. So the gate takes the
    /// declaration where every other fact about the car is stated, and
    /// refuses one without its `seen` check, one naming no event, and
    /// one on a car with no probe to say not-yet.
    #[test]
    fn a_declared_wait_rides_the_park_intent_with_its_observer() {
        let mut p = park_full();
        p.probe = Some("boss-sor-read /api/jobs/x | grep -q PARK_PROBE_OK".into());
        p.expect = Some("PARK_PROBE_OK".into());
        p.waits_on = crate::car::WaitsOnFields {
            on: Some("a new Stripe sponsorship charge".into()),
            seen: Some("true".into()),
            owner: Some("world".into()),
            max_wait_hours: Some(336),
            next_check_at: None,
            clean_window: None,
            event: None,
        };
        assert!(p.require_complete().is_ok());
        assert_eq!(
            p.metadata_patch().unwrap()[PARK_WAITS_ON],
            json!({
                "on": "a new Stripe sponsorship charge", "seen": "true",
                "owner": "world", "max_wait_hours": 336,
            })
        );

        let mut unseen = p.clone();
        unseen.waits_on.seen = None;
        let e = unseen.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-waits-on-seen"), "{e}");

        let mut unnamed = p.clone();
        unnamed.waits_on.on = None;
        let e = unnamed.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-waits-on"), "{e}");

        let mut unprobed = p.clone();
        unprobed.probe = None;
        unprobed.expect = None;
        let e = unprobed.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-probe"), "{e}");

        let bad_owner = crate::car::WaitsOnFields {
            owner: Some("David opens it".into()),
            ..p.waits_on.clone()
        };
        let mut prose_owner = p.clone();
        prose_owner.waits_on = bad_owner;
        assert!(prose_owner.require_complete().is_err());

        // A wait alone is park intent, and clearing a landed branch
        // clears it too (the exhaustive check above holds the keys).
        let only = ParkIntent {
            waits_on: p.waits_on.clone(),
            ..Default::default()
        };
        assert!(!only.is_empty());
    }

    /// WHERE A PROBE RUNS (f9304366). A recorded probe runs on the
    /// forge host, not on the pod that wrote it. The measured shape —
    /// both cars of the auto-proof loop's first live run — is refused
    /// at gate time, on the builder's terminal, naming the tool, the
    /// host, and the two ways out.
    #[test]
    fn a_probe_needing_a_tool_the_forge_lacks_is_refused_at_gate_time() {
        let mut p = park_full();
        p.probe = Some(
            "kubectl -n boss-dev exec deploy/boss-conductor -- /usr/local/bin/boss gate --help \
             2>&1 | grep -q x && echo OK"
                .into(),
        );
        p.expect = Some("OK".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("kubectl"), "{e}");
        assert!(e.contains("FORGE HOST"), "{e}");
        // It names a road that is open. It used to say `prove it by hand`,
        // which the hand door refuses to everyone (backlog 5e88f096).
        assert!(e.contains(boss_jobs::car_qualification::PROOF_ROADS), "{e}");
        assert!(!e.contains("by hand"), "{e}");
        assert!(e.contains("host-absent-tools.txt"), "{e}");
    }

    /// The check reads COMMAND POSITION, not the whole line: a probe
    /// that merely greps for the word runs fine on the forge and is not
    /// refused. A refusal a builder cannot act on is worse than the
    /// arrival failure it replaces.
    #[test]
    fn a_probe_that_only_mentions_an_absent_tool_is_allowed() {
        let mut p = park_full();
        p.probe = Some("boss-sor-read /api/estate/nodes | grep -c kubectl".into());
        p.expect = Some("1".into());
        assert!(p.require_complete().is_ok(), "{:?}", p.require_complete());
    }

    /// `boss` joined the absent list on 2026-09-09, and the risk it
    /// brings is that the forge's checkout LIVES at /home/david/boss —
    /// so nearly every honest probe names that path as an ARGUMENT.
    /// Command position is what keeps those legal; if this ever
    /// regresses, the refusal lands on almost every probe anyone
    /// writes, which is far worse than the arrival failure it exists
    /// to prevent.
    #[test]
    fn the_forge_checkout_path_is_an_argument_not_a_command() {
        for probe in [
            "grep -m1 -o \"one run in twenty-five\" /home/david/boss/crates/core/boss-jobs/tests/station_boot_log.rs",
            "grep -c '^COPY infra/estate' /home/david/boss/infra/oss-quickstart/Dockerfile",
            "test -f /home/david/boss/infra/forge/checkout-lock.sh && echo claim-ok",
            "/home/david/boss/infra/lint/a-boot-check-cannot-fail-the-boot.sh",
        ] {
            assert_eq!(
                probe_needs_absent_tool(probe),
                None,
                "the checkout path is not an invocation: {probe}"
            );
        }
    }

    /// And an invocation of a listed tool is still caught in every
    /// position the shell would run it from — pinned on `kubectl`, the
    /// tool still measured absent (f9304366). Until 2026-09-18 this ran
    /// on `boss`, which left the list that day.
    #[test]
    fn invoking_an_absent_tool_on_the_forge_is_refused() {
        for probe in [
            "kubectl -n boss get deploy boss-jobs",
            "cd /home/david/boss && kubectl get pods -A",
            "echo x $(kubectl get nodes)",
        ] {
            assert_eq!(
                probe_needs_absent_tool(probe),
                Some("kubectl"),
                "the forge has no kubectl: {probe}"
            );
        }
    }

    /// THE CLI IS ON THE FORGE (H8 car 1, 9f00a805; proven by car
    /// 9ec955c3's probe; `boss` retired from the list under 8a1fcd22).
    /// A park intent whose probe shells to a `boss` verb is complete —
    /// which is what every later H8 car, a shell twin retiring one verb
    /// at a time, needs to be able to record.
    #[test]
    fn a_probe_that_shells_to_the_cli_is_accepted_at_gate_time() {
        let mut p = park_full();
        p.probe = Some(
            "cli=/usr/local/bin/boss; test -x \"$cli\" || exit 75; \"$cli\" --version \
             >/dev/null 2>&1 && echo cli:ok"
                .into(),
        );
        p.expect = Some("cli:ok".into());
        assert!(p.require_complete().is_ok(), "{:?}", p.require_complete());
    }

    /// A PROBE PROVES, IT DOES NOT ACT. With the CLI reachable, the one
    /// thing that would let a probe WRITE is an actor, and the probe's
    /// env carries none — so a probe text that assigns one is refused
    /// here, naming the variable and the rule.
    #[test]
    fn a_probe_that_names_an_actor_is_refused_at_gate_time() {
        let mut p = park_full();
        p.probe = Some("BOSS_ACTOR=emp-david boss job close 1234 && echo closed".into());
        p.expect = Some("closed".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("BOSS_ACTOR"), "{e}");
        assert!(e.contains("does not act"), "{e}");
        assert!(e.contains("host-absent-tools.txt"), "{e}");
    }

    /// A PROBE MUST ANSWER THE SAME FOR EVERY READER (backlog 371b0443).
    /// Car f4cdf451's probe, verbatim, and the other two sections the
    /// item names: each is refused at park time with the reason (whose
    /// queue it reads, and who the forge is) and the actor-independent
    /// shape to write instead. The tree read that replaced it by hand
    /// is complete.
    #[test]
    fn a_park_probe_that_reads_the_callers_own_queue_is_refused() {
        for (probe, marker) in [
            (
                "boss orient | grep -A3 'MY WORK' | grep -c \"urgent first, then oldest\"",
                "MY WORK",
            ),
            ("boss orient | grep -c 'NEEDS YOU — nothing'", "NEEDS YOU"),
            ("boss dispatch --next --dry | grep -c ready", "--next"),
        ] {
            let mut p = park_full();
            p.probe = Some(probe.into());
            p.expect = Some("1".into());
            let e = p.require_complete().unwrap_err().to_string();
            assert!(e.contains(marker), "{probe}: {e}");
            assert!(e.contains("WHO RUNS IT"), "{probe}: {e}");
            assert!(e.contains("NO actor"), "{probe}: {e}");
            assert!(e.contains("git show HEAD:"), "{probe}: {e}");
            assert!(e.contains("a section every actor sees"), "{probe}: {e}");
            assert!(
                e.contains(boss_jobs::probe::CALLERS_OWN_QUEUE_RULE),
                "{probe}: {e}"
            );
        }
        let mut p = park_full();
        p.probe = Some(
            "git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'urgent \
             first, then oldest'"
                .into(),
        );
        p.expect = Some("1".into());
        assert!(p.require_complete().is_ok(), "{:?}", p.require_complete());

        // The tree read BESIDE an unrelated record read is the shape a
        // car editing MY WORK wants, and it used to be refused with no
        // override (backlog 5c7ff14f): the marker and the read were
        // matched anywhere in the text, never in one pipeline.
        let mut beside = park_full();
        beside.probe = Some(
            "git show HEAD:crates/orchestrators/boss-cli/src/orient.rs | grep -c 'MY WORK —'\n\
             boss-sor-read /api/jobs/x | jq -r '.status'"
                .into(),
        );
        beside.expect = Some("1".into());
        assert!(
            beside.require_complete().is_ok(),
            "{:?}",
            beside.require_complete()
        );

        // The forge runs a declared wait's `seen` check as nobody as
        // well, so one that reads the caller's own queue is refused at
        // park time like the probe it rides beside (backlog 5c7ff14f, N2).
        let mut seen = park_full();
        seen.probe = Some("boss-sor-read /api/jobs/x | grep -q PARK_PROBE_OK".into());
        seen.expect = Some("PARK_PROBE_OK".into());
        seen.waits_on = crate::car::WaitsOnFields {
            on: Some("a step lands in the queue".into()),
            seen: Some("boss orient | grep -A3 'MY WORK' | grep -q ready".into()),
            ..Default::default()
        };
        let e = seen.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-waits-on"), "{e}");
        assert!(e.contains("MY WORK"), "{e}");
    }

    /// A TREE READ CANNOT PROVE A PRODUCTION CLAIM (backlog 490acf06).
    /// A park whose verified names an endpoint answer or a latency in ms
    /// or seconds, over a probe that only runs `git show` and filters,
    /// is refused at the one moment re-parking is free, naming the words
    /// it found and both honest shapes: observe it through the reader
    /// with the bound asserted inside, or say the source claim the probe
    /// actually reads. The same probe under a source claim, and an
    /// observing probe under the production claim, both park.
    #[test]
    fn a_park_whose_tree_probe_cannot_see_its_production_claim_is_refused() {
        let tree = "git show HEAD:crates/core/boss-events/src/history_snapshot.rs | \
                    grep -c 'sqlx::query_scalar(RELEVANT_COUNT_SQL)'";
        for (verified, words) in [
            (
                "GET /api/stations/flow with the default basis answers in seconds.",
                "/api/stations/flow",
            ),
            ("Station-flow reads come back under 20 s.", "20 s"),
            ("The regions read answers in 790 ms.", "790 ms"),
        ] {
            let mut p = park_full();
            p.verified = Some(verified.into());
            p.probe = Some(tree.into());
            p.expect = Some("1".into());
            let e = p.require_complete().unwrap_err().to_string();
            assert!(e.contains(words), "{verified}: {e}");
            assert!(e.contains("only the converged tree"), "{verified}: {e}");
            assert!(e.contains("boss-sor-read"), "{verified}: {e}");
            assert!(e.contains("INSIDE the probe"), "{verified}: {e}");
            assert!(e.contains("SAY WHAT THE PROBE READS"), "{verified}: {e}");
            assert!(
                e.contains(boss_jobs::probe::PRODUCTION_CLAIM_RULE),
                "{verified}: {e}"
            );
        }
        let mut source = park_full();
        source.verified = Some("history_snapshot.rs counts the relevant set first.".into());
        source.probe = Some(tree.into());
        source.expect = Some("1".into());
        assert!(
            source.require_complete().is_ok(),
            "{:?}",
            source.require_complete()
        );
        let mut observed = park_full();
        observed.verified = Some("GET /api/stations/flow answers in 20 s.".into());
        observed.probe = Some(
            "boss-sor-read /api/stations/flow | jq -e '.stations | length > 0' >/dev/null \
             && echo flow:ok"
                .into(),
        );
        observed.expect = Some("flow:ok".into());
        assert!(
            observed.require_complete().is_ok(),
            "{:?}",
            observed.require_complete()
        );
    }

    /// A RECORDED PROBE DOES NOT `cd` (backlog 4bb6797c). The measured
    /// probe, verbatim in shape: two cars on 2026-09-22 recorded it,
    /// both claims were true in the converged tree, and both read
    /// TROUBLED in the shed because the forge has no `/work/boss`. The
    /// door that refuses a tool the forge lacks refuses this too, at the
    /// same moment, and names what to write instead.
    #[test]
    fn a_probe_that_changes_directory_is_refused_at_gate_time() {
        let mut p = park_full();
        p.probe = Some(
            "cd /work/boss && git show HEAD:apps/web/src/it/yard.ts | grep -q 'repair in \
             flight' && echo garage:ok"
                .into(),
        );
        p.expect = Some("garage:ok".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("`cd`"), "{e}");
        assert!(e.contains("converged checkout"), "{e}");
        assert!(e.contains("git show HEAD:"), "{e}");
        assert!(e.contains("host-absent-tools.txt"), "{e}");

        // The same probe without the move is the shape every briefed
        // builder already wrote, and it is complete.
        p.probe = Some(
            "git show HEAD:apps/web/src/it/yard.ts | grep -q 'repair in flight' && echo \
             garage:ok"
                .into(),
        );
        assert!(p.require_complete().is_ok(), "{:?}", p.require_complete());
    }

    /// A PROBE READS THE SYSTEM OF RECORD AS A NAMED READER (61085a9e).
    /// The probe env carries no identity header, so a hand-rolled
    /// `curl $BOSS_JOBS_URL/...` reads as `operator:unidentified` and
    /// policy answers a NARROWER WORLD silently. Measured 2026-09-10,
    /// one backend, one commit: `?kind=ship-a-change&status=open` was
    /// 21 rows for the operator and 0 unidentified; `/api/yard/status`
    /// came back trains/dock/recent/dock_depth all zero — a confident,
    /// well-formed, completely idle yard.
    ///
    /// A presence assertion then fails for the wrong reason, which is
    /// recoverable. An ABSENCE assertion PASSES FALSELY, which is a
    /// recorded proof of nothing. Refused here, at the builder's
    /// terminal, not hours later as an exit code on a car.
    #[test]
    fn a_probe_that_reads_the_sor_unidentified_is_refused_at_gate_time() {
        // Every spelling the measured instances used: the env var, the
        // in-cluster service DNS, the LAN address and port, and a bare
        // `/api/` path through the gateway.
        for probe in [
            "curl -fsS $BOSS_JOBS_URL/api/jobs?kind=pr-train&status=open | grep -q b9302f90",
            "curl -sf http://boss-jobs-internal.boss.svc.cluster.local:7900/api/yard/status | grep -q trains",
            "curl -fsS http://10.20.0.34:7900/api/jobs/health | grep -q ok",
            "python3 -c \"import urllib.request,os; print(urllib.request.urlopen(os.environ['BOSS_JOBS_URL']+'/api/yard/status').read())\" | grep -q trains",
            "wget -qO- $BOSS_JOBS_URL/api/stations/loading-dock/queue | grep -q x",
        ] {
            assert!(
                probe_reads_the_sor_unidentified(probe).is_some(),
                "an unidentified read of the system of record: {probe}"
            );
            let mut p = park_full();
            p.probe = Some(probe.into());
            p.expect = Some("x".into());
            let e = p.require_complete().unwrap_err().to_string();
            assert!(e.contains(SOR_READER), "{e}");
            assert!(e.contains("unidentified"), "{e}");
            assert!(e.contains("BOSS_SOR_USER"), "{e}");
        }
    }

    /// A PROBE COMPARES EPOCHS, NEVER ISO STRINGS WITH MIXED OFFSETS
    /// (c0ac92b8). Car 746a1fac's probe compared `git log --format=%cI`
    /// — a -07:00 committer date — against UTC audit timestamps as
    /// strings and answered FAILED for a not-yet; with the offsets the
    /// other way it answers PASS for nothing. Refused here, naming the
    /// token, the evidence, and the epoch rewrite with its empty guard
    /// — the same text `boss prove` says, from the one definition.
    #[test]
    fn a_probe_that_reads_a_git_date_with_an_offset_is_refused_at_gate_time() {
        let mut p = park_full();
        p.probe = Some(
            "since=$(git log -1 --format=%cI HEAD); last=$(boss-sor-read /api/audit | jq -r '.data[0].at'); \
             [ \"$last\" \\> \"$since\" ] && echo retire:after-landing"
                .into(),
        );
        p.expect = Some("retire:after-landing".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("`%cI`"), "names the token: {e}");
        assert!(e.contains("--format=%ct"), "names the epoch format: {e}");
        assert!(
            e.contains("date -u -d"),
            "names the other side's epoch: {e}"
        );
        assert!(e.contains("midnight"), "names the empty-case hazard: {e}");
        assert!(e.contains("not the compare"), "says what it refuses: {e}");
        assert!(
            e.contains(boss_jobs::probe::GIT_TIME_STRING_EVIDENCE),
            "quotes the one evidence text: {e}"
        );
        // The rewrite it names is admitted.
        p.probe = Some(
            "since=$BOSS_CAR_CONVERGED_AT; last=$(boss-sor-read /api/audit | jq -r '.data[0].at // empty'); \
             [ -n \"$last\" ] || { echo 'not yet: no retire'; exit 75; }; \
             [ \"$(date -u -d \"$last\" +%s)\" -gt \"$since\" ] && echo retire:after-landing"
                .into(),
        );
        p.require_complete().expect("epochs compare");
    }

    /// ONE FACT PER CALLER PER PROCESS, REFUSED WHERE THE PROBE IS TYPED
    /// (backlog 5605c2b5). It was a warning here (ce72aea9) because the
    /// text of an absence claim and of a presence claim is the same text;
    /// all ten false proofs measured were parked past that warning, and
    /// the unattended door now refuses the shape outright (d3312446), so
    /// a car parked with it could never be proven by the machine anyway.
    /// Re-parking is free; a landed car is not.
    #[test]
    fn a_park_probe_that_clears_a_caller_from_the_gate_log_alone_is_refused() {
        // Car f636c71b's first window read, as gate-run 6715ffbd admitted
        // it at this door without a word (backlog ce72aea9).
        let log = r#"bad=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --argjson cut "$cut" '
  def epoch: sub("\\.[0-9]+"; "") | fromdateiso8601;
  if (.log_error == null) and ((.log.dirty | type) == "array") then
    [ .log.dirty[] | select(.kind == "machine_gate.would_refuse")
      | select(.payload.key.user == "automation:discover-admission-source")
      | select((.at | epoch) > $cut) ] | length
  else empty end')
case ${bad:-empty} in empty|*[!0-9]*) echo 'not yet: the machine-gate window could not be read'; exit 75;; esac
if [ "$bad" -gt 0 ]; then echo "FAILED: $bad would-refuse fact(s)"; exit 1; fi
"#;
        let mut p = park_full();
        p.probe = Some(log.into());
        p.expect = Some("claim:ok".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(
            e.starts_with("--park-probe CLEARS A CALLER FROM THE GATE LOG ALONE"),
            "{e}"
        );
        assert!(
            e.contains("machine_gate.would_refuse"),
            "names the kind: {e}"
        );
        assert!(
            e.contains(boss_jobs::probe::GATE_LOG_ALONE_EVIDENCE),
            "quotes the one evidence text, which carries the live reading: {e}"
        );
        // A PRESENCE claim has a way through, and an event is not it: the
        // worker that judges one cannot read the log (backlog 97170a36).
        assert!(e.contains("it is still a probe"), "{e}");
        assert!(e.contains("--park-proof-event is no way round"), "{e}");
        assert!(!e.contains("--qualify"), "{e}");
        // The rule the predicate is the unattended door's own.
        assert!(e.contains(boss_jobs::probe::GATE_LOG_ALONE_RULE), "{e}");
        // The probe the same-head re-gate (ac6706d3) carried — the live
        // tally's rows read under the log — is admitted in silence.
        let mut fixed = park_full();
        fixed.probe = Some(format!(
            "{log}{}",
            r#"live=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --argjson cut "$cut" '
  def epoch: sub("\\.[0-9]+"; "") | fromdateiso8601;
  ([ .live[]? | select(.service == "jobs") ] | first) as $j
  | if $j == null or $j.error != null or (($j.snapshot.rows | type) != "array") or $j.snapshot.overflow != 0 or $j.snapshot.mode == "off" or ($j.snapshot.recording_since | epoch) > $cut then "unreadable"
    else ([ $j.snapshot.rows[] | select(.user == "automation:discover-admission-source" and .presented == "none") | select((.last_seen | epoch) > $cut) ] | length | tostring) end')
case ${live:-empty} in unreadable|empty|*[!0-9]*) echo 'not yet: the live tally could not be read whole'; exit 75;; esac
if [ "$live" -gt 0 ]; then echo "FAILED: $live row(s)"; exit 1; fi
"#
        ));
        fixed.expect = Some("claim:ok".into());
        assert!(
            fixed.require_complete().is_ok(),
            "{:?}",
            fixed.require_complete()
        );
        assert!(
            fixed.probe_warnings().is_empty(),
            "{:?}",
            fixed.probe_warnings()
        );
        // The live rows ALONE, without the start of the tally compared
        // with the cut (backlog 002f5f31), are refused too, and named as
        // what they are — no log was read, so none is blamed.
        let mut live_only = park_full();
        live_only.probe = Some(
            r#"live=$(boss-sor-read "/api/events/gate-window?gate=machine-gate&hours=$hours" | jq -r --argjson cut "$cut" '([ .live[]? | select(.service == "jobs") ] | first) as $j | if $j == null or $j.snapshot.overflow != 0 or $j.snapshot.mode == "off" then "unreadable" else ([ $j.snapshot.rows[] | select(.user == "automation:discover-admission-source" and .presented == "none") ] | length | tostring) end')
case ${live:-empty} in unreadable|empty|*[!0-9]*) echo 'not yet: the live tally could not be read whole'; exit 75;; esac
"#
            .into(),
        );
        live_only.expect = Some("claim:ok".into());
        let e = live_only.require_complete().unwrap_err().to_string();
        assert!(
            e.starts_with(&format!(
                "--park-probe {}",
                boss_jobs::probe::gate_log_alone_heading(boss_jobs::probe::LIVE_ROWS_ALONE)
            )),
            "{e}"
        );
        assert!(!e.contains("`.log.dirty`"), "{e}");
        assert!(e.contains(boss_jobs::probe::GATE_LOG_ALONE_RULE), "{e}");
    }

    /// A PROBE THAT PINS BYTES IS REFUSED AT PARK (backlog 2770eba8):
    /// car 1ef711ce pinned 55 blob ids, answered not-yet at its own
    /// rerailed head, and would answer FAILING on correct code after the
    /// squash. The behavioural probe beside it is admitted.
    #[test]
    fn a_park_probe_that_pins_a_blob_id_is_refused() {
        let mut p = park_full();
        p.probe = Some(
            "b=$(git rev-parse 'HEAD:Cargo.lock') || exit 75; \
             [ \"$b\" = 1383df753778f96d04a1bde6fec53f1abbb01455 ] && echo pinned"
                .into(),
        );
        p.expect = Some("pinned".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.starts_with("--park-probe PINS A FILE'S BYTES"), "{e}");
        assert!(
            e.contains("git rev-parse <ref>:<path>"),
            "names the read: {e}"
        );
        assert!(e.contains(boss_jobs::probe::PINNED_BYTES_EVIDENCE), "{e}");
        assert!(e.contains(boss_jobs::probe::PINNED_BYTES_RULE), "{e}");
        p.probe = Some(
            "n=$(git show HEAD:crates/core/boss-jobs/src/probe.rs | grep -c '^pub fn pins_file_bytes(') \
             ; [ \"$n\" = 1 ] && echo pinned"
                .into(),
        );
        assert!(p.require_complete().is_ok(), "{:?}", p.require_complete());
    }

    /// THE SHAPE THAT COULD NOT PASS, NAMED AT THE DOOR THAT ADMITTED IT
    /// (backlog 4fccc595). Car a0ab90a5's probe was parked through this
    /// flag and then run, unattended, on the forge for 18 hours. It is
    /// not REFUSED — it fails closed, and the detector is a coarse text
    /// scan — but a builder typing it hears about it here, which is the
    /// only place a warning about probe text has a reader.
    #[test]
    fn a_park_probe_that_asserts_its_own_negation_is_warned_about_not_refused() {
        let mut p = park_full();
        p.probe = Some(
            "boss-sor-read /api/workflows/x | jq -e 'if (.category==\"platform\") \
             then empty else error(\"no\") end' || exit 1"
                .into(),
        );
        p.expect = Some("claim:ok".into());
        assert!(
            p.require_complete().is_ok(),
            "a warning must not become a refusal: {:?}",
            p.require_complete()
        );
        let said = p.probe_warnings().join("\n");
        assert!(said.contains("jq -e"), "{said}");
        assert!(said.contains("empty"), "{said}");
        assert!(
            said.contains("|| exit 1"),
            "both findings are said, not just the first: {said}"
        );
        // And a probe with neither shape says nothing at all. A door that
        // warns on every probe is a door nobody reads.
        let mut clean = park_full();
        clean.probe = Some("boss-sor-read /api/workflows/x | grep -q claim:ok".into());
        clean.expect = Some("claim:ok".into());
        assert!(
            clean.probe_warnings().is_empty(),
            "{:?}",
            clean.probe_warnings()
        );
        assert!(
            park_full().probe_warnings().is_empty(),
            "no probe, no warning"
        );
    }

    /// A LAUNCH WARNING SAYS IT IS NOT A REFUSAL IN ITS FIRST WORDS
    /// (backlog 39fd6363). Run bfeec18c read a capitalised probe advisory,
    /// printed before the launch line, as a refusal and launched again
    /// while the first launch was still running — a second gate-run for
    /// the same head one second later. Every warning `boss gate` prints
    /// about the park intent leads with the same plain words.
    #[test]
    fn every_park_warning_leads_with_launching_anyway() {
        let mut p = park_full();
        p.probe = Some("boss-sor-read /api/jobs/x | jq -e .ok || exit 75".into());
        p.expect = Some("3".into());
        let probe = p.probe_warnings();
        assert!(!probe.is_empty(), "the bare || exit is still said");
        let expect = p.expect_warning().expect("a bare number is still said");
        let tip = |_: &str| Some("// zoomBoxOf\n".to_string());
        p.probe = Some(
            "c=$(git show HEAD:a.ts | grep -c zoomBoxOf || true); [ \"$c\" -eq 0 ] && echo gone:ok"
                .into(),
        );
        let tree = p.tree_warnings("abc1234", tip);
        assert!(!tree.is_empty(), "the comment-only grep is still said");
        for w in probe.iter().chain(tree.iter()).chain([&expect]) {
            assert!(w.starts_with(LAUNCH_WARNING_LEAD), "{w}");
            assert!(!w.contains("boss prove:"), "one speaker per line: {w}");
        }
        assert_eq!(
            LAUNCH_WARNING_LEAD,
            "boss gate: WARNING (launching anyway): "
        );
        // And the verb prints exactly these, not the unled text.
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let body = &src[start..];
        assert!(body.contains("if let Some(w) = park.expect_warning() {"));
        assert!(
            !body[..body.find("\nasync fn wait_for_verdict(").unwrap()]
                .contains(".and_then(crate::prove::bare_number_warning)")
        );
    }

    /// A SECOND LAUNCH FOR ONE HEAD ATTACHES, IT DOES NOT FILE (backlog
    /// 39fd6363). Gate-runs 6f84f4f2 (09:32:29.25Z) and 2c0cc70a
    /// (09:32:30.18Z) were filed for one branch@sha because reuse was
    /// decided off a read taken before the other launch's POST, hundreds
    /// of lines and several round trips earlier. The open list is read
    /// again immediately before the POST, so a launch that filed in the
    /// meantime is found and followed — the measured pair, 0.93 s apart,
    /// falls inside that window.
    #[test]
    fn a_launch_rereads_the_open_runs_immediately_before_filing() {
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let end = start
            + src[start..]
                .find("\nasync fn wait_for_verdict(")
                .expect("the fn after run");
        let body = &src[start..end];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in fn run"))
        };
        let admitted = at("let queued = match admission(");
        let reread = at("reusable_packet(&filed_meanwhile, branch, &sha)");
        let post = at("file_gate_packet(&http, body)");
        assert!(at("reservation::capability(&http).await?") < post);
        assert!(
            admitted < reread,
            "the re-read is the last read before filing"
        );
        assert!(reread < post, "the re-read precedes the POST");
        let line = second_launch_line("6f84f4f2-aaaa", "fix/x", "4123437a0738");
        assert!(line.contains("6f84f4f2-aaaa"), "{line}");
        assert!(line.contains("fix/x@4123437a0738"), "{line}");
        assert!(line.contains("not filing a second"), "{line}");
        assert!(line.contains("boss gate 6f84f4f2-aaaa --wait"), "{line}");
    }

    #[test]
    fn a_stale_filing_refuses_dropped_flags_with_its_settle_or_withdraw_door() {
        let row = json!({"status": "open", "opened_at": "2000-01-01T00:00:00Z",
            "metadata": {gate_admission::FILING_PENDING: true}});
        let error = gate_attachment_refusal("gate-one", &["--rebase"], None, &row).unwrap();
        for want in [
            "--rebase",
            "settle",
            "boss gate --withdraw gate-one --reason",
        ] {
            assert!(error.contains(want), "{error}");
        }
        assert!(!error.contains("--wait"), "{error}");
        let bare = gate_attachment_refusal("gate-one", &[], None, &row).unwrap();
        assert!(bare.contains("still owns this head"), "{bare}");
    }

    #[test]
    fn a_stale_filing_requires_an_expired_readable_stamp_and_no_protected_outcome() {
        use UnsubmittedFiling::{Expired, Pending, Unknown};
        use boss_jobs::gate_reservation as model;

        let expires_at = at("2026-12-24T10:05:00Z");
        let expired_at = expires_at + chrono::Duration::seconds(1);
        let filed = json!({"status": "open", "opened_at": "2026-12-24T10:00:00Z",
            "metadata": {gate_admission::FILING_PENDING: true}});
        assert_eq!(unsubmitted_filing(&filed, expires_at), Some(Pending));
        assert_eq!(unsubmitted_filing(&filed, expired_at), Some(Expired));

        let mut renewed = filed.clone();
        renewed["metadata"][model::KEY] = json!({
            "contract_version": 1, "generation": "42863f60-c100-461c-aca7-c77d55dbb75b",
            "queued_at": "2026-12-24T10:00:00Z", "heartbeat_at": "2026-12-24T10:05:00Z",
            "consumed": false,
        });
        assert_eq!(unsubmitted_filing(&renewed, expired_at), Some(Pending));
        assert_eq!(
            unsubmitted_filing(&renewed, at("2026-12-24T10:10:00Z")),
            Some(Pending)
        );
        assert_eq!(
            unsubmitted_filing(&renewed, at("2026-12-24T10:10:01Z")),
            Some(Expired)
        );
        renewed["metadata"][model::KEY]["consumed"] = json!(true);
        assert_eq!(unsubmitted_filing(&renewed, expired_at), None);
        renewed["metadata"][model::KEY] = Value::Null;
        assert_eq!(unsubmitted_filing(&renewed, expired_at), Some(Unknown));

        let mut missing = filed.clone();
        missing.as_object_mut().unwrap().remove("opened_at");
        assert_eq!(unsubmitted_filing(&missing, expired_at), Some(Unknown));
        for key in [
            model::SUBMISSION,
            model::INTENT,
            model::OBSERVATION,
            LAUNCHED_AT,
        ] {
            let mut protected = filed.clone();
            protected["metadata"][key] = Value::Null;
            assert_eq!(unsubmitted_filing(&protected, expired_at), None, "{key}");
        }
        let mut terminal = filed.clone();
        terminal["steps"] = json!([{ "spec_slug": "record-verdict", "status": "completed",
            "metadata": { "verdict": "lost" } }]);
        assert_eq!(unsubmitted_filing(&terminal, expired_at), None);
        terminal["steps"] = json!([]);
        terminal["status"] = json!("closed");
        assert_eq!(unsubmitted_filing(&terminal, expired_at), None);
    }

    #[test]
    fn gate_attachment_names_every_launch_flag_it_cannot_carry() {
        let flags = ["--park-*", "--hold", "--force-regate", "--mode"];
        let error = gate_attachment_refusal("gate-one", &flags, None, &json!({}));
        let error = error.unwrap();
        for flag in flags {
            assert!(error.contains(flag), "{error}");
        }
        assert!(error.contains("boss gate gate-one --wait"), "{error}");
        assert!(gate_attachment_refusal("gate-one", &[], None, &json!({})).is_none());
        let accepted = json!({"metadata": {"gate_submission": {"intent": {"mode":"auto"}}}});
        assert!(gate_attachment_refusal("gate-one", &[], Some("auto"), &accepted).is_none());
        assert!(
            gate_attachment_refusal("gate-one", &[], Some("full"), &accepted)
                .unwrap()
                .contains("--mode")
        );
    }

    #[test]
    fn only_the_typed_gate_admission_conflict_can_supply_an_attachment() {
        use reqwest::StatusCode;

        let winner = "51d012dd-d1f7-4c85-8ca6-0c1db52dc999";
        let typed = json!({"code": gate_admission::CONFLICT_CODE, "packet": winner}).to_string();
        assert_eq!(
            occupied_gate_packet(StatusCode::CONFLICT, typed.as_bytes())
                .unwrap()
                .as_deref(),
            Some(winner)
        );
        assert!(
            occupied_gate_packet(StatusCode::FORBIDDEN, typed.as_bytes())
                .unwrap()
                .is_none()
        );
        assert!(
            occupied_gate_packet(StatusCode::CONFLICT, br#"{"code":"different-conflict"}"#)
                .unwrap()
                .is_none()
        );
        let malformed =
            json!({"code": gate_admission::CONFLICT_CODE, "packet": "prefix"}).to_string();
        assert!(occupied_gate_packet(StatusCode::CONFLICT, malformed.as_bytes()).is_err());
    }

    #[test]
    fn incomplete_park_wait_is_refused_at_serialization() {
        let mut park = park_full();
        park.waits_on.on = Some(" ".into());
        let error = park.metadata_patch().unwrap_err();
        assert!(format!("{error:#}").contains("--on names nothing"));
    }

    /// A REMOVAL PROBE DEFEATED BY THE CAR'S OWN COMMENT, said at the
    /// door where it is typed (backlog 8ac42ee5). The warning names the
    /// file, the tip it read, and the comment line that answered, and it
    /// stays a warning: the intent is still complete.
    #[test]
    fn a_park_probe_answered_only_by_a_comment_at_the_tip_is_warned_about() {
        let mut p = park_full();
        p.probe = Some(
            "c=$(git show HEAD:src/region.ts | grep -c zoomBoxOf || true)\n\
             [ \"$c\" -eq 0 ] && echo camera-gone:ok"
                .into(),
        );
        p.expect = Some("camera-gone:ok".into());
        assert!(p.require_complete().is_ok());
        let tip = |path: &str| {
            (path == "src/region.ts")
                .then(|| "export const a = 1;\n// the camera (zoomBoxOf) is gone\n".to_string())
        };
        let said = p.tree_warnings("abc1234", tip).join("\n");
        assert!(
            said.starts_with("boss gate: WARNING (launching anyway): --park-probe"),
            "{said}"
        );
        assert!(said.contains("src/region.ts at abc1234"), "{said}");
        assert!(
            said.contains("src/region.ts:2: // the camera (zoomBoxOf) is gone"),
            "{said}"
        );

        // The same probe over a tip where the name is still CODE says
        // nothing: that is a real not-yet, and the rehearsal says so.
        let code = |_: &str| Some("export function zoomBoxOf() {}\n".to_string());
        assert!(p.tree_warnings("abc1234", code).is_empty());
        assert!(
            park_full().tree_warnings("abc1234", tip).is_empty(),
            "no probe"
        );
    }

    /// THE NUMBER THAT WAS `null`, named at the door that admitted it
    /// (backlog 0df3af1c). Three probes parked through this flag compared
    /// a `jq -r` number with `-lt` and nothing between the JSON and `[`;
    /// each read `null`, each wrote `integer expression expected` to a
    /// stderr nobody reads, and each car sat unproven until an operator
    /// rewrote it. Warned, not refused, like the two shapes before it:
    /// `[` exits 2 on the string, so the shape fails closed.
    #[test]
    fn a_park_probe_that_compares_an_unguarded_number_is_warned_about_not_refused() {
        let mut p = park_full();
        p.probe = Some(
            "b=$(boss-sor-read /api/jobs?kind=x | jq -r '[.data[] | .m] | first | .build_s'); \
             if [ \"${b:-9999}\" -lt 200 ]; then echo warm:ok; else exit 75; fi"
                .into(),
        );
        p.expect = Some("warm:ok".into());
        assert!(
            p.require_complete().is_ok(),
            "a warning must not become a refusal: {:?}",
            p.require_complete()
        );
        let said = p.probe_warnings().join("\n");
        assert!(said.contains("$b"), "names the variable to guard: {said}");
        assert!(
            said.contains("integer expression expected"),
            "says what happens: {said}"
        );
        assert!(said.contains("// empty"), "shows the jq-side guard: {said}");
        assert!(
            said.contains("*[!0-9]*"),
            "shows the shell-side guard: {said}"
        );
        assert!(
            said.contains("${b:-"),
            "says why the default is not a guard: {said}"
        );
        // The same probe with either idiomatic guard says nothing.
        let mut guarded = park_full();
        guarded.probe = Some(
            "b=$(boss-sor-read /api/jobs?kind=x | jq -r '[.data[] | .m] | first | .build_s // empty'); \
             case \"$b\" in ''|*[!0-9]*) echo 'not yet: no build recorded'; exit 75;; esac; \
             if [ \"$b\" -lt 200 ]; then echo warm:ok; else exit 75; fi"
                .into(),
        );
        guarded.expect = Some("warm:ok".into());
        assert!(
            guarded.probe_warnings().is_empty(),
            "{:?}",
            guarded.probe_warnings()
        );
    }

    /// THE MENTION-ONLY GUARD, the same one the absent-tool scan needs.
    /// Naming the URL is not reading it: a probe that greps the checkout
    /// for `BOSS_JOBS_URL`, or tests that it is set, runs fine and is
    /// not refused. A refusal a builder cannot act on is worse than the
    /// arrival failure it replaces.
    #[test]
    fn a_probe_that_only_mentions_the_sor_is_not_refused() {
        for probe in [
            "grep -c BOSS_JOBS_URL /home/david/boss/infra/ops/ops-runner.sh",
            "test -n \"$BOSS_JOBS_URL\" && echo claim-ok",
            "grep -q 'boss-jobs-internal' /home/david/boss/infra/cluster/manifests/boss.yaml && echo claim-ok",
            "git -C /home/david/boss log -1 --format=%s | grep -q /api/yard",
        ] {
            assert_eq!(
                probe_reads_the_sor_unidentified(probe),
                None,
                "naming the system of record is not reading it: {probe}"
            );
        }
    }

    /// THE TWO WAYS THROUGH. The reader the runner puts on the probe's
    /// PATH, or a curl that sends the read-scoped actor the runner
    /// exported. Both are identified, so both are allowed.
    #[test]
    fn a_probe_that_reads_as_a_named_reader_is_allowed() {
        for probe in [
            "boss-sor-read /api/yard/status | grep -q '\"dock_depth\":1'",
            "boss-sor-read /api/jobs?kind=pr-train&status=open | grep -q b9302f90",
            "curl -fsS -H \"x-boss-user: $BOSS_SOR_USER\" $BOSS_JOBS_URL/api/yard/status | grep -q trains",
        ] {
            assert_eq!(
                probe_reads_the_sor_unidentified(probe),
                None,
                "a named reader must not be refused: {probe}"
            );
            let mut p = park_full();
            p.probe = Some(probe.into());
            p.expect = Some("x".into());
            assert!(p.require_complete().is_ok(), "{probe}");
        }
    }

    /// A probe that curls something ELSE is none of this check's
    /// business — the forge's journal door, the registry, a health port.
    /// Over-reach here would refuse most honest probes.
    #[test]
    fn a_probe_that_curls_another_host_is_not_refused() {
        for probe in [
            "curl -fsS http://10.20.0.15:19531/machine | grep -q david-asus-minipc",
            "curl -fsS http://127.0.0.1:5000/v2/_catalog | grep -q boss",
        ] {
            assert_eq!(
                probe_reads_the_sor_unidentified(probe),
                None,
                "not the system of record: {probe}"
            );
        }
    }

    /// The reader the refusal names must be the one that ships, at the
    /// path the runner puts on PATH. Advice pointing at a tool nobody
    /// installed is worse than no advice (CLAUDE.md §Doors: a door that
    /// stops being true is a defect).
    #[test]
    fn the_refusal_names_a_reader_that_exists_in_the_tree() {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../..")
            .join("infra/forge/probe-bin")
            .join(SOR_READER);
        assert!(
            p.exists(),
            "the refusal advises `{SOR_READER}`, which is not in the tree at {}",
            p.display()
        );
    }

    /// An absent tool is caught wherever it sits in the pipeline, and
    /// through a path or an `env` prefix — the ways the same mistake
    /// gets written.
    #[test]
    fn the_scan_finds_a_command_anywhere_a_shell_would_run_one() {
        for probe in [
            "curl -fsS $BOSS_JOBS_URL/api/yard | kubectl apply -f -",
            "test -f x && /usr/local/bin/kubectl get pods",
            "env KUBECONFIG=/x kubectl get cm boss-conductor-env",
            "echo x $(kubectl get pods)",
        ] {
            assert_eq!(
                probe_needs_absent_tool(probe),
                Some("kubectl"),
                "not caught: {probe}"
            );
        }
        for probe in [
            "curl -fsS $BOSS_JOBS_URL/api/jobs | grep -q TOKEN",
            "git -C /home/david/boss log -1 --format=%H | grep -q abc",
            "journalctl -u boss-forge-converge -n 50 | grep -q CONVERGED",
        ] {
            assert_eq!(
                probe_needs_absent_tool(probe),
                None,
                "false refusal: {probe}"
            );
        }
    }

    /// A probe with no expectation is `echo hi`; an expectation with no
    /// probe is a string from nowhere. Both refused, each naming the
    /// missing half.
    #[test]
    fn half_a_probe_is_refused_naming_the_other_half() {
        let mut p = park_full();
        p.probe = Some("true".into());
        p.expect = None;
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-expect"), "{e}");
        assert!(e.contains("echo hi"), "{e}");

        let mut p = park_full();
        p.probe = None;
        p.expect = Some("x".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-probe"), "{e}");
    }

    /// A probe rides only with a full receipt: `--park-probe` alone is
    /// the same partial intent as `--park-summary` alone.
    #[test]
    fn a_probe_without_a_receipt_is_a_partial_intent() {
        let p = ParkIntent {
            probe: Some("true".into()),
            expect: Some("x".into()),
            ..Default::default()
        };
        assert!(!p.is_empty());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("--park-summary"), "{e}");
    }

    /// THE ORDERING EDGE RIDES THE GATE-RUN (d3320278). `--park-after`
    /// stamps `park_boards_after`, which the auto-park handler copies onto
    /// the car as its `boards_after` edge — the key the conductor's
    /// boarding filter reads. Four cars were held by hand on 2026-09-10
    /// for want of exactly this.
    #[test]
    fn an_ordering_edge_rides_the_park_intent() {
        let mut p = park_full();
        p.backlog_item = Some("7c9e376d".into());
        p.boards_after = Some("a1b2c3d4".into());
        p.require_complete().expect("a full receipt");
        p.require_item_answer().expect("an item answer");
        let m = p.metadata_patch().unwrap();
        assert_eq!(m[PARK_BOARDS_AFTER], "a1b2c3d4");
        assert_eq!(
            PARK_BOARDS_AFTER,
            boss_jobs::car::PARK_BOARDS_AFTER,
            "the CLI writes and a dispatcher handler reads this key from two crates that \
             cannot import each other — one const, not two literals (§9a)"
        );
    }

    /// A plain `--park-*` intent carries NO ordering edge: every car in
    /// flight today declares none, and must keep behaving as it did.
    #[test]
    fn an_intent_with_no_after_flag_stamps_no_ordering_edge() {
        let mut p = park_full();
        p.no_item = Some("asked in chat".into());
        assert!(
            p.metadata_patch().unwrap().get(PARK_BOARDS_AFTER).is_none(),
            "absent, not blank: a blank would read as an edge the dock cannot see"
        );
    }

    /// An id the system of record cannot resolve is refused at the
    /// terminal, naming the flag — not an hour later as a refused edge
    /// on the auto-park handler's dispatcher run.
    #[test]
    fn a_park_intent_naming_a_packet_that_does_not_exist_is_refused_by_flag() {
        let mut p = park_full();
        p.backlog_item = Some("be793304-9f1e-4c76-a9e6-2a6b47bcf4c0".into());
        p.boards_after = Some("a1b2c3d4".into());
        let known = |id: &str| id == "a1b2c3d4";
        assert_eq!(
            p.unresolvable(known),
            vec![(
                "--park-backlog-item",
                "be793304-9f1e-4c76-a9e6-2a6b47bcf4c0".to_string()
            )],
            "the one the SoR cannot find is named with its flag; the one it can is not"
        );
        assert!(
            p.unresolvable(|_| true).is_empty(),
            "every ref resolves: nothing to refuse"
        );
        let mut none = park_full();
        none.no_item = Some("asked for in conversation".into());
        assert!(
            none.named_refs().is_empty(),
            "--park-no-item names no packet"
        );
    }

    /// A BLANK `--park-after` IS REFUSED, and the refusal says why it is
    /// worse than no flag at all: `''` passes the ref check as "no claim
    /// to check" (migration 104), so the car would be filed with a
    /// constraint nothing enforces and the builder would believe it held.
    #[test]
    fn a_blank_after_is_refused_because_nothing_would_enforce_it() {
        let mut p = park_full();
        p.no_item = Some("asked in chat".into());
        p.boards_after = Some("   ".into());
        let e = p.require_item_answer().unwrap_err().to_string();
        assert!(e.contains("--park-after names no car"), "{e}");
        assert!(
            e.contains("the dock cannot see"),
            "say what goes wrong, not just that it is invalid: {e}"
        );
    }

    /// An event-bound car records the event instead of a probe; the two
    /// together mean the builder did not decide.
    #[test]
    fn an_event_bound_car_records_the_event_and_never_also_a_probe() {
        let mut p = park_full();
        p.probe = None;
        p.expect = None;
        p.proof_event = Some("event-bound — the next yard-button cancel".into());
        assert!(p.require_complete().is_ok());
        assert_eq!(
            p.metadata_patch().unwrap()[PARK_PROOF_EVENT],
            "event-bound — the next yard-button cancel"
        );

        p.probe = Some("true".into());
        p.expect = Some("x".into());
        let e = p.require_complete().unwrap_err().to_string();
        assert!(e.contains("Pick one"), "{e}");
    }

    /// Car ef74fcf6's event told its reader to run `kubectl` from the dev
    /// pod, and the proof door refuses that to everyone. Refused at park,
    /// where the author can still choose a road that is open.
    #[test]
    fn a_proof_event_no_qualification_can_read_is_refused_at_park() {
        let mut p = park_full();
        p.probe = None;
        p.expect = None;
        for (event, place) in [
            (
                "run from the dev pod: kubectl get pods -n boss",
                "the cluster",
            ),
            ("boss-api GET /api/yard/status", "the system of record"),
        ] {
            p.proof_event = Some(event.into());
            let e = p.require_complete().unwrap_err().to_string();
            assert!(e.starts_with("--park-proof-event asks its reader"), "{e}");
            assert!(e.contains(&format!("cannot read {place}")), "{e}");
            for road in ["--qualify", "boss-sor-read", "exits 75", "pod-logs"] {
                assert!(e.contains(road), "{road} is not named: {e}");
            }
        }
    }

    #[test]
    fn a_plain_gate_carries_no_park_intent() {
        let p = ParkIntent::default();
        assert!(p.is_empty());
        assert!(p.require_complete().is_ok());
        assert_eq!(p.metadata_patch().unwrap(), serde_json::json!({}));
    }

    #[test]
    fn a_complete_intent_stamps_only_park_keys() {
        let p = park_full();
        assert!(!p.is_empty());
        assert!(p.require_complete().is_ok());
        assert_eq!(
            p.metadata_patch().unwrap(),
            serde_json::json!({
                "park_summary": "does a thing. and more.",
                "park_excludes": "not that",
                "park_test": "ran the suite",
                "park_verified": "observed working",
                "park_probe": "boss-sor-read /api/jobs/x | grep -q PARK_PROBE_OK",
                "park_expect": "PARK_PROBE_OK",
            })
        );
    }

    #[test]
    fn a_partial_intent_is_refused_naming_the_missing_flags() {
        // Opting into auto-park with only a summary would file a car with
        // an empty boundary and an unproven `verified` line.
        let p = ParkIntent {
            summary: Some("does a thing".into()),
            ..Default::default()
        };
        let err = p.require_complete().unwrap_err().to_string();
        // Check the MISSING clause (before "not set"); the guidance after
        // it names all four flags on purpose.
        let missing = err.split("not set").next().unwrap_or("");
        assert!(missing.contains("--park-excludes"), "{err}");
        assert!(missing.contains("--park-test"), "{err}");
        assert!(missing.contains("--park-verified"), "{err}");
        assert!(!missing.contains("--park-summary"), "{err}");
    }

    #[test]
    fn a_backlog_item_rides_along_when_the_four_are_present() {
        let mut p = park_full();
        p.backlog_item = Some("7c9e376d".into());
        assert!(p.require_complete().is_ok());
        assert_eq!(p.metadata_patch().unwrap()["park_backlog_item"], "7c9e376d");
    }

    /// A DESIGN'S CAR NAMES ITS ITEM THROUGH THE DESIGN (de6f28d6).
    ///
    /// Measured 2026-09-19: cars 2ef08389 and 6ca4cb63 built the plans of
    /// designs 0524fc95 and 01c3cc3f and were parked `--park-no-item`
    /// naming the design, because the design is what the builder had in
    /// hand. The items those designs answered (e38693d2, ba429e7f) sat at
    /// `build (ready)` after the change landed (#472, #474) with no open
    /// car naming them, and an operator completed both by hand. Nothing
    /// was missing from the record: `design-doc.answers` is a declared,
    /// ref-checked job edge naming exactly that item. It was simply never
    /// read at park time.
    #[test]
    fn a_design_resolves_to_the_item_its_answers_edge_names() {
        let design = json!({
            "id": "0524fc95-0000-0000-0000-000000000000",
            "kind": "design-doc",
            "metadata": {"answers": "e38693d2-b0fc-4bea-ac06-101059ccf586"},
        });
        assert_eq!(
            item_a_design_answers("0524fc95", &design).unwrap(),
            "e38693d2-b0fc-4bea-ac06-101059ccf586"
        );
        // The jobs API wraps a single Job in `data`; the same read
        // answers either shape, as the resolution loop above does.
        assert_eq!(
            item_a_design_answers("0524fc95", &json!({"data": design})).unwrap(),
            "e38693d2-b0fc-4bea-ac06-101059ccf586"
        );
    }

    /// A design filed WITHOUT `--answers` ties its plan to no item, and
    /// the refusal says which flag to reach for instead. Measured
    /// 2026-09-22: 28 of the 46 design-doc packets carry no `answers`, so
    /// this is the common shape, not the odd one.
    #[test]
    fn a_design_that_answers_nothing_is_refused_naming_the_two_escapes() {
        let e = item_a_design_answers(
            "acedf981",
            &json!({"kind": "design-doc", "metadata": {"title": "x"}}),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("acedf981"), "name the design: {e}");
        assert!(e.contains("--park-backlog-item"), "{e}");
        assert!(e.contains("--park-no-item"), "{e}");
    }

    /// `--park-design` names a DESIGN. Pointed at the item itself it
    /// would read `answers` off a backlog-item, find none, and refuse for
    /// the wrong reason — so the kind is checked first and the refusal
    /// names the flag that takes the id given.
    #[test]
    fn a_park_design_pointed_at_a_non_design_is_refused_by_kind() {
        let e = item_a_design_answers("e38693d2", &json!({"kind": "backlog-item", "metadata": {}}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("backlog-item"), "name the kind it found: {e}");
        assert!(e.contains("--park-backlog-item"), "{e}");
    }

    /// `--park-design` ANSWERS THE ITEM QUESTION. It is not a fourth kind
    /// of answer: it is how a design's car names the item, resolved to
    /// `backlog_item` at launch. So the syntactic check admits it alone,
    /// and refuses it beside an answer that would name a different item.
    #[test]
    fn a_design_is_an_item_answer_and_never_rides_beside_another() {
        let mut p = park_full();
        p.design = Some("0524fc95".into());
        p.require_item_answer()
            .expect("a design answers the question");
        assert_eq!(
            p.named_refs(),
            vec![("--park-design", "0524fc95")],
            "the design is resolved against the SoR like every other id a park names"
        );
        p.backlog_item = Some("e38693d2".into());
        let e = p.require_item_answer().unwrap_err().to_string();
        assert!(e.contains("--park-design"), "{e}");
        assert!(e.contains("--park-backlog-item"), "{e}");
        let mut blank = park_full();
        blank.design = Some("  ".into());
        let e = blank.require_item_answer().unwrap_err().to_string();
        assert!(e.contains("--park-design names no design"), "{e}");
    }

    /// The design is an INPUT, not a key on the gate-run: it resolves to
    /// `park_backlog_item`, which is the one key the arrival rule
    /// follows, so no rule and no handler learns a new word. A design
    /// left unresolved must therefore stamp nothing at all rather than a
    /// key nothing reads.
    #[test]
    fn a_design_stamps_no_key_of_its_own() {
        let mut p = park_full();
        p.design = Some("0524fc95".into());
        assert!(!p.is_empty(), "a lone --park-design is park intent");
        let m = p.metadata_patch().unwrap();
        assert!(m.get("park_design").is_none(), "{m}");
        assert!(
            m.get(PARK_BACKLOG_ITEM).is_none(),
            "nothing resolved yet: {m}"
        );
        p.set_named_ref(
            "--park-design",
            "0524fc95-0000-0000-0000-000000000000".into(),
        );
        p.backlog_item = Some("e38693d2-b0fc-4bea-ac06-101059ccf586".into());
        p.design = None;
        assert_eq!(
            p.metadata_patch().unwrap()[PARK_BACKLOG_ITEM],
            "e38693d2-b0fc-4bea-ac06-101059ccf586"
        );
    }

    /// WHICH ITEM DOES THIS CAR FIX — the question auto-park used to let
    /// a builder skip silently.
    ///
    /// MEASURED 2026-09-10 (e1325456): of 19 open ship-a-change cars only
    /// SIX carried `metadata.backlog_item`. Thirteen carried none, so the
    /// arrival rule had nothing to route and each item stayed open after
    /// its fix was live in production — the residue CLAUDE.md
    /// §Engineering Session Startup step 4 sends the next session to
    /// re-derive by hand. No gate-run carried the link either (all 619
    /// read), so there was nothing to detect after the fact: the flag was
    /// simply not typed. The refusal is the fix, and it costs seconds at
    /// the builder's terminal.
    #[test]
    fn park_intent_with_no_item_answer_is_refused_naming_all_three_escapes() {
        let err = park_full().require_item_answer().unwrap_err().to_string();
        for flag in [
            "--park-backlog-item",
            "--park-partial-item",
            "--park-no-item",
        ] {
            assert!(err.contains(flag), "the refusal must name {flag}: {err}");
        }
    }

    /// A PLAIN GATE IS NEVER ASKED. The question belongs to a car, and a
    /// gate with no `--park-*` flag files none.
    #[test]
    fn a_plain_gate_is_never_asked_which_item_it_fixes() {
        assert!(ParkIntent::default().require_item_answer().is_ok());
    }

    /// EVERY OTHER ITEM THE CAR ANSWERS (a994f533, the writer half).
    /// Measured 2026-09-23: 5994de6d and cab50f4c were each dispatched
    /// to a builder after their fixes had landed on cars that named a
    /// DIFFERENT item, because a car could name only one. The arrival
    /// rule closes each id in `also_answers` since #586; this flag is how
    /// a builder says so. It rides BESIDE an item answer, never as one,
    /// and it is stamped as a list the auto-park handler copies whole.
    #[test]
    fn also_answers_rides_beside_an_item_answer_and_stamps_a_list() {
        let mut p = park_full();
        p.also_answers = vec!["5994de6d".into(), "cab50f4c".into()];
        assert!(!p.is_empty(), "a lone --park-also-answers is park intent");
        let e = p.require_item_answer().unwrap_err().to_string();
        assert!(
            e.contains("--park-backlog-item"),
            "never an answer on its own: {e}"
        );
        p.backlog_item = Some("d4698bc2".into());
        p.require_item_answer().expect("beside the closing edge");
        assert_eq!(
            p.metadata_patch().unwrap()[PARK_ALSO_ANSWERS],
            json!(["5994de6d", "cab50f4c"])
        );
        assert_eq!(
            p.named_refs(),
            vec![
                ("--park-backlog-item", "d4698bc2"),
                ("--park-also-answers", "5994de6d"),
                ("--park-also-answers", "cab50f4c"),
            ],
            "each listed id is resolved against the SoR like every other"
        );
        // Resolved by the id TYPED, since the flag names several.
        p.set_also_answer("cab50f4c", "cab50f4c-0000-0000-0000-000000000000".into());
        assert_eq!(
            p.also_answers,
            vec![
                "5994de6d".to_string(),
                "cab50f4c-0000-0000-0000-000000000000".to_string()
            ]
        );
        let mut partial = park_full();
        partial.partial_item = Some("e39a9d2a".into());
        partial.also_answers = vec!["5994de6d".into()];
        partial
            .require_item_answer()
            .expect("a piece of one item may answer another whole");
        assert!(
            ParkIntent::default()
                .metadata_patch()
                .unwrap()
                .get(PARK_ALSO_ANSWERS)
                .is_none()
        );
    }

    /// The three shapes `--park-also-answers` refuses: beside
    /// `--park-no-item` (a car cannot answer no item and close one), a
    /// blank id (the ref check reads `''` as no claim, so it would record
    /// nothing), and the id already named as the car's own item (as the
    /// closing edge it is a repeat; as the partial edge it contradicts
    /// "leave this open").
    #[test]
    fn also_answers_refuses_no_item_a_blank_and_the_cars_own_item() {
        let mut none = park_full();
        none.no_item = Some("asked in conversation".into());
        none.also_answers = vec!["5994de6d".into()];
        let e = none.require_item_answer().unwrap_err().to_string();
        assert!(e.contains("--park-no-item"), "{e}");

        let mut blank = park_full();
        blank.backlog_item = Some("d4698bc2".into());
        blank.also_answers = vec![" ".into()];
        let e = blank.require_item_answer().unwrap_err().to_string();
        assert!(e.contains("--park-also-answers names no item"), "{e}");

        for own in ["backlog", "partial"] {
            let mut p = park_full();
            if own == "backlog" {
                p.backlog_item = Some("d4698bc2".into());
            } else {
                p.partial_item = Some("d4698bc2".into());
            }
            p.also_answers = vec!["d4698bc2".into()];
            let e = p.require_item_answer().unwrap_err().to_string();
            assert!(e.contains("already this car's"), "{own}: {e}");
        }
    }

    /// A BUNDLE CARRIES AT MOST `BUNDLE_MAX_ITEMS` (backlog c6e4d75e,
    /// David 2026-11-26: "start 6"). The car's own item counts, whichever
    /// of the three item answers named it, and an id listed twice is one
    /// member — the car's edge keeps each id once (`also_answers`).
    #[test]
    fn a_car_carries_at_most_the_declared_number_of_items() {
        use boss_jobs::car::BUNDLE_MAX_ITEMS;
        let others = |n: usize| -> Vec<String> {
            (1..=n)
                .map(|i| format!("{i:08x}-0000-4000-8000-000000000000"))
                .collect()
        };
        for own in ["backlog", "partial", "design"] {
            let with = |n: usize| {
                let mut p = park_full();
                match own {
                    "backlog" => p.backlog_item = Some("d4698bc2".into()),
                    "partial" => p.partial_item = Some("d4698bc2".into()),
                    _ => p.design = Some("d4698bc2".into()),
                }
                p.also_answers = others(n);
                p
            };
            with(BUNDLE_MAX_ITEMS - 1)
                .require_item_answer()
                .unwrap_or_else(|e| panic!("{own}: {BUNDLE_MAX_ITEMS} items fit: {e}"));
            let e = with(BUNDLE_MAX_ITEMS)
                .require_item_answer()
                .expect_err("one past the cap is refused")
                .to_string();
            assert!(
                e.contains(&format!("{} items", BUNDLE_MAX_ITEMS + 1))
                    && e.contains(&format!("at most {BUNDLE_MAX_ITEMS}")),
                "{own}: names the count and the cap: {e}"
            );
            assert!(
                e.contains("BUNDLE_MAX_ITEMS") && e.contains("c6e4d75e"),
                "{e}"
            );
        }
        // A repeat is one member, as the car's edge records it.
        let mut p = park_full();
        p.backlog_item = Some("d4698bc2".into());
        p.also_answers = others(BUNDLE_MAX_ITEMS - 1);
        p.also_answers.push(p.also_answers[0].clone());
        p.require_item_answer()
            .expect("a repeat is not a seventh member");
        assert_eq!(
            BUNDLE_MAX_ITEMS, 6,
            "the declared start (David, 2026-11-26)"
        );
    }

    /// The members a bundle's trust-area guard judges are the ITEMS the
    /// park intent names — never `--park-after`, which names a car.
    #[test]
    fn a_cars_members_are_its_items_and_never_the_car_it_boards_behind() {
        let mut p = park_full();
        p.backlog_item = Some("d4698bc2".into());
        p.also_answers = vec!["5994de6d".into()];
        p.boards_after = Some("670087f4".into());
        assert_eq!(
            p.item_members(),
            vec![
                ("--park-backlog-item", "d4698bc2"),
                ("--park-also-answers", "5994de6d"),
            ]
        );
    }

    /// THE 2ac825b9 SHAPE (backlog 1674441a). Bundle 2ac825b9 recorded
    /// one member, a4710bb8; car 98c4dd89 named only the parent, parked
    /// clean, merged in #2096 and closed the parent, and the member's wait
    /// lifted onto a build-ready item nothing closed. A car that closes a
    /// bundle's parent is refused unless every member rides its
    /// `--park-also-answers`, which the arrival rule closes on merge.
    #[test]
    fn a_car_closing_a_bundle_parent_is_refused_for_a_member_it_does_not_answer() {
        use boss_jobs::item_bundle::{BUNDLE, record};
        const PARENT: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let parent = json!({ BUNDLE: record(&ids(&[A]), "one change", "claude-b", "t") });
        let car = |answers: &[&str]| ParkIntent {
            backlog_item: Some(PARENT.into()),
            also_answers: ids(answers),
            ..Default::default()
        };
        let read = |md: &Value| [(PARENT.to_string(), md.clone())].into_iter().collect();

        // The measured car: the parent alone, no member named.
        let why = bundle_closure_refusal(&car(&[]), None, &read(&parent))
            .expect("a car naming only the parent leaves its member standing");
        assert!(why.contains(A), "names the member: {why}");
        assert!(why.contains("--park-also-answers"), "names the fix: {why}");
        assert!(
            why.contains("--park-partial-item"),
            "names the other arm: {why}"
        );
        // Review 61b4080b finding 5 asked for no act the gate cannot
        // record; since 3347506e it records a leave, so the door is named.
        assert!(
            why.contains("--park-bundle-leaves"),
            "names the leave door: {why}"
        );

        // Two members, one answered: the other is named, the answered not.
        let two = json!({ BUNDLE: record(&ids(&[A, B]), "one change", "claude-b", "t") });
        let mut both = read(&two);
        both.insert(A.into(), json!({}));
        let why = bundle_closure_refusal(&car(&[A]), None, &both).expect("B is unanswered");
        assert!(
            why.contains(B) && !why.contains(&format!("members this car does not close ({A}")),
            "only the missing member: {why}"
        );

        // Every member answered, or no bundle at all: no refusal.
        both.insert(B.into(), json!({}));
        assert_eq!(bundle_closure_refusal(&car(&[B, A]), None, &both), None);
        assert_eq!(
            bundle_closure_refusal(&car(&[]), None, &read(&json!({}))),
            None
        );

        // A record the gate cannot read is not an empty bundle.
        let unread = json!({ BUNDLE: { "members": [A, 42] } });
        assert!(bundle_closure_refusal(&car(&[A]), None, &read(&unread)).is_some());
        let no_list = json!({ BUNDLE: { "why": "x" } });
        assert!(bundle_closure_refusal(&car(&[]), None, &read(&no_list)).is_some());
    }

    /// THE LEAVE DOOR (design 8d6eff86 D1, backlog 3347506e). A car that
    /// closes a bundle's parent accounts for every member exactly once:
    /// on `--park-also-answers`, closed with it, or on
    /// `--park-bundle-leaves '<member>|<reason>'`, left open with its
    /// reason. Until this car the gate passed no leaves to
    /// `checked_park_coverage`, so a declared leave was refused as an
    /// unanswered member. The leave rides to the car through the gate-run
    /// stamp `park_bundle_leaves`, which auto-park already copies onto the
    /// car as `bundle_leaves` (jobs_auto_park.rs).
    #[test]
    fn a_member_left_with_a_reason_lets_its_parent_close() {
        use boss_jobs::item_bundle::{BUNDLE, PARK_BUNDLE_LEAVES, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        const WHY: &str = "superseded: the parent's diff already covers it";
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let parent = json!({ BUNDLE: record(&ids(&[A, B]), "one change", "claude-b", "t") });
        let read: std::collections::BTreeMap<String, Value> =
            [(P.to_string(), parent), (A.to_string(), json!({}))]
                .into_iter()
                .collect();
        let car = |answers: &[&str], leaves: &[&str]| ParkIntent {
            backlog_item: Some(P.into()),
            also_answers: ids(answers),
            bundle_leaves: ids(leaves),
            ..Default::default()
        };
        let left = format!("{B}|{WHY}");

        // A answered, B left with a reason: every member accounted for.
        let whole = car(&[A], &[&left]);
        assert_eq!(bundle_closure_refusal(&whole, None, &read), None);
        assert!(whole.require_item_answer().is_ok());
        // The leave reaches the gate-run as the list auto-park copies.
        let patch = whole.metadata_patch().unwrap();
        assert_eq!(
            patch[PARK_BUNDLE_LEAVES],
            json!([{ "member": B, "reason": WHY }]),
            "{patch}"
        );
        assert!(ParkIntent::clear_patch()[PARK_BUNDLE_LEAVES].is_null());
        assert!(!whole.is_empty());

        // Leaving B does not answer A: A is still named.
        let why = bundle_closure_refusal(&car(&[], &[&left]), None, &read).expect("A stranded");
        assert!(why.contains(A) && !why.contains(&format!("({B}")), "{why}");

        // A member both answered and left is declared twice.
        assert!(bundle_closure_refusal(&car(&[A, B], &[&left]), None, &read).is_some());
    }

    /// A FRESH DECLARATION REPLACES THE LEAVES (review fe7a7ddc on car
    /// 82cea0a5, 2026-12-07). A car parked with B left, re-gated with A
    /// and B both on `--park-also-answers` and no leave, stamped no
    /// `park_bundle_leaves` at all; auto-park copies leaves only when the
    /// key is stamped, so the refresh kept the old leave and the car
    /// named B as answered AND left, which `boss park` then refuses. A
    /// gate that declares the car's members says its leaves too: an
    /// empty list when it leaves none. A gate that declares no member
    /// stamps no key, so a legacy receipt keeps what the car holds.
    #[test]
    fn a_complete_answer_set_stamps_an_empty_leave_list() {
        use boss_jobs::item_bundle::PARK_BUNDLE_LEAVES;
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        let all_answered = ParkIntent {
            backlog_item: Some(P.into()),
            also_answers: vec![A.to_string(), B.to_string()],
            ..Default::default()
        };
        let patch = all_answered.metadata_patch().unwrap();
        assert_eq!(patch[PARK_BUNDLE_LEAVES], json!([]), "{patch}");

        // No member declared: no replacement statement, no key.
        let legacy = ParkIntent {
            backlog_item: Some(P.into()),
            ..Default::default()
        };
        let patch = legacy.metadata_patch().unwrap();
        assert!(patch.get(PARK_BUNDLE_LEAVES).is_none(), "{patch}");
    }

    /// A leave names a member of a parent THIS car closes (D1: "refuses a
    /// leave naming a non-member"). One naming an outsider, or beside a
    /// car that closes no parent (`--park-partial-item`), would record a
    /// reason against nothing.
    #[test]
    fn a_leave_naming_no_member_of_a_closing_parent_is_refused() {
        use boss_jobs::item_bundle::{BUNDLE, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const X: &str = "c0ffee00-0000-4000-8000-000000000009";
        let parent = json!({ BUNDLE: record(&[A.to_string()], "one change", "claude-b", "t") });
        let read: std::collections::BTreeMap<String, Value> =
            [(P.to_string(), parent)].into_iter().collect();
        let outsider = ParkIntent {
            backlog_item: Some(P.into()),
            also_answers: vec![A.into()],
            bundle_leaves: vec![format!("{X}|not ours")],
            ..Default::default()
        };
        let why = bundle_closure_refusal(&outsider, None, &read).expect("X is no member");
        assert!(
            why.contains(X) && why.contains("--park-bundle-leaves"),
            "{why}"
        );
        let piece = ParkIntent {
            partial_item: Some(P.into()),
            bundle_leaves: vec![format!("{A}|later")],
            ..Default::default()
        };
        let why = bundle_closure_refusal(&piece, None, &read).expect("P is not closed");
        assert!(why.contains(A), "{why}");
    }

    /// Each leave is one full member id and a reason, both present: the
    /// auto-park check (`checked_park_coverage`) refuses a short id and a
    /// blank reason an hour later on a dispatcher run, so the gate
    /// refuses them before a slot is spent.
    #[test]
    fn a_bundle_leave_needs_a_full_member_id_and_a_reason() {
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        let with = |leave: &str| ParkIntent {
            backlog_item: Some("2ac825b9-ea3b-4dea-919d-3124e748f970".into()),
            bundle_leaves: vec![leave.into()],
            ..Default::default()
        };
        assert!(
            with(&format!("{B}|kept for its own car"))
                .require_item_answer()
                .is_ok()
        );
        for bad in [
            B.to_string(),
            format!("{B}|"),
            format!("{B}|  "),
            "a4710bb8|short id".to_string(),
            "|no member".to_string(),
        ] {
            let err = with(&bad)
                .require_item_answer()
                .expect_err(&bad)
                .to_string();
            assert!(err.contains("--park-bundle-leaves"), "{bad}: {err}");
        }
        let none = ParkIntent {
            no_item: Some("x".into()),
            bundle_leaves: vec![format!("{B}|why")],
            ..Default::default()
        };
        assert!(none.require_item_answer().is_err(), "beside --park-no-item");
    }

    /// REVIEW 61b4080b FINDING 1: every item the car CLOSES is judged, not
    /// only the one `--park-backlog-item` names. The arrival rule closes
    /// `also_answers` too, so a parent riding there — the lead-member
    /// confusion, `--park-backlog-item A --park-also-answers P` — closed P
    /// and stranded B exactly as 98c4dd89 stranded a4710bb8. The same for
    /// `--park-partial-item X --park-also-answers P`.
    #[test]
    fn a_bundle_parent_on_also_answers_is_judged_like_the_backlog_item() {
        use boss_jobs::item_bundle::{BUNDLE, BUNDLED_INTO, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const B: &str = "a4710bb8-0000-4000-8000-000000000002";
        const X: &str = "a4710bb8-0000-4000-8000-000000000003";
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let member = json!({ BUNDLED_INTO: P, "waiting_on": P });
        let read: std::collections::BTreeMap<String, Value> = [
            (
                P.to_string(),
                json!({ BUNDLE: record(&ids(&[A, B]), "one change", "claude-b", "t") }),
            ),
            (A.to_string(), member.clone()),
            (B.to_string(), member),
            (X.to_string(), json!({})),
        ]
        .into_iter()
        .collect();

        // The lead member named as the item, the parent beside it.
        let lead = ParkIntent {
            backlog_item: Some(A.into()),
            also_answers: ids(&[P]),
            ..Default::default()
        };
        let why = bundle_closure_refusal(&lead, None, &read).expect("B is stranded");
        assert!(why.contains(B), "names the stranded member: {why}");
        assert!(
            why.contains(&format!("--park-also-answers {P}")),
            "names the flag that closes the parent: {why}"
        );

        // A partial item, the parent beside it.
        let partial = ParkIntent {
            partial_item: Some(X.into()),
            also_answers: ids(&[P]),
            ..Default::default()
        };
        let why = bundle_closure_refusal(&partial, None, &read).expect("A and B are stranded");
        assert!(why.contains(A) && why.contains(B), "both members: {why}");

        // The lead member with the parent AND the other member: covered.
        let whole = ParkIntent {
            backlog_item: Some(A.into()),
            also_answers: ids(&[P, B]),
            ..Default::default()
        };
        assert_eq!(bundle_closure_refusal(&whole, None, &read), None);

        // A member still waiting on its open parent, closed by a car that
        // names no parent, is pointed at the parent's car.
        let alone = ParkIntent {
            backlog_item: Some(A.into()),
            ..Default::default()
        };
        let why = bundle_closure_refusal(&alone, None, &read).expect("A belongs to P's car");
        assert!(why.contains(P), "points at the parent: {why}");
        // The parent as this car's partial item stays open with B still
        // waiting on it: nothing is stranded.
        let piece = ParkIntent {
            partial_item: Some(P.into()),
            also_answers: ids(&[A]),
            ..Default::default()
        };
        assert_eq!(bundle_closure_refusal(&piece, None, &read), None);
        // A member whose parent already closed (its wait cleared) stands
        // alone now, and its own car may close it (236cc51b's shape).
        let mut residual = read.clone();
        residual.insert(A.into(), json!({ BUNDLED_INTO: P }));
        assert_eq!(bundle_closure_refusal(&alone, None, &residual), None);
    }

    /// REVIEW 61b4080b FINDINGS 3, 5 AND 6: the metadata judged is picked
    /// by the packets read, keyed by the id each packet carries — not by
    /// which flag named it — and a closing item the gate did not read is
    /// refused, never read as no bundle. On the `--park-design` path the
    /// refusal names the flag the operator typed.
    #[test]
    fn the_bundle_closure_reads_every_closing_packet_and_refuses_an_unread_one() {
        use boss_jobs::item_bundle::{BUNDLE, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        const D: &str = "8d6eff86-8769-49cb-a179-1e5b862daaac";
        let mut read = std::collections::BTreeMap::new();
        // The API answers a unique prefix; the packet carries the full id.
        let packet = json!({ "data": { "id": P, "metadata": {
            BUNDLE: record(&[A.to_string()], "one change", "claude-b", "t") } } });
        record_read(&mut read, "2ac825b9", &packet);
        assert!(
            read.contains_key(P),
            "keyed by the packet's own id: {read:?}"
        );
        record_read(&mut read, A, &json!({ "id": A }));
        assert_eq!(
            read.get(A),
            Some(&Value::Null),
            "a read packet with no metadata"
        );

        // Closed by --park-design: named as the operator typed it.
        let design = ParkIntent {
            backlog_item: Some(P.into()),
            ..Default::default()
        };
        let why = bundle_closure_refusal(&design, Some(D), &read).expect("A is stranded");
        assert!(why.contains(&format!("--park-design {D}")), "{why}");
        assert!(
            !why.contains("--park-backlog-item"),
            "a flag not typed: {why}"
        );

        // A closing item that was never read is refused.
        let unread = ParkIntent {
            backlog_item: Some(P.into()),
            also_answers: vec![A.into(), "c0ffee00-0000-4000-8000-000000000009".into()],
            ..Default::default()
        };
        let why = bundle_closure_refusal(&unread, None, &read).expect("an unread item");
        assert!(
            why.contains("c0ffee00-0000-4000-8000-000000000009"),
            "{why}"
        );
        assert!(why.contains("could not read"), "{why}");
    }

    /// REVIEW 61b4080b FINDING 2: `boss park --backlog-item` files a car
    /// that closes its item and has no `--also-answers` at all, so on a
    /// bundle parent it can only strand the members. Refused, pointing at
    /// the gate's `--park-*` arms.
    #[test]
    fn boss_park_refuses_a_bundle_parent_as_its_item() {
        use boss_jobs::item_bundle::{BUNDLE, record};
        const P: &str = "2ac825b9-ea3b-4dea-919d-3124e748f970";
        const A: &str = "a4710bb8-0000-4000-8000-000000000001";
        let bundle = json!({ BUNDLE: record(&[A.to_string()], "one change", "claude-b", "t") });
        let closes = [(format!("--backlog-item {P}"), P)];
        let read = |md: Value| [(P.to_string(), md)].into_iter().collect();
        let why =
            park_bundle_closure_refusal(&closes, &[P], &[], &read(bundle)).expect("A is stranded");
        assert!(why.starts_with("boss park: REFUSED"), "{why}");
        assert!(why.contains(A), "{why}");
        assert!(why.contains(&format!("--backlog-item {P}")), "{why}");
        assert!(why.contains("boss gate"), "points at the gate: {why}");
        assert!(why.contains("--park-partial-item"), "{why}");
        assert_eq!(
            park_bundle_closure_refusal(&closes, &[P], &[], &read(json!({}))),
            None
        );
        assert!(
            park_bundle_closure_refusal(&closes, &[P], &[], &Default::default()).is_some(),
            "unread"
        );
    }

    /// The bundle's closure is judged in `run` after every item is read and
    /// the design resolved to its item (whose car also closes it), and
    /// before the gate files anything.
    #[test]
    fn the_bundle_closure_refusal_follows_the_reads() {
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let end = start
            + src[start..]
                .find("\nasync fn wait_for_verdict(")
                .expect("the fn after run");
        let body = &src[start..end];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in fn run"))
        };
        let read = at("record_read(&mut read, id, &packet);");
        let design = at("park.backlog_item = Some(item);");
        let closure = at("bundle_closure_refusal(&park, resolved_design.as_deref(), &read)");
        assert!(read < design, "every named packet is read first");
        let hold = at("crate::trust_boundary::gate_refusal(hold.as_deref(), &marks)");
        assert!(design < closure && closure < hold, "reads, closure, hold");
    }

    /// The bundle's trust-area refusal is judged in `run` once every item
    /// is read — the design's item included — and before the hold
    /// refusal: a bundle mixing areas is not repaired by a `--hold`.
    #[test]
    fn the_bundle_area_refusal_follows_the_reads_and_precedes_the_hold() {
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let end = start
            + src[start..]
                .find("\nasync fn wait_for_verdict(")
                .expect("the fn after run");
        let body = &src[start..end];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in fn run"))
        };
        let design = at("trust_mark(\"--park-design\", &item_packet)");
        let bundle = at("crate::trust_boundary::bundle_area_refusal(&park.item_members(), &marks)");
        let hold = at("crate::trust_boundary::gate_refusal(hold.as_deref(), &marks)");
        assert!(design < bundle && bundle < hold, "reads, bundle, hold");
    }

    /// ANSWER (1) — this car IS the item's build. Unchanged: the edge
    /// A short id typed at the terminal is replaced by the id the system
    /// of record answered with, so the stamp the auto-park routing reads
    /// is the full one (2026-09-14: an 8-char stamp left 436a2e91
    /// un-routed while its car carried the full link).
    #[test]
    fn a_named_ref_is_stamped_as_the_id_the_record_resolved() {
        let mut p = ParkIntent {
            backlog_item: Some("436a2e91".into()),
            ..ParkIntent::default()
        };
        p.set_named_ref(
            "--park-backlog-item",
            "436a2e91-06e3-4d98-953d-d813745dbf9f".into(),
        );
        assert_eq!(
            p.metadata_patch().unwrap()["park_backlog_item"],
            "436a2e91-06e3-4d98-953d-d813745dbf9f"
        );
        p.set_named_ref("--park-after", "0123456789abcdef0123456789abcdef".into());
        assert_eq!(
            p.boards_after.as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
    }

    /// rides the gate-run as `park_backlog_item`, becomes
    /// `metadata.backlog_item` on the car, and the arrival rule closes
    /// the item when the car lands.
    #[test]
    fn the_item_a_car_fixes_still_answers_the_question() {
        let mut p = park_full();
        p.backlog_item = Some("7c9e376d".into());
        assert!(p.require_item_answer().is_ok());
        assert_eq!(p.metadata_patch().unwrap()["park_backlog_item"], "7c9e376d");
    }

    /// ANSWER (2) — no item, and WHY. Item-less cars legitimately exist
    /// (a fix David asks for in conversation, a defect found while
    /// building something else) and the reason records which kind, so a
    /// later reader can tell a deliberate one from a forgotten one. A
    /// blank reason is refused for the same reason `--hold` refuses one:
    /// the reason IS the answer.
    #[test]
    fn an_item_less_car_states_why_and_the_reason_rides_the_gate_run() {
        let mut p = park_full();
        p.no_item = Some("David asked for this in conversation".into());
        assert!(p.require_item_answer().is_ok());
        assert_eq!(
            p.metadata_patch().unwrap()[PARK_NO_ITEM],
            "David asked for this in conversation"
        );

        let mut blank = park_full();
        blank.no_item = Some("   ".into());
        let err = blank.require_item_answer().unwrap_err().to_string();
        assert!(err.contains("needs a reason"), "{err}");
    }

    /// ANSWER (3) — PROVENANCE WITHOUT THE CLOSE, which is the whole
    /// constraint on the refusal.
    ///
    /// The `backlog_item` edge is one-to-one and the arrival rule
    /// COMPLETES the linked item's build when the car closes. An item
    /// that is several separable pieces must therefore not be linked to a
    /// car that is one of them: live on 2026-09-10, item cf0f5e2d was
    /// three pieces and held car f73828a9 was piece (1) only, whose
    /// piece (3) was waiting on David's explicit yes. Linking it would
    /// have closed the item with work outstanding — a silent premature
    /// close, strictly worse than the residue this refusal prevents.
    ///
    /// So the partial answer stamps its own key and NEVER
    /// `park_backlog_item`: that absence is what makes it inert on the
    /// arrival path, because the rule reads exactly one key.
    #[test]
    fn a_partial_item_records_the_edge_without_authorising_the_close() {
        let mut p = park_full();
        p.partial_item = Some("cf0f5e2d".into());
        assert!(p.require_item_answer().is_ok());
        let m = p.metadata_patch().unwrap();
        assert_eq!(m[PARK_PARTIAL_ITEM], "cf0f5e2d");
        assert!(
            m.get("park_backlog_item").is_none(),
            "a partial edge must not stamp the key the arrival rule follows: {m}"
        );
        assert!(
            m.get(PARK_ITEM_WAITS).is_none(),
            "said only when asked: {m}"
        );
        p.item_waits = true;
        assert!(p.require_item_answer().is_ok());
        assert_eq!(p.metadata_patch().unwrap()[PARK_ITEM_WAITS], true);
        // A closing car leaves nothing on its item to wait.
        p.partial_item = None;
        p.backlog_item = Some("cf0f5e2d".into());
        let why = p.require_item_answer().unwrap_err().to_string();
        assert!(why.contains("--park-partial-item"), "{why}");
    }

    /// TWO ANSWERS ARE NO ANSWER. Whether the item closes on arrival is
    /// exactly what these flags decide, so a pair of them is refused
    /// rather than ranked — naming which one the builder meant is the
    /// point.
    #[test]
    fn two_item_answers_at_once_are_refused_rather_than_ranked() {
        for (case, (backlog, partial, none)) in [
            ("backlog + partial", ("7c9e376d", "cf0f5e2d", "")),
            ("backlog + no-item", ("7c9e376d", "", "asked in chat")),
            ("partial + no-item", ("", "cf0f5e2d", "asked in chat")),
        ] {
            let pick = |v: &str| {
                if v.is_empty() {
                    None
                } else {
                    Some(v.to_string())
                }
            };
            let mut p = park_full();
            p.backlog_item = pick(backlog);
            p.partial_item = pick(partial);
            p.no_item = pick(none);
            let err = p.require_item_answer().unwrap_err().to_string();
            assert!(
                err.contains("exactly one"),
                "{case} must be refused as ambiguous: {err}"
            );
        }
    }

    /// A BLANK ID NAMES NO ITEM. `job_edge_resolves` treats an empty
    /// candidate as "no claim to check" (migration 104), so a blank id
    /// would pass the ref check and record nothing — the exact invisible
    /// omission this guard exists to stop.
    #[test]
    fn a_blank_item_id_is_refused_like_no_answer_at_all() {
        for flag in ["backlog", "partial"] {
            let mut p = park_full();
            if flag == "backlog" {
                p.backlog_item = Some("  ".into());
            } else {
                p.partial_item = Some("  ".into());
            }
            let err = p.require_item_answer().unwrap_err().to_string();
            assert!(err.contains("names no item"), "{flag}: {err}");
        }
    }

    /// An item answer alone is still park intent: it opts into auto-park,
    /// so the four receipt fields are still required.
    #[test]
    fn an_item_answer_alone_is_still_park_intent() {
        let p = ParkIntent {
            no_item: Some("asked in chat".into()),
            ..Default::default()
        };
        assert!(!p.is_empty());
        assert!(p.require_complete().is_err(), "the four are still needed");
    }

    /// `--hold` marks a green as deliberately waiting. It needs a reason
    /// (the marker is the reason), with park intent or without it.
    #[test]
    fn a_hold_needs_a_reason() {
        let plain = ParkIntent::default();
        assert_eq!(hold_guard(None, &plain).unwrap(), None);
        assert_eq!(
            hold_guard(Some("  lands at the next dev-pod restart "), &plain).unwrap(),
            Some("lands at the next dev-pod restart".to_string())
        );
        for park in [plain, park_full()] {
            let err = hold_guard(Some("   "), &park).unwrap_err().to_string();
            assert!(err.contains("needs a reason"), "{err}");
        }
    }

    /// A HOLD RIDES BESIDE PARK INTENT (backlog 486dde37). A trust-
    /// boundary car waits for its adversarial review, and until
    /// 2026-09-26 the pair was refused: the car either auto-parked
    /// unheld and could board on depth before the operator's `boss
    /// hold` landed (the dock boards within minutes), or was gated held
    /// and parked by hand later through a verb that carries no probe and
    /// no partial item. Three trust-boundary cars hit it in one day. The
    /// pair is accepted now: the gate-run carries both, and auto-park
    /// files the car with the reason already on its review step.
    #[test]
    fn a_hold_combines_with_park_intent_and_keeps_its_reason() {
        assert_eq!(
            hold_guard(
                Some(" trust-boundary car: adversarial review "),
                &park_full()
            )
            .unwrap(),
            Some("trust-boundary car: adversarial review".to_string())
        );
        // A partial park intent is still park intent, and still combines.
        let partial = ParkIntent {
            summary: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(
            hold_guard(Some("waiting"), &partial).unwrap(),
            Some("waiting".to_string())
        );
    }

    /// THE RACE THIS CLOSES. `boss gate` printed "`boss gate --wait`
    /// follows it", and following that advice created a SECOND Job
    /// against the same reused packet. Two Jobs then raced to report
    /// one verdict: one died at 70s, the other went green, and the
    /// `--wait` guard recorded the packet as `lost` while the gate that
    /// actually ran was passing (5703c784).
    #[test]
    fn a_running_job_is_found_so_a_second_is_never_created() {
        let running = "gate-2cn2l   <none>   <none>";
        assert_eq!(live_gates(running), vec!["gate-2cn2l".to_string()]);
    }

    #[test]
    fn rejoin_observes_terminal_jobs_and_refuses_multiple_native_identities() {
        for rows in [
            "gate-original 1 <none>",
            "gate-original <none> 1",
            "gate-original <none> <none>",
        ] {
            assert_eq!(gate_rejoin_job(rows).unwrap(), Some("gate-original".into()));
        }
        assert!(gate_rejoin_job("gate-original 1 <none>\ngate-second <none> <none>").is_err());
        assert!(gate_rejoin_job("gate-one <none> <none>\ngate-two <none> <none>").is_err());
        assert_eq!(gate_rejoin_job("").unwrap(), None);
    }

    #[test]
    fn a_finished_job_is_not_live() {
        assert!(live_gates("gate-abc12   1   <none>").is_empty());
        assert!(live_gates("gate-abc12   <none>   1").is_empty());
        assert!(live_gates("").is_empty());
    }

    /// A packet that was gated before and is being gated again has both
    /// a finished Job and a live one. The live one is the answer.
    #[test]
    fn a_finished_job_does_not_hide_a_live_one() {
        let rows = "gate-old11   1   <none>\ngate-new22   <none>   <none>";
        assert_eq!(live_gates(rows), vec!["gate-new22".to_string()]);
    }

    /// Concurrent gates are ALL reported, in order — the crowd refusal
    /// names them, and a bound that miscounts admits past the node.
    #[test]
    fn every_live_gate_is_counted_not_just_the_first() {
        let rows = "gate-feat-x-ab1   <none>   <none>\n\
                    gate-done-cd2     1        <none>\n\
                    gate-fix-y-ef3    <none>   <none>";
        assert_eq!(
            live_gates(rows),
            vec!["gate-feat-x-ab1".to_string(), "gate-fix-y-ef3".to_string()]
        );
    }

    // ---------------------------------------------------------------
    // THE QUEUE (backlog fd217c65). Measured 2026-09-08: 24 green
    // gates, 6 red — and 21 launches REFUSED at the bound, each of
    // which filed a gate-run packet and closed it `lost` ("environment
    // died"). Nothing died. Five builders then hand-rolled five
    // five-minute retry loops; two collided on a shared script and one
    // outlived the session that made it and re-gated an already-green
    // branch. Both halves of the fix are pinned below.
    // ---------------------------------------------------------------

    /// A manifest whose /gate-target is a per-run emptyDir — the shipped
    /// shape — with the placeholders still in place.
    fn parallel_manifest() -> String {
        [
            "apiVersion: v1",
            "kind: PersistentVolumeClaim",
            "metadata: {name: gate-seed}",
            "---",
            "apiVersion: batch/v1",
            "kind: Job",
            "metadata: {generateName: gate-$GATE_NAME_HINT-, labels: {boss.dev/packet: $GATE_RUN_JOB_ID}}",
            "spec:",
            "  template:",
            "    spec:",
            "      containers:",
            "        - name: gate",
            "          args: [$GATE_BRANCH, $GATE_RUN_JOB_ID, $GATE_MODE]",
            "          volumeMounts:",
            "            - {name: workspace, mountPath: /gate-target}",
            "            - {name: seed, mountPath: /gate-seed}",
            "      volumes:",
            "        - name: workspace",
            "          emptyDir: {}",
            "        - name: seed",
            "          persistentVolumeClaim: {claimName: gate-seed}",
        ]
        .join("\n")
    }

    /// PART 1, THE STRUCTURAL HALF: every refusal is a value computed
    /// from observations taken BEFORE a packet is filed. There is no
    /// `Admission` arm that means "file a packet, then close it" — which
    /// is what produced 21 phantom `lost` gate-runs in one day.
    #[test]
    fn a_free_slot_admits_a_launch() {
        assert!(matches!(
            admission(
                &["gate-a".to_string()],
                3,
                false,
                "infra/gate-runner/gate-runner.yaml",
                0,
                &[]
            ),
            Admission::Launch
        ));
    }

    /// PART 2: THE BOUND QUEUES. A caller that will wait takes a place
    /// in line instead of being turned away to write its own retry loop.
    #[test]
    fn the_bound_queues_a_waiting_caller_instead_of_refusing() {
        let live = vec!["gate-a".to_string(), "gate-b".into(), "gate-c".into()];
        assert!(
            matches!(
                admission(&live, 3, false, "m.yaml", 0, &[]),
                Admission::Queue(_)
            ),
            "at the bound the gate takes a place in line"
        );
    }

    /// THE BOUND'S MESSAGE REACHES THE OPERATOR (review 19fde614 F1). At
    /// the bound the gate is filed and queued, and the line the operator
    /// reads at acceptance says so: QUEUED, the running gates, and where
    /// the bound lives (the gates station's gate_hosts). Until this the
    /// message reached only a unit test: `admission` kept whether it
    /// existed and dropped its words, and the accepted line was the same
    /// below and at the bound.
    #[test]
    fn a_gate_at_the_bound_is_accepted_queued_naming_the_gates_and_gate_hosts() {
        let live: Vec<String> = vec![
            "gate-feat-x-ab1".into(),
            "gate-fix-y-ef3".into(),
            "gate-fix-z-0c9".into(),
        ];
        let Admission::Queue(why) = admission(&live, 3, false, "m.yaml", 0, &[]) else {
            panic!("at the bound the gate queues")
        };
        let said = accepted_line("0448698f", "2026-12-10T02:30:00Z", "agent-x", Some(&why));
        assert!(
            said.starts_with(
                "boss gate: durable submission 0448698f accepted 2026-12-10T02:30:00Z by agent-x"
            ),
            "{said}"
        );
        for named in [
            "QUEUED",
            "gate-feat-x-ab1",
            "gate-fix-z-0c9",
            "gate_hosts",
            "infra/platform/stations/gates.toml",
        ] {
            assert!(said.contains(named), "missing {named}: {said}");
        }
        assert!(
            !said.to_lowercase().contains("refus"),
            "a queued gate was filed, not refused: {said}"
        );
        let below = accepted_line("0448698f", "2026-12-10T02:30:00Z", "agent-x", None);
        assert!(
            !below.contains("QUEUED") && !below.contains("gate_hosts"),
            "below the bound the accepted line is the plain one: {below}"
        );
    }

    /// THE LEGACY SHARED WORKSPACE NEVER QUEUES. Queueing it would only
    /// postpone the receipt-crossing of 2026-08-24 to when the place
    /// comes due; the old law is absolute, so it refuses outright.
    #[test]
    fn a_shared_workspace_refuses_and_is_never_queued() {
        let Admission::Refuse(why) =
            admission(&["gate-a".to_string()], 3, true, "old-runner.yaml", 0, &[])
        else {
            panic!("a shared workspace beside a live gate refuses")
        };
        assert!(why.contains("old-runner.yaml"), "{why}");
        assert!(why.contains("2026-08-24"), "{why}");
        // Alone, the legacy shape still gates.
        assert!(matches!(
            admission(&[], 3, true, "old-runner.yaml", 0, &[]),
            Admission::Launch
        ));
    }

    fn queued_run(id: &str, at: &str, heartbeat: Option<&str>) -> Value {
        let mut md = json!({ "branch": "feat/x", "sha": "0448698f", QUEUED_AT: at });
        if let Some(h) = heartbeat {
            md[QUEUE_HEARTBEAT_AT] = json!(h);
        }
        json!({ "id": id, "metadata": md })
    }

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .expect("test stamp")
            .with_timezone(&chrono::Utc)
    }

    /// THE ORDER IS THE SYSTEM OF RECORD'S, NOT EACH BUILDER'S. Oldest
    /// place first, and a run that is actually gating (no `queued_at`)
    /// is not in the line at all.
    #[test]
    fn the_queue_is_oldest_first_and_holds_only_waiting_runs() {
        let now = at("2026-09-08T20:00:00Z");
        let open = vec![
            queued_run("later", "2026-09-08T19:59:00Z", None),
            json!({ "id": "gating", "metadata": { "branch": "feat/y" } }),
            queued_run("earlier", "2026-09-08T19:58:00Z", None),
        ];
        assert_eq!(
            queue_order(&open, now, QUEUE_PLACE_TTL_SECS),
            vec!["earlier".to_string(), "later".to_string()]
        );
    }

    /// EVERY JOB IS COUNTED, IN ANY STATE. The orphan settle asks whether
    /// ANY gate Job carries a packet — a live one is still gating, a
    /// Failed one is the observer's to settle from its condition — so the
    /// read names every row, not only the live ones `live_gates` keeps.
    /// kubectl says "No resources found" on stderr, so none is an empty
    /// stdout.
    #[test]
    fn every_job_row_is_named_whatever_its_state() {
        let table = "gate-fix-a-x7k2p   1        <none>\n\ngate-fix-a-9qz4m   <none>   1\n\
                     gate-fix-a-live1   <none>   <none>\n";
        assert_eq!(
            job_names(table),
            vec!["gate-fix-a-x7k2p", "gate-fix-a-9qz4m", "gate-fix-a-live1"]
        );
        assert!(job_names("").is_empty());
        assert!(job_names("\n  \n").is_empty());
    }

    /// A PLACE HELD BY A DEAD SESSION EXPIRES. This is the orphan the
    /// detached retry loops made: a builder's model ran out of credits
    /// and its loop kept gating. A place in line is held by a LIVE
    /// process — it heartbeats, and when the heartbeat stops the place
    /// is skipped so the queue behind it moves.
    #[test]
    fn a_place_whose_holder_stopped_heartbeating_is_skipped() {
        let now = at("2026-09-08T20:00:00Z");
        let open = vec![
            queued_run("dead", "2026-09-08T18:00:00Z", Some("2026-09-08T18:02:00Z")),
            queued_run(
                "alive",
                "2026-09-08T19:50:00Z",
                Some("2026-09-08T19:59:40Z"),
            ),
        ];
        assert_eq!(
            queue_order(&open, now, QUEUE_PLACE_TTL_SECS),
            vec!["alive".to_string()],
            "the dead place must not hold the head of the queue forever"
        );
    }

    /// A LONG BUT LIVE WAIT KEEPS ITS PLACE. Fourth in line is over an
    /// hour; the heartbeat, not the age of the place, is what keeps it.
    #[test]
    fn a_fresh_heartbeat_keeps_an_hours_long_wait_in_line() {
        let now = at("2026-09-08T21:00:00Z");
        let open = vec![queued_run(
            "patient",
            "2026-09-08T19:00:00Z",
            Some("2026-09-08T20:59:30Z"),
        )];
        assert_eq!(
            queue_order(&open, now, QUEUE_PLACE_TTL_SECS),
            vec!["patient".to_string()]
        );
    }

    /// A stamp that does not parse is no stamp — the place is not
    /// counted rather than guessed into the head of the line.
    #[test]
    fn an_unparseable_place_is_not_in_the_queue() {
        let now = at("2026-09-08T20:00:00Z");
        let open = vec![queued_run("bad", "yesterday", None)];
        assert!(queue_order(&open, now, QUEUE_PLACE_TTL_SECS).is_empty());
    }

    /// A PLACE NOBODY HOLDS IS A STRAND, NOT A QUEUE (76d41004).
    /// Measured 2026-09-10 22:41–22:51Z: a `--wait` poller was killed
    /// for memory while its run was queued, and the packet sat open with
    /// no Job and no holder for ten minutes — rendered, the whole time,
    /// exactly like a run patiently waiting its turn.
    #[test]
    fn a_durable_owner_is_not_abandoned_when_its_client_disappears() {
        let mut run = queued_run(
            "durable",
            "2026-09-08T18:00:00Z",
            Some("2026-09-08T18:02:00Z"),
        );
        run["metadata"]["gate_submission"] =
            json!({"unknown":"requires original receipt reconciliation"});
        assert!(
            abandoned_places(&[run], at("2026-09-09T20:00:00Z"), QUEUE_PLACE_TTL_SECS).is_empty()
        );
    }

    #[test]
    fn a_queued_place_whose_holder_died_is_abandoned() {
        let now = at("2026-09-08T20:00:00Z");
        let open = vec![
            queued_run("dead", "2026-09-08T18:00:00Z", Some("2026-09-08T18:02:00Z")),
            queued_run(
                "alive",
                "2026-09-08T19:50:00Z",
                Some("2026-09-08T19:59:40Z"),
            ),
            json!({ "id": "gating", "metadata": { "branch": "feat/y" } }),
        ];
        let found = abandoned_places(&open, now, QUEUE_PLACE_TTL_SECS);
        assert_eq!(
            found.iter().map(|p| p.packet.as_str()).collect::<Vec<_>>(),
            vec!["dead"],
            "only the place with no live holder is abandoned"
        );
        assert_eq!(found[0].branch, "feat/x");
        // The head the place queued at — what `boss orient` asks main
        // about, because a landed branch is usually a deleted one
        // (backlog e9cdd83f).
        assert_eq!(found[0].sha, "0448698f");
        assert_eq!(
            found[0].idle_secs,
            Some(118 * 60),
            "idle is measured from the last heartbeat, not from the place"
        );
    }

    /// THE THRESHOLD IS NOT A GUESS ABOUT GATE DURATION. A place can be
    /// legitimately queued for over an hour (cap 12, bound 3, measured
    /// median 15.7 min / p90 25.8 min / max 135.8 over the 200 most
    /// recent runs, 2026-09-11), so any age-based threshold that avoids
    /// false alarms is ~100 minutes wide and still misses the tail. The
    /// heartbeat answers the question directly and in 300s.
    #[test]
    fn an_hours_long_wait_with_a_live_holder_is_not_abandoned() {
        let now = at("2026-09-08T21:00:00Z");
        let open = vec![queued_run(
            "patient",
            "2026-09-08T19:00:00Z",
            Some("2026-09-08T20:59:30Z"),
        )];
        assert!(
            abandoned_places(&open, now, QUEUE_PLACE_TTL_SECS).is_empty(),
            "two hours in line with a fresh heartbeat is a healthy queue"
        );
    }

    /// A PLACE JUST TAKEN IS HELD. The retired waiter wrote the
    /// ordering key and the first heartbeat together, but a packet whose
    /// heartbeat key is somehow absent is dated from the place itself —
    /// the same fallback `queue_order` makes, or the two predicates would
    /// disagree about the same run.
    #[test]
    fn a_place_just_taken_is_not_abandoned_for_want_of_a_heartbeat() {
        let now = at("2026-09-08T20:00:00Z");
        let fresh = vec![queued_run("new", "2026-09-08T19:59:50Z", None)];
        assert!(abandoned_places(&fresh, now, QUEUE_PLACE_TTL_SECS).is_empty());
        let old = vec![queued_run("never-beat", "2026-09-08T18:00:00Z", None)];
        assert_eq!(
            abandoned_places(&old, now, QUEUE_PLACE_TTL_SECS).len(),
            1,
            "a place taken two hours ago that never beat once has no holder"
        );
    }

    /// ONE DEFINITION OF "IN LINE", AND ABANDONED IS ITS COMPLEMENT
    /// (§9a). Every run carrying the queued marker is either in
    /// `queue_order` or abandoned — never both, never neither. Written as
    /// a partition so the two readers cannot drift: a change to the TTL,
    /// the stamp parsing, or the heartbeat fallback moves runs from one
    /// side to the other and keeps the sum.
    #[test]
    fn every_queued_run_is_either_in_line_or_abandoned() {
        let now = at("2026-09-08T20:00:00Z");
        let open = vec![
            queued_run(
                "alive",
                "2026-09-08T19:59:00Z",
                Some("2026-09-08T19:59:40Z"),
            ),
            queued_run("dead", "2026-09-08T18:00:00Z", Some("2026-09-08T18:02:00Z")),
            // An unparseable stamp is marked queued, so the yard shows it
            // queued, and `queue_order` cannot see it: nothing will ever
            // launch it. That is the strand, not a third category.
            queued_run("bad", "yesterday", None),
            // Not marked: a run actually gating. In neither set.
            json!({ "id": "gating", "metadata": { "branch": "feat/y" } }),
        ];
        let in_line = queue_order(&open, now, QUEUE_PLACE_TTL_SECS);
        let abandoned: Vec<String> = abandoned_places(&open, now, QUEUE_PLACE_TTL_SECS)
            .into_iter()
            .map(|p| p.packet)
            .collect();
        for id in ["alive", "dead", "bad"] {
            let queued = in_line.iter().any(|i| i == id);
            let stranded = abandoned.iter().any(|i| i == id);
            assert!(
                queued ^ stranded,
                "{id}: in line {queued}, abandoned {stranded} — a marked run is exactly one"
            );
        }
        assert!(!abandoned.iter().any(|i| i == "gating"));
        assert_eq!(
            abandoned,
            vec!["bad".to_string(), "dead".to_string()],
            "oldest readable place first, unreadable stamps first of all"
        );
    }

    /// THE RECOVERY MUST NOT COST THE PARK INTENT, which is why the
    /// report names whether there is one: a re-gate that reuses the packet
    /// deletes it unless the command states it again (backlog 94b19ac0).
    #[test]
    fn an_abandoned_place_says_whether_a_car_is_owed() {
        let now = at("2026-09-08T20:00:00Z");
        let mut with_intent = queued_run("owed", "2026-09-08T18:00:00Z", None);
        with_intent["metadata"]["park_summary"] = json!("A queued gate does not need its waiter");
        let plain = queued_run("plain", "2026-09-08T18:00:00Z", None);
        let found = abandoned_places(&[with_intent, plain], now, QUEUE_PLACE_TTL_SECS);
        let owed: std::collections::BTreeMap<&str, bool> = found
            .iter()
            .map(|p| (p.packet.as_str(), p.owed_car.is_some()))
            .collect();
        assert!(owed["owed"], "this strand is also an unfiled car");
        assert!(!owed["plain"]);
    }

    /// A BARE RE-GATE SUBMITS NO CAR TEXT, whatever the packet it picks up
    /// had saved: the submission's own patch deletes every key this
    /// command does not state (backlog 94b19ac0). This test used to read
    /// `metadata_patch` alone, which is empty, and called the saved text
    /// kept. `boss orient` tells an operator to state it again.
    #[test]
    fn a_bare_regate_deletes_the_car_text_a_reused_packet_had_saved() {
        let bare = ParkIntent::default();
        assert!(bare.is_empty() && bare.require_complete().is_ok());
        let mut packet = park_full().metadata_patch().unwrap();
        assert!(boss_jobs::stranded::park_intent(&packet));
        for (key, value) in submitted_park(&bare.metadata_patch().unwrap()) {
            // The metadata door's merge: a null deletes the key.
            assert!(value.is_null(), "{key}");
            packet.as_object_mut().unwrap().remove(&key);
        }
        assert_eq!(packet, json!({}), "nothing saved reaches the gate");
    }

    /// D3 OF DESIGN 42279fb2 (backlog 4890165b): a parked car the dock is
    /// waiting to re-gate stands AHEAD of every builder place. Measured
    /// 2026-09-25 over ten trains: 42 of 58 left-behind rows read "waiting
    /// for a gate slot", because a builder re-polls every 30 s and the dock
    /// asked once a window. A slot one dock re-gate is waiting for is not a
    /// builder's slot; the one after it is.
    #[test]
    fn a_dock_regate_waiting_for_a_slot_goes_before_the_head_of_the_line() {
        assert!(
            !admits(2, 1, 3, Requester::Car),
            "the one free slot is the dock's, not the head of the line's"
        );
        assert!(
            admits(1, 1, 3, Requester::Car),
            "two free slots: the dock takes one, the head of the line the other"
        );
        assert!(
            !admits(1, 2, 3, Requester::Car),
            "and a second claim still waits"
        );
        assert!(
            admits(2, 0, 3, Requester::Car),
            "no dock waiting is the line exactly as before"
        );
    }

    /// The same order at the door: a builder that arrives below the bound
    /// while the dock is waiting for that slot takes a place in line
    /// rather than launching into it, and the crowd it reads names the
    /// dock as the reason, not running gates it cannot see.
    #[test]
    fn a_builder_arriving_below_the_bound_queues_behind_a_waiting_dock() {
        let live = vec!["gate-a".to_string(), "gate-b".into()];
        assert!(
            matches!(
                admission(&live, 3, false, "m.yaml", 1, &[]),
                Admission::Queue(_)
            ),
            "the free slot is the dock's: a waiting builder queues"
        );
        let why = crowd_queue(&live, &[], 1, 3).expect("the dock is a crowd");
        assert!(why.contains("dock"), "the crowd names the dock: {why}");
        assert!(
            matches!(
                admission(&live, 3, false, "m.yaml", 0, &[]),
                Admission::Launch
            ),
            "no dock waiting launches exactly as before"
        );
        // A waiting train is the same claim, and goes first (design
        // 1e787fc2): the free slot is the train's.
        let train = vec!["PR train 2026-10-10 07:09".to_string()];
        assert!(
            matches!(
                admission(&live, 3, false, "m.yaml", 0, &train),
                Admission::Queue(_)
            ),
            "the free slot is the waiting train's: a waiting builder queues"
        );
    }

    fn parked(id: &str, waiting: Option<Value>) -> Value {
        let mut md = json!({ "branch": format!("feat/{id}") });
        if let Some(w) = waiting {
            md[DOCK_WAITING] = w;
        }
        json!({ "id": id, "metadata": md })
    }

    /// The refresh rule's last firing, as the cadence door answers it.
    fn firing(fired_at: &str, rc: Option<i32>) -> boss_jobs::cadence::LastFiring {
        boss_jobs::cadence::LastFiring {
            firing_id: format!("cadence:{DOCK_REFRESH_RULE}:{fired_at}"),
            fired_at: at(fired_at),
            rc,
            observations: None,
            board_decision: None,
        }
    }

    /// Design 38f3a488 D1: a claim is `{main, since}` and records when the
    /// car STARTED waiting, so its age says nothing about whether anyone
    /// still holds it. What a claim needs is a main and a `since` that
    /// parses; the old heartbeat shape (`at`) is no claim, and neither is
    /// garbage — never a guess into the head of the line.
    #[test]
    fn a_dock_claim_is_a_main_and_the_instant_it_began_waiting() {
        let cars = vec![
            parked(
                "old",
                Some(dock_waiting_stamp("77bf499e", at("2026-09-25T20:00:00Z"))),
            ),
            parked("none", None),
            parked("cleared", Some(Value::Null)),
            parked(
                "heartbeat",
                Some(json!({"main": "77bf499e", "at": "2026-09-25T22:29:00Z"})),
            ),
            parked(
                "garbage",
                Some(json!({"main": "77bf499e", "since": "soon"})),
            ),
            parked("no-main", Some(json!({"since": "2026-09-25T22:29:00Z"}))),
        ];
        assert_eq!(dock_claims(&cars), 1, "only the {{main, since}} claim");
        assert_eq!(
            dock_claim(&cars[0]),
            Some(("77bf499e", at("2026-09-25T20:00:00Z")))
        );
        assert_eq!(dock_claims(&[]), 0);
    }

    /// Design 38f3a488 D2: a claim written once is alive exactly while the
    /// conductor is still walking the dock — read off the refresh rule's
    /// own last firing, not a per-car heartbeat in the audit log. A claim
    /// from hours ago counts while the refresh fired inside the TTL; a
    /// stale firing (a stopped conductor), no firing at all, or a failed
    /// one counts none, and says why, so the line never waits on a ghost
    /// (the fd217c65 rule, for the dock).
    #[test]
    fn a_dock_claim_counts_only_while_the_refresh_rule_is_firing() {
        let now = at("2026-09-25T22:30:00Z");
        let cars = vec![
            parked(
                "hours-old",
                Some(dock_waiting_stamp("77bf499e", at("2026-09-25T19:00:00Z"))),
            ),
            parked(
                "recent",
                Some(dock_waiting_stamp("77bf499e", at("2026-09-25T22:28:00Z"))),
            ),
            parked("none", None),
        ];
        let fresh = firing("2026-09-25T22:28:30Z", Some(0));
        assert_eq!(
            dock_waiting(&cars, &[], &[], Some(&fresh), now, QUEUE_PLACE_TTL_SECS),
            Ok(2),
            "a fresh, clean firing counts every claim, however old"
        );
        let running = firing("2026-09-25T22:29:50Z", None);
        assert_eq!(
            dock_waiting(&cars, &[], &[], Some(&running), now, QUEUE_PLACE_TTL_SECS),
            Ok(2),
            "rc null is a refresh still in flight, not a failure"
        );
        let stale = firing("2026-09-25T22:20:00Z", Some(0));
        let why = dock_waiting(&cars, &[], &[], Some(&stale), now, QUEUE_PLACE_TTL_SECS)
            .expect_err("a stale firing counts none");
        assert!(
            why.contains("600s ago") && why.contains("2 dock claim"),
            "names the age and what it did not count: {why}"
        );
        let why = dock_waiting(&cars, &[], &[], None, now, QUEUE_PLACE_TTL_SECS)
            .expect_err("no firing counts none");
        assert!(why.contains("no recorded firing"), "{why}");
        let failed = firing("2026-09-25T22:29:00Z", Some(1));
        let why = dock_waiting(&cars, &[], &[], Some(&failed), now, QUEUE_PLACE_TTL_SECS)
            .expect_err("a failed refresh keeps no claim current");
        assert!(why.contains("exited 1"), "{why}");
        assert_eq!(
            dock_waiting(
                &[parked("none", None)],
                &[],
                &[],
                None,
                now,
                QUEUE_PLACE_TTL_SECS
            ),
            Ok(0),
            "no claims: nothing to judge, nothing to say"
        );
    }

    /// The dock retains its place through a three-hour train, not an idle bay.
    #[test]
    fn a_dock_place_uses_no_bay_until_the_track_clears() {
        let now = at("2026-11-01T21:30:00Z");
        let cars = vec![parked(
            "oldest",
            Some(dock_waiting_stamp("old-main", at("2026-11-01T18:00:00Z"))),
        )];
        let original = cars.clone();
        let fresh = firing("2026-11-01T21:29:50Z", Some(0));
        let mut trains =
            vec![json!({"id":"train", "steps":[{"spec_slug":"merged", "status":"pending"}]})];
        let during =
            dock_waiting(&cars, &trains, &[], Some(&fresh), now, QUEUE_PLACE_TTL_SECS).unwrap();
        assert!(
            admits(1, during, 2, Requester::Car),
            "a train uses one bay; the queued car takes the spare"
        );
        assert!(matches!(
            admission(&["train-gate".into()], 2, false, "m.yaml", during, &[]),
            Admission::Launch
        ));
        trains[0]["steps"][0]["status"] = json!("completed");
        for _ in 0..2 {
            let clear =
                dock_waiting(&cars, &trains, &[], Some(&fresh), now, QUEUE_PLACE_TTL_SECS).unwrap();
            assert_eq!(
                clear, 1,
                "the old claim immediately regains first place without another refresh"
            );
            assert!(
                !admits(1, clear, 2, Requester::Car),
                "a newer builder cannot consume the dock's first free bay"
            );
            assert_eq!(
                cars, original,
                "priority reads conserve claim identity and age"
            );
        }
    }

    /// Backlog 4ec28c34, measured on car 2ea4db6f: its claim stood from
    /// 23:30Z on 2026-11-05 to 02:21Z, and the bay that freed was twice
    /// the track train's OWN gate, ending seconds before that train
    /// merged — train gate d80f8dff gave its verdict 00:16:57, builder
    /// 539d124e launched 00:17:18, the track cleared 00:17:27 (dcce1b8a
    /// 01:26:10, builder cbaccfc4 01:26:57, clear 01:27:03). A train
    /// whose gate has left its bay holds none and is about to clear the
    /// track, so the dock's claim counts from then; while its gate runs,
    /// or when it never ran one, the claim keeps its place and no bay
    /// (e8ecf9d1).
    #[test]
    fn a_dock_claim_counts_once_the_track_train_has_left_its_bay() {
        let now = at("2026-11-06T00:17:18Z");
        let cars = vec![parked(
            "2ea4db6f",
            Some(dock_waiting_stamp("1ae3523b", at("2026-11-05T23:30:17Z"))),
        )];
        let fresh = firing("2026-11-06T00:16:00Z", Some(0));
        let gate = "d80f8dff-1111-4222-8333-444455556666";
        let its_job = "gate-d80f8dff111142228333444455556666".to_string();
        let builder = "gate-539d124e930e47d0b32ab972486b383a".to_string();
        let train = |md: Value| {
            json!({"id": "96e7c86d", "metadata": md,
                   "steps": [{"spec_slug": "merged", "status": "pending"}]})
        };
        let ran = train(json!({
            crate::train_gate::KEY_RUN: gate,
            crate::train_gate_reuse::KEY_REUSE: {"decision": "regate"},
        }));
        let count = |trains: &[Value], live: &[String]| {
            dock_waiting(&cars, trains, live, Some(&fresh), now, QUEUE_PLACE_TTL_SECS).unwrap()
        };
        assert_eq!(
            count(
                std::slice::from_ref(&ran),
                &[its_job.clone(), builder.clone()]
            ),
            0,
            "its gate still holds a bay: the claim waits without idling the spare"
        );
        let after = count(std::slice::from_ref(&ran), std::slice::from_ref(&builder));
        assert_eq!(after, 1, "the track train has left its bay");
        assert!(
            !admits(1, after, 2, Requester::Car),
            "a newer builder must not take the bay the track train just freed"
        );
        for md in [
            json!({}),
            json!({ crate::train_gate::KEY_BOUND_WAIT: "2 gate(s) running of 2" }),
            json!({ crate::train_gate::KEY_RUN: "" }),
            json!({
                crate::train_gate::KEY_RUN: gate,
                crate::train_gate_reuse::KEY_REUSE: {"decision": "reused"},
            }),
        ] {
            assert_eq!(
                count(&[train(md.clone())], std::slice::from_ref(&builder)),
                0,
                "a train with no gate of its own on a bay frees none: {md}"
            );
        }
    }

    /// The workspace-shape guard runs BEFORE a packet exists, which
    /// means it reads the manifest rather than the rendered Job. Same
    /// answer either way — substitution never touches a mount.
    #[test]
    fn the_workspace_shape_reads_the_same_before_and_after_substitution() {
        let m = parallel_manifest();
        let doc = job_document(&m).expect("the manifest has a Job");
        let rendered = render_job(&m, "feat/x", "packet-1", "--auto").expect("renders");
        assert_eq!(pvc_backed_workspace(&doc), pvc_backed_workspace(&rendered));
        assert!(
            !pvc_backed_workspace(&doc),
            "the shipped shape is an emptyDir"
        );
        assert!(!doc.contains("kind: PersistentVolumeClaim"));
    }

    /// THE BOUND, below and at. Below: silence (None), because gates in
    /// parallel is now the designed state, not an anomaly to warn about.
    /// At: the queue's reason, NAMING the running gates — the operator's
    /// next verb targets one of them.
    #[test]
    fn the_crowd_queue_fires_at_the_bound_and_names_the_gates() {
        let live: Vec<String> = vec!["gate-feat-x-ab1".into(), "gate-fix-y-ef3".into()];
        assert_eq!(
            crowd_queue(&live, &[], 0, 3),
            None,
            "below the bound is silence"
        );

        let msg = crowd_queue(&live, &[], 0, 2).expect("at the bound queues");
        assert!(msg.contains("gate-feat-x-ab1"), "{msg}");
        assert!(msg.contains("gate-fix-y-ef3"), "{msg}");
        // The bound has ONE home since design f0a10a23 car 1: the gates
        // station's gate_hosts. The env override that could tighten it is
        // gone (backlog 33fbff95), so the queue's reason names where the
        // number lives, or the bound reads as a wall.
        assert!(
            msg.contains("gate_hosts") && !msg.contains("BOSS_GATE_MAX_CONCURRENT"),
            "the reason must name the gates station's gate_hosts, not a retired override: {msg}"
        );
        assert!(
            crowd_queue(&live, &[], 0, 1).is_some(),
            "past the bound queues too (gates launched before a lower bound was set)"
        );
    }

    #[test]
    fn an_idle_cluster_admits_even_at_bound_one() {
        assert_eq!(crowd_queue(&[], &[], 0, 1), None);
    }

    /// THE ONE DEFINITION OF ADMISSION, both callers (design 1e787fc2,
    /// backlog 0f4224bc). The bound is the TOTAL of running gate Jobs:
    /// a train is refused at it like a car — on 2026-09-28 and again on
    /// 2026-10-10 a train launched as the bound+1th Job five times in
    /// ten hours — and its priority is a place, not overage: a waiting
    /// train stands ahead of every car, so the bay that frees is its.
    /// Main's full gate (backlog 77596188) is admitted like a car — a
    /// waiting train stands ahead of it — and it is the one launch that
    /// runs unscoped: its mode is the empty one `normalize_mode` calls a
    /// full gate, where a car's and a train's stay `--auto`.
    #[test]
    fn mains_full_gate_is_admitted_like_a_car_and_runs_unscoped() {
        assert!(admits(2, 0, 3, Requester::MainFull));
        assert!(!admits(2, 1, 3, Requester::MainFull));
        assert!(!admits(3, 0, 3, Requester::MainFull));
        assert_eq!(Requester::MainFull.mode(), "");
        assert_eq!(normalize_mode(Requester::MainFull.mode()).unwrap(), "");
        assert_eq!(Requester::Car.mode(), "--auto");
        assert_eq!(Requester::Train.mode(), "--auto");
    }

    #[test]
    fn main_priority_distinguishes_a_truncated_history_from_an_empty_one() {
        assert!(gate_priority_rows(Some(json!({"data": [], "total": 1})), 3).is_err());
        assert!(gate_priority_rows(Some(json!({"data": []})), 3).is_err());
        assert!(
            gate_priority_rows(Some(json!({"data": [], "total": 0})), 3)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            gate_priority_rows(Some(json!({"data": [{}, {}, {}], "total": 5})), 3)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn a_train_is_refused_at_the_bound_and_a_waiting_train_goes_first() {
        assert!(
            !admits(3, 0, 3, Requester::Train),
            "a train at the bound waits: the bound counts every gate"
        );
        assert!(
            !admits(3, 0, 3, Requester::Car),
            "a car at the bound waits, as before"
        );
        assert!(
            admits(2, 0, 3, Requester::Train),
            "a train is admitted when a bay is free"
        );
        assert!(
            admits(2, 5, 3, Requester::Train),
            "nothing stands ahead of a train: a free bay is its, whatever the line"
        );
        assert!(
            admits(2, 0, 3, Requester::Car),
            "below the bound with nothing ahead a car is admitted"
        );
        assert!(
            !admits(2, 1, 3, Requester::Car),
            "one bay free and a train waiting: the bay is the train's"
        );
        // The car-side readers of the bound are that predicate:
        // `crowd_queue` queues at the bound and when a waiting train
        // claims the last free bay, naming the train; the resident
        // supervisor counts the claims ahead of a request the same way.
        let live: Vec<String> = vec!["a".into(), "b".into(), "c".into()];
        assert!(crowd_queue(&live, &[], 0, 3).is_some());
        let two: Vec<String> = vec!["a".into(), "b".into()];
        assert_eq!(crowd_queue(&two, &[], 0, 3), None);
        let train = vec!["PR train 2026-10-10 07:09".to_string()];
        let why = crowd_queue(&two, &train, 0, 3).expect("the train's bay is not a car's");
        assert!(
            why.contains("PR train 2026-10-10 07:09") && why.contains("goes first"),
            "the queue's reason names the waiting train: {why}"
        );
        assert!(!admits(3, 0, 3, Requester::Car));
        assert!(admits(2, 0, 3, Requester::Car) && !admits(2, 1, 3, Requester::Car));
        assert!(
            !admits(2, 1, 3, Requester::Car),
            "a waiting train is a claim ahead"
        );
    }

    /// The claim a waiting train holds is read off the system of record:
    /// an open train carrying `train_gate_bound_wait` and no recorded
    /// gate-run. A train whose gate is filed, or one with a blank claim,
    /// holds no place. A retryable launch fault has an explicit place
    /// (812a6ed8); a wait REASON alone still grants none (82071657).
    #[test]
    fn a_train_claims_a_bay_only_with_an_explicit_unfiled_place() {
        let train = |title: &str, md: Value| json!({ "title": title, "metadata": md });
        let trains = vec![
            train(
                "waiting",
                json!({
                    "train_gate_wait_reason": "the cluster is at its gate bound",
                    "train_gate_bound_wait": "the cluster is at its gate bound",
                }),
            ),
            train(
                "filed",
                json!({ "train_gate_bound_wait": "stale", "train_gate_run": "f650c04f" }),
            ),
            train("blank", json!({ "train_gate_bound_wait": "  " })),
            train(
                "faulted",
                json!({ "train_gate_wait_reason": "reading the gate runner manifest /x: No such file" }),
            ),
            train("quiet", json!({})),
            train(
                "retry",
                json!({ "train_gate_bound_wait": "unfiled gate retry" }),
            ),
        ];
        assert_eq!(
            trains_claiming(&trains, &[]),
            vec!["waiting".to_string(), "retry".to_string()]
        );
    }

    /// ONE PLACE PER TRAIN (backlog 279a388e, af5a7cdb L2; design
    /// 942dc0ac Q4 phase 1). When the merge that binds a filed gate-run
    /// to its train fails (conductor `record_train_gate_launch`), the
    /// train keeps `train_gate_bound_wait` and no `train_gate_run` until
    /// the next pass recovers the original — while that original's gate
    /// Job is already counted live. The place is read off the original's
    /// own packet, the one the recovery arm binds: an open gate-run marked
    /// for this train and not retired by a relaunch. A retired original, a
    /// gate-run of another train, and a car's gate leave the claim alone.
    #[test]
    fn a_train_whose_original_gate_run_is_filed_claims_no_second_place() {
        let train = |id: &str, md: Value| json!({ "id": id, "title": id, "metadata": md });
        let run = |id: &str, md: Value| json!({ "id": id, "status": "open", "metadata": md });
        let unbound = json!({ "train_gate_bound_wait": "the cluster is at its gate bound" });
        let original = run("g-orig", json!({ "train": "t-lost", "train_gate": true }));
        assert_eq!(
            trains_claiming(&[train("t-lost", unbound.clone())], &[]),
            vec!["t-lost".to_string()],
            "with no original filed, the unfiled place stands"
        );
        assert!(
            trains_claiming(
                &[train("t-lost", unbound.clone())],
                std::slice::from_ref(&original)
            )
            .is_empty(),
            "a filed original whose binding was lost is the place; the train is not a second one"
        );
        let retired = train(
            "t-lost",
            json!({
                "train_gate_bound_wait": "gate-run g-orig ended without a usable verdict",
                "train_gate_refusals": [{ "gate_run": "g-orig", "why": "lost" }],
            }),
        );
        assert_eq!(
            trains_claiming(&[retired], std::slice::from_ref(&original)),
            vec!["t-lost".to_string()],
            "a relaunch retired that original: the train is owed a new bay"
        );
        let others = [
            run("g-other", json!({ "train": "t-other", "train_gate": true })),
            run("g-car", json!({ "train": "t-lost" })),
        ];
        assert_eq!(
            trains_claiming(&[train("t-lost", unbound)], &others),
            vec!["t-lost".to_string()],
            "another train's gate, or a gate not marked a train gate, is not this train's place"
        );
    }

    /// A train's claim lives with its conductor (backlog 82071657 finding
    /// 1), read the way the dock's is: off `train-reconcile`'s last
    /// firing. A stopped conductor (a stale firing), none at all, or a
    /// failed pass counts no train ahead, and says why — so a bound of
    /// one does not refuse every builder forever behind a ghost train.
    #[test]
    fn a_train_claim_counts_only_while_the_reconcile_rule_is_firing() {
        let now = at("2026-10-10T12:00:00Z");
        let trains = vec![json!({
            "title": "PR train 2026-10-10 11:07",
            "metadata": { "train_gate_bound_wait": "the cluster is at its gate bound" },
        })];
        let fresh = firing("2026-10-10T11:58:30Z", Some(0));
        assert_eq!(
            trains_waiting(&trains, &[], Some(&fresh), now, QUEUE_PLACE_TTL_SECS),
            Ok(vec!["PR train 2026-10-10 11:07".to_string()]),
            "a live conductor keeps the claim, however old"
        );
        let running = firing("2026-10-10T11:59:50Z", None);
        assert!(trains_waiting(&trains, &[], Some(&running), now, QUEUE_PLACE_TTL_SECS).is_ok());
        let stale = firing("2026-10-10T09:00:00Z", Some(0));
        let why = trains_waiting(&trains, &[], Some(&stale), now, QUEUE_PLACE_TTL_SECS)
            .expect_err("a stopped conductor's train holds no bay");
        assert!(
            why.contains("train-reconcile")
                && why.contains("10800s ago")
                && why.contains("1 train"),
            "names the rule, the age and what it did not count: {why}"
        );
        let why = trains_waiting(&trains, &[], None, now, QUEUE_PLACE_TTL_SECS)
            .expect_err("no firing counts none");
        assert!(why.contains("no recorded firing"), "{why}");
        let failed = firing("2026-10-10T11:59:00Z", Some(1));
        assert!(trains_waiting(&trains, &[], Some(&failed), now, QUEUE_PLACE_TTL_SECS).is_err());
        assert_eq!(
            trains_waiting(&[], &[], None, now, QUEUE_PLACE_TTL_SECS),
            Ok(Vec::new()),
            "no claims: nothing to judge, nothing to say"
        );
    }

    /// The name hint: branch characters a Job name/label can carry,
    /// bounded, never edge-dashed, never empty.
    #[test]
    fn the_name_hint_is_label_safe_and_recognizable() {
        assert_eq!(name_hint("fix/a-thing"), "fix-a-thing");
        assert_eq!(
            name_hint("feat/gates-run-in-parallel"),
            "feat-gates-run-in-pa"
        );
        // A truncation that lands on a dash must trim it — a label
        // value may not end on '-'. Sanitized this is
        // `abcde-abcde-abcde-a-x` (21); cut at 20 it ends on the dash.
        assert_eq!(name_hint("abcde/abcde/abcde/a/x"), "abcde-abcde-abcde-a");
        // Case folds, symbol runs collapse to one dash, edges stay
        // alphanumeric.
        assert_eq!(name_hint("Fix//Weird__Branch"), "fix-weird-branch");
        assert_eq!(
            name_hint("///"),
            "branch",
            "no usable characters still renders"
        );
        for hint in [name_hint("feat/x"), name_hint("///"), name_hint("A--B")] {
            assert!(hint.len() <= 20);
            assert!(
                hint.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            );
            assert!(!hint.starts_with('-') && !hint.ends_with('-'), "{hint}");
        }
    }

    /// THE FIELD WHOSE ABSENCE MADE THE WHOLE VERB A NO-OP.
    ///
    /// `POST /api/jobs` refuses a body without a top-level `tags` with
    /// `422 invalid job body: missing field 'tags'`. The verb shipped
    /// without it, so it could never file a packet and therefore never
    /// launched a gate — through a green gate and a merged car, because
    /// nothing in the tree exercised the call. Asserting the shape here
    /// is not a substitute for running it, but it stops this exact
    /// omission returning.
    #[test]
    fn the_packet_body_carries_every_field_the_api_demands() {
        let b = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/gate-runner.yaml",
            None,
            "emp-owner",
        );
        // Exactly the `Job` fields with no serde default and no Option.
        for field in [
            "kind", "subject", "title", "owner_id", "status", "priority", "metadata", "tags",
        ] {
            assert!(
                b.get(field).is_some(),
                "gate-run body is missing top-level `{field}` — the jobs API refuses it"
            );
        }
        assert!(
            b.get("tags").and_then(Value::as_array).is_some(),
            "`tags` must be an array, not merely present"
        );
        assert_eq!(b["kind"], "gate-run");
        assert_eq!(b["metadata"]["branch"], "feat/x");
        assert_eq!(b["metadata"]["sha"], "abc123");
    }

    /// The create handler injects `opened_on` off the authoritative
    /// clock when the body omits it. Sending our own would substitute a
    /// caller's idea of the date for the company's.
    #[test]
    fn the_packet_lets_the_api_stamp_the_open_date() {
        let b = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/gate-runner.yaml",
            None,
            "emp-owner",
        );
        assert!(
            b.get("opened_on").is_none(),
            "`opened_on` must be left to the create handler's clock"
        );
    }

    /// THE TEST THAT WOULD HAVE CAUGHT THE ORIGINAL BUG.
    ///
    /// Listing field names, as the two tests above do, only pins what I
    /// already know to look for — and what shipped broken was a field I
    /// did not know to look for. `POST /api/jobs` deserializes the body
    /// into `boss_core::job::Job` and returns `422 invalid job body: {e}` on
    /// failure, so running that same deserialization here asks the
    /// authoritative type what it requires instead of me guessing.
    ///
    /// `opened_on` is injected by the handler before it deserializes
    /// (operator creates omit it), so injecting it here reproduces what
    /// the type actually sees.
    #[test]
    fn the_body_deserializes_into_the_job_type_the_api_parses_it_as() {
        let mut b = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/gate-runner.yaml",
            None,
            "emp-owner",
        );
        b.as_object_mut()
            .expect("body is an object")
            .insert("opened_on".into(), json!("2026-08-27"));

        let job: boss_core::job::Job = serde_json::from_value(b)
            .expect("gate-run body must deserialize into Job — this is verbatim what the API does");

        assert_eq!(job.kind, "gate-run");
        assert_eq!(job.metadata["branch"], "feat/x");
        assert!(job.tags.is_empty());
    }

    /// The runner path travels on the packet so a reader can tell which
    /// rig produced a verdict without guessing from the branch name.
    #[test]
    fn the_packet_records_which_runner_manifest_rendered_it() {
        let b = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/local.yaml",
            None,
            "emp-owner",
        );
        assert_eq!(b["metadata"]["runner"], "infra/gate-runner/local.yaml");
    }

    #[test]
    fn the_gate_run_stamps_the_delivery_channel_when_known() {
        // None (branch had no forge diff to classify) leaves it unstamped.
        let b = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/local.yaml",
            None,
            "emp-owner",
        );
        assert!(b["metadata"].get("delivery_channel").is_none());
        // A known channel rides on the gate-run so the car and the
        // channel-gated delivery can read it without re-deriving.
        let d = gate_run_body(
            "feat/x",
            "abc123",
            "infra/gate-runner/local.yaml",
            Some("data"),
            "emp-owner",
        );
        assert_eq!(d["metadata"]["delivery_channel"], "data");
    }

    /// THE SPELLING THE HELP TEXT ALWAYS PROMISED.
    #[test]
    fn the_friendly_spelling_of_auto_is_accepted() {
        assert_eq!(normalize_mode("auto").unwrap(), "--auto");
        assert_eq!(normalize_mode("--auto").unwrap(), "--auto");
        // Whitespace is a typo, not a mode.
        assert_eq!(normalize_mode("  auto  ").unwrap(), "--auto");
    }

    #[test]
    fn no_mode_means_a_full_gate() {
        assert_eq!(normalize_mode("").unwrap(), "");
        assert_eq!(normalize_mode("   ").unwrap(), "");
    }

    /// gate.sh owns whether the crate exists; this only checks shape.
    #[test]
    fn a_scoped_mode_passes_through_untouched() {
        assert_eq!(normalize_mode("-p boss-jobs").unwrap(), "-p boss-jobs");
        assert_eq!(
            normalize_mode("-p boss-jobs -p boss-cli").unwrap(),
            "-p boss-jobs -p boss-cli"
        );
    }

    /// THE CASE THAT COST A GATE SLOT. `-p` with nothing after it is the
    /// same class — a mode the runner will reject once it is far too
    /// late to say so cheaply.
    #[test]
    fn an_unknown_mode_is_refused_before_anything_is_scheduled() {
        for bad in ["autp", "full", "--fast", "-p", "-p ", "auto --auto"] {
            let err = normalize_mode(bad)
                .expect_err(&format!("`--mode {bad}` must be refused, not forwarded"));
            let msg = err.to_string();
            assert!(
                msg.contains("not a gate mode"),
                "the refusal must say what is wrong: {msg}"
            );
            assert!(
                msg.contains("--auto") && msg.contains("-p <crate>"),
                "the refusal must name what IS accepted, or it just says no: {msg}"
            );
        }
    }

    /// THE DOCK'S LINT DELTA (backlog ce60b5c6, design 7c4024d8 Q2). A
    /// launch may run named lints only — #1850's one changed lint is the
    /// measured case — and the launch path accepts exactly that shape:
    /// top-level `infra/lint/<name>.sh` paths, comma-separated. The CLI's
    /// `--mode` does NOT: a lints-only green is never a car's gate, so a
    /// builder cannot ask for one, and a park flag can never ride it.
    #[test]
    fn a_launch_may_run_named_lints_and_the_cli_may_not() {
        let one = "infra/lint/the-controls-are-bounded-verbs.sh".to_string();
        let two = "infra/lint/the-estate-address-lives-once.sh".to_string();
        let mode = format!("{LINTS_FLAG} {one},{two}");
        assert_eq!(
            mode,
            "--lints infra/lint/the-controls-are-bounded-verbs.sh,\
             infra/lint/the-estate-address-lives-once.sh"
        );
        assert_eq!(lints_of_mode(&mode), Some(vec![one.clone(), two]));
        assert_eq!(normalize_launch_mode(&mode).unwrap(), mode);
        assert_eq!(normalize_launch_mode("--auto").unwrap(), "--auto");
        assert_eq!(normalize_launch_mode("").unwrap(), "");
        let cli = normalize_mode(&mode).expect_err("the CLI never runs a lints-only gate");
        assert!(cli.to_string().contains("not a gate mode"), "{cli}");
        for bad in [
            "--lints",
            "--lints ",
            "--lints infra/lint/lib/git-answer.sh",
            "--lints infra/lint/a.txt",
            "--lints infra/gate.sh",
            "--lints infra/lint/../gate.sh",
            "--lints infra/lint/a.sh,,infra/lint/b.sh",
            "--lints infra/lint/a b.sh",
            "--lints infra/lint/$(x).sh",
        ] {
            assert_eq!(lints_of_mode(bad), None, "{bad}");
            assert!(normalize_launch_mode(bad).is_err(), "{bad}");
        }
    }

    const MANIFEST: &str = "\
apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: gate-runner-disk\n\
---\napiVersion: batch/v1\nkind: Job\nmetadata:\n  generateName: gate-$GATE_NAME_HINT-\n\
\x20 labels: {boss.dev/packet: $GATE_RUN_JOB_ID, boss.dev/branch: $GATE_NAME_HINT}\nspec:\n  template:\n\
    spec:\n      containers:\n        - name: gate\n          env:\n\
            - {name: GATE_BRANCH, value: $GATE_BRANCH}\n\
            - {name: GATE_RUN_JOB_ID, value: $GATE_RUN_JOB_ID}\n\
            - {name: GATE_MODE, value: $GATE_MODE}\n\
      volumes:\n        - name: gate-workspace\n          emptyDir: {}\n";

    #[test]
    fn rendering_fills_every_placeholder_and_keeps_only_the_job() {
        let job = render_job(MANIFEST, "fix/a-thing", "pkt-1", "full").expect("renders");
        assert!(job.contains("kind: Job"));
        assert!(
            !job.contains("PersistentVolumeClaim"),
            "the PVC document must not be created"
        );
        assert!(job.contains("fix/a-thing"));
        assert!(job.contains("pkt-1"));
        assert!(job.contains("full"));
        // The name hint is DERIVED from the branch, never passed in —
        // concurrent Jobs must be tellable apart in `kubectl get jobs`.
        assert!(
            job.contains("generateName: gate-fix-a-thing-"),
            "the Job name must carry the sanitized branch: {job}"
        );
        assert!(
            job.contains("boss.dev/branch: fix-a-thing"),
            "the branch label must carry the same hint: {job}"
        );
        assert!(!job.contains("$GATE_NAME_HINT"), "no placeholder survives");
    }

    /// A manifest that grows a placeholder this verb does not know
    /// about must fail loudly. The alternative is a gate that runs with
    /// a literal or half-substituted value and reports a verdict about
    /// nothing.
    #[test]
    fn an_unknown_placeholder_is_refused() {
        let m = MANIFEST.replace("$GATE_MODE", "$GATE_TIMEOUT");
        let err = render_job(&m, "b", "p", "full").expect_err("must refuse");
        assert!(format!("{err}").contains("$GATE_TIMEOUT"), "{err}");
    }

    /// THE ONE THE FIRST DRAFT GOT WRONG. `$GATE_MODE` is a prefix of
    /// `$GATE_MODE_OVERRIDE`, so substituting first would rewrite the
    /// front of an unknown placeholder and leave `full_OVERRIDE` —
    /// which no longer looks like a placeholder, so a
    /// check-after-substitute would pass and the Job would run with a
    /// mangled value. Validating first is the only order that catches
    /// it.
    #[test]
    fn a_placeholder_that_extends_a_known_one_is_still_refused() {
        let m = MANIFEST.replace("$GATE_MODE", "$GATE_MODE_OVERRIDE");
        let err = render_job(&m, "b", "p", "full").expect_err("must refuse");
        assert!(format!("{err}").contains("$GATE_MODE_OVERRIDE"), "{err}");
    }

    #[test]
    fn tokens_are_read_whole_not_by_prefix() {
        let found = gate_tokens("a $GATE_MODE b $GATE_MODE_OVERRIDE c $GATE_BRANCH");
        assert_eq!(
            found,
            vec![
                "$GATE_BRANCH".to_string(),
                "$GATE_MODE".to_string(),
                "$GATE_MODE_OVERRIDE".to_string()
            ]
        );
    }

    /// A JOB THE CLUSTER CANNOT TIE TO ITS PACKET IS REFUSED (review of
    /// car 2ca8c7e9, 2026-09-25). The conductor settles a gate-run `lost`
    /// when no gate Job carries `boss.dev/packet=<id>` — so a Job rendered
    /// WITHOUT that label is invisible to the read, and its live run would
    /// be settled under it fifteen minutes in. The attach check
    /// (`live_gate_for_packet`) reads the same label. The label must sit
    /// on the JOB's own metadata: the pod template's labels do not label
    /// the Job, and a comment labels nothing.
    #[test]
    fn a_job_without_the_packet_label_is_refused() {
        let unlabelled = MANIFEST.replace("boss.dev/packet: $GATE_RUN_JOB_ID, ", "");
        let err = render_job(&unlabelled, "b", "p", "full").expect_err("must refuse");
        assert!(format!("{err}").contains("boss.dev/packet"), "{err}");
        assert!(
            check_placeholders(&unlabelled).is_err(),
            "the pre-flight too"
        );

        // On the pod template only: still unlabelled, as a Job.
        let on_the_pod = unlabelled.replace(
            "  template:\n",
            "  template:\n    metadata:\n      labels: {boss.dev/packet: $GATE_RUN_JOB_ID}\n",
        );
        assert!(render_job(&on_the_pod, "b", "p", "full").is_err());

        // In a comment on the Job's metadata: still unlabelled.
        let commented = unlabelled.replace(
            "  generateName:",
            "  # boss.dev/packet: $GATE_RUN_JOB_ID\n  generateName:",
        );
        assert!(render_job(&commented, "b", "p", "full").is_err());

        // Block style, as the shipped manifest spells it, is accepted.
        let block = unlabelled.replace(
            "  labels: {boss.dev/branch: $GATE_NAME_HINT}\n",
            "  labels:\n    boss.dev/packet: $GATE_RUN_JOB_ID\n    boss.dev/branch: $GATE_NAME_HINT\n",
        );
        let job = render_job(&block, "b", "pkt-9", "full").expect("block-style label renders");
        assert!(job.contains("boss.dev/packet: pkt-9"), "{job}");
        // And the flow style both fixtures use.
        assert!(render_job(MANIFEST, "b", "p", "full").is_ok());
        assert!(render_job(&parallel_manifest(), "b", "p", "full").is_ok());
    }

    #[test]
    fn a_manifest_with_no_job_is_refused() {
        let err = render_job("kind: ConfigMap\n", "b", "p", "").expect_err("must refuse");
        assert!(format!("{err}").contains("kind: Job"), "{err}");
    }

    /// THE LEGACY-MANIFEST DISCRIMINATOR. A PVC in the Job stopped
    /// meaning "shared workspace" when the seed shipped — every
    /// rendered Job now carries the seed claim. What still means it is
    /// a claim-backed volume MOUNTED at /gate-target, which is exactly
    /// the pre-parallel manifest a stale checkout renders. Miss it and
    /// the new bounded rule admits three gates onto one disk — the
    /// 2026-08-24 crossed receipts, reintroduced through skew.
    #[test]
    fn the_pre_parallel_workspace_shape_is_still_recognized() {
        // The old shipped shape: inline mount, PVC-backed workspace.
        let legacy = "\
kind: Job\n\
          volumeMounts:\n\
            - {name: gate-runner-disk, mountPath: /gate-target}\n\
      volumes:\n\
        - name: gate-runner-disk\n\
          persistentVolumeClaim: {claimName: gate-runner-disk}\n";
        assert!(pvc_backed_workspace(legacy));

        // The parallel shape: emptyDir workspace, the PVC only a seed.
        let parallel = "\
kind: Job\n\
          volumeMounts:\n\
            - {name: gate-workspace, mountPath: /gate-target}\n\
            - {name: gate-seed, mountPath: /gate-seed}\n\
      volumes:\n\
        - name: gate-workspace\n\
          emptyDir: {sizeLimit: 100Gi}\n\
        - name: gate-seed\n\
          persistentVolumeClaim: {claimName: gate-runner-disk}\n";
        assert!(
            !pvc_backed_workspace(parallel),
            "the seed claim must not read as a shared workspace — that heuristic \
             would re-serialize every gate"
        );
    }

    /// Both yaml spellings, because a parser proven against one style
    /// answers false against the other and the guard silently never
    /// engages (da260655's failure shape).
    #[test]
    fn the_workspace_discriminator_reads_block_style_mounts_too() {
        let block = "\
kind: Job\n\
          volumeMounts:\n\
            - name: gate-runner-disk\n\
              mountPath: /gate-target\n\
      volumes:\n\
        - name: gate-runner-disk\n\
          persistentVolumeClaim:\n\
            claimName: gate-runner-disk\n";
        assert!(pvc_backed_workspace(block));
        assert!(
            !pvc_backed_workspace("kind: Job\nvolumes:\n  - name: x\n    emptyDir: {}\n"),
            "no /gate-target mount at all is not a shared workspace"
        );
    }

    /// THE GATE-VOLUME SHAPE (backlog 52ea56ac). On w-1's second NVMe the
    /// workspace is a claim again — it must share one filesystem with the
    /// seed for the seeding copy to stay a reflink — but each pod mounts
    /// its OWN directory of it, `subPathExpr: runs/$(POD_NAME)`. A
    /// per-pod expansion is per-run; a claim at /gate-target without
    /// one, or with a constant `subPath`, is still one shared workspace
    /// and the 2026-08-24 law still serializes it. Both spellings.
    #[test]
    fn a_claim_mounted_per_pod_by_subpathexpr_is_a_per_run_workspace() {
        let inline = "\
kind: Job\n\
          volumeMounts:\n\
            - {name: gate, mountPath: /gate-seed, subPath: seed}\n\
            - {name: gate, mountPath: /gate-target, subPathExpr: runs/$(POD_NAME)}\n\
      volumes:\n\
        - name: gate\n\
          persistentVolumeClaim: {claimName: gate}\n";
        assert!(
            !pvc_backed_workspace(inline),
            "a per-pod subPathExpr is a per-run workspace — reading it as shared \
             would re-serialize every gate"
        );
        let block = "\
kind: Job\n\
          volumeMounts:\n\
            - name: gate\n\
              mountPath: /gate-target\n\
              subPathExpr: runs/$(POD_NAME)\n\
      volumes:\n\
        - name: gate\n\
          persistentVolumeClaim:\n\
            claimName: gate\n";
        assert!(!pvc_backed_workspace(block));
        let constant = "\
kind: Job\n\
          volumeMounts:\n\
            - {name: gate, mountPath: /gate-target, subPath: runs/shared}\n\
      volumes:\n\
        - name: gate\n\
          persistentVolumeClaim: {claimName: gate}\n";
        assert!(
            pvc_backed_workspace(constant),
            "a constant subPath is one directory every gate shares"
        );
    }

    /// The SHIPPED manifest renders as parallel-safe — the guard must
    /// not re-serialize production (checked against the real file, so
    /// a manifest edit that regresses the shape fails here by name).
    #[test]
    fn the_shipped_manifest_is_not_the_legacy_shape() {
        let manifest = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../infra/gate-runner/gate-runner.yaml"),
        )
        .expect("shipped runner manifest readable");
        let job = render_job(&manifest, "feat/x", "pkt", "").expect("renders");
        assert!(
            !pvc_backed_workspace(&job),
            "the shipped manifest's /gate-target must stay per-run: an emptyDir, or \
             the gate claim mounted per pod by subPathExpr"
        );
    }

    /// A packet whose gate resolved X, whose runner then cloned and
    /// gated Y because the branch moved in between (410bf724). The
    /// runner's receipt on the record-verdict step is the truthful
    /// record; the packet's `sha` is only what this verb asked for.
    fn moved_packet() -> Vec<Value> {
        vec![json!({
            "id": "bbbbbbbb-2222",
            "metadata": {"branch": "fix/x", "sha": "deadbeef"},
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {
                    "verdict": "green",
                    "receipt": "{\"verdict\":\"green\",\"head\":\"cafebabe\",\"mode\":\"full\",\"fails\":[]}"
                }
            }]
        })]
    }

    #[test]
    fn an_open_packet_for_the_same_branch_and_sha_is_reused() {
        let open = vec![json!({
            "id": "aaaaaaaa-1111",
            "metadata": {"branch": "fix/x", "sha": "deadbeef"}
        })];
        assert_eq!(
            reusable_packet(&open, "fix/x", "deadbeef").as_deref(),
            Some("aaaaaaaa-1111")
        );

        // THE BRANCH MOVED BETWEEN RESOLVE AND CLONE (410bf724). The
        // packet requested deadbeef but its receipt gated cafebabe, and
        // a candidate at cafebabe IS the tree that receipt vouches for
        // — reuse it, or every relaunch files an orphan against a
        // perfectly good verdict.
        assert_eq!(
            reusable_packet(&moved_packet(), "fix/x", "cafebabe").as_deref(),
            Some("bbbbbbbb-2222")
        );
    }

    /// Same branch, NEW head is a different run and must get its own
    /// packet — a receipt is about a tree, not about a branch name.
    #[test]
    fn a_new_head_on_the_same_branch_is_not_reused() {
        let open = vec![json!({
            "id": "aaaaaaaa-1111",
            "metadata": {"branch": "fix/x", "sha": "deadbeef"}
        })];
        assert_eq!(reusable_packet(&open, "fix/x", "cafebabe"), None);
        assert_eq!(reusable_packet(&open, "fix/y", "deadbeef"), None);

        // Once a receipt exists, the REQUESTED sha stops being a key at
        // all. The packet asked for deadbeef but the runner gated
        // cafebabe — so a candidate at deadbeef must NOT reuse it (that
        // tree was never gated), and neither may an unrelated head.
        assert_eq!(reusable_packet(&moved_packet(), "fix/x", "deadbeef"), None);
        assert_eq!(reusable_packet(&moved_packet(), "fix/x", "0123abcd"), None);
    }

    /// A LINT DELTA IS NOT A GATE TO REATTACH TO (backlog ce60b5c6). The
    /// dock files it on a parked car's own branch at its own head, so a
    /// builder's `boss gate` of that head would otherwise "reuse" it —
    /// waiting on a run of named lints as if it were the car's gate, or
    /// refusing a park-flagged re-gate as already owned.
    #[test]
    fn an_open_lint_delta_on_the_branch_is_never_reused() {
        let open = vec![json!({
            "id": "de17a000-1850",
            "metadata": {"branch": "fix/x", "sha": "deadbeef",
                         gate_admission::DOCK_DELTA: {"car": "car-x", "head": "deadbeef"}}
        })];
        assert_eq!(reusable_packet(&open, "fix/x", "deadbeef"), None);
    }

    #[test]
    fn a_packet_without_metadata_does_not_panic() {
        let open = vec![json!({"id": "no-metadata"})];
        assert_eq!(reusable_packet(&open, "fix/x", "deadbeef"), None);
    }

    /// A REFUSAL REACHES THE STEP AS A REFUSAL (backlog ff5b9634). Both
    /// refusal paths in this verb — the pod that never started its
    /// containers, and the launch refused before any Job existed —
    /// wrote `lost` beside a receipt that said `refused`, because the
    /// protocol's verdict enum had no other word. It has one now, so
    /// the step takes the receipt's word rather than a second reading
    /// of the situation (§9a: the fact lives once, on the receipt).
    #[test]
    fn the_step_takes_the_refusal_word_off_the_receipt() {
        let read = UnstartedRead {
            at: chrono::Utc::now(),
            start: PodStart::default(),
        };
        assert_eq!(
            step_verdict(&unstarted_receipt(9, &read, &read)),
            "refused",
            "the pod-never-started receipt says refused; the step beside it must agree"
        );
        assert_eq!(step_verdict(&json!({"verdict": "green"})), "green");
        assert_eq!(step_verdict(&json!({"verdict": "failed"})), "failed");
        // Unreadable is not a guess: no receipt, no verdict, or a word
        // this tree does not know all read as `lost` — the one verdict
        // that claims nothing and that the field validator accepts.
        assert_eq!(step_verdict(&json!({})), "lost");
        assert_eq!(step_verdict(&json!({"verdict": "sideways"})), "lost");
        assert_eq!(step_verdict(&json!(null)), "lost");
    }

    /// …and both refusal paths write that word through ONE shape, so
    /// the verdict and the receipt beside it cannot disagree. The
    /// receipt rides as a JSON string, the encoding `boss receipt`
    /// reads.
    #[test]
    fn a_refusal_and_its_receipt_are_written_as_one_metadata() {
        let receipt = json!({"verdict": "refused", "head": "", "mode": "", "fails": [],
                             "refused_because": "the disk floor refused"});
        let md = verdict_metadata(&receipt).expect("a receipt serializes");
        assert_eq!(md["verdict"], "refused");
        let carried: Value = serde_json::from_str(md["receipt"].as_str().expect("a JSON string"))
            .expect("the receipt rides as a JSON string");
        assert_eq!(carried, receipt, "the receipt is copied, not retyped");
    }

    /// Both refusal writers record the verdict through the step's MERGE
    /// door and then flip the status with a body that carries NO
    /// `metadata` — so the keys the registry materialized onto the
    /// verdict step (`heartbeat_at`, from gate-run.toml's
    /// metadata_defaults) survive, and the step PUT's coming refusal
    /// of a metadata body that drops a stored key (e39a9d2a) never
    /// sees one from this verb. Merge first: `verdict` is required at
    /// done, and the flip is where that is judged.
    #[test]
    fn a_refused_verdict_merges_its_keys_then_flips_the_status_alone() {
        let receipt = json!({"verdict": "refused", "head": "", "mode": "", "fails": [],
                             "refused_because": "the disk floor refused"});
        let writes = verdict_writes("pkt-1", "s-verdict", &receipt).expect("a receipt serializes");
        assert_eq!(writes.len(), 2, "one merge, one flip: {writes:?}");

        let (method, path, body) = &writes[0];
        assert_eq!(*method, reqwest::Method::PATCH);
        assert_eq!(path, "/api/jobs/pkt-1/steps/s-verdict/metadata");
        assert_eq!(
            body,
            &verdict_metadata(&receipt).expect("a receipt serializes"),
            "the merge carries exactly the verdict and its receipt"
        );

        let (method, path, body) = &writes[1];
        assert_eq!(*method, reqwest::Method::PUT);
        assert_eq!(path, "/api/jobs/pkt-1/steps/s-verdict");
        assert_eq!(
            body,
            &json!({"status": "completed"}),
            "the flip carries no metadata, so it can drop no stored key"
        );
    }

    /// The receipt is a JSON string on the record-verdict step — the
    /// encoding run.sh writes and `boss receipt` reads.
    #[test]
    fn the_gated_head_is_read_off_the_receipt() {
        assert_eq!(
            receipt_head(&moved_packet()[0]).as_deref(),
            Some("cafebabe")
        );
    }

    /// A runner that died before a receipt reports PROSE in the receipt
    /// field ("runner died before a receipt: line 103"). That must read
    /// as "no gated head", not as a parse panic or a bogus key — the
    /// requested sha stays the reuse key for such a packet.
    #[test]
    fn a_lost_run_and_a_bare_packet_have_no_gated_head() {
        let lost = json!({
            "id": "cccccccc-3333",
            "metadata": {"branch": "fix/x", "sha": "deadbeef"},
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"verdict": "lost",
                             "receipt": "runner died before a receipt: line 103"}
            }]
        });
        assert_eq!(receipt_head(&lost), None);
        // …so the requested sha still keys reuse for it.
        assert_eq!(
            reusable_packet(&[lost], "fix/x", "deadbeef").as_deref(),
            Some("cccccccc-3333")
        );
        // No steps at all: a gate still running, or a list endpoint
        // that omitted them — either way, no receipt, no gated head.
        assert_eq!(receipt_head(&json!({"id": "x"})), None);
    }

    /// A VERDICT THAT JUDGED NOTHING HOLDS NO BRANCH (backlog a4a527d1).
    /// Gate-run 90e7a8d8 recorded `lost` at 09:23:57Z on 2026-10-21 (its
    /// runner could not fetch from the forge) and stayed OPEN until the
    /// marker rule completed its `lost` outcome at 09:26:00Z, 116 s after
    /// that step went ready. In between, the requested sha keyed reuse,
    /// so every re-gate with park flags was refused as "already owns the
    /// immutable request" — and `--withdraw` refused too. A recorded
    /// lost, refused or withdrawn verdict spent its request without
    /// judging the tree: it is nothing to reattach to, and a re-gate
    /// files a fresh run. A recorded green or failed IS still reused, so
    /// `boss gate <branch> --wait` reattaches and reads that verdict.
    #[test]
    fn a_recorded_verdict_that_judged_nothing_is_not_reused() {
        let run = |verdict: &str, status: &str| {
            json!({
                "id": "dddddddd-4444",
                "metadata": {"branch": "fix/x", "sha": "deadbeef"},
                "steps": [{
                    "spec_slug": "record-verdict", "status": status,
                    "metadata": {"verdict": verdict,
                                 "receipt": "runner died before a receipt: could not fetch"}
                }]
            })
        };
        for unjudged in ["lost", "refused", "withdrawn"] {
            assert_eq!(
                reusable_packet(&[run(unjudged, "completed")], "fix/x", "deadbeef"),
                None,
                "a recorded {unjudged} judged nothing and holds no request"
            );
        }
        for judged in ["green", "failed"] {
            assert_eq!(
                reusable_packet(&[run(judged, "completed")], "fix/x", "deadbeef").as_deref(),
                Some("dddddddd-4444"),
                "a recorded {judged} is reattached to, to read it"
            );
        }
        // Merged but not yet completed is not RECORDED: the writer has
        // not finished, so the packet still owns its request.
        assert_eq!(
            reusable_packet(&[run("lost", "ready")], "fix/x", "deadbeef").as_deref(),
            Some("dddddddd-4444")
        );
        // The fresh run filed beside the spent one is the one a second
        // `boss gate <branch> --wait` reattaches to.
        let fresh = json!({"id": "eeeeeeee-5555",
                           "metadata": {"branch": "fix/x", "sha": "deadbeef"}});
        assert_eq!(
            reusable_packet(&[run("lost", "completed"), fresh], "fix/x", "deadbeef").as_deref(),
            Some("eeeeeeee-5555")
        );
    }

    /// THE CORRECTION THE PACKET IS OWED (410bf724): requested X, gated
    /// Y — `sha` takes the truth, the request survives as provenance.
    #[test]
    fn a_moved_head_produces_a_truth_patch() {
        let p = truth_patch("deadbeef", Some("cafebabe")).expect("the packet lies; correct it");
        assert_eq!(p["sha"], "cafebabe");
        assert_eq!(p["requested_head"], "deadbeef");
    }

    /// The ls-remote fallback records the SYMBOLIC ref instead of a
    /// head. The receipt upgrades that degraded record to a real sha.
    #[test]
    fn a_symbolic_fallback_is_upgraded_to_the_gated_head() {
        let p = truth_patch("origin/fix/x", Some("cafebabe")).expect("upgrade the symbolic ref");
        assert_eq!(p["sha"], "cafebabe");
        assert_eq!(p["requested_head"], "origin/fix/x");
    }

    /// A truthful packet needs no correction, and a silent runner has
    /// no truth to correct WITH — neither may produce a PATCH, or every
    /// wait would write a no-op annotation onto every packet.
    #[test]
    fn a_truthful_packet_gets_no_patch() {
        assert_eq!(truth_patch("deadbeef", Some("deadbeef")), None);
        assert_eq!(truth_patch("deadbeef", None), None);
        assert_eq!(truth_patch("deadbeef", Some("")), None);
    }

    /// A RUNNING JOB MEANS KEEP WAITING — the common case, and the one a
    /// wrong answer here would break.
    #[test]
    fn a_running_job_does_not_end_the_wait() {
        assert!(silent_packet_verdict(false, false).is_none());
        assert!(silent_packet_verdict(false, true).is_none());
    }

    /// THE LAUNCHER HANDS THE EDIT LEVEL TO THE JOB (backlog 934ccad1): the
    /// door's answer, whole, as one env line of the gate container in the
    /// manifest THIS TREE SHIPS — and nothing where there is nothing to
    /// hand or nowhere to hand it.
    #[test]
    fn the_edit_level_is_handed_to_the_gate_container_of_the_shipped_manifest() {
        let manifest = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../infra/gate-runner/gate-runner.yaml"),
        )
        .expect("the shipped manifest");
        let job = render_job(&manifest, "feat/x", "pkt", "--auto").expect("renders");
        let none = json!({"edit_level": null, "manifest": "/opt/boss/tenant/seeds/tenant.toml"});
        let handed = hand_edit_level(&job, Some(&none));
        let line = handed
            .lines()
            .find(|l| l.contains(EDIT_LEVEL_ENV))
            .expect("the shipped manifest has the line the answer is handed after");
        assert_eq!(
            line.trim(),
            r#"- {name: BOSS_EDIT_LEVEL_ANSWER, value: '{"edit_level":null,"manifest":"/opt/boss/tenant/seeds/tenant.toml"}'}"#
        );
        // In the gate container's env list: directly after the carrier
        // variable, at its indent, and exactly once.
        let lines: Vec<&str> = handed.lines().collect();
        let at = lines
            .iter()
            .position(|l| l.contains(EDIT_LEVEL_ENV))
            .unwrap();
        assert_eq!(lines[at - 1].trim(), CARRIER_ENV_LINE);
        assert_eq!(
            line.len() - line.trim_start().len(),
            lines[at - 1].len() - lines[at - 1].trim_start().len()
        );
        assert_eq!(handed.matches(EDIT_LEVEL_ENV).count(), 1);
        // Nothing else moved.
        assert_eq!(
            handed.replace(&format!("{line}\n"), ""),
            job,
            "handing the level changed more than its own line"
        );
        // A quote in the answer cannot close the scalar.
        let quoted = hand_edit_level(&job, Some(&json!({"edit_level": "da'ta"})));
        assert!(
            quoted.contains(r#"value: '{"edit_level":"da''ta"}'}"#),
            "{quoted}"
        );
        // Nothing to hand, or not the door's shape: the Job as rendered.
        for not in [None, Some(json!("data")), Some(json!({"error": "denied"}))] {
            assert_eq!(hand_edit_level(&job, not.as_ref()), job);
        }
        // Nowhere to hand it: a manifest from before the carrier.
        let old = job.replace(CARRIER_ENV_LINE, "");
        assert_eq!(hand_edit_level(&old, Some(&none)), old);
        let base = "a".repeat(40);
        let bound = hand_edit_level_base(&handed, &base);
        let base_line = bound
            .lines()
            .find(|line| line.contains(EDIT_LEVEL_BASE_ENV))
            .unwrap();
        assert_eq!(
            base_line.trim(),
            format!("- {{name: {EDIT_LEVEL_BASE_ENV}, value: '{base}'}}")
        );
        assert_eq!(bound.replace(&format!("{base_line}\n"), ""), handed);
    }

    #[test]
    fn the_handed_edit_level_round_trips_yaml_line_separators() {
        let manifest = include_str!("../../../../infra/gate-runner/gate-runner.yaml");
        let job = render_job(manifest, "feat/x", "pkt", "--auto").expect("renders");
        for (separator, escape) in [
            ('\u{0085}', r"\u0085"),
            ('\u{2028}', r"\u2028"),
            ('\u{2029}', r"\u2029"),
        ] {
            let answer =
                json!({"edit_level": "data", "manifest": format!("té'nant{separator}name")});
            let rendered = hand_edit_level(&job, Some(&answer));
            let parsed: Value = yaml_serde::from_str(&rendered).expect("valid gate manifest");
            let handed = parsed["spec"]["template"]["spec"]["initContainers"]
                .as_array()
                .expect("the Job has init containers")
                .iter()
                .find(|container| container["name"] == "gate")
                .expect("the Job has a gate container")["env"]
                .as_array()
                .expect("the gate has environment entries")
                .iter()
                .find(|entry| entry["name"] == EDIT_LEVEL_ENV)
                .expect("the gate has the handed edit level")["value"]
                .as_str()
                .expect("the environment value is a JSON string");
            assert_eq!(serde_json::from_str::<Value>(handed).unwrap(), answer);
            assert!(handed.contains(escape), "missing JSON escape {escape}");
        }
    }

    /// Every launcher hands it, on the Job it is about to create — held
    /// in the source, because each call sits between a packet filed on a
    /// live API and a `kubectl create`. Three: `boss gate`, the
    /// conductor's gate launch, and the conductor's consist worker
    /// (backlog 37742794), whose rendering is held by
    /// `train::consist_job`'s own test.
    #[test]
    fn both_launchers_hand_the_edit_level_to_the_job_they_create() {
        let gate = include_str!("gate.rs");
        let run = &gate[gate.find("pub async fn run(").expect("run")..];
        let handed = run
            .find("let job = hand_edit_level(&job, edit_level_answer(&http).await.as_ref());")
            .expect("boss gate hands the edit level to its Job");
        let create = run
            .find("reservation::launch(&http, &packet,")
            .expect("boss gate creates its Job");
        assert!(handed < create, "handed after the Job was created");
        let conductor = include_str!("train/conductor.rs");
        let launch = &conductor[conductor
            // The body that renders and creates the Job: `launch_gate` runs
            // it as its requester's mode, the dock's lint delta as
            // `--lints` (backlog ce60b5c6).
            .find("async fn launch_gate_as(")
            .expect("the conductor's launch")..];
        let launch = &launch[..launch.find("\n    }\n").expect("its end")];
        let read = launch
            .find("self\n            .edit_level_to_hand(")
            .expect("the conductor reads the edit-level door");
        let handed = launch
            .find("let job = crate::gate::hand_edit_level(&job, edit_level.as_ref());")
            .expect("the conductor hands the edit level to its Job");
        let create = launch
            .find("crate::gate::launch_controlled(")
            .expect("the conductor creates its Job");
        assert!(read < handed && handed < create);
        // The place the dock takes in the line renders its Job the same
        // way (backlog 09530543).
        let queue = &conductor[conductor
            .find("async fn queue_gate(")
            .expect("the dock's place in the line")..];
        let queue = &queue[..queue.find("\n    }\n").expect("its end")];
        let read = queue
            .find("self\n            .edit_level_to_hand(")
            .expect("the dock's place reads the edit-level door");
        let handed = queue
            .find("let job = crate::gate::hand_edit_level(&job, edit_level.as_ref());")
            .expect("and hands it to the Job it submits");
        let submit = queue
            .find("crate::gate::queue_controlled(")
            .expect("and submits it");
        assert!(read < handed && handed < submit);
        // The read itself is the door, by the conductor's token.
        let reader = &conductor[conductor
            .find("async fn edit_level_to_hand(")
            .expect("the conductor's read")..];
        let reader = &reader[..reader.find("\n    }\n").expect("its end")];
        assert!(reader.contains(".api(Method::GET, crate::dispatch::EDIT_LEVEL_PATH, None)"));
        // The consist worker is handed the same read, before its Job.
        let read = conductor
            .find("let edit_level = self.edit_level_to_hand(\"consist check\").await;")
            .expect("the conductor reads the level for the consist worker");
        let consist = conductor
            .find("super::consist_job::isolated_consist_check(")
            .expect("the conductor's consist check");
        assert!(read < consist);
        assert!(
            conductor[consist..].starts_with(
                "super::consist_job::isolated_consist_check(\n            clone,\n            \
                 &self.cfg.fork_url,\n            &self.policy,\n            edit_level,\n"
            ),
            "the consist check is handed the level the conductor read"
        );
    }

    /// THE CONDUCTOR'S TURN IS NOT A LOST REPORT (backlog 934ccad1). A
    /// runner of the pod-log layout writes nothing, so its Job finishes
    /// BEFORE its packet has a verdict — every time. The wait keeps
    /// waiting for the recorder, and only after the tolerance says so,
    /// as a statement about the recorder and never about the branch.
    #[test]
    fn a_finished_carrier_job_with_a_silent_packet_waits_for_the_conductor() {
        use std::time::Duration;
        assert!(carried_silence(Duration::ZERO).is_none());
        assert!(carried_silence(RECORDER_TOLERANCE - Duration::from_secs(1)).is_none());
        let why = carried_silence(RECORDER_TOLERANCE).expect("the tolerance ends the wait");
        assert!(
            why.contains("NOT a red gate") && why.contains("conductor"),
            "{why}"
        );
        assert!(
            RECORDER_TOLERANCE >= Duration::from_secs(600),
            "several reconciles, or a late one ends every wait"
        );
    }

    /// The Job as `--wait` reads it: finished or not, failed or not, and
    /// which layout — the launcher's label, under its one value.
    #[test]
    fn the_wait_reads_the_jobs_end_and_its_layout() {
        let job = |labels: Value, status: Value| {
            job_state_from_json(&json!({"metadata": {"labels": labels}, "status": status}))
        };
        let carrier = json!({"boss.dev/packet": "p", "boss.dev/verdict-carrier": "pod-log"});
        assert_eq!(
            job(carrier.clone(), json!({"active": 1})),
            JobState {
                finished: false,
                failed: false,
                carrier: true
            }
        );
        // A FAILED Job with `succeeded` unset: the shape the two-column
        // jsonpath read as "finished, not failed".
        assert_eq!(
            job(carrier.clone(), json!({"failed": 1})),
            JobState {
                finished: true,
                failed: true,
                carrier: true
            }
        );
        assert_eq!(
            job(json!({"boss.dev/packet": "p"}), json!({"succeeded": 1})),
            JobState {
                finished: true,
                failed: false,
                carrier: false
            }
        );
        for other in ["true", "", "pod-logs"] {
            assert!(
                !job(json!({"boss.dev/verdict-carrier": other}), json!({})).carrier,
                "`{other}` is not the pod-log layout"
            );
        }
        assert_eq!(job_state_from_json(&json!({})), JobState::default());
    }

    /// The wait's loop asks the layout BEFORE it reads a finished Job as
    /// a lost report — held in the source, because the loop sleeps thirty
    /// seconds a turn and talks to a cluster.
    #[test]
    fn the_wait_asks_the_layout_before_it_calls_a_finished_job_silent() {
        let src = include_str!("gate.rs");
        let body = &src[src
            .find("async fn wait_for_verdict(")
            .expect("wait_for_verdict")..];
        let body = &body[..body.find("\n}\n").expect("its end")];
        let carried = body
            .find("if state.carrier && state.finished {")
            .expect("the carrier arm");
        let silent = body
            .find("silent_packet_verdict(state.finished, state.failed)")
            .expect("the old-layout arm");
        assert!(carried < silent, "the old-layout reading runs first");
        let arm = &body[carried..silent];
        assert!(
            arm.contains("carried_silence(since.elapsed())") && arm.contains("continue;"),
            "the carrier arm must wait, and never fall through to the old reading"
        );
    }

    /// THE FEEDBACK'S CASE (cf0021ae): the pod died, the Job says failed,
    /// and the packet never reported. The waiter must stop — and must NOT
    /// call it a red gate, because the code may have passed.
    ///
    /// Where the answer lives CHANGED with per-run workspaces: the
    /// receipt file dies with the pod's emptyDir, so pointing the
    /// operator at /gate-target/receipt.json would point at a disk that
    /// no longer exists. The surviving copy is the pod log — run.sh
    /// echoes the receipt to stdout before reporting, for exactly this
    /// moment (pinned by run_sh_verdict.rs).
    #[test]
    fn a_dead_job_with_a_silent_packet_stops_and_refuses_to_call_it_red() {
        let msg = silent_packet_verdict(true, true).expect("a dead Job must end the wait");
        assert!(msg.contains("NOT the same as a red gate"), "{msg}");
        assert!(
            msg.contains("kubectl logs"),
            "it must say where the answer actually lives — the pod log, not a \
             workspace that died with the pod: {msg}"
        );
        assert!(
            !msg.contains("receipt.json"),
            "the receipt FILE is per-run now and gone with the pod; naming it \
             sends the operator to mount a disk that does not exist: {msg}"
        );
    }

    /// A Job that finished cleanly but never reported is a different
    /// story — the run completed, so the pod log holds the answer.
    #[test]
    fn a_finished_job_with_a_silent_packet_points_at_the_pod_log() {
        let msg = silent_packet_verdict(true, false).expect("a finished Job must end the wait");
        assert!(msg.contains("kubectl logs"), "{msg}");
        assert!(
            !msg.contains("NOT the same as a red gate"),
            "that caveat belongs to the failed case only: {msg}"
        );
    }

    /// THE ERROR THAT KILLED A HEALTHY WAIT. The system of record went
    /// down mid-gate on 2026-08-30 while the boss Deployment rolled;
    /// the poller died with this, and the gate it was watching went
    /// green on its own (de5f22b6).
    /// TWO GATES, ONE CONSOLE (backlog 9dd9993b). On 2026-09-08 a
    /// builder's `boss gate <branch> --wait` console showed `boss gate:
    /// failed` for a NEIGHBOURING gate that red-lit at the same moment
    /// (three ran in parallel), then its own `green`. The poller was
    /// pinned to its packet all along — the bare verdict line was what
    /// could not be told apart. So: the verdict is read off the packet
    /// this poller filed, a body for any other packet is refused by
    /// name, and every verdict line carries the packet and branch.
    #[test]
    fn the_poller_reads_its_own_packet_while_a_neighbour_fails_first() {
        const MINE: &str = "f451af16-0000-4000-8000-000000000001";
        const THEIRS: &str = "6de49582-0000-4000-8000-000000000002";
        let mine_silent = json!({
            "id": MINE,
            "metadata": {"branch": "fix/an-enum-field-refuses-a-value-outside-its-set"},
            "steps": [
                {"spec_slug": "gate", "status": "active"},
                {"spec_slug": "record-verdict", "status": "ready", "metadata": {}},
            ]
        });
        let theirs_failed = json!({
            "id": THEIRS,
            "metadata": {"branch": "fix/incident-post-mortem-v2"},
            "steps": [
                {"spec_slug": "record-verdict", "status": "completed",
                 "metadata": {"verdict": "failed"}},
            ]
        });
        // The neighbour red-lights first. Our packet is still silent, and
        // silence is what the poller must read — never the newest verdict
        // in the namespace.
        assert_eq!(
            own_verdict(MINE, &mine_silent).expect("our own body"),
            None,
            "a silent packet stays silent whatever a neighbour recorded"
        );
        let refused = own_verdict(MINE, &theirs_failed)
            .expect_err("a body for another packet must be refused, not read");
        let msg = format!("{refused:#}");
        assert!(
            msg.contains("f451af16") && msg.contains("6de49582"),
            "the refusal names both packets: {msg}"
        );
        // Then ours reports.
        let mine_green = json!({
            "id": MINE,
            "metadata": {"branch": "fix/an-enum-field-refuses-a-value-outside-its-set"},
            "steps": [
                {"spec_slug": "record-verdict", "status": "completed",
                 "metadata": {"verdict": "green"}},
            ]
        });
        assert_eq!(
            own_verdict(MINE, &mine_green)
                .expect("our own body")
                .as_deref(),
            Some("green")
        );
        let line = verdict_line("green", MINE, &mine_green);
        assert!(
            line.starts_with("boss gate: green"),
            "the verdict leads the line: {line}"
        );
        assert!(
            line.contains("packet f451af16")
                && line.contains("fix/an-enum-field-refuses-a-value-outside-its-set"),
            "every verdict line names its packet and branch, so two pollers sharing a \
             console cannot be confused for each other: {line}"
        );
        let red = verdict_line("failed", THEIRS, &theirs_failed);
        assert!(
            red.contains("packet 6de49582") && red.contains("fix/incident-post-mortem-v2"),
            "{red}"
        );
    }

    /// A WAITER THAT PRINTS ONLY "failed" SENDS ITS READER BACK TO THE
    /// LOG. The receipt names the failing test and where it panicked
    /// (backlog 4a4d1227); the verb that was already holding the packet
    /// open has no excuse for making someone go and look it up.
    #[test]
    fn a_red_verdict_carries_what_the_receipt_says_failed() {
        let body = json!({
            "id": "9dc722d2-0000-4000-8000-000000000001",
            "metadata": {"branch": "fix/the-flush-pipeline-is-deleted"},
            "steps": [{
                "spec_slug": "record-verdict", "status": "completed",
                "metadata": {"verdict": "failed", "receipt":
                    "{\"verdict\":\"failed\",\"head\":\"68ef2957\",\"checks\":[\
                      {\"name\":\"fmt\",\"result\":\"pass\"},\
                      {\"name\":\"test\",\"result\":\"fail\"}],\
                      \"fails\":[\"test: every_sweep_spawner_guards_on_its_own_subject - \
                      panicked at crates/core/boss-dispatcher/tests/sweep_spawn_guards.rs:79:5: \
                      expected the seven daily sweep spawners, found 6\"]}"}
            }]
        });
        let detail = red_verdict_detail(&body).expect("a red receipt with fails has detail");
        assert!(
            detail.contains("every_sweep_spawner_guards_on_its_own_subject")
                && detail.contains("sweep_spawn_guards.rs:79:5"),
            "the waiter prints the failing TEST and its file:line, which is what the reader \
             acts on: {detail}"
        );
    }

    /// An older receipt — and a refusal, which fails no test — still has
    /// `checks`, so the detail falls back to the failing check names
    /// rather than to nothing.
    #[test]
    fn a_red_verdict_falls_back_to_the_failing_check_names() {
        let body = json!({
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"receipt":
                    "{\"verdict\":\"failed\",\"checks\":[{\"name\":\"clippy\",\"result\":\"fail\"},\
                      {\"name\":\"web-unit\",\"result\":\"fail\"}]}"}
            }]
        });
        let detail = red_verdict_detail(&body).expect("checks alone are still detail");
        assert!(
            detail.contains("clippy") && detail.contains("web-unit"),
            "both failing checks are named: {detail}"
        );

        // A refusal fails no check at all; `refused_because` is the fact
        // that tells "the host was unfit" from "the branch was bad", so
        // it is the last fallback rather than a silent empty line.
        let refused = json!({
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"receipt":
                    "{\"verdict\":\"refused\",\"refused_because\":\"4.1 GB free, floor is 25\",\
                      \"checks\":[]}"}
            }]
        });
        assert!(
            red_verdict_detail(&refused)
                .expect("a refusal says why")
                .contains("floor is 25")
        );

        // No receipt at all (a runner that died before writing one)
        // leaves the bare verdict line it has always been.
        assert!(
            red_verdict_detail(&json!({
                "steps": [{"spec_slug": "record-verdict",
                           "metadata": {"verdict": "lost"}}]
            }))
            .is_none(),
            "nothing to read must stay silent rather than invent a cause"
        );

        // A REFUSED CHECK IS NOT A FAILING CHECK (backlog 873c5746,
        // and the rule boss_jobs::flake::REFUSED exists for). A lint
        // that exited LINT_CANNOT_ANSWER is rewritten to
        // `result: refused` precisely so a reader counting failures
        // does not count it — and the name it carries is the lint's,
        // not the branch's, so printing it accuses the wrong thing.
        //
        // This reaches the CHECKS fallback, which is the branch a
        // whole-verdict refusal returns above: the verdict here is
        // `failed`, not `refused`, so the early return does not fire.
        // That adjacency is what made the duplicated predicate safe,
        // and it is exactly one edit away from not being.
        let mixed = json!({
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"receipt":
                    "{\"verdict\":\"failed\",\"checks\":[\
                      {\"name\":\"clippy\",\"result\":\"fail\"},\
                      {\"name\":\"audit-ordering\",\"result\":\"refused\"}]}"}
            }]
        });
        let detail = red_verdict_detail(&mixed).expect("the real failure is still named");
        assert!(
            detail.contains("clippy"),
            "the check that actually failed is named: {detail}"
        );
        assert!(
            !detail.contains("audit-ordering"),
            "a refused check must not be reported as a failure — it answered \
             nothing, and its name is the lint's rather than the branch's: {detail}"
        );
    }

    /// A REFUSAL LEADS WITH ITS REASON. Since 2026-09-18 a pre-flight
    /// lint that cannot read the registry refuses the gate (backlog
    /// a26f92c4) and its receipt carries that check as `refused` beside
    /// the passes. Read through the ladder bottom-up that showed as
    /// `<lint>: failed (this receipt names no test)` — a red's shape on
    /// a verdict that judged nothing (backlog c7bea0e2). When the
    /// verdict is `refused`, `refused_because` is the first line and no
    /// refused check is dressed as a failure.
    #[test]
    fn a_refused_verdict_leads_with_why_it_refused() {
        let body = json!({
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"verdict": "refused", "receipt":
                    "{\"verdict\":\"refused\",\
                      \"refused_because\":\"pre-flight lint the-live-protocols-are-the-authored-protocols \
                      could not answer (exit 3): http://[::1]:9/api/workflows answered HTTP 000\",\
                      \"checks\":[{\"name\":\"fmt\",\"result\":\"pass\"},\
                      {\"name\":\"the-live-protocols-are-the-authored-protocols\",\"result\":\"refused\"}],\
                      \"fails\":[]}"}
            }]
        });
        let detail = red_verdict_detail(&body).expect("a refusal says why");
        let first = detail.lines().next().unwrap_or_default();
        assert!(
            first.contains("refused") && first.contains("answered HTTP 000"),
            "the first line is refused_because, the one fact a reader acts on: {detail}"
        );
        assert!(
            !detail.contains("failed (this receipt names no test)"),
            "a refused check is not a failure that forgot its test name: {detail}"
        );
    }

    /// The reduction is bounded and says so. A suite failing forty tests
    /// writes forty `fails` entries; a console line is not where forty
    /// belong, and dropping the rest without a count is the defect this
    /// whole line of work is about.
    #[test]
    fn the_waiters_detail_is_capped_with_the_remainder_counted() {
        let fails: Vec<String> = (0..30)
            .map(|i| format!("test: case_{i} - FAILED"))
            .collect();
        let receipt = json!({"verdict": "failed", "fails": fails}).to_string();
        let body = json!({
            "steps": [{"spec_slug": "record-verdict", "metadata": {"receipt": receipt}}]
        });
        let detail = red_verdict_detail(&body).expect("detail");
        assert!(
            detail.lines().count() <= 10,
            "a console line is not a receipt: {detail}"
        );
        assert!(
            detail.contains("22 more"),
            "and what it left out is counted, not dropped quietly: {detail}"
        );
    }

    /// A body without an id (an older API shape) is read, not refused:
    /// the pin is against a WRONG id, and absence is not evidence.
    #[test]
    fn a_body_without_an_id_is_still_read() {
        let body = json!({
            "steps": [{"spec_slug": "record-verdict", "metadata": {"verdict": "lost"}}]
        });
        assert_eq!(
            own_verdict("f451af16-0000-4000-8000-000000000001", &body)
                .expect("no id, no refusal")
                .as_deref(),
            Some("lost")
        );
    }

    #[test]
    fn a_restart_looks_transient() {
        for msg in [
            "jobs api GET /api/jobs/156bf036: error sending request for url              (http://10.20.0.34:7900/api/jobs/156bf036): client error (Connect):              tcp connect error: Connection refused (os error 111)",
            "operation timed out",
            "connection reset by peer",
            "dns error: failed to lookup address",
            // Backlog 22c142af: the API answering that its OWN database
            // lookup failed, and a gateway or registry outage. No 5xx is
            // a decision about the packet.
            "jobs api GET /api/jobs/x -> 500 Internal Server Error: storage failure: failed to \
             lookup address information: Name or service not known",
            "jobs api GET /api/jobs/x -> 502 Bad Gateway: upstream",
            "jobs api GET /api/jobs/x -> 503 Service Unavailable: the agents registry could not \
             answer, so this agent's role is unknown",
            "reading the packet: jobs api GET /api/jobs/x -> 504 Gateway Timeout: ",
            "jobs api GET /api/jobs/x: reading the response body: error decoding response body",
            // Backlog 5d4ad086: the 21:35Z outage that ended a wait on a
            // gate that went green — the policy client failing closed
            // while the policy service rolled, answered since #699 as a
            // 503 carrying the one word. Keyed on that REASON: the scope
            // 403 below stays final.
            "jobs api GET /api/jobs/6266b4be: the jobs API's policy service was still \
             failing closed after 120s. Last: 503 Service Unavailable: policy-unreachable",
        ] {
            assert!(is_transient(msg), "should ride this out: {msg}");
        }
    }

    /// The wait says WHICH absence it is waiting out: an operator told
    /// "system of record unreachable" while the API is answering
    /// policy-unreachable goes looking at the wrong service.
    #[test]
    fn the_wait_names_a_policy_outage_as_one() {
        let policy =
            absence_named("jobs api GET /api/jobs/x: 503 Service Unavailable: policy-unreachable");
        assert!(policy.contains("policy-unreachable"), "{policy}");
        assert!(policy.contains("policy service"), "{policy}");
        let roll = absence_named("error sending request: tcp connect error: No route to host");
        assert!(roll.contains("system of record unreachable"), "{roll}");
    }

    /// ...and a real refusal is NOT transient, or the wait would hang
    /// for three minutes on something that will never resolve. This is
    /// the half that stops the tolerance becoming a blindfold.
    #[test]
    fn a_real_answer_is_not_transient() {
        for msg in [
            "jobs api GET /api/jobs/x: 403 forbidden: job is outside your scope",
            "jobs api GET /api/jobs/x: 404 job not found",
            "invalid job id",
            "the gate receipt names no head",
            // A refusal that QUOTES an outage is still the API's answer.
            "jobs api GET /api/jobs/x -> 409 Conflict: the upstream read timed out -> 503",
            // A pre-#699 server's deny of a policy 5xx: no door has sent
            // this reason since, and it no longer names an outage
            // (backlog 9b8ab2a0).
            "jobs api GET /api/jobs/x -> 403 Forbidden: reading packets is refused: \
             policy service returned 503 Service Unavailable",
        ] {
            assert!(!is_transient(msg), "should fail fast: {msg}");
        }
    }

    /// The tolerance is far past a deploy and far short of a gate, so
    /// riding out a restart can never be mistaken for waiting out a
    /// real outage.
    #[test]
    fn the_absence_tolerance_sits_between_a_deploy_and_a_gate() {
        assert!(
            ABSENCE_TOLERANCE.as_secs() >= 120,
            "a deploy takes tens of seconds"
        );
        assert!(
            ABSENCE_TOLERANCE.as_secs() <= 600,
            "a gate takes ~11 minutes"
        );
    }
}

#[cfg(test)]
mod agent_run_tests {
    use super::*;

    /// A receipt of a submission on a gate-run carrying no durable
    /// submission — what a legacy-owned packet would hand back.
    pub(super) fn unaccepted_receipt() -> boss_jobs::conditional_metadata::Receipt {
        let mut job = boss_core::job::Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "bosspipeline"),
            "gate: feat/x",
            "emp-owner",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 6).unwrap(),
        );
        job.metadata = json!({ "agent_run": "5b1d2c3e-0000-4000-8000-000000000001" });
        boss_jobs::conditional_metadata::Receipt {
            contract_version: 2,
            job_id: job.id,
            actor: "agent-claude-b".into(),
            command: boss_jobs::conditional_metadata::Command {
                contract_version: 2,
                idempotency_key: uuid::Uuid::new_v4(),
                expected: Default::default(),
                patch: Default::default(),
                immutable_keys: vec![],
                expected_step: None,
                guarded_keys: vec![],
            },
            applied_at: chrono::Utc::now(),
            event_id: uuid::Uuid::new_v4(),
            receipt_event_id: Some(uuid::Uuid::new_v4()),
            job,
        }
    }

    /// THE HAND-OFF IS THE RUN'S ONLY (backlog a99dd722). A hand gate
    /// names no run and records nothing on any run; a gate for a run
    /// whose receipt is not an exact acceptance records nothing either,
    /// and says why, so the run keeps its slot rather than losing it to a
    /// record the server never vouched for.
    #[test]
    fn a_hand_off_is_recorded_only_for_a_named_run_on_an_accepted_receipt() {
        let receipt = unaccepted_receipt();
        assert!(hand_off(None, &receipt).is_none());
        assert!(hand_off(Some(&json!({ "worktree": "/scratch/wt" })), &receipt).is_none());
        let run = json!({ AGENT_RUN_KEY: "5b1d2c3e-0000-4000-8000-000000000001" });
        let refused = hand_off(Some(&run), &receipt).expect("a run is named");
        assert!(refused.is_err(), "{refused:?}");
    }

    /// A dispatched builder's gate names its run; a hand-launched gate
    /// — or a blank export — names nothing and stamps nothing.
    #[test]
    fn the_run_is_stamped_only_when_something_names_it() {
        assert_eq!(
            agent_run_patch(Some("5b1d2c3e-0000-4000-8000-000000000001".into())).unwrap(),
            Some(json!({ "agent_run": "5b1d2c3e-0000-4000-8000-000000000001" }))
        );
        assert_eq!(agent_run_patch(Some("  ".into())).unwrap(), None);
        assert_eq!(agent_run_patch(None).unwrap(), None);
        assert_eq!(AGENT_RUN_ENV, "BOSS_AGENT_RUN");
    }

    /// A gate that parks a car and has no run says so (backlog
    /// c8703bee): three runs built green cars whose gate-runs carry
    /// `agent_run` none, so the landing rule had no edge to follow and
    /// each would have aged into `died` — successful work recorded as a
    /// failure.
    #[test]
    fn a_park_intent_with_no_run_warns_and_says_what_will_happen() {
        let w = no_run_warning(true, None).expect("a parked car with no run is warned about");
        assert!(
            w.contains("BOSS_AGENT_RUN"),
            "the warning names the export that is missing: {w}"
        );
        assert!(
            w.contains("died"),
            "and the consequence, which is the part nobody would guess: {w}"
        );
        assert!(
            w.contains("hand-gating"),
            "and that a hand gate is legitimate, so the warning is not read as a fault: {w}"
        );
    }

    /// THE TWO CONTROLS, and both are needed. A gate with a run is
    /// fine; a gate with no park intent is a hand gate and was never
    /// going to land a run. Without these the warning would fire on
    /// every `boss gate` an operator runs, which is how a warning
    /// becomes noise and then becomes unread.
    #[test]
    fn a_run_or_no_park_intent_is_not_warned_about() {
        let run = json!({ AGENT_RUN_KEY: "5b1d2c3e-0000-4000-8000-000000000001" });
        assert_eq!(
            no_run_warning(true, Some(&run)),
            None,
            "a parked car whose run claims it is exactly right"
        );
        assert_eq!(
            no_run_warning(false, None),
            None,
            "a bare gate parks nothing, so no run was ever going to land on it"
        );
        assert_eq!(
            no_run_warning(false, Some(&run)),
            None,
            "and a run without a park intent is not this defect either"
        );
    }

    const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";

    /// A run's gate from the shared checkout is refused BEFORE anything
    /// is filed or stamped (backlog 916fe290): the refusal is read off
    /// `run` itself and must precede the first SoR client and the
    /// worktree stamp, or the run's record names `/work/boss`.
    #[test]
    fn the_shared_checkout_refusal_precedes_every_write() {
        let src = include_str!("gate.rs");
        let start = src.find("pub async fn run(").expect("fn run");
        let body = &src[start..];
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} is not in fn run"))
        };
        let refused = at("crate::shared_checkout::refusal(");
        assert!(refused < at("let agent_run = with_worktree("));
        let branch_client = body[refused..]
            .find("contact::client()")
            .expect("submission client after refusal");
        assert!(branch_client > 0);
        let reader = &body[..refused];
        assert!(
            reader.contains("return reservation::observe(&http, branch).await;"),
            "the earlier packet-handle client is exclusively a returning reader"
        );
    }

    /// A run's gate stamps the worktree it was launched from beside
    /// the run's edge (backlog a3355e14) — the one party that knows
    /// where the run was built. A hand gate names no run and stamps no
    /// worktree; a toplevel git could not read stamps none.
    #[test]
    fn a_runs_gate_stamps_the_worktree_it_was_launched_from() {
        let wt = "/work/boss/.claude/worktrees/agent-a9";
        assert_eq!(
            with_worktree(agent_run_patch(Some(RUN.into())).unwrap(), Some(wt.into())),
            Some(json!({ "agent_run": RUN, "worktree": wt }))
        );
        assert_eq!(with_worktree(None, Some(wt.into())), None, "a hand gate");
        assert_eq!(
            with_worktree(
                agent_run_patch(Some(RUN.into())).unwrap(),
                Some("  ".into())
            ),
            Some(json!({ "agent_run": RUN }))
        );
        assert_eq!(
            with_worktree(agent_run_patch(Some(RUN.into())).unwrap(), None),
            Some(json!({ "agent_run": RUN }))
        );
        assert_eq!(WORKTREE_KEY, "worktree");
    }

    /// A run's gate is BORN naming its run (backlog aaf5cafa): the
    /// silence clock's progress guard counts a gate only when its create
    /// body carried `agent_run`, because a later PATCH is a binding
    /// anyone can write. So the run and its worktree ride the create
    /// body, and a hand gate's body names neither.
    #[test]
    fn a_runs_gate_is_born_naming_its_run() {
        let wt = "/work/boss/.claude/worktrees/agent-a9";
        let run = with_worktree(agent_run_patch(Some(RUN.into())).unwrap(), Some(wt.into()));
        let body = born_with_run(
            gate_run_body("fix/x", "abc", "m.yaml", None, "emp-x"),
            run.as_ref(),
        );
        assert_eq!(body["metadata"]["agent_run"], RUN);
        assert_eq!(body["metadata"]["worktree"], wt);
        assert_eq!(body["metadata"]["branch"], "fix/x", "the body is kept");
        let hand = born_with_run(gate_run_body("fix/x", "abc", "m.yaml", None, "emp-x"), None);
        assert_eq!(hand, gate_run_body("fix/x", "abc", "m.yaml", None, "emp-x"));
        // The created packet's body passes through it before the POST.
        let src = include_str!("gate.rs");
        let body = &src[src.find("pub async fn run(").expect("fn run")..];
        let born = body
            .find("born_with_run(")
            .expect("run births with the run");
        let post = body
            .find("file_gate_packet(&http, body)")
            .expect("the create");
        assert!(born < post, "the run is in the body before it is POSTed");
    }

    /// What the waiter frees on its green is read off the GATE-RUN — the
    /// run's edge and the stamped worktree — never off this process's
    /// cwd. Either missing, nothing is freed.
    #[test]
    fn the_green_frees_what_the_gate_run_names_and_nothing_else() {
        let wt = "/work/boss/.claude/worktrees/agent-a9";
        let job = json!({ "metadata": { "agent_run": RUN, "worktree": wt, "branch": "fix/x" } });
        assert_eq!(
            green_frees(&job),
            Some((RUN.to_string(), PathBuf::from(wt), "fix/x".to_string()))
        );
        for md in [
            json!({ "worktree": wt, "branch": "fix/x" }),
            json!({ "agent_run": RUN, "branch": "fix/x" }),
            json!({ "agent_run": RUN, "worktree": "", "branch": "fix/x" }),
            json!({ "agent_run": "5b1d2c3e", "worktree": wt, "branch": "fix/x" }),
        ] {
            assert_eq!(green_frees(&json!({ "metadata": md })), None, "{md}");
        }
    }

    /// A prefix, a branch, or anything the landing handler would skip
    /// as an unusable link is refused at the terminal, naming the fix
    /// — pinned to the handler's shape (36 chars, hex and dashes).
    #[test]
    fn a_run_id_the_landing_rule_could_not_follow_is_refused_before_launch() {
        for bad in ["5b1d2c3e", "feat/x", "5b1d2c3e-0000-4000-8000-00000000000g"] {
            let why = agent_run_patch(Some(bad.into()))
                .expect_err("refused")
                .to_string();
            assert!(why.contains("BOSS_AGENT_RUN"), "{why}");
            assert!(why.contains("36-character"), "{why}");
            assert!(why.contains("unset it"), "{why}");
        }
    }
}

#[cfg(test)]
mod regate_tests {
    use super::*;
    use crate::sor_client::stub::one_request;

    fn red_run(id: &str, branch: &str, sha: &str) -> String {
        json!({
            "id": id, "kind": "gate-run", "status": "closed", "opened_on": "2026-09-18",
            "metadata": { "branch": branch, "sha": sha, "opened_at": "2026-09-18T10:00:00Z" },
            "steps": [{ "spec_slug": "record-verdict", "metadata": {
                "verdict": "failed",
                "receipt": "{\"verdict\":\"failed\",\"checks\":[{\"name\":\"test\",\"result\":\"FAIL\",\"seconds\":9}]}"
            }}]
        })
        .to_string()
    }

    /// A run the gate REFUSED before any check ran — the packet says
    /// `failed` (the protocol's only word for it) while the receipt says
    /// `refused` and carries the reason. Gate-run 924b4cbe's shape.
    fn refused_run(id: &str, branch: &str, sha: &str) -> String {
        json!({
            "id": id, "kind": "gate-run", "status": "closed", "opened_on": "2026-09-19",
            "metadata": { "branch": branch, "sha": sha, "opened_at": "2026-09-19T17:24:26Z" },
            "steps": [{ "spec_slug": "record-verdict", "metadata": {
                "verdict": "failed",
                "receipt": "{\"verdict\":\"refused\",\"refused_because\":\"pre-flight lint a-car-stays-under-the-edit-level could not answer (exit 3): the edit-level endpoint answered HTTP 000\",\"checks\":[{\"name\":\"a-car-stays-under-the-edit-level\",\"result\":\"refused\",\"seconds\":0}]}"
            }}]
        })
        .to_string()
    }

    fn page(run: String) -> &'static str {
        Box::leak(format!(r#"{{"data":[{run}],"total":1}}"#).into_boxed_str())
    }

    /// The read is narrowed AT THE SERVER to the branch and head — the
    /// containment door, url-encoded the way `boss job list --where`
    /// sends it — and to closed runs, since an open one is still
    /// running. Pinned as the string the wire carries.
    #[test]
    fn the_prior_read_narrows_on_branch_head_and_closed() {
        let q = prior_runs_query("fix/x", "abc123");
        assert!(
            q.starts_with("/api/jobs?kind=gate-run&status=closed&"),
            "{q}"
        );
        assert!(
            q.contains("metadata=%7B%22branch%22%3A%22fix%2Fx%22%2C%22sha%22%3A%22abc123%22%7D"),
            "{q}"
        );
    }

    /// Backlog 36cc4913: a red at this head, re-gated at the SAME head.
    /// The prior is read off the system of record and the stamp names
    /// it and its failing check.
    #[tokio::test]
    async fn a_prior_red_at_the_same_head_is_read_off_the_record() {
        let (base, stub) = one_request(page(red_run("aaaa1111-0000", "fix/x", "abc123"))).await;
        let http = crate::sor_client::machine_client().unwrap();
        let Some(boss_jobs::flake::Prior::Red(prior)) =
            observe_prior(&http, &base, "fix/x", "abc123").await
        else {
            panic!("a closed red at the same head is the prior")
        };
        assert_eq!(prior.id, "aaaa1111-0000");
        assert_eq!(prior.failed, vec!["test".to_string()]);
        let head = stub.await.unwrap().expect("the stub read a request");
        assert!(head.contains("kind=gate-run"), "{head}");
        assert!(
            head.contains("metadata=%7B%22branch%22"),
            "the read narrows: {head}"
        );
        assert_eq!(
            boss_jobs::flake::regate_patch(&prior, "abc"),
            json!({ "regate_of": "aaaa1111-0000", "prior_failed": ["test"], "regate_head": "abc" })
        );
    }

    /// A PRIOR THAT REFUSED IS NOT A RED (backlog bd4e8fb1, measured on
    /// gate-run 924b4cbe). The packet's verdict word is `failed` — the
    /// gate-run protocol has no other — and the receipt beside it says
    /// `refused` with the reason. The receipt wins here, so nothing is
    /// stamped and the flake tally never learns the lint's name.
    #[tokio::test]
    async fn a_prior_that_refused_is_read_as_a_refusal_and_stamps_nothing() {
        let (base, _stub) =
            one_request(page(refused_run("bbbb2222-0000", "fix/x", "abc123"))).await;
        let http = crate::sor_client::machine_client().unwrap();
        let Some(boss_jobs::flake::Prior::Refused { id, why }) =
            observe_prior(&http, &base, "fix/x", "abc123").await
        else {
            panic!("a receipt that says refused is a refusal, whatever the packet's word is")
        };
        assert_eq!(id, "bbbb2222-0000");
        assert!(why.contains("a-car-stays-under-the-edit-level"), "{why}");
    }

    /// A moved head is the author's fix, not a re-gate. The stub hands
    /// back a red at ANOTHER sha — what a server that ignored the
    /// `metadata=` parameter would do — and nothing is stamped.
    #[tokio::test]
    async fn a_red_at_another_head_is_not_a_regate_even_when_the_server_sends_it() {
        let (base, _stub) = one_request(page(red_run("aaaa1111-0000", "fix/x", "def456"))).await;
        let http = crate::sor_client::machine_client().unwrap();
        assert!(
            observe_prior(&http, &base, "fix/x", "abc123")
                .await
                .is_none()
        );
    }

    /// An unreadable record is not a prior: the gate runs, the stamp is
    /// simply absent — a dark SoR must not refuse a launch. Since
    /// backlog 034002b3 the read first waits out a rollout (the launch's
    /// own POST needs the SoR anyway), so this walks that window on a
    /// paused clock: still None, and no real two minutes spent.
    #[tokio::test(start_paused = true)]
    async fn an_unreachable_record_stamps_nothing_and_refuses_nothing() {
        let http = crate::sor_client::machine_client().unwrap();
        let started = tokio::time::Instant::now();
        assert!(
            observe_prior(&http, "http://127.0.0.1:9", "fix/x", "abc123")
                .await
                .is_none()
        );
        assert!(
            started.elapsed() >= crate::train::ROLL_WAIT.window,
            "a dark SoR is waited out before the stamp is given up"
        );
    }

    /// The packet a withdrawal reads back, OPEN with its verdict recorded
    /// and the `withdrawn` terminal in `terminal`, or CLOSED once it
    /// completed — gate-run 80f7d03b's shape, one read apart.
    fn read_after_withdraw(status: &str, terminal: Option<&str>) -> String {
        let mut steps = vec![
            json!({"spec_slug": "record-verdict", "title": "Record the receipt",
                                    "status": "completed", "metadata": {"verdict": "withdrawn"}}),
        ];
        if let Some(t) = terminal {
            steps.push(
                json!({"spec_slug": "withdrawn", "kind": "outcome", "status": t,
                              "metadata": {"outcome_kind": "withdrawn"}}),
            );
        }
        json!({"id": "80f7d03b-a080-41d9-9dfd-87efeca6b34a", "kind": "gate-run",
               "status": status, "workflow_version": 8, "steps": steps})
        .to_string()
    }

    /// THE DELAYED TERMINAL, OVER THE WIRE (backlog 7905cb5d). The record
    /// answers OPEN twice — verdict recorded, terminal not yet completed —
    /// and CLOSED on the third read. The read-back waits it out and
    /// reports the close; the one-read door it replaces answered the
    /// first OPEN with exit 1 and a v3 publish nobody needed.
    #[tokio::test]
    async fn a_withdrawal_whose_terminal_lands_late_is_read_back_closed() {
        use crate::sor_client::stub::answers_in_order;
        let (base, served) = answers_in_order(vec![
            ("200 OK", read_after_withdraw("open", Some("ready"))),
            ("200 OK", read_after_withdraw("open", Some("ready"))),
            ("200 OK", read_after_withdraw("closed", Some("completed"))),
        ])
        .await;
        let http = crate::sor_client::machine_client().unwrap();
        let (last, reads) =
            read_back_withdrawal(&http, &base, "80f7d03b", 10, std::time::Duration::ZERO).await;
        assert_eq!(last, Ok(WithdrawalReadback::Closed));
        assert_eq!(reads, 3, "stops on the close, does not spend the budget");
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_withdrawal_read_of_another_completed_verdict_stops_immediately() {
        use crate::sor_client::stub::answers_in_order;
        let mut live: Value =
            serde_json::from_str(&read_after_withdraw("open", Some("pending"))).unwrap();
        live["steps"][0]["metadata"]["verdict"] = json!("green");
        let body = live.to_string();
        let (base, served) =
            answers_in_order(vec![("200 OK", body.clone()), ("200 OK", body)]).await;
        let http = crate::sor_client::machine_client().unwrap();
        let (last, reads) =
            read_back_withdrawal(&http, &base, "race", 2, std::time::Duration::ZERO).await;
        assert_eq!(
            last,
            Ok(WithdrawalReadback::OtherVerdict {
                verdict: "green".into()
            })
        );
        assert_eq!(
            reads, 1,
            "a completed verdict cannot be overwritten by waiting"
        );
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A MISSING TERMINAL IS JUDGED ON THE FIRST READ, not waited out:
    /// the outcome steps are put on the packet at admission, so no later
    /// read can grow one.
    #[tokio::test]
    async fn a_missing_terminal_is_reported_without_waiting_out_the_budget() {
        use crate::sor_client::stub::answers_in_order;
        let (base, served) =
            answers_in_order(vec![("200 OK", read_after_withdraw("open", None))]).await;
        let http = crate::sor_client::machine_client().unwrap();
        let (last, reads) =
            read_back_withdrawal(&http, &base, "80f7d03b", 10, std::time::Duration::ZERO).await;
        assert_eq!(
            last,
            Ok(WithdrawalReadback::MissingTerminal { version: Some(8) })
        );
        assert_eq!(reads, 1);
        assert_eq!(served.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A READ THAT FAILS STAYS UNKNOWN: two refused reads leave the last
    /// error as the observation, whole, and no readback is invented.
    #[tokio::test]
    async fn a_failing_read_back_stays_unknown_and_keeps_its_error() {
        use crate::sor_client::stub::answers_in_order;
        let (base, _served) = answers_in_order(vec![
            (
                "503 Service Unavailable",
                r#"{"error":"draining"}"#.to_string(),
            ),
            (
                "503 Service Unavailable",
                r#"{"error":"draining"}"#.to_string(),
            ),
        ])
        .await;
        let http = crate::sor_client::machine_client().unwrap();
        let (last, reads) =
            read_back_withdrawal(&http, &base, "80f7d03b", 2, std::time::Duration::ZERO).await;
        assert_eq!(reads, 2);
        let err = last.expect_err("a failed read is not a readback");
        assert!(err.contains("503"), "{err}");
        assert!(err.contains("draining"), "the server's own words: {err}");
    }
}

/// The hand-off to the gate and the run's worker (backlog 0c55e31d).
#[cfg(test)]
mod hand_off_race_tests;

#[cfg(test)]
mod hand_to_gate_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const RUN: &str = "5b1d2c3e-0000-4000-8000-000000000001";

    /// A controller that only stops, and says whom it stopped.
    struct Stopping(Arc<Mutex<Vec<String>>>);

    #[async_trait::async_trait]
    impl crate::dispatch_worker::Workers for Stopping {
        async fn ensure(&self, _: &str, _: &Path) -> Result<Option<Value>> {
            bail!("the hand-off never asks for a worker")
        }
        async fn stop(&self, run: &str) -> Result<Option<Value>> {
            self.0.lock().unwrap().push(format!("stop {run}"));
            Ok(Some(
                json!({"run": run, "session": "dev-build-0123456789abcdef", "state": "retired"}),
            ))
        }
    }

    /// The run's record: read, and merged into by the metadata door.
    async fn run_record() -> (String, Arc<Mutex<Value>>) {
        use axum::{
            Json, Router,
            routing::{get, patch},
        };
        let run = Arc::new(Mutex::new(
            json!({"id": RUN, "kind": "agent-run", "status": "open", "metadata": {}}),
        ));
        let (read, write) = (run.clone(), run.clone());
        let app = Router::new()
            .route(
                &format!("/api/jobs/{RUN}"),
                get(move || {
                    let read = read.clone();
                    async move { Json(read.lock().unwrap().clone()) }
                }),
            )
            .route(
                &format!("/api/jobs/{RUN}/metadata"),
                patch(move |Json(body): Json<Value>| {
                    let write = write.clone();
                    async move {
                        let mut run = write.lock().unwrap();
                        for (key, value) in body.as_object().unwrap() {
                            run["metadata"][key] = value.clone();
                        }
                        axum::http::StatusCode::NO_CONTENT
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), run)
    }

    /// Once the durable submission naming the run is accepted, the run's
    /// worker is retired and the controller's receipt read back on the
    /// run — the car is the gate's. A hand gate names no run and asks
    /// the controller nothing.
    #[tokio::test]
    async fn the_hand_off_retires_the_runs_worker_and_reads_its_receipt_back() {
        let (base, run) = run_record().await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let http = crate::sor_client::machine_client().unwrap();
        let stamped = with_worktree(
            agent_run_patch(Some(RUN.into())).unwrap(),
            Some("/t".into()),
        );
        // A receipt that is not an exact acceptance naming the run: no
        // hand-off record is written (the run keeps its slot), and the
        // worker is retired all the same.
        let receipt = super::agent_run_tests::unaccepted_receipt();
        hand_to_gate(
            &Stopping(seen.clone()),
            &http,
            &base,
            stamped.as_ref(),
            &receipt,
            Ok("agent-claude-b".into()),
        )
        .await;
        assert_eq!(*seen.lock().unwrap(), vec![format!("stop {RUN}")]);
        assert_eq!(
            run.lock().unwrap()["metadata"][crate::dispatch_worker::RETIREMENT_KEY]["session"],
            "dev-build-0123456789abcdef"
        );
        assert!(
            run.lock().unwrap()["metadata"]
                .get(boss_jobs::gate_handoff::KEY)
                .is_none(),
            "an unaccepted receipt records no hand-off"
        );
        hand_to_gate(
            &Stopping(seen.clone()),
            &http,
            &base,
            None,
            &receipt,
            Ok("agent-claude-b".into()),
        )
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1, "a hand gate retires nothing");
        // No signer: neither the record nor the retirement is attempted.
        hand_to_gate(
            &Stopping(seen.clone()),
            &http,
            &base,
            stamped.as_ref(),
            &receipt,
            Err(anyhow::anyhow!("unnamed")),
        )
        .await;
        assert_eq!(seen.lock().unwrap().len(), 1, "no signer retires nothing");
    }

    const BUILDING: &str = "5b1d2c3e-0000-4000-8000-0000000000b1";
    const CLAIM: &str = "5b1d2c3e-0000-4000-8000-0000000000c1";

    /// The server's receipt of a durable submission accepted for `RUN`,
    /// whose source claim read `building` holding `claim` — the exact
    /// acceptance `boss_jobs::gate_reservation::acceptance` holds it to.
    fn accepted(claim: &str) -> boss_jobs::conditional_metadata::Receipt {
        accepted_for(RUN, BUILDING, claim)
    }

    /// [`accepted`] for any run and `building` step — the race tests'
    /// run is filed through the real jobs API, which names its own ids.
    pub(super) fn accepted_for(
        run: &str,
        building: &str,
        claim: &str,
    ) -> boss_jobs::conditional_metadata::Receipt {
        use boss_jobs::gate_reservation::{LaunchIntent, Submission};
        let gate = boss_core::job::JobId::new();
        let command = uuid::Uuid::new_v4();
        let locators = json!({"branch": "feat/x", "sha": "abc123", "agent_run": run,
            "worktree": "/scratch/wt"});
        let mut source = locators.as_object().cloned().unwrap();
        source.insert(
            "gate_source_claim".into(),
            json!({"contract_version": 1, "run": run, "building_step": building,
                "holder": "agent-claude-b", BUILDING_CLAIM: claim}),
        );
        let submission = Submission {
            contract_version: 1,
            command,
            submitted_by: "agent-claude-b".into(),
            supervisor: "automation:train-conductor".into(),
            intent: LaunchIntent {
                contract_version: 1,
                packet: gate.to_string(),
                namespace: "boss-gates".into(),
                name: "gate-x".into(),
                head: "abc123".into(),
                mode: "auto".into(),
                transition_generation: None,
                file_id: "file".into(),
                sha256: "0".repeat(64),
                size_bytes: 1,
            },
            source,
        };
        let encoded = serde_json::to_value(&submission).unwrap();
        let mut job = boss_core::job::Job::new(
            "gate-run",
            boss_core::job::Subject::new("custom", "bosspipeline"),
            "gate: feat/x",
            "emp-owner",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 8).unwrap(),
        );
        job.id = gate;
        job.status = boss_core::job::JobStatus::Open;
        job.metadata = locators;
        job.metadata["gate_submission"] = encoded.clone();
        job.metadata["_immutable_metadata"] = json!({"gate_submission": encoded});
        let mut patch = serde_json::Map::new();
        patch.insert("gate_submission".into(), encoded);
        boss_jobs::conditional_metadata::Receipt {
            contract_version: 2,
            job_id: gate,
            actor: "agent-claude-b".into(),
            command: boss_jobs::conditional_metadata::Command {
                contract_version: 2,
                idempotency_key: command,
                expected: Default::default(),
                patch,
                immutable_keys: vec!["gate_submission".into()],
                expected_step: None,
                guarded_keys: vec![],
            },
            applied_at: chrono::Utc::now(),
            event_id: uuid::Uuid::new_v4(),
            receipt_event_id: Some(uuid::Uuid::new_v4()),
            job,
        }
    }

    /// The run as the jobs API returns it: `building` active holding
    /// `held`, and a `verdict` step when its protocol version has one.
    fn run_row(held: &str, verdict: bool) -> Value {
        let mut steps = vec![
            json!({"id": BUILDING, "spec_slug": "building", "status": "active",
            "assignee_id": "agent-claude-b",
            "metadata": {"resource_claim": {"id": held}}}),
        ];
        if verdict {
            steps.push(json!({"id": "5b1d2c3e-0000-4000-8000-0000000000b2",
                "spec_slug": "verdict", "status": "pending", "metadata": {}}));
        }
        json!({"id": RUN, "kind": "agent-run", "status": "open", "metadata": {}, "steps": steps})
    }

    type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

    /// A jobs API that answers the run read with `row` (and the versioned
    /// step read with its first step at version `v-1`), records every
    /// call (method, path, body), and refuses the conditional completion
    /// with 409 when `refuse_exit` — the server's answer to a row that
    /// moved since it was read.
    async fn recorder(row: Value, refuse_exit: bool) -> (String, Calls) {
        use axum::response::IntoResponse;
        use axum::{Router, body::Bytes, http::Method, http::Uri};
        let calls: Calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let (seen, row) = (seen.clone(), row.clone());
            async move {
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let path = uri.path().to_string();
                seen.lock()
                    .unwrap()
                    .push((method.to_string(), path.clone(), body));
                if method == Method::GET && path.ends_with("/version") {
                    let step = row["steps"][0].clone();
                    return (
                        axum::http::StatusCode::OK,
                        axum::Json(json!({"step": step, "version": "v-1"})),
                    )
                        .into_response();
                }
                if method == Method::GET {
                    return (axum::http::StatusCode::OK, axum::Json(row)).into_response();
                }
                if method == Method::POST && refuse_exit {
                    return (axum::http::StatusCode::CONFLICT, "stale claim").into_response();
                }
                (axum::http::StatusCode::OK, axum::Json(json!({}))).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), calls)
    }

    async fn hand(
        row: Value,
        receipt: &boss_jobs::conditional_metadata::Receipt,
        refuse: bool,
    ) -> Calls {
        let (base, calls) = recorder(row, refuse).await;
        let http = crate::sor_client::machine_client().unwrap();
        let stamped = with_worktree(
            agent_run_patch(Some(RUN.into())).unwrap(),
            Some("/scratch/wt".into()),
        );
        hand_to_gate(
            &Stopping(Arc::new(Mutex::new(Vec::new()))),
            &http,
            &base,
            stamped.as_ref(),
            receipt,
            Ok("agent-claude-b".into()),
        )
        .await;
        calls
    }

    fn step_writes(calls: &Calls) -> Vec<(String, String, Value)> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("/steps/"))
            .cloned()
            .collect()
    }

    /// THE ROBOT EXITS AT THE HAND-OFF (backlog 87d1ae40). Measured
    /// 2026-11-08: robots:opus 6 of 6 held while one robot was building,
    /// five of them by runs whose cars were waiting in the gate line. At
    /// the accepted submission the run's `building` is ended `handed` in
    /// ONE conditional completion (review R1 of car d6f24cc7): the
    /// evidence rides it, and it is judged on the versioned read of a
    /// `building` holding EXACTLY the claim id the gate's source claim
    /// read. Nothing is written on the gate's own packet: the verdict
    /// stays the gate's.
    #[tokio::test]
    async fn the_hand_off_ends_building_handed_in_one_write_judged_on_its_read() {
        let receipt = accepted(CLAIM);
        let calls = hand(run_row(CLAIM, true), &receipt, false).await;
        let writes: Vec<_> = step_writes(&calls)
            .into_iter()
            .filter(|(method, _, _)| method != "GET")
            .collect();
        let step = format!("/api/jobs/{RUN}/steps/{BUILDING}");
        assert_eq!(writes.len(), 1, "{writes:?}");
        assert_eq!(
            (writes[0].0.as_str(), writes[0].1.as_str()),
            ("POST", format!("{step}/complete-if").as_str())
        );
        let body = &writes[0].2;
        assert_eq!(
            body["expected"],
            json!({"status": "active", "assignee_id": "agent-claude-b", "version": "v-1"})
        );
        assert!(body["operation_id"].is_string(), "{body}");
        let evidence = &body["evidence"];
        assert_eq!(evidence["result"], "handed");
        // The gate-run is named as one, under the key the verdict rules
        // write: a run's car is a different packet (backlog 65d7de09).
        let gate_run = &evidence["gate_run"];
        assert_eq!(
            gate_run[boss_jobs::gate_handoff::EVIDENCE_ID],
            receipt.job_id.to_string()
        );
        assert!(gate_run.get("car").is_none(), "{gate_run}");
        assert_eq!(evidence["gate_run"]["branch"], "feat/x");
        assert_eq!(evidence["gate_run"]["worktree"], "/scratch/wt");
        let gate = format!("/api/jobs/{}", receipt.job_id);
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .all(|(_, path, _)| !path.starts_with(&gate)),
            "the gate's own packet is untouched by the exit: {:?}",
            calls.lock().unwrap()
        );
    }

    /// A run admitted under an agent-run version with no `verdict` step
    /// keeps its slot to the verdict (its terminals still hang off
    /// `building`), and a `building` holding another claim than the one
    /// the gate's source read — released and claimed again — is another
    /// executor's to end. Neither is written.
    #[tokio::test]
    async fn the_hand_off_leaves_an_older_run_and_a_moved_claim_alone() {
        for (case, row) in [
            ("no verdict step", run_row(CLAIM, false)),
            (
                "a moved claim",
                run_row("5b1d2c3e-0000-4000-8000-0000000000c2", true),
            ),
        ] {
            let calls = hand(row, &accepted(CLAIM), false).await;
            assert!(step_writes(&calls).is_empty(), "{case}: {calls:?}");
        }
    }

    /// A completion the server refuses wrote nothing — not the evidence
    /// either — so the hand-off sends nothing after it: no `handed` is
    /// left on an open `building` for a later verdict to trip over.
    #[tokio::test]
    async fn a_refused_completion_leaves_nothing_to_take_back() {
        let calls = hand(run_row(CLAIM, true), &accepted(CLAIM), true).await;
        let writes: Vec<_> = step_writes(&calls)
            .into_iter()
            .filter(|(method, _, _)| method != "GET")
            .collect();
        assert_eq!(writes.len(), 1, "{writes:?}");
        assert!(writes[0].1.ends_with("/complete-if"), "{writes:?}");
    }

    /// The completion is judged on the VERSIONED read: a `building` that
    /// a verdict already ended, or that holds another claim by then, is
    /// not completed — the verdict, or the new holder, owns it.
    #[test]
    fn the_completion_is_judged_on_the_versioned_read() {
        let read = |status: &str, claim: &str| {
            json!({"version": "v-2", "step": {"status": status,
                "assignee_id": "agent-claude-b",
                "metadata": {"resource_claim": {"id": claim}}}})
        };
        let op = uuid::Uuid::new_v4();
        let ok = handed_completion(
            &read("active", CLAIM),
            CLAIM,
            json!({"result": "handed"}),
            op,
        )
        .expect("an active building holding the source-read claim");
        assert_eq!(ok["expected"]["version"], "v-2");
        assert_eq!(ok["operation_id"], json!(op));
        for (case, read) in [
            ("ended by its verdict", read("completed", CLAIM)),
            (
                "claimed again",
                read("active", "5b1d2c3e-0000-4000-8000-0000000000c2"),
            ),
            ("no version", json!({"step": {"status": "active"}})),
        ] {
            assert!(
                handed_completion(&read, CLAIM, json!({}), op).is_err(),
                "{case}"
            );
        }
    }

    /// THE RELEASE POINTS ARE ONE (backlog 0c55e31d). The worker retires
    /// in `hand_to_gate`, which runs at the durable submission's
    /// acceptance; allocation item 3 (a99dd722) ends the run's slot at
    /// that same acceptance by writing its `gate_handoff` record. Until
    /// that car lands the tie is only named here; once a tree carries the
    /// record, it must be written from `hand_to_gate`, beside the worker's
    /// retirement, so the two cannot drift to different points again.
    #[test]
    fn the_worker_retires_where_the_run_stops_holding_its_slot() {
        let src = include_str!("gate.rs");
        let accepted = src
            .find("let receipt = reservation::submit(&http, &intent")
            .expect("the durable submission's acceptance");
        let block = &src[accepted..];
        let block = &block[..block.find("car_into_gate(branch").expect("its end")];
        assert!(
            block.contains("hand_to_gate("),
            "the accepted durable submission must hand the run to the gate: {block}"
        );
        let start = src
            .find("pub(crate) async fn hand_to_gate(")
            .expect("the hand-off");
        let body = &src[start..];
        let body = &body[..body.find("\n}\n").expect("its end")];
        assert!(
            body.contains("dispatch_worker::retire_at("),
            "the hand-off must retire the run's worker: {body}"
        );
        // Spelled in two halves so this test's own text is not the match.
        let slot_release = ["gate", "_handoff::"].concat();
        if src.contains(&slot_release) {
            assert!(
                body.contains("hand_off("),
                "THE REMAINING TIE (backlog 0c55e31d with a99dd722): this tree writes the \
                 run's `gate_handoff` record, which ends its slot, and `hand_to_gate` does not \
                 write it — move the `hand_off(..)` record into `hand_to_gate`, beside the \
                 worker's retirement, so the slot and the worker are given up at one point"
            );
        }
    }
}

/// THE QUEUED WAITER IS RETIRED (backlog 7d9fdff2). Since policy v10
/// (e1943ef0, 2026-10-19) every `boss gate` is a durable submission the
/// resident supervisor launches; the process-held place in line — the
/// waiter's heartbeat, its own Job create, the line it merged with the
/// resident one — ran only for a policy row naming the legacy owner,
/// and none has since. Measured 2026-11-15: train-conductor v12 names
/// resident and both open gate-runs were durable.
#[cfg(test)]
mod retired_waiter_tests {
    /// The waiter's code is gone from the tree, not merely unreached:
    /// what wrote a place (its patch and heartbeat loop) and what merged
    /// one into the resident line — including the tiered line's count of
    /// legacy places ahead (`legacy_ahead`, 64d960e7). The READERS of old
    /// places (the abandoned list `boss orient` prints) stay while residue
    /// can exist. The waiter's count of residents went when its last reader
    /// did: the dock, whose re-gate is in the line itself (09530543). Each
    /// name is spelled in halves so this test's own text is not the match.
    #[test]
    fn the_legacy_queued_waiter_is_not_compiled() {
        let src = [
            include_str!("gate.rs"),
            include_str!("gate/reservation.rs"),
            include_str!("gate/reservation/line_order.rs"),
        ]
        .concat();
        for gone in [
            ["fn places_past", "_the_bound("].concat(),
            ["async fn resident", "_places("].concat(),
            ["async fn wait_", "for_slot("].concat(),
            ["fn queue_place", "_patch("].concat(),
            ["fn mixed", "_line("].concat(),
            ["fn places_taken", "_before("].concat(),
            ["fn legacy", "_ahead("].concat(),
            ["const QUEUE", "_CAP"].concat(),
        ] {
            assert!(
                !src.contains(&gone),
                "{gone:?} is still compiled: the legacy queued waiter was retired (7d9fdff2)"
            );
        }
    }

    /// A row naming the retired owner is refused, naming the policy
    /// version it read and this item; a resident row passes unchanged.
    #[test]
    fn a_policy_naming_the_legacy_owner_is_refused() {
        let row = |owner: &str| serde_json::json!({"name": "train-conductor", "version": 9, "gate_queue_owner": owner});
        assert_eq!(
            super::resident_policy(row("resident")).unwrap(),
            row("resident")
        );
        let why = format!("{:#}", super::resident_policy(row("legacy")).unwrap_err());
        assert!(
            why.contains("7d9fdff2") && why.contains("legacy") && why.contains("v9"),
            "{why}"
        );
        assert!(why.contains("Nothing was filed"), "{why}");
    }
}
