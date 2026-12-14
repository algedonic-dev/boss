//! A car's editor, read off its own gate-run (backlog fd463d62).
//!
//! WHY. The claim door names a car's latest editor from its `agent_run`,
//! else its `built_by` ([`crate::eligibility`]), and refuses the review to
//! every seat when neither names anyone (design efb0e44d D2). A green
//! carried only the run, so a gate launched without BOSS_AGENT_RUN filed a
//! car nobody could review: car e3a8a11c, gate-run 49799263, measured
//! 2026-12-09, re-alarmed hourly by the unheld-review watch.
//!
//! Two writers record the same fact by the same rule, so the rule lives
//! here once (CLAUDE.md 9a): the dispatcher's auto-park writes it when a
//! green files or refreshes a car, and `POST /api/jobs/{car}/editor-from-gate`
//! ([`judge`]) writes it for a car filed before the auto-park did.

use serde_json::{Map, Value, json};

/// The car-metadata key naming where a `built_by` supplied by the door
/// came from: `{gate_run, opened_by, branch, head, by, at, rule}`. One
/// fixed-size object, written once, beside the key it explains.
pub const SOURCE: &str = "built_by_source";

/// The rule the door's record names.
pub const RULE: &str = "a car that records no editor takes its own gate-run's authenticated \
     opener as built_by, through POST /api/jobs/{car}/editor-from-gate (backlog fd463d62)";

fn text<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

/// PURE: the `built_by` a green records for a car no run built, read off
/// the RAW gate-run — one entry, or none.
///
/// THE OPENER, BECAUSE IT IS AUTHENTICATED. `opened_by` is stamped at
/// admission from the actor that signed the create, and the metadata
/// PATCH refuses it ([`crate::opened_by`]), so it is the record's own
/// account of who submitted this gate, never a free-text claim. It is the
/// same fact `boss car open` records as `built_by`: the signer of the
/// submission. A gate reused at the same head keeps its first opener.
///
/// ONLY A SEAT A CLAIM CAN BE TOLD APART FROM. A registered agent or a
/// person; an automation or an unregistered `<mode>:<model>` session is
/// no seat, and recording one would admit every seat including the real
/// author, so those record nothing and the car still fails closed. A
/// gate that names its run records nothing here: the run is its editor.
pub fn opener_as_editor(raw_gate_run: &Value) -> Map<String, Value> {
    if text(
        raw_gate_run,
        &format!("/metadata/{}", crate::eligibility::AGENT_RUN),
    )
    .is_some()
    {
        return Map::new();
    }
    // A blank parses as a person; `text` drops it, so it names nobody.
    text(
        raw_gate_run,
        &format!("/metadata/{}", crate::opened_by::OPENED_BY_KEY),
    )
    .filter(|who| {
        matches!(
            who.parse::<boss_core::actor::ActorId>(),
            Ok(boss_core::actor::ActorId::Human(_) | boss_core::actor::ActorId::RegisteredAgent(_))
        )
    })
    .map(|who| Map::from_iter([(crate::car::BUILT_BY.to_string(), json!(who))]))
    .unwrap_or_default()
}

/// PURE: the key in which `car` already records an editor — `built_by`,
/// or the `agent_run` of an earlier green — or `None`. Either is kept:
/// a missing editor is supplied, a recorded one is never replaced.
pub fn recorded_editor_key(car: &Value) -> Option<&'static str> {
    [crate::car::BUILT_BY, crate::eligibility::AGENT_RUN]
        .into_iter()
        .find(|key| text(car, &format!("/metadata/{key}")).is_some())
}

/// PURE: the gate-run `car` records as its own: its `gate` step's
/// `gate_run`, else the gate-run its authored scope locator was frozen
/// from ([`crate::protocol_scope::SOURCE`]) — the only record e3a8a11c
/// carries. `None` when it records neither.
pub fn recorded_gate_run(car: &Value) -> Option<&str> {
    crate::car::find_step(car, crate::car::GATE_SLUG, crate::car::GATE)
        .and_then(|gate| text(gate, &format!("/metadata/{}", crate::car::GATE_RUN)))
        .or_else(|| {
            text(
                car,
                &format!("/metadata/{}/gate_run", crate::protocol_scope::SOURCE),
            )
        })
}

/// PURE: the metadata patch that supplies `car`'s missing editor from
/// `gate_run`, as packets are served (`GET /api/jobs/{id}`), or why it is
/// refused. `by` is the authenticated caller, `at` the write's time.
///
/// WHICH GATE-RUN. Only the one the car records ([`recorded_gate_run`]);
/// the door takes no other. Until review a8abd76a (F1) it also took one
/// the caller named, held only to the gate-run's `branch` and `sha`
/// keys — plain metadata a PATCH moves, and a re-gate of the same head
/// by another actor files a second gate-run with a different opener —
/// so the caller chose whose opener became the editor, and could admit
/// a car's builder to its own review.
///
/// WHAT IT MUST BE. A finished green ([`crate::flake::verdict`]) whose
/// durable submission ([`crate::gate_reservation::submission`], bound
/// once at admission and immutable) was filed for this gate-run, froze
/// the car's branch and the head the car's receipt vouches for
/// ([`crate::car::select_receipt`]), and was signed by the same seat as
/// the gate-run's `opened_by`. The branch and head are read from that
/// frozen source, never from the locators beside it, and a locator
/// that disagrees with it refuses. A stale link to another gate's run
/// therefore refuses rather than crediting that gate's opener.
pub fn judge(
    car: &Value,
    gate_run: &Value,
    by: &str,
    at: &str,
) -> Result<Map<String, Value>, String> {
    let car_id = text(car, "/id").unwrap_or("?");
    let gate_id = text(gate_run, "/id").unwrap_or("?");
    if text(car, "/kind") != Some(crate::regions::CAR_KIND) {
        return Err(format!(
            "packet {} is not a car ({}), so it has no review to open",
            short(car_id),
            crate::regions::CAR_KIND
        ));
    }
    if text(car, "/status") != Some("open") {
        return Err(format!(
            "car {} is {}: only an open car's review waits on its editor",
            short(car_id),
            text(car, "/status").unwrap_or("of no status")
        ));
    }
    if let Some(key) = recorded_editor_key(car) {
        return Err(format!(
            "car {} already records its editor in `{key}` ({}): this door supplies a missing \
             editor and never replaces one",
            short(car_id),
            text(car, &format!("/metadata/{key}")).unwrap_or_default()
        ));
    }
    if text(gate_run, "/kind") != Some(crate::regions::GATE_RUN_KIND) {
        return Err(format!(
            "packet {} is not a gate-run ({})",
            short(gate_id),
            text(gate_run, "/kind").unwrap_or("no kind")
        ));
    }
    let verdict = crate::flake::verdict(gate_run);
    if verdict != Some("green") {
        return Err(format!(
            "gate-run {} recorded verdict {}, not green: only a finished green vouches for the \
             head its car carries",
            short(gate_id),
            verdict.unwrap_or("none yet (it is still running)")
        ));
    }
    let gate_md = gate_run.get("metadata").unwrap_or(&Value::Null);
    let unsound = |e: String| {
        format!(
            "gate-run {}'s durable submission does not stand ({e}), so the record does not fix \
             its branch, head and opener",
            short(gate_id)
        )
    };
    let submission = match crate::gate_reservation::submission(gate_md) {
        Ok(Some(submission)) => submission,
        Ok(None) => {
            return Err(format!(
                "gate-run {} holds no durable submission, so nothing the record froze names its \
                 branch, head and opener: its branch and sha are plain keys a PATCH moves",
                short(gate_id)
            ));
        }
        Err(e) => return Err(unsound(e)),
    };
    // The frozen source, held equal to the locators beside it.
    let source = crate::gate_reservation::source_metadata(gate_md).map_err(unsound)?;
    if submission.intent.packet != gate_id {
        return Err(format!(
            "gate-run {}'s durable submission was filed for packet {}, not this gate-run",
            short(gate_id),
            submission.intent.packet
        ));
    }
    let Some(branch) = text(car, "/metadata/branch") else {
        return Err(format!(
            "car {} records no branch, so no gate-run can be shown to be its own",
            short(car_id)
        ));
    };
    let gate_branch = text(source, "/branch");
    if gate_branch != Some(branch) {
        return Err(format!(
            "gate-run {} gated branch {:?}, not the car's branch {branch:?}",
            short(gate_id),
            gate_branch.unwrap_or("(none)")
        ));
    }
    let receipt = crate::car::select_receipt(car);
    let Some(head) = receipt.as_ref().and_then(|r| text(r, "/head")) else {
        return Err(format!(
            "car {} carries no gate receipt naming a head, so no gate-run can be shown to be its own",
            short(car_id)
        ));
    };
    let gate_head = text(source, "/sha");
    if gate_head != Some(head) || submission.intent.head != head {
        return Err(format!(
            "gate-run {} gated head {} (its submission launched {}), not the head {head} the \
             car's receipt vouches for",
            short(gate_id),
            gate_head.unwrap_or("(none)"),
            submission.intent.head
        ));
    }
    let agent_run = format!("/{}", crate::eligibility::AGENT_RUN);
    if let Some(run) = text(source, &agent_run) {
        return Err(format!(
            "gate-run {} names run {run}: that run is the car's editor, and this door records \
             only the opener of a gate no run launched",
            short(gate_id)
        ));
    }
    let editor = opener_as_editor(gate_run);
    let Some(who) = editor.get(crate::car::BUILT_BY).cloned() else {
        return Err(format!(
            "gate-run {} was opened by {}, which is not a registered agent or a person, so it \
             names no seat a claim can be told apart from; the car keeps no editor and its \
             review stays refused to every seat",
            short(gate_id),
            gate_run
                .pointer(&format!("/metadata/{}", crate::opened_by::OPENED_BY_KEY))
                .cloned()
                .unwrap_or(Value::Null)
        ));
    };
    if Some(submission.submitted_by.as_str()) != who.as_str() {
        return Err(format!(
            "gate-run {} was opened by {who} but its durable submission was submitted by {}: \
             the record does not name one opener",
            short(gate_id),
            submission.submitted_by
        ));
    }
    let mut patch = editor;
    patch.insert(
        SOURCE.to_string(),
        json!({
            "gate_run": gate_id,
            "opened_by": who,
            "branch": branch,
            "head": head,
            "by": by,
            "at": at,
            "rule": RULE,
        }),
    );
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_named_seat_is_an_editor() {
        for (opener, recorded) in [
            ("agent-claude", true),
            ("emp-david", true),
            ("automation:rule:auto-park-on-gate-green", false),
            ("  ", false),
        ] {
            let gate = json!({"metadata": {"opened_by": opener}});
            assert_eq!(
                opener_as_editor(&gate).contains_key(crate::car::BUILT_BY),
                recorded,
                "{opener:?}"
            );
        }
        let ran = json!({"metadata": {"opened_by": "agent-claude", "agent_run": "r"}});
        assert!(opener_as_editor(&ran).is_empty());
    }

    #[test]
    fn a_blank_editor_key_records_nothing() {
        let car = json!({"metadata": {"built_by": " ", "agent_run": ""}});
        assert_eq!(recorded_editor_key(&car), None);
        let car = json!({"metadata": {"agent_run": "r"}});
        assert_eq!(recorded_editor_key(&car), Some("agent_run"));
    }
}
