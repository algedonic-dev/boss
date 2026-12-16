//! What a gate-run's own record answers each step of a `test-a-change`
//! frame with (backlog 4d416279, review 5ac22fdd F1).
//!
//! THE DEFECT. The frame took the verdict word alone, and `failed` is not
//! one thing: the recorder writes beside it whether the change or the
//! equipment failed ([`crate::failure_facts`], item c02fc3b3). Read by the
//! word, a run that met a stalled gate drive returned `red` and would have
//! struck a clean change, which is d7e5b016 again; a run whose receipt
//! named nothing returned nothing at all.
//!
//! SO THE FACTS TRAVEL WITH THE WORD. `test` takes the gate-run's verdict
//! and the facts beside it, read here and never typed by a caller, and
//! the protocol's `ready_when`s choose the outcome from them
//! (`infra/platform/workflows/test-a-change.toml`). Nothing in this
//! module names an outcome: it answers every step the record has evidence
//! for, and the row decides which of them becomes ready. Two copies of
//! that choice could disagree; one cannot.
//!
//! ITS CALLER is [`crate::testing_frame::next_answer`], which first
//! judges that the gate-run tested the change the frame stands on.
//!
//! THE RECEIPT STAYS ON THE GATE-RUN, AND THE PACKET NAMES IT. The
//! `receipt` a pop puts on the packet is then in every later state event
//! of it, and twelve reds measured on 2026-12-16 were 80 to 85 KB and a
//! green 74 KB, of which `runtime_evidence` was 57 KB. So it carries
//! [`carried_receipt`]'s members: the gate-run that holds the rest, its
//! verdict, the head it tested and, for a red, what failed, which is what
//! a repair reads and was at most 1 KB. A car whose gate was launched to
//! park it has its green's receipt whole under `regate_receipt`, from the
//! verdict's reader. The tested commit and the failed checks have fields
//! of their own.

use serde_json::{Value, json};

use crate::failure_facts::{FailureFacts, failure_facts, recorded};
use crate::flake;
use crate::testing_frame::{JUDGED, TEST};

/// The most of a red's `fails` a packet carries, as JSON text. The gate
/// runner bounds its own list at 40 entries of 400 characters.
const RED_FAILS_BYTES: usize = 24 * 1_024;

/// `(step title, the fields that step records)`, for every work step of
/// the frame this gate-run holds evidence for. Empty while the run has no
/// verdict, and for a `withdrawn` one: nothing ran, so it answers nothing
/// and the frame waits for the next run.
pub fn answers(gate_run: &Value) -> Vec<(&'static str, Value)> {
    let Some(verdict) = flake::verdict(gate_run) else {
        return Vec::new();
    };
    if verdict == crate::yard::WITHDRAWN_VERDICT {
        return Vec::new();
    }
    let receipt = flake::receipt(gate_run);
    let facts = flake::verdict_step(gate_run)
        .and_then(|step| recorded(&step["metadata"]))
        .unwrap_or_else(|| unrecorded(verdict, receipt.as_ref()));

    let mut test = json!({ "verdict": verdict });
    for (fact, value) in facts.fields() {
        test[fact] = value;
    }
    let mut out = vec![(TEST, test)];

    let carried = flake::raw_receipt(gate_run)
        .filter(|r| !r.trim().is_empty())
        .map(|_| {
            let held = receipt.as_ref().unwrap_or(&Value::Null);
            carried_receipt(gate_run, held, facts.product_defect.is_some())
        });
    // The receipt's `head` is the gate's own statement of what it tested.
    // A red whose receipt names none still names the commit it was asked
    // about; a green without one never gets here as a green (`unrecorded`).
    let sha = receipt
        .as_ref()
        .and_then(head)
        .or_else(|| gate_run.pointer("/metadata/sha").and_then(Value::as_str));
    if let (Some(receipt), Some(sha)) = (carried, sha) {
        out.push((JUDGED, json!({ "receipt": receipt, "sha": sha })));
    }
    if let Some(defect) = &facts.product_defect {
        // THE DEFECT'S CHECKS, not every check the receipt failed: where a
        // run holds both facts the stalled check is the equipment's. A
        // defect can name no check (an entry without one, a list cut at
        // the receipt's bound), and it says so rather than holding a red
        // at the station for want of a name.
        let checks: Vec<&str> = defect
            .checks
            .iter()
            .map(|c| c.trim())
            .filter(|c| !c.is_empty())
            .collect();
        let named = if checks.is_empty() {
            format!("{} {}", flake::NO_CHECK_NAMED, defect.why)
        } else {
            checks.join(", ")
        };
        out.push(("name-failures", json!({ "failed_checks": named })));
    }
    if let Some(reason) = unjudged_reason(verdict, &facts) {
        out.push(("unjudged", json!({ "reason": reason })));
    }
    out
}

/// The facts of a run that recorded neither. Every green is one, and so is
/// every run from before the recorder wrote them. An older `failed` is
/// read from its receipt by the one definition, as `publish_source_gate`
/// reads it, so it is never a red on its word alone.
///
/// A green must be borne out by its own receipt, as the conductor's
/// `train_gate::standing` requires: one that is missing, unreadable, a
/// refusal or silent about what it tested is no evidence of a pass.
fn unrecorded(verdict: &str, receipt: Option<&Value>) -> FailureFacts {
    if verdict != "green" {
        return failure_facts(verdict, receipt);
    }
    let borne_out =
        receipt.is_some_and(|r| r["verdict"].as_str() == Some("green") && head(r).is_some());
    if borne_out {
        FailureFacts::default()
    } else {
        failure_facts("failed", receipt)
    }
}

/// What a packet carries in place of the receipt: the gate-run that holds
/// it, its verdict and head, and a red's `fails` entries, each member as
/// the receipt has it. Entries past [`RED_FAILS_BYTES`] are counted.
fn carried_receipt(gate_run: &Value, receipt: &Value, red: bool) -> String {
    let mut carried = json!({
        "gate_run": gate_run["id"],
        "verdict": receipt["verdict"],
        "head": receipt["head"],
    });
    if !red {
        return carried.to_string();
    }
    let fails = receipt["fails"].as_array().map_or(&[][..], Vec::as_slice);
    let mut size = 0;
    let kept = fails
        .iter()
        .take_while(|entry| {
            size += entry.to_string().len() + 1;
            size <= RED_FAILS_BYTES
        })
        .count();
    carried["fails"] = json!(fails[..kept]);
    if kept < fails.len() {
        carried["fails_left_out"] = json!(fails.len() - kept);
    }
    carried.to_string()
}

fn head(receipt: &Value) -> Option<&str> {
    receipt["head"]
        .as_str()
        .map(str::trim)
        .filter(|h| !h.is_empty())
}

/// Why the gate judged nothing about this change, in the fault's own
/// words. `None` when the record holds no fact, which is a clean green.
fn unjudged_reason(verdict: &str, facts: &FailureFacts) -> Option<String> {
    let why = match (&facts.equipment_fault, &facts.product_defect) {
        (Some(fault), _) => fault.why.trim(),
        (None, Some(defect)) => defect.why.trim(),
        (None, None) => return None,
    };
    Some(if verdict == "green" {
        format!(
            "the verdict reads green but the gate-run's record holds {}, so its two halves \
             disagree: {why}",
            facts.names()
        )
    } else if why.is_empty() {
        format!("the gate-run records {} and no reason", facts.names())
    } else {
        why.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "c90876d34a8d0f1e2d3c4b5a69788796a5b4c3d2";

    fn run(verdict: &str, receipt: &Value) -> Value {
        json!({
            "id": "1494a11e-0000-4000-8000-000000000001",
            "metadata": {"sha": HEAD},
            "steps": [{
                "spec_slug": "record-verdict",
                "metadata": {"verdict": verdict, "receipt": receipt.to_string()},
            }],
        })
    }

    fn judged_receipt(run: &Value) -> String {
        let answers = answers(run);
        let (_, fields) = answers
            .iter()
            .find(|(step, _)| *step == "judged")
            .expect("the gate judged");
        fields["receipt"].as_str().expect("text").to_string()
    }

    /// A red receipt in the members and sizes one has: 57 KB of runtime
    /// evidence and 8 KB of checks around 1 KB of failures.
    fn red(fails: &[String]) -> Value {
        let mut checks: Vec<Value> = (0..130)
            .map(|n| json!({"name": format!("check-{n}"), "result": "pass", "seconds": n}))
            .collect();
        checks.push(json!({"name": "clippy", "result": "fail", "seconds": 99}));
        json!({
            "verdict": "failed", "head": HEAD, "mode": "auto", "checks": checks,
            "fails": fails,
            "fails_excerpt": {"clippy": "x".repeat(6_000)},
            "runtime_evidence": {"intervals": ["y".repeat(57_000)]},
        })
    }

    #[test]
    fn a_red_carries_what_failed_and_the_run_that_holds_the_rest() {
        let fails = ["clippy: error[E0046]: not all trait items implemented".to_string()];
        let whole = red(&fails);
        assert!(whole.to_string().len() > 65_000);
        let carried = judged_receipt(&run("failed", &whole));
        assert_eq!(
            serde_json::from_str::<Value>(&carried).unwrap(),
            json!({
                "gate_run": "1494a11e-0000-4000-8000-000000000001",
                "verdict": "failed",
                "head": HEAD,
                "fails": fails,
            })
        );
    }

    /// The runner bounds its own list. This holds it if that changes.
    #[test]
    fn a_red_is_bounded_and_counts_what_it_left_out() {
        let fails: Vec<String> = (0..500)
            .map(|n| format!("test: {n} {}", "\u{e9}".repeat(200)))
            .collect();
        let carried = judged_receipt(&run("failed", &red(&fails)));
        assert!(carried.len() < RED_FAILS_BYTES + 1_024, "{}", carried.len());
        let carried: Value = serde_json::from_str(&carried).unwrap();
        let kept = carried["fails"].as_array().unwrap().len();
        assert!(kept > 0);
        assert_eq!(carried["fails_left_out"], json!(500 - kept));
        assert_eq!(carried["fails"][0], json!(fails[0]));
    }

    /// A green's receipt is 74 KB, and whoever needs it whole reads it on
    /// the gate-run named here (review of car 6fd885bd, A1).
    #[test]
    fn a_green_carries_the_run_that_holds_its_receipt() {
        let receipt = json!({"verdict": "green", "head": HEAD,
            "runtime_evidence": {"intervals": ["y".repeat(57_000)]}});
        let carried = judged_receipt(&run("green", &receipt));
        assert_eq!(
            serde_json::from_str::<Value>(&carried).unwrap(),
            json!({
                "gate_run": "1494a11e-0000-4000-8000-000000000001",
                "verdict": "green",
                "head": HEAD,
            })
        );
    }
}
