//! THE TRAIN GATE — the train's Rust checks run where the warm seed is.
//!
//! Design 128b5496 (David, 2026-09-12, all three questions accepted as
//! proposed). CI's `test` job runs `infra/gate.sh` cold on the forge's
//! one runner slot in 11–13 minutes; the cluster gate runs the same
//! script warm on the reflink seed in 3–5. So when the conductor opens a
//! train's PR it also files a gate-run for the TRAIN BRANCH — the
//! assembled tree, which is what a merge would put on main — and the
//! train's verdict is the two read together: the forge's combined
//! status AND this gate-run's verdict, off the system of record, never
//! posted back to the forge (the forge stays a one-way peer).
//!
//! What each reading means for the train (`combined_verdict`):
//!   - no gate yet, or a gate still running → the train is `pending`,
//!     whatever the forge says — a green CI does not merge a train whose
//!     gate has not spoken;
//!   - a red gate is `failing`: it strikes the cars aboard exactly as a
//!     red CI does (the gate's receipt names the failing check; the
//!     conductor's strike path reads the same rollup shape) — UNLESS
//!     every failure the receipt locates lies in a file no car changed
//!     (`train::red_outside_consist`, backlog 5541d813): then the cars
//!     are released on that pass, unstruck;
//!   - a REFUSED gate (disk floor, network, an unstarted pod) is
//!     infrastructure, not a verdict on the cars: the conductor files the
//!     gate again, up to `MAX_RELAUNCHES` times, and only then reads the
//!     train as `aborted` — released unstruck, the CI-refusal path;
//!   - a LOST gate (the Job died without a verdict) is treated as a
//!     refusal: relaunched, then aborted;
//!   - a WITHDRAWN gate (stood down in the line before it launched) is a
//!     refusal too: no check ran, and the train still owes a verdict.
//!
//! The gate-run packet carries `train_gate: true`, `train: <id>` and a
//! `hold`, so the stranded-green sweep reads it as HELD (no car ever
//! parks from it) and the auto-park handler, seeing no park intent,
//! leaves it alone. The packet, the Job and the verdict are the same
//! shapes `boss gate` produces — the conductor is one more caller of
//! that door, not a second gate.

use serde_json::{Value, json};

/// Refusals (and lost Jobs) the conductor absorbs by filing the gate
/// again before it reads the train as aborted. Three: one is weather,
/// two is a bad hour, three in a row is the cluster saying no.
pub(crate) const MAX_RELAUNCHES: u32 = 3;

/// Where the conductor finds the runner manifest `boss gate` renders:
/// the cluster image copies infra/gate-runner there, and the boss-gcp
/// checkout has it at the same path.
pub(crate) const MANIFEST_ENV: &str = "BOSS_GATE_MANIFEST";
pub(crate) const DEFAULT_MANIFEST: &str = "/opt/boss/infra/gate-runner/gate-runner.yaml";
pub(crate) const NAMESPACE_ENV: &str = "BOSS_GATE_NAMESPACE";
pub(crate) const DEFAULT_NAMESPACE: &str = "boss-dev";

/// The metadata keys the train carries about its gate.
pub(crate) const KEY_RUN: &str = "train_gate_run";
/// ONE spelling, in boss-jobs: the yard dates a relaunched train's wait
/// for a bay from it (`regions::train_gate_wait_since`, 19227ca8).
pub(crate) const KEY_LAUNCHED_AT: &str = boss_jobs::regions::TRAIN_GATE_LAUNCHED_AT;
pub(crate) const KEY_RELAUNCHES: &str = "train_gate_relaunches";
/// ONE spelling, in boss-jobs: a relaunch's wait is dated from the
/// latest refusal's `at` (`regions::train_gate_wait_since`, a2ace778).
pub(crate) const KEY_REFUSALS: &str = boss_jobs::regions::TRAIN_GATE_REFUSALS;
pub(crate) const KEY_LAUNCH_FAILURES: &str = "train_gate_launch_failures";
/// The last actual unfiled launch fault, retained when a later capacity
/// wait replaces the current wait reason (backlog 812a6ed8).
pub(crate) const KEY_LAST_LAUNCH_FAILURE: &str = boss_jobs::regions::TRAIN_GATE_LAST_LAUNCH_FAILURE;
/// ONE spelling, in boss-jobs, because the yard's regions read judges a
/// train troubled by it (design 0524fc95).
pub(crate) const KEY_FALLBACK: &str = boss_jobs::regions::TRAIN_GATE_FALLBACK;
/// WHY the gate is not filed yet, verbatim from the last failed launch
/// (the bound line names the running gates). On 2026-09-18 train
/// ccd8b08e sat two hours at CI carrying `train_gate_launch_failures=5`
/// and no reason; the yard drew a healthy train (48f7aba1). Cleared the
/// pass the gate is filed.
pub(crate) const KEY_WAIT_REASON: &str = boss_jobs::regions::TRAIN_GATE_WAIT_REASON;
/// The train's PLACE in the gate line (design 1e787fc2): set while the
/// conductor finds the gate bound full, owes a relaunch, or can retry an
/// unfiled fault inside MAX_LAUNCH_FAILURES (812a6ed8). Filing the gate or
/// exhausting that budget clears it; a permanent fault holds no bay.
/// Its own key because the current wait reason also carries faults that
/// cannot use a bay; `gate::trains_waiting` counts it only while the conductor
/// is alive to honour it. ONE spelling, in boss-jobs: the yard's regions
/// read settles a train's wait for a bay by this key and no other
/// (`regions::train_gate_unfiled`, review a2ace778).
pub(crate) const KEY_BOUND_WAIT: &str = boss_jobs::regions::TRAIN_GATE_BOUND_WAIT;

/// Consecutive reconcile passes an UNJUDGED train's PR read has failed —
/// cleared by the first read that answers. `train_gate` runs only after
/// that read, so a PR the forge no longer answers for left the train's
/// place standing until the stall rule (backlog 6af0c269); the count is
/// what lets a flake keep the place and a dead read give it up.
pub(crate) const KEY_PR_READ_FAILURES: &str = "train_pr_read_failures";

/// Failed PR reads in a row after which an unjudged train gives up its
/// place in the gate line. One pass is two minutes (train-reconcile's
/// `every_minutes = 2`), so three take about four to six, and the LAN
/// resolver stalls for seconds every few minutes, so one failure is a
/// flake.
pub(crate) const MAX_PR_READ_FAILURES: u32 = 3;

/// Launch attempts the conductor makes (one per reconcile pass, two
/// minutes apart) before a gate it cannot file is read as unavailable.
pub(crate) const MAX_LAUNCH_FAILURES: u32 = 3;

/// Seconds a census-unavailable recovery hold keeps the train's place in
/// the gate line, counted from the first pass that held it (the `at` on
/// [`KEY_LAST_LAUNCH_FAILURE`]). The same patience the conductor gives an
/// unfiled launch fault before it gives up the place (812a6ed8):
/// [`MAX_LAUNCH_FAILURES`] reconcile passes, two minutes apart
/// (train-reconcile's `every_minutes = 2`). A census that a blip made
/// unreadable reads on the next pass; one refused by its byte bound is
/// refused on every pass, and held one bay from every car until a person
/// looked (backlog 05bc8fe5). Past this the place is released and the
/// train keeps trying each pass, behind the line like any other wait; the
/// census still decides, so nothing here authorizes a CREATE.
pub(crate) const CENSUS_HOLD_PLACE_SECS: i64 = MAX_LAUNCH_FAILURES as i64 * 120;

/// Whether a train may merge on CI alone when its gate cannot be filed
/// (BOSS_TRAIN_GATE_REQUIRED). UNTIL CI STOPS RUNNING THE RUST CHECKS
/// (design 128b5496, car 3) the forge still covers the tree, so an
/// unavailable gate falls back to CI — loudly, stamped on the train —
/// rather than holding every train while nobody is watching. Car 3
/// sets this to 1 in the conductor's ConfigMap in the same change that
/// drops CI's `test`/`fast` jobs, and from then on a train waits for its
/// gate, however long.
pub(crate) const REQUIRED_ENV: &str = "BOSS_TRAIN_GATE_REQUIRED";

/// Where a train's gate-run stands, read off its packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// No verdict step completed yet.
    Pending,
    Green,
    /// `verdict: failed` — the checks ran and one did not pass.
    Failed,
    /// The receipt says `verdict: refused`: infrastructure, not the tree.
    Refused(String),
    /// `verdict: lost` with no refusal on the receipt — the Job died
    /// without saying why.
    Lost,
    /// The conductor could not FILE the gate `MAX_LAUNCH_FAILURES` passes
    /// running (no kubectl, no RBAC, the manifest missing, the cluster at
    /// its gate bound for too long). Read as pending while the gate is
    /// required; as "CI alone, stamped" while it is not.
    Unavailable(String),
    /// The gate-run RECORDED `equipment_fault` kind `unjudged` and no
    /// product defect (item c02fc3b3): a red with no readable verdict.
    /// It strikes nobody and releases nobody: the train is filed again
    /// once ([`UNJUDGED_RELAUNCHES`]), and a second reads `aborted` —
    /// its cars return to the dock unstruck. The string is the record's
    /// own `why`, which the alarm on the gate-run carries.
    Unjudged(String),
}

/// How many times a train is filed again for a gate that judged
/// nothing — once (the conductor on c02fc3b3, 2026-11-04: "unjudged
/// costs exactly one re-gate"). Counted against the train's whole
/// relaunch count, so a train whose gate was already filed again for a
/// refusal is not given a second for an unreadable receipt.
pub(crate) const UNJUDGED_RELAUNCHES: u32 = 1;

/// The gate-run metadata key that names the alarm filed for its
/// unreadable receipt — the dedup, ON the gate-run the alarm is about.
pub(crate) const KEY_UNJUDGED_ALARM: &str = "unjudged_alarm";

/// PURE: the alarm a train gate that JUDGED NOTHING files (c02fc3b3):
/// the unreadable receipt is the real defect, so it is named, loudly, on
/// the gate-run it came from — while the train costs one re-gate and no
/// car is struck or released for it. Standard priority: the factory
/// still runs (the train is filed again), but a receipt the gate could
/// not write is a gate defect someone must read.
pub(crate) fn unjudged_alarm_body(run_id: &str, train_id: &str, why: &str, owner: &str) -> Value {
    let title = format!(
        "Train gate {} judged nothing — unreadable receipt: {why}",
        &run_id[..8.min(run_id.len())]
    );
    json!({
        "kind": "backlog-item",
        "title": title,
        "subject": {"subject_kind": "custom", "id": "bosspipeline"},
        "owner_id": owner,
        "status": "open",
        "tags": [],
        "priority": "standard",
        "metadata": {
            "title": title,
            "gate_run": run_id,
            "train": train_id,
            "equipment_fault": "unjudged",
            "why": why,
            "description": format!(
                "Gate-run {run_id} (train {train_id}) recorded equipment_fault kind unjudged: \
                 {why}. No car was struck and none was released for it; the train is filed \
                 again once (c02fc3b3). The receipt the gate could not write is the defect."
            ),
            "reporter": "conductor",
            "source": "pipeline-failure (unjudged train gate)",
        }
    })
}

/// PURE: the two failure facts this gate-run's `record-verdict` step
/// RECORDED (`boss_jobs::failure_facts::recorded`), or None when it
/// records neither — unrecorded, a gate-run from before car T3a, whose
/// readers keep the verdict-only behaviour (c02fc3b3, Q_old_records).
pub(crate) fn recorded_facts(gate_run: &Value) -> Option<boss_jobs::failure_facts::FailureFacts> {
    verdict_metadata(gate_run).and_then(boss_jobs::failure_facts::recorded)
}

/// PURE: the standing of one gate-run packet, from its `record-verdict`
/// step (`verdict` green|failed|lost|refused|withdrawn) and the receipt it carries (a
/// JSON string or object), with recorded failure facts when present.
/// A legacy unreadable receipt outranks every step word, including green.
pub(crate) fn standing(gate_run: &Value) -> Standing {
    let md = verdict_metadata(gate_run);
    let receipt = receipt(gate_run);
    const NO_REASON: &str = "the gate refused before any check ran (no reason recorded)";
    if let Some(r) = &receipt
        && r.get("verdict").and_then(Value::as_str) == Some("refused")
    {
        let why = r
            .get("refused_because")
            .and_then(Value::as_str)
            .unwrap_or(NO_REASON)
            .to_string();
        return Standing::Refused(why);
    }
    // THE RECORDED FACTS, read — never re-derived (c02fc3b3, car T3b). A
    // gate-run that recorded an `unjudged` equipment fault judged nothing
    // about the tree: neither a red that strikes nor an equipment fault
    // that releases. And a verdict is read with BOTH its halves (the
    // 6f18390b rule, generalised): a `green` beside a recorded failure
    // fact is not a green the merge may act on.
    let facts = md.and_then(boss_jobs::failure_facts::recorded);
    if let Some(f) = facts.as_ref().and_then(|f| f.unjudged()) {
        return Standing::Unjudged(f.why.clone());
    }
    // NO EVIDENCE IS NOT A RED (backlog 06c452f2, 93eb10b0). The legacy
    // run.sh marker says `unreadable` when receipt.json is missing OR
    // unparseable. It outranks every step word, not only `failed`:
    // nothing about the consist was judged, so it takes the refusal's
    // path (wait, file again, aborted unstruck once the relaunches are
    // spent) and never the red path that strikes every car aboard, as
    // gate-run df02648a's train did on 2026-10-18. Recorded unjudged
    // equipment faults take their separate path above.
    if let Some(why) = receipt.as_ref().and_then(unreadable_because) {
        return Standing::Refused(why);
    }
    match md.and_then(|m| m.get("verdict")).and_then(Value::as_str) {
        Some("green") => match &facts {
            None => Standing::Green,
            Some(f) if f.strikes() => Standing::Failed,
            Some(f) => Standing::Unjudged(format!(
                "the verdict reads green but the gate-run records {}, so its two halves disagree",
                f.names()
            )),
        },
        Some("failed") => Standing::Failed,
        Some("lost") => Standing::Lost,
        // The step's own word, for a run whose receipt is absent or
        // would not parse — the case the receipt read above cannot
        // cover, and the reason this arm exists (ff5b9634). Read as
        // Pending a refusal would hold a train waiting for a verdict
        // that has already been given.
        Some("refused") => Standing::Refused(NO_REASON.to_string()),
        // A train gate can wait in the resident line (bb8354b1), which
        // withdraws a request it proves can never launch. Its packet is
        // closed, so Pending would hold the train for a verdict nobody
        // will write (review 3e407a24 F2).
        Some(boss_jobs::yard::WITHDRAWN_VERDICT) => Standing::Refused(format!(
            "withdrawn before it launched: {}",
            receipt
                .as_ref()
                .and_then(|r| r["withdrawn_because"].as_str())
                .unwrap_or("no reason recorded")
        )),
        _ => Standing::Pending,
    }
}

/// The `record-verdict` step's metadata — where the runner writes
/// `verdict` and `receipt`. One reader for the three functions above and
/// below, so they cannot disagree about which step holds the verdict.
fn verdict_metadata(gate_run: &Value) -> Option<&Value> {
    gate_run
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some("record-verdict"))
        .and_then(|s| s.get("metadata"))
}

/// The receipt as an object. It rides the step as a JSON STRING (the
/// runner's encoding); one already parsed to an object reads the same.
pub(crate) fn receipt(gate_run: &Value) -> Option<Value> {
    verdict_metadata(gate_run)
        .and_then(|m| m.get("receipt"))
        .and_then(|r| match r {
            Value::String(s) => serde_json::from_str::<Value>(s).ok(),
            Value::Object(_) => Some(r.clone()),
            _ => None,
        })
}

/// PURE: what a red gate-run says failed — the receipt's `fails` lines
/// (`test: <name> - FAILED, …`), each naming a check. Empty for any run
/// that is not red, or whose receipt carries none. Train #361's alert
/// read "check names unavailable" because it looked only at the forge
/// rollup while the red was the gate's; this is the other half of the
/// verdict, so the alert can name it (071d8b23).
pub(crate) fn fails(gate_run: &Value) -> Vec<String> {
    receipt(gate_run)
        .as_ref()
        .and_then(|r| r.get("fails"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// PURE: the commit the gate judged — the receipt's `head`, the gate's
/// own statement of what it tested. The conductor diffs it against main
/// to learn what the consist changed when it asks whether a red lies
/// outside every car (backlog 5541d813). None when the receipt names no
/// head: then nothing about the consist is proven.
pub(crate) fn judged_head(gate_run: &Value) -> Option<String> {
    receipt(gate_run)
        .as_ref()
        .and_then(|r| r.get("head"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map(str::to_string)
}

/// PURE: WHY a red gate-run failed — the receipt's `fails_excerpt`
/// (`{check: text}`, the same lines the runner replays to its pod log,
/// bounded by the runner) as `(check, text)` pairs in the receipt's key
/// order. `fails` names the failing test; this carries its assertion.
/// Train #361's alert (2026-09-14) had the name and nothing of the why,
/// because the why lived only in the reaped gate pod's log (5708cbd5).
/// Empty for a receipt from before the field existed, a green run, or
/// no verdict at all — a missing attachment, never an error.
pub(crate) fn fails_excerpt(gate_run: &Value) -> Vec<(String, String)> {
    receipt(gate_run)
        .as_ref()
        .and_then(|r| r.get("fails_excerpt"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(check, text)| text.as_str().map(|t| (check.clone(), t.to_string())))
        .collect()
}

/// PURE: why a gate-run judged NOTHING about the tree — its receipt's own
/// sentence — or `None` for a receipt that judged it (a green, a red that
/// names its `fails`) or no receipt yet. Gate-run df02648a (2026-10-18)
/// refused an empty diff before any check ran; run.sh wrote no
/// receipt.json, so the recorded receipt read `verdict: unreadable` with
/// the reason in `error` and no `fails`, and its train's red alert said
/// "check names unavailable" (backlog 81408a81). No evidence is not a
/// pass, and it is not a named failure either: this is what the alert
/// says instead.
///
/// Everything but the refusal is `boss_jobs::failure_facts::
/// unjudged_because` (c02fc3b3): the gate-run recorder writes that same
/// shape as `equipment_fault` kind `unjudged`, so the two read one
/// definition. Since car T3b this sentence only NAMES the red in the
/// alert; what the conductor does with the red is decided by the
/// recorded fact (`standing` reads `unjudged` as `Standing::Unjudged`),
/// and the arm that read this sentence as a releasing equipment fault is
/// gone.
pub(crate) fn no_verdict(gate_run: &Value) -> Option<String> {
    let r = receipt(gate_run)?;
    let said = |key: &str| {
        r.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    match r.get("verdict").and_then(Value::as_str) {
        Some("refused") => Some(format!(
            "the gate refused: {}",
            said("refused_because")
                .or_else(|| said("error"))
                .unwrap_or("it names no reason")
        )),
        _ => boss_jobs::failure_facts::unjudged_because(&r),
    }
}

// The sentence a receipt run.sh wrote as `verdict: unreadable` carries —
// its `error`, or that it names none — and `None` for any other receipt.
// One spelling for `standing`'s refusal, the alert's `no_verdict` and the
// recorder's `unjudged` fact, so none can describe one run differently.
use boss_jobs::failure_facts::unreadable_because;

/// PURE: was this gate-run a red the conductor STRUCK cars on before
/// backlog 06c452f2 — its step's own word `failed` over an unreadable
/// receipt? `standing` reads that shape as a refusal now, so it strikes
/// no one; `boss release` still has to accept it as the red a strike
/// already on a car was laid for, since those are the strikes most owed
/// a release.
pub(crate) fn unreadable_red(gate_run: &Value) -> bool {
    verdict_metadata(gate_run)
        .and_then(|m| m.get("verdict"))
        .and_then(Value::as_str)
        == Some("failed")
        && receipt(gate_run)
            .as_ref()
            .and_then(unreadable_because)
            .is_some()
}

/// PURE: the train's verdict from CI's (`green|pending|failing|aborted`,
/// as `ci_verdict` reads the forge) and the gate's standing. `None`
/// means no gate has been filed for this train yet.
pub(crate) fn combined_verdict(
    ci: &str,
    gate: Option<&Standing>,
    relaunches: u32,
    required: bool,
) -> &'static str {
    // A red or aborted CI settles the train on its own; the gate need
    // not be waited for to release the cars.
    if ci == "failing" {
        return "failing";
    }
    if ci == "aborted" {
        return "aborted";
    }
    match gate {
        None | Some(Standing::Pending) => "pending",
        Some(Standing::Unavailable(_)) => {
            if required {
                "pending"
            } else {
                // CI alone — the forge still runs the Rust checks until
                // car 3; the train carries KEY_FALLBACK saying so.
                match ci {
                    "green" => "green",
                    _ => "pending",
                }
            }
        }
        Some(Standing::Green) => {
            if ci == "green" {
                "green"
            } else {
                "pending"
            }
        }
        Some(Standing::Failed) => "failing",
        Some(Standing::Refused(_)) | Some(Standing::Lost) => {
            if relaunches >= MAX_RELAUNCHES {
                "aborted"
            } else {
                "pending"
            }
        }
        // Judged nothing: filed again once, then aborted — never
        // `failing`, so no strike can follow from it (c02fc3b3).
        Some(Standing::Unjudged(_)) => {
            if relaunches >= UNJUDGED_RELAUNCHES {
                "aborted"
            } else {
                "pending"
            }
        }
    }
}

/// PURE: does this standing call for filing the gate again? A refusal
/// or a lost Job, while relaunches remain.
/// PURE: the live verdict on a tick AFTER the ci step has been judged.
/// The judged step is frozen; this is what the merge, the drift note,
/// the red-train alert and auto-cancel read from then on. It is the
/// same reading as the first one — the recorded gate-run and the forge
/// together — never CI alone, because that is how train #361 merged
/// with its gate RED (2026-09-14 17:10Z, backlog 6f18390b): the judged
/// arm recomputed `forge_verdict` by itself and read green. Only a
/// train with no gate-run recorded at all (before 128b5496, or a gate
/// that was not required and never filed) keeps CI's word alone.
pub(crate) fn judged_verdict(
    ci: &'static str,
    gate: Option<&Standing>,
    relaunches: u32,
    required: bool,
) -> &'static str {
    match gate {
        None => ci,
        Some(_) => combined_verdict(ci, gate, relaunches, required),
    }
}

pub(crate) fn wants_relaunch(gate: &Standing, relaunches: u32) -> bool {
    match gate {
        Standing::Refused(_) | Standing::Lost => relaunches < MAX_RELAUNCHES,
        Standing::Unjudged(_) => relaunches < UNJUDGED_RELAUNCHES,
        _ => false,
    }
}

/// The metadata the gate-run packet carries beyond `boss gate`'s own
/// body: which train it gates, and the hold that keeps the stranded
/// sweep and the auto-park handler off it.
pub(crate) fn packet_marks(train_id: &str, train_title: &str) -> Value {
    json!({
        "train_gate": true,
        "train": train_id,
        "hold": format!(
            "train gate for {train_title} ({}) — the conductor reads this verdict off the packet; no car parks from it (design 128b5496)",
            &train_id[..8.min(train_id.len())]
        ),
    })
}

/// The one line the conductor logs when it could not FILE the gate
/// this pass. It never counts past its own cap: while the gate is
/// required there is no cap (the train waits, however long), so the
/// line names no "of N" — train ccd8b08e logged "attempt 4 of 3" and
/// "attempt 5 of 3" on 2026-09-18 (48f7aba1). Without the requirement
/// the cap is real: up to it the line counts against it, at it the
/// gate reads UNAVAILABLE, and past it the line says the cap is spent.
pub(crate) fn launch_failure_line(why: &str, failures: u32, required: bool) -> String {
    let (count, next) = if required {
        (
            format!("attempt {failures}"),
            "the gate is REQUIRED, the train waits",
        )
    } else if failures < MAX_LAUNCH_FAILURES {
        (
            format!("attempt {failures} of {MAX_LAUNCH_FAILURES}"),
            "retrying next pass; the train waits",
        )
    } else if failures == MAX_LAUNCH_FAILURES {
        (
            format!("attempt {failures} of {MAX_LAUNCH_FAILURES}"),
            "reading the gate as UNAVAILABLE: CI alone judges this train, stamped on it",
        )
    } else {
        (
            format!("attempt {failures}, the {MAX_LAUNCH_FAILURES} the fallback allows spent"),
            "reading the gate as UNAVAILABLE: CI alone judges this train, stamped on it",
        )
    };
    format!("train gate not filed this pass ({why}) — {count}; {next}")
}

/// PURE: what one PR read leaves on an UNJUDGED train (backlog
/// 6af0c269). `failed` is the read's error, `None` when it answered.
/// An answer forgets any failed reads before it. A failure counts only
/// while the train holds a place in the gate line — nothing else here
/// is owed to a builder — and the `MAX_PR_READ_FAILURES`th in a row gives
/// the place up and says why in the wait reason, so the train reads
/// troubled rather than waiting at the bound. Empty when nothing
/// changes: past the bound, or with no place, a failed read writes
/// nothing, and a dead PR is not an audit event per pass.
pub(crate) fn pr_read_writes(train: &Value, failed: Option<&str>) -> Vec<(&'static str, Value)> {
    let md = |k: &str| {
        train
            .pointer(&format!("/metadata/{k}"))
            .filter(|v| !v.is_null())
    };
    let Some(why) = failed else {
        return match md(KEY_PR_READ_FAILURES) {
            Some(_) => vec![(KEY_PR_READ_FAILURES, Value::Null)],
            None => vec![],
        };
    };
    if md(KEY_BOUND_WAIT).is_none() {
        return vec![];
    }
    let failures = md(KEY_PR_READ_FAILURES)
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32
        + 1;
    let mut kv = vec![(KEY_PR_READ_FAILURES, json!(failures))];
    if failures >= MAX_PR_READ_FAILURES {
        kv.push((KEY_BOUND_WAIT, Value::Null));
        kv.push((
            KEY_WAIT_REASON,
            json!(format!(
                "the train's PR could not be read {failures} passes running ({why}); \
                 it gives up its place in the gate line until a read answers"
            )),
        ));
    }
    kv
}

/// The one line the conductor logs and stamps when it reads the gate.
pub(crate) fn describe(gate: Option<&Standing>, relaunches: u32) -> String {
    match gate {
        None => "train gate: not filed yet".to_string(),
        Some(Standing::Pending) => "train gate: running".to_string(),
        Some(Standing::Green) => "train gate: green".to_string(),
        // Stamped on the ci step BEFORE the conductor asks whether the
        // red lies outside the consist, so it must not promise a strike
        // an unstruck release then contradicts (5541d813).
        Some(Standing::Failed) => {
            "train gate: RED — the cars aboard are struck unless every failure lies in a file no car changed"
                .to_string()
        }
        Some(Standing::Refused(why)) => format!(
            "train gate: REFUSED ({why}) — {}",
            if relaunches < MAX_RELAUNCHES {
                format!(
                    "filing it again ({} of {MAX_RELAUNCHES} relaunches used)",
                    relaunches
                )
            } else {
                format!(
                    "{MAX_RELAUNCHES} relaunches spent; the train reads aborted, cars released unstruck"
                )
            }
        ),
        Some(Standing::Lost) => format!(
            "train gate: LOST (the Job ended without a verdict) — {}",
            if relaunches < MAX_RELAUNCHES {
                format!(
                    "filing it again ({} of {MAX_RELAUNCHES} relaunches used)",
                    relaunches
                )
            } else {
                format!(
                    "{MAX_RELAUNCHES} relaunches spent; the train reads aborted, cars released unstruck"
                )
            }
        ),
        Some(Standing::Unjudged(why)) => format!(
            "train gate: JUDGED NOTHING ({why}) — no car is struck or released for it; {}",
            if relaunches < UNJUDGED_RELAUNCHES {
                "filing it again once, and an alarm names the unreadable receipt".to_string()
            } else {
                format!(
                    "its {UNJUDGED_RELAUNCHES} relaunch for this is spent; the train reads aborted, cars returned unstruck"
                )
            }
        ),
        Some(Standing::Unavailable(why)) => format!(
            "train gate: UNAVAILABLE — could not be filed {MAX_LAUNCH_FAILURES} passes running ({why}); \
             CI alone judges this train while the gate is not required ({REQUIRED_ENV})"
        ),
    }
}

/// The receipt train gate-run df02648a-1875-4e4c-92f8-401ba8e6433b
/// recorded on 2026-10-18 (train b0e4ba33, an empty consist), verbatim
/// from its `record-verdict` step, whose own word was `failed`. Shared
/// with `strike_release`'s tests, which must still clear a strike the
/// conductor laid on exactly this before backlog 06c452f2.
#[cfg(test)]
pub(crate) const DF02648A_RECEIPT: &str = r#"{"clone":{"fetches":1,"s":3},"error":"[Errno 2] No such file or directory: '/gate-target/receipt.json'","head":"bc2d73129624866bd40a6e2615447e5ea916b3f4","recorded_by":{"bytes":1280,"carrier":"pod-log","copied_from":"the receipt frame in the pod log of Job gate-df02648a18754e4c92f8401ba8e6433b that its gate container's termination message names","ended":"Error","ended_at":"2026-10-18T23:00:36Z","exit_code":1,"head_matches_launch":true,"job":"gate-df02648a18754e4c92f8401ba8e6433b","job_uid":"6d55f918-55d3-4d50-b576-c66d00255119","launched_sha":"bc2d73129624866bd40a6e2615447e5ea916b3f4","observed_at":"2026-10-18T23:02:54Z","recorder":"boss train cadence (conductor reconcile)","sha256":"05e8531d2bd531d5c9c4d46f7c84f40db3454b95aead58e56062daaeeca97493"},"runner_sha256":"72725806d13de70981eae939355033da606f9a2d6f4b6c18394ac0656adb9af7","runner_source":"configmap","runtime_evidence":{"collection_errors":["runner ended before source collector was available"],"state":"unavailable"},"seed_order":{"clone_oldest_source":"2026-10-18T22:56:51.152+00:00","margin_s":1610.416,"order":"clone-newer","seed_newest_artifact":"2026-10-18T22:30:00.736+00:00"},"timeline":{"ended_at":"2026-10-18T22:59:19.423Z","method":"date -u at each phase boundary of infra/gate-runner/run.sh, to the millisecond; a phase's s runs to the next mark","phases":[{"at":"2026-10-18T22:52:14.180Z","phase":"prepare","s":0.031},{"at":"2026-10-18T22:52:14.211Z","outcome":"seeded","phase":"seed-copy","s":273.978,"seed_head":"e831cc3958121094047390631d8eb686a652c8c0"},{"at":"2026-10-18T22:56:48.189Z","phase":"tree","s":3.463},{"at":"2026-10-18T22:56:51.652Z","phase":"seed-order","s":59.847},{"at":"2026-10-18T22:57:51.499Z","phase":"environment","s":18.427},{"at":"2026-10-18T22:58:09.926Z","phase":"checks","s":69.497}],"runner_started_at":"2026-10-18T22:52:14.180Z","setup_s":355.746},"verdict":"unreadable"}"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// Backlog 6af0c269: a failed PR read is counted only against a
    /// place a builder is owed — a train bound to a run, or waiting on a
    /// fault, holds none, and its failed reads write nothing.
    #[test]
    fn a_failed_pr_read_without_a_place_writes_nothing() {
        let bound_to_a_run = json!({"metadata": {KEY_RUN: "g1"}});
        assert!(pr_read_writes(&bound_to_a_run, Some("HTTP 404")).is_empty());
        let faulted = json!({"metadata": {KEY_WAIT_REASON: "kubectl missing"}});
        assert!(pr_read_writes(&faulted, Some("HTTP 404")).is_empty());
        // Control: the same read against a place is counted.
        let placed = json!({"metadata": {KEY_BOUND_WAIT: "at the bound"}});
        assert_eq!(
            pr_read_writes(&placed, Some("HTTP 404")),
            vec![(KEY_PR_READ_FAILURES, json!(1))]
        );
        // And an answer with nothing counted writes nothing either.
        assert!(pr_read_writes(&placed, None).is_empty());
    }

    /// NO EVIDENCE STRIKES NO CAR (backlog 06c452f2). Gate-run df02648a
    /// recorded `failed` over a receipt that said `unreadable`: run.sh
    /// found no receipt.json, so nothing about the consist was judged.
    /// Read as Failed it made the train `failing`, and the red path
    /// struck every car aboard — two strikes hold a car until a human
    /// looks, the 2026-08-22 shape. It is a refusal: the train waits, the
    /// gate is filed again, and when the relaunches are spent the train
    /// reads aborted with its cars released unstruck.
    #[test]
    fn an_unreadable_receipt_is_a_refusal_and_strikes_no_car() {
        let mut g = run(Some("failed"), None);
        g["steps"][1]["metadata"]["receipt"] = json!(DF02648A_RECEIPT);
        let s = standing(&g);
        assert_eq!(
            s,
            Standing::Refused(
                "the gate's receipt is unreadable: [Errno 2] No such file or directory: \
                 '/gate-target/receipt.json'"
                    .into()
            )
        );
        assert!(wants_relaunch(&s, 0));
        for ci in ["green", "pending"] {
            let v = combined_verdict(ci, Some(&s), 0, true);
            assert_eq!(v, "pending", "ci {ci}");
            assert!(!crate::train::verdict_strikes_cars(v, None), "ci {ci}");
        }
        let spent = combined_verdict("green", Some(&s), MAX_RELAUNCHES, true);
        assert_eq!(spent, "aborted");
        assert!(!crate::train::verdict_strikes_cars(spent, None));
        // Silence is a refusal too, never a red: an unreadable receipt
        // that names no error still judged nothing.
        let mut bare = run(Some("failed"), None);
        bare["steps"][1]["metadata"]["receipt"] = json!(r#"{"verdict":"unreadable"}"#);
        assert_eq!(
            standing(&bare),
            Standing::Refused("the gate's receipt is unreadable: it names no error".into())
        );
        // The control: a receipt that judged the tree and named its
        // failure is still a red, and still strikes.
        let red = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "fails": ["test: x - FAILED"]})),
        );
        assert_eq!(standing(&red), Standing::Failed);
        assert!(crate::train::verdict_strikes_cars(
            combined_verdict("green", Some(&standing(&red)), 0, true),
            None
        ));
    }

    /// Receipt-only legacy records judged no tree whether the step says
    /// failed, lost, green, another word, or nothing (backlog 93eb10b0).
    /// Cover missing and malformed on-disk receipt markers, in both
    /// stored-string and parsed-object representation.
    #[test]
    fn an_unreadable_receipt_outranks_every_legacy_step_word() {
        let receipts = [
            serde_json::from_str::<Value>(DF02648A_RECEIPT).unwrap(),
            json!({"verdict": "unreadable",
                   "error": "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"}),
        ];
        for receipt in receipts {
            for word in [
                Some("failed"),
                Some("lost"),
                Some("green"),
                None,
                Some("refused"),
                Some("withdrawn"),
                Some("future-word"),
            ] {
                for parsed in [false, true] {
                    let mut g = run(word, Some(receipt.clone()));
                    if parsed {
                        g["steps"][1]["metadata"]["receipt"] = receipt.clone();
                    }
                    let s = standing(&g);
                    assert!(
                        matches!(&s, Standing::Refused(_)),
                        "word={word:?}, parsed={parsed}: {s:?}"
                    );
                    assert!(wants_relaunch(&s, 0));
                    assert!(!wants_relaunch(&s, MAX_RELAUNCHES));
                    for ci in ["green", "pending"] {
                        assert_eq!(combined_verdict(ci, Some(&s), 0, true), "pending");
                        assert_eq!(judged_verdict(ci, Some(&s), 0, true), "pending");
                    }
                    let spent = combined_verdict("green", Some(&s), MAX_RELAUNCHES, true);
                    assert_eq!(spent, "aborted");
                    assert!(!crate::train::verdict_strikes_cars(spent, None));
                }
            }
        }
    }

    /// TRAIN #361, 2026-09-14 17:10Z (backlog 6f18390b). The ci step was
    /// judged `failing` at 17:00 — CI green, gate RED — and ten minutes
    /// later the conductor recomputed the live verdict for the judged
    /// step from CI ALONE, read green, and merged. A judged verdict is
    /// re-read the same way it was first read: the recorded gate-run
    /// and the forge together. Only a train that never had a gate-run
    /// at all keeps CI alone.
    #[test]
    fn a_judged_red_gate_holds_the_train_while_ci_is_green() {
        assert_eq!(
            judged_verdict("green", Some(&Standing::Failed), 0, true),
            "failing",
            "the gate's red is terminal; CI turning green does not merge the train"
        );
        assert_eq!(
            judged_verdict("green", Some(&Standing::Green), 0, true),
            "green"
        );
        // CI drift after the judgement is still seen (verdict_drift reads
        // this): a green train whose CI later reds reads failing.
        assert_eq!(
            judged_verdict("failing", Some(&Standing::Green), 0, true),
            "failing"
        );
        // A refusal past its relaunches stays aborted rather than
        // becoming CI's green on the next pass.
        assert_eq!(
            judged_verdict(
                "green",
                Some(&Standing::Refused("disk floor".into())),
                MAX_RELAUNCHES,
                true
            ),
            "aborted"
        );
        // A gate-run the conductor cannot read this pass holds.
        assert_eq!(
            judged_verdict("green", Some(&Standing::Pending), 0, true),
            "pending"
        );
        // No gate-run was ever recorded on the train (a train from before
        // 128b5496, or a gate that was not required and never filed): CI
        // alone, as before.
        assert_eq!(judged_verdict("green", None, 0, true), "green");
        assert_eq!(judged_verdict("failing", None, 0, false), "failing");
    }

    fn run(verdict: Option<&str>, receipt: Option<Value>) -> Value {
        let mut md = json!({});
        if let Some(v) = verdict {
            md["verdict"] = json!(v);
        }
        if let Some(r) = receipt {
            md["receipt"] = json!(r.to_string());
        }
        json!({ "id": "g1", "steps": [
            { "spec_slug": "launch", "status": "completed", "metadata": {} },
            { "spec_slug": "record-verdict", "status": if verdict.is_some() { "completed" } else { "ready" }, "metadata": md }
        ]})
    }

    #[test]
    fn a_gate_run_is_read_off_its_verdict_step_and_receipt() {
        assert_eq!(standing(&run(None, None)), Standing::Pending);
        assert_eq!(standing(&run(Some("green"), None)), Standing::Green);
        assert_eq!(standing(&run(Some("failed"), None)), Standing::Failed);
        assert_eq!(standing(&run(Some("lost"), None)), Standing::Lost);
        assert_eq!(
            standing(&run(
                Some("lost"),
                Some(json!({"verdict": "refused", "refused_because": "disk floor: 61GB free"}))
            )),
            Standing::Refused("disk floor: 61GB free".into())
        );
        // A receipt already parsed to an object reads the same.
        let mut r = run(Some("lost"), None);
        r["steps"][1]["metadata"]["receipt"] =
            json!({"verdict": "refused", "refused_because": "no route"});
        assert_eq!(standing(&r), Standing::Refused("no route".into()));
        // THE STEP'S OWN WORD IS ENOUGH (backlog ff5b9634). The verdict
        // enum carries `refused` now, so a run whose receipt is absent
        // or unreadable — the whole reason the fallback exists — is
        // still a refusal, not a run nobody has judged yet. Read as
        // Pending it would hold a train forever waiting for a verdict
        // that has already been given.
        assert_eq!(
            standing(&run(Some("refused"), None)),
            Standing::Refused("the gate refused before any check ran (no reason recorded)".into())
        );
    }

    /// Review 3e407a24 F2 of car 6dd75044: the resident withdraws a queued
    /// train gate it proved can never launch (a node that is no longer a
    /// gate host, a moved branch). Read as Pending, the train stayed bound
    /// to that closed gate-run until the stall rule; no check ran, so it
    /// is a refusal: filed again, then aborted unstruck.
    #[test]
    fn a_withdrawn_gate_owes_the_train_a_relaunch_and_strikes_no_car() {
        let because = "the request is bound to node w-9, which is no longer a gate host";
        let withdrawn = standing(&run(
            Some("withdrawn"),
            Some(crate::gate::withdrawal_receipt(because, None)),
        ));
        assert_eq!(
            withdrawn,
            Standing::Refused(format!("withdrawn before it launched: {because}"))
        );
        assert!(wants_relaunch(&withdrawn, 0));
        assert!(!wants_relaunch(&withdrawn, MAX_RELAUNCHES));
        for (relaunches, verdict) in [(0, "pending"), (MAX_RELAUNCHES, "aborted")] {
            let read = combined_verdict("green", Some(&withdrawn), relaunches, true);
            assert_eq!(read, verdict);
            assert!(!crate::train::verdict_strikes_cars(read, None));
        }
        // A withdrawal that recorded no reason is a refusal all the same.
        assert!(matches!(
            standing(&run(Some("withdrawn"), None)),
            Standing::Refused(_)
        ));
    }

    #[test]
    fn a_red_gate_run_names_what_failed() {
        let red = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "fails": [
                "test: the_real_run_refuses_while_the_host_declares_legacy_stack - FAILED, with no panic line for it in this check's output"
            ]})),
        );
        assert_eq!(
            fails(&red),
            vec!["test: the_real_run_refuses_while_the_host_declares_legacy_stack - FAILED, with no panic line for it in this check's output".to_string()]
        );
        assert!(fails(&run(Some("green"), None)).is_empty());
        assert!(fails(&run(None, None)).is_empty());
    }

    /// The tree a red was judged on, as the gate itself states it — the
    /// head the conductor diffs to learn which files the consist changed
    /// (backlog 5541d813). No receipt, or none naming a head, is None.
    #[test]
    fn a_gate_run_names_the_head_it_judged() {
        let red = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "head": "26b7e3081a52923879dd07cda85c2f3f74e7abdf"})),
        );
        assert_eq!(
            judged_head(&red).as_deref(),
            Some("26b7e3081a52923879dd07cda85c2f3f74e7abdf")
        );
        assert_eq!(judged_head(&run(Some("failed"), None)), None);
        assert_eq!(
            judged_head(&run(Some("failed"), Some(json!({"head": ""})))),
            None
        );
    }

    /// The other half of `fails` (5708cbd5): train #361's alert named
    /// the failing test and nothing of WHY, because the assertion text
    /// lived only in the reaped gate pod's log. The receipt now carries
    /// `fails_excerpt: {check: text}` and this reads it, check-ordered,
    /// so the alert can attach it as it attaches a forge check's log.
    #[test]
    fn a_red_gate_run_says_why_when_its_receipt_carries_the_excerpt() {
        let red = run(
            Some("failed"),
            Some(json!({"verdict": "failed",
            "fails": ["test: the_real_run_refuses_while_the_host_declares_legacy_stack - FAILED, with no panic line for it in this check's output"],
            "fails_excerpt": {
                "test": "---- the_real_run_refuses_while_the_host_declares_legacy_stack stdout ----\nassertion failed: refused",
                "clippy": "error: unused variable `x`"
            }})),
        );
        assert_eq!(
            fails_excerpt(&red),
            vec![
                ("clippy".to_string(), "error: unused variable `x`".to_string()),
                (
                    "test".to_string(),
                    "---- the_real_run_refuses_while_the_host_declares_legacy_stack stdout ----\nassertion failed: refused".to_string()
                ),
            ]
        );
        // A receipt from before the field existed, a green one, and no
        // verdict at all each read as "nothing to attach" — never an error.
        let old = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "fails": ["test: x - FAILED"]})),
        );
        assert!(fails_excerpt(&old).is_empty());
        assert!(
            fails_excerpt(&run(
                Some("green"),
                Some(json!({"verdict": "green", "fails": [], "fails_excerpt": {}}))
            ))
            .is_empty()
        );
        assert!(fails_excerpt(&run(None, None)).is_empty());
        // A non-string value under a check is skipped, not stringified.
        let odd = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "fails_excerpt": {"test": 7, "fmt": "diff"}})),
        );
        assert_eq!(
            fails_excerpt(&odd),
            vec![("fmt".to_string(), "diff".to_string())]
        );
    }

    #[test]
    fn a_green_ci_does_not_merge_a_train_whose_gate_has_not_spoken() {
        assert_eq!(combined_verdict("green", None, 0, true), "pending");
        assert_eq!(
            combined_verdict("green", Some(&Standing::Pending), 0, true),
            "pending"
        );
        assert_eq!(
            combined_verdict("pending", Some(&Standing::Green), 0, true),
            "pending"
        );
        assert_eq!(
            combined_verdict("green", Some(&Standing::Green), 0, true),
            "green"
        );
    }

    #[test]
    fn a_red_gate_strikes_like_a_red_ci_and_a_red_ci_settles_the_train_alone() {
        assert_eq!(
            combined_verdict("green", Some(&Standing::Failed), 0, true),
            "failing"
        );
        assert_eq!(
            combined_verdict("pending", Some(&Standing::Failed), 0, true),
            "failing"
        );
        assert_eq!(combined_verdict("failing", None, 0, true), "failing");
        assert_eq!(
            combined_verdict("failing", Some(&Standing::Green), 0, true),
            "failing"
        );
        assert_eq!(
            combined_verdict("aborted", Some(&Standing::Pending), 0, true),
            "aborted"
        );
    }

    #[test]
    fn a_refusal_is_relaunched_three_times_and_then_aborts_the_train_unstruck() {
        let refused = Standing::Refused("disk floor".into());
        for n in 0..MAX_RELAUNCHES {
            assert!(wants_relaunch(&refused, n), "relaunch {n}");
            assert_eq!(
                combined_verdict("green", Some(&refused), n, true),
                "pending"
            );
        }
        assert!(!wants_relaunch(&refused, MAX_RELAUNCHES));
        assert_eq!(
            combined_verdict("green", Some(&refused), MAX_RELAUNCHES, true),
            "aborted"
        );
        assert!(wants_relaunch(&Standing::Lost, 0));
        assert!(!wants_relaunch(&Standing::Green, 0) && !wants_relaunch(&Standing::Failed, 0));
        assert_eq!(
            combined_verdict("green", Some(&Standing::Lost), MAX_RELAUNCHES, true),
            "aborted"
        );
    }

    /// A gate the conductor cannot file: while the gate is required the
    /// train waits; while it is not (CI still runs the Rust checks), CI
    /// alone judges it — green merges, red strikes, pending waits.
    #[test]
    fn an_unavailable_gate_holds_a_required_train_and_falls_back_to_ci_otherwise() {
        let u = Standing::Unavailable("no kubectl".into());
        assert_eq!(combined_verdict("green", Some(&u), 0, true), "pending");
        assert_eq!(combined_verdict("green", Some(&u), 0, false), "green");
        assert_eq!(combined_verdict("pending", Some(&u), 0, false), "pending");
        assert_eq!(combined_verdict("failing", Some(&u), 0, false), "failing");
        assert!(!wants_relaunch(&u, 0));
        let d = describe(Some(&u), 0);
        assert!(
            d.contains("UNAVAILABLE") && d.contains("no kubectl") && d.contains(REQUIRED_ENV),
            "{d}"
        );
    }

    #[test]
    fn the_packet_marks_hold_it_out_of_the_stranded_sweep_and_name_the_train() {
        let m = packet_marks("0123456789abcdef", "PR train 2026-09-13 01:00");
        assert_eq!(m["train_gate"], true);
        assert_eq!(m["train"], "0123456789abcdef");
        let hold = m["hold"].as_str().unwrap();
        assert!(
            hold.contains("PR train 2026-09-13 01:00") && hold.contains("01234567"),
            "{hold}"
        );
        assert!(
            boss_jobs::stranded::hold_reason(&m).is_some(),
            "a hold is what keeps the stranded sweep off it"
        );
        assert!(
            !boss_jobs::stranded::park_intent(&m),
            "no park intent: the auto-park handler leaves it alone"
        );
    }

    /// 48f7aba1: the conductor logged "attempt 4 of 3" and "attempt 5
    /// of 3" on train ccd8b08e — a required gate has no cap, so the
    /// count must not name one. Without the requirement the cap is real
    /// and the line keeps it, and past it the line says the cap is
    /// spent rather than counting beyond it.
    #[test]
    fn the_launch_failure_line_never_exceeds_its_own_count() {
        let required = launch_failure_line("at its gate bound", 5, true);
        assert!(required.contains("attempt 5;"), "{required}");
        assert!(
            !required.contains(" of "),
            "no cap while REQUIRED: {required}"
        );
        assert!(required.contains("REQUIRED"), "{required}");
        assert!(required.contains("at its gate bound"), "{required}");

        let first = launch_failure_line("no kubectl", 1, false);
        assert!(first.contains("attempt 1 of 3"), "{first}");
        assert!(first.contains("retrying next pass"), "{first}");

        let spent = launch_failure_line("no kubectl", 3, false);
        assert!(spent.contains("attempt 3 of 3"), "{spent}");
        assert!(spent.contains("UNAVAILABLE"), "{spent}");

        let past = launch_failure_line("no kubectl", 5, false);
        assert!(!past.contains("5 of 3"), "{past}");
        assert!(past.contains("attempt 5"), "{past}");
        assert!(past.contains("UNAVAILABLE"), "{past}");
    }

    #[test]
    fn the_description_says_what_the_conductor_will_do_next() {
        assert!(describe(None, 0).contains("not filed"));
        // The ci step is stamped with this BEFORE the conductor asks
        // whether the red lies outside the consist, so it must not claim
        // a strike an unstruck release then contradicts (5541d813).
        let red = describe(Some(&Standing::Failed), 0);
        assert!(red.contains("RED"), "{red}");
        assert!(!red.contains("strikes the cars aboard"), "{red}");
        assert!(red.contains("no car changed"), "{red}");
        let d = describe(Some(&Standing::Refused("no disk".into())), 1);
        assert!(d.contains("no disk") && d.contains("1 of 3"), "{d}");
        let d = describe(Some(&Standing::Lost), MAX_RELAUNCHES);
        assert!(d.contains("aborted"), "{d}");
    }

    /// A RECEIPT THAT JUDGED NOTHING SAYS WHY (backlog 81408a81). Train
    /// gate-run df02648a (2026-10-18): the gate refused an empty diff
    /// before any check ran, run.sh wrote no receipt.json, and the
    /// recorder's receipt read `verdict: unreadable` with the reason in
    /// `error` — and no `fails`. The red alert reads only `fails`, so it
    /// titled itself "CI failed: check names unavailable" while CI was
    /// green. This is the receipt's own sentence, verbatim from that run.
    #[test]
    fn a_receipt_that_judged_nothing_names_its_error() {
        let unreadable = run(
            Some("failed"),
            Some(json!({"verdict": "unreadable",
                "error": "[Errno 2] No such file or directory: '/gate-target/receipt.json'",
                "head": "bc2d73129624866bd40a6e2615447e5ea916b3f4"})),
        );
        assert_eq!(
            no_verdict(&unreadable).as_deref(),
            Some(
                "the gate's receipt is unreadable: [Errno 2] No such file or directory: \
                 '/gate-target/receipt.json'"
            )
        );
        let refused = run(
            Some("refused"),
            Some(json!({"verdict": "refused", "refused_because": "disk floor: 61GB free"})),
        );
        assert_eq!(
            no_verdict(&refused).as_deref(),
            Some("the gate refused: disk floor: 61GB free")
        );
        // Silence is refused like failure: an unreadable receipt with no
        // error still says it judged nothing.
        assert_eq!(
            no_verdict(&run(Some("failed"), Some(json!({"verdict": "unreadable"})))).as_deref(),
            Some("the gate's receipt is unreadable: it names no error")
        );
        // A receipt that judged the tree is not this: a red with fails, a
        // green, a run with no receipt yet.
        let red = run(
            Some("failed"),
            Some(json!({"verdict": "failed", "fails": ["test: x - FAILED"]})),
        );
        assert_eq!(no_verdict(&red), None);
        assert_eq!(
            no_verdict(&run(Some("green"), Some(json!({"verdict": "green"})))),
            None
        );
        assert_eq!(no_verdict(&run(None, None)), None);
    }
}
