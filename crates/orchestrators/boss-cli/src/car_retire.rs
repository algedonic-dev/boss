//! `boss car retire <car> --carried-by <landed car | merge sha>` and
//! `boss car retire <car> --superseded-by <car>` — close a car whose
//! work another car carries, on the evidence, through its terminal
//! (backlog 87f1c86a).
//!
//! WHY. On 2026-09-24 four parked cars were twins: car D's commit rode
//! inside car E, the two device-shop cars inside the refurb car — all
//! landed in train #634 — and an old car G was replaced by its rebuild.
//! They were held by hand so the conductor would stop leaving them
//! behind every train, and then nothing could close them: `boss car`
//! had `open` and `waits-on`, `boss merged` answered UNKNOWN, `boss
//! rerail` refuses a vanished branch. The dock read HELD 4 and the
//! garage stayed amber for as long as nobody closed them by hand.
//!
//! WHAT COUNTS AS CARRIED — MEASURED ON THOSE CARS, NOT ASSUMED. The
//! obvious proof is patch-id: a cherry-pick has a new sha and the same
//! patch-id. It proved ONE of the four twin commits. The other three
//! were replayed with a conflict resolved — car D's `MapPage.svelte`
//! against car E's, the device-shop engine's
//! `tenant-vocabulary.baseline` counts against the refurb car's — so
//! their patches differ in exactly one file each, and a patch-id-only
//! verb would have refused every car it was built for. What a replay
//! keeps is the AUTHORED commit: author, author time to the second, and
//! subject all survive `cherry-pick` and `rebase`. So a commit is
//! carried when the carrier holds its patch-id (identical), or holds
//! the same authored commit (a replay) — and a replay is accepted only
//! when the operator says `--accept-replay`, after the verb has named
//! each file whose patch differs. The machine can prove identity; that
//! a resolution kept the work is a judgement, and it goes on the record
//! as one. A commit matching neither is refused by name.
//!
//! UNLESS THE WHOLE TREE PROVES IT (backlog 2b198cac). A carrier built on
//! top of the car and squashed holds the car's diff inside a commit of
//! its own, so no commit of the car can match — car 8df80582 was refused
//! NOT CARRIED on 2026-09-25 with every line it added on main. For a
//! commit nothing matches, the verb merges the car's head into main
//! (`git merge-tree --write-tree`): when that writes main's own tree, the
//! car's net work is on main and the machine says so. When it does not,
//! the conflicting and differing files are named and only
//! `--accept-net-diff` retires the car, recorded as a judgement.
//!
//! THE CARRIER MUST HAVE LANDED, OBSERVED. A branch resolves to its
//! landed car; a merge sha to the landed cars that record it as their
//! `merge_ref`. Either way the merge is checked to be an ancestor of
//! the forge's main, and the carrier's commits are read from the head
//! it BOARDED — the exact tree the train carried.
//!
//! SUPERSEDED is a different fact and a different terminal: the car's
//! own work never landed, another car replaced it. That is `abandoned`,
//! with the successor named — and the successor must exist, be live or
//! landed, and name the same item. Only `--other-item-why` admits one
//! naming ANOTHER item, recorded with who judged it; the car then names
//! that item, and the twin's own item is annotated with where its work
//! went, never closed by this verb (backlog a7d03f4a).
//!
//! The writes themselves are `boss_jobs::car_retire::retire_writes`,
//! pinned against the real router in
//! `crates/core/boss-jobs/tests/ship_a_change_landed_twin.rs`.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use boss_jobs::car;
use boss_jobs::car_retire::{self, Retirement};
use serde_json::Value;

/// The car's head as this verb PROVED it carried, by the machine alone —
/// on the job, beside the marker. The conductor's retirement sweep
/// releases the branch at exactly this head and no other
/// (`train::retired_release`, backlog 652ae864); a retirement that
/// writes none keeps its branch.
pub(crate) const RETIRED_HEAD: &str = "retired_head";

/// One commit, as the judgement reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Commit {
    pub sha: String,
    /// `git patch-id --stable`; `None` for a commit with no diff.
    pub patch_id: Option<String>,
    /// `Name <email> <author epoch>` — what a replay keeps.
    pub authored: String,
    pub subject: String,
}

impl Commit {
    fn short(&self) -> &str {
        &self.sha[..8.min(self.sha.len())]
    }
}

/// How one of the car's commits is carried, or that it is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Carried {
    /// The carrier holds the same patch.
    Identical { twin: Commit, carrier: String },
    /// The carrier holds the same AUTHORED commit with a different
    /// patch — a replay that resolved a conflict. `differing` is filled
    /// by the caller (it needs git) before [`verdict`] reads it.
    Replayed {
        twin: Commit,
        carrier: String,
        differing: Vec<String>,
    },
    /// No carrier commit holds it, but merging the car's head into main
    /// writes main's OWN tree: the car's net work is on main, in whatever
    /// commit carried it. Proven by the machine (backlog 2b198cac).
    InMainTree { twin: Commit, tree: String },
    /// No carrier commit holds it, and merging the car's head into main
    /// does NOT write main's tree — `files` name where it conflicts or
    /// differs. Accepted only with `--accept-net-diff`.
    NetDiffers { twin: Commit, files: Vec<String> },
    /// Neither, and the whole tree was not read.
    Missing(Commit),
}

/// What merging the car's head into the forge's main writes — `git
/// merge-tree --write-tree main head` — against main's own tree. The
/// whole-tree reading (backlog 2b198cac).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WholeTree {
    pub main_tree: String,
    pub merged_tree: String,
    /// The paths merge-tree could not merge.
    pub conflicted: Vec<String>,
    /// The paths whose merged content is not main's.
    pub differing: Vec<String>,
}

impl WholeTree {
    /// Merging the car into main changes nothing: every file either the
    /// car left alone, or main already holds the car's change to it.
    pub(crate) fn on_main(&self) -> bool {
        self.conflicted.is_empty() && self.merged_tree == self.main_tree
    }

    /// Every path that stops the proof, a conflict marked as one.
    pub(crate) fn files(&self) -> Vec<String> {
        let all: BTreeSet<&String> = self.conflicted.iter().chain(&self.differing).collect();
        all.into_iter()
            .map(|f| {
                if self.conflicted.contains(f) {
                    format!("{f} (conflict)")
                } else {
                    f.clone()
                }
            })
            .collect()
    }
}

/// PURE: how each of `twin` is carried by `carrier`. Patch-id first —
/// the strong match — then the authored identity, then, for a commit
/// neither finds, the whole tree when it was read.
///
/// THE WHOLE-TREE ARM (backlog 2b198cac). A carrier built ON TOP of a car
/// and squashed carries the car's diff inside the carrier's own commit,
/// with its own patch and its own authorship, so no per-commit match can
/// exist — car 8df80582 sat on the dock as CONFLICTS WITH MAIN with its
/// every added line on main. What does prove it is main itself: when the
/// three-way merge of the car's head into main writes main's own tree,
/// the car holds nothing main lacks. A reverse-apply of the car's diff
/// was measured and REJECTED as the proof: main had moved around two of
/// the car's hunks, and `git apply --check -R` failed on work that was
/// there. When the merge is not main's tree, the machine cannot tell a
/// rewrap from an unlanded line, so it names the files and the operator
/// judges — the `--accept-replay` shape.
pub(crate) fn judge(
    twin: &[Commit],
    carrier: &[Commit],
    whole: Option<&WholeTree>,
) -> Vec<Carried> {
    twin.iter()
        .map(|t| {
            if let Some(c) = carrier
                .iter()
                .find(|c| t.patch_id.is_some() && c.patch_id == t.patch_id)
            {
                return Carried::Identical {
                    twin: t.clone(),
                    carrier: c.sha.clone(),
                };
            }
            match carrier
                .iter()
                .find(|c| c.authored == t.authored && c.subject == t.subject)
            {
                Some(c) => Carried::Replayed {
                    twin: t.clone(),
                    carrier: c.sha.clone(),
                    differing: Vec::new(),
                },
                None => match whole {
                    Some(w) if w.on_main() => Carried::InMainTree {
                        twin: t.clone(),
                        tree: w.main_tree.clone(),
                    },
                    Some(w) => Carried::NetDiffers {
                        twin: t.clone(),
                        files: w.files(),
                    },
                    None => Carried::Missing(t.clone()),
                },
            }
        })
        .collect()
}

/// PURE: accept the judgement, or refuse naming every commit that is
/// not carried — every replay, with the files whose patch differs,
/// unless the operator has accepted replays — and every commit whose
/// net work the whole tree could not prove, with the files, unless the
/// operator has accepted the net diff.
pub(crate) fn verdict(
    judged: &[Carried],
    accept_replay: bool,
    accept_net_diff: bool,
) -> Result<(), String> {
    if judged.is_empty() {
        return Err("the car has no commits to prove carried".into());
    }
    let missing: Vec<String> = judged
        .iter()
        .filter_map(|c| match c {
            Carried::Missing(t) => Some(format!("  {} {}", t.short(), t.subject)),
            _ => None,
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{} of the car's {} commit(s) are NOT carried — neither their patch nor the same \
             authored commit is in the carrier:\n{}\nRetiring it would close a car whose work \
             is not on main.",
            missing.len(),
            judged.len(),
            missing.join("\n")
        ));
    }
    let replays: Vec<String> = judged
        .iter()
        .filter_map(|c| match c {
            Carried::Replayed {
                twin,
                carrier,
                differing,
            } => Some(format!(
                "  {} replayed as {} — patch differs in: {}",
                twin.short(),
                &carrier[..8.min(carrier.len())],
                if differing.is_empty() {
                    "(no single file; the whole-commit patch differs)".to_string()
                } else {
                    differing.join(", ")
                }
            )),
            _ => None,
        })
        .collect();
    if !replays.is_empty() && !accept_replay {
        return Err(format!(
            "every commit is carried, but {} as a REPLAY — the same authored commit with a \
             different patch, which is what a conflict resolved on replay looks like:\n{}\n\
             The machine can prove it is the same commit; whether the resolution kept the \
             work is yours to judge. Compare those files, then re-run with --accept-replay \
             and the acceptance is recorded with the evidence.",
            replays.len(),
            replays.join("\n")
        ));
    }
    let unproven: Vec<(String, &[String])> = judged
        .iter()
        .filter_map(|c| match c {
            Carried::NetDiffers { twin, files } => Some((
                format!("  {} {}", twin.short(), twin.subject),
                files.as_slice(),
            )),
            _ => None,
        })
        .collect();
    if let Some((_, files)) = unproven.first()
        && !accept_net_diff
    {
        let commits: Vec<&str> = unproven.iter().map(|(c, _)| c.as_str()).collect();
        return Err(format!(
            "{} of the car's {} commit(s) match no carrier commit, by patch or by authored \
             commit:\n{}\nand merging the car's head into main does NOT write main's own tree — \
             it {} in: {}\nThe machine cannot tell a line main rewrote from a line that never \
             landed. Compare those files against main; if the car's work is there, re-run \
             with --accept-net-diff and the acceptance is recorded with the evidence.",
            unproven.len(),
            judged.len(),
            commits.join("\n"),
            if files.iter().any(|f| f.ends_with("(conflict)")) {
                "conflicts or differs"
            } else {
                "differs"
            },
            if files.is_empty() {
                "(no file named)".to_string()
            } else {
                files.join(", ")
            }
        ));
    }
    Ok(())
}

/// PURE: did the MACHINE prove every commit carried, with no judgement
/// of the operator's in it? Identical by patch, or in main's own tree —
/// yes. A replay or a net diff, even accepted, is a judgement: the work
/// is on main in the operator's reading, and the branch is the only copy
/// of the car's own version of the files that differ, so its head is not
/// recorded and the branch is kept (backlog 652ae864).
pub(crate) fn machine_proven(judged: &[Carried]) -> bool {
    !judged.is_empty()
        && judged
            .iter()
            .all(|c| matches!(c, Carried::Identical { .. } | Carried::InMainTree { .. }))
}

/// PURE: the retirement's marker, carrying the head the machine proved
/// when it proved one.
pub(crate) fn with_retired_head(mut marker: Value, head: Option<&str>) -> Value {
    if let (Some(m), Some(h)) = (marker.as_object_mut(), head) {
        m.insert(RETIRED_HEAD.to_string(), Value::String(h.to_string()));
    }
    marker
}

/// PURE: one commit's match, as the evidence and the terminal print it.
/// `replay_by` and `net_by` are who accepted each judgement, kept apart
/// so one acceptance never reads as the other.
pub(crate) fn match_line(c: &Carried, replay_by: Option<&str>, net_by: Option<&str>) -> String {
    match c {
        Carried::Identical { twin, carrier } => format!(
            "{} = {} (patch-id {})",
            twin.short(),
            &carrier[..8.min(carrier.len())],
            twin.patch_id
                .as_deref()
                .map(|p| &p[..8.min(p.len())])
                .unwrap_or("?")
        ),
        Carried::Replayed {
            twin,
            carrier,
            differing,
        } => format!(
            "{} ~ {} (same authored commit, replayed; patch differs in {}{})",
            twin.short(),
            &carrier[..8.min(carrier.len())],
            if differing.is_empty() {
                "the whole commit".to_string()
            } else {
                differing.join(", ")
            },
            replay_by
                .map(|a| format!("; accepted by {a}"))
                .unwrap_or_default()
        ),
        Carried::InMainTree { twin, tree } => format!(
            "{} in main's tree {} (no carrier commit holds its patch; merging the car's head \
             into main writes main's own tree)",
            twin.short(),
            &tree[..8.min(tree.len())]
        ),
        Carried::NetDiffers { twin, files } => format!(
            "{} matches no carrier commit, and merging the car's head into main differs in {}{}",
            twin.short(),
            files.join(", "),
            net_by
                .map(|a| format!("; net work judged on main and accepted by {a}"))
                .unwrap_or_default()
        ),
        Carried::Missing(t) => format!("{} NOT CARRIED {}", t.short(), t.subject),
    }
}

/// PURE: the evidence the terminal records — the carrier, where it
/// landed, and every commit's match.
pub(crate) fn evidence(
    carrier: &str,
    judged: &[Carried],
    replay_by: Option<&str>,
    net_by: Option<&str>,
) -> String {
    let lines: Vec<String> = judged
        .iter()
        .map(|c| match_line(c, replay_by, net_by))
        .collect();
    format!(
        "{} commit(s) carried by {carrier}: {}",
        judged.len(),
        lines.join("; ")
    )
}

/// The head a car carries: the head it BOARDED (what the train took),
/// else the head its receipt vouches for.
pub(crate) fn carried_head(c: &Value) -> Option<String> {
    crate::train::boarded_head(c)
        .map(str::to_string)
        .or_else(|| receipt_head(c))
}

fn receipt_head(c: &Value) -> Option<String> {
    crate::receipt::select_receipt(c)?
        .get("head")?
        .as_str()
        .filter(|h| !h.is_empty())
        .map(str::to_string)
}

fn md<'a>(c: &'a Value, k: &str) -> Option<&'a str> {
    c.pointer(&format!("/metadata/{k}"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn short_id(c: &Value) -> &str {
    let id = c.get("id").and_then(Value::as_str).unwrap_or("?");
    &id[..8.min(id.len())]
}

/// PURE: the landed cars `given` names — the car that landed that
/// branch, or (when `given` resolved to the commit `sha`) every landed
/// car whose `merge_ref` is that commit. A car for the branch that has
/// NOT landed is refused by name: a carrier must be on main.
pub(crate) fn carriers<'a>(
    cars: &'a [Value],
    given: &str,
    sha: Option<&str>,
) -> Result<Vec<&'a Value>, String> {
    if let Some(landed) = car::landed_car_for(cars, given) {
        return Ok(vec![landed]);
    }
    if let Some(unlanded) = cars.iter().find(|c| md(c, "branch") == Some(given)) {
        return Err(format!(
            "car {} for {given} has not landed ({}) — a carrier must already be on main",
            short_id(unlanded),
            unlanded
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("?")
        ));
    }
    let Some(sha) = sha else {
        return Err(format!(
            "`{given}` is neither the branch of a landed car nor a commit this clone can \
             read — name the carrier's branch, or the merge sha of the train that landed it"
        ));
    };
    let by_ref: Vec<&Value> = cars
        .iter()
        .filter(|c| car::is_landed(c))
        .filter(|c| md(c, "merge_ref").is_some_and(|r| r.len() >= 7 && sha.starts_with(r)))
        .collect();
    if by_ref.is_empty() {
        return Err(format!(
            "no landed car records {} as its merge — a merge sha names its carriers through \
             their `merge_ref`",
            &sha[..12.min(sha.len())]
        ));
    }
    Ok(by_ref)
}

/// PURE: the car `given` names among every car, open and closed — by
/// branch the live car (the one `boss gate` and the auto-park handler
/// would call the branch's car), else the landed one, else by id.
pub(crate) fn select_successor(cars: &[Value], given: &str) -> Result<Value> {
    if let Some(c) = car::open_car_for(cars, given).or_else(|| car::landed_car_for(cars, given)) {
        return Ok(c.clone());
    }
    let id = crate::park::resolve_job_id(cars, given)?;
    cars.iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(id.as_str()))
        .cloned()
        .ok_or_else(|| anyhow!("no car is `{given}` — neither a live or landed branch nor an id"))
}

/// `--other-item-why`: the operator's recorded judgement that a successor
/// under a DIFFERENT item replaces the car, and who made it (backlog
/// a7d03f4a). The `--accept-replay` shape: the machine proves what it can
/// (another car, live or landed, naming an item) and the rest is a
/// judgement that goes on the record as one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OtherItem<'a> {
    pub why: &'a str,
    pub actor: &'a str,
}

/// The link a cross-item supersession leaves, on the car and on the
/// twin's own item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrossItem {
    pub twin_item: String,
    pub successor_item: String,
    pub why: String,
}

/// The car's metadata key naming the item its successor answers.
pub(crate) const SUPERSEDED_BY_ITEM: &str = "superseded_by_item";
/// The car's metadata key carrying the recorded why.
pub(crate) const SUPERSEDE_WHY: &str = "supersede_why";
/// The twin item's metadata key naming the successor car.
pub(crate) const SUPERSEDED_BY_CAR: &str = "superseded_by_car";

impl CrossItem {
    /// PURE: merged into the car's retirement marker, so the closed car
    /// says which item its work went to and why.
    pub(crate) fn car_marker(&self) -> Value {
        serde_json::json!({
            (SUPERSEDED_BY_ITEM): self.successor_item,
            (SUPERSEDE_WHY): self.why,
        })
    }

    /// PURE: the twin's backlog item and the merge-door body that tells
    /// its reader where its work went. It does NOT close the item — that
    /// is the item's own triage, on the evidence this leaves.
    pub(crate) fn item_annotation(&self, successor_car: &str) -> (String, Value) {
        (
            self.twin_item.clone(),
            serde_json::json!({
                (SUPERSEDED_BY_ITEM): self.successor_item,
                (SUPERSEDED_BY_CAR): successor_car,
            }),
        )
    }
}

/// The recorded relationship [`judge_successor`] validated: the evidence
/// sentence, and the cross-item link when the successor answers another item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Succession {
    pub evidence: String,
    pub cross: Option<CrossItem>,
}

/// PURE: validate the successor's recorded state and item relationship.
/// This does not compare source or prove that every behavior in `twin`
/// shipped; the caller's specific evidence must justify replacement.
/// The successor must be another car, live or landed (not itself spent),
/// naming the same item under either item key — or, ONLY with
/// `other_item` (a non-blank why), naming a different one. Every other
/// check holds either way.
///
/// WHY THE OPT-IN (backlog a7d03f4a). A later item can supersede the same
/// defect with a different implementation, so cross-item succession needs
/// an explicit reason. Shared files alone do not prove equivalent behavior
/// (backlog 1dee1804). As of 2026-11-24, b007e3e3's retirement record says
/// 8e841219 superseded its heartbeat defect, not that it carried b007e3e3's
/// distinct `previous_work_session` pickup and closed-display helpers.
/// That pickup is carried by 1dee1804's own car, not by 8e841219: the
/// prompt hook adopts an ended session's open continuation (lib.sh
/// `adopt_successor`, 2026-11-27); the closed-display helper is not. The
/// default stays a refusal — an unrelated car must not retire this one —
/// and the refusal names the door.
pub(crate) fn judge_successor(
    twin: &Value,
    successor: &Value,
    other_item: Option<OtherItem<'_>>,
) -> Result<Succession, String> {
    let other_item = match other_item {
        Some(o) if o.why.trim().is_empty() => {
            return Err(
                "--other-item-why is empty — a successor under another item is admitted on \
                 a recorded why, and a blank one records nothing"
                    .into(),
            );
        }
        o => o,
    };
    if twin.get("id") == successor.get("id") {
        return Err("a car cannot supersede itself".into());
    }
    let live = car::is_open(successor);
    let landed = car::is_landed(successor);
    if !live && !landed {
        return Err(format!(
            "car {} is closed ({}) without landing — a spent car replaces nothing",
            short_id(successor),
            md(successor, "outcome").unwrap_or("no outcome recorded")
        ));
    }
    fn item(c: &Value) -> Option<(&'static str, &str)> {
        md(c, car::BACKLOG_ITEM)
            .map(|i| (car::BACKLOG_ITEM, i))
            .or_else(|| md(c, car::PARTIAL_ITEM).map(|i| (car::PARTIAL_ITEM, i)))
    }
    let (Some((_, mine)), Some((key, theirs))) = (item(twin), item(successor)) else {
        return Err(format!(
            "car {} and car {} do not both name an item (backlog_item or partial_item), so \
             nothing on the record says the one replaces the other",
            short_id(twin),
            short_id(successor)
        ));
    };
    let state = if landed { "landed" } else { "live" };
    let s8 = |s: &str| s[..8.min(s.len())].to_string();
    match (mine == theirs, other_item) {
        (true, None) => Ok(Succession {
            evidence: format!(
                "replaced by car {} ({}, {state}), which names the same item {} as its {key}",
                short_id(successor),
                md(successor, "branch").unwrap_or("?"),
                s8(mine)
            ),
            cross: None,
        }),
        (true, Some(_)) => Err(format!(
            "car {} names the same item {} as car {} — --other-item-why would record a \
             cross-item link that is not one; drop it",
            short_id(successor),
            s8(mine),
            short_id(twin)
        )),
        (false, None) => Err(format!(
            "car {} answers item {} but car {} answers {} — a successor names the same item. \
             If its work reached main under the other item by design, say why with \
             --other-item-why '<text>' (or --other-item-why-file <PATH>): it is recorded \
             as your judgement",
            short_id(twin),
            s8(mine),
            short_id(successor),
            s8(theirs)
        )),
        (false, Some(o)) => {
            let why = o.why.trim();
            Ok(Succession {
                evidence: format!(
                    "replaced by car {} ({}, {state}) under ANOTHER item: this car answers \
                     item {} and the successor answers {} as its {key}. Judged the same work \
                     by {}: {why}",
                    short_id(successor),
                    md(successor, "branch").unwrap_or("?"),
                    s8(mine),
                    s8(theirs),
                    o.actor
                ),
                cross: Some(CrossItem {
                    twin_item: mine.to_string(),
                    successor_item: theirs.to_string(),
                    why: why.to_string(),
                }),
            })
        }
    }
}

/// What a rejection records, judged by [`judge_rejection`]: the review,
/// the decision and who answered it, the head the review judged, the
/// reason, and the evidence sentence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rejection {
    pub review: String,
    pub decision: String,
    pub decided_by: String,
    pub head: String,
    pub reason: String,
    pub evidence: String,
}

/// The item's metadata key naming the car withdrawn from it.
pub(crate) const ABANDONED_CAR: &str = "abandoned_car";

/// The `action` an approval carries when what it asks is to withdraw the
/// car its `source` names (review 4cfc2534 F1). Filed as `boss job file
/// --kind approval --decider <person> --source car:<car> --metadata <file>`
/// with this in the file beside `question`, `context_md` and `proposed`.
/// An approval that names no decider is refused at filing.
pub(crate) const WITHDRAW_ACTION: &str = "withdraw-car";

/// PURE: judge `--rejected-by-review` (backlog 058719b6). Both packets
/// are READ, not quoted.
///
/// THE REVIEW: `review` must be a run whose recorded review
/// ([`crate::review_verdict::REVIEW_KEY`], written by `boss review`)
/// judges THIS car `changes` — a release is no rejection — and still
/// stands on the car's review step
/// ([`boss_jobs::car_release::verdict_stands`]), at the head the car's
/// review hold reads now ([`boss_jobs::car_release::hold_sha`], which a
/// re-gate carries to the new head). A repaired car keeps its id while its
/// head moves, so a review of its old head is superseded (review 4cfc2534
/// F2). The plan binds the same head again at the write
/// ([`car_retire::retire_writes`]).
///
/// THE DECISION: an `approval` packet whose `action` is
/// [`WITHDRAW_ACTION`] and whose `source` is this car, closed `approved`,
/// its `decide` step completed `approved` by an actor that is neither
/// machinery, nor its own asker, nor anyone but the person the question
/// was put to when it was put to one. That actor is recorded as who
/// decided. Until this, any packet that existed passed — the first cut's
/// own fixture was an open backlog item — and the terminal said
/// "withdrawn on that decision" all the same (review 4cfc2534 F1).
///
/// The reason is bounded as a flag's why is
/// ([`boss_jobs::flags::MAX_WHY_BYTES`]): it is written onto the
/// terminal, the job and the item.
///
/// WHY. On 2026-12-13 review 1e70e4e6 found three blocking design flaws in
/// car 4efa1607, and the decision was to withdraw it. `boss car retire`
/// demanded a carrier or a successor, and `boss step complete --step
/// abandoned` was refused while the car stood at review, so the car stood
/// held at the dock with nowhere to go.
pub(crate) fn judge_rejection(
    car: &Value,
    review: &Value,
    decision: &Value,
    reason: &str,
) -> Result<Rejection, String> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(
            "--reason is empty — a withdrawal records why, and a blank one records \
             nothing"
                .into(),
        );
    }
    if reason.len() > boss_jobs::flags::MAX_WHY_BYTES {
        return Err(format!(
            "--reason is {} bytes; at most {} are recorded — it is written onto the \
             terminal, the car and its item. Name the review and decision; they hold the rest.",
            reason.len(),
            boss_jobs::flags::MAX_WHY_BYTES
        ));
    }
    let id_of = |v: &Value| {
        v.get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let (car_id, run_id, decision_id) = (id_of(car), id_of(review), id_of(decision));
    let s8 = |s: &str| s[..8.min(s.len())].to_string();
    let Some(record) = review
        .pointer(&format!("/metadata/{}", crate::review_verdict::REVIEW_KEY))
        .filter(|r| r.is_object())
    else {
        return Err(format!(
            "run {} records no review — a rejection names the run whose `boss review` \
             verdict judged the car",
            s8(&run_id)
        ));
    };
    let reviewed_car = record.get("car").and_then(Value::as_str).unwrap_or("");
    if reviewed_car != car_id {
        return Err(format!(
            "run {}'s review is of car {}, not car {} — name the review of this car",
            s8(&run_id),
            if reviewed_car.is_empty() {
                "(none recorded)".to_string()
            } else {
                s8(reviewed_car)
            },
            s8(&car_id)
        ));
    }
    let verdict = record.get("verdict").and_then(Value::as_str).unwrap_or("");
    if verdict == crate::review_verdict::RELEASE
        || !crate::review_verdict::VERDICTS.contains(&verdict)
    {
        return Err(format!(
            "run {}'s verdict on car {} is `{verdict}` — only a `changes` verdict rejects \
             an approach",
            s8(&run_id),
            s8(&car_id)
        ));
    }
    // F2: the review is of the car AS IT STANDS — still the review its
    // review step stands on, at the head its hold reads now.
    if !boss_jobs::car_release::verdict_stands(car, &run_id, "changes") {
        return Err(format!(
            "run {}'s review no longer stands on car {}'s review step (it names {}) — a \
             newer review supersedes it; name that one",
            s8(&run_id),
            s8(&car_id),
            boss_jobs::car_release::reviewer_of_record(car).map_or("no run".into(), s8)
        ));
    }
    let held_at = boss_jobs::car_release::hold_sha(car).unwrap_or("");
    if held_at.is_empty() {
        return Err(format!(
            "car {}'s review step holds it at no head — a rejection frees a car its review \
             holds, at the head that review judged",
            s8(&car_id)
        ));
    }
    if let Some(green) = receipt_head(car).filter(|g| g != held_at) {
        return Err(format!(
            "car {}'s green vouches for {} and its review hold reads {} — the car is \
             between heads; let its re-gate finish, then judge again",
            s8(&car_id),
            s8(&green),
            s8(held_at)
        ));
    }
    let reviewed_sha = record
        .get("reviewed_sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    if boss_jobs::car_release::reviewed_head_matches(held_at, reviewed_sha) != Some(true) {
        return Err(format!(
            "run {} reviewed {}, and the car's head is {} — a review of another head is no \
             rejection of the car as it stands",
            s8(&run_id),
            if reviewed_sha.is_empty() {
                "no recorded head".into()
            } else {
                s8(reviewed_sha)
            },
            s8(held_at)
        ));
    }
    if decision_id.is_empty() || decision_id == car_id || decision_id == run_id {
        return Err(
            "--decision names the packet that records the decision to withdraw the car — \
             not the car itself, and not the review that judged it"
                .into(),
        );
    }
    let decided_by = judge_withdrawal_decision(car, decision)?;
    let decided_at = car::find_step(decision, "decide", "Answer the question")
        .and_then(|s| s.get("completed_at"))
        .and_then(Value::as_str)
        .unwrap_or("?");
    let findings = record
        .get("findings_items")
        .and_then(Value::as_array)
        .map(|f| {
            let blocking = f
                .iter()
                .filter(|i| i.get("severity").and_then(Value::as_str) == Some("blocking"))
                .count();
            format!(" ({blocking} of {} findings blocking)", f.len())
        })
        .unwrap_or_default();
    let evidence = format!(
        "rejected: review {} judged it `changes` at {}{findings}; withdrawn on decision {} \
         (approval, decided by {decided_by} at {decided_at}): {reason}",
        s8(&run_id),
        s8(held_at),
        s8(&decision_id),
    );
    Ok(Rejection {
        review: run_id,
        decision: decision_id,
        decided_by,
        head: held_at.to_string(),
        reason: reason.to_string(),
        evidence,
    })
}

/// PURE: is `decision` an authorized, recorded withdrawal of `car`? The
/// deciding actor when it is ([`judge_rejection`]'s THE DECISION; review
/// 4cfc2534 F1), else the refusal naming the fact that failed.
fn judge_withdrawal_decision(car: &Value, decision: &Value) -> Result<String, String> {
    let s = |v: &Value, p: &str| {
        v.pointer(p)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let id = s(decision, "/id");
    let d8 = &id[..8.min(id.len())];
    let car_id = s(car, "/id");
    let kind = s(decision, "/kind");
    if kind != "approval" {
        return Err(format!(
            "--decision {d8} is a {kind} packet, not an approval — a withdrawal is decided \
             on an approval that asks it: `boss job file --kind approval --decider <person> \
             --source car:<car>` \
             with `action: {WITHDRAW_ACTION}` in its metadata, answered `approved`"
        ));
    }
    let action = s(decision, "/metadata/action");
    if action != WITHDRAW_ACTION {
        return Err(format!(
            "approval {d8} asks `{}`, not `{WITHDRAW_ACTION}` — an approval of something else \
             withdraws nothing",
            if action.is_empty() {
                "none recorded"
            } else {
                &action
            }
        ));
    }
    let about = s(decision, "/metadata/source/id");
    if about.is_empty() {
        return Err(format!(
            "approval {d8} names no car (`metadata.source`) — a withdrawal is bound to the \
             car it withdraws"
        ));
    }
    if about != car_id {
        return Err(format!(
            "approval {d8} is about car {}, not car {}",
            &about[..8.min(about.len())],
            &car_id[..8.min(car_id.len())]
        ));
    }
    let status = s(decision, "/status");
    if status != "closed" {
        return Err(format!(
            "approval {d8} is {status} — the decision has not been made"
        ));
    }
    let outcome = s(decision, "/metadata/outcome");
    if outcome != "approved" {
        return Err(format!(
            "approval {d8} closed `{outcome}` — only an approved withdrawal withdraws a car"
        ));
    }
    let Some(decide) = car::find_step(decision, "decide", "Answer the question") else {
        return Err(format!(
            "approval {d8} has no decide step to read who decided"
        ));
    };
    let step_status = s(decide, "/status");
    if step_status != "completed" {
        return Err(format!("approval {d8}'s decide step is {step_status}"));
    }
    let verdict = s(decide, "/metadata/verdict");
    if verdict != "approved" {
        return Err(format!("approval {d8} was answered `{verdict}`"));
    }
    let by = s(decide, "/completed_by");
    if by.is_empty() {
        return Err(format!(
            "approval {d8}'s decide step was answered by no one on the record"
        ));
    }
    if by.starts_with("automation:") || by.starts_with("rule:") {
        return Err(format!(
            "approval {d8} was answered by machinery ({by}) — a withdrawal is a decision, \
             not a rule's"
        ));
    }
    let asked_by = car::find_step(decision, "asked", "Asked").map(|a| s(a, "/completed_by"));
    let askers = [
        s(decision, "/metadata/requester"),
        s(decision, "/metadata/opened_by"),
        asked_by.unwrap_or_default(),
    ];
    if askers.contains(&by) {
        return Err(format!(
            "approval {d8} was answered by its own asker {by} — a question answered by who \
             asked it decides nothing"
        ));
    }
    let put_to = s(decide, "/assignee_id");
    if !put_to.is_empty() && put_to != by {
        return Err(format!(
            "approval {d8}'s question was put to {put_to}, and {by} answered it"
        ));
    }
    Ok(by)
}

/// PURE: the item note a CLOSED withdrawal owes, rebuilt from what the
/// car itself recorded when it closed — its marker names the review, the
/// decision, who decided and why — so the note never depends on the
/// arguments of the call that writes it (review 4cfc2534 F3). `None` for a
/// car with no item; a refusal for a car not closed through a recorded
/// rejection.
pub(crate) fn withdrawal_note(car: &Value) -> Result<Option<(String, Value)>, String> {
    let id = car.get("id").and_then(Value::as_str).unwrap_or("");
    let outcome = md(car, "outcome").unwrap_or("none");
    let closed = car.get("status").and_then(Value::as_str) == Some("closed");
    let (Some(review), Some(decision), true) = (
        md(car, car_retire::REJECTED_BY_REVIEW),
        md(car, car_retire::ABANDON_DECISION),
        closed && outcome == car_retire::ABANDONED_SLUG,
    ) else {
        return Err(format!(
            "car {} reads {} with outcome {outcome} and no recorded rejection — there is no \
             withdrawal to note",
            &id[..8.min(id.len())],
            car.get("status").and_then(Value::as_str).unwrap_or("?"),
        ));
    };
    let Some(item) = md(car, car::BACKLOG_ITEM).or_else(|| md(car, car::PARTIAL_ITEM)) else {
        return Ok(None);
    };
    Ok(Some((
        item.to_string(),
        serde_json::json!({ (ABANDONED_CAR): {
            "car": id,
            "branch": md(car, "branch"),
            "review": review,
            "decision": decision,
            "decided_by": md(car, car_retire::ABANDON_DECIDED_BY),
            "reason": md(car, car_retire::ABANDON_REASON),
        }}),
    )))
}

/// PURE: does `item` already carry the note for car `car_id`?
fn noted(item: &Value, car_id: &str) -> bool {
    item.pointer(&format!("/metadata/{ABANDONED_CAR}/car"))
        .and_then(Value::as_str)
        == Some(car_id)
}

// ----------------------------------------------------------------------
// Git: reads only. Run in the working directory's clone, like `boss
// merged`; every read that fails is a refusal, never a default.
// ----------------------------------------------------------------------

pub(crate) fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let out = crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn have(repo: &Path, sha: &str) -> bool {
    git(repo, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

/// `git patch-id --stable` of a commit, or of the part of it touching
/// `paths`. `None` for an empty diff, which has no patch-id.
fn patch_id(repo: &Path, sha: &str, paths: &[&str]) -> Result<Option<String>, String> {
    let mut args = vec![
        "show",
        "--no-color",
        "--no-ext-diff",
        "--format=",
        sha,
        "--",
    ];
    args.extend(paths);
    let out = crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(&args)
        .output()
        .map_err(|e| format!("git show {sha}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git show {sha}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["patch-id", "--stable"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("git patch-id: {e}"))?;
    // patch-id prints one short line per patch, so writing the whole
    // diff before reading cannot fill its output pipe.
    child
        .stdin
        .take()
        .ok_or("git patch-id: no stdin")?
        .write_all(&out.stdout)
        .map_err(|e| format!("git patch-id: {e}"))?;
    let done = child
        .wait_with_output()
        .map_err(|e| format!("git patch-id: {e}"))?;
    Ok(String::from_utf8_lossy(&done.stdout)
        .split_whitespace()
        .next()
        .map(str::to_string))
}

/// Every non-merge commit reachable from `head` and not from `not`,
/// oldest first.
pub(crate) fn read_commits(repo: &Path, head: &str, not: &str) -> Result<Vec<Commit>, String> {
    let list = git(
        repo,
        &["rev-list", "--no-merges", "--reverse", head, "--not", not],
    )?;
    list.lines()
        .filter(|l| !l.is_empty())
        .map(|sha| {
            let who = git(repo, &["log", "-1", "--format=%an <%ae> %at%x00%s", sha])?;
            let (authored, subject) = who.split_once('\0').unwrap_or((who.as_str(), ""));
            Ok(Commit {
                sha: sha.to_string(),
                patch_id: patch_id(repo, sha, &[])?,
                authored: authored.to_string(),
                subject: subject.to_string(),
            })
        })
        .collect()
}

/// The files whose patch differs between two commits — each file's
/// patch-id compared, and a file only one of them touches counted too.
pub(crate) fn differing_files(repo: &Path, a: &str, b: &str) -> Result<Vec<String>, String> {
    let files = |sha: &str| -> Result<BTreeSet<String>, String> {
        Ok(git(
            repo,
            &["diff-tree", "--no-commit-id", "--name-only", "-r", sha],
        )?
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
    };
    let all: BTreeSet<String> = files(a)?.union(&files(b)?).cloned().collect();
    let mut out = Vec::new();
    for f in all {
        if patch_id(repo, a, &[&f])? != patch_id(repo, b, &[&f])? {
            out.push(f);
        }
    }
    Ok(out)
}

/// Merge the car's `head` into `main` in memory — `git merge-tree
/// --write-tree`, no checkout — and read the tree it writes against
/// main's own. Exit 0 is clean; exit 1 WITH a tree is a conflict; exit
/// 1 without one (a ref not there) and anything else is an error, never
/// a verdict — the dock preview's reading of the same command.
pub(crate) fn whole_tree(repo: &Path, main: &str, head: &str) -> Result<WholeTree, String> {
    let out = crate::git_auth::command()
        .arg("-C")
        .arg(repo)
        .args(["merge-tree", "--write-tree", "--name-only", main, head])
        .output()
        .map_err(|e| format!("git merge-tree {main} {head}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let merged = stdout
        .lines()
        .next()
        .map(str::trim)
        .filter(|l| l.len() >= 40 && l.chars().all(|c| c.is_ascii_hexdigit()));
    let (merged_tree, conflicted) = match (out.status.code(), merged) {
        (Some(0), Some(tree)) => (tree.to_string(), Vec::new()),
        (Some(1), Some(tree)) => (
            tree.to_string(),
            crate::dock_preview::parse_conflicted_files(&stdout),
        ),
        _ => {
            return Err(format!(
                "git merge-tree {main} {head} errored (not a merge verdict): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    };
    let main_tree = git(repo, &["rev-parse", &format!("{main}^{{tree}}")])?;
    let differing = git(
        repo,
        &["diff-tree", "-r", "--name-only", &main_tree, &merged_tree],
    )?
    .lines()
    .filter(|l| !l.is_empty())
    .map(str::to_string)
    .collect();
    Ok(WholeTree {
        main_tree,
        merged_tree,
        conflicted,
        differing,
    })
}

/// Fill each replay's differing files.
pub(crate) fn with_differences(repo: &Path, judged: Vec<Carried>) -> Result<Vec<Carried>, String> {
    judged
        .into_iter()
        .map(|c| match c {
            Carried::Replayed { twin, carrier, .. } => Ok(Carried::Replayed {
                differing: differing_files(repo, &twin.sha, &carrier)?,
                twin,
                carrier,
            }),
            other => Ok(other),
        })
        .collect()
}

/// The forge's main, with its objects here — fetched once if the clone
/// lags. The authority is the forge, read live (see `boss merged`).
pub(crate) fn forge_main(repo: &Path) -> Result<String> {
    let line = git(repo, &["ls-remote", "origin", "refs/heads/main"]).map_err(|e| anyhow!(e))?;
    let main = crate::receipt::exact_ref_head(&line, "refs/heads/main")
        .ok_or_else(|| anyhow!("the forge answered no main — without it nothing can be proved"))?;
    if !have(repo, &main) {
        git(repo, &["fetch", "origin", "main"]).map_err(|e| anyhow!(e))?;
    }
    if !have(repo, &main) {
        bail!("main {main} is not readable in this clone even after a fetch");
    }
    Ok(main)
}

/// The head of the car being retired: the forge's branch head when the
/// branch is still there (every commit on it must be carried), else the
/// head its receipt vouches for.
pub(crate) fn twin_head(repo: &Path, twin: &Value, branch: &str) -> Result<String> {
    let reference = format!("refs/heads/{branch}");
    let forge = git(repo, &["ls-remote", "origin", &reference])
        .ok()
        .and_then(|output| crate::receipt::exact_ref_head(&output, &reference));
    let head = forge
        .clone()
        .or_else(|| receipt_head(twin))
        .ok_or_else(|| {
            anyhow!("{branch} is not on the forge and the car's receipt names no head")
        })?;
    if !have(repo, &head) && forge.is_some() {
        let _ = git(repo, &["fetch", "origin", branch]);
    }
    if !have(repo, &head) {
        bail!(
            "the car's head {head} is not readable in this clone — without its commits there \
             is nothing to prove carried"
        );
    }
    Ok(head)
}

/// Judge a `--carried-by` retirement: the carrier resolved and proved
/// landed, every commit of the car matched. Returns the evidence, and
/// the head when the machine proved it alone (`machine_proven`).
fn prove_carried(
    repo: &Path,
    cars: &[Value],
    twin: &Value,
    branch: &str,
    given: &str,
    accept_replay: bool,
    accept_net_diff: bool,
    actor: &str,
) -> Result<(String, Option<String>)> {
    let main = forge_main(repo)?;
    let sha = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{given}^{{commit}}"),
        ],
    )
    .ok();
    let found = carriers(cars, given, sha.as_deref()).map_err(|e| anyhow!(e))?;

    let mut carrier_commits = Vec::new();
    let mut landed_as = Vec::new();
    for c in &found {
        let merge_ref = md(c, "merge_ref")
            .ok_or_else(|| anyhow!("carrier car {} records no merge_ref", short_id(c)))?;
        let merge = git(
            repo,
            &["rev-parse", "--verify", &format!("{merge_ref}^{{commit}}")],
        )
        .map_err(|e| anyhow!("carrier car {}'s merge {merge_ref}: {e}", short_id(c)))?;
        if git(repo, &["merge-base", "--is-ancestor", &merge, &main]).is_err() {
            bail!(
                "carrier car {}'s merge {merge_ref} is not on the forge's main {} — a carrier \
                 must have landed",
                short_id(c),
                &main[..12]
            );
        }
        let head = carried_head(c).ok_or_else(|| {
            anyhow!(
                "carrier car {} records neither a boarded head nor a receipt",
                short_id(c)
            )
        })?;
        if !have(repo, &head) {
            bail!(
                "carrier car {}'s head {head} is not readable in this clone — its branch is \
                 gone from the forge, so only a clone that fetched it before can prove this",
                short_id(c)
            );
        }
        // The carrier's own commits: what its head holds that main did
        // not, the moment before its merge.
        carrier_commits
            .extend(read_commits(repo, &head, &format!("{merge}^1")).map_err(|e| anyhow!(e))?);
        landed_as.push(format!(
            "car {} ({}, merged as {merge_ref}, boarded {})",
            short_id(c),
            md(c, "branch").unwrap_or("?"),
            &head[..8.min(head.len())]
        ));
    }
    let carrier = landed_as.join(" + ");

    let head = twin_head(repo, twin, branch)?;
    let mine = read_commits(repo, &head, &main).map_err(|e| anyhow!(e))?;
    if mine.is_empty() {
        println!("  every commit of {head} is already an ancestor of main");
        let evidence = format!(
            "its head {head} is an ancestor of the forge's main {main}; carrier named: {carrier}"
        );
        return Ok((evidence, Some(head)));
    }
    // The whole tree is read only when a commit matches nothing per
    // commit: an identical or replayed car proves itself as it always did.
    let whole = if judge(&mine, &carrier_commits, None)
        .iter()
        .any(|c| matches!(c, Carried::Missing(_)))
    {
        let w = whole_tree(repo, &main, &head).map_err(|e| anyhow!(e))?;
        println!(
            "  whole tree: merging {} into main {} writes {} ({})",
            &head[..8.min(head.len())],
            &main[..8.min(main.len())],
            &w.merged_tree[..8.min(w.merged_tree.len())],
            if w.on_main() {
                "main's own tree".to_string()
            } else {
                format!("not main's {}", &w.main_tree[..8.min(w.main_tree.len())])
            }
        );
        Some(w)
    } else {
        None
    };
    let judged = with_differences(repo, judge(&mine, &carrier_commits, whole.as_ref()))
        .map_err(|e| anyhow!(e))?;
    println!("  carrier: {carrier}");
    for c in &judged {
        println!("  {}", match_line(c, None, None));
    }
    verdict(&judged, accept_replay, accept_net_diff)
        .map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?;
    let proven = machine_proven(&judged).then_some(head);
    Ok((
        evidence(
            &carrier,
            &judged,
            accept_replay.then_some(actor),
            accept_net_diff.then_some(actor),
        ),
        proven,
    ))
}

/// `--rejected-by-review`: the review run, the decision packet and the
/// reason (backlog 058719b6).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rejected<'a> {
    pub review: &'a str,
    pub decision: &'a str,
    pub reason: &'a str,
}

/// `boss car retire`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn retire(
    given: &str,
    carried_by: Option<&str>,
    superseded_by: Option<&str>,
    rejected: Option<Rejected<'_>>,
    other_item_why: Option<&str>,
    accept_replay: bool,
    accept_net_diff: bool,
    dry_run: bool,
) -> Result<()> {
    let http = crate::sor_client::machine_client()?;
    // The actor FIRST: a write nobody names is refused, and the refusal
    // costs a line rather than a half-retired car (5083d6f5).
    let actor = if dry_run {
        "dry-run".to_string()
    } else {
        crate::identity::sign(&reqwest::Method::PATCH, "/api/jobs")?
    };
    if let Some(r) = rejected {
        if carried_by.is_some() || superseded_by.is_some() {
            bail!("name exactly one of --carried-by, --superseded-by or --rejected-by-review");
        }
        return withdraw(&Http(&http), given, r, dry_run).await;
    }
    let (twin, branch) = crate::rerail::find_car(&http, given).await?;
    let id = twin
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("car {branch} carries no id"))?
        .to_string();
    let cars = crate::sor_client::all_cars(&http).await?;
    println!("boss car retire: car {} ({branch})", &id[..8]);

    // A superseded car's own work never landed, so it never records a
    // head: only a machine-proven carry releases a branch (652ae864).
    let mut retired_head = None;
    let mut cross: Option<(CrossItem, String)> = None;
    let retirement = match (carried_by, superseded_by) {
        (Some(by), None) => {
            let (proof, proven) = prove_carried(
                Path::new("."),
                &cars,
                &twin,
                &branch,
                by,
                accept_replay,
                accept_net_diff,
                &actor,
            )?;
            retired_head = proven;
            Retirement::CarriedBy {
                by: by.to_string(),
                evidence: proof,
            }
        }
        (None, Some(by)) => {
            let successor = select_successor(&cars, by)?;
            let other = other_item_why.map(|why| OtherItem { why, actor: &actor });
            let proof = judge_successor(&twin, &successor, other)
                .map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?;
            let successor_id = successor
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(by)
                .to_string();
            cross = proof.cross.map(|c| (c, successor_id.clone()));
            Retirement::SupersededBy {
                by: successor_id,
                evidence: proof.evidence,
            }
        }
        _ => bail!("name exactly one of --carried-by, --superseded-by or --rejected-by-review"),
    };
    println!("  evidence: {}", evidence_of(&retirement));
    match &retired_head {
        Some(h) => println!(
            "  branch: the machine proved {} carried, so the conductor releases {branch} at \
             exactly that head once no open packet names it",
            &h[..8.min(h.len())]
        ),
        None => println!("  branch: {branch} is kept — no machine-proven head to release it at"),
    }

    // BEFORE THE FIRST WRITE, the conversion below included, and in the dry
    // run too (backlog 36845335).
    judge_brake(
        &crate::steps::Wire::live()?,
        &twin,
        crate::identity::caller()
            .map(|c| c.id)
            .as_deref()
            .unwrap_or("an unnamed caller"),
    )
    .await?;

    // A car pinned to a version without the terminal is MOVED first —
    // through the conversion door, which previews, refuses an unsafe
    // move by step, and records the re-pin on the packet (7cf202a9).
    let mut current = twin.clone();
    let slug = retirement.outcome_slug();
    if car::find_step(&current, slug, "").is_none() {
        println!(
            "  car {} is pinned to v{} with no `{slug}` terminal — converting it",
            &id[..8],
            current["workflow_version"]
        );
        crate::job::convert(&id, None, dry_run).await?;
        if dry_run {
            println!(
                "boss car retire: DRY — nothing written; after the conversion it closes \
                 through `{slug}`"
            );
            return Ok(());
        }
        current = read(&http, &id).await?;
    }
    let mut writes = car_retire::retire_writes(&current, &retirement)
        .map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?;
    writes.marker = with_retired_head(writes.marker, retired_head.as_deref());
    // A cross-item successor rides the same marker write: the closed car
    // names the item its work went to, and the why (a7d03f4a).
    if let (Some((c, _)), Some(m)) = (&cross, writes.marker.as_object_mut())
        && let Some(link) = c.car_marker().as_object()
    {
        m.extend(link.clone());
    }
    let annotation = cross.as_ref().map(|(c, car)| c.item_annotation(car));
    if dry_run {
        println!(
            "boss car retire: DRY — would record the evidence on `{slug}`, {}set {}, and \
             complete `{slug}`{}",
            if writes.held_review.is_some() {
                "release the hold, "
            } else {
                ""
            },
            writes.marker,
            annotation
                .as_ref()
                .map(|(item, body)| format!("; then merge {body} onto item {item}"))
                .unwrap_or_default()
        );
        return Ok(());
    }
    apply(&http, &id, &current, &writes, slug, "boss car retire").await?;
    if let Some((item, body)) = annotation {
        // AFTER the close, and a failure says what already landed: the
        // car is closed and confirmed; only the item's pointer is owed.
        crate::sor_client::api(
            &http,
            reqwest::Method::PATCH,
            &format!("/api/jobs/{item}/metadata"),
            Some(body.clone()),
        )
        .await
        .with_context(|| {
            format!(
                "car {} IS closed through `{slug}` (read back above), but annotating its \
                 item {} with {body} was not written — merge it through PATCH \
                 /api/jobs/{item}/metadata",
                &id[..8],
                &item[..8.min(item.len())]
            )
        })?;
        println!(
            "  item {} annotated with {body} — it is not closed by this; its own triage \
             closes it",
            &item[..8.min(item.len())]
        );
    }
    notes(&current, &retirement, cross.is_some());
    Ok(())
}

/// May `by` lift the brake this retirement lifts? Asked of the rule
/// the merge door asks when the lift reaches it
/// ([`boss_jobs::car_release::may_retire_as`]), so the two cannot answer
/// differently.
///
/// WHY (backlog 36845335, 2026-12-16). Car 4ca585bc was folded into a
/// carrier that had landed, its release reserved for emp-david. The dry
/// run passed. The act then wrote the evidence, ended the fold, and was
/// refused at its third write, "Nothing was written": the car stayed
/// held and no longer said it rides a landed carrier.
async fn judge_brake(
    reader: &impl crate::review_verdict::ExecutorRecordReader,
    car: &Value,
    by: &str,
) -> Result<()> {
    if boss_jobs::car_release::held_review(car).is_none() {
        return Ok(());
    }
    boss_jobs::car_release::may_retire_as(reader, car, by)
        .await
        .map_err(|why| {
            anyhow!(
                "boss car retire: REFUSED before its first write — {why} If its work already \
                 landed inside another car, do not release it: whoever it is reserved for ends \
                 it with Close on the car's own page."
            )
        })
}

/// `boss car retire --rejected-by-review` through any [`Door`] (backlog
/// 058719b6; review 4cfc2534).
///
/// The car is the one the review's own record names, and `given` must
/// name it too. Every judgement — the review bound to the car's head, the
/// decision an approved withdrawal of it — is made before the first
/// write, and the plan binds the head again at the hold lift.
///
/// AN IDEMPOTENT CONTINUATION (F3). The item note is a separate write
/// after the close, so an interruption or a refused note leaves a closed
/// car with its note owed, and the close cannot be repeated. So when the
/// car already reads CLOSED through a rejection recording THIS review
/// and THIS decision, the same command writes nothing to the car: it
/// reads the recorded abandonment back and writes only the item note it
/// owes ([`withdrawal_note`]), or nothing when the item already carries
/// it. A car closed any other way is refused.
pub(crate) async fn withdraw(
    door: &dyn Door,
    given: &str,
    r: Rejected<'_>,
    dry_run: bool,
) -> Result<()> {
    let review = read_via(door, r.review)
        .await
        .with_context(|| format!("reading review run {}", r.review))?;
    let run_id = review
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(r.review)
        .to_string();
    let car_id = review
        .pointer(&format!(
            "/metadata/{}/car",
            crate::review_verdict::REVIEW_KEY
        ))
        .and_then(Value::as_str)
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| {
            anyhow!(
                "boss car retire: REFUSED — run {} records no review of a car; a rejection \
                 names the run whose `boss review` verdict judged it",
                &run_id[..8.min(run_id.len())]
            )
        })?
        .to_string();
    let twin = read_via(door, &car_id).await?;
    let branch = md(&twin, "branch").unwrap_or("").to_string();
    if given != branch && !(given.len() >= 8 && car_id.starts_with(given)) {
        bail!(
            "boss car retire: REFUSED — run {}'s review is of car {} ({branch}), not {given}",
            &run_id[..8.min(run_id.len())],
            &car_id[..8.min(car_id.len())]
        );
    }
    println!(
        "boss car retire: car {} ({branch})",
        &car_id[..8.min(car_id.len())]
    );
    let decision = read_via(door, r.decision)
        .await
        .with_context(|| format!("reading decision packet {}", r.decision))?;
    let decision_id = decision
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(r.decision);

    let is_open = car::is_open(&twin);
    if !is_open || car_retire::withdrawal_recorded(&twin) {
        // The marker is the decision point. A retry after that write can
        // finish only the withdrawal already on the car.
        let recorded = (
            md(&twin, car_retire::REJECTED_BY_REVIEW),
            md(&twin, car_retire::ABANDON_DECISION),
        );
        if recorded != (Some(run_id.as_str()), Some(decision_id)) {
            bail!(
                "boss car retire: REFUSED — car {} is already closed or marked for abandonment (outcome {}), and not by a \
                 withdrawal on review {} and decision {} — there is nothing left to retire",
                &car_id[..8.min(car_id.len())],
                md(&twin, "outcome").unwrap_or("none recorded"),
                &run_id[..8.min(run_id.len())],
                &decision_id[..8.min(decision_id.len())]
            );
        }
        if is_open {
            if dry_run {
                println!(
                    "boss car retire: DRY — would finish the recorded abandonment and note it on its item"
                );
                return Ok(());
            }
            let closed = complete_withdrawal(door, &car_id, &twin).await?;
            return note_withdrawal(door, &closed, false).await;
        }
        println!(
            "  car {} is already closed through `{}` by this withdrawal — continuing with \
             what it owes its item, and writing nothing to the car",
            &car_id[..8.min(car_id.len())],
            car_retire::ABANDONED_SLUG
        );
        return note_withdrawal(door, &twin, dry_run).await;
    }

    let judged = judge_rejection(&twin, &review, &decision, r.reason)
        .map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?;
    let retirement = Retirement::Rejected {
        review: judged.review,
        decision: judged.decision,
        decided_by: judged.decided_by,
        head: judged.head,
        reason: judged.reason,
        evidence: judged.evidence,
    };
    println!("  evidence: {}", evidence_of(&retirement));
    println!("  branch: {branch} is kept — no machine-proven head to release it at");
    let slug = retirement.outcome_slug();
    let writes = car_retire::retire_writes(&twin, &retirement)
        .map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?;
    let command = conditional_withdrawal(&twin, writes.marker)?;
    if dry_run {
        println!(
            "boss car retire: DRY — would keep the hold, conditionally record {}, \
             complete `{slug}`, and note the withdrawal on its item",
            Value::Object(command.patch),
        );
        return Ok(());
    }
    door.send(
        reqwest::Method::POST,
        &format!("/api/jobs/{car_id}/metadata/conditional"),
        Some(serde_json::to_value(command)?),
    )
    .await
    .context("recording abandonment against the held head and review of record")?;
    let marked = read_via(door, &car_id).await?;
    if md(&marked, car_retire::REJECTED_BY_REVIEW) != Some(run_id.as_str())
        || md(&marked, car_retire::ABANDON_DECISION) != Some(decision_id)
    {
        bail!("car {car_id}'s withdrawal write was answered, but the decision does not read back");
    }
    let closed = complete_withdrawal(door, &car_id, &marked).await?;
    note_withdrawal(door, &closed, false).await?;
    notes(&twin, &retirement, false);
    Ok(())
}

/// Judge the open packet and its review step in the write that records the
/// decision. The hold remains history on the car, including after closure.
fn conditional_withdrawal(
    car: &Value,
    marker: Value,
) -> Result<boss_jobs::conditional_metadata::Command> {
    use boss_jobs::conditional_metadata::{Command, Expected, StepExpectation};

    fn expectation(metadata: &Value, key: &str) -> (String, Expected) {
        let value = metadata.get(key);
        (
            key.to_string(),
            Expected {
                present: value.is_some(),
                value: value.cloned().unwrap_or(Value::Null),
            },
        )
    }

    let review = boss_jobs::car_release::review_step(car)
        .context("withdrawal requires the held review step")?;
    let review_metadata = &review["metadata"];
    let metadata = &car["metadata"];
    let Value::Object(mut patch) = marker else {
        bail!("withdrawal requires a marker object");
    };
    // Readiness is a later write, after the terminal carries the evidence.
    patch.remove(car_retire::ABANDONED_MARKER);
    let mut keys = boss_jobs::car_release::release_write_expectation(car);
    for key in [
        boss_jobs::agent_runs::EDGE_KEY,
        boss_jobs::step_release::KEY,
        "pr_url",
    ] {
        keys.entry(key.to_string()).or_insert(Value::Null);
    }
    Ok(Command {
        contract_version: 2,
        idempotency_key: uuid::Uuid::new_v4(),
        expected: [
            "branch",
            "train",
            "merged",
            car_retire::ABANDONED_MARKER,
            car_retire::REJECTED_BY_REVIEW,
            car_retire::ABANDON_DECISION,
        ]
        .into_iter()
        .map(|key| expectation(metadata, key))
        .collect(),
        patch,
        immutable_keys: Vec::new(),
        guarded_keys: Vec::new(),
        expected_step: Some(StepExpectation {
            id: serde_json::from_value(review["id"].clone())?,
            status: serde_json::from_value(review["status"].clone())?,
            metadata: keys
                .keys()
                .map(|key| expectation(review_metadata, key))
                .collect(),
            metadata_sha256: None,
        }),
    })
}

/// The decision already stands on the packet. A process that
/// loses its answer can resume from them without touching the review hold.
async fn complete_withdrawal(door: &dyn Door, car_id: &str, marked: &Value) -> Result<Value> {
    if !car::is_open(marked) {
        if md(marked, "outcome") != Some(car_retire::ABANDONED_SLUG) {
            bail!("car {car_id} closed with a different outcome");
        }
        return Ok(marked.clone());
    }
    let terminal = car::find_step(marked, car_retire::ABANDONED_SLUG, "Abandoned")
        .and_then(|step| step.get("id"))
        .and_then(Value::as_str)
        .context("the recorded withdrawal names no abandoned terminal step")?;
    if !car::is_marked(marked, car_retire::ABANDONED_MARKER) {
        let mut evidence = serde_json::Map::new();
        for (source, target) in [
            (car_retire::RETIRE_EVIDENCE, car_retire::EVIDENCE),
            (
                car_retire::REJECTED_BY_REVIEW,
                car_retire::REJECTED_BY_REVIEW,
            ),
            (car_retire::ABANDON_DECISION, car_retire::ABANDON_DECISION),
            (
                car_retire::ABANDON_DECIDED_BY,
                car_retire::ABANDON_DECIDED_BY,
            ),
            (car_retire::REJECTED_AT_HEAD, car_retire::REJECTED_AT_HEAD),
            (car_retire::ABANDON_REASON, car_retire::ABANDON_REASON),
        ] {
            let value = md(marked, source)
                .filter(|value| !value.trim().is_empty())
                .with_context(|| format!("the recorded withdrawal lacks {source}"))?;
            evidence.insert(target.to_string(), Value::String(value.to_string()));
        }
        door.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{car_id}/steps/{terminal}/metadata"),
            Some(Value::Object(evidence)),
        )
        .await
        .context("the withdrawal decision stands, but the terminal evidence was not confirmed")?;
        door.send(
            reqwest::Method::PATCH,
            &format!("/api/jobs/{car_id}/metadata"),
            Some(serde_json::json!({(car_retire::ABANDONED_MARKER): "true"})),
        )
        .await
        .context(
            "the withdrawal decision and terminal evidence stand, but readiness was not confirmed",
        )?;
    }
    let ready = read_via(door, car_id).await?;
    if ready["status"] == "closed" && md(&ready, "outcome") == Some(car_retire::ABANDONED_SLUG) {
        return Ok(ready);
    }
    let completion = door
        .send(
            reqwest::Method::PUT,
            &format!("/api/jobs/{car_id}/steps/{terminal}"),
            Some(serde_json::json!({"status": "completed"})),
        )
        .await;
    let closed = read_via(door, car_id).await?;
    if car::is_open(&closed) || md(&closed, "outcome") != Some(car_retire::ABANDONED_SLUG) {
        completion.context("the abandonment decision stands, but its terminal did not complete")?;
        bail!(
            "car {car_id}'s decision stands, but its `abandoned` terminal does not read back closed"
        );
    }
    Ok(closed)
}

/// Write the item note a closed withdrawal owes, read from the car's own
/// record ([`withdrawal_note`]), unless the item already carries it, and
/// confirm it by reading the item back. A failure says what already
/// landed and that the same command finishes it (review 4cfc2534 F3).
async fn note_withdrawal(door: &dyn Door, closed: &Value, dry_run: bool) -> Result<()> {
    let car_id = closed.get("id").and_then(Value::as_str).unwrap_or("?");
    let c8 = &car_id[..8.min(car_id.len())];
    let Some((item, body)) =
        withdrawal_note(closed).map_err(|e| anyhow!("boss car retire: REFUSED — {e}"))?
    else {
        println!("  car {c8} names no item — no note is owed");
        return Ok(());
    };
    let i8 = &item[..8.min(item.len())];
    let owed = |e: &str| {
        format!(
            "car {c8} IS closed through `{}` (read back), but its item {i8}'s note {e} — run \
             the same `boss car retire` again: it writes nothing to the car and finishes the note",
            car_retire::ABANDONED_SLUG
        )
    };
    let current = read_via(door, &item)
        .await
        .with_context(|| owed("could not be judged: the item was not read"))?;
    if noted(&current, car_id) {
        println!("  item {i8} already carries the note for car {c8} — nothing owed");
        return Ok(());
    }
    if dry_run {
        println!("boss car retire: DRY — would merge {body} onto item {i8}");
        return Ok(());
    }
    door.send(
        reqwest::Method::PATCH,
        &format!("/api/jobs/{item}/metadata"),
        Some(body.clone()),
    )
    .await
    .with_context(|| owed("was not written"))?;
    let after = read_via(door, &item)
        .await
        .with_context(|| owed("was sent and not read back"))?;
    if !noted(&after, car_id) {
        bail!("{}", owed("was answered but does not read back"));
    }
    println!(
        "  item {i8} annotated with {body} — it is not closed by this; its own triage closes it"
    );
    Ok(())
}

fn evidence_of(r: &Retirement) -> &str {
    match r {
        Retirement::CarriedBy { evidence, .. }
        | Retirement::SupersededBy { evidence, .. }
        | Retirement::Rejected { evidence, .. } => evidence,
    }
}

pub(crate) async fn read(http: &crate::machine_http::MachineClient, id: &str) -> Result<Value> {
    read_via(&Http(http), id).await
}

/// The jobs API as a car writer speaks to it: one call. The operator's
/// verbs answer it with their signed client ([`Http`], or the signed
/// [`crate::steps::Wire`]); the train conductor answers it with its own
/// blip-guarded client, signed as itself — which is how `boss car
/// unland`'s writer runs unchanged under the conductor's merge-lost arm
/// (backlog f9256445) rather than as a second copy of these writes.
#[async_trait::async_trait]
pub(crate) trait Door: Send + Sync {
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Option<Value>>;

    /// [`Door::send`] carrying the keys the write JUDGED, as it read them,
    /// in [`boss_jobs::step_metadata_write::EXPECT_HEADER`] (backlog
    /// cd1f68c6). A door that cannot carry them refuses and sends
    /// nothing: a write that asked to be judged never lands unjudged.
    async fn send_expecting(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        expect: &serde_json::Map<String, Value>,
    ) -> Result<Option<Value>> {
        let _ = (method, body, expect);
        bail!("this door cannot carry the keys a write judged, so {path} was not written")
    }
}

/// What a judged step-metadata write came to: it landed, or the review
/// step no longer read as judged and NOTHING was written (409
/// `step_changed`). The caller says which hold moved, in its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Judged {
    Written,
    Moved,
}

/// The step merge door, judged (backlog cd1f68c6): `body` lands on
/// `job_id`'s step `step_id` only while that step's metadata still reads
/// as `expect` under the write's row lock. Every client that decides a
/// hold write on one read and sends it later writes through here —
/// `boss rerail --finish` carrying a review hold to the refreshed head,
/// the strike release's lift of a red-train hold (backlog df57ede3).
/// The step race is answered as [`Judged::Moved`]; every other refusal
/// is an error, as the plain door's.
pub(crate) async fn patch_step_metadata_expecting(
    door: &dyn Door,
    job_id: &str,
    step_id: &str,
    body: Value,
    expect: &serde_json::Map<String, Value>,
) -> Result<Judged> {
    let path = format!("/api/jobs/{job_id}/steps/{step_id}/metadata");
    match door
        .send_expecting(reqwest::Method::PATCH, &path, Some(body), expect)
        .await
    {
        Ok(_) => Ok(Judged::Written),
        Err(e) if crate::dispatch::lost_the_step_race(&e) => Ok(Judged::Moved),
        Err(e) => Err(e),
    }
}

/// The operator's door: `crate::sor_client::api`, signed as the actor running
/// the verb.
pub(crate) struct Http<'a>(pub(crate) &'a crate::machine_http::MachineClient);

#[async_trait::async_trait]
impl Door for Http<'_> {
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Option<Value>> {
        crate::sor_client::api(self.0, method, path, body).await
    }

    async fn send_expecting(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        expect: &serde_json::Map<String, Value>,
    ) -> Result<Option<Value>> {
        crate::sor_client::api_expecting(self.0, method, path, body, expect).await
    }
}

/// The signed wire — the same actor rule as [`Http`], at an explicit
/// base, which is what lets a test drive the writer against a real
/// router on a local socket.
#[async_trait::async_trait]
impl Door for crate::steps::Wire {
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Option<Value>> {
        self.call(method, path, body).await
    }

    async fn send_expecting(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
        expect: &serde_json::Map<String, Value>,
    ) -> Result<Option<Value>> {
        self.call_expecting(method, path, body, expect).await
    }
}

pub(crate) async fn read_via(door: &dyn Door, id: &str) -> Result<Value> {
    door.send(reqwest::Method::GET, &format!("/api/jobs/{id}"), None)
        .await?
        .with_context(|| format!("car {id} read back empty"))
}

/// Put back what the retirement took off, judged
/// ([`car_retire::RetireWrites::put_back`], the one plan `boss car
/// retire` shares with `jobs.retire_folded_cars`, backlog 6e6ab9ac (c)),
/// and say what the record now holds — never "put back" unless it was.
/// `lift` is the hold lift that landed, if one did.
async fn put_back(
    door: &dyn Door,
    id: &str,
    car_json: &Value,
    w: &car_retire::RetireWrites,
    lift: Option<&boss_jobs::car_fold::FoldWrites>,
) -> String {
    let Some(back) = w.put_back(car_json, lift, car_retire::Retirer::Person) else {
        return "nothing was taken off its review step".into();
    };
    match patch_step_metadata_expecting(door, id, &back.review_step, back.body, &back.expect).await
    {
        Ok(Judged::Written) => "what it took off the review step (hold, fold) was put back".into(),
        Ok(Judged::Moved) => "what it took off the review step was NOT put back: the step \
             changed since this retirement wrote it, and its new state stands — read the packet"
            .into(),
        Err(e) => format!(
            "what it took off the review step was NOT put back: {e:#} — the car may stand \
             unheld; hold it now (`boss hold`)"
        ),
    }
}

/// The writes, in the plan's one order
/// ([`car_retire::RetireWrites::in_order`]), then the read-back that is the
/// only confirmation: a 204 is a claim, the closed packet is the fact.
/// Shared with `boss prove --disproved` (08664157), whose writes are the
/// same three in the same order; `verb` is who prints the confirmation.
pub(crate) async fn apply(
    http: &crate::machine_http::MachineClient,
    id: &str,
    car_json: &Value,
    w: &car_retire::RetireWrites,
    slug: &str,
    verb: &str,
) -> Result<()> {
    apply_via(&Http(http), id, car_json, w, slug, verb).await
}

/// [`apply`] through any [`Door`] — `boss car unland` and the
/// conductor's merge-lost arm close a car through `unlanded` with these
/// same writes (backlog f9256445).
pub(crate) async fn apply_via(
    door: &dyn Door,
    id: &str,
    car_json: &Value,
    w: &car_retire::RetireWrites,
    slug: &str,
    verb: &str,
) -> Result<()> {
    use car_retire::RetireWrite;
    use reqwest::Method;
    // What a refusal after the fold's end says of it.
    let fold_ended = if w.unfold.is_some() {
        " and the fold it read was ended"
    } else {
        ""
    };
    let mut lifted = None;
    // The order is the plan's, shared with `jobs.retire_folded_cars`
    // (6e6ab9ac (c)); what each failure means to a person is said here.
    for write in w.in_order(car_json, car_retire::Retirer::Person) {
        match write {
            RetireWrite::Evidence(outcome) => {
                door.send(
                    Method::PATCH,
                    &outcome.merge_path(id),
                    Some(outcome.metadata.clone()),
                )
                .await
                .context("recording the evidence on the terminal")?;
            }
            // A folded car's hold is lifted by no release (design 2f75d67d
            // Q1), so its retirement ends the fold first, on the record
            // (6e6ab9ac) — ONLY the fold it read: the write is judged on
            // that fold's keys, so a newer fold committed since is refused
            // here and stands (review 8d84d014 F2).
            RetireWrite::Unfold(unfold) => {
                match patch_step_metadata_expecting(
                    door,
                    id,
                    &unfold.review_step,
                    unfold.body,
                    &unfold.expect,
                )
                .await
                // An answer that never came is no proof the write did not
                // commit (review ecb0a95f N3): say what is known, and where
                // to read the rest.
                .context(
                    "ending the car's fold before its hold comes off (the evidence on the \
                     terminal landed; the fold's end may have landed — read the packet)",
                )? {
                    Judged::Written => {}
                    Judged::Moved => bail!(
                        "car {id}'s fold changed since it was read — undone, or a newer fold \
                         committed — so this retirement did not end it and nothing but the \
                         evidence on the `{slug}` terminal was written. Read the packet, then \
                         retire again (review 8d84d014 F2)."
                    ),
                }
            }
            // Judged on the hold as read and on there being NO fold — the
            // one just ended, or none — so a fold committed after the read
            // keeps its hold (review 8d84d014 F2).
            RetireWrite::LiftHold(lift) => {
                match patch_step_metadata_expecting(
                    door,
                    id,
                    &lift.review_step,
                    lift.body.clone(),
                    &lift.expect,
                )
                .await
                .with_context(|| {
                    format!(
                        "releasing the hold (the evidence on the terminal landed{fold_ended}; \
                         the release may have landed — read the packet)"
                    )
                })? {
                    Judged::Written => lifted = Some(lift),
                    Judged::Moved => {
                        let back = put_back(door, id, car_json, w, None).await;
                        bail!(
                            "car {id}'s hold or fold changed since it was read, so its hold was \
                             not lifted. The evidence on the `{slug}` terminal \
                             landed{fold_ended}; {back}. Read the packet, then retire again."
                        );
                    }
                }
            }
            RetireWrite::Marker(marker) => {
                if let Err(e) = door
                    .send(
                        Method::PATCH,
                        &format!("/api/jobs/{id}/metadata"),
                        Some(marker.clone()),
                    )
                    .await
                {
                    // Put the brake back on: a released duplicate with no
                    // terminal would board the next train and red it on an
                    // empty diff.
                    let back = put_back(door, id, car_json, w, lifted.as_ref()).await;
                    return Err(e.context(format!("setting the terminal's marker ({back})")));
                }
            }
            // The marker readied the terminal; the dispatcher completes a
            // ready outcome on its own, so it may already be done. Complete
            // it here only if it is not — and judge by the read-back below
            // either way.
            RetireWrite::Complete(outcome) => {
                if !w.completed(&read_via(door, id).await?)
                    && let Err(e) = door
                        .send(
                            Method::PUT,
                            &outcome.status_path(id),
                            Some(outcome.status_body.clone()),
                        )
                        .await
                {
                    println!("  completing `{slug}` answered {e} — reading the car to see who did");
                }
            }
        }
    }
    let after = read_via(door, id).await?;
    let outcome = after.pointer("/metadata/outcome").and_then(Value::as_str);
    if after.get("status").and_then(Value::as_str) != Some("closed") || outcome != Some(slug) {
        bail!(
            "the writes were answered but car {id} reads {} with outcome {} — not closed \
             through `{slug}`. Nothing was rolled back: read the packet.",
            after.get("status").and_then(Value::as_str).unwrap_or("?"),
            outcome.unwrap_or("none")
        );
    }
    println!(
        "{verb}: car {} closed through `{slug}`{} — confirmed by reading it back",
        &id[..8.min(id.len())],
        if lifted.is_some() {
            ", hold released"
        } else {
            ""
        }
    );
    Ok(())
}

/// What a retirement does NOT do, said rather than left to be found.
fn notes(c: &Value, r: &Retirement, cross_item: bool) {
    if let Some(item) = md(c, car::BACKLOG_ITEM) {
        match r {
            Retirement::SupersededBy { .. } if cross_item => println!(
                "  note: item {} does NOT ride on — the successor answers another item. \
                 It stays open, annotated, for its own triage to close.",
                &item[..8.min(item.len())]
            ),
            Retirement::CarriedBy { .. } => println!(
                "  note: this car named item {} as its closing edge. The arrival rule fires on \
                 `merged` only, so the item is NOT closed by this — it closes with its \
                 carrier's, or through its own triage.",
                &item[..8.min(item.len())]
            ),
            Retirement::SupersededBy { .. } => println!(
                "  note: item {} rides on with the successor.",
                &item[..8.min(item.len())]
            ),
            Retirement::Rejected { .. } => {}
        }
    }
    // A rejected car's item may be either edge; the annotation above
    // named it. It stays open for another approach or its own triage.
    if let Retirement::Rejected { .. } = r
        && let Some(item) = md(c, car::BACKLOG_ITEM).or_else(|| md(c, car::PARTIAL_ITEM))
    {
        println!(
            "  note: item {} stays OPEN — a rejected approach answers nothing. Its next car, \
             or its own triage, closes it.",
            &item[..8.min(item.len())]
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    pub(crate) fn head_for_exact_ref_test(branch: &str) -> anyhow::Result<String> {
        super::twin_head(std::path::Path::new("."), &serde_json::json!({}), branch)
    }
    use super::*;
    use serde_json::json;

    fn commit(sha: &str, patch: Option<&str>, authored: &str, subject: &str) -> Commit {
        Commit {
            sha: sha.into(),
            patch_id: patch.map(str::to_string),
            authored: authored.into(),
            subject: subject.into(),
        }
    }

    const DAVID: &str = "David Auld <d@x> 1790262633";

    /// REVIEW 8d84d014 F2: what a retirement of a FOLDED, held car writes
    /// to take its brake off, and to put it back, is judged. The hold
    /// clear is judged on the hold as read and on NO fold, so a fold
    /// committed after the read keeps its hold; the put-back restores the
    /// hold and the fold it ended only while the review step reads as the
    /// retirement left it, so a newer fold is never overwritten by this
    /// read's.
    #[test]
    fn a_retirements_hold_clear_and_put_back_are_judged() {
        use boss_jobs::car_fold::{FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS, FOLDED_INTO, UNFOLDED};
        let carrier = "a4d3f84e-0000-4000-8000-000000000000";
        let car = json!({
            "id": "ade746a1-0000-4000-8000-000000000000", "status": "open",
            "workflow_version": 2, "metadata": {"branch": "fix/x"},
            "steps": [
                {"id": "s-build", "spec_slug": "build", "title": car::BUILD,
                 "status": "completed"},
                {"id": "s-review", "spec_slug": "review", "title": car::REVIEW,
                 "status": "ready", "metadata": {
                    "hold": "folded into car a4d3f84e", FOLDED_INTO: carrier,
                    FOLD_EVIDENCE: "1 commit(s) carried", FOLD_CLAIM: "t1",
                    FOLD_HEADS: {"source": "s", "carrier": "h"}}},
                {"id": "s-twin", "spec_slug": car_retire::LANDED_TWIN_SLUG,
                 "title": car_retire::LANDED_TWIN, "status": "pending"},
            ],
        });
        let w = car_retire::retire_writes(
            &car,
            &Retirement::CarriedBy {
                by: carrier.into(),
                evidence: "1 commit(s) carried by car a4d3f84e".into(),
            },
        )
        .unwrap();
        let unfold = w.unfold.clone().expect("the fold it read is ended, judged");
        assert_eq!(unfold.expect[FOLDED_INTO], json!(carrier));
        assert_eq!(unfold.expect[FOLD_CLAIM], json!("t1"));

        // The person's lift, from the plan it shares with the machine
        // (backlog 6e6ab9ac (c)): the release door's own body, judged on
        // the hold as read and on NO fold.
        let lift = w
            .hold_lift(&car, car_retire::Retirer::Person)
            .expect("a held car's hold is lifted");
        assert_eq!(lift.review_step, "s-review");
        assert_eq!(lift.body, crate::steps::release_patch_body());
        let cleared = &lift.expect;
        assert_eq!(cleared["hold"], json!("folded into car a4d3f84e"));
        assert_eq!(cleared[FOLDED_INTO], Value::Null, "{cleared:?}");

        let back = w
            .put_back(&car, Some(&lift), car_retire::Retirer::Person)
            .unwrap();
        let (review, body, expect) = (back.review_step, back.body, back.expect);
        assert_eq!(review, "s-review");
        assert_eq!(body["hold"], json!("folded into car a4d3f84e"));
        assert_eq!(body[FOLDED_INTO], json!(carrier));
        assert_eq!(body[FOLD_CLAIM], json!("t1"));
        assert_eq!(body[UNFOLDED], Value::Null, "{body}");
        for key in ["hold", FOLDED_INTO, FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS] {
            assert_eq!(expect.get(key), Some(&Value::Null), "{key}: {expect:?}");
        }
        assert_eq!(expect[UNFOLDED], unfold.body[UNFOLDED]);
        // Only the fold, when the hold was never lifted.
        let back = w.put_back(&car, None, car_retire::Retirer::Person).unwrap();
        assert!(back.body.get("hold").is_none() && !back.expect.contains_key("hold"));
    }

    /// THE FOUR CARS' SHAPES, MEASURED 2026-09-24. One commit whose
    /// patch the carrier holds (the device-shop residue), one replayed
    /// with a conflict resolved (car D inside car E), one not carried.
    #[test]
    fn a_commit_is_carried_by_patch_or_by_its_authored_identity() {
        let twin = [
            commit("5cca34cc", Some("p-residue"), DAVID, "Retire the residue"),
            commit(
                "697951cd",
                Some("p-d"),
                DAVID,
                "Give each IT region its own page",
            ),
            commit(
                "deadbeef",
                Some("p-x"),
                DAVID,
                "Something only this car did",
            ),
        ];
        let carrier = [
            commit("91e5d92e", Some("p-residue"), DAVID, "Retire the residue"),
            commit(
                "2213c8f7",
                Some("p-d-resolved"),
                DAVID,
                "Give each IT region its own page",
            ),
        ];
        let judged = judge(&twin, &carrier, None);
        assert!(matches!(&judged[0], Carried::Identical { carrier, .. } if carrier == "91e5d92e"));
        assert!(matches!(&judged[1], Carried::Replayed { carrier, .. } if carrier == "2213c8f7"));
        assert!(matches!(&judged[2], Carried::Missing(c) if c.sha == "deadbeef"));
    }

    /// Backlog 652ae864: a retirement releases its branch only on a
    /// proof the machine made alone — every commit identical by patch or
    /// in main's own tree. A replay or a net diff the operator ACCEPTED
    /// is a judgement that the work landed, and the branch holds the
    /// car's own version of the files that differ, so it is kept.
    #[test]
    fn only_a_machine_proof_records_the_head_the_conductor_may_release() {
        let t = commit("aaaa0001", Some("p1"), DAVID, "Fix the thing");
        let identical = Carried::Identical {
            twin: t.clone(),
            carrier: "bbbb0001".into(),
        };
        let in_tree = Carried::InMainTree {
            twin: t.clone(),
            tree: "tree0001".into(),
        };
        let replayed = Carried::Replayed {
            twin: t.clone(),
            carrier: "bbbb0002".into(),
            differing: vec!["a.rs".into()],
        };
        let net = Carried::NetDiffers {
            twin: t.clone(),
            files: vec!["a.rs".into()],
        };
        assert!(machine_proven(&[identical.clone(), in_tree.clone()]));
        assert!(!machine_proven(&[identical.clone(), replayed]));
        assert!(!machine_proven(&[in_tree, net]));
        assert!(!machine_proven(&[Carried::Missing(t)]));
        assert!(!machine_proven(&[]), "no commits proves nothing");

        let marker = json!({"landed_twin": "true", "carried_by": "fix/c"});
        assert_eq!(
            with_retired_head(marker.clone(), Some("cafe0001")),
            json!({"landed_twin": "true", "carried_by": "fix/c", "retired_head": "cafe0001"})
        );
        assert_eq!(with_retired_head(marker.clone(), None), marker);
    }

    /// A different author, or the same author at a different second, is
    /// a different commit — the identity match is exact.
    #[test]
    fn a_similar_commit_by_subject_alone_is_not_carried() {
        let twin = [commit("aaaa0001", Some("p1"), DAVID, "Fix the thing")];
        for other in [
            commit(
                "bbbb0001",
                Some("p2"),
                "David Auld <d@x> 1790262634",
                "Fix the thing",
            ),
            commit(
                "bbbb0002",
                Some("p2"),
                "Someone <s@x> 1790262633",
                "Fix the thing",
            ),
        ] {
            assert!(matches!(
                judge(&twin, &[other], None)[0],
                Carried::Missing(_)
            ));
        }
        // No patch at all never matches by patch-id.
        let empty = [commit("aaaa0002", None, DAVID, "Empty")];
        let other = [commit("bbbb0003", None, "X <x@x> 1", "Other")];
        assert!(matches!(
            judge(&empty, &other, None)[0],
            Carried::Missing(_)
        ));
    }

    /// NO EVIDENCE IS NOT A PASS: a missing commit refuses, by name; a
    /// replay refuses until accepted, naming the files; an empty list
    /// refuses.
    #[test]
    fn the_verdict_refuses_a_missing_commit_and_an_unaccepted_replay() {
        let t = commit("697951cd11", Some("p"), DAVID, "Give each region a page");
        let missing = [Carried::Missing(t.clone())];
        let e = verdict(&missing, true, false).unwrap_err();
        assert!(e.contains("697951cd Give each region a page"), "{e}");
        assert!(e.contains("NOT carried"), "{e}");

        let replay = [Carried::Replayed {
            twin: t.clone(),
            carrier: "2213c8f7aa".into(),
            differing: vec!["apps/web/src/it/yard/MapPage.svelte".into()],
        }];
        let e = verdict(&replay, false, false).unwrap_err();
        assert!(e.contains("MapPage.svelte"), "{e}");
        assert!(e.contains("--accept-replay"), "{e}");
        assert!(verdict(&replay, true, false).is_ok());

        let identical = [Carried::Identical {
            twin: t,
            carrier: "91e5d92e".into(),
        }];
        assert!(verdict(&identical, false, false).is_ok());
        assert!(verdict(&[], true, false).is_err());
    }

    /// The evidence names the carrier and every commit's match — and
    /// who accepted a replay.
    #[test]
    fn the_evidence_names_each_match_and_who_accepted_a_replay() {
        let t = commit("697951cd11", Some("p-abcdef12"), DAVID, "s");
        let e = evidence(
            "car 6a113231 (feat/e, merged as d013ec41e555, boarded ed8a341c)",
            &[
                Carried::Identical {
                    twin: t.clone(),
                    carrier: "91e5d92e".into(),
                },
                Carried::Replayed {
                    twin: t,
                    carrier: "2213c8f7".into(),
                    differing: vec!["MapPage.svelte".into()],
                },
            ],
            Some("claude@algedonic.dev"),
            None,
        );
        assert!(e.starts_with("2 commit(s) carried by car 6a113231"), "{e}");
        assert!(e.contains("697951cd = 91e5d92e (patch-id p-abcdef)"), "{e}");
        assert!(
            e.contains("697951cd ~ 2213c8f7 (same authored commit, replayed; patch differs in MapPage.svelte; accepted by claude@algedonic.dev)"),
            "{e}"
        );
    }

    fn landed(id: &str, branch: &str, merge_ref: &str) -> Value {
        json!({"id": id, "status": "closed",
               "metadata": {"branch": branch, "outcome": "merged", "merged": "true",
                            "merge_ref": merge_ref, "boarded_head": "ed8a341c"}})
    }

    /// A carrier by branch is its landed car; by merge sha, every landed
    /// car that records it. A car that has not landed is refused.
    #[test]
    fn a_carrier_is_a_landed_car_named_by_branch_or_by_its_merge() {
        let cars = [
            landed("6a113231-e", "feat/e", "d013ec41e555"),
            landed("8755e8ce-r", "feat/refurb", "d013ec41e555"),
            landed("a2838fe0-o", "feat/older", "f170eb49548c"),
            json!({"id": "d4439bcf-g", "status": "open", "metadata": {"branch": "feat/g"}}),
        ];
        let by_branch = carriers(&cars, "feat/e", None).unwrap();
        assert_eq!(by_branch.len(), 1);
        assert_eq!(by_branch[0]["id"], "6a113231-e");

        let sha = "d013ec41e5550000000000000000000000000000";
        let by_sha = carriers(&cars, "d013ec41", Some(sha)).unwrap();
        assert_eq!(by_sha.len(), 2, "both cars of the train that landed it");

        let e = carriers(&cars, "feat/g", None).unwrap_err();
        assert!(e.contains("has not landed"), "{e}");
        let e = carriers(&cars, "feat/nowhere", None).unwrap_err();
        assert!(e.contains("neither the branch of a landed car"), "{e}");
        let e = carriers(&cars, "abc", Some("abc1230000")).unwrap_err();
        assert!(e.contains("no landed car records"), "{e}");
    }

    /// The carrier's commits are read from the head it BOARDED.
    #[test]
    fn a_carriers_head_is_the_head_it_boarded() {
        assert_eq!(
            carried_head(&landed("x", "feat/e", "d013")).as_deref(),
            Some("ed8a341c")
        );
    }

    fn open_car(id: &str, branch: &str, item: Option<(&str, &str)>) -> Value {
        let mut c = json!({"id": id, "status": "open", "metadata": {"branch": branch}});
        if let Some((k, v)) = item {
            c["metadata"][k] = json!(v);
        }
        c
    }

    /// CAR G's SHAPE: replaced by its rebuild, the same partial item.
    #[test]
    fn a_successor_is_another_live_or_landed_car_for_the_same_item() {
        let item = ("partial_item", "c3105b2a-001d-4ae4-a172-5b7f8aba2598");
        let g = open_car("6c7c75f7-old", "feat/it-phone-strip-map", Some(item));
        let g2 = open_car("d4439bcf-new", "feat/it-phone-strip-map-2", Some(item));
        let s = judge_successor(&g, &g2, None).unwrap();
        let ev = &s.evidence;
        assert!(ev.contains("d4439bcf"), "{ev}");
        assert!(ev.contains("c3105b2a"), "{ev}");
        assert!(ev.contains("live"), "{ev}");
        assert_eq!(s.cross, None, "the same item is no cross-item link");

        assert!(judge_successor(&g, &g, None).is_err(), "not itself");
        let other = open_car(
            "e0000000-x",
            "feat/x",
            Some(("backlog_item", "99999999-0000")),
        );
        let e = judge_successor(&g, &other, None).unwrap_err();
        assert!(e.contains("same item"), "{e}");
        let none = open_car("f0000000-y", "feat/y", None);
        assert!(judge_successor(&g, &none, None).is_err());
        let mut spent = g2.clone();
        spent["status"] = json!("closed");
        spent["metadata"]["outcome"] = json!("abandoned");
        let e = judge_successor(&g, &spent, None).unwrap_err();
        assert!(e.contains("spent car"), "{e}");
    }

    /// CAR 541c8c8d's SHAPE (backlog a7d03f4a): its work reached main
    /// through car 1494f674 under a LATER item, re-scoped by design. The
    /// same-item rule refuses it — rightly, by default — and the refusal
    /// names the one door that admits it, a recorded why.
    #[test]
    fn a_successor_under_another_item_is_refused_without_a_why_and_names_the_flag() {
        let twin = open_car(
            "541c8c8d-twin",
            "feat/claims-by-station",
            Some(("backlog_item", "baac0b65-0000-0000-0000-000000000000")),
        );
        let succ = open_car(
            "1494f674-succ",
            "feat/station-tree-claims",
            Some(("backlog_item", "5662d4b6-0000-0000-0000-000000000000")),
        );
        let e = judge_successor(&twin, &succ, None).unwrap_err();
        assert!(e.contains("baac0b65") && e.contains("5662d4b6"), "{e}");
        assert!(
            e.contains("--other-item-why"),
            "the refusal names the door: {e}"
        );
    }

    #[test]
    fn a_successor_under_another_item_is_accepted_with_a_why_and_both_items_on_the_record() {
        let twin = open_car(
            "541c8c8d-twin",
            "feat/claims-by-station",
            Some(("backlog_item", "baac0b65-0000-0000-0000-000000000000")),
        );
        let mut succ = open_car(
            "1494f674-succ",
            "feat/station-tree-claims",
            Some(("backlog_item", "5662d4b6-0000-0000-0000-000000000000")),
        );
        succ["status"] = json!("closed");
        succ["metadata"]["outcome"] = json!("merged");
        let why = "review a8ec6caa: main delivers the claim behaviour through 1494f674";
        let s = judge_successor(
            &twin,
            &succ,
            Some(OtherItem {
                why,
                actor: "agent-claude",
            }),
        )
        .unwrap();
        let ev = &s.evidence;
        for want in [
            "1494f674",
            "baac0b65",
            "5662d4b6",
            "landed",
            why,
            "agent-claude",
        ] {
            assert!(ev.contains(want), "evidence names {want}: {ev}");
        }
        let cross = s.cross.clone().expect("a cross-item link");
        assert_eq!(cross.twin_item, "baac0b65-0000-0000-0000-000000000000");
        assert_eq!(cross.successor_item, "5662d4b6-0000-0000-0000-000000000000");

        // The car records the link; the twin's ITEM is annotated, not closed.
        let m = cross.car_marker();
        assert_eq!(m["superseded_by_item"], json!(cross.successor_item));
        assert_eq!(m["supersede_why"], json!(why));
        let (item, body) = cross.item_annotation("1494f674-succ");
        assert_eq!(item, "baac0b65-0000-0000-0000-000000000000");
        assert_eq!(
            body,
            json!({
                "superseded_by_item": "5662d4b6-0000-0000-0000-000000000000",
                "superseded_by_car": "1494f674-succ",
            })
        );
        assert!(
            body.get("status").is_none(),
            "this verb does not close the item"
        );
    }

    #[test]
    fn a_why_admits_no_spent_successor_no_itself_and_no_itemless_car() {
        let twin = open_car(
            "541c8c8d-twin",
            "feat/a",
            Some(("backlog_item", "baac0b65-0000")),
        );
        let ok = || {
            Some(OtherItem {
                why: "re-scoped by design",
                actor: "op",
            })
        };
        let mut spent = open_car(
            "1494f674-succ",
            "feat/b",
            Some(("backlog_item", "5662d4b6")),
        );
        spent["status"] = json!("closed");
        spent["metadata"]["outcome"] = json!("abandoned");
        let e = judge_successor(&twin, &spent, ok()).unwrap_err();
        assert!(e.contains("spent car"), "{e}");
        assert!(judge_successor(&twin, &twin, ok()).is_err(), "not itself");
        let none = open_car("f0000000-y", "feat/y", None);
        let e = judge_successor(&twin, &none, ok()).unwrap_err();
        assert!(e.contains("do not both name an item"), "{e}");
        // A blank why is no why.
        let other = open_car("e0000000-x", "feat/x", Some(("backlog_item", "99999999")));
        let blank = Some(OtherItem {
            why: "  ",
            actor: "op",
        });
        assert!(judge_successor(&twin, &other, blank).is_err());
        // A why on a SAME-item successor records a link that is not one.
        let same = open_car(
            "d0000000-z",
            "feat/z",
            Some(("backlog_item", "baac0b65-0000")),
        );
        let e = judge_successor(&twin, &same, ok()).unwrap_err();
        assert!(e.contains("same item"), "{e}");
    }

    /// A REAL REPOSITORY, the measured shape: a twin branch of two
    /// commits; a carrier that cherry-picked the first unchanged and
    /// replayed the second with a conflict resolved in one file; a train
    /// that squash-merged the carrier. The first is carried by patch,
    /// the second by identity with that one file named — and a third
    /// commit nobody carried is missing.
    #[test]
    fn a_real_replay_is_read_from_git_as_the_same_commit_with_one_file_different() {
        let root = boss_testing::scratch::scratch_dir("car-retire-replay");
        let g = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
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
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&root.join(rel), body);
        g(&["init", "-q", "-b", "main"]);
        w("base.rs", "base\n");
        w("map.svelte", "one\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);

        g(&["checkout", "-q", "-b", "twin"]);
        w("region.ts", "export const r = 1;\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: region page"]);
        w("map.svelte", "one\ntwin\n");
        w("board.svelte", "board\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: mount it"]);
        let twin_head = g(&["rev-parse", "HEAD"]);
        w("orphan.rs", "only here\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: nobody carried this"]);
        let orphan_head = g(&["rev-parse", "HEAD"]);

        g(&["checkout", "-q", "-b", "carrier", "main"]);
        w("map.svelte", "one\ncarrier\n");
        g(&["commit", "-qam", "carrier: its own change"]);
        g(&["cherry-pick", &format!("{twin_head}~1")]);
        // The replay: the second commit conflicts on map.svelte, and the
        // resolution keeps both lines. --amend keeps the authored commit.
        let pick = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["cherry-pick", &twin_head])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .expect("git runs");
        assert!(!pick.status.success(), "the replay conflicts, as measured");
        w("map.svelte", "one\ncarrier\ntwin\n");
        g(&["add", "map.svelte"]);
        std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "core.editor=true", "cherry-pick", "--continue"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_EDITOR", "true")
            .output()
            .expect("git runs");
        let carrier_head = g(&["rev-parse", "HEAD"]);
        assert_ne!(carrier_head, twin_head);

        g(&["checkout", "-q", "main"]);
        g(&["merge", "-q", "--squash", "carrier"]);
        g(&["commit", "-qm", "train: carrier lands"]);
        let main = g(&["rev-parse", "HEAD"]);

        let repo = root.as_path();
        let mine = read_commits(repo, &orphan_head, &main).unwrap();
        assert_eq!(mine.len(), 3, "{mine:?}");
        let theirs = read_commits(repo, &carrier_head, &format!("{main}^1")).unwrap();
        assert_eq!(theirs.len(), 3, "{theirs:?}");

        let judged = with_differences(repo, judge(&mine, &theirs, None)).unwrap();
        assert!(
            matches!(&judged[0], Carried::Identical { .. }),
            "{judged:?}"
        );
        match &judged[1] {
            Carried::Replayed { differing, .. } => {
                assert_eq!(differing, &vec!["map.svelte".to_string()], "{judged:?}")
            }
            other => panic!("the conflicted pick is a replay: {other:?}"),
        }
        assert!(matches!(&judged[2], Carried::Missing(c) if c.sha == orphan_head));
        let e = verdict(&judged, true, false).unwrap_err();
        assert!(e.contains("twin: nobody carried this"), "{e}");
        // Without the orphan, the replay alone asks for acceptance.
        let e = verdict(&judged[..2], false, false).unwrap_err();
        assert!(e.contains("map.svelte"), "{e}");
        assert!(verdict(&judged[..2], true, false).is_ok());
    }

    fn whole(on_main: bool, conflicted: &[&str], differing: &[&str]) -> WholeTree {
        WholeTree {
            main_tree: "9c5066b4aaaa".into(),
            merged_tree: if on_main {
                "9c5066b4aaaa".into()
            } else {
                "1234abcd0000".into()
            },
            conflicted: conflicted.iter().map(|s| s.to_string()).collect(),
            differing: differing.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// CAR 8df80582's SHAPE, MEASURED 2026-09-25 (backlog 2b198cac): the
    /// carrier squashed the car's diff into its OWN commit, so no carrier
    /// commit holds either car commit's patch or authored identity. When
    /// merging the car's head into main writes main's own tree, the car's
    /// net work is on main — the machine proves it, no flag asked.
    #[test]
    fn a_commit_no_carrier_commit_holds_is_carried_when_merging_the_car_writes_mains_tree() {
        let twin = [
            commit(
                "270b19fb",
                Some("p-freeze"),
                DAVID,
                "A terminal step freezes",
            ),
            commit(
                "52bcb1a9",
                Some("p-actor"),
                DAVID,
                "A completion names its actor",
            ),
        ];
        let carrier = [commit(
            "e341f7cd",
            Some("p-cas"),
            DAVID,
            "A stale step write is refused by row version",
        )];
        // Without the whole tree, nothing matches — the refusal that
        // stranded the car.
        assert!(
            judge(&twin, &carrier, None)
                .iter()
                .all(|c| matches!(c, Carried::Missing(_)))
        );
        let on_main = whole(true, &[], &[]);
        let judged = judge(&twin, &carrier, Some(&on_main));
        assert!(
            judged
                .iter()
                .all(|c| matches!(c, Carried::InMainTree { tree, .. } if tree == "9c5066b4aaaa")),
            "{judged:?}"
        );
        assert!(verdict(&judged, false, false).is_ok());
        let e = evidence("car 6ec22d71", &judged, None, None);
        assert!(e.contains("270b19fb in main's tree 9c5066b4"), "{e}");
        assert!(e.contains("writes main's own tree"), "{e}");

        // The per-commit proof still wins where it exists: a commit the
        // carrier holds by patch stays Identical.
        let mixed = judge(
            &twin,
            &[commit("91e5d92e", Some("p-freeze"), DAVID, "x")],
            Some(&on_main),
        );
        assert!(matches!(&mixed[0], Carried::Identical { .. }), "{mixed:?}");
        assert!(matches!(&mixed[1], Carried::InMainTree { .. }), "{mixed:?}");
    }

    /// NO EVIDENCE IS NOT A PASS: when the merge conflicts, or is clean
    /// but writes a tree that is not main's, the machine cannot prove the
    /// net work landed. The refusal names every file and the flag; the
    /// flag's acceptance goes on the record with who gave it.
    #[test]
    fn a_car_whose_merge_into_main_differs_is_refused_until_the_operator_accepts_the_files() {
        let twin = [commit(
            "52bcb1a9",
            Some("p"),
            DAVID,
            "A completion names its actor",
        )];
        let differs = whole(
            false,
            &["crates/core/boss-dispatcher/src/dispatcher.rs"],
            &["crates/core/boss-dispatcher/src/dispatcher.rs", "orphan.rs"],
        );
        let judged = judge(&twin, &[], Some(&differs));
        match &judged[0] {
            Carried::NetDiffers { files, .. } => assert_eq!(
                files,
                &vec![
                    "crates/core/boss-dispatcher/src/dispatcher.rs (conflict)".to_string(),
                    "orphan.rs".to_string()
                ]
            ),
            other => panic!("a differing merge is NetDiffers: {other:?}"),
        }
        let e = verdict(&judged, true, false).unwrap_err();
        assert!(e.contains("dispatcher.rs (conflict)"), "{e}");
        assert!(e.contains("orphan.rs"), "{e}");
        assert!(e.contains("--accept-net-diff"), "{e}");
        assert!(e.contains("52bcb1a9 A completion names its actor"), "{e}");
        // --accept-replay is a different judgement and does not stand in.
        assert!(verdict(&judged, true, false).is_err());
        assert!(verdict(&judged, false, true).is_ok());

        let ev = evidence("car 6ec22d71", &judged, None, Some("claude@algedonic.dev"));
        assert!(ev.contains("orphan.rs"), "{ev}");
        assert!(ev.contains("accepted by claude@algedonic.dev"), "{ev}");
        // Accepting a replay does not read as accepting the net diff.
        let ev = evidence("car 6ec22d71", &judged, Some("claude@algedonic.dev"), None);
        assert!(!ev.contains("accepted by"), "{ev}");
    }

    fn fixture(name: &str) -> (std::path::PathBuf, impl Fn(&[&str]) -> String) {
        let root = boss_testing::scratch::scratch_dir(name);
        let at = root.clone();
        let g = move |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&at)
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
        (root, g)
    }

    /// A REAL REPOSITORY, the squashed-carrier shape of car 8df80582: a
    /// twin of two commits, the second rewriting part of the first; a
    /// carrier cut from main that holds the twin's NET content inside its
    /// own single commit; a train that squash-merged the carrier; then
    /// main moving on. No commit matches, and the whole tree proves it.
    /// Two controls, each a shape the arm must NOT bless: work nobody
    /// carried (a clean merge whose tree is not main's), and main having
    /// rewritten a line the twin added (a conflict) — each named by file.
    #[test]
    fn a_squashed_carrier_is_proven_by_the_whole_tree_and_unlanded_work_is_named() {
        let (root, g) = fixture("car-retire-squashed");
        let w = |rel: &str, body: &str| boss_testing::scratch::write_file(&root.join(rel), body);
        g(&["init", "-q", "-b", "main"]);
        w("steps.rs", "fn a() {}\n");
        w("dispatcher.rs", "use super::{a};\n\nfn d() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "base"]);

        g(&["checkout", "-q", "-b", "twin"]);
        w("steps.rs", "fn a() {}\nfn freeze() { 1 }\n");
        w("steps_test.rs", "#[test] fn frozen() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: a terminal step freezes"]);
        w("steps.rs", "fn a() {}\nfn freeze() { 2 }\n");
        w("dispatcher.rs", "use super::{a, finished};\n\nfn d() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: a completion names its actor"]);
        let twin_head = g(&["rev-parse", "HEAD"]);

        // The carrier: cut from main, the twin's net content plus its own
        // change, ONE commit — what a squash onto the twin leaves.
        g(&["checkout", "-q", "-b", "carrier", "main"]);
        w("steps.rs", "fn a() {}\nfn freeze() { 2 }\n");
        w("steps_test.rs", "#[test] fn frozen() {}\n");
        w("dispatcher.rs", "use super::{a, finished};\n\nfn d() {}\n");
        w("postgres.rs", "fn cas() {}\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "carrier: a stale step write is refused"]);
        let carrier_head = g(&["rev-parse", "HEAD"]);
        g(&["checkout", "-q", "main"]);
        g(&["merge", "-q", "--squash", "carrier"]);
        g(&["commit", "-qm", "train: carrier lands"]);
        let merge = g(&["rev-parse", "HEAD"]);
        w("other.rs", "later\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "train: main moves on"]);
        let main = g(&["rev-parse", "HEAD"]);

        let repo = root.as_path();
        let mine = read_commits(repo, &twin_head, &main).unwrap();
        assert_eq!(mine.len(), 2, "{mine:?}");
        let theirs = read_commits(repo, &carrier_head, &format!("{merge}^1")).unwrap();
        assert_eq!(theirs.len(), 1, "{theirs:?}");
        assert!(
            judge(&mine, &theirs, None)
                .iter()
                .all(|c| matches!(c, Carried::Missing(_))),
            "per commit, nothing matches — the refusal that stranded the car"
        );

        let t = whole_tree(repo, &main, &twin_head).unwrap();
        assert!(t.on_main(), "{t:?}");
        assert_eq!(
            t.merged_tree,
            g(&["rev-parse", &format!("{main}^{{tree}}")])
        );
        let judged = judge(&mine, &theirs, Some(&t));
        assert!(
            judged
                .iter()
                .all(|c| matches!(c, Carried::InMainTree { .. })),
            "{judged:?}"
        );
        assert!(verdict(&judged, false, false).is_ok());

        // Control 1: a commit nobody carried. The merge is clean, and its
        // tree is not main's — the file is named, the flag is asked for.
        g(&["checkout", "-q", "twin"]);
        w("orphan.rs", "only here\n");
        g(&["add", "."]);
        g(&["commit", "-qm", "twin: nobody carried this"]);
        let orphan_head = g(&["rev-parse", "HEAD"]);
        let t = whole_tree(repo, &main, &orphan_head).unwrap();
        assert!(!t.on_main(), "{t:?}");
        assert!(t.conflicted.is_empty(), "{t:?}");
        assert_eq!(t.differing, vec!["orphan.rs".to_string()], "{t:?}");
        let mine = read_commits(repo, &orphan_head, &main).unwrap();
        let e = verdict(&judge(&mine, &theirs, Some(&t)), false, false).unwrap_err();
        assert!(e.contains("orphan.rs"), "{e}");
        assert!(e.contains("--accept-net-diff"), "{e}");

        // Control 2: main rewrapped the import the twin added (the
        // measured dispatcher.rs shape). The merge conflicts, by name.
        g(&["checkout", "-q", "main"]);
        w(
            "dispatcher.rs",
            "use super::{\n    a, finished, held,\n};\n\nfn d() {}\n",
        );
        g(&["commit", "-qam", "train: main rewraps the import"]);
        let main2 = g(&["rev-parse", "HEAD"]);
        let t = whole_tree(repo, &main2, &twin_head).unwrap();
        assert_eq!(t.conflicted, vec!["dispatcher.rs".to_string()], "{t:?}");
        let judged = judge(
            &read_commits(repo, &twin_head, &main2).unwrap(),
            &theirs,
            Some(&t),
        );
        let e = verdict(&judged, false, false).unwrap_err();
        assert!(e.contains("dispatcher.rs (conflict)"), "{e}");
        assert!(verdict(&judged, false, true).is_ok());

        // A ref that is not there is an error, never a verdict.
        assert!(whole_tree(repo, &main, "0000000000000000000000000000000000000000").is_err());
    }

    const CAR: &str = "4efa1607-aa75-4247-a598-89ae68be6e56";
    const RUN: &str = "1e70e4e6-a2da-40e5-9c37-daeffb395833";
    const DECISION: &str = "26da759c-f8e7-4518-bd75-7aee5a20b2f5";
    const ITEM: &str = "a053a052-12bc-429a-b0c5-68bce7857151";
    const REVIEWED: &str = "d3e3a5e61e26117152ebf60837ac2c9c90e797fd";
    const REPAIRED: &str = "0f4a90faae1569584476e8f283ff4b3a8005511e";

    /// Car 4efa1607 and its review as the record held them on 2026-12-13:
    /// held at review at the head its reviewer read, a partial item, and a
    /// reviewer run whose recorded verdict on this car is `changes` with
    /// three blocking findings. The decision is the approval the record
    /// lacked that day (review 4cfc2534 F1): one bound to this car, asking
    /// to withdraw it, answered `approved` by the person it was put to.
    fn rejected_shape() -> (Value, Value, Value) {
        let mut car = open_car(
            CAR,
            "fix/the-gate-refuses-a-commit-signed-as-another-seat",
            Some(("partial_item", ITEM)),
        );
        car["metadata"]["built_by"] = json!("agent-claude");
        car["steps"] = json!([
            {"id": "s-review", "spec_slug": "review", "title": "Review", "status": "active",
             "metadata": {"hold": "trust-boundary car: waits for its adversarial review",
                          "hold_sha": REVIEWED, "agent_run": RUN}},
            {"id": "s-abandoned", "spec_slug": "abandoned", "title": "Abandoned",
             "status": "pending"},
        ]);
        let review = json!({"id": RUN, "kind": "agent-run", "metadata": {"review": {
            "car": CAR,
            "branch": "fix/the-gate-refuses-a-commit-signed-as-another-seat",
            "reviewed_sha": REVIEWED,
            "verdict": "changes",
            "findings_items": [
                {"id": "F1", "severity": "blocking"}, {"id": "F2", "severity": "blocking"},
                {"id": "F3", "severity": "blocking"}, {"id": "F4", "severity": "advisory"},
            ],
        }}});
        let decision = json!({"id": DECISION, "kind": "approval", "status": "closed",
        "title": "Withdraw car 4efa1607?",
        "metadata": {"outcome": "approved", "action": "withdraw-car",
                     "source": {"kind": "car", "id": CAR},
                     "requester": "agent-claude-b", "opened_by": "agent-claude-b"},
        "steps": [
            {"id": "d-asked", "spec_slug": "asked", "title": "Asked",
             "status": "completed", "completed_by": "agent-claude-b"},
            {"id": "d-decide", "spec_slug": "decide", "title": "Answer the question",
             "status": "completed", "completed_by": "emp-david",
             "completed_at": "2026-12-13T01:20:00Z", "assignee_id": "emp-david",
             "metadata": {"verdict": "approved", "answer": "Yes"}},
        ]});
        (car, review, decision)
    }

    /// REVIEW 4cfc2534 F1: the decision is READ for what it decided. A
    /// packet that merely exists (the open backlog item the first cut
    /// accepted), an approval of something else, about another car, not
    /// yet or not `approved`, or answered by its own asker or by
    /// machinery, decides no withdrawal — each refused, naming why.
    #[test]
    fn a_decision_that_is_not_an_approved_withdrawal_of_this_car_is_refused() {
        let (car, review, decision) = rejected_shape();
        let why = "withdrawn";
        type Edit = fn(&mut Value);
        let cases: Vec<(&str, Edit)> = vec![
            ("not an approval", |d| {
                *d = json!({"id": DECISION, "kind": "backlog-item", "status": "open",
                    "title": "No door abandons a held car whose approach was rejected"})
            }),
            // Filing refuses an approval that names nobody (65396fb4).
            (
                "`boss job file --kind approval --decider <person> --source car:<car>`",
                |d| d["kind"] = json!("backlog-item"),
            ),
            ("asks `release`", |d| {
                d["metadata"]["action"] = json!("release")
            }),
            ("asks `none recorded`", |d| {
                d["metadata"].as_object_mut().unwrap().remove("action");
            }),
            ("about car c1da9891", |d| {
                d["metadata"]["source"]["id"] = json!("c1da9891-0000-0000-0000-000000000000")
            }),
            ("names no car", |d| {
                d["metadata"].as_object_mut().unwrap().remove("source");
            }),
            ("is open", |d| d["status"] = json!("open")),
            ("closed `declined`", |d| {
                d["metadata"]["outcome"] = json!("declined")
            }),
            ("answered `declined`", |d| {
                d["steps"][1]["metadata"]["verdict"] = json!("declined")
            }),
            ("decide step is active", |d| {
                d["steps"][1]["status"] = json!("active")
            }),
            ("answered by no one", |d| {
                d["steps"][1]["completed_by"] = Value::Null
            }),
            ("by machinery", |d| {
                d["steps"][1]["completed_by"] = json!("automation:rule:complete-marker");
                d["steps"][1]["assignee_id"] = Value::Null;
            }),
            ("its own asker", |d| {
                d["steps"][1]["completed_by"] = json!("agent-claude-b");
                d["steps"][1]["assignee_id"] = Value::Null;
            }),
            ("put to emp-david", |d| {
                d["steps"][1]["completed_by"] = json!("agent-codex")
            }),
        ];
        for (want, edit) in cases {
            let mut d = decision.clone();
            edit(&mut d);
            let e = judge_rejection(&car, &review, &d, why).expect_err(want);
            assert!(e.contains(want), "{want}: {e}");
        }
    }

    /// REVIEW 4cfc2534 F2: a repaired car keeps its id while its head
    /// moves, and its review hold follows the head. A `changes` review of
    /// the OLD head is superseded — refused; so is a review the car's
    /// review step no longer stands on (a newer reviewer dispatched).
    #[test]
    fn a_review_of_another_head_or_a_superseded_review_is_refused() {
        let (car, review, decision) = rejected_shape();
        let mut repaired = car.clone();
        repaired["steps"][0]["metadata"]["hold_sha"] = json!(REPAIRED);
        let e = judge_rejection(&repaired, &review, &decision, "withdrawn").unwrap_err();
        assert!(e.contains("reviewed d3e3a5e6"), "{e}");
        assert!(e.contains("head is 0f4a90fa"), "{e}");

        let mut rereviewed = car.clone();
        rereviewed["steps"][0]["metadata"]["agent_run"] =
            json!("9b1c2d3e-0000-0000-0000-000000000000");
        let e = judge_rejection(&rereviewed, &review, &decision, "withdrawn").unwrap_err();
        assert!(e.contains("no longer stands"), "{e}");

        let mut unheld = car.clone();
        unheld["steps"][0]["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("hold_sha");
        let e = judge_rejection(&unheld, &review, &decision, "withdrawn").unwrap_err();
        assert!(e.contains("no head"), "{e}");
    }

    /// 058719b6: a rejection names the review that judged the car
    /// `changes` and the decision packet that withdrew it, and both are
    /// READ — the review's own record must judge THIS car `changes` — so
    /// the terminal carries references the machine can look up, not a
    /// relayed sentence. The car's item stays open, annotated.
    #[test]
    fn a_rejection_is_a_changes_review_of_this_car_and_a_recorded_decision() {
        let (car, review, decision) = rejected_shape();
        let why = "approach withdrawn; the root fix is the pod's git config";
        let r = judge_rejection(&car, &review, &decision, why).unwrap();
        for part in [
            "review 1e70e4e6",
            "`changes`",
            "d3e3a5e6",
            "3 of 4 findings blocking",
            "decision 26da759c",
            "decided by emp-david at 2026-12-13T01:20:00Z",
            why,
        ] {
            assert!(r.evidence.contains(part), "{part}: {}", r.evidence);
        }
        // Who decided is read off the approval, and the head is the one
        // the review judged and the hold reads (review 4cfc2534 F1, F2).
        assert_eq!(r.decided_by, "emp-david");
        assert_eq!(r.head, REVIEWED);
        assert_eq!(r.reason, why);
        // The plan built from it is bound to that head.
        let plan = car_retire::retire_writes(
            &car,
            &Retirement::Rejected {
                review: r.review,
                decision: r.decision,
                decided_by: r.decided_by,
                head: r.head,
                reason: r.reason,
                evidence: r.evidence,
            },
        )
        .unwrap();
        assert_eq!(plan.marker["abandon_decided_by"], "emp-david");
    }

    /// The car as the plan leaves it once it closed: the recorded
    /// abandonment every note is rebuilt from.
    fn withdrawn_car() -> Value {
        let (mut car, _, _) = rejected_shape();
        car["status"] = json!("closed");
        let md = car["metadata"].as_object_mut().unwrap();
        for (k, v) in [
            ("outcome", "abandoned"),
            ("abandoned", "true"),
            ("rejected_by_review", RUN),
            ("abandon_decision", DECISION),
            ("abandon_decided_by", "emp-david"),
            ("rejected_at_head", REVIEWED),
            ("abandon_reason", "withdrawn"),
        ] {
            md.insert(k.into(), json!(v));
        }
        car
    }

    /// The item note is read from the car's own record, never from the
    /// call that writes it, so a continuation writes the same note the
    /// first pass would have (review 4cfc2534 F3).
    #[test]
    fn the_item_note_is_rebuilt_from_the_recorded_abandonment() {
        let (item, body) = withdrawal_note(&withdrawn_car()).unwrap().unwrap();
        assert_eq!(item, ITEM);
        assert_eq!(
            body,
            json!({"abandoned_car": {
                "car": CAR,
                "branch": "fix/the-gate-refuses-a-commit-signed-as-another-seat",
                "review": RUN,
                "decision": DECISION,
                "decided_by": "emp-david",
                "reason": "withdrawn",
            }})
        );
        let mut itemless = withdrawn_car();
        itemless["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("partial_item");
        assert_eq!(withdrawal_note(&itemless), Ok(None));
        // An open car, or one closed some other way, owes no such note.
        let (open, _, _) = rejected_shape();
        assert!(withdrawal_note(&open).is_err());
        let mut superseded = withdrawn_car();
        superseded["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("rejected_by_review");
        assert!(withdrawal_note(&superseded).is_err());
    }

    /// A fake jobs API: GETs answered from `rows`, every other call
    /// recorded; an item-metadata merge is applied to the item, so it
    /// reads back as the merge door would leave it.
    struct Rows {
        rows: std::sync::Mutex<std::collections::HashMap<String, Value>>,
        writes: std::sync::Mutex<Vec<(reqwest::Method, String)>>,
        refuse_item_note: bool,
    }

    impl Rows {
        fn new(rows: &[&Value]) -> Self {
            Self {
                rows: std::sync::Mutex::new(
                    rows.iter()
                        .map(|r| (r["id"].as_str().unwrap().to_string(), (*r).clone()))
                        .collect(),
                ),
                writes: std::sync::Mutex::new(Vec::new()),
                refuse_item_note: false,
            }
        }
        fn writes(&self) -> Vec<(reqwest::Method, String)> {
            self.writes.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl Door for Rows {
        async fn send(
            &self,
            method: reqwest::Method,
            path: &str,
            body: Option<Value>,
        ) -> Result<Option<Value>> {
            let id = path
                .strip_prefix("/api/jobs/")
                .unwrap_or("")
                .split('/')
                .next()
                .unwrap_or("")
                .to_string();
            if method == reqwest::Method::GET {
                return self
                    .rows
                    .lock()
                    .unwrap()
                    .get(&id)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| anyhow!("404 no packet {id}"));
            }
            self.writes.lock().unwrap().push((method, path.to_string()));
            if path == format!("/api/jobs/{ITEM}/metadata") {
                if self.refuse_item_note {
                    bail!("503 the jobs API is restarting");
                }
                let mut rows = self.rows.lock().unwrap();
                let item = rows.get_mut(ITEM).unwrap();
                for (k, v) in body.unwrap().as_object().unwrap() {
                    item["metadata"][k] = v.clone();
                }
            }
            Ok(None)
        }

        async fn send_expecting(
            &self,
            method: reqwest::Method,
            path: &str,
            _body: Option<Value>,
            _expect: &serde_json::Map<String, Value>,
        ) -> Result<Option<Value>> {
            self.writes.lock().unwrap().push((method, path.to_string()));
            Ok(None)
        }
    }

    fn item_row() -> Value {
        json!({"id": ITEM, "kind": "backlog-item", "status": "open", "metadata": {}})
    }

    fn withdrawal(reason: &str) -> Rejected<'_> {
        Rejected {
            review: RUN,
            decision: DECISION,
            reason,
        }
    }

    const BRANCH: &str = "fix/the-gate-refuses-a-commit-signed-as-another-seat";

    #[tokio::test]
    async fn withdrawal_starts_with_a_conditional_marker_and_never_clears_the_hold() {
        let (mut car, review, decision) = rejected_shape();
        car["steps"][0]["id"] = json!("d08da973-e281-4039-bce7-2a1913f13ccd");
        let door = Rows::new(&[&car, &review, &decision]);
        // The stub leaves the car open and the close read-back fails.
        let _ = withdraw(&door, BRANCH, withdrawal("withdrawn"), false).await;
        let writes = door.writes();
        assert_eq!(
            writes.first(),
            Some(&(
                reqwest::Method::POST,
                format!("/api/jobs/{CAR}/metadata/conditional")
            )),
        );
        assert!(
            writes.iter().all(|(_, path)| !path.ends_with("/metadata")),
            "withdrawal must keep the hold while the terminal can still be pending: {writes:?}"
        );
    }

    #[tokio::test]
    async fn an_accepted_withdrawal_resumes_at_the_terminal_without_rejudging_the_review() {
        let (_, review, decision) = rejected_shape();
        let mut accepted = withdrawn_car();
        accepted["status"] = json!("open");
        accepted["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("abandoned");
        accepted["metadata"]
            .as_object_mut()
            .unwrap()
            .remove("outcome");
        accepted["metadata"]["retire_evidence"] = json!("decision had already been recorded");
        accepted["steps"][0]["metadata"]["agent_run"] = json!("a different review run");
        let door = Rows::new(&[&accepted, &review, &decision]);
        withdraw(&door, BRANCH, withdrawal("unchanged"), false)
            .await
            .unwrap_err();
        assert_eq!(
            door.writes(),
            vec![
                (
                    reqwest::Method::PATCH,
                    format!("/api/jobs/{CAR}/steps/s-abandoned/metadata")
                ),
                (reqwest::Method::PATCH, format!("/api/jobs/{CAR}/metadata")),
                (
                    reqwest::Method::PUT,
                    format!("/api/jobs/{CAR}/steps/s-abandoned")
                ),
            ],
        );
    }

    /// REVIEW 4cfc2534 F1 and F2 through the door: an unbound decision
    /// and a review of the car's old head are refused BEFORE any write —
    /// the car is left exactly as it was read.
    #[tokio::test]
    async fn an_unbound_decision_or_a_superseded_review_writes_nothing() {
        let (car, review, mut decision) = rejected_shape();
        decision["metadata"]["source"]["id"] = json!("c1da9891-0000-0000-0000-000000000000");
        let door = Rows::new(&[&car, &review, &decision, &item_row()]);
        let e = withdraw(&door, BRANCH, withdrawal("withdrawn"), false)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("about car c1da9891"), "{e:#}");
        assert!(door.writes().is_empty(), "{:?}", door.writes());

        let (mut repaired, review, decision) = rejected_shape();
        repaired["steps"][0]["metadata"]["hold_sha"] = json!(REPAIRED);
        let door = Rows::new(&[&repaired, &review, &decision, &item_row()]);
        let e = withdraw(&door, BRANCH, withdrawal("withdrawn"), false)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("head is 0f4a90fa"), "{e:#}");
        assert!(door.writes().is_empty(), "{:?}", door.writes());

        // A car the review did not judge is not the one named.
        let (car, review, decision) = rejected_shape();
        let door = Rows::new(&[&car, &review, &decision]);
        let e = withdraw(&door, "fix/another-car", withdrawal("withdrawn"), false)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("not fix/another-car"), "{e:#}");
        assert!(door.writes().is_empty());
    }

    /// REVIEW 4cfc2534 F3: the car closed and its item note was lost
    /// (refused, or the process stopped between the two writes). The SAME
    /// command again writes nothing to the car — it reads the recorded
    /// abandonment back and writes only the note — and once the item
    /// carries the note, it writes nothing at all.
    #[tokio::test]
    async fn a_closed_withdrawal_recovers_its_item_note_without_closing_again() {
        let (_, review, decision) = rejected_shape();
        let closed = withdrawn_car();
        let mut door = Rows::new(&[&closed, &review, &decision, &item_row()]);

        // The note refused: the car stays closed, the error says so and
        // names the command that finishes it.
        door.refuse_item_note = true;
        let e = withdraw(&door, BRANCH, withdrawal("withdrawn"), false)
            .await
            .unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("IS closed"), "{e}");
        assert!(e.contains("run the same `boss car retire` again"), "{e}");

        door.refuse_item_note = false;
        door.writes.lock().unwrap().clear();
        // A different reason on the retry changes nothing: the note is the
        // record's.
        withdraw(&door, BRANCH, withdrawal("typed differently"), false)
            .await
            .unwrap();
        assert_eq!(
            door.writes(),
            vec![(reqwest::Method::PATCH, format!("/api/jobs/{ITEM}/metadata"))]
        );
        let item = door.rows.lock().unwrap()[ITEM].clone();
        assert_eq!(item["metadata"]["abandoned_car"]["car"], CAR);
        assert_eq!(item["metadata"]["abandoned_car"]["reason"], "withdrawn");
        assert_eq!(item["metadata"]["abandoned_car"]["decided_by"], "emp-david");

        // Noted: the same command again writes nothing.
        door.writes.lock().unwrap().clear();
        withdraw(&door, &CAR[..8], withdrawal("withdrawn"), false)
            .await
            .unwrap();
        assert!(door.writes().is_empty(), "{:?}", door.writes());

        // A car closed some other way is refused, and nothing is written.
        let mut other = withdrawn_car();
        other["metadata"]["abandon_decision"] = json!("5e1f0000-0000-0000-0000-000000000000");
        let door = Rows::new(&[&other, &review, &decision, &item_row()]);
        let e = withdraw(&door, BRANCH, withdrawal("withdrawn"), false)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("already closed"), "{e:#}");
        assert!(door.writes().is_empty());
    }

    /// Each refusal names why: a release is no rejection, another car's
    /// review is not this one's, a run with no recorded review judged
    /// nothing, the decision is neither the car nor its review, and a
    /// blank or unbounded reason is refused.
    #[test]
    fn a_rejection_without_its_review_decision_or_reason_is_refused() {
        let (car, review, decision) = rejected_shape();
        let why = "withdrawn";

        let mut released = review.clone();
        released["metadata"]["review"]["verdict"] = json!("release");
        let e = judge_rejection(&car, &released, &decision, why).unwrap_err();
        assert!(e.contains("`release`"), "{e}");

        let mut other = review.clone();
        other["metadata"]["review"]["car"] = json!("c1da9891-0000-0000-0000-000000000000");
        let e = judge_rejection(&car, &other, &decision, why).unwrap_err();
        assert!(e.contains("car c1da9891"), "{e}");

        let none = json!({"id": RUN, "kind": "agent-run", "metadata": {}});
        let e = judge_rejection(&car, &none, &decision, why).unwrap_err();
        assert!(e.contains("records no review"), "{e}");

        for same in [&car, &review] {
            let e = judge_rejection(&car, &review, same, why).unwrap_err();
            assert!(e.contains("--decision"), "{e}");
        }

        let e = judge_rejection(&car, &review, &decision, "  ").unwrap_err();
        assert!(e.contains("--reason"), "{e}");
        let long = "x".repeat(boss_jobs::flags::MAX_WHY_BYTES + 1);
        let e = judge_rejection(&car, &review, &decision, &long).unwrap_err();
        assert!(e.contains("bytes"), "{e}");
    }
}
