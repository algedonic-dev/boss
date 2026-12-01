//! Decide a temporary role assignment from a versioned standby row and
//! the account registry's observations. The caller reads the account
//! and audit records and applies the decision through the role protocol.

use std::num::NonZeroU32;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleStandbyPolicy {
    pub version: NonZeroU32,
    pub role: String,
    pub primary_agent: String,
    pub eligible_provider: String,
    /// Registry agent IDs in precedence order.
    pub standby_agents: Vec<String>,
}

/// A read of the account pool, supplied by the caller. An unread account
/// is represented by an absent observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    Resting { until: DateTime<Utc> },
    Off,
}

#[derive(Clone, Copy)]
pub struct AgentAccount<'a> {
    pub agent: &'a str,
    pub account: &'a str,
    pub provider: &'a str,
    pub availability: Availability,
    /// The caller's positive review-independence judgement for this role.
    pub preserves_review_independence: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ActingStandby {
    pub role: String,
    pub policy_version: NonZeroU32,
    pub acting_for: String,
    pub primary_account: String,
    pub acting_agent: String,
    pub standby_account: String,
    pub return_at: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoleDecision<'a> {
    Keep,
    Shift(ActingStandby),
    HandBack {
        assignment: &'a ActingStandby,
        act_ids: &'a [Uuid],
    },
}

fn account_for<'a>(accounts: &'a [AgentAccount<'_>], agent: &str) -> Option<&'a AgentAccount<'a>> {
    let mut matching = accounts.iter().filter(|account| account.agent == agent);
    let first = matching.next()?;
    (matching.next().is_none() && !first.account.is_empty()).then_some(first)
}

/// `act_ids` is the ordered, complete audit read for `current`. A missing
/// read keeps the acting assignment, while a complete empty read allows
/// handback with zero acts. A reset time alone is insufficient evidence
/// that the primary account is available.
pub fn decide<'a>(
    policy: &RoleStandbyPolicy,
    accounts: &[AgentAccount<'_>],
    current: Option<&'a ActingStandby>,
    act_ids: Option<&'a [Uuid]>,
    now: DateTime<Utc>,
) -> RoleDecision<'a> {
    if let Some(assignment) = current {
        if assignment.role == policy.role
            && now >= assignment.return_at
            && account_for(accounts, &assignment.acting_for).is_some_and(|account| {
                account.account == assignment.primary_account
                    && account.availability == Availability::Available
            })
            && let Some(act_ids) = act_ids
        {
            return RoleDecision::HandBack {
                assignment,
                act_ids,
            };
        }
        return RoleDecision::Keep;
    }

    let Some(primary) = account_for(accounts, &policy.primary_agent) else {
        return RoleDecision::Keep;
    };
    let Availability::Resting { until } = primary.availability else {
        return RoleDecision::Keep;
    };
    if now >= until {
        return RoleDecision::Keep;
    }

    let standby = policy.standby_agents.iter().find_map(|agent| {
        account_for(accounts, agent).filter(|account| {
            account.agent != primary.agent
                && account.account != primary.account
                && account.provider == policy.eligible_provider
                && account.availability == Availability::Available
                && account.preserves_review_independence
        })
    });
    match standby {
        None => RoleDecision::Keep,
        Some(standby) => RoleDecision::Shift(ActingStandby {
            role: policy.role.clone(),
            policy_version: policy.version,
            acting_for: primary.agent.to_owned(),
            primary_account: primary.account.to_owned(),
            acting_agent: standby.agent.to_owned(),
            standby_account: standby.account.to_owned(),
            return_at: until,
        }),
    }
}

#[cfg(test)]
mod tests;
