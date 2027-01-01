//! `boss pool run <pool>` — one pool's runner, going until its row is
//! switched off — and `boss pool start-records`, the one act that starts
//! the records it keeps (item 5f7fd06c, part of 2ae53ee2; design
//! 59d3cd97). The rules are [`boss_jobs::build_pool_run`]'s; this fills
//! its doors with the system of record, waits, and says what each pass
//! did, one line each.
//!
//! WHO MAY RUN IT. The row's own account, named by `BOSS_ACTOR`: the
//! station serves a pull's receipt only to the account that pulled, and
//! the account's limit is written on its own work-session. Anyone else is
//! refused before the first read. The switch refuses first of all: only a
//! row that is `on` in this checkout and on the forge's main makes a runner,
//! and none ships so. An edit here stops a runner, and never starts one.
//!
//! WHERE A ROBOT RUNS. In the checkout this was started from, for at most
//! [`TURN_SECONDS`], as one turn of the factory loop does. Stopping the
//! runner stops no robot: the next runner finds them in the ledger.

use std::num::NonZeroU64;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use tokio::runtime::Handle;

use boss_jobs::build_pool_launcher::{Deadline, RobotLauncher};
use boss_jobs::build_pool_pass::{Doors, Stopped};
use boss_jobs::build_pool_pause::Pause;
use boss_jobs::build_pool_records::{ledger, start};
use boss_jobs::build_pool_run::{self, Said, Writes};
use boss_jobs::build_pool_runner::{NotOn, Runner, RunnerRow, Tick};
use boss_jobs::build_pool_settle::Served;
use boss_jobs::build_pool_store::FileJournalStore;
use boss_jobs::conditional_metadata::Command;

use crate::pool_runners::{Bases, asked, hold, served};

/// A robot's bound and its grace, the factory loop's own for one turn
/// (`FACTORY_TURN_TIMEOUT` and `timeout --kill-after`).
const TURN_SECONDS: NonZeroU64 = NonZeroU64::new(7200).unwrap();
const TURN_GRACE: u64 = 60;

/// Between passes, and the most a failing read stretches that to.
const INTERVAL: Duration = Duration::from_secs(60);
const CEILING: Duration = Duration::from_secs(600);

/// Where the records live when no `--records` says: under the home the
/// dev pod keeps on its own volume, beside `boss`'s other state.
pub(crate) fn records_dir(given: Option<PathBuf>) -> Result<PathBuf> {
    given
        .or_else(|| dirs::home_dir().map(|home| home.join(".config/boss/pool-runners")))
        .context("no home directory is known: name the records' place with --records")
}

/// `boss pool start-records`.
pub fn start_records(records: Option<PathBuf>) -> Result<()> {
    let records = records_dir(records)?;
    let rows = crate::pool_runners::rows(&crate::brief::repo_root()?)?;
    let instance = crate::sor_client::jobs_base()?;
    let created = start(&records, &instance, &rows).map_err(|why| anyhow!(why))?;
    for path in &created {
        println!("started {}", path.display());
    }
    if created.is_empty() {
        println!(
            "every record under {} was already started",
            records.display()
        );
    }
    Ok(())
}

/// `boss pool run <pool>`.
pub async fn run(pool: &str, records: Option<PathBuf>) -> Result<()> {
    let root = crate::brief::repo_root()?;
    let runner = Runner::from_checkout(&root, pool).map_err(|why| anyhow!(not_on(&why)))?;
    may_run(runner.row(), crate::identity::caller())?;
    let records = records_dir(records)?;
    println!("{pool}: records under {}", records.display());
    let jobs = crate::sor_client::jobs_base()?;
    let content = crate::tenant_publish::service_on_door(&jobs, "content")?;
    let doors = Sor {
        http: crate::sor_client::machine_client()?,
        jobs,
        content,
        runtime: Handle::current(),
    };
    let wordings = crate::rule::seat_limit::current().await?;
    let launcher = RobotLauncher::open(
        &ledger(&records, pool),
        &runner,
        &root,
        wordings,
        Deadline {
            seconds: TURN_SECONDS,
            grace: TURN_GRACE,
        },
    )
    .map_err(|why| anyhow!("{why}; `boss pool start-records` starts a pool's records once"))?;
    // The passes are blocking code over async doors, so they get a thread
    // of their own and hand each read back to this runtime.
    let stopped = tokio::task::spawn_blocking(move || go(&root, runner, doors, launcher, &records))
        .await
        .context("the runner's passes panicked")??;
    match stopped {
        Stopped::NotOn(why) => println!("stopped: {}", not_on(&why)),
        Stopped::RowChanged => {
            println!("stopped: {pool}'s row now names another account, agent, CLI or login home")
        }
        Stopped::Asked => {}
    }
    Ok(())
}

fn go(
    root: &Path,
    mut runner: Runner,
    doors: Sor,
    mut launcher: RobotLauncher,
    records: &Path,
) -> Result<Stopped> {
    let mut store = FileJournalStore::new(records, &doors.jobs, runner.row().identity());
    let pause = Pause::new(INTERVAL, CEILING).map_err(|why| anyhow!(why))?;
    Ok(build_pool_run::run(
        root,
        &mut runner,
        &doors,
        &mut store,
        &mut launcher,
        pause,
        |what, wait| {
            println!(
                "{} {}",
                crate::sor_client::stamp(doors.now()),
                line(&what, wait)
            );
            std::thread::sleep(wait);
            ControlFlow::Continue(())
        },
    ))
}

/// Refuses every caller but `row`'s own account.
fn may_run(row: &RunnerRow, caller: Option<crate::identity::Caller>) -> Result<()> {
    match caller {
        Some(caller) if caller.id == row.account => Ok(()),
        Some(caller) => bail!(
            "{}'s runner runs as {}, and this is {}",
            row.pool,
            row.account,
            caller.id
        ),
        None => bail!(
            "{}'s runner runs as {}, and nothing names the caller: export {}={}",
            row.pool,
            row.account,
            crate::identity::ACTOR_ENV,
            row.account
        ),
    }
}

/// The system of record, asked from the passes' own thread.
struct Sor {
    http: crate::machine_http::MachineClient,
    jobs: String,
    content: String,
    runtime: Handle,
}

impl Doors for Sor {
    fn get(&self, path: &str) -> Result<Served, String> {
        let bases = Bases {
            jobs: &self.jobs,
            content: &self.content,
        };
        self.runtime
            .block_on(served(&self.http, bases.serving(path), path))
            .map_err(|error| format!("{error:#}"))
    }

    fn now(&self) -> DateTime<Utc> {
        boss_clock_client::wall_now()
    }
}

impl Writes for Sor {
    fn post(&self, path: &str, command: &Command) -> Result<Served, String> {
        let body = serde_json::to_value(command).map_err(|error| error.to_string())?;
        self.runtime
            .block_on(asked(
                &self.http,
                &self.jobs,
                reqwest::Method::POST,
                path,
                Some(body),
            ))
            .map_err(|error| format!("{error:#}"))
    }
}

pub(crate) fn not_on(why: &NotOn) -> String {
    match why {
        NotOn::Unread { error } => format!("the runner file could not be read: {error}"),
        NotOn::Rows(error) => format!("the runner file does not parse: {error:?}"),
        NotOn::NoRow { pool } => format!("no row of the runner file names {pool}"),
        NotOn::SwitchedOff { pool } => format!("{pool}'s row is switched off"),
        NotOn::NotLanded { pool } => format!(
            "{pool}'s row in this checkout is not the one on the forge's main: a pool is \
             switched on by a landed change, in a checkout that is up to date with it"
        ),
    }
}

/// One line for what a runner said, with the wait after it.
fn line(what: &Said<'_>, wait: Duration) -> String {
    let words = match what {
        Said::Pass(pass) => {
            let mut words = tick(&pass.tick);
            for why in &pass.unread {
                words.push_str(&format!("; UNREAD {why}"));
            }
            words
        }
        Said::Limit(Ok(attempts)) => {
            format!("the account's limit is recorded, for attempts {attempts:?}")
        }
        Said::Limit(Err(why)) => format!("the account's limit is NOT recorded: {why}"),
    };
    match wait.as_secs() {
        0 => words,
        seconds => format!("{words}; next in {seconds} s"),
    }
}

fn tick(tick: &Tick) -> String {
    match tick {
        Tick::Started { attempt, request } => {
            format!("STARTED the robot of attempt {attempt}, request {request}")
        }
        Tick::Resent { attempt, request } => {
            format!("SENT AGAIN the pull of attempt {attempt}, request {request}")
        }
        Tick::LaunchFailed {
            attempt,
            request,
            error,
        } => format!("attempt {attempt} is reserved under {request}, NOT STARTED: {error}"),
        Tick::Settled { attempt } => format!("settled attempt {attempt}"),
        Tick::Held(why) => format!("held: {}", hold(*why)),
        Tick::ReservationUnread => "held: the build station's reservation is unread".into(),
        Tick::Unsettled {
            attempt,
            request,
            age,
            reason,
            unread: _,
        } => format!(
            "attempt {attempt} is outstanding for {} min under {request}: {reason}",
            age.num_minutes()
        ),
        Tick::StillRunning { attempt, overdue } => format!(
            "held: attempt {attempt} pulled nothing and its robot still runs, {} min overdue",
            overdue.num_minutes()
        ),
        Tick::RobotsUnread(why) => format!("held: the robots could not be read: {why}"),
        Tick::Limited { at } => {
            format!(
                "a robot ended on the account's limit at {}",
                crate::sor_client::stamp(*at)
            )
        }
        Tick::LimitUnread { at } => format!(
            "whether a robot that ended at {} reached the account's limit could not be read",
            crate::sor_client::stamp(*at)
        ),
        Tick::Resting { since } => format!(
            "held: no reading of the pool is newer than the robot that ended at {}",
            crate::sor_client::stamp(*since)
        ),
        Tick::Blocked(why) => format!("held: {why:?}"),
        Tick::StoreUnread(why) => format!("held: the pull journal is unread: {}", why.0),
        Tick::JournalLost => {
            "HELD UNTIL A PERSON ACTS: robots were started and the pull journal is gone".into()
        }
        Tick::Raced => "another runner moved the pull journal first; nothing was started".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_jobs::build_pool_pass::Pass;
    use boss_jobs::build_pool_runner::{RUNNERS_FILE, Switch, parse_rows};

    const ROW: &str = "robots:sol codex@algedonic.dev agent-codex codex /work/home/.codex";

    fn row() -> RunnerRow {
        parse_rows(&format!("{ROW} on\n")).unwrap().remove(0)
    }

    fn caller(id: &str) -> Option<crate::identity::Caller> {
        crate::identity::resolve_from(Some(id.into()), None)
    }

    #[test]
    fn only_the_rows_own_account_runs_its_runner() {
        assert!(may_run(&row(), caller("codex@algedonic.dev")).is_ok());
        for (who, said) in [
            (
                caller("claude@algedonic.dev"),
                "this is claude@algedonic.dev",
            ),
            (None, "export BOSS_ACTOR=codex@algedonic.dev"),
        ] {
            let why = may_run(&row(), who).unwrap_err().to_string();
            assert!(why.contains(said), "{why}");
        }
    }

    /// The robot's bound is the factory loop's, read out of the loop.
    #[test]
    fn a_robot_gets_the_factory_loops_bound() {
        let text =
            std::fs::read_to_string(boss_testing::repo_root().join("infra/dev/factory-loop.sh"))
                .unwrap();
        for said in [
            format!("turn_timeout=${{FACTORY_TURN_TIMEOUT:-{TURN_SECONDS}}}\n"),
            format!("timeout --kill-after={TURN_GRACE} \"$turn_timeout\""),
        ] {
            assert_eq!(text.matches(&said).count(), 1, "{said}");
        }
    }

    /// The shipped rows are off, so the verb refuses each before anything
    /// else is read.
    #[tokio::test]
    async fn a_switched_off_row_is_refused_before_anything_is_read() {
        let rows = crate::pool_runners::rows(&crate::brief::repo_root().unwrap()).unwrap();
        assert!(!rows.is_empty(), "{RUNNERS_FILE}");
        for row in rows.iter().filter(|row| row.switch == Switch::Off) {
            let absent = PathBuf::from("/nonexistent/records");
            let why = run(&row.pool, Some(absent)).await.unwrap_err();
            assert_eq!(
                why.to_string(),
                format!("{}'s row is switched off", row.pool)
            );
        }
    }

    #[test]
    fn a_line_says_the_pass_what_it_could_not_read_and_the_wait() {
        let pass = Pass {
            tick: Tick::ReservationUnread,
            unread: vec!["the feed: x".into()],
        };
        assert_eq!(
            line(&Said::Pass(&pass), Duration::from_secs(120)),
            "held: the build station's reservation is unread; UNREAD the feed: x; next in 120 s"
        );
        assert_eq!(
            line(&Said::Limit(&Ok(vec![3])), Duration::ZERO),
            "the account's limit is recorded, for attempts [3]"
        );
        assert_eq!(
            line(&Said::Limit(&Err("x".into())), INTERVAL),
            "the account's limit is NOT recorded: x; next in 60 s"
        );
    }

    #[test]
    fn records_live_where_they_are_named() {
        let given = PathBuf::from("/fixture");
        assert_eq!(records_dir(Some(given.clone())).unwrap(), given);
        if let Some(home) = dirs::home_dir() {
            assert!(records_dir(None).unwrap().starts_with(home));
        }
    }
}
