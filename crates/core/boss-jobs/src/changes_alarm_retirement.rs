//! Identify when a recorded repair or merge supersedes an UNREPAIRED
//! CHANGES alarm. The writer must judge these facts under its transaction.

use chrono::{DateTime, Utc};
use serde_json::Value as Json;

use crate::car_release::{self, held_review};

/// Scope carried by the alarm the repair watch files.
pub const SCOPE: &str = "changes-unrepaired";

/// Metadata key the repair watch uses to deduplicate an alarm by car.
pub const CAR_KEY: &str = "changes_unrepaired_car";

fn text<'a>(value: &'a Json, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Json::as_str)
        .map(str::trim)
        .unwrap_or_default()
}

/// The CHANGES verdict recorded by a car's reviewer run.
#[derive(Debug, Clone, PartialEq)]
pub struct Changes {
    pub run: String,
    pub car: String,
    pub head: String,
}

/// Read a CHANGES verdict from the run's recorded evidence.
pub fn changes_of(run: &Json) -> Option<Changes> {
    let record = run.get("metadata")?.get(car_release::REVIEW_KEY)?;
    let (id, car, head) = (
        text(run, "/id"),
        text(record, "/car"),
        text(record, "/reviewed_sha"),
    );
    (text(run, "/kind") == "agent-run"
        && text(record, "/verdict") == "changes"
        && !id.is_empty()
        && !car.is_empty()
        && !head.is_empty())
    .then(|| Changes {
        run: id.to_string(),
        car: car.to_string(),
        head: head.to_string(),
    })
}

/// The recorded judgment instant of a review verdict.
pub fn verdict_at(run: &Json) -> Option<DateTime<Utc>> {
    let record = run.get("metadata")?.get(car_release::REVIEW_KEY)?;
    DateTime::parse_from_rfc3339(text(record, "/at"))
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// The positive evidence that a specific alarm no longer describes the car.
#[derive(Debug, PartialEq, Eq)]
pub enum StaleReason {
    HeldHeadChanged,
    CarMerged,
}

fn full_object_id(head: &str) -> bool {
    matches!(head.len(), 40 | 64)
        && head.bytes().all(|byte| byte.is_ascii_hexdigit())
        && head.bytes().any(|byte| byte != b'0')
}

/// Classify an open alarm against the car and review it named when filed.
/// Missing or incomplete reads produce no decision. An open car that lacks
/// a hold also produces no decision, because absence alone does not prove
/// that the car left the dock.
pub fn classify_stale_alarm(alarm: &Json, review: &Json, car: &Json) -> Option<StaleReason> {
    let changes = changes_of(review)?;
    if text(alarm, "/kind") != "backlog-item"
        || text(alarm, "/status") != "open"
        || text(alarm, "/metadata/scope") != SCOPE
        || text(alarm, "/subject/subject_kind") != "custom"
        || text(alarm, "/subject/id") != changes.car
        || alarm.get("metadata")?.get(CAR_KEY)?.as_str()? != changes.car
        || text(alarm, "/metadata/car") != changes.car
        || text(car, "/kind") != "ship-a-change"
        || text(car, "/id") != changes.car
    {
        return None;
    }
    let alarm_verdict_at = DateTime::parse_from_rfc3339(text(alarm, "/metadata/verdict_at"))
        .ok()?
        .with_timezone(&Utc);
    if ![text(alarm, "/id"), &changes.run, &changes.car]
        .iter()
        .all(|id| uuid::Uuid::parse_str(id).is_ok_and(|id| !id.is_nil()))
        || !full_object_id(&changes.head)
        || text(review, "/metadata/packet") != changes.car
        || text(review, "/metadata/step") != "review"
        || text(alarm, "/metadata/review_run") != changes.run
        || text(alarm, "/metadata/reviewed_sha") != changes.head
        || verdict_at(review)? != alarm_verdict_at
    {
        return None;
    }

    match text(car, "/status") {
        "closed"
            if car.get("steps")?.as_array()?.iter().any(|step| {
                text(step, "/spec_slug") == "merged"
                    && text(step, "/status") == "completed"
                    && text(step, "/metadata/outcome_kind") == "completed"
            }) =>
        {
            Some(StaleReason::CarMerged)
        }
        "open" if text(held_review(car)?, "/spec_slug") == "review" => {
            let held = car_release::hold_sha(car)?;
            (held.len() == changes.head.len()
                && full_object_id(held)
                && !held.eq_ignore_ascii_case(&changes.head))
            .then_some(StaleReason::HeldHeadChanged)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ALARM: &str = "10000000-0000-4000-8000-000000000001";
    const CAR: &str = "10000000-0000-4000-8000-000000000002";
    const REVIEW: &str = "10000000-0000-4000-8000-000000000003";
    const OTHER: &str = "10000000-0000-4000-8000-000000000004";
    const H1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const H2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const AT: &str = "2026-11-27T22:05:00+00:00";

    fn alarm() -> Json {
        json!({
            "id": ALARM, "kind": "backlog-item", "status": "open",
            "subject": {"subject_kind": "custom", "id": CAR},
            "metadata": {
                "scope": SCOPE, (CAR_KEY): CAR, "car": CAR, "review_run": REVIEW,
                "reviewed_sha": H1, "verdict_at": AT
            }
        })
    }

    fn review() -> Json {
        json!({
            "id": REVIEW, "kind": "agent-run", "status": "closed",
            "metadata": {
                "packet": CAR, "step": "review",
                "review": {"car": CAR, "reviewed_sha": H1, "verdict": "changes", "at": AT}
            }
        })
    }

    fn held(head: &str) -> Json {
        json!({
            "id": CAR, "kind": "ship-a-change", "status": "open",
            "steps": [{"spec_slug": "review", "status": "active",
                       "metadata": {"hold": "independent review", "hold_sha": head}}]
        })
    }

    #[test]
    fn only_a_full_distinct_held_head_supersedes_the_original_review() {
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &held(H1)), None);
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &held(&H1.to_uppercase())),
            None
        );
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &held(H2)),
            Some(StaleReason::HeldHeadChanged)
        );
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &held(&H2[..8])),
            None
        );
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &held(&"0".repeat(40))),
            None
        );
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &Json::Null), None);
        let mut car = held(H2);
        car["steps"][0]["metadata"]["hold"] = Json::Null;
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &car), None);
    }

    #[test]
    fn positive_merge_evidence_can_supersede_without_a_current_held_head() {
        let mut car = json!({
            "id": CAR, "kind": "ship-a-change", "status": "closed",
            "steps": [{"spec_slug": "merged", "status": "completed",
                       "metadata": {"outcome_kind": "completed"}}]
        });
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &car),
            Some(StaleReason::CarMerged)
        );
        car["steps"][0]["metadata"].as_object_mut().unwrap().clear();
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &car), None);
        car["steps"][0]["metadata"]["outcome_kind"] = json!("completed");
        car["steps"][0]["status"] = json!("pending");
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &car), None);
        car["status"] = json!("open");
        car["steps"][0]["status"] = json!("completed");
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &car), None);
    }

    #[test]
    fn an_alarm_must_match_the_recorded_changes_review_and_the_car() {
        let car = held(H2);
        let mut foreign = car.clone();
        foreign["id"] = json!(OTHER);
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &foreign), None);

        for (pointer, bad) in [
            ("/metadata/scope", "another-rule"),
            ("/metadata/changes_unrepaired_car", OTHER),
            ("/metadata/review_run", OTHER),
            ("/metadata/reviewed_sha", H2),
            ("/metadata/verdict_at", "2026-11-27T22:06:00Z"),
            ("/status", "closed"),
        ] {
            let mut alarm = alarm();
            *alarm.pointer_mut(pointer).unwrap() = json!(bad);
            assert_eq!(
                classify_stale_alarm(&alarm, &review(), &car),
                None,
                "{pointer}"
            );
        }
        let mut wrong_verdict = review();
        wrong_verdict["metadata"]["review"]["verdict"] = json!("release");
        assert_eq!(classify_stale_alarm(&alarm(), &wrong_verdict, &car), None);
    }
}
