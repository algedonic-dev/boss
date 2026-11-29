//! Entry — the phases, the conductor's lock, and `run`.

use super::*;
use boss_jobs::board_decision::CONDUCTOR_LOCK_HELD_PREFIX;

/// Which slice of the conductor to run. `Run` is the timer entry
/// (reconcile + board); the others are the standalone verbs the
/// python argv flags (`--preflight`, `--reconcile-only`) selected.
/// `Cancel` is the operator's judgment call on a train that will not
/// arrive — close the PR unmerged, release the cars, record why.
/// `Refresh` is the dock's own pass between departures (design
/// 42279fb2): the per-car judgement boarding runs, and the re-gates it
/// owes, with nothing assembled and nothing departed.
pub enum Phase {
    Preflight,
    Reconcile,
    Board,
    Run,
    Refresh,
    Cancel { handle: String, reason: String },
}

/// One thing the standing loop does. [`run`] walks [`loop_work`]'s
/// list for the phase it was given, so the table IS the dispatch — a
/// test that reads it reads what a tick does, not a copy of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    /// Push the branches credential-less workspaces filed as
    /// publish-request packets (`crate::publish_requests`), so they
    /// are on the forge before this pass looks for cars.
    DrainPublishRequests,
    Reconcile,
    Board,
    /// Walk the dock and launch the re-gates it owes while the track is
    /// clear — `Conductor::refresh`.
    Refresh,
    GateQueue,
    /// Only the separately authorized retained assessment, never compute.
    DrainRecoveryAssessments,
}

/// What each phase of the standing loop does, in order.
///
/// The drain rides EVERY phase that reconciles, not only `Run`. Until
/// 2026-09-15 it rode `Run` alone — correct when `run` was the
/// ten-minute tick, wrong once the cadence registry split it: rule
/// train-window fires `run` at 06:05 and 18:05 and rule train-reconcile
/// fires `reconcile` every ten minutes. Measured (backlog 03e81aa9):
/// publish-request 9f9fa486 filed 16:47Z, train-reconcile fired
/// 17:00:45Z rc 0 and left it at its publish step, next `run` 18:05Z —
/// a 78-minute wait for a one-commit bundle, up to 12 h at worst.
///
/// `Preflight` returns before the table is read; `Cancel` is an
/// operator's verb on one named train and is dispatched by name.
/// Retained recovery rides the active reconcile cadence too (170440d8):
/// its earlier Refresh-only entry stopped running when that cadence was
/// retired. Keep ordinary diagnostic/native admission inside Refresh's
/// clear-track fence; only evidence recovery follows train work here.
pub(crate) fn loop_work(phase: &Phase) -> &'static [Work] {
    match phase {
        Phase::Reconcile => &[
            Work::DrainPublishRequests,
            Work::Reconcile,
            Work::DrainRecoveryAssessments,
            Work::GateQueue,
        ],
        Phase::Board => &[Work::Board, Work::GateQueue],
        Phase::Run => &[
            Work::DrainPublishRequests,
            Work::Reconcile,
            Work::Board,
            Work::DrainRecoveryAssessments,
            Work::GateQueue,
        ],
        Phase::Refresh => &[Work::Refresh, Work::GateQueue],
        Phase::Preflight | Phase::Cancel { .. } => &[],
    }
}

/// What a contended lock MEANS for the phase that gave up on it.
///
/// Whether to WAIT first is [`lock_wait_budget`]'s question. This one
/// is asked only once waiting is over: did leaving finish the job, or
/// abandon a request nobody else will pick up?
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Contended {
    /// Reconcile and board have standing retries, and a standalone preflight has
    /// nothing further to prove while the locomotive is demonstrably
    /// pulling. Nothing was abandoned — so a phase that left AT ONCE
    /// leaves at 0. (A starvable phase that spent its whole budget
    /// still never ran, and exits [`LOCK_CONTENDED_EXIT`] for that
    /// separate reason.)
    Covered,
    /// Leave at [`LOCK_CONTENDED_EXIT`], saying what did not happen.
    /// Nothing else in the system will do it.
    Abandoned(String),
}

/// Classify a contended lock for `phase`.
///
/// `Cancel` is the one phase carrying an operator's specific request:
/// release THESE cars from THAT train. No other run will cancel it, so
/// leaving abandons the request — and returning `Ok(())` from here told
/// the operator the opposite. That cost nothing the two times the verb
/// was run on 2026-09-10 because the lock happened to be free; had it
/// not been, the reader of "cancelled" would have believed three cars
/// were back on the dock while they were still aboard a dead train
/// holding the track.
pub(crate) fn contended(phase: &Phase) -> Contended {
    match phase {
        Phase::Cancel { handle, .. } => Contended::Abandoned(format!(
            "train {handle} NOT cancelled: another conductor run holds the lock. \
             No car was released and the PR is still open — re-run the cancel once \
             the run in progress finishes."
        )),
        // A refresh abandons nothing either: one that waited its whole
        // turn (`REFRESH_LOCK_WAIT`) still never ran and exits
        // LOCK_CONTENDED_EXIT for that, but the next refresh is two
        // minutes away and will ask again.
        Phase::Preflight | Phase::Reconcile | Phase::Board | Phase::Run | Phase::Refresh => {
            Contended::Covered
        }
    }
}

// ---------------------------------------------------------------------------
// THE CONDUCTOR'S LOCK — A LOSER THAT LEAVES MUST EVENTUALLY WIN
//
// One lock file serializes every conductor verb, and the loser logs and
// leaves. That is correct for a verb with a designed retry, and wrong
// for one that can be starved — which is what happened for ten hours on
// 2026-09-10 (backlog 4860aff8):
//
//   - the board cadence fires every 60 seconds and spends 12–14 seconds
//     in the consist check, so it holds the lock for a fifth of every
//     minute while a car sits on the dock;
//   - the 10-minute reconcile fires about one second after it and so
//     lost the lock EVERY time — 55 consecutive "another conductor run
//     holds the lock — leaving", each recorded `rc=0 in 0s`;
//   - the reconcile is what merges a green train, runs the stall
//     sentinel, writes arrival reports and sweeps landed branches. All
//     four were dead for nine hours, and nothing said so, because
//     nothing needed a merge in that window. It surfaced when the next
//     car tried to land — the verb that lands a fix being the verb that
//     was starved.
//
// The contention is deterministic, not a race: the board always fires
// first and always wins. So the fix is not a bigger lock, it is
// FAIRNESS — the starvable side waits a bounded time for its turn:
//
//   - RECONCILE and RUN wait (`CONDUCTOR_LOCK_WAIT`). Waiting 14 seconds
//     is bounded, and the cadence loop's
//     one-in-flight-run-per-rule guard means a waiting pass cannot stack
//     up behind itself.
//   - REFRESH waits too, for a shorter turn (`REFRESH_LOCK_WAIT`, 60 s).
//     It was born leaving at once (design 42279fb2) on the reading that
//     the next window re-asks — but the next window collides the same
//     way: the refresh fires at :00 of even minutes and the minute
//     board at :00 of every minute, the board wins and holds 2-5 s, and
//     nineteen refreshes in a row on a clear track ran no pass on
//     2026-10-20 13:26-14:02Z (backlog d846e0c8). The same starvation
//     as the reconcile's, so the same cure, bounded inside its own
//     two-minute window.
//   - BOARD also waits one bounded REFRESH_LOCK_WAIT turn (30590b0d).
//     A refresh that ran 123–133s every two minutes starved boards for
//     about ninety minutes. On timeout it records HELD with the holder's
//     identity and exits nonzero; the independent cadence alarm watches
//     consecutive lock refusals. It never waits out a 30-minute deploy.
//   - PREFLIGHT does not wait: it can prove nothing while another
//     conductor is already doing work.
//
// The two alternatives were weighed and rejected. Serializing board and
// reconcile into one cadence slot (`boss train run` already does
// reconcile-then-board) fixes only the pair of rules that happen to
// collide today and leaves every other caller — a hand-run verb, a
// second conductor — starvable by the same mechanism. Shortening the
// board's hold means shortening the consist check, which is the thing
// doing the work.
//
// The budget is a constant and not delivery-policy data deliberately:
// the lock is taken before the jobs API is read, so a registry value
// would have to be fetched by a run that has not yet proved it may run.
// ---------------------------------------------------------------------------

/// How long a starvable phase waits for the conductor's lock. Two
/// minutes: comfortably longer than the 12–14s a refusing board holds it
/// and than a board that departs a train (push + PR + per-car writes),
/// and unchanged when the reconcile interval shortened to two minutes
/// (8eca7b2f). A pass may occupy a whole window; the per-rule in-flight
/// guard skips that window rather than stacking another waiter.
pub(crate) const CONDUCTOR_LOCK_WAIT: Duration = Duration::from_secs(120);

/// How long the dock's refresh waits for the conductor's lock (backlog
/// d846e0c8). Long enough to outlast the board it collides with — the
/// minute board fires on the same wall second and holds the lock 2-5 s
/// for its judgement — and short enough that a refresh that waited its
/// whole turn has left long before its next two-minute window, which the
/// tests read from the rule's own bundle.
pub(crate) const REFRESH_LOCK_WAIT: Duration = Duration::from_secs(60);

/// Refresh yields between completed operations, never by cancelling a
/// mutation in flight. One lock turn bounds the work it starts (30590b0d).
pub(crate) fn refresh_turn_remaining(deadline: Option<tokio::time::Instant>) -> Result<()> {
    if deadline.is_some_and(|at| tokio::time::Instant::now() >= at) {
        bail!(
            "REFRESH YIELDED — its lock turn elapsed; no further dock work started, remaining cars wait for the next pass"
        );
    }
    Ok(())
}

/// How often the waiter retries. The hold it waits out is seconds long,
/// so a one-second poll wins within a second of the lock being freed.
const LOCK_POLL: Duration = Duration::from_secs(1);

/// Preflight refused this box — distinct from a crash, loud in the
/// unit's status. Named rather than written as a bare `3` at the exit
/// site so the one test that has to know it is distinct from
/// [`LOCK_CONTENDED_EXIT`] reads the code itself, not a literal copy
/// of it.
pub(crate) const PREFLIGHT_FAIL_EXIT: i32 = 3;

/// Exit code for an invocation that gave up on the lock without doing
/// the work it came to do — either because it waited its whole budget
/// and never ran, or because it abandoned a request nobody else will
/// pick up (see [`Contended`]).
///
/// Distinct from 0 because the cadence loop records the child's exit
/// code as the firing's `rc`, and 55 starved passes recording `rc=0 in
/// 0s` is precisely how nine hours of dead maintenance read as nine
/// hours of successes — and because a `boss train cancel` that released
/// no car printed success-shaped output at 0. Distinct from
/// [`PREFLIGHT_FAIL_EXIT`] because two causes must not share one code.
pub(crate) const LOCK_CONTENDED_EXIT: i32 = 4;

/// How long this phase waits for the lock before leaving.
pub(crate) fn lock_wait_budget(phase: &Phase) -> Duration {
    match phase {
        // Starvable by construction: it fires on a fixed interval
        // against a board that fires more often and holds longer.
        Phase::Reconcile | Phase::Run => CONDUCTOR_LOCK_WAIT,
        // Starvable the same way: it fires on the same wall second as
        // the minute board, which wins and holds the lock for its
        // judgement (backlog d846e0c8). Its turn is bounded inside its
        // own window. Boarding needs the same bounded turn (30590b0d).
        Phase::Refresh | Phase::Board => REFRESH_LOCK_WAIT,
        // Preflight proves nothing a running
        // conductor has not already proved. A cancel is an operator
        // standing at the prompt, who can see the line and re-run.
        Phase::Preflight | Phase::Cancel { .. } => Duration::ZERO,
    }
}

/// Announced once, when a phase starts waiting rather than leaving.
pub(crate) fn lock_waiting_line(budget: Duration) -> String {
    format!(
        "another conductor run holds the lock — waiting up to {}s for it",
        budget.as_secs()
    )
}

/// The win. Journalled with the waited time because "how long was the
/// reconcile held off" is the number that was missing for nine hours.
pub(crate) fn lock_acquired_line(waited: Duration) -> String {
    format!(
        "took the conductor's lock after waiting {}s",
        waited.as_secs()
    )
}

/// The loss. Unchanged for a phase that does not wait — the line
/// operators and `cadence.rs`'s own doc comment already grep for — and
/// named with the waited time for one that did.
///
/// Whole seconds decide which form it takes, not `is_zero`: a phase with
/// a zero budget still spends a few hundred nanoseconds between taking
/// the clock and failing the try, and "leaving after waiting 0s" would
/// be a wait nobody waited.
pub(crate) fn lock_contended_line(waited: Duration) -> String {
    if waited.as_secs() == 0 {
        "another conductor run holds the lock — leaving".to_string()
    } else {
        format!(
            "another conductor run holds the lock — leaving after waiting {}s",
            waited.as_secs()
        )
    }
}

/// What one turn at the conductor's lock came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LockTurn {
    /// The lock is this run's until the process ends.
    Taken,
    /// Still held by another run when `budget` ran out, after this long.
    Contended(Duration),
}

/// Take the conductor's lock, waiting up to `budget` for it, polling
/// every [`LOCK_POLL`]. A zero budget tries once. Says when it starts
/// waiting and, if it then wins, how long it waited; the loss is the
/// caller's to say, because what a loss MEANS is the phase's
/// ([`contended`]). Its own function so the wait is tested against a
/// real flock rather than read off a budget table (backlog d846e0c8).
/// The clock is tokio's, so a test can pause it.
pub(crate) async fn take_the_lock(lock: &File, budget: Duration) -> std::io::Result<LockTurn> {
    let since = tokio::time::Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => {
                // Reaching a second attempt means a poll was slept, so
                // an elapsed time of one poll or more IS a wait.
                let waited = since.elapsed();
                if waited >= LOCK_POLL {
                    log(lock_acquired_line(waited));
                }
                return Ok(LockTurn::Taken);
            }
            Err(TryLockError::WouldBlock) => {
                let waited = since.elapsed();
                if waited >= budget {
                    return Ok(LockTurn::Contended(waited));
                }
                if waited < LOCK_POLL {
                    log(lock_waiting_line(budget));
                }
                tokio::time::sleep(LOCK_POLL).await;
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Entry
// ---------------------------------------------------------------------------

fn open_conductor_lock(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

pub async fn run(phase: Phase, dry: bool, now: DateTime<Utc>) -> Result<()> {
    let cfg = Config::from_env(dry);
    // The forge adapter is built before anything else — the python
    // conductor constructed FORGE at import, so a misconfigured
    // BOSS_TRAIN_FORGE fails every entry loudly, not just the boarding
    // that needed it.
    let forge = make_forge(&cfg)?;
    fs::create_dir_all(&cfg.home)?;
    let lock_path = Path::new(&cfg.home).join("lock");
    // Opening a waiter must not truncate the holder's identity (30590b0d).
    let mut lock = open_conductor_lock(&lock_path)?;
    // A held lock means a conductor run is active right now. A phase with
    // its own retry leaves at once; a starvable one waits its bounded
    // turn — see "THE CONDUCTOR'S LOCK" above.
    let budget = lock_wait_budget(&phase);
    let turn = take_the_lock(&lock, budget)
        .await
        .context("locking the conductor's lock file")?;
    if let LockTurn::Contended(waited) = turn {
        // The line every journal reader and cadence.rs's own doc comment
        // greps for goes out first, for every phase. A phase that
        // abandoned a request then says WHAT it abandoned.
        log(lock_contended_line(waited));
        if matches!(phase, Phase::Board | Phase::Run) {
            let holder = fs::read_to_string(&lock_path)
                .unwrap_or_else(|e| format!("holder identity unread: {e}"));
            let reason = format!(
                "{CONDUCTOR_LOCK_HELD_PREFIX} {} (waited {}s; no board ran)",
                if holder.trim().is_empty() {
                    "holder identity unavailable"
                } else {
                    holder.trim()
                },
                waited.as_secs()
            );
            log(&reason);
            record_board_decision(&BoardDecision::Held { reason });
            std::process::exit(LOCK_CONTENDED_EXIT);
        }
        match contended(&phase) {
            Contended::Covered => {
                if budget > Duration::ZERO {
                    // Waited the whole budget and never ran: the firing
                    // must not record this as rc=0.
                    std::process::exit(LOCK_CONTENDED_EXIT);
                }
                // Only a non-waiting phase reaches this branch.
                return Ok(());
            }
            // But an operator's cancel is nobody else's work. Say what
            // did not happen, and exit non-zero so a script, a unit or a
            // person reading the output cannot mistake it for done.
            Contended::Abandoned(msg) => {
                log(&msg);
                // (The lock releases with the process; destructors are
                // moot.)
                std::process::exit(LOCK_CONTENDED_EXIT);
            }
        }
    }
    use std::io::{Seek, Write};
    let phase_name = match &phase {
        Phase::Preflight => "preflight",
        Phase::Reconcile => "reconcile",
        Phase::Board => "board",
        Phase::Run => "run",
        Phase::Refresh => "refresh",
        Phase::Cancel { .. } => "cancel",
    };
    lock.set_len(0)?;
    lock.rewind()?;
    writeln!(
        &mut lock,
        "{}",
        json!({"phase":phase_name,"pid":std::process::id(),"started_at":now})
    )?;
    lock.sync_data()?;
    let problems = preflight(&cfg)?;
    if !problems.is_empty() {
        for p in &problems {
            log(format!("preflight FAIL: {p}"));
        }
        // (The lock releases with the process; destructors are moot.)
        std::process::exit(PREFLIGHT_FAIL_EXIT);
    }
    log("preflight ok");
    if matches!(phase, Phase::Preflight) {
        return Ok(());
    }
    // POLICY IS RESOLVED ONCE, HERE, and threaded from this point on.
    // One read per invocation means every decision in this run is taken
    // against one coherent set of rules, and the version is a fact the
    // journal and the train's own record can both name.
    let conductor = Conductor::new(cfg, forge)?;
    let policy = conductor.resolve_policy().await;
    let conductor = conductor.with_policy(policy);
    if let Phase::Cancel { handle, reason } = &phase {
        return conductor.cancel(handle, reason).await;
    }
    for work in loop_work(&phase) {
        execute_work(&conductor, *work, dry, now).await?;
    }
    Ok(())
}

pub(super) async fn execute_work(
    conductor: &Conductor,
    work: Work,
    dry: bool,
    now: DateTime<Utc>,
) -> Result<()> {
    match work {
        Work::DrainPublishRequests => drain_publish_requests(conductor, dry, now).await,
        Work::Reconcile => conductor.reconcile(now).await?,
        Work::Board => conductor.board(now).await?,
        Work::Refresh => conductor.refresh().await?,
        Work::DrainRecoveryAssessments => drain_recovery_assessments(conductor).await,
        Work::GateQueue => {
            let observation = if dry {
                json!({"contract_version":1,"state":"unknown","reason":"dry run did not execute resident supervision"})
            } else {
                crate::gate::supervise_queue(
                    &conductor.http,
                    &conductor.cfg.jobs,
                    std::path::Path::new(&conductor.cfg.clone),
                    &conductor.cfg.gate_namespace,
                    // The conductor's own ceiling: the same env > gates
                    // bays > compiled chain every gate launch takes; the
                    // pass then holds it to the bays it reads strictly
                    // (item 0a78f8f8 — it was the policy's
                    // gate_max_concurrent).
                    crate::gate::max_concurrent(&conductor.http).await?,
                    now,
                )
                .await
            };
            if let Err(error) =
                crate::cadence::observations::handback(&json!({"gate_queue":observation}))
            {
                log(format!(
                    "resident gate supervision handback failed; this firing remains UNKNOWN: {error:#}"
                ));
            }
        }
    }
    Ok(())
}

/// Drain publish-request packets before the pass looks for cars, so a
/// branch a credential-less workspace filed since the last tick is on
/// the forge before reconcile/board see the dock — gateable in this
/// cycle instead of the next one. Same clone the conductor assembles
/// in; same `fork` remote `publish_car_branch` pushes car branches to.
///
/// Same failure posture as the branch sweep: the drain is a feeder,
/// not the train. A packet that will not drain (or a jobs API that is
/// away) is journaled and retried next tick; the conductor run that
/// called it stands — which is why this returns `()` and not a
/// `Result`. (A fallible write that could fail the loop froze every
/// landing once; see the sweep's own note.)
async fn drain_publish_requests(conductor: &Conductor, dry: bool, now: DateTime<Utc>) {
    if let Err(e) = crate::publish_requests::run(&conductor.cfg.clone, "fork", dry, now).await {
        log(format!("publish-request drain failed (run stands): {e:#}"));
    }
}

async fn drain_recovery_assessments(conductor: &Conductor) {
    if let Err(error) = super::diagnostic_adapter::drain_recovery_assessments(conductor).await {
        log(format!(
            "diagnostic recovery UNKNOWN (reconcile stands): {error:#}; assessment remains pending, no diagnostic pass recorded"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_reconcile_cadence_reaches_evidence_recovery_without_refresh_or_boarding() {
        let text = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/cadence/train-reconcile.toml"),
        )
        .unwrap();
        let bundle: toml::Value = toml::from_str(&text).unwrap();
        let rules = bundle["cadence_rule"].as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["status"].as_str(), Some("active"));
        assert_eq!(rules[0]["verb"].as_str(), Some("reconcile"));
        for phase in [Phase::Reconcile, Phase::Run] {
            let work = loop_work(&phase);
            let train = work.iter().position(|w| *w == Work::Reconcile).unwrap();
            let recovery = work
                .iter()
                .position(|w| *w == Work::DrainRecoveryAssessments)
                .unwrap();
            let queue = work.iter().position(|w| *w == Work::GateQueue).unwrap();
            assert!(train < recovery && recovery < queue);
            assert_eq!(
                work.iter()
                    .filter(|w| **w == Work::DrainRecoveryAssessments)
                    .count(),
                1
            );
        }
        assert!(!loop_work(&Phase::Reconcile).contains(&Work::Board));
        assert!(!loop_work(&Phase::Reconcile).contains(&Work::Refresh));
    }

    #[test]
    fn supervision_reader_and_actual_entry_verbs_are_the_same_roster() {
        for (verb, phase) in [
            ("reconcile", Phase::Reconcile),
            ("board", Phase::Board),
            ("run", Phase::Run),
            ("refresh", Phase::Refresh),
            ("preflight", Phase::Preflight),
        ] {
            assert_eq!(
                boss_jobs::gate_queue_observation::participates(verb),
                loop_work(&phase)
                    .iter()
                    .any(|work| matches!(work, Work::GateQueue)),
                "{verb}"
            );
        }
    }

    #[test]
    fn resident_gate_queue_runs_after_the_existing_priority_work() {
        for phase in [Phase::Reconcile, Phase::Board, Phase::Run, Phase::Refresh] {
            let work = loop_work(&phase);
            assert_eq!(
                format!("{:?}", work.last().unwrap()),
                "GateQueue",
                "every existing standing cadence must service accepted durable requests after train/dock work"
            );
        }
        assert!(loop_work(&Phase::Preflight).is_empty());
        assert!(
            loop_work(&Phase::Cancel {
                handle: "one".into(),
                reason: "operator judgement".into()
            })
            .is_empty()
        );
    }

    // ---------------------------------------------------------------
    // A cancel that cancelled nothing must not exit 0.
    // ---------------------------------------------------------------

    /// THE DEFECT (found 2026-09-10 by the builder of
    /// `fix/a-refused-consist-opens-no-train`). Losing the conductor's
    /// lock returned `Ok(())` from every phase, so `boss train cancel`
    /// printed success-shaped output and exited 0 without releasing a
    /// single car. An operator reads "cancelled", believes three cars
    /// are back on the dock, and they are still aboard a dead train
    /// holding the track — §Diagnosis's component that answered instead
    /// of erroring.
    ///
    /// Leaving AT ONCE is correct and deliberate; cancel must never
    /// wait on a contended lock. Only the report was wrong — so this
    /// pins BOTH halves, because a fix to either one alone is wrong:
    /// a zero budget that reports success is the defect, and a truthful
    /// report bought by making the operator's verb queue behind the
    /// loop is the regression.
    #[test]
    fn a_cancel_leaves_at_once_and_does_not_report_success() {
        let phase = Phase::Cancel {
            handle: "abcd1234".to_string(),
            reason: "CI red on a consist nobody can fix".to_string(),
        };
        assert_eq!(
            lock_wait_budget(&phase),
            Duration::ZERO,
            "an operator is standing at the prompt — cancel never waits"
        );
        let Contended::Abandoned(msg) = contended(&phase) else {
            panic!("a cancel that released no car has not succeeded");
        };
        // The operator must be able to read WHAT did not happen from
        // the line itself, without re-deriving it from the train.
        assert!(msg.contains("abcd1234"), "names the train: {msg}");
        assert!(msg.contains("NOT cancelled"), "names the omission: {msg}");
        assert!(msg.contains("lock"), "names the cause: {msg}");
    }

    /// The standing loop's phases are a different case, and stay quiet.
    /// The lock holder is running reconcile + board right now, so the
    /// work this invocation came to do is being done by the process
    /// that beat it here; a preflight has nothing further to prove
    /// while the locomotive is demonstrably pulling. Nothing else in
    /// the system will cancel an operator's named train.
    ///
    /// `Covered` is about abandonment, not about the exit code: a
    /// reconcile that spent its whole budget is still covered by the
    /// holder, and exits [`LOCK_CONTENDED_EXIT`] because it never ran.
    /// D1 of design 42279fb2: the dock's refresh is its own phase. It
    /// walks the dock and nothing else — no drain, no reconcile, no
    /// departure. It waits a bounded turn for the lock (backlog
    /// d846e0c8): leaving at once starved it behind the minute board,
    /// which fires on the same wall second.
    #[test]
    fn a_refresh_walks_the_dock_and_waits_a_bounded_turn_for_the_lock() {
        assert_eq!(
            loop_work(&Phase::Refresh),
            &[Work::Refresh, Work::GateQueue]
        );
        assert_eq!(lock_wait_budget(&Phase::Refresh), REFRESH_LOCK_WAIT);
        assert_eq!(contended(&Phase::Refresh), Contended::Covered);
    }

    // ---------------------------------------------------------------
    // The refresh waits its turn behind the board (d846e0c8).
    // ---------------------------------------------------------------

    /// The lock file the conductor takes, in this test's own scratch
    /// directory, and a second handle on it that HOLDS it — a flock
    /// conflicts across open file descriptions even in one process,
    /// which is what `gate_watch`'s verdict-lock test leans on too.
    fn a_held_conductor_lock(name: &str) -> (File, File) {
        let path = boss_testing::scratch_dir(name).join("lock");
        let holder = File::create(&path).unwrap();
        holder.try_lock().unwrap();
        let waiter = File::create(&path).unwrap();
        (holder, waiter)
    }

    #[test]
    fn a_waiter_preserves_the_lock_holders_identity() {
        let path = boss_testing::scratch_dir("conductor-holder-identity").join("lock");
        let mut holder = open_conductor_lock(&path).unwrap();
        holder.try_lock().unwrap();
        use std::io::Write;
        holder.write_all(b"refresh pid 42").unwrap();
        let waiter = open_conductor_lock(&path).unwrap();
        assert!(matches!(waiter.try_lock(), Err(TryLockError::WouldBlock)));
        assert_eq!(fs::read_to_string(&path).unwrap(), "refresh pid 42");
        holder.unlock().unwrap();
        waiter.try_lock().unwrap();
        waiter.unlock().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn refresh_stops_starting_work_after_its_lock_turn() {
        let deadline = tokio::time::Instant::now() + REFRESH_LOCK_WAIT;
        assert!(refresh_turn_remaining(Some(deadline)).is_ok());
        tokio::time::advance(REFRESH_LOCK_WAIT).await;
        assert!(
            refresh_turn_remaining(Some(deadline))
                .unwrap_err()
                .to_string()
                .contains("REFRESH YIELDED")
        );
        assert!(
            refresh_turn_remaining(None).is_ok(),
            "boarding has no refresh cutoff"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_board_waits_for_a_refresh_and_times_out_at_its_bound() {
        let (holder, waiter) = a_held_conductor_lock("board-refresh-contention");
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(4)).await;
            holder.unlock().unwrap();
        });
        assert_eq!(
            take_the_lock(&waiter, lock_wait_budget(&Phase::Board))
                .await
                .unwrap(),
            LockTurn::Taken,
            "a board must wait out a short refresh instead of leaving idle"
        );
        release.await.unwrap();
        waiter.unlock().unwrap();
        let (holder, waiter) = a_held_conductor_lock("board-contention-bound");
        let LockTurn::Contended(waited) = take_the_lock(&waiter, lock_wait_budget(&Phase::Board))
            .await
            .unwrap()
        else {
            panic!("a continuously held lock was taken");
        };
        assert!(waited >= REFRESH_LOCK_WAIT && waited <= REFRESH_LOCK_WAIT + LOCK_POLL);
        holder.unlock().unwrap();
    }

    /// THE DEFECT, measured 2026-10-20 13:26-14:02Z in the conductor's
    /// log: train-dock-refresh (wall, every 2 minutes, :00) and
    /// train-board-on-dock-depth (every minute, :00) fire on the same
    /// second; the board takes the lock for its 2-5 s judgement, and
    /// nineteen refresh firings in a row on a clear track printed
    /// "another conductor run holds the lock — leaving" and ran no pass.
    /// A refresh that meets a board-length holder must get the lock once
    /// the holder lets go, and well inside its own bound. The clock is
    /// tokio's paused clock, so the four seconds cost none.
    #[tokio::test(start_paused = true)]
    async fn a_refresh_that_finds_the_lock_held_runs_its_pass_once_a_short_holder_releases() {
        let (holder, waiter) = a_held_conductor_lock("conductor-lock-refresh-waits");
        // A flock belongs to the open file description, and every fork in
        // this test binary copies the holder's descriptor into the child
        // until it execs — the exec-handshake tests in carried_verdict.rs
        // hold children in pre_exec on purpose. A holder released by
        // `drop` stayed locked while such a copy lived, and the paused
        // clock turned those real milliseconds into 22 virtual seconds of
        // polling (a9ae095b, run ccd009fd). The copy is planted here so the
        // release is judged with it alive: an explicit unlock releases the
        // lock for every copy, which is what "the board lets go" means.
        let inherited = holder.try_clone().unwrap();
        let board_hold = Duration::from_secs(4);
        let board = tokio::spawn(async move {
            tokio::time::sleep(board_hold).await;
            holder.unlock().unwrap();
        });
        let since = tokio::time::Instant::now();
        let turn = take_the_lock(&waiter, lock_wait_budget(&Phase::Refresh))
            .await
            .unwrap();
        let waited = since.elapsed();
        assert_eq!(
            turn,
            LockTurn::Taken,
            "the refresh runs its pass after the board"
        );
        assert!(
            waited >= board_hold && waited <= board_hold + LOCK_POLL,
            "taken within one poll of the release, not at the bound: {waited:?}"
        );
        board.await.unwrap();
        drop(inherited);
    }

    /// And the bound is a bound: a holder that never lets go sends the
    /// refresh away once REFRESH_LOCK_WAIT has passed — not before, and
    /// not a second window later — with the line naming the wait.
    #[tokio::test(start_paused = true)]
    async fn a_refresh_leaves_once_its_bound_elapses_and_says_it_waited() {
        let (holder, waiter) = a_held_conductor_lock("conductor-lock-refresh-bound");
        let turn = take_the_lock(&waiter, lock_wait_budget(&Phase::Refresh))
            .await
            .unwrap();
        let LockTurn::Contended(waited) = turn else {
            panic!("a lock held throughout was taken: {turn:?}");
        };
        assert!(
            waited >= REFRESH_LOCK_WAIT && waited <= REFRESH_LOCK_WAIT + LOCK_POLL,
            "left at the bound: {waited:?}"
        );
        assert_eq!(
            lock_contended_line(waited),
            format!(
                "another conductor run holds the lock — leaving after waiting {}s",
                REFRESH_LOCK_WAIT.as_secs()
            )
        );
        drop(holder);
    }

    /// The bound fits inside the rule's own window, read from the bundle
    /// that declares it: a refresh that waited its whole turn has left
    /// before the next window fires, so the per-rule in-flight guard
    /// never has to skip one on its account.
    #[test]
    fn the_refresh_bound_ends_before_its_next_window() {
        let text = std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/cadence/train-dock-refresh.toml"),
        )
        .unwrap();
        let bundle: toml::Value = toml::from_str(&text).unwrap();
        let rule = &bundle["cadence_rule"].as_array().unwrap()[0];
        assert_eq!(rule["verb"].as_str(), Some("refresh"));
        let every = rule["every_minutes"].as_integer().unwrap();
        let window = Duration::from_secs(u64::try_from(every).unwrap() * 60);
        assert!(
            REFRESH_LOCK_WAIT + LOCK_POLL < window,
            "{REFRESH_LOCK_WAIT:?} must end inside the {window:?} window"
        );
        assert!(REFRESH_LOCK_WAIT > Duration::ZERO);
    }

    /// A free lock is taken at once, with no wait, by every phase.
    #[tokio::test(start_paused = true)]
    async fn a_free_lock_is_taken_at_once() {
        let path = boss_testing::scratch_dir("conductor-lock-free").join("lock");
        let lock = File::create(&path).unwrap();
        assert_eq!(
            take_the_lock(&lock, Duration::ZERO).await.unwrap(),
            LockTurn::Taken
        );
    }

    #[test]
    fn the_standing_loop_leaves_quietly_because_the_holder_covers_it() {
        for phase in [Phase::Preflight, Phase::Reconcile, Phase::Board, Phase::Run] {
            assert_eq!(contended(&phase), Contended::Covered);
        }
    }

    // ---------------------------------------------------------------
    // The publish-request drain rides every reconcile (03e81aa9).
    // ---------------------------------------------------------------

    /// THE DEFECT, measured 2026-09-15: publish-request 9f9fa486 was
    /// filed 16:47Z from a credential-less dev pod; train-reconcile
    /// fired at 17:00:45Z (rc 0) and the packet stayed at its publish
    /// step, because only `Phase::Run` drained — and the cadence
    /// registry fires `run` at 06:05 and 18:05 (rule train-window)
    /// while `reconcile` fires every ten minutes (rule
    /// train-reconcile). A 78-minute wait for a one-commit bundle; up
    /// to 12 h in the worst case. This is the table `run` walks, so
    /// what it asserts is the dispatch, not a description of it.
    #[test]
    fn a_reconcile_tick_drains_publish_requests_before_it_looks_for_cars() {
        assert_eq!(
            loop_work(&Phase::Reconcile),
            &[
                Work::DrainPublishRequests,
                Work::Reconcile,
                Work::DrainRecoveryAssessments,
                Work::GateQueue,
            ],
            "the 10-minute tick must push a filed branch before it reconciles"
        );
        assert_eq!(
            loop_work(&Phase::Run),
            &[
                Work::DrainPublishRequests,
                Work::Reconcile,
                Work::Board,
                Work::DrainRecoveryAssessments,
                Work::GateQueue
            ],
            "the window still drains first, then reconciles, then boards"
        );
        // A board has its own 60-second retry and must not queue
        // behind a forge push; preflight returns before the table is
        // read; cancel is an operator's verb on one named train.
        assert_eq!(loop_work(&Phase::Board), &[Work::Board, Work::GateQueue]);
        assert!(loop_work(&Phase::Preflight).is_empty());
        let cancel = Phase::Cancel {
            handle: "t".into(),
            reason: "r".into(),
        };
        assert!(loop_work(&cancel).is_empty());
    }
}
