//! A GATE RUN FOR ITS READING ALONE says so when it is launched (backlog
//! 68c9d3b7). `boss gate <branch> --measurement-only '<reason>'` writes the
//! declaration `boss_jobs::stranded` reads, so a green nobody meant to
//! deliver is not counted as a change stuck between testing and shipping.
//! Until this flag, the reader was on main and nothing wrote the field: two
//! measurements stood on the yard as "2 stuck at the gates".

use anyhow::{Result, anyhow, bail};
use boss_jobs::stranded::{MEASUREMENT_ONLY, Purpose, delivery, measurement_declaration, purpose};
use serde_json::Value;

/// The declaration the flag asks for, or why it is refused BEFORE a packet
/// exists. A measurement delivers nothing, so it takes no park intent and
/// no car's hold: the reader would refuse to believe it beside either.
pub(super) fn declare(
    reason: Option<&str>,
    park_set: bool,
    hold_set: bool,
) -> Result<Option<Value>> {
    let Some(reason) = reason else {
        return Ok(None);
    };
    for (flag, set) in [("--park-*", park_set), ("--hold", hold_set)] {
        if set {
            bail!(
                "boss gate: REFUSED --measurement-only with {flag} - a measurement delivers \
                 nothing, and {flag} is about the change a green delivers"
            );
        }
    }
    measurement_declaration(reason)
        .map(Some)
        .map_err(|why| anyhow!("boss gate: REFUSED --measurement-only - {why}"))
}

/// The run this gate is launched for: none for a measurement. A gate-run
/// naming a run lands that run on its green, and a measurement's green is
/// not the run's change.
pub(super) fn run_for(run: Option<Value>, declared: Option<&Value>) -> Option<Value> {
    if declared.is_none() {
        return run;
    }
    if run.is_some() {
        println!(
            "boss gate: a measurement is not this run's change, so the gate-run does not name \
             the run; the run goes on building"
        );
    }
    None
}

/// Whether an open gate-run found at this branch@sha may stand for this
/// request: a measurement never borrows a change's gate, nor a change a
/// measurement's, nor a measurement one made for another reason.
///
/// Read off the submission once there is one. Until then the launcher's
/// own annotation, written as the packet is filed, is all there is.
pub(super) fn reuse_refusal(row: &Value, declared: Option<&Value>) -> Option<String> {
    let md = &row["metadata"];
    let id = row.get("id").and_then(Value::as_str).unwrap_or("?");
    let submitted = md.get(boss_jobs::gate_reservation::SUBMISSION).is_some();
    if submitted
        && matches!(purpose(md), Purpose::Unclear(_))
        && let Err(why) = delivery(md)
    {
        return Some(format!("boss gate: REFUSED - open gate-run {id}: {why}"));
    }
    let held = boss_jobs::gate_reservation::source_metadata(md)
        .unwrap_or(md)
        .get(MEASUREMENT_ONLY)
        .filter(|v| !v.is_null());
    if held == declared {
        return None;
    }
    let what = match (held, declared) {
        (Some(_), None) => "a measurement, and this gate is not one",
        (None, _) => "an ordinary gate, and this one is a measurement",
        (Some(_), Some(_)) => "a measurement made for another reason",
    };
    Some(format!(
        "boss gate: REFUSED - open gate-run {id} at this head is {what}. Follow that one with \
         boss gate {id} --wait"
    ))
}

/// How many of a branch's newest gate-runs a reader of its latest gate asks
/// for, so measurements taken since do not hide it.
pub(crate) const NEWEST: usize = 5;

/// The newest gate that is a word on the branch's change, of `rows` newest
/// first: a measurement is not one, whatever it said (review a364d8bb F1).
pub(crate) fn newest_word(rows: &[Value]) -> Option<&Value> {
    rows.iter()
        .find(|run| !boss_jobs::stranded::is_measurement(&run["metadata"]))
}

/// A gate-run's metadata as an accepted measurement of `branch` at `head`
/// leaves it.
#[cfg(test)]
pub(crate) fn accepted(branch: &str, head: &str) -> Value {
    use serde_json::json;
    let id = "46f52d8d-bccf-426c-b91c-81844c63a3cf";
    let source = json!({"branch": branch, "sha": head,
        MEASUREMENT_ONLY: measurement_declaration("Time the web phase").unwrap()});
    let submission = json!({"contract_version": 1, "command": id,
        "submitted_by": "agent-test", "supervisor": "automation:train-conductor",
        "intent": {"contract_version": 1, "packet": id, "namespace": "fixture",
            "name": "gate-fixture", "head": head, "mode": "auto", "file_id": id,
            "sha256": "def", "size_bytes": 100},
        "source": source});
    let md = json!({"branch": branch, "sha": head, "gate_submission": submission,
        "_immutable_metadata": {"gate_submission": submission}});
    assert!(boss_jobs::stranded::is_measurement(&md));
    md
}

/// Two records that do not say one purpose: a measurement whose outer
/// annotation was changed after its submission, and a gate of the change
/// that somebody marked a measurement.
#[cfg(test)]
pub(crate) fn unclear(branch: &str, head: &str) -> [Value; 2] {
    use serde_json::json;
    let mut changed = accepted(branch, head);
    changed[MEASUREMENT_ONLY] = json!({"version": 1, "reason": "Another reason"});
    let marked = json!({"branch": branch, "sha": head,
        MEASUREMENT_ONLY: measurement_declaration("Time the web phase").unwrap()});
    [changed, marked]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_measurement_takes_a_reason_and_nothing_about_a_change() {
        assert_eq!(declare(None, true, true).unwrap(), None);
        assert_eq!(
            declare(Some("Time the web phase"), false, false).unwrap(),
            Some(json!({"version": 1, "reason": "Time the web phase"}))
        );
        for (reason, park, hold, names) in [
            ("why", true, false, "--park-*"),
            ("why", false, true, "--hold"),
            ("  ", false, false, "reason"),
        ] {
            let why = declare(Some(reason), park, hold).unwrap_err().to_string();
            assert!(why.contains("REFUSED") && why.contains(names), "{why}");
        }
    }

    #[test]
    fn a_measurement_names_no_run() {
        let run = Some(json!({"agent_run": "5b1d2c3e-0000-4000-8000-000000000001"}));
        assert_eq!(run_for(run.clone(), None), run);
        assert_eq!(run_for(run, Some(&json!({"version": 1}))), None);
    }

    #[test]
    fn a_measurement_and_a_change_never_share_a_gate_run() {
        let a = json!({"version": 1, "reason": "a"});
        let b = json!({"version": 1, "reason": "b"});
        let plain = json!({"id": "g", "metadata": {}});
        let measured = json!({"id": "g", "metadata": {MEASUREMENT_ONLY: a}});
        assert_eq!(reuse_refusal(&plain, None), None);
        assert_eq!(reuse_refusal(&measured, Some(&a)), None);
        for (row, declared) in [(&plain, Some(&a)), (&measured, None), (&measured, Some(&b))] {
            let why = reuse_refusal(row, declared).expect("two different purposes");
            assert!(why.contains("boss gate g --wait"), "{why}");
        }

        // Once accepted, the submission says which it is: its outer copy
        // removed it is still a measurement, and changed it is neither.
        let head = "a".repeat(40);
        let time = measurement_declaration("Time the web phase").unwrap();
        let frozen = json!({"id": "g", "metadata": accepted("feat/x", &head)});
        assert_eq!(reuse_refusal(&frozen, Some(&time)), None);
        assert!(reuse_refusal(&frozen, None).is_some());
        let changed = json!({"id": "g", "metadata": unclear("feat/x", &head)[0]});
        for declared in [
            None,
            Some(&time),
            Some(&changed["metadata"][MEASUREMENT_ONLY]),
        ] {
            let why = reuse_refusal(&changed, declared).expect("an unclear purpose is not reused");
            assert!(why.contains("unclear"), "{why}");
        }
    }
}
