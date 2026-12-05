use boss_core::job::{Priority, StepId};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// Job metadata key for the company outcome of a backlog item.
pub const KEY: &str = "company_outcome";
/// Classification for work that serves no ranked company outcome.
pub const UPKEEP: &str = "upkeep";

pub(crate) fn is_slug(tag: &str) -> bool {
    tag.len() <= 64
        && tag.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Backlog items with no nonempty string tag are upkeep. Keep the
/// recorded tag as-is and leave other kinds outside this classification.
pub fn effective<'a>(kind: &str, stored: Option<&'a Value>) -> Option<&'a str> {
    (kind == "backlog-item").then(|| {
        stored
            .and_then(Value::as_str)
            .filter(|tag| !tag.is_empty())
            .unwrap_or(UPKEEP)
    })
}

/// Assignment rows carry only bounded slugs. An invalid stored string
/// stays on the packet for diagnosis without expanding the queue reply.
pub(crate) fn assignment_tag(kind: &str, stored: Option<&Value>) -> Option<String> {
    effective(kind, stored)
        .filter(|tag| is_slug(tag))
        .map(str::to_owned)
}

/// An eligible build already classified as outcome work.
#[derive(Debug, Clone, Copy)]
pub struct OutcomeBuild<'a> {
    pub step: StepId,
    pub outcome: &'a str,
    pub priority: Priority,
    /// The packet's admission time, resolved from durable queue evidence.
    pub opened_at: DateTime<Utc>,
}

/// A current, fully read set of eligible outcome builds and their reviewed ranks.
#[derive(Debug, Clone, Copy)]
pub struct OutcomeShareSnapshot<'a> {
    /// Reviewed outcome slugs in highest-to-lowest order.
    pub rank: &'a [&'a str],
    /// Eligible builds classified as outcome work. The caller orders
    /// emergencies and upkeep separately.
    pub builds: &'a [OutcomeBuild<'a>],
}

/// The next offer for one outcome slot under ca40acd4 D3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeShareChoice {
    Emergency(StepId),
    Ranked(StepId),
    /// Lend the unused outcome slot for this claim only.
    LendToUpkeep(StepId),
    Idle,
    /// Required evidence is missing or inconsistent. No loan is established.
    Unavailable,
}

/// Select one offer without making a claim or changing capacity. Supply the
/// first eligible emergency and upkeep step in their existing queue orders.
/// Pass no snapshot when ranking or eligibility evidence is stale or incomplete.
pub fn choose_outcome_share(
    first_emergency: Option<StepId>,
    snapshot: Option<OutcomeShareSnapshot<'_>>,
    first_upkeep: Option<StepId>,
) -> OutcomeShareChoice {
    if let Some(step) = first_emergency {
        return OutcomeShareChoice::Emergency(step);
    }
    let Some(snapshot) = snapshot else {
        return OutcomeShareChoice::Unavailable;
    };

    let mut best = None;
    for build in snapshot.builds {
        let Some(rank) = snapshot
            .rank
            .iter()
            .position(|&outcome| outcome == build.outcome)
        else {
            return OutcomeShareChoice::Unavailable;
        };
        if build.outcome == UPKEEP || build.priority == Priority::Emergency {
            return OutcomeShareChoice::Unavailable;
        }
        let order = (
            rank,
            build.priority != Priority::Urgent,
            build.opened_at,
            *build.step.inner().as_uuid(),
        );
        if best.is_none_or(|(incumbent, _)| order < incumbent) {
            best = Some((order, build.step));
        }
    }

    if let Some((_, step)) = best {
        return OutcomeShareChoice::Ranked(step);
    }
    first_upkeep.map_or(OutcomeShareChoice::Idle, OutcomeShareChoice::LendToUpkeep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Priority, StepId};
    use chrono::{TimeZone, Utc};
    use uuid::Uuid;

    fn step_id(id: u128) -> StepId {
        StepId::from_uuid(Uuid::from_u128(id))
    }

    fn candidate(
        step: u128,
        outcome: &'static str,
        priority: Priority,
        age: i64,
    ) -> OutcomeBuild<'static> {
        OutcomeBuild {
            step: step_id(step),
            outcome,
            priority,
            opened_at: Utc.timestamp_opt(age, 0).single().unwrap(),
        }
    }

    #[test]
    fn outcome_share_orders_by_rank_then_urgency_then_age() {
        let rank = ["top", "next"];
        let candidates = [
            candidate(1, "next", Priority::Urgent, 0),
            candidate(2, "top", Priority::Standard, 1),
            candidate(3, "top", Priority::Urgent, 4),
            candidate(5, "top", Priority::Urgent, 3),
            candidate(4, "top", Priority::Urgent, 3),
        ];
        let select = |builds| {
            choose_outcome_share(
                None,
                Some(OutcomeShareSnapshot {
                    rank: &rank,
                    builds,
                }),
                Some(step_id(6)),
            )
        };
        assert_eq!(
            select(&candidates),
            OutcomeShareChoice::Ranked(candidates[4].step)
        );
        assert_eq!(
            select(&candidates[..2]),
            OutcomeShareChoice::Ranked(candidates[1].step)
        );
        assert_eq!(
            select(&candidates[..1]),
            OutcomeShareChoice::Ranked(candidates[0].step)
        );
    }

    #[test]
    fn outcome_share_lends_only_the_supplied_upkeep_claim_when_idle() {
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            builds: &[],
        };
        let upkeep = step_id(6);
        assert_eq!(
            choose_outcome_share(None, Some(snapshot), Some(upkeep)),
            OutcomeShareChoice::LendToUpkeep(upkeep)
        );
        assert_eq!(
            choose_outcome_share(None, Some(snapshot), None),
            OutcomeShareChoice::Idle
        );
    }

    #[test]
    fn outcome_share_distinguishes_unavailable_evidence_from_idle() {
        let candidates = [candidate(1, "unrecognized", Priority::Urgent, 0)];
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            builds: &candidates,
        };
        let upkeep = step_id(6);
        assert_eq!(
            choose_outcome_share(None, None, Some(upkeep)),
            OutcomeShareChoice::Unavailable
        );
        assert_eq!(
            choose_outcome_share(None, Some(snapshot), Some(upkeep)),
            OutcomeShareChoice::Unavailable
        );
    }

    #[test]
    fn outcome_share_preserves_emergency_order_even_when_rank_is_unavailable() {
        let candidates = [candidate(1, "top", Priority::Urgent, 0)];
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            builds: &candidates,
        };
        let emergency = step_id(7);
        let upkeep = step_id(6);
        assert_eq!(
            choose_outcome_share(Some(emergency), Some(snapshot), Some(upkeep)),
            OutcomeShareChoice::Emergency(emergency)
        );
        assert_eq!(
            choose_outcome_share(Some(emergency), None, Some(upkeep)),
            OutcomeShareChoice::Emergency(emergency)
        );
    }
}
