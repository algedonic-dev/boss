//! The yard's reads run in two lanes side by side (backlog aad6c5db). Each
//! was made after the one before it, 1.7 s of them on 2026-12-28, although
//! only the held runs need another read's answer: the cars'.
//!
//! Every overlap here is shown by reads that wait for one another, never by
//! a stopwatch: the clock is paused, so a read that waits for one not yet
//! asked runs out of time at once.
use super::train_batches::{CountedJobs, counted_app, population};
use super::*;
use boss_jobs::port::{JobFilter, JobsError};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

/// What the list reads of one or more answers did beside each other.
#[derive(Default)]
pub(super) struct Flight {
    out: AtomicUsize,
    most: AtomicUsize,
    asked: AtomicUsize,
    /// These reads each wait until the other is asked too.
    meet: Option<([&'static str; 2], tokio::sync::Barrier)>,
    /// These reads fail, naming themselves.
    fail: Vec<&'static str>,
    /// The steps of exactly these packets, asked for together, fail.
    fail_steps_of: Vec<JobId>,
    /// How long a read takes on the paused clock.
    takes: Duration,
}

pub(super) struct Out<'a>(&'a AtomicUsize);

impl Drop for Out<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

fn name(filter: &JobFilter) -> &'static str {
    let open = filter.status == Some(JobStatus::Open);
    match filter.kind.as_deref() {
        Some("pr-train") if open => "open trains",
        Some("pr-train") if filter.closed_since.is_some() => "recent trains",
        Some("pr-train") => "arrived trains",
        Some("ship-a-change") if open => "dock",
        Some("ship-a-change") => "cars",
        Some("gate-run") if filter.unawaited_gate_runs.is_some() => "held runs",
        Some("gate-run") if open => "open runs",
        Some("gate-run") => "recent runs",
        _ => "another list",
    }
}

impl Flight {
    pub(super) async fn read(&self, filter: &JobFilter) -> Result<Out<'_>, JobsError> {
        self.asked.fetch_add(1, SeqCst);
        self.most
            .fetch_max(self.out.fetch_add(1, SeqCst) + 1, SeqCst);
        let out = Out(&self.out);
        let name = name(filter);
        if let Some((both, barrier)) = &self.meet
            && both.contains(&name)
        {
            barrier.wait().await;
        }
        if !self.takes.is_zero() {
            tokio::time::sleep(self.takes).await;
        }
        if self.fail.contains(&name) {
            return Err(JobsError::Storage(format!("the {name} are unreadable")));
        }
        Ok(out)
    }

    pub(super) fn steps(&self, ids: &[JobId]) -> Result<(), JobsError> {
        let mut ids = ids.to_vec();
        ids.sort_unstable_by_key(ToString::to_string);
        if !ids.is_empty() && ids == self.fail_steps_of {
            return Err(JobsError::Storage("the steps are unreadable".into()));
        }
        Ok(())
    }
}

async fn jobs_with(flight: Flight) -> Arc<CountedJobs> {
    let (jobs, _) = population().await;
    let mut jobs = Arc::into_inner(jobs).unwrap();
    jobs.flight = flight;
    Arc::new(jobs)
}

#[tokio::test(start_paused = true)]
async fn the_cars_lane_and_the_other_are_out_side_by_side() {
    for both in [
        ["cars", "open trains"],
        ["cars", "recent runs"],
        ["held runs", "open runs"],
        ["held runs", "arrived trains"],
    ] {
        let jobs = jobs_with(Flight {
            meet: Some((both, tokio::sync::Barrier::new(2))),
            ..Default::default()
        })
        .await;
        let app = counted_app(jobs);
        let answer = tokio::time::timeout(Duration::from_secs(60), get(&app, "operator")).await;
        let (status, body) =
            answer.unwrap_or_else(|_| panic!("{both:?}: one was asked only after the other"));
        assert_eq!(status, StatusCode::OK, "{body}");
    }
}

/// One answer has two lists out and never three, so pages opened together
/// take two of the pool's connections each for them.
#[tokio::test(start_paused = true)]
async fn one_answer_has_two_lists_out_at_most() {
    for pages in [1, 3] {
        let jobs = jobs_with(Flight {
            takes: Duration::from_millis(10),
            ..Default::default()
        })
        .await;
        let app = counted_app(jobs.clone());
        let answers =
            futures::future::join_all((0..pages).map(|_| async { get(&app, "operator").await }));
        for (status, body) in answers.await {
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        assert_eq!(jobs.flight.most.load(SeqCst), 2 * pages);
        assert_eq!(jobs.flight.out.load(SeqCst), 0);
    }
}

/// Whichever lane fails first, the refusal is the one the reads gave when
/// each followed the one before it.
#[tokio::test(start_paused = true)]
async fn the_refusal_is_the_first_reads_and_not_the_first_to_fail() {
    let refusals = [
        (
            "open trains",
            "storage failure: the open trains are unreadable",
        ),
        (
            "recent trains",
            "storage failure: the recent trains are unreadable",
        ),
        ("cars", "storage failure: the cars are unreadable"),
        (
            "held runs",
            "yard: the held gate-run read could not finish: storage failure: the held runs are unreadable",
        ),
        ("open runs", "storage failure: the open runs are unreadable"),
    ];
    for first in 0..refusals.len() {
        let jobs = jobs_with(Flight {
            fail: refusals[first..].iter().map(|(name, _)| *name).collect(),
            takes: Duration::from_millis(10),
            ..Default::default()
        })
        .await;
        let (status, text) = get_text(&counted_app(jobs), "operator").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
        assert_eq!(text, refusals[first].1);
    }
}

/// Each lane reads the steps of its own gate-runs, and those steps are the
/// verdicts: a run whose steps neither lane read refuses the answer, which
/// is never drawn without them. A run both lanes hold is drawn once, and
/// one lane's reading of it is enough (backlog e9342314).
#[tokio::test(start_paused = true)]
async fn gate_runs_whose_steps_no_lane_read_refuse_the_answer() {
    let run = |n: u128| JobId::from_uuid(Uuid::from_u128(0xc000 + n));
    // With no recent runs to list, only the held lane has the closed run 2.
    for (fail, unread, refused) in [
        (vec![], vec![], false),
        (vec![], vec![run(2)], false),
        (vec![], vec![run(1), run(2)], true),
        (vec!["recent runs"], vec![run(2)], true),
    ] {
        let jobs = jobs_with(Flight {
            fail: fail.clone(),
            fail_steps_of: unread.clone(),
            ..Default::default()
        })
        .await;
        history_gate(&jobs.inner, 1, "fix/plain", "failed", false).await;
        history_gate(&jobs.inner, 2, "fix/held", "green", true).await;
        let app = counted_app(jobs);
        let (status, text) = get_text(&app, "operator").await;
        if refused {
            assert_eq!(
                status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{fail:?} {unread:?}"
            );
            assert_eq!(
                text,
                "yard: gate-run step batch could not be read: storage failure: the steps are unreadable"
            );
            continue;
        }
        assert_eq!(status, StatusCode::OK, "{text}");
        let (_, body) = get(&app, "operator").await;
        assert_eq!(lane_branches(&body, "held"), ["fix/held"], "{body}");
        assert_eq!(lane_branches(&body, "garage"), ["fix/plain"], "{body}");
    }
}

/// The reads whose failure is told on the answer still give one.
#[tokio::test(start_paused = true)]
async fn a_read_that_only_degrades_still_answers() {
    for name in ["dock", "recent runs", "arrived trains", "another list"] {
        let jobs = jobs_with(Flight {
            fail: vec![name],
            ..Default::default()
        })
        .await;
        let (status, body) = get(&counted_app(jobs), "operator").await;
        assert_eq!(status, StatusCode::OK, "{name}: {body}");
        let dock = if name == "dock" {
            "unavailable"
        } else {
            "station"
        };
        assert_eq!(body["dock_source"], dock, "{name}: {body}");
        assert_eq!(body["trains"].as_array().map(Vec::len), Some(2), "{body}");
    }
}

/// A caller who goes away takes both lanes with it: nothing stays out and
/// nothing more is asked.
#[tokio::test(start_paused = true)]
async fn a_caller_who_goes_away_leaves_no_read_running() {
    let jobs = jobs_with(Flight {
        takes: Duration::from_secs(3600),
        ..Default::default()
    })
    .await;
    let app = counted_app(jobs.clone());
    let gone = tokio::time::timeout(Duration::from_secs(1), get(&app, "operator")).await;
    assert!(gone.is_err(), "the reads take an hour");
    assert_eq!(jobs.flight.most.load(SeqCst), 2, "control: both were out");
    assert_eq!(jobs.flight.out.load(SeqCst), 0);
    tokio::time::sleep(Duration::from_secs(36_000)).await;
    assert_eq!(jobs.flight.asked.load(SeqCst), 2);
}
