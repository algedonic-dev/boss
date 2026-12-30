//! Identify when a recorded repair or terminal supersedes an UNREPAIRED
//! CHANGES alarm. The writer must judge these facts under its transaction.

use boss_core::{
    actor::ActorId,
    job::{JobId, Step, StepStatus},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::car_release::{self, held_review};

/// Scope carried by the alarm the repair watch files.
pub const SCOPE: &str = "changes-unrepaired";

/// Metadata key the repair watch uses to deduplicate an alarm by car.
pub const CAR_KEY: &str = "changes_unrepaired_car";

pub const FILER: &str = "automation:rule:a-changes-held-car-is-returned-and-alarmed-until-repaired";
pub const RETIREMENT_ACTOR: &str = "rule:a-superseded-changes-alarm-is-retired";

/// The worker's judgment, rechecked under lock before the step can move.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retirement {
    pub car: JobId,
    pub review: JobId,
    pub reason: StaleReason,
    #[serde(deserialize_with = "crate::conditional_completion::present_holder")]
    pub assignee_id: Option<String>,
}

impl Retirement {
    pub fn completion(&self) -> crate::conditional_completion::CompletionRequest {
        use crate::conditional_completion::{CompletionRequest, ExpectedStep};

        let evidence = format!(
            "Car {} {}. The CHANGES alarm was filed for review {}.",
            self.car,
            self.reason.description(),
            self.review
        );
        CompletionRequest {
            // The conditional-completion event also binds the alarm, step
            // and caller. An alarm carries a single original review.
            operation_id: *self.review.inner().as_uuid(),
            expected: ExpectedStep {
                status: StepStatus::Ready,
                assignee_id: self.assignee_id.clone(),
                version: None,
            },
            evidence: serde_json::Map::from_iter([
                ("disposition".into(), json!("stale")),
                ("evidence".into(), json!(evidence)),
                ("cleared_by".into(), json!(RETIREMENT_ACTOR)),
                (
                    "changes_alarm_retirement".into(),
                    json!({
                        "car": self.car, "review": self.review, "reason": self.reason
                    }),
                ),
            ]),
        }
    }
}

/// A ready machine nomination names the alarm's reader. Claims and
/// human nominations still belong to their executors.
pub fn retirement_step(step: &Step) -> bool {
    matches!(
        step.spec_slug.as_deref(),
        Some("triage" | "measure" | "build")
    ) && step.status == StepStatus::Ready
        && step.assignee_id.as_deref().is_none_or(|assignee| {
            matches!(assignee.parse::<ActorId>(), Ok(ActorId::RegisteredAgent(_)))
                && text(&step.metadata, "/nomination_requested/by")
                    == "rule:an-alarm-item-is-nominated-to-its-owning-seat"
                && text(&step.metadata, "/nomination_requested/assignee_id") == assignee
        })
}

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    HeldHeadChanged,
    CarMerged,
    CarReleased,
    CarAbandoned,
}

impl StaleReason {
    fn description(self) -> &'static str {
        match self {
            Self::HeldHeadChanged => "has a different recorded held head",
            Self::CarMerged => "reached its merged terminal",
            Self::CarReleased => "has a later recorded review release",
            Self::CarAbandoned => "reached its abandoned terminal",
        }
    }
}

fn full_object_id(head: &str) -> bool {
    matches!(head.len(), 40 | 64)
        && head.bytes().all(|byte| byte.is_ascii_hexdigit())
        && head.bytes().any(|byte| byte != b'0')
}

/// The release door records the exact reviewed source and removes the hold.
/// A release on an older review, an unbound release or a live brake leaves
/// the alarm open. A carried release with only its earlier source head can
/// still qualify later through positive merge evidence.
fn recorded_release_supersedes(
    car: &Json,
    changes: &Changes,
    verdict_at: DateTime<Utc>,
) -> Option<StaleReason> {
    let review = car_release::review_step(car)?;
    if text(review, "/spec_slug") != crate::car::REVIEW_SLUG
        || crate::car::has_operator_stop(review.get("metadata")?)
    {
        return None;
    }
    let phased = car_release::separate_release_step(car).is_some();
    let step = if phased {
        car_release::release_phase(car)?
    } else {
        review
    };
    let metadata = step.get("metadata")?;
    if !matches!(text(step, "/status"), "ready" | "active" | "completed")
        || crate::car::has_operator_stop(metadata)
        || !matches!(
            metadata.get("hold"),
            None | Some(Json::Null | Json::Bool(false))
        )
    {
        return None;
    }
    let release = car_release::recorded_release(car)?;
    let head = text(release, "/sha");
    if phased {
        car_release::boards_on_its_release(car, head).ok()?;
    }
    let run = uuid::Uuid::parse_str(text(release, "/review")).ok()?;
    let original_run = uuid::Uuid::parse_str(&changes.run).ok()?;
    let at = DateTime::parse_from_rfc3339(text(release, "/at"))
        .ok()?
        .with_timezone(&Utc);
    (full_object_id(head)
        && head.len() == changes.head.len()
        && text(release, "/review_source/head") == head
        && !run.is_nil()
        && run != original_run
        && text(release, "/verdict") == car_release::RELEASE
        && !text(release, "/by").is_empty()
        && at > verdict_at)
        .then_some(StaleReason::CarReleased)
}

/// Classify an open alarm against the car and review it named when filed.
/// Missing or incomplete reads produce no decision. A lifted hold alone
/// supplies no evidence of a release.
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
        "closed" => {
            let mut terminals = car.get("steps")?.as_array()?.iter().filter_map(|step| {
                if text(step, "/status") != "completed" {
                    return None;
                }
                match (
                    text(step, "/spec_slug"),
                    text(step, "/metadata/outcome_kind"),
                ) {
                    ("merged", "completed") => Some(StaleReason::CarMerged),
                    ("abandoned", "aborted") => Some(StaleReason::CarAbandoned),
                    _ => None,
                }
            });
            let terminal = terminals.next()?;
            terminals.next().is_none().then_some(terminal)
        }
        "open" if held_review(car).is_some_and(|step| text(step, "/spec_slug") == "review") => {
            let held = car_release::hold_sha(car)?;
            (held.len() == changes.head.len()
                && full_object_id(held)
                && !held.eq_ignore_ascii_case(&changes.head))
            .then_some(StaleReason::HeldHeadChanged)
        }
        "open" => recorded_release_supersedes(car, &changes, alarm_verdict_at),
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
    fn abandonment_requires_the_completed_abandonment_terminal() {
        let mut car = json!({
            "id": CAR, "kind": "ship-a-change", "status": "closed",
            "metadata": {"abandoned": "true"},
            "steps": [{"spec_slug": "abandoned", "status": "completed",
                       "metadata": {"outcome_kind": "aborted"}}]
        });
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &car),
            Some(StaleReason::CarAbandoned)
        );
        car["steps"][0]["status"] = json!("skipped");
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
    fn only_a_later_named_release_with_no_current_hold_supersedes_changes() {
        let mut car = held(H2);
        let release_at = "2026-11-27T22:10:00Z";
        let mut release = car_release::release_record(H2, OTHER, "emp-david", release_at, H1);
        release["review_source"] = json!({"head": H2});
        car["steps"][0]["metadata"] = json!({
            "hold_sha": H2,
            "release": release,
        });
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &car),
            Some(StaleReason::CarReleased)
        );
        car["steps"][0]["metadata"]["hold"] = json!(false);
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &car),
            Some(StaleReason::CarReleased)
        );

        for (pointer, unrelated) in [
            ("/release/at", json!(AT)),
            ("/release/review", json!(REVIEW)),
            ("/release/review", json!("not-a-run")),
            ("/release/sha", json!(&H2[..8])),
            ("/release/review_source/head", json!(H1)),
            ("/release/by", Json::Null),
            ("/release/verdict", json!("changes")),
            ("/operator_stop", json!(true)),
            ("/hold", json!("fresh hold")),
            ("/hold", json!({"unreadable": true})),
        ] {
            let mut candidate = car.clone();
            let metadata = &mut candidate["steps"][0]["metadata"];
            if let Some(field) = metadata.pointer_mut(pointer) {
                *field = unrelated;
            } else {
                metadata[pointer.trim_start_matches('/')] = unrelated;
            }
            // A readable re-hold at the same reviewed head still owes repair.
            if pointer == "/hold" {
                metadata["hold_sha"] = json!(H1);
            }
            assert_eq!(
                classify_stale_alarm(&alarm(), &review(), &candidate),
                None,
                "{pointer}"
            );
        }
        car["steps"][0]["metadata"]["release"] = json!({});
        assert_eq!(classify_stale_alarm(&alarm(), &review(), &car), None);
    }

    #[test]
    fn a_separate_release_step_has_to_carry_the_standing_release() {
        let mut car = held(H2);
        let mut release =
            car_release::release_record(H2, OTHER, "emp-david", "2026-11-27T22:10:00Z", H1);
        release["review_source"] = json!({"head": H2});
        car["steps"] = json!([
            {"spec_slug": "review", "status": "completed", "metadata": {}},
            {"spec_slug": "release", "status": "completed", "metadata": {
                "hold_sha": H2, "release": release,
            }},
        ]);
        assert_eq!(
            classify_stale_alarm(&alarm(), &review(), &car),
            Some(StaleReason::CarReleased)
        );
        car["steps"][1]["metadata"]["hold"] = json!("fresh hold");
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
