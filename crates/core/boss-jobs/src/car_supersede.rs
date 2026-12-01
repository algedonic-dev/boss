//! The writes that close a LANDED car whose code a LATER car REMOVED
//! from main — the pure half of `boss car unland --removed-by` (backlog
//! 0029b5a6, class A).
//!
//! WHY. On 2026-11-21 sixteen landed cars stood at `proven` for ever,
//! each probe answering exit 1 "<file> is not on main": their code was
//! deleted after landing by two later cars — train #1638 (car e454e4f4,
//! feat/retire-the-transit-map, 7381cde96) and train #1681 (car
//! dc7a2a00, feat/retire-the-membership-replay, f1d626166). Their claims
//! can never be proven again, and none of the terminals said what
//! happened: `merged` needs a proof, `disproved` says the claim was
//! MEASURED FALSE when it was true until a deliberate later removal,
//! `unlanded` says main lost the merge and a successor rides again when
//! main carries the merge and nothing rides, `abandoned` says the work
//! did not land when it did, and `landed-twin` says it landed elsewhere.
//!
//! ONE TERMINAL, `superseded`: it landed, and a later landed change
//! removed its code. `completed`, not `aborted`: the delivery completed
//! and the merge is still an ancestor of main — an aborted terminal
//! completes from any open state, which would let this one skip its own
//! gate. Its three required fields — `merge_ref` (the merge this car
//! landed as), `removed_by` (the commit that removed its code) and
//! `evidence` (git's reading of that removal) — are written onto the step
//! BEFORE the marker readies it, as `disproved` and `unlanded` are.
//!
//! NEVER A CORRECTION OF THE LANDING NOTE: "landed on main as <sha>" is
//! still true, and `merged` stays "true" beside `superseded`. The item
//! edge is not followed — the arrival rule fires on `merged` only.
//!
//! What counts as "a later car removed it" is the CLI's to read (git
//! lives there, `boss-cli/src/car_unland/removed.rs`); this module refuses
//! a blank reading and a car the terminal cannot take.

use serde_json::{Value, json};

use crate::car::{StepWrite, find_step};
use crate::car_retire::{EVIDENCE, RetireWrites};
use crate::car_unland::{MERGE_REF, unlandable};

/// The `superseded` outcome's slug and title.
pub const SUPERSEDED_SLUG: &str = "superseded";
pub const SUPERSEDED: &str = "Superseded — it landed, and a later car removed its code from main";
/// The job-metadata marker its `ready_when` waits on.
pub const SUPERSEDED_MARKER: &str = "superseded";
/// The commit that removed the car's code — required on the step, and
/// on the job as data rather than prose.
pub const REMOVED_BY: &str = "removed_by";
/// The removing commit's car, when the removal was named by its car.
pub const REMOVED_BY_CAR: &str = "removed_by_car";
/// The same reading on the job, so the packet says why it closed.
pub const SUPERSEDE_EVIDENCE: &str = "supersede_evidence";

/// A removal, already judged by the caller: git read that the merge is
/// on main, that the removal is on main and descends from it, and that
/// it deleted the car's own paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The merge the car landed as, as the car records it.
    pub merge_ref: String,
    /// The commit that removed the car's code, full sha.
    pub removed_by: String,
    /// The removing commit's car, full id, when named by its car.
    pub removed_by_car: Option<String>,
    /// The reading: forge main, the ancestry answers, and each of the
    /// car's own paths as main carries it.
    pub evidence: String,
    /// RFC3339, the instant of the reading.
    pub completed_at: String,
}

fn status(step: &Value) -> &str {
    step.get("status").and_then(Value::as_str).unwrap_or("?")
}

fn short(car: &Value) -> &str {
    let id = car.get("id").and_then(Value::as_str).unwrap_or("?");
    &id[..8.min(id.len())]
}

/// PURE: the writes that close `car` through `superseded`, or the
/// refusal. The car must be unlandable for the merge it names (open,
/// landed, the merge it records — the same admission as `unlanded`),
/// no field blank, and its pinned protocol must carry the terminal,
/// still untaken.
pub fn supersede_writes(car: &Value, r: &Removal) -> Result<RetireWrites, String> {
    unlandable(car, &r.merge_ref)?;
    let id = short(car);
    for (key, v) in [
        (MERGE_REF, &r.merge_ref),
        (REMOVED_BY, &r.removed_by),
        (EVIDENCE, &r.evidence),
    ] {
        if v.trim().is_empty() {
            return Err(format!(
                "a supersession records the merge, the commit that removed it and the \
                 reading that proved it, and `{key}` is blank — no evidence is not a pass"
            ));
        }
    }
    let Some(outcome) = find_step(car, SUPERSEDED_SLUG, SUPERSEDED) else {
        return Err(format!(
            "car {id} is pinned to ship-a-change v{}, which has no `{SUPERSEDED_SLUG}` \
             terminal. An in-flight packet keeps the version it was admitted under; `boss \
             job convert {id}` moves it to the active version, and if that version has no \
             `{SUPERSEDED_SLUG}` either, `boss workflow publish ship-a-change \
             infra/platform/workflows/ship-a-change.toml` is owed first.",
            car.get("workflow_version")
                .map(Value::to_string)
                .unwrap_or_else(|| "?".into())
        ));
    };
    if !matches!(status(outcome), "pending" | "ready") {
        return Err(format!(
            "car {id}'s `{SUPERSEDED_SLUG}` terminal is {} — it cannot be taken again",
            status(outcome)
        ));
    }
    let outcome_id = outcome
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("car {id}'s `{SUPERSEDED_SLUG}` step has no id"))?;
    let (merge_ref, removed_by, evidence) =
        (r.merge_ref.trim(), r.removed_by.trim(), r.evidence.trim());
    let mut marker = json!({
        (SUPERSEDED_MARKER): "true",
        (REMOVED_BY): removed_by,
        (SUPERSEDE_EVIDENCE): evidence,
    });
    if let Some(c) = r
        .removed_by_car
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        marker[REMOVED_BY_CAR] = json!(c);
    }
    Ok(RetireWrites {
        outcome: StepWrite {
            step_id: outcome_id.to_string(),
            title: SUPERSEDED,
            metadata: json!({
                (MERGE_REF): merge_ref,
                (REMOVED_BY): removed_by,
                (EVIDENCE): evidence,
                "completed_at": r.completed_at,
            }),
            status_body: json!({"status": "completed"}),
        },
        // A landed car's review step is done; there is no hold to lift,
        // and no fold either: a fold names a car still at the dock.
        unfold: None,
        held_review: None,
        marker,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Car ca4ed657's shape on 2026-11-21: landed (review done, the
    /// `merged` marker and `merge_ref` on the job), `proven` ready, the
    /// `superseded` terminal pending.
    fn landed_car() -> Value {
        json!({
            "id": "ca4ed657-0000-4000-8000-000000000001",
            "kind": "ship-a-change",
            "status": "open",
            "workflow_version": 32,
            "metadata": {
                "branch": "fix/console6-independent-reads-cc35fb5d",
                "merged": "true",
                "merge_ref": "53e7c26b0c51",
            },
            "steps": [
                {"id": "s-review", "spec_slug": "review", "title": "Open for review",
                 "status": "completed", "metadata": {"note": "landed on main as 53e7c26b0c51"}},
                {"id": "s-proven", "spec_slug": "proven", "title": "Proven in prod",
                 "status": "ready"},
                {"id": "s-superseded", "spec_slug": SUPERSEDED_SLUG, "title": SUPERSEDED,
                 "status": "pending"},
            ],
        })
    }

    fn removal() -> Removal {
        Removal {
            merge_ref: "53e7c26b0c51".into(),
            removed_by: "7381cde9611f7381cde9611f7381cde9611f7381".into(),
            removed_by_car: Some("e454e4f4-de9a-4100-85ca-f7c986a215af".into()),
            evidence: "apps/web/src/it/yard/belt.ts (deleted by 7381cde9611f)".into(),
            completed_at: "2026-11-21T22:40:00Z".into(),
        }
    }

    /// THE WRITES: the three required fields onto `superseded`, then
    /// the marker its `ready_when` waits on, naming the removal and its
    /// car on the job — and no hold, because a landed car has none.
    #[test]
    fn a_car_whose_code_a_later_car_removed_closes_through_superseded() {
        let w = supersede_writes(&landed_car(), &removal()).unwrap();
        assert_eq!(w.outcome.step_id, "s-superseded");
        assert_eq!(w.outcome.metadata["merge_ref"], "53e7c26b0c51");
        assert_eq!(
            w.outcome.metadata["removed_by"],
            "7381cde9611f7381cde9611f7381cde9611f7381"
        );
        assert!(
            w.outcome.metadata["evidence"]
                .as_str()
                .unwrap()
                .contains("belt.ts")
        );
        assert_eq!(w.outcome.status_body, json!({"status": "completed"}));
        assert_eq!(w.held_review, None);
        assert_eq!(w.marker["superseded"], "true");
        assert_eq!(
            w.marker["removed_by_car"],
            "e454e4f4-de9a-4100-85ca-f7c986a215af"
        );
        // Named by its sha alone, the job carries no car key at all.
        let by_sha = Removal {
            removed_by_car: None,
            ..removal()
        };
        let w = supersede_writes(&landed_car(), &by_sha).unwrap();
        assert_eq!(w.marker.get("removed_by_car"), None);
    }

    /// THE FOLD LIFECYCLE (review 64fabfc9 finding 1, 2026-11-25): every
    /// `RetireWrites` producer answers `unfold`, and this one answered
    /// nothing — car f82e386f's merge of main at c903011d failed E0063
    /// here, before any input ran (gate 786c1192). A fold names a car
    /// still at the dock (`car_fold::may_fold` refuses any other), so a
    /// LANDED car's supersession ends no fold and lifts no hold, the way
    /// `disproved` and `unlanded` answer — even when a stale mark is
    /// planted on its completed review step.
    #[test]
    fn a_landed_cars_supersession_ends_no_fold() {
        let w = supersede_writes(&landed_car(), &removal()).unwrap();
        assert!(w.unfold.is_none(), "{:?}", w.unfold);
        let mut marked = landed_car();
        marked["steps"][0]["metadata"][crate::car_fold::FOLDED_INTO] =
            json!("aaaaaaaa-0000-4000-8000-000000000001");
        let w = supersede_writes(&marked, &removal()).unwrap();
        assert!(w.unfold.is_none(), "{:?}", w.unfold);
        assert_eq!(w.held_review, None);
    }

    /// A blank reading, a car that never landed, and a version without
    /// the terminal are each refused, naming why.
    #[test]
    fn a_blank_reading_an_unlanded_car_and_a_missing_terminal_are_refused() {
        for blank in ["removed_by", "evidence"] {
            let mut r = removal();
            match blank {
                "removed_by" => r.removed_by = " ".into(),
                _ => r.evidence = String::new(),
            }
            let e = supersede_writes(&landed_car(), &r).unwrap_err();
            assert!(e.contains(&format!("`{blank}` is blank")), "{e}");
        }
        let mut never = landed_car();
        never["metadata"]["merged"] = json!("false");
        assert!(
            supersede_writes(&never, &removal())
                .unwrap_err()
                .contains("has not landed")
        );
        let mut old = landed_car();
        old["steps"].as_array_mut().unwrap().pop();
        let e = supersede_writes(&old, &removal()).unwrap_err();
        assert!(e.contains("boss job convert ca4ed657"), "{e}");
        let mut taken = landed_car();
        taken["steps"][2]["status"] = json!("skipped");
        assert!(
            supersede_writes(&taken, &removal())
                .unwrap_err()
                .contains("cannot be taken again")
        );
    }
}
