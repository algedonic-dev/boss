use boss_core::job::{Priority, StepId};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

/// Job metadata key for the company outcome of a backlog item.
pub const KEY: &str = "company_outcome";
/// Classification for work that serves no ranked company outcome.
pub const UPKEEP: &str = "upkeep";

pub(crate) const REGISTRY_PATH: &str = "infra/platform/company-outcomes.toml";
const REGISTRY: &str = include_str!("../../../../infra/platform/company-outcomes.toml");

/// Whether an outcome steers the outcome share now (backlog 4cefcaad,
/// David 2026-12-09). A paused outcome keeps its row and slug, so the
/// items tagged with it keep their tag, and switching it back is its
/// row's `status` line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutcomeStatus {
    #[default]
    Active,
    Paused,
}

/// One row of the compiled outcome registry, as the share and the tag
/// vocabulary read it. Display fields stay with their reader (boss-cli).
#[derive(Debug, Clone, Deserialize)]
pub struct OutcomeRow {
    pub slug: String,
    pub rank: u32,
    #[serde(default)]
    pub status: OutcomeStatus,
}

/// The compiled outcome rows, active ones first and each group in rank
/// order, so a paused outcome ranks after every active one. A registry
/// with no row, a malformed slug, or a repeated slug or rank is an error
/// naming the file, never a partial list.
pub fn compiled() -> Result<Vec<OutcomeRow>, String> {
    #[derive(Deserialize)]
    struct Rows {
        outcome: Vec<OutcomeRow>,
    }
    let mut rows = toml::from_str::<Rows>(REGISTRY)
        .map_err(|error| format!("{REGISTRY_PATH}: {error}"))?
        .outcome;
    if rows.is_empty() {
        return Err(format!("{REGISTRY_PATH}: declares no row"));
    }
    for (index, row) in rows.iter().enumerate() {
        if !is_slug(&row.slug) || row.slug == UPKEEP {
            return Err(format!(
                "{REGISTRY_PATH}: `{}` is not an outcome slug",
                row.slug
            ));
        }
        if rows[..index]
            .iter()
            .any(|earlier| earlier.slug == row.slug || earlier.rank == row.rank)
        {
            return Err(format!(
                "{REGISTRY_PATH}: `{}` repeats a slug or rank {}",
                row.slug, row.rank
            ));
        }
    }
    rows.sort_by_key(|row| (row.status == OutcomeStatus::Paused, row.rank));
    Ok(rows)
}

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
    /// Reviewed ACTIVE outcome slugs in highest-to-lowest order.
    pub rank: &'a [&'a str],
    /// Paused outcome slugs: a build tagged with one takes no outcome
    /// ranking (backlog 4cefcaad). The caller may include eligible paused
    /// builds in its existing upkeep order.
    pub paused: &'a [&'a str],
    /// Eligible builds with outcome tags, including paused tags. The
    /// caller supplies emergencies and upkeep separately.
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
/// A loan offers only the supplied upkeep step; a pause never reorders upkeep.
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

    // Asked through the one reader (car 2b-1 of design 67f17da0; review
    // 1157e2b7, B1): an emergency is the emergency lane's, and an urgent
    // build heads its outcome's — two questions inside one band, each
    // asked by name.
    use boss_core::priority::{is_emergency, is_urgent};
    let mut best = None;
    for build in snapshot.builds {
        if build.outcome == UPKEEP || is_emergency(build.priority) {
            return OutcomeShareChoice::Unavailable;
        }
        if snapshot.paused.contains(&build.outcome) {
            continue;
        }
        let Some(rank) = snapshot
            .rank
            .iter()
            .position(|&outcome| outcome == build.outcome)
        else {
            return OutcomeShareChoice::Unavailable;
        };
        let order = (
            rank,
            !is_urgent(build.priority),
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
                    paused: &[],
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
            paused: &[],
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
            paused: &[],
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
    fn a_paused_emergency_in_the_ranked_snapshot_cannot_authorize_an_upkeep_loan() {
        let candidates = [candidate(1, "paused", Priority::Emergency, 0)];
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            paused: &["paused"],
            builds: &candidates,
        };
        let upkeep = step_id(6);
        assert_eq!(
            choose_outcome_share(None, Some(snapshot), Some(upkeep)),
            OutcomeShareChoice::Unavailable
        );
        assert_eq!(
            choose_outcome_share(Some(candidates[0].step), Some(snapshot), Some(upkeep)),
            OutcomeShareChoice::Emergency(candidates[0].step)
        );
    }

    #[test]
    fn upkeep_in_the_ranked_snapshot_cannot_be_hidden_by_the_paused_list() {
        let candidates = [candidate(1, UPKEEP, Priority::Standard, 0)];
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            paused: &[UPKEEP],
            builds: &candidates,
        };
        assert_eq!(
            choose_outcome_share(None, Some(snapshot), Some(step_id(6))),
            OutcomeShareChoice::Unavailable
        );
    }

    #[test]
    fn outcome_share_preserves_emergency_order_even_when_rank_is_unavailable() {
        let candidates = [candidate(1, "top", Priority::Urgent, 0)];
        let snapshot = OutcomeShareSnapshot {
            rank: &["top"],
            paused: &[],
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

    fn slugs(rows: &[OutcomeRow], status: OutcomeStatus) -> Vec<&str> {
        rows.iter()
            .filter(|row| row.status == status)
            .map(|row| row.slug.as_str())
            .collect()
    }

    /// David, 2026-12-09 (backlog 4cefcaad): the three initiatives are the
    /// only active outcomes, and the four launch outcomes pause with their
    /// rows and slugs kept, ranking after every active one.
    #[test]
    fn the_compiled_registry_ranks_the_initiatives_first_and_pauses_the_rest() {
        let rows = compiled().expect("the compiled outcome registry");
        assert_eq!(
            slugs(&rows, OutcomeStatus::Active),
            [
                "development-station",
                "build-runner",
                "non-code-change-path"
            ]
        );
        assert_eq!(
            slugs(&rows, OutcomeStatus::Paused),
            [
                "public-front-door",
                "marketing-owns-www",
                "product-owns-catalog",
                "wired-and-measured"
            ]
        );
        let order: Vec<_> = rows.iter().map(|row| row.slug.as_str()).collect();
        assert_eq!(&order[..3], slugs(&rows, OutcomeStatus::Active).as_slice());
    }

    #[test]
    fn a_paused_outcomes_item_takes_no_outcome_share_and_an_active_ones_does() {
        let rows = compiled().expect("the compiled outcome registry");
        let rank = slugs(&rows, OutcomeStatus::Active);
        let paused = slugs(&rows, OutcomeStatus::Paused);
        let upkeep = step_id(9);
        // An urgent, older build tagged with a paused outcome is not
        // outcome work: alone, the slot lends itself to upkeep. Beside
        // it, a newer standard build of an active outcome is ranked.
        let old = candidate(1, "public-front-door", Priority::Urgent, 0);
        let active = candidate(2, "non-code-change-path", Priority::Standard, 5);
        let alone = [old];
        let both = [old, active];
        let select = |builds: &[OutcomeBuild<'static>]| {
            choose_outcome_share(
                None,
                Some(OutcomeShareSnapshot {
                    rank: &rank,
                    paused: &paused,
                    builds,
                }),
                Some(upkeep),
            )
        };
        assert_eq!(select(&alone), OutcomeShareChoice::LendToUpkeep(upkeep));
        assert_eq!(select(&both), OutcomeShareChoice::Ranked(active.step));
    }
}
