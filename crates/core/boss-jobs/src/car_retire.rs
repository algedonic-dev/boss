//! The writes that RETIRE a car whose work another car carries — the
//! pure half of `boss car retire` (backlog 87f1c86a).
//!
//! WHY. On 2026-09-24 four parked cars were twins of work that had
//! already landed: car D's commit rode inside car E, the two device-shop
//! cars inside the refurb car (all on train #634), and an old car G was
//! replaced by its rebuild. Nothing could close them. `boss car` had
//! only `open` and `waits-on`; `boss merged` answered UNKNOWN (main
//! matched 2/7, 29/33 and 73/75 of their files, because a train
//! squashes and a replay resolves conflicts); `boss rerail` refuses a
//! vanished branch. So they were held by hand to stop the conductor
//! leaving them behind every train, and the dock read HELD 4 and the
//! garage stayed amber — red that lingers and trains its readers to
//! ignore it.
//!
//! TWO RETIREMENTS, TWO TERMINALS, BOTH THROUGH THE DESIGNED PATH.
//!
//! - CARRIED — the car's commits landed inside another car. Its
//!   terminal is `landed-twin` (ship-a-change), whose two required
//!   fields — `carried_by` and `evidence` — are written onto the step
//!   BEFORE the marker readies it, so the terminal cannot be reached
//!   without the proof. What counts as proof is the CLI's to decide
//!   (git lives there); this module only refuses to write a blank one.
//! - SUPERSEDED — the car was replaced by another car for the same
//!   item, and its own work never landed. That is the `abandoned`
//!   terminal, which has said exactly that since the protocol began; it
//!   gains a named successor rather than a new outcome.
//! - REJECTED — a review judged the car's approach `changes` and a
//!   recorded decision withdrew it; no car carries its work. The same
//!   `abandoned` terminal, naming the review and the decision instead of
//!   a successor (backlog 058719b6). Refused on a landed car, as is every
//!   road into `abandoned`: its work is on main.
//!
//! Each is the same four writes, in the one order
//! [`RetireWrites::in_order`] gives them — walked by the CLI, by the
//! dispatcher's `jobs.retire_folded_cars` and by the HTTP test in
//! `tests/ship_a_change_landed_twin.rs`, which drives it against the real
//! router: the evidence onto the outcome step through the
//! merge door (it is still pending, so the door takes it), the hold off
//! the review step (it is still open), the marker onto the job (the
//! metadata write re-evaluates, so the outcome goes ready), then the
//! outcome's status. The hold comes off BEFORE the marker because the
//! marker can close the car — the dispatcher completes a ready outcome
//! on its own — and a closed car's review step is frozen, so a hold
//! released afterwards would be refused and ride the record forever.

use serde_json::{Value, json};

use crate::car::{BUILD, BUILD_SLUG, REVIEW, REVIEW_SLUG, StepWrite, find_step, is_open};
use crate::car_fold::FoldWrites;

/// The `landed-twin` outcome's slug and title — the terminal a carried
/// car closes through.
pub const LANDED_TWIN_SLUG: &str = "landed-twin";
pub const LANDED_TWIN: &str = "Retired — its commits landed inside another car";
/// The job-metadata marker its `ready_when` waits on.
pub const LANDED_TWIN_MARKER: &str = "landed_twin";

/// The `abandoned` outcome — the terminal a superseded car closes
/// through, and its marker.
pub const ABANDONED_SLUG: &str = "abandoned";
pub const ABANDONED: &str = "Abandoned";
pub const ABANDONED_MARKER: &str = "abandoned";

/// The carrier, on the `landed-twin` step (a required field) and on
/// the job, where the yard and a later reader find it without opening
/// the step.
pub const CARRIED_BY: &str = "carried_by";
/// The successor, on the `abandoned` step and on the job.
pub const SUPERSEDED_BY: &str = "superseded_by";
/// The review run whose `changes` verdict rejected the car's approach, on
/// the `abandoned` step and on the job (backlog 058719b6).
pub const REJECTED_BY_REVIEW: &str = "rejected_by_review";
/// The packet that records the decision to withdraw a rejected car, beside
/// [`REJECTED_BY_REVIEW`].
pub const ABANDON_DECISION: &str = "abandon_decision";
/// Who answered that decision: the actor that completed its approval's
/// `decide` step, read off the record, never typed (review 4cfc2534 F1).
pub const ABANDON_DECIDED_BY: &str = "abandon_decided_by";
/// The head the rejecting review judged, which is the head the car's
/// review hold reads at the write (review 4cfc2534 F2).
pub const REJECTED_AT_HEAD: &str = "rejected_at_head";
/// Why it was withdrawn, as the operator gave it — on the job, so the
/// item note can be rebuilt from the recorded abandonment alone (review
/// 4cfc2534 F3).
pub const ABANDON_REASON: &str = "abandon_reason";
/// The proof, on the outcome step (a required field of `landed-twin`).
pub const EVIDENCE: &str = "evidence";
/// The same proof on the job, so the packet's own metadata says why it
/// closed without a reader having to find the step.
pub const RETIRE_EVIDENCE: &str = "retire_evidence";

/// An accepted withdrawal stays out of boarding while its terminal is
/// furnished and completed. A closed withdrawal retains the same binding.
pub fn withdrawal_recorded(car: &Value) -> bool {
    [REJECTED_BY_REVIEW, ABANDON_DECISION].iter().all(|key| {
        car["metadata"]
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
    })
}

/// How a car is being retired, and the proof — already judged by the
/// caller. `by` is what the operator named and the caller resolved: the
/// carrier's branch or merge sha, or the successor's car id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retirement {
    /// Its commits landed inside another car.
    CarriedBy { by: String, evidence: String },
    /// Another car replaced it; its own work never landed.
    SupersededBy { by: String, evidence: String },
    /// Its approach was rejected: `review` is the run whose recorded
    /// verdict on it is `changes`, `decision` the packet recording the
    /// decision to withdraw it. Its work never landed and no car carries
    /// it, so it closes through `abandoned` with no successor (backlog
    /// 058719b6: car 4efa1607 stood held at the dock on 2026-12-13, review
    /// 1e70e4e6 having found three blocking design flaws, and no door
    /// closed a car without naming a successor). `decided_by` is who
    /// answered the decision and `head` the head the review judged: the
    /// plan refuses unless the car's review hold still reads that head, and
    /// the hold lift is judged on it, so a repaired car is never abandoned
    /// on its old review (review 4cfc2534 F1, F2).
    Rejected {
        review: String,
        decision: String,
        decided_by: String,
        head: String,
        reason: String,
        evidence: String,
    },
}

impl Retirement {
    fn parts(
        &self,
    ) -> (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &str,
        &str,
    ) {
        match self {
            Self::CarriedBy { by, evidence } => (
                LANDED_TWIN_SLUG,
                LANDED_TWIN,
                LANDED_TWIN_MARKER,
                CARRIED_BY,
                by,
                evidence,
            ),
            Self::SupersededBy { by, evidence } => (
                ABANDONED_SLUG,
                ABANDONED,
                ABANDONED_MARKER,
                SUPERSEDED_BY,
                by,
                evidence,
            ),
            Self::Rejected {
                review, evidence, ..
            } => (
                ABANDONED_SLUG,
                ABANDONED,
                ABANDONED_MARKER,
                REJECTED_BY_REVIEW,
                review,
                evidence,
            ),
        }
    }

    /// The outcome step this retirement closes the car through.
    pub fn outcome_slug(&self) -> &'static str {
        self.parts().0
    }
}

/// Everything a retirement writes. [`RetireWrites::in_order`] is the order
/// it is written in.
#[derive(Debug, Clone, PartialEq)]
pub struct RetireWrites {
    /// The evidence onto the outcome step through the merge door, and the
    /// status that completes it.
    pub outcome: StepWrite,
    /// The review step's id and the merge that undoes a
    /// fold on it, when the car is folded into the carrier whose landing
    /// retires it ([`crate::car_fold`], backlog 6e6ab9ac). The release
    /// door refuses to lift a folded car's hold, so the retirement says it
    /// is ending the fold first, on the record. `None` for a car carrying
    /// no fold. JUDGED on the fold as read
    /// ([`crate::car_fold::retire_unfold`], review 8d84d014 F2): a newer
    /// fold committed since the read refuses it rather than being erased.
    pub unfold: Option<crate::car_fold::FoldWrites>,
    /// The review step whose hold comes off, when it carries
    /// one. `None` when the car is not held.
    pub held_review: Option<String>,
    /// The job-metadata merge — the marker the outcome's
    /// `ready_when` waits on, the carrier or successor, and the proof.
    pub marker: Value,
}

/// WHO sends a retirement's writes — the one input on which a person's
/// retirement and the machine's differ in what they write (backlog
/// 6e6ab9ac (c), 2026-12-12).
///
/// WHY ONE PARAMETER. `boss car retire` (with `boss car unland`, `boss
/// prove --disproved` and the conductor's arms that share its writes) and
/// `jobs.retire_folded_cars` each built the review step's hold lift and
/// its put-back by hand, after [`retire_writes`]: the CLI from the release
/// door's body and keys, the handler from
/// [`crate::car_fold::retirement_hold_lift`]. The two already differed and
/// nothing compared them (CLAUDE.md §9a). The differences that are real
/// are named here, and [`RetireWrites::hold_lift`] and
/// [`RetireWrites::put_back`] are the one place each is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retirer {
    /// A person's act through a verb. Its hold lift takes the operator's
    /// STOP off with the hold, as the release door does, and a put-back
    /// after a failed marker restores the fold it ended too, so the car
    /// reads exactly as the person found it.
    Person,
    /// The dispatcher's. Its hold lift never writes a person's brake (a
    /// car carrying one is refused before, by
    /// [`crate::car_fold::carried_home`], and a STOP landing since refuses
    /// the write) and re-arms a held-again once-mark (review 36e38740 M1);
    /// a put-back leaves the fold ended, because the unfold record is what
    /// a later pass resumes the retirement from.
    Machine,
}

/// One write of a retirement, as [`RetireWrites::in_order`] hands it to
/// whoever sends it. The sender matches on it, so a write added to the
/// plan does not compile until every sender says how it is sent and what
/// its failure means.
#[derive(Debug, Clone, PartialEq)]
pub enum RetireWrite<'a> {
    /// The proof onto the terminal ([`StepWrite::merge_path`]).
    Evidence(&'a StepWrite),
    /// The end of the fold the car was read with, JUDGED: refused, the
    /// fold changed since and nothing after it is sent.
    Unfold(FoldWrites),
    /// The hold off the review step, JUDGED: refused, the hold, a STOP or
    /// a fold changed since and nothing after it is sent.
    LiftHold(FoldWrites),
    /// The job-metadata merge that readies the terminal. It failing after
    /// the hold came off owes the car its hold back
    /// ([`RetireWrites::put_back`]).
    Marker(&'a Value),
    /// The terminal's status ([`StepWrite::status_path`]), owed only when a
    /// read taken after the marker does not show it
    /// [`RetireWrites::completed`] — the dispatcher completes a ready
    /// outcome on its own.
    Complete(&'a StepWrite),
}

impl RetireWrites {
    /// PURE: this retirement's writes in the order they are sent, each one
    /// only after the one before it landed — for the car as `read`, sent
    /// by `by`. THE ONE ORDER (backlog 6e6ab9ac (c), CLAUDE.md §9a):
    /// `boss car retire` and `jobs.retire_folded_cars` each wrote it by
    /// hand, and it is the safety of the act. The evidence goes first, so
    /// the terminal cannot be reached without it; the fold is ended before
    /// the hold it explains comes off, because the release door lifts no
    /// folded car's hold; and the hold comes off BEFORE the marker, because
    /// the marker can close the car and a closed car's review step is
    /// frozen. A write this car does not owe is left out.
    pub fn in_order(&self, read: &Value, by: Retirer) -> Vec<RetireWrite<'_>> {
        [
            Some(RetireWrite::Evidence(&self.outcome)),
            self.unfold.clone().map(RetireWrite::Unfold),
            self.hold_lift(read, by).map(RetireWrite::LiftHold),
            Some(RetireWrite::Marker(&self.marker)),
            Some(RetireWrite::Complete(&self.outcome)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// PURE: does `car` read this retirement's terminal completed? The step
    /// is the one the plan completes, by its id.
    pub fn completed(&self, car: &Value) -> bool {
        car.get("steps")
            .and_then(Value::as_array)
            .and_then(|steps| {
                steps.iter().find(|s| {
                    s.get("id").and_then(Value::as_str) == Some(self.outcome.step_id.as_str())
                })
            })
            .is_some_and(|s| status(s) == "completed")
    }

    /// PURE: `read` as this retirement's unfold leaves it
    /// ([`crate::car_fold::as_left_by`]); `read` itself for a car carrying
    /// no fold. Every write after the unfold is judged on this, never on
    /// `read` (review 9f330d3b F1).
    pub fn left(&self, read: &Value) -> Value {
        self.unfold
            .as_ref()
            .map_or_else(|| read.clone(), |u| crate::car_fold::as_left_by(read, u))
    }

    /// PURE: the judged merge that takes the hold off [`Self::held_review`], sent by `by`, or `None` when the car is not
    /// held. Judged on the release door's keys as the unfold left them and
    /// on NO fold standing, whoever sends it, so a hold, STOP or fold
    /// landing since the read keeps the car held (review 8d84d014 F2).
    pub fn hold_lift(&self, read: &Value, by: Retirer) -> Option<crate::car_fold::FoldWrites> {
        let review = self.held_review.as_deref()?;
        Some(crate::car_fold::retirement_hold_lift(
            &self.left(read),
            review,
            by,
        ))
    }

    /// PURE: the judged merge that puts back what this retirement took off
    /// the review step when a later write failed: the hold when `lift` (the
    /// [`Self::hold_lift`] it sent) landed, and, for a [`Retirer::Person`],
    /// the fold its unfold ended. `None` when there is nothing to put back.
    /// Judged on the step as the retirement left it, so a hold or fold
    /// written since stands (review 8d84d014 F2).
    pub fn put_back(
        &self,
        read: &Value,
        lift: Option<&crate::car_fold::FoldWrites>,
        by: Retirer,
    ) -> Option<crate::car_fold::FoldWrites> {
        let held =
            lift.and_then(|l| crate::car_fold::retirement_hold_put_back(&self.left(read), l));
        let unfold = self.unfold.as_ref().filter(|_| by == Retirer::Person);
        let Some(unfold) = unfold else {
            return held;
        };
        let review_md = find_step(read, REVIEW_SLUG, REVIEW)
            .and_then(|s| s.get("metadata"))
            .unwrap_or(&Value::Null);
        let mut back = held.unwrap_or_else(|| crate::car_fold::FoldWrites {
            review_step: unfold.review_step.clone(),
            body: json!({}),
            expect: serde_json::Map::new(),
        });
        if let (Value::Object(ended), Some(body)) = (&unfold.body, back.body.as_object_mut()) {
            for (key, left) in ended {
                let as_read = review_md.get(key).cloned().unwrap_or(Value::Null);
                body.insert(key.clone(), as_read);
                back.expect.insert(key.clone(), left.clone());
            }
        }
        Some(back)
    }
}

/// A marker that is present, read the way the dock reads `hold`
/// (`metadata_unmarked`): an empty string or `false` is released.
fn marked(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(_) => true,
    }
}

fn status(step: &Value) -> &str {
    step.get("status").and_then(Value::as_str).unwrap_or("?")
}

fn short(car: &Value) -> &str {
    let id = car.get("id").and_then(Value::as_str).unwrap_or("?");
    &id[..8.min(id.len())]
}

/// PURE: the writes that retire `car`, or the refusal.
///
/// Refuses a closed car (nothing to retire), a car aboard a train (it is
/// the train's to land or release — retiring it under a consist would
/// close a passenger mid-run), a landed car through `abandoned`, a blank
/// carrier, proof or (for a rejection) decision, a car whose
/// pinned protocol has no such terminal (named, with the conversion that
/// gives it one), a terminal already taken, and — for a carried car — a
/// build not yet done, because a car still building has no finished
/// commits to prove carried and the terminal waits on `build`.
pub fn retire_writes(car: &Value, r: &Retirement) -> Result<RetireWrites, String> {
    let (slug, title, marker_key, by_key, by, evidence) = r.parts();
    let id = short(car);
    if !is_open(car) {
        return Err(format!(
            "car {id} is already {} (outcome {}) — there is nothing left to retire",
            car.get("status").and_then(Value::as_str).unwrap_or("?"),
            car.pointer("/metadata/outcome")
                .and_then(Value::as_str)
                .unwrap_or("none recorded")
        ));
    }
    if let Some(train) = car
        .pointer("/metadata/train")
        .filter(|t| marked(Some(t)))
        .map(|t| t.as_str().unwrap_or("?").to_string())
    {
        return Err(format!(
            "car {id} is aboard train {} — a car in transit is the train's to land or \
             release. Retire it once the train has left it at the dock.",
            &train[..8.min(train.len())]
        ));
    }
    // `abandoned` says the car's work did not land. On a car the conductor
    // has marked merged that is false, and the aborted terminal completes
    // from any open state, so nothing downstream would stop it (backlog
    // 058719b6: the door is refused on a landed car).
    if slug == ABANDONED_SLUG && crate::car::is_landed(car) {
        return Err(format!(
            "car {id} has landed — `abandoned` would say its work never did. A landed \
             car that should not have is unlanded or reverted, not abandoned."
        ));
    }
    // A rejection's own record: the decision, who answered it, the head
    // the review judged and the reason, each required.
    let rejection = match r {
        Retirement::Rejected {
            decision,
            decided_by,
            head,
            reason,
            ..
        } => Some([
            (ABANDON_DECISION, decision.trim()),
            (ABANDON_DECIDED_BY, decided_by.trim()),
            (REJECTED_AT_HEAD, head.trim()),
            (ABANDON_REASON, reason.trim()),
        ]),
        _ => None,
    };
    let blank_rejection = rejection
        .iter()
        .flatten()
        .find(|(_, v)| v.is_empty())
        .map(|(k, _)| *k);
    if by.trim().is_empty() || evidence.trim().is_empty() || blank_rejection.is_some() {
        return Err(format!(
            "a retirement records WHO carries the work and the PROOF, and one of them is \
             blank (`{by_key}` {by:?}{}) — no evidence is not a pass",
            blank_rejection
                .map(|k| format!(", `{k}` blank"))
                .unwrap_or_default()
        ));
    }
    let Some(outcome) = find_step(car, slug, title) else {
        return Err(format!(
            "car {id} is pinned to ship-a-change v{}, which has no `{slug}` terminal. An \
             in-flight packet keeps the version it was admitted under; `boss job convert \
             {id}` moves it to the active version, and if that version has no `{slug}` \
             either, `boss workflow publish ship-a-change \
             infra/platform/workflows/ship-a-change.toml` is owed first.",
            car.get("workflow_version")
                .map(Value::to_string)
                .unwrap_or_else(|| "?".into())
        ));
    };
    if !matches!(status(outcome), "pending" | "ready") {
        return Err(format!(
            "car {id}'s `{slug}` terminal is {} — it cannot be taken again",
            status(outcome)
        ));
    }
    if slug == LANDED_TWIN_SLUG {
        let build = find_step(car, BUILD_SLUG, BUILD)
            .map(status)
            .unwrap_or("absent");
        if build != "completed" {
            return Err(format!(
                "car {id}'s build is {build} — a car still building has no finished commits \
                 to prove carried. If its work went elsewhere, it was superseded: \
                 `--superseded-by <car>`."
            ));
        }
    }
    let outcome_id = outcome
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("car {id}'s `{slug}` step has no id"))?;
    let held_review = find_step(car, REVIEW_SLUG, REVIEW)
        .filter(|s| matches!(status(s), "pending" | "ready" | "active"))
        .filter(|s| marked(s.pointer("/metadata/hold")))
        .and_then(|s| s.get("id").and_then(Value::as_str))
        .map(str::to_string);
    // A REJECTION IS BOUND TO THE HEAD ITS REVIEW JUDGED (review 4cfc2534
    // F2). A repaired car keeps its id while its head moves, and a re-gate
    // carries the review hold's `hold_sha` to the new head
    // ([`crate::car::hold_follows_head`]). So the plan refuses unless the
    // car is held and its hold reads exactly the reviewed head, and the
    // hold lift that frees it is judged on `hold` and `hold_sha` as read
    // ([`crate::car_release::release_write_expectation`]): a repair landing
    // between this read and the lift refuses the lift, and nothing after
    // it is sent.
    if let Retirement::Rejected { head, .. } = r {
        let head = head.trim();
        let held_at = find_step(car, REVIEW_SLUG, REVIEW)
            .filter(|_| held_review.is_some())
            .and_then(|s| s.pointer(&format!("/metadata/{}", crate::car::HOLD_SHA)))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if held_at.is_empty() {
            return Err(format!(
                "car {id}'s review step holds no hold bound to a head — a rejection frees a \
                 car its review holds at the head it judged, and the hold's head is what the \
                 write is judged on"
            ));
        }
        if held_at != head {
            return Err(format!(
                "car {id}'s review hold reads head {}, and the review judged {} — the car has \
                 moved since that review, so it is no rejection of the car as it stands",
                &held_at[..8.min(held_at.len())],
                &head[..8.min(head.len())]
            ));
        }
    }
    let by = by.trim();
    let evidence = evidence.trim();
    let mut step_md = json!({ (by_key): by, (EVIDENCE): evidence });
    let mut marker = json!({
        (marker_key): "true",
        (by_key): by,
        (RETIRE_EVIDENCE): evidence,
    });
    // A rejection names the decision, who answered it, the head and the
    // reason beside the review, on the terminal and on the job alike.
    for (k, v) in rejection.iter().flatten() {
        step_md[*k] = json!(v);
        marker[*k] = json!(v);
    }
    Ok(RetireWrites {
        outcome: StepWrite {
            step_id: outcome_id.to_string(),
            title,
            metadata: step_md,
            status_body: json!({"status": "completed"}),
        },
        unfold: crate::car_fold::retire_unfold(car, slug),
        held_review,
        marker,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A parked, HELD car on a protocol version that carries the
    /// `landed-twin` terminal — the shape of the four cars on
    /// 2026-09-24 once converted.
    fn held_car() -> Value {
        json!({
            "id": "64a4b9ea-0000-0000-0000-000000000000",
            "status": "open",
            "workflow_version": 2,
            "metadata": {"branch": "feat/a-region-owns-its-page-2-rerail"},
            "steps": [
                {"id": "s-build", "spec_slug": "build", "title": BUILD, "status": "completed"},
                {"id": "s-review", "spec_slug": "review", "title": REVIEW, "status": "ready",
                 "metadata": {"hold": "Duplicate: its commits ride inside a newer green car"}},
                {"id": "s-abandoned", "spec_slug": "abandoned", "title": ABANDONED,
                 "status": "pending"},
                {"id": "s-twin", "spec_slug": LANDED_TWIN_SLUG, "title": LANDED_TWIN,
                 "status": "pending"},
            ],
        })
    }

    fn carried() -> Retirement {
        Retirement::CarriedBy {
            by: "feat/it-shop-floor-actors-and-a-plant-strip-2-rerail".into(),
            evidence: "1 commit carried: 697951cd ~ 2213c8f7".into(),
        }
    }

    /// THE CARRIED RETIREMENT: evidence onto `landed-twin` in the two
    /// fields it requires, the hold off the review step, and the marker
    /// its `ready_when` waits on — with the carrier and the proof on the
    /// job too.
    #[test]
    fn a_carried_car_closes_through_landed_twin_with_its_evidence() {
        let w = retire_writes(&held_car(), &carried()).unwrap();
        assert_eq!(w.outcome.step_id, "s-twin");
        assert_eq!(
            w.outcome.metadata,
            json!({
                "carried_by": "feat/it-shop-floor-actors-and-a-plant-strip-2-rerail",
                "evidence": "1 commit carried: 697951cd ~ 2213c8f7",
            })
        );
        assert_eq!(w.outcome.status_body, json!({"status": "completed"}));
        assert_eq!(w.held_review.as_deref(), Some("s-review"));
        assert_eq!(w.marker["landed_twin"], "true");
        assert_eq!(
            w.marker["carried_by"],
            "feat/it-shop-floor-actors-and-a-plant-strip-2-rerail"
        );
        assert_eq!(
            w.marker["retire_evidence"],
            "1 commit carried: 697951cd ~ 2213c8f7"
        );
    }

    /// A SUPERSEDED car is an abandoned one with a named successor — the
    /// terminal that has always meant "this car's work did not land".
    #[test]
    fn a_superseded_car_closes_through_abandoned_naming_its_successor() {
        let r = Retirement::SupersededBy {
            by: "d4439bcf-5e48-4010-856b-4a94ffa54ccc".into(),
            evidence: "same item c3105b2a".into(),
        };
        let w = retire_writes(&held_car(), &r).unwrap();
        assert_eq!(w.outcome.step_id, "s-abandoned");
        assert_eq!(
            w.outcome.metadata["superseded_by"],
            "d4439bcf-5e48-4010-856b-4a94ffa54ccc"
        );
        assert_eq!(w.marker["abandoned"], "true");
        assert!(w.marker.get("landed_twin").is_none(), "{}", w.marker);
    }

    /// `held_car()` folded into a carrier, as `boss car fold` leaves it:
    /// held, marked, its proof and claim on the review step.
    fn folded_car() -> Value {
        use crate::car_fold::{FOLD_CLAIM, FOLD_EVIDENCE, FOLD_HEADS, FOLDED_INTO};
        let mut car = held_car();
        let md = &mut car["steps"][1]["metadata"];
        md["hold"] = json!("folded into car a4d3f84e");
        md[FOLDED_INTO] = json!("a4d3f84e-0000-4000-8000-000000000000");
        md[FOLD_EVIDENCE] = json!("1 commit(s) carried by car a4d3f84e");
        md[FOLD_CLAIM] = json!("t1");
        md[FOLD_HEADS] = json!({"source": "s", "carrier": "h"});
        car
    }

    /// `c` with `w` merged onto the step it names, as the merge door does.
    fn merged(c: &Value, w: &crate::car_fold::FoldWrites) -> Value {
        crate::car_fold::as_left_by(c, w)
    }

    /// Every key `w` is judged on reads on `c`'s review step as expected
    /// (absent reads as `null`) — the compare the step merge door makes.
    fn judged_true(c: &Value, w: &crate::car_fold::FoldWrites) -> bool {
        let md = &c["steps"][1]["metadata"];
        w.expect
            .iter()
            .all(|(k, v)| md.get(k).unwrap_or(&Value::Null) == v)
    }

    /// ONE RETIRE PLAN (backlog 6e6ab9ac (c), CLAUDE.md §9a). `boss car
    /// retire` and `jobs.retire_folded_cars` each built the review step's
    /// hold lift and its put-back by hand, and the two had already
    /// drifted apart in code no test compared. Both now take them from
    /// [`RetireWrites::hold_lift`] and [`RetireWrites::put_back`], and
    /// this pins the ONLY places a person's retirement and the machine's
    /// differ: a person's lift takes the operator's STOP off with the
    /// hold, as the release door does; the machine's re-arms a held-again
    /// once-mark; and a person's put-back restores the fold too, while
    /// the machine's leaves it ended for a later pass to resume. Neither
    /// lift is easier than the other: each is judged on the release
    /// door's keys as the unfold left them and on NO fold standing.
    #[test]
    fn a_persons_retirement_and_the_machines_differ_only_where_they_say() {
        use crate::car::OPERATOR_STOP;
        use crate::car_fold::{FOLDED_INTO, UNFOLDED};
        let read = folded_car();
        let w = retire_writes(&read, &carried()).unwrap();
        let unfold = w
            .unfold
            .clone()
            .expect("a folded car's fold is ended first");
        let left = w.left(&read);
        assert_eq!(left, merged(&read, &unfold), "as its unfold leaves it");

        let person = w.hold_lift(&read, Retirer::Person).unwrap();
        let machine = w.hold_lift(&read, Retirer::Machine).unwrap();
        assert_eq!(person.review_step, "s-review");
        assert_eq!(machine.review_step, "s-review");
        assert_eq!(
            person.body,
            json!({"hold": null, (OPERATOR_STOP): null}),
            "a person's retirement takes the STOP off with the hold"
        );
        assert_eq!(machine.body, json!({"hold": null}), "never held again");
        assert_eq!(person.expect, machine.expect, "judged on the same keys");
        assert_eq!(person.expect[FOLDED_INTO], Value::Null);
        assert_eq!(person.expect["hold"], json!("folded into car a4d3f84e"));
        for lift in [&person, &machine] {
            assert!(judged_true(&left, lift), "{:?}", lift.expect);
            let mut refolded = left.clone();
            refolded["steps"][1]["metadata"][FOLDED_INTO] = json!("c0ffee00");
            assert!(!judged_true(&refolded, lift), "a fold since keeps its hold");
            let mut stopped = left.clone();
            stopped["steps"][1]["metadata"][OPERATOR_STOP] = json!("a person's STOP");
            assert!(!judged_true(&stopped, lift), "a STOP since keeps it held");
        }

        // The marker failed after the lift: the person's put-back leaves
        // the car exactly as read, folded and held; the machine's leaves
        // it held with the fold ended, which a later pass resumes.
        let lifted = merged(&left, &person);
        let back = w.put_back(&read, Some(&person), Retirer::Person).unwrap();
        assert!(judged_true(&lifted, &back), "{:?}", back.expect);
        assert_eq!(merged(&lifted, &back), read, "the person's: as read");
        let lifted = merged(&left, &machine);
        let back = w.put_back(&read, Some(&machine), Retirer::Machine).unwrap();
        assert!(judged_true(&lifted, &back), "{:?}", back.expect);
        assert_eq!(merged(&lifted, &back), left, "the machine's: as unfolded");
        assert!(back.body.get(UNFOLDED).is_none(), "{}", back.body);

        // The lift was refused: a person's retirement puts back the fold it
        // ended; the machine's has nothing to put back.
        let back = w.put_back(&read, None, Retirer::Person).unwrap();
        assert!(back.body.get("hold").is_none(), "{}", back.body);
        assert_eq!(merged(&left, &back), read, "the fold, as read");
        assert!(w.put_back(&read, None, Retirer::Machine).is_none());

        // A car carrying no hold has no lift, whoever retires it.
        let mut unheld = held_car();
        unheld["steps"][1]["metadata"]["hold"] = Value::Null;
        let w = retire_writes(&unheld, &carried()).unwrap();
        assert!(w.hold_lift(&unheld, Retirer::Person).is_none());
        assert!(w.hold_lift(&unheld, Retirer::Machine).is_none());
        assert!(w.put_back(&unheld, None, Retirer::Person).is_none());
    }

    /// ONE ORDER (backlog 6e6ab9ac (c), CLAUDE.md §9a). `boss car retire`,
    /// `jobs.retire_folded_cars` and the router test each wrote the order
    /// of a retirement's writes by hand. It is the safety of the act: the
    /// hold comes off after the fold it names is ended and BEFORE the
    /// marker, which can close the car and freeze the review step, and the
    /// evidence is on the terminal before either. All three now walk
    /// [`RetireWrites::in_order`], and a person's and the machine's differ
    /// in no write but the hold lift.
    #[test]
    fn a_retirements_writes_go_in_one_order_whoever_sends_them() {
        let read = folded_car();
        let w = retire_writes(&read, &carried()).unwrap();
        for by in [Retirer::Person, Retirer::Machine] {
            assert_eq!(
                w.in_order(&read, by),
                vec![
                    RetireWrite::Evidence(&w.outcome),
                    RetireWrite::Unfold(w.unfold.clone().unwrap()),
                    RetireWrite::LiftHold(w.hold_lift(&read, by).unwrap()),
                    RetireWrite::Marker(&w.marker),
                    RetireWrite::Complete(&w.outcome),
                ],
                "{by:?}"
            );
        }

        // Neither held nor folded, as every landed car `boss car unland`
        // and `boss prove --disproved` close: no write on its review step.
        let mut bare = held_car();
        bare["steps"][1]["metadata"]["hold"] = Value::Null;
        let w = retire_writes(&bare, &carried()).unwrap();
        assert_eq!(
            w.in_order(&bare, Retirer::Person),
            vec![
                RetireWrite::Evidence(&w.outcome),
                RetireWrite::Marker(&w.marker),
                RetireWrite::Complete(&w.outcome),
            ]
        );

        // The terminal is read by the step this plan completes, and only
        // `completed` is done: no status, or another step's, is not.
        assert!(!w.completed(&bare), "pending");
        assert!(!w.completed(&json!({"steps": []})), "no such step");
        bare["steps"][3]["status"] = json!("ready");
        assert!(!w.completed(&bare), "ready");
        bare["steps"][3]["status"] = json!("completed");
        assert!(w.completed(&bare));
        bare["steps"][3]["id"] = json!("another");
        assert!(!w.completed(&bare), "another step's");
    }

    /// An unheld car has no hold to release — and a hold released by
    /// writing `false` or `""` is released already.
    #[test]
    fn only_a_held_review_is_released() {
        for released in [Value::Null, json!(false), json!(""), json!("  ")] {
            let mut car = held_car();
            car["steps"][1]["metadata"]["hold"] = released.clone();
            let w = retire_writes(&car, &carried()).unwrap();
            assert_eq!(w.held_review, None, "{released}");
        }
    }

    /// A CAR PINNED TO A VERSION WITHOUT THE TERMINAL is refused, naming
    /// the conversion — every car open on 2026-09-24 was pinned to v1.
    #[test]
    fn a_car_whose_version_lacks_the_terminal_is_refused_naming_the_conversion() {
        let mut car = held_car();
        car["workflow_version"] = json!(1);
        car["steps"].as_array_mut().unwrap().pop();
        let e = retire_writes(&car, &carried()).unwrap_err();
        assert!(e.contains("boss job convert 64a4b9ea"), "{e}");
        assert!(e.contains("v1"), "{e}");
        assert!(e.contains("boss workflow publish ship-a-change"), "{e}");
    }

    /// No evidence is not a pass: a blank carrier or proof is refused.
    #[test]
    fn a_blank_carrier_or_proof_is_refused() {
        for r in [
            Retirement::CarriedBy {
                by: " ".into(),
                evidence: "x".into(),
            },
            Retirement::CarriedBy {
                by: "feat/x".into(),
                evidence: "".into(),
            },
        ] {
            let e = retire_writes(&held_car(), &r).unwrap_err();
            assert!(e.contains("no evidence is not a pass"), "{e}");
        }
    }

    /// Closed, aboard a train, already taken, or still building — each
    /// refused, each naming why.
    #[test]
    fn a_car_that_is_not_retirable_is_refused_naming_why() {
        let mut closed = held_car();
        closed["status"] = json!("closed");
        closed["metadata"]["outcome"] = json!("merged");
        let e = retire_writes(&closed, &carried()).unwrap_err();
        assert!(e.contains("already closed (outcome merged)"), "{e}");

        let mut aboard = held_car();
        aboard["metadata"]["train"] = json!("fcaf834a-76a1-4323-9b32-0363adf50206");
        let e = retire_writes(&aboard, &carried()).unwrap_err();
        assert!(e.contains("aboard train fcaf834a"), "{e}");

        let mut taken = held_car();
        taken["steps"][3]["status"] = json!("skipped");
        let e = retire_writes(&taken, &carried()).unwrap_err();
        assert!(e.contains("is skipped"), "{e}");

        let mut building = held_car();
        building["steps"][0]["status"] = json!("active");
        let e = retire_writes(&building, &carried()).unwrap_err();
        assert!(e.contains("build is active"), "{e}");
        assert!(e.contains("--superseded-by"), "{e}");
    }

    const REVIEWED: &str = "d3e3a5e61e26117152ebf60837ac2c9c90e797fd";
    const REPAIRED: &str = "0f4a90faae1569584476e8f283ff4b3a8005511e";

    fn rejected() -> Retirement {
        Retirement::Rejected {
            review: "1e70e4e6-a2da-40e5-9c37-daeffb395833".into(),
            decision: "26da759c-f8e7-4518-bd75-7aee5a20b2f5".into(),
            decided_by: "emp-david".into(),
            head: REVIEWED.into(),
            reason: "withdrawn; the root fix is the pod's git config".into(),
            evidence: "review 1e70e4e6 judged it `changes`; withdrawn".into(),
        }
    }

    /// The held car, its review hold bound to `head` as a review hold is.
    fn held_at(head: &str) -> Value {
        let mut c = held_car();
        c["steps"][1]["metadata"]["hold_sha"] = json!(head);
        c
    }

    /// A REJECTED car (backlog 058719b6): its review judged `changes`, a
    /// recorded decision withdrew it, and no successor carries its work.
    /// It closes through `abandoned` with the review AND the decision on
    /// the terminal and on the job — from the review step, held, where car
    /// 4efa1607 stood on 2026-12-13 with no door that could close it.
    #[test]
    fn a_rejected_car_closes_through_abandoned_naming_its_review_and_decision() {
        let w = retire_writes(&held_at(REVIEWED), &rejected()).unwrap();
        assert_eq!(w.outcome.step_id, "s-abandoned");
        let recorded = json!({
            "rejected_by_review": "1e70e4e6-a2da-40e5-9c37-daeffb395833",
            "abandon_decision": "26da759c-f8e7-4518-bd75-7aee5a20b2f5",
            "abandon_decided_by": "emp-david",
            "rejected_at_head": REVIEWED,
            "abandon_reason": "withdrawn; the root fix is the pod's git config",
        });
        let mut on_step = recorded.clone();
        on_step["evidence"] = json!("review 1e70e4e6 judged it `changes`; withdrawn");
        assert_eq!(w.outcome.metadata, on_step);
        assert_eq!(w.held_review.as_deref(), Some("s-review"));
        assert_eq!(w.marker["abandoned"], "true");
        for (k, v) in recorded.as_object().unwrap() {
            assert_eq!(&w.marker[k], v, "{k}");
        }
        assert!(w.marker.get("superseded_by").is_none(), "{}", w.marker);
        // The lift that frees it is judged on the hold's head as read: a
        // re-gate that moves it refuses the lift (review 4cfc2534 F2).
        let lift = w.hold_lift(&held_at(REVIEWED), Retirer::Person).unwrap();
        assert_eq!(lift.expect["hold_sha"], REVIEWED);

        // Still building is no bar: a rejected approach is abandoned from
        // any step before it lands.
        let mut building = held_at(REVIEWED);
        building["steps"][0]["status"] = json!("active");
        assert!(retire_writes(&building, &rejected()).is_ok());
    }

    /// REVIEW 4cfc2534 F2: a repaired car keeps its id while its head
    /// moves. Its review hold follows the head, so a `changes` review of
    /// the OLD head is no rejection of the car as it stands — refused, as
    /// is a car whose review holds it at no head, or not at all.
    #[test]
    fn a_rejection_of_another_head_than_the_hold_reads_is_refused() {
        let e = retire_writes(&held_at(REPAIRED), &rejected()).unwrap_err();
        assert!(e.contains("reads head 0f4a90fa"), "{e}");
        assert!(e.contains("judged d3e3a5e6"), "{e}");

        let e = retire_writes(&held_car(), &rejected()).unwrap_err();
        assert!(e.contains("no hold bound to a head"), "{e}");

        let mut released = held_at(REVIEWED);
        released["steps"][1]["metadata"]["hold"] = Value::Null;
        let e = retire_writes(&released, &rejected()).unwrap_err();
        assert!(e.contains("no hold bound to a head"), "{e}");
    }

    /// THE OTHER SIDE: a landed car's work is on main, so `abandoned` would
    /// say what is false — refused, by either road into that terminal; a
    /// boarding car is the train's; a blank decision or review is no
    /// decision.
    #[test]
    fn a_landed_or_boarding_car_is_not_abandoned() {
        let mut landed = held_at(REVIEWED);
        landed["metadata"]["merged"] = json!("true");
        let e = retire_writes(&landed, &rejected()).unwrap_err();
        assert!(e.contains("has landed"), "{e}");
        let superseded = Retirement::SupersededBy {
            by: "d4439bcf-5e48-4010-856b-4a94ffa54ccc".into(),
            evidence: "same item".into(),
        };
        let e = retire_writes(&landed, &superseded).unwrap_err();
        assert!(e.contains("has landed"), "{e}");

        let mut aboard = held_at(REVIEWED);
        aboard["metadata"]["train"] = json!("fcaf834a-76a1-4323-9b32-0363adf50206");
        let e = retire_writes(&aboard, &rejected()).unwrap_err();
        assert!(e.contains("aboard train fcaf834a"), "{e}");

        type Blank = fn(&mut Retirement);
        let blanks: [(&str, Blank); 5] = [
            ("rejected_by_review", |r| {
                if let Retirement::Rejected { review, .. } = r {
                    *review = " ".into()
                }
            }),
            ("abandon_decision", |r| {
                if let Retirement::Rejected { decision, .. } = r {
                    decision.clear()
                }
            }),
            ("abandon_decided_by", |r| {
                if let Retirement::Rejected { decided_by, .. } = r {
                    decided_by.clear()
                }
            }),
            ("rejected_at_head", |r| {
                if let Retirement::Rejected { head, .. } = r {
                    head.clear()
                }
            }),
            ("abandon_reason", |r| {
                if let Retirement::Rejected { reason, .. } = r {
                    reason.clear()
                }
            }),
        ];
        for (key, blank) in blanks {
            let mut r = rejected();
            blank(&mut r);
            let e = retire_writes(&held_at(REVIEWED), &r).unwrap_err();
            assert!(e.contains("no evidence is not a pass"), "{key}: {e}");
            assert!(e.contains(key), "{key}: {e}");
        }
    }
}
