//! Scheduling policy for a build supervisor bound to one account
//! (design 59d3cd97, item 1f4cccc9). The supervisor supplies current
//! observations and the outcome of its last station pull. This decision
//! does not reserve capacity, select a packet, or establish launch
//! authority.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::role_standby::Availability;
use crate::station_feed::{FeedReading, may_start};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolIdentity<'a> {
    pub account: &'a str,
    /// Canonical agent id. Resolve the signing identity before planning.
    pub agent: &'a str,
    pub pool: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct Pool<'a> {
    /// Ownership read from the account registry.
    pub owner: PoolIdentity<'a>,
    /// Capacity read from this account's pool.
    pub capacity: usize,
    /// Slots still taken by observed workers or outstanding reservations
    /// for the account, counting a worker and its own reservation once.
    pub occupied: usize,
    pub availability: Availability,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviousPull {
    /// There is no unresolved pull. Re-evaluate a freed slot immediately.
    Reconciled,
    /// The dispatch door returned an empty admissible station.
    Empty { check_at: DateTime<Utc> },
    /// A pull might have claimed work but its outcome has not been read.
    Unread,
    /// A definitive refusal stands until separately resolved.
    Refused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hold {
    AccountUnread,
    WrongAccount,
    AccountResting { until: DateTime<Utc> },
    AccountOff,
    AccountFull,
    FeedUnread,
    FeedFull,
    Empty { check_at: DateTime<Utc> },
    PriorPullUnread,
    PriorPullRefused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// Attempt one ordinary pull at the build station. Before considering
    /// another, reconcile that attempt with the record and read admission
    /// again. The launch adapter remains responsible for serializing
    /// admission if several supervisors share the same feed.
    PullOne,
    Hold(Hold),
}

pub fn decide(
    assigned: PoolIdentity<'_>,
    max_workers: usize,
    pool: Option<&Pool<'_>>,
    gate_feed: Option<&FeedReading>,
    previous: PreviousPull,
    now: DateTime<Utc>,
) -> Decision {
    match previous {
        PreviousPull::Unread => return Decision::Hold(Hold::PriorPullUnread),
        PreviousPull::Refused => return Decision::Hold(Hold::PriorPullRefused),
        PreviousPull::Empty { check_at } if now < check_at => {
            return Decision::Hold(Hold::Empty { check_at });
        }
        PreviousPull::Reconciled | PreviousPull::Empty { .. } => {}
    }
    let Some(pool) = pool else {
        return Decision::Hold(Hold::AccountUnread);
    };
    if pool.owner != assigned
        || [assigned.account, assigned.agent, assigned.pool]
            .into_iter()
            .any(|field| field.trim().is_empty())
    {
        return Decision::Hold(Hold::WrongAccount);
    }
    match pool.availability {
        // A time tells the supervisor when to ask again. Only a new
        // availability observation can reopen the pool.
        Availability::Resting { until } => return Decision::Hold(Hold::AccountResting { until }),
        Availability::Off => return Decision::Hold(Hold::AccountOff),
        Availability::Available => {}
    }
    if pool.occupied >= pool.capacity.min(max_workers) {
        return Decision::Hold(Hold::AccountFull);
    }

    match gate_feed.and_then(checked_feed_verdict) {
        Some(true) => Decision::PullOne,
        Some(false) => Decision::Hold(Hold::FeedFull),
        None => Decision::Hold(Hold::FeedUnread),
    }
}

// D4 uses the station's served verdict. Validate its own accounting
// before trusting it, including each run the aggregate claims to count.
fn checked_feed_verdict(feed: &FeedReading) -> Option<bool> {
    let limit = usize::try_from(feed.limit).ok()?;
    if limit == 0 || !feed.unread.is_empty() || !feed.fed_by.iter().any(|name| name == "build") {
        return None;
    }
    let runs = feed.runs.as_ref()?;
    // The held cars owed a repair are named, never counted (6e5570d0,
    // David's decision_20261207T1805Z): the count is the runs and the
    // depth, and a payload that counted them is one this reader refuses.
    let count = feed.depth?.checked_add(runs.len())?;
    let verdict = feed.may_start?;
    if feed.count != Some(count)
        || feed.room != Some(limit.saturating_sub(count))
        || verdict != may_start(count, feed.limit)
    {
        return None;
    }
    let mut seen = HashSet::with_capacity(runs.len());
    for run in runs {
        let id = Uuid::parse_str(&run.run).ok()?;
        if id.is_nil() || !seen.insert(id) || !feed.fed_by.contains(&run.station) {
            return None;
        }
    }
    Some(verdict)
}
