//! A parked car whose files main moved under is re-gated on current main
//! before it may board (backlog 969a1092).
//!
//! WHY THE DOCK AND NOT THE TRAIN. A gate judges a branch's tree in
//! isolation, so its green vouches for the car on the main it was cut
//! from. When main moves before the car boards, the first thing that ever
//! tests the car against what landed in between is the TRAIN gate — and
//! it runs only after a consist is assembled, PR'd and CI'd, so a clash
//! it finds costs a whole train. Measured 2026-09-24: IT map car G
//! (`feat/it-phone-strip-map`) was gated on bb6f4f18; car F
//! (`feat/it-map-hud-frame-one-row-per-third`) landed as a9028721 and
//! changed `apps/web/src/it/yard/regions.ts`, the Regions type G's test
//! builds; train 17:17 (f7bd1e9d) went red on the web typecheck. G was
//! rebuilt on a9028721 as `-2`; car E landed as d013ec41 and changed the
//! same type again; train 18:31 (02801b05) went red the same way. Both
//! were cancelled by hand, and each held the track while it was red.
//!
//! THE RULE, computed from git alone — the car's changed files, and the
//! files main changed since the car's gated base:
//!
//!   - the SAME PATH on both sides always touches;
//!   - Rust widens to the CRATE (`crates/<tier>/<name>/`): a crate is one
//!     compile unit, so a change anywhere in it can break the car's build;
//!   - TypeScript/Svelte widens to the file's DIRECTORY, the unit the web
//!     app co-locates a component, its types and its test in (CLAUDE.md
//!     §TypeScript): G's `phone-strip.test.ts` imports `regions.ts` from
//!     beside it, and that is the edge that broke;
//!   - but a LEAF main changed — a `*.test.*`/`*.spec.*` file, or a Rust
//!     integration test directly under a crate's `tests/` — touches only
//!     its own path. Nothing imports a test file, and without this cut
//!     the rule re-gated 81 of the 138 cars that landed on 2026-09-24
//!     rather than 47: most of the difference was one shared mocked-spec
//!     directory and `boss-testing`'s shell-test binaries, each touched by
//!     nearly every train.
//!
//! What it does NOT see, said so a reader does not assume it: a change to
//! a crate the car's crate DEPENDS on, a web module imported from another
//! directory, and a test main ADDED against code the car changes. The
//! train gate still judges every assembled tree; this rule only moves the
//! commonest clash out of it and onto a single car.
//!
//! THE BOUND. At most one re-gate per car per main move: the launch is
//! stamped on the car (`base_regate.main`) and a car already re-gated for
//! the main it would board on is never re-gated for it again. A car whose
//! files main did not touch boards exactly as before, however far behind.
//!
//! THE REPAIR IS THE ONE THAT ALREADY EXISTS. The car's branch is replayed
//! onto current main by `freshness::rebase_onto_main` (the `boss gate
//! --rebase` door), and a gate-run is filed for the new head carrying a
//! park intent. Its green reaches the auto-park handler, which finds the
//! car still at the dock and refreshes it in place — `ParkAction::Refresh`
//! in `jobs_auto_park.rs`, the path CLAUDE.md §Doors names as the repair
//! for a moved branch. Nothing here copies a receipt.
//!
//! ONLY AFTER A RED TRAIN, SINCE BACKLOG 96f02540 (David, 2026-09-28).
//! This rule used to run on every LANDING against every parked car, and
//! its cost grew as (parked cars) x (landings): after train #766 landed at
//! 02:40Z five of seven parked cars were re-gated, queued 40-60 minutes
//! behind saturated bays, and a quarter of all gate capacity went to
//! re-proving parked cars the TRAIN gate tests again on the assembled
//! consist anyway (design 128b5496). And each landing re-staled the last
//! round, so throughput FELL as the dock filled. So the rule is kept for
//! exactly one trigger: a red train that judged its cars owes a re-gate to
//! the cars it released whose files meet the failure (`owed_by`) — to all
//! of them when the red named no path — and records it on the car
//! (`REGATE_OWED`). Only a car carrying that marker — or, since backlog
//! 028ddab6, a GATE-STALE car, cut from a main older than main's newest
//! change to what a gate runs (`GATE_INPUTS`, below) — is judged here; every
//! other car whose receipt vouches for its head boards as gated. And the
//! board never waits on a re-gate: the departure hold that waited for the
//! dock's round is gone with the round.
//!
//! AND IT MUST NEVER FREEZE A LANDING (the ordering edge's rule, in
//! `boarding.rs`). An unreadable base, an unreachable cluster, a push the
//! forge refused — every way the MEANS fail boards the car as gated,
//! loudly, because the train gate still stands behind it. Only an answer
//! about the CAR holds it: main moved into its files, the gates are held,
//! or its replay onto main conflicts.
//!
//! THE RE-GATE TAKES A PLACE IN THE GATE LINE (backlog 09530543). It was
//! filed only when a bay stood free for it, behind a claim on the car, so
//! a line that fills every freed bay starved it: on 2026-11-29 seven
//! released cars had missed three and four trains each. Replayed, it is
//! now filed as the durable request `boss gate` files (`queue_gate`), and
//! one order holds it, a builder's gate and main's full gate
//! (`gate::reservation::line_order`; 7c2ad89b is the inverse starvation).
//! The board still waits for none of it.

use std::collections::BTreeMap;

use super::*;

/// The job-metadata key that records a dock re-gate on the car. One
/// object, replaced whole on every write. Spelled once, in core, beside
/// the reader of the red it carries (`boss_jobs::dock_red`), because the
/// yard and `boss orient` read that red off this same key.
pub(crate) const BASE_REGATE: &str = boss_jobs::dock_red::BASE_REGATE;

/// The gate-run key that says the dock filed this run, and for which car
/// and main — so a reader of the gate lane can tell it from a builder's.
pub(crate) const DOCK_REGATE: &str = "dock_regate";

/// How many of the touching paths ride in a skip reason (a chip) and in
/// the stamp (the record). The count is always exact.
const REASON_SAMPLE: usize = 4;
const STAMP_SAMPLE: usize = 20;

/// What a car's re-gate on current main is keyed on: the unit a change to
/// `path` can reach. A trailing `/` names a directory, so a unit can never
/// collide with a file of the same name.
pub(crate) fn neighbourhood(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.first() == Some(&"crates") && parts.len() >= 4 {
        return format!("{}/", parts[..3].join("/"));
    }
    if is_script(path)
        && let Some((dir, _)) = path.rsplit_once('/')
    {
        return format!("{dir}/");
    }
    path.to_string()
}

/// A TypeScript, JavaScript or Svelte file — the web's module shapes.
fn is_script(path: &str) -> bool {
    matches!(
        path.rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, ext)| ext),
        Some("ts" | "tsx" | "js" | "mjs" | "cjs" | "svelte")
    )
}

/// A file nothing imports: a web test or spec, or a Rust integration test
/// directly under a crate's `tests/` (a helper under `tests/common/` is
/// imported by its siblings, so it is not a leaf).
pub(crate) fn is_leaf(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.first() == Some(&"crates") && parts.len() == 5 && parts[3] == "tests" {
        return true;
    }
    is_script(path)
        && parts.last().is_some_and(|name| {
            name.rsplit_once('.')
                .is_some_and(|(stem, _)| stem.ends_with(".test") || stem.ends_with(".spec"))
        })
}

/// PURE: the paths main changed that touch the car — sorted, each once.
/// Empty means main moved nowhere near it, and the car boards as gated.
pub(crate) fn touched_by_main(car_files: &[String], main_files: &[String]) -> Vec<String> {
    let reach: BTreeSet<String> = car_files
        .iter()
        .flat_map(|f| [f.clone(), neighbourhood(f)])
        .collect();
    main_files
        .iter()
        .filter(|m| {
            reach.contains(m.as_str()) || (!is_leaf(m) && reach.contains(&neighbourhood(m)))
        })
        .cloned()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

/// Where a car's boarding head stands against `origin/main`, read from
/// the conductor's clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseReading {
    /// `origin/main` now.
    pub main: String,
    /// The car's gated base: `merge-base(origin/main, head)`.
    pub base: String,
    /// What the car changed since its base.
    pub car_files: Vec<String>,
    /// What main changed since the car's base.
    pub main_files: Vec<String>,
}

/// Read a car's base out of the clone. `Ok(None)` is CURRENT — main is an
/// ancestor of the head, so the gate already tested this tree. Every
/// failure is an error the caller boards through, never a finding.
/// `--no-renames`: porcelain diff detects renames, and a gate input moved
/// out of infra/gate-runner/ then listed only its destination, classed
/// `Unchanged` and boarded (item 38fc5084); a moved file is listed under
/// both its paths, here and in `read_gate_change`.
pub(crate) fn read_base(clone: &str, head: &str) -> Result<Option<BaseReading>> {
    let line = |args: &[&str]| -> Result<String> {
        let mut full = vec!["git", "-C", clone];
        full.extend_from_slice(args);
        Ok(stdout_str(&sh(&full)?).trim().to_string())
    };
    let main = line(&["rev-parse", "--verify", "origin/main"])?;
    let ancestor = sh_unchecked(&[
        "git",
        "-C",
        clone,
        "merge-base",
        "--is-ancestor",
        &main,
        head,
    ])?;
    match crate::freshness::base_from_is_ancestor_code(ancestor.status.code()) {
        crate::freshness::Base::Current => return Ok(None),
        crate::freshness::Base::Behind => {}
        crate::freshness::Base::Unanswered => {
            bail!(
                "git merge-base --is-ancestor gave no answer for {}",
                &head[..8.min(head.len())]
            )
        }
    }
    let base = line(&["merge-base", &main, head])?;
    let files = |to: &str| -> Result<Vec<String>> {
        Ok(line(&["diff", "--no-renames", "--name-only", &base, to])?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect())
    };
    Ok(Some(BaseReading {
        car_files: files(head)?,
        main_files: files(&main)?,
        main,
        base,
    }))
}

// ---------------------------------------------------------------------------
// A CAR GATED ON AN OLD GATE IS GATE-STALE (backlog 028ddab6)
//
// A gate runs the GATED tree's own `infra/gate.sh` and `infra/lint/`
// (infra/gate-runner/run.sh), under the runner main last converged. So a
// green vouches for the checks the car's BASE had, not the checks main has
// now. Measured 2026-10-20: car 3b227d91 was gated on 946d84462 (the 10-18
// 12:53 train); train #1256 (791874d3b) then added the 'web unit' check to
// gate.sh, which fails on that car's ci.yml; the car boarded train 7474e3e0
// on its old green and the train's forge CI went red on what the car gate
// never ran. Its own files were nowhere near gate.sh, so the file rule
// above (`touched_by_main`) could not see it, and no red train owed it a
// re-gate.
//
// So a second trigger sits beside `regate_owed`: a car whose head does not
// carry main's NEWEST commit to a gate input is judged gate-stale and goes
// through the same re-gate a car main moved into does — replayed onto main,
// re-gated with its park intent, bounded once per main move, held on a
// refused replay. Its cost is one `git log -1` per dock walk and one
// `merge-base --is-ancestor` per car: the newest gate change is on main, so
// it is an ancestor of the car's head exactly when it is an ancestor of the
// car's base. Every way the READ fails boards the car as gated, loudly, by
// the module's rule above.
// ---------------------------------------------------------------------------

/// What a gate runs, read off main: the gate itself, the runner that runs
/// it, and the lints it runs first.
pub(crate) const GATE_INPUTS: [&str; 3] = ["infra/gate.sh", "infra/gate-runner", "infra/lint"];

/// Main's newest commit to a gate input, and the inputs it moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GateChange {
    pub commit: String,
    pub files: Vec<String>,
}

/// PURE: `git log -1 --format=%H --name-only` as a gate change — the sha,
/// then the files. Empty output is a main that never changed a gate input.
pub(crate) fn parse_gate_change(out: &str) -> Option<GateChange> {
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let commit = lines.next()?.to_string();
    Some(GateChange {
        commit,
        files: lines.map(str::to_string).collect(),
    })
}

/// Read main's newest gate change out of the clone — once per dock walk.
pub(crate) fn read_gate_change(clone: &str) -> Result<Option<GateChange>> {
    let mut args = vec![
        "git",
        "-C",
        clone,
        "log",
        "-1",
        "--format=%H",
        "--no-renames",
        "--name-only",
        "origin/main",
        "--",
    ];
    args.extend(GATE_INPUTS);
    Ok(parse_gate_change(&stdout_str(&sh(&args)?)))
}

/// Is the car at `head` gate-stale — cut from a main older than `gate`?
/// An error when git gives no answer, which the caller boards through.
pub(crate) fn gate_stale(clone: &str, gate: &GateChange, head: &str) -> Result<bool> {
    let out = sh_unchecked(&[
        "git",
        "-C",
        clone,
        "merge-base",
        "--is-ancestor",
        &gate.commit,
        head,
    ])?;
    match crate::freshness::base_from_is_ancestor_code(out.status.code()) {
        crate::freshness::Base::Current => Ok(false),
        crate::freshness::Base::Behind => Ok(true),
        crate::freshness::Base::Unanswered => bail!(
            "git merge-base --is-ancestor gave no answer for gate change {} and head {}",
            short(&gate.commit),
            short(head)
        ),
    }
}

/// PURE: the dock's judgement of a gate-stale car. It is TOUCHED by the
/// gate inputs main moved, whatever its own files, and re-gated at most
/// once per main move — `judge`'s bound.
pub(crate) fn judge_gate_stale(
    reading: Option<&BaseReading>,
    stamp: Option<&RegateStamp>,
    gate: &GateChange,
) -> DockBase {
    let Some(r) = reading else {
        return DockBase::Current;
    };
    DockBase::Touched {
        touched: gate.files.clone(),
        launch: stamp.is_none_or(|s| s.main != r.main),
    }
}

/// The skip reason for a gate-stale car: what moved, where, and then what
/// the dock did about it (`then`, the re-gate's own reason).
pub(crate) fn gate_stale_reason(gate: &GateChange, base: &str, then: &str) -> String {
    format!(
        "GATE-STALE: gated on {}, and main has since changed what a gate runs — {} in {}; a \
         car rides only on a gate that ran the checks main has (backlog 028ddab6). {then}",
        short(base),
        sample(&gate.files, gate.files.len()),
        short(&gate.commit),
    )
}

/// A dock re-gate as the car records it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RegateStamp {
    /// The `origin/main` it was launched for — the bound's key.
    pub main: String,
    /// The base the car had been gated on.
    pub base: String,
    /// The head the car was replayed to; empty when the replay was refused.
    pub head: String,
    /// The head the replay started FROM — the car as its review read it.
    /// Recorded so a release given at that head can be carried to the
    /// replayed one when the car's own diff is unchanged (backlog
    /// b7b02024, review F3). Empty on a stamp written before it existed.
    pub from: String,
    /// The gate-run filed for `head`; empty until one is filed.
    pub gate_run: String,
    /// Why the replay was refused; empty otherwise.
    pub refused: String,
    /// Present only when git found unresolved paths at these exact inputs.
    pub conflict: Option<crate::freshness::ReplayConflictHeads>,
    /// The paths main changed that touched the car (a sample).
    pub touched: Vec<String>,
    /// How many there were.
    pub touched_count: usize,
    /// How many dock re-gates of this car in a row went red before this
    /// one was launched (backlog 2fccbfd6). A red is retried once — on
    /// the next main move, or after the bound — and the retry carries the
    /// count, so its own red is known to be the second: the car's own.
    /// Passed explicitly at each launch, never carried by `carrying`: a
    /// launch that follows a green starts again at zero.
    pub reds: u32,
    /// On a SAME-HEAD retry only: the red gate-run it re-gates — with
    /// `prior_failed`, the relation `flake.rs` tallies a flake by
    /// (`flake::regate_patch`). Empty on every other launch. Kept on the
    /// stamp so a retry whose gate could not be filed this pass files the
    /// same relation on the next.
    pub regate_of: String,
    /// On EVERY red's retry, a fresh base too (backlog 8f3d731a): the
    /// checks the red it retries named, so a retry red on one of them is
    /// returned (`after_red`) rather than re-gated on the next main.
    pub prior_failed: Vec<String>,
}

impl RegateStamp {
    /// A fresh stamp for a launch against `main`.
    pub(crate) fn for_main(main: &str, touched: &[String]) -> Self {
        RegateStamp {
            main: main.to_string(),
            touched: touched.iter().take(STAMP_SAMPLE).cloned().collect(),
            touched_count: touched.len(),
            ..Default::default()
        }
    }

    /// The stamp a car carries, or `None` when it carries none a reader
    /// can key on (no `main`).
    pub(crate) fn of(car: &Value) -> Option<Self> {
        let s = car.pointer(&format!("/metadata/{BASE_REGATE}"))?;
        let text = |k: &str| {
            s.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let main = text("main");
        if main.is_empty() {
            return None;
        }
        let list = |k: &str| -> Vec<String> {
            s.get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let touched = list("touched");
        Some(RegateStamp {
            regate_of: text("regate_of"),
            prior_failed: list("prior_failed"),
            main,
            base: text("base"),
            head: text("head"),
            from: text("from"),
            gate_run: text("gate_run"),
            refused: text("refused"),
            conflict: s
                .get("conflict")
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            touched_count: s
                .get("touched_count")
                .and_then(Value::as_u64)
                .map_or(touched.len(), |n| n as usize),
            touched,
            reds: s
                .get("reds")
                .and_then(Value::as_u64)
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        })
    }

    pub(crate) fn to_value(&self, at: DateTime<Utc>) -> Value {
        let mut v = json!({
            "main": self.main,
            "base": self.base,
            "head": self.head,
            "from": self.from,
            "gate_run": self.gate_run,
            "refused": self.refused,
            "touched": self.touched,
            "touched_count": self.touched_count,
            "reds": self.reds,
            "at": at.to_rfc3339(),
            "why": "backlog 969a1092: main moved into this car's files after its gate (or, \
                    028ddab6, into what a gate runs)",
        });
        // The flake relation rides only on the launch that has one; the
        // checks it retried ride on every retry (backlog 8f3d731a), so
        // its own red can be compared with them.
        if !self.regate_of.is_empty() {
            v["regate_of"] = json!(self.regate_of);
        }
        if !self.regate_of.is_empty() || !self.prior_failed.is_empty() {
            v["prior_failed"] = json!(self.prior_failed);
        }
        if let Some(conflict) = &self.conflict {
            v["conflict"] = json!(conflict);
        }
        v
    }

    /// Keep the existing refusal prose, but distinguish conflict evidence
    /// from every other refusal by its producer's type.
    pub(crate) fn with_refused_replay(mut self, error: &anyhow::Error) -> Self {
        self.refused = format!("{error:#}")
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        self.conflict = error
            .downcast_ref::<crate::freshness::ReplayConflict>()
            .map(|conflict| conflict.heads.clone());
        self
    }
}

/// Qualify the replay conflict Git witnessed against the car's carried
/// head and both refs from one forge read (09530543). The result is
/// evidence for a reader. Repair admission still needs its own binding.
pub(crate) fn current_replay_conflict(
    car: &Value,
    forge_heads: &BTreeMap<&str, &str>,
) -> Option<crate::freshness::ReplayConflictHeads> {
    let is_open = car.get("status").and_then(Value::as_str) == Some("open");
    if !is_open || !boss_jobs::car::is_parked(car) {
        return None;
    }

    // The refusal writer explicitly leaves these fields empty. The
    // general stamp reader also defaults malformed legacy fields to
    // empty, so consult the literal fields before using the witness.
    let metadata = car.get("metadata")?;
    let stamp = metadata.get(BASE_REGATE)?;
    if stamp.get("head").and_then(Value::as_str) != Some("")
        || stamp.get("gate_run").and_then(Value::as_str) != Some("")
    {
        return None;
    }

    let conflict = RegateStamp::of(car)?.conflict?;
    let branch = metadata.get("branch")?.as_str()?;
    let receipt = crate::receipt::select_receipt(car)?;
    let full_commit = |sha: &str| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    if !full_commit(&conflict.main)
        || !full_commit(&conflict.head)
        || forge_heads.get("main").copied()? != conflict.main
        || forge_heads.get(branch).copied() != Some(conflict.head.as_str())
        || receipt.get("head").and_then(Value::as_str) != Some(conflict.head.as_str())
    {
        return None;
    }
    Some(conflict)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayStampAttribution {
    Conductor(uuid::Uuid),
    OtherWriter { actor: String, event: uuid::Uuid },
    SameHeadsRestamp,
    MissingPredecessor,
    InconclusiveHistory,
}

/// Attribute the current replay stamp to its introducing audit event.
/// Full job snapshots carry older metadata forward, so a later write
/// by the conductor can merely repeat a stamp it never observed.
pub(crate) fn conductor_replay_conflict_event(
    car: &Value,
    forge_heads: &BTreeMap<&str, &str>,
    events: &[Value],
) -> ReplayStampAttribution {
    use boss_jobs::events::{
        JOB_CLOSED_OVER_BOUND, JOB_CREATED, JOB_EVIDENCE_EXTERNALISED, JOB_UPDATED,
    };

    use ReplayStampAttribution::{
        Conductor, InconclusiveHistory, MissingPredecessor, OtherWriter, SameHeadsRestamp,
    };

    let (Some(conflict), Some(id), Some(branch), Some(stamp)) = (
        current_replay_conflict(car, forge_heads),
        car.get("id").and_then(Value::as_str),
        car.pointer("/metadata/branch").and_then(Value::as_str),
        car.get("metadata")
            .and_then(|metadata| metadata.get(BASE_REGATE)),
    ) else {
        return InconclusiveHistory;
    };
    let mut snapshots = events.iter().rev().filter(|event| {
        matches!(
            event.get("kind").and_then(Value::as_str),
            Some(JOB_UPDATED | JOB_CREATED | JOB_CLOSED_OVER_BOUND | JOB_EVIDENCE_EXTERNALISED)
        )
    });
    let Some(mut writer) = snapshots.next() else {
        return InconclusiveHistory;
    };
    if replay_job_snapshot(writer, id, branch).and_then(|metadata| metadata.get(BASE_REGATE))
        != Some(stamp)
    {
        return InconclusiveHistory;
    }
    for prior in snapshots {
        let Some(metadata) = replay_job_snapshot(prior, id, branch) else {
            return InconclusiveHistory;
        };
        let prior_stamp = metadata.get(BASE_REGATE);
        if prior_stamp == Some(stamp) {
            writer = prior;
            continue;
        }
        // Editing another stamp field cannot validate a conflict carried
        // through from an earlier unattributed snapshot.
        let prior_conflict = prior_stamp.and_then(|stamp| stamp.get("conflict"));
        let same_heads = prior_conflict.is_some_and(|prior| {
            prior.get("main").and_then(Value::as_str) == Some(conflict.main.as_str())
                && prior.get("head").and_then(Value::as_str) == Some(conflict.head.as_str())
        });
        if same_heads {
            return SameHeadsRestamp;
        }
        let Some(actor) = writer.get("actor").and_then(Value::as_str) else {
            return InconclusiveHistory;
        };
        let event = writer
            .get("event_id")
            .and_then(Value::as_str)
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .filter(|event| !event.is_nil());
        let Some(event) = event else {
            return InconclusiveHistory;
        };
        if writer.get("kind").and_then(Value::as_str) != Some(JOB_UPDATED)
            || actor.trim().is_empty()
            || writer.pointer("/payload/_actor").and_then(Value::as_str) != Some(actor)
        {
            return InconclusiveHistory;
        }
        return if actor == crate::identity::CONDUCTOR {
            Conductor(event)
        } else {
            OtherWriter {
                actor: actor.to_string(),
                event,
            }
        };
    }
    // A tail that begins with the stamp in place did not show its writer.
    MissingPredecessor
}

fn replay_job_snapshot<'a>(event: &'a Value, id: &str, branch: &str) -> Option<&'a Value> {
    let row = event.get("payload")?;
    let metadata = row.get("metadata")?;
    (event.get("source")?.as_str()? == "jobs"
        && event.get("job_id")?.as_str()? == id
        && row.get("id")?.as_str()? == id
        && row.get("kind")?.as_str()? == boss_jobs::regions::CAR_KIND
        && row.get("status")?.as_str()? == "open"
        && metadata.get("branch")?.as_str()? == branch)
        .then_some(metadata)
}

/// What the dock does about a car whose receipt vouches for the head it
/// would board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DockBase {
    /// Main is an ancestor of the head: the gate tested this tree.
    Current,
    /// Behind, but main changed nothing that touches the car: board.
    Untouched { main_changed: usize },
    /// Behind, and main moved into the car: hold it. `launch` is whether
    /// a re-gate is owed — false when one was already launched for this
    /// main (the bound).
    Touched { touched: Vec<String>, launch: bool },
}

/// PURE: the dock's judgement of a car's base. `None` reading = current.
pub(crate) fn judge(reading: Option<&BaseReading>, stamp: Option<&RegateStamp>) -> DockBase {
    let Some(r) = reading else {
        return DockBase::Current;
    };
    let touched = touched_by_main(&r.car_files, &r.main_files);
    if touched.is_empty() {
        return DockBase::Untouched {
            main_changed: r.main_files.len(),
        };
    }
    DockBase::Touched {
        touched,
        launch: stamp.is_none_or(|s| s.main != r.main),
    }
}

/// A dock re-gate whose replayed head is the head this car would board —
/// the branch moved because the DOCK moved it, and the receipt has not
/// caught up yet.
pub(crate) fn pending(car: &Value, boards: &str) -> Option<RegateStamp> {
    RegateStamp::of(car).filter(|s| !s.head.is_empty() && s.head == boards)
}

/// Where a pending re-gate stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InFlight {
    /// The branch was replayed and no gate-run was filed — file it.
    FileGate,
    /// The gate-run holds its place in the gate line: no bay has launched
    /// it (backlog 09530543).
    Queued,
    /// Launched, and no verdict yet.
    Running,
    /// Green, yet the car still does not vouch for the head: the refresh
    /// never landed.
    GreenNotCopied,
    /// Red or lost: the car breaks on current main.
    Failed(String),
}

/// PURE: a pending re-gate's standing, from the gate-run's verdict and
/// whether it still holds its place in the gate line
/// (`gate_reservation::waiting_for_native`).
pub(crate) fn in_flight(stamp: &RegateStamp, verdict: Option<&str>, in_line: bool) -> InFlight {
    if stamp.gate_run.is_empty() {
        return InFlight::FileGate;
    }
    match verdict {
        None if in_line => InFlight::Queued,
        None => InFlight::Running,
        Some("green") => InFlight::GreenNotCopied,
        Some(v) => InFlight::Failed(v.to_string()),
    }
}

// ---------------------------------------------------------------------------
// A RED RE-GATE IS RETRIED ONCE, THEN GARAGED (backlog 2fccbfd6)
//
// Until this, a dock re-gate that went red was terminal. The dock had
// already replayed the branch, so its receipt no longer vouched for the
// head, so every later pass read the same red through `regate_in_flight`
// and held the car on it — and `base_hold`, the only thing that launches
// a re-gate, was never asked again. Measured 2026-09-27: four released,
// green-parked cars sat three to four hours on the dock while trains
// departed. Their re-gates ran 11:25-11:50Z during a live-rules lint
// regression and went red on that lint (e77c4e30, af9ba752, 48490860);
// the lint's fix landed and nothing re-ran them. The operator did, by
// hand, and all three went green.
//
// A red at the dock is not yet known to be the car's. The car was green
// on its own gate; what changed is main, or the moment (a lint reading
// live state, a runner that died). So a red is RETRIED ONCE: on the next
// main move — a fresh base, the case above — or, if main does not move,
// after a bound (`RED_RETRY_MINUTES`), at the same head. The retry carries the count (`RegateStamp::reds`), and a retry
// that goes red too is GARAGED: the dock stops re-gating that head, and
// the car stands with the failure named until its builder repairs it.
//
// BUT A MAIN MOVE STILL RE-GATES A GARAGED CAR, ONCE PER MOVE. Two reds
// in a row do not prove the red is the car's (the adversarial review of
// car 5eb1967e, HIGH 1): the measured regression was on MAIN, reddened
// every car it touched, and a car re-gated on two mains while it stood
// goes red twice. Garaging it for good would strand it past the very fix
// that lands next. So the garage stops only the bound's same-head retry;
// the next main is always one more fresh base, bounded by how often main
// moves, and the sentence the surfaces print says what would prove the
// red is the car's rather than asserting it.
//
// UNLESS THE SAME CHECK FAILS TWICE IN A ROW (backlog 8f3d731a). Car
// aab5f34e was re-gated red nine times on `test` and the same pin, one
// fresh base per main move, about three hours of gate time, until a session
// dispatched its repair by hand. So every retry records the checks the
// red it retries named (`RegateStamp::prior_failed`), and a retry whose
// own judged red names one of them is RETURNED: no re-gate at any head,
// a main move included, and the red written `returned`, on which
// `a-dock-red-returns-the-build-to-its-station` sends the car's item's
// build back to its station with the failing check attached. A
// regression on main that fails the same check twice returns the car
// too; its repair finds main's gate red on that check and re-gates once
// main is fixed — one builder's look, against a gate run per main move.
//
// A `lost` or `refused` verdict is not a red a check judged (the flake
// module's rule), so it never counts toward the garage: it is retried on
// the same terms, however often. The receipt's own verdict word is read
// before the packet's (`judged_verdict`), as `flake::prior` reads it.
// ---------------------------------------------------------------------------

/// A red is retried at the same head after this many minutes when main
/// does not move. It was twice the fifteen minutes the departure hold
/// gave a car it left behind (design 42279fb2); that hold is gone
/// (backlog 96f02540) and so is its column on the boarding rule's row
/// (backlog d1d4275d), and the bound keeps the value it had.
const RED_RETRY_MINUTES: i64 = 30;

/// What the dock does about a car whose re-gate came back red.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterRed {
    /// Re-gate it now: main moved (`fresh_base`), or the bound passed.
    Retry { fresh_base: bool },
    /// Hold on the red; the retry is owed. `more_minutes` until the
    /// bound, `None` when no bound can be read.
    Wait { more_minutes: Option<i64> },
    /// A retry went red too and main has not moved since: nothing more at
    /// this head. The next main move still re-gates it.
    Garage,
    /// A retry went red on a check the red it retried had named too
    /// (backlog 8f3d731a): nothing more at ANY head, a main move included.
    /// The car's item's build goes back to the build station as its
    /// repair. `checks` are the ones both reds named.
    Return { checks: Vec<String> },
}

/// PURE: what a red re-gate owes the car. `verdict` is the gate-run's
/// word, `main_now` the clone's `origin/main` (`None` = unreadable),
/// `red_at` when the red was recorded.
pub(crate) fn after_red(
    stamp: &RegateStamp,
    verdict: &str,
    checks: &[String],
    main_now: Option<&str>,
    red_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> AfterRed {
    // The same check twice in a row, before the fresh base is asked
    // (backlog 8f3d731a): a main move is no reason to try a car again
    // whose last two judged reds named the same check.
    let again = repeated_checks(stamp, verdict, checks);
    if !again.is_empty() {
        return AfterRed::Return { checks: again };
    }
    // A fresh base first, garaged or not: a red main shares is not the
    // car's, and the fix to main may be what it was waiting for.
    if main_now.is_some_and(|m| m != stamp.main) {
        return AfterRed::Retry { fresh_base: true };
    }
    // Only a red a check JUDGED is evidence about the car.
    if verdict == "failed" && stamp.reds > 0 {
        return AfterRed::Garage;
    }
    match red_at {
        Some(at) => {
            let left = RED_RETRY_MINUTES - (now - at).num_minutes().max(0);
            if left > 0 {
                AfterRed::Wait {
                    more_minutes: Some(left),
                }
            } else {
                AfterRed::Retry { fresh_base: false }
            }
        }
        _ => AfterRed::Wait { more_minutes: None },
    }
}

/// PURE: the checks a judged red names that the red before it named too —
/// the repeat `after_red` returns a car on. Empty unless this launch was a
/// red's retry (`reds > 0`) that recorded the checks it retried
/// (`prior_failed`); a stamp written before 8f3d731a recorded them only
/// on a same-head retry, so an old fresh-base retry is never a repeat.
pub(crate) fn repeated_checks(
    stamp: &RegateStamp,
    verdict: &str,
    checks: &[String],
) -> Vec<String> {
    if verdict != "failed" || stamp.reds == 0 {
        return Vec::new();
    }
    checks
        .iter()
        .filter(|c| stamp.prior_failed.contains(c))
        .cloned()
        .collect()
}

/// PURE: the red a car's re-gate recorded, as the car will carry it — the
/// checks read off the gate-run's own receipt (`flake::failing_checks`,
/// the reading every other gate reader uses). `run` is `None` when the
/// gate-run could not be read.
pub(crate) fn red_of(
    stamp: &RegateStamp,
    verdict: &str,
    run: Option<&Value>,
) -> boss_jobs::dock_red::RegateRed {
    boss_jobs::dock_red::RegateRed {
        gate_run: stamp.gate_run.clone(),
        head: stamp.head.clone(),
        main: stamp.main.clone(),
        verdict: verdict.to_string(),
        checks: run
            .and_then(boss_jobs::flake::receipt)
            .and_then(|r| boss_jobs::flake::failing_checks(&r))
            .unwrap_or_default(),
        garaged: false,
        returned: false,
    }
}

/// The verdict a red re-gate is judged by: the receipt's own word when
/// the gate-run carries a parseable receipt, else the packet's.
pub(crate) fn judged_verdict(packet: &str, run: Option<&Value>) -> String {
    run.and_then(boss_jobs::flake::receipt)
        .and_then(|r| r.get("verdict").and_then(Value::as_str).map(str::to_string))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| packet.to_string())
}

/// When a gate-run's verdict was recorded: its `closed_at` stamp.
pub(crate) fn red_closed_at(run: &Value) -> Option<DateTime<Utc>> {
    run.pointer("/metadata/closed_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

/// The car's stamp object, cloned — `None` when it carries none.
fn stamp_object(car: &Value) -> Option<Value> {
    car.pointer(&format!("/metadata/{BASE_REGATE}"))
        .filter(|s| s.is_object())
        .cloned()
}

/// PURE: the car's stamp with `red` standing on it — everything else the
/// stamp said kept. `None` when the car carries no stamp.
pub(crate) fn red_stamp(car: &Value, red: &boss_jobs::dock_red::RegateRed) -> Option<Value> {
    let mut stamp = stamp_object(car)?;
    stamp[boss_jobs::dock_red::RED] = red.to_value();
    Some(stamp)
}

/// PURE: does this re-gate stamp (the object, as a hold writes it) carry a
/// GARAGED red? Read through the one reader of the red.
pub(crate) fn stamp_garaged(stamp: &Value) -> bool {
    boss_jobs::dock_red::regate_red(&json!({ BASE_REGATE: stamp })).is_some_and(|r| r.garaged)
}

/// PURE: is the car a hold is about GARAGED — read off the stamp the hold
/// writes, or, when it writes none (a garaged car's retry waiting for a
/// gate bay), off the stamp this pass CLEARS its red to (`cleared`, from
/// `cleared_stamp`), or, when neither, off the red the car already
/// carries (round-2 re-review of car 5eb1967e, N1). The cleared stamp
/// comes before the car's own red because the car is the snapshot read
/// BEFORE this pass took the red off (L1 of the round-3 review, backlog
/// f8383a38): read first, a re-parked car drew GARAGED for one pass.
pub(crate) fn hold_garaged(stamp: Option<&Value>, cleared: Option<&Value>, car: &Value) -> bool {
    stamp
        .or(cleared)
        .map_or_else(|| car_garaged(car), stamp_garaged)
}

/// PURE: does the car's own recorded red say GARAGED? The one reading of
/// "already garaged" — never `reds > 0`, which a first retry of a LOST
/// red also carries (L2 of the round-3 review of car 5eb1967e, backlog
/// f8383a38).
pub(crate) fn car_garaged(car: &Value) -> bool {
    car.get("metadata")
        .and_then(boss_jobs::dock_red::regate_red)
        .is_some_and(|r| r.garaged)
}

/// PURE: the car's stamp with its red and its red count taken off — what
/// a pass writes once the car's receipt vouches for its head again (a
/// green copied, or its builder's repair). `None` when there is nothing
/// to clear, so a clean car costs no write.
pub(crate) fn cleared_stamp(car: &Value) -> Option<Value> {
    let mut stamp = stamp_object(car)?;
    let red = stamp
        .get(boss_jobs::dock_red::RED)
        .is_some_and(|r| !r.is_null());
    let reds = stamp.get("reds").and_then(Value::as_u64).unwrap_or(0) > 0;
    if !red && !reds {
        return None;
    }
    if let Some(obj) = stamp.as_object_mut() {
        obj.remove(boss_jobs::dock_red::RED);
        obj.insert("reds".to_string(), json!(0));
    }
    Some(stamp)
}

/// PURE: is `run` — the run a parked car's `agent_run` names — a repair
/// still BUILDING that car (backlog 5d0758dc)? An open agent-run whose
/// `building` step is not done. A dock-red repair names itself on the car
/// at `--started`, and its building completes when it hands the car to its
/// own gate; the run a green parked the car with has completed its
/// building already, so an ordinary parked car never reads as building.
pub(crate) fn repair_building(run: &Value) -> bool {
    run.get("kind").and_then(Value::as_str) == Some("agent-run")
        && run.get("status").and_then(Value::as_str) == Some("open")
        && find_step(run, "building", "building").is_some_and(|s| !step_done(Some(s)))
}

/// The skip reason for a car its repair run is building.
pub(crate) fn repair_reason(run: &str) -> String {
    format!("repair in progress (run {})", short(run))
}

/// The skip reason for a red whose retry is owed but could not launch
/// this pass (no gate slot's means, a replay that failed on the way).
pub(crate) fn retry_unlaunched_reason(
    red: &boss_jobs::dock_red::RegateRed,
    main: &str,
    why: &str,
) -> String {
    format!(
        "{} — its retry on main {} could not launch this pass ({why}); the next pass tries again",
        red.reason(),
        short(main),
    )
}

// ---------------------------------------------------------------------------
// THE ONE TRIGGER LEFT: A RED TRAIN OWES A RE-GATE (backlog 96f02540)
//
// The departure hold that waited for "the dock's round" (D2 of design
// 42279fb2) is gone, and with it the round, the misses it counted and the
// stamp field that carried them. It anchored a 15-minute wait to the OLDEST
// re-gate IN FLIGHT, and waited up to 30 more for a car a departure had
// left behind — both measured from launches that a saturated gate queue
// delays: on 2026-09-28 each finished re-gate launched the next in the same
// pass, the anchor moved, and the board refused every tick from 02:37Z with
// cars ready beside it.
//
// What remains is the bisect. A red train's cancel records `REGATE_OWED`
// on each car it releases whose files meet the failure (`owed_by`): the
// same path, or the same unit (`neighbourhood` — a Rust crate, a web
// directory) on either side, because the car's change anywhere in a crate
// can break a test anywhere in it. When the red names no path, every car
// it released is owed one — the dock's old behaviour, for the cars that
// actually rode the red. The marker is paid the pass a re-gate is FILED
// (`owed_paid`) or the pass the car is found boardable, so a red costs each
// car at most one re-gate, never one per landing after it — and it is paid
// off the dock too, when a fresh green is copied onto the car (`boss rerail
// --finish`, `boss park`, the auto-park refresh): that green is the answer
// the re-gate was owed (`boss_jobs::car::regate_owed_payment`, backlog 316f50d4),
// sent to the conditional door expecting the marker it judged (review a1ae0317).
// ---------------------------------------------------------------------------

/// The car key that says a red train owes this car a re-gate — the only
/// thing that sends a car through `judge` since 96f02540. Spelled once, in
/// core, because the regate writer there pays it too (backlog 316f50d4).
pub(crate) const REGATE_OWED: &str = boss_jobs::car::REGATE_OWED;

/// PURE: does the car carry an owed re-gate?
pub(crate) fn owes_regate(car: &Value) -> bool {
    car.pointer(&format!("/metadata/{REGATE_OWED}"))
        .is_some_and(Value::is_object)
}

/// PURE: is a re-gate owed to a car whose files are `car_files`, by a red
/// whose located failures are `failing`? `Some(the failures it meets)`
/// when it is; `None` when the red lies wholly outside the car.
///
/// A red that named nothing (`failing` empty) is owed by every car, and so
/// is a car whose files could not be read — each is the old behaviour, the
/// safe side of a guess. Unlike `touched_by_main` there is no leaf cut: a
/// failing TEST is exactly where a car's change to its crate shows up.
pub(crate) fn owed_by(car_files: &[String], failing: &[String]) -> Option<Vec<String>> {
    if failing.is_empty() || car_files.is_empty() {
        return Some(Vec::new());
    }
    let reach: BTreeSet<String> = car_files
        .iter()
        .flat_map(|f| [f.clone(), neighbourhood(f)])
        .collect();
    let met: Vec<String> = failing
        .iter()
        .filter(|f| reach.contains(f.as_str()) || reach.contains(&neighbourhood(f)))
        .cloned()
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect();
    (!met.is_empty()).then_some(met)
}

/// The `REGATE_OWED` marker a red train's cancel writes on a car.
pub(crate) fn owed_stamp(
    train: &str,
    failing: &[String],
    met: &[String],
    at: DateTime<Utc>,
) -> Value {
    json!({
        "train": train,
        "failing": failing.iter().take(STAMP_SAMPLE).collect::<Vec<_>>(),
        "met": met.iter().take(STAMP_SAMPLE).collect::<Vec<_>>(),
        "at": at.to_rfc3339(),
        "why": "backlog 96f02540: a red train released this car and its failure reaches the \
                car's files (or named none) — the dock re-gates it once on current main",
    })
}

/// PURE: the write that pays a car's owed re-gate — a `null` (a merge
/// deletes it) when the car owes one and the `base_regate` stamp this pass
/// writes names a FILED gate-run. `None` otherwise: a refused replay, a
/// gate that could not be filed, or a car that owed nothing.
pub(crate) fn owed_paid(car: &Value, stamp: &Value) -> Option<Value> {
    let filed = stamp
        .get("gate_run")
        .and_then(Value::as_str)
        .is_some_and(|r| !r.is_empty());
    (owes_regate(car) && filed).then_some(Value::Null)
}

/// PURE: the write that takes a claim on a free gate bay
/// (`gate::DOCK_WAITING`) off a car that still carries one — a `null`, which
/// a merge deletes; `None` when there is none. Nothing writes a claim since
/// the re-gate took a place in the gate line (backlog 09530543), so this is
/// the residue of a conductor older than that.
pub(crate) fn claim_withdrawn(car: &Value) -> Option<Value> {
    car.pointer(&format!("/metadata/{}", crate::gate::DOCK_WAITING))
        .filter(|v| !v.is_null())
        .map(|_| Value::Null)
}

/// When the dock launched the re-gate a car's stamp records — the `at`
/// every stamp has carried since 969a1092. `None` when absent or
/// unreadable.
pub(crate) fn launched_at(car: &Value) -> Option<DateTime<Utc>> {
    car.pointer(&format!("/metadata/{BASE_REGATE}/at"))
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
}

/// The gate-run metadata a dock re-gate carries: a park intent, so its
/// green refreshes the parked car (`ParkAction::Refresh` keys on
/// `park_summary` alone), and the mark that says the dock filed it.
///
/// ONLY THE SUMMARY, and the car's own. The refresh writes each park
/// field it is given as `regate_*` beside the receipt and leaves the rest
/// alone (absent, never nulled), so restating the builder's test and
/// verified lines under the dock's name would put words in their mouth.
/// No item answer either: the car already carries its edge, and the
/// refresh re-routes an item only when one is given.
///
/// AND, ON A SAME-HEAD RETRY, THE FLAKE RELATION (MEDIUM 4 of the
/// adversarial review of car 5eb1967e). A red then the same head gated
/// again is exactly what `flake.rs` tallies, so the run carries
/// `flake::regate_patch` — the red it re-gates, the checks that red
/// named, the head — and the auto-park handler stamps a green there as
/// the flake it is. The head is the stamp's, so a branch that moved
/// between the two is caught by `flake::regate_head_moved` as usual.
pub(crate) fn marks(car: &Value, car_id: &str, stamp: &RegateStamp) -> Value {
    let main = stamp.main.as_str();
    let summary = ["regate_summary", "summary"]
        .iter()
        .find_map(|k| {
            car.pointer(&format!("/metadata/{k}"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("re-gated on current main by the dock (backlog 969a1092)");
    let mut m = json!({
        car::PARK_SUMMARY: summary,
        DOCK_REGATE: {"car": car_id, "main": main},
    });
    if !stamp.regate_of.is_empty() {
        let prior = boss_jobs::flake::PriorRed {
            id: stamp.regate_of.clone(),
            verdict: "failed".to_string(),
            failed: stamp.prior_failed.clone(),
        };
        if let (Some(obj), Some(rel)) = (
            m.as_object_mut(),
            boss_jobs::flake::regate_patch(&prior, &stamp.head)
                .as_object()
                .cloned(),
        ) {
            obj.extend(rel);
        }
    }
    m
}

/// Was a replay onto main REFUSED for a reason about the car (a conflict,
/// or every commit already landed) rather than failed on the way? The
/// first holds the car; the second boards it. Read off the refusal
/// `rebase_onto_main` builds, whose two car-shaped answers both say
/// `REFUSED`, and pinned by `a_replay_refusal_is_told_from_a_failure`.
pub(crate) fn replay_refused(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.to_string().contains("REFUSED"))
}

fn short(s: &str) -> &str {
    &s[..8.min(s.len())]
}

fn sample(touched: &[String], count: usize) -> String {
    let shown: Vec<&str> = touched
        .iter()
        .take(REASON_SAMPLE)
        .map(String::as_str)
        .collect();
    let more = count.saturating_sub(shown.len());
    if more == 0 {
        shown.join(", ")
    } else {
        format!("{} (+{more} more)", shown.join(", "))
    }
}

/// The skip reason for a car the dock just re-gated.
pub(crate) fn launched_reason(stamp: &RegateStamp) -> String {
    format!(
        "re-gating on current main before it boards — gated on {}, and main {} has since changed \
         {} path(s) beside this car's: {}. Replayed to {}; gate-run {} has its place in the gate \
         line and carries its park intent, and its green refreshes this car in place (backlogs \
         969a1092, 09530543)",
        short(&stamp.base),
        short(&stamp.main),
        stamp.touched_count,
        sample(&stamp.touched, stamp.touched_count),
        short(&stamp.head),
        short(&stamp.gate_run),
    )
}

/// The skip reason while the dock files no re-gate for a car: the gates
/// are held, or this walk has filed its share.
pub(crate) fn busy_reason(why: &str, reading: &BaseReading, touched: &[String]) -> String {
    format!(
        "waiting to re-gate on current main ({why}) — main {} has changed {} \
         path(s) beside this car's since its gated base {}: {}",
        short(&reading.main),
        touched.len(),
        short(&reading.base),
        sample(touched, touched.len()),
    )
}

/// The skip reason for a car whose replay onto main was refused.
pub(crate) fn refused_reason(car_id: &str, stamp: &RegateStamp) -> String {
    format!(
        "held: main {} moved into this car's files ({}), and replaying it onto that main was \
         refused — {}. `boss rerail {}` resolves it by hand",
        short(&stamp.main),
        sample(&stamp.touched, stamp.touched_count),
        stamp.refused,
        short(car_id),
    )
}

/// The skip reason for a replayed car whose gate-run could not be filed.
pub(crate) fn unfiled_reason(stamp: &RegateStamp, why: &str) -> String {
    format!(
        "replayed onto main {} as {} to re-gate it, but the gate-run could not be filed ({why}) \
         — the next window files it",
        short(&stamp.main),
        short(&stamp.head),
    )
}

/// A filed run stays linked after a launch error. Its recorded verdict,
/// rather than the transport error, determines whether another attempt is safe.
pub(crate) fn unstarted_reason(stamp: &RegateStamp, why: &str) -> String {
    format!(
        "replayed onto main {} as {} to re-gate it; gate-run {} was filed but launch confirmation is unavailable \
         ({why}); read its recorded verdict before retrying; an open run remains linked",
        short(&stamp.main),
        short(&stamp.head),
        short(&stamp.gate_run),
    )
}

/// The skip reason for a pending re-gate, by where it stands.
pub(crate) fn in_flight_reason(car_id: &str, stamp: &RegateStamp, standing: &InFlight) -> String {
    match standing {
        InFlight::FileGate => unfiled_reason(stamp, "not filed yet"),
        // No position here: the gate-run carries it (`yard::QUEUE_PLACE`),
        // and a hold's reason is written whenever it changes (df93994b).
        InFlight::Queued => format!(
            "waiting its turn in the gate line to re-gate on current main as gate-run {}, which \
             says its place (replayed to {} on main {}) — boards once its green refreshes this car",
            short(&stamp.gate_run),
            short(&stamp.head),
            short(&stamp.main),
        ),
        InFlight::Running => format!(
            "re-gating on current main as gate-run {} (replayed to {} on main {}) — boards once \
             its green refreshes this car",
            short(&stamp.gate_run),
            short(&stamp.head),
            short(&stamp.main),
        ),
        InFlight::GreenNotCopied => format!(
            "re-gate gate-run {} is green on {}, but its receipt never reached this car — `boss \
             rerail {} --finish` copies it",
            short(&stamp.gate_run),
            short(&stamp.head),
            short(car_id),
        ),
        InFlight::Failed(verdict) => format!(
            "the re-gate on current main went {verdict} (gate-run {}, head {} on main {}): this \
             car breaks on the main it would land on. Its builder repairs it and re-gates with \
             --park-*, which refreshes this car",
            short(&stamp.gate_run),
            short(&stamp.head),
            short(&stamp.main),
        ),
    }
}

// ---------------------------------------------------------------------------
// A LINT-ONLY GATE CHANGE IS CLASSED, NOT RE-GATED IN FULL (backlog b245c9e7,
// design 7c4024d8, decided 2026-10-21)
//
// 028ddab6 judges a car GATE-STALE whenever main's newest commit touched a
// gate input, whatever changed, and re-gates it in full. Measured: train
// #1296 changed ONE lint and re-gated 25 released cars (about four hours
// of the factory's whole gate capacity); #1297 changed eight COMMENT lines
// of gate.sh and re-gated 22; #1512 (2026-11-02) added one lint and took
// both bays for two already-green cars while console car 3 waited. The
// rule is right — a car rides only on a gate that ran the checks main has
// — and what it costs is out of proportion to what changed.
//
// So the gate inputs main changed SINCE THE CAR'S BASE (not only the newest
// commit) are classed, from the trees alone:
//
//   - a gate.sh change whose every changed line is blank or a whole-line
//     comment, outside every heredoc body, changes nothing a gate runs:
//     the car is not stale at all (Q3);
//   - a change that is only lints under infra/lint/*.sh a bare tree can
//     run — not lib/, which every lint sources, and not a lint declaring
//     `# consist: skip` — is LINT-ONLY: the changed lints run against the
//     car's head merged with main, and a green `lint_delta` on the car
//     stands in for the full re-gate (Q1, Q2). The runner that writes the
//     delta is "THE DELTA RUNNER" below (backlog ce60b5c6);
//   - anything else — gate.sh code, infra/lint/lib/, a consist-skip lint,
//     the runner under infra/gate-runner/ — keeps today's full re-gate.
//     The runner arm is deliberate: the pod runs main's run.sh from a
//     ConfigMap whatever the car's tree holds, so backlog 30049197 asks
//     whether such a change should stale a parked car at all. That is a
//     one-arm change here once it is measured, not a second rule.
//
// ONE MORE CASE KEEPS THE FULL RE-GATE. A gate scopes its crate tests by
// the car's own diff, and infra/lint/* implies boss-cli and boss-testing
// (gate.sh's `path_shapes`), whose tests read the lint directory. A car
// whose diff is scoped to either crate had those tests run on its gate, so
// a changed lint can change what they see: it is re-gated in full.
//
// THE DELTA RECEIPT is `lint_delta`, a key of its own — never
// `regate_receipt`, which vouches for a full gate of a head. It vouches for
// the car when its `head` is the car's head, its `verdict` is green, and
// the `main` it was merged with holds main's newest gate change. A later
// lint change makes the car stale again and earns a new delta; main
// changing anything else does not touch it. A red delta is a finding about
// the car, and the car takes the full re-gate.
// ---------------------------------------------------------------------------

/// The job-metadata key a lint-only delta receipt rides on the car.
pub(crate) const LINT_DELTA: &str = "lint_delta";

/// Is `path` one of the gate inputs — the gate itself, or under the runner
/// or the lint directory?
pub(crate) fn is_gate_input(path: &str) -> bool {
    GATE_INPUTS
        .iter()
        .any(|input| path == *input || path.starts_with(&format!("{input}/")))
}

/// What one gate input main changed since the car's base IS, read from
/// the trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateInputKind {
    /// infra/gate.sh with only blank or whole-line comment lines changed,
    /// outside every heredoc body: nothing a shell runs moved.
    GateShComments,
    /// infra/gate.sh with a changed line a shell runs (or a gate.sh the
    /// base or main does not hold at all).
    GateShCode,
    /// A lint under infra/lint/ that main holds; `consist_skip` when its
    /// header declares `# consist: skip`.
    Lint { consist_skip: bool },
    /// A lint main no longer holds: nothing to run.
    LintGone,
    /// infra/lint/lib/, which every lint sources.
    LintLib,
    /// infra/gate-runner/.
    Runner,
    /// A gate input of no shape above (a non-script file under infra/lint/).
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GateInput {
    pub path: String,
    pub kind: GateInputKind,
}

/// The dock's class of what main changed to its gate inputs since the
/// car's base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GateInputs {
    /// Nothing a gate runs changed: the car is not stale.
    Unchanged,
    /// Only lints a bare tree can run changed: these, run against the car
    /// merged with main, are the whole difference.
    LintOnly { lints: Vec<String> },
    /// Something else changed, named: today's full re-gate.
    Full { because: String },
}

/// PURE: the class of main's gate-input changes. `car_reads_lints` is
/// whether the car's own diff is scoped to a crate whose tests read
/// infra/lint/ (`car_reads_lints`).
pub(crate) fn classify_gate_inputs(inputs: &[GateInput], car_reads_lints: bool) -> GateInputs {
    for input in inputs {
        let because = match &input.kind {
            GateInputKind::GateShCode => {
                Some("infra/gate.sh changed a line a shell runs".to_string())
            }
            GateInputKind::Lint { consist_skip: true } => Some(format!(
                "{} declares consist: skip, which a bare tree cannot answer in seconds",
                input.path
            )),
            GateInputKind::LintLib => Some(format!("{} is sourced by every lint", input.path)),
            GateInputKind::Runner => Some(format!("{} is the runner", input.path)),
            GateInputKind::Other => Some(format!(
                "{} is a gate input of no classed shape",
                input.path
            )),
            GateInputKind::GateShComments
            | GateInputKind::Lint {
                consist_skip: false,
            }
            | GateInputKind::LintGone => None,
        };
        if let Some(because) = because {
            return GateInputs::Full { because };
        }
    }
    let lints: Vec<String> = inputs
        .iter()
        .filter(|i| {
            i.kind
                == GateInputKind::Lint {
                    consist_skip: false,
                }
        })
        .map(|i| i.path.clone())
        .collect();
    if lints.is_empty() {
        return GateInputs::Unchanged;
    }
    if car_reads_lints {
        return GateInputs::Full {
            because: "the car's own diff is scoped to boss-cli or boss-testing, whose tests read \
                      infra/lint/"
                .to_string(),
        };
    }
    GateInputs::LintOnly { lints }
}

/// PURE: the lines of a shell script a shell runs — every line that is
/// not blank or a whole-line comment. A heredoc BODY is kept whole, a `#`
/// inside one being content, not a comment. Anything that merely looks
/// like a heredoc (`$((x << 2))`, a `<<` in a string) is read as one, which
/// keeps the rest of the file whole and errs toward "code changed".
pub(crate) fn effective_shell_lines(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut heredoc: Option<(String, bool)> = None;
    for line in script.lines() {
        if let Some((terminator, strip_tabs)) = &heredoc {
            out.push(line.to_string());
            let candidate = if *strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            if candidate == terminator {
                heredoc = None;
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.push(line.to_string());
        heredoc = heredoc_opened(line);
    }
    out
}

/// The terminator a line opens a heredoc with, and whether `<<-` strips
/// leading tabs from it: `<<WORD`, `<<-WORD`, `<<'WORD'`, `<<"WORD"`,
/// `<< WORD`. A `<<<` here-string opens none.
fn heredoc_opened(line: &str) -> Option<(String, bool)> {
    let mut from = 0;
    while let Some(pos) = line[from..].find("<<") {
        let at = from + pos;
        let rest = &line[at + 2..];
        if rest.starts_with('<') {
            from = at + 3;
            continue;
        }
        let (rest, strip_tabs) = match rest.strip_prefix('-') {
            Some(r) => (r, true),
            None => (rest, false),
        };
        let rest = rest.trim_start();
        let word: String = match rest.chars().next() {
            Some(quote @ ('\'' | '"')) => rest[1..].chars().take_while(|c| *c != quote).collect(),
            _ => rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect(),
        };
        if word.is_empty() {
            from = at + 2;
            continue;
        }
        return Some((word, strip_tabs));
    }
    None
}

/// PURE: did `before` become `after` by changing only blank and
/// whole-line comment lines outside every heredoc body?
pub(crate) fn comment_only_change(before: &str, after: &str) -> bool {
    before != after && effective_shell_lines(before) == effective_shell_lines(after)
}

/// PURE: does a lint's HEADER declare `# consist: skip`? The header is the
/// comment lines before the first line of code, the shebang skipped and
/// blank lines passed over — gate.sh's `header_declarations`, so a lint
/// that mentions the marker in its prose below the code is not excluded
/// by it.
pub(crate) fn declares_consist_skip(script: &str) -> bool {
    for (n, line) in script.lines().enumerate() {
        if n == 0 && line.starts_with("#!") {
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with('#') {
            return false;
        }
        if line.starts_with("# consist: skip") {
            return true;
        }
    }
    false
}

/// The crates whose tests read infra/lint/ — the ones gate.sh's
/// `path_shapes` names for a lint path.
const LINT_READERS: [&str; 2] = ["boss-cli", "boss-testing"];

/// The `path_shapes` rules of infra/gate.sh that name a lint reader, as
/// (sed pattern, crates) — a MIRROR of that script, which the dock cannot
/// run, held equal to it by the test `path_shapes_names_the_lint_readers_this_mirror_does`
/// (CLAUDE.md §9a). The crate rule (`crates/<tier>/<name>/` names the
/// crate) is the fourth shape `car_reads_lints` reads.
pub(crate) const LINT_READER_SHAPES: [(&str, &str); 3] = [
    ("^infra/gate\\.sh$", "boss-testing"),
    ("^infra/lint/.*", "boss-cli boss-testing"),
    ("^\\.forgejo/workflows/ci\\.yml$", "boss-testing"),
];

/// PURE: does one mirrored `path_shapes` pattern match `path`? The rules
/// mirrored take two sed shapes only — `^<literal>$` and `^<literal>.*` —
/// with `\.` the one escape, so this is equality or a prefix, not a regex
/// engine; a rule of another shape fails the pin rather than matching here.
fn sed_shape_matches(pattern: &str, path: &str) -> bool {
    let body = pattern.strip_prefix('^').unwrap_or(pattern);
    let literal = |s: &str| s.replace("\\.", ".");
    if let Some(prefix) = body.strip_suffix(".*") {
        path.starts_with(&literal(prefix))
    } else {
        path == literal(body.strip_suffix('$').unwrap_or(body))
    }
}

/// PURE: is the car's own diff scoped to a crate whose tests read
/// infra/lint/ — boss-cli or boss-testing, by the crate rule or by one of
/// `LINT_READER_SHAPES`?
pub(crate) fn car_reads_lints(car_files: &[String]) -> bool {
    car_files.iter().any(|f| {
        let parts: Vec<&str> = f.split('/').collect();
        (parts.first() == Some(&"crates") && parts.len() >= 4 && LINT_READERS.contains(&parts[2]))
            || LINT_READER_SHAPES
                .iter()
                .any(|(pattern, _)| sed_shape_matches(pattern, f))
    })
}

/// Read what main changed to its gate inputs since the car's base, classed
/// from the trees: one `git show` per input (two for gate.sh). Every
/// failure is an error the caller judges through as today's GATE-STALE.
pub(crate) fn read_gate_inputs(clone: &str, reading: &BaseReading) -> Result<Vec<GateInput>> {
    let show = |rev: &str, path: &str| -> Result<Option<String>> {
        let out = sh_unchecked(&["git", "-C", clone, "show", &format!("{rev}:{path}")])?;
        Ok(out.status.success().then(|| stdout_str(&out)))
    };
    reading
        .main_files
        .iter()
        .filter(|p| is_gate_input(p))
        .map(|path| {
            let kind = if path == "infra/gate.sh" {
                match (show(&reading.base, path)?, show(&reading.main, path)?) {
                    (Some(before), Some(after)) if comment_only_change(&before, &after) => {
                        GateInputKind::GateShComments
                    }
                    _ => GateInputKind::GateShCode,
                }
            } else if path.starts_with("infra/gate-runner/") {
                GateInputKind::Runner
            } else if path.starts_with("infra/lint/lib/") {
                GateInputKind::LintLib
            } else if let Some(name) = path.strip_prefix("infra/lint/")
                && name.ends_with(".sh")
                && !name.contains('/')
            {
                match show(&reading.main, path)? {
                    None => GateInputKind::LintGone,
                    Some(text) => GateInputKind::Lint {
                        consist_skip: declares_consist_skip(&text),
                    },
                }
            } else {
                GateInputKind::Other
            };
            Ok(GateInput {
                path: path.clone(),
                kind,
            })
        })
        .collect()
}

/// A lint-only delta receipt as the car carries it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LintDelta {
    /// The car head the lints ran against (merged with `main`).
    pub head: String,
    /// The origin/main the head was merged with.
    pub main: String,
    /// Main's gate change the delta answered.
    pub gate_change: String,
    pub verdict: String,
    /// The lints run, by path.
    pub lints: Vec<String>,
    /// The gate-run that ran them.
    pub gate_run: String,
}

impl LintDelta {
    /// The delta a car carries, or `None` when it carries none a reader
    /// can key on (no `head`).
    pub(crate) fn of(car: &Value) -> Option<Self> {
        let d = car.pointer(&format!("/metadata/{LINT_DELTA}"))?;
        let text = |k: &str| {
            d.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let head = text("head");
        if head.is_empty() {
            return None;
        }
        let lints = d
            .get("lints")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| l.get("name").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(LintDelta {
            head,
            main: text("main"),
            gate_change: text("gate_change"),
            verdict: text("verdict"),
            lints,
            gate_run: text("gate_run"),
        })
    }

    /// PURE: does this delta vouch for the car at `head` against main's
    /// newest gate change? `main_holds_change` is whether the delta's
    /// `main` contains that change — an ancestry question the caller asks
    /// git (`delta_main_holds`). `classed_lints` are the lints the change
    /// was classed by: the delta vouches only for lints it RAN, and only
    /// when it names the gate-run that ran them (item 38fc5084, finding 3
    /// of car dfe15039's landed review). Whether that gate-run is a green
    /// run for this head is the delta runner's half, when it lands.
    pub(crate) fn vouches_for(
        &self,
        head: &str,
        main_holds_change: bool,
        classed_lints: &[String],
    ) -> bool {
        self.head == head
            && self.verdict == "green"
            && main_holds_change
            && !self.gate_run.is_empty()
            && classed_lints.iter().all(|l| self.lints.contains(l))
    }
}

/// Does the main a delta was merged with hold main's newest gate change?
/// An error when git gives no answer — which the caller reads as "does
/// not vouch", never as a reason to board.
pub(crate) fn delta_main_holds(clone: &str, delta: &LintDelta, gate: &GateChange) -> Result<bool> {
    if delta.main.is_empty() {
        return Ok(false);
    }
    let out = sh_unchecked(&[
        "git",
        "-C",
        clone,
        "merge-base",
        "--is-ancestor",
        &gate.commit,
        &delta.main,
    ])?;
    match crate::freshness::base_from_is_ancestor_code(out.status.code()) {
        crate::freshness::Base::Current => Ok(true),
        crate::freshness::Base::Behind => Ok(false),
        crate::freshness::Base::Unanswered => bail!(
            "git merge-base --is-ancestor gave no answer for gate change {} and the delta's main {}",
            short(&gate.commit),
            short(&delta.main)
        ),
    }
}

/// The hold's sentence for a lint-only car no delta vouches for: what
/// changed, then what the delta is doing about it (`what`).
pub(crate) fn delta_reason(lints: &[String], what: &str) -> String {
    format!(
        "lint-only: what a gate runs changed since this car's base by {} lint(s) a bare tree can \
         run ({}); {what}",
        lints.len(),
        sample(lints, lints.len()),
    )
}

/// The hold's sentence for a lint-only car its delta could not answer:
/// why, then what the full re-gate did about it.
pub(crate) fn lint_only_reason(lints: &[String], why: &str, then: &str) -> String {
    delta_reason(
        lints,
        &format!("{why}, so it is re-gated in full (design 7c4024d8). {then}"),
    )
}

/// The hold's sentence for a gate-stale car re-gated in full: the class
/// that put it there (`classify_gate_inputs`' `because`), then what the
/// dock did. Until backlog ce60b5c6 the class went to the journal only,
/// and the stamp named main's newest gate change — on 2026-11-19 seven
/// cars read "infra/gate.sh" for a comment-only commit while the input
/// that held them was an older one.
pub(crate) fn full_reason(because: &str, then: &str) -> String {
    format!("re-gated in full because {because}. {then}")
}

// ---------------------------------------------------------------------------
// THE DELTA RUNNER (backlog ce60b5c6; design 7c4024d8 Q2, decided
// 2026-10-21 and built here)
//
// Measured 2026-11-19 over the 60 newest gate-runs: 12 dock re-gates,
// median 41 minutes, about a quarter of the day's bay time, every one
// green. Four were #1850's one changed lint
// (infra/lint/the-controls-are-bounded-verbs.sh), classed lint-only by the
// rule above and then re-gated in full because the runner did not exist.
//
// THE RUNNER IS A GATE-RUN, so it inherits the bays, the hold, the
// reservation, the verdict carrier and the receipt: filed on the car's
// OWN branch at the head its receipt vouches for, with the runner
// argument `--lints <paths>` (`gate::lints_mode`). gate.sh then merges
// that head into the origin/main it fetched — main first, so a lint's
// `merge-base(origin/main, HEAD)` reads the car's own diff, as the consist
// check reads a train's — runs exactly the named lints there, and writes a
// receipt of mode `lints` naming the main it merged and each lint's hash.
// The branch never moves, so the car keeps vouching for its head, and
// measured setup is seconds (8.7 s on gate-run a4df64c5), not the 26
// minutes of checks that run spent.
//
// THE DOCK RECORDS IT, as `lint_delta` — never `regate_receipt`, which
// vouches for a full gate of a head (Q1) — pending at launch, then the
// green the receipt vouches for, read by `LintDelta::vouches_for` as
// before. A delta's run carries no park intent, so the auto-park handler
// never files it, and `park::receipt_for` refuses a `lints` receipt as a
// car's gate.
//
// FAIL CLOSED, branch (3) of the decision. A red, lost or refused delta,
// a green whose receipt does not vouch, a car a red train owes a re-gate,
// and every launch the means refuse all take the full re-gate, as before;
// the delta's word is recorded so it is not launched again for this head
// and change. The train gate and main's full gate are untouched.
//
// AND A BASE THAT ONLY MOVED, branch (2), needs nothing here: since
// backlog 96f02540 only a car a red train owes a re-gate, or a GATE-STALE
// car, is judged by the dock at all — every other car whose receipt
// vouches for its head boards, and the train gate tests it on its new
// base (`Untouched`, journalled "boards as gated").
// ---------------------------------------------------------------------------

/// The gate-run key a delta is filed under — spelled once, in `gate`,
/// beside the reader that must not reattach to one.
pub(crate) const DOCK_DELTA: &str = crate::gate::DOCK_DELTA;

/// A delta's recorded verdict while its gate-run has not answered.
const DELTA_PENDING: &str = "pending";

/// The verdict recorded for a green whose receipt did not vouch.
const DELTA_UNVOUCHED: &str = "unvouched";

const DELTA_WHY: &str = "backlog ce60b5c6 (design 7c4024d8 Q2): main changed only lints a bare \
                         tree can run, so those lints ran against this head merged with main in \
                         place of a full re-gate";

/// PURE: the `lint_delta` a launched delta is recorded as — `pending`,
/// naming its gate-run, so the next pass reads that run's verdict rather
/// than launching another.
pub(crate) fn pending_delta(
    head: &str,
    main: &str,
    gate_change: &str,
    lints: &[String],
    gate_run: &str,
    at: DateTime<Utc>,
) -> Value {
    json!({
        "head": head,
        "main": main,
        "gate_change": gate_change,
        "verdict": DELTA_PENDING,
        "lints": lints.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
        "gate_run": gate_run,
        "at": at.to_rfc3339(),
        "why": DELTA_WHY,
    })
}

/// What the dock does next about a lint-only car no delta vouches for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DeltaNext {
    /// No delta answers this head, gate change and lint set: launch one.
    Launch,
    /// Launched, and its gate-run has not answered: hold, naming it.
    Running { gate_run: String },
    /// Green, and its receipt vouches: the `lint_delta` to record.
    Green(Value),
    /// The full re-gate, and why. `record` is the verdict to write on the
    /// delta so it is not launched again for this head and change; `None`
    /// when the delta already says it.
    Full { why: String, record: Option<String> },
}

/// PURE: is `d` the delta for this head, gate change and lint set — one
/// whose word, whatever it is, answers the car rather than a new launch?
pub(crate) fn delta_answers(
    d: &LintDelta,
    head: &str,
    gate_change: &str,
    lints: &[String],
) -> bool {
    d.head == head
        && d.gate_change == gate_change
        && !d.gate_run.is_empty()
        && lints.iter().all(|l| d.lints.contains(l))
}

/// PURE: the dock's next step for a lint-only car. `recorded` is the
/// car's `lint_delta`; `verdict` and `receipt` are its gate-run's, read
/// only while it is pending.
pub(crate) fn delta_next(
    recorded: Option<&LintDelta>,
    head: &str,
    gate_change: &str,
    lints: &[String],
    verdict: Option<&str>,
    receipt: Option<&Value>,
    at: DateTime<Utc>,
) -> DeltaNext {
    let Some(d) = recorded.filter(|d| delta_answers(d, head, gate_change, lints)) else {
        return DeltaNext::Launch;
    };
    let run = short(&d.gate_run);
    if d.verdict != DELTA_PENDING {
        // `vouches_for` already refused a green, so a recorded word is
        // never a reason to launch the same delta twice.
        return DeltaNext::Full {
            why: format!("its lint delta (gate-run {run}) was {}", d.verdict),
            record: None,
        };
    }
    match verdict {
        None => DeltaNext::Running {
            gate_run: d.gate_run.clone(),
        },
        Some("green") => match receipt
            .ok_or("no receipt")
            .and_then(|r| green_delta(d, lints, r, at))
        {
            Ok(green) => DeltaNext::Green(green),
            Err(why) => DeltaNext::Full {
                why: format!("its lint delta (gate-run {run}) was green, but {why}"),
                record: Some(DELTA_UNVOUCHED.to_string()),
            },
        },
        Some(word) => DeltaNext::Full {
            why: format!("its lint delta (gate-run {run}) was {word}"),
            record: Some(word.to_string()),
        },
    }
}

/// PURE: the green `lint_delta` a delta's receipt vouches for, or what it
/// does not vouch for. The receipt must be gate.sh's `--lints` receipt for
/// THIS head, name the main it merged, and pass every classed lint.
fn green_delta(
    d: &LintDelta,
    lints: &[String],
    receipt: &Value,
    at: DateTime<Utc>,
) -> std::result::Result<Value, &'static str> {
    let text = |p: &str| {
        receipt
            .pointer(p)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    if text("/mode") != crate::gate::LINTS_RECEIPT_MODE {
        return Err("its receipt is not a lint delta");
    }
    if text("/head") != d.head {
        return Err("its receipt vouches for another head");
    }
    let main = text("/lints/main");
    if main.is_empty() {
        return Err("its receipt names no main it merged");
    }
    let checks = receipt.get("checks").and_then(Value::as_array);
    let ran = receipt.pointer("/lints/ran").and_then(Value::as_array);
    let each: Option<Vec<Value>> = lints
        .iter()
        .map(|path| {
            let name = path.rsplit('/').next()?.strip_suffix(".sh")?;
            let check = checks?.iter().find(|c| {
                c.get("name").and_then(Value::as_str) == Some(name)
                    && c.get("result").and_then(Value::as_str) == Some("pass")
            })?;
            let sha = ran?
                .iter()
                .find(|r| r.get("path").and_then(Value::as_str) == Some(path))?
                .get("sha256")?
                .clone();
            Some(json!({"name": path, "sha256": sha, "result": "pass",
                        "seconds": check.get("seconds").cloned().unwrap_or(Value::Null)}))
        })
        .collect();
    let Some(each) = each else {
        return Err("its receipt did not pass every lint main changed");
    };
    Ok(json!({
        "head": d.head,
        "main": main,
        "gate_change": d.gate_change,
        "verdict": "green",
        "lints": each,
        "gate_run": d.gate_run,
        "at": at.to_rfc3339(),
        "why": DELTA_WHY,
    }))
}

/// PURE: the delta's word recorded on it, everything else it said kept.
/// `delta` is the `lint_delta` the decision read — the car's, or the one
/// recovered from its gate-run (`recovered_delta`).
pub(crate) fn recorded_word(delta: &Value, word: &str) -> Option<Value> {
    let mut d = Some(delta).filter(|d| d.is_object()).cloned()?;
    d["verdict"] = json!(word);
    Some(d)
}

/// The gate-run key that names a delta in ONE flat string — the car, the
/// head and the gate change it answers — written with the run's filing,
/// in the same POST as `DOCK_DELTA` (review 526ca6a0, P2). The car's
/// `lint_delta` is written AFTER the launch, so a refused car write (a car
/// at its packet budget) or a process that dies between the two leaves a
/// filed run no record names; the next pass then launched a twin, every
/// pass. The run's own filing is the record that cannot be lost that way,
/// and this is the key it is found by. Flat because the jobs API's
/// `metadata=` filter takes flat string values only
/// (`boss_jobs::metadata_containment::RULE`): `DOCK_DELTA`'s object
/// cannot be asked for.
pub(crate) const DELTA_IDENTITY: &str = "dock_delta_identity";

/// PURE: the value of `DELTA_IDENTITY` for one car, head and gate change.
pub(crate) fn delta_identity(car_id: &str, head: &str, gate_change: &str) -> String {
    format!("{car_id}@{head}@{gate_change}")
}

/// PURE: the pending `lint_delta` a car would have carried for the newest
/// delta filed for it at `head` against `gate_change`, read off the runs'
/// own `DOCK_DELTA` marks — or `None` when no run is that delta. Each row
/// is judged by its marks, not by the filter that found it, so a wider
/// list (or a jobs API that ignored the filter) recovers nothing foreign.
/// The newest by `opened_at`, the later row on a tie.
pub(crate) fn recovered_delta(
    runs: &[Value],
    car_id: &str,
    head: &str,
    gate_change: &str,
    at: DateTime<Utc>,
) -> Option<Value> {
    let text = |v: &Value, p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let opened = |run: &Value| {
        run.get("opened_at")
            .and_then(Value::as_str)
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
    };
    let run = runs
        .iter()
        .filter(|run| {
            let marks = format!("/metadata/{DOCK_DELTA}");
            text(run, &format!("{marks}/car")) == car_id
                && text(run, &format!("{marks}/head")) == head
                && text(run, &format!("{marks}/gate_change")) == gate_change
                && !text(run, "/id").is_empty()
        })
        .max_by_key(|run| opened(run))?;
    let marks = run.pointer(&format!("/metadata/{DOCK_DELTA}"))?;
    let lints: Vec<String> = marks
        .get("lints")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Some(pending_delta(
        head,
        &text(marks, "/main"),
        gate_change,
        &lints,
        &text(run, "/id"),
        at,
    ))
}

/// The hold's `what` while a delta runs.
pub(crate) fn running_delta(gate_run: &str) -> String {
    format!(
        "they run against this head merged with main as gate-run {} (design 7c4024d8; backlog \
         ce60b5c6) — a green boards it, any other word re-gates it in full",
        short(gate_run)
    )
}

/// PURE: the gate-run marks a delta is filed with — no park intent, ever:
/// its green is not a car's gate — and the flat `DELTA_IDENTITY` the dock
/// finds it by when the car never recorded it.
pub(crate) fn delta_marks(
    car_id: &str,
    head: &str,
    main: &str,
    gate: &GateChange,
    lints: &[String],
) -> Value {
    json!({
        DOCK_DELTA: {
            "car": car_id, "head": head, "main": main,
            "gate_change": gate.commit, "lints": lints,
        },
        DELTA_IDENTITY: delta_identity(car_id, head, &gate.commit),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing claims a bay for the dock since the re-gate took a place in
    /// the gate line (backlog 09530543); a claim an older conductor wrote,
    /// in either shape, is taken off, and a car without one is not written.
    #[test]
    fn a_claim_from_before_the_line_is_taken_off_the_car() {
        for claim in [
            json!({"main": "77bf499e", "since": "2026-11-29T01:00:17Z"}),
            json!({"main": "77bf499e", "at": "2026-09-25T22:28:00Z"}),
        ] {
            let car = json!({"metadata": {crate::gate::DOCK_WAITING: claim}});
            assert_eq!(claim_withdrawn(&car), Some(Value::Null));
        }
        assert_eq!(claim_withdrawn(&json!({"metadata": {}})), None);
        let cleared = json!({"metadata": {crate::gate::DOCK_WAITING: null}});
        assert_eq!(claim_withdrawn(&cleared), None);
    }

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// Car G's own diff, read from its branch on 2026-09-24 (the same
    /// eleven paths on all three of its attempts).
    const CAR_G: &[&str] = &[
        "apps/web/src/it/yard/MapPage.svelte",
        "apps/web/src/it/yard/PhoneStrip.svelte",
        "apps/web/src/it/yard/phone-strip.test.ts",
        "apps/web/src/it/yard/phone-strip.ts",
        "apps/web/src/styles.css",
        "apps/web/tests/mocked/it-phone.mocked.spec.ts",
        "libs/web-kit/src/FeedbackControl.svelte",
        "libs/web-kit/src/GlobalSearch.svelte",
        "libs/web-kit/src/PerspectiveTabs.svelte",
        "libs/web-kit/src/ui/phone.test.ts",
        "libs/web-kit/src/ui/phone.ts",
    ];

    /// What main changed between G's base (bb6f4f18) and the main train
    /// 17:17 assembled on (a9028721) — car F's train, fourteen of the
    /// fifty paths `git diff --name-only bb6f4f18 a9028721` prints: every
    /// yard path, and a sample of the rest.
    const MAIN_AFTER_F: &[&str] = &[
        "apps/simulator/src/styles.css",
        "apps/web/src/enamel-tokens.test.ts",
        "apps/web/src/it/yard/HudFrame.svelte",
        "apps/web/src/it/yard/MapPage.svelte",
        "apps/web/src/it/yard/borders.test.ts",
        "apps/web/src/it/yard/borders.ts",
        "apps/web/src/it/yard/hud.test.ts",
        "apps/web/src/it/yard/hud.ts",
        "apps/web/src/it/yard/map-palette.test.ts",
        "apps/web/src/it/yard/regions.ts",
        "apps/web/src/styles.css",
        "apps/web/tests/mocked/it-map.mocked.spec.ts",
        "crates/core/boss-jobs/src/regions.rs",
        "infra/lint/a-colour-is-a-token.sh",
    ];

    /// What main changed between G-2's base (a9028721) and the main train
    /// 18:31 assembled on (d013ec41) — car E's train: ten of its 182
    /// paths, the yard ones among them.
    const MAIN_AFTER_E: &[&str] = &[
        "apps/web/src/it/yard/DepartureBoard.svelte",
        "apps/web/src/it/yard/HudFrame.svelte",
        "apps/web/src/it/yard/MapPage.svelte",
        "apps/web/src/it/yard/PlantStrip.svelte",
        "apps/web/src/it/yard/regions.test.ts",
        "apps/web/src/it/yard/regions.ts",
        "apps/web/src/it/yard/shop-floor.test.ts",
        "apps/web/src/it/yard/shop-floor.ts",
        "apps/web/tests/mocked/it-region-map.mocked.spec.ts",
        "crates/core/boss-jobs/src/regions.rs",
    ];

    /// THE MEASURED CASE, first leg. G was gated before F landed; F
    /// changed the Regions type in the directory G's test imports from,
    /// and train 17:17 went red on it. The dock must have held G.
    #[test]
    fn car_g_behind_car_f_is_touched_by_the_regions_type_it_imports() {
        let t = touched_by_main(&paths(CAR_G), &paths(MAIN_AFTER_F));
        assert!(
            t.contains(&"apps/web/src/it/yard/regions.ts".to_string()),
            "the Regions type G's test builds sits beside it: {t:?}"
        );
        assert!(
            t.contains(&"apps/web/src/it/yard/MapPage.svelte".to_string()),
            "and both cars edited the same page: {t:?}"
        );
        for leaf in [
            "apps/web/src/it/yard/borders.test.ts",
            "apps/web/src/it/yard/hud.test.ts",
            "apps/web/tests/mocked/it-map.mocked.spec.ts",
        ] {
            assert!(
                !t.contains(&leaf.to_string()),
                "nothing imports a test, so {leaf} touches only itself: {t:?}"
            );
        }
        assert!(
            !t.iter()
                .any(|p| p.starts_with("crates/") || p.starts_with("infra/")),
            "a Rust crate and a lint G never went near do not touch it: {t:?}"
        );
    }

    /// THE MEASURED CASE, second leg: G rebuilt on F's main as `-2`, then
    /// E landed and changed the same type again (train 18:31).
    #[test]
    fn car_g2_behind_car_e_is_touched_again() {
        let t = touched_by_main(&paths(CAR_G), &paths(MAIN_AFTER_E));
        assert!(t.contains(&"apps/web/src/it/yard/regions.ts".to_string()));
        assert!(
            !t.contains(&"apps/web/src/it/yard/regions.test.ts".to_string()),
            "E's own test is a leaf: {t:?}"
        );
    }

    /// A car whose files main did not touch boards exactly as today,
    /// however far behind it is.
    #[test]
    fn a_car_main_moved_nowhere_near_is_untouched() {
        let car = paths(&[
            "crates/modules/boss-ledger/src/rules.rs",
            "infra/lint/a-colour-is-a-token.sh.baseline",
        ]);
        assert!(touched_by_main(&car, &paths(MAIN_AFTER_F)).is_empty());
        let reading = BaseReading {
            main: "a9028721".into(),
            base: "bb6f4f18".into(),
            car_files: car,
            main_files: paths(MAIN_AFTER_F),
        };
        assert_eq!(
            judge(Some(&reading), None),
            DockBase::Untouched {
                main_changed: MAIN_AFTER_F.len()
            }
        );
    }

    /// Rust widens to the crate — one compile unit — but a sibling
    /// integration test is its own binary and touches only itself, while
    /// a helper those tests share is not a leaf.
    #[test]
    fn rust_widens_to_the_crate_but_not_to_a_sibling_test_binary() {
        let car = paths(&["crates/core/boss-jobs/src/car.rs"]);
        assert_eq!(
            touched_by_main(&car, &paths(&["crates/core/boss-jobs/src/regions.rs"])),
            paths(&["crates/core/boss-jobs/src/regions.rs"])
        );
        assert_eq!(
            touched_by_main(
                &car,
                &paths(&["crates/core/boss-jobs/seeds/step_types.toml"])
            ),
            paths(&["crates/core/boss-jobs/seeds/step_types.toml"]),
            "include_str! seeds are part of the crate"
        );
        assert!(
            touched_by_main(
                &car,
                &paths(&["crates/core/boss-jobs/tests/yard_regions_http.rs"])
            )
            .is_empty()
        );
        assert!(
            !touched_by_main(&car, &paths(&["crates/core/boss-jobs/tests/common/mod.rs"]))
                .is_empty(),
            "a shared test helper is imported, so it is not a leaf"
        );
        let car_test = paths(&["crates/core/boss-jobs/tests/yard_regions_http.rs"]);
        assert!(
            !touched_by_main(&car_test, &paths(&["crates/core/boss-jobs/src/regions.rs"]))
                .is_empty(),
            "a car's own test is reached by the crate it tests — train #244's shape"
        );
        assert!(
            touched_by_main(&car, &paths(&["crates/core/boss-events/src/lib.rs"])).is_empty(),
            "another crate is out of reach (said in the module doc)"
        );
    }

    /// A non-script file widens nowhere: the same path or nothing.
    #[test]
    fn a_non_script_file_touches_only_its_own_path() {
        let car = paths(&["apps/web/src/styles.css", "infra/lint/x.sh"]);
        assert!(touched_by_main(&car, &paths(&["apps/web/src/App.svelte"])).is_empty());
        assert!(touched_by_main(&car, &paths(&["infra/lint/y.sh"])).is_empty());
        assert_eq!(
            touched_by_main(&car, &paths(&["infra/lint/x.sh"])),
            paths(&["infra/lint/x.sh"])
        );
    }

    #[test]
    fn a_directory_unit_never_collides_with_a_file_of_its_name() {
        assert_eq!(neighbourhood("apps/web/src/x.ts"), "apps/web/src/");
        assert_eq!(
            neighbourhood("crates/core/boss-jobs/src/a.rs"),
            "crates/core/boss-jobs/"
        );
        assert_eq!(neighbourhood("Cargo.lock"), "Cargo.lock");
        assert_eq!(neighbourhood("crates/Cargo.toml"), "crates/Cargo.toml");
        assert!(is_leaf("apps/web/src/it/yard/regions.test.ts"));
        assert!(is_leaf("apps/web/tests/mocked/it-map.mocked.spec.ts"));
        assert!(!is_leaf("apps/web/tests/mocked/_mockApi.ts"));
        assert!(!is_leaf("apps/web/src/it/yard/regions.ts"));
    }

    fn reading_g_after_f() -> BaseReading {
        BaseReading {
            main: "a9028721aaaa".into(),
            base: "bb6f4f18bbbb".into(),
            car_files: paths(CAR_G),
            main_files: paths(MAIN_AFTER_F),
        }
    }

    /// THE BOUND: one re-gate per car per main move. A car already
    /// re-gated for the main it would board on is held, never re-gated
    /// again; a main that moved again owes it one more.
    #[test]
    fn a_car_is_regated_at_most_once_per_main_move() {
        let r = reading_g_after_f();
        match judge(Some(&r), None) {
            DockBase::Touched { launch, .. } => assert!(launch, "first sight owes a re-gate"),
            other => panic!("G behind F must be touched: {other:?}"),
        }
        let same_main = RegateStamp::for_main("a9028721aaaa", &[]);
        match judge(Some(&r), Some(&same_main)) {
            DockBase::Touched { launch, .. } => {
                assert!(!launch, "already re-gated for this main — never twice")
            }
            other => panic!("{other:?}"),
        }
        let older_main = RegateStamp::for_main("bb6f4f18bbbb", &[]);
        match judge(Some(&r), Some(&older_main)) {
            DockBase::Touched { launch, .. } => assert!(launch, "main moved again"),
            other => panic!("{other:?}"),
        }
        assert_eq!(judge(None, Some(&same_main)), DockBase::Current);
    }

    /// The stamp round-trips through the car's metadata, and a car with
    /// no stamp — or one with no `main` to key on — has none.
    #[test]
    fn the_stamp_round_trips_through_the_car() {
        let at: DateTime<Utc> = "2026-09-24T17:20:00Z".parse().unwrap();
        let touched = paths(&["apps/web/src/it/yard/regions.ts"; 25]);
        let s = RegateStamp {
            base: "bb6f4f18".into(),
            head: "cafef00d1234".into(),
            gate_run: "run-1".into(),
            ..RegateStamp::for_main("a9028721", &touched)
        };
        assert_eq!(
            s.touched.len(),
            STAMP_SAMPLE,
            "a sample rides, not the list"
        );
        assert_eq!(s.touched_count, 25, "the count is exact");
        let car = json!({"metadata": {BASE_REGATE: s.to_value(at)}});
        assert_eq!(RegateStamp::of(&car), Some(s.clone()));
        assert_eq!(pending(&car, "cafef00d1234"), Some(s));
        assert_eq!(pending(&car, "somethingelse"), None, "not the dock's head");
        assert_eq!(RegateStamp::of(&json!({"metadata": {}})), None);
        assert_eq!(
            RegateStamp::of(&json!({"metadata": {BASE_REGATE: {"head": "x"}}})),
            None
        );
    }

    #[test]
    fn the_replay_conflict_keeps_both_measured_heads_when_the_stamp_is_rewritten() {
        let at: DateTime<Utc> = "2026-11-30T05:40:00Z".parse().unwrap();
        let main = "a".repeat(40);
        let head = "b".repeat(40);
        let conflict = json!({"main":main,"head":head});
        let mut stamp = json!({
            "main":main, "head":"", "gate_run":"",
            "refused":"boss gate --rebase: REFUSED — replay hit a conflict",
            "conflict":conflict,
        });
        let rewrite = |stamp: &Value| {
            RegateStamp::of(&json!({"metadata": {BASE_REGATE: stamp}}))
                .expect("read stamp")
                .to_value(at)
        };
        assert_eq!(rewrite(&stamp)["conflict"], conflict);
        stamp.as_object_mut().unwrap().remove("conflict");
        assert!(
            rewrite(&stamp).get("conflict").is_none(),
            "prose is not evidence"
        );
    }

    // ---- a red re-gate is retried once, then garaged (2fccbfd6) ----------

    fn at(t: &str) -> DateTime<Utc> {
        format!("2026-09-27T{t}Z").parse().unwrap()
    }

    /// Car 51ad323d's stamp as it stood at 15:10Z on 2026-09-27: replayed
    /// to 51cac5a1 on main 62060330, re-gated as e77c4e30, red at
    /// 12:01:29Z on the live-rules lint regression.
    fn top_board() -> RegateStamp {
        RegateStamp {
            base: "4d1c0de0".into(),
            head: "51cac5a1c0b5455defeec10c8ea344e1ee51fe97".into(),
            gate_run: "e77c4e30-349a-4dc5-844f-8117fe63b12d".into(),
            ..RegateStamp::for_main("620603309547562e3d27bde4433fa39cbd4ae6e5", &[])
        }
    }

    /// THE MEASURED CASE. The red was the main's, not the car's: the lint
    /// fix landed and main moved to 4ba3a93d, and the operator's hand
    /// re-gate on it went green. The dock owes that re-gate itself, on
    /// the first pass after main moves — and, while main stands still,
    /// holds on the red until the bound, then re-gates the same head.
    #[test]
    fn a_red_regate_is_retried_when_main_moves_or_its_bound_passes() {
        let s = top_board();
        let red_at = Some(at("12:01:29"));
        assert_eq!(
            after_red(&s, "failed", &[], Some("4ba3a93d"), red_at, at("15:10:00")),
            AfterRed::Retry { fresh_base: true },
            "main moved since the red: re-gate on the fresh base"
        );
        assert_eq!(
            after_red(&s, "failed", &[], Some(&s.main), red_at, at("12:10:00")),
            AfterRed::Wait {
                more_minutes: Some(22)
            },
            "main unmoved, eight minutes in: wait out the 30-minute bound"
        );
        assert_eq!(
            after_red(&s, "failed", &[], Some(&s.main), red_at, at("12:31:29")),
            AfterRed::Retry { fresh_base: false },
            "thirty minutes and main never moved: re-gate the same head"
        );
        assert_eq!(
            after_red(&s, "failed", &[], None, red_at, at("12:10:00")),
            AfterRed::Wait {
                more_minutes: Some(22)
            },
            "an unreadable main is no move"
        );
        assert_eq!(
            after_red(&s, "failed", &[], Some(&s.main), None, at("15:10:00")),
            AfterRed::Wait { more_minutes: None },
            "a red with no readable time cannot start a bound"
        );
    }

    /// A SECOND RED STOPS THE SAME-HEAD RETRIES, NEVER THE MAIN-MOVE ONE
    /// (the adversarial review of car 5eb1967e, HIGH 1). The measured
    /// incident is a lint regression on MAIN that reddened every dock car
    /// while trains kept departing: a car re-gated on 62060330 and again
    /// on the next main goes red twice, and garaging it for good would
    /// strand it past the very fix that lands next. So a garaged car
    /// still gets one fresh-base re-gate per main move; what the garage
    /// stops is the bound's retry at a head already judged twice. A
    /// `lost` or `refused` run was never judged, so it never garages.
    #[test]
    fn a_second_red_garages_the_head_but_a_main_move_still_retries() {
        let retried = RegateStamp {
            reds: 1,
            ..top_board()
        };
        let red_at = Some(at("12:01:29"));
        assert_eq!(
            after_red(
                &retried,
                "failed",
                &[],
                Some(&retried.main),
                red_at,
                at("12:10:00"),
            ),
            AfterRed::Garage,
            "red twice and main has not moved: nothing more at this head"
        );
        assert_eq!(
            after_red(
                &retried,
                "failed",
                &[],
                Some(&retried.main),
                red_at,
                at("15:10:00"),
            ),
            AfterRed::Garage,
            "the bound does not re-gate a head judged red twice"
        );
        assert_eq!(
            after_red(
                &retried,
                "failed",
                &[],
                Some("4ba3a93d"),
                red_at,
                at("15:10:00"),
            ),
            AfterRed::Retry { fresh_base: true },
            "main moved: the fix to main may be what it was waiting for"
        );
        for unjudged in ["lost", "refused"] {
            assert_eq!(
                after_red(
                    &retried,
                    unjudged,
                    &[],
                    Some(&retried.main),
                    red_at,
                    at("12:10:00"),
                ),
                AfterRed::Wait {
                    more_minutes: Some(22)
                },
                "{unjudged} is no judgement of the car"
            );
        }
    }

    // ---- the same check twice in a row returns the build (8f3d731a) -----

    /// THE MEASURED CASE (backlog 8f3d731a). Car aab5f34e went green at
    /// 21:13Z on 2026-11-17, and every dock re-gate after a replay onto a
    /// newer main failed `test` on the same pin: 3237b597, 33f1a846,
    /// 3ab67062 and six more, about three hours of gate time. Each main move was
    /// "one more fresh base", because the garage stopped only the
    /// same-head retry. A retry whose red names a check the red before it
    /// named is RETURNED — before the main-move retry is asked, so no
    /// later main re-gates it — whether it was a fresh base or the same
    /// head again.
    #[test]
    fn the_same_check_red_twice_in_a_row_returns_the_car_even_when_main_moves() {
        let checks = vec!["test".to_string()];
        let retried = RegateStamp {
            reds: 1,
            prior_failed: checks.clone(),
            ..top_board()
        };
        let red_at = Some(at("12:01:29"));
        for (main, at_now) in [
            (Some("4ba3a93d"), at("15:10:00")),
            (Some(retried.main.as_str()), at("12:10:00")),
            (None, at("12:10:00")),
        ] {
            assert_eq!(
                after_red(&retried, "failed", &checks, main, red_at, at_now),
                AfterRed::Return {
                    checks: checks.clone()
                },
                "main {main:?}: the same check twice is the car's to repair"
            );
        }
        // Only the checks BOTH reds named are the repeat.
        let wider = vec!["clippy".to_string(), "test".to_string()];
        assert_eq!(
            after_red(
                &retried,
                "failed",
                &wider,
                Some("4ba3a93d"),
                red_at,
                at("15:10:00")
            ),
            AfterRed::Return {
                checks: vec!["test".into()]
            }
        );
    }

    /// What is NOT a repeat keeps the garage's terms: a red on another
    /// check, a first red (nothing before it), a red naming no check, a
    /// retry recorded before 8f3d731a carried the checks, and an unjudged
    /// verdict, which judged nothing about the car.
    #[test]
    fn a_red_on_another_check_or_none_is_not_a_return() {
        let retried = RegateStamp {
            reds: 1,
            prior_failed: vec!["test".into()],
            ..top_board()
        };
        let red_at = Some(at("12:01:29"));
        let moved = |s: &RegateStamp, verdict: &str, checks: &[String]| {
            after_red(s, verdict, checks, Some("4ba3a93d"), red_at, at("15:10:00"))
        };
        let fresh = AfterRed::Retry { fresh_base: true };
        assert_eq!(moved(&retried, "failed", &["clippy".into()]), fresh);
        assert_eq!(moved(&retried, "failed", &[]), fresh, "no check named");
        let first = RegateStamp {
            reds: 0,
            ..retried.clone()
        };
        assert_eq!(moved(&first, "failed", &["test".into()]), fresh);
        let unrecorded = RegateStamp {
            prior_failed: vec![],
            ..retried.clone()
        };
        assert_eq!(moved(&unrecorded, "failed", &["test".into()]), fresh);
        for unjudged in ["lost", "refused"] {
            assert_eq!(moved(&retried, unjudged, &["test".into()]), fresh);
        }
    }

    /// Every retry carries the checks of the red it retries, so the next
    /// red can be compared with it — a fresh-base launch too, which
    /// carries no flake relation (its head is new, and `marks` stays
    /// silent), but must still name what the red before it failed.
    #[test]
    fn a_fresh_base_retry_records_the_checks_it_retries_without_a_flake_relation() {
        let fresh = RegateStamp {
            reds: 1,
            prior_failed: vec!["test".into()],
            ..top_board()
        };
        let carried = json!({"metadata": {BASE_REGATE: fresh.to_value(at("12:40:00"))}});
        assert_eq!(RegateStamp::of(&carried), Some(fresh.clone()));
        let m = marks(&json!({}), "car-1", &fresh);
        assert!(m.get(boss_jobs::flake::REGATE_OF).is_none(), "{m}");
        assert!(m.get(boss_jobs::flake::PRIOR_FAILED).is_none(), "{m}");
    }

    /// LOW 5 of the same review: the receipt's verdict is the specific
    /// record and wins over the packet's word, exactly as `flake::prior`
    /// reads it — every run recorded before ff5b9634 says `failed` for a
    /// gate that refused before any check ran.
    #[test]
    fn the_receipts_verdict_wins_over_the_packets_word() {
        let run = |receipt: Value| {
            json!({"steps": [{"spec_slug": "record-verdict", "status": "completed",
                "metadata": {"verdict": "failed", "receipt": receipt.to_string()}}]})
        };
        let refused = run(json!({"verdict": "refused", "refused_because": "disk floor"}));
        assert_eq!(judged_verdict("failed", Some(&refused)), "refused");
        let failed = run(json!({"verdict": "failed", "checks": []}));
        assert_eq!(judged_verdict("failed", Some(&failed)), "failed");
        assert_eq!(judged_verdict("lost", None), "lost", "no receipt: the word");
        let prose = json!({"steps": [{"spec_slug": "record-verdict",
            "metadata": {"verdict": "lost", "receipt": "runner died"}}]});
        assert_eq!(judged_verdict("lost", Some(&prose)), "lost");
    }

    /// MEDIUM 4 of the same review: a same-head retry is exactly the
    /// re-gate `flake.rs` tallies — a red, then the same head gated again
    /// — so its gate-run carries the relation (`flake::regate_patch`),
    /// and a green there is counted as the flake it is. A fresh-base
    /// launch carries none: its head is new.
    #[test]
    fn a_same_head_retry_carries_the_flake_relation_and_a_fresh_launch_none() {
        let car = json!({"metadata": {"summary": "the top board"}});
        let first = marks(&car, "car-1", &top_board());
        for k in [
            boss_jobs::flake::REGATE_OF,
            boss_jobs::flake::PRIOR_FAILED,
            boss_jobs::flake::REGATE_HEAD,
        ] {
            assert!(first.get(k).is_none(), "{k}: {first}");
        }
        let retry = RegateStamp {
            gate_run: String::new(),
            regate_of: "e77c4e30-349a-4dc5-844f-8117fe63b12d".into(),
            prior_failed: vec!["test".into()],
            ..top_board()
        };
        let m = marks(&car, "car-1", &retry);
        assert_eq!(m[boss_jobs::flake::REGATE_OF], retry.regate_of);
        assert_eq!(m[boss_jobs::flake::PRIOR_FAILED], json!(["test"]));
        assert_eq!(m[boss_jobs::flake::REGATE_HEAD], retry.head);
        assert_eq!(
            m[car::PARK_SUMMARY],
            "the top board",
            "the park intent still rides"
        );
        // And it survives a launch that could not be filed: the stamp
        // round-trips it, so the next pass files the same relation.
        let at = at("12:40:00");
        let carried = json!({"metadata": {BASE_REGATE: retry.to_value(at)}});
        assert_eq!(RegateStamp::of(&carried), Some(retry));
    }

    /// The red names the checks the gate-run's own receipt named, and its
    /// time is the gate-run's `closed_at` — e77c4e30's, verbatim in shape.
    #[test]
    fn a_red_names_the_checks_its_receipt_named() {
        let receipt = json!({
            "verdict": "failed",
            "head": "51cac5a1c0b5455defeec10c8ea344e1ee51fe97",
            "checks": [
                {"name": "clippy", "result": "pass"},
                {"name": "test", "result": "fail"},
                {"name": "web-suite (unit+build+mocked)", "result": "fail"},
                {"name": "fmt", "result": "pass"},
            ],
        });
        let run = json!({
            "id": "e77c4e30-349a-4dc5-844f-8117fe63b12d",
            "metadata": {"closed_at": "2026-09-27T12:01:29.746895407+00:00", "outcome": "failed"},
            "steps": [{"spec_slug": "record-verdict", "status": "completed",
                       "metadata": {"verdict": "failed", "receipt": receipt.to_string()}}],
        });
        let s = top_board();
        let red = red_of(&s, "failed", Some(&run));
        assert_eq!(red.gate_run, s.gate_run);
        assert_eq!(red.head, s.head);
        assert_eq!(red.main, s.main);
        assert_eq!(red.verdict, "failed");
        assert_eq!(red.checks, vec!["test", "web-suite (unit+build+mocked)"]);
        assert!(!red.garaged);
        assert_eq!(
            red_closed_at(&run).map(|t| t.timestamp()),
            Some(at("12:01:29").timestamp())
        );
        let unread = red_of(&s, "lost", None);
        assert!(unread.checks.is_empty() && unread.gate_run == s.gate_run);
    }

    /// The red rides the stamp the dock already writes — nothing else it
    /// said is lost, above all its launch time — and comes
    /// off, with the count, once the receipt vouches for the head again.
    #[test]
    fn the_red_rides_the_stamp_and_comes_off_when_the_receipt_vouches_again() {
        let launched = at("11:50:05");
        let s = RegateStamp {
            reds: 1,
            ..top_board()
        };
        let car = json!({"metadata": {BASE_REGATE: s.to_value(launched)}});
        assert_eq!(RegateStamp::of(&car).map(|s| s.reds), Some(1));
        let red = red_of(&s, "failed", None);
        let with_red = red_stamp(&car, &red).expect("a stamped car carries a red");
        assert_eq!(with_red["at"], s.to_value(launched)["at"]);
        let carried = json!({"metadata": {BASE_REGATE: with_red}});
        assert_eq!(
            boss_jobs::dock_red::regate_red(&carried["metadata"]),
            Some(red)
        );
        assert_eq!(
            red_stamp(&json!({"metadata": {}}), &red_of(&s, "failed", None)),
            None
        );
        let cleared = cleared_stamp(&carried).expect("a red is cleared");
        assert!(cleared.get(boss_jobs::dock_red::RED).is_none(), "{cleared}");
        assert_eq!(cleared["reds"], 0);
        assert_eq!(cleared["gate_run"], s.gate_run);
        let clean = json!({"metadata": {BASE_REGATE: top_board().to_value(launched)}});
        assert_eq!(cleared_stamp(&clean), None, "nothing to clear, no write");
        assert_eq!(cleared_stamp(&json!({"metadata": {}})), None);
    }

    /// N1 of the round-2 re-review of car 5eb1967e: a garaged car whose
    /// fresh-base retry finds every gate bay full gets a busy hold that
    /// writes no stamp — and it is STILL garaged, still a car only a
    /// person frees. Read off the car's own red when the hold writes
    /// none; the stamp a hold does write wins, because it is this pass's.
    #[test]
    fn a_hold_with_no_stamp_is_garaged_by_the_cars_own_red() {
        let red = |garaged: bool| {
            json!({"metadata": {BASE_REGATE: {"main": "m", "head": "h",
                boss_jobs::dock_red::RED: boss_jobs::dock_red::RegateRed {
                    gate_run: "gr-red".into(),
                    verdict: "failed".into(),
                    garaged,
                    ..Default::default()
                }.to_value()}}})
        };
        assert!(
            hold_garaged(None, None, &red(true)),
            "busy, and still garaged"
        );
        assert!(
            !hold_garaged(None, None, &red(false)),
            "a red still retrying"
        );
        assert!(!hold_garaged(None, None, &json!({"metadata": {}})));
        let written_clean = json!({"main": "m2", "head": "h2", "gate_run": "g2"});
        assert!(
            !hold_garaged(Some(&written_clean), None, &red(true)),
            "a pass that launched a fresh re-gate wrote a stamp with no red"
        );
        let written_garaged = red(true)["metadata"][BASE_REGATE].clone();
        assert!(hold_garaged(
            Some(&written_garaged),
            None,
            &json!({"metadata": {}})
        ));
    }

    /// L1 of the round-3 review of car 5eb1967e (backlog f8383a38): on the
    /// pass after a re-park the car's receipt vouches for its head again,
    /// so the pass CLEARS the red — and a busy base hold that same pass
    /// writes no stamp of its own. Read off the pre-clear snapshot, the
    /// car drew GARAGED for one pass on a red that pass was taking off,
    /// and a window of nothing else refused as needs-human for it.
    #[test]
    fn a_hold_on_the_pass_that_clears_the_red_is_not_garaged() {
        let garaged_car = json!({"metadata": {BASE_REGATE: {"main": "m", "head": "h",
            "reds": 1,
            boss_jobs::dock_red::RED: boss_jobs::dock_red::RegateRed {
                gate_run: "gr-red".into(),
                verdict: "failed".into(),
                garaged: true,
                ..Default::default()
            }.to_value()}}});
        let cleared = cleared_stamp(&garaged_car).expect("the red comes off");
        assert!(
            !hold_garaged(None, Some(&cleared), &garaged_car),
            "the red this pass clears is not the car's any more"
        );
        assert!(
            hold_garaged(None, None, &garaged_car),
            "control: the same car, nothing cleared, is still garaged"
        );
    }

    /// L2 of the same review: whether a red retry holds the car GARAGED is
    /// the car's own recorded red, never `reds > 0` — a first retry of a
    /// LOST red carries the one judged red before it, and was marked
    /// garaged without earning it when its relaunch failed.
    #[test]
    fn garaged_is_read_off_the_cars_red_not_its_red_count() {
        let car = |garaged: Option<bool>| {
            let mut stamp = json!({"main": "m", "head": "h", "reds": 1});
            if let Some(garaged) = garaged {
                stamp[boss_jobs::dock_red::RED] = boss_jobs::dock_red::RegateRed {
                    gate_run: "gr-red".into(),
                    verdict: "lost".into(),
                    garaged,
                    ..Default::default()
                }
                .to_value();
            }
            json!({"metadata": {BASE_REGATE: stamp}})
        };
        assert!(!car_garaged(&car(None)), "one judged red, none standing");
        assert!(!car_garaged(&car(Some(false))), "a red still retrying");
        assert!(car_garaged(&car(Some(true))), "a red the dock garaged");
        assert!(!car_garaged(&json!({})));
    }

    /// A retry owed but not launched says so, beside the red it answers.
    #[test]
    fn an_unlaunched_retry_says_why_beside_its_red() {
        let red = red_of(&top_board(), "failed", None);
        let line = retry_unlaunched_reason(&red, "4ba3a93d5555", "no gate runner manifest");
        for want in [
            "e77c4e30",
            "4ba3a93d",
            "could not launch",
            "no gate runner manifest",
        ] {
            assert!(line.contains(want), "{want}: {line}");
        }
    }

    /// A refused replay stamps no head, so it is never mistaken for a
    /// pending re-gate.
    #[test]
    fn a_refused_replay_is_not_pending() {
        let s = RegateStamp {
            refused: "conflict in apps/web/src/it/yard/MapPage.svelte".into(),
            ..RegateStamp::for_main("a9028721", &[])
        };
        let at: DateTime<Utc> = "2026-09-24T17:20:00Z".parse().unwrap();
        let car = json!({"metadata": {BASE_REGATE: s.to_value(at)}});
        assert_eq!(pending(&car, ""), None);
    }

    #[test]
    fn a_pending_regate_reads_its_gate_run() {
        let unfiled = RegateStamp {
            head: "h".into(),
            ..RegateStamp::for_main("m", &[])
        };
        assert_eq!(in_flight(&unfiled, None, false), InFlight::FileGate);
        let filed = RegateStamp {
            gate_run: "run-1".into(),
            ..unfiled
        };
        assert_eq!(in_flight(&filed, None, true), InFlight::Queued);
        assert_eq!(in_flight(&filed, None, false), InFlight::Running);
        let queued = in_flight_reason("car-1234567", &filed, &InFlight::Queued);
        assert!(
            queued.contains("gate line") && queued.contains("run-1"),
            "{queued}"
        );
        for in_line in [true, false] {
            assert_eq!(
                in_flight(&filed, Some("green"), in_line),
                InFlight::GreenNotCopied
            );
        }
        assert_eq!(
            in_flight(&filed, Some("failed"), false),
            InFlight::Failed("failed".into())
        );
        assert_eq!(
            in_flight(&filed, Some("lost"), true),
            InFlight::Failed("lost".into())
        );
    }

    /// The gate-run a dock re-gate files carries a park intent the
    /// auto-park handler reads (`park_summary` is the key its refresh
    /// keys on), in the car's own words, and nothing else of the
    /// builder's.
    #[test]
    fn the_regate_carries_the_cars_own_summary_as_its_park_intent() {
        let car = json!({"metadata": {"summary": "the phone strip", "branch": "feat/x"}});
        let on = |main: &str| RegateStamp::for_main(main, &[]);
        let m = marks(&car, "car-1", &on("a9028721"));
        assert_eq!(m[car::PARK_SUMMARY], "the phone strip");
        assert_eq!(m[DOCK_REGATE]["car"], "car-1");
        assert_eq!(m[DOCK_REGATE]["main"], "a9028721");
        for k in [
            car::PARK_TEST,
            car::PARK_VERIFIED,
            car::PARK_EXCLUDES,
            car::PARK_BACKLOG_ITEM,
            car::PARK_PROBE,
        ] {
            assert!(m.get(k).is_none(), "{k} is the builder's to state");
        }
        let rebuilt = json!({"metadata": {"summary": "old", "regate_summary": "rebuilt"}});
        assert_eq!(marks(&rebuilt, "c", &on("m"))[car::PARK_SUMMARY], "rebuilt");
        assert!(
            !marks(&json!({}), "c", &on("m"))[car::PARK_SUMMARY]
                .as_str()
                .unwrap_or_default()
                .is_empty(),
            "a car with no summary still gets an intent the handler reads"
        );
    }

    // ---- the one trigger left: a red train owes a re-gate (96f02540) ----

    /// A red reaches a car through the same path or the same unit on
    /// either side — and, unlike main's move, a failing TEST in the car's
    /// crate reaches it, because that is where a change to the crate shows.
    #[test]
    fn a_red_owes_a_regate_only_to_the_cars_its_failure_reaches() {
        let car = paths(&["crates/core/boss-jobs/src/yard.rs"]);
        assert_eq!(
            owed_by(
                &car,
                &paths(&["crates/core/boss-jobs/tests/yard_status_http.rs"])
            ),
            Some(paths(&["crates/core/boss-jobs/tests/yard_status_http.rs"])),
            "a failing test in the car's crate reaches the car"
        );
        assert_eq!(
            owed_by(
                &car,
                &paths(&["crates/orchestrators/boss-cli/src/train/conductor.rs"])
            ),
            None,
            "a red in another crate owes this car nothing"
        );
        let web = paths(&["apps/web/src/it/yard/phone-strip.ts"]);
        assert_eq!(
            owed_by(&web, &paths(&["apps/web/src/it/yard/regions.test.ts"])),
            Some(paths(&["apps/web/src/it/yard/regions.test.ts"])),
            "the web unit is the directory"
        );
        assert_eq!(
            owed_by(
                &web,
                &paths(&["apps/web/tests/mocked/it-map.mocked.spec.ts"])
            ),
            None
        );
        assert_eq!(
            owed_by(&car, &[]),
            Some(vec![]),
            "a red that named no path owes every car it released one — the old behaviour"
        );
        assert_eq!(
            owed_by(&[], &paths(&["crates/core/boss-jobs/src/yard.rs"])),
            Some(vec![]),
            "a car whose files could not be read is owed one too"
        );
    }

    /// The marker is read off the car, and paid only by a FILED re-gate —
    /// never by a refused replay or a gate that could not be filed, which
    /// still owe the car its re-gate.
    #[test]
    fn an_owed_regate_is_paid_by_a_filed_gate_and_nothing_else() {
        let now = at("02:50:00");
        let owed = json!({"metadata": {
            REGATE_OWED: owed_stamp("t-766", &paths(&["crates/x/y/z.rs"]), &[], now)
        }});
        assert!(owes_regate(&owed));
        assert!(!owes_regate(&json!({"metadata": {}})));
        assert!(!owes_regate(&json!({"metadata": {REGATE_OWED: null}})));
        let filed = RegateStamp {
            head: "cafef00d".into(),
            gate_run: "run-1".into(),
            ..RegateStamp::for_main("m", &[])
        };
        assert_eq!(owed_paid(&owed, &filed.to_value(now)), Some(Value::Null));
        let unfiled = RegateStamp {
            head: "cafef00d".into(),
            ..RegateStamp::for_main("m", &[])
        };
        assert_eq!(owed_paid(&owed, &unfiled.to_value(now)), None);
        assert_eq!(
            owed_paid(&json!({"metadata": {}}), &filed.to_value(now)),
            None,
            "a car that owed nothing writes nothing"
        );
        let stamp = owed_stamp("t-766", &[], &[], now);
        assert_eq!(stamp["train"], "t-766");
        assert_eq!(stamp["at"], now.to_rfc3339());
    }

    /// A launch is dated by the stamp it wrote (`at`) — the time a red
    /// with no readable `closed_at` bounds its retry from.
    #[test]
    fn a_launch_is_dated_by_its_stamp() {
        let at: DateTime<Utc> = "2026-09-25T19:35:00Z".parse().unwrap();
        let s = RegateStamp {
            head: "cafef00d".into(),
            gate_run: "run-1".into(),
            ..RegateStamp::for_main("22c1a876", &[])
        };
        let car = json!({"metadata": {BASE_REGATE: s.to_value(at)}});
        assert_eq!(launched_at(&car), Some(at));
        assert_eq!(
            launched_at(&json!({"metadata": {BASE_REGATE: {"main": "m", "at": "yesterday"}}})),
            None
        );
        assert_eq!(launched_at(&json!({"metadata": {}})), None);
    }

    /// The two car-shaped refusals `rebase_onto_main` builds hold the car;
    /// anything else is a failure of the means and boards it.
    #[test]
    fn a_replay_refusal_is_told_from_a_failure() {
        let conflict = anyhow!(
            "boss gate --rebase: REFUSED — replaying abcd1234 onto origin/main@a9028721 hit a \
             conflict in: apps/web/src/it/yard/MapPage.svelte. Nothing was pushed"
        );
        assert!(replay_refused(&conflict));
        let landed = anyhow!(
            "boss gate --rebase: REFUSED — feat/x is already landed: every commit it carries"
        );
        assert!(replay_refused(&landed));
        for failure in [
            anyhow!("boss gate --rebase: the rebase was NOT applied — feat/x on the forge"),
            anyhow!("fetching main and the branch: fatal: could not read Username"),
        ] {
            assert!(!replay_refused(&failure), "{failure}");
        }
    }

    /// Every reason names what an operator acts on: the gate-run, the
    /// heads, and the paths.
    #[test]
    fn the_reasons_name_the_run_the_heads_and_the_paths() {
        let s = RegateStamp {
            base: "bb6f4f18bbbb".into(),
            head: "cafef00d1234".into(),
            gate_run: "0badc0de5678".into(),
            ..RegateStamp::for_main(
                "a9028721aaaa",
                &touched_by_main(&paths(CAR_G), &paths(MAIN_AFTER_F)),
            )
        };
        let line = launched_reason(&s);
        for want in [
            "bb6f4f18",
            "a9028721",
            "cafef00d",
            "0badc0de",
            "MapPage.svelte",
            "(+2 more)",
        ] {
            assert!(line.contains(want), "{want}: {line}");
        }
        let red = in_flight_reason("car-1234567", &s, &InFlight::Failed("failed".into()));
        assert!(
            red.contains("went failed") && red.contains("--park-"),
            "{red}"
        );
        let green = in_flight_reason("car-1234567", &s, &InFlight::GreenNotCopied);
        assert!(green.contains("boss rerail car-1234 --finish"), "{green}");
        let refused = refused_reason(
            "car-1234567",
            &RegateStamp {
                refused: "conflict in MapPage.svelte".into(),
                ..s
            },
        );
        assert!(
            refused.contains("conflict in MapPage.svelte") && refused.contains("boss rerail"),
            "{refused}"
        );
    }

    /// The reader, against a real clone: a car cut before main moved is
    /// read with both file lists from its base; a car on current main is
    /// current.
    #[test]
    fn the_base_is_read_from_the_clone() {
        let (_g, clone) = super::super::test_support::clone_fixture("dock-regate");
        let c = clone.to_str().expect("utf8");
        let git = |args: &[&str]| super::super::test_support::git_ok(&clone, args);
        let base = super::super::test_support::rev(&clone, "main");
        // The car: its own file, cut from main.
        git(&["checkout", "-q", "-b", "feat/car"]);
        std::fs::create_dir_all(clone.join("apps/web/src/it/yard")).expect("mkdir");
        std::fs::write(clone.join("apps/web/src/it/yard/phone-strip.ts"), "car").expect("w");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "car"]);
        let car_head = super::super::test_support::rev(&clone, "feat/car");
        git(&["checkout", "-q", "main"]);
        // Current: main is still its base.
        git(&["fetch", "-q", "origin"]);
        assert_eq!(read_base(c, &car_head).expect("reads"), None);
        // Main moves beside it.
        std::fs::create_dir_all(clone.join("apps/web/src/it/yard")).expect("mkdir");
        std::fs::write(clone.join("apps/web/src/it/yard/regions.ts"), "main").expect("w");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "car F lands"]);
        git(&["push", "-q", "origin", "main"]);
        git(&["fetch", "-q", "origin"]);
        let r = read_base(c, &car_head)
            .expect("reads")
            .expect("behind main now");
        assert_eq!(r.base, base);
        assert_eq!(r.main, super::super::test_support::rev(&clone, "main"));
        assert_eq!(r.car_files, paths(&["apps/web/src/it/yard/phone-strip.ts"]));
        assert_eq!(r.main_files, paths(&["apps/web/src/it/yard/regions.ts"]));
        assert!(matches!(
            judge(Some(&r), None),
            DockBase::Touched { launch: true, .. }
        ));
        // An unreadable head is an error the caller boards through.
        assert!(read_base(c, "0000000000000000000000000000000000000000").is_err());
    }

    // -- a car gated on an old gate is gate-stale (backlog 028ddab6) -------

    /// `git log -1 --format=%H --name-only` prints the sha, a blank line,
    /// and the gate inputs that commit moved; no output is a main that has
    /// never changed one.
    #[test]
    fn main_s_newest_gate_change_is_read_with_the_files_it_moved() {
        assert_eq!(
            parse_gate_change("791874d3b\n\ninfra/gate.sh\ninfra/lint/web-unit.sh\n"),
            Some(GateChange {
                commit: "791874d3b".into(),
                files: paths(&["infra/gate.sh", "infra/lint/web-unit.sh"]),
            })
        );
        assert_eq!(parse_gate_change(""), None);
        assert_eq!(parse_gate_change("\n\n"), None);
    }

    /// A gate-stale car is held on the gate inputs main moved, whatever
    /// its own files — car 3b227d91 changed ci.yml, which no rule of
    /// `touched_by_main` reaches from infra/gate.sh — and the bound is the
    /// dock's one: at most one re-gate per main move.
    #[test]
    fn a_gate_stale_car_is_touched_by_the_gate_change_and_bounded_per_main() {
        let gate = GateChange {
            commit: "791874d3b".into(),
            files: paths(&["infra/gate.sh"]),
        };
        let r = BaseReading {
            main: "m2".into(),
            base: "946d8446".into(),
            car_files: paths(&[".forgejo/workflows/ci.yml"]),
            main_files: paths(&["infra/gate.sh", "docs/x.md"]),
        };
        assert_eq!(
            judge(Some(&r), None),
            DockBase::Untouched { main_changed: 2 },
            "control: the file rule alone boards it"
        );
        assert_eq!(
            judge_gate_stale(Some(&r), None, &gate),
            DockBase::Touched {
                touched: paths(&["infra/gate.sh"]),
                launch: true,
            }
        );
        let spent = RegateStamp::for_main("m2", &[]);
        assert!(matches!(
            judge_gate_stale(Some(&r), Some(&spent), &gate),
            DockBase::Touched { launch: false, .. }
        ));
        let reason = gate_stale_reason(&gate, &r.base, "waiting for a gate slot");
        for want in [
            "GATE-STALE",
            "946d8446",
            "infra/gate.sh",
            "791874d3",
            "slot",
        ] {
            assert!(reason.contains(want), "{want} in {reason}");
        }
    }

    // -- a lint-only gate change is classed, not re-gated in full (backlog
    //    b245c9e7, design 7c4024d8) -----------------------------------------

    fn input(path: &str, kind: GateInputKind) -> GateInput {
        GateInput {
            path: path.into(),
            kind,
        }
    }

    /// The class follows the shapes: comment lines and a lint main dropped
    /// change nothing a gate runs; lints a bare tree can run are lint-only
    /// unless the car's own diff reads them; gate.sh code, a consist-skip
    /// lint, lib/, the runner and an unclassed file each force the full
    /// re-gate and are named.
    #[test]
    fn gate_input_changes_are_classed_from_their_shapes() {
        use GateInputKind::*;
        assert_eq!(classify_gate_inputs(&[], false), GateInputs::Unchanged);
        assert_eq!(
            classify_gate_inputs(&[input("infra/gate.sh", GateShComments)], false),
            GateInputs::Unchanged
        );
        assert_eq!(
            classify_gate_inputs(&[input("infra/lint/gone.sh", LintGone)], false),
            GateInputs::Unchanged,
            "a lint main no longer holds runs nowhere"
        );
        let lint = || {
            input(
                "infra/lint/a.sh",
                Lint {
                    consist_skip: false,
                },
            )
        };
        assert_eq!(
            classify_gate_inputs(&[input("infra/gate.sh", GateShComments), lint()], false),
            GateInputs::LintOnly {
                lints: paths(&["infra/lint/a.sh"])
            }
        );
        assert!(
            matches!(
                classify_gate_inputs(&[lint()], true),
                GateInputs::Full { .. }
            ),
            "a car whose diff reads the lints keeps the full re-gate"
        );
        for (path, kind) in [
            ("infra/gate.sh", GateShCode),
            ("infra/lint/live.sh", Lint { consist_skip: true }),
            ("infra/lint/lib/scanned.sh", LintLib),
            ("infra/gate-runner/run.sh", Runner),
            ("infra/lint/README.md", Other),
        ] {
            let got = classify_gate_inputs(&[lint(), input(path, kind)], false);
            assert!(
                matches!(got, GateInputs::Full { ref because } if because.contains(path)),
                "{path}: {got:?}"
            );
        }
    }

    /// Q3 as decided: blank and whole-line comment lines outside a heredoc
    /// body are not something a shell runs; a `#` line inside a heredoc,
    /// a trailing comment and a changed word of code all are.
    #[test]
    fn a_shell_scripts_effective_lines_skip_comments_and_blanks_but_keep_heredoc_bodies() {
        let before = "#!/usr/bin/env bash\n# the gate\nset -eu\n\nrun_checks # inline\ncat <<'EOF'\n# inside a heredoc\nbody\nEOF\n";
        let after = "#!/usr/bin/env bash\n# the gate, reworded\n\n   # a new comment\nset -eu\nrun_checks # inline\ncat <<'EOF'\n# inside a heredoc\nbody\nEOF\n";
        assert!(comment_only_change(before, after));
        assert!(
            !comment_only_change(before, before),
            "no change is not a comment-only change"
        );
        let heredoc = after.replace("# inside a heredoc", "# inside a heredoc, edited");
        assert!(
            !comment_only_change(after, &heredoc),
            "a # line inside a heredoc body is content"
        );
        let trailing = after.replace("run_checks # inline", "run_checks # inline, reworded");
        assert!(
            !comment_only_change(after, &trailing),
            "a trailing comment is not a whole-line comment"
        );
        let code = after.replace("set -eu", "set -euo pipefail");
        assert!(!comment_only_change(after, &code));
        let tabbed = "cat <<-END\n\tbody\n\tEND\n# after\n";
        assert_eq!(
            effective_shell_lines(tabbed),
            vec!["cat <<-END", "\tbody", "\tEND"],
            "<<- strips leading tabs from the terminator"
        );
        assert_eq!(
            effective_shell_lines("x=$(cat <<<\"$y\")\n# c\n"),
            vec!["x=$(cat <<<\"$y\")"],
            "a here-string opens no heredoc"
        );
    }

    /// gate.sh's `header_declarations`: the header is the comment lines
    /// before the first line of code, shebang skipped, blank lines passed.
    #[test]
    fn a_lint_declares_consist_skip_only_in_its_header() {
        assert!(declares_consist_skip(
            "#!/usr/bin/env bash\n# consist: skip — psql against a live database\nexit 0\n"
        ));
        assert!(declares_consist_skip(
            "#!/usr/bin/env bash\n\n# a lint\n# consist: skip — needs the workspace built\nset -eu\n"
        ));
        assert!(!declares_consist_skip(
            "#!/usr/bin/env bash\nset -eu\n# consist: skip — below the first line of code, so prose\n"
        ));
        assert!(!declares_consist_skip(
            "#!/usr/bin/env bash\n# a plain lint\nexit 0\n"
        ));
        assert!(!declares_consist_skip(""));
    }

    #[test]
    fn a_car_reads_the_lints_when_its_diff_is_scoped_to_a_lint_reading_crate() {
        for f in [
            "crates/core/boss-testing/tests/a_pin.rs",
            "crates/orchestrators/boss-cli/src/train/conductor.rs",
            "infra/gate.sh",
            "infra/lint/a-new-lint.sh",
            ".forgejo/workflows/ci.yml",
        ] {
            assert!(car_reads_lints(&paths(&[f])), "{f}");
        }
        for f in [
            "docs/x.md",
            "crates/modules/boss-people/src/lib.rs",
            "infra/forge/postgres-rollout.py",
            "infra/platform/workflows/x.toml",
            "apps/web/src/it/yard/regions.ts",
            "crates/core/boss-testing-client/src/lib.rs",
        ] {
            assert!(!car_reads_lints(&paths(&[f])), "{f}");
        }
        assert!(!car_reads_lints(&[]));
        // The two sed shapes the mirror reads, and nothing looser.
        assert!(sed_shape_matches(r"^infra/gate\.sh$", "infra/gate.sh"));
        assert!(!sed_shape_matches(r"^infra/gate\.sh$", "infra/gateXsh"));
        assert!(!sed_shape_matches(r"^infra/gate\.sh$", "infra/gate.sh.bak"));
        assert!(sed_shape_matches(r"^infra/lint/.*", "infra/lint/lib/x.sh"));
        assert!(!sed_shape_matches(
            r"^infra/lint/.*",
            "docs/infra/lint/x.sh"
        ));
    }

    /// CLAUDE.md §9a: `LINT_READER_SHAPES` mirrors the `path_shapes` rules
    /// of infra/gate.sh that name boss-cli or boss-testing, because the
    /// dock cannot run that script. Read gate.sh's own function and hold
    /// the two equal, naming the rule that drifted.
    #[test]
    fn path_shapes_names_the_lint_readers_this_mirror_does() {
        let gate = std::fs::read_to_string(boss_testing::repo_root().join("infra/gate.sh"))
            .expect("infra/gate.sh");
        let body = gate
            .split("\npath_shapes() {")
            .nth(1)
            .expect("path_shapes() in gate.sh")
            .split("\n}")
            .next()
            .expect("its body");
        let mut named: Vec<(String, String)> = Vec::new();
        let mut crate_rule = false;
        for raw in body.lines() {
            let line = raw.trim().trim_end_matches('\\').trim();
            let Some(rule) = line
                .strip_prefix("sed -n -e 's|")
                .or_else(|| line.strip_prefix("-e 's|"))
            else {
                continue;
            };
            let Some(rule) = rule.strip_suffix("|p'") else {
                continue;
            };
            let (pattern, crates) = rule.split_once('|').expect("pattern|crates");
            if pattern == r"^crates/[^/]*/\([^/]*\)/.*" && crates == r"\1" {
                crate_rule = true;
                continue;
            }
            if crates.split(' ').any(|c| LINT_READERS.contains(&c)) {
                named.push((pattern.to_string(), crates.to_string()));
            }
        }
        assert!(
            crate_rule,
            "gate.sh path_shapes no longer maps crates/<tier>/<name>/ to the crate itself; \
             car_reads_lints reads that shape"
        );
        let mirror: Vec<(String, String)> = LINT_READER_SHAPES
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        assert_eq!(
            named, mirror,
            "gate.sh path_shapes and dock_regate::LINT_READER_SHAPES disagree on which rules \
             name a lint reader"
        );
        for (pattern, _) in &mirror {
            let sample = match pattern.as_str() {
                r"^infra/gate\.sh$" => "infra/gate.sh",
                r"^infra/lint/.*" => "infra/lint/any.sh",
                r"^\.forgejo/workflows/ci\.yml$" => ".forgejo/workflows/ci.yml",
                other => panic!(
                    "a new lint-reader rule in gate.sh, {other}: teach car_reads_lints and this \
                     test its sample"
                ),
            };
            assert!(car_reads_lints(&paths(&[sample])), "{sample}");
        }
    }

    #[test]
    fn a_lint_delta_vouches_only_for_its_head_green_on_a_main_holding_the_change() {
        let car = json!({"id": "c", "metadata": {"branch": "feat/x", LINT_DELTA: {
            "head": "h1", "main": "m1", "gate_change": "g1", "verdict": "green",
            "lints": [{"name": "infra/lint/a.sh", "sha256": "s", "exit": 0}],
            "gate_run": "r1", "at": "2026-11-02T12:00:00Z"}}});
        let d = LintDelta::of(&car).expect("a delta");
        assert_eq!(d.lints, paths(&["infra/lint/a.sh"]));
        let classed = paths(&["infra/lint/a.sh"]);
        assert!(d.vouches_for("h1", true, &classed));
        assert!(!d.vouches_for("h2", true, &classed), "another head");
        assert!(
            !d.vouches_for("h1", false, &classed),
            "a main that does not hold the gate change"
        );
        let red = json!({"id": "c", "metadata": {LINT_DELTA: {"head": "h1", "main": "m1", "verdict": "failed"}}});
        assert!(
            !LintDelta::of(&red)
                .expect("a delta")
                .vouches_for("h1", true, &classed),
            "a red delta is a finding about the car"
        );
        assert_eq!(LintDelta::of(&json!({"id": "c", "metadata": {}})), None);
        assert_eq!(
            LintDelta::of(&json!({"id": "c", "metadata": {LINT_DELTA: {"verdict": "green"}}})),
            None,
            "no head, nothing to key on"
        );
    }

    /// Finding 3 of the landed review of car dfe15039 (item 38fc5084): a
    /// delta vouches for a lint-only change only when the lints it RAN
    /// cover the lints the change was classed by, and a gate-run is named.
    /// A delta that ran one lint says nothing about another, and any
    /// writer with the merge authority could put a `lint_delta` on a car,
    /// so the dock checks what it can check.
    #[test]
    fn a_lint_delta_vouches_only_for_the_lints_it_ran() {
        let car = json!({"id": "c", "metadata": {"branch": "feat/x", LINT_DELTA: {
            "head": "h1", "main": "m1", "gate_change": "g1", "verdict": "green",
            "lints": [{"name": "infra/lint/a.sh", "sha256": "s", "exit": 0},
                      {"name": "infra/lint/b.sh", "sha256": "s", "exit": 0}],
            "gate_run": "r1", "at": "2026-11-02T12:00:00Z"}}});
        let d = LintDelta::of(&car).expect("a delta");
        assert!(d.vouches_for("h1", true, &paths(&["infra/lint/a.sh"])));
        assert!(d.vouches_for("h1", true, &paths(&["infra/lint/b.sh", "infra/lint/a.sh"])));
        assert!(
            !d.vouches_for("h1", true, &paths(&["infra/lint/c.sh"])),
            "a lint the delta never ran"
        );
        assert!(
            !d.vouches_for("h1", true, &paths(&["infra/lint/a.sh", "infra/lint/c.sh"])),
            "one of the classed lints the delta never ran"
        );
        let unrun = json!({"id": "c", "metadata": {LINT_DELTA: {
            "head": "h1", "main": "m1", "verdict": "green",
            "lints": [{"name": "infra/lint/a.sh", "sha256": "s", "exit": 0}]}}});
        assert!(
            !LintDelta::of(&unrun).expect("a delta").vouches_for(
                "h1",
                true,
                &paths(&["infra/lint/a.sh"])
            ),
            "a delta naming no gate-run ran nowhere the record can read"
        );
    }

    /// Finding 2 of the same review: porcelain `git diff --name-only`
    /// detects renames, so a gate input MOVED out of infra/gate-runner/
    /// listed only its destination and the car classed `Unchanged`. The
    /// reader says `--no-renames`: a moved file is listed under both its
    /// paths, and so is main's newest gate change.
    #[test]
    fn a_moved_gate_input_is_listed_under_both_its_paths() {
        let (_g, clone) = super::super::test_support::clone_fixture("dock-regate-rename");
        let c = clone.to_str().expect("utf8");
        let git = |args: &[&str]| super::super::test_support::git_ok(&clone, args);
        // The helper lives under the runner at the car's base.
        std::fs::create_dir_all(clone.join("infra/gate-runner")).expect("mkdir");
        boss_testing::write_exec(
            &clone.join("infra/gate-runner/helper.sh"),
            "#!/usr/bin/env bash\necho helper\n",
        );
        git(&["add", "-A"]);
        git(&["commit", "-qm", "the runner's helper"]);
        git(&["push", "-q", "origin", "main"]);
        git(&["checkout", "-q", "-b", "feat/car"]);
        std::fs::create_dir_all(clone.join("docs")).expect("mkdir");
        std::fs::write(clone.join("docs/car.md"), "car").expect("w");
        git(&["add", "-A"]);
        git(&["commit", "-qm", "car"]);
        let car_head = super::super::test_support::rev(&clone, "feat/car");
        git(&["checkout", "-q", "main"]);
        // Main moves the helper out of the runner, byte for byte.
        std::fs::create_dir_all(clone.join("infra/tools")).expect("mkdir");
        git(&["mv", "infra/gate-runner/helper.sh", "infra/tools/helper.sh"]);
        git(&["commit", "-qm", "move the helper"]);
        git(&["push", "-q", "origin", "main"]);
        git(&["fetch", "-q", "origin"]);
        let r = read_base(c, &car_head)
            .expect("reads")
            .expect("behind main now");
        assert_eq!(
            r.main_files,
            paths(&["infra/gate-runner/helper.sh", "infra/tools/helper.sh"]),
            "a moved file is listed under its old path and its new one"
        );
        // The gate change is read under the gate inputs' pathspec, so it
        // names the moved input by its OLD path — the one under
        // infra/gate-runner/ — which is exactly what a rename hid: with
        // rename detection the commit listed only the destination, outside
        // every input, and main read as never having changed one.
        let gate = read_gate_change(c)
            .expect("reads")
            .expect("moving a gate input out of the inputs is a gate change");
        assert_eq!(gate.files, paths(&["infra/gate-runner/helper.sh"]));
    }

    // -- the delta runner (backlog ce60b5c6, design 7c4024d8 Q2) ----------

    /// #1850 (da7f747e5, 2026-11-19 15:21) changed one gate input:
    /// infra/lint/the-controls-are-bounded-verbs.sh. Four parked cars were
    /// re-gated in full for it, 41 minutes each, all green.
    const T1850: &str = "da7f747e5375a6679adeac533c960ee5b4a56ee2";
    const LINT_1850: &str = "infra/lint/the-controls-are-bounded-verbs.sh";
    /// Car 7ea5afe8's head and base when #1850 staled it (base 9d4d70cec).
    const HEAD: &str = "7ea5afe866034e5b82b93ffb7da7b7e6aaaaaaaa";
    const RUN: &str = "a4df64c5-e4cc-451a-b9cb-d9d20ccdb833";

    fn t_at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-19T18:30:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn recorded(v: Value) -> Option<LintDelta> {
        LintDelta::of(&json!({"id": "car", "metadata": {LINT_DELTA: v}}))
    }

    fn pending_for(head: &str, gate_change: &str) -> Option<LintDelta> {
        recorded(pending_delta(
            head,
            T1850,
            gate_change,
            &paths(&[LINT_1850]),
            RUN,
            t_at(),
        ))
    }

    /// The receipt gate.sh writes for `--lints` (gate_sh's own fixture
    /// pins the writer): mode `lints`, the car's head, the main it merged,
    /// and each lint's check and file hash.
    fn delta_receipt(verdict: &str, mode: &str, head: &str, result: &str) -> Value {
        json!({
            "verdict": verdict, "mode": mode, "head": head,
            "lints": {"main": T1850, "merge": "m3rg3",
                      "ran": [{"path": LINT_1850, "sha256": "5ha"}]},
            "checks": [{"name": "the-controls-are-bounded-verbs", "result": result, "seconds": 4}],
        })
    }

    /// THE SCOPED CASE, branch (1) of the dock's decision. No delta yet
    /// for this head and #1850's change: launch one. Launched and silent:
    /// hold, naming the run. Green with a receipt that ran #1850's lint
    /// against this head merged with a main holding the change: the green
    /// `lint_delta` to record, which says which lint ran, its hash, and why.
    #[test]
    fn a_lint_only_car_launches_a_delta_and_a_green_one_is_recorded() {
        let lints = paths(&[LINT_1850]);
        assert_eq!(
            delta_next(None, HEAD, T1850, &lints, None, None, t_at()),
            DeltaNext::Launch
        );
        let pending = pending_for(HEAD, T1850);
        assert_eq!(
            delta_next(pending.as_ref(), HEAD, T1850, &lints, None, None, t_at()),
            DeltaNext::Running {
                gate_run: RUN.to_string()
            }
        );
        let receipt = delta_receipt("green", "lints", HEAD, "pass");
        let DeltaNext::Green(green) = delta_next(
            pending.as_ref(),
            HEAD,
            T1850,
            &lints,
            Some("green"),
            Some(&receipt),
            t_at(),
        ) else {
            panic!("a green delta whose receipt ran the lint is recorded");
        };
        assert_eq!(green["verdict"], "green");
        assert_eq!(green["head"], HEAD);
        assert_eq!(green["main"], T1850, "the main the runner merged");
        assert_eq!(green["gate_change"], T1850);
        assert_eq!(green["gate_run"], RUN);
        assert_eq!(green["lints"][0]["name"], LINT_1850);
        assert_eq!(green["lints"][0]["sha256"], "5ha");
        assert_eq!(green["lints"][0]["result"], "pass");
        assert!(
            green["why"]
                .as_str()
                .unwrap_or_default()
                .contains("ce60b5c6"),
            "{green}"
        );
        // And the recorded green is the delta `base_hold` boards on.
        let d = recorded(green).expect("a delta");
        assert!(d.vouches_for(HEAD, true, &lints));
    }

    /// Branch (3), fail closed: every word but a vouching green re-gates
    /// in full, and the delta records that word so the dock does not
    /// launch it again for this head and change. A green whose receipt is
    /// not a delta's, is another head's, or did not pass the lint vouches
    /// for nothing either.
    #[test]
    fn any_other_word_from_a_delta_keeps_the_full_re_gate() {
        let lints = paths(&[LINT_1850]);
        let pending = pending_for(HEAD, T1850);
        for verdict in ["failed", "lost", "refused"] {
            let receipt = delta_receipt(verdict, "lints", HEAD, "fail");
            match delta_next(
                pending.as_ref(),
                HEAD,
                T1850,
                &lints,
                Some(verdict),
                Some(&receipt),
                t_at(),
            ) {
                DeltaNext::Full { why, record } => {
                    assert!(why.contains(verdict), "{why}");
                    assert!(why.contains(&RUN[..8]), "names the run: {why}");
                    assert_eq!(record.as_deref(), Some(verdict));
                }
                other => panic!("{verdict}: {other:?}"),
            }
        }
        for (receipt, says) in [
            (
                delta_receipt("green", "auto", HEAD, "pass"),
                "not a lint delta",
            ),
            (
                delta_receipt(
                    "green",
                    "lints",
                    "0123456789abcdef0123456789abcdef01234567",
                    "pass",
                ),
                "another head",
            ),
            (
                delta_receipt("green", "lints", HEAD, "fail"),
                "did not pass",
            ),
            (
                json!({"verdict": "green", "mode": "lints", "head": HEAD}),
                "names no main",
            ),
        ] {
            match delta_next(
                pending.as_ref(),
                HEAD,
                T1850,
                &lints,
                Some("green"),
                Some(&receipt),
                t_at(),
            ) {
                DeltaNext::Full { why, record } => {
                    assert!(why.contains(says), "{says}: {why}");
                    assert_eq!(record.as_deref(), Some("unvouched"));
                }
                other => panic!("{says}: {other:?}"),
            }
        }
        // Recorded red for this head and change: straight to the full
        // re-gate, nothing launched again.
        let red = recorded(json!({"head": HEAD, "main": T1850, "gate_change": T1850,
            "verdict": "failed", "gate_run": RUN, "lints": [{"name": LINT_1850}]}));
        assert!(matches!(
            delta_next(red.as_ref(), HEAD, T1850, &lints, None, None, t_at()),
            DeltaNext::Full { record: None, .. }
        ));
    }

    /// A delta answers ONE head and ONE gate change, for the lints it ran.
    /// The car moved, main changed what a gate runs again, or the change
    /// now names a lint the delta never ran: a new delta, never the old
    /// one's word.
    #[test]
    fn a_delta_for_another_head_change_or_lint_set_launches_a_new_one() {
        let lints = paths(&[LINT_1850]);
        let other = "0123456789abcdef0123456789abcdef01234567";
        for d in [pending_for(other, T1850), pending_for(HEAD, other)] {
            assert_eq!(
                delta_next(
                    d.as_ref(),
                    HEAD,
                    T1850,
                    &lints,
                    Some("failed"),
                    None,
                    t_at()
                ),
                DeltaNext::Launch
            );
        }
        let wider = paths(&[LINT_1850, "infra/lint/the-estate-address-lives-once.sh"]);
        assert_eq!(
            delta_next(
                pending_for(HEAD, T1850).as_ref(),
                HEAD,
                T1850,
                &wider,
                None,
                None,
                t_at()
            ),
            DeltaNext::Launch
        );
        let unfiled = recorded(json!({"head": HEAD, "gate_change": T1850,
            "verdict": "pending", "lints": [{"name": LINT_1850}]}));
        assert_eq!(
            delta_next(unfiled.as_ref(), HEAD, T1850, &lints, None, None, t_at()),
            DeltaNext::Launch,
            "a delta naming no gate-run was never filed"
        );
    }

    /// A DELTA FILED IS A DELTA FOUND (review 526ca6a0, P2). The run is
    /// filed with its identity in one flat string the jobs API's
    /// `metadata=` filter can ask for, and a run so found is read back as
    /// the pending delta the car would have recorded: the newest of this
    /// car's runs for this head and change, judged by the marks, never by
    /// the filter — another car's, head's or change's run recovers nothing.
    #[test]
    fn a_filed_delta_is_found_by_its_identity_and_read_back_as_pending() {
        let lints = paths(&[LINT_1850]);
        let gate = GateChange {
            commit: T1850.into(),
            files: lints.clone(),
        };
        let marks = delta_marks("car-x", HEAD, T1850, &gate, &lints);
        let identity = marks[DELTA_IDENTITY].as_str().expect("a flat string");
        assert_eq!(identity, delta_identity("car-x", HEAD, T1850));
        assert!(
            boss_jobs::metadata_containment::check(&json!({DELTA_IDENTITY: identity})).is_ok(),
            "the jobs API's filter accepts the identity"
        );
        let run = |id: &str, car: &str, head: &str, change: &str, opened: &str| {
            let mut m = delta_marks(
                car,
                head,
                T1850,
                &GateChange {
                    commit: change.into(),
                    files: lints.clone(),
                },
                &lints,
            );
            m["branch"] = json!("feat/x");
            json!({"id": id, "kind": "gate-run", "opened_at": opened, "metadata": m})
        };
        let other = "0123456789abcdef0123456789abcdef01234567";
        let runs = [
            run("old", "car-x", HEAD, T1850, "2026-11-19T18:00:00Z"),
            run("new", "car-x", HEAD, T1850, "2026-11-19T18:30:00Z"),
            run("car-y", "car-y", HEAD, T1850, "2026-11-19T19:00:00Z"),
            run("head", "car-x", other, T1850, "2026-11-19T19:00:00Z"),
            run("change", "car-x", HEAD, other, "2026-11-19T19:00:00Z"),
        ];
        let found = recovered_delta(&runs, "car-x", HEAD, T1850, t_at()).expect("found");
        assert_eq!(
            found["gate_run"], "new",
            "the newest of this car's: {found}"
        );
        let d = recorded(found).expect("a delta");
        assert_eq!(d.verdict, "pending");
        assert_eq!(d.main, T1850);
        assert!(delta_answers(&d, HEAD, T1850, &lints));
        assert_eq!(
            delta_next(Some(&d), HEAD, T1850, &lints, None, None, t_at()),
            DeltaNext::Running {
                gate_run: "new".to_string()
            },
            "a recovered delta is read, never launched again"
        );
        assert_eq!(
            recovered_delta(&runs[2..], "car-x", HEAD, T1850, t_at()),
            None,
            "foreign runs recover nothing"
        );
    }

    /// #1850's change as the classifier reads it: one lint a bare tree can
    /// run, a car whose diff reads no lint — the scoped case. The same
    /// change under a car scoped to boss-cli, and a lint-library change,
    /// keep the full re-gate, and the reason rides the hold.
    #[test]
    fn t1850s_change_classes_lint_only_and_the_full_cases_say_why() {
        let lint = GateInput {
            path: LINT_1850.into(),
            kind: GateInputKind::Lint {
                consist_skip: false,
            },
        };
        assert_eq!(
            classify_gate_inputs(std::slice::from_ref(&lint), false),
            GateInputs::LintOnly {
                lints: paths(&[LINT_1850])
            }
        );
        assert!(matches!(
            classify_gate_inputs(std::slice::from_ref(&lint), true),
            GateInputs::Full { .. }
        ));
        let gate = GateChange {
            commit: T1850.into(),
            files: paths(&[LINT_1850]),
        };
        let because = "infra/lint/lib/conservation.sh is sourced by every lint";
        let reason = gate_stale_reason(&gate, "9d4d70cec", &full_reason(because, "re-gating"));
        for want in ["GATE-STALE", LINT_1850, "in full", because, "re-gating"] {
            assert!(reason.contains(want), "{want} in {reason}");
        }
        let held = delta_reason(&paths(&[LINT_1850]), &running_delta(RUN));
        for want in ["lint-only", LINT_1850, &RUN[..8], "merged with main"] {
            assert!(held.contains(want), "{want} in {held}");
        }
    }

    #[test]
    fn a_gate_input_is_the_gate_the_runner_or_a_lint() {
        for p in [
            "infra/gate.sh",
            "infra/gate-runner/run.sh",
            "infra/lint/a.sh",
            "infra/lint/lib/x.sh",
        ] {
            assert!(is_gate_input(p), "{p}");
        }
        for p in [
            "infra/gate.sh.bak",
            "infra/gate-runner.yaml",
            "infra/lintx/a.sh",
            "docs/infra/lint/a.sh",
        ] {
            assert!(!is_gate_input(p), "{p}");
        }
        let reason = lint_only_reason(
            &paths(&["infra/lint/a.sh"]),
            "its lint delta (gate-run r1) was failed",
            "waiting for a gate slot",
        );
        for want in [
            "lint-only",
            "infra/lint/a.sh",
            "lint delta",
            "in full",
            "slot",
        ] {
            assert!(reason.contains(want), "{want} in {reason}");
        }
    }

    /// Backlog 5d0758dc: only an OPEN agent-run whose `building` step is
    /// not done is a repair still building. The measured car named
    /// 504b4863 until its repair took it — a run whose building had
    /// completed the evening before — and that run holds nothing.
    #[test]
    fn a_repair_is_building_only_while_its_run_and_its_building_are_open() {
        let run = |kind: &str, status: &str, building: &str| {
            json!({"id": "2a9293b8-54ed-49da-bda9-1c45e729eaa2", "kind": kind, "status": status,
                   "steps": [{"spec_slug": "briefed", "status": "completed"},
                             {"spec_slug": "building", "status": building}]})
        };
        for building in ["pending", "ready", "active"] {
            assert!(
                repair_building(&run("agent-run", "open", building)),
                "{building}"
            );
        }
        assert!(!repair_building(&run("agent-run", "open", "completed")));
        assert!(!repair_building(&run("agent-run", "open", "skipped")));
        assert!(!repair_building(&run("agent-run", "closed", "active")));
        assert!(!repair_building(&run("gate-run", "open", "active")));
        assert!(!repair_building(
            &json!({"kind": "agent-run", "status": "open"})
        ));
        assert_eq!(
            repair_reason("2a9293b8-54ed-49da-bda9-1c45e729eaa2"),
            "repair in progress (run 2a9293b8)"
        );
    }
}
