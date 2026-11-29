//! Pool admissibility through bound executors (2ae53ee2, design 2dd0daf0
//! delivery 2: "account condition projects onto its affected executor(s),
//! then onto pool effective admissibility"). Pure and inert: it reads one
//! ledger `PoolRoom` (692c72b0) beside explicitly bound executor readings and
//! says whether any account can use that room. It claims nothing, writes
//! nothing, resolves no binding from a model class and grants no admission;
//! the claim door still decides atomically, and actor, budget and physical
//! limits still bind lower.

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{Binding, Condition, Reading, reading};
use crate::flow_resources::Amount;
use crate::resource_occupancy::PoolRoom;

/// Same bound as the observation scope and the occupancy snapshot.
const MAX_EXECUTORS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PoolCondition {
    /// A known ledger line and at least one bound executor reading usable.
    Admissible,
    /// Every bound executor carries an observed stop (exhausted, unavailable
    /// or administratively held): the pool is stopped, not idle.
    Stopped,
    /// No usable executor and something unread, unbound or expired.
    Unknown,
}

/// One explicitly bound executor and its reading. The caller resolves the
/// binding from registry data; this module never infers it.
#[derive(Debug, Clone, Serialize)]
pub struct ExecutorReading {
    pub binding: Binding,
    pub reading: Reading,
}

#[derive(Debug, Clone, Serialize)]
pub struct PoolAdmissibility {
    pub pool_key: String,
    pub condition: PoolCondition,
    pub reason: String,
    /// Ledger room usable through a usable executor; zero unless admissible.
    /// An explanation, never an admission promise.
    pub admissible_room: Amount,
    /// The ledger's own line room, kept beside the condition so a stopped
    /// pool with room reads as stopped rather than free.
    pub ledger_room: Option<Amount>,
    /// Every bound executor in binding order, each with its original reading.
    pub executors: Vec<ExecutorReading>,
}

/// Project one ledger room through its bound executors. Only a known line
/// room AND a usable executor admit; an empty, unread or expired answer is
/// unknown, never free (2ae53ee2: "a coordinator whose account dies empties
/// its pool silently"). One actor bound twice is ambiguous and refuses, as
/// does a reading carrying another binding's observation.
///
/// Judge each original at the caller's shared snapshot time. An earlier
/// reading can expire while the caller gathers the other pool inputs.
pub fn project(
    room: &PoolRoom,
    mut executors: Vec<ExecutorReading>,
    now: DateTime<Utc>,
) -> Result<PoolAdmissibility, &'static str> {
    if executors.len() > MAX_EXECUTORS {
        return Err("pool executors exceed their binding bound");
    }
    if executors.iter().any(|e| {
        e.reading
            .observation
            .as_ref()
            .is_some_and(|o| o.binding != e.binding)
    }) {
        return Err("pool executor reading answers a different binding");
    }
    executors.sort_by(|a, b| a.binding.cmp(&b.binding));
    if executors
        .windows(2)
        .any(|pair| pair[0].binding.actor == pair[1].binding.actor)
    {
        return Err("pool executor binding is ambiguous for its actor");
    }
    for executor in &mut executors {
        // Keep the original explanation of an absent, unknown reading.
        if executor.reading.observation.is_some()
            || executor.reading.condition != Condition::Unknown
        {
            executor.reading = reading(executor.reading.observation.take(), now);
        }
    }
    let conditions: Vec<_> = executors.iter().map(|e| e.reading.condition).collect();
    let (condition, reason) = if let Some(reason) = room.unavailable {
        (PoolCondition::Unknown, reason)
    } else if room.line_room.is_none() {
        (PoolCondition::Unknown, "station-line-unavailable")
    } else if conditions.is_empty() {
        (PoolCondition::Unknown, "no-bound-executor")
    } else if conditions.contains(&Condition::Usable) {
        (PoolCondition::Admissible, "usable-executor")
    } else if conditions.iter().all(|c| {
        matches!(
            c,
            Condition::Exhausted | Condition::Unavailable | Condition::AdministrativelyHeld
        )
    }) {
        (PoolCondition::Stopped, "every-executor-stopped")
    } else {
        (PoolCondition::Unknown, "executor-condition-unknown")
    };
    let admissible_room = match (condition, &room.line_room) {
        (PoolCondition::Admissible, Some(line_room)) => line_room.clone(),
        _ => Amount::zero(),
    };
    Ok(PoolAdmissibility {
        pool_key: room.pool_key.clone(),
        condition,
        reason: reason.into(),
        admissible_room,
        ledger_room: room.line_room.clone(),
        executors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_condition::{
        BindingScope, Evidence, Observation, ObservationFact, Projection,
    };
    use chrono::{TimeZone, Utc};

    fn at(seconds: i64) -> chrono::DateTime<Utc> {
        Utc.timestamp_opt(seconds, 0).unwrap()
    }

    fn binding(actor: &str, account: &str) -> Binding {
        Binding::new(actor, account, "harness", "generation-1").unwrap()
    }

    fn observation(binding: &Binding, condition: Condition) -> Observation {
        Observation::new(ObservationFact {
            id: uuid::Uuid::from_u128(1),
            binding: binding.clone(),
            revision: 1,
            condition,
            reason: "provider-observation".into(),
            evidence: Evidence::new(uuid::Uuid::from_u128(100), "a".repeat(64)).unwrap(),
            observer: "automation:backend-observer".into(),
            observer_generation: "observer-generation-1".into(),
            observed_at: at(100),
            valid_until: at(200),
            retry_at: None,
        })
        .unwrap()
    }

    /// Read each binding through the landed projection, so these tests use
    /// the same expiry and scope rules a caller would.
    fn readings(
        observed: &[(Binding, Option<Condition>)],
        now: chrono::DateTime<Utc>,
    ) -> Vec<ExecutorReading> {
        let scope = BindingScope::new(observed.iter().map(|(b, _)| b.clone())).unwrap();
        let projection = observed
            .iter()
            .filter_map(|(b, c)| c.map(|c| observation(b, c)))
            .try_fold(Projection::new(scope), |p, o| p.apply(o))
            .unwrap();
        observed
            .iter()
            .map(|(b, _)| ExecutorReading {
                binding: b.clone(),
                reading: projection.read(b, now),
            })
            .collect()
    }

    fn room(line_room: Option<&str>, unavailable: Option<&'static str>) -> PoolRoom {
        PoolRoom {
            pool_key: "robots:opus".into(),
            pool: None,
            held: Amount::zero(),
            unreserved: line_room.map(|r| Amount::parse(r).unwrap()),
            unavailable,
            line: Vec::new(),
            line_room: line_room.map(|r| Amount::parse(r).unwrap()),
        }
    }

    fn six() -> Amount {
        Amount::parse("6").unwrap()
    }

    #[test]
    fn an_exhausted_account_leaves_the_pool_admissible_through_another_account() {
        let a = binding("agent-claude", "account-a");
        let b = binding("agent-claude-b", "account-b");
        let held = readings(
            &[
                (a.clone(), Some(Condition::Exhausted)),
                (b.clone(), Some(Condition::Usable)),
            ],
            at(150),
        );
        let p = project(&room(Some("6"), None), held, at(150)).unwrap();
        assert_eq!(p.condition, PoolCondition::Admissible);
        assert_eq!(p.admissible_room, six());
        let a_row = p.executors.iter().find(|e| e.binding == a).unwrap();
        assert_eq!(a_row.reading.condition, Condition::Exhausted);
    }

    #[test]
    fn the_only_account_exhausted_is_a_stopped_pool_not_an_idle_one() {
        let a = binding("agent-claude", "account-a");
        let p = project(
            &room(Some("6"), None),
            readings(&[(a.clone(), Some(Condition::Exhausted))], at(150)),
            at(150),
        )
        .unwrap();
        assert_eq!(p.condition, PoolCondition::Stopped);
        assert_eq!(p.reason, "every-executor-stopped");
        assert!(p.admissible_room.is_zero());
        assert_eq!(p.ledger_room, Some(six()));
        assert_eq!(
            p.executors[0]
                .reading
                .observation
                .as_ref()
                .unwrap()
                .condition(),
            Condition::Exhausted
        );
    }

    #[test]
    fn stopped_and_held_mix_still_stops_but_an_unread_account_is_unknown() {
        let a = binding("agent-claude", "account-a");
        let b = binding("agent-claude-b", "account-b");
        let stopped = project(
            &room(Some("6"), None),
            readings(
                &[
                    (a.clone(), Some(Condition::Unavailable)),
                    (b.clone(), Some(Condition::AdministrativelyHeld)),
                ],
                at(150),
            ),
            at(150),
        )
        .unwrap();
        assert_eq!(stopped.condition, PoolCondition::Stopped);
        let unread = project(
            &room(Some("6"), None),
            readings(&[(a, Some(Condition::Exhausted)), (b, None)], at(150)),
            at(150),
        )
        .unwrap();
        assert_eq!(unread.condition, PoolCondition::Unknown);
        assert_eq!(unread.reason, "executor-condition-unknown");
        assert!(unread.admissible_room.is_zero());
    }

    #[test]
    fn an_expired_usable_reading_admits_nothing() {
        let b = binding("agent-claude-b", "account-b");
        let p = project(
            &room(Some("6"), None),
            readings(&[(b, Some(Condition::Usable))], at(200)),
            at(200),
        )
        .unwrap();
        assert_eq!(p.condition, PoolCondition::Unknown);
        assert!(p.admissible_room.is_zero());
    }

    #[test]
    fn pool_projection_requalifies_cached_readings_at_its_snapshot_time() {
        let b = binding("agent-claude-b", "account-b");
        let cached = readings(&[(b, Some(Condition::Usable))], at(150));
        assert_eq!(cached[0].reading.condition, Condition::Usable);

        // At the pool view's time (200), the cached usable answer has expired.
        let p = project(&room(Some("6"), None), cached.clone(), at(200)).unwrap();
        assert_eq!(p.condition, PoolCondition::Unknown);
        assert!(p.admissible_room.is_zero());
        assert_eq!(p.ledger_room, Some(six()));
        assert_eq!(p.executors[0].reading.reason, "observation-expired");
        assert_eq!(
            p.executors[0]
                .reading
                .observation
                .as_ref()
                .unwrap()
                .condition(),
            Condition::Usable
        );

        let before_observation = project(&room(Some("6"), None), cached, at(99)).unwrap();
        assert_eq!(before_observation.condition, PoolCondition::Unknown);
        assert_eq!(
            before_observation.executors[0].reading.reason,
            "observation-from-future"
        );
    }

    #[test]
    fn a_known_condition_without_an_observation_supplies_no_room() {
        let b = binding("agent-claude-b", "account-b");
        let supplied = ExecutorReading {
            binding: b,
            reading: Reading {
                condition: Condition::Usable,
                reason: "unqualified-summary".into(),
                observation: None,
            },
        };

        let p = project(&room(Some("6"), None), vec![supplied], at(150)).unwrap();
        assert_eq!(p.condition, PoolCondition::Unknown);
        assert!(p.admissible_room.is_zero());
        assert_eq!(p.executors[0].reading.reason, "binding-unobserved");
    }

    #[test]
    fn no_bound_executor_is_unknown_never_a_free_count() {
        let p = project(&room(Some("6"), None), Vec::new(), at(150)).unwrap();
        assert_eq!(p.condition, PoolCondition::Unknown);
        assert_eq!(p.reason, "no-bound-executor");
        assert!(p.admissible_room.is_zero());
        assert_eq!(p.ledger_room, Some(six()));
    }

    #[test]
    fn an_unavailable_ledger_admits_nothing_even_through_a_usable_account() {
        let b = binding("agent-claude-b", "account-b");
        let usable = || readings(&[(b.clone(), Some(Condition::Usable))], at(150));
        let unknown = project(&room(None, Some("capacity-unknown")), usable(), at(150)).unwrap();
        assert_eq!(unknown.condition, PoolCondition::Unknown);
        assert_eq!(unknown.reason, "capacity-unknown");
        assert!(unknown.admissible_room.is_zero());
        let lineless = project(&room(None, None), usable(), at(150)).unwrap();
        assert_eq!(lineless.condition, PoolCondition::Unknown);
        assert_eq!(lineless.reason, "station-line-unavailable");
    }

    #[test]
    fn a_full_ledger_is_admissible_with_no_room() {
        let b = binding("agent-claude-b", "account-b");
        let p = project(
            &room(Some("0"), None),
            readings(&[(b, Some(Condition::Usable))], at(150)),
            at(150),
        )
        .unwrap();
        assert_eq!(p.condition, PoolCondition::Admissible);
        assert!(p.admissible_room.is_zero());
    }

    #[test]
    fn the_projection_is_independent_of_supplied_order() {
        let a = binding("agent-claude", "account-a");
        let b = binding("agent-claude-b", "account-b");
        let forward = readings(
            &[
                (a.clone(), Some(Condition::Exhausted)),
                (b.clone(), Some(Condition::Usable)),
            ],
            at(150),
        );
        let reversed: Vec<_> = forward.iter().cloned().rev().collect();
        let one = project(&room(Some("6"), None), forward, at(150)).unwrap();
        let two = project(&room(Some("6"), None), reversed, at(150)).unwrap();
        assert_eq!(
            serde_json::to_value(&one).unwrap(),
            serde_json::to_value(&two).unwrap()
        );
    }

    #[test]
    fn an_ambiguous_or_mismatched_binding_refuses() {
        let a = binding("agent-claude", "account-a");
        let a2 = binding("agent-claude", "account-b");
        let both = readings(
            &[
                (a.clone(), Some(Condition::Usable)),
                (a2, Some(Condition::Usable)),
            ],
            at(150),
        );
        assert!(project(&room(Some("6"), None), both, at(150)).is_err());
        let mut swapped = readings(&[(a, Some(Condition::Usable))], at(150));
        swapped[0].binding = binding("agent-claude-b", "account-b");
        assert!(project(&room(Some("6"), None), swapped, at(150)).is_err());
    }
}
