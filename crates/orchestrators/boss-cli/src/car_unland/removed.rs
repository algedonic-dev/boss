//! `boss car unland <car> --merge-ref <sha> --removed-by <car|sha>` — the
//! THIRD reading: close a landed car whose code a LATER landed change
//! removed from main, through ship-a-change's `superseded` terminal
//! (backlog 0029b5a6, class A).
//!
//! WHY. Measured 2026-11-21 on origin/main 78692a3c5: sixteen landed cars
//! stood at `proven`, each probe answering exit 1 "<file> is not on main",
//! because train #1638 (car e454e4f4, 7381cde96) and train #1681 (car
//! dc7a2a00, f1d626166) deleted their code after they landed. The only
//! door that admitted them was `boss prove --disproved`, whose terminal
//! records "its claim was measured false" — a different fact. A revert
//! (`--reverted-by`) and a later deletion are the same fact about main,
//! so the verb is the same; the terminal is not, because a deletion is a
//! deliberate retirement and nothing rides again.
//!
//! THE READING IS THE VERB'S OWN, path by path over the car's OWN paths
//! (`own_paths`, the same reading the revert uses): main carries the
//! merge (else it is the lost-merge reading), the removal is on main and
//! descends from the merge, and for each path git says what the CAR did
//! to it and whether the removal DELETED it (`--find-renames`, so a move
//! is not a deletion), main still carries it (`git ls-tree`), or neither.
//!
//! ONLY WHAT THIS REMOVAL DELETED IS LOST (review of car aac39bf2, run
//! ba553e1f, B1/B2). It refuses: a removal that deleted none of the car's
//! paths; one that MOVED them (the code stands at the destination); any
//! own path main lacks that this removal did not delete (another change's
//! work, named by the commit that deleted it — a supersession names one
//! cause); and a car whose standing paths — those main carries, and those
//! the car itself deleted, which main still lacks — are at least as many
//! as the removal deleted (a tie is not "removed"). Measured, not feared:
//! car 1941c752's probe reads "hud.ts is not on main", and the same
//! removal deleted 5 of its 31 paths while human-needs.ts, human_only.rs
//! and 24 more still carry its work — its proof is owed against what
//! remains (`boss prove --record-probe`), and superseding it would hide
//! that. Without a READABLE boarded head it refuses outright (N1): the
//! merge's whole diff would credit the removal with another car's paths.
//! The evidence names every path and how it reads.

use std::path::Path;

use anyhow::{Result, anyhow, bail};
use boss_jobs::car_supersede::{
    REMOVED_BY, REMOVED_BY_CAR, Removal, SUPERSEDED_SLUG, supersede_writes,
};
use boss_jobs::car_unland::{removal_car_merge, same_commit, unlandable};
use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{
    commit_or_fetch, git_ok, id_of, is_ancestor, own_paths, read_main, resolve_cause, s12, short,
};
use crate::car_retire::{Door, apply_via, read_via};

/// What git read about a REMOVAL of one car's code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemovalReading {
    /// Forge main the reading was judged against.
    pub main: String,
    /// The car's merge, full sha.
    pub merge: String,
    /// The removing commit, full sha.
    pub removal: String,
    /// `git merge-base --is-ancestor <removal> <main>` exited 0.
    pub on_main: bool,
    /// `git merge-base --is-ancestor <merge> <removal>` exited 0, and the
    /// removal is not the merge itself.
    pub descends: bool,
    /// Where the car's own paths came from.
    pub paths_from: String,
    /// The car's own paths were scoped by its READABLE boarded head. Not
    /// scoped, the merge's whole diff is asked, and another car's paths
    /// the removal deleted would fill `removed` (review N1) — refused.
    pub scoped: bool,
    /// The car's own paths.
    pub paths: Vec<String>,
    /// The car's paths it added or changed that the removal DELETED (a
    /// pure deletion — `--find-renames`, so a move is not one), which
    /// main does not carry. The only paths counted lost.
    pub removed: Vec<String>,
    /// `(path, destination)`: the car's paths the removal MOVED — its
    /// code still stands on main, at the destination (review B2).
    pub moved: Vec<(String, String)>,
    /// `(path, the commit that deleted it on main, or "")`: the car's
    /// paths main does not carry that the removal did NOT delete. Not
    /// this removal's work, so never credited to it (review B1a).
    pub gone: Vec<(String, String)>,
    /// The car's paths main still carries — its change to them stands.
    pub kept: Vec<String>,
    /// The paths the car DELETED, which main still lacks: its change to
    /// them stands too, so they count with `kept` (review B1b).
    pub deletions_stand: Vec<String>,
}

impl RemovalReading {
    /// Why this is not a removal of the car's code, or `None` when it is.
    pub(crate) fn refusal(&self) -> Option<String> {
        let (r, m, main) = (s12(&self.removal), s12(&self.merge), s12(&self.main));
        if !self.on_main {
            return Some(format!(
                "the removal {r} is not an ancestor of forge main {main} (git merge-base \
                 --is-ancestor exited 1): main does not carry it"
            ));
        }
        if !self.descends {
            return Some(format!(
                "the removal {r} does not descend from the merge {m} (git merge-base \
                 --is-ancestor {m} {r} exited 1, or it is the merge itself): it cannot have \
                 removed what the merge added"
            ));
        }
        if !self.scoped {
            return Some(format!(
                "the car's own paths are not scoped by a readable boarded head ({}): the \
                 merge's whole diff would credit this removal with another car's paths",
                self.paths_from
            ));
        }
        if self.paths.is_empty() {
            return Some(format!(
                "the merge {m} changed none of the car's own paths ({}), so nothing says \
                 what a removal of it must delete",
                self.paths_from
            ));
        }
        if !self.moved.is_empty() {
            return Some(format!(
                "the removal {r} MOVED the car's code rather than removing it — main still \
                 carries it at {}",
                self.moved
                    .iter()
                    .map(|(p, to)| format!("{p} -> {to}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if self.removed.is_empty() {
            return Some(format!(
                "the removal {r} deleted none of the car's {} own paths (git diff \
                 --find-renames --diff-filter=DR {r}^1 {r}) — name the commit that removed them",
                self.paths.len()
            ));
        }
        if !self.gone.is_empty() {
            return Some(format!(
                "main lacks {} of the car's paths that the removal {r} did not delete — they \
                 are not its work, and a supersession names one cause: {}",
                self.gone.len(),
                self.gone
                    .iter()
                    .map(|(p, how)| format!("{p} ({how})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let standing: Vec<&str> = self
            .kept
            .iter()
            .chain(&self.deletions_stand)
            .map(String::as_str)
            .collect();
        if standing.len() >= self.removed.len() {
            return Some(format!(
                "main still carries {} of the car's {} own paths and the removal {r} deleted \
                 only {} — its code is not mostly gone, so its proof is owed against what \
                 remains (`boss prove <car> --record-probe --probe '<text>' --expect '<string>' \
                 --verified '<meaning>'`), not superseded. Main still carries \
                 the car's change to: {}",
                standing.len(),
                self.paths.len(),
                self.removed.len(),
                standing.join(", ")
            ));
        }
        None
    }

    /// The reading as the record states it.
    pub(crate) fn evidence(&self) -> String {
        let r = s12(&self.removal);
        let each = self
            .removed
            .iter()
            .map(|p| format!("{p} (deleted by {r})"))
            .chain(
                self.moved
                    .iter()
                    .map(|(p, to)| format!("{p} (moved by {r} to {to})")),
            )
            .chain(self.gone.iter().map(|(p, how)| format!("{p} ({how})")))
            .chain(
                self.kept
                    .iter()
                    .map(|p| format!("{p} (main still carries it)")),
            )
            .chain(
                self.deletions_stand
                    .iter()
                    .map(|p| format!("{p} (the car deleted it; main still lacks it)")),
            )
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "git merge-base --is-ancestor {} {} exited {}; git merge-base --is-ancestor {} {} \
             exited {}; the car's own paths ({}, from {}): {each}",
            self.removal,
            self.main,
            if self.on_main { 0 } else { 1 },
            self.merge,
            self.removal,
            if self.descends { 0 } else { 1 },
            self.paths.len(),
            self.paths_from,
        )
    }
}

/// Read whether `removal` removed the code of the car that landed as
/// `merge`, against forge main `main` (a full sha, read by `read_main`).
/// `Err` is a git failure only — every judgement is a field.
pub(crate) fn read_removal(
    repo: &Path,
    main: &str,
    merge: &str,
    removal: &str,
    boarded: Option<&str>,
) -> Result<RemovalReading, String> {
    let merge = commit_or_fetch(repo, merge)?;
    let removal = commit_or_fetch(repo, removal)?;
    let on_main = is_ancestor(repo, &removal, main)?;
    let descends = removal != merge && is_ancestor(repo, &merge, &removal)?;
    let (paths, paths_from) = own_paths(repo, &merge, boarded)?;
    let scoped = boarded
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .is_some_and(|b| commit_or_fetch(repo, b).is_ok());
    // What the CAR did to each own path: a path it deleted stands while
    // main lacks it (review B1b). Renames off, as the own paths are read.
    let before = format!("{merge}^1");
    let car_deleted: Vec<String> = name_status(
        repo,
        &[
            "diff",
            "--no-renames",
            "--name-status",
            "--diff-filter=D",
            &before,
            &merge,
        ],
    )?
    .into_iter()
    .map(|(_, p, _)| p)
    .collect();
    // Asked only of a removal that descends from the merge: one that does
    // not is refused on that alone, and may be a root commit with no `^1`
    // to diff against — a git error where a refusal is owed. Renames ON
    // (review B2): a file the removal moved is not a file it deleted.
    let changes = if descends {
        name_status(
            repo,
            &[
                "diff",
                "--find-renames",
                "--name-status",
                "--diff-filter=DR",
                &format!("{removal}^1"),
                &removal,
            ],
        )?
    } else {
        Vec::new()
    };
    let carried: Vec<String> = if paths.is_empty() {
        Vec::new()
    } else {
        let mut args = vec!["ls-tree", "-r", "--name-only", main, "--"];
        args.extend(paths.iter().map(String::as_str));
        git_ok(repo, &args)?.lines().map(str::to_string).collect()
    };
    let mut r = RemovalReading {
        main: main.to_string(),
        merge,
        removal,
        on_main,
        descends,
        paths_from,
        scoped,
        paths: Vec::new(),
        removed: Vec::new(),
        moved: Vec::new(),
        gone: Vec::new(),
        kept: Vec::new(),
        deletions_stand: Vec::new(),
    };
    for p in &paths {
        let on_main = carried.contains(p);
        let by_removal = changes.iter().find(|(_, from, _)| from == p);
        if car_deleted.contains(p) {
            if on_main {
                r.gone.push((
                    p.clone(),
                    "the car deleted it; main carries it again".into(),
                ));
            } else {
                r.deletions_stand.push(p.clone());
            }
        } else if on_main {
            r.kept.push(p.clone());
        } else if let Some((_, _, Some(to))) = by_removal {
            r.moved.push((p.clone(), to.clone()));
        } else if by_removal.is_some() {
            r.removed.push(p.clone());
        } else {
            let how = git_ok(
                repo,
                &["log", "-1", "--format=%H", "--diff-filter=D", main, "--", p],
            )?;
            r.gone.push((
                p.clone(),
                if how.is_empty() {
                    "not on main; no deletion of it found".to_string()
                } else {
                    format!("not on main; deleted in {}", s12(&how))
                },
            ));
        }
    }
    r.paths = paths;
    Ok(r)
}

/// A `git diff --name-status` read, the whole argv given by the caller
/// (so each call names its rename choice where the
/// a-name-only-diff-lists-the-old-path lint reads it), as `(status,
/// path, destination)` — the destination only for a rename
/// (`R<score>\t<from>\t<to>`).
fn name_status(
    repo: &Path,
    argv: &[&str],
) -> Result<Vec<(String, String, Option<String>)>, String> {
    Ok(git_ok(repo, argv)?
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let status = f.next()?.trim().to_string();
            let path = f.next()?.to_string();
            Some((status, path, f.next().map(str::to_string)))
        })
        .collect())
}

/// What a supersession left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Superseded {
    /// The commit that removed its code.
    pub removed_by: String,
    /// The reading it closed on (None when a pass before this one had
    /// already closed it).
    pub evidence: Option<String>,
}

/// THE WRITER: close `car_id`, landed as `merge`, whose code the removal
/// `removed_by` (its car, or its sha) deleted from forge main, read from
/// the clone at `repo`. Every reading is the verb's own and each failure
/// is a refusal before anything is written. No successor is opened or
/// linked and the landing note is not corrected — it still says what
/// happened. Idempotent: a car already closed through `superseded`
/// answers with the removal it names.
pub(crate) async fn supersede_removed(
    door: &dyn Door,
    repo: &Path,
    car_id: &str,
    merge: &str,
    removed_by: &str,
    dry_run: bool,
    now: DateTime<Utc>,
) -> Result<Superseded> {
    let car_json = read_via(door, car_id).await?;
    let id = id_of(&car_json)?;
    let md = |k: &str| {
        car_json
            .pointer(&format!("/metadata/{k}"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    if md("outcome").as_deref() == Some(SUPERSEDED_SLUG) {
        // A re-run answers with the recorded cause only when it names the
        // same merge and the same removal — by its sha or its car (review
        // N5). A different one is refused, never agreed with.
        let recorded = md(REMOVED_BY).unwrap_or_else(|| "?".into());
        let given = removed_by.trim();
        let same_merge = md("merge_ref").is_some_and(|m| same_commit(&m, merge));
        let same_cause = same_commit(&recorded, given)
            || md(REMOVED_BY_CAR).is_some_and(|c| given.len() >= 8 && c.starts_with(given));
        if !(same_merge && same_cause) {
            bail!(
                "REFUSED — car {} is already superseded: merged as {}, its code removed by {} \
                 (car {}) — not by `{given}` for merge `{}`",
                short(&id),
                md("merge_ref").unwrap_or_else(|| "?".into()),
                s12(&recorded),
                md(REMOVED_BY_CAR).as_deref().map_or("none named", short),
                merge.trim()
            );
        }
        return Ok(Superseded {
            removed_by: recorded,
            evidence: None,
        });
    }
    // Admitted BEFORE git is asked anything: landed, this merge, and the
    // terminal on its pinned version.
    unlandable(&car_json, merge).map_err(|e| anyhow!("REFUSED — {e}"))?;
    let admit = Removal {
        merge_ref: merge.to_string(),
        removed_by: "-".into(),
        removed_by_car: None,
        evidence: "-".into(),
        completed_at: String::new(),
    };
    supersede_writes(&car_json, &admit).map_err(|e| anyhow!("REFUSED — {e}"))?;

    let main = read_main(repo, merge, now)
        .map_err(|e| anyhow!("REFUSED — could not read whether main carries {merge}: {e}"))?;
    if !main.carries {
        bail!(
            "REFUSED — forge main {} does not carry {} (git merge-base --is-ancestor exited 1): \
             main LOST this merge rather than a later change removing its code — run boss car \
             unland without --removed-by, which reads that and opens the successor",
            short(&main.main),
            short(&main.merge)
        );
    }
    let (removal, removal_car) =
        resolve_cause(door, repo, removed_by, "removal", removal_car_merge).await?;
    let boarded = crate::train::boarded_head(&car_json);
    let reading = read_removal(repo, &main.main, &main.merge, &removal, boarded)
        .map_err(|e| anyhow!("REFUSED — could not read the removal {removal}: {e}"))?;
    if let Some(why) = reading.refusal() {
        bail!("REFUSED — {why}");
    }
    let named = removal_car
        .as_deref()
        .map(|c| format!(" (car {}'s merge_ref)", short(c)))
        .unwrap_or_default();
    let evidence = format!(
        "{}; then {}{named} removed its code from main: {}",
        main.evidence(),
        reading.removal,
        reading.evidence()
    );
    if dry_run {
        println!(
            "  DRY — {}{named} removed {} of car {}'s {} own paths: would close it through \
             `{SUPERSEDED_SLUG}`",
            s12(&reading.removal),
            reading.removed.len(),
            short(&id),
            reading.paths.len()
        );
        return Ok(Superseded {
            removed_by: reading.removal,
            evidence: Some(evidence),
        });
    }

    let recorded = md("merge_ref").unwrap_or_else(|| merge.to_string());
    let current = read_via(door, &id).await?;
    let writes = supersede_writes(
        &current,
        &Removal {
            merge_ref: recorded,
            removed_by: reading.removal.clone(),
            removed_by_car: removal_car,
            evidence: evidence.clone(),
            completed_at: main.read_at.clone(),
        },
    )
    .map_err(|e| anyhow!("REFUSED — {e}"))?;
    apply_via(
        door,
        &id,
        &current,
        &writes,
        SUPERSEDED_SLUG,
        "boss car unland --removed-by",
    )
    .await?;
    Ok(Superseded {
        removed_by: reading.removal,
        evidence: Some(evidence),
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{admin_caller, close_as, git_in, landed, now, serve};
    use super::*;
    use boss_jobs::car;

    /// How much of the car the fixture's removal deletes.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Remove {
        /// Both files the car added (`belt.ts`, `hud.ts`) and its import
        /// line in `MapPage.svelte` — ca4ed657's shape under train #1638.
        Both,
        /// Only `hud.ts`: `belt.ts` and the import still stand —
        /// 1941c752's shape, a car whose code mostly stands.
        OnlyHud,
    }

    /// A forge whose main carries a car's merge AND a later train that
    /// removed its code — class A of backlog 0029b5a6. The merge squashes
    /// TWO cars: ours (new `belt.ts` and `hud.ts`, an import line in
    /// `MapPage.svelte`, boarded from `fix/car`) and another car's
    /// `d.txt`, which no removal touches. A train between them changes
    /// nothing of ours; a side branch deletes `belt.ts` where main never
    /// took it.
    struct Removed {
        clone: std::path::PathBuf,
        base: String,
        merge: String,
        boarded: String,
        between: String,
        removal: String,
        side: String,
    }

    fn forge_that_removed_a_cars_code(tag: &str, remove: Remove) -> Removed {
        let root = boss_testing::scratch::scratch_dir(tag);
        let (forge, work, clone) = (
            root.join("forge.git"),
            root.join("work"),
            root.join("clone"),
        );
        std::fs::create_dir_all(&forge).unwrap();
        git_in(&forge, &["init", "-q", "--bare", "-b", "main"]);
        std::fs::create_dir_all(&work).unwrap();
        git_in(&work, &["init", "-q", "-b", "main"]);
        let write = |p: &str, s: &str| boss_testing::scratch::write_file(&work.join(p), s);
        write("MapPage.svelte", "<script>\n</script>\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-qm", "the 14:00 train"]);
        let base = git_in(&work, &["rev-parse", "HEAD"]);
        git_in(&work, &["checkout", "-qb", "fix/car"]);
        write(
            "MapPage.svelte",
            "<script>\nimport EstateBand from './EstateBand.svelte';\n</script>\n",
        );
        write("belt.ts", "export const belt = 1;\n");
        write("hud.ts", "export const hud = 1;\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-qm", "console6 independent reads"]);
        let boarded = git_in(&work, &["rev-parse", "HEAD"]);
        git_in(&work, &["checkout", "-q", "main"]);
        git_in(
            &work,
            &[
                "checkout",
                "fix/car",
                "--",
                "MapPage.svelte",
                "belt.ts",
                "hud.ts",
            ],
        );
        write("d.txt", "another car's file\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-qm", "train 15:00 (#1600)"]);
        let merge = git_in(&work, &["rev-parse", "HEAD"]);
        write("e.txt", "a train between\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-qm", "train 16:00 (#1610)"]);
        let between = git_in(&work, &["rev-parse", "HEAD"]);
        git_in(&work, &["checkout", "-qb", "side"]);
        git_in(&work, &["rm", "-q", "belt.ts"]);
        git_in(&work, &["commit", "-qm", "a removal main never took"]);
        let side = git_in(&work, &["rev-parse", "HEAD"]);
        git_in(&work, &["checkout", "-q", "main"]);
        git_in(&work, &["rm", "-q", "hud.ts"]);
        if remove == Remove::Both {
            git_in(&work, &["rm", "-q", "belt.ts"]);
            write("MapPage.svelte", "<script>\n</script>\n");
        }
        git_in(
            &work,
            &[
                "commit",
                "-qam",
                "train 09:00 (#1638): retire the transit map",
            ],
        );
        let removal = git_in(&work, &["rev-parse", "HEAD"]);
        write("f.txt", "a later train\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-qm", "train 10:00 (#1640)"]);
        git_in(&work, &["remote", "add", "origin", forge.to_str().unwrap()]);
        git_in(&work, &["push", "-q", "origin", "main", "fix/car", "side"]);
        std::fs::create_dir_all(&clone).unwrap();
        git_in(&clone, &["clone", "-q", forge.to_str().unwrap(), "."]);
        Removed {
            clone,
            base,
            merge,
            boarded,
            between,
            removal,
            side,
        }
    }

    fn forge_main(fx: &Removed) -> String {
        git_in(&fx.clone, &["rev-parse", "origin/main"])
    }

    /// One change to the work tree, in a commit a [`shaped`] forge makes.
    #[derive(Clone, Copy)]
    enum Op {
        Write(&'static str, &'static str),
        Rm(&'static str),
        Mv(&'static str, &'static str),
    }

    /// The shapes review B1/B2 probed (car aac39bf2, run ba553e1f): main
    /// at `old.ts` and `keep.ts`; the car's ops on `fix/car`, squashed
    /// onto main as its merge; then `between` (another change, when it
    /// has ops), then `removal`, then a later train. Returns (clone,
    /// main, merge, boarded, removal).
    fn shaped(
        tag: &str,
        car: &[Op],
        between: &[Op],
        removal: &[Op],
    ) -> (std::path::PathBuf, String, String, String, String) {
        let root = boss_testing::scratch::scratch_dir(tag);
        let (forge, work, clone) = (
            root.join("forge.git"),
            root.join("work"),
            root.join("clone"),
        );
        std::fs::create_dir_all(&forge).unwrap();
        git_in(&forge, &["init", "-q", "--bare", "-b", "main"]);
        std::fs::create_dir_all(&work).unwrap();
        git_in(&work, &["init", "-q", "-b", "main"]);
        let apply = |ops: &[Op], msg: &str| {
            for op in ops {
                match *op {
                    Op::Write(p, s) => {
                        boss_testing::scratch::write_file(&work.join(p), s);
                        git_in(&work, &["add", p]);
                    }
                    Op::Rm(p) => {
                        git_in(&work, &["rm", "-q", p]);
                    }
                    Op::Mv(a, b) => {
                        std::fs::create_dir_all(work.join(b).parent().unwrap()).unwrap();
                        git_in(&work, &["mv", a, b]);
                    }
                }
            }
            git_in(&work, &["commit", "-qm", msg]);
            git_in(&work, &["rev-parse", "HEAD"])
        };
        apply(
            &[
                Op::Write("old.ts", "export const old = 1;\n"),
                Op::Write("keep.ts", "export const keep = 1;\n"),
            ],
            "the 14:00 train",
        );
        git_in(&work, &["checkout", "-qb", "fix/car"]);
        let boarded = apply(car, "the car");
        git_in(&work, &["checkout", "-q", "main"]);
        git_in(&work, &["merge", "-q", "--squash", "fix/car"]);
        git_in(&work, &["commit", "-qm", "train 15:00 (#1600)"]);
        let merge = git_in(&work, &["rev-parse", "HEAD"]);
        if !between.is_empty() {
            apply(between, "train 16:00 (#1610)");
        }
        let removal = apply(removal, "train 09:00 (#1638)");
        apply(&[Op::Write("f.txt", "later\n")], "train 10:00 (#1640)");
        git_in(&work, &["remote", "add", "origin", forge.to_str().unwrap()]);
        git_in(&work, &["push", "-q", "origin", "main", "fix/car"]);
        std::fs::create_dir_all(&clone).unwrap();
        git_in(&clone, &["clone", "-q", forge.to_str().unwrap(), "."]);
        let main = git_in(&clone, &["rev-parse", "origin/main"]);
        (clone, main, merge, boarded, removal)
    }

    fn read_shaped(tag: &str, car: &[Op], between: &[Op], removal: &[Op]) -> RemovalReading {
        let (clone, main, merge, boarded, removal) = shaped(tag, car, between, removal);
        read_removal(&clone, &main, &merge, &removal, Some(&boarded)).unwrap()
    }

    /// REVIEW B1(b): a path the CAR deleted is the car's change STANDING
    /// while main lacks it — kept, never lost. Probe
    /// `review_probe_a_path_the_car_deleted_counts_as_lost`: the car
    /// deletes old.ts, adds a.ts and b.ts, edits keep.ts; the removal
    /// deletes only b.ts. One lost against three standing is refused.
    #[test]
    fn a_path_the_car_deleted_stands_and_is_not_counted_lost() {
        let r = read_shaped(
            "unland-removed-car-deleted",
            &[
                Op::Rm("old.ts"),
                Op::Write("a.ts", "a\n"),
                Op::Write("b.ts", "b\n"),
                Op::Write("keep.ts", "export const keep = 2;\n"),
            ],
            &[],
            &[Op::Rm("b.ts")],
        );
        assert!(r.gone.is_empty(), "{r:?}");
        assert_eq!(r.removed, vec!["b.ts".to_string()]);
        let e = r.refusal().expect("three of four stand");
        assert!(e.contains("old.ts"), "the car's deletion stands: {e}");
        assert!(e.contains("main still carries"), "{e}");
    }

    /// REVIEW B1: a TIE is refused — a car half on main is not "removed".
    #[test]
    fn a_car_half_on_main_is_refused() {
        let r = read_shaped(
            "unland-removed-tie",
            &[Op::Write("a.ts", "a\n"), Op::Write("b.ts", "b\n")],
            &[],
            &[Op::Rm("b.ts")],
        );
        let e = r.refusal().expect("one lost against one standing");
        assert!(e.contains("main still carries 1"), "{e}");
    }

    /// REVIEW B1(a): a path ANOTHER commit deleted is not this removal's
    /// work — refused naming the path and the commit that did delete it,
    /// never credited to the removal named (b1c5d377's shape).
    #[test]
    fn a_path_another_change_deleted_is_refused_naming_that_change() {
        let (clone, main, merge, boarded, removal) = shaped(
            "unland-removed-gone",
            &[
                Op::Write("a.ts", "a\n"),
                Op::Write("b.ts", "b\n"),
                Op::Write("c.ts", "c\n"),
            ],
            &[Op::Rm("a.ts")],
            &[Op::Rm("b.ts"), Op::Rm("c.ts")],
        );
        let between = git_in(&clone, &["rev-parse", "origin/main~2"]);
        let r = read_removal(&clone, &main, &merge, &removal, Some(&boarded)).unwrap();
        let gone: Vec<&str> = r.gone.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(gone, ["a.ts"]);
        let e = r.refusal().expect("a.ts was not this removal's");
        assert!(e.contains("a.ts"), "{e}");
        assert!(e.contains(&between[..12]), "names the deleting commit: {e}");
    }

    /// REVIEW B2: a MOVE is not a removal — the code still stands on main
    /// at its new path. Refused naming the destination.
    #[test]
    fn a_file_moved_is_not_a_file_removed() {
        let r = read_shaped(
            "unland-removed-moved",
            &[
                Op::Write("a.ts", "export const a = 'the car';\n"),
                Op::Write("b.ts", "export const b = 'the car';\n"),
            ],
            &[],
            &[Op::Mv("a.ts", "moved/a.ts"), Op::Mv("b.ts", "moved/b.ts")],
        );
        assert!(r.removed.is_empty(), "{r:?}");
        let e = r.refusal().expect("a move removes nothing");
        assert!(e.contains("moved/a.ts"), "{e}");
    }

    /// REVIEW N1: with no readable boarded head the merge's whole diff
    /// would let ANOTHER car's deleted paths fill `removed` — so the
    /// removal reading refuses rather than admit more.
    #[test]
    fn a_removal_reading_without_a_boarded_head_is_refused() {
        let fx = forge_that_removed_a_cars_code("unland-removed-unscoped", Remove::Both);
        let main = forge_main(&fx);
        let r = read_removal(&fx.clone, &main, &fx.merge, &fx.removal, None).unwrap();
        let e = r.refusal().expect("unscoped");
        assert!(e.contains("boarded head"), "{e}");
    }

    /// THE READING: the removal is on main, descends from the merge, and
    /// deleted both files the car added; the import line is gone but the
    /// FILE stands, so it reads as carried — and two lost to one kept is
    /// a removal of the car's code. The other car's `d.txt` is not asked.
    #[test]
    fn a_later_removal_of_the_cars_files_reads_as_a_removal() {
        let fx = forge_that_removed_a_cars_code("unland-removed-total", Remove::Both);
        let r = read_removal(
            &fx.clone,
            &forge_main(&fx),
            &fx.merge,
            &fx.removal[..12],
            Some(&fx.boarded),
        )
        .unwrap();
        assert_eq!(r.refusal(), None, "{r:?}");
        assert_eq!(r.removal, fx.removal);
        assert_eq!(r.removed, vec!["belt.ts".to_string(), "hud.ts".to_string()]);
        assert_eq!(r.kept, vec!["MapPage.svelte".to_string()]);
        assert!(r.gone.is_empty());
        let e = r.evidence();
        assert!(
            e.contains(&format!("belt.ts (deleted by {})", &fx.removal[..12])),
            "{e}"
        );
        assert!(e.contains("MapPage.svelte (main still carries it)"), "{e}");
        assert!(!e.contains("d.txt"), "another car's path is not ours: {e}");
    }

    /// 1941c752's shape: the removal deleted one of the car's files and
    /// main still carries two — refused, naming them and the door that
    /// fits (its probe is re-recorded against what remains).
    #[test]
    fn a_car_whose_code_mostly_stands_is_refused_naming_what_main_carries() {
        let fx = forge_that_removed_a_cars_code("unland-removed-partial", Remove::OnlyHud);
        let r = read_removal(
            &fx.clone,
            &forge_main(&fx),
            &fx.merge,
            &fx.removal,
            Some(&fx.boarded),
        )
        .unwrap();
        assert_eq!(r.removed, vec!["hud.ts".to_string()]);
        let e = r.refusal().unwrap();
        assert!(e.contains("main still carries 2 of the car's 3"), "{e}");
        assert!(e.contains("MapPage.svelte, belt.ts"), "{e}");
        assert!(e.contains("--record-probe"), "{e}");
    }

    /// A removal main does not carry, a commit before the merge, and a
    /// commit on main after the merge that deleted none of the car's
    /// paths — each refused, naming why.
    #[test]
    fn a_removal_off_main_before_the_merge_or_of_nothing_is_refused() {
        let fx = forge_that_removed_a_cars_code("unland-removed-where", Remove::Both);
        let main = forge_main(&fx);
        let read = |rev: &str| {
            read_removal(&fx.clone, &main, &fx.merge, rev, Some(&fx.boarded))
                .unwrap()
                .refusal()
                .unwrap()
        };
        assert!(read(&fx.side).contains("not an ancestor of forge main"));
        assert!(read(&fx.base).contains("does not descend from the merge"));
        assert!(read(&fx.merge).contains("does not descend from the merge"));
        let e = read(&fx.between);
        assert!(e.contains("deleted none of the car's 3 own paths"), "{e}");
    }

    /// The removing car, landed on the real router, and our landed car
    /// carrying its boarded head: (car, removing car).
    async fn removed_cars(door: &dyn Door, fx: &Removed) -> (String, String) {
        let id = landed(door, "fix/console6-independent-reads", &fx.merge).await;
        door.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{id}/metadata"),
            Some(serde_json::json!({"boarded_head": fx.boarded})),
        )
        .await
        .unwrap();
        let remover = landed(door, "feat/retire-the-transit-map", &fx.removal).await;
        close_as(door, &remover, "merged").await;
        (id, remover)
    }

    /// ca4ed657's repair, end to end on the real router and the real
    /// platform bundle: the car closes through `superseded` naming the
    /// removing commit and its car, `merged` stays "true", the landing
    /// note is left as it was, `proven` is skipped — and a re-run writes
    /// nothing and answers with the same removal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_car_whose_code_a_later_car_removed_closes_through_superseded() {
        let fx = forge_that_removed_a_cars_code("unland-removed-e2e", Remove::Both);
        let wire = crate::steps::Wire::at(serve().await, admin_caller()).unwrap();
        let (id, remover) = removed_cars(&wire, &fx).await;

        let done = supersede_removed(
            &wire,
            &fx.clone,
            &id,
            &fx.merge[..12],
            &remover[..8],
            false,
            now(),
        )
        .await
        .expect("superseded");
        assert_eq!(done.removed_by, fx.removal);

        let after = read_via(&wire, &id).await.unwrap();
        assert_eq!(after["status"], "closed", "{after:#}");
        assert_eq!(after["metadata"]["outcome"], "superseded");
        assert_eq!(after["metadata"]["merged"], "true", "it did land");
        assert_eq!(after["metadata"]["removed_by"], fx.removal.as_str());
        assert_eq!(after["metadata"]["removed_by_car"], remover.as_str());
        assert!(after["metadata"].get("disproved").is_none());
        assert!(after["metadata"].get("unlanded").is_none());
        let step = car::find_step(&after, "superseded", "").unwrap();
        assert_eq!(step["status"], "completed");
        assert_eq!(step["metadata"]["removed_by"], fx.removal.as_str());
        let evidence = step["metadata"]["evidence"].as_str().unwrap();
        for want in [
            "exited 0",
            &format!("car {}", &remover[..8]),
            "belt.ts (deleted by",
            "hud.ts (deleted by",
            "MapPage.svelte (main still carries it)",
        ] {
            assert!(evidence.contains(want), "{want:?} not in {evidence}");
        }
        assert_eq!(
            car::find_step(&after, "proven", "").unwrap()["status"],
            "skipped"
        );
        let review = car::find_step(&after, "review", "").unwrap();
        assert!(
            review
                .get("corrections")
                .is_none_or(|c| c.as_array().is_none_or(Vec::is_empty)),
            "the landing note is still true: {review:#}"
        );

        let again = supersede_removed(
            &wire,
            &fx.clone,
            &id,
            &fx.merge[..12],
            &remover[..8],
            false,
            now(),
        )
        .await
        .expect("a re-run answers");
        assert_eq!(again.removed_by, fx.removal);
        assert_eq!(again.evidence, None, "and no second reading");

        // REVIEW N5: a re-run naming ANOTHER cause is refused, not
        // answered with the recorded one as if it had agreed.
        let e = supersede_removed(
            &wire,
            &fx.clone,
            &id,
            &fx.merge[..12],
            &fx.between,
            false,
            now(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(e.contains("already superseded"), "{e}");
        assert!(e.contains(&fx.removal[..12]), "{e}");
    }

    /// Each refusal writes nothing: a car whose code mostly stands, a
    /// removal of nothing of the car — and a merge main LOST, which is
    /// the first reading's.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_removal_that_does_not_remove_the_car_is_refused_and_nothing_is_written() {
        let partial = forge_that_removed_a_cars_code("unland-removed-e2e-no", Remove::OnlyHud);
        let wire = crate::steps::Wire::at(serve().await, admin_caller()).unwrap();
        let (id, _remover) = removed_cars(&wire, &partial).await;
        for (removal, want) in [
            (&partial.removal, "main still carries 2"),
            (&partial.between, "deleted none"),
        ] {
            let e = supersede_removed(
                &wire,
                &partial.clone,
                &id,
                &partial.merge,
                removal,
                false,
                now(),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(e.contains(want), "{want:?} not in {e}");
            let car_now = read_via(&wire, &id).await.unwrap();
            assert_eq!(car_now["status"], "open", "{e}");
            assert!(car_now["metadata"].get("superseded").is_none(), "{e}");
            assert!(car_now["metadata"].get("removed_by").is_none(), "{e}");
        }

        let (clone, base, merge) =
            super::super::tests::forge_that_lost_a_merge("unland-removed-lost");
        git_in(
            &clone.parent().unwrap().join("work"),
            &[
                "push",
                "-q",
                "-f",
                "origin",
                &format!("{base}:refs/heads/main"),
            ],
        );
        let lost = landed(&wire, "fix/lost", &merge).await;
        let e = supersede_removed(&wire, &clone, &lost, &merge, &base, false, now())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("without --removed-by"), "{e}");
    }

    /// `--removed-by` stands alone: it parses beside `--merge-ref`, and
    /// clap refuses it beside either half of the revert reading.
    #[test]
    fn removed_by_does_not_ride_with_the_revert_reading() {
        use clap::Parser;
        let parse = |extra: &[&str]| {
            let mut argv = vec![
                "boss",
                "car",
                "unland",
                "ca4ed657",
                "--merge-ref",
                "53e7c26b0c51",
            ];
            argv.extend_from_slice(extra);
            crate::Cli::try_parse_from(argv)
        };
        assert!(parse(&["--removed-by", "e454e4f4"]).is_ok());
        assert!(parse(&["--removed-by", "e454e4f4", "--reverted-by", "6c272983"]).is_err());
        assert!(parse(&["--removed-by", "e454e4f4", "--superseded-by", "bfa6f7be"]).is_err());
    }
}
