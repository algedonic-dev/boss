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
//!
//! EVERY EDITOR, NOT ONLY THE LAST (design efb0e44d D2, backlog 74515a2c).
//! `agent_run` names the run of the car's last green and `built_by` its
//! first builder, so an editor in between, and when each edit landed, was
//! on no record: a car built by one seat, repaired by a second and rebased
//! by a third read as two editors at most. [`editors_patch`] is the one
//! rule for the append-only [`EDITORS`] list, one entry per green that
//! moved the car's head, written by the auto-park on each of its three
//! park paths. This car records the list and nothing reads it yet: the
//! doors keep judging [`crate::eligibility::latest_editor_of`] until every
//! door that moves a car's green head appends here too. As of 2026-12-14
//! `boss rerail --finish` and `boss park` do not: they copy the new
//! receipt onto the car and write neither this list nor `agent_run`.

use serde_json::{Map, Value, json};

/// The car-metadata key listing each green that moved the car's head:
/// `{actor, run, sha, kind, at}` per entry, oldest first (design efb0e44d
/// D2). Present only on a car whose first green wrote it, so a list that
/// exists starts at the car's first build.
pub const EDITORS: &str = "editors";

/// The most entries [`EDITORS`] keeps: a list that grows with every
/// green is bounded (builder rule 21.1). Past it the second-oldest entry
/// is dropped, so the first build and the latest edits always stand.
pub const EDITORS_KEPT: usize = 64;

/// What one green says about the edit it vouches for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Green<'a> {
    /// The seat the edit is credited to, or `None` when the record names
    /// none (see [`green_editor`]).
    pub actor: Option<&'a str>,
    /// The run the gate-run names, if it names one.
    pub run: Option<&'a str>,
    /// The head the green's receipt vouches for.
    pub head: &'a str,
    /// The green's own instant, `None` when its firing carries none.
    pub at: Option<&'a str>,
}

/// PURE: the seat a green's edit is credited to. A gate that names its
/// run is credited to that run's `metadata.agent` (`run` is the run's
/// packet as read, `None` when the record does not hold it), the actor
/// the run signed as, never a git author line. A gate that names no run
/// is credited to its opener, by [`opener_as_editor`]'s rule. `None` when
/// neither names a seat: the entry is still written, naming nobody, so a
/// reader fails closed on it rather than on a gap.
pub fn green_editor<'a>(raw_gate_run: &'a Value, run: Option<&'a Value>) -> Option<&'a str> {
    match gate_run_names(raw_gate_run) {
        // Only the run the gate names: a packet read for another id is
        // not this green's run, and the opener is not the run's stand-in.
        Some(id) => run
            .filter(|run| text(run, "/id").is_some_and(|got| got.eq_ignore_ascii_case(id)))
            .and_then(|run| text(run, "/metadata/agent")),
        None => text(
            raw_gate_run,
            &format!("/metadata/{}", crate::opened_by::OPENED_BY_KEY),
        )
        .filter(|_| !opener_as_editor(raw_gate_run).is_empty()),
    }
}

/// PURE: the run a gate-run names (`agent_run`, stamped by `boss gate`
/// from BOSS_AGENT_RUN), the run whose packet [`green_editor`] reads.
pub fn gate_run_names(raw_gate_run: &Value) -> Option<&str> {
    text(
        raw_gate_run,
        &format!("/metadata/{}", crate::eligibility::AGENT_RUN),
    )
}

/// PURE: was `car` green before the green now reading it? It carries a
/// receipt (on its gate step, or as `regate_receipt`), or its gate step
/// is completed, which only a green does.
fn was_green(car: &Value) -> bool {
    crate::car::select_receipt(car).is_some()
        || crate::car::find_step(car, crate::car::GATE_SLUG, crate::car::GATE)
            .is_some_and(|gate| text(gate, "/status") == Some("completed"))
}

/// PURE: the [`EDITORS`] patch a green owes `car` as read before it, or
/// `None` when it owes none.
///
/// - The car's first green starts the list with a `build` entry.
/// - A green at the head the list's last entry names edits nothing, so a
///   redelivery, or a re-gate of the same bytes, appends nothing.
/// - A green that moved the head appends one entry: `build` when the run
///   is the last entry's run (its own rebase replay), else `repair`.
/// - A car green before this rule (no list, but a receipt or a completed
///   gate step, [`was_green`]) gets none: a list started at its second
///   green would name a later editor as its first.
/// - A list in any other shape is not this rule's and is left alone.
///
/// Past [`EDITORS_KEPT`] the second-oldest entry is dropped, so the first
/// build (`built_by`'s fact) and the latest edit (`agent_run`'s) stand.
pub fn editors_patch(car: &Value, green: &Green<'_>) -> Option<Map<String, Value>> {
    let head = green.head.trim();
    if head.is_empty() {
        return None;
    }
    let mut list = match car.pointer(&format!("/metadata/{EDITORS}")) {
        None | Some(Value::Null) => {
            if was_green(car) {
                return None;
            }
            Vec::new()
        }
        Some(Value::Array(list)) => list.clone(),
        Some(_) => return None,
    };
    let last = list.last();
    if last.is_some_and(|last| text(last, "/sha") == Some(head)) {
        return None;
    }
    let same_run = match (last.and_then(|last| text(last, "/run")), green.run) {
        (Some(was), Some(now)) => was.eq_ignore_ascii_case(now.trim()),
        _ => false,
    };
    let kind = if list.is_empty() || same_run {
        "build"
    } else {
        "repair"
    };
    let named = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or(Value::Null, |s| json!(s))
    };
    list.push(json!({
        "actor": named(green.actor),
        "run": named(green.run),
        "sha": head,
        "kind": kind,
        "at": named(green.at),
    }));
    while list.len() > EDITORS_KEPT.max(2) {
        list.remove(1);
    }
    Some(Map::from_iter([(EDITORS.to_string(), Value::Array(list))]))
}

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

    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    const AT: &str = "2026-12-14T01:00:00+00:00";

    fn green<'a>(actor: Option<&'a str>, run: Option<&'a str>, head: &'a str) -> Green<'a> {
        Green {
            actor,
            run,
            head,
            at: Some(AT),
        }
    }

    fn listed(patch: &Map<String, Value>) -> &Vec<Value> {
        patch[EDITORS].as_array().expect("editors is a list")
    }

    /// The run's signed agent, not the gate's opener: the cockpit gating a
    /// Codex run credits Codex. A gate with no run credits its opener when
    /// that is a seat, and nobody when it is not.
    #[test]
    fn a_green_is_credited_to_its_runs_agent_else_its_opener() {
        let gate = json!({"metadata": {"opened_by": "agent-claude", "agent_run": "run-c"}});
        let run = json!({"id": "run-c", "metadata": {"agent": "codex@algedonic.dev"}});
        assert_eq!(green_editor(&gate, Some(&run)), Some("codex@algedonic.dev"));
        // A run the record does not hold, or one that is not the gate's,
        // names nobody: the opener is not the run's stand-in.
        assert_eq!(green_editor(&gate, None), None);
        let other = json!({"id": "run-x", "metadata": {"agent": "codex@algedonic.dev"}});
        assert_eq!(green_editor(&gate, Some(&other)), None);
        let bare = json!({"metadata": {"opened_by": "agent-claude-b"}});
        assert_eq!(green_editor(&bare, None), Some("agent-claude-b"));
        let rule = json!({"metadata": {"opened_by": "automation:rule:x"}});
        assert_eq!(green_editor(&rule, None), None);
    }

    /// The first green starts the list as a build; a later green that moved
    /// the head by another run appends a repair; the same head appends
    /// nothing, so a redelivery or a same-head re-gate is idempotent.
    #[test]
    fn each_green_that_moves_the_head_appends_one_editor() {
        let fresh = json!({"metadata": {}});
        let first = editors_patch(&fresh, &green(Some("agent-claude"), Some("r1"), H1))
            .expect("the first green starts the list");
        assert_eq!(
            listed(&first),
            &vec![
                json!({"actor": "agent-claude", "run": "r1", "sha": H1, "kind": "build", "at": AT})
            ]
        );
        let car = json!({"metadata": first});
        assert_eq!(
            editors_patch(&car, &green(Some("agent-claude"), Some("r1"), H1)),
            None,
            "a green at the head the list already names edits nothing"
        );
        let repaired = editors_patch(&car, &green(Some("agent-claude-b"), Some("r2"), H2))
            .expect("a repair moves the head");
        let entries = listed(&repaired);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], listed(&first)[0], "append-only");
        assert_eq!(entries[1]["actor"], "agent-claude-b");
        assert_eq!(entries[1]["kind"], "repair");
        // The same run moving the head again (a rebase replay) is its own
        // build continuing, not a repair.
        let rebased = editors_patch(&car, &green(Some("agent-claude"), Some("r1"), H2))
            .expect("a replay moves the head");
        assert_eq!(listed(&rebased)[1]["kind"], "build");
    }

    /// A car green before this rule existed has no list; starting one at
    /// its second green would name a later editor as its first, so it gets
    /// none. Its receipt, on the gate step or as `regate_receipt`, or its
    /// completed gate step, says it was green before. A car opened at
    /// build start records its builder but neither, so its first green
    /// starts the list. An entry naming nobody is still written.
    #[test]
    fn a_car_green_before_the_list_gets_none_and_nobody_is_recorded() {
        let legacy = json!({"metadata": {"agent_run": "r0", "built_by": "agent-codex"},
            "steps": [{"title": "gate", "metadata": {"receipt": "{\"head\":\"0ld\"}"}}]});
        assert_eq!(
            editors_patch(&legacy, &green(Some("agent-claude"), Some("r1"), H1)),
            None
        );
        let regated = json!({"metadata": {"regate_receipt": {"head": "0ld"}}});
        assert_eq!(
            editors_patch(&regated, &green(Some("agent-claude"), Some("r1"), H1)),
            None
        );
        let gated = json!({"metadata": {}, "steps": [{"spec_slug": crate::car::GATE_SLUG,
            "title": crate::car::GATE, "status": "completed", "metadata": {}}]});
        assert_eq!(
            editors_patch(&gated, &green(Some("agent-claude"), Some("r1"), H1)),
            None,
            "a completed gate step is a green, receipt or not"
        );
        let opened = json!({"metadata": {"built_by": "agent-codex"},
            "steps": [{"title": "gate", "metadata": {"last_verdict": {"verdict": "red"}}}]});
        let unnamed = editors_patch(&opened, &green(None, None, H1))
            .expect("the car's first green starts its list");
        assert_eq!(listed(&unnamed)[0]["actor"], Value::Null);
        assert_eq!(listed(&unnamed)[0]["run"], Value::Null);
        let malformed = json!({"metadata": {EDITORS: "agent-claude"}});
        assert_eq!(
            editors_patch(&malformed, &green(Some("agent-claude"), None, H2)),
            None,
            "a list this rule did not write is left alone"
        );
    }

    #[test]
    fn the_list_is_bounded_and_keeps_the_first_build() {
        let entries: Vec<Value> = (0..EDITORS_KEPT)
            .map(|i| json!({"actor": "agent-claude", "run": format!("r{i}"), "sha": format!("{i:040}"), "kind": "build", "at": AT}))
            .collect();
        let car = json!({"metadata": {EDITORS: entries}});
        let patch = editors_patch(&car, &green(Some("agent-codex"), Some("rn"), H2))
            .expect("a new head appends");
        let kept = listed(&patch);
        assert_eq!(kept.len(), EDITORS_KEPT);
        assert_eq!(kept[0]["run"], "r0", "the first build stands");
        assert_eq!(kept[1]["run"], "r2", "the second-oldest is dropped");
        assert_eq!(kept[EDITORS_KEPT - 1]["run"], "rn");
    }
}
