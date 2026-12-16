//! When a run entered the closed interval it is in now, as the audit log
//! recorded it (backlog 76754cd7, design c70e1f02 Q1, David 2026-12-14).
//!
//! A run's `metadata.closed_at` and `closed_on` describe its close. Any
//! writer of the run can set them first and the close keeps what it finds
//! (`stamp_close_instant`), so an age measured from them can be backdated.
//! The receipt roll-up releases files on a run's age, so it measures from
//! the `jobs.job.status_changed` event the service wrote in the close's own
//! transaction instead.
//!
//! READ FROM THE LOG, NOT PROJECTED. One run's transitions are a handful of
//! rows the log already indexes by packet, so no table is added to keep in
//! step: a rebuild replays the run's row and leaves the log alone, and the
//! answer is the same by construction.
//!
//! INELIGIBLE IS AN ANSWER. A history that is missing, unreadable or
//! ambiguous, or that does not describe the row as it stands, says so with
//! its reason and carries no closure. Eligible here means only that the
//! instant is established; how long ago it must be is the reader's rule.

use std::time::Duration;

use boss_core::job::{Job, JobId, JobStatus};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use crate::events;
use crate::packet_budget::row_digest;
use crate::port::JobsRepository;

/// The most transitions a run is judged on. A run closes once through every
/// door the service has, so this bounds the read without meeting a real one.
pub const MAX_TRANSITIONS: usize = 64;

/// The events that carry a job's state, in whole or as a close's delta.
pub const STATE_KINDS: [&str; 4] = [
    events::JOB_CREATED,
    events::JOB_UPDATED,
    events::JOB_CLOSED_OVER_BOUND,
    events::JOB_EVIDENCE_EXTERNALISED,
];

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSED: &str = "closed";

/// One recorded `jobs.job.status_changed`.
#[derive(Debug, Clone)]
pub struct Transition {
    pub event_id: Uuid,
    pub at: DateTime<Utc>,
    pub source: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// A run's row and what the log says of its status, as of one instant.
#[derive(Debug, Clone)]
pub struct ClosureHistory {
    pub run: Job,
    /// Oldest first, and at most one more than [`MAX_TRANSITIONS`].
    pub transitions: Vec<Transition>,
    /// Kind and payload of the newest [`STATE_KINDS`] event.
    pub newest_state: Option<(String, Value)>,
    /// A state event after the last transition names another status.
    pub state_disagrees_since: bool,
    /// A committed event of this run is not in the log yet.
    pub unrecorded: bool,
}

impl ClosureHistory {
    /// The history in a whole log held in memory, oldest first.
    pub fn of(run: Job, log: &[boss_core::event::Event]) -> Self {
        let id = run.id.to_string();
        let own: Vec<_> = log
            .iter()
            .filter(|event| event.payload["id"].as_str() == Some(&id))
            .collect();
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let transitions: Vec<_> = own
            .iter()
            .filter(|event| event.kind == events::JOB_STATUS_CHANGED)
            .take(MAX_TRANSITIONS + 1)
            .map(|event| Transition {
                event_id: event.id,
                at: event.timestamp,
                source: event.source.clone(),
                from: text(&event.payload["old_status"]),
                to: text(&event.payload["new_status"]),
            })
            .collect();
        let is_state = |event: &&&boss_core::event::Event| STATE_KINDS.contains(&&*event.kind);
        let state_disagrees_since = transitions.last().is_some_and(|last| {
            own.iter()
                .skip_while(|event| event.id != last.event_id)
                .filter(is_state)
                .any(|event| event.payload["status"].as_str() != last.to.as_deref())
        });
        Self {
            newest_state: own
                .iter()
                .rfind(is_state)
                .map(|event| (event.kind.clone(), event.payload.clone())),
            run,
            transitions,
            state_disagrees_since,
            unrecorded: false,
        }
    }
}

/// The transition into the current closed interval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Closure {
    closing_event: Uuid,
    closed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The run is not closed, whatever closures it had before.
    NotClosed,
    /// The log holds no transition for this run.
    Missing,
    /// The log's transitions do not name one current closed interval.
    Ambiguous,
    /// The log does not describe the run's row as it stands.
    VersionUnmatched,
    /// The run or its history could not be read.
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "evidence", rename_all = "snake_case")]
pub enum Evidence {
    Established {
        /// [`row_digest`] of the run's row: any later write to the run is
        /// another version, and a replay of the log is the same one.
        run_version: String,
        closure: Closure,
    },
    Ineligible {
        reason: Reason,
        detail: &'static str,
    },
}

/// What the door serves. It holds nothing of the moment it was read, so two
/// reads of an unchanged run are equal and a reader compares them whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunClosure {
    run: JobId,
    #[serde(flatten)]
    evidence: Evidence,
}

/// Read and judge one run's closure. Never an error: a read that failed or
/// outlived its budget is [`Reason::Unreadable`].
pub async fn read(jobs: &impl JobsRepository, run: &JobId) -> RunClosure {
    let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
    let history = tokio::time::timeout_at(deadline, jobs.closure_history(run, deadline)).await;
    let evidence = match history {
        Ok(Ok(Some(history))) => judge(&history),
        Ok(Ok(None)) => ineligible(Reason::Unreadable, "the run was not found to be judged"),
        Ok(Err(error)) => {
            tracing::warn!(%run, %error, "a run's closure history could not be read");
            ineligible(
                Reason::Unreadable,
                "the run's audit history could not be read",
            )
        }
        Err(_) => {
            tracing::warn!(%run, "a run's closure history outlived its read budget");
            ineligible(
                Reason::Unreadable,
                "the run's audit history was not read in time",
            )
        }
    };
    RunClosure {
        run: *run,
        evidence,
    }
}

fn ineligible(reason: Reason, detail: &'static str) -> Evidence {
    Evidence::Ineligible { reason, detail }
}

fn judge(history: &ClosureHistory) -> Evidence {
    let ClosureHistory {
        run,
        transitions,
        newest_state,
        state_disagrees_since,
        unrecorded,
    } = history;
    if run.status != JobStatus::Closed {
        return ineligible(Reason::NotClosed, "the run is not closed");
    }
    if *unrecorded {
        return ineligible(
            Reason::VersionUnmatched,
            "a committed change to the run has not reached the audit log yet",
        );
    }
    let (run_version, _) = row_digest(run);
    if newest_state
        .as_ref()
        .is_none_or(|(kind, payload)| !describes(kind, payload, run, &run_version))
    {
        return ineligible(
            Reason::VersionUnmatched,
            "the newest state in the audit log is not the run as it stands",
        );
    }
    let Some(last) = transitions.last() else {
        return ineligible(
            Reason::Missing,
            "the audit log holds no status transition for the run",
        );
    };
    // Each transition starts where the one before it ended. Two closes with
    // no reopening between them, or a reopening that was never recorded, do
    // not say which closed interval is the current one.
    let unbroken = transitions.len() <= MAX_TRANSITIONS
        && transitions
            .iter()
            .all(|t| t.source == "jobs" && t.from.is_some() && t.to.is_some() && t.from != t.to)
        && transitions
            .windows(2)
            .all(|pair| pair[0].to == pair[1].from && pair[0].at <= pair[1].at);
    if !unbroken || last.to.as_deref() != Some(CLOSED) || *state_disagrees_since {
        return ineligible(
            Reason::Ambiguous,
            "the run's recorded transitions do not establish one current closed interval",
        );
    }
    Evidence::Established {
        run_version,
        closure: Closure {
            closing_event: last.event_id,
            closed_at: last.at,
        },
    }
}

/// Whether a state event left the row at `version`. A close over the event
/// bound carries its row's digest; every other state event carries the row.
fn describes(kind: &str, payload: &Value, run: &Job, version: &str) -> bool {
    if kind == events::JOB_CLOSED_OVER_BOUND {
        return payload["row_sha256"].as_str() == Some(version);
    }
    serde_json::from_value::<Job>(payload.clone()).is_ok_and(|mut recorded| {
        // Events from before packets carried `opened_at` lack the instant
        // the row was back-filled with. It is fixed at admission, so no
        // later version differs by it.
        recorded.opened_at = recorded.opened_at.or(run.opened_at);
        row_digest(&recorded).0 == version
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{Priority, Subject};
    use serde_json::json;

    fn at(second: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + second, 0).unwrap()
    }

    fn moves(steps: &[(&str, &str)]) -> Vec<Transition> {
        (0..)
            .zip(steps)
            .map(|(second, (from, to))| Transition {
                event_id: Uuid::new_v4(),
                at: at(second),
                source: "jobs".into(),
                from: Some((*from).into()),
                to: Some((*to).into()),
            })
            .collect()
    }

    fn closed_run(transitions: Vec<Transition>) -> ClosureHistory {
        let mut run = Job::new(
            "agent-run",
            Subject::new("custom", "fixture"),
            "A run",
            "agent-test",
            Priority::Standard,
            at(0).date_naive(),
        );
        run.status = JobStatus::Closed;
        run.metadata = json!({"closed_at": "2020-01-01T00:00:00Z"});
        ClosureHistory {
            newest_state: Some((
                events::JOB_UPDATED.into(),
                serde_json::to_value(&run).unwrap(),
            )),
            run,
            transitions,
            state_disagrees_since: false,
            unrecorded: false,
        }
    }

    fn reason(history: &ClosureHistory) -> Option<Reason> {
        match judge(history) {
            Evidence::Established { .. } => None,
            Evidence::Ineligible { reason, .. } => Some(reason),
        }
    }

    #[test]
    fn the_last_of_an_unbroken_chain_is_the_closure() {
        let history = closed_run(moves(&[
            ("draft", "open"),
            ("open", "closed"),
            ("closed", "open"),
            ("open", "closed"),
        ]));
        let Evidence::Established { closure, .. } = judge(&history) else {
            panic!("{:?}", judge(&history));
        };
        assert_eq!(closure.closing_event, history.transitions[3].event_id);
        assert_eq!(closure.closed_at, at(3));
    }

    #[test]
    fn a_chain_that_names_no_one_interval_is_ambiguous() {
        for steps in [
            &[("open", "closed"), ("open", "closed")][..],
            &[("open", "closed"), ("closed", "open")],
            &[("closed", "closed")],
            &[("open", "cancelled")],
        ] {
            let history = closed_run(moves(steps));
            assert_eq!(reason(&history), Some(Reason::Ambiguous), "{steps:?}");
        }
        let broken: [fn(&mut ClosureHistory); 4] = [
            |h| h.transitions[1].at = at(-9),
            |h| h.transitions[2].source = "elsewhere".into(),
            |h| h.transitions[0].from = None,
            |h| h.state_disagrees_since = true,
        ];
        for break_it in broken {
            let mut history = closed_run(moves(&[
                ("open", "closed"),
                ("closed", "open"),
                ("open", "closed"),
            ]));
            assert_eq!(reason(&history), None);
            break_it(&mut history);
            assert_eq!(reason(&history), Some(Reason::Ambiguous), "{history:?}");
        }
    }

    #[test]
    fn a_history_past_the_bound_is_ambiguous_and_never_cut_short() {
        let pairs: Vec<_> = (0..MAX_TRANSITIONS + 1)
            .map(|n| {
                if n % 2 == 0 {
                    ("open", "closed")
                } else {
                    ("closed", "open")
                }
            })
            .collect();
        assert_eq!(
            reason(&closed_run(moves(&pairs))),
            Some(Reason::Ambiguous),
            "the last one read is a close, and more may follow it"
        );
        assert_eq!(reason(&closed_run(moves(&pairs[..pairs.len() - 2]))), None);
    }

    #[test]
    fn a_run_no_state_event_describes_establishes_nothing() {
        let close = moves(&[("open", "closed")]);
        let mut absent = closed_run(close.clone());
        absent.newest_state = None;
        assert_eq!(reason(&absent), Some(Reason::VersionUnmatched));
        let mut foreign = closed_run(close.clone());
        foreign.newest_state = Some((events::JOB_UPDATED.into(), json!({"id": "not a row"})));
        assert_eq!(reason(&foreign), Some(Reason::VersionUnmatched));
        let mut digest = closed_run(close);
        digest.newest_state = Some((
            events::JOB_CLOSED_OVER_BOUND.into(),
            json!({"row_sha256": "0".repeat(64)}),
        ));
        assert_eq!(reason(&digest), Some(Reason::VersionUnmatched));
        digest.newest_state = Some((
            events::JOB_CLOSED_OVER_BOUND.into(),
            json!({"row_sha256": row_digest(&digest.run).0}),
        ));
        assert_eq!(reason(&digest), None);
    }
}
