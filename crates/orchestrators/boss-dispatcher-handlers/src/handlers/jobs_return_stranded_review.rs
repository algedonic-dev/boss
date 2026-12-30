//! `jobs.return_stranded_review` — a review step NOMINATED to its own
//! car's builder, or nominated to anyone and left unclaimed past a
//! bound, goes back to its station's queue (backlog eb86a174, the first
//! rule of "the factory routes stranded work itself").
//!
//! ## The case
//!
//! David, 2026-11-15: "The factory is supposed to handle this
//! automatically so we aren't relying on executor attention to keep work
//! moving." Measured the same evening, 18:0xZ, over the 136 open
//! `ship-a-change` cars: 47 READY review steps carried a named holder
//! nobody had claimed for 7.6 to 13.9 hours — 41 `landed-review`s on
//! agent-claude-b and 6 held `review`s on agent-codex — every one put
//! there by a hand's `boss step nominate`, each carrying its
//! `nomination_requested` record. Forty of the 41 landed reviews were
//! named to the agent that BUILT the car (its builder run's `building`
//! step was agent-claude-b's); the nomination's own `why` read "builder
//! recorded only as the auto-park automation", because those cars were
//! opened at green and carry no `built_by`. Since the matchmaker was
//! retired (backlog e1eaf72b) work stands at its station and an executor
//! PULLS it, and the pull walks past a step held by someone else — so a
//! nomination nobody acts on is a step no other reviewer can reach.
//!
//! ## What it returns, and why each
//!
//! A READY step with a holder — a nomination — and a claimed (`active`)
//! step only once the run its `agent_run` edge names has CLOSED (the
//! lapse, below). A claim whose run is open or cannot be read is
//! somebody's work in flight and is never taken here; the dead-run
//! reclaim and the urgent watch own that case. Only a step whose
//! agent block declares the rule's `profile` (`reviewer`), the
//! predicate the station pull's own-review exclusion reads
//! (`boss_jobs::station_claim`), so no step slug is matched. And a step
//! whose `agent_run` edge names a run still OPEN is left alone: a
//! dispatched reviewer between its filing and its claim is not stranded.
//!
//! - **Its latest editor** (design efb0e44d car 3; 197882a9). A review
//!   by the car's latest editor is no review. The latest editor is the
//!   agent of the run the car's `agent_run` names (its signed `agent`,
//!   else the holder of its `building` step), else `built_by` —
//!   `boss_jobs::eligibility::latest_editor_of`, each read through the
//!   agents registry's id-or-alias so `claude-b@algedonic.dev` and
//!   `agent-claude-b` are one actor. A nomination is returned on its own
//!   assignment marker, or on the first tick that sees it, whatever its
//!   age; when that run cannot be read a nomination falls back to
//!   `built_by`, but a CLAIM is left (no evidence is not a pass: review
//!   9c30842a). The door reads the run's `agent` only and falls to
//!   `built_by` on a run without one, so for runs recorded before
//!   `agent` this reactor is the stricter of the two on the repairer.
//! - **No editor.** A car whose run was read and which records no
//!   editor at all offers its review to nobody (D2 fails closed), so a
//!   claim on it lapses.
//! - **A run closed with no verdict** (D3 b). A claim whose run closed
//!   recording no verdict for this car is nobody's work. A recorded
//!   RELEASE stays claimed: the release door reads it through the claim
//!   (`car_release::verdict_stands`). A CHANGES at the held head stays
//!   too, waiting on its repair.
//! - **A RELEASE its car has moved past** (backlog 70192032). A green at
//!   a new head holds the car again there, and the release door refuses a
//!   review of any other head (`car_release::vouches`), so the RELEASE
//!   can free nothing and a fresh review is owed, while the claim on the
//!   closed run keeps every reviewer but its holder off it. Measured
//!   2026-12-15 over the week's reviews: cars 304624be and 2111f159 each
//!   waited for their holder to free the claim by hand. It goes back
//!   nobody's. A head reached by a clean replay is not a new one: the door
//!   carries the RELEASE to it (`boss_jobs::review_carry`), so it stays. This
//!   is not the phase lapse design 3f853e64 keeps for the
//!   release step: a RELEASE at the held head, one already spent (the
//!   hold is lifted), and one on a hold reserved to an operator or a
//!   named releaser all stay.
//!
//! Every return of a claim writes one fixed-size `lapsed` record
//! `{at, holder, run, rule, reason, by}` on the step, overwritten by the
//! next. It lands in the commit that moves the step, so it never names a
//! return that did not happen.
//!
//! One race is named, not guarded: `boss dispatch` claims before it
//! writes the new run's edge, and a same-holder re-dispatch keeps the old
//! edge until then (`claim_changes_holder`). A sweep that reads in those
//! seconds sees the old closed run and returns the claim.
//! The step records no claim time to tell the two apart.
//! - **Unclaimed past the bound.** A nomination is an intent; the
//!   station is the address. When the `nomination_requested` record
//!   naming this holder is older than `unclaimed_minutes`, the step goes
//!   back. A nomination with no such record cannot be dated, and is left
//!   alone and said so — no evidence is not a pass.
//!
//! - **A CHANGES round its repair has answered** (backlog 802e207d,
//!   the sweep only). A held car's review is claimed by the reviewer
//!   that dispatched it, and after that reviewer's run closes on CHANGES
//!   nothing released the claim: the repair's green re-holds the car at
//!   its new head, but the step stayed `active` on the first reviewer,
//!   so the re-review could only fall back to it — `boss step nominate`
//!   refuses a step that is not ready, and the hold twin
//!   (`jobs.nominate_car_reviewer`) passes over a step someone holds.
//!   Measured 2026-12-08: car 51610c63's review stood active on
//!   agent-claude-b, its run 2db867d1 closed with CHANGES at 28325b03,
//!   while the repair re-gated. The decision record (design d32b58b7)
//!   says a held car's review is ready at the review station. So a claim
//!   whose `agent_run` is CLOSED, whose verdict for this car is
//!   `changes`, and whose `hold_sha` is no longer the head that verdict
//!   judged goes back to `ready`, judged against that hold and that
//!   edge — to nobody, like every other return here (backlog efe5454e,
//!   David 2026-12-17: work is named to an actor only when that actor is
//!   the only one who can complete it). From be65f8ef (design 077a05c6
//!   §4 #1, 2026-12-12) it went back nominated to the same reviewer, so
//!   an eligible peer's pull walked past it for up to the unclaimed
//!   bound: car a4abddc8's re-review stood on agent-codex from
//!   2026-12-25T13:15Z though agent-claude could take it. A seat that did
//!   not read the first round still meets it: the release door counts
//!   every earlier blocking finding of the car, whoever made it. The
//!   queue already puts a held re-review ahead of fresh work of its
//!   priority (`boss_jobs::station_queue`), and the pull and the claim
//!   door keep the latest editor out. A CHANGES still standing at the
//!   held head is a finished review waiting on its repair, and stays
//!   where it is.
//!
//! ## The builder the queue must keep out
//!
//! The station pull refuses a reviewer profile to the actor `built_by`
//! names, and nothing else. A car opened at green carries none, so a
//! step returned to the queue would be pullable by its builder — the
//! very defect it was returned for. When the builder was read off the
//! builder run and the car carries no `built_by`, the return stamps it
//! (the agents row's id) through the job merge door before the step
//! moves, and the step's note names the run it was read from.
//!
//! ## The write
//!
//! ONE, through the jobs API's return door
//! (`boss_jobs::step_release::ReviewReturn`; review a966ff88 F1 of car
//! bed7275c): `ready` and nobody's, the nomination off, the note under
//! [`NOTE_KEY`] and the lapse beside it. The note's key is its own, not
//! the reclaim's `reclaimed`, the hand verb's `released`, the urgent
//! watch's `released_unrun` or the executor arm's `executor_refused`, so
//! a reader can tell which door moved it. The step's `agent_run` edge is
//! NOT touched: on a held car's review it names the reviewer whose
//! verdict the release door reads.
//!
//! It lands only on the step this firing judged: every fact of it that
//! `boss_jobs::step_release::ReviewJudged` names, as read. Until then it was a
//! merge judged on the metadata and a status PUT judged on nothing, and a
//! seat that claimed the step, or a hand that named it, between the two
//! lost its new holder while a new nomination's record stayed. A step
//! that moved is left for the next tick to judge as it then stands. An
//! API that predates this return refuses its body (422) and writes
//! nothing, so the step waits for the tick after that API is replaced.
//!
//! The stamp of `built_by`, when it is owed, is a write of its own and
//! goes first. It moves no step, so a return that then finds the step
//! moved leaves only the builder's name on the car.
//!
//! ## Two triggers, one handler (backlog c9cbf382)
//!
//! The fifteen-minute sweep answered a nomination of the builder up to
//! fifteen minutes after it was made, and for that window the step stood
//! where no other reviewer's pull could reach it. `boss step nominate`
//! merges its `nomination_requested` record and THEN puts the assignee,
//! and the put emits `step.assigned.<kind>` with the step and packet ids
//! — so the twin rule on that marker answers the builder half the moment
//! the nomination lands. A payload carrying a `job_id` and a `step_id`
//! is the marker; anything else is the tick. The marker judges only the
//! builder half: a nomination is never past the unclaimed bound at the
//! instant it is made, and a stale record beside a fresh assignment is
//! the sweep's to judge, not the marker's. So the sweep must declare
//! `unclaimed_minutes` and the marker must not, and each refuses the
//! other's declaration by name.
//!
//! ## Idempotent, and no loop
//!
//! A returned step is unassigned, so the next tick passes over it. The
//! return's writes emit `jobs.job.updated` and `jobs.step.updated`, and
//! its put assigns nobody, so it never announces the `step.assigned`
//! marker the twin listens on (the jobs API emits it only for a new,
//! non-empty assignee). A hand that names the builder again is answered
//! again on its own marker; one that names another reviewer starts a
//! fresh bound from its own record.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use boss_core::job::StepStatus;
use boss_dispatcher::rules::expr::Value as ArgValue;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::car_release::{
    BUILDING_SLUG, RELEASE, builder_run, review_reserved, reviewed_head_matches,
};
use boss_jobs::step_release::{ReviewJudged, ReviewReturn};
use boss_jobs::stranded::marked;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::common::{
    Judged, api_client, empty_roster_refusal, get_json, jobs_where_slim, row_or_refuse,
    rows_or_refuse, write_json, write_json_expecting,
};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.return_stranded_review";

/// Where the return's evidence lands on the step.
pub const NOTE_KEY: &str = boss_jobs::step_release::RETURNED_TO_STATION;

/// Where every return also records the lapse itself (design efb0e44d
/// D3): `{at, holder, run, rule, reason, by}`, one fixed-size record per
/// return, overwritten by the next, so it never grows with the record.
pub const LAPSED_KEY: &str = boss_jobs::step_release::LAPSED;

/// The intent `boss step nominate` records beside the assignee it PUTs
/// (`crates/orchestrators/boss-cli/src/steps.rs`, `nominate_step`).
const NOMINATION_KEY: &str = "nomination_requested";

/// The car key naming who built it (`boss_jobs::car::build_start`), the
/// one the station pull's own-review exclusion reads.
const BUILT_BY: &str = "built_by";

/// The run edge `boss dispatch` writes on the step it dispatches.
const EDGE_KEY: &str = "agent_run";

/// The head a held car's review hold is bound to (`boss_jobs::car`'s
/// `HOLD_SHA`), which a repair's green moves.
const HOLD_SHA_KEY: &str = "hold_sha";

/// The rule's declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    /// The packet kind whose open board is read.
    pub kind: String,
    /// The agent profile a step must declare to be judged here.
    pub profile: String,
    /// How long a nomination may stand unclaimed: the sweep's bound,
    /// required on the clock and refused on the marker (module doc).
    pub unclaimed_minutes: Option<i64>,
}

/// Parse the rule's args. `kind` and `profile` are required, and a
/// malformed arg refuses by name rather than vanishing. Whether the bound
/// must be declared is the trigger's to say, so [`Handler::invoke`]
/// judges that: the sweep without one is half a rule that is not
/// running, and the marker with one would run the half it must not.
pub fn declaration(args: &[(String, ArgValue)]) -> Result<Declaration, String> {
    let text = |name: &str| match arg(args, name) {
        Some(ArgValue::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        Some(other) => Err(format!(
            "`{name}` must be a non-empty string, got a {} ({other:?})",
            other.kind()
        )),
        None => Err(format!("`{name}` is not declared on the rule")),
    };
    let unclaimed_minutes = match arg(args, "unclaimed_minutes") {
        Some(ArgValue::Int(n)) if *n > 0 => Some(*n),
        Some(other) => {
            return Err(format!(
                "`unclaimed_minutes` must be a positive whole number, got a {} ({other:?})",
                other.kind()
            ));
        }
        None => None,
    };
    Ok(Declaration {
        kind: text("kind")?,
        profile: text("profile")?,
        unclaimed_minutes,
    })
}

/// The agents row's id for `who` — matched by id or alias — else `who`
/// as spelled. One actor, however it signed.
pub(crate) fn canonical(agents: &[Value], who: &str) -> String {
    let who = who.trim();
    agents
        .iter()
        .find(|a| {
            a.get("id").and_then(Value::as_str) == Some(who)
                || a.get("aliases")
                    .and_then(Value::as_array)
                    .is_some_and(|xs| xs.iter().any(|x| x.as_str() == Some(who)))
        })
        .and_then(|a| a.get("id").and_then(Value::as_str))
        .unwrap_or(who)
        .to_string()
}

fn text<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The car's builder as the car itself records it (`built_by`).
fn built_by(car: &Value) -> Option<&str> {
    text(car, "/metadata/built_by")
}

/// The actor that held a builder run's `building` step.
pub(crate) fn run_builder(run: &Value) -> Option<&str> {
    run.get("steps")
        .and_then(Value::as_array)?
        .iter()
        .find(|s| s.get("spec_slug").and_then(Value::as_str) == Some(BUILDING_SLUG))
        .and_then(|s| text(s, "/assignee_id").or_else(|| text(s, "/completed_by")))
}

/// The car's latest editor as this firing read it (design efb0e44d D2,
/// `boss_jobs::eligibility::latest_editor_of`), canonical.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Editor<'a> {
    /// The run the car's `agent_run` names, else `built_by`, names it.
    Named(&'a str),
    /// The run was read and neither it nor `built_by` names anyone: the
    /// door offers the review to nobody (D2 fails closed), so no holder
    /// may keep it.
    NoneRecorded,
    /// The run could not be read and the car records no `built_by`:
    /// nothing is known, and nothing is returned for it.
    Unread,
}

/// [`Editor`], owned, as a firing reads it once per car.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EditorRead {
    Named(String),
    NoneRecorded,
    Unread,
}

impl EditorRead {
    fn as_editor(&self) -> Editor<'_> {
        match self {
            EditorRead::Named(e) => Editor::Named(e),
            EditorRead::NoneRecorded => Editor::NoneRecorded,
            EditorRead::Unread => Editor::Unread,
        }
    }

    fn named(&self) -> Option<&str> {
        match self {
            EditorRead::Named(e) => Some(e),
            _ => None,
        }
    }
}

impl<'a> From<Option<&'a str>> for Editor<'a> {
    fn from(editor: Option<&'a str>) -> Self {
        editor.map_or(Editor::Unread, Editor::Named)
    }
}

/// Why a step goes back to its station.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reason {
    /// Its holder is the car's LATEST editor (197882a9): the first
    /// builder before a repair, the repairer after one.
    Builder,
    /// The car records no editor at all, so no holder is independent of
    /// it (design efb0e44d D2).
    NoEditor,
    /// Its holder's run closed recording no verdict for this car: the
    /// claim is nobody's work (design efb0e44d D3 b).
    RunClosed { run: String, ended: String },
    /// Its holder's nomination stood unclaimed past the bound.
    Unclaimed { minutes: i64 },
    /// Its holder's closed run asked for CHANGES at `reviewed`, and the
    /// car's hold has since moved to `held`: the repair is in (802e207d)
    /// and a re-review is owed, by any eligible seat (efe5454e).
    Repaired {
        run: String,
        reviewed: String,
        held: String,
    },
    /// Its holder's closed run RELEASED the car at `reviewed`, and the
    /// car is now held at `held`, a head no reviewer has read (70192032).
    Superseded {
        run: String,
        reviewed: String,
        held: String,
    },
    /// Its holder's closed run already supplied the release at this head
    /// before the car was held again (8493ca22).
    SpentRelease { run: String, held: String },
}

impl Reason {
    fn word(&self) -> &'static str {
        match self {
            Reason::Builder => "builder",
            Reason::NoEditor => "no-editor",
            Reason::RunClosed { .. } => "run-closed",
            Reason::Unclaimed { .. } => "unclaimed",
            Reason::Repaired { .. } => "repaired",
            Reason::Superseded { .. } => "release-superseded",
            Reason::SpentRelease { .. } => "release-spent",
        }
    }

    /// The rule the lapse names (D3's `rule`): an eligibility predicate
    /// where the holder's own door would refuse it, else the fact that
    /// ended the assignment.
    fn rule(&self) -> &'static str {
        match self {
            Reason::Builder | Reason::NoEditor => "not-latest-editor",
            Reason::RunClosed { .. } => "run-closed",
            Reason::Unclaimed { .. } => "unclaimed-bound",
            Reason::Repaired { .. } => "changes-repaired",
            Reason::Superseded { .. } => "release-superseded",
            Reason::SpentRelease { .. } => "release-spent",
        }
    }

    /// The lapse's own sentence (D3's `reason`).
    fn sentence(&self, holder: &str) -> String {
        match self {
            Reason::Builder => format!("{holder} is the car's latest editor"),
            Reason::NoEditor => "the car records no editor, so no holder is independent".into(),
            Reason::RunClosed { run, ended } => {
                format!("its run {run} closed ({ended}) recording no verdict for this car")
            }
            Reason::Unclaimed { minutes } => format!("nominated {minutes} min ago, never claimed"),
            Reason::Repaired { run, .. } => {
                format!(
                    "run {run}'s CHANGES was answered by a repair; the re-review waits at its \
                     station for any eligible reviewer"
                )
            }
            Reason::Superseded {
                run,
                reviewed,
                held,
            } => {
                format!("run {run}'s RELEASE read {reviewed}, and the car is now held at {held}")
            }
            Reason::SpentRelease { run, held } => {
                format!(
                    "run {run}'s RELEASE was already used before the car was held again at {held}"
                )
            }
        }
    }
}

/// What the rule makes of one step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Verdict {
    /// Not this rule's to move, with why.
    Leave(String),
    Return(Reason),
}

/// PURE: judge one step. `holder` and `editor` are canonical; `run_open`
/// says whether the step's `agent_run` edge names a run still open.
pub(crate) fn judge<'a>(
    step: &Value,
    holder: &str,
    editor: impl Into<Editor<'a>>,
    agents: &[Value],
    decl: &Declaration,
    run_open: bool,
    now: DateTime<Utc>,
) -> Verdict {
    let editor = editor.into();
    if step.get("status").and_then(Value::as_str) != Some("ready") {
        return Verdict::Leave("not a nomination: the step is not ready".into());
    }
    if text(step, "/metadata/agent_profile") != Some(decl.profile.as_str()) {
        return Verdict::Leave(format!("its agent block is not a `{}`", decl.profile));
    }
    if run_open {
        return Verdict::Leave("a dispatched run is open on it".into());
    }
    match editor {
        Editor::Named(e) if e == holder => return Verdict::Return(Reason::Builder),
        Editor::NoneRecorded => return Verdict::Return(Reason::NoEditor),
        _ => {}
    }
    let Some(bound) = decl.unclaimed_minutes else {
        return Verdict::Leave(
            "its holder did not build the car, and this firing judges only the builder half".into(),
        );
    };
    let nomination = step.pointer(&format!("/metadata/{NOMINATION_KEY}"));
    let named = nomination
        .and_then(|n| text(n, "/assignee_id"))
        .map(|who| canonical(agents, who));
    if named.as_deref() != Some(holder) {
        return Verdict::Leave(
            "no nomination record names its holder, so how long it has stood cannot be read".into(),
        );
    }
    let Some(at) = nomination
        .and_then(|n| text(n, "/at"))
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
    else {
        return Verdict::Leave("its nomination record carries no readable `at`".into());
    };
    let minutes = (now - at).num_minutes();
    if minutes >= bound {
        Verdict::Return(Reason::Unclaimed { minutes })
    } else {
        Verdict::Leave(format!(
            "nominated {minutes} min ago, inside the {bound} min bound"
        ))
    }
}

/// PURE: judge one CLAIMED step (802e207d). Its holder's run is `run`,
/// the one its `agent_run` edge names, `None` when there is none or it
/// could not be read. Only the sweep judges a claim: the marker answers a
/// nomination and never sees one.
pub(crate) fn judge_repaired(
    step: &Value,
    car_id: &str,
    run: Option<&Value>,
    decl: &Declaration,
) -> Verdict {
    if step.get("status").and_then(Value::as_str) != Some("active") {
        return Verdict::Leave("not a claim: the step is not active".into());
    }
    if text(step, "/metadata/agent_profile") != Some(decl.profile.as_str()) {
        return Verdict::Leave(format!("its agent block is not a `{}`", decl.profile));
    }
    if decl.unclaimed_minutes.is_none() {
        return Verdict::Leave("a claim is the sweep's to judge, not the marker's".into());
    }
    let Some(run) = run else {
        return Verdict::Leave("its run edge names no run that could be read".into());
    };
    if run.get("status").and_then(Value::as_str) != Some("closed") {
        return Verdict::Leave("its reviewer's run is not closed: the review is in flight".into());
    }
    if text(run, "/metadata/review/car") != Some(car_id) {
        return Verdict::Leave("its run's verdict names another car".into());
    }
    if text(run, "/metadata/review/verdict") != Some("changes") {
        return Verdict::Leave("its run's verdict is not CHANGES".into());
    }
    let (Some(reviewed), Some(held)) = (
        text(run, "/metadata/review/reviewed_sha"),
        text(step, "/metadata/hold_sha"),
    ) else {
        return Verdict::Leave("the reviewed head or the held head is not recorded".into());
    };
    // One head however abbreviated: a prefix of the other is the same
    // commit, and a review standing at it waits on its repair.
    if reviewed.starts_with(held) || held.starts_with(reviewed) {
        return Verdict::Leave(
            "the CHANGES stands at the held head: its repair is not in yet".into(),
        );
    }
    Verdict::Return(Reason::Repaired {
        run: text(run, "/id").unwrap_or_default().to_string(),
        reviewed: reviewed.to_string(),
        held: held.to_string(),
    })
}

/// PURE: a closed run's RELEASE can be superseded by another head or
/// spent before a new hold at the same head. In either case a standing
/// review reservation still belongs to its operator or named releaser.
/// A legacy car can use its RELEASE after a clean replay (backlog
/// 70192032). A car with its own Release step owes another review
/// because the transfer to that step requires an exact-head verdict.
fn obsolete_release(car: &Value, step: &Value, run: &Value) -> Option<Reason> {
    use boss_jobs::car_release::{
        held_review, recorded_release, release_record_spent_at, separate_release_step,
    };

    let metadata = step.get("metadata")?;
    marked(metadata, "hold")?;
    if review_reserved(metadata) {
        return None;
    }
    let held = text(metadata, &format!("/{HOLD_SHA_KEY}"))?;
    let reviewed = text(run, "/metadata/review/reviewed_sha")?;
    let run_id = text(run, "/id").unwrap_or_default();
    let separate = separate_release_step(car);
    let reserved = boss_jobs::car::has_operator_stop(&car["metadata"])
        || separate
            .and_then(|step| step.get("metadata"))
            .is_some_and(review_reserved);
    // The legacy release door judges the replay by this same record.
    // Review transfer needs a verdict on the held head (e35dc601 Q1).
    let held_review = held_review(car);
    let must_review_current_head = separate.is_some()
        && !reserved
        && held_review.is_some_and(|review| review["id"] == step["id"]);
    let carried = boss_jobs::review_carry::carried(car, reviewed, held).is_some();
    if !reviewed_head_matches(held, reviewed)? && (!carried || must_review_current_head) {
        return Some(Reason::Superseded {
            run: run_id.to_string(),
            reviewed: reviewed.to_string(),
            held: held.to_string(),
        });
    }
    if reserved {
        return None;
    }
    held_review?;
    let release = recorded_release(car)?;
    release_record_spent_at(release, held, run_id).then(|| Reason::SpentRelease {
        run: run_id.to_string(),
        held: held.to_string(),
    })
}

/// PURE: judge one CLAIMED review step for a lapse (design efb0e44d car
/// 3, D3). `holder` is canonical, `editor` the car's latest editor and
/// `run` the run its `agent_run` edge names. A claim lapses only once that
/// run has CLOSED: a rule that turns false under a live run is the door's
/// to enforce when the run reports, and nothing here interrupts it.
///
/// - Its holder is the latest editor, or the car records none (rule a):
///   whatever the run recorded is no review.
/// - The run asked for CHANGES and a repair has moved the hold
///   ([`judge_repaired`], 802e207d).
/// - The run closed recording no verdict for this car (rule b).
/// - The run RELEASED a head the car has since moved past, or that release
///   was already used before the car was held again ([`obsolete_release`]).
///
/// Any other recorded RELEASE stays where it is. The release door reads that
/// verdict through this very claim (`car_release::verdict_stands`), and
/// returned to `ready` the step would stand in the review queue as a
/// review owed, offered to a reviewer whose pull would re-dispatch it.
/// "Release owed" gets a step of its own in car 4 (D4); until then it
/// stays a claim.
pub(crate) fn judge_claim(
    step: &Value,
    car: &Value,
    holder: &str,
    editor: Editor<'_>,
    run: Option<&Value>,
    decl: &Declaration,
) -> Verdict {
    let Some(car_id) = text(car, "/id") else {
        return Verdict::Leave("the car records no id".into());
    };
    if step.get("status").and_then(Value::as_str) != Some("active") {
        return Verdict::Leave("not a claim: the step is not active".into());
    }
    if text(step, "/metadata/agent_profile") != Some(decl.profile.as_str()) {
        return Verdict::Leave(format!("its agent block is not a `{}`", decl.profile));
    }
    if decl.unclaimed_minutes.is_none() {
        return Verdict::Leave("a claim is the sweep's to judge, not the marker's".into());
    }
    let Some(run) = run else {
        return Verdict::Leave("its run edge names no run that could be read".into());
    };
    if run.get("status").and_then(Value::as_str) != Some("closed") {
        return Verdict::Leave("its reviewer's run is not closed: the review is in flight".into());
    }
    match editor {
        Editor::Named(e) if e == holder => return Verdict::Return(Reason::Builder),
        Editor::NoneRecorded => return Verdict::Return(Reason::NoEditor),
        _ => {}
    }
    if let returned @ Verdict::Return(_) = judge_repaired(step, car_id, Some(run), decl) {
        return returned;
    }
    let verdict = (text(run, "/metadata/review/car") == Some(car_id))
        .then(|| text(run, "/metadata/review/verdict"))
        .flatten();
    match verdict {
        Some("changes") => {
            Verdict::Leave("its CHANGES waits on its repair at the held head".into())
        }
        Some(v) => match (v == RELEASE)
            .then(|| obsolete_release(car, step, run))
            .flatten()
        {
            Some(reason) => Verdict::Return(reason),
            None => Verdict::Leave(format!(
                "its run recorded `{v}` for this car: release owed, and the release door reads \
             that verdict through this claim (design efb0e44d car 4 gives it a step)"
            )),
        },
        None => Verdict::Return(Reason::RunClosed {
            run: text(run, "/id").unwrap_or_default().to_string(),
            ended: text(run, "/metadata/outcome")
                .unwrap_or("closed")
                .to_string(),
        }),
    }
}

/// PURE: the return of `step` as judged — the note and the lapse, over
/// every fact of it as this firing read them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn return_body(
    step: &Value,
    holder: &str,
    reason: &Reason,
    builder: Option<&str>,
    builder_from_run: Option<&str>,
    decl: &Declaration,
    at: &str,
    rule: &str,
) -> ReviewReturn {
    let metadata = step.get("metadata").cloned().unwrap_or(Value::Null);
    let nomination = metadata.get(NOMINATION_KEY).cloned();
    let minutes = match reason {
        Reason::Unclaimed { minutes } => json!(minutes),
        _ => Value::Null,
    };
    let mut note = json!({
        "holder": step.get("assignee_id"),
        "actor": holder,
        "reason": reason.word(),
        "builder": builder,
        "builder_from_run": builder_from_run,
        "nomination": nomination,
        "unclaimed_minutes": minutes,
        "bound_minutes": decl.unclaimed_minutes,
        "station": metadata.get("at"),
        "at": at,
        "rule": rule,
    });
    if let Reason::Repaired {
        run,
        reviewed,
        held,
    } = reason
    {
        note["changes_run"] = json!(run);
        note["reviewed_sha"] = json!(reviewed);
        note["hold_sha"] = json!(held);
    }
    if let Reason::Superseded {
        run,
        reviewed,
        held,
    } = reason
    {
        note["release_run"] = json!(run);
        note["reviewed_sha"] = json!(reviewed);
        note["hold_sha"] = json!(held);
    }
    if let Reason::SpentRelease { run, held } = reason {
        note["release_run"] = json!(run);
        note["hold_sha"] = json!(held);
    }
    // THE LAPSE AS A RECORDED EVENT (design efb0e44d D3): one fixed shape
    // for every return, so a reader asks "why is this step nobody's" of
    // one key rather than of each door's own note.
    let lapsed = json!({
        "at": at,
        "holder": step.get("assignee_id"),
        "run": metadata.get(EDGE_KEY),
        "rule": reason.rule(),
        "reason": reason.sentence(holder),
        "by": rule,
    });
    ReviewReturn {
        judged: ReviewJudged::read(
            if claimant(step).is_some() {
                StepStatus::Active
            } else {
                StepStatus::Ready
            },
            // As stored: the door compares it exactly.
            step["assignee_id"].as_str(),
            &metadata,
        ),
        returned_to_station: note,
        lapsed,
    }
}

pub struct JobsReturnStrandedReview {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsReturnStrandedReview {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Self::with_client(api_client(), jobs_base)
    }

    pub fn with_client(
        client: boss_core::machine_token::Client,
        jobs_base: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            client,
            jobs_base: jobs_base.into(),
        })
    }

    fn base(&self) -> &str {
        self.jobs_base.trim_end_matches('/')
    }

    async fn packet(&self, id: &str, rule: &str) -> Result<Value, HandlerError> {
        let body = get_json(
            &self.client,
            &format!("{}/api/jobs/{id}", self.base()),
            rule,
        )
        .await?;
        row_or_refuse(body, &format!("GET /api/jobs/{id}")).map_err(HandlerError::Downstream)
    }

    /// The car's LATEST editor, canonical, and the run it was read from
    /// when that run named it (design efb0e44d car 3, D6): the reading the
    /// claim door judges by, `boss_jobs::eligibility::latest_editor_of` —
    /// the agent of the run the car's `agent_run` names, else `built_by`.
    /// Before this car the return read `built_by` FIRST, so after a repair
    /// it kept out the original builder and let the repairer stand, the
    /// reverse of 197882a9. The run's agent is its signed `agent`, else
    /// the holder of its `building` step (runs recorded before `agent`).
    /// A run that cannot be read leaves only `built_by` here, and never
    /// fails closed: the unclaimed half still judges the step, and one
    /// missing run never stops the sweep. A claim is judged through
    /// [`Self::claim_editor`], which leaves that case unread.
    async fn editor(
        &self,
        car: &Value,
        agents: &[Value],
        runs: &mut BTreeMap<String, Option<Value>>,
        rule: &str,
    ) -> (EditorRead, Option<String>) {
        use boss_jobs::eligibility::{EditorSource, RunFact, latest_editor_of};
        let run_id = builder_run(car);
        let run = match run_id {
            Some(id) => self.run(id, runs, rule).await,
            None => None,
        };
        let agent = run
            .as_ref()
            .and_then(|r| text(r, "/metadata/agent").or_else(|| run_builder(r)));
        let fact = match (run_id, &run) {
            (Some(_), None) => RunFact::NotRead,
            _ => RunFact::Read(agent),
        };
        let md = car.get("metadata").unwrap_or(&Value::Null);
        match latest_editor_of(md, fact) {
            Some(e) => (
                EditorRead::Named(canonical(agents, e.actor)),
                (e.source == EditorSource::AgentRun)
                    .then(|| run_id.map(str::to_string))
                    .flatten(),
            ),
            None if matches!(fact, RunFact::Read(_)) => (EditorRead::NoneRecorded, None),
            None => (EditorRead::Unread, None),
        }
    }

    /// The latest editor as a CLAIM is judged by (review 9c30842a,
    /// finding 1). A car whose `agent_run` names a run this firing could
    /// not read leaves the editor UNREAD — never `built_by`: after a
    /// repair `built_by` is the first builder, whom 197882a9 lets review,
    /// and the claim door refuses on that same failed read rather than
    /// judge by `built_by` (steps.rs, THE LATEST EDITOR, NOT THE FIRST).
    /// A nomination keeps [`Self::editor`]'s fallback: returning one
    /// takes no recorded review from anybody.
    async fn claim_editor(
        &self,
        car: &Value,
        agents: &[Value],
        runs: &mut BTreeMap<String, Option<Value>>,
        rule: &str,
    ) -> EditorRead {
        if let Some(id) = builder_run(car)
            && self.run(id, runs, rule).await.is_none()
        {
            return EditorRead::Unread;
        }
        self.editor(car, agents, runs, rule).await.0
    }

    /// A run row, read once per firing; `None` when it cannot be read.
    async fn run(
        &self,
        id: &str,
        runs: &mut BTreeMap<String, Option<Value>>,
        rule: &str,
    ) -> Option<Value> {
        if !runs.contains_key(id) {
            let read = match self.packet(id, rule).await {
                Ok(row) => Some(row),
                Err(e) => {
                    tracing::warn!(rule, run = %id, "the run could not be read: {e}");
                    None
                }
            };
            runs.insert(id.to_string(), read);
        }
        runs.get(id).cloned().flatten()
    }

    /// Return one step. `Ok(true)` when it moved.
    #[allow(clippy::too_many_arguments)]
    async fn give_back(
        &self,
        car: &Value,
        step: &Value,
        holder: &str,
        reason: &Reason,
        builder: Option<&str>,
        builder_from_run: Option<&str>,
        decl: &Declaration,
        at: &str,
        rule: &str,
    ) -> Result<bool, HandlerError> {
        let (Some(car_id), Some(step_id)) = (text(car, "/id"), text(step, "/id")) else {
            return Ok(false);
        };
        // The builder the queue must keep out (module doc): stamped
        // before the step moves, so the pull never sees it unguarded.
        if let (Some(b), Some(_)) = (builder, builder_from_run)
            && built_by(car).is_none()
        {
            write_json(
                &self.client,
                reqwest::Method::PATCH,
                &format!("{}/api/jobs/{car_id}/metadata", self.base()),
                &json!({ BUILT_BY: b }),
                rule,
            )
            .await?;
        }
        let returned = return_body(
            step,
            holder,
            reason,
            builder,
            builder_from_run,
            decl,
            at,
            rule,
        );
        let judged = write_json_expecting(
            &self.client,
            reqwest::Method::POST,
            &format!(
                "{}/api/jobs/{car_id}/steps/{step_id}/return-claim",
                self.base()
            ),
            &json!(returned),
            // Its judgement rides the body, whole or refused.
            &Map::new(),
            rule,
        )
        .await?;
        if judged == Judged::Moved {
            tracing::info!(
                rule, packet = %car_id, step = %step_id,
                "left: it was claimed, named or re-held between the read and the return"
            );
            return Ok(false);
        }
        tracing::info!(
            rule, packet = %car_id, step = %step_id, holder, reason = reason.word(),
            "returned to ready"
        );
        Ok(true)
    }

    /// The agents registry. An empty read is refused, never "no agents".
    async fn agents(&self, rule: &str) -> Result<Vec<Value>, HandlerError> {
        let body = get_json(&self.client, &format!("{}/api/agents", self.base()), rule).await?;
        let agents: Vec<Value> =
            rows_or_refuse(&body, "GET /api/agents").map_err(HandlerError::Downstream)?;
        if agents.is_empty() {
            return Err(empty_roster_refusal(
                HANDLER,
                "agents",
                "every instance runs at least one registered agent, and an empty read is a dark \
                 or narrowed registry — read so, a builder spelled by its login would not be \
                 its agent, and its own review would stay on it",
            ));
        }
        Ok(agents)
    }

    /// Judge one step of a car read whole, and return it when the verdict
    /// says so. `Ok(true)` when it moved. Both triggers come through here.
    async fn consider(
        &self,
        car: &Value,
        step: &Value,
        firing: &Firing<'_>,
        runs: &mut BTreeMap<String, Option<Value>>,
    ) -> Result<bool, HandlerError> {
        let Firing {
            agents,
            decl,
            now,
            at,
            rule,
        } = *firing;
        if let Some(raw_holder) = claimant(step) {
            return self
                .consider_claim(car, step, raw_holder, firing, runs)
                .await;
        }
        let Some(raw_holder) = nominee(step) else {
            return Ok(false);
        };
        if text(step, "/metadata/agent_profile") != Some(decl.profile.as_str()) {
            return Ok(false);
        }
        let holder = canonical(agents, raw_holder);
        let run_open = match text(step, &format!("/metadata/{EDGE_KEY}")) {
            Some(run_id) => self.run(run_id, runs, rule).await.is_none_or(|run| {
                // Unreadable is read as open: the step is left.
                run.get("status").and_then(Value::as_str) == Some("open")
            }),
            None => false,
        };
        let (editor, from_run) = self.editor(car, agents, runs, rule).await;
        match judge(
            step,
            &holder,
            editor.as_editor(),
            agents,
            decl,
            run_open,
            now,
        ) {
            Verdict::Leave(why) => {
                tracing::debug!(rule, packet = ?text(car, "/id"), holder, "left: {why}");
                Ok(false)
            }
            Verdict::Return(reason) => {
                self.give_back(
                    car,
                    step,
                    &holder,
                    &reason,
                    editor.named(),
                    from_run.as_deref(),
                    decl,
                    at,
                    rule,
                )
                .await
            }
        }
    }

    /// A CLAIMED step: lapsed by [`judge_claim`] once its run has closed —
    /// held by the car's latest editor, a CHANGES its repair answered
    /// (802e207d), a RELEASE its car has moved past (70192032), or a run
    /// that recorded no verdict (design efb0e44d car 3). A claim got past
    /// the claim door, but that door judged the editor as it stood THEN; a
    /// repair since can make the reviewer the latest editor, so the editor
    /// is read again here.
    async fn consider_claim(
        &self,
        car: &Value,
        step: &Value,
        raw_holder: &str,
        firing: &Firing<'_>,
        runs: &mut BTreeMap<String, Option<Value>>,
    ) -> Result<bool, HandlerError> {
        let Firing {
            agents,
            decl,
            at,
            rule,
            ..
        } = *firing;
        if text(step, "/metadata/agent_profile") != Some(decl.profile.as_str())
            || decl.unclaimed_minutes.is_none()
        {
            return Ok(false);
        }
        let Some(car_id) = text(car, "/id") else {
            return Ok(false);
        };
        let run = match text(step, &format!("/metadata/{EDGE_KEY}")) {
            Some(run_id) => self.run(run_id, runs, rule).await,
            None => None,
        };
        let holder = canonical(agents, raw_holder);
        // The editor is read only for a claim whose run has closed: an
        // open run is never lapsed, so its car costs no further read.
        let closed = run
            .as_ref()
            .is_some_and(|r| r.get("status").and_then(Value::as_str) == Some("closed"));
        // The run the editor was read from is not passed on: a claim's
        // return stamps no `built_by` (`built_by` is the FIRST editor, D2,
        // and the claim door reads the run itself since car 1).
        let editor = if closed {
            self.claim_editor(car, agents, runs, rule).await
        } else {
            EditorRead::Unread
        };
        match judge_claim(step, car, &holder, editor.as_editor(), run.as_ref(), decl) {
            Verdict::Leave(why) => {
                tracing::debug!(rule, packet = %car_id, holder = raw_holder, "left: {why}");
                Ok(false)
            }
            Verdict::Return(reason) => {
                self.give_back(
                    car,
                    step,
                    &holder,
                    &reason,
                    editor.named(),
                    None,
                    decl,
                    at,
                    rule,
                )
                .await
            }
        }
    }

    /// THE MARKER (backlog c9cbf382): a `step.assigned.<kind>` names one
    /// step, and only that step is judged, on a fresh read of its packet —
    /// the payload's own metadata filtered the firing (the rule's `when`)
    /// but never decides. A claim, a packet of another kind, or one no
    /// longer open is passed over before the agents registry is read.
    async fn answer_assignment(
        &self,
        job_id: &str,
        step_id: &str,
        decl: &Declaration,
        now: DateTime<Utc>,
        at: &str,
        rule: &str,
    ) -> Result<(), HandlerError> {
        let car = self.packet(job_id, rule).await?;
        if text(&car, "/kind") != Some(decl.kind.as_str()) || text(&car, "/status") != Some("open")
        {
            tracing::debug!(rule, packet = %job_id, "left: not an open `{}`", decl.kind);
            return Ok(());
        }
        let Some(step) = car
            .get("steps")
            .and_then(Value::as_array)
            .and_then(|steps| {
                steps
                    .iter()
                    .find(|s| s.get("id").and_then(Value::as_str) == Some(step_id))
            })
            .cloned()
        else {
            return Ok(());
        };
        if nominee(&step).is_none()
            || text(&step, "/metadata/agent_profile") != Some(decl.profile.as_str())
        {
            tracing::debug!(rule, packet = %job_id, step = %step_id, "left: not a nominated review");
            return Ok(());
        }
        let agents = self.agents(rule).await?;
        let firing = Firing {
            agents: &agents,
            decl,
            now,
            at,
            rule,
        };
        let returned = self
            .consider(&car, &step, &firing, &mut BTreeMap::new())
            .await?;
        tracing::info!(
            rule, packet = %job_id, step = %step_id, returned,
            "answered a review nomination on its marker"
        );
        Ok(())
    }
}

/// What one firing judges with: the registry read once, the rule's
/// declaration, and the instant it stamps.
#[derive(Clone, Copy)]
struct Firing<'a> {
    agents: &'a [Value],
    decl: &'a Declaration,
    now: DateTime<Utc>,
    at: &'a str,
    rule: &'a str,
}

/// A READY step's holder, trimmed.
fn nominee(step: &Value) -> Option<&str> {
    (step.get("status").and_then(Value::as_str) == Some("ready"))
        .then(|| text(step, "/assignee_id"))
        .flatten()
}

/// An ACTIVE step's holder, trimmed: a claim (802e207d).
fn claimant(step: &Value) -> Option<&str> {
    (step.get("status").and_then(Value::as_str) == Some("active"))
        .then(|| text(step, "/assignee_id"))
        .flatten()
}

#[async_trait]
impl Handler for JobsReturnStrandedReview {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, ArgValue)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let decl = declaration(args).map_err(HandlerError::Permanent)?;
        let rule = ctx.rule_name.as_str();
        let now = ctx.firing_instant()?;
        let at = now.to_rfc3339();
        let payload = &ctx.event_payload;
        // THE MARKER: one step, named by the assignment it announces.
        if let (Some(job_id), Some(step_id)) = (
            payload.get("job_id").and_then(Value::as_str),
            payload.get("step_id").and_then(Value::as_str),
        ) {
            if decl.unclaimed_minutes.is_some() {
                return Err(HandlerError::Permanent(format!(
                    "rule {rule:?} on {}: `unclaimed_minutes` is the sweep's bound — a \
                     nomination is never past it at the moment it is made, and the marker \
                     judges only the builder half; drop the arg from this rule",
                    ctx.triggering_topic
                )));
            }
            return self
                .answer_assignment(job_id, step_id, &decl, now, &at, rule)
                .await;
        }
        if decl.unclaimed_minutes.is_none() {
            return Err(HandlerError::Permanent(format!(
                "rule {rule:?} on {}: `unclaimed_minutes` is not declared on the rule — the \
                 sweep's bound is the rule's to state, and without it the unclaimed half is \
                 not running",
                ctx.triggering_topic
            )));
        }
        // THE SWEEP: the board slim; only a packet holding a nomination
        // is read whole.
        let board = jobs_where_slim(
            &self.client,
            self.base(),
            &format!("kind={}&status=open", decl.kind),
            rule,
        )
        .await?;
        let held: Vec<&str> = board
            .iter()
            .filter(|job| {
                job.get("steps")
                    .and_then(Value::as_array)
                    .is_some_and(|steps| {
                        steps
                            .iter()
                            .any(|s| nominee(s).is_some() || claimant(s).is_some())
                    })
            })
            .filter_map(|job| text(job, "/id"))
            .collect();
        if held.is_empty() {
            tracing::info!(
                rule,
                packets = board.len(),
                returned = 0,
                "no nomination stands"
            );
            return Ok(());
        }
        let agents = self.agents(rule).await?;
        let firing = Firing {
            agents: &agents,
            decl: &decl,
            now,
            at: &at,
            rule,
        };
        let mut runs: BTreeMap<String, Option<Value>> = BTreeMap::new();
        let mut returned = 0usize;
        for id in held {
            // The record as it stands now; the slim row carries no step
            // metadata, and only this read decides.
            let car = self.packet(id, rule).await?;
            let steps: Vec<Value> = car
                .get("steps")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for step in steps.iter() {
                if self.consider(&car, step, &firing, &mut runs).await? {
                    returned += 1;
                }
            }
        }
        tracing::info!(
            rule,
            packets = board.len(),
            returned,
            "returned stranded review nominations to their station's queue"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::listing_stub;
    use super::*;

    const NOW: &str = "2026-11-15T18:00:00Z";
    const RULE: &str = "a-stranded-review-nomination-returns-to-its-station";
    const BOARD: &str = "/api/jobs?kind=ship-a-change&status=open";
    const CAR: &str = "/api/jobs/car-1";
    const RUN: &str = "/api/jobs/run-b";
    const STATION: &str = "f675e19a-7c36-453f-bbac-e206aced63ab";

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(NOW)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn decl() -> Declaration {
        Declaration {
            kind: "ship-a-change".into(),
            profile: "reviewer".into(),
            unclaimed_minutes: Some(120),
        }
    }

    fn args() -> Vec<(String, ArgValue)> {
        vec![
            ("kind".into(), ArgValue::String("ship-a-change".into())),
            ("profile".into(), ArgValue::String("reviewer".into())),
            ("unclaimed_minutes".into(), ArgValue::Int(120)),
        ]
    }

    fn agents() -> Vec<Value> {
        vec![
            json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"]}),
            json!({"id": "agent-claude-b", "aliases": ["claude-b@algedonic.dev"]}),
            json!({"id": "agent-codex", "aliases": ["codex@algedonic.dev"]}),
        ]
    }

    /// A ready reviewer step nominated to `holder` at `nominated_at`.
    fn review(holder: &str, nominated_at: Option<&str>) -> Value {
        let mut md = json!({
            "agent_profile": "reviewer", "agent_model": "opus-5-5",
            "at": STATION, "authority_role": "platform-admin",
        });
        if let Some(t) = nominated_at {
            md[NOMINATION_KEY] = json!({"assignee_id": holder, "at": t,
                "by": "claude@algedonic.dev", "why": "rebalance"});
        }
        json!({"id": "step-lr", "spec_slug": "landed-review", "status": "ready",
               "assignee_id": holder, "metadata": md})
    }

    fn car(built_by: Option<&str>, step: Value) -> Value {
        let mut md = json!({"agent_run": "run-b", "merged": "true"});
        if let Some(b) = built_by {
            md[BUILT_BY] = json!(b);
        }
        json!({"id": "car-1", "kind": "ship-a-change", "status": "open",
               "metadata": md, "steps": [step]})
    }

    fn builder_run_row(holder: &str) -> Value {
        json!({"id": "run-b", "kind": "agent-run", "status": "closed",
               "steps": [{"id": "b1", "spec_slug": "building", "assignee_id": holder,
                          "status": "completed"}]})
    }

    fn listing(rows: Vec<Value>) -> Value {
        let n = rows.len();
        json!({"data": rows, "total": n})
    }

    fn slim(car: &Value) -> Value {
        let mut s = car.clone();
        for step in s["steps"].as_array_mut().unwrap() {
            step.as_object_mut().unwrap().remove("metadata");
        }
        s
    }

    /// `sent` gives back the step as judged, and what the door then writes
    /// is nobody's: the nomination off, the run edge untouched.
    fn returns_to_nobody(sent: &Value, status: &str, holder: &str) {
        use boss_jobs::step_release::StepReturn;
        assert_eq!(
            (&sent["judged"]["status"], &sent["judged"]["holder"]),
            (&json!(status), &json!(holder))
        );
        let door: StepReturn = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(door.refusal(), None, "{sent}");
        assert_eq!(door.assignee_id(), None);
        let writes = door.metadata();
        assert_eq!(writes.get(NOMINATION_KEY), Some(&Value::Null));
        assert!(!writes.contains_key(EDGE_KEY), "{writes:?}");
    }

    fn ctx() -> InvocationContext {
        InvocationContext {
            event_timestamp: None,
            rule_name: RULE.into(),
            triggering_event_id: format!("clock-tick:{NOW}"),
            triggering_topic: "clock.tick".into(),
            event_payload: json!({"_at": NOW}),
        }
    }

    // -- the verdict ------------------------------------------------------

    /// THE MEASURED CASE: a landed review named to the agent that built
    /// the car goes back at once, whatever the nomination's age.
    #[test]
    fn a_review_named_to_its_builder_goes_back_at_once() {
        let step = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        assert_eq!(
            judge(
                &step,
                "agent-claude-b",
                Some("agent-claude-b"),
                &agents(),
                &decl(),
                false,
                now()
            ),
            Verdict::Return(Reason::Builder)
        );
    }

    #[test]
    fn a_nomination_unclaimed_past_the_bound_goes_back() {
        let step = review("agent-codex", Some("2026-11-15T10:24:00Z"));
        assert_eq!(
            judge(
                &step,
                "agent-codex",
                Some("agent-claude-b"),
                &agents(),
                &decl(),
                false,
                now()
            ),
            Verdict::Return(Reason::Unclaimed { minutes: 456 })
        );
    }

    #[test]
    fn a_fresh_nomination_of_another_reviewer_stands() {
        let step = review("agent-codex", Some("2026-11-15T17:00:00Z"));
        assert!(matches!(
            judge(
                &step,
                "agent-codex",
                Some("agent-claude-b"),
                &agents(),
                &decl(),
                false,
                now()
            ),
            Verdict::Leave(_)
        ));
    }

    /// The nomination's own record spells the holder by login: one actor.
    #[test]
    fn a_nomination_spelled_by_login_is_its_agents_nomination() {
        let mut step = review("agent-codex", Some("2026-11-15T10:00:00Z"));
        step["metadata"][NOMINATION_KEY]["assignee_id"] = json!("codex@algedonic.dev");
        assert!(matches!(
            judge(&step, "agent-codex", None, &agents(), &decl(), false, now()),
            Verdict::Return(Reason::Unclaimed { .. })
        ));
    }

    /// No evidence is not a pass: an undated nomination is left.
    #[test]
    fn an_undated_nomination_is_left_and_said_so() {
        let step = review("agent-codex", None);
        let Verdict::Leave(why) =
            judge(&step, "agent-codex", None, &agents(), &decl(), false, now())
        else {
            panic!("an undated nomination must be left");
        };
        assert!(why.contains("cannot be read"), "{why}");
    }

    #[test]
    fn a_claim_another_profile_or_an_open_run_is_never_taken() {
        let mut active = review("agent-claude-b", Some("2026-11-15T01:00:00Z"));
        active["status"] = json!("active");
        let mut build = review("agent-claude-b", Some("2026-11-15T01:00:00Z"));
        build["metadata"]["agent_profile"] = json!("builder");
        let open = review("agent-claude-b", Some("2026-11-15T01:00:00Z"));
        let b = Some("agent-claude-b");
        for (step, run_open) in [(&active, false), (&build, false), (&open, true)] {
            assert!(
                matches!(
                    judge(
                        step,
                        "agent-claude-b",
                        b,
                        &agents(),
                        &decl(),
                        run_open,
                        now()
                    ),
                    Verdict::Leave(_)
                ),
                "{step}"
            );
        }
    }

    #[test]
    fn the_actor_is_one_however_it_signed() {
        assert_eq!(
            canonical(&agents(), "claude-b@algedonic.dev"),
            "agent-claude-b"
        );
        assert_eq!(canonical(&agents(), "agent-claude-b"), "agent-claude-b");
        assert_eq!(canonical(&agents(), "emp-david"), "emp-david");
        assert_eq!(
            run_builder(&builder_run_row("agent-claude-b")),
            Some("agent-claude-b")
        );
    }

    #[test]
    fn every_arg_is_the_rules_to_state() {
        assert_eq!(declaration(&args()), Ok(decl()));
        for name in ["kind", "profile"] {
            let missing: Vec<_> = args().into_iter().filter(|(k, _)| k != name).collect();
            assert!(declaration(&missing).unwrap_err().contains(name), "{name}");
        }
        // The bound is the sweep's to state; which trigger needs it is
        // the invocation's to judge (`each_trigger_refuses_...`).
        let unbound: Vec<_> = args()
            .into_iter()
            .filter(|(k, _)| k != "unclaimed_minutes")
            .collect();
        assert_eq!(declaration(&unbound).map(|d| d.unclaimed_minutes), Ok(None));
        let mut zero = args();
        zero[2].1 = ArgValue::Int(0);
        assert!(declaration(&zero).is_err());
    }

    // -- end to end, against the stub jobs API ---------------------------

    async fn serve(full: Value, run: Value) -> listing_stub::Stub {
        listing_stub::serve(vec![
            (BOARD, listing(vec![slim(&full)])),
            ("/api/agents", listing(agents())),
            (RUN, run),
            (CAR, full),
        ])
        .await
    }

    /// PINNED: a car opened at green carries no `built_by`; its builder
    /// is read off the builder run, stamped on the car so the station
    /// pull keeps it out, and only then does the step go back, in one
    /// write.
    #[tokio::test]
    async fn a_landed_review_named_to_its_builder_returns_to_the_station() {
        let full = car(None, review("agent-claude-b", Some("2026-11-15T17:59:00Z")));
        let stub = serve(full, builder_run_row("agent-claude-b")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        let paths: Vec<&str> = sent.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "PATCH /api/jobs/car-1/metadata",
                "POST /api/jobs/car-1/steps/step-lr/return-claim",
            ],
            "{sent:?}"
        );
        assert_eq!(sent[0].1, json!({"built_by": "agent-claude-b"}));
        let merge = &sent[1].1;
        returns_to_nobody(merge, "ready", "agent-claude-b");
        let note = &merge[NOTE_KEY];
        assert_eq!(note["reason"], "builder");
        assert_eq!(note["builder"], "agent-claude-b");
        assert_eq!(note["builder_from_run"], "run-b");
        assert_eq!(note["station"], STATION);
        assert_eq!(note["at"], "2026-11-15T18:00:00+00:00");
    }

    /// A car that records its builder is not written; the step goes back
    /// on its age alone.
    #[tokio::test]
    async fn an_old_nomination_returns_without_touching_the_car() {
        let full = car(
            Some("claude-b@algedonic.dev"),
            review("agent-codex", Some("2026-11-15T10:24:00Z")),
        );
        let stub = serve(full, builder_run_row("agent-claude-b")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        let writes = stub.writes();
        assert_eq!(writes, ["POST /api/jobs/car-1/steps/step-lr/return-claim",]);
        // The latest editor is the run's agent first (design efb0e44d car
        // 3; before it, `built_by` answered and no run was read), so the
        // run is read once — and the car, which records `built_by`, is
        // still not written.
        assert_eq!(stub.read_count(RUN), 1, "the latest editor reads the run");
        assert_eq!(stub.sent()[0].1[NOTE_KEY]["reason"], "unclaimed");
    }

    /// Idempotent: a step already back at its station holds no nominee,
    /// and nothing is read whole or written.
    #[tokio::test]
    async fn a_returned_step_is_passed_over() {
        let mut step = review("agent-claude-b", None);
        step["assignee_id"] = Value::Null;
        let stub = serve(car(None, step), builder_run_row("agent-claude-b")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
        assert_eq!(stub.read_count(CAR), 0);
    }

    /// An empty agents registry is a dark read, never "no agents".
    #[tokio::test]
    async fn an_empty_agents_registry_refuses() {
        let full = car(None, review("agent-claude-b", Some("2026-11-15T17:59:00Z")));
        let stub = listing_stub::serve(vec![
            (BOARD, listing(vec![slim(&full)])),
            ("/api/agents", listing(vec![])),
            (CAR, full),
        ])
        .await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        let err = h.invoke(&args(), &ctx()).await.unwrap_err();
        assert!(matches!(err, HandlerError::Permanent(_)), "{err:?}");
        assert!(stub.writes().is_empty());
    }

    // -- the assignment marker: the builder half, at once (c9cbf382) ------

    const EVENT_RULE: &str = "a-review-nominated-to-its-builder-returns-to-its-station";

    /// The event rule declares no bound: it judges only the builder half.
    fn event_args() -> Vec<(String, ArgValue)> {
        args()
            .into_iter()
            .filter(|(k, _)| k != "unclaimed_minutes")
            .collect()
    }

    /// The `step.assigned.<kind>` marker a nomination emits
    /// (`boss_jobs::http::steps`): the step and packet ids, the new
    /// assignee and the step's metadata.
    fn assigned(step: &Value) -> InvocationContext {
        InvocationContext {
            event_timestamp: Some(now()),
            rule_name: EVENT_RULE.into(),
            triggering_event_id: "evt-assigned-1".into(),
            triggering_topic: "step.assigned.task".into(),
            event_payload: json!({
                "job_id": "car-1", "step_id": "step-lr", "kind": "task",
                "assignee_id": step["assignee_id"], "metadata": step["metadata"],
            }),
        }
    }

    /// Only the car and its run are routed: the board is never read.
    async fn serve_one(full: Value, run: Value) -> listing_stub::Stub {
        listing_stub::serve(vec![
            ("/api/agents", listing(agents())),
            (RUN, run),
            (CAR, full),
        ])
        .await
    }

    #[test]
    fn without_a_bound_only_the_builder_half_is_judged() {
        let no_bound = Declaration {
            unclaimed_minutes: None,
            ..decl()
        };
        let mine = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        assert_eq!(
            judge(
                &mine,
                "agent-claude-b",
                Some("agent-claude-b"),
                &agents(),
                &no_bound,
                false,
                now()
            ),
            Verdict::Return(Reason::Builder)
        );
        // Nominated eleven hours ago to another reviewer: the sweep's
        // bound would return it; the marker never does.
        let old = review("agent-codex", Some("2026-11-15T07:00:00Z"));
        assert!(matches!(
            judge(
                &old,
                "agent-codex",
                Some("agent-claude-b"),
                &agents(),
                &no_bound,
                false,
                now()
            ),
            Verdict::Leave(_)
        ));
    }

    /// THE CLAIM (c9cbf382): a nomination of the car's own builder is
    /// answered on the marker it emits — no tick, no board read — with
    /// the same writes the sweep makes.
    #[tokio::test]
    async fn a_nomination_of_the_builder_is_answered_on_its_marker() {
        let step = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        let stub = serve_one(car(None, step.clone()), builder_run_row("agent-claude-b")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&event_args(), &assigned(&step)).await.unwrap();
        assert_eq!(
            stub.writes(),
            [
                "PATCH /api/jobs/car-1/metadata",
                "POST /api/jobs/car-1/steps/step-lr/return-claim",
            ]
        );
        assert_eq!(stub.read_count(BOARD), 0, "the marker reads no board");
        let note = &stub.sent()[1].1[NOTE_KEY];
        assert_eq!(note["reason"], "builder");
        assert_eq!(note["rule"], EVENT_RULE);
        assert_eq!(note["bound_minutes"], Value::Null);
    }

    /// The marker never applies the unclaimed half, however old the
    /// nomination record it finds.
    #[tokio::test]
    async fn a_marker_for_another_reviewer_returns_nothing() {
        let step = review("agent-codex", Some("2026-11-15T07:00:00Z"));
        let stub = serve_one(
            car(Some("agent-claude-b"), step.clone()),
            builder_run_row("agent-claude-b"),
        )
        .await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&event_args(), &assigned(&step)).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// A claim (`active`), a packet of another kind, and a closed car are
    /// not this rule's, and the agents registry is not even read.
    #[tokio::test]
    async fn a_claim_or_another_kind_on_the_marker_is_left() {
        let mut claimed = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        claimed["status"] = json!("active");
        let mine = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        let mut other_kind = car(None, mine.clone());
        other_kind["kind"] = json!("backlog-item");
        let mut closed = car(None, mine.clone());
        closed["status"] = json!("closed");
        for (full, step) in [
            (car(None, claimed.clone()), claimed.clone()),
            (other_kind, mine.clone()),
            (closed, mine.clone()),
        ] {
            let stub = serve_one(full.clone(), builder_run_row("agent-claude-b")).await;
            let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
            h.invoke(&event_args(), &assigned(&step)).await.unwrap();
            assert!(stub.writes().is_empty(), "{full}");
            assert_eq!(stub.read_count("/api/agents"), 0, "{full}");
        }
    }

    /// Each trigger refuses the other's declaration by name: a marker
    /// rule that declares a bound would run the half the marker must
    /// never run, and a sweep without one is half a rule.
    #[tokio::test]
    async fn each_trigger_refuses_the_others_declaration() {
        let step = review("agent-claude-b", Some("2026-11-15T17:59:00Z"));
        let stub = serve_one(car(None, step.clone()), builder_run_row("agent-claude-b")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        let err = h.invoke(&args(), &assigned(&step)).await.unwrap_err();
        assert!(
            matches!(&err, HandlerError::Permanent(m) if m.contains("unclaimed_minutes")),
            "{err:?}"
        );
        let err = h.invoke(&event_args(), &ctx()).await.unwrap_err();
        assert!(
            matches!(&err, HandlerError::Permanent(m) if m.contains("unclaimed_minutes")),
            "{err:?}"
        );
        assert!(stub.writes().is_empty());
    }

    /// The shipped rules: the fifteen-minute sweep declares the reviewer
    /// profile and the step's own two-hour expectation; its twin on the
    /// assignment marker declares the same profile and no bound, and its
    /// `when` names that profile so a non-review assignment never reads
    /// a packet.
    #[test]
    fn the_shipped_rules_declare_the_sweep_and_its_marker_twin() {
        let raw =
            boss_dispatcher::rules::registry::parse_raw_path(boss_testing::dispatcher_rules_dir())
                .expect("parse the shipped rule registry");
        let mine: Vec<_> = raw
            .rules
            .iter()
            .filter(|r| r.do_steps.iter().any(|d| d.handler == HANDLER))
            .collect();
        let parsed = |rule: &boss_dispatcher::rules::registry::RawRule| -> Vec<(String, ArgValue)> {
            rule.do_steps
                .iter()
                .flat_map(|d| d.args.iter())
                .map(|(k, v)| {
                    let v = v.trim();
                    let value = match v.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                        Some(s) => ArgValue::String(s.to_string()),
                        None => ArgValue::Int(v.parse().unwrap_or(-1)),
                    };
                    (k.clone(), value)
                })
                .collect()
        };
        let sweep = mine
            .iter()
            .find(|r| r.name == RULE)
            .expect("the sweep is shipped");
        assert!(sweep.on_event.is_none() && sweep.schedule.is_some());
        assert_eq!(declaration(&parsed(sweep)), Ok(decl()), "{}", sweep.name);
        let event = mine
            .iter()
            .find(|r| r.name == EVENT_RULE)
            .expect("the marker twin is shipped");
        assert_eq!(event.on_event.as_deref(), Some("step.assigned.*"));
        let event_decl = declaration(&parsed(event)).expect("the twin's args parse");
        assert_eq!(
            event_decl,
            Declaration {
                unclaimed_minutes: None,
                ..decl()
            }
        );
        let when = event
            .when
            .as_deref()
            .expect("the twin filters on its profile");
        assert!(
            when.contains(&format!(
                "metadata.agent_profile = \"{}\"",
                event_decl.profile
            )),
            "{when}"
        );
        assert_eq!(mine.len(), 2, "the sweep and its twin, and no third");
    }

    // -- a CHANGES round its repair has answered (802e207d) --------------

    const CHANGES_RUN: &str = "/api/jobs/run-r";

    /// A held car's review CLAIMED by the reviewer whose run `run-r`
    /// recorded its verdict, the car's hold now bound at `held`.
    fn changes_review(held: &str) -> Value {
        let mut step = review("agent-claude-b", Some("2026-11-15T01:00:00Z"));
        step["id"] = json!("step-rv");
        step["spec_slug"] = json!("review");
        step["status"] = json!("active");
        step["metadata"][EDGE_KEY] = json!("run-r");
        step["metadata"]["hold"] = json!("trust boundary");
        step["metadata"]["hold_sha"] = json!(held);
        step
    }

    fn changes_run(status: &str, verdict: &str, car: &str, reviewed: &str) -> Value {
        json!({"id": "run-r", "kind": "agent-run", "status": status,
               "metadata": {"review": {"car": car, "verdict": verdict,
                                       "reviewed_sha": reviewed}}})
    }

    /// THE CASE (802e207d): the reviewer's run closed on CHANGES at
    /// `aaaa`, the repair's green moved the hold to `bbbb`, and the step
    /// still stands claimed by that reviewer — so the re-review can only
    /// fall back to it. The sweep returns it once the hold has moved, and
    /// never before: a CHANGES still standing at the held head is a
    /// review that is done and waits on its repair.
    #[test]
    fn a_changes_review_returns_once_the_repair_moved_the_hold() {
        let step = changes_review("bbbb");
        let run = changes_run("closed", "changes", "car-1", "aaaa");
        assert_eq!(
            judge_repaired(&step, "car-1", Some(&run), &decl()),
            Verdict::Return(Reason::Repaired {
                run: "run-r".into(),
                reviewed: "aaaa".into(),
                held: "bbbb".into(),
            })
        );
        let same = changes_run("closed", "changes", "car-1", "bbbb");
        let abbreviated = changes_run("closed", "changes", "car-1", "bb");
        let open = changes_run("open", "changes", "car-1", "aaaa");
        let release = changes_run("closed", "release", "car-1", "aaaa");
        let other = changes_run("closed", "changes", "car-2", "aaaa");
        for run in [
            Some(&same),
            Some(&abbreviated),
            Some(&open),
            Some(&release),
            Some(&other),
            None,
        ] {
            assert!(
                matches!(
                    judge_repaired(&step, "car-1", run, &decl()),
                    Verdict::Leave(_)
                ),
                "{run:?}"
            );
        }
        // The marker's firing never judges a claim, and a ready step is
        // the nomination half's, not this one's.
        let no_bound = Declaration {
            unclaimed_minutes: None,
            ..decl()
        };
        assert!(matches!(
            judge_repaired(&step, "car-1", Some(&run), &no_bound),
            Verdict::Leave(_)
        ));
        let mut ready = step.clone();
        ready["status"] = json!("ready");
        assert!(matches!(
            judge_repaired(&ready, "car-1", Some(&run), &decl()),
            Verdict::Leave(_)
        ));
    }

    async fn serve_changes(full: Value, run: Value) -> listing_stub::Stub {
        listing_stub::serve(vec![
            (BOARD, listing(vec![slim(&full)])),
            ("/api/agents", listing(agents())),
            (CHANGES_RUN, run),
            (CAR, full),
        ])
        .await
    }

    /// PINNED (efe5454e, David 2026-12-17; until then be65f8ef kept the
    /// reviewer): a repaired CHANGES round goes back `ready` and NOBODY'S,
    /// where any independent seat's pull reaches it. The case is car
    /// a4abddc8, 2026-12-25T13:15Z: this sweep named its re-review to
    /// agent-codex although agent-claude could take it too. Its one write
    /// names the CHANGES run and both heads.
    #[tokio::test]
    async fn a_repaired_cars_re_review_waits_unnamed_at_its_station() {
        let full = car(Some("agent-claude"), changes_review("bbbb"));
        let stub = serve_changes(full, changes_run("closed", "changes", "car-1", "aaaa")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim",]
        );
        let merge = &stub.sent()[0].1;
        returns_to_nobody(merge, "active", "agent-claude-b");
        let note = &merge[NOTE_KEY];
        assert_eq!(note["reason"], "repaired");
        assert_eq!(note["actor"], "agent-claude-b");
        assert_eq!(note["changes_run"], "run-r");
        assert_eq!(note["reviewed_sha"], "aaaa");
        assert_eq!(note["hold_sha"], "bbbb");
        assert_eq!(merge[LAPSED_KEY]["rule"], "changes-repaired");
    }

    /// THE ITEM'S OWN CASE (efe5454e): four held reviews, each with two
    /// eligible seats, end unassigned. Every car was built by
    /// agent-claude, so agent-claude-b and agent-codex may both review it;
    /// two rounds were each seat's. None is named to anybody, on the step
    /// or in a nomination record.
    #[tokio::test]
    async fn four_held_reviews_with_two_eligible_seats_end_unassigned() {
        let reviewers = [
            "agent-claude-b",
            "agent-codex",
            "agent-claude-b",
            "agent-codex",
        ];
        let paths: Vec<(&str, &str)> = vec![
            ("/api/jobs/car-1", "/api/jobs/run-1"),
            ("/api/jobs/car-2", "/api/jobs/run-2"),
            ("/api/jobs/car-3", "/api/jobs/run-3"),
            ("/api/jobs/car-4", "/api/jobs/run-4"),
        ];
        let mut board = Vec::new();
        let mut routes = Vec::new();
        for ((car_path, run_path), reviewer) in paths.into_iter().zip(reviewers) {
            let id = car_path.trim_start_matches("/api/jobs/");
            let run_id = run_path.trim_start_matches("/api/jobs/");
            let mut step = changes_review("bbbb");
            step["assignee_id"] = json!(reviewer);
            step["metadata"][NOMINATION_KEY]["assignee_id"] = json!(reviewer);
            step["metadata"][EDGE_KEY] = json!(run_id);
            let mut full = car(Some("agent-claude"), step);
            full["id"] = json!(id);
            let mut run = changes_run("closed", "changes", id, "aaaa");
            run["id"] = json!(run_id);
            board.push(slim(&full));
            routes.push((car_path, full));
            routes.push((run_path, run));
        }
        routes.push((BOARD, listing(board)));
        routes.push(("/api/agents", listing(agents())));
        routes.push((RUN, builder_run_row("agent-claude")));
        let stub = listing_stub::serve(routes).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        let sent = stub.sent();
        assert_eq!(sent.len(), 4, "{sent:#?}");
        for ((to, returned), reviewer) in sent.iter().zip(reviewers) {
            assert!(to.ends_with("/return-claim"), "{to}");
            assert_eq!(returned[NOTE_KEY]["reason"], "repaired", "{to}");
            returns_to_nobody(returned, "active", reviewer);
        }
    }

    /// L10, THE LATEST EDITOR NEVER REVIEWS (be65f8ef's trust boundary):
    /// the reviewer that asked for the changes REPAIRED the car itself,
    /// so the car's run now names it. The claim lapses as the latest
    /// editor's, not as a repaired round, and the queue and the claim door
    /// both keep that seat out.
    #[tokio::test]
    async fn a_reviewer_that_repaired_the_car_lapses_as_its_latest_editor() {
        let mut step = changes_review("bbbb");
        step["assignee_id"] = json!("agent-claude-b");
        let full = car(Some("agent-codex"), step);
        let stub = serve_claim(
            full,
            changes_run("closed", "changes", "car-1", "aaaa"),
            Some(repairer_run()),
        )
        .await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim",]
        );
        let merge = &stub.sent()[0].1;
        assert_eq!(merge[NOTE_KEY]["reason"], "builder", "{merge}");
        assert_eq!(merge[LAPSED_KEY]["rule"], "not-latest-editor");
        returns_to_nobody(merge, "active", "agent-claude-b");
    }

    /// The hold still stands at the head the CHANGES judged: the review
    /// is done and its repair is owed, so nothing is written.
    #[tokio::test]
    async fn a_changes_review_awaiting_its_repair_stays_claimed() {
        let full = car(Some("agent-claude"), changes_review("aaaa"));
        let stub = serve_changes(full, changes_run("closed", "changes", "car-1", "aaaa")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    // -- the lapse (design efb0e44d car 3) ---------------------------------

    /// A reviewer run `run-r` that closed, recording `verdict` for car-1
    /// at `aaaa` (no review at all when `verdict` is `None`).
    fn reviewer_run(verdict: Option<&str>) -> Value {
        let mut run = json!({"id": "run-r", "kind": "agent-run", "status": "closed",
                             "metadata": {"agent": "claude@algedonic.dev",
                                          "outcome": "landed"}});
        if let Some(v) = verdict {
            run["metadata"]["review"] =
                json!({"car": "car-1", "verdict": v, "reviewed_sha": "aaaa"});
        }
        run
    }

    /// THE RULE LAPSE: a claim held by the car's LATEST editor is no
    /// review, whatever it recorded, once its run has closed; an open run
    /// is never interrupted (D3: the door judges it when it reports).
    #[test]
    fn a_claim_held_by_the_cars_latest_editor_lapses_once_its_run_closed() {
        let step = changes_review("aaaa");
        let full = car(Some("agent-claude-b"), step.clone());
        for verdict in [None, Some("release"), Some("changes")] {
            let run = reviewer_run(verdict);
            assert_eq!(
                judge_claim(
                    &step,
                    &full,
                    "agent-claude-b",
                    Editor::Named("agent-claude-b"),
                    Some(&run),
                    &decl()
                ),
                Verdict::Return(Reason::Builder),
                "{verdict:?}"
            );
        }
        let mut open = reviewer_run(Some("release"));
        open["status"] = json!("open");
        assert!(matches!(
            judge_claim(
                &step,
                &full,
                "agent-claude-b",
                Editor::Named("agent-claude-b"),
                Some(&open),
                &decl()
            ),
            Verdict::Leave(_)
        ));
        // A car that records no editor offers its review to nobody, so a
        // closed claim on it lapses too (D2 fails closed).
        assert_eq!(
            judge_claim(
                &step,
                &full,
                "agent-claude-b",
                Editor::NoneRecorded,
                Some(&reviewer_run(Some("release"))),
                &decl()
            ),
            Verdict::Return(Reason::NoEditor)
        );
    }

    /// THE RUN-CLOSED LAPSE: a review claim whose run closed with no
    /// verdict for this car is nobody's work; it goes back. A recorded
    /// RELEASE stays: the release door reads it through this claim, and
    /// the step that owes the release is design efb0e44d car 4's.
    #[test]
    fn a_closed_claim_with_no_verdict_lapses_and_a_recorded_release_stays() {
        let step = changes_review("aaaa");
        let full = car(Some("agent-codex"), step.clone());
        let editor = || Editor::Named("agent-codex");
        assert_eq!(
            judge_claim(
                &step,
                &full,
                "agent-claude-b",
                editor(),
                Some(&reviewer_run(None)),
                &decl()
            ),
            Verdict::Return(Reason::RunClosed {
                run: "run-r".into(),
                ended: "landed".into(),
            })
        );
        match judge_claim(
            &step,
            &full,
            "agent-claude-b",
            editor(),
            Some(&reviewer_run(Some("release"))),
            &decl(),
        ) {
            Verdict::Leave(why) => assert!(why.contains("release owed"), "{why}"),
            other => panic!("a recorded release lapsed: {other:?}"),
        }
        // The CHANGES half is unchanged: returned once the hold moved.
        let moved = changes_review("bbbb");
        assert!(matches!(
            judge_claim(
                &moved,
                &full,
                "agent-claude-b",
                editor(),
                Some(&reviewer_run(Some("changes"))),
                &decl()
            ),
            Verdict::Return(Reason::Repaired { .. })
        ));
        // The marker never judges a claim.
        let no_bound = Declaration {
            unclaimed_minutes: None,
            ..decl()
        };
        assert!(matches!(
            judge_claim(
                &step,
                &full,
                "agent-claude-b",
                editor(),
                Some(&reviewer_run(None)),
                &no_bound
            ),
            Verdict::Leave(_)
        ));
    }

    /// THE LATEST EDITOR, NOT THE FIRST (197882a9; D6 collapses this
    /// reactor onto `boss_jobs::eligibility`): built by agent-codex and
    /// repaired by agent-claude-b, whose run the car's `agent_run` names.
    /// A nomination of the repairer goes back at once; a fresh one of the
    /// original builder stands.
    #[tokio::test]
    async fn a_nomination_of_the_repairer_goes_back_and_of_the_first_builder_stands() {
        let repaired = |holder: &str| {
            car(
                Some("agent-codex"),
                review(holder, Some("2026-11-15T17:59:00Z")),
            )
        };
        let repairer_run = json!({"id": "run-b", "kind": "agent-run", "status": "closed",
                                  "metadata": {"agent": "claude-b@algedonic.dev"}});
        let stub = serve(repaired("agent-claude-b"), repairer_run.clone()).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-lr/return-claim",]
        );
        let merge = &stub.sent()[0].1;
        assert_eq!(merge[NOTE_KEY]["reason"], "builder");
        assert_eq!(merge[NOTE_KEY]["builder"], "agent-claude-b");
        let lapsed = &merge[LAPSED_KEY];
        assert_eq!(lapsed["rule"], "not-latest-editor", "{lapsed}");
        assert_eq!(lapsed["holder"], "agent-claude-b");
        assert_eq!(lapsed["by"], RULE);

        let stub = serve(repaired("agent-codex"), repairer_run).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// PINNED: the live case on 2026-12-08 (cars b13b8de9, bab5a69c,
    /// 777774ad): a release recorded at the held head by a reviewer that
    /// is not the latest editor is written nowhere.
    #[tokio::test]
    async fn a_recorded_release_by_an_independent_reviewer_is_not_written() {
        let full = car(Some("agent-codex"), changes_review("aaaa"));
        let stub = serve_changes(full, reviewer_run(Some("release"))).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// The claim half end to end, with the car's builder run `run-b`
    /// SERVED (review 9c30842a, finding 2) or its read refused 503.
    async fn serve_claim(full: Value, run_r: Value, run_b: Option<Value>) -> listing_stub::Stub {
        let refused = run_b.is_none();
        let mut routes = vec![
            (BOARD, listing(vec![slim(&full)])),
            ("/api/agents", listing(agents())),
            (CHANGES_RUN, run_r),
            (CAR, full),
        ];
        if let Some(run) = run_b {
            routes.push((RUN, run));
        }
        let stub = listing_stub::serve(routes).await;
        if refused {
            stub.refuse(&format!("GET {RUN}"));
        }
        stub
    }

    /// Car-1 built by agent-codex, repaired by agent-claude-b (its
    /// `agent_run`, `run-b`, signed by claude-b), its review claimed by
    /// `holder` whose closed run `run-r` recorded RELEASE at the head.
    fn repaired_car_claimed_by(holder: &str) -> Value {
        let mut step = changes_review("aaaa");
        step["assignee_id"] = json!(holder);
        car(Some("agent-codex"), step)
    }

    fn repairer_run() -> Value {
        json!({"id": "run-b", "kind": "agent-run", "status": "closed",
               "metadata": {"agent": "claude-b@algedonic.dev"}})
    }

    /// BLOCKING (review 9c30842a, finding 1): the first builder may review
    /// a repaired car (197882a9) and has recorded RELEASE. A tick whose
    /// read of the car's run FAILS knows only `built_by`, which names that
    /// reviewer — and the claim door refuses on that uncertainty rather
    /// than judge by `built_by`. So the lapse writes nothing: no evidence
    /// is not a pass.
    #[tokio::test]
    async fn a_failed_read_of_the_cars_run_lapses_no_release_claim() {
        let full = repaired_car_claimed_by("agent-codex");
        let stub = serve_claim(full, reviewer_run(Some("release")), None).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.read_count(RUN) >= 1, "the car's run was asked for");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());
    }

    /// Finding 2: the latest editor is READ off the car's run in a claim
    /// test. The same RELEASE claim stands for the first builder and
    /// lapses for the repairer, whose own run edits the car.
    #[tokio::test]
    async fn a_claim_judges_the_editor_read_off_the_cars_run() {
        let stub = serve_claim(
            repaired_car_claimed_by("agent-codex"),
            reviewer_run(Some("release")),
            Some(repairer_run()),
        )
        .await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert!(stub.read_count(RUN) >= 1, "the car's run was read");
        assert!(stub.writes().is_empty(), "{:?}", stub.writes());

        let stub = serve_claim(
            repaired_car_claimed_by("agent-claude-b"),
            reviewer_run(Some("release")),
            Some(repairer_run()),
        )
        .await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim",]
        );
        let lapsed = &stub.sent()[0].1[LAPSED_KEY];
        assert_eq!(lapsed["rule"], "not-latest-editor", "{lapsed}");
        assert_eq!(lapsed["holder"], "agent-claude-b");
    }

    /// A claim that holds pool units is given up by the acquisition this
    /// firing read, so the door frees that one and no later one.
    #[tokio::test]
    async fn a_returned_claim_names_the_units_it_held() {
        let mut step = changes_review("bbbb");
        step["metadata"]["resource_claim"] = json!({"id": "claim-1"});
        let full = car(Some("agent-claude"), step);
        let stub = serve_changes(full, changes_run("closed", "changes", "car-1", "aaaa")).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(stub.sent()[0].1["judged"]["resource_claim_id"], "claim-1");
    }

    /// The run-closed lapse writes what it did: `lapsed` beside the note,
    /// judged on the claim's edge and hold, the edge itself untouched.
    #[tokio::test]
    async fn a_verdictless_closed_claim_returns_with_its_lapse_recorded() {
        let full = car(Some("agent-codex"), changes_review("aaaa"));
        let stub = serve_changes(full, reviewer_run(None)).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim",]
        );
        let merge = &stub.sent()[0].1;
        returns_to_nobody(merge, "active", "agent-claude-b");
        assert_eq!(merge[NOTE_KEY]["reason"], "run-closed");
        let lapsed = &merge[LAPSED_KEY];
        assert_eq!(lapsed["rule"], "run-closed", "{lapsed}");
        assert_eq!(lapsed["run"], "run-r");
        assert_eq!(
            lapsed["reason"],
            "its run run-r closed (landed) recording no verdict for this car"
        );
        assert_eq!(lapsed["at"], "2026-11-15T18:00:00+00:00");
    }

    // -- a RELEASE its car has moved past (70192032) -----------------------

    const READ: &str = "6af3f92308b33255fdb9d9d16b4808fc07e2b9cb";
    const REGATED: &str = "0aa962d618daf0dadee2f7688f0b60f0c6b38fd6";

    /// `run-r`, closed on a RELEASE of car-1 at `reviewed`.
    fn release_run(reviewed: &str) -> Value {
        let mut run = reviewer_run(Some("release"));
        run["metadata"]["review"]["reviewed_sha"] = json!(reviewed);
        run
    }

    fn judge_release(step: &Value, run: &Value) -> Verdict {
        judge_claim(
            step,
            &car(Some("agent-codex"), step.clone()),
            "agent-claude-b",
            Editor::Named("agent-codex"),
            Some(run),
            &decl(),
        )
    }

    /// THE CASE (car 2111f159, 2026-12-14): run 946404e0 RELEASED the car
    /// at 6af3f923 and closed, a green rerail held the car again at
    /// 0aa962d6, and the claim stood on the closed run over a head nobody
    /// had read until its holder freed it by hand. The sweep returns it,
    /// to nobody, with both heads on the note and the run edge untouched.
    #[tokio::test]
    async fn a_release_its_car_has_moved_past_returns_to_the_station() {
        let full = car(Some("agent-codex"), changes_review(REGATED));
        let stub = serve_changes(full, release_run(READ)).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim",]
        );
        let merge = &stub.sent()[0].1;
        returns_to_nobody(merge, "active", "agent-claude-b");
        let note = &merge[NOTE_KEY];
        assert_eq!(note["reason"], "release-superseded", "{note}");
        assert_eq!(note["release_run"], "run-r");
        assert_eq!(note["reviewed_sha"], READ);
        assert_eq!(note["hold_sha"], REGATED);
        let lapsed = &merge[LAPSED_KEY];
        assert_eq!(lapsed["rule"], "release-superseded", "{lapsed}");
        assert_eq!(lapsed["run"], "run-r");
    }

    /// `boss gate --rebase` replayed the car from READ to REGATED and
    /// recorded its commits' patch-ids at each (`review_carry`).
    fn replayed(step: Value, at_read: &str, at_regated: &str) -> Value {
        let mut car = car(Some("agent-codex"), step);
        let patch = boss_jobs::review_carry::replay_patch(
            &car,
            READ,
            REGATED,
            &[at_read.repeat(40)],
            &[at_regated.repeat(40)],
            "boss gate --rebase",
            "2026-12-28T00:00:00Z",
        )
        .unwrap();
        car["metadata"][boss_jobs::review_carry::REPLAYED] =
            patch[boss_jobs::review_carry::REPLAYED].clone();
        car
    }

    /// A clean replay moves the held head and keeps the change, and the
    /// release door frees the new head on the RELEASE of the old one. So
    /// the claim it reads that verdict through is not taken; a replay that
    /// changed a commit is another change, and is.
    #[tokio::test]
    async fn a_release_a_clean_replay_carries_keeps_its_claim() {
        for (at_regated, writes) in [("a", 0), ("b", 1)] {
            let full = replayed(changes_review(REGATED), "a", at_regated);
            let stub = serve_changes(full, release_run(READ)).await;
            let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
            h.invoke(&args(), &ctx()).await.unwrap();
            assert_eq!(stub.writes().len(), writes, "{:?}", stub.writes());
        }
    }

    #[tokio::test]
    async fn a_clean_replay_on_a_separate_release_car_owes_an_exact_head_review() {
        let mut full = replayed(changes_review(REGATED), "a", "a");
        full["steps"].as_array_mut().unwrap().push(json!({
            "id": "step-release",
            "spec_slug": "release",
            "status": "pending",
            "metadata": {}
        }));
        let stub = serve_changes(full.clone(), release_run(READ)).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();
        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim"]
        );
        let merge = &stub.sent()[0].1;
        returns_to_nobody(merge, "active", "agent-claude-b");
        assert_eq!(merge[NOTE_KEY]["reason"], "release-superseded");
        assert_eq!(merge[NOTE_KEY]["hold_sha"], REGATED);

        let mut reserved = full.clone();
        reserved["steps"][1]["metadata"]["releaser"] = json!("emp-david");
        full["metadata"]["operator_stop"] = json!("true");
        for braked in [reserved, full] {
            let stub = serve_changes(braked, release_run(READ)).await;
            let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
            h.invoke(&args(), &ctx()).await.unwrap();
            assert!(stub.writes().is_empty());
        }
    }

    /// The release is spent at the head it names or explicitly records as
    /// reviewed. Use at the old head alone leaves the carried review owed.
    #[tokio::test]
    async fn a_carried_release_is_spent_only_at_a_head_the_record_names() {
        for (used_at, reviewed_sha, expected_writes) in [
            (READ, None, 0),
            (REGATED, None, 1),
            (READ, Some(REGATED), 1),
        ] {
            let mut step = changes_review(REGATED);
            step["metadata"]["release"] = json!({
                "review": "RUN-R", "sha": used_at, "verdict": "release",
                "reviewed_sha": reviewed_sha
            });
            let stub = serve_changes(replayed(step, "a", "a"), release_run(READ)).await;
            let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
            h.invoke(&args(), &ctx()).await.unwrap();
            let sent = stub.sent();
            assert_eq!(
                sent.len(),
                expected_writes,
                "used at {used_at}, read {reviewed_sha:?}"
            );
            if let Some((_, merge)) = sent.first() {
                let note = &merge[NOTE_KEY];
                assert_eq!(note["reason"], "release-spent");
                assert_eq!(note["hold_sha"], REGATED);
            }
        }
    }

    #[tokio::test]
    async fn a_spent_release_on_an_active_review_returns_the_claim() {
        let mut step = changes_review(READ);
        step["metadata"]["release"] = json!({
            "review": "run-r", "sha": READ, "verdict": "release"
        });
        let full = car(Some("agent-codex"), step);
        let stub = serve_changes(full, release_run(READ)).await;
        let h = JobsReturnStrandedReview::with_client(api_client(), stub.base.clone());
        h.invoke(&args(), &ctx()).await.unwrap();

        assert_eq!(
            stub.writes(),
            ["POST /api/jobs/car-1/steps/step-rv/return-claim"]
        );
        let merge = &stub.sent()[0].1;
        returns_to_nobody(merge, "active", "agent-claude-b");
        assert_eq!(merge[NOTE_KEY]["reason"], "release-spent");
        assert_eq!(merge[NOTE_KEY]["release_run"], "run-r");
        assert_eq!(merge[NOTE_KEY]["hold_sha"], READ);
        assert_eq!(merge[LAPSED_KEY]["rule"], "release-spent");
    }

    #[test]
    fn a_spent_release_preserves_unheld_reserved_and_other_head_claims() {
        let mut held = changes_review(READ);
        held["metadata"]["release"] = json!({
            "review": "run-r", "sha": READ, "verdict": "release"
        });
        let run = release_run(READ);
        let with = |key: &str, value: Value| {
            let mut step = held.clone();
            step["metadata"][key] = value;
            step
        };
        let mut other_head = held.clone();
        other_head["metadata"]["release"]["sha"] = json!(REGATED);
        for (case, step) in [
            ("unheld", with("hold", Value::Null)),
            ("named releaser", with("releaser", json!("agent-codex"))),
            ("operator stop", with("operator_stop", json!("true"))),
            ("release at another head", other_head),
        ] {
            assert!(
                matches!(judge_release(&step, &run), Verdict::Leave(_)),
                "{case}"
            );
        }
        let mut stopped_car = car(Some("agent-codex"), held.clone());
        stopped_car["metadata"]["operator_stop"] = json!("true");
        assert!(matches!(
            judge_claim(
                &held,
                &stopped_car,
                "agent-claude-b",
                Editor::Named("agent-codex"),
                Some(&run),
                &decl(),
            ),
            Verdict::Leave(_)
        ));
    }

    /// WHAT STAYS. No RELEASE that can still be acted on is thrown away
    /// (design 3f853e64): one at the held head is owed its release, one on
    /// a car whose hold is lifted was spent and waits for a train, and one
    /// on a hold reserved to an operator or a named releaser owes no
    /// reviewer anything. A head that is absent or abbreviated proves no
    /// move, and an open run is a review in flight.
    #[test]
    fn a_release_still_owed_spent_reserved_or_unread_stays_claimed() {
        let moved = changes_review(REGATED);
        assert!(matches!(
            judge_release(&moved, &release_run(READ)),
            Verdict::Return(_)
        ));
        let with = |key: &str, value: Value| {
            let mut step = moved.clone();
            step["metadata"][key] = value;
            step
        };
        let mut open = release_run(READ);
        open["status"] = json!("open");
        let mut other_car = release_run(READ);
        other_car["metadata"]["review"]["car"] = json!("car-2");
        for (case, step, run) in [
            ("at the held head", moved.clone(), release_run(REGATED)),
            ("abbreviated", moved.clone(), release_run(&READ[..10])),
            ("hold lifted", with("hold", Value::Null), release_run(READ)),
            (
                "unbound hold",
                with(HOLD_SHA_KEY, Value::Null),
                release_run(READ),
            ),
            (
                "operator stop",
                with("operator_stop", json!("true")),
                release_run(READ),
            ),
            (
                "reserved",
                with("releaser", json!("agent-codex")),
                release_run(READ),
            ),
            ("open run", moved.clone(), open),
        ] {
            assert!(
                matches!(judge_release(&step, &run), Verdict::Leave(_)),
                "{case}"
            );
        }
        // A verdict on another car is no verdict here, as before.
        assert!(matches!(
            judge_release(&moved, &other_car),
            Verdict::Return(Reason::RunClosed { .. })
        ));
    }

    #[test]
    fn the_handler_is_registered_under_its_name() {
        let h = JobsReturnStrandedReview::new("http://unused");
        assert_eq!(h.name(), HANDLER);
        assert!(
            crate::cascade::handler_emits().contains_key(HANDLER),
            "the cascade table knows what this handler emits"
        );
    }
}
