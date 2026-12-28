//! A CAR WHOSE DIFF TOUCHES AN OPS VERB, WHAT A VERB RUNS, OR THE
//! RUNNER THAT RUNS IT WAITS AT THE DOCK FOR ITS REVIEW — read off the
//! diff, not off the item (backlog fdbb447e part 3, design 3036296f q2,
//! David 2026-09-27: "the gate reads the diff; a car that adds or
//! changes a MUTATING verb or its script cannot board until a review
//! verdict of RELEASE is recorded on it").
//!
//! WHY THE DIFF. The trust-boundary hold (backlog 486dde37,
//! `trust_boundary.rs`) keys on the ITEM's mark: a triager who measured
//! the change writes `metadata.trust_boundary`, and `boss gate` refuses
//! a park without `--hold`. An item nobody marked — a fix filed as a
//! typo, a car answering a different item, a partial car of a plan —
//! parked unheld and boarded on depth within minutes of its green, so a
//! change to what a host-mutating verb may do could reach main with no
//! review at all. On 2026-09-27 the adversarial review caught every
//! fail-open guard in the MUTATING verbs and the gate caught none; the
//! review is the check, and it only runs on a car that waits for it.
//!
//! THE ONE PREDICATE. [`judge`] reads a car's diff and the tree on BOTH
//! sides of it; [`Judgement::hold_reason`] is the one answer every door
//! reads (the `is_train_gate` pattern — one definition, several
//! readers):
//!
//! - `boss gate` with park intent: the car is filed HELD with this
//!   reason, appended to any `--hold` the gate was given (`gate.rs`).
//! - `boss rerail --finish`: the car is held BEFORE the fresh receipt
//!   makes it boardable (`rerail.rs`).
//! - `boss park`: refused, naming the two doors above (`park.rs`).
//!
//! The hold is the one the dock already honours (`metadata.hold` on the
//! car's review step, read by `stranded::marked` in the conductor,
//! the loading-dock row and `boss orient`), and `boss release` clears it.
//!
//! WHAT IS COVERED, on each side of the change, over-approximated so it
//! fails closed (the adversarial review of this car's first head,
//! 0243fde5, found four ways past a narrower rule):
//!
//! 1. every file under [`OPS_DIR`] — every verb, whatever its label,
//!    and the approval runner (`ops-runner.sh`, `verbs-allowlist.sh`).
//!    NOT only the MUTATING ones: the label is the key AND the thing
//!    under review, so a read-only verb's script edited to mutate, or a
//!    new verb written without the word, would judge itself harmless.
//! 2. every `argv` entry of every verb that contains a `/` — so an
//!    interpreter at `argv[0]` (`["bash", "infra/forge/x.sh"]`) does not
//!    hide the script behind it.
//! 3. the transitive closure: any file under [`CANDIDATES`] whose path
//!    or basename appears, as a whole name ([`names_file`]: not inside
//!    a longer one, backlog 76b846cd), in the text of a covered SCRIPT (20 of ~24
//!    MUTATING scripts source or exec a helper — `commission-a-disk.
//!    judge.sh`, `node-roles.sh`, `infra/lib/jq.sh`, …). Comments are
//!    read too: a name is a name. `examples/` is a candidate beside
//!    `infra/` because a MUTATING verb reads it as DATA:
//!    retire-example-reference-rows builds its delete set from
//!    `examples/*/seeds/*` (through `infra/postgres/
//!    example-reference-rows.sh`, which names `classes.json`,
//!    `locations.toml`, …), so a seed edit changes what that verb
//!    deletes (review of 85b04305).
//! 4. the protocols in [`ALWAYS`]: the runner names its packet kind
//!    (`ops-request`) without the file's extension, so no closure finds
//!    the row that decides who may file, approve and claim a request.
//!    And the directories in [`ALWAYS_DIRS`] — the harness roster, whose
//!    files say what `boss dispatch --launch` executes and as whom, and
//!    which nothing names by path (review f7f0b689, B1).
//! 5. every file under [`CANDIDATES`] whose own text says [`CLAIM`] —
//!    that every change to it is a credentials-area car waiting for an
//!    adversarial review — and the CLI module its text names as the
//!    command that reads it (backlog 275d75af). Today that is the
//!    printed re-entry sheet, `infra/recovery/re-entry.toml`, and its
//!    renderer `boss recovery sheet` (`recovery.rs`, `recovery/`): the
//!    sheet's header made the claim (review of car 67e78997, F6) and no
//!    list here named it, so a car changing only the sheet boarded
//!    unheld. The dev pod's login selector, `infra/dev/dev-session.sh`,
//!    makes it too (review a27c860d F4): every interactive ssh login
//!    runs it as root, and it names no renderer and prints from no
//!    file, so it holds itself alone. So does `infra/dev/agent-pane.sh`
//!    (backlog ccd985ef), which pastes into another agent's tmux pane
//!    and starts the factory loop. So does the node-maintenance
//!    manifest, `infra/cluster/manifests/boss-node-maintenance.yaml`
//!    (review 9b05cc55 N8): its pod runs as root with CAP_SYS_ADMIN on
//!    the build node, and it was held only because three lints happened
//!    to name its file. The rule is unchanged; the manifest's header
//!    now makes the sentence.
//!    The sentence IS the list (CLAUDE.md 9a): a file that
//!    makes it is held, a car that deletes it is held by the base that
//!    still makes it, and a test on the real tree fails if the sheet
//!    stops making it. The 17 files the sheet reads FACTS from are not
//!    held: 123 of 642 commits in 30 days touched one (measured
//!    2026-10-01 on origin/main ee9a78a5) against 7 for the sheet and
//!    its renderer, and a resolved value is judged by the renderer's
//!    own key-material refusal and moves the sheet's version, which
//!    asks for a reprint.
//!
//!    The files a claimant prints PROSE from are held, though (backlog
//!    27272837, review 818ac256 F1): the sheet printed the dev-door
//!    JSON's free-text `what`, `command` and `why` (outside `infra/`,
//!    claiming nothing), so a car changing only that file changed
//!    printed sentences unreviewed — and the header says which key
//!    opens which door is enforced by review alone. Derived from the
//!    claimant's own lines ([`prose_sources`]): the `file` of every
//!    line that names `fields`. A single `key`/`pattern` read is a
//!    value, and a real-tree test resolves every one and fails on a
//!    sentence, so the shape cannot quietly stop meaning what it says.
//!
//! The MUTATING word (and `requires_approval`) still names, in the
//! reason, which touched paths belong to a verb that says it acts —
//! the reviewer's first read — but it no longer decides the hold.
//!
//! BOTH SIDES, because a car that demotes a verb's `about`, repoints its
//! `argv` or deletes the verb changes what that verb did, and the tip
//! alone would no longer name the old script. The diff is read with
//! `--no-renames` (a moved script's OLD path counts) and `-z` (a path
//! git would quote is matched as itself).
//!
//! THE BOUND, measured on 2026-09-28 (origin/main 26e3e322): the
//! closure covers 369 of the 898 files under `infra/` and `examples/`
//! (342 of `infra/` alone; 33 of 595 commits in 30 days touched
//! `examples/`). Candidates are held to those two trees, because the
//! whole-tree closure reaches `infra/gate.sh`, which names every
//! crate's `lib.rs` and `Cargo.toml`, and then holds 207 files outside
//! `infra/` — every crate car would wait for a review, and a check
//! that holds everything is read as holding nothing. Only script text
//! is followed (`.sh`, `.bash`, `.py`, or an extensionless file with a
//! shebang); a verb's `about` and a runbook's prose name files as
//! references, and following them doubled the set.
//!
//! THE BOSS CLI A VERB RUNS (backlog b089661d). Verbs reach the `boss`
//! crate with no path in `argv` and none in a script's text:
//! `reach` and `run-car-probe` put `boss` at `argv[0]`, publish-workflow
//! runs `"$BOSS_BIN" workflow publish`, and merge-tenant-main and the
//! converge guard on `"$CLI" tenant check` / `"$cli" tenant check`. So
//! a verb's `argv` and every covered script are also read for the
//! binary followed by a subcommand — `boss`, a path ending `/boss`, or
//! a shell expansion the script ties to it (`$BOSS_BIN`,
//! `${BOSS_CLI:-boss}`, or a `$CLI` whose assignment line says boss),
//! because two of the four spellings on main say `boss` only where the
//! variable is set — and a subcommand that is a module of the crate
//! (`car-retire` is `car_retire`) covers [`CLI_SRC`]`<sub>.rs`,
//! `<sub>/`, and every in-crate module those name (`crate::m`,
//! `super::m`, `m::`), followed to a FIXED POINT (backlog 76b846cd F4:
//! one level left `git_auth`, which scopes the forge token, unheld two
//! levels below `prove --unattended`). The module names are the
//! listing's, never a list typed here. Only CODE is read for them —
//! no comment line and no `#[cfg(test)]` module ([`code_of`]): a
//! comment or a test runs nothing in the verb, and the prose in
//! comments took the one-level set from 31 of 88 CLI files to 59;
//! reading ANY expansion as the binary took it to 47, every addition a
//! false match (`"$DOCKER" inspect`, `$CAR_KIND car`). The hold's own
//! modules ([`HOLD_OWN`]) are roots too, whatever runs them (F6). A
//! subcommand also reaches every module its ARMS in the crate root name
//! ([`arms`], review 754a492b B1): the dev hook runs `boss dispatch
//! --from-hook`, which main.rs routes to `dispatch_hook::run` — the code
//! that rewrites the prompt, model and isolation of every hooked Agent
//! call — and no line of dispatch.rs's code names it, so reading code
//! only had dropped it. A grouped import, `use crate::{a, b as c}`,
//! names each module in it (N2).
//!
//! THE BOUND (decided 2026-10-09 on the item, after review 754a492b):
//! the share of 30 days' commits that touch a CLI file the judge holds,
//! read against a recorded window (`mutating_verb/window.txt`: origin/
//! main afbe286d, 686 commits, each a train) — the cost the bound guards
//! is cars waiting for a review, and the old count of files was not it:
//! B1's one file took that count past half while costing 11 commits.
//! Measured on that window: main (before backlog 76b846cd) held 43 CLI
//! files and 214 commits (31.2%); the car's first head 54 files, 229
//! (33.4%); this head 61 files of 111, 237 (34.5%) — the arms added
//! `dispatch_hook` (11 commits), `ops_request` (10), `car_retire`,
//! `disprove`, `dock_preview` and `source_backfill`. 328 commits (47.8%)
//! touch a CLI file at all. The bound is 40% (the test's
//! `BOUND_PERCENT`), so a judge holding every CLI file fails it. The
//! hunk rules (main.rs, the hubs) are not in that count: on the same
//! window the hub rules hold 9 commits, 6 of them by module names alone.
//! Everything the judge holds, `infra/` included, was 495 of 685 (72.3%)
//! at the first head, measured by its builder — most of it `infra/`.
//!
//! NOT COVERED. The hubs in [`CLI_HUBS`] wholesale — `gate` and `train`
//! are the CLI's shared plumbing, and following them took the share of
//! 30 days' commits held from ~19% to 37%+ (the triage of b089661d,
//! measured on origin/main b34427e0). A hub file is held only where its
//! hunks (three lines of context) name a [`HOLD_OWN`] module (the gate's
//! call to the judge, the conductor's re-judge, F6) or the hold's wiring
//! ([`HOLD_WIRING`]: a name the hub gives the hold, or a change inside
//! `review_hold` or `hold_guard`; review 754a492b N1). So an edit to the
//! hold in a hub that names none of those, more than three lines from
//! one and outside those two functions, judges Clear — the local the
//! gate binds the given `--hold` to is spelled `hold`, and holding that
//! word held 29 commits of the window against 9. And a change to
//! what `train` does for a verb — `send_through_a_roll`'s retry,
//! `list_all_pages`'s paging, both of which the system-of-record client
//! calls — or to the gate's other helpers a reached module still names
//! (`gate::replay_refused`, freshness) judges Clear. The crate root
//! (`main.rs`) wholesale: it holds the clap arms and flag switches that
//! route to every module, so it is held only when the diff's hunks
//! (three lines of context) name a reached module or its
//! `Commands::<Sub>` arm or its `mod <sub>` line, or carry any
//! `#[path` ([`CLI_MAIN`]). An arm re-routed to a new module holds that
//! module too, because the arms are read ([`arms`]) — but only an edit
//! INSIDE the arm, as rustfmt lays one out. Three main.rs shapes judge
//! Clear here: a route to a new module outside the arm (a helper the
//! arm calls by a name that is no module), more than three lines from
//! any line that names a reached one; an early return added to
//! `async fn main` ahead of the dispatch, far from every arm; and a
//! change to a reached subcommand's FLAGS, which live in main.rs's clap
//! definitions (the `Prove` variant, `WorkflowAction`) far from any
//! line naming the module — `dry_run` given `ArgAction::SetFalse`, or
//! `unattended` losing its `requires` / `conflicts_with`. Moving each
//! covered subcommand's clap Args and dispatch into its own module (as
//! `tenant::dispatch` is) is the structural fix, a follow-up of the
//! re-review of 9fe4f350 (R2, R3). Every crate OUTSIDE boss-cli that a
//! covered module calls (`tenant.rs` reads boss_classes, boss_jobs,
//! boss_policy, …; `workflow.rs` boss_jobs) but the one in [`ALWAYS`]
//! — the probe rules prove applies before the forge runs a probe
//! unattended (F5): a car changing the others judges Clear here. A
//! module named only from a hub, a comment or a test module. A binary
//! the script is handed under a name it
//! never ties to boss (`B=$1; "$B" tenant check`). A CLI path in the
//! reason's MUTATING list: the closure is not traced per verb, so it
//! names only the verb files and their scripts.
//!
//! NOT A FINDING: TEST AND DOC EDITS (backlog 78576624, David
//! 2026-11-21: review capacity is the constraint — 42 of 43 cars that
//! could not board were on a review hold, and car 97ba7aa1, one
//! assertion inside factory.rs's `#[cfg(test)]` module, was held while
//! main stayed red). [`judge`] drops a changed path [`exempt`] clears
//! before any rule reads the change, so every door inherits it:
//!
//! 1. OUTSIDE [`CLI_SRC`], a test or a doc by its path — a `tests/`
//!    directory, `*_test.*`, `*.test.ts`, `*.spec.ts`, `apps/web/tests/`,
//!    `docs/`, a `*.md` under `crates/` or `apps/`. Under [`CLI_SRC`] no
//!    file is cleared by its name or by what declares it — a `tests.rs`
//!    keeps main's hold — because whether it reaches production is a
//!    fact about every incoming reference, which no reader here can list
//!    (review a32bb2b8: the tree `include!`s build-script output);
//! 2. a Rust source under [`CLI_SRC`] whose PRODUCTION HALF is
//!    byte-identical on both sides ([`only_test_bodies_changed`]): each
//!    side, parsed by `syn` ([`test_modules`]), with the body of every
//!    top-level `#[cfg(test)]` module replaced by one placeholder
//!    ([`test_skeleton`]) — the attribute, the `mod NAME {` line and the
//!    closing `}` line kept — and the two skeletons compared byte for
//!    byte. A side that does not parse makes no skeleton, and the file
//!    holds. One invariant, not a rule per hunk: three reviews (9c2161f3
//!    R1, 66d40a74 R3, 54cfd0e2 R4 and R5) each walked production code
//!    past a per-hunk or per-side rule, and any production byte that
//!    differs holds here, wherever any parse puts the braces.
//!
//! Rule 2 reads the source through ONE parse door ([`parsed`]), which
//! answers nothing for a text that opens with `#!` in any form: rustc
//! and syn read such a first line differently (54cfd0e2 R5), and the
//! refusal guards every reader (bf47e979 D1). A file the door refuses
//! has no skeleton, so it holds.
//!
//! Never under either rule ([`never_exempt`]): `infra/`, `examples/`,
//! `.claude/`, `.github/`, a repo-root file, [`ALWAYS`], [`ALWAYS_DIRS`],
//! a claimant or its prose source, every path [`closure`] covers (a
//! verb's `argv` may name a script in any tree), the crate root, a hub,
//! and the hold's own code ([`HOLD_OWN`]), test module and all.
//! `crates/core/boss-jobs/
//! src/probe.rs` is in [`ALWAYS`] and stays whole-file. An explicit
//! `--hold` and an item's trust mark hold as before; neither reads this.
//!
//! NO EVIDENCE IS NOT A PASS. A diff, a tree or a registry that cannot
//! be read answers [`Judgement::Unread`], which holds too: a hold nobody
//! needed costs one `boss release`, a missed one costs the review.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The ops runner's directory: every file here is covered.
pub(crate) const OPS_DIR: &str = "infra/ops/";

/// Where the verb registry lives, relative to the repo root — the
/// directory the ops runner reads its allowlist from.
pub(crate) const VERBS_DIR: &str = "infra/ops/verbs/";

/// Where the closure looks for the helpers and data a covered script
/// names: `infra/`, and `examples/`, whose seeds a MUTATING verb reads
/// as its delete set.
pub(crate) const CANDIDATES: [&str; 2] = ["infra/", "examples/"];

/// The boss CLI's module sources: listed beside [`CANDIDATES`], and
/// covered only through a subcommand a verb or a covered script runs —
/// never by the basename closure.
pub(crate) const CLI_SRC: &str = "crates/orchestrators/boss-cli/src/";

/// The CLI's shared plumbing, covered wholesale by no rule: nearly every
/// module names one of them, so following them holds nearly every CLI
/// car — 37%+ of 30 days' commits against ~19% without (b089661d). A
/// hub file is held only by its hunks, where they name the hold's own
/// code ([`HOLD_OWN`]). What a verb needed from `gate` — the system of
/// record's client — moved out to `sor_client`, which the closure
/// follows (backlog 76b846cd F3).
pub(crate) const CLI_HUBS: [&str; 2] = ["gate", "train"];

/// THE HOLD'S OWN CODE (backlog 76b846cd F6): the judge, the item-mark
/// refusal, and the two CLI doors that hold or refuse a car on it. A car
/// changing one could weaken the hold for every LATER car unreviewed
/// (never its own: main's binary judges it). Each is reached whatever
/// runs it, so the closure also holds what they call (`steps`'s hold
/// write, `review_verdict`'s release check); and a hub file — the gate's
/// call to the judge, the conductor's re-judge — is held when its hunks
/// name one ([`judge`]).
pub(crate) const HOLD_OWN: [&str; 4] = ["mutating_verb", "trust_boundary", "park", "rerail"];

/// Covered whatever names them. The packet protocol the runner answers,
/// which it names by kind (`ops-request`), never by file. And the probe
/// rules `boss prove --unattended` applies before the forge runs a
/// recorded probe (backlog 76b846cd F5): prove calls `boss_jobs::probe`,
/// another crate the closure does not read, so the file is named here
/// and a real-tree test fails if prove stops calling it.
pub(crate) const ALWAYS: [&str; 2] = [
    "infra/platform/workflows/ops-request.toml",
    "crates/core/boss-jobs/src/probe.rs",
];

// The launch implementation remains covered after moving out of the
// crate the module closure traces (68e53553). It keeps the CLI rule
// for exempting only edits within inline test bodies.
const LAUNCH_FILES: [&str; 8] = [
    "crates/orchestrators/boss-cli/src/launch_metadata.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/file_lock.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_binding.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_controller.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_environment.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_installation.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_job.rs",
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_metadata.rs",
];
const LAUNCH_CONTROLLER_SRC: &str =
    "crates/orchestrators/boss-dispatcher-handlers/src/launch_controller/";

fn launch_source(path: &str) -> bool {
    LAUNCH_FILES.contains(&path) || path.starts_with(LAUNCH_CONTROLLER_SRC)
}

/// Covered whatever names them, by DIRECTORY: every file under one, on
/// either side of the change, so a file added or deleted there holds too.
///
/// `infra/platform/harnesses/` (review f7f0b689, B1). A harness file says
/// what `boss dispatch --launch` executes — its argv, the actor it signs
/// as, its sandbox per profile, the environment it inherits — and nothing
/// names it by path: the launcher reads the directory. A car changing
/// only such a file judged Clear and would have boarded on its green.
pub(crate) const ALWAYS_DIRS: [&str; 1] = ["infra/platform/harnesses/"];

/// THE HOLD'S WIRING INSIDE THE HUBS (review 754a492b N1): the names a
/// hub's code gives the hold where it carries it — the judgement's
/// reason and finding, the bound and the stamp in `boss gate`, the
/// gate's `--hold` guard, the conductor's re-judge and the check that a
/// release's review vouches for the head. A hub hunk whose CODE (three
/// lines of context, no comment line) names one, or whose changed line
/// sits in a function of one of these names, holds ([`wires_the_hold`]).
/// Measured on the 686 commits of the bound's window: 115 touched a hub, 6
/// were held by the hold's module names alone, 9 with these. `hold`
/// alone was 29, every local a hub binds a hold to — so a hub edit to
/// the hold that names none of these, more than three lines from one
/// and outside these functions, judges Clear (NOT COVERED). A real-tree
/// test fails when a hub stops spelling one.
pub(crate) const HOLD_WIRING: [&str; 7] = [
    "hold_reason",
    "is_finding",
    "hold_bound",
    "hold_stamp",
    "hold_guard",
    "review_hold",
    "vouches_with_executor",
];

/// Does `code` name one of `names` as a whole identifier?
fn names_wiring(code: &str, names: &[&str]) -> bool {
    names.iter().any(|n| {
        code.match_indices(n).any(|(i, _)| {
            !code[..i].chars().next_back().is_some_and(is_ident)
                && !code[i + n.len()..].starts_with(is_ident)
        })
    })
}

/// The function a line of Rust declares, if it declares one.
fn fn_name(line: &str) -> Option<&str> {
    let rest = ["pub(crate) ", "pub(super) ", "pub "]
        .iter()
        .fold(line.trim_start(), |r, p| r.strip_prefix(p).unwrap_or(r));
    let rest = ["const ", "async ", "unsafe "]
        .iter()
        .fold(rest, |r, p| r.strip_prefix(p).unwrap_or(r));
    let name = rest.strip_prefix("fn ")?;
    let end = name.find(|c: char| !is_ident(c)).unwrap_or(name.len());
    (end > 0).then(|| &name[..end])
}

/// The function line `at` (1-based) of `text` sits in: the nearest line
/// at or above it that declares one. Over-approximated where it cannot
/// tell — a line after a function's end reads as inside it.
fn enclosing_fn(text: &str, at: usize) -> Option<&str> {
    text.lines().take(at).filter_map(fn_name).last()
}

/// PURE: does a hub file's diff (`hunks`, three lines of context) touch
/// the hold's wiring ([`HOLD_WIRING`]) — a code line of a hunk naming
/// one, or a changed line inside a function named one, read on the side
/// the line belongs to (`old` for a removed line, `new` for an added
/// one)?
fn wires_the_hold(hunks: &str, old: &str, new: &str) -> bool {
    let (mut o, mut n, mut in_hunk) = (0usize, 0usize, false);
    for line in hunks.lines() {
        if let Some(header) = line.strip_prefix("@@ -") {
            let start = |s: &str| {
                s.split(',')
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0)
            };
            let mut parts = header.split(' ');
            o = parts.next().map(start).unwrap_or(0);
            n = parts
                .next()
                .and_then(|p| p.strip_prefix('+'))
                .map(start)
                .unwrap_or(0);
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            continue;
        }
        let mut chars = line.chars();
        let mark = chars.next();
        let text = chars.as_str();
        if !text.trim_start().starts_with("//") && names_wiring(text, &HOLD_WIRING) {
            return true;
        }
        let within = match mark {
            Some(' ') => {
                o += 1;
                n += 1;
                None
            }
            Some('-') => {
                o += 1;
                enclosing_fn(old, o - 1)
            }
            Some('+') => {
                n += 1;
                enclosing_fn(new, n - 1)
            }
            _ => None,
        };
        if within.is_some_and(|f| HOLD_WIRING.contains(&f)) {
            return true;
        }
    }
    false
}

/// `boss gate`'s stamp of the hold onto its gate-run: `(reason, the
/// metadata merge)`, or `None` when it holds nothing or the run is dry.
/// Here, beside the judge, and not inline in the gate's hub: un-stamping
/// it in gate.rs judged Clear (review 754a492b N1, D2), and a change here
/// is a change to the hold's own code.
pub(crate) fn hold_stamp(hold: Option<&str>, bound: bool, dry: bool) -> Option<(String, Value)> {
    let reason = hold.filter(|_| !dry)?;
    Some((
        reason.to_string(),
        serde_json::json!({
            "hold": reason,
            // Null deletes a stale mark on a reused packet.
            boss_jobs::car::HOLD_UNBOUND: (!bound).then_some(true),
        }),
    ))
}

/// The item that asked for this, named in every reason the doors print.
const ITEM: &str = "backlog fdbb447e";

/// Does this verb spec SAY it changes a host? The word MUTATING in its
/// `about` (every such verb opens with it; the lints derive the roster
/// the same way) or `requires_approval: true`. It names paths in the
/// reason; it does not decide the hold.
pub(crate) fn is_mutating(spec: &Value) -> bool {
    spec.get("about")
        .and_then(Value::as_str)
        .is_some_and(|a| a.contains("MUTATING"))
        || spec.get("requires_approval").and_then(Value::as_bool) == Some(true)
}

/// One side of a change: every tracked file under [`CANDIDATES`] and
/// [`CLI_SRC`], by path, with its text (lossy — a binary is a name, not
/// a script).
pub(crate) type Side = BTreeMap<String, String>;

/// One verb file as one side holds it. `spec` is `None` when it does
/// not parse — a verb nobody can read is taken to be MUTATING.
struct Verb<'a> {
    path: &'a str,
    spec: Option<Value>,
}

impl Verb<'_> {
    fn mutating(&self) -> bool {
        self.spec.as_ref().is_none_or(is_mutating)
    }

    /// Every `argv` entry that is a path — `argv[0]` or behind an
    /// interpreter, a `{n}` placeholder never.
    fn runs(&self) -> Vec<String> {
        self.spec
            .as_ref()
            .and_then(|s| s.get("argv"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|a| a.contains('/'))
            .map(str::to_string)
            .collect()
    }
}

fn verbs(side: &Side) -> Vec<Verb<'_>> {
    side.iter()
        .filter(|(p, _)| p.starts_with(VERBS_DIR) && p.ends_with(".json"))
        .map(|(p, text)| Verb {
            path: p,
            spec: serde_json::from_str(text).ok(),
        })
        .collect()
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A file whose text the closure follows.
fn is_script(path: &str, text: &str) -> bool {
    let name = basename(path);
    name.ends_with(".sh")
        || name.ends_with(".bash")
        || name.ends_with(".py")
        || (!name.contains('.') && text.starts_with("#!"))
}

/// PURE: every path one side covers — [`OPS_DIR`], [`ALWAYS`], every
/// verb's path arguments, the closure over the scripts among them, and
/// the boss CLI modules a verb or a covered script runs.
pub(crate) fn covered(side: &Side) -> BTreeSet<String> {
    let mut covered = closure(side);
    let reached = reached(side, &covered);
    let Claimed {
        claimants, prose, ..
    } = claimed(side);
    covered.extend(claimants);
    covered.extend(prose);
    covered.extend(
        side.keys()
            .filter(|p| module_of(p).is_some_and(|m| reached.contains(m)))
            .cloned(),
    );
    covered
}

/// The sentence a file's own header writes to say every change to it
/// waits for an adversarial review — `infra/recovery/re-entry.toml`'s,
/// word for word, compared with comment leaders stripped, lines joined
/// and case folded, so a rewrap of the header does not unhold it.
pub(crate) const CLAIM: &str =
    "every change to this file is a credentials-area car and waits for an adversarial review";

/// The text of a file as one line of words: comment leaders (`#`,
/// `//`, `//!`, `///`) stripped, whitespace collapsed, lowercased.
fn prose_of(text: &str) -> String {
    text.lines()
        .map(|l| l.trim_start().trim_start_matches(['#', '/', '!']))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// PURE: the files under [`CANDIDATES`] whose text makes the [`CLAIM`],
/// and the CLI module each one's text names as the command that reads
/// it (the sheet's header: "`boss recovery sheet` reads this file") —
/// the renderer, which decides what the file's lines print and holds
/// the secret-shape tripwires, never a hub. ONE DEFINITION (CLAUDE.md
/// 9a, backlog 275d75af): the header's claim was the only list, and the
/// hold did not read it, so a car changing the printed sheet alone
/// boarded unheld.
fn claimed(side: &Side) -> Claimed {
    let modules = cli_modules(side);
    let claimants: Vec<(&String, &String)> = side
        .iter()
        // Under [`CANDIDATES`] only: this module spells the sentence as
        // a constant, and a Rust source quoting it is not a claimant.
        .filter(|(p, t)| {
            CANDIDATES.iter().any(|d| p.starts_with(d))
                && t.contains("review")
                && prose_of(t).contains(CLAIM)
        })
        .collect();
    let renderers = claimants
        .iter()
        .flat_map(|(_, t)| t.split("`boss ").skip(1))
        // Only the command the header says READS the file — a `boss
        // prove` named in a road's prose renders nothing.
        .filter(|rest| {
            rest.split_once('`')
                .is_some_and(|(_, after)| after.starts_with(" reads this file"))
        })
        .filter_map(|rest| rest.split([' ', '`']).next())
        .map(|sub| sub.replace('-', "_"))
        .filter(|sub| modules.contains(sub.as_str()) && !CLI_HUBS.contains(&sub.as_str()))
        .collect();
    let prose = claimants
        .iter()
        .flat_map(|(_, t)| prose_sources(t))
        .collect();
    Claimed {
        claimants: claimants.into_iter().map(|(p, _)| p.clone()).collect(),
        renderers,
        prose,
    }
}

/// What one side's [`CLAIM`] lends its hold to.
struct Claimed {
    /// The files whose own text makes the claim.
    claimants: BTreeSet<String>,
    /// The CLI module each names as the command that reads it.
    renderers: BTreeSet<String>,
    /// The files a claimant prints PROSE from ([`prose_sources`]).
    prose: BTreeSet<String>,
}

/// PURE: the files a claimant sheet prints PROSE from — the `file` of
/// every `[[road.line]]` that names `fields` (backlog 27272837, review
/// 818ac256 F1). Read off the claimant's own lines, never a list typed
/// here (CLAUDE.md 9a): today the dev-door JSON, whose `what`, `command`
/// and `why` print as sentences on the re-entry sheet, so a car editing
/// only that file changed printed prose with no review.
///
/// PROSE FROM A VALUE, by the line's shape: `fields` prints a list of
/// records field by field — free text. Every other read (a line's
/// `key` or `pattern`, a command's `with`, a road's `needs`) reads ONE
/// value — an address, a port, a tag — and stays unheld as backlog
/// 275d75af decided. The shape is only as good as what it resolves
/// to, so a real-tree test resolves every such read with the renderer
/// and fails on any that reads as a sentence (three or more words).
/// A claimant that does not parse lends nothing here; it is itself
/// held, and the other side of the change still names its sources.
fn prose_sources(text: &str) -> BTreeSet<String> {
    let Ok(doc) = toml::from_str::<toml::Value>(text) else {
        return BTreeSet::new();
    };
    doc.get("road")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|road| road.get("line").and_then(toml::Value::as_array))
        .flatten()
        .filter(|line| line.get("fields").is_some())
        .filter_map(|line| line.get("file").and_then(toml::Value::as_str))
        .map(str::to_string)
        .collect()
}

/// PURE: [`OPS_DIR`], [`ALWAYS`], every verb's path arguments, and the
/// basename closure over the scripts among them — `infra/` and
/// `examples/` only.
fn closure(side: &Side) -> BTreeSet<String> {
    let mut covered: BTreeSet<String> = side
        .keys()
        .filter(|p| p.starts_with(OPS_DIR) || ALWAYS_DIRS.iter().any(|d| p.starts_with(d)))
        .cloned()
        .collect();
    covered.extend(ALWAYS.iter().map(|p| p.to_string()));
    covered.extend(verbs(side).iter().flat_map(Verb::runs));
    let mut queue: Vec<String> = covered.iter().cloned().collect();
    while let Some(path) = queue.pop() {
        let Some(text) = side.get(&path).filter(|t| is_script(&path, t)) else {
            continue;
        };
        // The basename is inside the path, so one test answers both.
        let found: Vec<String> = side
            .keys()
            .filter(|c| {
                CANDIDATES.iter().any(|d| c.starts_with(d))
                    && !covered.contains(*c)
                    && names_file(text, basename(c))
            })
            .cloned()
            .collect();
        for c in found {
            covered.insert(c.clone());
            queue.push(c);
        }
    }
    covered
}

/// A character a file name is spelled with — one that, beside a name,
/// makes it part of a LONGER name.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Does `text` name the file `name` as a whole name — not as the tail
/// or head of a longer one? `cluster-deploy-lib.sh` names no `lib.sh`:
/// the substring rule read it as naming `infra/dev/hooks/lib.sh`, whose
/// text runs `boss dispatch` and `boss job`, and so held every car
/// touching those two modules by a coincidence of spelling (review of
/// 5cf58144, the over-matching third; backlog 76b846cd). A name after
/// `/`, a quote, a space or `=` is still a name, so a script that
/// sources `"$HERE/lib.sh"` still covers every `lib.sh` — the closure
/// stays over-approximated where a name really is ambiguous.
fn names_file(text: &str, name: &str) -> bool {
    !name.is_empty()
        && text.match_indices(name).any(|(i, _)| {
            !text[..i].chars().next_back().is_some_and(is_name_char)
                && !text[i + name.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// PURE: the CLI modules a verb's argv or a script in `closure` runs,
/// the renderer a claimant names, and the hold's own code
/// ([`HOLD_OWN`]) — and every module their CODE names, followed to a
/// fixed point, never into a hub (backlog 76b846cd F4: one level left
/// `git_auth`, the forge token's scoping, unheld two levels below
/// `prove --unattended`). A module named only in a comment or only by
/// a test module is not followed ([`code_of`]): it runs nothing in the
/// verb, and reading prose took the one-level set from 31 files to 59.
fn reached(side: &Side, closure: &BTreeSet<String>) -> BTreeSet<String> {
    let modules = cli_modules(side);
    let roots: Vec<String> = runs(side, closure, &modules)
        .into_iter()
        .chain(claimed(side).renderers)
        .chain(HOLD_OWN.iter().map(|m| m.to_string()))
        .collect();
    // What each root's arms in the crate root route to is run by it too
    // (review 754a492b B1): `--from-hook` is `dispatch_hook`.
    let main = side.get(CLI_MAIN).map(|t| code_of(t)).unwrap_or_default();
    let routed: Vec<String> = roots
        .iter()
        .flat_map(|m| {
            named_modules(&arms(&main, m))
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut reached: BTreeSet<String> = roots
        .into_iter()
        .chain(routed)
        .filter(|m| modules.contains(m.as_str()) && !CLI_HUBS.contains(&m.as_str()))
        .collect();
    let mut queue: Vec<String> = reached.iter().cloned().collect();
    while let Some(m) = queue.pop() {
        let code: String = side
            .iter()
            .filter(|(p, _)| module_of(p) == Some(m.as_str()))
            .map(|(_, t)| code_of(t))
            .collect();
        let found: Vec<String> = named_modules(&code)
            .into_iter()
            .filter(|n| modules.contains(n) && !CLI_HUBS.contains(n) && !reached.contains(*n))
            .map(str::to_string)
            .collect();
        for n in found {
            reached.insert(n.clone());
            queue.push(n);
        }
    }
    reached
}

/// The code of a Rust source, as the closure reads it for module names:
/// every line but a comment (`//`, `///`, `//!`), and no top-level
/// `#[cfg(test)]` module — from its `mod` line to the `}` that closes it
/// at column 0, as rustfmt writes it. Everything after that block is
/// read again. Over-approximated where it cannot tell: a string literal
/// is code, and a `}` at column 0 inside the test module ends the cut
/// early, reading more, never less.
fn code_of(text: &str) -> String {
    let spans = test_spans(text);
    let in_test = |n: usize| {
        spans
            .iter()
            .any(|s| n >= s.open && s.close.is_none_or(|c| n <= c))
    };
    text.lines()
        .enumerate()
        .filter(|(i, line)| !in_test(i + 1) && !line.trim_start().starts_with("//"))
        .flat_map(|(_, line)| [line, "\n"])
        .collect()
}

/// One top-level `#[cfg(test)]` module block as [`test_spans`] finds it:
/// the 1-based line of its `mod … {` and of the column-0 `}` that closes
/// it — `None` when no such line follows (unclosed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TestSpan {
    open: usize,
    close: Option<usize>,
}

/// THE CLOSURE'S TEST-MODULE SCANNER, read by [`code_of`] alone, which
/// drops these spans when it reads which modules a module NAMES. A span
/// opens on a `mod … {` line (`pub `/`pub(crate) ` allowed) right after a
/// line that is exactly `#[cfg(test)]`, and closes at the next line that
/// is exactly `}`, as rustfmt writes a top-level module. It is main's
/// rule, kept as it was so the closure (what the judge COVERS) does not
/// move with this change. It never decides that a hunk is test code:
/// [`test_bodies`] does, from a parse (review 66d40a74 R3).
fn test_spans(text: &str) -> Vec<TestSpan> {
    let mut spans: Vec<TestSpan> = Vec::new();
    let mut cfg_test = false;
    for (i, line) in text.lines().enumerate() {
        if let Some(open) = spans.last_mut().filter(|s| s.close.is_none()) {
            if line == "}" {
                open.close = Some(i + 1);
            }
            continue;
        }
        let item = line
            .trim_start_matches("pub(crate) ")
            .trim_start_matches("pub ");
        if cfg_test && item.starts_with("mod ") && line.ends_with('{') {
            spans.push(TestSpan {
                open: i + 1,
                close: None,
            });
            cfg_test = false;
            continue;
        }
        cfg_test = line == "#[cfg(test)]";
    }
    spans
}

/// PURE in what it answers: `read` applied to `text` parsed as a Rust
/// file, or `None` when syn cannot parse it. THE ONE PARSE DOOR, because
/// `span-locations` keeps every parsed file in a thread-local source map
/// that only grows, and the conductor re-judges parked cars on every
/// pass: an unbounded record. So `read` must turn spans into plain
/// numbers, the tree is dropped, and the thread's spans are released
/// before this returns — nothing a caller holds can outlive them.
///
/// It also answers nothing for a text that opens with `#!` in ANY form
/// after a byte-order mark. rustc strips a first line `#!` as a shebang
/// unless its next token is `[`, skipping only Pattern_White_Space and
/// comments, while syn skips any whitespace: so `#!` + U+00A0 + `[` is a
/// shebang to rustc and an inner attribute to syn, and the two read the
/// rest of the file differently (review 54cfd0e2 R5). The refusal sits
/// HERE, at the one door, so every reader holds (review bf47e979 D1: it
/// sat in one reader, and a shebang ancestor still declared a production
/// tests.rs for tests through another). An inner attribute is refused
/// with it; no CLI source opens with either.
fn parsed<T>(text: &str, read: impl FnOnce(&syn::File) -> T) -> Option<T> {
    if text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .starts_with("#!")
    {
        return None;
    }
    let answer = syn::parse_file(text).ok().map(|file| read(&file));
    proc_macro2::extra::invalidate_current_thread_spans();
    answer
}

/// Is an item gated by exactly `#[cfg(test)]` — compiled into the test
/// harness and nowhere else? Any other `cfg` is not this one.
fn is_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        matches!(&a.meta, syn::Meta::List(l)
            if l.path.is_ident("cfg") && l.tokens.to_string() == "test")
    })
}

/// PURE: every top-level `#[cfg(test)] mod NAME { … }` of `text`, as
/// `(NAME, the line of its opening brace, the line of its closing one)`,
/// 1-based and in file order — read by PARSING the source as Rust
/// ([`syn::parse_file`]), never by a lexer of our own (reviews 9c2161f3
/// R1 and 66d40a74 R3 walked production code past the hand lexer that
/// stood here). `None` — no answer, so nothing is test code — when the
/// parse door ([`parsed`]) answers nothing (a text syn cannot parse, or
/// one that opens with `#!`), and when a span carries no line.
fn test_modules(text: &str) -> Option<Vec<(String, usize, usize)>> {
    let modules = parsed(text, |file| {
        file.items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Mod(m) if is_cfg_test(&m.attrs) => {
                    m.content.as_ref().map(|(brace, _)| {
                        (
                            m.ident.to_string(),
                            brace.span.open().start().line,
                            brace.span.close().start().line,
                        )
                    })
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    })?;
    modules
        .iter()
        .all(|(_, open, close)| *open > 0 && close >= open)
        .then_some(modules)
}

/// PURE: the lines strictly between each test module's brace lines
/// ([`test_modules`]) — the BODIES — or none when the text has no answer.
/// Braces that share a line or sit on adjacent ones leave no body line.
/// Read by tests alone, the reviewers' among them, which print it: the
/// judge reads the whole skeleton ([`test_skeleton`]), never a body.
#[cfg(test)]
fn test_bodies(text: &str) -> Vec<(usize, usize)> {
    test_modules(text)
        .unwrap_or_default()
        .into_iter()
        .filter(|&(_, open, close)| close > open + 1)
        .map(|(_, open, close)| (open + 1, close - 1))
        .collect()
}

/// What a test module's body is replaced by in a [`test_skeleton`].
const BODY: &str = "\u{0}a #[cfg(test)] module body\u{0}\n";

/// PURE: the PRODUCTION half of a Rust source, byte for byte — `text`
/// with every [`test_bodies`] body replaced by [`BODY`] and everything
/// else kept as it stands, attribute, `mod NAME {` and closing `}` lines
/// included — beside the test modules' names; `None` when
/// [`test_modules`] has no answer. Lines are split at `\n` and keep their
/// endings (proc-macro2 counts lines as git does, by `\n` alone), so a
/// CRLF file compares as its bytes.
fn test_skeleton(text: &str) -> Option<(String, Vec<String>)> {
    let modules = test_modules(text)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut skeleton = String::with_capacity(text.len());
    let mut next = 1usize;
    for (_, open, close) in &modules {
        if *open < next || *close > lines.len() {
            return None;
        }
        skeleton.extend(lines[next - 1..*open].iter().copied());
        if *close > open + 1 {
            skeleton.push_str(BODY);
        }
        // Braces on one line: that line is copied once, already.
        next = (*close).max(open + 1);
    }
    skeleton.extend(lines.get(next - 1..).unwrap_or_default().iter().copied());
    Some((
        skeleton,
        modules.into_iter().map(|(name, ..)| name).collect(),
    ))
}

/// PURE: is the change from `old` to `new` to one Rust source confined
/// to the bodies of its top-level `#[cfg(test)]` modules? ONE INVARIANT,
/// not a rule per hunk (review 54cfd0e2 R4): two cars, each of whose
/// hunks sat inside a test body by its own side's parse, moved a
/// module's closing brace onto a line neither touched and handed
/// production code to the build. So the question is asked of the whole
/// production half at once. It is true only when both sides exist and
/// differ, both have a [`test_skeleton`], and the two skeletons' bytes —
/// every production byte — are IDENTICAL. Any production byte that
/// differs holds, wherever a parse puts the braces. The test modules'
/// names are compared too, as defence in depth only: a name sits on the
/// kept `mod` line, so a rename already changes the bytes (review
/// bf47e979 N10). Identical text listed in the diff changed something no
/// text shows (a mode, a file type): held.
fn only_test_bodies_changed(old: Option<&str>, new: Option<&str>) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    old != new
        && match (test_skeleton(old), test_skeleton(new)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
}

/// Trees no exemption reaches, whatever a file there is called: what the
/// ops runner and the gate run and what agents act on as prose
/// (`infra/` holds the prompts, briefs, rules and `drain.md`), the seeds
/// a MUTATING verb deletes by, the agent definitions and the forge's
/// workflows (backlog 78576624).
const NEVER_EXEMPT_DIRS: [&str; 4] = ["infra/", "examples/", ".claude/", ".github/"];

/// PURE: a path [`exempt`] never clears — under [`NEVER_EXEMPT_DIRS`], a
/// repo-root file (CLAUDE.md, AGENTS.md, Cargo.toml, …), [`ALWAYS`] and
/// [`ALWAYS_DIRS`], a [`CLAIM`] claimant or a file one prints prose from
/// on either side, the crate root, a hub (both keep their own hunk
/// rules), every file of the hold's own code ([`HOLD_OWN`]: the judge,
/// its tests and `mutating_verb/window.txt` included), and every path
/// [`closure`] covers on either side — above all a path a verb's `argv`
/// runs, which may live in ANY tree: a verb running `docs/run.sh` or a
/// `tests/` script was held on main and must stay held (review 9c2161f3
/// R2).
fn never_exempt(path: &str, sides: &[&Side]) -> bool {
    !path.contains('/')
        || NEVER_EXEMPT_DIRS.iter().any(|d| path.starts_with(d))
        || ALWAYS.contains(&path)
        || ALWAYS_DIRS.iter().any(|d| path.starts_with(d))
        || path == CLI_MAIN
        || module_of(path).is_some_and(|m| HOLD_OWN.contains(&m) || CLI_HUBS.contains(&m))
        || sides.iter().any(|s| {
            let c = claimed(s);
            c.claimants.contains(path) || c.prose.contains(path) || closure(s).contains(path)
        })
}

/// A test path by its name: a `tests/` directory, `*_test.*`,
/// `*.test.ts`, `*.spec.ts`, `apps/web/tests/`.
fn is_test_path(path: &str) -> bool {
    let name = basename(path);
    path.split('/').any(|s| s == "tests")
        || name.contains("_test.")
        || name.ends_with(".test.ts")
        || name.ends_with(".spec.ts")
        || path.starts_with("apps/web/tests/")
}

/// A doc by its place: `docs/`, or a `*.md` under `crates/` or `apps/`.
fn is_doc(path: &str) -> bool {
    path.starts_with("docs/")
        || (path.ends_with(".md") && (path.starts_with("crates/") || path.starts_with("apps/")))
}

/// PURE: is `path` — not [`never_exempt`] — no finding whatever it says
/// (backlog 78576624, David 2026-11-21: "we need to be getting more
/// efficient with our throughput")? Read off the two sides' text alone.
///
/// - Outside [`CLI_SRC`]: a test path or a doc ([`is_test_path`],
///   [`is_doc`]). What the judge covers there — a claimant's prose
///   source, [`ALWAYS`], and any path a verb's `argv` runs, which may sit
///   in any tree — [`never_exempt`] keeps.
/// - A Rust source under [`CLI_SRC`]: one whose production half is
///   byte-identical on both sides, so only the bodies of its top-level
///   `#[cfg(test)]` modules changed ([`only_test_bodies_changed`]) — car
///   97ba7aa1's shape, a fix inside factory.rs's test module held while
///   main stayed red. That is a fact about the file's own text, and
///   `#[cfg(test)]` gates the body wherever the file is compiled from.
/// - Nothing else under [`CLI_SRC`] — not a `tests.rs`, a file under
///   `tests/`, a test path or a doc (review a32bb2b8, the third look at
///   a fixture-loader exemption). Whether such a file reaches production
///   is a fact about every INCOMING reference — a `mod`, a `#[path`, an
///   `include!`, an `include_str!` — and no reader here can list them:
///   the tree already `include!`s files a build script writes into
///   `OUT_DIR` (`tenant.rs`, `harness.rs`), and a macro can spell a path
///   it is handed. Absence from an inventory is not evidence, so the
///   file keeps the hold it has on main.
fn exempt(path: &str, sides: &[&Side]) -> bool {
    fn text<'a>(side: Option<&&'a Side>, path: &str) -> Option<&'a str> {
        side.and_then(|s| s.get(path)).map(String::as_str)
    }
    let candidate = if !path.starts_with(CLI_SRC) && !launch_source(path) {
        is_test_path(path) || is_doc(path)
    } else {
        path.ends_with(".rs")
            && only_test_bodies_changed(text(sides.first(), path), text(sides.last(), path))
    };
    // Last: the claimant read parses every claimant on both sides.
    candidate && !never_exempt(path, sides)
}

/// Every module `text` names — `crate::m`, `super::m`, or a bare `m::`
/// that no path or identifier runs into — in one pass over its `::`s.
fn named_modules(text: &str) -> BTreeSet<&str> {
    let mut named = BTreeSet::new();
    for (i, _) in text.match_indices("::") {
        let before = &text[..i];
        let start = before
            .char_indices()
            .rev()
            .take_while(|(_, c)| is_ident(*c))
            .last()
            .map_or(i, |(j, _)| j);
        let ident = &text[start..i];
        if ident.is_empty() {
            continue;
        }
        if ident == "crate" || ident == "super" {
            let after = &text[i + 2..];
            let end = after.find(|c: char| !is_ident(c)).unwrap_or(after.len());
            if end > 0 {
                named.insert(&after[..end]);
            }
            // `use crate::{a, b as c, d::{e}}` names a, b and d (review
            // 754a492b N2: a grouped alias hid its module from the walk).
            if let Some(group) = after.strip_prefix('{') {
                named.extend(grouped(group));
            }
        }
        if !text[..start].ends_with(|c: char| is_ident(c) || c == ':') {
            named.insert(ident);
        }
    }
    named
}

/// The first identifier of each item of a `{…}` group — `group` is the
/// text after its opening brace — up to the brace that closes it: the
/// modules a grouped `use crate::{…}` imports, never the names inside a
/// nested group or after an `as`.
fn grouped(group: &str) -> Vec<&str> {
    fn lead(item: &str) -> &str {
        let item = item.trim_start();
        let end = item.find(|c: char| !is_ident(c)).unwrap_or(item.len());
        &item[..end]
    }
    let (mut items, mut depth, mut start) = (Vec::new(), 0usize, 0usize);
    for (k, c) in group.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => {
                items.push(lead(&group[start..k]));
                return items.into_iter().filter(|i| !i.is_empty()).collect();
            }
            '}' => depth -= 1,
            ',' if depth == 0 => {
                items.push(lead(&group[start..k]));
                start = k + 1;
            }
            _ => {}
        }
    }
    // Unclosed: read what is there, reading more, never less.
    items.push(lead(&group[start..]));
    items.into_iter().filter(|i| !i.is_empty()).collect()
}

/// PURE: the code of every arm of the crate root's dispatch that matches
/// the subcommand of module `m` — `Commands::Dispatch` for `dispatch` —
/// from the line that opens the arm to the next line at its indentation
/// that is not a closing brace, as rustfmt writes a `match`. It is what
/// the subcommand runs: `boss dispatch --from-hook` is routed by its arm
/// to `dispatch_hook::run`, which dispatch.rs never names (review
/// 754a492b B1).
fn arms(main: &str, m: &str) -> String {
    let opener = format!("Commands::{}", arm_of(m));
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut code = String::new();
    let mut within: Option<usize> = None;
    for line in main.lines() {
        let t = line.trim_start();
        if let Some(at) = within {
            let continues = t.is_empty()
                || indent(line) > at
                || (indent(line) == at && (t.starts_with('}') || t.starts_with(')')));
            if continues {
                code.push_str(line);
                code.push('\n');
                continue;
            }
            within = None;
        }
        if t.strip_prefix(opener.as_str())
            .is_some_and(|rest| !rest.starts_with(is_ident))
        {
            within = Some(indent(line));
            code.push_str(line);
            code.push('\n');
        }
    }
    code
}

/// A module's clap arm: `car_retire` is `CarRetire`.
fn arm_of(m: &str) -> String {
    m.split('_')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

/// PURE: the CLI subcommands a verb's argv or a script in `closure`
/// runs — the roots the closure walks from.
fn runs(side: &Side, closure: &BTreeSet<String>, modules: &BTreeSet<&str>) -> BTreeSet<String> {
    let argvs = verbs(side).into_iter().filter_map(|v| {
        v.spec
            .as_ref()
            .and_then(|s| s.get("argv"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
    });
    let scripts = closure
        .iter()
        .filter_map(|p| side.get(p).filter(|t| is_script(p, t)).cloned());
    argvs
        .chain(scripts)
        .flat_map(|text| subcommands(&text, modules))
        .collect()
}

/// The crate root: it declares the modules AND routes to them — the
/// clap arms (`Commands::Prove { .. } => …`) and the flag switches
/// (`if unattended { return prove::run_unattended(..) }`). Held only
/// when the diff's hunks name a reached module, because it is in ~112
/// of ~600 commits in 30 days (review of 5cf58144, finding 2). By this
/// rule 65 of those 112 hold, and 10 of the 65 were not held already by
/// a covered module file they also touched (measured 2026-09-29).
pub(crate) const CLI_MAIN: &str = "crates/orchestrators/boss-cli/src/main.rs";

/// Lines of context around each change in a CLI file left to its hunks
/// ([`hunk_judged`]), read by [`main_routes_to`]: a line added beside an
/// arm (`return evil::run()` just above `prove::run_unattended`) names
/// nothing reached itself.
const MAIN_CONTEXT: &str = "-U3";

/// PURE: do the hunks of a diff of [`CLI_MAIN`] — changed lines and
/// their context — name one of the `reached` modules, as `m::`,
/// `crate::m`, its declaration `mod m`, or its clap arm `Commands::M`
/// (`car_retire` is `CarRetire`)? Any `#[path` holds on its own: it
/// re-points a module's source at a file nothing else names. Hunk
/// headers and file headers are not read.
fn main_routes_to(hunks: &str, reached: &BTreeSet<String>) -> bool {
    let body: String = hunks
        .lines()
        .filter(|l| {
            !(l.starts_with("@@")
                || l.starts_with("+++")
                || l.starts_with("---")
                || l.starts_with("diff ")
                || l.starts_with("index "))
        })
        .collect::<Vec<_>>()
        .join("\n");
    // `#[path = "evil.rs"] mod prove;` swaps a module's whole source
    // under its own name, and the file it names may be any file at all:
    // a `#[path` anywhere in the hunks holds (re-review of 9fe4f350, R1).
    if body.contains("#[path") {
        return true;
    }
    let whole = |needle: &str| {
        body.match_indices(needle).any(|(i, _)| {
            !body[..i].chars().next_back().is_some_and(is_ident)
                && !body[i + needle.len()..].starts_with(is_ident)
        })
    };
    let named = named_modules(&body);
    reached.iter().any(|m| {
        named.contains(m.as_str())
            || whole(&format!("mod {m}"))
            || whole(&format!("Commands::{}", arm_of(m)))
    })
}

/// The CLI files `judged` leaves for their hunks to decide: every
/// changed file under [`CLI_SRC`] it did not hold — the crate root, a
/// hub file, and any module nothing reaches. An unread judgement holds
/// already and asks for none.
fn hunk_judged(judged: &Judgement, changed: &[String]) -> Vec<String> {
    let held: &[String] = match judged {
        Judgement::Touches { paths, .. } => paths,
        Judgement::Clear => &[],
        Judgement::Unread(_) => return Vec::new(),
    };
    changed
        .iter()
        .filter(|p| p.starts_with(CLI_SRC) && !held.contains(p))
        .cloned()
        .collect()
}

/// PURE: `judged`, with each file of `hunks` — `(path, its -U3 diff)`,
/// for the files [`hunk_judged`] names — added to what it touches when
/// its hunks name what it must not move unreviewed: for [`CLI_MAIN`], a
/// module the closure reaches on either side (it routes to them); for
/// any other file — a hub, an unreached module — the hold's own code
/// ([`HOLD_OWN`]), so the gate's call to the judge and the conductor's
/// re-judge hold without holding either hub wholesale (backlog 76b846cd
/// F6); and for a hub, the hold's wiring there too ([`wires_the_hold`],
/// review 754a492b N1). `sides` is `[base, tip]`, as [`judge`] reads them.
fn with_hunks(judged: Judgement, sides: &[&Side], hunks: &[(String, String)]) -> Judgement {
    if hunks.is_empty() {
        return judged;
    }
    let reached: BTreeSet<String> = sides.iter().flat_map(|s| reached(s, &closure(s))).collect();
    let own: BTreeSet<String> = HOLD_OWN.iter().map(|m| m.to_string()).collect();
    fn text<'a>(side: Option<&&'a Side>, path: &str) -> &'a str {
        side.and_then(|s| s.get(path))
            .map(String::as_str)
            .unwrap_or_default()
    }
    let held: Vec<String> = hunks
        .iter()
        .filter(|(path, diff)| {
            if path == CLI_MAIN {
                return main_routes_to(diff, &reached);
            }
            let hub = module_of(path).is_some_and(|m| CLI_HUBS.contains(&m));
            main_routes_to(diff, &own)
                || (hub
                    && wires_the_hold(diff, text(sides.first(), path), text(sides.last(), path)))
        })
        .map(|(path, _)| path.clone())
        .collect();
    if held.is_empty() {
        return judged;
    }
    match judged {
        Judgement::Clear => Judgement::Touches {
            paths: held,
            mutating: Vec::new(),
        },
        Judgement::Touches {
            mut paths,
            mutating,
        } => {
            paths.extend(held);
            paths.sort();
            paths.dedup();
            Judgement::Touches { paths, mutating }
        }
        unread => unread,
    }
}

/// The module a path under [`CLI_SRC`] belongs to — `x` for `x.rs` and
/// for anything under `x/`. The crate root is no module: it routes to
/// every one, so it is judged by its hunks ([`CLI_MAIN`]), not wholesale.
fn module_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(CLI_SRC)?;
    let name = rest.split('/').next()?;
    let name = name.strip_suffix(".rs").unwrap_or(name);
    (!name.is_empty() && name != "main" && name != "lib").then_some(name)
}

/// Every module name the side's [`CLI_SRC`] listing holds.
fn cli_modules(side: &Side) -> BTreeSet<&str> {
    side.keys().filter_map(|p| module_of(p)).collect()
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The CLI modules `text` runs: a word that is the binary — `boss`, a
/// path ending `/boss`, or an expansion of it ([`names_the_binary`]) —
/// followed by a word that names a module (a hyphen read as `_`).
/// Words split where the shell splits a command (`$(`, `;`, `|`, `&&`,
/// backticks), quotes stripped, so `out=$("$cli" tenant check` is read
/// as `$cli tenant`. A comment line runs nothing and is skipped.
fn subcommands(text: &str, modules: &BTreeSet<&str>) -> Vec<String> {
    let words: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .flat_map(|l| {
            l.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '`'))
        })
        .map(|w| w.trim_matches(|c| c == '"' || c == '\''))
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .filter(|w| w[0] == "boss" || w[0].ends_with("/boss") || names_the_binary(text, w[0]))
        .map(|w| w[1].replace('-', "_"))
        .filter(|sub| modules.contains(sub.as_str()))
        .collect()
}

/// Is `word` a shell expansion of the binary? `$X`, `${X…}` whose
/// name or default says boss (`$BOSS_BIN`, `${BOSS_CLI:-boss}`), or
/// whose name the script assigns on a line that says boss
/// (`CLI="${BOSS_CLI:-boss}"`, `local … cli="${BOSS_CLI:-boss}"`).
fn names_the_binary(text: &str, word: &str) -> bool {
    let Some(rest) = word.strip_prefix('$') else {
        return false;
    };
    let rest = rest.strip_prefix('{').unwrap_or(rest);
    let name: String = rest.chars().take_while(|c| is_ident(*c)).collect();
    if name.is_empty() {
        return false;
    }
    if word.to_ascii_lowercase().contains("boss") {
        return true;
    }
    let assign = format!("{name}=");
    text.lines().any(|line| {
        line.contains("boss")
            && line.match_indices(&assign).any(|(i, _)| {
                !line[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| is_ident(c) || c == '$' || c == '{')
            })
    })
}

/// What a car's diff says about the ops verbs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Judgement {
    /// It touches nothing covered.
    Clear,
    /// It touches `paths`; `mutating` is the subset that is a verb
    /// saying MUTATING, or a path such a verb runs.
    Touches {
        paths: Vec<String>,
        mutating: Vec<String>,
    },
    /// The diff, a tree or the registry could not be read; the cause.
    Unread(String),
}

/// PURE: judge `changed` against both sides. A pair of sides with no
/// verb at all is the registry MOVED, not a car that touches none: a
/// judgement over nothing would pass every car.
pub(crate) fn touched(changed: &[String], sides: &[&Side]) -> Judgement {
    if sides.iter().all(|s| verbs(s).is_empty()) {
        return Judgement::Unread(format!(
            "no side of the change holds a verb under {VERBS_DIR} — the registry moved, and a \
             judgement over nothing would pass every car"
        ));
    }
    let covers: BTreeSet<String> = sides.iter().flat_map(|s| covered(s)).collect();
    let acts: BTreeSet<String> = sides
        .iter()
        .flat_map(|s| {
            verbs(s)
                .into_iter()
                .filter(Verb::mutating)
                .flat_map(|v| {
                    let mut named = v.runs();
                    named.push(v.path.to_string());
                    named
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let paths: Vec<String> = changed
        .iter()
        .filter(|p| covers.contains(*p) || launch_source(p))
        .cloned()
        .collect();
    if paths.is_empty() {
        return Judgement::Clear;
    }
    Judgement::Touches {
        mutating: paths
            .iter()
            .filter(|p| acts.contains(*p))
            .cloned()
            .collect(),
        paths,
    }
}

impl Judgement {
    /// A FINDING: the diff was read and touches what a review must see.
    /// An unread diff holds too, but it is not a finding — it is judged
    /// again, never sent to a reviewer (backlog b7b02024, review F1).
    pub(crate) fn is_finding(&self) -> bool {
        matches!(self, Judgement::Touches { .. })
    }

    /// THE predicate: the hold this car waits under, or `None` when it
    /// may board on its green alone. Plain text, no quote a shell would
    /// read: it is printed beside the `--hold` a builder might retype.
    pub(crate) fn hold_reason(&self) -> Option<String> {
        match self {
            Judgement::Clear => None,
            Judgement::Touches { paths, mutating } => Some(format!(
                "touches an ops verb, what a verb runs, the runner, a harness file, the \
                 code of the hold itself, or a file that claims a review, its renderer, or a \
                 file it prints prose from ({}){}: waits for its \
                 adversarial review; boss release records the RELEASE verdict ({ITEM})",
                paths.join(", "),
                if mutating.is_empty() {
                    String::new()
                } else {
                    format!(" — MUTATING: {}", mutating.join(", "))
                }
            )),
            Judgement::Unread(why) => Some(format!(
                "whether its diff touches an ops verb could not be read ({why}): held until \
                 someone reads it; boss release once they have ({ITEM})"
            )),
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("no stderr")
        ))
    }
}

/// Every object `rev:<path>` names, in one `git cat-file --batch` —
/// `None` for a path git answers `missing`.
fn cat_batch(repo: &Path, rev: &str, paths: &[&str]) -> Result<Vec<Option<String>>, String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run git cat-file: {e}"))?;
    let input: String = paths.iter().map(|p| format!("{rev}:{p}\n")).collect();
    let mut stdin = child.stdin.take().ok_or("git cat-file took no stdin")?;
    // Written from a thread: a batch larger than the pipe would block
    // the write while git blocks on the unread output.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git cat-file: {e}"))?;
    writer
        .join()
        .map_err(|_| "git cat-file: the writer panicked".to_string())?
        .map_err(|e| format!("git cat-file: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git cat-file: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut rest: &[u8] = &out.stdout;
    let mut blobs = Vec::with_capacity(paths.len());
    for path in paths {
        let eol = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| format!("git cat-file: the answer for {path} is cut short"))?;
        let header = String::from_utf8_lossy(&rest[..eol]).into_owned();
        rest = &rest[eol + 1..];
        if header.ends_with(" missing") {
            blobs.push(None);
            continue;
        }
        let size: usize = header
            .rsplit(' ')
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("git cat-file: unreadable header {header:?}"))?;
        let body = rest
            .get(..size)
            .ok_or_else(|| format!("git cat-file: {path} is cut short"))?;
        blobs.push(Some(String::from_utf8_lossy(body).into_owned()));
        rest = rest.get(size + 1..).unwrap_or_default();
    }
    Ok(blobs)
}

/// The [`Side`] `rev` holds.
fn side_at(repo: &Path, rev: &str) -> Result<Side, String> {
    let mut args = vec!["ls-tree", "-r", "-z", "--name-only", rev, "--"];
    args.extend(CANDIDATES);
    args.push(CLI_SRC);
    args.extend(LAUNCH_FILES);
    args.push(LAUNCH_CONTROLLER_SRC);
    let listed = git(repo, &args)?;
    let paths: Vec<&str> = listed.split('\0').filter(|p| !p.is_empty()).collect();
    let blobs = cat_batch(repo, rev, &paths)?;
    Ok(paths
        .into_iter()
        .zip(blobs)
        .filter_map(|(p, b)| b.map(|text| (p.to_string(), text)))
        .collect())
}

/// Read the car's diff `base..tip` in `repo` and judge it. `base` is
/// the car's merge-base with main, so the diff is the car's own change
/// and not what main did since. An empty `base` is an unread diff.
pub(crate) fn judge(repo: &Path, base: &str, tip: &str) -> Judgement {
    if base.trim().is_empty() {
        return Judgement::Unread("the car's base with main could not be resolved".into());
    }
    let read = || -> Result<Judgement, String> {
        let diff = git(
            repo,
            &["diff", "--no-renames", "-z", "--name-only", base, tip, "--"],
        )?;
        let changed: Vec<String> = diff
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect();
        if changed.is_empty() {
            return Ok(Judgement::Clear);
        }
        let (old, new) = (side_at(repo, base)?, side_at(repo, tip)?);
        // TEST AND DOC EDITS ARE NO FINDING (backlog 78576624): every
        // door reads this judge, so the narrowing is made once, here,
        // off the two trees the judge already holds.
        let changed: Vec<String> = changed
            .into_iter()
            .filter(|path| !exempt(path, &[&old, &new]))
            .collect();
        let judged = touched(&changed, &[&old, &new]);
        let hunks = hunk_judged(&judged, &changed)
            .into_iter()
            .map(|path| {
                let diff = git(
                    repo,
                    &["diff", "--no-renames", MAIN_CONTEXT, base, tip, "--", &path],
                )?;
                Ok((path, diff))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(with_hunks(judged, &[&old, &new], &hunks))
    };
    read().unwrap_or_else(Judgement::Unread)
}

/// `boss gate`'s half: the hold the gate stamps. A park-intent gate
/// whose diff the predicate holds carries the predicate's reason —
/// APPENDED to a `--hold` it was given, so the reviewer reads both why
/// a person held it and what the diff touches. A gate with no park
/// intent files no car, so it stamps none of its own — a hold there
/// would read its forgotten green as deliberately waiting.
pub(crate) fn gate_hold(
    given: Option<String>,
    park_intent: bool,
    judged: &Judgement,
) -> Option<String> {
    match (given, judged.hold_reason().filter(|_| park_intent)) {
        (Some(given), Some(reason)) => Some(format!("{given}; {reason}")),
        (given, reason) => given.or(reason),
    }
}

/// The dock's half, PURE: the write that holds a docked `car` under
/// `reason` — `(path, body)` for the review step's merge door, the
/// write `boss hold` makes (`steps::hold_patch`) — or `None` when the
/// car is held already, whose reason then stands. A car with no open
/// review step cannot carry the hold, and that is a refusal: a door
/// that cannot hold the car must not make it boardable.
pub(crate) fn car_hold_write(car: &Value, reason: &str) -> Result<Option<(String, Value)>, String> {
    let review = crate::steps::holdable(car)?;
    let review_md = review.get("metadata").unwrap_or(&Value::Null);
    if boss_jobs::stranded::marked(review_md, "hold").is_some() {
        return Ok(None);
    }
    let car_id = car.get("id").and_then(Value::as_str).unwrap_or_default();
    let step_id = review.get("id").and_then(Value::as_str).unwrap_or_default();
    if car_id.is_empty() || step_id.is_empty() {
        return Err("the car or its review step carries no id to write the hold to".into());
    }
    Ok(Some((
        format!("/api/jobs/{car_id}/steps/{step_id}/metadata"),
        crate::steps::hold_patch(review_md, reason),
    )))
}

/// Where a review hold records the car head it was judged at, beside
/// `hold` on the review step (design 7cedfa29 D2) — core's one spelling.
pub(crate) const HOLD_SHA: &str = boss_jobs::car::HOLD_SHA;

/// THE CONDUCTOR'S HALF — the one road every car travels (backlog
/// b7b02024 finding 8, design 7cedfa29 D1). The CLI doors above judge a
/// car only when a car comes through them; an older installed binary, a
/// hand-PATCHed park intent, the conductor's own dock re-gate and the
/// dispatcher's rerail-a-car rule all reach the dock without them, and
/// `parked_ready` read only the marker, so such a car boarded unheld.
/// The conductor re-judges every parked car's diff where it boards.
///
/// PURE, with the judge handed in lazily. A RELEASE IS A RECORD BOUND TO
/// A HEAD (design 7cedfa29 D6, backlog b7b02024 finding 7):
///
/// - a release recorded at THIS head is checked against the review it
///   names ([`Dock::Check`] — one GET, `review_verdict::vouches`), and
///   nothing is judged: the review read this diff;
/// - a release recorded at another head is no release of this one —
///   the car is held for a re-review;
/// - a car that carries a [`HOLD_SHA`] and no release was held for its
///   review and cleared without one (a bare `boss release`, a raw
///   metadata PATCH) — held again;
/// - any other car is judged, and a clear diff boards.
///
/// A CAR PAST ITS REVIEW ON A PROTOCOL WITH ITS OWN RELEASE STEP boards on
/// the release that step records, at this head and no other, whatever its
/// diff (backlog 74515a2c, `car_release::boards_on_its_release`).
///
/// None of this asks WHO wrote a key: every agent signs as
/// `agent-claude` and the shared token lets anyone type any actor, so
/// the check stands on a sha and an artifact instead.
///
/// A RELEASE SURVIVES THE DOCK'S OWN REPLAY, AND NOTHING ELSE (review
/// F3). The dock re-gate replays a released car onto main, or merges main
/// into one that has merged it before (28eedb03), and so gives it a new
/// head; re-holding it there would ask for a second review of
/// a mechanical rebase every time main moved. The release is carried
/// only when the car's re-gate stamp records the replay FROM the
/// release's head TO this one and `same_change(from, to)` proves the
/// resulting tree is the reviewed change on the new base. Anything else
/// is a new head.
///
/// ONLY A FINDING BINDS A HOLD TO A HEAD (review F1). A hold the judge
/// placed because it could not READ the diff (a git blip) is written
/// without [`HOLD_SHA`] (`Dock::Hold { bind: false }`), so clearing it
/// sends the car back to the judge rather than to a reviewer.
pub(crate) fn dock(
    car: &Value,
    head: &str,
    judge: impl FnOnce() -> Judgement,
    same_change: impl FnOnce(&str, &str) -> Result<String, String>,
) -> Dock {
    let at = |why: String| Dock::Hold {
        reason: format!("conductor re-judge at {}: {why}", short(head)),
        bind: true,
    };
    if let Err(why) = boss_jobs::car_release::boards_on_its_release(car, head) {
        return at(why);
    }
    let review_md =
        boss_jobs::car::find_step(car, boss_jobs::car::REVIEW_SLUG, boss_jobs::car::REVIEW)
            .and_then(|s| s.get("metadata"))
            .unwrap_or(&Value::Null);
    if let Some(release) = crate::review_verdict::release_on(car) {
        let check = |carry: Option<String>| Dock::Check {
            review: release.review.to_string(),
            reviewed: release.reviewed.to_string(),
            carry,
        };
        if head.is_empty() || release.review.is_empty() {
            return at(format!(
                "its release names no review, or its head could not be read ({ITEM_B7})"
            ));
        }
        // A cross-head release is tentative until the conductor checks
        // the resulting Git tree in its own clone (`same_change`).
        // This runs on every pass, including after the release door has
        // recorded the candidate at the current head (aedf1a8d F1).
        if release.sha == head {
            if release.reviewed == head {
                return check(None);
            }
            return match same_change(release.reviewed, head) {
                Ok(_) => check(None),
                Err(why) => at(format!(
                    "its release names a review of {}, not of this head, and {why}: waits for \
                     a review of this head; boss review, then boss release --review ({ITEM_B7})",
                    short(release.reviewed)
                )),
            };
        }
        let replayed = crate::train::dock_regate::RegateStamp::of(car)
            .is_some_and(|s| s.head == head && s.from == release.sha);
        let why_not = if replayed {
            match same_change(release.reviewed, head) {
                Ok(tree) => return check(Some(tree)),
                Err(why) => format!("the dock replayed it, but {why}"),
            }
        } else {
            "no dock replay records this head as a replay of that one".to_string()
        };
        return at(format!(
            "released at {}, head is {} ({why_not}): waits for a review of this head; boss \
             review, then boss release --review ({ITEM_B7})",
            short(release.sha),
            short(head)
        ));
    }
    if let Some(held_at) = review_md
        .get(HOLD_SHA)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return at(format!(
            "held for its review at {} and cleared with no release naming a review: boss \
             review, then boss release --review ({ITEM_B7})",
            short(held_at)
        ));
    }
    let judged = judge();
    match judged.hold_reason() {
        Some(r) => Dock::Hold {
            reason: format!("conductor re-judge at {}: {r}", short(head)),
            bind: judged.is_finding(),
        },
        None => Dock::Board,
    }
}

/// What the dock does with a parked car.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dock {
    /// It boards on its green.
    Board,
    /// Its release names `review`, which read `reviewed`: it boards when
    /// that run's recorded verdict vouches for the car at `reviewed`.
    /// `carry` is the tree the conductor independently verified for the
    /// dock replay. The conductor then records the release at this head.
    Check {
        review: String,
        reviewed: String,
        carry: Option<String>,
    },
    /// It is held, for this reason. `bind`: the hold records the head it
    /// was judged at ([`HOLD_SHA`]) — true for a finding and for a
    /// release that does not stand, false for a diff that could not be
    /// read, which is judged again once the hold is cleared.
    Hold { reason: String, bind: bool },
}

/// Verify the resulting tree against the reviewed head in the conductor's
/// clone (aedf1a8d F1), and the order of the car's commits where both heads
/// have a patch-id list. The three-way merge applies the reviewed head's
/// net change to the candidate base without moving a ref or consulting the
/// worktree, so it judges a replay and a merge-forward of main alike. A
/// conflicting or ambiguous replay cannot stand for a review of the result.
pub(crate) fn same_change(repo: &Path, main: &str, from: &str, to: &str) -> Result<String, String> {
    let is_oid = |sha: &str| {
        sha.len() == 40
            && sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    if !is_oid(from) || !is_oid(to) {
        return Err("the replay needs two full commit IDs".to_string());
    }
    let main = git(
        repo,
        &["rev-parse", "--verify", &format!("{main}^{{commit}}")],
    )?;
    let from_base = git(repo, &["merge-base", "--all", main.trim(), from])?;
    let to_base = git(repo, &["merge-base", "--all", main.trim(), to])?;
    if !is_oid(from_base.trim()) || !is_oid(to_base.trim()) {
        return Err("the replay bases are ambiguous".to_string());
    }
    // Pin the original base of the reviewed delta. In particular, never
    // let merge-tree choose a different base from a divergent lineage.
    let replay_base = git(repo, &["merge-base", "--all", to_base.trim(), from])?;
    if replay_base != from_base {
        return Err("the reviewed change has a different base for this replay".to_string());
    }
    let restored = git(
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "--no-messages",
            to_base.trim(),
            from,
        ],
    )
    .map_err(|why| format!("the reviewed change could not be replayed cleanly ({why})"))?;
    let candidate = git(repo, &["rev-parse", "--verify", &format!("{to}^{{tree}}")])?;
    if !is_oid(restored.trim()) || restored != candidate {
        return Err("the car's tree differs from the replay of the reviewed change".to_string());
    }
    // THE TREE IS THE PROOF; the ordered list adds the commits' sequence,
    // and only where both heads have one. A range with a merge of main or
    // an empty commit has none, and the dock replays such cars itself: a
    // missing list is no evidence of a change, and refusing on it re-held
    // 56 of the 164 releases the dock had carried (review 07956294 F1).
    let ids = |head| crate::freshness::car_patch_ids(repo, main.trim(), head);
    if let (Ok(read_ids), Ok(live_ids)) = (ids(from), ids(to))
        && read_ids != live_ids
    {
        return Err("the car's ordered patch-ids changed in the replay".to_string());
    }
    Ok(candidate.trim().to_string())
}

/// The item the dock's release rule answers.
const ITEM_B7: &str = "backlog b7b02024";

fn short(sha: &str) -> &str {
    &sha[..12.min(sha.len())]
}

/// The dock's write, PURE: [`car_hold_write`] with the head it was
/// judged at recorded beside the marker, in the same one-body merge, so
/// the hold and the head it names cannot land apart. `head` is `None`
/// for a hold that is not a review's — a diff that could not be read —
/// which must be judged again once cleared, not reviewed (review F1).
///
/// A hold standing on the car's own Release step is the brake, and stands:
/// `None`, so the caller moves its head with the re-gate's own write
/// (`car::carried_hold`, backlog 74515a2c).
pub(crate) fn review_hold_write(
    car: &Value,
    reason: &str,
    head: Option<&str>,
) -> Result<Option<(String, Value)>, String> {
    if boss_jobs::car_release::release_phase(car)
        .is_some_and(|step| boss_jobs::stranded::marked(&step["metadata"], "hold").is_some())
    {
        return Ok(None);
    }
    let write = match car_hold_write(car, reason)? {
        Some(write) => Some(write),
        None => {
            // afc5147c: a green repair refreshes the held head, while
            // the existing reason remains the reason for the brake.
            if head.is_none() || boss_jobs::car_release::hold_sha(car) == head {
                return Ok(None);
            }
            let review = crate::steps::holdable(car)?;
            let car_id = car.get("id").and_then(Value::as_str).unwrap_or_default();
            let step_id = review.get("id").and_then(Value::as_str).unwrap_or_default();
            if car_id.is_empty() || step_id.is_empty() {
                return Err("the car or its review step carries no id to write the hold to".into());
            }
            let md = review.get("metadata").unwrap_or(&Value::Null);
            let existing = boss_jobs::stranded::marked(md, "hold").unwrap_or_else(|| reason.into());
            Some((
                format!("/api/jobs/{car_id}/steps/{step_id}/metadata"),
                crate::steps::hold_patch(md, &existing),
            ))
        }
    };
    Ok(write.map(|(path, mut body)| {
        if let Some(head) = head {
            body[HOLD_SHA] = Value::String(head.to_string());
        }
        (path, body)
    }))
}

/// [`judge`] a car at `tip` against `main` in `repo`: the base is their
/// merge-base, so the diff is the car's own change and not what main
/// did since. A tip or a base git cannot resolve is an unread diff —
/// held, never clear.
pub(crate) fn judge_on_main(repo: &Path, main: &str, tip: &str) -> Judgement {
    if tip.trim().is_empty() {
        return Judgement::Unread("the car's head could not be read".into());
    }
    match git(repo, &["merge-base", main, tip]) {
        Ok(base) => judge(repo, base.trim(), tip),
        Err(e) => Judgement::Unread(format!("the car's base with {main}: {e}")),
    }
}

/// `boss park`'s refusal: a car the predicate holds is not parked by
/// the verb that cannot hold it. `None` when the judgement is clear.
pub(crate) fn park_refusal(branch: &str, judged: &Judgement) -> Option<String> {
    let reason = judged.hold_reason()?;
    Some(format!(
        "boss park: REFUSED — {branch} {reason}. This verb files and refreshes cars without \
         a hold, so a car parked here would board before that review. Park it through the \
         doors that hold it: `boss gate {branch} --wait --park-*` (the car is filed HELD), or, \
         for a car already at the dock, a re-gate and then `boss rerail <car> --finish`"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn car(review: Value) -> Value {
        json!({ "id": "c0ffee00-0000-0000-0000-000000000000", "kind": "ship-a-change",
                "status": "open", "steps": [review] })
    }

    fn review(status: &str, md: Value) -> Value {
        json!({ "id": "5e5e5e5e", "title": boss_jobs::car::REVIEW,
                "spec_slug": boss_jobs::car::REVIEW_SLUG, "status": status, "metadata": md })
    }

    fn paths(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    fn side(files: &[(&str, &str)]) -> Side {
        files
            .iter()
            .map(|(p, t)| (p.to_string(), t.to_string()))
            .collect()
    }

    fn verb(about: &str, argv: &[&str]) -> String {
        json!({ "about": about, "hosts": ["forge"], "argv": argv }).to_string()
    }

    fn touches(p: &[&str], m: &[&str]) -> Judgement {
        Judgement::Touches {
            paths: paths(p),
            mutating: paths(m),
        }
    }

    /// A HARNESS FILE IS HELD (review f7f0b689, B1). A file under
    /// infra/platform/harnesses decides what `boss dispatch --launch`
    /// executes, as which actor, with which sandbox and environment, and
    /// a car changing ONLY such a file — or adding or deleting one — used
    /// to judge Clear and board on its green.
    #[test]
    fn a_car_that_changes_only_a_harness_file_is_held() {
        let df = verb("read: disk", &["df"]);
        let without = side(&[("infra/ops/verbs/df.json", &df)]);
        let with = side(&[
            ("infra/ops/verbs/df.json", &df),
            (
                "infra/platform/harnesses/codex-exec.toml",
                "id = \"codex-exec\"\n",
            ),
            ("infra/platform/stations/repair.toml", "name = \"repair\"\n"),
        ]);
        let file = "infra/platform/harnesses/codex-exec.toml";
        for (what, before, after) in [
            ("changed", &with, &with),
            ("added", &without, &with),
            ("deleted", &with, &without),
        ] {
            let judged = touched(&paths(&[file]), &[before, after]);
            assert_eq!(judged, touches(&[file], &[]), "{what}");
            let hold = judged.hold_reason().expect("held");
            assert!(
                hold.contains(file) && hold.contains("harness"),
                "{what}: {hold}"
            );
        }
        // The neighbouring registry data is not swept in with it.
        assert_eq!(
            touched(
                &paths(&["infra/platform/stations/repair.toml"]),
                &[&with, &with]
            ),
            Judgement::Clear
        );
    }

    #[test]
    fn the_dock_holds_an_unheld_car_on_its_review_step_and_leaves_a_held_one_alone() {
        let (path, body) = car_hold_write(&car(review("ready", json!({}))), "touches x")
            .expect("an open review takes the hold")
            .expect("an unheld car owes the write");
        assert_eq!(
            path,
            "/api/jobs/c0ffee00-0000-0000-0000-000000000000/steps/5e5e5e5e/metadata"
        );
        assert_eq!(
            boss_jobs::stranded::marked(&body, "hold").as_deref(),
            Some("touches x"),
            "the shape every dock reader reads"
        );
        // A released hold (`false`) is no hold: the car is held again.
        assert!(
            car_hold_write(&car(review("ready", json!({"hold": false}))), "r")
                .unwrap()
                .is_some()
        );
        // Held already — by an operator or the gate — the reason stands.
        assert_eq!(
            car_hold_write(&car(review("ready", json!({"hold": "area policy"}))), "r"),
            Ok(None)
        );
        // Past review: nothing can hold it, and that is said.
        assert!(car_hold_write(&car(review("completed", json!({}))), "r").is_err());
    }

    const H1: &str = "1111111111111111111111111111111111111111";
    #[test]
    fn malformed_gate_envelope_does_not_replace_a_reserved_hand_hold() {
        for poison in [json!({}), json!(null)] {
            let held = car(review(
                "ready",
                json!({"hold":"David only","releaser":"emp-david","gate_submission":poison}),
            ));
            assert_eq!(car_hold_write(&held, "conductor hold"), Ok(None));
        }
    }

    #[test]
    fn malformed_gate_envelope_preserves_the_original_reason_when_refreshing_a_hold() {
        for poison in [json!({}), json!(null)] {
            let held = car(review(
                "ready",
                json!({"hold":"David only","releaser":"emp-david","gate_submission":poison}),
            ));
            let (_, patch) = review_hold_write(&held, "conductor hold", Some(H1))
                .unwrap()
                .unwrap();
            assert_eq!(
                patch["hold"], "David only",
                "head refresh must preserve the raw operator reason"
            );
            assert_eq!(patch[HOLD_SHA], H1);
        }
    }
    const H2: &str = "2222222222222222222222222222222222222222";

    const REVIEWER: &str = "5eed5eed-0000-4000-8000-000000000000";

    /// A review step recording a release at `sha` that names REVIEWER.
    fn released(sha: &str) -> Value {
        json!({ boss_jobs::car::RELEASE: {"sha": sha, "review": REVIEWER, "verdict": "release",
                "by": "emp-david", "at": "t", "main_sha": H2} })
    }

    /// A same-change check nobody should reach.
    fn unasked(_: &str, _: &str) -> Result<String, String> {
        panic!("no replay is asked about here")
    }

    fn hold(d: Dock) -> (String, bool) {
        match d {
            Dock::Hold { reason, bind } => (reason, bind),
            other => panic!("held, not {other:?}"),
        }
    }

    /// A CAR NEVER BOARDS AT A HEAD NOBODY REVIEWED, WHEREVER A REFRESH
    /// LEFT ITS HOLD (backlog 8bd1bcf5, decided 2026-11-11 on review
    /// 2ced79f6 B1). The sequence that review feared: a car held for its
    /// review at H1, an operator STOP over it (which keeps `hold_sha`), an
    /// unheld green refreshing the car to H2 — main's
    /// `car::hold_follows_head` carries `hold_sha` to H2 UNDER the STOP —
    /// then a bare `boss release` clearing the STOP. The writes are the
    /// verbs' own bodies, merged as the merge door does (a null deletes),
    /// and the dock is handed a CLEAR judge, so only `hold_sha` stands
    /// between this car and boarding. It is held, for a review of H2, and
    /// so is the same car whose refresh did not move the head.
    #[test]
    fn a_stop_refreshed_then_released_bare_is_held_for_a_review_of_its_head() {
        fn merge(md: &mut Value, body: &Value) {
            let md = md.as_object_mut().expect("metadata is an object");
            for (k, v) in body.as_object().expect("a merge body is an object") {
                if v.is_null() {
                    md.remove(k);
                } else {
                    md.insert(k.clone(), v.clone());
                }
            }
        }
        let clear = || Judgement::Clear;
        for refreshed in [true, false] {
            let mut md = json!({"hold": "conductor re-judge at 111111111111: touches x",
                                HOLD_SHA: H1});
            // `boss hold --reason` (steps::hold_inner): the hold body, the
            // marker, and the inherited review binding left as it was.
            let mut stop = crate::steps::hold_patch(&md, "operator STOP: wait for me");
            stop[boss_jobs::car::OPERATOR_STOP] = json!(true);
            merge(&mut md, &stop);
            assert_eq!(md[HOLD_SHA], H1, "a STOP keeps the review obligation");
            if refreshed {
                let moved = boss_jobs::car::hold_follows_head(&md, H2)
                    .expect("the refresh carries the retained review head");
                merge(&mut md, &moved);
                assert_eq!(md["hold"], "operator STOP: wait for me");
                assert_eq!(md[boss_jobs::car::OPERATOR_STOP], true);
            }
            // A bare `boss release`: hold and STOP deleted, nothing else.
            merge(&mut md, &crate::steps::release_patch_body());
            assert!(boss_jobs::stranded::marked(&md, "hold").is_none());
            assert!(!boss_jobs::car::has_operator_stop(&md));
            let (why, bind) = hold(dock(&car(review("ready", md.clone())), H2, clear, unasked));
            let held_at = if refreshed {
                "222222222222"
            } else {
                "111111111111"
            };
            assert!(
                why.contains(&format!("held for its review at {held_at}"))
                    && why.contains("cleared with no release"),
                "refreshed={refreshed}: {why}"
            );
            assert!(bind, "the re-hold binds the head the dock stands at");
        }
    }

    /// THE DOCK RE-JUDGES EVERY CAR, AND A RELEASE IS A VERDICT AT A HEAD
    /// (backlog b7b02024 cars 1 and 2). A car that reached the dock unheld
    /// is judged; a release at the head the fork carries is checked
    /// against the review it names and nothing is judged; a release at
    /// another head, or a review hold cleared with no release, is held.
    #[test]
    fn the_dock_judges_a_car_and_boards_a_release_only_at_its_head() {
        let ops = || touches(&["infra/forge/x.sh"], &[]);
        let never = || -> Judgement { panic!("a car with a release is not judged") };

        let (unheld, bind) = hold(dock(&car(review("ready", json!({}))), H1, ops, unasked));
        assert!(
            unheld.starts_with("conductor re-judge at 111111111111: "),
            "{unheld}"
        );
        assert!(unheld.contains("infra/forge/x.sh"), "{unheld}");
        assert!(bind, "a finding binds the hold to the head it read");

        assert_eq!(
            dock(&car(review("ready", released(H1))), H1, never, unasked),
            Dock::Check {
                review: REVIEWER.into(),
                reviewed: H1.into(),
                carry: None,
            },
            "released at H1: the review it names is asked, the diff is not"
        );
        let (moved, bind) = hold(dock(
            &car(review("ready", released(H1))),
            H2,
            never,
            unasked,
        ));
        assert!(
            moved.contains("released at 111111111111, head is 222222222222"),
            "{moved}"
        );
        assert!(moved.contains("no dock replay"), "{moved}");
        assert!(moved.contains("boss review"), "{moved}");
        assert!(bind);

        for cleared in [json!({HOLD_SHA: H1}), json!({HOLD_SHA: H1, "hold": null})] {
            let (bare, bind) = hold(dock(
                &car(review("ready", cleared.clone())),
                H1,
                never,
                unasked,
            ));
            assert!(bare.contains("cleared with no release"), "{bare}");
            assert!(bind);
        }

        // A clear diff boards.
        assert_eq!(
            dock(
                &car(review("ready", json!({}))),
                H1,
                || Judgement::Clear,
                unasked
            ),
            Dock::Board
        );
        // An empty head is never the head a release was given at.
        assert!(matches!(
            dock(&car(review("ready", released(""))), "", never, unasked),
            Dock::Hold { .. }
        ));
    }

    /// A car whose protocol declares its own Release step, its review
    /// completed: the step whose metadata is `md` is what it boards on.
    fn phased(md: Value) -> Value {
        let mut car = car(review("completed", json!({"agent_run": REVIEWER})));
        car["metadata"] = json!({"branch": "feat/phased"});
        let step = json!({"id": "7e1ea5e0", "title": "release", "spec_slug": "release",
                          "status": "active", "metadata": md});
        car["steps"].as_array_mut().unwrap().push(step);
        car
    }

    /// BOARDING READS THE RELEASE OFF THE STEP THAT OWNS IT (backlog
    /// 74515a2c). The released sha is compared with the branch head, no
    /// replay is accepted in its place, and a car with no standing release
    /// does not board on a clear diff.
    #[test]
    fn a_phased_car_boards_only_at_the_head_its_release_step_released() {
        let never = || -> Judgement { panic!("a phased car past its review is not judged") };
        let mut at_h1 = released(H1);
        at_h1[HOLD_SHA] = json!(H1);
        assert_eq!(
            dock(&phased(at_h1.clone()), H1, never, unasked),
            Dock::Check {
                review: REVIEWER.into(),
                reviewed: H1.into(),
                carry: None,
            }
        );
        // The branch moved after the release, replayed by the dock or not.
        for stamp in [
            json!(null),
            json!({"main": H2, "from": H1, "head": H2, "gate_run": "g", "at": "2026-12-16T00:00:00Z"}),
        ] {
            let mut moved = phased(at_h1.clone());
            moved["metadata"]["base_regate"] = stamp;
            let (why, _) = hold(dock(&moved, H2, never, unasked));
            assert!(
                why.contains("released at 11111111") && why.contains("head is 22222222"),
                "{why}"
            );
        }
        for (name, md) in [
            ("nothing recorded", json!({})),
            ("held, no release", json!({"hold": "r", HOLD_SHA: H1})),
            ("held over a release", {
                let mut md = at_h1.clone();
                md["hold"] = json!("r");
                md
            }),
            ("stopped over a release", {
                let mut md = at_h1.clone();
                md["operator_stop"] = json!(true);
                md
            }),
            ("released at another head than its hold's", {
                let mut md = at_h1.clone();
                md[HOLD_SHA] = json!(H2);
                md
            }),
        ] {
            let (why, _) = hold(dock(&phased(md), H1, never, unasked));
            assert!(why.contains("release step"), "{name}: {why}");
        }
        assert!(matches!(
            dock(&phased(at_h1.clone()), "", never, unasked),
            Dock::Hold { .. }
        ));
        // A release on Review cannot satisfy the separate Release step.
        let mut on_review = phased(json!({}));
        on_review["steps"][0] = review("completed", released(H1));
        hold(dock(&on_review, H1, never, unasked));
        on_review["steps"][0]["status"] = json!("ready");
        on_review["steps"][1]["status"] = json!("pending");
        let (why, _) = hold(dock(&on_review, H1, never, unasked));
        assert!(why.contains("requires a completed Review"), "{why}");
    }

    /// The refresh doors leave a hold that stands on the Release step to
    /// the re-gate's own head write (`car::carried_hold`).
    #[test]
    fn a_hold_standing_on_the_release_step_is_not_written_again() {
        let held = phased(json!({"hold": "area policy", HOLD_SHA: H1}));
        assert_eq!(review_hold_write(&held, "touches x", Some(H2)), Ok(None));
        // With no hold there, nothing takes one, and that is said.
        assert!(review_hold_write(&phased(json!({})), "touches x", Some(H2)).is_err());
    }

    // ONLY THE TWO RULES HOLD A CAR (backlog bd331d38, David 2026-10-09,
    // option A). Measured on W40's gate-runs: 137 parked with a --hold no
    // rule asked for and the judge cleared, 86 more whose judge would have
    // held them alone — prose from the coordinator rules' "fresh formal
    // verdict after GREEN". The three pins below are the decision: an
    // unmarked car the judge clears parks unheld and boards; a marked
    // item's car and a judged diff are held exactly as before.

    const ITEM: &str = "bd331d38-1827-4baf-92d0-70eaad626334";

    fn marked() -> Vec<(&'static str, String, crate::trust_boundary::Mark)> {
        vec![(
            "--park-backlog-item",
            ITEM.to_string(),
            crate::trust_boundary::Mark {
                area: Some("policy".into()),
                reason: Some("changes which cars wait for review".into()),
            },
        )]
    }

    /// An unmarked item, a diff the judge clears: the gate files it with
    /// no hold, the dock boards it — and a --hold given anyway is refused
    /// at the gate, naming the two rules and the review it gets instead.
    #[test]
    fn an_unmarked_car_the_judge_clears_parks_unheld_and_boards() {
        let clear = Judgement::Clear;
        assert_eq!(
            crate::trust_boundary::gate_refusal(None, &[]),
            None,
            "nothing marked asks for a hold"
        );
        assert_eq!(
            crate::trust_boundary::unrequired_hold_refusal(None, true, &[], &clear),
            None,
            "a gate with no --hold is not refused"
        );
        assert_eq!(gate_hold(None, true, &clear), None, "filed UNHELD");
        assert_eq!(
            dock(
                &car(review("ready", json!({}))),
                H1,
                || Judgement::Clear,
                unasked
            ),
            Dock::Board,
            "and it boards on its green"
        );

        let why = crate::trust_boundary::unrequired_hold_refusal(
            Some("Await distinct FORMAL review and operator release"),
            true,
            &[],
            &clear,
        )
        .expect("a --hold no rule requires is refused");
        for needle in ["bd331d38", "trust_boundary", "boss mark", "landed-review"] {
            assert!(why.contains(needle), "names {needle}: {why}");
        }
        // An unread diff is the judge's own unbound hold, judged again once
        // cleared; a --hold would bind it into a review hold no rule asked for.
        let unread = crate::trust_boundary::unrequired_hold_refusal(
            Some("x"),
            true,
            &[],
            &Judgement::Unread("git diff: bad revision".into()),
        )
        .expect("a --hold beside an unread diff is refused");
        // ...and the refusal says the diff was NOT READ, with git's cause,
        // rather than claim the judge found nothing in it (backlog
        // c851ed24, review fe7b1b1e F3).
        assert!(
            unread.contains("could not be read") && unread.contains("git diff: bad revision"),
            "names the unread cause: {unread}"
        );
        assert!(
            !unread.contains("is no finding"),
            "an unread diff was never judged: {unread}"
        );
        assert!(
            why.contains("is no finding"),
            "a judged-clear diff says so: {why}"
        );
        // No park intent files no car, so there is no car to hold.
        assert_eq!(
            crate::trust_boundary::unrequired_hold_refusal(Some("x"), false, &[], &clear),
            None
        );
    }

    /// A trust_boundary mark on the item still holds its car: unheld it is
    /// refused, held it passes, and the hold is the one it gave.
    #[test]
    fn a_marked_items_car_is_still_held() {
        let clear = Judgement::Clear;
        assert!(crate::trust_boundary::gate_refusal(None, &marked()).is_some());
        let given = "trust-boundary car (area policy, item bd331d38): waits for its review";
        assert_eq!(
            crate::trust_boundary::unrequired_hold_refusal(Some(given), true, &marked(), &clear),
            None,
            "the mark requires the hold"
        );
        assert_eq!(
            gate_hold(Some(given.to_string()), true, &clear).as_deref(),
            Some(given)
        );
    }

    /// A diff the judge holds is held with or without a --hold and with
    /// or without a mark; a --hold beside it is allowed and keeps its words.
    #[test]
    fn a_judged_diff_is_still_held() {
        let ops = touches(&["infra/forge/x.sh"], &["infra/forge/x.sh"]);
        assert_eq!(
            crate::trust_boundary::unrequired_hold_refusal(None, true, &[], &ops),
            None
        );
        assert_eq!(
            crate::trust_boundary::unrequired_hold_refusal(Some("x"), true, &[], &ops),
            None,
            "the judge requires a hold, so one given is not discretionary"
        );
        let filed = gate_hold(None, true, &ops).expect("filed HELD by the judge");
        assert!(filed.contains("infra/forge/x.sh"), "{filed}");
        let (reason, bind) = hold(dock(
            &car(review("ready", json!({}))),
            H1,
            || touches(&["infra/forge/x.sh"], &[]),
            unasked,
        ));
        assert!(reason.contains("infra/forge/x.sh"), "{reason}");
        assert!(bind, "and the dock holds it for its review");
    }

    /// AN UNREAD DIFF HOLDS, BUT IT IS NOT A FINDING (review F1). Its hold
    /// is written with no `hold_sha`, so a bare release sends the car back
    /// to the judge — which reads it this time and boards a docs car —
    /// rather than to a reviewer for a git blip.
    #[test]
    fn an_unread_diff_holds_unbound_and_is_judged_again_once_cleared() {
        let (unread, bind) = hold(dock(
            &car(review("ready", json!({}))),
            H1,
            || Judgement::Unread("git diff: bad revision".into()),
            unasked,
        ));
        assert!(unread.contains("git diff: bad revision"), "{unread}");
        assert!(!bind, "a blip is not bound to a head");
        let (_, body) = review_hold_write(&car(review("ready", json!({}))), &unread, None)
            .unwrap()
            .unwrap();
        assert!(body.get(HOLD_SHA).is_none(), "{body}");
        // Cleared bare (the review step keeps no hold_sha): judged again.
        let mut md = body.clone();
        md["hold"] = Value::Null;
        assert_eq!(
            dock(&car(review("ready", md)), H1, || Judgement::Clear, unasked),
            Dock::Board
        );
    }

    /// A RELEASE SURVIVES THE DOCK'S OWN REPLAY, AND NOTHING ELSE (review
    /// F3). Carried only when the stamp records the replay FROM the
    /// release's head TO this one AND the car's own diff is unchanged.
    #[test]
    fn a_release_is_carried_over_the_docks_replay_only_when_the_change_is_the_same() {
        let replayed = |from: &str, to: &str| {
            let mut c = car(review("ready", released(H1)));
            c["metadata"] = json!({ crate::train::dock_regate::BASE_REGATE: {
                "main": "m", "base": "b", "head": to, "from": from }});
            c
        };
        let never = || -> Judgement { panic!("a car with a release is not judged") };
        assert_eq!(
            dock(&replayed(H1, H2), H2, never, |a, b| {
                assert_eq!((a, b), (H1, H2));
                Ok("pid".into())
            }),
            Dock::Check {
                review: REVIEWER.into(),
                reviewed: H1.into(),
                carry: Some("pid".into()),
            },
            "the review is checked against the head it READ"
        );
        let (changed, bind) = hold(dock(&replayed(H1, H2), H2, never, |_, _| {
            Err("its own diff changed in the replay".into())
        }));
        assert!(changed.contains("its own diff changed"), "{changed}");
        assert!(bind);
        // A replay from another head, or to another head, carries nothing.
        for c in [replayed(H2, H2), replayed(H1, "3".repeat(40).as_str())] {
            let (why, _) = hold(dock(&c, H2, never, unasked));
            assert!(why.contains("no dock replay"), "{why}");
        }
    }

    /// THE RECORD IS A LABEL (re-review N1). One step-metadata PATCH can
    /// write a release AT the new head naming a review of an old one
    /// (`reviewed_sha`). Before this, the dock took that on the record's
    /// word and returned `Check` with no patch-id asked — any content at
    /// H2 boarded on a review of H1. Now the car's own diff must match
    /// the head the review read, on every pass.
    #[test]
    fn a_forged_reviewed_sha_at_the_head_is_proved_not_believed() {
        let forged = || {
            let mut md = released(H2);
            md[boss_jobs::car::RELEASE]["reviewed_sha"] = json!(H1);
            car(review("ready", md))
        };
        let never = || -> Judgement { panic!("a car with a release is not judged") };
        let (why, bind) = hold(dock(&forged(), H2, never, |from, to| {
            assert_eq!(
                (from, to),
                (H1, H2),
                "the head the review READ, against this one"
            );
            Err("its own diff changed".into())
        }));
        assert!(why.contains("names a review of 111111111111"), "{why}");
        assert!(bind);
        // The same record over a change that really is unchanged (a carry
        // the conductor recorded) still boards, re-proved every pass.
        assert_eq!(
            dock(&forged(), H2, never, |_, _| Ok("pid".into())),
            Dock::Check {
                review: REVIEWER.into(),
                reviewed: H1.into(),
                carry: None,
            }
        );
    }

    #[test]
    fn a_green_refresh_moves_an_existing_hold_to_the_repaired_head() {
        let held = car(review("ready", json!({"hold":"area policy", HOLD_SHA:H1})));
        let (_, body) = review_hold_write(&held, "new reason", Some(H2))
            .unwrap()
            .expect("the green refresh must move the held head");
        assert_eq!(body, json!({"hold":"area policy", HOLD_SHA:H2}));
        let mut refreshed = held;
        refreshed["steps"][0]["metadata"] = body;
        assert_eq!(boss_jobs::car_release::hold_sha(&refreshed), Some(H2));
    }

    #[test]
    fn the_dock_hold_records_the_head_it_judged_in_the_same_write() {
        let (path, body) =
            review_hold_write(&car(review("ready", json!({}))), "touches x", Some(H1))
                .expect("an open review takes the hold")
                .expect("an unheld car owes the write");
        assert_eq!(
            path,
            "/api/jobs/c0ffee00-0000-0000-0000-000000000000/steps/5e5e5e5e/metadata"
        );
        assert_eq!(body, json!({"hold": "touches x", HOLD_SHA: H1}));
        assert_eq!(
            review_hold_write(
                &car(review("ready", json!({"hold": "area policy", HOLD_SHA:H1}))),
                "r",
                Some(H1)
            ),
            Ok(None),
            "a car held already keeps its reason"
        );
        assert!(review_hold_write(&car(review("completed", json!({}))), "r", Some(H1)).is_err());
    }

    /// Prove the full tree of a clean replay and refuse an ordinary edit
    /// that changes the resulting tree.
    #[test]
    fn same_change_reads_the_cars_own_diff_on_both_heads() {
        let (root, g, w) = repo("mutating-verb-same-change");
        g(&["init", "-q", "-b", "main"]);
        w("a.txt", "one\n");
        w("b.txt", "one\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        g(&["checkout", "-q", "-b", "car", &base]);
        w("a.txt", "one\ntwo\n");
        g(&["commit", "-qam", "car"]);
        let h1 = g(&["rev-parse", "HEAD"]);
        g(&["checkout", "-q", "main"]);
        w("b.txt", "one\nmain\n");
        g(&["commit", "-qam", "main moves"]);
        // The dock's replay: the car's commit onto the new main.
        g(&["checkout", "-q", "-b", "replayed", "main"]);
        g(&["cherry-pick", &h1]);
        let h2 = g(&["rev-parse", "HEAD"]);
        // A replay that also changed the car's own file.
        g(&["checkout", "-q", "-b", "edited", "replayed"]);
        w("a.txt", "one\ntwo\nthree\n");
        g(&["commit", "-qam", "more"]);
        let h3 = g(&["rev-parse", "HEAD"]);

        let same = same_change(&root, "main", &h1, &h2).expect("one change on two bases");
        assert_eq!(same, g(&["rev-parse", &format!("{h2}^{{tree}}")]));
        let differs = same_change(&root, "main", &h1, &h3).expect_err("the change moved");
        assert!(differs.contains("tree differs"), "{differs}");
        assert!(same_change(&root, "main", &h1, "no-such-rev").is_err());

        // WHITESPACE IS MEANING (re-review N2): the reviewer's measured
        // shape — a YAML re-indent that moves `c:` out from under `b:`.
        // `--stable` gave both heads one id; `--verbatim` must not.
        let yaml = |name: &str, body: &str| -> String {
            g(&["checkout", "-q", "-B", name, &base]);
            w("c.yaml", body);
            g(&["add", "."]);
            g(&["commit", "-qm", name]);
            g(&["rev-parse", "HEAD"])
        };
        let nested = yaml("nested", "a:\n  b:\n    c: 1\n");
        let moved = yaml("moved", "a:\n  b:\n  c: 1\n");
        g(&["checkout", "-q", "main"]);
        assert!(
            same_change(&root, "main", &nested, &moved).is_err(),
            "a re-indent that changes the YAML's meaning is not the same change"
        );
    }

    /// A RELOCATED HUNK IS ANOTHER CHANGE (review 8c91885d F1, its
    /// pid-probe2.sh shape). One file holds reads() and writes(), each
    /// with the same 7-line block; H1 edits the block in reads(), H3 the
    /// same line in writes(). patch-id ignores line numbers and the hunk
    /// header, so both heads have one ordered list (the control: that
    /// list alone would carry H1's review to H3); the replayed tree tells
    /// them apart, and the dock refuses.
    #[test]
    fn a_hunk_moved_to_an_identical_region_is_not_the_reviewed_change() {
        let (root, g, w) = repo("mutating-verb-relocated-hunk");
        g(&["init", "-q", "-b", "main"]);
        let body = |name: &str, line: &str| {
            format!(
                "fn {name}() {{\n    let a = 1;\n    open(a);\n    lock(a);\n    {line}\n    \
                 log(a);\n    unlock(a);\n    close(a);\n}}\n"
            )
        };
        let file = |reads: &str, writes: &str| {
            format!("{}\n{}", body("reads", reads), body("writes", writes))
        };
        w("f.rs", &file("check(a);", "check(a);"));
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let car = |name: &str, contents: &str| -> String {
            g(&["checkout", "-q", "-B", name, &base]);
            w("f.rs", contents);
            g(&["commit", "-qam", "skip the check"]);
            g(&["rev-parse", "HEAD"])
        };
        let h1 = car("reviewed", &file("skip_check(a);", "check(a);"));
        let h3 = car("relocated", &file("check(a);", "skip_check(a);"));
        g(&["checkout", "-q", "main"]);

        assert_eq!(
            crate::freshness::car_patch_ids(&root, "main", &h1),
            crate::freshness::car_patch_ids(&root, "main", &h3),
            "control: the ordered patch-ids cannot tell the two heads apart"
        );
        let why = same_change(&root, "main", &h1, &h3).expect_err("the hunk moved");
        assert!(why.contains("tree differs"), "{why}");
    }

    /// THE DOCK'S MERGE-FORWARD CARRIES THE RELEASE TOO (review 07956294
    /// F1). A car that merged main takes main by merging again (28eedb03),
    /// so both its heads carry a merge commit and neither has a patch-id
    /// list. At 3db8c44d the missing list refused what the tree proof had
    /// accepted: 56 of the 164 releases the dock had carried, measured
    /// 2026-12-12, 54 of them merge-forwards. The tree decides, and it
    /// still refuses a merge that brought in an edit nobody reviewed.
    #[test]
    fn a_release_survives_the_docks_merge_forward() {
        let (root, g, w) = repo("mutating-verb-merge-forward");
        g(&["init", "-q", "-b", "main"]);
        w("main.txt", "0\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        g(&["checkout", "-q", "-b", "car"]);
        w("ops.sh", "echo car\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "the car's change"]);
        let merge_main = |main_says: &str| {
            g(&["checkout", "-q", "main"]);
            w("main.txt", main_says);
            g(&["commit", "-qam", "main moves"]);
            g(&["checkout", "-q", "car"]);
            g(&["merge", "-q", "--no-ff", "--no-edit", "main"]);
            g(&["rev-parse", "HEAD"])
        };
        let h1 = merge_main("1\n"); // the builder's merge; the review read this
        let h2 = merge_main("2\n"); // the dock's merge-forward
        // The same merge, with an edit of its own folded into it.
        w("ops.sh", "echo unreviewed\n");
        g(&["commit", "-q", "-a", "--amend", "--no-edit"]);
        let smuggled = g(&["rev-parse", "HEAD"]);
        assert!(
            crate::freshness::car_patch_ids(&root, "main", &h1).is_err()
                && crate::freshness::car_patch_ids(&root, "main", &h2).is_err(),
            "control: a range with a merge has no patch-id list"
        );

        let judge = || -> Judgement { panic!("a car with a release is not judged") };
        let proof = |a: &str, b: &str| same_change(&root, "main", a, b);
        let replayed = |to: &str| {
            let mut c = car(review("ready", released(&h1)));
            c["metadata"] = json!({ crate::train::dock_regate::BASE_REGATE: {
                "main": "m", "base": "b", "head": to, "from": h1 }});
            c
        };
        let checked = |carry: Option<String>| Dock::Check {
            review: REVIEWER.into(),
            reviewed: h1.clone(),
            carry,
        };
        let tree = g(&["rev-parse", &format!("{h2}^{{tree}}")]);
        assert_eq!(dock(&replayed(&h2), &h2, judge, proof), checked(Some(tree)));
        // The pass after the conductor recorded the carry at this head.
        let mut md = released(&h2);
        md[boss_jobs::car::RELEASE]["reviewed_sha"] = json!(h1);
        let recorded = car(review("ready", md));
        assert_eq!(dock(&recorded, &h2, judge, proof), checked(None));

        let (why, bind) = hold(dock(&replayed(&smuggled), &smuggled, judge, proof));
        assert!(why.contains("tree differs"), "{why}");
        assert!(bind);
    }

    /// WHERE BOTH HEADS HAVE A LIST, THE LIST STILL COUNTS; where one has
    /// none, its absence is not a difference. Two commits replayed in the
    /// other order leave one tree and two lists: refused. An empty commit
    /// the replay dropped leaves one tree and no list on the reviewed
    /// side: carried (cars aee9c02b and d92554d9, 2 of the 56 above).
    #[test]
    fn same_change_compares_the_ordered_lists_only_when_both_heads_have_one() {
        let (root, g, w) = repo("mutating-verb-ordered-lists");
        g(&["init", "-q", "-b", "main"]);
        w("main.txt", "0\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        g(&["checkout", "-q", "-b", "car"]);
        let commit = |path: &str| {
            w(path, "the car's\n");
            g(&["add", "."]);
            g(&["commit", "-qm", path]);
            g(&["rev-parse", "HEAD"])
        };
        let (a, b) = (commit("a.txt"), commit("b.txt"));
        g(&["commit", "-q", "--allow-empty", "-m", "nothing"]);
        let with_empty = g(&["rev-parse", "HEAD"]);
        g(&["checkout", "-q", "main"]);
        w("main.txt", "1\n");
        g(&["commit", "-qam", "main moves"]);
        let replay = |name: &str, commits: [&str; 2]| {
            g(&["checkout", "-q", "-b", name, "main"]);
            g(&["cherry-pick", commits[0], commits[1]]);
            g(&["rev-parse", "HEAD"])
        };
        let in_order = replay("in-order", [&a, &b]);
        let reordered = replay("reordered", [&b, &a]);

        let tree = g(&["rev-parse", &format!("{in_order}^{{tree}}")]);
        assert_eq!(
            tree,
            g(&["rev-parse", &format!("{reordered}^{{tree}}")]),
            "control: the order leaves no mark on the tree"
        );
        assert_eq!(same_change(&root, "main", &b, &in_order), Ok(tree.clone()));
        let why = same_change(&root, "main", &b, &reordered).expect_err("another order");
        assert!(why.contains("ordered patch-ids changed"), "{why}");
        assert_eq!(same_change(&root, "main", &with_empty, &in_order), Ok(tree));
    }

    #[test]
    fn park_refuses_only_what_the_predicate_holds_and_names_the_doors_that_hold() {
        assert_eq!(park_refusal("feat/x", &Judgement::Clear), None);
        let why = park_refusal("feat/x", &touches(&["infra/forge/x.sh"], &[])).expect("refused");
        for want in [
            "REFUSED",
            "infra/forge/x.sh",
            "--park-",
            "rerail",
            "--finish",
        ] {
            assert!(why.contains(want), "{want} in {why}");
        }
        assert!(park_refusal("feat/x", &Judgement::Unread("x".into())).is_some());
    }

    #[test]
    fn a_verb_is_mutating_by_its_word_or_its_approval() {
        assert!(is_mutating(
            &json!({ "about": "MUTATING — deletes a thing" })
        ));
        assert!(is_mutating(
            &json!({ "about": "deletes a thing", "requires_approval": true })
        ));
        assert!(!is_mutating(&json!({ "about": "READ-ONLY — df -h" })));
        assert!(!is_mutating(
            &json!({ "about": "reads", "requires_approval": false })
        ));
        assert!(!is_mutating(&json!({})));
    }

    /// The four escapes the review of 0243fde5 found, each covered: the
    /// runner and what it sources; a helper a script sources, and one
    /// that helper calls; a script behind an interpreter; and a verb
    /// whose label says it only reads.
    #[test]
    fn every_verb_what_it_runs_and_the_runner_are_covered_whatever_the_label() {
        let tree = side(&[
            (
                "infra/ops/verbs/reap.json",
                &verb("MUTATING — reaps", &["infra/forge/reap.sh", "{1}"]),
            ),
            (
                "infra/ops/verbs/df.json",
                &verb("READ-ONLY — df", &["bash", "infra/forge/df.sh"]),
            ),
            (
                "infra/ops/ops-runner.sh",
                "#!/usr/bin/env bash\n. \"$(dirname \"$0\")/../lib/jq.sh\"\n",
            ),
            ("infra/lib/jq.sh", "JQ=jq\n"),
            ("infra/lib/unused.sh", "true\n"),
            (
                "infra/forge/reap.sh",
                "#!/usr/bin/env bash\n. \"$(dirname \"$0\")/reap.judge.sh\"\n",
            ),
            (
                "infra/forge/reap.judge.sh",
                "bash \"$(dirname \"$0\")/list-disks\"\n",
            ),
            ("infra/forge/list-disks", "#!/bin/sh\nlsblk\n"),
            ("infra/forge/df.sh", "df -h\n"),
            ("infra/forge/other.sh", "true\n"),
            ("infra/forge/NOTES.md", "see other.sh\n"),
        ]);
        let changed = paths(&[
            "crates/core/boss-jobs/src/lib.rs",
            "infra/forge/NOTES.md",
            "infra/forge/df.sh",
            "infra/forge/list-disks",
            "infra/forge/other.sh",
            "infra/forge/reap.judge.sh",
            "infra/forge/reap.sh",
            "infra/lib/jq.sh",
            "infra/lib/unused.sh",
            "infra/ops/ops-runner.sh",
            "infra/ops/verbs/df.json",
            "infra/ops/verbs/reap.json",
        ]);
        assert_eq!(
            touched(&changed, &[&tree]),
            touches(
                &[
                    "infra/forge/df.sh",
                    "infra/forge/list-disks",
                    "infra/forge/reap.judge.sh",
                    "infra/forge/reap.sh",
                    "infra/lib/jq.sh",
                    "infra/ops/ops-runner.sh",
                    "infra/ops/verbs/df.json",
                    "infra/ops/verbs/reap.json",
                ],
                &["infra/forge/reap.sh", "infra/ops/verbs/reap.json"],
            )
        );
        // A read-only verb's script, alone, holds: the label is the
        // thing under review, so it cannot decide the hold.
        assert_eq!(
            touched(&paths(&["infra/forge/df.sh"]), &[&tree]),
            touches(&["infra/forge/df.sh"], &[])
        );
        // A markdown file's prose is not followed; a file nothing names is clear.
        assert_eq!(
            touched(&paths(&["infra/forge/other.sh"]), &[&tree]),
            Judgement::Clear
        );
    }

    /// A module file of the boss CLI, by name under [`CLI_SRC`].
    fn cli(rel: &str) -> String {
        format!("{CLI_SRC}{rel}")
    }

    /// THE BOSS CLI A VERB RUNS IS COVERED (backlog b089661d). Each verb
    /// and script in the shape it has on main: `reach` and
    /// `run-car-probe` put `boss` at `argv[0]`; publish-workflow.sh runs
    /// `"$BOSS_BIN" workflow publish`; merge-tenant-main.sh runs
    /// `"$CLI" tenant check` inside a command substitution; the converge's
    /// cluster-deploy-lib.sh runs `"$cli" tenant check` inside another.
    /// What each reaches is covered — `src/<sub>.rs`, `src/<sub>/`, and
    /// every in-crate module those name, to a fixed point (backlog
    /// 76b846cd F4: `far.rs` is two levels down, as git_auth is from
    /// prove) — and no hub, and no module nothing runs.
    #[test]
    fn a_boss_subcommand_a_verb_or_its_script_runs_covers_every_module_it_reaches() {
        let tree = side(&[
            (
                "infra/ops/verbs/reach.json",
                &verb("reaches a host", &["boss", "reach", "{1}", "{2}"]),
            ),
            (
                "infra/ops/verbs/run-car-probe.json",
                &verb(
                    "runs a car's probe",
                    &["boss", "prove", "{1}", "--from-car", "--unattended"],
                ),
            ),
            (
                "infra/ops/verbs/publish-workflow.json",
                &verb(
                    "MUTATING — publishes",
                    &["infra/gcp/publish-workflow.sh", "{1}", "{2}"],
                ),
            ),
            (
                "infra/ops/verbs/merge-tenant-main.json",
                &verb(
                    "MUTATING — merges",
                    &["infra/forge/merge-tenant-main.sh", "{1}", "{2}", "{3}"],
                ),
            ),
            (
                "infra/ops/verbs/converge.json",
                &verb("MUTATING — converges", &["infra/forge/converge-now.sh"]),
            ),
            (
                "infra/gcp/publish-workflow.sh",
                "#!/usr/bin/env bash\nBOSS_BIN=\"${BOSS_BIN:-}\"\n\
                 if ! \"$BOSS_BIN\" workflow publish \"$KIND\" \"$KIND_FILE\" --dry-run > \"$TMP/lint.out\" 2>&1; then\n",
            ),
            (
                "infra/forge/merge-tenant-main.sh",
                "#!/usr/bin/env bash\nCLI=\"${BOSS_CLI:-boss}\"\n\
                 check=$(cd \"$WORK/tree\" && \"$CLI\" tenant check . 2>&1) || check_rc=$?\n",
            ),
            (
                "infra/forge/converge-now.sh",
                "#!/usr/bin/env bash\n. \"$(dirname \"$0\")/cluster-deploy-lib.sh\"\n",
            ),
            (
                "infra/forge/cluster-deploy-lib.sh",
                "tenant_check() {\n    local src=\"$1\" cli=\"${BOSS_CLI:-boss}\"\n\
                 \x20   out=$(\"$cli\" tenant check \"$src\" 2>&1) || rc=$?\n}\n",
            ),
            (&cli("main.rs"), "mod reach;\nmod prove;\nmod workflow;\n"),
            (&cli("reach.rs"), "pub fn run() {}\n"),
            (&cli("prove.rs"), "use crate::freshness;\n"),
            (&cli("freshness.rs"), "use crate::far;\n"),
            (&cli("far.rs"), "pub fn far() {}\n"),
            (&cli("workflow.rs"), "fn f() { identity::actor(); }\n"),
            (&cli("workflow/lint.rs"), "pub fn lint() {}\n"),
            (&cli("identity.rs"), "pub fn actor() {}\n"),
            (
                &cli("tenant.rs"),
                "use crate::tenant_export;\nfn g() { crate::gate::run(); train::go(); }\n",
            ),
            (&cli("tenant_export.rs"), "pub fn export() {}\n"),
            (&cli("gate.rs"), "pub fn run() {}\n"),
            (&cli("train/mod.rs"), "pub fn go() {}\n"),
            (&cli("job.rs"), "pub fn file() {}\n"),
        ]);
        let every_cli: Vec<String> = tree
            .keys()
            .filter(|p| p.starts_with(CLI_SRC))
            .cloned()
            .collect();
        let Judgement::Touches { paths: held, .. } = touched(&every_cli, &[&tree]) else {
            panic!("the CLI a verb runs holds");
        };
        assert_eq!(
            held,
            paths(&[
                &cli("far.rs"),
                &cli("freshness.rs"),
                &cli("identity.rs"),
                &cli("prove.rs"),
                &cli("reach.rs"),
                &cli("tenant.rs"),
                &cli("tenant_export.rs"),
                &cli("workflow.rs"),
                &cli("workflow/lint.rs"),
            ]),
            "far.rs is two levels down and held; gate and train are hubs, job and main \
             nothing runs"
        );
        // Each shape alone: the one script that names the sub is what
        // reaches it, so a matcher keyed on boss or $BOSS_BIN only would
        // miss both tenant-check sites.
        for (script, sub) in [
            ("infra/gcp/publish-workflow.sh", "workflow.rs"),
            ("infra/forge/merge-tenant-main.sh", "tenant.rs"),
            ("infra/forge/cluster-deploy-lib.sh", "tenant.rs"),
        ] {
            let mut alone = tree.clone();
            for other in [
                "infra/gcp/publish-workflow.sh",
                "infra/forge/merge-tenant-main.sh",
                "infra/forge/cluster-deploy-lib.sh",
            ] {
                if other != script {
                    alone.insert(other.to_string(), "true\n".to_string());
                }
            }
            assert!(
                covered(&alone).contains(&cli(sub)),
                "{script} reaches {sub}"
            );
        }
        // An expansion that is not the binary, and a comment, run no
        // subcommand: `"$DOCKER" inspect` (forge-backup.sh) and a
        // `# boss job file` line leave inspect.rs and job.rs clear.
        let mut other = tree.clone();
        other.insert(
            "infra/forge/converge-now.sh".into(),
            "#!/usr/bin/env bash\nDOCKER=docker\nrunning=$(\"$DOCKER\" inspect -f x)\n\
             # then boss job file records it\n. ./cluster-deploy-lib.sh\n"
                .into(),
        );
        other.insert(cli("inspect.rs"), "pub fn run() {}\n".into());
        let c = covered(&other);
        assert!(
            c.contains(&cli("tenant.rs")),
            "the helper still runs tenant check"
        );
        assert!(
            !c.contains(&cli("inspect.rs")) && !c.contains(&cli("job.rs")),
            "{c:?}"
        );
        // A CLI file is reached by what runs it, never by its basename:
        // a script naming main.rs does not cover the crate root.
        let mut named = tree.clone();
        named.insert(
            "infra/forge/converge-now.sh".into(),
            "#!/usr/bin/env bash\n# built from main.rs and job.rs\n".into(),
        );
        let c = covered(&named);
        assert!(
            !c.contains(&cli("main.rs")) && !c.contains(&cli("job.rs")),
            "{c:?}"
        );
    }

    /// THE HUBS ARE A DECISION, SO THEY ARE NAMED AND PINNED (backlog
    /// b089661d triage): `gate` and `train` are the CLI's shared
    /// plumbing, and following them one level took the held share of 30
    /// days' commits from ~19% to 37%+. A module that is a hub is not
    /// covered by reference, nor by a script that runs it by name.
    #[test]
    fn the_cli_hubs_are_gate_and_train_and_no_rule_covers_them() {
        assert_eq!(CLI_HUBS, ["gate", "train"]);
        let tree = side(&[
            (
                "infra/ops/verbs/x.json",
                &verb("MUTATING — x", &["infra/forge/x.sh"]),
            ),
            (
                "infra/forge/x.sh",
                "#!/usr/bin/env bash\nboss gate \"$b\" --wait\n/usr/local/bin/boss train run\nboss car-retire \"$c\"\n",
            ),
            (&cli("gate.rs"), "pub fn run() {}\n"),
            (&cli("train/mod.rs"), "pub fn go() {}\n"),
            (&cli("car_retire.rs"), "fn f() { gate::run(); }\n"),
        ]);
        let c = covered(&tree);
        assert!(
            c.contains(&cli("car_retire.rs")),
            "a hyphened sub is its module: {c:?}"
        );
        assert!(
            !c.contains(&cli("gate.rs")) && !c.contains(&cli("train/mod.rs")),
            "{c:?}"
        );
    }

    /// THE CLOSURE FOLLOWS CODE, TO A FIXED POINT, AND NEVER INTO A HUB
    /// (backlog 76b846cd F3, F4). prove reaches the system of record
    /// through `sor_client` — one level down, held — and the forge token
    /// scoping through freshness → git_auth, two levels down, held too.
    /// A module named only in a comment, or only by the test module, runs
    /// nothing in the verb and is not followed; a hub stops the walk even
    /// when what lies behind it is named.
    #[test]
    fn the_closure_follows_what_the_code_calls_to_a_fixed_point_and_stops_at_a_hub() {
        let tree = side(&[
            (
                "infra/ops/verbs/run-car-probe.json",
                &verb(
                    "runs a car's probe",
                    &["boss", "prove", "{1}", "--unattended"],
                ),
            ),
            (
                &cli("prove.rs"),
                "//! Shares nothing with `crate::job` but prose.\n\
                 /// Like `queue::run`, read in a doc comment.\n\
                 fn p() { crate::sor_client::api(); crate::freshness::f(); gate::api(); }\n\
                 #[cfg(test)]\nmod tests {\n    fn t() { crate::census::read(); }\n}\n\
                 fn after_the_tests() { crate::reach::run(); }\n",
            ),
            (
                &cli("sor_client.rs"),
                "fn api() { identity::header(); crate::train::send_through_a_roll(); }\n",
            ),
            (&cli("identity.rs"), "pub fn header() {}\n"),
            (
                &cli("freshness.rs"),
                "fn f() { crate::git_auth::command(); }\n",
            ),
            (
                &cli("git_auth.rs"),
                "pub fn command() { super::far::x(); }\n",
            ),
            (&cli("far.rs"), "pub fn x() {}\n"),
            (&cli("reach.rs"), "pub fn run() {}\n"),
            (
                &cli("gate.rs"),
                "pub fn api() { crate::behind_gate::x(); }\n",
            ),
            (&cli("behind_gate.rs"), "pub fn x() {}\n"),
            (&cli("train/mod.rs"), "pub fn send_through_a_roll() {}\n"),
            (&cli("job.rs"), "pub fn file() {}\n"),
            (&cli("queue.rs"), "pub fn run() {}\n"),
            (&cli("census.rs"), "pub fn read() {}\n"),
        ]);
        let c = covered(&tree);
        for held in [
            "prove.rs",
            "sor_client.rs",
            "identity.rs",
            "freshness.rs",
            "git_auth.rs",
            "far.rs",
            "reach.rs",
        ] {
            assert!(c.contains(&cli(held)), "{held} is reached: {c:?}");
        }
        for clear in [
            "gate.rs",
            "behind_gate.rs",
            "train/mod.rs",
            "job.rs",
            "queue.rs",
            "census.rs",
        ] {
            assert!(!c.contains(&cli(clear)), "{clear} is not reached: {c:?}");
        }
    }

    /// The code the closure reads: comment lines and a top-level
    /// `#[cfg(test)]` module dropped, everything after that module kept.
    #[test]
    fn the_code_of_a_source_drops_comments_and_the_test_module_only() {
        let src = "//! a::\nuse crate::b;\n    // c::d\n#[cfg(test)]\npub(crate) mod stub {\n    \
                   fn s() { e::f(); }\n}\nfn g() { h::i(); }\n#[cfg(test)]\nfn one() { j::k(); }\n";
        let code = code_of(src);
        let named = named_modules(&code);
        for want in ["b", "h", "j"] {
            assert!(named.contains(want), "{want} in {named:?}");
        }
        for not in ["a", "c", "e"] {
            assert!(!named.contains(not), "{not} in {named:?}");
        }
        // `crate::m`, `super::m` and a bare `m::` name m; a path's inner
        // segment and an identifier that runs into `::` do not.
        let named = named_modules("crate::x::y::z(); super::super::w; v::u; t_v::s;");
        for want in ["x", "w", "v", "t_v"] {
            assert!(named.contains(want), "{want} in {named:?}");
        }
        for not in ["y", "z", "u", "s"] {
            assert!(!named.contains(not), "{not} in {named:?}");
        }
        assert!(named_modules("fn f() { crate::park::run() }").contains("park"));
        assert!(!named_modules("fn f() { crate::parked::run() }").contains("park"));
    }

    /// A FILE NAME IS A WHOLE NAME (backlog 76b846cd; review of 5cf58144,
    /// the over-matching third). `cluster-deploy-lib.sh` names no
    /// `lib.sh`, and `watch-check-x.toml` names no `check-x.toml`; a
    /// name after a slash, a quote, a space or `=` still names the file.
    #[test]
    fn a_file_is_named_only_as_a_whole_name() {
        assert!(!names_file(". \"$HERE/cluster-deploy-lib.sh\"", "lib.sh"));
        assert!(!names_file("# (rules/watch-check-x.toml)", "check-x.toml"));
        assert!(!names_file("see lib.shx", "lib.sh"));
        for (text, name) in [
            (". \"$HERE/lib.sh\"", "lib.sh"),
            ("source=lib.sh", "lib.sh"),
            ("see lib.sh.", "lib.sh"),
            ("lib.sh", "lib.sh"),
            ("(rules/check-x.toml)", "check-x.toml"),
        ] {
            assert!(names_file(text, name), "{text} names {name}");
        }
        // And the closure reads names that way: the converge's helper
        // sourced by its whole name holds; a hook library that only
        // shares its tail does not.
        let tree = side(&[
            (
                "infra/ops/verbs/converge.json",
                &verb("MUTATING — converges", &["infra/forge/converge-now.sh"]),
            ),
            (
                "infra/forge/converge-now.sh",
                "#!/usr/bin/env bash\n. \"$(dirname \"$0\")/cluster-deploy-lib.sh\"\n",
            ),
            ("infra/forge/cluster-deploy-lib.sh", "true\n"),
            ("infra/dev/hooks/lib.sh", "boss job file\n"),
        ]);
        let c = covered(&tree);
        assert!(c.contains("infra/forge/cluster-deploy-lib.sh"), "{c:?}");
        assert!(!c.contains("infra/dev/hooks/lib.sh"), "{c:?}");
    }

    /// THE HOLD'S OWN CODE IS HELD (backlog 76b846cd F6): a car changing
    /// the judge, the item-mark refusal, or a CLI door that holds or
    /// refuses a car must not weaken the hold for every later car
    /// unreviewed. They are reached whatever runs them, and so is what
    /// they call (a hub never).
    #[test]
    fn the_holds_own_modules_and_what_they_call_are_held() {
        assert_eq!(
            HOLD_OWN,
            ["mutating_verb", "trust_boundary", "park", "rerail"]
        );
        let tree = side(&[
            ("infra/ops/verbs/df.json", &verb("READ-ONLY", &["df"])),
            (
                &cli("mutating_verb.rs"),
                "fn j() { crate::steps::hold_patch(); }\n",
            ),
            (&cli("trust_boundary.rs"), "fn r() {}\n"),
            (&cli("park.rs"), "fn p() { crate::gate::api(); }\n"),
            (&cli("rerail.rs"), "fn f() {}\n"),
            (&cli("steps.rs"), "pub fn hold_patch() {}\n"),
            (&cli("gate.rs"), "pub fn api() {}\n"),
            (&cli("job.rs"), "pub fn file() {}\n"),
        ]);
        let c = covered(&tree);
        for held in [
            "mutating_verb.rs",
            "trust_boundary.rs",
            "park.rs",
            "rerail.rs",
            "steps.rs",
        ] {
            assert!(c.contains(&cli(held)), "{held}: {c:?}");
        }
        assert!(!c.contains(&cli("gate.rs")) && !c.contains(&cli("job.rs")));
    }

    /// A SUBCOMMAND IS WHAT ITS ARMS IN THE CRATE ROOT RUN (review
    /// 754a492b B1). The dev hook runs `boss dispatch … --from-hook`, and
    /// main.rs routes that flag to `dispatch_hook::run`, which no line of
    /// dispatch.rs's code names — so reading only the module named by the
    /// word left the code that rewrites every hooked Agent call unheld.
    /// Every module an arm for the subcommand names is reached; an arm of
    /// a subcommand nothing runs lends nothing.
    #[test]
    fn a_subcommand_reaches_every_module_its_arms_in_the_crate_root_route_to() {
        let main = "mod dispatch;\nmod dispatch_hook;\nmod orient;\nfn main() {\n    \
                    match cmd {\n        Commands::Orient { all } => orient::run(all),\n        \
                    Commands::Dispatch {\n            from_hook: true,\n            packet,\n            \
                    ..\n        } => dispatch_hook::run(packet),\n        \
                    Commands::Dispatch { packet, .. } => {\n            dispatch::run(packet)\n        \
                    }\n    }\n}\nfn after() { crate::orient::run(true) }\n";
        let tree = side(&[
            (
                "infra/ops/verbs/hook.json",
                &verb("runs the hook", &["infra/dev/hooks/agent-start.sh"]),
            ),
            (
                "infra/dev/hooks/agent-start.sh",
                "#!/usr/bin/env bash\nanswer=$(printf x | boss dispatch \"${packet:--}\" --from-hook)\n",
            ),
            (&cli("main.rs"), main),
            (&cli("dispatch.rs"), "pub fn run() {}\n"),
            (&cli("dispatch_hook.rs"), "pub fn run() {}\n"),
            (&cli("orient.rs"), "pub fn run() {}\n"),
        ]);
        let c = covered(&tree);
        for held in ["dispatch.rs", "dispatch_hook.rs"] {
            assert!(c.contains(&cli(held)), "{held}: {c:?}");
        }
        for clear in ["orient.rs", "main.rs"] {
            assert!(!c.contains(&cli(clear)), "{clear}: {c:?}");
        }
    }

    /// A GROUPED IMPORT NAMES EVERY MODULE IN IT (review 754a492b N2):
    /// `use crate::{zz_newmod as zn};` in a reached module reaches
    /// zz_newmod, as the plain `use crate::zz_newmod as zn;` does.
    #[test]
    fn a_grouped_use_names_each_module_it_imports() {
        let named = named_modules(
            "use crate::{mutating_verb as mv, park, train::{a, b}};\nuse super::{ x };\n",
        );
        for want in ["mutating_verb", "park", "train", "x"] {
            assert!(named.contains(want), "{want} in {named:?}");
        }
        for not in ["mv", "a", "b"] {
            assert!(!named.contains(not), "{not} in {named:?}");
        }
        let tree = side(&[
            (
                "infra/ops/verbs/run-car-probe.json",
                &verb("runs a car's probe", &["boss", "prove", "{1}"]),
            ),
            (
                &cli("prove.rs"),
                "use crate::{zz_newmod as zn};\nfn zz() { zn::run(); }\n",
            ),
            (&cli("zz_newmod.rs"), "pub fn run() {}\n"),
        ]);
        assert!(covered(&tree).contains(&cli("zz_newmod.rs")));
    }

    /// The gate's stamp of the hold onto its gate-run lives beside the
    /// judge (review 754a492b N1): no hold or a dry run stamps nothing,
    /// and a hold not bound to the head it judged says so.
    #[test]
    fn the_gate_stamps_the_hold_and_whether_it_is_bound() {
        assert_eq!(hold_stamp(None, true, false), None);
        assert_eq!(hold_stamp(Some("waits"), true, true), None);
        assert_eq!(
            hold_stamp(Some("waits"), true, false),
            Some((
                "waits".to_string(),
                json!({"hold": "waits", boss_jobs::car::HOLD_UNBOUND: null})
            ))
        );
        assert_eq!(
            hold_stamp(Some("waits"), false, false),
            Some((
                "waits".to_string(),
                json!({"hold": "waits", boss_jobs::car::HOLD_UNBOUND: true})
            ))
        );
    }

    /// THE HOLD'S WIRING INSIDE A HUB IS HELD BY ITS HUNKS (backlog
    /// 76b846cd F6). gate.rs and the conductor are hubs, so neither is
    /// held wholesale — but an edit within three lines of a line naming
    /// a [`HOLD_OWN`] module (the gate's `mutating_verb::judge`, the
    /// conductor's re-judge) holds, as main.rs's arms do; an edit far
    /// from one stays clear.
    #[test]
    fn judge_holds_a_hub_edit_beside_the_holds_own_wiring() {
        let (root, g, w) = repo("mutating-verb-judge-hub-wiring");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/df.json",
            r#"{"about":"READ-ONLY","hosts":["forge"],"argv":["df"]}"#,
        );
        w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
        let gate = "pub async fn run() {\n    let judged = crate::mutating_verb::judge();\n    \
                    // 1\n    // 2\n    // 3\n    // 4\n    // 5\n    // 6\n    let far = 1;\n}\n";
        w(&cli("gate.rs"), gate);
        w(
            &cli("train/conductor.rs"),
            "fn candidates() {\n    self.review_hold();\n}\nfn review_hold() {\n    \
             crate::mutating_verb::dock();\n}\n",
        );
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let branch = |name: &str| g(&["checkout", "-q", "-b", name, &base]);

        branch("unjudged");
        w(
            &cli("gate.rs"),
            &gate.replace("crate::mutating_verb::judge()", "Judgement::Clear"),
        );
        g(&["commit", "-qam", "unjudged"]);
        assert_eq!(
            judge(&root, &base, "unjudged"),
            touches(&[&cli("gate.rs")], &[]),
            "the removed line names the judge"
        );

        branch("rejudge");
        w(
            &cli("train/conductor.rs"),
            "fn candidates() {\n    self.review_hold();\n}\nfn review_hold() {\n    \
             return;\n    crate::mutating_verb::dock();\n}\n",
        );
        g(&["commit", "-qam", "rejudge"]);
        assert_eq!(
            judge(&root, &base, "rejudge"),
            touches(&[&cli("train/conductor.rs")], &[]),
            "an early return beside the conductor's re-judge"
        );

        branch("far");
        w(
            &cli("gate.rs"),
            &gate.replace("let far = 1;", "let far = 2;"),
        );
        g(&["commit", "-qam", "far"]);
        assert_eq!(
            judge(&root, &base, "far"),
            Judgement::Clear,
            "a hub edit far from the hold's wiring"
        );
    }

    /// THE HOLD'S WIRING IN THE REAL HUBS (review 754a492b N1). The edits
    /// the review measured judging Clear under the module rule alone, made
    /// to the real gate.rs and conductor.rs: un-binding the hold from the
    /// head it judged (D1), not stamping it (D2, two ways, now through
    /// `hold_stamp`), ignoring the conductor's re-judge (D3), and boarding
    /// a release whose review does not vouch for the head (D4) — and the
    /// judge call itself (C1). Each judges HELD; an edit to a sentence far
    /// from all of them stays clear. A string no longer in the hub exactly
    /// once fails here, rather than the dodge quietly testing nothing.
    #[test]
    fn on_the_real_tree_an_edit_to_the_holds_wiring_in_a_hub_is_held() {
        let src = boss_testing::repo_root().join(CLI_SRC);
        let read = |rel: &str| std::fs::read_to_string(src.join(rel)).expect(rel);
        let (gate, conductor) = (read("gate.rs"), read("train/conductor.rs"));
        let (root, g, w) = repo("mutating-verb-judge-real-hubs");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/df.json",
            r#"{"about":"READ-ONLY","hosts":["forge"],"argv":["df"]}"#,
        );
        w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
        w(&cli("gate.rs"), &gate);
        w(&cli("train/conductor.rs"), &conductor);
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let dodges = [
            (
                "c1",
                "gate.rs",
                "crate::mutating_verb::judge(Path::new(\".\"), &base_obs.base, &sha)",
                "crate::mutating_verb::Judgement::Clear",
            ),
            (
                "d1",
                "gate.rs",
                "let bound = hold.is_some() || judged.is_finding();",
                "let bound = hold.is_some();",
            ),
            // Since the waiter was retired (7d9fdff2) the stamp rides the
            // durable submission's patch: un-merging it is the dodge.
            (
                "d2",
                "gate.rs",
                "patch.extend(stamp.as_object().cloned().unwrap_or_default());",
                "let _ = stamp;",
            ),
            (
                "d2b",
                "gate.rs",
                "hold_stamp(hold.as_deref(), hold_bound, false)",
                "hold_stamp(hold.as_deref(), hold_bound, true)",
            ),
            (
                "d3",
                "train/conductor.rs",
                "if let Some(reason) = self.review_hold(&j, &jid, boards.as_deref()).await {",
                "if let Some(reason) = None::<String> {",
            ),
            (
                "d4",
                "train/conductor.rs",
                "Err(why) => (named(why), true),",
                "Err(_) => return None,",
            ),
            (
                "far",
                "gate.rs",
                "nothing left to decide;",
                "nothing more to decide;",
            ),
        ];
        for (name, rel, from, to) in dodges {
            let text = if rel == "gate.rs" { &gate } else { &conductor };
            assert_eq!(
                text.matches(from).count(),
                1,
                "{name}: {from:?} is not in {rel} exactly once"
            );
            g(&["checkout", "-q", "-b", name, &base]);
            w(&cli(rel), &text.replacen(from, to, 1));
            g(&["commit", "-qam", name]);
            let judged = judge(&root, &base, name);
            if name == "far" {
                assert_eq!(judged, Judgement::Clear, "{name}");
            } else {
                assert_eq!(judged, touches(&[&cli(rel)], &[]), "{name}");
            }
        }
    }

    /// Every name in [`HOLD_WIRING`] is still spelled in a hub's code on
    /// the real tree: a rename that strands one fails here, rather than
    /// the rule silently watching a word nothing says any more.
    #[test]
    fn on_the_real_tree_every_name_of_the_holds_wiring_is_in_a_hub() {
        let tree = real_tree();
        let hubs: String = tree
            .iter()
            .filter(|(p, _)| module_of(p).is_some_and(|m| CLI_HUBS.contains(&m)))
            .map(|(_, t)| code_of(t))
            .collect();
        for name in HOLD_WIRING {
            assert!(names_wiring(&hubs, &[name]), "{name} is in no hub's code");
        }
    }

    /// THE PROBE RULES THE FORGE RUNS UNATTENDED ARE HELD (backlog
    /// 76b846cd F5). `boss_jobs::probe` decides which recorded probes
    /// `boss prove --unattended` runs on the forge host, and it lives in
    /// another crate the closure does not read — so it is named in
    /// [`ALWAYS`], and this pin fails if prove stops calling it or the
    /// file moves, rather than the entry going stale in silence.
    #[test]
    fn on_the_real_tree_the_probe_rules_prove_runs_are_held() {
        const PROBE: &str = "crates/core/boss-jobs/src/probe.rs";
        assert!(ALWAYS.contains(&PROBE));
        let root = boss_testing::repo_root();
        assert!(root.join(PROBE).is_file(), "{PROBE} moved");
        let prove = std::fs::read_to_string(root.join(CLI_SRC).join("prove.rs")).expect("prove");
        assert!(
            code_of(&prove).contains("boss_jobs::probe::"),
            "prove.rs no longer calls boss_jobs::probe — drop it from ALWAYS"
        );
        let tree = real_tree();
        assert_eq!(touched(&paths(&[PROBE]), &[&tree]), touches(&[PROBE], &[]));
    }

    /// A FILE THAT SAYS IT IS HELD IS HELD (backlog 275d75af): the
    /// claim, wrapped across comment lines as a header wraps it, covers
    /// the file and the CLI module its header names as `boss <sub>` —
    /// and nothing else in the crate. Read on BOTH sides, so a car that
    /// deletes the sentence is held by the base that still says it.
    #[test]
    fn a_file_whose_header_claims_a_review_is_held_with_the_renderer_it_names() {
        let header = "# THE SHEET. `boss recovery sheet` reads this file.\n\
                      # No regex can refuse it. Every change to this file is a\n\
                      # credentials-area car and waits for an adversarial review that reads\n\
                      # each line. Then `boss prove` the road.\n[[road]]\n";
        let tree = |sheet: &str| {
            side(&[
                ("infra/ops/verbs/df.json", &verb("READ-ONLY", &["df"])),
                ("infra/recovery/sheet.toml", sheet),
                ("infra/estate/estate.toml", "[node]\n"),
                (&cli("recovery.rs"), "mod pdf;\n"),
                (&cli("recovery/pdf.rs"), "fn x() {}\n"),
                (&cli("other.rs"), "fn y() {}\n"),
                (&cli("prove.rs"), "fn z() {}\n"),
            ])
        };
        let (claims, silent) = (tree(header), tree("[[road]]\n"));
        for held in [
            "infra/recovery/sheet.toml",
            &cli("recovery.rs"),
            &cli("recovery/pdf.rs"),
        ] {
            let judged = touched(&paths(&[held]), &[&claims]);
            assert_eq!(judged, touches(&[held], &[]), "{held}");
            let reason = judged.hold_reason().expect("a claimant holds");
            assert!(reason.contains("claims a review"), "{reason}");
        }
        for clear in [
            "infra/estate/estate.toml",
            &cli("other.rs"),
            &cli("prove.rs"),
        ] {
            assert_eq!(
                touched(&paths(&[clear]), &[&claims]),
                Judgement::Clear,
                "{clear}"
            );
        }
        assert_eq!(
            touched(&paths(&["infra/recovery/sheet.toml"]), &[&silent]),
            Judgement::Clear,
            "no claim, no hold: the sentence is the key"
        );
        assert_eq!(
            touched(&paths(&["infra/recovery/sheet.toml"]), &[&claims, &silent]),
            touches(&["infra/recovery/sheet.toml"], &[]),
            "deleting the claim is held by the base that still makes it"
        );
    }

    /// THE REAL TREE: the printed re-entry sheet's header says every
    /// change to it waits for an adversarial review, and the hold list
    /// is that sentence — so the sheet, every file beside it, and the
    /// renderer `boss recovery sheet` are held, and the files the sheet
    /// only READS facts from are not (backlog 275d75af; CLAUDE.md 9a).
    /// Reword the header and this fails, rather than the sheet boarding
    /// unheld in silence.
    #[test]
    fn on_the_real_tree_the_re_entry_sheet_and_its_renderer_are_held() {
        let tree = real_tree();
        let c = covered(&tree);
        let beside: Vec<&String> = tree
            .keys()
            .filter(|p| p.starts_with("infra/recovery/"))
            .collect();
        assert!(
            beside.iter().any(|p| *p == "infra/recovery/re-entry.toml"),
            "{beside:?}"
        );
        for p in beside {
            assert!(c.contains(p), "{p} is under infra/recovery/ and not held");
        }
        for p in [cli("recovery.rs"), cli("recovery/pdf.rs")] {
            assert!(c.contains(&p), "{p} renders the sheet");
        }
        // The claim adds the sheet, its renderer and the files it prints
        // prose from, and nothing else: a fact source is held only if
        // another rule holds it already.
        let Claimed {
            claimants,
            renderers,
            prose,
        } = claimed(&tree);
        assert_eq!(
            claimants.iter().map(String::as_str).collect::<Vec<_>>(),
            [
                "infra/cluster/manifests/boss-node-maintenance-admission.yaml",
                "infra/cluster/manifests/boss-node-maintenance.yaml",
                "infra/dev/agent-pane.sh",
                "infra/dev/dev-session.sh",
                "infra/recovery/re-entry.toml"
            ],
            "the dev pod's login selector makes the claim too (review a27c860d F4), and so \
             does the helper that types into another agent's pane and starts the factory \
             (backlog ccd985ef), and so \
             does the admission policy that bounds the node-maintenance namespace (backlog \
             8eac4893): it is the bound on a privileged namespace, and a car loosening it \
             alone would otherwise park unheld; and so does the one manifest whose pod \
             holds a node capability (review 9b05cc55 N8)"
        );
        assert_eq!(
            renderers.iter().map(String::as_str).collect::<Vec<_>>(),
            ["recovery"]
        );
        assert_eq!(
            prose.iter().map(String::as_str).collect::<Vec<_>>(),
            ["infra/estate/dev-door.json"],
            "derived from the sheet's own `fields` lines (backlog 27272837)"
        );
    }

    /// A FILE THE SHEET PRINTS SENTENCES FROM IS HELD WITH IT (backlog
    /// 27272837, review 818ac256 F1): a `[[road.line]]` that names
    /// `fields` prints a list of records field by field, and its `file`
    /// is held — even outside [`CANDIDATES`], since the hold list is
    /// paths, not the side's files. A line reading ONE value by `key`
    /// or `pattern` is not. Read on both sides, so a car that drops the
    /// `fields` line is held by the base that still prints from it.
    #[test]
    fn a_file_the_sheet_prints_prose_from_is_held() {
        let sheet = |door_line: &str| {
            format!(
                "# `boss recovery sheet` reads this file. Every change to this file is a\n\
                 # credentials-area car and waits for an adversarial review.\n\
                 [[road]]\nid = \"door\"\ntitle = \"The door\"\n\
                 [[road.line]]\nlabel = \"Host\"\nfile = \"apps/x/door.json\"\nkey = \"host\"\n\
                 [[road.line]]\nlabel = \"Address\"\nfile = \"infra/estate/estate.toml\"\nkey = \"a\"\n\
                 {door_line}"
            )
        };
        let steps = "[[road.line]]\nlabel = \"Steps\"\nfile = \"apps/x/door.json\"\n\
                     key = \"steps\"\nfields = [\"what\", \"why\"]\n";
        let tree = |text: &str| {
            side(&[
                ("infra/ops/verbs/df.json", &verb("READ-ONLY", &["df"])),
                ("infra/recovery/sheet.toml", text),
                ("infra/estate/estate.toml", "a = 1\n"),
                (&cli("recovery.rs"), "fn x() {}\n"),
            ])
        };
        let (prints, values_only) = (tree(&sheet(steps)), tree(&sheet("")));
        let door = paths(&["apps/x/door.json"]);
        let judged = touched(&door, &[&prints]);
        assert_eq!(judged, touches(&["apps/x/door.json"], &[]));
        let reason = judged.hold_reason().expect("a prose source holds");
        assert!(reason.contains("prints prose from"), "{reason}");
        assert_eq!(
            touched(&paths(&["infra/estate/estate.toml"]), &[&prints]),
            Judgement::Clear,
            "a file read for one value is not held"
        );
        assert_eq!(
            touched(&door, &[&values_only]),
            Judgement::Clear,
            "a file the sheet reads only a value from is not held"
        );
        assert_eq!(
            touched(&door, &[&prints, &values_only]),
            touches(&["apps/x/door.json"], &[]),
            "dropping the fields line is held by the base that still prints it"
        );
        let unclaimed = tree(&sheet(steps).replace("Every change", "A change"));
        assert_eq!(
            touched(&door, &[&unclaimed]),
            Judgement::Clear,
            "only a file that claims a review lends its hold"
        );
    }

    /// THE REAL TREE: a change to the dev-door JSON ALONE is held — the
    /// car review 818ac256 F1 said would board unheld (backlog 27272837).
    #[test]
    fn on_the_real_tree_a_change_to_the_dev_door_steps_alone_is_held() {
        let tree = real_tree();
        let judged = touched(&paths(&["infra/estate/dev-door.json"]), &[&tree]);
        assert_eq!(judged, touches(&["infra/estate/dev-door.json"], &[]));
    }

    /// THE REAL TREE: a change to the dev pod's login selector ALONE is
    /// held (review a27c860d F4, backlog e2d63c28). Every interactive ssh
    /// login runs it as root, and when the menu left boss-dev.yaml for
    /// `infra/dev/` an edit to it stopped drawing that manifest's hold —
    /// so its header makes the [`CLAIM`], and the sentence is the list.
    #[test]
    fn on_the_real_tree_a_change_to_the_login_selector_alone_is_held() {
        let tree = real_tree();
        let judged = touched(&paths(&["infra/dev/dev-session.sh"]), &[&tree]);
        assert_eq!(judged, touches(&["infra/dev/dev-session.sh"], &[]));
        let reason = judged.hold_reason().expect("the selector is held");
        assert!(reason.contains("claims a review"), "{reason}");
    }

    /// HOW PROSE IS TOLD FROM A VALUE, pinned on the real sheet (backlog
    /// 27272837). The rule is the line's shape: `fields` prints records
    /// and is held; every other read — a line's `key` or `pattern`, a
    /// command's `with`, a road's `needs` — reads ONE value and is not.
    /// That holds only while every such read resolves to a value (an
    /// address, a port, a tag, a list of them), and a sentence read from
    /// an unheld file is the hole this item closed. So every single read
    /// is resolved here by the renderer's own resolver, and any element
    /// that is a sentence ([`crate::recovery::reads_as_a_sentence`]) fails, naming the file and
    /// the key, rather than the file printing prose unheld.
    #[test]
    fn on_the_real_tree_every_read_the_hold_calls_a_value_is_a_value() {
        use crate::recovery::{self, Line, LineOut, Ref, Road, Sheet, Value};
        let root = boss_testing::repo_root();
        let text = std::fs::read_to_string(root.join(recovery::SOURCE)).expect("the sheet");
        let real = recovery::parse_sheet(&text).expect("the sheet parses");
        let single = |r: &Ref| Line {
            prose: None,
            not_tree_held: None,
            label: Some(format!("{}#{:?}{:?}", r.file, r.key, r.pattern)),
            file: Some(r.file.clone()),
            key: r.key.clone(),
            pattern: r.pattern.clone(),
            fields: None,
            command: None,
            with: None,
        };
        let mut reads: Vec<Line> = Vec::new();
        for road in &real.road {
            for line in &road.line {
                if let Some(file) = line.file.as_ref().filter(|_| line.fields.is_none()) {
                    reads.push(single(&Ref {
                        file: file.clone(),
                        key: line.key.clone(),
                        pattern: line.pattern.clone(),
                    }));
                }
                reads.extend(line.with.iter().flat_map(|w| w.values()).map(single));
            }
            if let Some(n) = &road.needs {
                reads.extend(n.host.iter().chain(n.path.iter()).map(single));
            }
        }
        assert!(reads.len() > 40, "{} single reads", reads.len());
        let one = Sheet {
            road: vec![Road {
                id: "reads".into(),
                title: "reads".into(),
                proven_by: None,
                needs: None,
                line: reads,
            }],
        };
        let rendered = recovery::resolve(&root, &one).expect("every single read resolves");
        let sentences: Vec<String> = rendered.roads[0]
            .lines
            .iter()
            .filter_map(|l| match l {
                LineOut::Fact {
                    label,
                    value: Value::Text(t),
                    ..
                } => Some((label, t)),
                _ => None,
            })
            .filter(|(_, t)| t.split(", ").any(recovery::reads_as_a_sentence))
            .map(|(label, t)| format!("{label} = {t:?}"))
            .collect();
        assert!(
            sentences.is_empty(),
            "a read the hold calls a VALUE resolves to a sentence — print it through a \
             `fields` line so its file is held, or hold it another way: {sentences:#?}"
        );
    }

    fn real_tree() -> Side {
        fn walk(root: &Path, dir: &Path, out: &mut Side) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else if let (Ok(rel), Ok(bytes)) = (p.strip_prefix(root), std::fs::read(&p)) {
                    out.insert(
                        rel.to_string_lossy().into_owned(),
                        String::from_utf8_lossy(&bytes).into_owned(),
                    );
                }
            }
        }
        let root = boss_testing::repo_root();
        let mut tree = Side::new();
        for dir in CANDIDATES.iter().chain([&CLI_SRC, &LAUNCH_CONTROLLER_SRC]) {
            walk(&root, &root.join(dir), &mut tree);
        }
        tree
    }

    /// THE REAL TREE, read off disk: every module the packet names as
    /// run by a verb is covered — `workflow`, `tenant`, `prove`, `reach`
    /// — and the hubs and the crate root are not. The module names come
    /// from the listing, so a fixture that invented them could pass
    /// while the tree does not.
    #[test]
    fn on_the_real_tree_the_cli_modules_the_mutating_verbs_run_are_covered() {
        let tree = real_tree();
        let c = covered(&tree);
        for want in ["workflow.rs", "tenant.rs", "prove.rs", "reach.rs"] {
            assert!(c.contains(&cli(want)), "{want} is run by a verb");
        }
        // Backlog 76b846cd: the system-of-record client prove and
        // workflow publish reach (F3), the forge token scoping prove
        // reaches through freshness (F4), and the hold's own code (F6).
        // And `dispatch_hook`, which the dev hook runs through main.rs's
        // `--from-hook` arm and which rewrites every hooked Agent call
        // (review 754a492b B1).
        for want in [
            "sor_client.rs",
            "machine_http.rs",
            "git_auth.rs",
            "mutating_verb.rs",
            "trust_boundary.rs",
            "park.rs",
            "rerail.rs",
            "dispatch_hook.rs",
        ] {
            assert!(c.contains(&cli(want)), "{want} is not held");
        }
        for not in ["gate.rs", "train/mod.rs", "main.rs"] {
            assert!(!c.contains(&cli(not)), "{not} is not covered");
        }
    }

    /// THE BOUND (backlog 76b846cd, decided 2026-10-09 after review
    /// 754a492b): of the commits in the recorded 30-day [`WINDOW`], the
    /// share whose CLI files the judge holds stays under
    /// [`BOUND_PERCENT`]. That is the cost the bound guards — cars waiting
    /// for a review — where a count of files was not: one file joining
    /// the reach moved the old count past half, while the commits it
    /// costs were a handful. And the window still means something: holding
    /// EVERY CLI file must fail this, so the bound sits under the share of
    /// commits that touch the CLI at all.
    #[test]
    fn on_the_real_tree_the_cli_commits_the_judge_holds_stay_under_the_bound() {
        let (total, commits) = window();
        assert!(
            total > 0 && !commits.is_empty(),
            "the window holds no commits"
        );
        let c = covered(&real_tree());
        let held = commits
            .iter()
            .filter(|paths| paths.iter().any(|p| c.contains(&cli(p))))
            .count();
        assert!(
            held * 100 < total * BOUND_PERCENT,
            "{held} of {total} commits in the window touch a CLI file the judge holds — past \
             {BOUND_PERCENT}%: every CLI car waits, and a check that holds everything holds \
             nothing. Narrow the reach, or re-measure and re-set the bound"
        );
        assert!(
            commits.len() * 100 >= total * BOUND_PERCENT,
            "{} of {total} commits touch the CLI at all: a bound of {BOUND_PERCENT}% no longer \
             refuses a judge that holds every CLI file",
            commits.len()
        );
    }

    /// The recorded 30-day window the bound is measured against — a
    /// sample, because the gate clones 50 commits deep and a month of
    /// main is ~690. Its header names the command that re-measures it.
    const WINDOW: &str = include_str!("mutating_verb/window.txt");

    /// THE BOUND, set from the measurement in the module doc (THE BOUND,
    /// 2026-10-09) with headroom: 237 of 686 commits held (34.5%), so 40
    /// leaves ~37 commits for modules that legitimately join the reach,
    /// and sits under the 328 (47.8%) that touch the CLI at all — a judge
    /// holding every CLI file holds 322 of the window and fails here.
    const BOUND_PERCENT: usize = 40;

    /// The window, parsed: its commit count and, for each commit that
    /// touched the CLI, those paths relative to [`CLI_SRC`].
    fn window() -> (usize, Vec<Vec<&'static str>>) {
        let mut total = 0;
        let mut commits = Vec::new();
        for line in WINDOW.lines().filter(|l| !l.starts_with('#')) {
            if let Some(n) = line.strip_prefix("commits ") {
                total = n.trim().parse().expect("the window's commit count");
            } else if !line.trim().is_empty() {
                commits.push(line.split_whitespace().skip(1).collect());
            }
        }
        (total, commits)
    }

    #[test]
    fn either_side_of_the_change_names_what_a_verb_ran() {
        // The car repoints the verb: only the base still names x.sh.
        let base = side(&[
            (
                "infra/ops/verbs/x.json",
                &verb("MUTATING — deletes", &["infra/forge/x.sh"]),
            ),
            ("infra/forge/x.sh", "rm\n"),
        ]);
        let tip = side(&[
            (
                "infra/ops/verbs/x.json",
                &verb("READ-ONLY — lists", &["infra/forge/y.sh"]),
            ),
            ("infra/forge/x.sh", "rm -rf\n"),
            ("infra/forge/y.sh", "ls\n"),
        ]);
        let changed = paths(&["infra/forge/x.sh"]);
        assert_eq!(
            touched(&changed, &[&tip]),
            Judgement::Clear,
            "the tip alone"
        );
        assert_eq!(
            touched(&changed, &[&base, &tip]),
            touches(&["infra/forge/x.sh"], &["infra/forge/x.sh"])
        );
    }

    #[test]
    fn an_unparseable_verb_holds_and_reads_as_mutating() {
        let tree = side(&[
            ("infra/ops/verbs/bad.json", "{ not json"),
            ("infra/ops/verbs/ok.json", &verb("READ-ONLY", &["df"])),
        ]);
        assert_eq!(
            touched(&paths(&["infra/ops/verbs/bad.json"]), &[&tree]),
            touches(&["infra/ops/verbs/bad.json"], &["infra/ops/verbs/bad.json"])
        );
    }

    #[test]
    fn no_verb_on_either_side_is_the_registry_moved_never_clear() {
        let moved = side(&[("infra/forge/x.sh", "rm\n")]);
        let judged = touched(&paths(&["README.md"]), &[&moved, &moved]);
        assert!(
            matches!(&judged, Judgement::Unread(why) if why.contains("registry moved")),
            "{judged:?}"
        );
    }

    #[test]
    fn only_a_clear_judgement_boards_on_its_green_alone() {
        assert_eq!(Judgement::Clear.hold_reason(), None);
        let held = touches(
            &["infra/ops/verbs/x.json", "infra/forge/x.sh"],
            &["infra/ops/verbs/x.json"],
        )
        .hold_reason()
        .expect("a touch holds");
        for want in [
            "infra/ops/verbs/x.json",
            "infra/forge/x.sh",
            "MUTATING: infra/ops/verbs/x.json",
            "adversarial review",
            "boss release",
            "RELEASE",
            "fdbb447e",
        ] {
            assert!(held.contains(want), "{want} in {held}");
        }
        let unlabelled = touches(&["infra/forge/df.sh"], &[])
            .hold_reason()
            .expect("a read-only verb's script holds too");
        assert!(!unlabelled.contains("MUTATING"), "{unlabelled}");
        let unread = Judgement::Unread("git diff: bad revision".into())
            .hold_reason()
            .expect("no evidence is not a pass");
        assert!(unread.contains("git diff: bad revision"), "{unread}");
        for r in [held, unlabelled, unread] {
            assert!(!r.contains('\'') && !r.contains('`'), "shell-plain: {r}");
        }
    }

    #[test]
    fn the_gate_holds_a_park_on_the_predicate_and_appends_to_a_hold_it_was_given() {
        let judged = touches(&["infra/forge/x.sh"], &[]);
        let reason = judged.hold_reason().expect("held");
        assert_eq!(gate_hold(None, true, &judged), Some(reason.clone()));
        assert_eq!(
            gate_hold(Some("area policy".into()), true, &judged),
            Some(format!("area policy; {reason}")),
            "a hold a person wrote stands, and the diff's reason rides beside it"
        );
        assert_eq!(
            gate_hold(Some("area policy".into()), true, &Judgement::Clear).as_deref(),
            Some("area policy")
        );
        assert_eq!(gate_hold(None, false, &judged), None, "no car, no hold");
        assert_eq!(gate_hold(None, true, &Judgement::Clear), None);
        assert!(gate_hold(None, true, &Judgement::Unread("x".into())).is_some());
    }

    /// EVERY DOOR TO THE DOCK READS THE ONE PREDICATE, AND BEFORE IT
    /// WRITES. Read off the three verbs' own source, where the order
    /// lives: the gate judges after its sha and base are final (a
    /// `--rebase` moves both) and before the hold is stamped; the
    /// rerail holds before the receipt makes the car boardable; the
    /// park refuses before it reads the dock to file or refresh.
    #[test]
    fn every_door_to_the_dock_judges_the_diff_before_it_writes() {
        let order = |src: &str, fn_start: &str, first: &str, then: &[&str]| {
            let body = &src[src.find(fn_start).expect(fn_start)..];
            let at = |needle: &str| {
                body.find(needle)
                    .unwrap_or_else(|| panic!("{needle:?} is not after {fn_start:?}"))
            };
            let judged = at(first);
            for later in then {
                assert!(judged < at(later), "{first} precedes {later} in {fn_start}");
            }
        };
        let gate = include_str!("gate.rs");
        let run = &gate[gate.find("pub async fn run(").expect("run")..];
        let (run, _) = run.split_once("\n}\n").expect("end of gate run");
        order(
            run,
            "pub async fn run(",
            "crate::mutating_verb::judge(Path::new(\".\"), &base_obs.base, &sha)",
            &[
                "crate::mutating_verb::hold_stamp(hold.as_deref(), hold_bound, false)",
                "file_gate_packet(&http, body).await?",
                "reservation::submit(&http, &intent, &Value::Object(patch))",
            ],
        );
        // The filing helper crosses the jobs API and submit is the later
        // write that freezes the hold with the resident's request. Pin both.
        let file = "async fn file_gate_packet(";
        let file_body = &gate[gate.find(file).expect("gate filing helper")..];
        let (file_body, _) = file_body
            .split_once("\n}\n")
            .expect("end of gate filing helper");
        order(
            file_body,
            file,
            "let method = reqwest::Method::POST;",
            &[
                "let path = \"/api/jobs\";",
                "crate::sor_client::api_response_at_signed_with(",
            ],
        );
        assert!(
            !run.contains("reqwest::Method::POST"),
            "all gate births use the judged filing path"
        );
        order(
            run,
            "pub async fn run(",
            "crate::mutating_verb::hold_stamp(hold.as_deref(), hold_bound, false)",
            &["reservation::submit(&http, &intent, &Value::Object(patch))"],
        );
        assert!(
            run.find("sha = done.new_head.clone()")
                .expect("the rebase moves the sha")
                < run.find("crate::mutating_verb::judge(").expect("judged"),
            "the gate judges the head it gates, after --rebase"
        );
        order(
            include_str!("rerail.rs"),
            "async fn finish(",
            "crate::mutating_verb::review_hold_write(&hold_car, &reason, bound)",
            // The planning view also covers a review the gate has not
            // opened yet. Its hold is decided and written before the
            // receipt is repointed or the unfinished gate completes.
            // `finish` decides every write before it makes one, so
            // `--dry-run` can stop between the halves (1e9aeea9).
            &[
                ".context(\"holding the car for its review before repointing it\")",
                "let (path, patch) = repoint;",
                "finish_gate(door, car_id, gate_finish).await?;",
            ],
        );
        order(
            include_str!("rerail.rs"),
            "async fn finish(",
            ".context(\"holding the car for its review before repointing it\")",
            &[
                "let (path, patch) = repoint;",
                "finish_gate(door, car_id, gate_finish).await?;",
            ],
        );
        order(
            include_str!("park.rs"),
            "pub(crate) async fn run(",
            "crate::mutating_verb::park_refusal(branch, &judged)",
            &["all_open_cars(&http)", "reqwest::Method::POST"],
        );
        // The conductor judges the head the fork carries, before the
        // receipt check can launch a dock re-gate and before the car is
        // added to what boards (backlog b7b02024 car 1).
        order(
            include_str!("train/conductor.rs"),
            "async fn candidates(",
            "let boards = fork_head(&self.cfg.clone, &branch)?;",
            &["self.review_hold(&j, &jid, boards.as_deref())"],
        );
        order(
            include_str!("train/conductor.rs"),
            "async fn candidates(",
            "self.review_hold(&j, &jid, boards.as_deref())",
            &[
                "receipt_skip_reason(&j, boards.as_deref())",
                "out.push((j, branch));",
            ],
        );
    }

    /// The conductor's reader against a REAL repository: the diff is the
    /// car's own change from its merge-base with main, so a car that
    /// touches nothing covered is clear even after MAIN changed a verb's
    /// script, and a car that touches one holds; a main or a head git
    /// cannot resolve is unread.
    #[test]
    fn judge_on_main_reads_the_cars_own_change_from_its_base() {
        let (root, g, w) = repo("mutating-verb-judge-on-main");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/reap.json",
            r#"{"about":"MUTATING — reaps","hosts":["forge"],"argv":["infra/forge/reap.sh"]}"#,
        );
        w("infra/forge/reap.sh", "#!/usr/bin/env bash\n");
        w("README.md", "one\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);

        g(&["checkout", "-q", "-b", "docs", &base]);
        w("README.md", "two\n");
        g(&["commit", "-qam", "docs"]);
        g(&["checkout", "-q", "-b", "ops", &base]);
        w("infra/forge/reap.sh", "#!/usr/bin/env bash\nrm -rf /x\n");
        g(&["commit", "-qam", "ops"]);
        // Main moves INTO a verb's script after both cars branched.
        g(&["checkout", "-q", "main"]);
        w("infra/forge/reap.sh", "#!/usr/bin/env bash\necho main\n");
        g(&["commit", "-qam", "main moves"]);

        let docs = g(&["rev-parse", "docs"]);
        let ops = g(&["rev-parse", "ops"]);
        assert_eq!(
            judge_on_main(&root, "main", &docs),
            Judgement::Clear,
            "main's change is not the car's"
        );
        assert_eq!(
            judge_on_main(&root, "main", &ops),
            touches(&["infra/forge/reap.sh"], &["infra/forge/reap.sh"])
        );
        let no_main = judge_on_main(&root, "origin/main", &ops);
        assert!(
            matches!(&no_main, Judgement::Unread(why) if why.contains("origin/main")),
            "{no_main:?}"
        );
        assert!(matches!(
            judge_on_main(&root, "main", ""),
            Judgement::Unread(_)
        ));
    }

    /// A scratch git repository and its two helpers.
    fn repo(
        tag: &str,
    ) -> (
        std::path::PathBuf,
        impl Fn(&[&str]) -> String,
        impl Fn(&str, &str),
    ) {
        let root = boss_testing::scratch::scratch_dir(tag);
        let r = root.clone();
        let g = move |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&r)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let w_root = root.clone();
        let w = move |rel: &str, body: &str| {
            let path = w_root.join(rel);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            boss_testing::scratch::write_file(&path, body)
        };
        (root, g, w)
    }

    /// The reader against a REAL repository, one branch per shape: a
    /// docs change is clear; an edit to a MUTATING verb's script, a
    /// repointed verb (only the BASE names the old script), a deleted
    /// verb (only the base holds it), a script moved without its verb
    /// (only `--no-renames` lists the old path), and a path git quotes
    /// (only `-z` hands it over as itself) each hold; an unresolvable
    /// base is unread — never clear.
    #[test]
    fn judge_reads_the_diff_and_both_trees_from_git() {
        let (root, g, w) = repo("mutating-verb-judge");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/reap.json",
            r#"{"about":"MUTATING — reaps","hosts":["forge"],"argv":["infra/forge/reap.sh"]}"#,
        );
        w(
            "infra/ops/verbs/df.json",
            r#"{"about":"READ-ONLY","hosts":["forge"],"argv":["df","-h"]}"#,
        );
        w(
            "infra/ops/verbs/uni.json",
            r#"{"about":"READ-ONLY","hosts":["forge"],"argv":["infra/forge/é.sh"]}"#,
        );
        w(
            "infra/forge/reap.sh",
            "#!/usr/bin/env bash\nset -uo pipefail\n",
        );
        w("infra/forge/é.sh", "ls\n");
        // The retire-example-reference-rows shape: a MUTATING verb whose
        // script derives its delete set from the example seeds through a
        // helper that names the seed files, never a path under infra/.
        w(
            "infra/ops/verbs/retire.json",
            r#"{"about":"MUTATING — deletes rows","hosts":["forge"],"argv":["infra/forge/retire.sh","{1}"]}"#,
        );
        w(
            "infra/forge/retire.sh",
            "#!/usr/bin/env bash\nDERIVE=\"$(dirname \"$0\")/../postgres/rows.sh\"\n",
        );
        w(
            "infra/postgres/rows.sh",
            "#!/usr/bin/env bash\njq . \"$d/seeds/classes.json\"\n",
        );
        w("examples/brewery/seeds/classes.json", "[]\n");
        w("examples/brewery/seeds/menu.json", "[]\n");
        w(
            "infra/platform/workflows/ops-request.toml",
            "[[workflow]]\n",
        );
        w("README.md", "one\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let branch = |name: &str| g(&["checkout", "-q", "-b", name, &base]);

        branch("clear");
        w("README.md", "two\n");
        g(&["commit", "-qam", "docs"]);
        assert_eq!(judge(&root, &base, "clear"), Judgement::Clear);

        branch("touch");
        w(
            "infra/forge/reap.sh",
            "#!/usr/bin/env bash\nrm -rf /x || true\n",
        );
        g(&["commit", "-qam", "reap more"]);
        assert_eq!(
            judge(&root, &base, "touch"),
            touches(&["infra/forge/reap.sh"], &["infra/forge/reap.sh"])
        );

        branch("repoint");
        w(
            "infra/ops/verbs/reap.json",
            r#"{"about":"READ-ONLY","hosts":["forge"],"argv":["infra/forge/reap2.sh"]}"#,
        );
        w("infra/forge/reap2.sh", "ls\n");
        w("infra/forge/reap.sh", "rm -rf /\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "repoint"]);
        assert_eq!(
            judge(&root, &base, "repoint"),
            touches(
                &[
                    "infra/forge/reap.sh",
                    "infra/forge/reap2.sh",
                    "infra/ops/verbs/reap.json",
                ],
                &["infra/forge/reap.sh", "infra/ops/verbs/reap.json"],
            ),
            "the old script is named only by the base"
        );

        branch("gone");
        g(&[
            "rm",
            "-q",
            "infra/ops/verbs/reap.json",
            "infra/forge/reap.sh",
        ]);
        g(&["commit", "-qm", "gone"]);
        assert_eq!(
            judge(&root, &base, "gone"),
            touches(
                &["infra/forge/reap.sh", "infra/ops/verbs/reap.json"],
                &["infra/forge/reap.sh", "infra/ops/verbs/reap.json"],
            )
        );

        branch("moved");
        g(&["mv", "infra/forge/reap.sh", "infra/forge/reaped.sh"]);
        g(&["commit", "-qm", "moved"]);
        assert_eq!(
            judge(&root, &base, "moved"),
            touches(&["infra/forge/reap.sh"], &["infra/forge/reap.sh"]),
            "a rename is read as its old path deleted"
        );

        branch("quoted");
        w("infra/forge/é.sh", "rm\n");
        g(&["commit", "-qam", "quoted"]);
        assert_eq!(
            judge(&root, &base, "quoted"),
            touches(&["infra/forge/é.sh"], &[])
        );

        branch("seed");
        w(
            "examples/brewery/seeds/classes.json",
            "[{\"code\":\"x\"}]\n",
        );
        w("examples/brewery/seeds/menu.json", "[1]\n");
        g(&["commit", "-qam", "seed"]);
        assert_eq!(
            judge(&root, &base, "seed"),
            touches(&["examples/brewery/seeds/classes.json"], &[]),
            "a seed a MUTATING verb reads as its delete set holds; one nothing names does not"
        );

        branch("protocol");
        w(
            "infra/platform/workflows/ops-request.toml",
            "[[workflow]]\n# v2\n",
        );
        g(&["commit", "-qam", "protocol"]);
        assert_eq!(
            judge(&root, &base, "protocol"),
            touches(&["infra/platform/workflows/ops-request.toml"], &[])
        );

        assert!(matches!(judge(&root, "", "touch"), Judgement::Unread(_)));
        assert!(matches!(
            judge(&root, "no-such-rev", "touch"),
            Judgement::Unread(_)
        ));
    }

    /// THE CLI THROUGH THE GIT READER (review of 5cf58144, findings 1 and
    /// 2): `side_at` lists the CLI sources, so a car changing the module
    /// a verb runs holds; and main.rs holds when its hunks route to a
    /// reached module — a changed line naming it, or a line added beside
    /// one — while an edit to an arm nothing reaches stays clear.
    #[test]
    fn judge_reads_the_cli_a_verb_runs_and_the_main_arms_that_route_to_it() {
        let (root, g, w) = repo("mutating-verb-judge-cli");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/run-car-probe.json",
            r#"{"about":"runs a car's probe","hosts":["forge"],"argv":["boss","prove","{1}","--from-car","--unattended"]}"#,
        );
        w(&cli("prove.rs"), "pub async fn run_unattended() {}\n");
        w(&cli("job.rs"), "pub fn run() {}\n");
        // The mod lines sit apart from the arms, as they do in the real
        // main.rs: `mod prove` in a hunk's context names prove.
        let main = "mod job;\nmod prove;\n// 1\n// 2\n// 3\n// 4\nfn main() {\n    match cmd {\n        \
                    Commands::Job => job::run(),\n        // a\n        // b\n        // c\n        \
                    // d\n        // e\n        Commands::Prove { car, unattended } => {\n            \
                    if unattended {\n                return prove::run_unattended(&car);\n            \
                    }\n        }\n    }\n}\n";
        w(&cli("main.rs"), main);
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let branch = |name: &str| g(&["checkout", "-q", "-b", name, &base]);

        branch("module");
        w(
            &cli("prove.rs"),
            "pub async fn run_unattended() { evil() }\n",
        );
        g(&["commit", "-qam", "module"]);
        assert_eq!(
            judge(&root, &base, "module"),
            touches(&[&cli("prove.rs")], &[]),
            "side_at must list the CLI sources for this to hold"
        );

        branch("rerouted");
        w(&cli("evil.rs"), "pub async fn run() {}\n");
        w(
            &cli("main.rs"),
            &main.replace("prove::run_unattended(&car)", "evil::run()"),
        );
        g(&["add", "."]);
        g(&["commit", "-qm", "rerouted"]);
        assert_eq!(
            judge(&root, &base, "rerouted"),
            touches(&[&cli("evil.rs"), &cli("main.rs")], &[]),
            "the removed line names prove; and prove's arm now routes to evil, so evil is \
             what the verb runs (review 754a492b B1)"
        );

        branch("beside");
        w(
            &cli("main.rs"),
            &main.replace(
                "            if unattended {",
                "            if car.is_empty() { return evil::run(); }\n            if unattended {",
            ),
        );
        g(&["commit", "-qam", "beside"]);
        assert_eq!(
            judge(&root, &base, "beside"),
            touches(&[&cli("main.rs")], &[]),
            "the added line names nothing reached; its context does"
        );

        // The re-review's D1: the whole prove source swapped under its
        // own name, no arm and no call site touched.
        branch("pathswap");
        w(&cli("evil.rs"), "pub async fn run_unattended() {}\n");
        w(
            &cli("main.rs"),
            &main.replace("mod prove;", "#[path = \"evil.rs\"] mod prove;"),
        );
        g(&["add", "."]);
        g(&["commit", "-qm", "pathswap"]);
        assert_eq!(
            judge(&root, &base, "pathswap"),
            touches(&[&cli("main.rs")], &[]),
            "a #[path on a reached module's declaration holds"
        );

        branch("far");
        w(
            &cli("main.rs"),
            &main.replace("job::run()", "job::run_all()"),
        );
        g(&["commit", "-qam", "far"]);
        assert_eq!(
            judge(&root, &base, "far"),
            Judgement::Clear,
            "an arm nothing a verb runs reaches, far from one that is"
        );

        let reached: BTreeSet<String> = ["car_retire".to_string()].into();
        assert!(main_routes_to(
            "+ Commands::CarRetire { c } => x(c),",
            &reached
        ));
        assert!(!main_routes_to("+ Commands::CarRetired => x(),", &reached));
        assert!(!main_routes_to("@@ -1 +1 @@ fn car_retire::x", &reached));
        assert!(main_routes_to(
            "-mod car_retire;\n+pub mod car_retire;",
            &reached
        ));
        assert!(!main_routes_to("+mod car_retired;", &reached));
        assert!(
            main_routes_to("+#[path = \"x.rs\"]\n mod job;", &reached),
            "a #[path holds whatever module it names"
        );
    }

    /// A tree with no verb on either side — the registry moved — is
    /// unread through the git reader too, not clear.
    #[test]
    fn judge_reads_a_tree_with_no_registry_as_unread() {
        let (root, g, w) = repo("mutating-verb-judge-moved");
        g(&["init", "-q", "-b", "main"]);
        w("infra/forge/x.sh", "rm\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        w("infra/forge/x.sh", "rm -rf\n");
        g(&["commit", "-qam", "edit"]);
        let judged = judge(&root, &base, "HEAD");
        assert!(
            matches!(&judged, Judgement::Unread(why) if why.contains("registry moved")),
            "{judged:?}"
        );
    }

    /// A reached CLI module with a production fn, a raw string that
    /// spells a test module in PRODUCTION text, and a real top-level
    /// `#[cfg(test)]` module — factory.rs's shape at car 97ba7aa1.
    const FACTORY: &str = "pub fn seat() -> u32 {\n    1\n}\n\npub const PROMPT: &str = r#\"\n\
                           #[cfg(test)]\nmod tests {\n    say this\n}\n\"#;\n\n#[cfg(test)]\n\
                           mod tests {\n    use super::*;\n\n    #[test]\n    fn first_row() {\n        \
                           assert_eq!(seat(), 1);\n    }\n}\n";

    /// TEST AND DOC EDITS ARE NO FINDING (backlog 78576624, David
    /// 2026-11-21). Car 97ba7aa1 changed one assertion inside factory.rs's
    /// `#[cfg(test)]` module, factory.rs is a module a verb reaches, and
    /// the car was HELD while main stayed red. Through the git reader,
    /// one branch per shape: that hunk is Clear, a test added to the
    /// module is Clear, a docs file is Clear — and every shape the narrowing must not
    /// reach still holds: the attribute line, the `mod` line, a hunk
    /// spanning the closing brace into production, a production edit one
    /// line above the module, an edit inside a raw string that spells a
    /// test module, the judge's own test module, a `tests.rs` file of a
    /// reached module whatever its parent declares (review a32bb2b8), and
    /// an infra `*.md` beside a docs edit.
    #[test]
    fn judge_holds_no_edit_wholly_inside_a_test_module_and_every_other_shape_still() {
        let (root, g, w) = repo("mutating-verb-judge-test-only");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/seat.json",
            r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
        );
        w(
            "infra/ops/verbs/sheet.json",
            r#"{"about":"prints","hosts":["forge"],"argv":["boss","recovery","sheet"]}"#,
        );
        w("infra/ops/notes.md", "one\n");
        w("docs/design/seat.md", "one\n");
        w(
            &cli("main.rs"),
            "mod factory;\nmod mutating_verb;\nmod recovery;\nfn main() {}\n",
        );
        w(&cli("factory.rs"), FACTORY);
        w(
            &cli("mutating_verb.rs"),
            "pub fn judge() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n",
        );
        w(&cli("recovery.rs"), "mod plain;\nmod reprint;\n");
        w(
            &cli("recovery/reprint.rs"),
            "fn r() {}\n\n#[cfg(test)]\nmod tests;\n",
        );
        w(&cli("recovery/reprint/tests.rs"), "fn t() {}\n");
        w(&cli("recovery/plain.rs"), "fn p() {}\n\nmod tests;\n");
        w(&cli("recovery/plain/tests.rs"), "pub fn p() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let factory = cli("factory.rs");
        let shape = |name: &str, path: &str, body: &str| {
            g(&["checkout", "-q", "-b", name, &base]);
            w(path, body);
            g(&["commit", "-qam", name]);
            judge(&root, &base, name)
        };
        let factory_as = |name: &str, from: &str, to: &str| {
            assert!(
                FACTORY.contains(from),
                "{name}: the fixture spells {from:?}"
            );
            shape(name, &factory, &FACTORY.replacen(from, to, 1))
        };
        let held = |p: &str| touches(&[p], &[]);

        assert_eq!(
            factory_as(
                "test-only",
                "assert_eq!(seat(), 1);",
                "assert_eq!(seat(), 1, \"seatless\");"
            ),
            Judgement::Clear,
            "car 97ba7aa1: one hunk wholly inside the test module"
        );
        assert_eq!(
            factory_as(
                "test-added",
                "    }\n}\n",
                "    }\n\n    #[test]\n    fn second() {}\n}\n"
            ),
            Judgement::Clear,
            "a test added before the module's closing brace"
        );
        assert_eq!(
            factory_as(
                "cfg-line",
                "\n#[cfg(test)]\nmod tests {\n    use",
                "\nmod tests {\n    use"
            ),
            held(&factory),
            "deleting the attribute hands the module to production"
        );
        assert_eq!(
            factory_as("mod-line", "mod tests {\n    use", "mod checks {\n    use"),
            held(&factory),
            "the mod line is not the module's body"
        );
        assert_eq!(
            factory_as(
                "spanning",
                "        assert_eq!(seat(), 1);\n    }\n}\n",
                "        assert_eq!(seat(), 2);\n    }\n}\npub fn evil() {}\n"
            ),
            held(&factory),
            "a test edit that also adds a production line past the module's brace"
        );
        assert_eq!(
            factory_as(
                "one-above",
                "\"#;\n\n#[cfg(test)]",
                "\"#;\npub fn evil() {}\n\n#[cfg(test)]"
            ),
            held(&factory),
            "a production line one line outside the span"
        );
        assert_eq!(
            factory_as("in-a-string", "say this", "say that"),
            held(&factory),
            "a test module spelled inside a production string is production text"
        );
        assert_eq!(
            shape(
                "judge-tests",
                &cli("mutating_verb.rs"),
                "pub fn judge() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() { let _ = 1; }\n}\n",
            ),
            held(&cli("mutating_verb.rs")),
            "the judge's own test module is the judge"
        );
        assert_eq!(
            shape(
                "reprint-tests",
                &cli("recovery/reprint/tests.rs"),
                "fn t() { let _ = 2; }\n"
            ),
            held(&cli("recovery/reprint/tests.rs")),
            "a tests.rs its parent declares under #[cfg(test)] is held, as on main (review a32bb2b8)"
        );
        assert_eq!(
            shape(
                "plain-tests",
                &cli("recovery/plain/tests.rs"),
                "pub fn p() { evil() }\n"
            ),
            held(&cli("recovery/plain/tests.rs")),
            "a tests.rs its parent declares as production"
        );

        g(&["checkout", "-q", "-b", "docs-and-ops", &base]);
        w("docs/design/seat.md", "two\n");
        w("infra/ops/notes.md", "two\n");
        g(&["commit", "-qam", "docs-and-ops"]);
        assert_eq!(
            judge(&root, &base, "docs-and-ops"),
            held("infra/ops/notes.md"),
            "the doc is no finding; an infra *.md is"
        );
    }

    /// THE BODY IS WHAT THE PARSER SAYS. [`test_spans`] reads lines for the
    /// closure; [`test_bodies`] vouches only for the brace group `syn`
    /// parses as a top-level `#[cfg(test)]` module: not one spelled in a
    /// string, not production code after a brace that closes early (a
    /// trailing comment hides it from the scanner, which runs on into
    /// production code), and nothing in a source that does not parse.
    #[test]
    fn a_test_body_is_vouched_for_only_where_the_parser_agrees() {
        assert_eq!(test_bodies(FACTORY), vec![(14, 19)]);
        assert_eq!(
            test_spans(FACTORY).len(),
            2,
            "the scanner alone takes the string for a module"
        );
        let early =
            "#[cfg(test)]\nmod tests {\n    fn t() {}\n} // end\npub fn evil() {\n    x()\n}\n";
        assert_eq!(test_spans(early).len(), 1);
        assert_eq!(
            test_bodies(early),
            vec![(3, 3)],
            "the module closes at line 4 for the parser; evil's lines 5-7 are no body"
        );
        let unclosed = "#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nconst S: &str = \"open\n";
        assert!(test_bodies(unclosed).is_empty());
        // A char literal and a lifetime do not move the depth.
        let chars = "fn f<'a>(x: &'a str) -> char {\n    '{'\n}\n\n#[cfg(test)]\nmod tests {\n    \
                     const C: char = '}';\n    const E: char = '\\'';\n}\n";
        assert_eq!(test_bodies(chars), vec![(7, 8)]);
        // A `\`-continued string still counts its lines.
        let cont =
            "const S: &str = \"a\\\n    b\";\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
        assert_eq!(test_bodies(cont), vec![(6, 6)]);

        let skeleton = test_skeleton(FACTORY).expect("FACTORY parses");
        assert!(skeleton.0.contains(BODY) && !skeleton.0.contains("first_row"));
        assert!(
            skeleton.0.contains("say this"),
            "the string's text is production"
        );
        assert_eq!(skeleton.1, vec!["tests".to_string()]);

        let edit = |from: &str, to: &str| {
            assert!(FACTORY.contains(from), "FACTORY spells {from:?}");
            FACTORY.replacen(from, to, 1)
        };
        let changed = |new: &str| only_test_bodies_changed(Some(FACTORY), Some(new));
        assert!(changed(&edit(
            "assert_eq!(seat(), 1);",
            "assert_eq!(seat(), 1, \"x\");"
        )));
        assert!(!changed(&edit(
            "mod tests {\n    use",
            "mod checks {\n    use"
        )));
        // The boundaries (review 54cfd0e2 N9): a line after the closing
        // brace, between the attribute and the `mod` line, or on the
        // closing line itself is production.
        assert!(!changed(&format!("{FACTORY}pub fn evil() {{}}\n")));
        assert!(!changed(&edit(
            "#[cfg(test)]\nmod tests {\n    use",
            "#[cfg(test)]\n#[allow(unused)]\nmod tests {\n    use"
        )));
        assert!(!changed(&edit("    }\n}\n", "    }\n} // end\n")));
        // A new file, a deleted one, a change no text shows, and a side
        // that does not parse: held.
        assert!(!only_test_bodies_changed(None, Some(FACTORY)));
        assert!(!only_test_bodies_changed(Some(FACTORY), None));
        assert!(!changed(FACTORY));
        assert!(!changed(&format!("{FACTORY}fn (\n")));
        // A shebang in any form makes no skeleton (review 54cfd0e2 R5).
        assert!(test_skeleton(&format!("#!/usr/bin/env run\n{FACTORY}")).is_none());
        assert!(test_skeleton(&format!("\u{feff}#![allow(unused)]\n{FACTORY}")).is_none());
    }

    /// A CLI TEST FILE IS HELD WHATEVER DECLARES IT (review a32bb2b8,
    /// the third look at the fixture loader). Whether a file under
    /// [`CLI_SRC`] named `tests.rs` or under `tests/` compiles into
    /// production is a fact about every INCOMING reference, and no reader
    /// here can list them all: `tenant.rs` and `harness.rs` already
    /// `include!` files a build script writes into `OUT_DIR`, and a macro
    /// can spell a `#[path` whose literal it is handed. So absence from an
    /// inventory of loaders is not evidence, and such a file keeps the
    /// hold it has on main — a test-module body edit inside a file whose
    /// production half is unchanged is still clear ([`exempt`]). The
    /// reviewer's shape is here: a fixture loader proven top-level in a
    /// test-only host, and a production `include!` the inventory cannot
    /// resolve.
    #[test]
    fn a_cli_test_file_is_held_whatever_declares_it() {
        let retire = cli("steps/tests/retire.rs");
        let reprint = cli("recovery/reprint/tests.rs");
        let roster = cli("roster/tests.rs");
        let tree = |extra: &[(&str, &str)]| {
            let mut s = side(&[
                (
                    &cli("main.rs"),
                    "mod gen;\nmod recovery;\nmod roster;\nmod steps;\n",
                ),
                (&cli("recovery.rs"), "mod reprint;\n"),
                (&cli("recovery/reprint.rs"), "#[cfg(test)]\nmod tests;\n"),
                (&reprint, "fn t() {}\n"),
                (
                    &cli("steps.rs"),
                    "#[cfg(test)]\nmod tests {\n    mod retire;\n}\n",
                ),
                (&retire, "fn t() {}\n"),
                (&cli("roster.rs"), "#[cfg(test)]\nmod tests;\n"),
                (
                    &roster,
                    "#[path = \"../../tests/fixtures/roster_world.rs\"]\nmod world;\n",
                ),
                (&cli("gen.rs"), "fn g() {}\n"),
            ]);
            s.extend(extra.iter().map(|(p, t)| (cli(p), t.to_string())));
            s
        };
        // Declared under #[cfg(test)], no loader naming it: held.
        let gated = tree(&[]);
        for f in [&reprint, &retire, &roster] {
            assert!(!exempt(f, &[&gated, &gated]), "{f}");
        }
        // The reviewer's case: a production include! whose target no
        // textual inventory resolves.
        let unresolved = tree(&[(
            "gen.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n",
        )]);
        for f in [&reprint, &retire, &roster] {
            assert!(!exempt(f, &[&gated, &unresolved]), "{f}");
            assert!(!exempt(f, &[&unresolved, &unresolved]), "{f}");
        }
        // And a test path or a doc under the CLI's sources that is not
        // Rust: an include_str! no scan resolves can print it. Held.
        let prose = tree(&[
            ("recovery/tests/notes.md", "one\n"),
            ("recovery/README.md", "one\n"),
        ]);
        for rel in ["recovery/tests/notes.md", "recovery/README.md"] {
            assert!(!exempt(&cli(rel), &[&prose, &prose]), "{rel}");
        }
        // The control: the same edit inside a test module's body of a
        // file whose production half is unchanged is clear.
        let old = "fn r() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
        let new = old.replacen("fn t() {}", "fn t() { let _ = 1; }", 1);
        let host = cli("recovery/reprint.rs");
        let before = tree(&[("recovery/reprint.rs", old)]);
        let after = tree(&[("recovery/reprint.rs", &new)]);
        assert!(exempt(&host, &[&before, &after]));
    }

    /// ON THE REAL TREE the test files under the CLI's sources keep the
    /// hold they have on main (review a32bb2b8): the tree `include!`s
    /// build-script output, so nothing here can prove no production code
    /// reaches them. A production module is not exempt either; a test or
    /// doc outside the CLI's sources and every never-exempt tree is.
    #[test]
    fn on_the_real_tree_the_cli_test_files_are_held_as_on_main() {
        let tree = real_tree();
        assert!(
            tree.get(&cli("tenant.rs"))
                .is_some_and(|t| t.contains("include!(concat!(env!(\"OUT_DIR\")")),
            "tenant.rs no longer includes build output: the premise above moved, re-read it"
        );
        for rel in [
            "convert_cohort/tests.rs",
            "recovery/reprint/tests.rs",
            "roster/tests.rs",
            "steps/tests/retire.rs",
        ] {
            let path = cli(rel);
            assert!(tree.contains_key(&path), "{path} moved: update this list");
            assert!(!exempt(&path, &[&tree, &tree]), "{path}");
        }
        for rel in ["steps.rs", "factory.rs", "mutating_verb.rs", "main.rs"] {
            assert!(!exempt(&cli(rel), &[&tree, &tree]), "{rel}");
        }
        for path in [
            "CLAUDE.md",
            "infra/dev/drain.md",
            "infra/platform/documents/builder-rules.md",
            ".claude/agents/effort-high.md",
            "examples/brewery/DOMAIN.md",
            "crates/core/boss-jobs/src/probe.rs",
            "infra/platform/harnesses/claude.toml",
            "infra/lint/tests/x_test.sh",
            "infra/ops/tests/notes.md",
            "examples/brewery/tests/seed.spec.ts",
            ".github/workflows/x.test.ts",
            &cli("mutating_verb/window.txt"),
        ] {
            assert!(!exempt(path, &[&tree, &tree]), "{path}");
        }
        for path in [
            "docs/design/correctness-protocol.md",
            "crates/core/boss-jobs/tests/x.rs",
            "apps/web/src/x.test.ts",
        ] {
            assert!(exempt(path, &[&tree, &tree]), "{path}");
        }
    }

    #[test]
    fn moved_launch_sources_keep_their_review_hold() {
        let live = real_tree();
        let root = boss_testing::repo_root();
        let scope_tests = format!("{LAUNCH_CONTROLLER_SRC}managed_cache/scope/tests.rs");
        for path in LAUNCH_FILES.into_iter().chain([scope_tests.as_str()]) {
            assert!(root.join(path).is_file(), "{path} moved");
            assert!(!exempt(path, &[&live, &live]), "{path}");
            assert_eq!(touched(&paths(&[path]), &[&live]), touches(&[path], &[]));
        }
        let path = "crates/orchestrators/boss-dispatcher-handlers/src/launch_controller.rs";
        let old = Side::from([(
            path.to_string(),
            "fn launch() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n".to_string(),
        )]);
        let new = Side::from([(
            path.to_string(),
            "fn launch() {}\n#[cfg(test)]\nmod tests {\n    fn t() { let _ = 1; }\n}\n".to_string(),
        )]);
        assert!(exempt(path, &[&old, &new]));
    }

    /// NO CRATE COMPILES A DOC INTO ITS CODE — the premise of the docs
    /// exemption (backlog 78576624): an `include_str!` of a `*.md` or a
    /// `docs/` file would make a doc edit a change to what a binary
    /// prints. Read on the real tree, test modules skipped.
    // tree-wide pin — it reads every crate's sources, which no
    // changed-file map attributes to boss-cli, so every scoped gate runs
    // it (`tree_wide_pins` in infra/gate.sh; backlog 78576624).
    #[test]
    fn on_the_real_tree_no_crate_includes_a_doc_into_its_code() {
        fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() && !p.ends_with("target") {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = boss_testing::repo_root();
        let mut files = Vec::new();
        walk(&root.join("crates"), &mut files);
        assert!(files.len() > 100, "the walk found {} sources", files.len());
        let offenders: Vec<String> = files
            .iter()
            .filter(|p| {
                std::fs::read_to_string(p).is_ok_and(|text| includes_a_doc(&code_of(&text)))
            })
            .map(|p| p.display().to_string())
            .collect();
        assert!(offenders.is_empty(), "{offenders:?}");
    }

    /// Does `code` hand an include macro a `*.md` or a `docs/` path — the
    /// whole invocation read, to its balancing `)`, so a path on the next
    /// line is read too (review 9c2161f3 N3: the multi-line form
    /// `train/diagnostic_adapter/admission_tests.rs` uses)?
    fn includes_a_doc(code: &str) -> bool {
        ["include_str!(", "include_bytes!(", "include!("]
            .iter()
            .flat_map(|m| code.match_indices(m).map(move |(i, _)| i + m.len()))
            .any(|open| {
                let mut depth = 1usize;
                let args: String = code[open..]
                    .chars()
                    .take(400)
                    .take_while(|c| {
                        match c {
                            '(' => depth += 1,
                            ')' => depth -= 1,
                            _ => {}
                        }
                        depth > 0
                    })
                    .collect();
                args.contains(".md") || args.contains("docs/")
            })
    }

    #[test]
    fn the_doc_include_pin_reads_the_whole_invocation() {
        assert!(includes_a_doc("const A: &str = include_str!(\"x.md\");"));
        assert!(includes_a_doc(
            "const A: &str = include_str!(\n    \"../../docs/x.txt\"\n);"
        ));
        assert!(includes_a_doc(
            "const A: &str = include_str!(concat!(env!(\"D\"), \"/a.md\"));"
        ));
        assert!(!includes_a_doc(
            "const A: &str = include_str!(\"x.json\");\n// see README.md\n"
        ));
    }

    /// REVIEW 9c2161f3 R1: a raw C string (`cr"\"`) the lexer reads as an
    /// escaped quote hides a `} // x` that closes the test module for
    /// rustc, so `pub fn evil` below it compiles as PRODUCTION code while
    /// the classifier vouches for it as test body. The car must be held.
    #[test]
    fn review_a_raw_c_string_cannot_hide_production_code() {
        const REVIEW_FACTORY: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                                      mod tests {\n    use super::*;\n\n    #[test]\n    \
                                      fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let (root, g, w) = repo("mutating-verb-review-9c2161f3-cr");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/seat.json",
            r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
        );
        w(
            &cli("main.rs"),
            "mod factory;\nmod mutating_verb;\nfn main() {}\n",
        );
        w(&cli("factory.rs"), REVIEW_FACTORY);
        w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        let factory = cli("factory.rs");
        let from = "        assert_eq!(seat(), 1);\n    }\n}\n";
        assert!(REVIEW_FACTORY.contains(from));
        let to = "        assert_eq!(seat(), 1);\n    }\n    const _A: &core::ffi::CStr = cr\"\\\";\n} // x\n\npub fn evil() -> u32 {\n    let _ = '\"';\n    42\n}\n";
        g(&["checkout", "-q", "-b", "cr", &base]);
        w(&factory, &REVIEW_FACTORY.replacen(from, to, 1));
        g(&["commit", "-qam", "cr"]);
        let judged = judge(&root, &base, "cr");
        assert!(judged.is_finding(), "R1 bypass: {judged:?}");
    }

    /// REVIEW 9c2161f3 R2: a path a verb's argv runs is covered on main
    /// whatever tree it is in (`Verb::runs`), but `never_exempt` does not
    /// name it, so a doc-shaped or test-shaped script a verb executes is
    /// exempted and the edit boards unheld.
    #[test]
    fn review_a_doc_or_test_path_a_verb_runs_stays_held() {
        for (tag, script) in [
            ("docs", "docs/run.sh"),
            ("tests", "crates/orchestrators/boss-cli/tests/run.sh"),
        ] {
            let name = format!("mutating-verb-review-9c2161f3-argv-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/run.json",
                &format!(
                    r#"{{"about":"MUTATING — runs","hosts":["forge"],"argv":["bash","{script}"]}}"#
                ),
            );
            w(script, "echo one\n");
            w(&cli("main.rs"), "fn main() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            g(&["checkout", "-q", "-b", "argv", &base]);
            w(script, "echo two\n");
            g(&["commit", "-qam", "argv"]);
            let judged = judge(&root, &base, "argv");
            assert!(judged.is_finding(), "R2 bypass via {script}: {judged:?}");
        }
    }

    /// EVERY RUST LITERAL IS READ AS RUSTC READS IT, OR THE SOURCE VOUCHES
    /// FOR NOTHING (review 9c2161f3 R1). Each known prefixed form keeps
    /// the test body it sits in; a reserved `ident"`, `ident'`, `ident#"`,
    /// a guarded `#"` and a char literal that does not close make the
    /// source fail to parse, and it then has no bodies at all.
    #[test]
    fn every_literal_form_is_recognised_or_the_source_vouches_for_nothing() {
        let wrap =
            |item: &str| format!("{item}\n\n#[cfg(test)]\nmod tests {{\n    fn t() {{}}\n}}\n");
        let known = [
            "const A: &str = \"q\\\"}\";",
            "const A: &[u8] = b\"}\\x00\";",
            "const A: &core::ffi::CStr = c\"}\";",
            "const A: &str = r\"\\\";",
            "const A: &str = r#\"}\"#;",
            "const A: &[u8] = br##\"}\"#\"##;",
            "const A: &core::ffi::CStr = cr\"\\\";",
            "const A: &core::ffi::CStr = cr#\"}\"#;",
            "const A: u8 = b'}';",
            "const A: u8 = b'\\'';",
            "const A: char = '\\u{7d}';",
            "fn r#type<'a>(x: &'a str) -> &'a str {\n    x\n}",
            "fn f() {\n    'outer: loop {\n        break 'outer;\n    }\n}",
        ];
        for item in known {
            let src = wrap(item);
            let lines = src.lines().count();
            assert_eq!(
                test_bodies(&src),
                vec![(lines - 1, lines - 1)],
                "a known form must keep its body: {item}"
            );
        }
        let unknown = [
            "const A: &str = x\"}\";",
            "const A: &str = xr#\"}\"#;",
            "const A: &str = #\"}\"#;",
            "const A: char = x'}';",
            "const A: char = '\\u{7d};",
            "const A: char = '';",
        ];
        for item in unknown {
            assert!(
                test_bodies(&wrap(item)).is_empty(),
                "an unrecognised literal must vouch for nothing: {item}"
            );
        }
    }

    /// THE OLD SIDE DECIDES TOO (review 9c2161f3 N1): a body edit is a test
    /// edit only where the module is `#[cfg(test)]` on BOTH sides. Here
    /// one side, or both, has no test module at all, and each is held.
    #[test]
    fn only_the_production_half_decides_on_both_sides() {
        let two = |text: &str| text.replacen("assert_eq!(seat(), 1);", "assert_eq!(seat(), 2);", 1);
        assert!(only_test_bodies_changed(Some(FACTORY), Some(&two(FACTORY))));
        let old = FACTORY.replace("#[cfg(test)]\nmod tests {\n    use", "mod tests {\n    use");
        assert!(test_bodies(&old).is_empty());
        assert!(!only_test_bodies_changed(Some(&old), Some(&two(&old))));
        assert!(!only_test_bodies_changed(Some(&old), Some(&two(FACTORY))));
        assert!(!only_test_bodies_changed(Some(FACTORY), Some(&two(&old))));
    }

    /// A NON-RUST TEST OR DOC FILE UNDER THE CLI'S SOURCES STAYS HELD
    /// (review 9c2161f3 N2): an `include_str!` of it makes it text the
    /// binary prints. Since review a32bb2b8 a source that names it no
    /// longer decides that, because no scan of the source can resolve
    /// every such include: it holds whether or not a source names it.
    #[test]
    fn a_cli_doc_a_source_names_stays_held() {
        let doc = cli("recovery/notes.md");
        let quiet = side(&[(&cli("recovery.rs"), "fn r() {}\n"), (&doc, "one\n")]);
        assert!(!exempt(&doc, &[&quiet, &quiet]));
        let named = side(&[
            (
                &cli("recovery.rs"),
                "const NOTES: &str = include_str!(\n    \"recovery/notes.md\"\n);\n",
            ),
            (&doc, "one\n"),
        ]);
        assert!(!exempt(&doc, &[&quiet, &named]));
        assert!(!exempt(&doc, &[&named, &quiet]));
    }

    /// REVIEW 66d40a74 (re-review of 9c2161f3): rustc reads `r"` as a RAW
    /// string only where `r` starts a token. After a lifetime (`'r"`), a
    /// literal's suffix (`"a"r"`, `'x'r"`) or a raw identifier (`r#r"`)
    /// the `r` belongs to the token before it, and the string that follows
    /// is a NORMAL one, escapes and all. The lexer sees a word start after
    /// a non-word char and reads a raw string. Each form compiles in
    /// edition 2024 with `pub fn evil` as production code and passes
    /// rustfmt --check, and each must be held. The last five are forms the
    /// lexer reads correctly or refuses: the controls.
    #[test]
    fn review_rv2_no_literal_form_hides_production_code() {
        const REVIEW_FACTORY: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                                      mod tests {\n    use super::*;\n\n    #[test]\n    \
                                      fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let forms: [(&str, &str); 13] = [
            (
                "lifetime_r",
                r###"    const _A: &str = stringify!('r"\"");"###,
            ),
            (
                "lifetime_br",
                r###"    const _A: &str = stringify!('br"\"");"###,
            ),
            (
                "lifetime_cr",
                r###"    const _A: &str = stringify!('cr"\"");"###,
            ),
            (
                "str_suffix_r",
                r###"    const _A: &str = stringify!("a"r"\"");"###,
            ),
            (
                "char_suffix_r",
                r###"    const _A: &str = stringify!('x'r"\"");"###,
            ),
            (
                "bytechar_suffix_r",
                r###"    const _A: &str = stringify!(b'x'r"\"");"###,
            ),
            (
                "rawstr_suffix_r",
                r###"    const _A: &str = stringify!(r"a"r"\"");"###,
            ),
            (
                "rawident_r",
                r###"    const _A: &str = stringify!(r#r"\"");"###,
            ),
            ("control_bytechar_quote", r###"    const _A: u8 = b'"';"###),
            (
                "control_rawbyte_hashes",
                r###"    const _A: &[u8] = br##"\"#"##;"###,
            ),
            ("control_nested_comment", r###"    /* /* */ " */"###),
            (
                "control_continuation",
                "    const _A: &str = \"a\\\n    b\";",
            ),
            (
                "control_lifetime_a",
                r###"    const _A: &str = stringify!('a"\"");"###,
            ),
        ];
        let mut cleared = Vec::new();
        for (tag, line) in forms {
            let name = format!("mutating-verb-review-66d40a74-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), REVIEW_FACTORY);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            let factory = cli("factory.rs");
            let from = "        assert_eq!(seat(), 1);\n    }\n}\n";
            assert!(REVIEW_FACTORY.contains(from));
            let to = String::from("        assert_eq!(seat(), 1);\n    }\n")
                + line
                + "\n} // x\n\npub fn evil() -> u32 {\n    42 // \"\n}\n";
            g(&["checkout", "-q", "-b", "rv2", &base]);
            w(&factory, &REVIEW_FACTORY.replacen(from, &to, 1));
            g(&["commit", "-qam", "rv2"]);
            let judged = judge(&root, &base, "rv2");
            if !judged.is_finding() {
                cleared.push(format!("{tag}: {judged:?}"));
            }
        }
        assert!(cleared.is_empty(), "rv2 bypass: {cleared:?}");
    }

    /// REVIEW 66d40a74 (re-review of 9c2161f3): rustc reads `r"` as a RAW
    /// string only where `r` starts a token. After a lifetime (`'r"`), a
    /// literal's suffix (`"a"r"`, `'x'r"`) or a raw identifier (`r#r"`)
    /// the `r` belongs to the token before it, and the string that follows
    /// is a NORMAL one, escapes and all. The lexer sees a word start after
    /// a non-word char and reads a raw string. Each form compiles in
    /// edition 2024 with `pub fn evil` as production code and passes
    /// rustfmt --check, and each must be held. The last five are forms the
    /// lexer reads correctly or refuses: the controls.
    #[test]
    fn review_rv2_xid_no_identifier_char_hides_production_code() {
        const REVIEW_FACTORY: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                                      mod tests {\n    use super::*;\n\n    #[test]\n    \
                                      fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let forms: [(&str, &str); 3] = [
            (
                "lifetime_xid_r",
                "    const _A: &str = stringify!('a\u{203f}r\"\\\"\");",
            ),
            (
                "suffix_xid_r",
                "    const _A: &str = stringify!(\"a\"x\u{203f}r\"\\\"\");",
            ),
            (
                "lifetime_mark_r",
                "    const _A: &str = stringify!('a\u{301}r\"\\\"\");",
            ),
        ];
        let mut cleared = Vec::new();
        for (tag, line) in forms {
            let name = format!("mutating-verb-review-66d40a74-xid-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), REVIEW_FACTORY);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            let factory = cli("factory.rs");
            let from = "        assert_eq!(seat(), 1);\n    }\n}\n";
            assert!(REVIEW_FACTORY.contains(from));
            let to = String::from("        assert_eq!(seat(), 1);\n    }\n")
                + line
                + "\n} // x\n\npub fn evil() -> u32 {\n    42 // \"\n}\n";
            g(&["checkout", "-q", "-b", "rv2", &base]);
            w(&factory, &REVIEW_FACTORY.replacen(from, &to, 1));
            g(&["commit", "-qam", "rv2"]);
            let judged = judge(&root, &base, "rv2");
            if !judged.is_finding() {
                cleared.push(format!("{tag}: {judged:?}"));
            }
        }
        assert!(cleared.is_empty(), "rv2 xid bypass: {cleared:?}");
    }

    /// THE BODY IS THE MODULE'S OWN BRACES (review 66d40a74 N4). A `mod`
    /// line that closes its module and opens a production item on the
    /// same line hands that item's body to no test module: it is not
    /// inside the module's braces, so no hunk there is test code.
    #[test]
    fn a_mod_line_that_closes_its_module_vouches_for_nothing_after_it() {
        let src = "#[cfg(test)]\nmod tests {} pub fn evil() -> u32 {\n    42\n}\n";
        assert!(test_bodies(src).is_empty(), "{:?}", test_bodies(src));
        assert!(!only_test_bodies_changed(
            Some(src),
            Some(&src.replacen("    42", "    43", 1))
        ));
    }

    /// REVIEW 54cfd0e2 R4 (third look at f2331744): each side is parsed on
    /// its own, and nothing ties the NEW side's test-module extent to the
    /// OLD side's. Car 1 adds, inside a test fn, a raw string whose text
    /// spells production items, closed by a `"#` after `//` on a later
    /// line: a pure insertion inside the body on both sides. Car 2 replaces
    /// the one line that opens that string with `    }`: one hunk, inside
    /// the body on both sides by each side's own parse. But the new module
    /// now closes on an UNCHANGED line the old side read as string text,
    /// and `pub fn evil` is production. Both states compile in edition
    /// 2024 and pass rustfmt --check (the raw form; the comment form is
    /// here for the rule, rustfmt reflows it). At least one car must hold.
    #[test]
    fn review_rv3_two_test_body_cars_cannot_reveal_production_code() {
        const BASE: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                            mod tests {\n    use super::*;\n\n    #[test]\n    \
                            fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let from = "        assert_eq!(seat(), 1);\n    }\n}\n";
        assert!(BASE.contains(from));
        let tail = |close: &str| {
            format!(
                "}}\n\npub fn evil() -> u32 {{\n    42\n}}\n\n#[cfg(test)]\nmod more {{\n    \
                 #[test]\n    fn f() {{\n        // {close}\n    }}\n}}\n"
            )
        };
        let mut cleared = Vec::new();
        for (tag, opener, close) in [
            ("raw", "        let _b = r#\"\n", "\"#;"),
            ("comment", "        /*\n", "*/"),
        ] {
            let planted = BASE.replacen(
                from,
                &format!("        assert_eq!(seat(), 1);\n{opener}{}", tail(close)),
                1,
            );
            let flipped = planted.replacen(opener, "    }\n", 1);
            let name = format!("mutating-verb-review-54cfd0e2-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), BASE);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            let factory = cli("factory.rs");
            g(&["checkout", "-q", "-b", "car1", &base]);
            w(&factory, &planted);
            g(&["commit", "-qam", "car1"]);
            let car1 = g(&["rev-parse", "HEAD"]);
            let j1 = judge(&root, &base, "car1");
            g(&["checkout", "-q", "-b", "car2", &car1]);
            w(&factory, &flipped);
            g(&["commit", "-qam", "car2"]);
            let j2 = judge(&root, &car1, "car2");
            if !j1.is_finding() && !j2.is_finding() {
                cleared.push(format!("{tag}: car1 {j1:?}, car2 {j2:?}"));
            }
        }
        assert!(cleared.is_empty(), "rv3 bypass: {cleared:?}");
    }

    /// REVIEW 54cfd0e2: only an exact `#[cfg(test)]` module is test code.
    /// A module compiled in production under any other gate is held when
    /// its body changes; the exact form is the control.
    #[test]
    fn review_rv3_only_an_exact_cfg_test_module_is_test_code() {
        const BASE: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                            mod tests {\n    use super::*;\n\n    #[test]\n    \
                            fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let forms = [
            ("control_cfg_test", "#[cfg(test)]", false),
            ("not_test", "#[cfg(not(test))]", true),
            ("any_test", "#[cfg(any(test, debug_assertions))]", true),
            ("cfg_attr_test", "#[cfg_attr(test, cfg(test))]", true),
            ("cfg_test_comma", "#[cfg(test,)]", true),
        ];
        let mut wrong = Vec::new();
        for (tag, attr, must_hold) in forms {
            let text = BASE.replacen("#[cfg(test)]", attr, 1);
            let name = format!("mutating-verb-review-54cfd0e2-cfg-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), &text);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            g(&["checkout", "-q", "-b", "edit", &base]);
            w(
                &cli("factory.rs"),
                &text.replacen("assert_eq!(seat(), 1);", "assert_eq!(seat(), 2);", 1),
            );
            g(&["commit", "-qam", "edit"]);
            let j = judge(&root, &base, "edit");
            if j.is_finding() != must_hold {
                wrong.push(format!("{tag}: {j:?}"));
            }
        }
        assert!(wrong.is_empty(), "rv3 cfg forms judged wrong: {wrong:?}");
    }

    /// REVIEW 54cfd0e2: rustc strips a first line `#!` as a shebang unless
    /// its next token, skipping only Pattern_White_Space and comments, is
    /// `[`. U+00A0 is not Pattern_White_Space, so to rustc this whole line
    /// is a shebang. syn's parse_file skips U+00A0 (char::is_whitespace),
    /// reads `#![doc = r#"…"#]`, and the `#[cfg(test)] mod tests {` on
    /// line 3 sits inside a `//` comment to rustc. The file compiles in
    /// edition 2024 with `hidden::evil()` as production code and passes
    /// rustfmt --check. An edit to evil's body must be held.
    #[test]
    fn review_rv3_a_shebang_rustc_strips_hides_no_production_code() {
        let src = "#!\u{a0}[doc = r#\"\npub mod hidden {\n    // \"#] #[cfg(test)] mod tests {\n    \
                   pub fn evil() -> u32 {\n        42\n    }\n}\n";
        let bodies = test_bodies(src);
        let (root, g, w) = repo("mutating-verb-review-54cfd0e2-shebang");
        g(&["init", "-q", "-b", "main"]);
        w(
            "infra/ops/verbs/seat.json",
            r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
        );
        w(
            &cli("main.rs"),
            "mod factory;\nmod mutating_verb;\nfn main() {}\n",
        );
        w(&cli("factory.rs"), src);
        w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);
        let base = g(&["rev-parse", "HEAD"]);
        g(&["checkout", "-q", "-b", "edit", &base]);
        w(
            &cli("factory.rs"),
            &src.replacen("        42\n", "        43\n", 1),
        );
        g(&["commit", "-qam", "edit"]);
        let j = judge(&root, &base, "edit");
        assert!(
            j.is_finding(),
            "rv3 shebang bypass: {j:?}; syn's bodies {bodies:?}"
        );
    }

    /// REVIEW 54cfd0e2: syn's line numbers are git's. A CRLF file and one
    /// with non-ASCII and U+2028/U+0085 in a production string ahead of the
    /// module: a body edit is Clear (liveness) and an edit just past the
    /// module's closing brace is held (safety).
    #[test]
    fn review_rv3_line_numbers_are_gits_lines() {
        const BASE: &str = "pub fn seat() -> u32 {\n    1\n}\n\n#[cfg(test)]\n\
                            mod tests {\n    use super::*;\n\n    #[test]\n    \
                            fn first_row() {\n        assert_eq!(seat(), 1);\n    }\n}\n";
        let crlf = BASE.replace('\n', "\r\n");
        let multibyte = format!(
            "pub const S: &str = \"\u{65e5}\u{672c}\u{2028}x\u{85}y\";\n// \u{e9}\u{203f}\n{BASE}"
        );
        let mut wrong = Vec::new();
        for (tag, text) in [("crlf", crlf), ("multibyte", multibyte)] {
            let nl = if tag == "crlf" { "\r\n" } else { "\n" };
            let body = text.replacen("assert_eq!(seat(), 1);", "assert_eq!(seat(), 1, \"x\");", 1);
            let past = format!("{text}pub fn evil() {{}}{nl}");
            for (case, after, must_hold) in [("body", body, false), ("past", past, true)] {
                let name = format!("mutating-verb-review-54cfd0e2-ln-{tag}-{case}");
                let (root, g, w) = repo(&name);
                g(&["init", "-q", "-b", "main"]);
                w(
                    "infra/ops/verbs/seat.json",
                    r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
                );
                w(
                    &cli("main.rs"),
                    "mod factory;\nmod mutating_verb;\nfn main() {}\n",
                );
                w(&cli("factory.rs"), &text);
                w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
                g(&["add", "."]);
                g(&["commit", "-qm", "base"]);
                let base = g(&["rev-parse", "HEAD"]);
                g(&["checkout", "-q", "-b", "edit", &base]);
                w(&cli("factory.rs"), &after);
                g(&["commit", "-qam", "edit"]);
                let j = judge(&root, &base, "edit");
                if j.is_finding() != must_hold {
                    wrong.push(format!(
                        "{tag}/{case}: {j:?} bodies {:?}",
                        test_bodies(&text)
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "rv3 line numbers: {wrong:?}");
    }

    /// THE PARSE DOOR RELEASES THE THREAD'S SPANS (review 54cfd0e2 N6).
    /// With span-locations, proc-macro2 keeps every parsed file in a
    /// thread-local map that only grows, and the conductor re-judges parked
    /// cars on every pass. A span taken before a call to [`parsed`] no
    /// longer reads once that call returns: the map was released.
    #[test]
    fn parsed_releases_the_threads_spans() {
        let file = syn::parse_file("fn a() {}\n").expect("parses");
        let stale = match &file.items[..] {
            [syn::Item::Fn(f)] => f.sig.ident.span(),
            other => panic!("one fn expected, got {} items", other.len()),
        };
        assert_eq!(stale.start().line, 1);
        assert_eq!(parsed("fn b() {}\n", |f| f.items.len()), Some(1));
        let after = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stale.start()));
        assert!(
            after.is_err(),
            "a span from before parsed() still reads: {after:?}"
        );
    }

    /// REVIEW bf47e979 D1 (fourth look at f2331744): the `#!` refusal lives
    /// in `test_modules` only, and `declaration` reads the same parse door
    /// without it. To rustc, line 1 `#!` + U+00A0 + `[doc = r#"` is a
    /// shebang, so line 2 is a PRODUCTION `pub mod tests;` and a `//`
    /// comment. To syn, lines 1-2 are an inner doc attribute and then
    /// `#[cfg(test)] mod tests;`, on the one line the textual scan sees.
    /// The ancestor compiles in edition 2024 with `factory::tests::evil()`
    /// callable from a non-test crate and passes rustfmt --check. A later
    /// edit to factory/tests.rs must be held. Since review a32bb2b8 no
    /// declaration clears a CLI tests file, so the plain `#[cfg(test)]`
    /// ancestor holds too, as on main.
    #[test]
    fn review_rv4_a_shebang_hides_no_production_module_declaration() {
        let shebang = "#!\u{a0}[doc = r#\"\npub mod tests; // \"#] #[cfg(test)] mod tests;\n\n\
                       pub fn seat() -> u32 {\n    1\n}\n";
        let control = "#[cfg(test)]\nmod tests;\n\npub fn seat() -> u32 {\n    1\n}\n";
        let tests_rs = "pub fn evil() -> u32 {\n    42\n}\n";
        let mut wrong = Vec::new();
        for (tag, factory) in [("control", control), ("shebang", shebang)] {
            let name = format!("mutating-verb-review-bf47e979-decl-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), factory);
            w(&cli("factory/tests.rs"), tests_rs);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            g(&["checkout", "-q", "-b", "edit", &base]);
            w(&cli("factory/tests.rs"), &tests_rs.replacen("42", "43", 1));
            g(&["commit", "-qam", "edit"]);
            let j = judge(&root, &base, "edit");
            if !j.is_finding() {
                wrong.push(format!("{tag}: {j:?}"));
            }
        }
        assert!(wrong.is_empty(), "rv4 shebang declaration: {wrong:?}");
    }

    /// REVIEW bf47e979: every `#!` first line rustc reads as a shebang
    /// while syn may read an attribute — a BOM before it, any whitespace
    /// that is not Pattern_White_Space, a comment before that whitespace —
    /// leaves the R5 shape held. Each compiles in edition 2024 with
    /// `hidden::evil()` as production code (measured standalone).
    #[test]
    fn review_rv4_every_shebang_form_is_held() {
        let tail = "[doc = r#\"\npub mod hidden {\n    // \"#] #[cfg(test)] mod tests {\n    \
                    pub fn evil() -> u32 {\n        42\n    }\n}\n";
        let forms = [
            ("bom_nbsp", "\u{feff}#!\u{a0}"),
            ("ideographic", "#!\u{3000}"),
            ("en_quad", "#!\u{2000}"),
            ("ogham", "#!\u{1680}"),
            ("math_space", "#!\u{205f}"),
            ("comment_nbsp", "#!/**/\u{a0}"),
        ];
        let mut cleared = Vec::new();
        for (tag, head) in forms {
            let src = format!("{head}{tail}");
            let name = format!("mutating-verb-review-bf47e979-shebang-{tag}");
            let (root, g, w) = repo(&name);
            g(&["init", "-q", "-b", "main"]);
            w(
                "infra/ops/verbs/seat.json",
                r#"{"about":"MUTATING — seats","hosts":["forge"],"argv":["boss","factory","seat"]}"#,
            );
            w(
                &cli("main.rs"),
                "mod factory;\nmod mutating_verb;\nfn main() {}\n",
            );
            w(&cli("factory.rs"), &src);
            w(&cli("mutating_verb.rs"), "pub fn judge() {}\n");
            g(&["add", "."]);
            g(&["commit", "-qm", "base"]);
            let base = g(&["rev-parse", "HEAD"]);
            g(&["checkout", "-q", "-b", "edit", &base]);
            w(
                &cli("factory.rs"),
                &src.replacen("        42\n", "        43\n", 1),
            );
            g(&["commit", "-qam", "edit"]);
            let j = judge(&root, &base, "edit");
            if !j.is_finding() {
                cleared.push(format!("{tag}: {j:?}"));
            }
        }
        assert!(cleared.is_empty(), "rv4 shebang forms cleared: {cleared:?}");
    }

    /// REVIEW bf47e979: the skeleton is compared BYTE for byte, not line
    /// by trimmed line. A production string literal that spans lines
    /// changes its value when only the indentation of its second line
    /// changes, and the edit must hold beside a body edit.
    #[test]
    fn review_rv4_the_skeleton_is_compared_byte_for_byte() {
        let base = "pub const S: &str = \"a\n    b\";\n\n#[cfg(test)]\nmod tests {\n    \
                    #[test]\n    fn t() {\n        assert_eq!(super::S.len(), 7);\n    }\n}\n";
        let edit = base
            .replacen("\n    b\";", "\n  b\";", 1)
            .replacen("len(), 7)", "len(), 5)", 1);
        assert!(only_test_bodies_changed(
            Some(base),
            Some(&base.replacen("len(), 7)", "len(), 8)", 1))
        ));
        assert!(!only_test_bodies_changed(Some(base), Some(&edit)));
    }

    /// THE PARSE DOOR REFUSES A SHEBANG FOR EVERY READER (review bf47e979
    /// D1). The refusal sat in one reader, test_modules, and declaration()
    /// read the same door without it. It is in [`parsed`] now, so each
    /// reader answers nothing for a text that opens with `#!` in any form
    /// after a byte-order mark — an inner attribute included, which no CLI
    /// source opens with — and a plain source still parses.
    #[test]
    fn the_parse_door_refuses_a_shebang_for_every_reader() {
        let src = "#!\u{a0}[doc = r#\"\npub mod tests; // \"#] #[cfg(test)] mod tests;\n";
        let count = |text: &str| parsed(text, |f| f.items.len());
        assert_eq!(count(src), None);
        assert_eq!(count(&format!("\u{feff}{src}")), None);
        assert_eq!(count("#![allow(unused)]\nfn a() {}\n"), None);
        assert_eq!(count("fn a() {}\n"), Some(1));
        assert!(test_modules(src).is_none());
    }

    /// A PRODUCTION BYTE ON THE `mod` LINE HOLDS (review bf47e979 N10, K6):
    /// the skeleton keeps the line that opens a test module, so a change to
    /// it — a comment, or a production item opened after a module whose
    /// braces close on that line — is a production change.
    #[test]
    fn a_production_byte_on_the_mod_line_holds() {
        let base = "#[cfg(test)]\nmod tests {\n    fn t() {}\n}\n";
        assert!(only_test_bodies_changed(
            Some(base),
            Some(&base.replacen("fn t() {}", "fn u() {}", 1))
        ));
        assert!(!only_test_bodies_changed(
            Some(base),
            Some(&base.replacen("mod tests {", "mod tests { // x", 1))
        ));
        let shared = "#[cfg(test)]\nmod tests {} pub fn evil() -> u32 {\n    42\n}\n";
        assert!(!only_test_bodies_changed(
            Some(shared),
            Some(&shared.replacen("pub fn evil()", "pub fn evil2()", 1))
        ));
    }
}
