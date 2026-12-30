//! A pool runner's whole life (item 5f7fd06c, part of 2ae53ee2; design
//! 59d3cd97): the passes of [`crate::build_pool_pass::drive`], and what
//! they leave to their caller, an account's limit put on the served
//! record.
//!
//! A LIMIT IS RECORDED BEFORE THE NEXT PASS. The launcher refuses every
//! start until the limit an earlier robot ended on is recorded, and it
//! says so only once a pull is reserved. So the passes stop at a limit
//! and go on when the record shows it. A write that is refused or lost is
//! asked for again after a wait that grows, and a runner that starts
//! again is told of the limit again, because its ledger still holds it.
//!
//! The switch is read before each of those tries as before each pass.

use std::ops::ControlFlow;
use std::path::Path;
use std::time::Duration;

use crate::build_pool_launcher::{Ending, RobotLauncher, RobotState};
use crate::build_pool_limit::{Step, record};
use crate::build_pool_pass::{Doors, Pass, Stopped, drive, open_sessions};
use crate::build_pool_pause::Pause;
use crate::build_pool_runner::{JournalStore, Runner, RunnerRow, Tick};
use crate::build_pool_settle::Served;
use crate::conditional_metadata::Command;

/// The one write a runner makes itself: an account's limit, on that
/// account's own work-session.
pub trait Writes {
    /// What `POST path` answered, or why it could not be sent.
    fn post(&self, path: &str, command: &Command) -> Result<Served, String>;
}

/// What a runner says as it goes, with the wait owed after it.
#[derive(Debug)]
pub enum Said<'a> {
    Pass(&'a Pass),
    /// The attempts whose limit is now on the record, or why one is not.
    Limit(&'a Result<Vec<u64>, String>),
}

/// Run `runner` until its row in `root` is no longer its to run, or `say`
/// breaks. `say` does the waiting.
pub fn run(
    root: &Path,
    runner: &mut Runner,
    doors: &(impl Doors + Writes),
    store: &mut impl JournalStore,
    launch: &mut RobotLauncher,
    pause: Pause,
    mut say: impl FnMut(Said<'_>, Duration) -> ControlFlow<()>,
) -> Stopped {
    loop {
        let mut limited = false;
        let stopped = drive(root, runner, doors, store, launch, pause, |pass, wait| {
            limited = matches!(pass.tick, Tick::Limited { .. });
            let wait = if limited { Duration::ZERO } else { wait };
            let said = say(Said::Pass(pass), wait);
            // The caller's own break ends the runner, limit or none.
            limited &= said.is_continue();
            if limited {
                ControlFlow::Break(())
            } else {
                said
            }
        });
        if !limited {
            return stopped;
        }
        let mut last = None;
        loop {
            let recorded = rest(runner.row(), launch, doors);
            let wait = match recorded {
                Ok(_) => Duration::ZERO,
                Err(_) => pause.grown(last),
            };
            last = Some(wait);
            if say(Said::Limit(&recorded), wait).is_break() {
                return Stopped::Asked;
            }
            if recorded.is_ok() {
                break;
            }
            if let Some(stopped) = no_longer(root, runner) {
                return stopped;
            }
        }
    }
}

fn no_longer(root: &Path, runner: &Runner) -> Option<Stopped> {
    match Runner::from_checkout(root, &runner.row().pool) {
        Err(why) => Some(Stopped::NotOn(why)),
        Ok(now) => (now.row() != runner.row()).then_some(Stopped::RowChanged),
    }
}

/// Put every limit `row`'s robots ended on, and the launcher still waits
/// for, on the served record. The attempts recorded, or why one is not.
fn rest(
    row: &RunnerRow,
    launch: &mut RobotLauncher,
    doors: &(impl Doors + Writes),
) -> Result<Vec<u64>, String> {
    let mut recorded = Vec::new();
    for robot in launch.survey()? {
        if !matches!(
            robot.state,
            RobotState::Ended {
                ending: Ending::Limited { .. },
                ..
            }
        ) {
            continue;
        }
        let proof = match record(row, &robot, &open_sessions(doors)?)? {
            Step::Recorded(proof) => proof,
            Step::Write { path, command } => {
                // Whatever the door answers, only a new read is proof.
                let answer = doors.post(&path, &command);
                match record(row, &robot, &open_sessions(doors)?)? {
                    Step::Recorded(proof) => proof,
                    Step::Write { .. } => {
                        return Err(format!(
                            "attempt {}'s limit is not on the record; {path} {}",
                            robot.attempt,
                            match answer {
                                Ok(served) =>
                                    format!("answered {}: {}", served.status, served.body),
                                Err(why) => format!("could not be asked: {why}"),
                            }
                        ));
                    }
                }
            }
        };
        launch.limit_recorded(&proof)?;
        recorded.push(robot.attempt);
    }
    Ok(recorded)
}

#[cfg(test)]
#[path = "build_pool_run_tests.rs"]
mod tests;
