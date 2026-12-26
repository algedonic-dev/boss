//! A reported green run frees its worktree's cargo target on the dev
//! pod scratch (backlog 4e17c49d, decided 2026-09-24).
//!
//! WHY. Every builder builds through `infra/dev/wt-cargo`, which
//! reflink-seeds a target of its own at `/scratch/target-<worktree
//! basename>` — `target-agent-<id>` for a builder's harness worktree.
//! Nothing removed it when the run ended: it sat until the hourly or
//! build-triggered LRU reclaim (`infra/cluster/dev-scratch-reclaim.sh`,
//! backlog 3f2a08ab) reached it. Measured 2026-09-24 ~05:20Z: /scratch
//! held ~52 GB in 10 `target-agent-*` dirs, ~38 GB of them belonging to
//! runs already reported (the largest 19 GB) — and the dev pod had been
//! evicted at 01:27Z that morning with /scratch at ~430 GiB against its
//! 100Gi request. The operator's hand removal was refused by the
//! harness, which was right: a bounded reclaim is the machine's.
//!
//! WHEN. `boss dispatch --report` is the handback verb, so the run's
//! end is the one moment something KNOWS the target is finished with.
//! It frees the target only once the run is GREEN — `building` closed
//! `gated`, which the landing rule writes on the gate's green (a parked
//! car was green first, so this covers it), or, for a run `handed` to
//! its gate since agent-run v14 (backlog 87d1ae40), `verdict` closed
//! `gated`, where the same rule writes it. Until backlog 25dee494 this
//! read `building` alone, so every handed run's report kept its target
//! as "not green" (run 3397e170, ~6.8G a target). A run that is not green
//! keeps its target: a red gate's rescue rebuilds in that worktree, and
//! a warm target is the difference between seconds and a cold build.
//! The report says so, and says the gate's waiter frees it at the green
//! below — it used to name a second `--report`, which nothing sends
//! since the landing rule lands the first one (backlog bb32b2a0).
//!
//! AND AT THE GREEN ITSELF (backlog a3355e14, decided 2026-09-24). The
//! report is not the green: a background builder's run is reported by
//! the agent-stop hook when the Agent tool RETURNS, which for a
//! background agent is at launch (run 781e6e9e's report reads "(the
//! Agent tool returned no text)"), so the report above always found the
//! run not green and kept the target. The decision read "the
//! dispatcher's green handler frees it"; the dispatcher cannot — the
//! scratch is an emptyDir private to the dev pod (boss-dev.yaml: "a
//! sidecar, not a CronJob, because the two things it cleans are
//! pod-private"). The one party ON the pod that sees the green is the
//! gate that went green: `boss gate --wait`, in the builder's own shell,
//! reads its verdict off the gate-run, and the gate-run carries the
//! run's edge and the worktree it was launched from (both stamped at
//! launch). So the waiter frees the target there
//! ([`settle_at_green`]) and records it on the run, by [`GREEN_BY`]; a
//! later report reads that record and leaves it alone. A green nobody
//! waited for is still the hourly reclaim's.
//!
//! WHICH DIR. The gate stamps the worktree it was launched from (`git
//! rev-parse --show-toplevel`) beside the run's edge, and the landing
//! rule carries it onto `building` as `gate_run.worktree` (onto
//! `verdict` for a handed run, whose `building` carries the hand-off's
//! copy; two that disagree free nothing) — the one
//! record of where a run was built; the run packet's own `worktree` key
//! used to be the DISPATCHER's cwd, and `boss dispatch` no longer
//! writes it. A green from before that stamp still holds the branch
//! ([`crate::dispatch::run_branch`]), and git holds which linked
//! worktree has that branch checked out (`git worktree list
//! --porcelain`; git refuses one branch in two worktrees). The name is
//! then wt-cargo's own: [`target_dir`] is `wt_target_dir` in
//! `infra/dev/wt-target-dir.sh`, spelled here a third time beside
//! `worktree_target` in the reclaim script, and pinned equal to the
//! helper by `the_target_name_is_the_one_wt_cargo_builds_into`
//! (CLAUDE.md §9a). Only a BUILDER worktree qualifies — basename
//! `agent-*`, the same predicate wt-cargo bounds builders by — so the
//! operator's checkout, whose target is the warm seed, is never mapped.
//!
//! WHAT IT REFUSES. The seed (`WT_SEED` or the shared checkout's own
//! target); any path whose resolved parent is not the scratch root
//! (`WT_TARGET_ROOT`, default `/scratch`); a symlink; a name without the
//! `target-` prefix. If the seed cannot be identified, the target stays.
//! Each refusal is recorded.
//!
//! A REVIEWER RUN (backlog ff1d274f). A reviewer ships no car, so it
//! never gates and never goes green: its report printed "kept … for the
//! rescue", which was never true of it, and its target waited out the
//! hourly pass's 12 h stale window — 179 `target-review-*` entries on
//! 2026-10-18, about twelve finished dirs (~37 GB) on 2026-10-20. Its
//! tree is named for the run by reviewer rule 2 (`review-<first 8 of
//! your run id>`), so the target is `target-review-<first 8>` with no
//! stamp or worktree list needed, and the run's end is `building`
//! closing — delivered, refused or died — which rule 6 has it do before
//! its report. So the report frees it then, under every guard below; a
//! review still open keeps it and says so, and a run that died
//! unreported is the stale pass's.
//!
//! WHAT IT KEEPS: A TARGET A BUILD HOLDS (backlog 94cd0c23, 0c18deed).
//! A green is one car's, not the worktree's: run f24d896d's car C went
//! green and freed 25.4 GiB while car A was building in the same tree;
//! run 9770e6b1's car 1 took 66 of 168 test binaries out from under
//! car 2's running suite, which read as a red one; and on 2026-09-27 a
//! green under run 2c6626b4 freed 59 GiB while run 128821e6 compiled
//! in that worktree, and a test read 'never executed' until a rebuild.
//! So wt-cargo holds `<target>.lock` SHARED for its whole run
//! ([`lock_path`]), and [`free`] takes it EXCLUSIVE without waiting,
//! at the green and at the report alike: a lock that will not come is
//! a build now, and the target is kept with that reason on the run. It
//! asks the one party that knows — the build itself — rather than
//! inferring from open packets, which say nothing about whether cargo
//! is running in the tree this second. An idle tree between two cars
//! is still freed; that costs the next car a reseed, never a result.
//!
//! WHAT IT RECORDS. `scratch_target` on the run packet — the path and
//! the bytes freed, or why it kept or refused — and one stderr line.
//! Bytes are counted as `du` counts them (allocated blocks), which is
//! also how the kubelet measures the pod's scratch against its request.
//! A reflinked extent still shared with the seed is counted but frees
//! nothing on disk; the kubelet counts it all the same, so it is the
//! figure the eviction line reads. Freeing never fails the report: the
//! handback is the deliverable, and a target it could not free is the
//! hourly reclaim's.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The env knob wt-cargo reads for the per-worktree target root.
pub(crate) const ROOT_ENV: &str = "WT_TARGET_ROOT";
/// The env knob wt-cargo reads for the warm seed.
pub(crate) const SEED_ENV: &str = "WT_SEED";
/// wt-cargo's defaults, the pod's layout.
pub(crate) const DEFAULT_ROOT: &str = "/scratch";
/// A builder's harness worktree — the prefix wt-cargo bounds by.
const BUILDER_PREFIX: &str = "agent-";
/// Every per-worktree target's name starts so, including the default seed.
const TARGET_PREFIX: &str = "target-";
/// Who freed it, on the record: the waiter that saw the green, or the
/// handback that came after it.
pub(crate) const GREEN_BY: &str = "boss gate --wait, on its green";
pub(crate) const REPORT_BY: &str = "boss dispatch --report";
/// The profile whose runs review a car and ship none (backlog ff1d274f).
const REVIEWER_PROFILE: &str = "reviewer";
/// The tree a reviewer makes is named for its run, as reviewer rule 2
/// prescribes — `review-<first 8 of your run id>` — so wt-cargo builds
/// it into `target-review-<first 8>`. Pinned to the rules document by
/// `the_review_target_is_the_one_wt_cargo_builds_for_the_prescribed_tree`.
const REVIEW_TREE_PREFIX: &str = "review-";

/// Where this box keeps worktree targets, and the one it must never
/// touch, with the worktree list read at the CLI boundary.
#[derive(Debug, Clone)]
pub(crate) struct Scratch {
    pub root: PathBuf,
    pub seed_override: Option<PathBuf>,
    /// `git worktree list --porcelain`, or `None` when it could not
    /// be read here (not a checkout, no git).
    pub porcelain: Option<String>,
}

impl Scratch {
    /// The scratch settings and this checkout's worktree list.
    /// Blocking: it runs git.
    pub(crate) fn from_env() -> Self {
        let porcelain = std::process::Command::new("git")
            .args(["worktree", "list", "--porcelain"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let (root, seed_override) = roots_from_env();
        Scratch {
            root,
            seed_override,
            porcelain,
        }
    }
}

/// wt-cargo's scratch root and explicit seed override. The default
/// seed is resolved from the checkout at settlement.
pub(crate) fn roots_from_env() -> (PathBuf, Option<PathBuf>) {
    let path = |key: &str| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    (
        path(ROOT_ENV).unwrap_or_else(|| PathBuf::from(DEFAULT_ROOT)),
        path(SEED_ENV),
    )
}

/// wt-cargo uses the parent of Git's common directory as the shared
/// checkout and takes that checkout's target as its seed (d00fadb2).
fn seed_for_checkout(
    root: &Path,
    seed_override: Option<&Path>,
    checkout: &Path,
) -> Option<PathBuf> {
    if let Some(seed) = seed_override {
        return Some(seed.to_path_buf());
    }
    let checkout = crate::shared_checkout::read(checkout)?;
    target_dir(root, checkout.common_dir.parent()?)
}

/// The gate's stamp `key` under `gate_run` on the run's step `slug`,
/// when it names one.
fn gate_stamp(run: &Value, slug: &str, key: &str) -> Option<String> {
    crate::envelope::steps(run)
        .into_iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(slug))?
        .pointer(&format!("/metadata/gate_run/{key}"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(str::to_string)
}

/// Why a green that names two different `key`s frees nothing.
fn two_stamps(key: &str, verdict: &str, building: &str) -> String {
    format!(
        "its green names two {key}s — {verdict} on `verdict` and {building} on `building` — \
         so neither is known to be the run's, and nothing is freed"
    )
}

/// The worktree the run's gate stamped at launch, as `gate_run.worktree`
/// — on `building` for a run whose green closed it (the landing rule's),
/// and for a run HANDED to its gate on `verdict` (the landing rule's)
/// and on `building` (the hand-off's, backlog 87d1ae40). Either alone
/// names the tree; two that disagree name none, and are an `Err`
/// (backlog 25dee494).
pub(crate) fn stamped_worktree(run: &Value) -> Result<Option<PathBuf>, String> {
    let key = "worktree";
    match (
        gate_stamp(run, boss_jobs::gate_handoff::VERDICT_SLUG, key),
        gate_stamp(run, crate::dispatch::BUILDING_SLUG, key),
    ) {
        (Some(v), Some(b)) if v != b => Err(two_stamps(key, &v, &b)),
        (v, b) => Ok(v.or(b).map(PathBuf::from)),
    }
}

/// A BUILDER worktree's target (`agent-*`, the predicate wt-cargo
/// bounds builders by), or `None` for any other tree.
fn builder_target(root: &Path, worktree: &Path) -> Option<PathBuf> {
    let is_builder = worktree
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(BUILDER_PREFIX));
    target_dir(root, worktree).filter(|_| is_builder)
}

/// A reviewer run's tree, by the name its rules give it — or `None`
/// for any other run, or an id with no eight-character hex prefix.
fn review_tree(run: &Value) -> Option<PathBuf> {
    if run.pointer("/metadata/profile").and_then(Value::as_str) != Some(REVIEWER_PROFILE) {
        return None;
    }
    let short: String = run.get("id")?.as_str()?.chars().take(8).collect();
    (short.len() == 8 && short.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| PathBuf::from(format!("{REVIEW_TREE_PREFIX}{short}")))
}

fn not_a_builder(worktree: &Path, branch: &str) -> String {
    format!(
        "{} has {branch} checked out but is not a builder worktree ({BUILDER_PREFIX}*), \
         so its target is not the run's",
        worktree.display()
    )
}

/// The path the run's record says was already freed, when it says so.
fn already_freed(run: &Value) -> Option<String> {
    let rec = run.pointer("/metadata/scratch_target")?;
    rec.get("removed")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty())?;
    Some(
        rec.get("path")
            .and_then(Value::as_str)
            .unwrap_or("(path unrecorded)")
            .to_string(),
    )
}

/// How long a contended build lock is asked again before the target
/// counts as busy, and how often ([`hold_idle`] says why).
const BUSY_PATIENCE: std::time::Duration = std::time::Duration::from_secs(1);
const BUSY_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// The lock wt-cargo holds SHARED for its whole run, beside the target
/// it builds into: `<target>.lock` (`wt_target_lock` in
/// `infra/dev/wt-target-dir.sh`, pinned equal by
/// `the_lock_name_is_the_one_wt_cargo_holds`).
pub(crate) fn lock_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// wt-cargo's name for a worktree's target: `<root>/target-<basename>`.
pub(crate) fn target_dir(root: &Path, worktree: &Path) -> Option<PathBuf> {
    let name = worktree.file_name()?.to_str()?;
    Some(root.join(format!("{TARGET_PREFIX}{name}")))
}

/// The linked worktree that has `branch` checked out, read off `git
/// worktree list --porcelain`. The first block is always the main
/// worktree and is never returned.
pub(crate) fn worktree_on(porcelain: &str, branch: &str) -> Option<PathBuf> {
    let want = format!("branch refs/heads/{branch}");
    porcelain
        .split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .skip(1)
        .find(|block| block.lines().any(|l| l == want))
        .and_then(|block| block.lines().find_map(|l| l.strip_prefix("worktree ")))
        .map(PathBuf::from)
}

/// Did the run's gate go green? Its ending is `gated` — what the green's
/// landing rule writes on `building`, or, for a run `handed` to its gate
/// (agent-run v14, backlog 87d1ae40), on `verdict`. Read through
/// [`crate::dispatch::building_result`], the one reader of a run's
/// ending, because this one read `building` alone and so kept every
/// handed run's target as "not green" (run 3397e170; backlog 25dee494).
pub(crate) fn is_green(run: &Value) -> bool {
    crate::dispatch::building_result(run) == Some("gated")
}

/// What the report will do with the run's target.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Plan {
    Free {
        branch: String,
        worktree: PathBuf,
        target: PathBuf,
        /// Why the run is finished with it, for the line.
        because: String,
    },
    Keep(String),
}

/// How the run's `building` closed — its `result` — or `None` while it
/// is open.
fn building_closed(run: &Value) -> Option<String> {
    crate::envelope::steps(run)
        .into_iter()
        .find(|s| {
            s.get("spec_slug").and_then(Value::as_str) == Some(crate::dispatch::BUILDING_SLUG)
                && s.get("status").and_then(Value::as_str) == Some("completed")
        })
        .map(|s| {
            s.pointer("/metadata/result")
                .and_then(Value::as_str)
                .unwrap_or("with no result")
                .to_string()
        })
}

/// A REVIEWER RUN NEVER GATES (backlog ff1d274f), so the green below
/// never comes for it and its tree's target used to wait out the
/// hourly pass's stale window — ~37 GB of finished ones on 2026-10-20 —
/// while its report said a rescue needed it. Its `building` closing
/// (delivered, refused, died) is the end of the review: nothing builds
/// in that tree again, so the target goes. Before that it is reviewing.
fn review_plan(run: &Value, tree: PathBuf, root: &Path) -> Plan {
    let Some(result) = building_closed(run) else {
        return Plan::Keep(
            "a reviewer run's target is freed when its `building` closes, and this run's is \
             still open — the review may still build in its tree; the next --report or the \
             hourly stale-target pass frees it once idle"
                .into(),
        );
    };
    match target_dir(root, &tree) {
        Some(target) => Plan::Free {
            branch: crate::dispatch::run_branch(run)
                .unwrap_or_else(|| "(none: a review ships no branch)".into()),
            worktree: tree,
            target,
            because: format!(
                "its review closed {result} — a review never gates, so no rescue needs it"
            ),
        },
        None => Plan::Keep(format!("{} names no target", tree.display())),
    }
}

/// The decision, from the run and the worktree list alone.
pub(crate) fn plan(run: &Value, porcelain: Option<&str>, root: &Path) -> Plan {
    if let Some(tree) = review_tree(run) {
        return review_plan(run, tree, root);
    }
    if !is_green(run) {
        return Plan::Keep(
            "the run is not green (neither `building` nor, for a run handed to its gate, \
             `verdict` has closed `gated`), so its target stays for the rescue — a red gate \
             rebuilds in that worktree; the gate's waiter frees it when it sees the green, and \
             no second --report is owed"
                .into(),
        );
    }
    // A handed run's green names its branch on `verdict` too; one that
    // disagrees with the run's own is not known to be this run's.
    let branch = match (
        gate_stamp(run, boss_jobs::gate_handoff::VERDICT_SLUG, "branch"),
        crate::dispatch::run_branch(run),
    ) {
        (Some(v), Some(b)) if v != b => return Plan::Keep(two_stamps("branch", &v, &b)),
        (v, b) => b.or(v),
    };
    let stamped = match stamped_worktree(run) {
        Ok(stamped) => stamped,
        Err(why) => return Plan::Keep(why),
    };
    // The gate's own stamp first (a3355e14); the worktree list only for
    // a green from before the stamp existed.
    let worktree = match (stamped, branch.as_deref()) {
        (Some(stamped), _) => stamped,
        (None, None) => {
            return Plan::Keep(
                "the green names no branch and no worktree on `building`, so no worktree can \
                 be mapped to it"
                    .into(),
            );
        }
        (None, Some(branch)) => {
            let Some(porcelain) = porcelain else {
                return Plan::Keep(
                    "`git worktree list` could not be read here, so no worktree can be mapped \
                     to the run's branch"
                        .into(),
                );
            };
            let Some(worktree) = worktree_on(porcelain, branch) else {
                return Plan::Keep(format!(
                    "no linked worktree here has {branch} checked out — gone already, or \
                     another box; the hourly reclaim takes a gone worktree's target"
                ));
            };
            worktree
        }
    };
    let branch = branch.unwrap_or_else(|| "(no branch on the green)".into());
    match builder_target(root, &worktree) {
        Some(target) => Plan::Free {
            because: format!("its gate green on {branch}"),
            branch,
            worktree,
            target,
        },
        None => Plan::Keep(not_a_builder(&worktree, &branch)),
    }
}

/// What freeing did.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Freed {
    /// Removed, with the bytes `du` counted in them.
    Removed { bytes: u64, removed: Vec<PathBuf> },
    /// Nothing was there to remove.
    Absent,
    /// A build holds the target's lock right now, so it stays.
    Busy(String),
    /// A guard said no, or the removal failed.
    Refused(String),
}

/// Remove `target` (and a `.seeding` sibling wt-cargo left from a
/// killed copy) after every guard holds — and only while no build
/// holds it: the target's lock is taken EXCLUSIVE, non-blocking, and
/// held through the removal, so a wt-cargo that starts meanwhile waits
/// for it and then seeds afresh rather than building into a dir being
/// deleted under it.
pub(crate) fn free(target: &Path, root: &Path, seed: &Path) -> Freed {
    let mut seeding = target.as_os_str().to_owned();
    seeding.push(".seeding");
    let seeding = PathBuf::from(seeding);
    let there = |p: &Path| {
        !matches!(std::fs::symlink_metadata(p),
                  Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    };
    if !there(target) && !there(&seeding) {
        return Freed::Absent;
    }
    let _idle = match hold_idle(target) {
        Ok(lock) => lock,
        Err(kept) => return kept,
    };
    let mut bytes = 0u64;
    let mut removed = Vec::new();
    for dir in [target.to_path_buf(), seeding] {
        match std::fs::symlink_metadata(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Freed::Refused(format!("{} could not be read: {e}", dir.display())),
            Ok(m) if !m.is_dir() => {
                return Freed::Refused(format!(
                    "{} is not a directory (a symlink or a file), so it is not a target",
                    dir.display()
                ));
            }
            Ok(_) => {}
        }
        if let Err(why) = guard(&dir, root, seed) {
            return Freed::Refused(why);
        }
        bytes = bytes.saturating_add(du_bytes(&dir));
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            return Freed::Refused(format!(
                "removing {} failed part-way: {e} — the hourly reclaim takes what is left",
                dir.display()
            ));
        }
        removed.push(dir);
    }
    if removed.is_empty() {
        Freed::Absent
    } else {
        Freed::Removed { bytes, removed }
    }
}

/// The target's lock, taken EXCLUSIVE without waiting — or the reason
/// the target stays. wt-cargo holds it SHARED for its whole run (the
/// seed, the count pass, the build, every test binary), so a lock that
/// will not come is a build in this worktree right now: another car of
/// the same run, or another run reusing the worktree (backlog 94cd0c23,
/// 0c18deed). A lock that cannot even be opened is a keep as well — a
/// free that cannot ask is not a free that may guess.
pub(crate) fn hold_idle(target: &Path) -> Result<crate::file_lock::FileLock, Freed> {
    let path = lock_path(target);
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| {
            Freed::Refused(format!(
                "its build lock {} could not be opened ({e}), so whether a build holds the \
                 target cannot be asked — kept",
                path.display()
            ))
        })?;
    // A contended lock is asked again for BUSY_PATIENCE before it counts
    // as a build: a process that forks while holding the descriptor
    // hands its child a copy until the child's exec closes it, and in
    // boss-cli's own suite (1,608 tests, many spawning git and bash)
    // that brief copy read as a build once in the first full run. A
    // real build holds it for minutes, so a second of asking costs a
    // busy target one second and an idle one nothing.
    let deadline = std::time::Instant::now() + BUSY_PATIENCE;
    let tried = loop {
        match lock.try_lock() {
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(BUSY_POLL);
            }
            other => break other,
        }
    };
    match tried {
        Ok(()) => Ok(crate::file_lock::FileLock::held(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Err(Freed::Busy(format!(
            "a build holds {} (wt-cargo holds it for its whole run), so something is \
             compiling or testing in that worktree now — freeing it would take the build's \
             files out from under it; a later --report or the hourly reclaim frees it once idle",
            path.display()
        ))),
        Err(std::fs::TryLockError::Error(e)) => Err(Freed::Refused(format!(
            "its build lock {} could not be tried ({e}) — kept",
            path.display()
        ))),
    }
}

/// The guards every removal passes, on the RESOLVED path: its parent
/// is the scratch root, it is not the seed, and its name is a target's.
fn guard(dir: &Path, root: &Path, seed: &Path) -> Result<(), String> {
    let real = dir
        .canonicalize()
        .map_err(|e| format!("{} does not resolve: {e}", dir.display()))?;
    let real_root = root
        .canonicalize()
        .map_err(|e| format!("the scratch root {} does not resolve: {e}", root.display()))?;
    let real_seed = seed.canonicalize().unwrap_or_else(|_| seed.to_path_buf());
    if real == real_seed {
        return Err(format!(
            "{} is the warm seed {} — never freed by a run",
            dir.display(),
            seed.display()
        ));
    }
    if real.parent() != Some(real_root.as_path()) {
        return Err(format!(
            "{} is not directly under the scratch root {} — refused",
            real.display(),
            real_root.display()
        ));
    }
    let named = real
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(TARGET_PREFIX));
    if !named {
        return Err(format!(
            "{} is not named {TARGET_PREFIX}* — not a worktree target",
            real.display()
        ));
    }
    Ok(())
}

/// Bytes allocated under `dir`, as `du` counts them: every entry's
/// blocks, symlinks not followed. Unreadable entries count as zero —
/// the figure is a record of what was freed, not a guard.
pub(crate) fn du_bytes(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return 0;
    };
    let own = meta.blocks().saturating_mul(512);
    if !meta.is_dir() {
        return own;
    }
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| du_bytes(&e.path()))
        .fold(own, u64::saturating_add)
}

/// Bytes in the unit an operator reads a disk in.
fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn stamp(now: chrono::DateTime<chrono::Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The report's settlement: plan, free, and what to say and record.
/// The line is printed after `boss dispatch: run <short>`; the record
/// is `scratch_target` on the run packet — `None` when the gate's
/// waiter already freed it at the green, whose record stands.
pub(crate) fn settle(
    run: &Value,
    scratch: &Scratch,
    now: chrono::DateTime<chrono::Utc>,
) -> (String, Option<Value>) {
    let at = stamp(now);
    if let Some(path) = already_freed(run) {
        return (
            format!("already freed its scratch target {path} — the record on the run stands"),
            None,
        );
    }
    match plan(run, scratch.porcelain.as_deref(), &scratch.root) {
        Plan::Keep(why) => (
            format!("kept its scratch target: {why}"),
            Some(json!({ "kept": why, "at": at, "by": REPORT_BY })),
        ),
        Plan::Free {
            branch,
            worktree,
            target,
            because,
        } => {
            let (line, rec) = free_and_record(
                &branch,
                &worktree,
                &target,
                &scratch.root,
                scratch.seed_override.as_deref(),
                &at,
                REPORT_BY,
                &because,
            );
            (line, Some(rec))
        }
    }
}

/// The gate's settlement (backlog a3355e14): its own verdict is green,
/// so no run step needs reading — only the worktree it stamped at
/// launch, held to a builder's.
pub(crate) fn settle_at_green(
    worktree: &Path,
    branch: &str,
    root: &Path,
    seed_override: Option<&Path>,
    now: chrono::DateTime<chrono::Utc>,
) -> (String, Value) {
    let at = stamp(now);
    match builder_target(root, worktree) {
        Some(target) => free_and_record(
            branch,
            worktree,
            &target,
            root,
            seed_override,
            &at,
            GREEN_BY,
            &format!("its gate green on {branch}"),
        ),
        None => {
            let why = not_a_builder(worktree, branch);
            (
                format!("kept its scratch target: {why}"),
                json!({ "kept": why, "at": at, "by": GREEN_BY }),
            )
        }
    }
}

/// Free one mapped target and say what happened, both ways; `because`
/// is why the run is finished with it.
#[allow(clippy::too_many_arguments)]
fn free_and_record(
    branch: &str,
    worktree: &Path,
    target: &Path,
    root: &Path,
    seed_override: Option<&Path>,
    at: &str,
    by: &str,
    because: &str,
) -> (String, Value) {
    let path = target.display().to_string();
    let base = json!({
        "path": path,
        "worktree": worktree.display().to_string(),
        "branch": branch,
        "at": at,
        "by": by,
    });
    let with = |extra: Value| {
        let mut rec = base.clone();
        if let (Some(r), Some(e)) = (rec.as_object_mut(), extra.as_object()) {
            r.extend(e.clone());
        }
        rec
    };
    // A review plan carries only the run's worktree basename. Its
    // target is local to the checkout handling the report.
    let checkout = if worktree.is_absolute() {
        worktree
    } else {
        Path::new(".")
    };
    let freed = match seed_for_checkout(root, seed_override, checkout) {
        Some(seed) => free(target, root, &seed),
        None => Freed::Refused(format!(
            "the warm seed could not be identified from the checkout at {}",
            checkout.display()
        )),
    };
    match freed {
        Freed::Removed { bytes, removed } => (
            format!(
                "freed its scratch target {path} — {bytes} bytes ({}) as du counts them, \
                 {because}",
                gib(bytes)
            ),
            with(json!({
                "freed_bytes": bytes,
                "removed": removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            })),
        ),
        Freed::Absent => (
            format!("had no scratch target at {path} to free — nothing there"),
            with(json!({ "freed_bytes": 0, "absent": true })),
        ),
        Freed::Busy(why) => (
            format!("kept its scratch target {path}: {why}"),
            with(json!({ "kept": why })),
        ),
        Freed::Refused(why) => (
            format!("did NOT free its scratch target {path}: {why}"),
            with(json!({ "refused": why })),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_idle_guard_unlocks_with_an_inherited_descriptor_open() {
        let target = boss_testing::scratch_dir("idle-lock-inherited-descriptor");
        let guard = hold_idle(&target).unwrap();
        let inherited = guard.try_clone().unwrap();
        assert!(matches!(hold_idle(&target), Err(Freed::Busy(_))));
        drop(guard);
        assert!(
            hold_idle(&target).is_ok(),
            "a descriptor inherited before exec must not retain the idle lock"
        );
        drop(inherited);
    }

    fn green_run(branch: &str) -> Value {
        json!({
            "id": "781e6e9e-e260-4dc8-8c4b-b0f21c629585",
            "steps": [
                { "spec_slug": "building", "status": "completed",
                  "metadata": { "result": "gated",
                                "gate_run": { "branch": branch } } },
            ],
        })
    }

    fn porcelain(branch: &str, worktree: &str) -> String {
        format!(
            "worktree /work/boss\nHEAD 1111111111111111111111111111111111111111\nbranch refs/heads/{branch}\n\n\
             worktree /work/boss/.claude/worktrees/agent-other\nHEAD 2222222222222222222222222222222222222222\nbranch refs/heads/fix/other\n\n\
             worktree {worktree}\nHEAD 3333333333333333333333333333333333333333\nbranch refs/heads/{branch}-not\n\n\
             worktree /work/boss/.claude/worktrees/agent-detached\nHEAD 4444444444444444444444444444444444444444\ndetached\n\n\
             worktree {worktree}-mine\nHEAD 5555555555555555555555555555555555555555\nbranch refs/heads/{branch}\n\n"
        )
    }

    /// The name is wt-cargo's, read from the helper wt-cargo sources —
    /// a third spelling of it held equal to the first (CLAUDE.md §9a).
    #[test]
    fn the_target_name_is_the_one_wt_cargo_builds_into() {
        let helper = boss_testing::repo_root().join("infra/dev/wt-target-dir.sh");
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(r#". "$1" && wt_target_dir /scratch /work/boss/.claude/worktrees/agent-a18c"#)
            .arg("pin")
            .arg(&helper)
            .output()
            .expect("bash runs");
        assert!(out.status.success(), "{out:?}");
        let shell = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let ours = target_dir(
            Path::new("/scratch"),
            Path::new("/work/boss/.claude/worktrees/agent-a18c"),
        )
        .expect("a basename");
        assert_eq!(ours.display().to_string(), shell);
        assert_eq!(shell, "/scratch/target-agent-a18c");
    }

    #[test]
    fn the_seed_is_the_one_wt_cargo_reflinks_from() {
        let helper = boss_testing::repo_root().join("infra/dev/wt-target-dir.sh");
        let fixture = crate::worktree_release::tests::fixture("scratch-seed", None);
        let (root, seed_override) = roots_from_env();
        let out = std::process::Command::new("bash")
            .current_dir(&fixture.tree)
            .arg("-c")
            .arg(
                r#". "$1" &&
                common=$(git rev-parse --path-format=absolute --git-common-dir) &&
                target=$(wt_target_dir "${WT_TARGET_ROOT:-/scratch}" "$(dirname "$common")") &&
                printf '%s\n' "${WT_SEED:-$target}""#,
            )
            .arg("pin")
            .arg(helper)
            .output()
            .expect("bash runs");
        assert!(out.status.success(), "{out:?}");
        let seed = seed_for_checkout(&root, seed_override.as_deref(), &fixture.tree)
            .expect("resolved seed");
        assert_eq!(
            seed,
            PathBuf::from(String::from_utf8_lossy(&out.stdout).trim_end())
        );
        let fixture_root = boss_testing::scratch_dir("scratch-target-derived-seed");
        let default = seed_for_checkout(&fixture_root, None, &fixture.tree).expect("default seed");
        assert_eq!(default, fixture_root.join("target-repo"));
        filled(&default);
        let refusal = guard(&default, &fixture_root, &default).unwrap_err();
        assert!(refusal.contains("warm seed"), "{refusal}");
    }

    #[test]
    fn a_mapped_target_stays_when_its_checkout_cannot_name_the_seed() {
        let root = boss_testing::scratch_dir("scratch-target-unknown-seed");
        let missing = root.join("agent-missing");
        let target = root.join("target-agent-missing");
        filled(&target);
        let now = "2026-12-18T14:57:45Z".parse().unwrap();
        let (line, rec) = settle_at_green(&missing, "fix/x", &root, None, now);

        assert!(target.exists(), "{line}");
        let why = rec["refused"].as_str().expect("refusal recorded");
        assert!(why.contains("warm seed"), "{why}");
        assert!(why.contains("agent-missing"), "{why}");
        assert_eq!(
            seed_for_checkout(&root, Some(&target), &missing),
            Some(target)
        );
    }

    /// The branch maps to the LINKED worktree that has it checked out —
    /// never the main checkout, even on the same branch, and never a
    /// worktree whose branch merely starts with it.
    #[test]
    fn the_branch_maps_to_the_linked_worktree_that_has_it_out() {
        let text = porcelain("fix/x", "/work/boss/.claude/worktrees/agent-a1");
        assert_eq!(
            worktree_on(&text, "fix/x"),
            Some(PathBuf::from("/work/boss/.claude/worktrees/agent-a1-mine"))
        );
        assert_eq!(worktree_on(&text, "fix/nowhere"), None);
        // The main checkout on the branch alone maps to nothing.
        let only_main = "worktree /work/boss\nHEAD 11\nbranch refs/heads/fix/x\n\n";
        assert_eq!(worktree_on(only_main, "fix/x"), None);
    }

    #[test]
    fn only_a_gated_building_is_green() {
        assert!(is_green(&green_run("fix/x")));
        for (status, result) in [
            ("completed", "refused"),
            ("completed", "died"),
            ("completed", "delivered"),
            ("ready", "gated"),
        ] {
            let run = json!({ "steps": [{ "spec_slug": "building", "status": status,
                                          "metadata": { "result": result } }] });
            assert!(!is_green(&run), "{status}/{result}");
        }
        assert!(!is_green(&json!({ "steps": [] })));
    }

    /// Green, a branch, a builder worktree with it out: free that
    /// worktree's target. Anything short of that keeps it and says why.
    #[test]
    fn the_plan_frees_only_a_green_runs_builder_worktree_target() {
        let wt = "/work/boss/.claude/worktrees/agent-a1";
        let text = porcelain("fix/x", wt);
        let root = Path::new("/scratch");
        assert_eq!(
            plan(&green_run("fix/x"), Some(&text), root),
            Plan::Free {
                branch: "fix/x".into(),
                worktree: PathBuf::from(format!("{wt}-mine")),
                target: PathBuf::from("/scratch/target-agent-a1-mine"),
                because: "its gate green on fix/x".into(),
            }
        );

        let mut red = green_run("fix/x");
        red["steps"][0]["status"] = json!("ready");
        let Plan::Keep(why) = plan(&red, Some(&text), root) else {
            panic!("a run that is not green keeps its target");
        };
        assert!(why.contains("rescue"), "{why}");
        assert!(why.contains("--report"), "names the second report: {why}");

        let Plan::Keep(why) = plan(&green_run("fix/nowhere"), Some(&text), root) else {
            panic!("no worktree, nothing to map");
        };
        assert!(why.contains("fix/nowhere"), "{why}");

        let Plan::Keep(why) = plan(&green_run("fix/x"), None, root) else {
            panic!("no worktree list, nothing to map");
        };
        assert!(why.contains("worktree list"), "{why}");

        // A worktree that is not a builder's is never mapped: the
        // operator's own trees are not the run's.
        let human = "worktree /work/boss\nHEAD 1\nbranch refs/heads/main\n\n\
                     worktree /work/boss-wt/fix-x\nHEAD 2\nbranch refs/heads/fix/x\n\n";
        let Plan::Keep(why) = plan(&green_run("fix/x"), Some(human), root) else {
            panic!("a non-builder worktree keeps its target");
        };
        assert!(why.contains("agent-"), "{why}");

        let mut no_branch = green_run("fix/x");
        no_branch["steps"][0]["metadata"] = json!({ "result": "gated" });
        assert!(matches!(plan(&no_branch, Some(&text), root), Plan::Keep(_)));
    }

    fn filled(dir: &Path) {
        std::fs::create_dir_all(dir.join("debug/deps")).unwrap();
        std::fs::write(dir.join("CACHEDIR.TAG"), b"Signature").unwrap();
        std::fs::write(dir.join("debug/deps/libx.rlib"), vec![7u8; 64 * 1024]).unwrap();
    }

    /// Removed, with the bytes du counts — the sibling `.seeding` a
    /// killed copy left goes with it, and nothing else in the root.
    #[test]
    fn free_removes_the_target_and_counts_its_bytes() {
        let root = boss_testing::scratch_dir("scratch-target-free");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-agent-a1");
        filled(&target);
        filled(&root.join("target-agent-a1.seeding"));
        filled(&root.join("target-agent-b2"));

        let Freed::Removed { bytes, removed } = free(&target, &root, &seed) else {
            panic!("freed");
        };
        assert!(bytes >= 64 * 1024, "du counts the rlib: {bytes}");
        assert_eq!(removed.len(), 2, "{removed:?}");
        assert!(!target.exists());
        assert!(!root.join("target-agent-a1.seeding").exists());
        assert!(
            seed.join("debug/deps/libx.rlib").exists(),
            "the seed stands"
        );
        assert!(
            root.join("target-agent-b2/CACHEDIR.TAG").exists(),
            "another run's stands"
        );

        assert_eq!(free(&target, &root, &seed), Freed::Absent);
    }

    /// The seed, a path outside the root, a symlink, a foreign name:
    /// each refused, and each left exactly where it was.
    #[test]
    fn free_refuses_the_seed_and_anything_outside_the_root() {
        let base = boss_testing::scratch_dir("scratch-target-refuse");
        let root = base.join("scratch");
        let seed = root.join("target");
        filled(&seed);

        // The seed, even when a mapping names it.
        let Freed::Refused(why) = free(&seed, &root, &seed) else {
            panic!("the seed is refused");
        };
        assert!(why.contains("seed"), "{why}");
        assert!(seed.join("CACHEDIR.TAG").exists());

        // A seed named by a path that resolves to the same dir.
        let alias = root.join("target-agent-seed");
        std::os::unix::fs::symlink(&seed, &alias).unwrap();
        assert!(matches!(free(&alias, &root, &seed), Freed::Refused(_)));
        assert!(seed.join("CACHEDIR.TAG").exists());

        // Outside the root.
        let outside = base.join("elsewhere/target-agent-a1");
        filled(&outside);
        let Freed::Refused(why) = free(&outside, &root, &seed) else {
            panic!("outside the root is refused");
        };
        assert!(why.contains("scratch root"), "{why}");
        assert!(outside.join("CACHEDIR.TAG").exists());

        // Escaping the root through `..`.
        let dotted = root.join("target-agent-x/../../elsewhere/target-agent-a1");
        std::fs::create_dir_all(root.join("target-agent-x")).unwrap();
        assert!(matches!(free(&dotted, &root, &seed), Freed::Refused(_)));
        assert!(outside.join("CACHEDIR.TAG").exists());

        // Not a target's name.
        let other = root.join("cache");
        filled(&other);
        assert!(matches!(free(&other, &root, &seed), Freed::Refused(_)));
        assert!(other.join("CACHEDIR.TAG").exists());
    }

    /// The gate's stamp names the worktree (backlog a3355e14): once the
    /// green carried it onto `building`, no worktree list is needed to
    /// map the branch — and the stamp is still held to a BUILDER's
    /// worktree, because an operator's hand gate stamps its own tree.
    #[test]
    fn the_gates_stamp_names_the_worktree_without_git() {
        let root = Path::new("/scratch");
        let mut run = green_run("fix/x");
        run["steps"][0]["metadata"]["gate_run"]["worktree"] =
            json!("/work/boss/.claude/worktrees/agent-a9");
        assert_eq!(
            plan(&run, None, root),
            Plan::Free {
                branch: "fix/x".into(),
                worktree: PathBuf::from("/work/boss/.claude/worktrees/agent-a9"),
                target: PathBuf::from("/scratch/target-agent-a9"),
                because: "its gate green on fix/x".into(),
            },
            "the stamp wins, no worktree list needed"
        );
        // The stamp wins over a worktree list that maps elsewhere.
        let text = porcelain("fix/x", "/work/boss/.claude/worktrees/agent-a1");
        assert!(matches!(
            plan(&run, Some(&text), root),
            Plan::Free { ref target, .. } if target == Path::new("/scratch/target-agent-a9")
        ));

        run["steps"][0]["metadata"]["gate_run"]["worktree"] = json!("/work/boss");
        let Plan::Keep(why) = plan(&run, Some(&text), root) else {
            panic!("the operator's checkout is never a run's");
        };
        assert!(why.contains("agent-"), "{why}");
    }

    /// The builder tree a handed run's stamps name. Only its basename
    /// decides the target; no file is ever made under it.
    const HANDED_TREE: &str = "/work/wt/agent-3397e170";

    /// A run HANDED to its gate (agent-run v14+, backlog 87d1ae40), in
    /// the shape run 3397e170 left on the record (backlog 25dee494):
    /// `building` closed `handed` with the hand-off's stamp, and
    /// `verdict` in the state given with the landing rule's stamp.
    fn handed_run(verdict_status: &str, verdict_result: Option<&str>) -> Value {
        let wt = HANDED_TREE;
        let mut verdict = json!({ "gate_run": {
            "branch": "fix/x", "car": "fcae0464", "worktree": wt,
            "by_rule": "agent-run-lands-on-gate-green" } });
        if let Some(r) = verdict_result {
            verdict["result"] = json!(r);
        }
        json!({
            "id": "3397e170-fc0e-412c-8f09-09661959250d",
            "steps": [
                { "spec_slug": "building", "status": "completed",
                  "metadata": { "result": "handed", "gate_run": {
                      "branch": "fix/x", "car": "fcae0464", "sha": "889b3d30",
                      "worktree": wt, "by": "boss gate hand-off" } } },
                { "spec_slug": "verdict", "status": verdict_status, "metadata": verdict },
            ],
        })
    }

    /// THE GREEN OF A HANDED RUN IS ON `verdict` (backlog 25dee494).
    /// Measured on run 3397e170: `building` closed `handed`, `verdict`
    /// closed `gated` on the landing rule's green, and its report kept
    /// the target as "not green". Its green is the verdict's `gated`;
    /// a verdict still waiting, red, aged out or closed with no result
    /// is not green, and neither is `handed` alone.
    #[test]
    fn a_handed_run_is_green_only_on_a_gated_verdict() {
        assert!(is_green(&handed_run("completed", Some("gated"))));
        for (status, result) in [
            ("pending", None),
            ("ready", Some("gated")),
            ("completed", Some("refused")),
            ("completed", Some("died")),
            ("completed", None),
        ] {
            assert!(
                !is_green(&handed_run(status, result)),
                "verdict {status}/{result:?}"
            );
        }
        // Handed, with no verdict step on the record at all.
        let mut bare = handed_run("completed", Some("gated"));
        bare["steps"].as_array_mut().unwrap().truncate(1);
        assert!(!is_green(&bare));
    }

    /// The plan frees a handed run's target on its gated verdict — the
    /// stamped builder worktree's, no worktree list needed — and the
    /// report really removes it.
    #[test]
    fn a_handed_runs_gated_verdict_frees_its_builder_target() {
        let root = boss_testing::scratch_dir("scratch-target-handed");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-agent-3397e170");
        filled(&target);
        let run = handed_run("completed", Some("gated"));
        assert_eq!(
            plan(&run, None, &root),
            Plan::Free {
                branch: "fix/x".into(),
                worktree: PathBuf::from(HANDED_TREE),
                target: target.clone(),
                because: "its gate green on fix/x".into(),
            }
        );
        let scratch = Scratch {
            root: root.clone(),
            seed_override: Some(seed.clone()),
            porcelain: None,
        };
        let (line, rec) = settle(&run, &scratch, "2026-11-25T12:00:00Z".parse().unwrap());
        assert!(!target.exists(), "freed: {line}");
        assert!(seed.join("CACHEDIR.TAG").exists(), "the seed stands");
        let rec = rec.expect("recorded");
        assert!(
            rec["freed_bytes"].as_u64().unwrap_or(0) >= 64 * 1024,
            "{rec}"
        );

        // The same run awaiting its verdict keeps it for the rescue.
        filled(&target);
        let (line, _) = settle(
            &handed_run("pending", None),
            &scratch,
            "2026-11-25T12:00:00Z".parse().unwrap(),
        );
        assert!(target.exists(), "kept: {line}");
        assert!(
            line.contains("verdict"),
            "names the step it waits on: {line}"
        );
    }

    /// The stamp may be on `verdict` alone — the landing rule writes the
    /// gate's own stamp there; the hand-off's on `building` is not the
    /// only record — and two stamps that disagree name no one tree, so
    /// nothing is freed and the record says why.
    #[test]
    fn a_handed_runs_stamp_is_read_off_its_verdict_and_two_that_disagree_keep() {
        let root = Path::new("/scratch");
        let mut verdict_only = handed_run("completed", Some("gated"));
        verdict_only["steps"][0]["metadata"] = json!({ "result": "handed" });
        assert_eq!(
            plan(&verdict_only, None, root),
            Plan::Free {
                branch: "fix/x".into(),
                worktree: PathBuf::from(HANDED_TREE),
                target: PathBuf::from("/scratch/target-agent-3397e170"),
                because: "its gate green on fix/x".into(),
            }
        );

        let mut moved = handed_run("completed", Some("gated"));
        moved["steps"][1]["metadata"]["gate_run"]["worktree"] =
            json!("/work/wt/agent-someone-else");
        let Plan::Keep(why) = plan(&moved, None, root) else {
            panic!("two worktrees on one green keep the target");
        };
        assert!(why.contains("agent-someone-else"), "{why}");
        assert!(why.contains("agent-3397e170"), "{why}");

        let mut other_branch = handed_run("completed", Some("gated"));
        other_branch["steps"][1]["metadata"]["gate_run"]["branch"] = json!("fix/y");
        let Plan::Keep(why) = plan(&other_branch, None, root) else {
            panic!("two branches on one green keep the target");
        };
        assert!(why.contains("fix/y"), "{why}");
    }

    /// A target the gate already freed on its green is the record; a
    /// later `--report` must not overwrite the bytes it freed with an
    /// "absent" of its own.
    #[test]
    fn a_target_freed_at_the_green_is_not_recorded_twice() {
        let root = boss_testing::scratch_dir("scratch-target-twice");
        let scratch = Scratch {
            root: root.clone(),
            seed_override: Some(root.join("target")),
            porcelain: None,
        };
        let mut run = green_run("fix/x");
        run["steps"][0]["metadata"]["gate_run"]["worktree"] =
            json!("/work/boss/.claude/worktrees/agent-a9");
        run["metadata"] = json!({ "scratch_target": {
            "path": "/scratch/target-agent-a9", "freed_bytes": 42,
            "removed": ["/scratch/target-agent-a9"], "by": GREEN_BY } });
        let (line, rec) = settle(&run, &scratch, "2026-09-24T06:00:00Z".parse().unwrap());
        assert!(rec.is_none(), "nothing re-recorded: {rec:?}");
        assert!(line.contains("already freed"), "{line}");
        assert!(line.contains("/scratch/target-agent-a9"), "{line}");
    }

    /// THE GATE'S HALF: `boss gate --wait` saw its own green, and the
    /// gate-run names the worktree it launched from. A builder's target
    /// goes, with the bytes and who freed it on the record; the
    /// operator's tree is kept and says why.
    #[test]
    fn at_the_green_a_builders_target_is_freed_and_an_operators_kept() {
        let root = boss_testing::scratch_dir("scratch-target-green");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-agent-a9");
        filled(&target);
        let now = "2026-09-24T06:00:00Z".parse().unwrap();

        let (line, rec) = settle_at_green(
            Path::new("/work/boss/.claude/worktrees/agent-a9"),
            "fix/x",
            &root,
            Some(&seed),
            now,
        );
        assert!(!target.exists(), "{line}");
        assert!(seed.exists());
        assert!(
            rec["freed_bytes"].as_u64().unwrap_or(0) >= 64 * 1024,
            "{rec}"
        );
        assert_eq!(rec["by"], GREEN_BY);
        assert_eq!(rec["branch"], "fix/x");
        assert!(line.contains("freed"), "{line}");

        let (line, rec) =
            settle_at_green(Path::new("/work/boss"), "fix/x", &root, Some(&seed), now);
        assert!(rec["kept"].is_string(), "{rec}");
        assert!(line.contains("kept"), "{line}");
        assert!(seed.join("CACHEDIR.TAG").exists());
    }

    /// The lock's name is wt-cargo's too, read from the same helper —
    /// a lock the free tries under another name is never contended,
    /// and the free would take a busy target exactly as before.
    #[test]
    fn the_lock_name_is_the_one_wt_cargo_holds() {
        let helper = boss_testing::repo_root().join("infra/dev/wt-target-dir.sh");
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(r#". "$1" && wt_target_lock /scratch /work/boss/.claude/worktrees/agent-a18c"#)
            .arg("pin")
            .arg(&helper)
            .output()
            .expect("bash runs");
        assert!(out.status.success(), "{out:?}");
        let shell = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert_eq!(
            lock_path(Path::new("/scratch/target-agent-a18c"))
                .display()
                .to_string(),
            shell
        );
        assert_eq!(shell, "/scratch/target-agent-a18c.lock");
    }

    /// Hold `lock` SHARED the way wt-cargo does — util-linux `flock -s`
    /// on a descriptor of another process's shell, which then execs
    /// the long-running thing, so ONE pid holds it — until the child is
    /// killed. Returns once the child says it holds it.
    fn a_build_holding(lock: &Path) -> std::process::Child {
        use std::io::BufRead;
        let mut child = std::process::Command::new("bash")
            .arg("-c")
            .arg(r#"exec 8>>"$1" && flock -s 8 && echo held && exec sleep 300"#)
            .arg("build")
            .arg(lock)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("flock runs");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().expect("piped"))
            .read_line(&mut line)
            .expect("flock says it holds the lock");
        assert_eq!(line.trim(), "held");
        child
    }

    /// THE BUSY TARGET (backlog 94cd0c23, 0c18deed). On 2026-09-27 a
    /// car's green freed 59 GiB while the same worktree was compiling
    /// for another run, and a suite read 'never executed' until a
    /// rebuild; on 2026-09-26 a green took 66 of 168 test binaries out
    /// from under a running boss-testing suite. A target a build holds
    /// is kept — at the green and at the report — and says why on the
    /// record; the same target, idle, is freed.
    #[test]
    fn a_target_a_build_holds_is_kept_and_an_idle_one_freed() {
        let root = boss_testing::scratch_dir("scratch-target-busy");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-agent-a9");
        filled(&target);
        let worktree = Path::new("/work/boss/.claude/worktrees/agent-a9");
        let now = "2026-09-27T08:00:00Z".parse().unwrap();

        let mut build = a_build_holding(&lock_path(&target));

        let (line, rec) = settle_at_green(worktree, "fix/x", &root, Some(&seed), now);
        assert!(target.join("debug/deps/libx.rlib").exists(), "{line}");
        let kept = rec["kept"].as_str().unwrap_or_default();
        assert!(kept.contains("build"), "{rec}");
        assert!(kept.contains(".lock"), "names the lock it tried: {rec}");
        assert!(rec.get("removed").is_none(), "{rec}");
        assert_eq!(rec["by"], GREEN_BY);
        assert!(line.contains("kept"), "{line}");

        // The report's half: a green run's target, still busy, is kept
        // too — and its keep leaves the next report free to try again.
        let scratch = Scratch {
            root: root.clone(),
            seed_override: Some(seed.clone()),
            porcelain: None,
        };
        let mut run = green_run("fix/x");
        run["steps"][0]["metadata"]["gate_run"]["worktree"] = json!(worktree.to_str());
        let (line, rec) = settle(&run, &scratch, now);
        let rec = rec.expect("a keep is recorded");
        assert!(target.exists(), "{line}");
        assert!(
            rec["kept"].as_str().unwrap_or_default().contains("build"),
            "{rec}"
        );
        assert_eq!(rec["by"], REPORT_BY);
        run["metadata"] = json!({ "scratch_target": rec });
        assert!(already_freed(&run).is_none(), "a keep is not a free");

        let _ = build.kill();
        let _ = build.wait();

        let (line, rec) = settle_at_green(worktree, "fix/x", &root, Some(&seed), now);
        assert!(!target.exists(), "idle now, so freed: {line}");
        assert!(
            rec["freed_bytes"].as_u64().unwrap_or(0) >= 64 * 1024,
            "{rec}"
        );
        assert!(seed.join("CACHEDIR.TAG").exists());
    }

    /// A reviewer run as `boss dispatch` files it: the profile on the
    /// packet, and `building` in the state given.
    fn review_run(status: &str, result: Option<&str>) -> Value {
        let metadata = result.map_or_else(|| json!({}), |r| json!({ "result": r }));
        json!({
            "id": "fae63341-0000-4000-8000-000000000000",
            "metadata": { "profile": "reviewer" },
            "steps": [
                { "spec_slug": "building", "status": status, "metadata": metadata },
            ],
        })
    }

    /// THE REVIEWER'S TARGET (backlog ff1d274f). A reviewer never
    /// gates, so the green that frees a builder's target never comes
    /// for it: 179 `target-review-*` entries stood on /scratch on
    /// 2026-10-18 and about twelve finished ones (~37 GB) on 2026-10-20,
    /// each waiting out the 12 h stale window while its report said it
    /// was "kept for the rescue". A review run whose `building` has
    /// closed — delivered or refused alike — is finished with its tree,
    /// so its report frees `target-review-<first 8 of its id>`, and the
    /// line says why without naming a gate.
    #[test]
    fn a_closed_review_runs_target_is_freed_at_its_report() {
        let now = "2026-10-20T08:00:00Z".parse().unwrap();
        for result in ["delivered", "refused"] {
            let root = boss_testing::scratch_dir(&format!("scratch-target-review-{result}"));
            let seed = root.join("target");
            filled(&seed);
            let target = root.join("target-review-fae63341");
            filled(&target);
            filled(&root.join("target-review-0a0b0c0d"));
            let scratch = Scratch {
                root: root.clone(),
                seed_override: Some(seed.clone()),
                porcelain: None,
            };
            let (line, rec) = settle(&review_run("completed", Some(result)), &scratch, now);
            let rec = rec.expect("a free is recorded");
            assert!(!target.exists(), "{result}: {line}");
            assert!(seed.join("CACHEDIR.TAG").exists(), "the seed stands");
            assert!(
                root.join("target-review-0a0b0c0d/CACHEDIR.TAG").exists(),
                "another review's target stands"
            );
            assert!(
                rec["freed_bytes"].as_u64().unwrap_or(0) >= 64 * 1024,
                "{rec}"
            );
            assert_eq!(rec["path"], target.display().to_string());
            assert_eq!(rec["by"], REPORT_BY);
            assert!(line.contains("freed"), "{line}");
            assert!(line.contains(result), "names how the run closed: {line}");
            assert!(!line.contains("gate green"), "a review never gated: {line}");
        }
    }

    /// A review still running keeps its tree's target, and its report
    /// does not say a red gate's rescue needs it — a reviewer has no
    /// gate, so that reason was never true of it (session B, 2026-10-20).
    #[test]
    fn an_open_review_run_keeps_its_target_without_naming_a_rescue() {
        let root = boss_testing::scratch_dir("scratch-target-review-open");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-review-fae63341");
        filled(&target);
        let scratch = Scratch {
            root: root.clone(),
            seed_override: Some(seed),
            porcelain: None,
        };
        let now = "2026-10-20T08:00:00Z".parse().unwrap();
        let (line, rec) = settle(&review_run("active", None), &scratch, now);
        assert!(target.join("CACHEDIR.TAG").exists(), "{line}");
        let kept = rec.expect("a keep is recorded")["kept"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(kept.contains("building"), "{kept}");
        assert!(!kept.contains("rescue"), "{kept}");
        assert!(!kept.contains("gate"), "{kept}");
    }

    /// The tree's name is the reviewer rules' and the target's is
    /// wt-cargo's — two more spellings of facts that live elsewhere,
    /// held equal to them here (CLAUDE.md §9a).
    #[test]
    fn the_review_target_is_the_one_wt_cargo_builds_for_the_prescribed_tree() {
        let rules = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/documents/reviewer-rules.md"),
        )
        .expect("the reviewer rules");
        assert!(
            rules.contains(&format!(
                "<that directory>/{REVIEW_TREE_PREFIX}<first 8 of your run id>"
            )),
            "reviewer rule 2 names the tree `{REVIEW_TREE_PREFIX}<first 8 of your run id>`"
        );
        let helper = boss_testing::repo_root().join("infra/dev/wt-target-dir.sh");
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(r#". "$1" && wt_target_dir /scratch /session/scratchpad/run-fae63341/review-fae63341"#)
            .arg("pin")
            .arg(&helper)
            .output()
            .expect("bash runs");
        assert!(out.status.success(), "{out:?}");
        let shell = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let tree = review_tree(&review_run("completed", Some("delivered"))).expect("a review");
        let ours = target_dir(Path::new("/scratch"), &tree).expect("a basename");
        assert_eq!(ours.display().to_string(), shell);
        // Any other profile has no review tree.
        let mut builder = review_run("completed", Some("delivered"));
        builder["metadata"]["profile"] = json!("builder");
        assert_eq!(review_tree(&builder), None);
    }

    /// End to end over a temp root: the line names the bytes, the
    /// record carries them, and a red run's target is untouched.
    #[test]
    fn settle_frees_a_green_runs_target_and_keeps_a_red_ones() {
        let root = boss_testing::scratch_dir("scratch-target-settle");
        let seed = root.join("target");
        filled(&seed);
        let target = root.join("target-agent-a1-mine");
        filled(&target);
        let scratch = Scratch {
            root: root.clone(),
            seed_override: Some(seed.clone()),
            porcelain: Some(porcelain("fix/x", "/work/boss/.claude/worktrees/agent-a1")),
        };
        let now = "2026-09-24T06:00:00Z".parse().unwrap();

        let mut red = green_run("fix/x");
        red["steps"][0]["metadata"]["result"] = json!("refused");
        let (line, rec) = settle(&red, &scratch, now);
        let rec = rec.expect("a keep is recorded");
        assert!(target.exists(), "a run that is not green keeps its target");
        assert!(rec["kept"].is_string(), "{rec}");
        assert!(line.contains("kept"), "{line}");

        let (line, rec) = settle(&green_run("fix/x"), &scratch, now);
        let rec = rec.expect("a free is recorded");
        assert_eq!(rec["by"], REPORT_BY);
        assert!(!target.exists());
        assert!(seed.exists());
        let bytes = rec["freed_bytes"].as_u64().expect("bytes on the record");
        assert!(bytes >= 64 * 1024, "{rec}");
        assert_eq!(rec["path"], target.display().to_string());
        assert_eq!(rec["branch"], "fix/x");
        assert_eq!(rec["at"], "2026-09-24T06:00:00Z");
        assert!(line.contains(&bytes.to_string()), "{line}");
        assert!(line.contains(&target.display().to_string()), "{line}");
    }
}
