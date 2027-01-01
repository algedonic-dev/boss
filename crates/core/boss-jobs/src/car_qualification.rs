//! THE QUALIFYING SET, AND HOW AN UNHELD QUALIFICATION ENDS (design
//! 4943a537 D2; backlog d5676e2d, findings N2 and N4 of car 9df91203).
//!
//! WHY HERE. `boss dispatch <car> --qualify` asks whether a car is in the
//! set, and the rule that ends a packet whose car left it asks the same.
//! Two copies of that judgement could end a packet the door would still
//! open, so there is one.
//!
//! WHAT ENDS A PACKET. Its own `qualify` step, completed through the jobs
//! API's conditional door (`POST .../complete-if`) on the status and the
//! holder it was read with. The evidence and the completion are one write
//! under the step row's own compare, the compare a claim takes, so a run
//! that claims first keeps the packet and one that claims after is
//! refused. A packet somebody holds is never ended here: its run reads
//! the car itself and ends it, and a car's own qualification closes the
//! car while its run still holds the step.

use serde_json::{Value, json};

/// The protocol a qualification is a packet of.
pub const KIND: &str = "car-qualification";
/// The one step an executor works on it.
pub const STEP: &str = "qualify";

fn text<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    v.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn step<'a>(packet: &'a Value, slug: &str) -> Option<&'a Value> {
    packet
        .get("steps")?
        .as_array()?
        .iter()
        .find(|s| text(s, "/spec_slug") == Some(slug))
}

/// PURE: the event `car` waits on, when an event is ALL it has: a
/// `proof_event` and no registered probe. The set Q1 is about; any other
/// car is untouched by the qualification's doors.
pub fn event_bound(car: &Value) -> Option<&str> {
    let md = |key: &str| text(car, &format!("/metadata/{key}"));
    match md(crate::car::PROOF_PROBE) {
        Some(_) => None,
        None => md(crate::car::PROOF_EVENT),
    }
}

/// The commands a proof event may not depend on, each with what it reads.
/// A qualification run judges in a dev worker, which holds the converged
/// tree and neither of these places.
const OUTSIDE_A_WORKER: [(&str, &str); 4] = [
    ("kubectl", "the cluster"),
    ("talosctl", "the cluster"),
    ("boss-api", "the system of record"),
    ("boss-sor-read", "the system of record"),
];

/// PURE: the first command in `event` that no qualification can run, and
/// what it reads. Such an event is refused where it can be read and
/// unreadable where it is allowed: car ef74fcf6 told its reader to run
/// `kubectl` from the dev pod, and the hand door refuses everyone there
/// (backlog 5e88f096, 97170a36).
pub fn reads_outside_a_worker(event: &str) -> Option<(&'static str, &'static str)> {
    OUTSIDE_A_WORKER
        .into_iter()
        .find(|(command, _)| crate::probe::has_word(event, command))
}

/// Where a landed car's proof can be read, by what the claim is about:
/// said by every refusal that turns a proof away from the wrong place.
pub const PROOF_ROADS: &str = "\
Where a proof can be read:\n  \
- WHAT THE CODE DOES: --park-proof-event, naming the event. Once the car lands, an agent that \
did not build it judges the event in a worker at the converged commit \
(boss dispatch <car> --qualify). That worker reads neither the cluster nor the system of record.\n  \
- A FACT ON THE RECORD: --park-probe, reading it with boss-sor-read. While the fact is still to \
come the probe prints `not yet: ...` and exits 75, and the forge asks again.\n  \
- SOMETHING ONLY THE CLUSTER SHOWS: a published read puts it on the record \
(boss ops forge pod-logs ...), and the probe reads that request's recorded answer.";

/// PURE: why `car`, which a packet names, is no longer in the set a
/// qualification may be opened on; `None` while it is. Only what does not
/// pass by itself: a `proven` the probe shed holds for a moment is the
/// door's refusal and leaves the set unchanged.
pub fn left_the_set(car: &Value) -> Option<String> {
    if !crate::car::is_open(car) {
        return Some(format!(
            "the car is not an open one (status {}, outcome {})",
            text(car, "/status").unwrap_or("unknown"),
            text(car, "/metadata/outcome").unwrap_or("unrecorded")
        ));
    }
    if text(car, &format!("/metadata/{}", crate::car::PROOF_PROBE)).is_some() {
        return Some(
            "the car has a registered probe, so the unattended door proves it \
             (`boss ops forge run-car-probe <car> --wait`)"
                .into(),
        );
    }
    if event_bound(car).is_none() {
        return Some(
            "the car records no proof_event, so there is no event for a qualification to judge"
                .into(),
        );
    }
    match step(car, crate::car::PROVEN_STEP).and_then(|s| text(s, "/status")) {
        Some(done @ ("completed" | "skipped")) => Some(format!(
            "the car's `{}` step is {done}: it is already proven, or will not be",
            crate::car::PROVEN_STEP
        )),
        _ => None,
    }
}

/// PURE: the packet's `qualify` step, while nobody has claimed it.
pub fn unheld(packet: &Value) -> Option<&Value> {
    step(packet, STEP).filter(|s| text(s, "/status") == Some("ready"))
}

/// PURE: the conditional completion that ends `unheld` (as read) with
/// `outcome` and `findings`.
pub fn ending(unheld: &Value, outcome: &str, findings: &str, operation: uuid::Uuid) -> Value {
    json!({
        "operation_id": operation,
        "expected": {
            "status": "ready",
            "assignee_id": unheld.get("assignee_id").cloned().unwrap_or(Value::Null),
        },
        "evidence": { "outcome": outcome, "findings": findings },
    })
}

/// What the conditional door answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The step is completed with what was sent.
    Ended,
    /// The step was no longer as read: a claim, a nomination or another
    /// ending came first. Nothing was written.
    Taken,
}

/// PURE: the door's answer, or `None` for one that says neither: a
/// failure, whose write may or may not have landed.
pub fn answer(status: u16, body: &Value) -> Option<Ending> {
    match (status, body.get("outcome")?.as_str()?) {
        (200, "completed" | "replayed") => Some(Ending::Ended),
        (409, "precondition_failed" | "terminal_conflict") => Some(Ending::Taken),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn car() -> Value {
        json!({
            "status": "open",
            "metadata": { "merged": "true", "proof_event": "a browser over the served bytes" },
            "steps": [{ "spec_slug": "proven", "status": "ready" }],
        })
    }

    /// Car ef74fcf6's own event, cut to its first reads; a gate-log
    /// presence claim (97170a36); and events a worker can judge, which
    /// name the same places without asking anyone to read them there.
    #[test]
    fn an_event_that_needs_the_cluster_or_the_record_is_named() {
        for (event, found) in [
            (
                "Only the cluster can show it, so run this from the dev pod:\n\
                 want=$(kubectl get deploy -n boss factory-observer -o json | jq -r .x)",
                ("kubectl", "the cluster"),
            ),
            (
                "the gate stated this caller: boss-api GET '/api/events/gate-window?hours=24'",
                ("boss-api", "the system of record"),
            ),
            (
                "job=$(boss-sor-read \"/api/jobs/$id\")",
                ("boss-sor-read", "the system of record"),
            ),
        ] {
            assert_eq!(reads_outside_a_worker(event), Some(found), "{event}");
        }
        for event in [
            "event-bound — the next yard-button cancel",
            "The next cluster converge that restarts production Postgres",
            "a browser over the served bytes",
        ] {
            assert_eq!(reads_outside_a_worker(event), None, "{event}");
        }
    }

    #[test]
    fn a_car_leaves_the_set_by_closing_a_probe_losing_its_event_or_a_proof() {
        assert_eq!(left_the_set(&car()), None);
        let cases: [(&str, Value, &str); 7] = [
            ("/status", json!("closed"), "outcome unrecorded"),
            ("/status", json!("cancelled"), "not an open one"),
            ("/metadata/proof_probe", json!("true"), "registered probe"),
            ("/metadata/proof_event", json!(" "), "no proof_event"),
            ("/metadata/proof_event", Value::Null, "no proof_event"),
            (
                "/steps/0/status",
                json!("completed"),
                "`proven` step is completed",
            ),
            (
                "/steps/0/status",
                json!("skipped"),
                "`proven` step is skipped",
            ),
        ];
        for (pointer, value, says) in cases {
            let mut left = car();
            let (parent, key) = pointer.rsplit_once('/').expect("a pointer");
            left.pointer_mut(parent).expect(parent)[key] = value;
            let why = left_the_set(&left).expect(says);
            assert!(why.contains(says), "{why}");
        }
        let mut proven = car();
        proven["status"] = json!("closed");
        proven["metadata"]["outcome"] = json!("merged");
        assert!(left_the_set(&proven).expect("it closed").contains("merged"));
        // What passes by itself is not a leaving.
        for status in ["pending", "active"] {
            let mut held = car();
            held["steps"][0]["status"] = json!(status);
            assert_eq!(left_the_set(&held), None, "{status}");
        }
    }

    #[test]
    fn only_a_packet_nobody_claimed_is_ended_and_on_the_holder_it_was_read_with() {
        let packet = |status: &str, holder: Value| json!({ "steps": [{ "spec_slug": STEP, "status": status, "assignee_id": holder }] });
        for status in ["pending", "active", "completed", "skipped"] {
            assert_eq!(unheld(&packet(status, Value::Null)), None, "{status}");
        }
        assert_eq!(unheld(&json!({ "steps": [] })), None);
        for holder in [Value::Null, json!("agent-nominated")] {
            let packet = packet("ready", holder.clone());
            let op = uuid::Uuid::from_u128(1);
            let sent = ending(unheld(&packet).expect("ready"), "refused", "why", op);
            assert_eq!(
                sent,
                json!({
                    "operation_id": op,
                    "expected": { "status": "ready", "assignee_id": holder },
                    "evidence": { "outcome": "refused", "findings": "why" },
                })
            );
        }
    }

    #[test]
    fn only_the_doors_own_answers_say_what_happened() {
        let said = |outcome: &str| json!({ "outcome": outcome });
        assert_eq!(answer(200, &said("completed")), Some(Ending::Ended));
        assert_eq!(answer(200, &said("replayed")), Some(Ending::Ended));
        assert_eq!(
            answer(409, &said("precondition_failed")),
            Some(Ending::Taken)
        );
        assert_eq!(answer(409, &said("terminal_conflict")), Some(Ending::Taken));
        for (status, body) in [
            (200, json!({})),
            (409, json!({ "error": "another refusal" })),
            (409, said("unsupported_capability")),
            (500, said("completed")),
            (404, Value::Null),
        ] {
            assert_eq!(answer(status, &body), None, "{status} {body}");
        }
    }
}
