//! Is a branch's base current with `origin/main`? ONE definition, shared.
//!
//! Two verbs need the same answer and must not disagree about it
//! (CLAUDE.md §9a): `boss orient`'s FRESHNESS section, which names
//! parked/stranded cars whose base has fallen behind, and `boss gate`,
//! which refuses to spend a gate on a base that is not current. Before
//! this module the first existed and the second did not, and the gap is
//! exactly the window the measured defect lives in: a car that is
//! GATING and RE-GATING is neither parked nor stranded, so nothing
//! looked at its base at all (2026-09-11, backlog 31a28f49).
//!
//! ## What the hazard actually is
//!
//! Not a revert. `train.rs::rerail_onto_consist` rebases every car from
//! its merge-base onto the consist, so the deletions a stale branch's
//! `diff origin/main` shows can never board — that was measured on
//! 2026-08-29, and it is why a deletion count is a SCREEN and not a
//! verdict: one parked car showed 590 deletions against main and was
//! completely safe to merge, and acting on the count alone would have
//! force-pushed a healthy parked car into being unboardable.
//!
//! The hazard is **the receipt**. A gate judges the branch's tree in
//! isolation. If that tree is not the tree that will land, a green
//! vouches for a tree that will never exist — and the car parks with
//! evidence that means nothing. Train #244 went red that way on
//! 2026-09-07 with two innocent cars aboard: a car gated on a base taken
//! before another car landed, whose new test broke against a contract
//! the other car had tightened **in a different file**. Which settles the
//! shape of the test — see [`BaseObservation::untested`].
//!
//! ## Why `origin/main` and not `infra/lint/lib/trunk-ref.sh`
//!
//! That library walks `forge/main` → `origin/main` → `main` because a
//! LINT runs wherever the tree is checked out, and on a dev box `origin`
//! can be the GitHub mirror — a periodic backup that was 24 commits stale
//! the day it was written. `boss gate` is not in that position: it pushes
//! to, resolves against and fetches from `origin` in every other line of
//! its launch path (`resolve_sha`, `observe_landing`), and `boss orient`
//! reads `origin/main` too. Taking a different ref here would mean the
//! branch was gated against one trunk and judged fresh against another.
//! If `origin` ever stops being the forge for this verb, it changes in
//! one place for the whole verb, not for this module alone.
//!
//! The gate, park, and rerail freshness reads leave the checkout's
//! tracking ref alone. Local door and proof guards compare against the
//! last fetched `refs/remotes/origin/main`. The reclaim sidecar's hourly
//! pass fast-forwards the shared checkout to that existing ref. It has
//! no forge credential and does not fetch.

use std::path::Path;

use serde_json::{Value, json};

/// How many of the paths `origin/main` changed since the branch's base
/// get written down. The count is always exact; the list is a sample big
/// enough to act on and small enough to live in packet metadata.
pub(crate) const UNTESTED_SAMPLE: usize = 20;

/// What `git merge-base --is-ancestor origin/main <ref>` answered about
/// a branch's base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Base {
    /// `origin/main` is an ancestor of the branch: it carries every
    /// landed change (exit 0).
    Current,
    /// Not an ancestor: the branch was cut from an older main (exit 1).
    Behind,
    /// git could not answer — a missing ref, a failed fetch, no git on
    /// the box. NOT a staleness finding, and the default for that
    /// reason. "Cannot read" is its own answer, and a gate that refused
    /// every branch because the forge blipped would stop all delivery,
    /// which is worse than the defect it guards (CLAUDE.md §Diagnosis;
    /// the `exit 3` convention in `infra/lint`).
    #[default]
    Unanswered,
}

/// The exit code of `git merge-base --is-ancestor origin/main <ref>`,
/// read the one way. `None` is "git did not run".
pub(crate) fn base_from_is_ancestor_code(code: Option<i32>) -> Base {
    match code {
        Some(0) => Base::Current,
        Some(1) => Base::Behind,
        _ => Base::Unanswered,
    }
}

/// Everything the launch path learned about the branch's base, in one
/// value so the refusal, the printed note and the packet stamp all read
/// the same observation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct BaseObservation {
    /// Current / Behind / Unanswered.
    pub(crate) standing: Base,
    /// `origin/main`'s sha, or empty when it could not be resolved.
    pub(crate) main_head: String,
    /// The branch's base — `merge-base(origin/main, origin/<branch>)`.
    pub(crate) base: String,
    /// Commits on `origin/main` the branch does not have.
    pub(crate) behind_by: usize,
    /// Paths `origin/main` changed since the branch's base: the files the
    /// gate is about to test at a version that is NOT the version that
    /// will land.
    ///
    /// Deliberately NOT "paths the branch's diff would delete". That
    /// narrower list looks more precise and is wrong twice over: a
    /// three-way merge keeps content the branch never touched, so the
    /// deletions are not a revert (2026-08-29); and #244's broken
    /// contract was in a file the victim car never touched, so a
    /// deletion-based list would not have named it. What makes a receipt
    /// untrustworthy is everything main changed, whether the branch went
    /// near it or not.
    pub(crate) untested: Vec<String>,
    /// Why git could not answer, when `standing` is `Unanswered`.
    pub(crate) unreadable: Option<String>,
}

/// One `git` invocation in `repo`, with the operator's own git config
/// kept out of the way. Returns the output, or the reason it could not
/// be had.
fn git(repo: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("git {} in {}: {e}", args.join(" "), repo.display()))
}

/// The trimmed stdout of a git command that had to succeed.
fn git_line(repo: &Path, args: &[&str]) -> Result<String, String> {
    git_output_line(git(repo, args), args)
}

fn git_output_line(
    output: Result<std::process::Output, String>,
    args: &[&str],
) -> Result<String, String> {
    let out = output?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .next()
                .unwrap_or("no stderr")
                .trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Read the branch's base standing out of a git repository.
///
/// Read-only: it fetches the two refs it needs into a namespace of its
/// own ([`PRIVATE_REFS`]), deleted after, and then only `rev-parse` /
/// `merge-base` / `rev-list` / `diff`. Never touches the shared
/// remote-tracking refs, `FETCH_HEAD`, a working tree, an index or a local branch, so
/// it is safe in an operator's dirty checkout — which is where `boss
/// gate` runs, and a verb that stashed or checked out there would be the
/// `never-stash-while-a-gate-runs` defect with a new name.
///
/// Every failure is an [`Base::Unanswered`] carrying the reason, never a
/// staleness finding.
pub(crate) fn observe(repo: &Path, branch: &str) -> BaseObservation {
    observe_with_head(repo, branch, None)
}

/// Compare the expected commit to the branch from the same private fetch
/// used to judge the base. A prior ls-remote cannot cover this observation.
pub(crate) fn observe_with_head(
    repo: &Path,
    branch: &str,
    expected_head: Option<&str>,
) -> BaseObservation {
    observe_in_namespace(repo, branch, expected_head, &private_prefix())
}

fn observe_in_namespace(
    repo: &Path,
    branch: &str,
    expected_head: Option<&str>,
    own: &str,
) -> BaseObservation {
    // INTO REFS OF THIS READ'S OWN, NOT `refs/remotes/origin/*` (backlog
    // eee3bc52). git updates a ref by compare and swap, so when main has
    // moved, overlapping fetches of the SHARED tracking ref — two
    // sessions gating, a `dispatch --launch`, the hourly fast-forward
    // sidecar, an operator's `git fetch` — all fail "cannot lock ref" but
    // one (review fae63341: 2 at once lost 30 of 60 rounds, 8 at once
    // 210 of 240), and a killed fetch's orphaned `git-remote-http` can
    // hold `origin/main.lock` so every later fetch there fails. Here that
    // read as Unanswered: the guard waved the car through with a note.
    // No other writer names these refs, so there is nothing to contend,
    // and a lock left by a killed read blocks only a name never used
    // again — which is why no sweep follows it. The flags are the launch
    // fetch's (`dispatch_launch::fetched_main`, car ff1b7a35):
    // `--refmap=` stops git ALSO moving the configured tracking refs
    // "opportunistically" (measured on git 2.39.5), `--no-tags` keeps
    // auto-followed tags out of the shared `refs/tags`, and
    // `--no-write-fetch-head` leaves the checkout's `FETCH_HEAD` alone.
    //
    // Precisely the two refs, so a big repository does not pay for a
    // full fetch, and so a branch missing from the forge fails HERE with
    // a reason rather than answering off a stale remote-tracking ref.
    let main_ref = format!("{own}/main");
    let head_ref = format!("{own}/head");
    let fetched = fetch_into_private_refs(
        repo,
        branch,
        &main_ref,
        &head_ref,
        crate::dispatch_launch::FETCH_BOUND,
    );
    let obs = match fetched {
        Ok(_) => read_base(repo, &main_ref, &head_ref, expected_head),
        Err(e) => BaseObservation {
            standing: Base::Unanswered,
            unreadable: Some(e),
            ..Default::default()
        },
    };
    // The objects stay; only the names go. A delete that fails leaves a
    // ref no one reads under a name no one reuses — the cost is objects
    // kept from gc, not a wrong answer — so it is not the read's verdict.
    let failures: Vec<_> = [&main_ref, &head_ref]
        .into_iter()
        .filter_map(|name| git_line(repo, &["update-ref", "-d", name]).err())
        .collect();
    if !failures.is_empty() {
        tracing::warn!(
            cleanup_failures = failures.len(),
            details = %failures.join(" | "),
            "freshness ref cleanup failed"
        );
    }
    obs
}

fn fetch_into_private_refs(
    repo: &Path,
    branch: &str,
    main_ref: &str,
    head_ref: &str,
    bound: std::time::Duration,
) -> Result<(), String> {
    use std::io::{Read, Seek};
    use std::os::unix::process::CommandExt;
    use std::process::{Output, Stdio};
    use std::time::{Duration, Instant};

    let main = format!("+refs/heads/main:{main_ref}");
    let head = format!("+refs/heads/{branch}:{head_ref}");
    let args = [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--refmap=",
        "origin",
        &main,
        &head,
    ];
    // The synchronous reader can wait for the leader without filling a
    // pipe or waiting for a transport helper to close one.
    let diagnostic_error = |error| format!("capturing git fetch origin diagnostics: {error}");
    let mut diagnostics = tempfile::tempfile().map_err(diagnostic_error)?;
    let mut git = crate::git_auth::command();
    git.arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(diagnostics.try_clone().map_err(diagnostic_error)?);
    git.bare().process_group(0);
    let mut child = git
        .spawn()
        .map_err(|error| format!("running git fetch origin in {}: {error}", repo.display()))?;
    let mut group = crate::dispatch_launch::StopOnDrop(Some(child.id()));
    let deadline = Instant::now() + bound;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("waiting for git fetch origin: {error}"))?
        {
            group.0 = None;
            break status;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // Stop the transport while the leader still owns the group.
            drop(group);
            let reason = format!(
                "git fetch origin did not finish within {}s",
                bound.as_secs_f32()
            );
            child
                .wait()
                .map_err(|error| format!("{reason}; reaping git: {error}"))?;
            return Err(reason);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    };
    if status.success() {
        return Ok(());
    }
    diagnostics.rewind().map_err(diagnostic_error)?;
    let mut stderr = Vec::new();
    diagnostics
        .take(4096)
        .read_to_end(&mut stderr)
        .map_err(diagnostic_error)?;
    git_output_line(
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr,
        }),
        &args,
    )
    .map(|_| ())
}

/// A ref namespace no other read, process or account will name: the
/// pid separates processes, the counter reads within one, the clock a
/// pid the kernel has recycled.
fn private_prefix() -> String {
    static READ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{PRIVATE_REFS}/{}-{nanos}-{}",
        std::process::id(),
        READ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// [`observe`]'s reading, once `main` and `head` hold the forge's refs.
fn read_base(repo: &Path, main: &str, head: &str, expected_head: Option<&str>) -> BaseObservation {
    let unreadable = |why: String| BaseObservation {
        standing: Base::Unanswered,
        unreadable: Some(why),
        ..Default::default()
    };
    if let Some(expected) = expected_head {
        let fetched = match git_line(repo, &["rev-parse", head]) {
            Ok(fetched) => fetched,
            Err(why) => return unreadable(why),
        };
        if fetched != expected {
            return unreadable(format!(
                "expected {expected}, but the freshness fetch saw {fetched}"
            ));
        }
    }
    let main_head = match git_line(repo, &["rev-parse", main]) {
        Ok(s) => s,
        Err(e) => return unreadable(e),
    };
    let base = match git_line(repo, &["merge-base", main, head]) {
        Ok(s) => s,
        Err(e) => return unreadable(e),
    };
    let standing = base_from_is_ancestor_code(
        git(repo, &["merge-base", "--is-ancestor", main, head])
            .ok()
            .and_then(|o| o.status.code()),
    );
    if standing != Base::Behind {
        return BaseObservation {
            standing,
            main_head,
            base,
            behind_by: 0,
            untested: Vec::new(),
            unreadable: match standing {
                Base::Unanswered => Some("git merge-base --is-ancestor gave no answer".to_string()),
                _ => None,
            },
        };
    }
    let behind_by = git_line(repo, &["rev-list", "--count", &format!("{head}..{main}")])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut untested: Vec<String> =
        git_line(repo, &["diff", "--no-renames", "--name-only", &base, main])
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
    untested.sort();
    untested.dedup();
    BaseObservation {
        standing,
        main_head,
        base,
        behind_by,
        untested,
        unreadable: None,
    }
}

/// The one escape every door in `infra/dev/` answers to, spelled once
/// on this side of the language boundary (`infra/dev/door-freshness.sh`
/// holds the shell's copy, pinned by its own test).
pub(crate) const FRESHNESS_ENV: &str = "BOSS_DOOR_FRESHNESS";

/// Where [`observe`] fetches what it reads (backlog eee3bc52).
pub(crate) const PRIVATE_REFS: &str = "refs/boss-freshness";

/// Has the operator silenced the freshness question for this process?
pub(crate) fn freshness_silenced() -> bool {
    std::env::var(FRESHNESS_ENV).is_ok_and(|v| v.trim() == "off")
}

/// The remote-tracking ref every reading here is taken against, read
/// in FULL so a local branch named `origin/main` cannot answer for it.
const MAIN_REF: &str = "refs/remotes/origin/main";

/// Where a CHECKOUT stands against `origin/main` — the question a
/// recorded probe asks without knowing it.
///
/// A probe reads the tree with `git show HEAD:<path>`. On the forge,
/// where the unattended door runs it, HEAD is the converged checkout —
/// production. At the hand door it is whatever this checkout last
/// fast-forwarded to. On the dev pod the reclaim sidecar takes it to
/// origin/main once an hour while trains land about as often, so a
/// train behind is ordinary — and until 475fbd10 and af27db95 removed
/// its gate-run deferral it was far worse: measured 2026-09-22 (backlog
/// a09bd894) the pod's checkout was NINE trains behind while five shed
/// cars were run through `--from-car`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TreeObservation {
    /// Current (the checkout carries every landed change) / Behind /
    /// Unanswered.
    pub(crate) standing: Base,
    /// The checkout's HEAD — the tree the probe will read.
    pub(crate) head: String,
    /// `refs/remotes/origin/main`, as the last fetch left it.
    pub(crate) main_head: String,
    /// Commits on `origin/main` this checkout does not have.
    pub(crate) behind_by: usize,
    /// Why git could not answer, when `standing` is `Unanswered`.
    pub(crate) unreadable: Option<String>,
}

/// Read a checkout's standing, LOCALLY — no fetch, ever.
///
/// The same reading `infra/dev/door-freshness.sh` does, for the same
/// reasons stated there: a door called constantly must not take the
/// network, and a dark forge must not stop a probe. Worktrees share
/// remote-tracking refs, so a builder's own `git fetch origin` keeps
/// this answer current at no cost here.
///
/// Polarity is [`observe`]'s: `origin/main` an ancestor of HEAD is
/// CURRENT. That is deliberately stricter than the door helper's
/// ancestor-of-main test, which stays quiet on a branch — a branch cut
/// from an old main reads an old tree too, and that is the thing being
/// judged. Every failure is [`Base::Unanswered`], never a staleness
/// finding.
#[cfg(test)]
pub(crate) fn observe_tree(repo: &Path) -> TreeObservation {
    observe_tree_with(|args| git(repo, args))
}

/// The same local observation through the caller's execution context.
/// A probe running as another user must ask git as that user too; the
/// standing arithmetic and partial-head evidence remain one definition.
pub(crate) fn observe_tree_with(
    mut read: impl FnMut(&[&str]) -> Result<std::process::Output, String>,
) -> TreeObservation {
    let unreadable = |why: String| TreeObservation {
        standing: Base::Unanswered,
        unreadable: Some(why),
        ..Default::default()
    };
    let head = match git_output_line(read(&["rev-parse", "HEAD"]), &["rev-parse", "HEAD"]) {
        Ok(s) => s,
        Err(e) => return unreadable(e),
    };
    // The head git DID answer for survives a failure to read the
    // remote-tracking ref, which is absent on plenty of real checkouts
    // — and is the fact the proof stamp wants most, since it names the
    // tree the probe read. Reducing a record before storing it throws
    // away the only copy (CLAUDE.md §Diagnosis).
    let main_head = match git_output_line(read(&["rev-parse", MAIN_REF]), &["rev-parse", MAIN_REF])
    {
        Ok(s) => s,
        Err(e) => {
            return TreeObservation {
                standing: Base::Unanswered,
                head,
                unreadable: Some(e),
                ..Default::default()
            };
        }
    };
    let standing = base_from_is_ancestor_code(
        read(&["merge-base", "--is-ancestor", &main_head, &head])
            .ok()
            .and_then(|o| o.status.code()),
    );
    if standing != Base::Behind {
        return TreeObservation {
            standing,
            head,
            main_head,
            behind_by: 0,
            unreadable: match standing {
                Base::Unanswered => Some("git merge-base --is-ancestor gave no answer".to_string()),
                _ => None,
            },
        };
    }
    let args = ["rev-list", "--count", &format!("{head}..{main_head}")];
    let behind_by = git_output_line(read(&args), &args)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    TreeObservation {
        standing,
        head,
        main_head,
        behind_by,
        unreadable: None,
    }
}

/// What `boss gate` does about the branch's base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BaseGuard {
    /// Gate it, and print this line: the base it will be judged against,
    /// or why that could not be read, or the operator's stated reason for
    /// gating an old base anyway.
    Note(String),
    /// The message, and no gate.
    Refuse(String),
}

/// PURE: never spend a gate on a base that is not current — unless told
/// to, with a reason that is recorded.
///
/// Refusing rather than warning, because a warning at launch is read by
/// nobody: the gate takes a quarter of an hour, the builder is usually an
/// agent in a loop, and the artifact the dock acts on is the green
/// receipt, by which time the launch output is gone. A refusal here costs
/// NOTHING — it fires before a packet is filed or a slot is taken, the
/// same admission law `landed_guard` and `gated_car_guard` follow — and
/// the remedy it prints is the rebase the protocol already requires
/// before gating a wave car.
///
/// The escape is mandatory, not a courtesy: a door with no escape stops
/// being a door and gets routed around (CLAUDE.md §Doors), and there is a
/// legitimate case — gating an old tree deliberately, to reproduce
/// something that only happens there. It takes a reason for the same
/// reason `boss prove --probe-anyway` does: the reason is the part that
/// survives into the record.
/// What a `--rebase` did: the forge head it found, the head it left,
/// and how many of the car's commits it replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rebased {
    main_head: String,
    pub old_head: String,
    pub new_head: String,
    pub replayed: usize,
    /// Commits main already held, in branch order — replayed EMPTY and
    /// skipped, each one named to the operator (1cfab20e).
    pub dropped: Vec<Dropped>,
    /// The car already carried a merge of main, so main was MERGED into
    /// it again and pushed as a fast-forward rather than replayed
    /// (backlog 28eedb03); `replayed` is then 0.
    pub merged: bool,
    /// Did the forge, re-read after the push, actually hold `new_head`?
    /// `false` means the push was accepted and the branch could not be
    /// re-read to confirm it — the caller says so rather than claiming a
    /// move it did not observe (18909a43).
    pub confirmed: bool,
}

impl Rebased {
    /// Identify both sides against the main commit the replay actually used.
    /// The shared tracking ref can be stale or move during the gate command.
    pub(crate) fn replay_patch_ids(
        &self,
        repo: &Path,
    ) -> Result<(Vec<String>, Vec<String>), String> {
        Ok((
            car_patch_ids(repo, &self.main_head, &self.old_head)?,
            car_patch_ids(repo, &self.main_head, &self.new_head)?,
        ))
    }

    /// What `boss gate --rebase` prints of the move, and what the
    /// builder's own worktree, still at the old head, does next.
    ///
    /// The move is stated in the past tense ONLY when the forge was
    /// re-read and holds it (18909a43): a push git accepted is an
    /// answer, not an effect, and this line once said "04ca1ae7 →
    /// 64ecfe32 (pushed with a lease)" of a branch that still read
    /// 04ca1ae7. A branch that did NOT end at the replayed head no
    /// longer reaches here at all — `rebase_onto_main` retries and
    /// then refuses — so the only remaining doubt is a forge that
    /// could not be re-read, and that doubt is printed.
    pub(crate) fn line(&self, branch: &str) -> String {
        // A car that already carried a merge of main was merged forward,
        // not replayed (28eedb03): say which move happened.
        let (moved, pushed) = if self.merged {
            (
                format!("merged origin/main into {branch} (it already carries a merge of main)"),
                "pushed as a fast-forward of the old head",
            )
        } else {
            (
                format!(
                    "replayed {} commit(s) of {branch} onto origin/main",
                    self.replayed
                ),
                "pushed with a lease on the old head",
            )
        };
        let new8 = &self.new_head[..8.min(self.new_head.len())];
        // Never a reset: after a receipt the worker follows only
        // descendants, so builder rules 1 and 5 forbid moving the old
        // head, and this line once advised exactly that (3aef1fbb). A
        // merged car's new head descends from the old one; a replayed
        // car's does not, so it is adopted under a local name of its
        // own, as rule 1 adopts a car for repair.
        let road = if self.merged {
            format!("git merge --ff-only origin/{branch}")
        } else {
            format!("git checkout -b {branch}-{new8} --track origin/{branch}")
        };
        format!(
            "boss gate: --rebase {moved} — {} → {new8} ({pushed}{}; your own worktree still has \
             the old head, and reporting the new one needs nothing there. To build on the new \
             head, run `git fetch origin` there, then `{road}`)",
            &self.old_head[..8.min(self.old_head.len())],
            if self.confirmed {
                " and read back: the forge's branch holds it"
            } else {
                ", but the forge could NOT be re-read to confirm the branch holds it — check \
                 with `git ls-remote origin` before trusting this line"
            }
        )
    }
}

/// One commit `--rebase` dropped because main already holds its change:
/// the predecessor car landed by squash, so the change sits on main under
/// another sha and replaying it adds nothing ([`DroppedHow`] says how
/// that was established).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Dropped {
    pub sha: String,
    pub title: String,
    pub how: DroppedHow,
}

/// Why a commit was dropped rather than replayed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DroppedHow {
    /// Its patch is already on main under another sha, so the cherry-pick
    /// produced nothing (1cfab20e).
    EmptyReplay,
    /// It belongs to a prefix of `len` commits whose FINAL state main
    /// already holds blob for blob: the predecessor landed as a squash of
    /// a series (backlog 48bb0b42). Replayed one by one its intermediate
    /// states would conflict; replayed as a whole it would change nothing.
    LandedPrefix { len: usize },
}

impl Dropped {
    /// The one line the CLI prints per dropped commit.
    pub(crate) fn line(&self) -> String {
        let short = &self.sha[..7.min(self.sha.len())];
        match self.how {
            DroppedHow::EmptyReplay => format!(
                "rebase: dropped {short} \"{}\" — its patch is already on main",
                self.title
            ),
            DroppedHow::LandedPrefix { len: 1 } => format!(
                "rebase: skipped {short} \"{}\" — its final state is already on main (landed by \
                 squash)",
                self.title
            ),
            DroppedHow::LandedPrefix { len } => format!(
                "rebase: skipped {short} \"{}\" — the {len}-commit series it belongs to is \
                 already on main as one squash",
                self.title
            ),
        }
    }
}

/// How many leading commits of `commits` (oldest first, cut at `base`)
/// main already holds as ONE state: the longest prefix such that every
/// path it touched has, at the prefix's last commit, exactly the blob
/// `main` has. Zero when no prefix qualifies.
///
/// That is what a predecessor car leaves when it lands by SQUASH (backlog
/// 48bb0b42; console car 3 on console car 2a, 2026-11-01): its commits sit
/// on the stale car's branch one by one, main holds their SUM under one
/// sha, and replaying them singly conflicts at the first intermediate
/// state — an add/add on the file the series kept rewriting — so it never
/// replays empty and 1cfab20e's drop never fires. Skipping the prefix is
/// safe by CONSTRUCTION, not by patch text, which is the rule `boss
/// rerail` and 6e38a79e refuse to drop on: main's tree equals the prefix's
/// final tree on every path the prefix touched, so the suffix replays onto
/// the very preimage it was written on; and a change main took and later
/// reverted has different blobs, so it is not skipped and still stops as
/// the conflict it is — and so does a series whose file a later train
/// rewrote after the squash: a different blob on main is not landed, and
/// the old conflict is the loud, safe answer. The paths are listed with
/// rename detection OFF, so a rename carries its deleted source path and
/// a prefix is never judged on its destination alone; and they are
/// compared as git's own BYTES, never decoded, so a path that is not
/// UTF-8 is the path it names.
pub(crate) fn landed_prefix(
    git: &dyn Fn(&[&str]) -> anyhow::Result<std::process::Output>,
    main: &str,
    base: &str,
    commits: &[&str],
) -> anyhow::Result<usize> {
    use anyhow::bail;
    use std::collections::BTreeSet;
    // The paths two trees differ on, exactly as git names them. WITHOUT
    // rename detection: with it on, a rename lists only its destination,
    // so a prefix that renamed a file would be judged on the new path
    // alone and skipped while main still held the old one — the car's
    // deletion lost under a line claiming its final state is on main (the
    // review of car 9ed6382f, run add8d092). And as BYTES: a git path is
    // a byte string, and decoding `car-\xff.rs` lossily named
    // `car-\u{fffd}.rs`, a path in neither tree, which then compared
    // "same" — the prefix that added the file was skipped while main
    // never held it, and the replay dropped it (the review of car
    // 9ed6382f, run d033776b). Nothing here is handed back to git as a
    // pathspec, so no path is ever re-spelled on its way to a verdict.
    let differing = |from: &str, to: &str, what: &str| -> anyhow::Result<BTreeSet<Vec<u8>>> {
        let out = git(&["diff", "--name-only", "-z", "--no-renames", from, to])?;
        if !out.status.success() {
            bail!("{what}: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    };
    for len in (1..=commits.len()).rev() {
        let last = commits[len - 1];
        let touched = differing(
            base,
            last,
            &format!("listing the paths {base}..{last} touched"),
        )?;
        if touched.is_empty() {
            continue;
        }
        // Landed iff main and the prefix's last commit differ on NONE of
        // the paths the prefix touched.
        let moved = differing(main, last, &format!("comparing main with {last}"))?;
        if touched.is_disjoint(&moved) {
            return Ok(len);
        }
    }
    Ok(0)
}

/// The car's commits at `head`, as the ordered list of their `git
/// patch-id --verbatim` (backlog aedf1a8d): every commit from the
/// merge-base of `main` and `head` to `head`, oldest first. This is the
/// replay hint the release door records across two bases
/// (`boss_jobs::review_carry`). Dock admission stands on the resulting Git
/// tree, and compares the lists only when both heads have one
/// (`mutating_verb::same_change`): an `Err` here is no list, not a change.
///
/// VERBATIM: `--stable` drops whitespace, which in YAML, Python or a Makefile is
/// meaning. A range that carries a MERGE answers `Err`: a merge's
/// conflict resolution has no patch-id, so no list could say the change
/// is the same. So does an empty commit, which has no patch-id either,
/// and a range longer than `review_carry::PATCH_IDS_LIMIT`.
pub(crate) fn car_patch_ids(repo: &Path, main: &str, head: &str) -> Result<Vec<String>, String> {
    use std::io::Write;
    use std::process::Stdio;
    let base = git_line(repo, &["merge-base", main, head])?;
    let range = format!("{base}..{head}");
    if !git_line(repo, &["rev-list", "--merges", &range])?.is_empty() {
        return Err(format!(
            "{} carries a merge commit",
            &head[..12.min(head.len())]
        ));
    }
    let commits = git_line(repo, &["rev-list", "--reverse", "--no-merges", &range])?;
    let commits: Vec<&str> = commits.lines().filter(|l| !l.is_empty()).collect();
    if commits.is_empty() || commits.len() > boss_jobs::review_carry::PATCH_IDS_LIMIT {
        return Err(format!(
            "{} commit(s) on the car — a list is 1 to {}",
            commits.len(),
            boss_jobs::review_carry::PATCH_IDS_LIMIT
        ));
    }
    let mut ids = Vec::with_capacity(commits.len());
    for commit in commits {
        let diff = git(
            repo,
            &["diff-tree", "-p", "--no-renames", "--no-commit-id", commit],
        )?;
        if !diff.status.success() || diff.stdout.is_empty() {
            return Err(format!("commit {} has no diff to identify", &commit[..12]));
        }
        let mut child = crate::git_auth::command()
            .arg("-C")
            .arg(repo)
            .args(["patch-id", "--verbatim"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not run git patch-id: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("git patch-id took no stdin")?;
        let bytes = diff.stdout;
        let writer = std::thread::spawn(move || stdin.write_all(&bytes));
        let out = child
            .wait_with_output()
            .map_err(|e| format!("git patch-id: {e}"))?;
        writer
            .join()
            .map_err(|_| "git patch-id: the writer panicked".to_string())?
            .map_err(|e| format!("git patch-id: {e}"))?;
        let id = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .map(str::to_string)
            .filter(|_| out.status.success())
            .ok_or_else(|| format!("git patch-id gave no id for {}", &commit[..12]))?;
        ids.push(id);
    }
    Ok(ids)
}

/// Replay a stale car onto origin/main and move its branch on the forge
/// — the fix the stale-base refusal always asked for, as a door.
///
/// THE CALLER'S CHECKOUT NEVER MOVES. The work happens in a temporary
/// worktree this function adds and removes (a `git rebase` in the
/// builder's tree is the destructive act a builder's harness rightly
/// refuses, and a worktree left behind is the 3d8bb6e6 shape); the
/// branch is moved on the forge with `--force-with-lease` on the head
/// this function read, so a push that raced it is refused, not
/// overwritten. A replay that CONFLICTS is refused naming the files and
/// nothing is pushed: this verb never resolves a conflict, it names the
/// merge the builder makes ([`MERGE_MAIN_PATH`]). A car that already
/// carries a merge of main is not replayed: main is merged into it again
/// and pushed as a plain fast-forward, and a conflicting merge is refused
/// the same way (backlog 28eedb03).
///
/// Measured 2026-09-12 (protocol retro 8043c1f5): seven cars in one
/// session were built on a main that had moved by gate time — trains
/// land every ~45 min — and each rebase was the same three hand steps.
pub(crate) fn rebase_onto_main(repo: &Path, branch: &str) -> anyhow::Result<Rebased> {
    let mut raced: Vec<String> = Vec::new();
    for _ in 0..REPLAY_ATTEMPTS {
        match replay_once(repo, branch)? {
            Replay::Settled(done) => return Ok(done),
            Replay::Raced(why) => raced.push(why),
        }
    }
    anyhow::bail!(
        "boss gate --rebase: the rebase was NOT applied — {branch} on the forge does not end at \
         the head that was replayed onto origin/main, after {REPLAY_ATTEMPTS} attempts. What each \
         attempt saw:\n  {}\nThe branch is where it was; gate again once it is quiet.",
        raced.join("\n  ")
    );
}

/// The way past a replay this verb cannot make: merge main into the car.
///
/// ONE TEXT, the one builder-rules.md rule 1 gives (e173be13,
/// 2026-09-25). The conflict refusal used to say `git rebase
/// origin/main`, which rule 1 forbids — and whose push then needs the
/// force-push rule 1 also forbids — so a builder at a conflict had no
/// allowed path. A merge commit is harmless: trains squash, the base
/// check's three-dot diff reads from the merge-base, which is then
/// main's head, and the push is a fast-forward. Each git command names
/// its tree with `-C` (backlog 916fe290): a builder's bare call runs in
/// the shared checkout, not its worktree, and rule 1 now says so too.
pub(crate) const MERGE_MAIN_PATH: &str = "Merge main into the car instead, in your own \
     worktree: git -C <your worktree> fetch origin, then git -C <your worktree> merge \
     origin/main (a normal merge commit; trains squash), resolve, commit, run the whole \
     suites, push as a fast-forward, then gate again \
     with the --park-* flags, or run boss rerail <car> --finish if the car is already docked.";

/// How many times a racing branch is replayed before the verb refuses.
///
/// Three, because the race it survives is another push landing in the
/// seconds between this verb reading the head and moving it: replaying
/// against the branch as it now stands is the fix (18909a43, fix 2).
/// A branch pushed to three times in a row while a gate launches is not
/// a race — it is a builder still working — and refusing is then right.
const REPLAY_ATTEMPTS: usize = 3;

/// What one replay attempt left behind.
enum Replay {
    /// The forge, re-read, holds the replayed head — or could not be
    /// re-read at all, in which case [`Rebased::confirmed`] is false and
    /// the caller says so rather than vouching for the move.
    Settled(Rebased),
    /// Something moved the branch under this attempt: the lease refused
    /// the push, or the push was accepted and the branch does not hold
    /// what was pushed. The string is what this attempt observed.
    Raced(String),
}

/// The exact inputs to a replay that stopped at a real conflict
/// (09530543), as the dock recorded them on a car's stamp until backlog
/// 40776aa6. The dock's earlier read may have seen different refs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct ReplayConflictHeads {
    pub(crate) main: String,
    pub(crate) head: String,
}

/// Remove a leftover at the replay directory's path before `git worktree
/// add` claims it. Absent is the ordinary case. Anything else failing was
/// discarded (`let _ =`) until backlog c0172bbc, and surfaced one step
/// later as "adding the temporary worktree" with no path and no cause —
/// the uid in the name makes a foreign leftover impossible, but a
/// discard says nothing on the day something else goes wrong.
fn clear_leftover(path: &Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("clearing a leftover at {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn replay_once(repo: &Path, branch: &str) -> anyhow::Result<Replay> {
    // A concurrent fetch can change the shared tracking refs even after
    // this fetch succeeds (733b8bf3 N3). Snapshot both forge heads once
    // and pin those objects until the attempt finishes. The branch lease
    // must bind the same commit used to calculate the replay.
    let own = private_prefix();
    let main_ref = format!("{own}/main");
    let head_ref = format!("{own}/head");
    let result = (|| {
        fetch_into_private_refs(
            repo,
            branch,
            &main_ref,
            &head_ref,
            crate::dispatch_launch::FETCH_BOUND,
        )
        .map_err(anyhow::Error::msg)?;
        let resolve = |name: &str| {
            git_line(
                repo,
                &["rev-parse", "--verify", &format!("{name}^{{commit}}")],
            )
            .map_err(anyhow::Error::msg)
        };
        replay_from_heads(repo, branch, resolve(&main_ref)?, resolve(&head_ref)?)
    })();
    for name in [&main_ref, &head_ref] {
        if let Err(error) = git_line(repo, &["update-ref", "-d", name]) {
            tracing::warn!(%error, "replay ref cleanup failed");
        }
    }
    result
}

fn replay_from_heads(
    repo: &Path,
    branch: &str,
    main_head: String,
    old_head: String,
) -> anyhow::Result<Replay> {
    use anyhow::{Context, bail};
    let git = |args: &[&str]| -> anyhow::Result<std::process::Output> {
        let mut cmd = crate::git_auth::command();
        cmd.arg("-C").arg(repo).args(args);
        cmd.output()
            .with_context(|| format!("git {args:?} in {}", repo.display()))
    };
    let ok = |o: &std::process::Output, what: &str| -> anyhow::Result<String> {
        if !o.status.success() {
            bail!("{what}: {}", String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let commits = ok(
        &git(&["rev-list", "--reverse", &format!("{main_head}..{old_head}")])?,
        "listing the car's commits",
    )?;
    let commits: Vec<&str> = commits.lines().filter(|l| !l.is_empty()).collect();
    let merge_base = ok(
        &git(&["merge-base", &main_head, &old_head])?,
        "reading the merge-base",
    )?;
    let behind = ok(
        &git(&["rev-list", "--count", &format!("{old_head}..{main_head}")])?,
        "counting how far behind",
    )?;
    if behind.trim() == "0" {
        return Ok(Replay::Settled(Rebased {
            main_head,
            old_head: old_head.clone(),
            new_head: old_head,
            replayed: 0,
            dropped: vec![],
            merged: false,
            // Nothing was pushed, so the head read above IS the forge's.
            confirmed: true,
        }));
    }
    // A CAR THAT HAS MERGED MAIN TAKES MAIN BY MERGING AGAIN (backlog
    // 28eedb03, 2026-09-26). Its commit list carries the merge, and `git
    // cherry-pick <merge>` without `-m` fails mid-replay, so e173be13
    // refused it up front — which held every merge-forwarded car at the
    // dock for a hand merge each time main moved into its files (six held
    // departures of three cars on 2026-09-25, and every replay conflict
    // answered by rule 1's merge made one more such car). Merge main into
    // the car's OWN head instead and push that as a FAST-FORWARD: a clean
    // merge, re-gated, is the evidence a replay gives, trains squash, and
    // nothing is force-pushed. Only a conflict stops for a human.
    let merges = ok(
        &git(&["rev-list", "--merges", &format!("{main_head}..{old_head}")])?,
        "listing the car's merge commits",
    )?;
    let merge_forward = merges.lines().any(|l| !l.is_empty());
    // ONE ATTEMPT, ONE DIRECTORY. pid + head alone named the same path
    // for every replay of the same head, and `cleanup` below removes it
    // with --force: a retry (18909a43) or a second caller replaying that
    // head pulled the directory out from under the first, which reads as
    // "failed before any conflict could be read". The counter makes the
    // path unique within this process; the pid, between processes; the
    // uid, between accounts — root and the gate's 65534 share this 1777
    // directory, and a recycled pid's leftover from the other one is a
    // directory this run can neither remove nor add a worktree at
    // (307df975).
    static ATTEMPT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = crate::own_temp::own_temp_path(&format!(
        "boss-gate-rebase-{}-{}",
        ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        &old_head[..8.min(old_head.len())]
    ));
    clear_leftover(&tmp)?;
    ok(
        &git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            tmp.to_str().context("temp path is utf8")?,
            // A replay starts from main; a merge-forward from the car.
            if merge_forward { &old_head } else { &main_head },
        ])?,
        "adding the temporary worktree",
    )?;
    let cleanup = |git: &dyn Fn(&[&str]) -> anyhow::Result<std::process::Output>| {
        let _ = git(&["worktree", "remove", "--force", tmp.to_str().unwrap_or("")]);
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = git(&["worktree", "prune"]);
    };
    let tmp_str = tmp.to_str().context("temp path is utf8")?.to_string();
    let in_tmp = |args: &[&str]| -> anyhow::Result<std::process::Output> {
        crate::git_auth::command()
            .arg("-C")
            .arg(&tmp_str)
            .args(args)
            .output()
            .with_context(|| format!("git {args:?} in {tmp_str}"))
    };
    let conflicted = || {
        in_tmp(&["diff", "--no-renames", "--name-only", "--diff-filter=U"])
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .replace('\n', ", ")
            })
            .unwrap_or_default()
    };
    if merge_forward {
        // The merge's author and committer are this verb, set explicitly
        // as the cherry-pick below sets its committer: a gate runner's or
        // a test's environment has no git identity.
        let merge = crate::git_auth::command()
            .arg("-C")
            .arg(&tmp_str)
            .args([
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                &format!(
                    "Merge origin/main@{} into {branch}",
                    &main_head[..8.min(main_head.len())]
                ),
                &main_head,
            ])
            .env("GIT_AUTHOR_NAME", "boss gate --rebase")
            .env("GIT_AUTHOR_EMAIL", "boss@algedonic.dev")
            .env("GIT_COMMITTER_NAME", "boss gate --rebase")
            .env("GIT_COMMITTER_EMAIL", "boss@algedonic.dev")
            .output()
            .context("merge")?;
        if !merge.status.success() {
            let files = conflicted();
            let said = String::from_utf8_lossy(&merge.stderr).trim().to_string();
            let _ = in_tmp(&["merge", "--abort"]);
            cleanup(&git);
            if files.is_empty() {
                bail!(
                    "boss gate --rebase: merging origin/main@{} into {branch} failed before any \
                     conflict could be read — git said: {said}. Nothing was pushed; {branch} \
                     still points at {}.",
                    &main_head[..8],
                    &old_head[..8]
                );
            }
            // The replay's own refusal shape, naming the files.
            let message = format!(
                "boss gate --rebase: REFUSED — merging origin/main@{} into {branch} hit a \
                 conflict in: {files}. Nothing was pushed; {branch} still points at {}. \
                 {MERGE_MAIN_PATH}",
                &main_head[..8],
                &old_head[..8]
            );
            return Err(anyhow::anyhow!(message));
        }
        // Merged to main's own tree: the car's work landed under another
        // sha, and a car with no diff is not one to gate — the landed
        // refusal below, for a merge.
        let landed = in_tmp(&["diff", "--quiet", &main_head, "HEAD"])
            .map(|o| o.status.success())
            .unwrap_or(false);
        if landed {
            cleanup(&git);
            bail!(
                "boss gate --rebase: REFUSED — {branch} is already landed: merging \
                 origin/main@{} into it leaves no difference from main, so there is nothing to \
                 gate. Nothing was pushed; {branch} still points at {}. Confirm with `boss \
                 merged {branch}`.",
                &main_head[..8],
                &old_head[..8]
            );
        }
    }
    let mut dropped: Vec<Dropped> = Vec::new();
    // What a replay has to account for: every commit, skipped or picked.
    let total = if merge_forward { 0 } else { commits.len() };
    // A prefix main already holds as one squash is skipped before the
    // first pick (48bb0b42): replayed one by one it conflicts, not empty.
    let skip = if merge_forward {
        0
    } else {
        match landed_prefix(&git, &main_head, &merge_base, &commits) {
            Ok(n) => n,
            Err(e) => {
                cleanup(&git);
                return Err(e);
            }
        }
    };
    for c in &commits[..skip] {
        let title = git(&["log", "-1", "--format=%s", c])
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|_| "(title unreadable)".to_string());
        dropped.push(Dropped {
            sha: c.to_string(),
            title,
            how: DroppedHow::LandedPrefix { len: skip },
        });
    }
    // A merge-forward replays nothing: the merge above is the whole move.
    let to_replay: &[&str] = if merge_forward { &[] } else { &commits[skip..] };
    for c in to_replay {
        // cherry-pick keeps the car's AUTHOR; the COMMITTER is this
        // verb, acting for whoever runs it — set explicitly so the replay
        // does not depend on a git identity in the environment (a gate
        // runner's or a test's has none).
        let pick = crate::git_auth::command()
            .arg("-C")
            .arg(&tmp_str)
            .args(["cherry-pick", c])
            .env("GIT_COMMITTER_NAME", "boss gate --rebase")
            .env("GIT_COMMITTER_EMAIL", "boss@algedonic.dev")
            .output()
            .context("cherry-pick")?;
        if !pick.status.success() {
            let files = conflicted();
            // A pick with NO conflict that left the index equal to HEAD
            // produced nothing: main already holds this patch under
            // another sha (the predecessor car landed by squash). git
            // stops there — "The previous cherry-pick is now empty" —
            // and until 2026-09-17 (1cfab20e) so did this verb, and the
            // builder cherry-picked by hand. Drop it, say so, go on.
            // (`cherry-pick --empty=drop` is git 2.45; the pod has 2.39.)
            let empty = files.is_empty()
                && in_tmp(&["diff", "--cached", "--quiet", "HEAD"])
                    .map(|o| o.status.success())
                    .unwrap_or(false);
            let skipped = empty
                && in_tmp(&["cherry-pick", "--skip"])
                    .map(|o| o.status.success())
                    .unwrap_or(false);
            if skipped {
                let title = in_tmp(&["log", "-1", "--format=%s", c])
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                dropped.push(Dropped {
                    sha: c.to_string(),
                    title,
                    how: DroppedHow::EmptyReplay,
                });
                continue;
            }
            let said = String::from_utf8_lossy(&pick.stderr).trim().to_string();
            // Main's twin of the stopped commit is looked for while the
            // temporary worktree still exists, and only at a conflict: an
            // empty replay is already handled above (backlog 6e38a79e).
            let twin = if files.is_empty() {
                String::new()
            } else {
                let title = in_tmp(&["log", "-1", "--format=%s", c])
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                twin_sentence(&TwinStop {
                    wt: &tmp_str,
                    main_head: &main_head,
                    car_head: &old_head,
                    branch,
                    stopped: c,
                    title: &title,
                    commits: &commits,
                    dropped: &dropped,
                })
            };
            let _ = in_tmp(&["cherry-pick", "--abort"]);
            cleanup(&git);
            if files.is_empty() {
                bail!(
                    "boss gate --rebase: replaying {} onto origin/main@{} failed before any \
                     conflict could be read — git said: {said}. Nothing was pushed; {branch} still \
                     points at {}.",
                    &c[..8.min(c.len())],
                    &main_head[..8],
                    &old_head[..8]
                );
            }
            let message = format!(
                "boss gate --rebase: REFUSED — replaying {} onto origin/main@{} hit a conflict in: \
                 {files}. Nothing was pushed; {branch} still points at {}. {twin}{MERGE_MAIN_PATH}",
                &c[..8.min(c.len())],
                &main_head[..8],
                &old_head[..8]
            );
            return Err(anyhow::anyhow!(message));
        }
    }
    // Every commit dropped: the branch is entirely on main. Nothing to
    // gate — pushing main's head to the branch would only manufacture a
    // car with no diff — so refuse, and point at the verb that proves it.
    if total > 0 && dropped.len() == total {
        cleanup(&git);
        let named = dropped
            .iter()
            .map(|d| format!("{} \"{}\"", &d.sha[..8.min(d.sha.len())], d.title))
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "boss gate --rebase: REFUSED — {branch} is already landed: every commit it carries \
             ({named}) is already on origin/main@{}, so there is nothing to gate. Nothing \
             was pushed; {branch} still points at {}. Confirm with `boss merged {branch}`.",
            &main_head[..8],
            &old_head[..8]
        );
    }
    let new_head = match ok(
        &in_tmp(&["rev-parse", "HEAD"])?,
        "reading the replayed head",
    ) {
        Ok(h) => h,
        Err(e) => {
            cleanup(&git);
            return Err(e);
        }
    };
    // Author preserved by cherry-pick; committer is whoever runs this, as
    // with any push. The lease is the head this function read, so a push
    // that raced us is refused rather than overwritten. A merge-forward
    // descends from that head, so it needs no force at all: a plain push
    // is refused as a non-fast-forward if the branch moved.
    let lease = format!("--force-with-lease=refs/heads/{branch}:{old_head}");
    let target = format!("HEAD:refs/heads/{branch}");
    let push_args: Vec<&str> = if merge_forward {
        vec!["push", "-q", "origin", &target]
    } else {
        vec!["push", "-q", &lease, "origin", &target]
    };
    // No hook of this push is handed a credential. The checkout's own
    // (infra/git-hooks/pre-push, tree code) do not run at all: no git
    // `git_auth` builds runs one, and the gate this replay is for runs
    // the checks (backlog 954b9a08). The hooks of a remote that is a path
    // do run, under this command, so the header goes only to an http
    // remote, and the machine token's directory is an empty one (backlog
    // ffd4454a) that lives until the push has exited.
    let url = git(&["remote", "get-url", "--push", "origin"])
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let pushed = crate::door_env::NoTokenInReach::new().and_then(|no_token| {
        let mut push = crate::git_auth::command_to(url.as_deref().unwrap_or_default());
        push.arg("-C").arg(&tmp_str).args(&push_args);
        no_token.unrouted(push.bare());
        push.output().context("pushing the replayed branch")
    });
    cleanup(&git);
    let push = pushed?;
    let short = |s: &str| s[..8.min(s.len())].to_string();
    let how = if merge_forward {
        "as a fast-forward of"
    } else {
        "with a lease on"
    };
    if !push.status.success() {
        // A refused lease, or a refused fast-forward, IS the race — the
        // branch moved between the head this attempt read and the push.
        // Say what was seen and let the caller replay against the branch
        // as it now stands.
        return Ok(Replay::Raced(format!(
            "the push of {} {how} {} was refused: {}",
            short(&new_head),
            short(&old_head),
            String::from_utf8_lossy(&push.stderr).trim()
        )));
    }
    // THE PUSH IS READ BACK, NOT BELIEVED (18909a43, 2026-09-20). A push
    // git reports as successful is a forge ANSWER and not a forge EFFECT:
    // this verb printed "04ca1ae7 -> 64ecfe32 (pushed with a lease)" and
    // the branch still read 04ca1ae7 — the replayed commit survived as an
    // object no ref pointed at, and the car gated, and parked, one commit
    // behind main. The exit code does not decide what this attempt did;
    // the re-read does.
    //
    // AND THE RE-READ IS OF THE FORGE, NEVER OF THE REF THE PUSH MOVED
    // (backlog a907dc50, 2026-09-26). It was a discarded `git fetch`
    // followed by `rev-parse origin/<branch>` — but a successful push
    // has ALREADY moved that remote-tracking ref to the pushed head, so
    // whenever the fetch failed (a contended or locked tracking ref,
    // eee3bc52; an unwritable FETCH_HEAD) the re-read answered with the
    // push's own claim. Two of two `--rebase` runs that day printed
    // "read back: the forge's branch holds it" while `git ls-remote`
    // showed the old head. `ls-remote` writes nothing locally, so only
    // the forge can answer it, and an unanswered read is unconfirmed.
    let observed = forge_branch_head(&git, branch);
    match &observed {
        Ok(Some(head)) if head != &new_head => {
            return Ok(Replay::Raced(format!(
                "{} was pushed {how} {} and accepted, but {branch} on the forge reads {}",
                short(&new_head),
                short(&old_head),
                short(head)
            )));
        }
        Ok(None) => {
            return Ok(Replay::Raced(format!(
                "{} was pushed {how} {} and accepted, but the forge has no {branch} at all",
                short(&new_head),
                short(&old_head),
            )));
        }
        _ => {}
    }
    Ok(Replay::Settled(Rebased {
        main_head,
        old_head,
        new_head,
        // Skipped and dropped commits both count against the total.
        replayed: total.saturating_sub(dropped.len()),
        dropped,
        merged: merge_forward,
        // An unreadable forge is not a finding either way: the caller
        // prints the move without vouching for it.
        confirmed: observed.is_ok(),
    }))
}

/// `branch` as the FORGE holds it, read with `git ls-remote` (backlog
/// a907dc50): `Ok(Some(sha))` the forge's head, `Ok(None)` the forge
/// answered and has no such branch, `Err` the forge could not be read.
/// Nothing local is read or written, so a ref a push has just moved
/// cannot answer for the forge. The answer is read by
/// [`crate::receipt::read_lookup`], the one exact-ref reading every
/// `ls-remote` in this CLI shares (backlog ecb690e9): its exit status
/// decides readable, and only the line naming the full ref is the head,
/// because `ls-remote`'s pattern matches by tail and would also list
/// `x/refs/heads/<branch>`.
fn forge_branch_head(
    git: &dyn Fn(&[&str]) -> anyhow::Result<std::process::Output>,
    branch: &str,
) -> Result<Option<String>, String> {
    let full = format!("refs/heads/{branch}");
    let ran =
        git(&["ls-remote", "origin", &full]).map_err(|e| std::io::Error::other(format!("{e:#}")));
    let lookup = crate::receipt::read_lookup(&format!("git ls-remote origin {full}"), &full, ran);
    if lookup.readable {
        Ok(lookup.head)
    } else {
        Err(lookup.said.unwrap_or_default())
    }
}

/// A replay that stopped on a conflict, as [`twin_sentence`] reads it.
struct TwinStop<'a> {
    /// The temporary worktree, still mid-cherry-pick.
    wt: &'a str,
    /// The main the car is replayed onto.
    main_head: &'a str,
    /// The car's forge head: a twin is looked for on main, never among
    /// the car's own commits.
    car_head: &'a str,
    branch: &'a str,
    /// The commit git stopped on, and its subject.
    stopped: &'a str,
    title: &'a str,
    /// Every commit the replay was to make, oldest first.
    commits: &'a [&'a str],
    /// The commits already skipped as empty: main holds those.
    dropped: &'a [Dropped],
}

/// What a replay conflict says about main's twin of the stopped commit —
/// ONE sentence-run with no newline, ending in a space so the refusal's
/// way past ([`MERGE_MAIN_PATH`]) follows it — or "" when main never took
/// that patch text.
///
/// THE GATE NAMES THE TWIN AS THE RERAIL DOES (backlog 6e38a79e,
/// 2026-10-18). Car dd64f4ad stalled on exactly this stop; `boss rerail`
/// learned to name main's twin there (ec05a62f) and `boss gate --rebase`,
/// which the dock's re-gate runs, did not. The lookup is the rerail's own,
/// [`crate::twin::twin_on_main`]. It DROPS NOTHING — the packet asked for a
/// drop, which the three reviews of car fd13ddf2 had already removed from
/// the rerail for being wrong every time they tried one — and the way to
/// leave the commit out is builder rule 1's own re-base onto a fresh
/// branch, because a force-push of this car is the act rule 1 forbids.
///
/// ONE LINE, because the dock keeps only a refusal's first line (the
/// conductor's re-gate stamps `refused.lines().next()` on the held car),
/// so a twin on a second line would never reach the reader the dock holds
/// the car for.
fn twin_sentence(stop: &TwinStop<'_>) -> String {
    let short = |s: &str| s[..12.min(s.len())].to_string();
    let TwinStop {
        wt,
        main_head,
        car_head,
        branch,
        stopped,
        title,
        commits,
        dropped,
    } = stop;
    let twin = match crate::twin::twin_on_main(wt, main_head, car_head, stopped) {
        Ok(Some(twin)) => twin,
        Ok(None) => return String::new(),
        Err(e) => {
            let why = format!("{e:#}").replace('\n', " ");
            return format!(
                "Whether main holds a twin of {} could not be read: {why}. ",
                short(stopped)
            );
        }
    };
    // Not "it is not this commit's twin" (backlog 2f2caa8e, review
    // 22073d6e, the rerail's note corrected on main): main's commit IS the
    // twin when it landed on files main had already changed outside the
    // hunk, so the sentence says what the match shows and no more.
    if twin.found == crate::twin::TwinFound::Elsewhere {
        return format!(
            "Main's {} \"{}\" carries the same patch text as the stopped commit {} \"{title}\", \
             but not the same blobs (git diff-tree --raw). So it may be this commit's twin, \
             landed on files main had already changed outside the hunk, or the same text at \
             another place in them; the patch text alone cannot tell which. Read it, then \
             resolve the conflict as usual: git -C <your worktree> show {}. ",
            short(&twin.sha),
            twin.subject,
            short(stopped),
            short(&twin.sha),
        );
    }
    // Leaving the stopped commit out keeps every OTHER commit main does
    // not already hold: the ones replayed empty would stop the
    // cherry-pick again for nothing.
    let rest: Vec<String> = commits
        .iter()
        .filter(|c| **c != *stopped && !dropped.iter().any(|d| d.sha == **c))
        .map(|c| short(c))
        .collect();
    // The log read is the evidence main still holds the change; `boss
    // merged` answers MERGED off `git cherry` once main took the patch, a
    // later revert or not, so it is named as the check that cannot fail
    // (backlog 2f2caa8e, as the rerail's note says it).
    let leave_out = if rest.is_empty() {
        format!(
            "If main holds it, the car carries nothing main lacks: gate nothing and close the \
             car as landed, citing that read — `boss merged {branch}` answers MERGED once main \
             has taken the patch, even if a later commit took it back out, so it cannot. "
        )
    } else {
        format!(
            "If main holds it, leave the commit out by re-basing as builder rule 1 does: git -C \
             <your worktree> checkout -b {branch}-2 origin/main, then git -C <your worktree> \
             cherry-pick {}, push that branch and gate it in this one's place. ",
            rest.join(" ")
        )
    };
    format!(
        "The stopped commit {} \"{title}\" is main's {} \"{}\" byte for byte — the same paths, \
         modes and blobs (git diff-tree --raw): main took this change once. Whether main STILL \
         holds it is yours to decide — read what main did to its files since: git -C <your \
         worktree> log -p {}..{} -- {}. {leave_out}Otherwise: ",
        short(stopped),
        short(&twin.sha),
        twin.subject,
        short(&twin.sha),
        short(main_head),
        twin.files
            .iter()
            .map(|f| crate::twin::sh_quote(f))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

pub(crate) fn stale_base_guard(
    branch: &str,
    obs: &BaseObservation,
    anyway: Option<&str>,
) -> BaseGuard {
    let short = |s: &str| s.chars().take(7).collect::<String>();
    match obs.standing {
        Base::Current => BaseGuard::Note(format!(
            "boss gate: base is CURRENT — {branch} carries origin/main@{}",
            short(&obs.main_head)
        )),
        Base::Unanswered => BaseGuard::Note(format!(
            "boss gate: base standing UNKNOWN for {branch} ({}) — gating anyway. \
             A base that cannot be READ is not a base that is stale; the receipt \
             will say `base_standing: unreadable` rather than claim it was current.",
            obs.unreadable.as_deref().unwrap_or("no reason recorded")
        )),
        Base::Behind => {
            let reason = anyway.map(str::trim).filter(|r| !r.is_empty());
            let listed = obs
                .untested
                .iter()
                .take(UNTESTED_SAMPLE)
                .map(|p| format!("\n    {p}"))
                .collect::<String>();
            let more = obs.untested.len().saturating_sub(UNTESTED_SAMPLE);
            let more = if more > 0 {
                format!("\n    +{more} more")
            } else {
                String::new()
            };
            match reason {
                Some(r) => BaseGuard::Note(format!(
                    "boss gate: {branch}'s base is BEHIND origin/main by {} commit(s) \
                     (base {}, origin/main {}) — gating anyway because: {r}. Recorded on \
                     the gate-run as `stale_base_anyway`, so this green says what it \
                     could not vouch for.",
                    obs.behind_by,
                    short(&obs.base),
                    short(&obs.main_head),
                )),
                // The remedy used to be `git rebase origin/main && git push
                // --force-with-lease` — the two acts builder rule 1 forbids,
                // one refusal over from the --rebase door that does the
                // replay on the forge with a lease (backlog 816ec1bd).
                None => BaseGuard::Refuse(format!(
                    "boss gate: REFUSED — {branch}'s base is BEHIND origin/main by {} \
                     commit(s).\n  \
                     base {}, origin/main {}\n  \
                     A gate judges this branch's tree ALONE, so a green here vouches for \
                     a tree that will never exist: the {} path(s) below are at the \
                     version your base had, not the version that will land. That is how \
                     train #244 went red with two innocent cars aboard (2026-09-07) — a \
                     car gated before another landed, whose own test broke against a \
                     contract the other car tightened in a DIFFERENT file.{listed}{more}\n  \
                     Gate it onto main instead, with the same flags:\n    \
                     boss gate {branch} --rebase\n  \
                     It replays the car onto origin/main on the forge (a car that already \
                     carries a merge of main has main merged into it again) and your \
                     checkout never moves. If that refuses on a conflict: {MERGE_MAIN_PATH}\n  \
                     To gate THIS base anyway (reproducing something that only happens \
                     on the old tree, say), pass --stale-base-anyway \"<reason>\" — the \
                     reason lands on the gate-run.",
                    obs.behind_by,
                    short(&obs.base),
                    short(&obs.main_head),
                    obs.untested.len(),
                )),
            }
        }
    }
}

/// PURE: what `boss prove --from-car` does about the tree its probe is
/// about to read. `records` is whether this run would WRITE a proof;
/// `silenced` is `BOSS_DOOR_FRESHNESS=off`, the one escape the doors
/// already answer to.
///
/// THE SPLIT IS THE DOOR-FRESHNESS SPLIT (CLAUDE.md §Doors): a read
/// warns, a WRITE is refused, because a read's warning rides beside its
/// answer while a write lands an immutable fact. A recorded proof is a
/// write, and a worse one than most — it asserts a claim about
/// PRODUCTION, from a tree nobody can re-read later, and the dangerous
/// direction is the passing one: a probe asserting a change has
/// converged passes against a checkout that predates a later revert.
/// Measured 2026-09-22 (a09bd894): five cars proved off a six-hour-old
/// tree, every answer right by luck rather than method, and nothing in
/// the output said which tree was read.
///
/// So the refusal is narrow by construction: it fires only where a
/// proof would be recorded, which leaves `--dry-run` as the rehearsal the
/// flag exists for — the same text, the same environment, the same
/// verdict, and nothing written. That is why this refuses rather than
/// warns despite the packet's own worry about blocking rehearsals on
/// the busy nights: the busy night still has a door.
///
/// It states the tree in EVERY case, including the clean one. The
/// measured defect was two halves and this is the other: a proof taken
/// against production and a proof taken against an old tree looked
/// identical in the output.
pub(crate) fn stale_tree_guard(obs: &TreeObservation, records: bool, silenced: bool) -> BaseGuard {
    let short = |s: &str| s.chars().take(7).collect::<String>();
    match obs.standing {
        Base::Current => BaseGuard::Note(format!(
            "boss prove: the probe reads THIS checkout at {}, which carries every change \
             on origin/main {}",
            short(&obs.head),
            short(&obs.main_head),
        )),
        Base::Unanswered => BaseGuard::Note(format!(
            "boss prove: which tree this probe reads is UNKNOWN ({}) — running anyway. \
             A tree that cannot be READ is not a tree that is stale (CLAUDE.md \
             §Diagnosis); the probe's own output is the evidence either way.",
            obs.unreadable.as_deref().unwrap_or("no reason recorded"),
        )),
        Base::Behind => {
            let facts = format!(
                "this checkout is BEHIND origin/main by {} commit(s) — HEAD {}, origin/main {}",
                obs.behind_by,
                short(&obs.head),
                short(&obs.main_head),
            );
            if !records || silenced {
                return BaseGuard::Note(format!(
                    "boss prove: {facts}. A recorded probe reads the tree with `git show \
                     HEAD:`, so this one is judging a tree the forge has already left \
                     behind. Nothing is recorded by this run{}.",
                    if silenced {
                        format!(
                            " ({FRESHNESS_ENV}=off silenced the refusal, so a proof taken \
                             here vouches for a tree that is not production)"
                        )
                    } else {
                        String::new()
                    },
                ));
            }
            BaseGuard::Refuse(format!(
                "boss prove: REFUSED — {facts}.\n  \
                 A recorded probe reads the tree with `git show HEAD:<path>`. On the \
                 forge, where this car's probe will be re-run unattended, HEAD is the \
                 CONVERGED checkout; here it is whatever this one last fast-forwarded \
                 to, and the dev pod's sidecar fast-forwards it once an hour while \
                 trains land about as often — so a checkout a train behind is \
                 ordinary.\n  \
                 A proof recorded off it is immutable and says nothing about which tree \
                 answered. The failure mode is the passing one: a probe asserting a \
                 change HAS converged passes against a checkout that predates a later \
                 revert.\n  \
                 Fix it — this is one local call, no fetch:\n    \
                 git fetch origin && git merge --ff-only origin/main\n  \
                 To REHEARSE against this tree without recording anything, run \
                 `boss prove <car> --from-car --dry-run`: same probe, same environment, same verdict, no write. To record anyway \
                 — a claim about the old tree, deliberately — run with \
                 {FRESHNESS_ENV}=off, the escape every other door answers to."
            ))
        }
    }
}

/// How a standing is spelled in a record. ONE definition: a gate-run's
/// `base_standing` and a proof's `tree_standing` answer the same
/// question about different refs, and a reader that learned one word
/// must not meet a second spelling of it.
pub(crate) fn standing_word(b: Base) -> &'static str {
    match b {
        Base::Current => "current",
        Base::Behind => "behind",
        Base::Unanswered => "unreadable",
    }
}

/// THE TREE A PROBE READ, as proof keys (backlog 6f581de6).
///
/// A recorded proof carried `host` and `cwd` — the machine and the
/// directory — and said nothing about WHAT it read, while a directory's
/// contents change under it: a probe reads the tree with `git show
/// HEAD:<path>`, and on the pod HEAD is whatever the checkout last
/// fast-forwarded to. Provenance is the first of the five properties
/// (CLAUDE.md §Founding ideas) and this verb exists to turn a feeling
/// about the past into an artifact, so a proof that cannot say which
/// revision answered it is incomplete in the one dimension it is for.
///
/// `a09bd894` landed the PREVENTION — a stale tree cannot record a
/// proof through `--from-car`. Prevention plus silence is still weaker
/// than a record: it says nothing about proofs already on the board,
/// nothing about the doors the guard does not cover, and a reader with
/// the proof in front of them still cannot tell. The observation is
/// already computed at the moment the probe runs, so this is carrying a
/// value into a record that is already written.
///
/// BOTH KEYS ARE ALWAYS PRESENT, `tree_head` null when git could not
/// answer. Unlike [`base_metadata`], which feeds the metadata PATCH
/// where a null DELETES the key, this is serialised into one opaque
/// `proof` string — so null is safe here and it is the honest shape: a
/// proof whose tree could not be read must not look like one recorded
/// before this key existed.
pub(crate) fn tree_metadata(obs: &TreeObservation) -> Value {
    json!({
        "tree_head": (!obs.head.is_empty()).then(|| obs.head.clone()),
        "tree_standing": standing_word(obs.standing),
    })
}

/// The tree line for a run that RECORDS NOTHING — `boss prove
/// --recheck`, which re-runs a recorded probe and writes nothing.
///
/// Its HOLDS / NO LONGER HOLDS is acted on by a human, off whatever
/// tree happens to be present, and until this it was the one door in
/// the family that said nothing at all about which tree that was. A
/// NOTE rather than a refusal is what its shape earns: the refusal in
/// [`stale_tree_guard`] is paid for by the immutability of what a write
/// lands, and there is no write here. That is why this passes
/// `records = false`, which by construction cannot refuse — pinned by
/// `a_run_that_records_nothing_is_told_the_tree_and_never_refused`.
pub(crate) fn unrecorded_tree_note(obs: &TreeObservation, silenced: bool) -> String {
    match stale_tree_guard(obs, false, silenced) {
        BaseGuard::Note(n) | BaseGuard::Refuse(n) => n,
    }
}

/// The base facts, as gate-run metadata.
///
/// Stamped whether the base was current or not, and whether the packet
/// was just filed or reused, because the question a later reader asks is
/// "which main was this green taken against?" — and "the metadata is
/// absent" answers that only for packets filed before this existed.
///
/// Keys are OMITTED rather than set to null when they do not apply: the
/// jobs API's metadata PATCH DELETES a key set to null, and deleting a
/// key nothing ever wrote is a write that reads as a change.
pub(crate) fn base_metadata(obs: &BaseObservation, anyway: Option<&str>) -> Value {
    let mut md = json!({ "base_standing": standing_word(obs.standing) });
    if !obs.main_head.is_empty() {
        md["base_main_head"] = json!(obs.main_head);
    }
    if !obs.base.is_empty() {
        md["base"] = json!(obs.base);
    }
    if let Some(why) = obs.unreadable.as_deref() {
        md["base_unreadable"] = json!(why);
    }
    if obs.standing == Base::Behind {
        md["base_behind_by"] = json!(obs.behind_by);
        md["base_untested_count"] = json!(obs.untested.len());
        md["base_untested_paths"] = json!(
            obs.untested
                .iter()
                .take(UNTESTED_SAMPLE)
                .cloned()
                .collect::<Vec<String>>()
        );
    }
    if let Some(r) = anyway.map(str::trim).filter(|r| !r.is_empty()) {
        md["stale_base_anyway"] = json!(r);
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // Clearing the replay directory's leftover (backlog c0172bbc)
    // -----------------------------------------------------------------

    /// Nothing there is the common case and is not an error; a leftover
    /// that cannot be removed IS one, and says which path. A regular file
    /// stands in for the unremovable directory: `remove_dir_all` refuses
    /// it on every uid, including root, where an EPERM cannot be staged.
    #[test]
    fn a_leftover_that_cannot_be_cleared_names_its_path() {
        let dir = crate::own_temp::own_temp_path("boss-clear-leftover-test");
        std::fs::create_dir_all(&dir).unwrap();

        assert!(clear_leftover(&dir.join("absent")).is_ok());

        let file = dir.join("a-file-not-a-dir");
        std::fs::write(&file, "x").unwrap();
        let err = clear_leftover(&file).unwrap_err();
        let msg = format!("{err:#}");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            msg.contains("a-file-not-a-dir"),
            "the refusal must name the path it could not clear: {msg}"
        );
    }

    // -----------------------------------------------------------------
    // The shared exit-code reading
    // -----------------------------------------------------------------

    #[test]
    fn the_is_ancestor_code_reads_three_ways_and_no_more() {
        assert_eq!(base_from_is_ancestor_code(Some(0)), Base::Current);
        assert_eq!(base_from_is_ancestor_code(Some(1)), Base::Behind);
        // A bad or missing ref is NOT a staleness finding.
        assert_eq!(base_from_is_ancestor_code(Some(128)), Base::Unanswered);
        assert_eq!(base_from_is_ancestor_code(None), Base::Unanswered);
    }

    // -----------------------------------------------------------------
    // The observation, against real git
    // -----------------------------------------------------------------

    /// A real forge + a real clone, in a scratch root this process owns
    /// (pid AND uid — `/tmp` is shared and sticky, and the gate runs as
    /// uid 65534 while a developer runs the suite as someone else).
    ///
    /// The shape is the one measured on 2026-09-11: base `B`; main moves
    /// ahead twice; branches cut from `B` that do and do not overlap what
    /// main touched.
    struct Forge {
        clone: std::path::PathBuf,
    }

    impl Forge {
        fn git(dir: &Path, args: &[&str]) -> std::process::Output {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output()
                .unwrap_or_else(|e| panic!("git {args:?} in {}: {e}", dir.display()));
            assert!(
                out.status.success(),
                "git {args:?} in {}: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            out
        }

        /// `origin` is a real repository serving as the forge; the clone
        /// is the checkout `boss gate` runs in.
        fn build(name: &str) -> Self {
            let root = boss_testing::scratch::scratch_dir(name);
            let origin = root.join("forge");
            let clone = root.join("clone");
            boss_testing::scratch::create_dir(&origin);
            let w = |rel: &str, body: &str| {
                boss_testing::scratch::write_file(&origin.join(rel), body);
            };

            Self::git(&origin, &["init", "-q", "-b", "main"]);
            // `B` — the base every stale branch below is cut from.
            w("untouched.rs", "base\n");
            w("landed.rs", "fn one() {}\n");
            w("mine.rs", "fn mine() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "base B"]);
            Self::git(&origin, &["branch", "car/overlaps"]);
            Self::git(&origin, &["branch", "car/disjoint"]);

            // main moves ahead twice — the cars that landed while the
            // branch was being built.
            w("landed.rs", "fn one() {}\nfn two() {}\n");
            Self::git(&origin, &["commit", "-qam", "train: landed.rs grows"]);
            w("also-landed.rs", "fn three() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "train: a new file lands"]);

            // The measured shape: a branch from B that touches the same
            // file main grew, so its diff against main shows main's new
            // line as a deletion.
            Self::git(&origin, &["checkout", "-q", "car/overlaps"]);
            w("landed.rs", "fn one() {}\nfn mine_instead() {}\n");
            Self::git(&origin, &["commit", "-qam", "car edits landed.rs"]);

            // A branch from B touching only files main never went near.
            Self::git(&origin, &["checkout", "-q", "car/disjoint"]);
            w("mine.rs", "fn mine() {}\nfn also_mine() {}\n");
            Self::git(&origin, &["commit", "-qam", "car edits mine.rs only"]);

            // An ordinary freshly-cut branch: main's own head.
            Self::git(&origin, &["checkout", "-q", "main"]);
            Self::git(&origin, &["branch", "car/exactly-on-main", "main"]);
            // And one AHEAD of main in the normal way.
            Self::git(&origin, &["checkout", "-q", "-b", "car/ahead", "main"]);
            w("mine.rs", "fn ahead() {}\n");
            Self::git(&origin, &["commit", "-qam", "car ahead of main"]);
            Self::git(&origin, &["checkout", "-q", "main"]);

            Self::git(
                &root,
                &["clone", "-q", origin.to_str().expect("utf8 path"), "clone"],
            );
            Self { clone }
        }
    }

    /// THE FACT A REVIEW IS CARRIED ON (backlog aedf1a8d): a clean
    /// `--rebase` leaves the car's commits with the same ordered patch-id
    /// list at the old head and the new one, while another car's commits
    /// carry another list. A car with no commit of its own answers none.
    #[test]
    fn a_clean_replay_keeps_the_cars_patch_ids() {
        let f = Forge::build("boss-cli-freshness-patch-ids");
        let forge = f.clone.parent().expect("clone has a parent").join("forge");
        let head = |r: &str| {
            String::from_utf8_lossy(&Forge::git(&f.clone, &["rev-parse", r]).stdout)
                .trim()
                .to_string()
        };
        let shared_main = head("origin/main");
        let old_head = head("origin/car/disjoint");
        let other = car_patch_ids(&f.clone, "origin/main", &head("origin/car/overlaps"))
            .expect("the other car's list");
        let before = car_patch_ids(&f.clone, "origin/main", &old_head).expect("the old list");
        boss_testing::scratch::write_file(&forge.join("later.rs"), "fn later() {}\n");
        Forge::git(&forge, &["add", "later.rs"]);
        Forge::git(
            &forge,
            &["commit", "-qm", "train: main moves after the clone"],
        );
        let forge_main = git_line(&forge, &["rev-parse", "main"]).expect("forge main");
        assert_ne!(forge_main, shared_main, "the clone's tracking ref is stale");
        let done = rebase_onto_main(&f.clone, "car/disjoint").expect("a clean replay");
        assert_ne!(done.new_head, old_head);
        assert_eq!(
            head("origin/main"),
            shared_main,
            "private replay leaves the tracking ref alone"
        );
        assert_eq!(done.main_head, forge_main);
        let (recorded_before, after) = done.replay_patch_ids(&f.clone).expect("the replay lists");
        assert_eq!(before.len(), 1);
        assert_eq!(
            before, recorded_before,
            "the record identifies the original car"
        );
        assert_eq!(
            recorded_before, after,
            "a clean replay keeps every patch-id"
        );
        assert_ne!(before, other, "another change is another list");
        let none = car_patch_ids(&f.clone, "origin/main", &head("origin/car/exactly-on-main"));
        assert!(none.is_err(), "no commit is no list: {none:?}");
    }

    #[test]
    fn a_replay_uses_fresh_heads_even_with_the_shared_main_ref_locked() {
        let f = Forge::build("boss-cli-freshness-rebase-locked");
        let forge = f.clone.parent().expect("clone has a parent").join("forge");
        let rev = |dir: &Path, reference: &str| {
            git_line(dir, &["rev-parse", reference]).expect("fixture revision")
        };
        let shared_main = rev(&f.clone, "refs/remotes/origin/main");
        boss_testing::scratch::write_file(&forge.join("later.rs"), "fn later() {}\n");
        Forge::git(&forge, &["add", "."]);
        Forge::git(&forge, &["commit", "-qm", "train: main moves again"]);
        let forge_main = rev(&forge, "refs/heads/main");
        assert_ne!(forge_main, shared_main);

        let branch = "car/disjoint";
        let remote_branch = "refs/heads/car/disjoint";
        let shared_branch = rev(&f.clone, "refs/remotes/origin/car/disjoint");
        Forge::git(&forge, &["checkout", "-q", branch]);
        Forge::git(
            &forge,
            &["commit", "--allow-empty", "-qm", "car adds a commit"],
        );
        Forge::git(&forge, &["checkout", "-q", "main"]);
        let forge_branch = rev(&forge, remote_branch);
        assert_ne!(forge_branch, shared_branch);

        let lock = f.clone.join(".git/refs/remotes/origin/main.lock");
        boss_testing::scratch::write_file(&lock, "another fetch owns this lock\n");
        let done = rebase_onto_main(&f.clone, branch).expect("a clean replay under the lock");

        assert_eq!(
            done.old_head, forge_branch,
            "the push starts at the fetched head"
        );
        assert_eq!(rev(&forge, remote_branch), done.new_head);
        assert_eq!(rev(&f.clone, &format!("{}^", done.new_head)), forge_main);
        assert_eq!(rev(&f.clone, "refs/remotes/origin/main"), shared_main);
        let remaining = git_line(
            &f.clone,
            &["for-each-ref", "--format=%(refname)", PRIVATE_REFS],
        )
        .expect("list private refs");
        assert!(remaining.is_empty(), "leaked private refs {remaining}");
        assert!(!f.clone.join(".git/FETCH_HEAD").exists());
    }

    /// `--rebase`: a stale car's commits are replayed onto origin/main in a
    /// TEMPORARY worktree and the branch is moved on the forge with a
    /// lease on its old head. Nothing in the caller's checkout moves.
    /// Measured 2026-09-12: seven cars rebased by hand in one session,
    /// each a worktree-add + cherry-pick + force-with-lease because the
    /// refusal was right and the fix was always the same.
    #[test]
    fn a_stale_car_is_replayed_onto_main_and_moved_on_the_forge() {
        let f = Forge::build("boss-cli-freshness-rebase-clean");
        let before = observe(&f.clone, "car/disjoint");
        assert_eq!(before.standing, Base::Behind, "{before:?}");
        let old_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/disjoint"]).stdout,
        )
        .trim()
        .to_string();

        let done =
            rebase_onto_main(&f.clone, "car/disjoint").expect("a disjoint car replays clean");
        assert_eq!(done.old_head, old_head);
        assert_eq!(done.replayed, 1, "one commit replayed");
        assert_ne!(done.new_head, old_head);

        // The forge's branch moved, the replayed commit sits on main, and
        // the observation is now CURRENT.
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/disjoint"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(
            forge_head, done.new_head,
            "the forge carries the replayed head"
        );
        let after = observe(&f.clone, "car/disjoint");
        assert_eq!(after.standing, Base::Current, "{after:?}");
        let body = String::from_utf8_lossy(
            &Forge::git(
                &f.clone,
                &["show", "--stat", "--format=%s", "origin/car/disjoint"],
            )
            .stdout,
        )
        .to_string();
        assert!(
            body.contains("car edits mine.rs only") && body.contains("mine.rs"),
            "{body}"
        );
        // The caller's checkout did not move: no worktree of ours was
        // left behind under it.
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "the temporary worktree is gone: {wts}"
        );
    }

    /// NO HOOK OF THE PUSH IS HANDED A CREDENTIAL (backlog 954b9a08, and
    /// ffd4454a before it). `git push` runs the checkout's `pre-push`,
    /// and infra/git-hooks/pre-push runs the pre-flight — every lint and
    /// pin of the tree — whenever `core.hooksPath` names it; the replay's
    /// own worktree, pick and merge run others. Handed this process's
    /// environment, that tree code could read the forge WRITE header out
    /// of `GIT_CONFIG_VALUE_n`, and reach the machine token.
    ///
    /// The forge is a local bare repository, and the replay runs in a
    /// child of this test, holding synthetic credentials the way the
    /// conductor holds its own. Every hook here records its name, whether
    /// any of those values is in its environment, and what it would find
    /// in the token directory: never a value.
    #[test]
    fn no_hook_of_the_rebase_push_is_handed_a_credential() {
        const INNER: &str = "BOSS_REBASE_HOOKS_INNER";
        const MARK: &str = "synthetic-rebase-credential";
        const CLIENT: [&str; 8] = [
            "pre-push",
            "post-checkout",
            "pre-commit",
            "prepare-commit-msg",
            "commit-msg",
            "post-commit",
            "reference-transaction",
            "post-index-change",
        ];
        if let Some(clone) = std::env::var_os(INNER) {
            // The forge itself, an http remote, is still handed the header.
            let carries = |url| {
                let out = crate::git_auth::command_to(url)
                    .args(["config", "--get", "http.http://forge.test/.extraHeader"])
                    .output()
                    .expect("git runs");
                String::from_utf8_lossy(&out.stdout).contains(MARK)
            };
            assert!(carries("http://forge.test/david/boss.git"));
            assert!(!carries("/srv/boss.git"));
            rebase_onto_main(Path::new(&clone), "car/disjoint").expect("a disjoint car replays");
            return;
        }
        let f = Forge::build("boss-cli-freshness-rebase-push-hook");
        // Beside the clone, not in it: nothing of the test's own is left
        // untracked in the checkout the verb replays from.
        let root = f.clone.parent().expect("the fixture root");
        let path = |p: &Path| p.to_str().expect("utf8 path").to_string();
        let (bare, hooks) = (root.join("forge.git"), root.join("client-hooks"));
        let (client, server) = (root.join("client-saw"), root.join("server-saw"));
        let origin = path(&root.join("forge"));
        Forge::git(root, &["clone", "-q", "--bare", &origin, &path(&bare)]);
        Forge::git(&f.clone, &["config", "remote.origin.url", &path(&bare)]);
        let recorder = |hook: &str, seen: &Path| {
            format!(
                "#!/bin/sh\nleak=no\ncase \"$(env)\" in *{MARK}*) leak=yes ;; esac\n\
                 d=\"$BOSS_MACHINE_TOKEN_DIR\"\n[ -d \"$d\" ] && e=yes || e=no\n\
                 n=$(ls -A \"$d\" 2>/dev/null | wc -l | tr -d ' ')\n\
                 printf '%s leak=%s dir=%s entries=%s hosts=%s\\n' {hook} \"$leak\" \"$e\" \"$n\" \
                 \"${{BOSS_MACHINE_TOKEN_HOSTS-unset}}\" >> '{}'\n",
                seen.display()
            )
        };
        boss_testing::scratch::create_dir(&hooks);
        for hook in CLIENT {
            boss_testing::scratch::write_exec(&hooks.join(hook), &recorder(hook, &client));
        }
        for hook in ["pre-receive", "update", "post-receive"] {
            boss_testing::scratch::write_exec(
                &bare.join("hooks").join(hook),
                &recorder(hook, &server),
            );
        }
        // Set in the clone's own config, so an operator's global
        // hooksPath (f1fc2f9a) cannot send the push to another hook.
        Forge::git(&f.clone, &["config", "core.hooksPath", &path(&hooks)]);
        // The credentials a holder has: the forge token file, the machine
        // token's directory and its old variable, and a parent's own
        // `GIT_CONFIG_*` entry.
        let tokens = root.join("machine-token");
        boss_testing::scratch::create_dir(&tokens);
        boss_testing::scratch::write_file(&tokens.join("current"), MARK);
        boss_testing::scratch::write_file(&root.join("forge.token"), MARK);
        let holding = |cmd: &mut std::process::Command| {
            cmd.env("BOSS_TRAIN_FORGE_TOKEN_FILE", root.join("forge.token"))
                .env("BOSS_TRAIN_FORGE_URL", "http://forge.test")
                .env(boss_core::machine_token::TOKEN_DIR_ENV, &tokens)
                .env(boss_core::machine_token::HOSTS_ENV, "192.0.2.34")
                .env("BOSS_MACHINE_TOKEN", MARK)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
        };
        let saw = |seen: &Path| {
            let text = std::fs::read_to_string(seen).unwrap_or_default();
            let _ = std::fs::remove_file(seen);
            text
        };
        let _ = (saw(&client), saw(&server));

        // The control: a plain git holding the header the way this verb's
        // did. Both hooks run and both see it, so this fixture can fail.
        let auth = crate::git_auth::ForgeAuth {
            forge: "http://forge.test/".to_string(),
            value: format!("Authorization: token {MARK}"),
        };
        let mut control = std::process::Command::new("git");
        holding(&mut control);
        control.env_remove("BOSS_MACHINE_TOKEN");
        crate::git_auth::apply_at(&mut control, &auth, 0);
        let out = control
            .arg("-C")
            .arg(&f.clone)
            .args(["push", "-q", "origin", "HEAD:refs/heads/control"])
            .output()
            .expect("git runs");
        assert!(out.status.success(), "the control's push failed");
        for (hook, seen) in [("pre-push", saw(&client)), ("post-receive", saw(&server))] {
            assert!(
                seen.contains(&format!("{hook} leak=yes dir=yes entries=1")),
                "the control's {hook} saw no credential, so this fixture catches none: {seen}"
            );
        }

        let name = module_path!()
            .split_once("::")
            .map(|(_, m)| format!("{m}::no_hook_of_the_rebase_push_is_handed_a_credential"))
            .expect("a crate's module");
        let before = Forge::forge_head(&bare, "car/disjoint");
        let mut inner =
            std::process::Command::new(std::env::current_exe().expect("this test's binary"));
        holding(&mut inner);
        let out = inner
            .args(["--exact", &name, "--nocapture"])
            .env(INNER, &f.clone)
            .output()
            .expect("re-run this test");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success() && said.contains("1 passed"),
            "{said}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_ne!(
            Forge::forge_head(&bare, "car/disjoint"),
            before,
            "the replay was pushed, so its hooks had their chance"
        );
        assert_eq!(saw(&client), "", "a hook of the checkout ran");
        // The forge's own hooks do run, here, under the push.
        let seen = saw(&server);
        assert!(
            seen.contains("post-receive "),
            "the forge's hook ran: {seen}"
        );
        for line in seen.lines() {
            assert!(
                line.ends_with("leak=no dir=yes entries=0 hosts=unset"),
                "a hook of the push was handed a credential: {seen}"
            );
        }
    }

    impl Forge {
        /// The forge repository this clone was made from.
        fn origin(&self) -> std::path::PathBuf {
            let url = String::from_utf8_lossy(
                &Forge::git(&self.clone, &["config", "remote.origin.url"]).stdout,
            )
            .trim()
            .to_string();
            std::path::PathBuf::from(url)
        }

        /// Make the forge RETREAT: a `post-receive` hook that puts every
        /// branch it just accepted back where it was. `once` retreats the
        /// first push only, which is the race the verb must survive by
        /// replaying; always-on is the one it must refuse plainly.
        ///
        /// This is the measured shape of 18909a43 (2026-09-20): the push
        /// reported success, the replayed commit existed as an object,
        /// and the branch still read the pre-rebase sha.
        fn retreats(&self, once: bool) {
            let hooks = self.origin().join(".git").join("hooks");
            boss_testing::scratch::create_dir(&hooks);
            let marker = hooks.join("retreated");
            let guard = if once {
                format!(
                    "if [ -f {m} ]; then exit 0; fi\n: > {m}\n",
                    m = marker.display()
                )
            } else {
                String::new()
            };
            boss_testing::scratch::write_exec(
                &hooks.join("post-receive"),
                &format!(
                    "#!/bin/sh\n{guard}while read -r old new ref; do\n  git update-ref \"$ref\" \
                     \"$old\"\ndone\n"
                ),
            );
        }
    }

    /// THE CLAIM IS READ BACK. A push the forge accepts and then undoes
    /// leaves the branch where it started; the verb must say the rebase
    /// was NOT applied and name the head the branch actually has —
    /// never report the replayed sha in the past tense (18909a43).
    #[test]
    fn a_rebase_the_forge_did_not_keep_is_refused_naming_the_head_the_branch_has() {
        let f = Forge::build("boss-cli-freshness-rebase-retreats");
        f.retreats(false);
        let old_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/disjoint"]).stdout,
        )
        .trim()
        .to_string();
        let err = rebase_onto_main(&f.clone, "car/disjoint")
            .expect_err("a branch that did not move is not a rebase that happened")
            .to_string();
        assert!(
            err.contains("NOT applied") && err.contains(&old_head[..8]),
            "{err}"
        );
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/disjoint"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(forge_head, old_head, "the forge's branch is where it was");
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "no temporary worktree left behind: {wts}"
        );
    }

    /// A ONE-OFF RACE IS REPLAYED, NOT ABANDONED. Resolve, clone and push
    /// must agree on one sha; when they do not, the verb takes the branch
    /// as it now stands and replays again (18909a43, fix 2).
    #[test]
    fn a_branch_that_moves_under_the_push_is_replayed_again() {
        let f = Forge::build("boss-cli-freshness-rebase-race");
        f.retreats(true);
        let done = rebase_onto_main(&f.clone, "car/disjoint")
            .expect("the second attempt settles the branch");
        assert_eq!(done.replayed, 1, "{done:?}");
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/disjoint"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(
            forge_head, done.new_head,
            "the head the verb reports is the head the branch has"
        );
        assert!(done.confirmed, "read back from the forge: {done:?}");
        assert_eq!(observe(&f.clone, "car/disjoint").standing, Base::Current);
    }

    impl Forge {
        /// A `post-receive` hook that runs `then` — shell text in which
        /// `$CLONE` names the caller's git directory — on every push,
        /// AFTER the forge has accepted it, so `git push` exits 0 and
        /// moves the clone's remote-tracking ref to the pushed head.
        fn after_a_push(&self, then: &str) {
            let hooks = self.origin().join(".git").join("hooks");
            boss_testing::scratch::create_dir(&hooks);
            boss_testing::scratch::write_exec(
                &hooks.join("post-receive"),
                &format!(
                    "#!/bin/sh\nCLONE='{}'\n{then}\n",
                    self.clone.join(".git").display()
                ),
            );
        }

        /// The branch as the FORGE at `forge` holds it, read off the
        /// forge's own repository — never through the clone, whose
        /// `origin` a hook below may have pointed elsewhere.
        fn forge_head(forge: &Path, branch: &str) -> String {
            let out = Forge::git(forge, &["rev-parse", &format!("refs/heads/{branch}")]);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
    }

    /// A FORGE THAT CANNOT BE RE-READ IS NOT VOUCHED FOR (backlog
    /// a907dc50). The push lands, then the forge stops answering. The
    /// read-back used to discard the failed fetch and rev-parse the
    /// clone's `origin/<branch>` — the ref the successful push had just
    /// moved to the pushed head — so it "confirmed" a forge it never read.
    #[test]
    fn a_push_whose_forge_cannot_be_read_back_is_not_confirmed() {
        let f = Forge::build("boss-cli-freshness-rebase-unreadable");
        let forge = f.origin();
        let gone = f.clone.with_file_name("no-forge-here");
        f.after_a_push(&format!(
            "git config --file \"$CLONE/config\" remote.origin.url '{}'",
            gone.display()
        ));
        let done = rebase_onto_main(&f.clone, "car/disjoint").expect("the push was accepted");
        assert_eq!(
            Forge::forge_head(&forge, "car/disjoint"),
            done.new_head,
            "the push did land: {done:?}"
        );
        assert!(
            !done.confirmed,
            "nothing read the forge after the push, so nothing confirmed it: {done:?}"
        );
    }

    /// THE MEASURED SHAPE OF a907dc50 (runs 7f498e7e and 5b384b36,
    /// 2026-09-26): `boss gate --rebase` printed "read back: the forge's
    /// branch holds it" while `git ls-remote origin` showed the OLD head.
    /// Here the forge undoes the push and the clone's own fetch fails (its
    /// FETCH_HEAD cannot be written), while the forge itself stays
    /// readable. The verb must read the forge, see the old head, and
    /// never report the replayed head as held.
    #[test]
    fn a_push_the_forge_undid_is_not_confirmed_when_the_local_fetch_fails() {
        let f = Forge::build("boss-cli-freshness-rebase-undone-unfetched");
        let old_head = f.head("origin/car/disjoint");
        f.after_a_push(
            "while read -r old new ref; do git update-ref \"$ref\" \"$old\"; done\nrm -f \
             \"$CLONE/FETCH_HEAD\"\nmkdir -p \"$CLONE/FETCH_HEAD\"",
        );
        let got = rebase_onto_main(&f.clone, "car/disjoint");
        assert_eq!(
            Forge::forge_head(&f.origin(), "car/disjoint"),
            old_head,
            "the forge's branch is where it was"
        );
        assert!(
            !matches!(&got, Ok(done) if done.confirmed),
            "the forge holds {old_head}, so no move may be confirmed: {got:?}"
        );
    }

    /// A car whose replay conflicts is REFUSED with the files named, the
    /// forge untouched and the temporary worktree removed — the builder
    /// resolves it; this verb never guesses a merge.
    #[test]
    fn a_conflicting_replay_is_refused_naming_the_files_and_moves_nothing() {
        let f = Forge::build("boss-cli-freshness-rebase-conflict");
        let old_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/overlaps"]).stdout,
        )
        .trim()
        .to_string();
        let conflict = rebase_onto_main(&f.clone, "car/overlaps").unwrap_err();
        let err = conflict.to_string();
        assert!(
            err.contains(&old_head[..8]),
            "names the head it left: {err}"
        );
        assert!(
            err.contains("landed.rs") && err.contains("conflict"),
            "{err}"
        );
        // The way past names the path the builder rules allow (e173be13,
        // 2026-09-25): until then it said `git rebase origin/main`, the
        // command rule 1 forbids, whose push then needs the force-push
        // rule 1 also forbids.
        assert!(
            err.contains(MERGE_MAIN_PATH)
                && err.contains("git -C <your worktree> merge origin/main"),
            "{err}"
        );
        assert!(!err.contains("git rebase"), "{err}");
        // Main never took this commit's patch: no twin is named.
        assert!(!err.contains("yours to decide"), "{err}");
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/overlaps"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(forge_head, old_head, "the forge's branch did not move");
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "no temporary worktree left behind: {wts}"
        );
    }

    impl Forge {
        /// A car that has MERGED main — cut from B, one commit of its own
        /// to mine.rs, then main merged in, the path builder rule 1 names
        /// when a replay conflicts — after which main moves on again with
        /// `main_then` (path, body) written and committed. Returns the
        /// car's head as the clone's `origin/<branch>` reads it.
        fn merged_car(&self, branch: &str, main_then: &[(&str, &str)]) -> String {
            let origin = self.origin();
            let w = |rel: &str, body: &str| {
                boss_testing::scratch::write_file(&origin.join(rel), body);
            };
            Forge::git(&origin, &["checkout", "-q", "-b", branch, "main~2"]);
            w("mine.rs", "fn mine() {}\nfn merged_car() {}\n");
            Forge::git(&origin, &["commit", "-qam", "car edits mine.rs"]);
            Forge::git(&origin, &["merge", "-q", "--no-edit", "main"]);
            Forge::git(&origin, &["checkout", "-q", "main"]);
            for (rel, body) in main_then {
                w(rel, body);
            }
            Forge::git(&origin, &["add", "."]);
            Forge::git(&origin, &["commit", "-qm", "train: lands after the merge"]);
            Forge::git(&self.clone, &["fetch", "-q", "origin"]);
            self.head(&format!("origin/{branch}"))
        }

        fn head(&self, rev: &str) -> String {
            String::from_utf8_lossy(&Forge::git(&self.clone, &["rev-parse", rev]).stdout)
                .trim()
                .to_string()
        }

        fn worktrees(&self) -> usize {
            String::from_utf8_lossy(&Forge::git(&self.clone, &["worktree", "list"]).stdout)
                .lines()
                .count()
        }
    }

    /// A car that has MERGED main and fallen behind again takes main by
    /// MERGING AGAIN, pushed as a fast-forward (backlog 28eedb03). Until
    /// 2026-09-26 it was refused up front (e173be13), so the dock held
    /// every merge-forwarded car for a hand merge each time main moved
    /// into its files: six held departures of three cars on 2026-09-25.
    /// A clean merge, re-gated, is the evidence a replay gives — trains
    /// squash — and nothing is force-pushed: the old head is the new
    /// head's first parent.
    #[test]
    fn a_car_that_merged_main_is_merged_forward_again_as_a_fast_forward() {
        let f = Forge::build("boss-cli-freshness-rebase-merged");
        let old_head = f.merged_car("car/merged", &[("later.rs", "fn later() {}\n")]);
        let main_head = f.head("origin/main");
        assert_eq!(observe(&f.clone, "car/merged").standing, Base::Behind);

        let done = rebase_onto_main(&f.clone, "car/merged")
            .expect("a merge-carrying car merges main forward cleanly");
        assert_eq!(done.old_head, old_head);
        assert!(done.merged, "{done:?}");
        assert!(done.confirmed, "read back from the forge: {done:?}");
        assert_eq!(done.replayed, 0, "nothing was cherry-picked: {done:?}");

        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        assert_eq!(
            f.head("origin/car/merged"),
            done.new_head,
            "the forge carries the merge"
        );
        // A FAST-FORWARD: the car's old head is the merge's first parent,
        // main's head its second.
        assert_eq!(f.head(&format!("{}^1", done.new_head)), old_head);
        assert_eq!(f.head(&format!("{}^2", done.new_head)), main_head);
        assert_eq!(observe(&f.clone, "car/merged").standing, Base::Current);
        let tree = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["show", "origin/car/merged:mine.rs"]).stdout,
        )
        .to_string();
        assert!(tree.contains("merged_car"), "the car's own work: {tree}");
        Forge::git(&f.clone, &["show", "origin/car/merged:later.rs"]);
        // The dock's proof accepts the merge this verb makes, so a release
        // read at the old head is carried (review 07956294 F1).
        assert_eq!(
            crate::mutating_verb::same_change(&f.clone, "origin/main", &old_head, &done.new_head),
            Ok(f.head(&format!("{}^{{tree}}", done.new_head)))
        );
        assert_eq!(f.worktrees(), 1, "the temporary worktree is gone");
    }

    /// THE ROAD THE LINE PRINTS IS ONE THE BUILDER RULES ALLOW (backlog
    /// 3aef1fbb): it told the builder to `git reset --hard` its worktree,
    /// which rules 1 and 5 forbid after a receipt and the shared-checkout
    /// guard refuses. So this runs what the line prints, in a checkout
    /// standing on the old head, after each of the two moves: it ends at
    /// the head that was gated, and no branch that was there has lost one.
    #[test]
    fn the_road_a_rebase_prints_reaches_the_new_head_and_rewrites_nothing() {
        for (name, branch, merged) in [
            ("boss-cli-freshness-road-replayed", "car/disjoint", false),
            ("boss-cli-freshness-road-merged", "car/merged", true),
        ] {
            let f = Forge::build(name);
            if merged {
                f.merged_car(branch, &[("later.rs", "fn later() {}\n")]);
            }
            Forge::git(&f.clone, &["checkout", "-q", branch]);
            let old_head = f.head("HEAD");

            let done = rebase_onto_main(&f.clone, branch).expect("the car moves");
            assert_eq!((done.merged, f.head("HEAD")), (merged, old_head.clone()));
            let line = done.line(branch);
            let road: Vec<&str> = line
                .split('`')
                .skip(1)
                .step_by(2)
                .filter_map(|said| said.strip_prefix("git "))
                .collect();
            assert_eq!(road.len(), 2, "a fetch and one move: {line}");
            for said in road {
                let args: Vec<&str> = said.split(' ').collect();
                for word in ["reset", "rebase", "stash", "--amend", "--force", "-f", "&&"] {
                    assert!(!args.contains(&word), "{line}");
                }
                Forge::git(&f.clone, &args);
            }
            assert_eq!(f.head("HEAD"), done.new_head, "{line}");
            let after = f.head(branch);
            let want = if merged { &done.new_head } else { &old_head };
            assert_eq!(&after, want, "the old head is still a branch's: {line}");
        }
    }

    /// A merge-forward that CONFLICTS is refused in the replay's own shape
    /// — `REFUSED … hit a conflict in: <files>` — naming the files, the
    /// forge is untouched, and the way past is the hand merge.
    #[test]
    fn a_conflicting_merge_forward_is_refused_naming_the_files_and_moves_nothing() {
        let f = Forge::build("boss-cli-freshness-rebase-merged-conflict");
        let old_head = f.merged_car(
            "car/merged",
            &[("mine.rs", "fn mine() {}\nfn mains_own_line() {}\n")],
        );
        let conflict = rebase_onto_main(&f.clone, "car/merged").unwrap_err();
        let err = conflict.to_string();
        assert!(
            err.contains(&old_head[..8]),
            "names the head it left: {err}"
        );
        assert!(
            err.contains("REFUSED") && err.contains("conflict in: mine.rs"),
            "{err}"
        );
        assert!(
            err.contains(MERGE_MAIN_PATH)
                && err.contains("git -C <your worktree> merge origin/main"),
            "{err}"
        );
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        assert_eq!(
            f.head("origin/car/merged"),
            old_head,
            "the forge's branch did not move"
        );
        assert_eq!(f.worktrees(), 1, "no temporary worktree left behind");
    }

    /// A merge-carrying car whose work main already holds (it landed by
    /// squash under another sha) merges to main's own tree: nothing to
    /// gate, so it is refused as landed, as the replay refuses one —
    /// never pushed as a car with no diff.
    #[test]
    fn a_merge_forward_that_leaves_no_diff_is_refused_as_landed() {
        let f = Forge::build("boss-cli-freshness-rebase-merged-landed");
        let old_head = f.merged_car(
            "car/merged",
            &[("mine.rs", "fn mine() {}\nfn merged_car() {}\n")],
        );
        let err = rebase_onto_main(&f.clone, "car/merged")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("REFUSED") && err.contains("already landed"),
            "{err}"
        );
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        assert_eq!(f.head("origin/car/merged"), old_head);
        assert_eq!(f.worktrees(), 1, "no temporary worktree left behind");
    }

    /// The merge-forward keeps the replay's read-back: a push the forge
    /// accepts and undoes once is merged again against the branch as it
    /// then stands, and the head reported is the head the forge holds.
    #[test]
    fn a_merge_forward_the_forge_undid_once_is_merged_again() {
        let f = Forge::build("boss-cli-freshness-rebase-merged-race");
        f.merged_car("car/merged", &[("later.rs", "fn later() {}\n")]);
        f.retreats(true);
        let done = rebase_onto_main(&f.clone, "car/merged")
            .expect("the second attempt settles the branch");
        assert!(done.merged && done.confirmed, "{done:?}");
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        assert_eq!(f.head("origin/car/merged"), done.new_head);
        assert_eq!(observe(&f.clone, "car/merged").standing, Base::Current);
    }

    /// THE REFUSAL AND THE RULES SAY ONE PATH. The builder reads rule 1
    /// of builder-rules.md and then this verb's refusal; until e173be13
    /// (2026-09-25) the verb said `git rebase` and the rule forbade it.
    /// Every command the refusal names must stand in rule 1.
    #[test]
    fn the_merge_path_the_refusal_names_is_the_one_builder_rule_one_gives() {
        let rules = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/documents/builder-rules.md"),
        )
        .expect("the builder rules are readable");
        let start = rules.find("\n1. ").expect("rule 1") + 1;
        let end = rules[start..].find("\n2. ").expect("rule 2") + start;
        let rule_one = &rules[start..end];
        for said in [
            "git -C <your worktree> fetch origin",
            "git -C <your worktree> merge origin/main",
            "fast-forward",
            "--park-*",
            "boss rerail <car> --finish",
        ] {
            assert!(MERGE_MAIN_PATH.contains(said), "the refusal names `{said}`");
            assert!(
                rule_one.contains(said),
                "builder-rules.md rule 1 must name `{said}`, as the --rebase refusal does"
            );
        }
        // A car that merged main takes main by merging again (--rebase
        // does it since 28eedb03); the rule must say so, and must not
        // call a merge forbidden.
        assert!(rule_one.contains("merge again"), "{rule_one}");
        assert!(!rule_one.contains("merge-or-reset"), "{rule_one}");
    }

    /// A car already on main has nothing to replay; saying so is not an
    /// error, and nothing is pushed.
    #[test]
    fn a_current_car_is_left_alone() {
        let f = Forge::build("boss-cli-freshness-rebase-current");
        let done = rebase_onto_main(&f.clone, "car/ahead").expect("nothing to do is ok");
        assert_eq!(done.replayed, 0);
        assert_eq!(done.old_head, done.new_head);
    }

    impl Forge {
        /// The shape measured 2026-09-17 (1cfab20e): `car/first` lands by
        /// SQUASH, so its patch is on main under another sha; `car/second`
        /// was cut from car/first's head and carries that commit plus one
        /// of its own; `car/landed` IS car/first, entirely on main now.
        fn build_after_squash(name: &str) -> Self {
            let root = boss_testing::scratch::scratch_dir(name);
            let origin = root.join("forge");
            let clone = root.join("clone");
            boss_testing::scratch::create_dir(&origin);
            let w = |rel: &str, body: &str| {
                boss_testing::scratch::write_file(&origin.join(rel), body);
            };
            Self::git(&origin, &["init", "-q", "-b", "main"]);
            w("base.rs", "base\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "base B"]);

            Self::git(&origin, &["checkout", "-q", "-b", "car/first", "main"]);
            w("first.rs", "fn first() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "first car: first.rs"]);
            Self::git(&origin, &["branch", "car/landed", "car/first"]);

            Self::git(
                &origin,
                &["checkout", "-q", "-b", "car/second", "car/first"],
            );
            w("second.rs", "fn second() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "second car: second.rs"]);

            // The train squash-merges the first car: same patch, new sha.
            Self::git(&origin, &["checkout", "-q", "main"]);
            Self::git(&origin, &["merge", "-q", "--squash", "car/first"]);
            Self::git(&origin, &["commit", "-qm", "train: first car lands"]);

            Self::git(
                &root,
                &["clone", "-q", origin.to_str().expect("utf8 path"), "clone"],
            );
            Self { clone }
        }

        /// The shape measured 2026-11-01 (backlog 48bb0b42: console car 3
        /// on console car 2a): `car/first` is a SERIES, two commits on one
        /// file, the second rewriting what the first added, landed by
        /// squash, so main holds their sum under one sha and none of them
        /// one by one; `car/second` was cut from car/first's head and adds
        /// one commit of its own. Replaying car/first's first commit onto
        /// main is an add/add conflict on first.rs, never an empty pick.
        fn build_after_squashed_series(name: &str) -> Self {
            let root = boss_testing::scratch::scratch_dir(name);
            let origin = root.join("forge");
            let clone = root.join("clone");
            boss_testing::scratch::create_dir(&origin);
            let w = |rel: &str, body: &str| {
                boss_testing::scratch::write_file(&origin.join(rel), body);
            };
            Self::git(&origin, &["init", "-q", "-b", "main"]);
            w("base.rs", "base\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "base B"]);

            Self::git(&origin, &["checkout", "-q", "-b", "car/first", "main"]);
            w("first.rs", "fn first() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "first car: add first.rs"]);
            w("first.rs", "fn first() -> u8 {\n    1\n}\n");
            w("first_test.rs", "fn first_is_one() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "first car: first returns one"]);

            Self::git(
                &origin,
                &["checkout", "-q", "-b", "car/second", "car/first"],
            );
            w("second.rs", "fn second() {}\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "second car: second.rs"]);

            // The train squash-merges the whole series: one sha for two.
            Self::git(&origin, &["checkout", "-q", "main"]);
            Self::git(&origin, &["merge", "-q", "--squash", "car/first"]);
            Self::git(&origin, &["commit", "-qm", "train: first car lands"]);

            Self::git(
                &root,
                &["clone", "-q", origin.to_str().expect("utf8 path"), "clone"],
            );
            Self { clone }
        }
    }

    /// A predecessor that landed by squash as a SERIES replays nothing
    /// empty: its first commit conflicts with main's sum of the series
    /// (backlog 48bb0b42: console car 3 conflicted in five
    /// predecessor-only files with zero overlap of its own, and was
    /// rebased --onto by hand). Main holds the series' final state blob
    /// for blob, so the whole prefix is skipped as landed and only the
    /// car's own suffix replays.
    #[test]
    fn a_squash_landed_series_is_skipped_and_only_the_suffix_replays() {
        let f = Forge::build_after_squashed_series("boss-cli-freshness-rebase-squashed-series");
        let series: Vec<String> = String::from_utf8_lossy(
            &Forge::git(
                &f.clone,
                &["rev-list", "--reverse", "origin/main..origin/car/first"],
            )
            .stdout,
        )
        .lines()
        .map(str::to_string)
        .collect();
        assert_eq!(series.len(), 2, "the predecessor is a two-commit series");
        let done = rebase_onto_main(&f.clone, "car/second")
            .expect("the landed series is skipped and the car's own commit replays");
        assert_eq!(done.replayed, 1, "{done:?}");
        assert_eq!(
            done.dropped
                .iter()
                .map(|d| d.sha.clone())
                .collect::<Vec<_>>(),
            series,
            "{done:?}"
        );
        for d in &done.dropped {
            assert!(d.line().contains("already on main"), "{}", d.line());
        }
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let above = String::from_utf8_lossy(
            &Forge::git(
                &f.clone,
                &["log", "--format=%s", "origin/main..origin/car/second"],
            )
            .stdout,
        )
        .trim()
        .to_string();
        assert_eq!(above, "second car: second.rs", "{above}");
        assert_eq!(observe(&f.clone, "car/second").standing, Base::Current);
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "the temporary worktree is gone: {wts}"
        );
    }

    /// A commit main already holds (the predecessor car landed by squash)
    /// replays EMPTY; it is dropped and NAMED, and the car's own commit
    /// lands. Measured 2026-09-17 (1cfab20e): git stopped on "previous
    /// cherry-pick is now empty" and the builder cherry-picked by hand —
    /// one lost launch.
    #[test]
    fn a_commit_main_already_holds_is_dropped_and_named() {
        let f = Forge::build_after_squash("boss-cli-freshness-rebase-squashed");
        let first_sha = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/first"]).stdout,
        )
        .trim()
        .to_string();
        let done = rebase_onto_main(&f.clone, "car/second")
            .expect("the already-landed commit is dropped, the new one replays");
        assert_eq!(done.replayed, 1, "{done:?}");
        assert_eq!(done.dropped.len(), 1, "{done:?}");
        assert_eq!(done.dropped[0].sha, first_sha, "{done:?}");
        assert_eq!(done.dropped[0].title, "first car: first.rs", "{done:?}");
        // Since 48bb0b42 the landed prefix is found from the trees before
        // any pick, so a single landed commit is skipped, not picked empty;
        // the line still says the commit, its title and that main has it.
        let line = done.dropped[0].line();
        assert!(
            line.starts_with(&format!(
                "rebase: skipped {} \"first car: first.rs\" — its final state is already on main",
                &first_sha[..7]
            )),
            "{line}"
        );
        assert_eq!(
            done.dropped[0].how,
            DroppedHow::LandedPrefix { len: 1 },
            "{done:?}"
        );

        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/second"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(
            forge_head, done.new_head,
            "the forge carries the replayed head"
        );
        // Exactly one commit above main, and it is the car's own.
        let above = String::from_utf8_lossy(
            &Forge::git(
                &f.clone,
                &["log", "--format=%s", "origin/main..origin/car/second"],
            )
            .stdout,
        )
        .trim()
        .to_string();
        assert_eq!(above, "second car: second.rs", "{above}");
        assert_eq!(observe(&f.clone, "car/second").standing, Base::Current);
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "the temporary worktree is gone: {wts}"
        );
    }

    impl Forge {
        /// Car dd64f4ad's shape (backlog ec05a62f, 6e38a79e): `car/stale`
        /// carries a stale copy of a change that landed alone, then
        /// `with` — the car's own further commits, (path, body, subject).
        /// Main took the change as train #1015 and a later train amended
        /// those lines, so the replay CONFLICTS rather than replaying
        /// empty. Returns (clone, the twin's sha, main's head, the car's
        /// commit shas oldest first).
        fn build_stale_copy(
            name: &str,
            with: &[(&str, &str, &str)],
        ) -> (Self, String, String, Vec<String>) {
            let root = boss_testing::scratch::scratch_dir(name);
            let origin = root.join("forge");
            let clone = root.join("clone");
            boss_testing::scratch::create_dir(&origin);
            let w = |rel: &str, body: &str| {
                boss_testing::scratch::write_file(&origin.join(rel), body);
            };
            let head = |dir: &Path| {
                String::from_utf8_lossy(&Self::git(dir, &["rev-parse", "HEAD"]).stdout)
                    .trim()
                    .to_string()
            };
            Self::git(&origin, &["init", "-q", "-b", "main"]);
            w("base.txt", "l1\nl2\nl3\nl4\nl5\n");
            Self::git(&origin, &["add", "."]);
            Self::git(&origin, &["commit", "-qm", "base B"]);

            Self::git(&origin, &["checkout", "-q", "-b", "car/stale", "main"]);
            w("base.txt", "l1\nl2\nFEATURE\nl4\nl5\n");
            Self::git(&origin, &["commit", "-qam", "stale copy: feature"]);
            let mut car = vec![head(&origin)];
            for (rel, body, subject) in with {
                w(rel, body);
                Self::git(&origin, &["add", "."]);
                Self::git(&origin, &["commit", "-qm", subject]);
                car.push(head(&origin));
            }

            Self::git(&origin, &["checkout", "-q", "main"]);
            w("base.txt", "l1\nl2\nFEATURE\nl4\nl5\n");
            Self::git(
                &origin,
                &["commit", "-qam", "train: 2026-10-09 (1 changes) (#1015)"],
            );
            let twin = head(&origin);
            w("base.txt", "l1\nl2\nFEATURE2\nl4\nl5\n");
            Self::git(&origin, &["commit", "-qam", "train: amend (#1016)"]);
            let main = head(&origin);

            Self::git(
                &root,
                &["clone", "-q", origin.to_str().expect("utf8 path"), "clone"],
            );
            (Self { clone }, twin, main, car)
        }
    }

    /// THE GATE NAMES MAIN'S TWIN AS THE RERAIL DOES (backlog 6e38a79e).
    /// Car dd64f4ad sat 87 windows on a replay stop because nothing told
    /// its reader that main had taken the stopped commit's change once;
    /// `boss rerail` learned to say so (ec05a62f) and `boss gate --rebase`
    /// — which the dock re-gate also runs — did not. The refusal now names
    /// the twin through the SAME lookup, drops nothing, and stays ONE line,
    /// because the dock keeps only a refusal's first line.
    #[test]
    fn a_conflict_on_a_stale_copy_names_main_twin_and_drops_nothing() {
        let (f, twin, main, car) = Forge::build_stale_copy(
            "boss-cli-freshness-rebase-twin",
            &[("w.txt", "w\n", "car: w.txt")],
        );
        let old_head = f.head("origin/car/stale");
        let err = rebase_onto_main(&f.clone, "car/stale")
            .unwrap_err()
            .to_string();
        assert!(!err.contains('\n'), "one line, for the dock: {err}");
        for want in [
            "REFUSED",
            "conflict in: base.txt",
            "\"stale copy: feature\"",
            "\"train: 2026-10-09 (1 changes) (#1015)\"",
            &twin[..12],
            "byte for byte",
            "Whether main STILL holds it is yours to decide",
            &format!(
                "git -C <your worktree> log -p {}..{} -- 'base.txt'",
                &twin[..12],
                &main[..12]
            ),
            // The way to leave it out is builder rule 1's own re-base.
            "git -C <your worktree> checkout -b car/stale-2 origin/main",
            &format!("git -C <your worktree> cherry-pick {}", &car[1][..12]),
            MERGE_MAIN_PATH,
        ] {
            assert!(err.contains(want), "missing {want:?} in: {err}");
        }
        assert!(!err.contains("nothing main lacks"), "{err}");
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        assert_eq!(f.head("origin/car/stale"), old_head, "nothing pushed");
        assert_eq!(f.worktrees(), 1, "no temporary worktree left behind");
    }

    /// When the stopped commit is the only change the car carries, leaving
    /// it out leaves nothing to gate: the refusal says so rather than
    /// point at a branch with no commits on it. The evidence it cites is
    /// the log read, never `boss merged`, which answers MERGED off `git
    /// cherry` once main took the patch, a later revert or not — the
    /// rerail's note was corrected for that on main (backlog 2f2caa8e)
    /// and the gate's says the same.
    #[test]
    fn a_stale_copy_that_is_the_whole_car_says_the_car_carries_nothing() {
        let (f, twin, _, _) = Forge::build_stale_copy("boss-cli-freshness-rebase-twin-only", &[]);
        let err = rebase_onto_main(&f.clone, "car/stale")
            .unwrap_err()
            .to_string();
        assert!(!err.contains('\n'), "one line, for the dock: {err}");
        for want in [
            "REFUSED",
            &twin[..12],
            "the car carries nothing main lacks",
            "close the car as landed, citing that read",
            "`boss merged car/stale` answers MERGED once main has taken the patch, even if a \
             later commit took it back out, so it cannot",
        ] {
            assert!(err.contains(want), "missing {want:?} in: {err}");
        }
        assert!(!err.contains("confirm with `boss merged"), "{err}");
        assert!(!err.contains("checkout -b car/stale-2"), "{err}");
    }

    /// The same patch TEXT alone is named as a match that may or may not
    /// be this commit's twin (review 0a5496cb, finding 1, which the shared
    /// lookup carries): patch-id drops the @@ line numbers, so a car
    /// changing the FIRST of two equal stanzas has the patch-id of main's
    /// change to the SECOND — and the same text-only match is also what
    /// the car's very change looks like when it landed on a file main had
    /// already changed outside the hunk. So the refusal says it cannot
    /// tell which, never "not this commit's twin" (backlog 2f2caa8e,
    /// review 22073d6e, corrected in the rerail's note on main), offers no
    /// way to leave the car's commit out, and the conflict is the ordinary
    /// one.
    #[test]
    fn the_same_patch_text_alone_is_named_as_a_possible_twin() {
        let root = boss_testing::scratch::scratch_dir("boss-cli-freshness-rebase-elsewhere");
        let origin = root.join("forge");
        let clone = root.join("clone");
        boss_testing::scratch::create_dir(&origin);
        let stanza = |k: &str| format!("p\nq\nr\nk={k}\nr\nq\np\n");
        let file = |first: &str, second: &str| {
            let filler: String = (1..=8).map(|n| format!("f{n}\n")).collect();
            format!("{}{filler}{}", stanza(first), stanza(second))
        };
        let w = |body: &str| boss_testing::scratch::write_file(&origin.join("reg.toml"), body);
        let head = || f_head(&origin);
        Forge::git(&origin, &["init", "-q", "-b", "main"]);
        w(&file("1", "1"));
        Forge::git(&origin, &["add", "."]);
        Forge::git(&origin, &["commit", "-qm", "base B"]);
        Forge::git(&origin, &["checkout", "-q", "-b", "car/elsewhere", "main"]);
        w(&file("2", "1"));
        Forge::git(&origin, &["commit", "-qam", "car: first stanza to 2"]);
        let car = head();
        Forge::git(&origin, &["checkout", "-q", "main"]);
        w(&file("1", "2"));
        Forge::git(&origin, &["commit", "-qam", "train: second stanza to 2"]);
        let text_twin = head();
        w(&file("3", "2"));
        Forge::git(&origin, &["commit", "-qam", "train: first stanza to 3"]);
        Forge::git(
            &root,
            &["clone", "-q", origin.to_str().expect("utf8 path"), "clone"],
        );
        let f = Forge { clone };
        let err = rebase_onto_main(&f.clone, "car/elsewhere")
            .unwrap_err()
            .to_string();
        assert!(!err.contains('\n'), "one line, for the dock: {err}");
        for want in [
            "REFUSED",
            "conflict in: reg.toml",
            &format!("Main's {} \"train: second stanza to 2\"", &text_twin[..12]),
            &format!(
                "the stopped commit {} \"car: first stanza to 2\", but not the same blobs",
                &car[..12]
            ),
            "So it may be this commit's twin",
            "the patch text alone cannot tell which",
            &format!("git -C <your worktree> show {}", &text_twin[..12]),
            MERGE_MAIN_PATH,
        ] {
            assert!(err.contains(want), "missing {want:?} in: {err}");
        }
        for not in [
            "not this commit's twin",
            "byte for byte",
            "yours to decide",
            "checkout -b",
            "nothing main lacks",
        ] {
            assert!(!err.contains(not), "{not:?} in: {err}");
        }
    }

    fn f_head(dir: &Path) -> String {
        String::from_utf8_lossy(&Forge::git(dir, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string()
    }

    /// A branch whose EVERY commit main already holds has nothing to gate:
    /// the rebase refuses, names the branch as landed, points at
    /// `boss merged`, and moves nothing on the forge.
    #[test]
    fn a_branch_entirely_on_main_is_refused_as_landed() {
        let f = Forge::build_after_squash("boss-cli-freshness-rebase-all-landed");
        let old_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/landed"]).stdout,
        )
        .trim()
        .to_string();
        let err = rebase_onto_main(&f.clone, "car/landed")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("car/landed")
                && err.contains("landed")
                && err.contains("boss merged car/landed")
                && err.contains("first car: first.rs"),
            "{err}"
        );
        Forge::git(&f.clone, &["fetch", "-q", "origin"]);
        let forge_head = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-parse", "origin/car/landed"]).stdout,
        )
        .trim()
        .to_string();
        assert_eq!(forge_head, old_head, "the forge's branch did not move");
        let wts = String::from_utf8_lossy(&Forge::git(&f.clone, &["worktree", "list"]).stdout)
            .to_string();
        assert_eq!(
            wts.lines().count(),
            1,
            "no temporary worktree left behind: {wts}"
        );
    }

    /// THE ANCHOR. A branch whose base is behind main, and whose diff
    /// against main shows main's landed content as a deletion, is seen as
    /// behind and NAMES the files main changed since that base.
    #[test]
    fn a_base_behind_main_is_named_with_the_files_it_cannot_vouch_for() {
        let f = Forge::build("boss-cli-freshness-overlaps");
        let obs = observe(&f.clone, "car/overlaps");
        assert_eq!(obs.standing, Base::Behind, "{obs:?}");
        assert_eq!(obs.behind_by, 2, "{obs:?}");
        assert_eq!(
            obs.untested,
            vec!["also-landed.rs".to_string(), "landed.rs".to_string()],
            "{obs:?}"
        );
        assert!(obs.unreadable.is_none(), "{obs:?}");
        assert_eq!(obs.main_head.len(), 40, "{obs:?}");
        // And the branch really is the dangerous-looking shape: its diff
        // against main deletes the line main added.
        let diff = Forge::git(
            &f.clone,
            &[
                "diff",
                "origin/main",
                "origin/car/overlaps",
                "--",
                "landed.rs",
            ],
        );
        let diff = String::from_utf8_lossy(&diff.stdout);
        assert!(diff.contains("-fn two() {}"), "{diff}");
    }

    /// A branch exactly on main is current, names nothing, and is not
    /// behind by anything.
    #[test]
    fn a_branch_exactly_on_main_is_current() {
        let f = Forge::build("boss-cli-freshness-on-main");
        let obs = observe(&f.clone, "car/exactly-on-main");
        assert_eq!(obs.standing, Base::Current, "{obs:?}");
        assert_eq!(obs.behind_by, 0, "{obs:?}");
        assert!(obs.untested.is_empty(), "{obs:?}");
        assert!(obs.unreadable.is_none(), "{obs:?}");
    }

    /// A branch ahead of main in the ordinary way — cut from current
    /// main, carrying its own commit — is current.
    #[test]
    fn a_branch_ahead_of_main_is_current() {
        let f = Forge::build("boss-cli-freshness-ahead");
        let obs = observe(&f.clone, "car/ahead");
        assert_eq!(obs.standing, Base::Current, "{obs:?}");
        assert_eq!(obs.behind_by, 0, "{obs:?}");
        assert!(obs.untested.is_empty(), "{obs:?}");
    }

    /// A branch behind main that touches only DISJOINT files is still
    /// behind, and still names what main changed.
    ///
    /// The brief for this change listed the disjoint case as a
    /// must-NOT-fire, on the theory that the hazard is a revert and a
    /// disjoint branch reverts nothing. The revert half is right (the
    /// conductor rebases, so nothing reverts) and the conclusion is not:
    /// train #244 (2026-09-07) was exactly this shape — the victim car's
    /// own test broke against a contract a different car had tightened in
    /// a file the victim never touched. A gate on this base cannot vouch
    /// for the tree that will land, so it is the same finding.
    #[test]
    fn a_disjoint_branch_behind_main_is_still_behind() {
        let f = Forge::build("boss-cli-freshness-disjoint");
        let obs = observe(&f.clone, "car/disjoint");
        assert_eq!(obs.standing, Base::Behind, "{obs:?}");
        assert_eq!(
            obs.untested,
            vec!["also-landed.rs".to_string(), "landed.rs".to_string()],
            "{obs:?}"
        );
        // Disjoint really does mean disjoint: the branch's own work is
        // not in the list of what main changed.
        assert!(!obs.untested.contains(&"mine.rs".to_string()), "{obs:?}");
    }

    /// A branch that is not on the forge at all cannot be read, and
    /// "cannot read" is not "stale".
    #[test]
    fn an_unknown_branch_is_unanswered_not_behind() {
        let f = Forge::build("boss-cli-freshness-unknown");
        let obs = observe(&f.clone, "car/never-pushed");
        assert_eq!(obs.standing, Base::Unanswered, "{obs:?}");
        assert!(obs.unreadable.is_some(), "{obs:?}");
    }

    /// THE SHARED TRACKING REF IS NOT THE READ'S TO WRITE (backlog
    /// eee3bc52). Review fae63341 measured fetches of
    /// `+refs/heads/main:refs/remotes/origin/main` racing in one
    /// checkout once main moved — "cannot lock ref" for all but one —
    /// and a killed fetch's transport left holding `origin/main.lock`,
    /// failing every later fetch there. The planted lock is that
    /// holder, or a sibling mid-update: with main moved on the forge,
    /// the read must still answer, off main as the forge has it NOW,
    /// and leave the shared ref and the checkout's refs as it found
    /// them.
    #[test]
    fn a_held_origin_main_lock_does_not_stop_the_read_and_nothing_shared_moves() {
        let f = Forge::build("boss-cli-freshness-private-refs");
        let forge = f.clone.parent().expect("clone has a parent").join("forge");
        boss_testing::scratch::write_file(&forge.join("later.rs"), "fn later() {}\n");
        Forge::git(&forge, &["add", "."]);
        Forge::git(&forge, &["commit", "-qm", "train: main moves again"]);
        let rev = |dir: &Path, r: &str| {
            String::from_utf8_lossy(&Forge::git(dir, &["rev-parse", r]).stdout)
                .trim()
                .to_string()
        };
        let forge_main = rev(&forge, "main");
        let shared_before = rev(&f.clone, "refs/remotes/origin/main");
        assert_ne!(forge_main, shared_before, "the fixture moved main");
        let lock = f.clone.join(".git/refs/remotes/origin/main.lock");
        boss_testing::scratch::write_file(&lock, "held by an orphaned transport\n");

        let obs = observe(&f.clone, "car/ahead");

        assert!(obs.unreadable.is_none(), "{obs:?}");
        assert_eq!(obs.standing, Base::Behind, "{obs:?}");
        assert_eq!(obs.main_head, forge_main, "main as the forge has it now");
        assert_eq!(obs.behind_by, 1, "{obs:?}");
        assert_eq!(obs.untested, vec!["later.rs".to_string()], "{obs:?}");
        assert_eq!(
            rev(&f.clone, "refs/remotes/origin/main"),
            shared_before,
            "the shared tracking ref is untouched"
        );
        let left = Forge::git(
            &f.clone,
            &["for-each-ref", "--format=%(refname)", PRIVATE_REFS],
        );
        assert_eq!(
            String::from_utf8_lossy(&left.stdout).trim(),
            "",
            "the read's private refs are deleted after use"
        );
        assert!(
            !f.clone.join(".git/FETCH_HEAD").exists(),
            "the checkout's FETCH_HEAD is not written"
        );
    }

    #[test]
    fn a_failed_private_ref_delete_names_the_ref_without_changing_the_read() {
        let f = Forge::build("boss-cli-freshness-cleanup-refused");
        let own = private_prefix();
        let main_ref = format!("{own}/main");
        let head_ref = format!("{own}/head");
        // Fetch leaves the already-current ref alone. Only its deletion
        // needs the planted lock. The other private ref remains writable.
        Forge::git(&f.clone, &["update-ref", &main_ref, "origin/main"]);
        let lock = f.clone.join(format!(".git/{main_ref}.lock"));
        boss_testing::scratch::write_file(&lock, "fixture lock\n");

        let (obs, log) = boss_testing::log_capture::capture(tracing::Level::WARN, || {
            observe_in_namespace(&f.clone, "car/ahead", None, &own)
        });

        assert_eq!(obs.standing, Base::Current, "{obs:?}");
        assert!(obs.unreadable.is_none(), "{obs:?}");
        let left = Forge::git(&f.clone, &["for-each-ref", "--format=%(refname)", &own]);
        assert_eq!(String::from_utf8_lossy(&left.stdout).trim(), main_ref);
        assert!(log.contains("freshness ref cleanup failed"), "{log:?}");
        assert!(log.contains("cleanup_failures=1"), "{log:?}");
        assert!(log.contains(&main_ref), "{log:?}");
        assert!(log.contains("cannot lock ref"), "{log:?}");
        assert!(!log.contains(&head_ref), "{log:?}");
    }

    #[test]
    fn an_unanswered_private_fetch_stops_at_its_deadline() {
        let forge = Forge::build("boss-cli-freshness-bounded-fetch");
        let root = forge.clone.parent().expect("fixture root");
        let upload_pack = root.join("stall-upload-pack");
        boss_testing::scratch::write_exec(&upload_pack, "#!/bin/sh\nsleep 3\nexit 1\n");
        Forge::git(
            &forge.clone,
            &[
                "config",
                "remote.origin.uploadpack",
                upload_pack.to_str().expect("fixture path"),
            ],
        );

        let error = fetch_into_private_refs(
            &forge.clone,
            "car/disjoint",
            "refs/boss-freshness/test/main",
            "refs/boss-freshness/test/head",
            std::time::Duration::from_millis(750),
        )
        .expect_err("the forge did not answer");
        assert!(
            error.contains("git fetch origin did not finish within"),
            "{error}"
        );
    }

    /// A directory that is not a git repository at all: the same.
    #[test]
    fn a_non_repository_is_unanswered_not_behind() {
        let dir = boss_testing::scratch::scratch_dir("boss-cli-freshness-not-a-repo");
        let obs = observe(&dir, "car/whatever");
        assert_eq!(obs.standing, Base::Unanswered, "{obs:?}");
        assert!(obs.unreadable.is_some(), "{obs:?}");
    }

    // -----------------------------------------------------------------
    // The guard
    // -----------------------------------------------------------------

    fn behind(untested: &[&str]) -> BaseObservation {
        BaseObservation {
            standing: Base::Behind,
            main_head: "e749aa47e749aa47e749aa47e749aa47e749aa47".to_string(),
            base: "6cd8dc9b6cd8dc9b6cd8dc9b6cd8dc9b6cd8dc9b".to_string(),
            behind_by: 3,
            untested: untested.iter().map(|s| s.to_string()).collect(),
            unreadable: None,
        }
    }

    #[test]
    fn a_behind_base_is_refused_and_the_refusal_names_the_files() {
        let obs = behind(&["crates/core/boss-gateway/src/main.rs", "b.rs"]);
        match stale_base_guard("fix/a-thing", &obs, None) {
            BaseGuard::Refuse(why) => {
                assert!(why.contains("REFUSED"), "{why}");
                assert!(why.contains("fix/a-thing"), "{why}");
                assert!(why.contains("BEHIND"), "{why}");
                assert!(why.contains("3 commit(s)"), "{why}");
                assert!(
                    why.contains("crates/core/boss-gateway/src/main.rs"),
                    "{why}"
                );
                // The remedy, verbatim, and the recorded escape.
                assert!(why.contains("--rebase"), "{why}");
                assert!(why.contains("--stale-base-anyway"), "{why}");
            }
            g => panic!("expected a refusal, got {g:?}"),
        }
    }

    /// The refusal's remedy is a door builder rule 1 allows (backlog
    /// 816ec1bd). It used to print `git rebase origin/main && git push
    /// --force-with-lease` — the two acts rule 1 forbids, one refusal
    /// over from the --rebase path that already does the replay on the
    /// forge with a lease and names the merge for a car that carries
    /// one of main.
    #[test]
    fn the_stale_base_refusal_names_the_rebase_door_not_a_force_push() {
        let obs = behind(&["a.rs"]);
        let BaseGuard::Refuse(why) = stale_base_guard("fix/a-thing", &obs, None) else {
            panic!("a behind base is refused");
        };
        assert!(why.contains("boss gate fix/a-thing --rebase"), "{why}");
        assert!(why.contains(MERGE_MAIN_PATH), "{why}");
        for forbidden in [
            "git rebase",
            "--force-with-lease",
            "push --force",
            "push -f",
        ] {
            assert!(!why.contains(forbidden), "names `{forbidden}`: {why}");
        }
    }

    #[test]
    fn a_long_untested_list_is_sampled_in_the_refusal_and_counted_whole() {
        let many: Vec<String> = (0..UNTESTED_SAMPLE + 5)
            .map(|i| format!("crates/f{i}.rs"))
            .collect();
        let obs = BaseObservation {
            untested: many,
            ..behind(&[])
        };
        match stale_base_guard("fix/a-thing", &obs, None) {
            BaseGuard::Refuse(why) => {
                assert!(why.contains("+5 more"), "{why}");
                assert!(
                    why.contains(&format!("{} path(s)", UNTESTED_SAMPLE + 5)),
                    "{why}"
                );
            }
            g => panic!("expected a refusal, got {g:?}"),
        }
    }

    #[test]
    fn a_current_base_proceeds_and_says_which_main_it_judged() {
        let obs = BaseObservation {
            standing: Base::Current,
            main_head: "e749aa47e749aa47e749aa47e749aa47e749aa47".to_string(),
            ..Default::default()
        };
        match stale_base_guard("fix/a-thing", &obs, None) {
            BaseGuard::Note(n) => {
                assert!(n.contains("e749aa4"), "{n}");
                assert!(!n.contains("REFUSED"), "{n}");
            }
            g => panic!("expected a note, got {g:?}"),
        }
    }

    /// The fetch blipped, the forge was down, git is not installed: the
    /// gate PROCEEDS and says so. A guard that failed closed here would
    /// refuse every branch on the network's worst day, and `boss gate` is
    /// the single door every car passes through.
    #[test]
    fn an_unreadable_base_proceeds_with_the_reason() {
        let obs = BaseObservation {
            standing: Base::Unanswered,
            unreadable: Some("could not fetch origin: connection refused".to_string()),
            ..Default::default()
        };
        match stale_base_guard("fix/a-thing", &obs, None) {
            BaseGuard::Note(n) => {
                assert!(n.contains("connection refused"), "{n}");
                assert!(!n.contains("REFUSED"), "{n}");
            }
            g => panic!("expected a note, got {g:?}"),
        }
    }

    #[test]
    fn a_stated_reason_gates_the_old_base_and_the_note_carries_it() {
        let obs = behind(&["a.rs"]);
        match stale_base_guard("fix/a-thing", &obs, Some("reproducing the tracing flake")) {
            BaseGuard::Note(n) => {
                assert!(n.contains("reproducing the tracing flake"), "{n}");
                assert!(n.contains("BEHIND"), "{n}");
            }
            g => panic!("expected a forced note, got {g:?}"),
        }
    }

    /// An escape with an EMPTY reason is not an escape — the whole point
    /// of the flag is that the reason lands in the record.
    #[test]
    fn an_empty_reason_does_not_open_the_escape() {
        let obs = behind(&["a.rs"]);
        assert!(matches!(
            stale_base_guard("fix/a-thing", &obs, Some("   ")),
            BaseGuard::Refuse(_)
        ));
    }

    // -----------------------------------------------------------------
    // The stamp
    // -----------------------------------------------------------------

    #[test]
    fn the_stamp_says_which_main_and_whether_it_was_current() {
        let md = base_metadata(&behind(&["a.rs", "b.rs"]), Some("a reason"));
        assert_eq!(md["base_standing"], json!("behind"));
        assert_eq!(
            md["base_main_head"],
            json!("e749aa47e749aa47e749aa47e749aa47e749aa47")
        );
        assert_eq!(
            md["base"],
            json!("6cd8dc9b6cd8dc9b6cd8dc9b6cd8dc9b6cd8dc9b")
        );
        assert_eq!(md["base_behind_by"], json!(3));
        assert_eq!(md["base_untested_count"], json!(2));
        assert_eq!(md["base_untested_paths"], json!(["a.rs", "b.rs"]));
        assert_eq!(md["stale_base_anyway"], json!("a reason"));
    }

    #[test]
    fn a_current_stamp_carries_no_stale_keys() {
        let obs = BaseObservation {
            standing: Base::Current,
            main_head: "abc1234abc1234abc1234abc1234abc1234abc12".to_string(),
            base: "abc1234abc1234abc1234abc1234abc1234abc12".to_string(),
            ..Default::default()
        };
        let md = base_metadata(&obs, None);
        assert_eq!(md["base_standing"], json!("current"));
        // Absent, not null-and-present: a key set to null DELETES on the
        // jobs API's metadata PATCH, and these have never been set.
        assert!(md.get("base_untested_paths").is_none(), "{md}");
        assert!(md.get("stale_base_anyway").is_none(), "{md}");
        assert!(md.get("base_behind_by").is_none(), "{md}");
    }

    /// The sample is capped so a wide window cannot write an unbounded
    /// list into packet metadata; the COUNT stays exact.
    #[test]
    fn the_untested_sample_is_capped_but_the_count_is_not() {
        let many: Vec<String> = (0..UNTESTED_SAMPLE + 7)
            .map(|i| format!("crates/f{i}.rs"))
            .collect();
        let obs = BaseObservation {
            standing: Base::Behind,
            untested: many.clone(),
            behind_by: 1,
            ..Default::default()
        };
        let md = base_metadata(&obs, None);
        assert_eq!(md["base_untested_count"], json!(many.len()));
        assert_eq!(
            md["base_untested_paths"].as_array().map(Vec::len),
            Some(UNTESTED_SAMPLE)
        );
    }

    /// An unreadable base writes down WHY, so a later reader of a green
    /// receipt can tell "checked and current" from "never checked".
    #[test]
    fn an_unreadable_stamp_records_why_rather_than_claiming_current() {
        let obs = BaseObservation {
            standing: Base::Unanswered,
            unreadable: Some("connection refused".to_string()),
            ..Default::default()
        };
        let md = base_metadata(&obs, None);
        assert_eq!(md["base_standing"], json!("unreadable"));
        assert_eq!(md["base_unreadable"], json!("connection refused"));
    }

    // -----------------------------------------------------------------
    // The TREE a recorded probe reads (backlog a09bd894)
    // -----------------------------------------------------------------

    /// `boss prove --from-car` runs the car's probe HERE, and a recorded
    /// probe reads the tree with `git show HEAD:<path>`. So the standing
    /// that matters is the CHECKOUT's, not a branch's, and it is read
    /// with no fetch — the same local-only reading `door-freshness.sh`
    /// does.
    #[test]
    fn the_tree_a_probe_would_read_is_judged_locally_with_no_fetch() {
        let f = Forge::build("boss-cli-freshness-tree");
        // The fresh clone stands exactly on origin/main.
        let current = observe_tree(&f.clone);
        assert_eq!(current.standing, Base::Current, "{current:?}");
        assert_eq!(current.head, current.main_head, "{current:?}");
        assert_eq!(current.behind_by, 0, "{current:?}");

        // Move the checkout back two trains, the way the pod's is before
        // the reclaim sidecar's hourly pass: `git show HEAD:` now reads
        // a tree that is NOT the one the forge would read.
        let base = String::from_utf8_lossy(
            &Forge::git(&f.clone, &["rev-list", "--max-parents=0", "HEAD"]).stdout,
        )
        .trim()
        .to_string();
        Forge::git(&f.clone, &["checkout", "-q", &base]);
        let behind = observe_tree(&f.clone);
        assert_eq!(behind.standing, Base::Behind, "{behind:?}");
        assert_eq!(behind.head, base, "{behind:?}");
        assert_eq!(behind.main_head, current.main_head, "{behind:?}");
        assert_eq!(behind.behind_by, 2, "two trains behind: {behind:?}");
        assert_eq!(behind.unreadable, None, "{behind:?}");

        // No fetch: the forge moving is invisible here until someone
        // fetches, which is the point — a door called constantly must
        // not take the network, and a dark forge must not stop a probe.
        let origin = f.origin();
        boss_testing::scratch::write_file(&origin.join("untouched.rs"), "moved\n");
        Forge::git(&origin, &["commit", "-qam", "train: main moves again"]);
        let after = observe_tree(&f.clone);
        assert_eq!(after.main_head, current.main_head, "no fetch: {after:?}");
    }

    /// A checkout git cannot answer about is NOT a stale one — the
    /// `Unanswered` law this module already keeps for a branch's base.
    #[test]
    fn a_tree_git_cannot_answer_about_is_unanswered_not_behind() {
        let dir = boss_testing::scratch::scratch_dir("boss-cli-freshness-tree-nogit");
        boss_testing::scratch::create_dir(&dir);
        let obs = observe_tree(&dir);
        assert_eq!(obs.standing, Base::Unanswered, "{obs:?}");
        assert!(obs.unreadable.is_some(), "{obs:?}");
    }

    /// THE DOOR-FRESHNESS SPLIT, applied to the proof (backlog a09bd894):
    /// a recorded proof is a WRITE — an immutable fact in the audit log
    /// about a tree nobody can re-read later — so a stale checkout
    /// REFUSES it; a rehearsal that records nothing gets the same facts
    /// as a warning beside its answer.
    #[test]
    fn a_stale_tree_refuses_a_recorded_proof_and_warns_a_rehearsal() {
        let behind = TreeObservation {
            standing: Base::Behind,
            head: "1c63ca24ffff".into(),
            main_head: "de960a2affff".into(),
            behind_by: 9,
            unreadable: None,
        };
        let BaseGuard::Refuse(why) = stale_tree_guard(&behind, true, false) else {
            panic!("a recorded proof off a stale tree must be refused");
        };
        assert!(why.contains("1c63ca2") && why.contains("de960a2"), "{why}");
        assert!(why.contains('9'), "it names how far behind: {why}");
        // The remedy and both escapes, because a door with no escape
        // gets routed around (CLAUDE.md §Doors).
        assert!(why.contains("merge --ff-only origin/main"), "{why}");
        // Parsed, not searched for: `--dry`, which no verb has, passed a
        // search that `--dry-run` passes too (backlog 3aef1fbb).
        assert_eq!(
            crate::printed_commands::runnable(&why),
            ["boss prove <> --from-car --dry-run"],
            "{why}"
        );
        assert!(why.contains("BOSS_DOOR_FRESHNESS=off"), "{why}");

        for (records, silenced) in [(false, false), (true, true)] {
            let BaseGuard::Note(note) = stale_tree_guard(&behind, records, silenced) else {
                panic!("records={records} silenced={silenced} must not refuse");
            };
            assert!(
                note.contains("BEHIND"),
                "the facts still ride along: {note}"
            );
            assert!(note.contains("1c63ca2"), "{note}");
        }
    }

    /// AND IT SAYS WHICH TREE IT READ EVEN WHEN NOTHING IS WRONG. The
    /// measured defect was not only the staleness: "nothing in the
    /// output says which tree was read", so a proof against production
    /// and a proof against a six-hour-old tree looked identical.
    #[test]
    fn a_current_or_unreadable_tree_is_still_stated() {
        let current = TreeObservation {
            standing: Base::Current,
            head: "abcdef01".into(),
            main_head: "abcdef01".into(),
            ..Default::default()
        };
        let BaseGuard::Note(note) = stale_tree_guard(&current, true, false) else {
            panic!("a current tree is never refused");
        };
        assert!(
            note.contains("abcdef0"),
            "it names the tree it read: {note}"
        );

        let unknown = TreeObservation {
            standing: Base::Unanswered,
            unreadable: Some("not a git repository".into()),
            ..Default::default()
        };
        let BaseGuard::Note(note) = stale_tree_guard(&unknown, true, false) else {
            panic!("a tree that cannot be READ is not a tree that is stale");
        };
        assert!(note.contains("not a git repository"), "{note}");
    }

    /// AND IT KEEPS THE HEAD IT DID READ. `refs/remotes/origin/main`
    /// can be absent exactly where a probe is most worth stamping — the
    /// forge's converged checkout is the tree every recorded probe
    /// reads, and a clone's remote-tracking ref is not a thing this
    /// code may assume. Discarding a head git ANSWERED because a second
    /// ref did not is reducing a record before storing it, which throws
    /// away the only copy (CLAUDE.md §Diagnosis). The standing is still
    /// `Unanswered`: what could not be read is not a staleness finding.
    #[test]
    fn a_tree_with_no_origin_main_still_names_the_head_it_read() {
        let f = Forge::build("boss-cli-freshness-tree-no-main");
        let head = observe_tree(&f.clone).head;
        assert!(!head.is_empty(), "the fixture clone has a HEAD");
        Forge::git(&f.clone, &["update-ref", "-d", MAIN_REF]);
        let obs = observe_tree(&f.clone);
        assert_eq!(obs.standing, Base::Unanswered, "{obs:?}");
        assert_eq!(obs.head, head, "the head git answered survives: {obs:?}");
        assert!(obs.unreadable.is_some(), "{obs:?}");
    }

    /// THE PROOF STAMP (backlog 6f581de6). A recorded proof carried
    /// `host` and `cwd` — where it ran — and nothing about WHAT it
    /// read, while a directory's contents change under it. These are
    /// the two keys that close that, read off the observation the guard
    /// above already makes at the moment the probe runs.
    #[test]
    fn the_proof_keys_name_the_tree_and_its_standing() {
        let behind = TreeObservation {
            standing: Base::Behind,
            head: "1c63ca24ffff".into(),
            main_head: "de960a2affff".into(),
            behind_by: 9,
            unreadable: None,
        };
        let md = tree_metadata(&behind);
        assert_eq!(md["tree_head"], json!("1c63ca24ffff"));
        assert_eq!(md["tree_standing"], json!("behind"));

        let current = TreeObservation {
            standing: Base::Current,
            head: "abcdef01".into(),
            main_head: "abcdef01".into(),
            ..Default::default()
        };
        assert_eq!(tree_metadata(&current)["tree_standing"], json!("current"));

        // A head that could not be read is NULL, not the empty string:
        // absent is a different fact from empty, and `tree_standing`
        // says which of the two this is.
        let unknown = TreeObservation {
            standing: Base::Unanswered,
            unreadable: Some("not a git repository".into()),
            ..Default::default()
        };
        let md = tree_metadata(&unknown);
        assert_eq!(md["tree_standing"], json!("unreadable"));
        assert_eq!(
            md.get("tree_head"),
            Some(&Value::Null),
            "the key is present and null, so a proof whose tree could not be \
             read reads differently from one recorded before this existed"
        );
    }

    /// A RUN THAT RECORDS NOTHING IS TOLD, NEVER REFUSED (backlog
    /// 6f581de6). `boss prove --recheck` re-runs a recorded probe and
    /// writes nothing, and a human acts on its HOLDS / NO LONGER HOLDS
    /// off whatever tree happens to be present. Silence there is the
    /// same defect one step removed — but a refusal is disproportionate
    /// to a run that leaves no artifact, so the note is the answer, at
    /// every standing and with the escape set or not.
    #[test]
    fn a_run_that_records_nothing_is_told_the_tree_and_never_refused() {
        let behind = TreeObservation {
            standing: Base::Behind,
            head: "1c63ca24ffff".into(),
            main_head: "de960a2affff".into(),
            behind_by: 9,
            unreadable: None,
        };
        let current = TreeObservation {
            standing: Base::Current,
            head: "abcdef01".into(),
            main_head: "abcdef01".into(),
            ..Default::default()
        };
        let unknown = TreeObservation {
            standing: Base::Unanswered,
            unreadable: Some("not a git repository".into()),
            ..Default::default()
        };
        for obs in [&behind, &current, &unknown] {
            for silenced in [false, true] {
                assert!(
                    matches!(stale_tree_guard(obs, false, silenced), BaseGuard::Note(_)),
                    "records=false must never refuse: {obs:?}"
                );
                assert_eq!(
                    unrecorded_tree_note(obs, silenced),
                    match stale_tree_guard(obs, false, silenced) {
                        BaseGuard::Note(n) | BaseGuard::Refuse(n) => n,
                    },
                    "the unrecorded note is the guard's own text: {obs:?}"
                );
            }
        }
        assert!(unrecorded_tree_note(&behind, false).contains("BEHIND"));
        assert!(unrecorded_tree_note(&behind, false).contains("1c63ca2"));
        assert!(
            unrecorded_tree_note(&current, false).contains("abcdef0"),
            "it names the tree even when nothing is wrong"
        );
    }

    // -- the landed prefix is judged on a COMPLETE path list (review of car
    //    9ed6382f, run add8d092) --------------------------------------------

    /// A plain repository for `landed_prefix` alone, with no forge: the
    /// rule reads trees by sha, so a clone adds nothing here.
    fn prefix_repo(name: &str) -> std::path::PathBuf {
        let root = boss_testing::scratch::scratch_dir(name);
        let repo = root.join("repo");
        boss_testing::scratch::create_dir(&repo);
        Forge::git(&repo, &["init", "-q", "-b", "main"]);
        repo
    }

    /// The git `landed_prefix` is handed: the raw output, because the rule
    /// reads git's path listing as bytes and judges its exit status itself.
    fn prefix_git(repo: &Path) -> impl Fn(&[&str]) -> anyhow::Result<std::process::Output> + '_ {
        move |args: &[&str]| {
            Ok(std::process::Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .output()?)
        }
    }

    fn sha_of(repo: &Path, rev: &str) -> String {
        String::from_utf8_lossy(&Forge::git(repo, &["rev-parse", rev]).stdout)
            .trim()
            .to_string()
    }

    /// The review's reproduction: the car's first commit RENAMES a.rs to
    /// b.rs, main holds b.rs byte for byte, and main still holds a.rs. With
    /// rename detection on, the commit's path list is `b.rs` alone, main
    /// matches on it, and the prefix is skipped: the replay keeps a.rs and
    /// the car's deletion is lost under a line claiming its final state is
    /// already on main. The list must carry the source path, so that a.rs
    /// differs and nothing is skipped.
    #[test]
    fn a_rename_in_the_prefix_is_not_skipped_while_main_still_holds_the_source() {
        let repo = prefix_repo("boss-cli-freshness-landed-prefix-rename");
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&repo.join(rel), body);
        w("a.rs", "fn a() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "base B"]);
        let base = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "-b", "car"]);
        Forge::git(&repo, &["mv", "a.rs", "b.rs"]);
        Forge::git(&repo, &["commit", "-qm", "car: rename a.rs to b.rs"]);
        let c1 = sha_of(&repo, "HEAD");
        w("c.rs", "fn c() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "car: add c.rs"]);
        let c2 = sha_of(&repo, "HEAD");
        // main takes b.rs with the very content and KEEPS a.rs.
        Forge::git(&repo, &["checkout", "-q", "main"]);
        w("b.rs", "fn a() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "train: b.rs lands, a.rs stays"]);
        let main = sha_of(&repo, "main");
        let git = prefix_git(&repo);
        assert_eq!(
            landed_prefix(&git, &main, &base, &[&c1, &c2]).expect("judged"),
            0,
            "main still holds a.rs, which the first commit deletes: nothing is landed"
        );
        // The control: once main drops a.rs too, the rename IS landed and
        // the suffix alone is left to replay.
        Forge::git(&repo, &["rm", "-q", "a.rs"]);
        Forge::git(&repo, &["commit", "-qm", "train: a.rs goes"]);
        let main = sha_of(&repo, "main");
        assert_eq!(
            landed_prefix(&git, &main, &base, &[&c1, &c2]).expect("judged"),
            1
        );
    }

    /// The review's reproduction (car 9ed6382f, run d033776b): a git path
    /// is a byte string, and one that is not UTF-8 was decoded lossily,
    /// so `car-\xff.rs` became `car-\u{fffd}.rs` — a path in NEITHER tree
    /// — and `diff --quiet` on it answered "same". The prefix that added
    /// the file was skipped while main never held it, and the replay
    /// dropped it. The comparison must be on the path's own bytes.
    #[test]
    fn a_path_that_is_not_utf8_is_compared_as_its_own_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let repo = prefix_repo("boss-cli-freshness-landed-prefix-non-utf8");
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&repo.join(rel), body);
        let odd = repo.join(std::ffi::OsStr::from_bytes(b"car-\xff.rs"));
        w("base.rs", "base\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "base B"]);
        let base = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "-b", "car"]);
        boss_testing::scratch::write_file(&odd, "fn car() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(
            &repo,
            &["commit", "-qm", "car: add a path that is not UTF-8"],
        );
        let c1 = sha_of(&repo, "HEAD");
        w("suffix.rs", "fn suffix() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "car: add suffix.rs"]);
        let c2 = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "main"]);
        w("main.rs", "fn main() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "train: main moves on its own"]);
        let main = sha_of(&repo, "main");
        // A real git path, not a decoded approximation of one.
        assert_eq!(
            Forge::git(
                &repo,
                &["diff", "--name-only", "-z", "--no-renames", &base, &c1]
            )
            .stdout,
            b"car-\xff.rs\0"
        );
        let git = prefix_git(&repo);
        assert_eq!(
            landed_prefix(&git, &main, &base, &[&c1, &c2]).expect("judged"),
            0,
            "main never held car-\\xff.rs: nothing is landed, and the file replays"
        );
        // The control: main takes the very bytes under the very name, and
        // the first commit IS landed.
        boss_testing::scratch::write_file(&odd, "fn car() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "train: car-\\xff.rs lands"]);
        let main = sha_of(&repo, "main");
        assert_eq!(
            landed_prefix(&git, &main, &base, &[&c1, &c2]).expect("judged"),
            1
        );
    }

    /// A series main took by squash is skipped only while main HOLDS its
    /// final state: a later train that touches one of its files, or a
    /// revert of the squash, leaves different blobs, so the prefix is not
    /// skipped and the replay stops as the conflict it is (loud, safe).
    #[test]
    fn a_landed_series_is_skipped_only_while_main_holds_its_final_state() {
        let repo = prefix_repo("boss-cli-freshness-landed-prefix-series");
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&repo.join(rel), body);
        w("base.rs", "base\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "base B"]);
        let base = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "-b", "car/first"]);
        w("first.rs", "fn first() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "first car: add first.rs"]);
        let f1 = sha_of(&repo, "HEAD");
        w("first.rs", "fn first() -> u8 {\n    1\n}\n");
        w("first_test.rs", "fn first_is_one() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "first car: first returns one"]);
        let f2 = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "-b", "car/second"]);
        w("second.rs", "fn second() {}\n");
        Forge::git(&repo, &["add", "."]);
        Forge::git(&repo, &["commit", "-qm", "second car: second.rs"]);
        let s1 = sha_of(&repo, "HEAD");
        Forge::git(&repo, &["checkout", "-q", "main"]);
        Forge::git(&repo, &["merge", "-q", "--squash", "car/first"]);
        Forge::git(&repo, &["commit", "-qm", "train: first car lands"]);
        let squash = sha_of(&repo, "main");
        let git = prefix_git(&repo);
        let commits = [f1.as_str(), f2.as_str(), s1.as_str()];
        assert_eq!(
            landed_prefix(&git, &squash, &base, &commits).expect("judged"),
            2,
            "the two-commit series is on main as one squash"
        );
        // A later train rewrites a file of the series: the blobs differ.
        w("first.rs", "fn first() -> u8 {\n    2\n}\n");
        Forge::git(&repo, &["commit", "-qam", "train: first returns two"]);
        let touched = sha_of(&repo, "main");
        assert_eq!(
            landed_prefix(&git, &touched, &base, &commits).expect("judged"),
            0,
            "main moved a predecessor file after the squash: not landed, the conflict stays loud"
        );
        // The squash reverted: main holds none of it.
        Forge::git(&repo, &["reset", "-q", "--hard", &squash]);
        Forge::git(&repo, &["revert", "--no-edit", "HEAD"]);
        let reverted = sha_of(&repo, "main");
        assert_eq!(
            landed_prefix(&git, &reverted, &base, &commits).expect("judged"),
            0,
            "a reverted predecessor is not landed"
        );
    }
}
