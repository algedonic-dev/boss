//! A STEP RELEASE DOES NOT UNDO A REVIEW IN SILENCE (backlog d13c6642).
//!
//! WHY. Two acts share the word release. Releasing a STEP hands it back
//! from its holder; releasing a CAR lets a held car board. A held car's
//! RELEASE verdict stands only while its review step names the reviewer's
//! run ([`crate::car_release::verdict_stands`]), and a step release clears
//! that name. So emp-david, meaning to release the car, released its review
//! step and took off the review that would have let him release it: car
//! b09cabc8 on 2026-11-29, 4ca585bc on 12-16 and e854359c on 12-17. Each
//! release succeeded, nothing said so, and each car then owed a second
//! review.
//!
//! THE RULE, at the step merge door, so the CLI and the website share it. A
//! write that records a step release ([`crate::step_release::KEY`]) and
//! clears the run of a held car's review step is refused while that run's
//! verdict stands at the car's head. The caller may detach it on purpose by
//! naming the run under [`KEY`]; the door then records the verdict it took
//! off, who did it and when.
//!
//! WHO MAY WRITE WHAT IS UNCHANGED. This only refuses a write that landed
//! before. The machine returns record their own keys
//! ([`crate::step_release::CLAIM_ENDED_RECORDS`], `lapsed`), never a step
//! release, so none is asked here. The closed-run release and the stranded
//! review return leave a standing verdict alone by their own guards; the
//! dead-run reclaim, the urgent watch and the executor refusal read none.

use serde_json::{Map, Value, json};

use crate::agent_runs::EDGE_KEY;
use crate::car_release::{
    self, RELEASE, REVIEW_KEY, decided_at, dispatched_reviewer, held_review, reserved_for,
};

/// The review-step key: `{run}` as a caller asks, `{run, verdict,
/// reviewed_sha, by, at}` as the door records it. Beside `released`, not
/// inside it, because the next step release replaces that record whole.
pub const KEY: &str = "detached_verdict";

/// How every refusal here begins, so a verb walking many steps can tell it
/// from a write that failed.
pub const REFUSED: &str = "boss step release: REFUSED";

/// The review-step key a verdict's publication stamps once the verdict is
/// on its run: `{run, verdict, reviewed_sha, at}`, written by the job
/// metadata door right after the merge that recorded the verdict, and
/// only while the step still names that run ([`mark`]). Repair of review
/// b10a6b8c F1: the return's judgement read the run, and its write
/// compared only the run's id, which a verdict landing in between does
/// not change, so a RELEASE published inside that window came off in
/// silence. A step release lands only while this key still reads as it
/// did BEFORE the run was read ([`fence`]); a verdict published after
/// that read moves it. The two writes are ordered verdict first, mark
/// second, so every interleaving is one of: the return saw the verdict
/// and was judged on it; the mark moved and the return is refused as a
/// race, to be judged again; or the return landed first and the mark,
/// held to the run the step no longer names, is refused, which tells
/// the verdict's writer that its verdict does not stand on the car.
///
/// Every step metadata door refuses another writer's change to it: it is
/// one of [`crate::step_metadata_write::PROTOCOL_KEYS`] (review 943bf29a
/// F4), and the merge door drops one sent back as it was read, which could
/// otherwise undo a mark that landed since.
pub const MARK: &str = "verdict_marked";

/// PURE: does `patch` record a step release that takes a run off `car`'s
/// review step, held or not? Names that run. The door fences every such
/// write ([`fence`]), because a hold placed while it is in flight would
/// otherwise make a verdict stand that the write never judged.
pub fn run_cleared<'a>(car: &'a Value, patch: &Map<String, Value>) -> Option<&'a str> {
    let releases = patch
        .get(crate::step_release::KEY)
        .is_some_and(|record| !record.is_null());
    let run = dispatched_reviewer(car)?;
    let clears = patch.get(EDGE_KEY).is_some_and(|to| to != run);
    (releases && clears).then_some(run)
}

/// PURE: [`run_cleared`] on a HELD review step, the only one whose
/// verdict a step release can detach. Names that run, which the door reads.
pub fn run_taken_off<'a>(car: &'a Value, patch: &Map<String, Value>) -> Option<&'a str> {
    run_cleared(car, patch).filter(|_| held_review(car).is_some())
}

/// PURE: the precondition a step release taking `run` off a review step
/// lands under, read from that step's metadata `review_md` as it stood
/// BEFORE the door read the run: the run still named, the hold and its
/// reservation as judged, the release record the spent check read, and
/// the verdict mark ([`MARK`]). Absent keys are expected absent.
pub fn fence(review_md: &Value, run: &str) -> Map<String, Value> {
    let mut fence = car_release::step_release_expectation(Some(&json!({ "metadata": review_md })));
    for key in [crate::car::RELEASE, MARK] {
        let read = review_md.get(key).cloned().unwrap_or(Value::Null);
        fence.insert(key.to_string(), read);
    }
    fence.insert(EDGE_KEY.to_string(), json!(run));
    fence
}

/// What publishing a verdict does on its car's review step ([`mark`]).
#[derive(Debug, PartialEq)]
pub enum Marking {
    /// Merge `patch` onto step `step` while it still reads `expect`.
    Mark {
        step: String,
        patch: Map<String, Value>,
        expect: Map<String, Value>,
    },
    /// The step was returned from this run before its verdict landed, and
    /// the verdict is one a return takes off ([`lost_when_returned`]): it
    /// is on the run and stands on no car, which its writer is told.
    Returned,
    /// Nothing a step release could detach: `car` is no ship-a-change, the
    /// review is not of it, its review step is closed, or the step never
    /// named this run (a hand-filed review), or the verdict stands freed.
    Nothing,
}

/// PURE: is `review` a verdict that stops standing once its run is taken
/// off the review step? A RELEASE ([`car_release::verdict_stands`]); a
/// CHANGES stands on the run of record, freed or not, and is owed its repair.
pub fn lost_when_returned(review: &Value) -> bool {
    text(review, "verdict") == RELEASE
}

/// PURE: what publishing `review`, just recorded on run `run`, does on
/// `car`'s review step ([`Marking`]). A step that names the run is marked,
/// held to it still naming the run. A step that held this run
/// ([`held_by`]) and names it no longer was returned before the verdict
/// landed (review b10a6b8c F1, the return committing first), whoever the
/// step names now.
pub fn mark(car: &Value, run: &Value, review: &Value) -> Marking {
    let (packet, run) = (run, text(run, "id"));
    let Some(step) = car_release::review_step(car) else {
        return Marking::Nothing;
    };
    let open = matches!(text(step, "status"), "ready" | "active");
    let of_this = text(review, "car") == text(car, "id") && !run.is_empty();
    if text(car, "kind") != "ship-a-change" || !open || !of_this {
        return Marking::Nothing;
    }
    if dispatched_reviewer(car) != Some(run) {
        return if held_by(car, step, packet) && lost_when_returned(review) {
            Marking::Returned
        } else {
            Marking::Nothing
        };
    }
    let record = json!({
        "run": run,
        "verdict": review["verdict"],
        "reviewed_sha": review["reviewed_sha"],
        "at": review["at"],
    });
    Marking::Mark {
        step: text(step, "id").to_string(),
        patch: Map::from_iter([(MARK.to_string(), record)]),
        expect: Map::from_iter([(EDGE_KEY.to_string(), json!(run))]),
    }
}

/// PURE: was `car`'s review `step`, which no longer names `run`, ever held
/// by it? The step's last release says so while it keeps this run, and the
/// run's own dispatch says so always. `car_release::reviewer_of_record`
/// cannot be asked: it prefers the run the step names now, so the next
/// review's dispatch hid the return, and the returned run's RELEASE was
/// answered as landed while it stood on no car (review 571b7541 F5). A
/// second return replaces the release record whole, which leaves the
/// dispatch alone to say it. A run filed by hand names no step.
fn held_by(car: &Value, step: &Value, run: &Value) -> bool {
    let kept = &step["metadata"][crate::step_release::KEY];
    let opened_on = &run["metadata"];
    text(kept, crate::step_release::FROM_RUN) == text(run, "id")
        || (text(opened_on, "packet") == text(car, "id")
            && text(opened_on, "step") == crate::car::REVIEW_SLUG)
}

/// The words the job metadata door answers when a verdict landed on its
/// run but the car's review step was returned before it could be marked
/// there, so the verdict does not stand on the car.
pub fn returned_before_marked(car: &str, run: &str) -> String {
    format!(
        "boss review: the verdict was recorded on run {run}, but car {car}'s review step was \
         returned before the verdict was marked on it and no longer names that run, so the verdict does \
         not stand on the car and its release cannot rest on it (backlog d13c6642). Nothing else \
         was written. The car is owed a review from the run its review step names next."
    )
}

/// PURE: judge `patch` on `car`'s review step. `run` is the packet of the
/// run [`run_taken_off`] names. `Ok` carries what the door writes under
/// [`KEY`] (`None`: nothing), and `Err` the refusal.
pub fn judge(
    car: &Value,
    run: Option<&Value>,
    patch: &Map<String, Value>,
    by: &str,
    at: &str,
) -> Result<Option<Value>, String> {
    let asked = patch.get(KEY);
    let asked_run = asked.map(|asked| text(asked, "run"));
    let standing = run
        .filter(|_| run_taken_off(car, patch).is_some())
        .filter(|run| stands(car, run));
    let Some(run) = standing else {
        return match asked_run {
            None => Ok(None),
            // The same step release sent again: its first landing recorded
            // the detachment, and that record stays as it is.
            Some(asked) if !asked.is_empty() && recorded(car, "run") == asked => Ok(None),
            Some(_) => Err(format!(
                "{REFUSED} — {KEY} is written by a step release that takes a standing verdict off a held \
                 car's review step, and this write takes none off. Nothing was written."
            )),
        };
    };
    let (id, review) = (text(run, "id"), &run["metadata"][REVIEW_KEY]);
    if asked_run == Some(id) {
        return Ok(Some(json!({
            "run": id,
            "verdict": review["verdict"],
            "reviewed_sha": review["reviewed_sha"],
            "by": by,
            "at": at,
        })));
    }
    Err(refusal(car, id, review, asked_run))
}

/// Does `run`'s verdict stand on `car` at its head, unspent? A release the
/// review step already records on this run is spent: the hold over it came
/// later and asks for another review, so detaching the run undoes nothing.
fn stands(car: &Value, run: &Value) -> bool {
    let spent = car_release::recorded_release(car)
        .is_some_and(|release| text(release, "review").eq_ignore_ascii_case(text(run, "id")));
    !spent && car_release::standing_head(car).is_some_and(|head| decided_at(car, run, &head))
}

fn refusal(car: &Value, run: &str, review: &Value, asked: Option<&str>) -> String {
    let id = text(car, "id");
    let branch = text(&car["metadata"], "branch");
    let target = if branch.is_empty() { id } else { branch };
    let verdict = text(review, "verdict");
    let (next, cost) = if verdict == RELEASE {
        let who = match reserved_for(car) {
            Some(releaser) => format!("It is reserved for {releaser}."),
            None => "It is reserved for no one; the car's builder may not do it.".to_string(),
        };
        let next = format!(
            "To let the car board, release the car on that review: `boss release {target} \
             --review {run}`, or the car's release on its review step's page. {who}"
        );
        (next, ", and the car then owes another review")
    } else {
        let next = "The car is owed its repair, and this verdict does not release it.";
        (next.to_string(), "")
    };
    let wrong = asked
        .map(|asked| format!(" The run named to detach, {asked:?}, is not the one that stands."))
        .unwrap_or_default();
    format!(
        "{REFUSED} — the {} verdict of review run {run} stands on car {target} at its head {}. \
         Releasing this step returns it to its station and takes that run off it; it does not \
         release the car.{wrong} {next} To detach the verdict on purpose: `boss step release {id} \
         --step review --why '<why>' --detach-verdict {run}`{cost}. Nothing was written.",
        verdict.to_uppercase(),
        short(text(review, "reviewed_sha")),
    )
}

/// PURE: what a held car whose review step names no run says of the verdict
/// a step release took off it, or `None` when none was taken off at this
/// head. Read from the door's own record, else from the last step release's
/// (`released.from_run`), which every release before this module wrote
/// alone; `run` is that run's packet.
pub fn said(car: &Value, run: Option<&Value>) -> Option<String> {
    let head = car_release::standing_head(car)?;
    let (from, verdict, by, at) = if recorded(car, "reviewed_sha") == head {
        (
            recorded(car, "run"),
            recorded(car, "verdict"),
            recorded(car, "by"),
            recorded(car, "at"),
        )
    } else {
        let run = run?;
        let review = &run["metadata"][REVIEW_KEY];
        let id = text(run, "id");
        let of_this = car_release::reviewer_of_record(car) == Some(id)
            && text(review, "car") == text(car, "id")
            && text(review, "reviewed_sha") == head
            && car_release::VERDICTS.contains(&text(review, "verdict"));
        if !of_this {
            return None;
        }
        let released = &car_release::review_step(car)?["metadata"][crate::step_release::KEY];
        (
            id,
            text(review, "verdict"),
            text(released, "by"),
            text(released, "at"),
        )
    };
    let or = |said: &str, unsaid: &str| if said.is_empty() { unsaid } else { said }.to_string();
    let owed = if verdict == RELEASE {
        "the car owes another review before it can be released"
    } else {
        "the car is owed its repair"
    };
    Some(format!(
        "verdict {} by run {from} at {} was detached by a step release by {} at {}; {owed}",
        verdict.to_uppercase(),
        short(&head),
        or(by, "an unnamed actor"),
        or(at, "an unrecorded time"),
    ))
}

fn recorded<'a>(car: &'a Value, field: &str) -> &'a str {
    car_release::review_step(car)
        .and_then(|step| step["metadata"].get(KEY))
        .map_or("", |record| text(record, field))
}

fn text<'a>(of: &'a Value, field: &str) -> &'a str {
    of.get(field).and_then(Value::as_str).unwrap_or("").trim()
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

#[cfg(test)]
#[path = "detached_verdict_tests.rs"]
mod tests;
