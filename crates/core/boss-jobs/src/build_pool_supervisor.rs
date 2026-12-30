//! Durable transitions for one account's station pull (design 59d3cd97).
//! A store must compare and set the journal while serializing admission
//! across pools against the same feed. Only the caller that commits a new
//! pending entry can attempt that pull. A restored pending entry requires
//! reconciliation with the record before any further pull.
//!
//! HOW EACH STATE ENDS (design cccd9440, item 6175feff). A pending pull
//! ends only on the station's own receipt for its request, whatever its
//! age. One the station holds no receipt for is sent again under the same
//! request ([`crate::build_pool_runner::Tick::Resent`]), which gets it
//! one. The station refusing ONE send before it commits is no receipt: it
//! stores nothing, and another send of the request can still claim. To
//! end a pull without sending it needs the terminal fence of design
//! 73e6ed27. Empty and Refused claimed nothing and hold no slot, so each ends
//! at the recheck its receipt gives, when the next pull is judged by the
//! station again. Past it a runner still waits while it sees the pull's
//! robot running ([`crate::build_pool_runner::Tick::StillRunning`]), but
//! not for one whose end nobody can tell. The receipt that settled a pull
//! settles it again to the same journal, so a write replayed after a
//! crash is no error.

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agent_runs::claim_request::CLAIM_REQUEST_KEY;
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
    /// The refusals the latest pulls ended on, when the last one did.
    refusals: Option<Refusals>,
}

/// Each settled state keeps the request that settled it, so a replay of
/// its receipt is told from another's.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum State {
    Reconciled {
        /// `None` until a first pull settles.
        request_id: Option<Uuid>,
        run: Option<Uuid>,
    },
    NativePending {
        #[serde(deserialize_with = "non_nil_request")]
        request_id: Uuid,
        reserved_at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_resend_at: Option<DateTime<Utc>>,
    },
    Empty {
        request_id: Uuid,
        check_at: DateTime<Utc>,
    },
    Refused {
        request_id: Uuid,
        check_at: DateTime<Utc>,
        refusal_event: Uuid,
    },
}

/// How many refusals in a row of one resource a person is told of: "a
/// third consecutive refusal of the same resource files one alarm"
/// (design cccd9440 D1 and Q1).
const REFUSALS_THAT_ALARM: usize = 3;

/// Pulls in a row that the station refused for one resource.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Refusals {
    /// The resource pool the station named.
    pub resource: String,
    pub consecutive: u64,
    /// The station's own events of the first three and no later one, so
    /// the record stays bounded and an alarm's words do not move.
    pub events: Vec<Uuid>,
}

impl Refusals {
    /// The streak with one more refusal: a new one when the last was of
    /// another resource.
    fn and(last: Option<&Self>, refusal: &ResourceRefusal) -> Self {
        let mut streak = last
            .filter(|last| last.resource == refusal.resource)
            .cloned()
            .unwrap_or_else(|| Self {
                resource: refusal.resource.clone(),
                consecutive: 0,
                events: Vec::new(),
            });
        streak.consecutive = streak.consecutive.saturating_add(1);
        if streak.events.len() < REFUSALS_THAT_ALARM {
            streak.events.push(refusal.event);
        }
        streak
    }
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

impl Admission<'_> {
    pub(crate) fn check(
        self,
        owner: PoolIdentity<'_>,
        previous: PreviousPull,
    ) -> Result<(), Block> {
        if let Decision::Hold(reason) = decide(
            owner,
            self.max_workers,
            self.pool,
            self.feed,
            previous,
            self.now,
        ) {
            return Err(Block::Plan(reason));
        }
        let (Some(feed), Some(reservations)) = (self.feed, self.uncounted_reservations) else {
            return Err(Block::Plan(Hold::FeedUnread));
        };
        let count = feed.count.ok_or(Block::Plan(Hold::FeedUnread))?;
        if !may_start(count.saturating_add(reservations), feed.limit) {
            return Err(Block::Plan(Hold::FeedFull));
        }
        Ok(())
    }
}

/// A definitive outcome for one pull. Its one constructor reads the
/// request from the station's evidence, so a caller cannot fill it from
/// its journal (landed review 490c6c68).
#[derive(Clone, Debug)]
pub struct PullReceipt<'a> {
    owner: PoolIdentity<'a>,
    attempt: u64,
    request: Uuid,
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
    /// What the station's answer ends this pull as.
    pub fn outcome(&self) -> &PullOutcome {
        &self.outcome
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
        Self::from_selection(owner, attempt, selection, accounted, false)
    }

    /// The served packet and its whole run list show a stamped claim was
    /// given back without a run. Only the runner can apply this receipt,
    /// once the launcher's end also precedes those reads (928cb553 D4).
    pub(crate) fn from_given_back(
        owner: PoolIdentity<'a>,
        attempt: u64,
        selection: &SelectionReceipt,
    ) -> Result<Self, Block> {
        Self::from_selection(owner, attempt, selection, None, true)
    }

    fn from_selection(
        owner: PoolIdentity<'a>,
        attempt: u64,
        selection: &SelectionReceipt,
        accounted: Option<AccountedClaim>,
        given_back: bool,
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
                request,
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
                if receipt_uuid(record, "/job_id") != Some(job)
                    || receipt_uuid(record, "/id") != Some(step)
                {
                    return Err(Block::WrongClaim);
                }
                let outcome = match accounted.filter(|claim| !claim.run.is_nil()) {
                    Some(claim) if claim.job == job && claim.step == step => {
                        PullOutcome::ClaimAccounted { run: claim.run }
                    }
                    Some(_) => return Err(Block::WrongClaim),
                    None if given_back
                        && record["metadata"][CLAIM_REQUEST_KEY].as_str()
                            == Some(request.to_string().as_str()) =>
                    {
                        PullOutcome::ClaimGivenBack
                    }
                    None => return Err(Block::MissingRun),
                };
                (record, outcome)
            }
            (Some(outcome), None, Some(record))
                if outcome == "resource-refused"
                    && record["status"] == "ready"
                    && selection["refusal"].is_object()
                    && accounted.is_none() =>
            {
                (record, PullOutcome::Refused(resource_refusal(selection)?))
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
            request,
            outcome,
        })
    }
}

/// What a resource-refused original refused, and when to ask again: the
/// instant it was judged plus the interval the station row it was judged
/// by gives an Empty pull. The station's refusal names no time of its
/// own. An original that lacks any part leaves the pull held, because a
/// recheck of the runner's own would be a number nobody declared (rule
/// 33fbff95); a row that states no interval is said as that, not as a
/// malformed receipt (review 55494083 F2).
fn resource_refusal(selection: &SelectionReceipt) -> Result<ResourceRefusal, Block> {
    let interval = &selection["station"]["empty_recheck_minutes"];
    if interval.is_null() {
        return Err(Block::NoRecheckInterval);
    }
    let read = || {
        let resource = selection["refusal"]["pool"].as_str()?;
        let minutes = interval.as_i64()?;
        let judged_at = DateTime::parse_from_rfc3339(selection["selected_at"].as_str()?).ok()?;
        let check_at = judged_at
            .with_timezone(&Utc)
            .checked_add_signed(TimeDelta::try_minutes(minutes)?)?;
        (minutes > 0 && !resource.trim().is_empty()).then_some(ResourceRefusal {
            resource: resource.into(),
            event: receipt_uuid(selection, "/event_id")?,
            check_at,
        })
    };
    read().ok_or(Block::InvalidSelection)
}

fn receipt_uuid(value: &serde_json::Value, path: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(value.pointer(path)?.as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

/// The station refused the claim a resource, and claimed nothing.
#[derive(Clone, Debug)]
pub struct ResourceRefusal {
    /// The resource pool it named.
    pub resource: String,
    /// The station's event for the refusal.
    pub event: Uuid,
    pub check_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub enum PullOutcome {
    /// The record identifies the run and establishes that it is accounted
    /// for in the pool and feed, or has finished without a remaining charge.
    ClaimAccounted {
        run: Uuid,
    },
    /// The original's stamped claim is gone and no run cites it.
    ClaimGivenBack,
    Empty {
        check_at: DateTime<Utc>,
    },
    Refused(ResourceRefusal),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Block {
    Plan(Hold),
    WrongOwner,
    WrongAttempt,
    WrongRequest,
    WrongClaim,
    InvalidSelection,
    /// A resource refusal judged by a station row that declares no
    /// `empty_recheck_minutes`, so nothing says when to ask again.
    NoRecheckInterval,
    AttemptExhausted,
    MissingRun,
}

impl PullJournal {
    /// Bootstrap only when the store confirms no journal exists for this
    /// identity. An unreadable record must hold admission.
    /// Start the launcher ledger with the journal: both use the same
    /// attempt numbers. A ledger that already holds starts means this
    /// journal was lost, and the runner then starts nothing
    /// ([`crate::build_pool_runner::Tick::JournalLost`]). Restore the
    /// matching journal and ledger together when resuming a runner.
    pub fn new(owner: PoolIdentity<'_>) -> Self {
        Self {
            account: owner.account.into(),
            agent: owner.agent.into(),
            pool: owner.pool.into(),
            attempt: 0,
            state: State::Reconciled {
                request_id: None,
                run: None,
            },
            refusals: None,
        }
    }

    /// Whose journal this is.
    pub fn owner(&self) -> PoolIdentity<'_> {
        PoolIdentity {
            account: &self.account,
            agent: &self.agent,
            pool: &self.pool,
        }
    }

    pub fn attempt(&self) -> u64 {
        self.attempt
    }

    pub fn is_pending(&self) -> bool {
        self.pending_request_id().is_some()
    }

    /// The native receipt lookup key survives a restart with the reservation.
    pub fn pending_request_id(&self) -> Option<Uuid> {
        match self.state {
            State::NativePending { request_id, .. } => Some(request_id),
            _ => None,
        }
    }

    /// When the outstanding pull was reserved, for a reader to tell its
    /// age by.
    pub fn reserved_at(&self) -> Option<DateTime<Utc>> {
        match self.state {
            State::NativePending { reserved_at, .. } => Some(reserved_at),
            _ => None,
        }
    }

    /// A send is authorized by the reservation commit or the latest
    /// resend commit, even if the caller crashed before it could launch.
    pub(crate) fn last_send_at(&self) -> Option<DateTime<Utc>> {
        match self.state {
            State::NativePending {
                reserved_at,
                last_resend_at,
                ..
            } => Some(last_resend_at.unwrap_or(reserved_at)),
            _ => None,
        }
    }

    /// Propose another send of the same pending request. The caller must
    /// win the journal compare-and-set before launching. The reservation
    /// and its age belong to the original attempt.
    pub(crate) fn record_resend(
        &self,
        assigned: PoolIdentity<'_>,
        now: DateTime<Utc>,
    ) -> Result<Self, Block> {
        self.verify_owner(assigned)?;
        let mut next = self.clone();
        let State::NativePending { last_resend_at, .. } = &mut next.state else {
            return Err(Block::WrongAttempt);
        };
        *last_resend_at = Some(now);
        Ok(next)
    }

    /// When the next pull may be asked, if the last one ended with
    /// nothing claimed. No claim then counts its robot's slot, and the
    /// process may outlive the receipt. `None` for a pull that claimed.
    pub fn recheck_at(&self) -> Option<DateTime<Utc>> {
        match self.state {
            State::Empty { check_at, .. } | State::Refused { check_at, .. } => Some(check_at),
            State::Reconciled { .. } | State::NativePending { .. } => None,
        }
    }

    /// The streak a person is owed one alarm for: the station refused one
    /// resource three times in a row. It is read off the journal and not
    /// told once, so a runner that died before filing reads it again; the
    /// same owner and events name the same alarm.
    pub fn refusal_alarm(&self) -> Option<&Refusals> {
        self.refusals
            .as_ref()
            .filter(|streak| streak.events.len() >= REFUSALS_THAT_ALARM)
    }

    /// Propose the next journal entry, for a pull under a fresh native
    /// station request UUID. Until the store commits it, this is only a
    /// proposal, and the caller sends that same UUID to the station only
    /// after the commit. The commit also reserves the corresponding
    /// account slot and feed slot until reconciliation.
    pub fn reserve_for_request(
        &self,
        assigned: PoolIdentity<'_>,
        observed: Admission<'_>,
        request_id: Uuid,
    ) -> Result<Self, Block> {
        if request_id.is_nil() {
            return Err(Block::WrongRequest);
        }
        self.verify_owner(assigned)?;
        let previous = match self.state {
            State::Reconciled { .. } => PreviousPull::Reconciled,
            State::NativePending {
                request_id,
                reserved_at,
                ..
            } => PreviousPull::Unread {
                request_id,
                reserved_at,
            },
            State::Empty { check_at, .. } => PreviousPull::Empty { check_at },
            State::Refused { check_at, .. } => PreviousPull::Refused { check_at },
        };
        observed.check(assigned, previous)?;
        let attempt = self.attempt.checked_add(1).ok_or(Block::AttemptExhausted)?;
        Ok(Self {
            attempt,
            state: State::NativePending {
                request_id,
                reserved_at: observed.now,
                last_resend_at: None,
            },
            ..self.clone()
        })
    }

    /// Settle the outstanding attempt with the receipt the record returned.
    /// The receipt's request must be the one this journal saved, and
    /// another leaves the reservation in place. The receipt that settled
    /// this attempt already changes nothing, a counted refusal included;
    /// any other receipt for it is refused.
    pub fn reconcile(
        &self,
        assigned: PoolIdentity<'_>,
        receipt: PullReceipt<'_>,
    ) -> Result<Self, Block> {
        self.verify_owner(assigned)?;
        self.verify_owner(receipt.owner)?;
        if self.attempt == 0 || receipt.attempt != self.attempt {
            return Err(Block::WrongAttempt);
        }
        let request_id = receipt.request;
        let (state, refusals) = match receipt.outcome {
            PullOutcome::ClaimAccounted { run } => (
                State::Reconciled {
                    request_id: Some(request_id),
                    run: Some(run),
                },
                None,
            ),
            PullOutcome::ClaimGivenBack => (
                State::Reconciled {
                    request_id: Some(request_id),
                    run: None,
                },
                None,
            ),
            PullOutcome::Empty { check_at } => (
                State::Empty {
                    request_id,
                    check_at,
                },
                None,
            ),
            PullOutcome::Refused(refusal) => (
                State::Refused {
                    request_id,
                    check_at: refusal.check_at,
                    refusal_event: refusal.event,
                },
                Some(Refusals::and(self.refusals.as_ref(), &refusal)),
            ),
        };
        match self.pending_request_id() {
            // A saved request is never nil (reserve_for_request and the
            // load both refuse it), so equality alone refuses a nil
            // receipt too.
            Some(saved) if saved == request_id => Ok(Self {
                state,
                refusals,
                ..self.clone()
            }),
            Some(_) => Err(Block::WrongRequest),
            None if state == self.state => Ok(self.clone()),
            None => Err(Block::WrongAttempt),
        }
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
