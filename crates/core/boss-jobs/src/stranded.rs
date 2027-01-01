//! THE ONE DEFINITION of "a green gate-run that never became a car".
//!
//! Three readers ask this question and each used to answer it with its
//! own copy of the marker list: the yard read-model
//! ([`crate::yard::stranded_greens`] / `held_greens`), the CLI census
//! (`boss packet census`, which `boss orient` renders), and the
//! conductor's stranded-green ALARM, which files a backlog-item an
//! operator must triage. The copies drifted exactly the way CLAUDE.md
//! §9a says they do: on 2026-09-08 the yard learned to exclude a
//! re-railed or held green (car 3c1f843f) and the alarm did not, so
//! four false "STRANDED GREEN" packets sat in the queue on 2026-09-09
//! for branches that had landed, been re-railed, or were deliberately
//! held (backlog e60398dc). The rule now lives HERE, once; the readers
//! differ only in how they hand this module a gate-run's metadata.
//!
//! WHAT THE MARKERS MEAN — every one of them is a fact only an operator
//! or another actor can know, so each arrives as an annotation on the
//! gate-run packet rather than as a derivation here:
//!
//! - `superseded` — the green is dead: the branch was deleted, or the
//!   same change landed by another branch (754b01b5).
//! - `superseded_by` — the same fact, naming the successor branch or
//!   packet: the word the retire door (`car_retire::SUPERSEDED_BY`)
//!   writes, and so the one an operator reaches for (6cd1c369).
//! - `hold` — the green is deliberately waiting: gated on purpose
//!   without a park, e.g. a car that must land at a David-timed
//!   restart. A brake deliberately on is not an alarm. Beside a park
//!   intent it is the CAR's brake instead (auto-park writes it onto the
//!   car's review step, 486dde37), so it silences nothing here.
//! - `rerailed_to` — spent: `boss rerail --finish` moved the car onto
//!   another branch, and without this stamp the ORIGINAL branch read as
//!   stranded forever (69daaba2).
//! - `park_skipped` — the auto-park handler DECIDED not to file a car
//!   (the branch had already landed, or its car was already aboard a
//!   train). A recorded decision is the opposite of a strand: the
//!   handler ran, looked, and declined.
//! - `measurement_only` — the immutable submission declares a gate
//!   for evidence alone, with no delivery links (68c9d3b7). Legacy hold
//!   prose cannot make this declaration.
//!
//! `park_summary` is not a marker but an INTENT: its presence means the
//! gate carried `--park-*` flags, so `jobs.auto-park` owed this green a
//! car. Measured 2026-09-09 over the 12 most recent green-with-intent
//! gate-runs on the system of record: 11 had their car filed 0.6
//! SECONDS after the verdict. So an intent-carrying green with no car
//! and no `park_skipped` is not "waiting" — it is the handler having
//! failed, and the alarm says so rather than waiting out a threshold
//! built for the manual case.

use serde_json::Value;

/// A green gate-run no car claims, once the markers have spoken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnparkedGreen {
    /// The branch the gate-run gated.
    pub branch: String,
    /// `Some(reason)` when an operator deliberately held it — a held
    /// green lists apart from a stranded one and never alarms.
    pub hold: Option<String>,
    /// Did this gate carry a `--park-*` intent? True means
    /// `jobs.auto-park` owed it a car.
    pub park_intent: bool,
}

impl UnparkedGreen {
    /// A green nobody held: gated on purpose and then forgotten.
    pub fn is_stranded(&self) -> bool {
        self.hold.is_none()
    }
}

/// The verdict value that counts as a pass. The runner writes exactly
/// one verdict onto the `record-verdict` step.
pub const VERDICT_GREEN: &str = "green";

/// Version 1 of this source field holds a nonblank, bounded reason for
/// running a gate whose evidence has no car to deliver.
pub const MEASUREMENT_ONLY: &str = "measurement_only";
const MEASUREMENT_REASON_LIMIT: usize = 512;

fn measurement_reason_fits(reason: &str) -> bool {
    reason.len() <= MEASUREMENT_REASON_LIMIT && !reason.trim().is_empty()
}

/// The declaration [`unparked_green`] reads, written for `reason`. What the
/// reader would not believe is refused here, before it is written.
pub fn measurement_declaration(reason: &str) -> Result<Value, String> {
    if !measurement_reason_fits(reason) {
        return Err(format!(
            "the reason must say why, in {MEASUREMENT_REASON_LIMIT} bytes or fewer (this one is {})",
            reason.len()
        ));
    }
    Ok(serde_json::json!({ "version": 1, "reason": reason }))
}

/// Metadata keys that make a gate-run SPENT — no longer a candidate to
/// become a car, whatever its verdict says. `superseded_by` is the
/// retire door's own key, reused rather than respelled, so the marker
/// and the word operators write cannot drift (backlog 6cd1c369).
const SPENT_MARKERS: [&str; 4] = [
    "superseded",
    crate::car_retire::SUPERSEDED_BY,
    "rerailed_to",
    "park_skipped",
];

/// Read a stored marker. Missing, `null`, `false` and blank strings clear
/// it. A non-blank string gives the reason. Other values keep the marker
/// set with a generic reason, including structured values refused by the
/// ordinary hold write guard.
///
/// Public because the shape is not local to gate-runs. The station
/// predicate language's `StepMatch::metadata_unmarked` — how the
/// loading-dock row says "a held car is not boardable" — calls this
/// rather than carrying its own rule, and so does the conductor's
/// `parked_ready`. The trap that makes the reuse load-bearing: a
/// RELEASED hold is written `hold: false`, so any rule built on "the
/// key is missing or null" reads a released car as held forever.
pub fn marked(md: &Value, key: &str) -> Option<String> {
    md.get(key).and_then(marked_value)
}

/// The same read judgment for a borrowed marker value.
pub fn marked_value(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Null | Value::Bool(false) | Value::String(_) => None,
        Value::Bool(true) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            Some("no reason recorded".to_string())
        }
    }
}

/// Why this gate-run is spent, if it is — the marker's name, for a
/// message that says what silenced it rather than silently skipping.
pub fn spent_reason(gate_run_metadata: &Value) -> Option<&'static str> {
    SPENT_MARKERS
        .into_iter()
        .find(|k| marked(gate_run_metadata, k).is_some())
}

/// The operator's hold reason, if the gate-run carries one. `true` with
/// no text reads "no reason recorded" — the same words the web approach
/// lens uses.
/// This reads a gate-run envelope. A car review step has no such envelope:
/// read its raw hold with [`marked`] instead.
pub fn hold_reason(gate_run_metadata: &Value) -> Option<String> {
    marked(
        crate::gate_reservation::source_metadata(gate_run_metadata).ok()?,
        "hold",
    )
}

/// Did this gate carry a `--park-*` park intent (so `jobs.auto-park`
/// owed it a car)? `park_summary` is the flag the handler itself keys
/// on: no summary, no auto-park.
pub fn park_intent(gate_run_metadata: &Value) -> bool {
    let Ok(source) = crate::gate_reservation::source_metadata(gate_run_metadata) else {
        return false;
    };
    source
        .get("park_summary")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Did any of these step metadata objects record a green verdict?
/// Callers hand in `&Step.metadata` (typed readers) or
/// `step["metadata"]` (JSON readers) — the only shape difference left
/// between them.
pub fn any_green<'a>(step_metadata: impl IntoIterator<Item = &'a Value>) -> bool {
    step_metadata
        .into_iter()
        .any(|m| m.get("verdict").and_then(Value::as_str) == Some(VERDICT_GREEN))
}

/// THE definition. `None` when the gate-run is spent (superseded,
/// re-railed, or skipped by auto-park with a reason), recorded no green
/// verdict, names no branch, or a car already claims its branch.
/// Otherwise the branch, its hold reason if any, and whether a park
/// intent was stamped.
///
/// `claimed` answers "does a car already carry this branch?" — the
/// callers hold that set in different containers and read it off
/// `metadata.branch`, never the car's subject (a re-railed car's
/// subject is the branch it was FILED under, not the one it carries).
/// A gate-run the conductor filed for a TRAIN BRANCH (design 128b5496):
/// `metadata.train_gate` is true and `metadata.train` names the train.
/// Its verdict is the train's to read; no car was ever going to park
/// from it, so it is not an unparked green in any sense — not stranded,
/// not held. Until 2026-09-14 it carried only a `hold`, which kept it
/// out of the stranded list and put it INTO the yard's held lane, where
/// four `train/…` branches then stood as if they were parked cars.
pub fn is_train_gate(gate_run_metadata: &Value) -> bool {
    crate::gate_reservation::source_metadata(gate_run_metadata)
        .ok()
        .and_then(|source| source.get("train_gate"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// `source` has already passed the immutable submission view. A raw
/// legacy marker, a conflicting copy, or any delivery link keeps the
/// ordinary classification. An explicitly unclaimed measurement may
/// still have a hold reason preserving the original receipt.
fn declared_measurement(metadata: &Value, source: &Value) -> bool {
    use crate::gate_reservation::SUBMISSION;

    let Some(submission) = metadata.get(SUBMISSION) else {
        return false;
    };
    let head = source
        .get("sha")
        .and_then(Value::as_str)
        .filter(|head| head.len() == 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if head.is_none() || head != submission.pointer("/intent/head").and_then(Value::as_str) {
        return false;
    }
    let declaration = source.get(MEASUREMENT_ONLY);
    if metadata
        .get(MEASUREMENT_ONLY)
        .is_some_and(|copy| Some(copy) != declaration)
    {
        return false;
    }
    let Some(declaration) = declaration.and_then(Value::as_object) else {
        return false;
    };
    let has_delivery_link = |fields: &Value| {
        fields.as_object().is_none_or(|fields| {
            fields.keys().any(|key| {
                matches!(key.as_str(), "agent_run" | crate::fulfils::KEY)
                    || key.starts_with("park_")
            })
        })
    };
    declaration.len() == 2
        && declaration.get("version").and_then(Value::as_u64) == Some(1)
        && declaration
            .get("reason")
            .and_then(Value::as_str)
            .is_some_and(measurement_reason_fits)
        && !has_delivery_link(source)
        && !has_delivery_link(metadata)
}

/// What a gate-run was launched for, as its own record says it: the frozen
/// submission's word, held against the annotation beside it, which anyone
/// may change afterwards.
///
/// TWO QUESTIONS ARE ASKED OF IT, and neither is the other's negation
/// (review ef4e3a03 F1). The YARD asks [`is_measurement`] and shows every
/// run that is not provably one. A reader that would carry a green onto a
/// car, a release or a train asks [`delivery`], and takes only a run that
/// provably gated the change. So an unclear run is drawn by the first and
/// refused, by name, by the second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// Nothing on the record declares a measurement. Every gate-run filed
    /// before the declaration existed reads so.
    Delivery,
    /// Submitted as a measurement. It tested a head for a reading, so
    /// whatever it says is no word on the branch's change: it neither
    /// stands as that change's latest gate nor waits for anything itself
    /// (review c12eba33 F1 and F2).
    Measurement,
    /// The record says two things, or cannot be read: why.
    Unclear(String),
}

/// THE one reading of a gate-run's [`Purpose`].
pub fn purpose(gate_run_metadata: &Value) -> Purpose {
    let source = match crate::gate_reservation::source_metadata(gate_run_metadata) {
        Ok(source) => source,
        Err(why) => return Purpose::Unclear(format!("its submission cannot be read: {why}")),
    };
    if declared_measurement(gate_run_metadata, source) {
        return Purpose::Measurement;
    }
    let declares = |fields: &Value| fields.get(MEASUREMENT_ONLY).is_some_and(|d| !d.is_null());
    let submitted = gate_run_metadata
        .get(crate::gate_reservation::SUBMISSION)
        .is_some();
    if submitted && declares(source) {
        Purpose::Unclear(
            "its submission declares a measurement, malformed or contradicted by the rest of its \
             record"
                .to_string(),
        )
    } else if declares(gate_run_metadata) {
        Purpose::Unclear("it is marked a measurement, and no submission of it says so".to_string())
    } else {
        Purpose::Delivery
    }
}

/// The yard's question: is this gate-run provably a measurement?
pub fn is_measurement(gate_run_metadata: &Value) -> bool {
    purpose(gate_run_metadata) == Purpose::Measurement
}

/// A delivery reader's question: may this gate-run's verdict stand for the
/// branch's change? `Err` says why not, for a refusal that names the run.
pub fn delivery(gate_run_metadata: &Value) -> Result<(), String> {
    match purpose(gate_run_metadata) {
        Purpose::Delivery => Ok(()),
        Purpose::Measurement => Err("it is a measurement, never the change's gate".to_string()),
        Purpose::Unclear(why) => Err(format!(
            "whether it gated the change or only took a reading is unclear: {why} (backlog \
             68c9d3b7). Gate the branch again for one that says"
        )),
    }
}

pub fn unparked_green<'a>(
    gate_run_metadata: &Value,
    step_metadata: impl IntoIterator<Item = &'a Value>,
    claimed: impl Fn(&str) -> bool,
) -> Option<UnparkedGreen> {
    // Main's full gate (backlog 77596188) is no car's either: its red
    // files its own item and nothing parks from its green.
    if is_train_gate(gate_run_metadata) || crate::full_gate_on_main::is_main_gate(gate_run_metadata)
    {
        return None;
    }
    if spent_reason(gate_run_metadata).is_some() {
        return None;
    }
    if !any_green(step_metadata) {
        return None;
    }
    let source = crate::gate_reservation::source_metadata(gate_run_metadata).ok()?;
    let branch = source
        .get("branch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|b| !b.is_empty())?;
    if claimed(branch) || declared_measurement(gate_run_metadata, source) {
        return None;
    }
    // A hold BESIDE park intent is the CAR's hold: `jobs.auto-park`
    // writes it onto the car's review step (backlog 486dde37). So when
    // that car is missing, the hold explains nothing — the handler owed
    // a car and did not file one — and it must not make every reader
    // list a failed park as deliberately waiting.
    let intent = park_intent(source);
    Some(UnparkedGreen {
        branch: branch.to_string(),
        hold: hold_reason(source).filter(|_| !intent),
        park_intent: intent,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn marker_shapes_preserve_holds_without_exposing_unstructured_values() {
        assert_eq!(marked(&json!({}), "hold"), None);
        for (value, expected) in [
            (Value::Null, None),
            (json!(false), None),
            (json!(""), None),
            (json!(" \t\n"), None),
            (json!("  waiting for review  "), Some("waiting for review")),
            (json!(true), Some("no reason recorded")),
            (json!(0), Some("no reason recorded")),
            (json!(-1.5), Some("no reason recorded")),
            (json!({}), Some("no reason recorded")),
            (json!({"detail": "internal"}), Some("no reason recorded")),
            (json!([]), Some("no reason recorded")),
            (json!(["internal"]), Some("no reason recorded")),
        ] {
            assert_eq!(marked(&json!({"hold": value}), "hold").as_deref(), expected);
        }
    }

    fn green() -> Vec<Value> {
        vec![json!({"verdict": "green"})]
    }

    fn call(md: &Value, steps: &[Value], cars: &[&str]) -> Option<UnparkedGreen> {
        unparked_green(md, steps.iter(), |b| cars.contains(&b))
    }

    /// A gate-run's metadata as an accepted submission leaves it.
    pub(crate) fn resident_green(mut source: Value) -> Value {
        let packet = "46f52d8d-bccf-426c-b91c-81844c63a3cf";
        let head = "27c40331b9d6af5eced6c2d1a024cb4665d63b08";
        source["sha"] = json!(head);
        let envelope = json!({
            "contract_version": 1,
            "command": "60661079-6a12-42d9-aad9-9d79266ee82e",
            "submitted_by": "agent-builder",
            "supervisor": "automation:gate-supervisor",
            "intent": {
                "contract_version": 1,
                "packet": packet,
                "namespace": "fixture",
                "name": "gate-fixture",
                "head": head,
                "mode": "auto",
                "file_id": packet,
                "sha256": "def",
                "size_bytes": 100
            },
            "source": source
        });
        json!({
            "branch": source["branch"],
            "sha": head,
            "gate_submission": envelope,
            "_immutable_metadata": {"gate_submission": envelope}
        })
    }

    #[test]
    fn a_declared_measurement_green_has_no_car_to_wait_for() {
        let reason = "Measure the fixture wall time";
        let purpose = json!({"version": 1, "reason": reason});
        let held = resident_green(json!({
            "branch": "exp/check-timing",
            "hold": "Keep the original timing receipt",
            "measurement_only": purpose,
        }));
        assert!(call(&held, &green(), &[]).is_none());
        let bare = resident_green(json!({
            "branch": "exp/check-timing",
            "measurement_only": purpose,
        }));
        assert!(call(&bare, &green(), &[]).is_none());
        assert_eq!(super::purpose(&bare), Purpose::Measurement);
        assert!(delivery(&bare).unwrap_err().contains("measurement"));
    }

    /// The writer's own words are the reader's, and what the reader would
    /// not believe is refused when it is written.
    #[test]
    fn the_declaration_written_is_the_one_read() {
        let limit = "a".repeat(512);
        for reason in ["Measure the fixture wall time", limit.as_str()] {
            let md = resident_green(json!({
                "branch": "exp/check-timing",
                "measurement_only": measurement_declaration(reason).unwrap(),
            }));
            assert!(call(&md, &green(), &[]).is_none(), "{reason}");
        }
        assert!(measurement_declaration(" \t").is_err());
        assert!(measurement_declaration(&"a".repeat(513)).is_err());
    }

    /// A record that never mentions a measurement is an ordinary gate of
    /// its change, submitted or filed before submissions and declarations
    /// existed, and a cleared annotation mentions none.
    #[test]
    fn a_gate_that_declares_nothing_gates_its_change() {
        let mut cleared = resident_green(json!({"branch": "fix/a"}));
        cleared[MEASUREMENT_ONLY] = Value::Null;
        for md in [
            json!({"branch": "fix/a", "sha": "abc"}),
            json!({"branch": "fix/a", "hold": "Measurement only, do not park"}),
            resident_green(json!({"branch": "fix/a", "park_summary": "The car is owed"})),
            cleared,
        ] {
            assert_eq!(purpose(&md), Purpose::Delivery, "{md}");
            assert_eq!(delivery(&md), Ok(()));
        }
    }

    /// Beside a delivery reader's answer: every lookalike the yard keeps in
    /// sight is refused as the change's gate (review ef4e3a03 F1).
    #[test]
    fn a_measurement_lookalike_does_not_hide_delivery_work() {
        let call = |md: &Value, steps: &[Value], cars: &[&str]| {
            assert!(matches!(purpose(md), Purpose::Unclear(_)), "{md}");
            assert!(delivery(md).unwrap_err().contains("unclear"), "{md}");
            call(md, steps, cars)
        };
        let purpose = json!({"version": 1, "reason": "Measure the fixture wall time"});
        let legacy = json!({
            "branch": "exp/check-timing",
            "hold": "Measurement only, do not park",
            "measurement_only": purpose,
        });
        assert!(call(&legacy, &green(), &[]).unwrap().hold.is_some());

        let mut raw_marker = resident_green(json!({"branch": "fix/a"}));
        raw_marker["measurement_only"] = purpose.clone();
        assert!(call(&raw_marker, &green(), &[]).unwrap().is_stranded());

        let park = resident_green(json!({
            "branch": "fix/held-car",
            "hold": "Wait for the trust-boundary review",
            "park_summary": "The car is owed",
            "measurement_only": purpose,
        }));
        let missing_car = call(&park, &green(), &[]).unwrap();
        assert!(missing_car.park_intent && missing_car.is_stranded());

        let mut conflicting_park = resident_green(json!({
            "branch": "fix/held-car",
            "measurement_only": purpose,
        }));
        conflicting_park["fulfils"] = json!({"job": "the-car"});
        assert!(
            call(&conflicting_park, &green(), &[])
                .unwrap()
                .is_stranded()
        );

        let mut changed_header = resident_green(json!({
            "branch": "fix/a",
            "measurement_only": purpose,
        }));
        changed_header["measurement_only"] = json!({"version": 0, "reason": "different"});
        assert!(call(&changed_header, &green(), &[]).unwrap().is_stranded());

        let mut mismatched_head = resident_green(json!({
            "branch": "fix/a",
            "measurement_only": purpose,
        }));
        mismatched_head["gate_submission"]["intent"]["head"] = json!("another head");
        mismatched_head["_immutable_metadata"]["gate_submission"] =
            mismatched_head["gate_submission"].clone();
        assert!(call(&mismatched_head, &green(), &[]).unwrap().is_stranded());

        for malformed in [
            json!(true),
            json!({"version": 2, "reason": "Unknown version"}),
            json!({"version": 1, "reason": "  "}),
            json!({"version": 1, "reason": "a".repeat(513)}),
            json!({"version": 1, "reason": "Signed?", "by": "untrusted"}),
        ] {
            let md = resident_green(json!({
                "branch": "fix/a",
                "measurement_only": malformed,
            }));
            assert!(call(&md, &green(), &[]).unwrap().is_stranded());
        }
    }

    /// The base case: a green gate-run whose branch no car carries is
    /// an unparked green, and with no hold it is STRANDED.
    /// A train's own gate-run (128b5496) is neither stranded nor held —
    /// with or without the hold the conductor stamps on it. Four
    /// `train/…` branches stood in the yard's HELD lane on 2026-09-14
    /// for want of this.
    #[test]
    fn a_train_gate_is_no_cars_green_at_all() {
        let held = json!({"branch": "train/20260913-0457", "train_gate": true, "train": "f8ffeaf6",
                          "hold": "train gate for PR train 2026-09-13 04:57"});
        assert!(call(&held, &green(), &[]).is_none());
        let bare = json!({"branch": "train/20260913-0457", "train_gate": true});
        assert!(call(&bare, &green(), &[]).is_none());
        assert!(is_train_gate(&bare) && !is_train_gate(&json!({"branch": "feat/x"})));
    }

    /// Main's full gate (backlog 77596188) is no car's green either: it
    /// has no branch a car could carry, and a green with no car on
    /// `main` filed a STRANDED GREEN item every pass until this.
    #[test]
    fn a_main_gate_is_no_cars_green_at_all() {
        let main = json!({"branch": "main", "sha": "abc", "main_gate": true});
        assert!(call(&main, &green(), &[]).is_none());
    }

    #[test]
    fn a_green_with_no_car_is_stranded() {
        let got = call(&json!({"branch": "fix/a"}), &green(), &[]).expect("unparked");
        assert_eq!(got.branch, "fix/a");
        assert!(got.is_stranded());
        assert!(!got.park_intent);
    }

    /// A car carrying the branch answers the question: nothing to
    /// rescue.
    #[test]
    fn a_claimed_branch_is_not_unparked() {
        assert!(call(&json!({"branch": "fix/a"}), &green(), &["fix/a"]).is_none());
    }

    /// No green verdict, no claim — an open or red gate-run is not a
    /// strand.
    #[test]
    fn a_run_with_no_green_verdict_is_not_unparked() {
        let red = [json!({"verdict": "failed"})];
        assert!(call(&json!({"branch": "fix/a"}), &red, &[]).is_none());
        assert!(call(&json!({"branch": "fix/a"}), &[], &[]).is_none());
    }

    /// The three markers that make a green SPENT, each in the shape an
    /// operator actually writes. This is the drift that filed four
    /// false alarms on 2026-09-09 (e60398dc).
    #[test]
    fn a_spent_green_is_not_unparked() {
        for md in [
            json!({"branch": "fix/a", "superseded": true}),
            json!({"branch": "fix/a", "superseded": "landed via another branch"}),
            json!({"branch": "fix/a", "rerailed_to": "fix/a-rerail"}),
            json!({"branch": "fix/a", "park_skipped": "landed"}),
        ] {
            assert!(call(&md, &green(), &[]).is_none(), "{md} should be spent");
            assert!(spent_reason(&md).is_some());
        }
    }

    /// `superseded_by` names the SUCCESSOR, and an operator reaches for
    /// it because it is the codebase's own word for the fact
    /// (`car_retire::SUPERSEDED_BY`). On 2026-09-26 gate-run b0b2341a
    /// carried `superseded_by = "<branch>-rw"` (its rework had landed in
    /// train #685) and still rendered under HELD GREENS, because only
    /// `superseded` was read (backlog 6cd1c369). A held green is not
    /// exempt: spent wins over held.
    #[test]
    fn a_green_superseded_by_a_successor_is_not_unparked() {
        for md in [
            json!({"branch": "fix/a", "superseded_by": "fix/a-rw"}),
            json!({"branch": "fix/a", "superseded_by": "fix/a-rw",
                   "hold": "SUPERSEDED — do not release"}),
        ] {
            assert!(call(&md, &green(), &[]).is_none(), "{md} should be spent");
            assert_eq!(spent_reason(&md), Some(crate::car_retire::SUPERSEDED_BY));
        }
        let blank = json!({"branch": "fix/a", "superseded_by": ""});
        assert!(
            call(&blank, &green(), &[]).is_some(),
            "a blank successor is no marker"
        );
    }

    /// A blank or false marker is NO marker — the empty string a
    /// metadata merge leaves behind must not silence a real strand.
    #[test]
    fn a_blank_marker_is_no_marker() {
        for md in [
            json!({"branch": "fix/a", "superseded": false}),
            json!({"branch": "fix/a", "superseded": null}),
            json!({"branch": "fix/a", "rerailed_to": "  "}),
            json!({"branch": "fix/a", "park_skipped": ""}),
        ] {
            assert!(spent_reason(&md).is_none(), "{md} carries no marker");
            assert!(call(&md, &green(), &[]).is_some(), "{md} is still stranded");
        }
    }

    /// A HELD green is unparked but never stranded, and it carries the
    /// operator's reason. `true` with no text still holds.
    #[test]
    fn a_held_green_is_unparked_but_not_stranded() {
        let md = json!({"branch": "fix/a", "hold": "waiting for a timed restart"});
        let got = call(&md, &green(), &[]).expect("unparked");
        assert!(!got.is_stranded());
        assert_eq!(got.hold.as_deref(), Some("waiting for a timed restart"));

        let bare = json!({"branch": "fix/a", "hold": true});
        let got = call(&bare, &green(), &[]).expect("unparked");
        assert_eq!(got.hold.as_deref(), Some("no reason recorded"));
    }

    /// A hold BESIDE park intent is the car's hold, not the green's
    /// (backlog 486dde37): `jobs.auto-park` carries it onto the car's
    /// review step. So a held green with park intent and NO car is the
    /// handler having failed — stranded, and it must alarm like any
    /// other intent-carrying green, not list as deliberately waiting.
    #[test]
    fn a_hold_beside_park_intent_does_not_silence_a_missing_car() {
        let md = json!({"branch": "fix/a", "hold": "trust-boundary review",
                        "park_summary": "does the thing"});
        let got = call(&md, &green(), &[]).expect("unparked");
        assert!(got.park_intent);
        assert!(got.is_stranded(), "{got:?}");
        assert_eq!(got.hold, None, "no reader may list it as held");
        // With its car filed, it is not unparked at all.
        assert!(call(&md, &green(), &["fix/a"]).is_none());
    }

    /// The park intent rides through, so a reader can tell "the handler
    /// owed this a car" from "a human gated by hand".
    #[test]
    fn a_park_intent_rides_through() {
        let md = json!({"branch": "fix/a", "park_summary": "does the thing"});
        assert!(call(&md, &green(), &[]).expect("unparked").park_intent);
        let blank = json!({"branch": "fix/a", "park_summary": ""});
        assert!(!call(&blank, &green(), &[]).expect("unparked").park_intent);
    }

    /// A gate-run with no branch names nothing an operator could
    /// rescue.
    #[test]
    fn a_run_with_no_branch_is_not_unparked() {
        assert!(call(&json!({}), &green(), &[]).is_none());
        assert!(call(&json!({"branch": ""}), &green(), &[]).is_none());
    }
}
