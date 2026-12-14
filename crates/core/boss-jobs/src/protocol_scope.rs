//! Where a car's authored protocol scope lives (design 52b65a31, backlog
//! b141b8e4).
//!
//! `boss gate` freezes one observation of the authored platform workflow
//! declarations its base→head diff changes, inside the gate-run's
//! immutable submission source (car db485cb1). A department's readiness
//! cannot join a proof to that scope while the CAR — the packet the proof
//! rides — does not say where its scope is: the car carried its branch
//! and probe, and nothing else (`GET /api/departments/it/readiness`
//! answered probes null for every department, 2026-09-25).
//!
//! So the green that parks a car writes a LOCATOR onto it, bound to the
//! head its receipt vouches for: the gate-run, the immutable submission's
//! command, and the frozen base and head. Never a second copy of the
//! observation (the reviewer of db485cb1 held the one copy as what was
//! right with it), and never a judgement of scope — published protocol
//! identity, station ownership and proof qualification are later cars of
//! the same design. A locator the green cannot bind records `unknown` with
//! a reason, because a missing association must stay visible rather than
//! read as a car that changed no protocol.

use serde_json::{Value, json};

use crate::gate_reservation;

/// The key of the frozen observation in the gate-run's submission source.
/// `boss gate` writes it (`gate::workflow_scope`); this is its one
/// spelling.
pub const OBSERVATION: &str = "authored_workflow_observation";

/// The key of the locator on the car.
pub const SOURCE: &str = "authored_workflow_source";

/// The largest serialized observation a launcher can retain.
pub const MAX_OBSERVATION_BYTES: usize = 8 * 1024;

/// Which observation can be read as a diff of platform declarations.
pub const AUTHORED_PLATFORM_DIFF: &str = "authored-platform-workflow-diff";

/// PURE: the locator a green from `gate_run` writes onto its car, read
/// from the gate-run's raw `metadata` (before any projection, because the
/// submission's command lives outside its source) and bound to `head`,
/// the head the green's receipt vouches for.
///
/// `bound` only when the observation is read from the IMMUTABLE submission
/// source and was frozen at exactly `head`. A top-level copy on a
/// gate-run with no durable submission is mutable after launch, so it
/// locates nothing; an observation of another head describes another tree.
pub fn source(gate_run: &str, metadata: &Value, head: &str) -> Value {
    // Both identities come off the verdict event; only their own shapes
    // are stored, so the record stays bounded whatever the event carried.
    let gate_run = uuid::Uuid::parse_str(gate_run)
        .ok()
        .map(|id| id.to_string());
    let head = is_object_id(head).then_some(head);
    let unknown = |reason: &str| {
        json!({"version": 1, "state": "unknown", "reason": reason,
            "gate_run": gate_run, "head": head})
    };
    let Some(gate_run) = gate_run.as_deref() else {
        return unknown("gate-run-id-invalid");
    };
    let Some(head) = head else {
        return unknown("receipt-head-invalid");
    };
    let submission = match gate_reservation::submission(metadata) {
        Ok(Some(submission)) => submission,
        Ok(None) => return unknown("no-durable-submission"),
        Err(_) => return unknown("submission-unreadable"),
    };
    let Ok(frozen) = gate_reservation::source_metadata(metadata) else {
        return unknown("submission-unreadable");
    };
    let Some(observation) = frozen.get(OBSERVATION) else {
        return unknown("observation-absent");
    };
    if observation.get("version").and_then(Value::as_u64) != Some(1) {
        return unknown("observation-unreadable");
    }
    if observation.get("head").and_then(Value::as_str) != Some(head) {
        return unknown("observation-head-mismatch");
    }
    let base = observation
        .get("base")
        .and_then(Value::as_str)
        .filter(|base| is_object_id(base));
    json!({"version": 1, "state": "bound", "gate_run": gate_run,
        "submission_command": submission.command, "base": base, "head": head})
}

fn is_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn unknown(reason: &'static str) -> Value {
    json!({"version": 1, "state": "unknown", "reason": reason})
}

/// Resolve only authored evidence. A car's locator supplies no authority:
/// its current receipt and the referenced gate's immutable submission
/// must agree before any declaration is returned. Publication, ownership
/// qualification and readiness are separate judgments (design 52b65a31).
pub(crate) fn resolve(
    locator: &Value,
    car_receipt: &Value,
    gate_id: &str,
    gate_metadata: &Value,
    gate_receipt: &Value,
) -> Value {
    let Some(head) = car_receipt.get("head").and_then(Value::as_str) else {
        return unknown("car-receipt-head-unreadable");
    };
    if car_receipt.get("verdict").and_then(Value::as_str) != Some("green")
        || car_receipt != gate_receipt
    {
        return unknown("gate-receipt-mismatch");
    }
    let canonical = source(gate_id, gate_metadata, head);
    if canonical.get("state").and_then(Value::as_str) != Some("bound") || *locator != canonical {
        return unknown("gate-source-mismatch");
    }
    let Ok(Some(submission)) = gate_reservation::submission(gate_metadata) else {
        return unknown("gate-source-unreadable");
    };
    if submission.intent.packet != gate_id || submission.intent.head != head {
        return unknown("gate-intent-mismatch");
    }
    let Some(observation) = submission.source.get(OBSERVATION) else {
        return unknown("observation-absent");
    };
    if observation.get("state").and_then(Value::as_str) == Some("unknown") {
        return unknown("observation-unknown");
    }
    if observation.get("state").and_then(Value::as_str) != Some("observed")
        || observation.get("basis").and_then(Value::as_str) != Some(AUTHORED_PLATFORM_DIFF)
        || canonical.get("base").and_then(Value::as_str).is_none()
        || !serde_json::to_vec(observation).is_ok_and(|bytes| bytes.len() <= MAX_OBSERVATION_BYTES)
    {
        return unknown("observation-unreadable");
    }
    let Some(changes) = observation.get("changes").and_then(Value::as_array) else {
        return unknown("observation-unreadable");
    };
    if !changes.iter().all(valid_change) {
        return unknown("declaration-unreadable");
    }
    json!({
        "version": 1,
        "state": "observed",
        "basis": AUTHORED_PLATFORM_DIFF,
        "source": canonical,
        "changes": changes,
    })
}

fn valid_change(change: &Value) -> bool {
    if change.as_object().is_none_or(|object| object.len() != 2) {
        return false;
    }
    let (Some(before), Some(after)) = (change.get("before"), change.get("after")) else {
        return false;
    };
    before != after
        && [before, after]
            .into_iter()
            .all(|side| side.is_null() || valid_side(side))
}

fn valid_side(side: &Value) -> bool {
    if side.as_object().is_none_or(|object| object.len() != 4) {
        return false;
    }
    let kind = side
        .get("path")
        .and_then(Value::as_str)
        .and_then(crate::seed_loader::platform_workflow_kind);
    kind.is_some()
        && kind == side.get("kind").and_then(Value::as_str)
        && side
            .get("owner")
            .and_then(Value::as_str)
            .is_some_and(|owner| !owner.is_empty() && owner.trim() == owner)
        && side
            .get("content_sha256")
            .and_then(Value::as_str)
            .is_some_and(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate_reservation::{LaunchIntent, Submission};
    use uuid::Uuid;

    const GATE: &str = "8d31e09b-ade0-4934-8ff3-88a036a61fc4";
    const COMMAND: &str = "4785bef8-a53b-419c-935c-f8c2846b11be";

    fn head() -> String {
        "a".repeat(40)
    }

    fn base() -> String {
        "b".repeat(40)
    }

    fn observation(head: &str) -> Value {
        json!({"version":1,"basis":"authored-platform-workflow-diff","base":base(),
            "head":head,"state":"observed","changes":[{"before":null,"after":{
                "path":"infra/platform/workflows/x.toml","kind":"x","owner":"engineering",
                "content_sha256":"c".repeat(64)}}]})
    }

    /// A gate-run's metadata the way `boss gate` leaves it: the source
    /// inside the submission, and that submission bound immutable.
    fn gate_run(source: Value) -> Value {
        let envelope = serde_json::to_value(Submission {
            contract_version: 1,
            command: Uuid::parse_str(COMMAND).unwrap(),
            submitted_by: "agent:fixture".into(),
            supervisor: "automation:train-conductor".into(),
            intent: LaunchIntent {
                contract_version: 1,
                packet: GATE.into(),
                namespace: "fixture".into(),
                name: "fixture-job".into(),
                head: head(),
                mode: "full".into(),
                transition_generation: None,
                file_id: "fixture-file".into(),
                sha256: "d".repeat(64),
                size_bytes: 1,
            },
            source: source.as_object().unwrap().clone(),
        })
        .unwrap();
        let mut metadata = source.clone();
        metadata["gate_submission"] = envelope.clone();
        metadata["_immutable_metadata"] = json!({"gate_submission": envelope});
        metadata
    }

    #[test]
    fn resolved_authored_scope_distinguishes_evidenced_empty_from_unknown() {
        let receipt = json!({"head": head(), "verdict": "green"});
        let normal = observation(&head());
        for (observed, expected, count) in [
            (normal.clone(), "observed", Some(1)),
            (
                json!({"version":1,"basis":"authored-platform-workflow-diff","base":base(),
                    "head":head(),"state":"observed","changes":[]}),
                "observed",
                Some(0),
            ),
            (
                json!({"version":1,"basis":"authored-platform-workflow-diff","base":base(),
                    "head":head(),"state":"unknown","reason":"no-platform-declaration-changes"}),
                "unknown",
                None,
            ),
        ] {
            let metadata = gate_run(json!({(OBSERVATION): observed}));
            let locator = source(GATE, &metadata, &head());
            let view = resolve(&locator, &receipt, GATE, &metadata, &receipt);
            assert_eq!(view["state"], expected);
            assert_eq!(
                view.get("changes").and_then(Value::as_array).map(Vec::len),
                count
            );
        }
    }

    #[test]
    fn resolved_authored_scope_does_not_follow_a_stale_or_mutable_source() {
        let receipt = json!({"head": head(), "verdict": "green"});
        let metadata = gate_run(json!({(OBSERVATION): observation(&head())}));
        let locator = source(GATE, &metadata, &head());
        let mut stale = locator.clone();
        stale["submission_command"] = json!(GATE);
        assert_eq!(
            resolve(&stale, &receipt, GATE, &metadata, &receipt)["state"],
            "unknown"
        );
        let changed_receipt = json!({"head": "b".repeat(40), "verdict": "green"});
        assert_eq!(
            resolve(&locator, &changed_receipt, GATE, &metadata, &receipt)["state"],
            "unknown"
        );
        let mut unbound = metadata;
        unbound["_immutable_metadata"] = json!({});
        assert_eq!(
            resolve(&locator, &receipt, GATE, &unbound, &receipt)["state"],
            "unknown"
        );
    }

    fn source_with(observation: Value) -> Value {
        json!({"branch":"feat/x","sha":head(),"park_summary":"s", OBSERVATION: observation})
    }

    fn unknown(reason: &str) -> Value {
        json!({"version":1,"state":"unknown","reason":reason,"gate_run":GATE,"head":head()})
    }

    #[test]
    fn a_frozen_observation_at_the_green_head_is_located_not_copied() {
        let located = source(GATE, &gate_run(source_with(observation(&head()))), &head());
        assert_eq!(
            located,
            json!({"version":1,"state":"bound","gate_run":GATE,"submission_command":COMMAND,
                "base":base(),"head":head()}),
        );
        // A locator, never a second copy of what it locates.
        assert!(located.get("changes").is_none());
    }

    #[test]
    fn a_frozen_unknown_observation_is_still_located() {
        // The gate froze `unknown` (no declaration changed, or an unread
        // declaration): that verdict lives in the one copy, and the car
        // locates it exactly like an observed one.
        let mut frozen = observation(&head());
        frozen["state"] = json!("unknown");
        frozen["reason"] = json!("no-platform-declaration-changes");
        frozen.as_object_mut().unwrap().remove("changes");
        let located = source(GATE, &gate_run(source_with(frozen)), &head());
        assert_eq!(located["state"], "bound");
        assert_eq!(located["submission_command"], COMMAND);
    }

    #[test]
    fn only_the_immutable_submission_source_is_read() {
        // A raw top-level copy written after launch is not the frozen one.
        let mut metadata = gate_run(json!({"branch":"feat/x","sha":head(),"park_summary":"s"}));
        metadata[OBSERVATION] = observation(&head());
        assert_eq!(
            source(GATE, &metadata, &head()),
            unknown("observation-absent")
        );

        // And a gate-run with no durable submission has nothing frozen.
        let legacy = source_with(observation(&head()));
        assert_eq!(
            source(GATE, &legacy, &head()),
            unknown("no-durable-submission")
        );

        // A submission that has drifted from its immutable binding is
        // unreadable, not a source.
        let mut drifted = gate_run(source_with(observation(&head())));
        drifted["gate_submission"]["source"]["park_summary"] = json!("rewritten");
        assert_eq!(
            source(GATE, &drifted, &head()),
            unknown("submission-unreadable")
        );
    }

    #[test]
    fn an_observation_of_another_head_is_not_this_cars_scope() {
        let other = "e".repeat(40);
        let metadata = gate_run(source_with(observation(&other)));
        assert_eq!(
            source(GATE, &metadata, &head()),
            unknown("observation-head-mismatch")
        );
    }

    #[test]
    fn an_unreadable_observation_or_identity_locates_nothing() {
        for bad in [
            json!("observed"),
            json!({"version":2,"head":head()}),
            json!({"head":head()}),
        ] {
            assert_eq!(
                source(GATE, &gate_run(source_with(bad)), &head()),
                unknown("observation-unreadable")
            );
        }
        let metadata = gate_run(source_with(observation(&head())));
        // The receipt's head and the gate-run id come off the verdict
        // event; anything but an object id and a uuid is not stored.
        let located = source(GATE, &metadata, "not-a-head");
        assert_eq!(located["state"], "unknown");
        assert_eq!(located["reason"], "receipt-head-invalid");
        assert_eq!(located["head"], Value::Null);
        let located = source(&"x".repeat(4096), &metadata, &head());
        assert_eq!(located["reason"], "gate-run-id-invalid");
        assert_eq!(located["gate_run"], Value::Null);
    }
}
