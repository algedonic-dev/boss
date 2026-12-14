//! Durable transitions for one account's station pull (design 59d3cd97).
//! A store must compare and set the journal while serializing admission
//! across pools against the same feed. Only the caller that commits a new
//! pending entry can attempt that pull. A restored pending entry requires
//! reconciliation with the record before any further pull.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::build_pool_plan::{Decision, Hold, Pool, PoolIdentity, PreviousPull, decide};
use crate::station_claim::SelectionReceipt;
use crate::station_feed::{FeedReading, may_start};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PullJournal {
    account: String,
    agent: String,
    pool: String,
    attempt: u64,
    state: State,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum State {
    Reconciled {
        run: Option<Uuid>,
    },
    Pending,
    NativePending {
        #[serde(deserialize_with = "non_nil_request")]
        request_id: Uuid,
    },
    Empty {
        check_at: DateTime<Utc>,
    },
    Refused,
}

/// A saved native reservation names a real request. A nil one could never
/// be matched by a receipt, so it would hold its slot forever; the record
/// refuses it on load as reserve_for_request refuses it on write (landed
/// review of car 0aa70260, finding F2).
fn non_nil_request<'de, D>(deserializer: D) -> Result<Uuid, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let request_id = Uuid::deserialize(deserializer)?;
    if request_id.is_nil() {
        return Err(serde::de::Error::custom(
            "a native pending pull names a non-nil request",
        ));
    }
    Ok(request_id)
}

#[derive(Clone, Copy, Debug)]
pub struct Admission<'a> {
    pub max_workers: usize,
    pub pool: Option<&'a Pool<'a>>,
    pub feed: Option<&'a FeedReading>,
    /// Reservations across all pools sharing this feed whose charges are
    /// absent from its observed count. Read these with the feed under the
    /// same serialization used to commit the next reservation.
    pub uncounted_reservations: Option<usize>,
    pub now: DateTime<Utc>,
}

/// A definitive outcome for one pull. The native constructor reads the
/// request from the station's evidence. A caller cannot fill the request
/// from its journal using the legacy constructor (landed review 490c6c68).
#[derive(Clone, Copy, Debug)]
pub struct PullReceipt<'a> {
    owner: PoolIdentity<'a>,
    attempt: u64,
    request: Option<Uuid>,
    outcome: PullOutcome,
}

/// A trusted accounting read names the run and the claim it accounts for
/// in the pool and feed, or confirms that run has finished without a charge.
#[derive(Clone, Copy, Debug)]
pub struct AccountedClaim {
    pub run: Uuid,
    pub job: Uuid,
    pub step: Uuid,
}

impl<'a> PullReceipt<'a> {
    /// Reconcile a pull made before the station recorded request IDs.
    pub fn legacy(owner: PoolIdentity<'a>, attempt: u64, outcome: PullOutcome) -> Self {
        Self {
            owner,
            attempt,
            request: None,
            outcome,
        }
    }

    /// Read identity and disposition from the original returned by the
    /// build station. The caller supplies the qualified canonical pool
    /// owner and reads both artifacts through their trusted sources. An
    /// absent original cannot settle a native reservation, even if a
    /// fresh pull reports an empty station: only the station's recorded
    /// Empty original for the request settles it to Empty.
    pub fn from_native(
        owner: PoolIdentity<'a>,
        attempt: u64,
        selection: &SelectionReceipt,
        accounted: Option<AccountedClaim>,
    ) -> Result<Self, Block> {
        let request = receipt_uuid(selection, "/request_id").ok_or(Block::WrongRequest)?;
        if selection["actor"] != owner.agent {
            return Err(Block::WrongOwner);
        }
        if selection["version"] != 2
            || selection["station"]["name"] != "build"
            || receipt_uuid(selection, "/event_id").is_none()
        {
            return Err(Block::InvalidSelection);
        }
        // An empty station settles on the station's own Empty original
        // for this request, never on a fresh 204 (design ecc45bb1 Q1,
        // item 2ae53ee2). It names no packet and accounts no claim, and
        // the next pull waits for the `check_at` the station wrote from
        // its policy, not for a runner constant.
        if selection.get("outcome") == Some(&serde_json::json!("empty")) {
            if !selection.is_empty_pull() || accounted.is_some() {
                return Err(Block::InvalidSelection);
            }
            let check_at = selection["check_at"]
                .as_str()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .ok_or(Block::InvalidSelection)?
                .with_timezone(&Utc);
            return Ok(Self {
                owner,
                attempt,
                request: Some(request),
                outcome: PullOutcome::Empty { check_at },
            });
        }
        let job = receipt_uuid(selection, "/selected/job_id").ok_or(Block::WrongClaim)?;
        let step = receipt_uuid(selection, "/selected/step_id").ok_or(Block::WrongClaim)?;

        let (record, outcome) = match (
            selection.get("outcome"),
            selection.get("claimed_step"),
            selection.get("refused_step"),
        ) {
            (None, Some(record), None)
                if record["status"] == "active" && record["assignee_id"] == owner.agent =>
            {
                let claim = accounted
                    .filter(|claim| !claim.run.is_nil())
                    .ok_or(Block::MissingRun)?;
                if claim.job != job || claim.step != step {
                    return Err(Block::WrongClaim);
                }
                (record, PullOutcome::ClaimAccounted { run: claim.run })
            }
            (Some(outcome), None, Some(record))
                if outcome == "resource-refused"
                    && record["status"] == "ready"
                    && selection["refusal"].is_object()
                    && accounted.is_none() =>
            {
                (record, PullOutcome::Refused)
            }
            _ => return Err(Block::InvalidSelection),
        };
        if receipt_uuid(record, "/job_id") != Some(job) || receipt_uuid(record, "/id") != Some(step)
        {
            return Err(Block::WrongClaim);
        }
        Ok(Self {
            owner,
            attempt,
            request: Some(request),
            outcome,
        })
    }
}

fn receipt_uuid(value: &serde_json::Value, path: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(value.pointer(path)?.as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

#[derive(Clone, Copy, Debug)]
pub enum PullOutcome {
    /// The record identifies the run and establishes that it is accounted
    /// for in the pool and feed, or has finished without a remaining charge.
    ClaimAccounted {
        run: Uuid,
    },
    Empty {
        check_at: DateTime<Utc>,
    },
    Refused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Block {
    Plan(Hold),
    WrongOwner,
    WrongAttempt,
    WrongRequest,
    WrongClaim,
    InvalidSelection,
    AttemptExhausted,
    MissingRun,
}

impl PullJournal {
    /// Bootstrap only when the store confirms no journal exists for this
    /// identity. An unreadable record must hold admission.
    pub fn new(owner: PoolIdentity<'_>) -> Self {
        Self {
            account: owner.account.into(),
            agent: owner.agent.into(),
            pool: owner.pool.into(),
            attempt: 0,
            state: State::Reconciled { run: None },
        }
    }

    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.state, State::Pending | State::NativePending { .. })
    }

    /// The native receipt lookup key survives a restart with the reservation.
    pub fn pending_request_id(&self) -> Option<Uuid> {
        match self.state {
            State::NativePending { request_id } => Some(request_id),
            _ => None,
        }
    }

    /// Propose the next journal entry. Until the store commits it, this
    /// is only a proposal. The commit also reserves the corresponding
    /// account slot and feed slot until reconciliation.
    pub fn reserve(
        &self,
        assigned: PoolIdentity<'_>,
        observed: Admission<'_>,
    ) -> Result<Self, Block> {
        self.verify_owner(assigned)?;
        let previous = match self.state {
            State::Reconciled { .. } => PreviousPull::Reconciled,
            State::Pending | State::NativePending { .. } => PreviousPull::Unread,
            State::Empty { check_at } => PreviousPull::Empty { check_at },
            State::Refused => PreviousPull::Refused,
        };
        if let Decision::Hold(reason) = decide(
            assigned,
            observed.max_workers,
            observed.pool,
            observed.feed,
            previous,
            observed.now,
        ) {
            return Err(Block::Plan(reason));
        }
        let (Some(feed), Some(reservations)) = (observed.feed, observed.uncounted_reservations)
        else {
            return Err(Block::Plan(Hold::FeedUnread));
        };
        let count = feed.count.ok_or(Block::Plan(Hold::FeedUnread))?;
        if !may_start(count.saturating_add(reservations), feed.limit) {
            return Err(Block::Plan(Hold::FeedFull));
        }
        let attempt = self.attempt.checked_add(1).ok_or(Block::AttemptExhausted)?;
        Ok(Self {
            attempt,
            state: State::Pending,
            ..self.clone()
        })
    }

    /// Reserve using a fresh native station request UUID. The store commits
    /// this entry before the caller sends that same UUID to the station.
    pub fn reserve_for_request(
        &self,
        assigned: PoolIdentity<'_>,
        observed: Admission<'_>,
        request_id: Uuid,
    ) -> Result<Self, Block> {
        if request_id.is_nil() {
            return Err(Block::WrongRequest);
        }
        Ok(Self {
            state: State::NativePending { request_id },
            ..self.reserve(assigned, observed)?
        })
    }

    /// Settle the outstanding attempt with the receipt the record returned.
    /// The receipt's request must be the one this journal saved: a native
    /// reservation needs its own request UUID, a legacy one needs none, and
    /// a missing or mismatched request leaves the reservation in place.
    pub fn reconcile(
        &self,
        assigned: PoolIdentity<'_>,
        receipt: PullReceipt<'_>,
    ) -> Result<Self, Block> {
        self.verify_owner(assigned)?;
        self.verify_owner(receipt.owner)?;
        if !self.is_pending() || self.attempt == 0 || receipt.attempt != self.attempt {
            return Err(Block::WrongAttempt);
        }
        // A saved request is never nil (reserve_for_request and the load
        // both refuse it), so equality alone refuses a nil receipt too.
        if self.pending_request_id() != receipt.request {
            return Err(Block::WrongRequest);
        }
        let state = match receipt.outcome {
            PullOutcome::ClaimAccounted { run } if run.is_nil() => return Err(Block::MissingRun),
            PullOutcome::ClaimAccounted { run } => State::Reconciled { run: Some(run) },
            PullOutcome::Empty { check_at } => State::Empty { check_at },
            PullOutcome::Refused => State::Refused,
        };
        Ok(Self {
            state,
            ..self.clone()
        })
    }

    fn verify_owner(&self, owner: PoolIdentity<'_>) -> Result<(), Block> {
        if owner.account != self.account
            || owner.agent != self.agent
            || owner.pool != self.pool
            || [owner.account, owner.agent, owner.pool]
                .into_iter()
                .any(|field| field.trim().is_empty())
        {
            return Err(Block::WrongOwner);
        }
        Ok(())
    }
}
