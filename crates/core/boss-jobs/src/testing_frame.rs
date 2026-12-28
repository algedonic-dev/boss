//! A gate-run tests a change that stands at the Testing station (backlog
//! 4d416279, design ac03ddee position 5 as d3870570 revised it).
//!
//! The station admits a change with `test-a-change` as a frame on the
//! change's own packet. This module is the two halves between that
//! frame and the gate-run the runner executes: what a LAUNCH writes on
//! the frame's `test` step, and what the gate-run's VERDICT may complete.
//! [`crate::gate_answers`] says what the record answers each step with,
//! and the protocol's `ready_when`s choose the outcome. Nothing here
//! names one.
//!
//! THE STAMP IS THE AUTHORITY, THE EDGE ONLY LOCATES, as on a car's
//! `gate` step ([`crate::car::edge_green`]). A launch stamps the step
//! with its gate-run and the head it gates; the gate-run then records the
//! R8 edge ([`crate::fulfils`]) to the step. A verdict completes the step
//! only while the step names that gate-run, for the branch it gated, at
//! the commit it tested. A launch at a newer head restamps the step, so
//! an older gate's verdict answers nothing.
//!
//! EVERY VERDICT ANSWERS, unlike a car's `gate` step, where only a green
//! completes and any other verdict hands the step back. A red, a refusal
//! and a loss are outcomes the station returns. A withdrawn run is none
//! of them: the step keeps waiting and the next launch takes it.
//!
//! A LOSS IS ANSWERED, THEN LAUNCHED AGAIN. The frame returns `lost` and
//! the parent routes it; when it sends the change back here, the pop
//! pushes the new frame in the same transaction. The conductor's one
//! relaunch of the lost gate ([`crate::lost_gate`]) takes that frame's
//! `test` step. [`after_loss`] says whether there is one.
//!
//! WHO MAY READ WHAT CAME BACK. A parent routes on the frame's OUTCOME
//! and a strike is counted from it, never from `return_output.verdict`:
//! that is the gate-run's own word, and a refused change can carry
//! `failed` there.

use boss_core::job::{Step, StepStatus};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use crate::car::{GATE_RUN, already_done, is_open, same_head};
use crate::failure_facts::{EQUIPMENT_FAULT, PRODUCT_DEFECT};
use crate::fulfils::{self, Fulfils};
use crate::registry::WorkflowSpec;
use crate::{flake, gate_answers, gate_reservation};

/// The frame's first step after its intake, the one a launch stamps and an
/// edge names.
pub const TEST: &str = "test";

/// The step after it on a run that judged the change: a green's last
/// before the frame returns.
pub const JUDGED: &str = "judged";

/// The outcome a change its intake returned leaves by, and the one it left
/// by in a frame pinned to a version without the first.
const TURNED_AWAY: &str = "turned-away";
const REFUSED: &str = "refused";

/// The step key carrying the head the launch gated, as on a car's `gate`.
const GATED_HEAD: &str = "gated_head";

/// Beside the edge's two ids, the step it answers. It tells a verdict
/// reader that the edge leads to a Testing frame WITHOUT reading the
/// packet, so a gate-run launched on a car's `gate` step is read exactly
/// as it was. A reader from before this key ignores it, finds that the
/// step is no car's `gate`, and refuses the edge.
const ANSWERS: &str = "answers";

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// A frame's steps are ordinary steps of the packet, and the served
/// packet does not say which frame they came with. This is the shape one
/// shipped protocol has and no other (`only_test_a_change_has_the_shape`).
fn is_test_step(step: &Value) -> bool {
    text(step, "/spec_slug") == Some(TEST)
        && text(step, "/metadata/fulfilled_by") == Some("gate-run")
}

/// The frame's own record of what came back, and never the receipt of the
/// car the frame stands on: that one is the car's `gate` step's or its
/// `regate_receipt` ([`crate::car::select_receipt`]).
pub(crate) fn is_judged_step(step: &Value) -> bool {
    text(step, "/spec_slug") == Some(JUDGED)
        && text(step, "/metadata/fulfilled_by") == Some("gate-run")
}

fn steps(packet: &Value) -> &[Value] {
    packet["steps"].as_array().map_or(&[], Vec::as_slice)
}

/// The `test` step an open packet waits at. Earlier visits' are done.
pub fn open_test_step(packet: &Value) -> Option<&Value> {
    if !is_open(packet) {
        return None;
    }
    steps(packet)
        .iter()
        .find(|step| is_test_step(step) && !already_done(step))
}

/// PURE: why no gate may start for this packet, when its newest Testing
/// frame has not finished its intake (design 79a93644; backlog 631e65d8).
/// `None` for a packet that never stood at the station, whose gate is its
/// own as before, and for a frame whose `test` the intake opened.
///
/// A CHANGE THE INTAKE RETURNED STILL WAITS until its frame closes. Its
/// `test` is skipped by then, so it reads as no open frame at all, and a
/// launch in that moment would gate it on the car's own step.
pub fn waits_on_intake(packet: &Value) -> Option<String> {
    if !is_open(packet) {
        return None;
    }
    let order = |step: &Value| step["sort_order"].as_i64();
    let own = steps(packet);
    let test = own
        .iter()
        .filter(|step| is_test_step(step))
        .max_by_key(|step| order(step))?;
    // This frame's own outcome of that name: a later frame, of another
    // station, can hold a `refused` too.
    let outcome = |name: &str| {
        own.iter()
            .filter(|step| text(step, "/spec_slug") == Some(name))
            .filter(|step| order(step) > order(test))
            .min_by_key(|step| order(step))
    };
    let why = match text(test, "/status") {
        Some("pending") => "its admission duties are not finished",
        Some("skipped")
            if outcome(TURNED_AWAY)
                .or_else(|| outcome(REFUSED))
                .is_some_and(|step| !already_done(step)) =>
        {
            "its admission duties returned it, and its frame has not closed"
        }
        _ => return None,
    };
    Some(format!(
        "packet {} stands at the Testing station and {why}, so no gate starts for it",
        text(packet, "/id").unwrap_or("(no id)")
    ))
}

/// The one write a launch makes on the frame: the stamp, landing only
/// while the step still reads as it was judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub step: String,
    pub merge: Value,
    pub expect: Map<String, Value>,
}

/// PURE: what launching `gate_run` at `head` writes on the packet's open
/// `test` step, or `None` when it has none. No claim: the step stays
/// ready, and the gate-run is the packet that takes a machine. `Err` while
/// the frame [`waits_on_intake`].
///
/// A RESTAMP TAKES OFF WHAT AN EARLIER RUN WROTE. That run's fields can
/// have landed and its completion been refused, and a green beside the
/// earlier run's `product_defect` would return `refused`.
pub fn launch(
    packet: &Value,
    gate_run: &str,
    head: &str,
    now: DateTime<Utc>,
) -> Result<Option<Launch>, String> {
    if let Some(why) = waits_on_intake(packet) {
        return Err(why);
    }
    let Some(step) = open_test_step(packet) else {
        return Ok(None);
    };
    let id = text(step, "/id").ok_or("the frame's `test` step has no id")?;
    let as_read = |key: &str| {
        let value = step["metadata"].get(key).cloned().unwrap_or(Value::Null);
        (key.to_string(), value)
    };
    Ok(Some(Launch {
        step: id.to_string(),
        merge: json!({
            GATE_RUN: gate_run,
            GATED_HEAD: head,
            "launched_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "verdict": null,
            EQUIPMENT_FAULT: null,
            PRODUCT_DEFECT: null,
        }),
        expect: Map::from_iter([as_read(GATE_RUN), as_read(GATED_HEAD)]),
    }))
}

/// PURE: does `patch` put a gate's stamp on a `test` step that nothing has
/// opened yet? Clearing a stamp is not one, nor is sending back what the
/// step already carries. The step door asks, for any writer, what
/// [`launch`] refuses the launchers (backlog 71bfc9f7); whether the step is
/// a Testing frame's is [`gate_answers_it`]'s, read off the protocol.
pub fn stamps_unopened(step: &Step, patch: &Map<String, Value>) -> bool {
    step.status == StepStatus::Pending
        && step.spec_slug.as_deref() == Some(TEST)
        && [GATE_RUN, GATED_HEAD].iter().any(|key| {
            patch
                .get(*key)
                .is_some_and(|sent| !sent.is_null() && step.metadata.get(*key) != Some(sent))
        })
}

/// PURE: does the protocol a frame is pinned to have a gate-run answer its
/// `test` step? The step's own `fulfilled_by` says so too, and no writer may
/// change it, but the protocol is what a door judges by (review c4b5d472 A1).
pub fn gate_answers_it(frame: &WorkflowSpec) -> bool {
    frame
        .steps
        .iter()
        .any(|s| s.title == TEST && text(&s.metadata_defaults, "/fulfilled_by") == Some("gate-run"))
}

/// What the loss of `gate_run` left of the Testing frame it was launched
/// on, for the conductor, which may launch a lost gate once more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AfterLoss {
    /// The loss was answered and the parent sent the change back: a later
    /// frame's `test` step stands open, and no launch has taken it.
    Waiting,
    /// The frame still owes its answer or its return, and a launch now
    /// would take the step from the loss that is about to complete it; or
    /// the change came back and its new frame's intake is unfinished.
    Unanswered(String),
    /// Nothing here waits for this gate again.
    Gone(String),
}

/// PURE: where `packet` stands after `gate_run` was lost on it. `None`
/// when no Testing frame of it was ever stamped with that run, which is
/// every gate launched on a car's own `gate` step.
pub fn after_loss(packet: &Value, gate_run: &str) -> Option<AfterLoss> {
    let holder = |step: &Value| text(step, &format!("/metadata/{GATE_RUN}")).map(str::to_string);
    let order = |step: &Value| step["sort_order"].as_i64();
    let held = steps(packet)
        .iter()
        .filter(|step| is_test_step(step) && holder(step).as_deref() == Some(gate_run))
        .max_by_key(|step| order(step))?;
    if !is_open(packet) {
        return Some(AfterLoss::Gone("its packet is closed".into()));
    }
    if !already_done(held) {
        return Some(AfterLoss::Unanswered(format!(
            "its `{TEST}` step still waits for the loss to be recorded on it"
        )));
    }
    if let Some(why) = waits_on_intake(packet) {
        return Some(AfterLoss::Unanswered(why));
    }
    if let Some(open) = open_test_step(packet) {
        return Some(match holder(open) {
            None => AfterLoss::Waiting,
            Some(other) => AfterLoss::Gone(format!("gate-run {other} holds it now")),
        });
    }
    // A frame pops with its terminal, and what the parent's route pushes
    // is pushed with the pop, so a finished terminal and no open `test`
    // step is a change the parent did not send back here.
    let popped = steps(packet).iter().any(|step| {
        order(step) > order(held)
            && text(step, "/kind") == Some("outcome")
            && text(step, "/status") == Some("completed")
    });
    Some(if popped {
        AfterLoss::Gone("it returned, and the change was not sent back to be tested".into())
    } else {
        AfterLoss::Unanswered("it has recorded the loss and not returned yet".into())
    })
}

/// The car among `cars` that a machine relaunch of `lost` is launched on.
pub fn waiting_after_loss<'a>(cars: &'a [Value], lost: &str) -> Option<&'a Value> {
    cars.iter()
        .find(|car| after_loss(car, lost) == Some(AfterLoss::Waiting))
}

/// PURE: the edge a launch records on its gate-run, read back off the
/// packet as [`crate::car::gate_edge`] is, so a stamp that lost to a
/// newer launch writes none.
pub fn edge_patch(packet: &Value, gate_run: &str) -> Option<Value> {
    let step = open_test_step(packet)?;
    if text(step, &format!("/metadata/{GATE_RUN}")) != Some(gate_run) {
        return None;
    }
    open_edge(packet)
}

/// PURE: the edge to the packet's open `test` step, whoever holds it.
///
/// A machine relaunch records it BEFORE its stamp. A run with no edge is
/// read by the branch scan, whose green would finish the car's own `gate`
/// step past the station; a run whose stamp then lost is refused by
/// [`next_answer`], and says why.
pub fn open_edge(packet: &Value) -> Option<Value> {
    let edge = Fulfils {
        job: text(packet, "/id")?.to_string(),
        step: text(open_test_step(packet)?, "/id")?.to_string(),
    };
    let mut patch = edge.patch();
    patch[fulfils::KEY][ANSWERS] = json!(TEST);
    Some(patch)
}

/// PURE: the edge this gate-run's metadata carries, when it leads to a
/// Testing frame. `None` for every other gate-run, whose reader is the
/// one it always had.
pub fn edge_of(metadata: &Value) -> Option<Result<Fulfils, String>> {
    if text(metadata, &format!("/{}/{ANSWERS}", fulfils::KEY)) != Some(TEST) {
        return None;
    }
    fulfils::of(metadata)
        .and_then(|edge| edge.ok_or_else(|| format!("`{}` names no step", fulfils::KEY)))
        .into()
}

/// One frame step the verdict completes: its fields through the merge
/// door, then its status, both judged on `expect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub step: String,
    /// The step's own name in the protocol, [`TEST`] or a later one.
    pub title: &'static str,
    pub fields: Value,
    /// The stamp, on the `test` step. Empty on the steps after it: a
    /// completed `test` step does not change, so what it names holds.
    pub expect: Map<String, Value>,
}

/// PURE: the next step of the frame `edge` names that `gate_run`'s record
/// answers, on the packet as it reads now. `None` when nothing is ready
/// for it: the frame is at its terminal, has returned, or waits for
/// another run. `Err` when this gate-run may not answer the frame.
///
/// ONE STEP AT A TIME, because completing one is what readies the next.
/// Each call judges the whole binding again, so a redelivered verdict
/// goes on from wherever an interrupted one stopped.
///
/// IT TESTED THIS CHANGE, AT THE HEAD THAT STANDS. `gate_run` is judged
/// on its frozen submission, where it has one, not on keys a later write
/// could move, and on the commit its receipt says it tested. A run that
/// died or refused left no such receipt and is judged on the commit it
/// was launched at.
pub fn next_answer(
    packet: &Value,
    edge: &Fulfils,
    gate_run: &Value,
) -> Result<Option<Answer>, String> {
    let short = |id: &str| id.chars().take(12).collect::<String>();
    if text(packet, "/id") != Some(edge.job.as_str()) {
        return Err(format!(
            "the packet read is not packet {}",
            short(&edge.job)
        ));
    }
    let test = steps(packet)
        .iter()
        .find(|step| text(step, "/id") == Some(edge.step.as_str()))
        .filter(|step| is_test_step(step))
        .ok_or_else(|| {
            format!(
                "step {} is not a Testing frame's `{TEST}` step",
                short(&edge.step)
            )
        })?;
    let run = text(gate_run, "/id").ok_or("the gate-run read has no id")?;
    let source = gate_reservation::source_metadata(&gate_run["metadata"])?;

    let (carries, gated) = (text(packet, "/metadata/branch"), text(source, "/branch"));
    if gated.is_none() || carries != gated {
        return Err(format!(
            "the packet carries branch {}, and this gate-run gated {}",
            carries.unwrap_or("(none)"),
            gated.unwrap_or("(none)")
        ));
    }
    let stamped = |key: &str| text(test, &format!("/metadata/{key}"));
    let holder = stamped(GATE_RUN);
    if holder != Some(run) {
        return Err(format!(
            "the frame's `{TEST}` step is held by gate-run {}, not by {}",
            holder.map_or_else(|| "(none)".into(), short),
            short(run)
        ));
    }
    let head = stamped(GATED_HEAD);
    let tested = flake::receipt(gate_run)
        .and_then(|receipt| text(&receipt, "/head").map(str::to_string))
        .or_else(|| text(source, "/sha").map(str::to_string));
    match (head, tested.as_deref()) {
        (Some(head), Some(tested)) if same_head(head, tested) => {}
        _ => {
            let named = |head: Option<&str>| head.map_or_else(|| "(none)".into(), short);
            return Err(format!(
                "the frame's `{TEST}` step was launched at {}, and this gate-run tested {}",
                named(head),
                named(tested.as_deref())
            ));
        }
    }

    let order = |step: &Value| step["sort_order"].as_i64();
    let mut judged = gate_run.clone();
    judged["metadata"] = source.clone();
    for (title, fields) in gate_answers::answers(&judged) {
        // The frame's own: a packet tested twice holds two of each, and
        // admission appends a frame's steps together, `test` first.
        let own = if title == TEST {
            Some(test)
        } else {
            steps(packet)
                .iter()
                .filter(|step| text(step, "/spec_slug") == Some(title) && order(step) > order(test))
                .min_by_key(|step| order(step))
        };
        let Some(step) = own else {
            return Err(format!("the frame has no `{title}` step"));
        };
        if !is_open(packet) && !already_done(step) {
            return Err(format!("packet {} is no longer open", short(&edge.job)));
        }
        if !matches!(text(step, "/status"), Some("ready" | "active")) {
            continue;
        }
        let id = text(step, "/id").ok_or_else(|| format!("the `{title}` step has no id"))?;
        let expect = if title == TEST {
            Map::from_iter([
                (GATE_RUN.to_string(), json!(run)),
                (GATED_HEAD.to_string(), json!(head)),
            ])
        } else {
            Map::new()
        };
        return Ok(Some(Answer {
            step: id.to_string(),
            title,
            fields,
            expect,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2";
    const BRANCH: &str = "feat/tested";

    fn step(id: &str, slug: &str, order: i64, status: &str, metadata: Value) -> Value {
        let mut metadata = metadata;
        metadata["fulfilled_by"] = json!("gate-run");
        json!({"id": id, "spec_slug": slug, "sort_order": order, "status": status,
               "metadata": metadata})
    }

    /// A packet at its second visit: the first returned red.
    fn twice_tested(stamp: Value) -> Value {
        json!({"id": "car", "status": "open", "metadata": {"branch": BRANCH}, "steps": [
            step("t1", "test", 5, "completed", json!({GATE_RUN: "old", GATED_HEAD: HEAD})),
            step("j1", "judged", 6, "completed", json!({})),
            step("n1", "name-failures", 7, "completed", json!({})),
            step("u1", "unjudged", 8, "skipped", json!({})),
            step("t2", "test", 13, "ready", stamp),
            step("j2", "judged", 14, "pending", json!({})),
            step("n2", "name-failures", 15, "pending", json!({})),
            step("u2", "unjudged", 16, "pending", json!({})),
        ]})
    }

    fn held() -> Value {
        twice_tested(json!({GATE_RUN: "run", GATED_HEAD: HEAD}))
    }

    fn green(head: &str) -> Value {
        json!({"id": "run", "metadata": {"branch": BRANCH, "sha": HEAD}, "steps": [{
            "spec_slug": "record-verdict",
            "metadata": {"verdict": "green",
                "receipt": json!({"verdict": "green", "head": head}).to_string()},
        }]})
    }

    fn edge() -> Fulfils {
        Fulfils {
            job: "car".into(),
            step: "t2".into(),
        }
    }

    #[test]
    fn only_test_a_change_has_the_shape() {
        let specs = crate::seed_loader::load_workflows(crate::registry::platform_bundle_path())
            .expect("the platform bundle parses");
        let shaped: Vec<&str> = specs
            .iter()
            .filter(|spec| {
                spec.steps.iter().any(|s| {
                    s.title == TEST && s.metadata_defaults["fulfilled_by"] == json!("gate-run")
                })
            })
            .map(|spec| spec.kind.as_str())
            .collect();
        assert_eq!(shaped, ["test-a-change"]);
    }

    /// The marker counts on the `test` step alone, and only when it names
    /// the gate (review 98ef341b F2).
    #[test]
    fn a_gate_answers_the_test_step_that_names_it() {
        let shipped = crate::seed_loader::load_workflows(crate::registry::platform_bundle_path())
            .expect("the platform bundle parses")
            .into_iter()
            .find(|spec| spec.kind == "test-a-change")
            .expect("the shipped protocol");
        assert!(gate_answers_it(&shipped));
        let with = |on_test: Value, elsewhere: Value| {
            let mut spec = shipped.clone();
            for step in &mut spec.steps {
                step.metadata_defaults = if step.title == TEST {
                    on_test.clone()
                } else {
                    elsewhere.clone()
                };
            }
            gate_answers_it(&spec)
        };
        let gate = json!({"fulfilled_by": "gate-run"});
        assert!(with(gate.clone(), json!({})));
        assert!(!with(json!({}), json!({})), "no step names it");
        assert!(!with(json!({}), gate), "every other step names it");
        assert!(!with(json!({"fulfilled_by": "ops-request"}), json!({})));
    }

    /// The launch stamps the open visit's step, judged on the holder it
    /// read, and its edge is read back off that stamp.
    #[test]
    fn a_launch_takes_the_open_visits_test_step() {
        let before = twice_tested(json!({
            GATE_RUN: "withdrawn", GATED_HEAD: "older", PRODUCT_DEFECT: {"entries": 1}
        }));
        let plan = launch(&before, "run", HEAD, Utc::now()).unwrap().unwrap();
        assert_eq!(plan.step, "t2");
        assert_eq!(plan.merge[GATE_RUN], "run");
        assert_eq!(plan.merge[GATED_HEAD], HEAD);
        for cleared in ["verdict", PRODUCT_DEFECT, EQUIPMENT_FAULT] {
            assert_eq!(plan.merge.get(cleared), Some(&Value::Null), "{cleared}");
        }
        assert_eq!(
            Value::Object(plan.expect),
            json!({GATE_RUN: "withdrawn", GATED_HEAD: "older"})
        );
        assert_eq!(edge_patch(&before, "run"), None, "not held yet");

        let patch = edge_patch(&held(), "run").expect("held");
        assert_eq!(edge_of(&patch), Some(Ok(edge())));
        assert_eq!(fulfils::of(&patch), Ok(Some(edge())), "an older reader");
    }

    /// What a frame carries back is not the car's receipt, whatever the
    /// visit returned: a red would read as a car that was once green.
    #[test]
    fn a_frames_receipt_is_not_its_cars() {
        use crate::car::select_receipt;
        let mut car = held();
        let carried = json!({"gate_run": "old", "verdict": "failed", "head": HEAD});
        car["steps"][1]["metadata"]["receipt"] = json!(carried.to_string());
        assert_eq!(select_receipt(&car), None);
        let own = json!({"verdict": "green", "head": HEAD});
        let gate = step(
            "g",
            "gate",
            3,
            "completed",
            json!({"receipt": own.to_string()}),
        );
        car["steps"].as_array_mut().unwrap().push(gate);
        assert_eq!(select_receipt(&car), Some(own));
    }

    /// The answered frame is never launched on again. What a relaunch
    /// takes is the frame the parent pushed after it, while no launch has.
    #[test]
    fn a_lost_gate_is_launched_again_only_on_a_frame_that_waits() {
        let lost = |car: &Value| after_loss(car, "old");
        let gone = |car: &Value, says: &str| match lost(car) {
            Some(AfterLoss::Gone(why)) if why.contains(says) => {}
            other => panic!("{says}: {other:?}"),
        };
        let waits = twice_tested(json!({}));
        assert_eq!(lost(&waits), Some(AfterLoss::Waiting));
        let cars = [json!({"id": "other"}), waits.clone()];
        assert_eq!(waiting_after_loss(&cars, "old"), Some(&waits));
        assert_eq!(waiting_after_loss(&cars, "run"), None);

        // Another launch took the new frame, or the packet closed.
        gone(&held(), "gate-run run holds it");
        let mut closed = waits.clone();
        closed["status"] = json!("closed");
        gone(&closed, "closed");

        // The loss is not on the frame yet, or the frame has not returned.
        let owed = |car: &Value| matches!(lost(car), Some(AfterLoss::Unanswered(_)));
        let mut one = waits.clone();
        one["steps"].as_array_mut().unwrap().truncate(4);
        assert!(owed(&one), "answered, its terminal still to come");
        let mut unanswered = one.clone();
        unanswered["steps"][0]["status"] = json!("ready");
        assert!(owed(&unanswered));

        // Sent back, and its new frame's intake has not admitted it.
        let mut intake = waits.clone();
        intake["steps"][4]["status"] = json!("pending");
        assert!(owed(&intake), "{:?}", lost(&intake));
        assert_eq!(waiting_after_loss(&[intake], "old"), None);

        // Returned, and sent elsewhere.
        let mut end = step("o1", "lost", 9, "completed", json!({}));
        end["kind"] = json!("outcome");
        one["steps"].as_array_mut().unwrap().push(end);
        gone(&one, "not sent back");

        // A gate launched on a car's own `gate` step is not this module's.
        let own = json!({"id": "car", "status": "open", "steps": [
            step("g", "gate", 3, "ready", json!({GATE_RUN: "old"}))]});
        assert_eq!(lost(&own), None);
    }

    #[test]
    fn a_packet_with_no_open_frame_takes_no_launch() {
        let mut car = held();
        car["steps"][4]["status"] = json!("completed");
        assert_eq!(launch(&car, "run", HEAD, Utc::now()), Ok(None));
        let mut closed = held();
        closed["status"] = json!("closed");
        assert_eq!(launch(&closed, "run", HEAD, Utc::now()), Ok(None));
        // A car's own `gate` step is fulfilled by a gate-run as well.
        let car = json!({"id": "car", "status": "open", "metadata": {},
            "steps": [step("g", "gate", 3, "ready", json!({}))]});
        assert_eq!(launch(&car, "run", HEAD, Utc::now()), Ok(None));
    }

    /// NO GATE STARTS BEFORE THE INTAKE ENDS (79a93644), and a frame the
    /// intake returned holds its packet until it closes. A frame pinned to
    /// a version with no intake opens at `test`, and is launched as it was.
    #[test]
    fn a_frame_whose_intake_is_unfinished_takes_no_launch() {
        let at = |test: &str, refused: &str| {
            let mut car = held();
            car["steps"][4]["status"] = json!(test);
            let outcome = |order: i64, status: &str| {
                json!({"id": format!("r{order}"), "spec_slug": REFUSED, "sort_order": order,
                       "status": status, "metadata": {}})
            };
            let steps = car["steps"].as_array_mut().unwrap();
            steps.push(outcome(11, "skipped"));
            steps.push(outcome(19, refused));
            car
        };
        let refusal = |car: &Value| launch(car, "run", HEAD, Utc::now()).expect_err("refused");
        let why = refusal(&at("pending", "pending"));
        assert!(why.contains("packet car"), "{why}");
        assert!(why.contains("duties are not finished"), "{why}");
        for open in ["pending", "ready"] {
            let why = refusal(&at("skipped", open));
            assert!(why.contains("has not closed"), "{open}: {why}");
        }

        // The frame closed: the packet has no open frame, as before.
        for closed in ["completed", "skipped"] {
            let car = at("skipped", closed);
            assert_eq!(waits_on_intake(&car), None, "{closed}");
            assert_eq!(launch(&car, "run", HEAD, Utc::now()), Ok(None));
        }
        assert!(
            launch(&at("ready", "pending"), "run", HEAD, Utc::now())
                .unwrap()
                .is_some()
        );
        let mut done = at("pending", "pending");
        done["status"] = json!("closed");
        assert_eq!(waits_on_intake(&done), None);
        let car = json!({"id": "car", "status": "open", "metadata": {},
            "steps": [step("g", "gate", 3, "pending", json!({}))]});
        assert_eq!(waits_on_intake(&car), None, "a car's own gate");

        // From the version with an outcome of its own for it, `refused` is
        // skipped as soon as the intake returns the change, and
        // `turned-away` is what the frame closes on.
        let away = |status: &str| {
            let mut car = at("skipped", "skipped");
            let steps = car["steps"].as_array_mut().unwrap();
            steps.push(
                json!({"id": "t", "spec_slug": TURNED_AWAY, "sort_order": 20,
                                "status": status, "metadata": {}}),
            );
            car
        };
        for open in ["pending", "ready"] {
            let why = refusal(&away(open));
            assert!(why.contains("has not closed"), "{open}: {why}");
        }
        assert_eq!(waits_on_intake(&away("completed")), None);
    }

    /// Every gate-run in flight when this lands carries an edge to a
    /// car's `gate` step, or none. Neither is this module's.
    #[test]
    fn an_edge_to_a_cars_gate_is_not_a_frames() {
        assert_eq!(edge_of(&edge().patch()), None);
        assert_eq!(edge_of(&json!({"branch": BRANCH})), None);
        let half = json!({fulfils::KEY: {"job": "car", ANSWERS: TEST}});
        assert!(edge_of(&half).unwrap().is_err());
    }

    #[test]
    fn the_steps_answered_are_the_open_visits_own() {
        let first = next_answer(&held(), &edge(), &green(HEAD)).unwrap();
        let first = first.expect("`test` is ready");
        assert_eq!(first.step, "t2");
        assert_eq!(first.fields["verdict"], "green");
        assert_eq!(
            Value::Object(first.expect),
            json!({GATE_RUN: "run", GATED_HEAD: HEAD})
        );

        let mut on = held();
        on["steps"][4]["status"] = json!("completed");
        on["steps"][5]["status"] = json!("ready");
        let second = next_answer(&on, &edge(), &green(HEAD)).unwrap().unwrap();
        assert_eq!(second.step, "j2");
        assert_eq!(second.fields["sha"], HEAD);

        on["steps"][5]["status"] = json!("completed");
        assert_eq!(next_answer(&on, &edge(), &green(HEAD)), Ok(None));
    }

    /// A verdict answers the change it tested and no other.
    #[test]
    fn a_verdict_for_another_holder_branch_head_or_packet_answers_nothing() {
        let refused = |packet: &Value, edge: &Fulfils, run: &Value, says: &str| {
            let why = next_answer(packet, edge, run).expect_err(says);
            assert!(why.contains(says), "{why}");
        };
        let run = green(HEAD);
        let newer = twice_tested(json!({GATE_RUN: "newer", GATED_HEAD: HEAD}));
        refused(&newer, &edge(), &run, "held by gate-run newer");
        refused(&twice_tested(json!({})), &edge(), &run, "gate-run (none)");

        let other = "0f1e2d3c4b5a69788796a5b4c3d2c90876d34a8d";
        refused(&held(), &edge(), &green(other), "tested 0f1e2d3c4b5a");
        let unheaded = twice_tested(json!({GATE_RUN: "run"}));
        refused(&unheaded, &edge(), &run, "launched at (none)");

        let mut elsewhere = held();
        elsewhere["metadata"]["branch"] = json!("feat/other");
        refused(&elsewhere, &edge(), &run, "carries branch feat/other");
        let mut unbranched = run.clone();
        unbranched["metadata"] = json!({"sha": HEAD});
        refused(&held(), &edge(), &unbranched, "gated (none)");

        let mut gate = edge();
        gate.step = "j2".into();
        refused(&held(), &gate, &run, "is not a Testing frame's `test` step");
        let mut stranger = edge();
        stranger.job = "other".into();
        refused(&held(), &stranger, &run, "is not packet other");
        let mut closed = held();
        closed["status"] = json!("closed");
        refused(&closed, &edge(), &run, "no longer open");
    }

    /// A lost run left no receipt, so the commit it was launched at is
    /// what it is judged on. A withdrawn one answers nothing.
    #[test]
    fn a_run_without_a_receipt_is_judged_on_its_launch() {
        let mut lost = green(HEAD);
        lost["steps"][0]["metadata"] = json!({"verdict": "lost", "receipt": "node bounced"});
        let answer = next_answer(&held(), &edge(), &lost).unwrap().unwrap();
        assert_eq!(answer.fields["verdict"], "lost");
        lost["metadata"]["sha"] = json!("0f1e2d3c4b5a");
        assert!(next_answer(&held(), &edge(), &lost).is_err());

        let mut withdrawn = green(HEAD);
        withdrawn["steps"][0]["metadata"] = json!({"verdict": "withdrawn"});
        assert_eq!(next_answer(&held(), &edge(), &withdrawn), Ok(None));
    }
}
