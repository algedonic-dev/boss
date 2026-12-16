//! The pool runner's process launcher (item 79a3f319, part of 2ae53ee2;
//! design 59d3cd97). The runner ([`crate::build_pool_runner`]) landed
//! with a [`Launch`] seam only test doubles filled: nothing started a
//! robot for a reserved pull, saw it exit, or knew it after a restart.
//!
//! WHO HOLDS THE RESERVATION. [`RobotLauncher::launch`] starts one small
//! shell ([`WRAPPER`]) that waits to be released. Its process is written
//! to the ledger, synced, and only then released, so every robot that
//! ever runs anything is one the ledger names. A launcher that dies
//! before the release closes the pipe and the shell ends having run
//! nothing. Released, it runs the pull, then the CLI turn fed the brief
//! the pull printed, and writes each exit status beside them: a robot
//! outlives the runner that started it, and nobody else could see it end.
//!
//! WHICH PROCESS IT IS. A pid is reused, so the ledger keeps the pid with
//! its start time, the boot and the pid namespace it was read in. The
//! same four say it is still running. Another process under the pid says
//! it is gone with everything it left in its process group, because the
//! kernel hands a number out again only once no group uses it. Anything
//! that cannot be read is UNKNOWN: never stopped, so never started again.
//!
//! AFTER THE POD IS REPLACED its pids are not ours to read. Every robot
//! holds a lock on a file of its start, [`ALIVE`], taken before its shell
//! exists and inherited by what that shell runs. The kernel frees it when
//! the last holder ends, and shows that to any process of the same boot,
//! so there a free lock is a robot that ended. Under another boot a free
//! one proves nothing, because another host's locks may not show here:
//! that robot is LOST, and nothing here will ever say it ended. Its pull
//! may be sent again under the same request, where the station keeps the
//! two to one claim ([`crate::build_pool_runner::Tick::Resent`]). A held
//! lock is a robot still alive, under any boot.
//!
//! HOW IT ENDED ([`Ending`]). The account's limit is judged by the rule
//! the factory loop reads
//! ([`crate::operating_rules::ProviderLimitPattern::evidence`]). A limit
//! stops this launcher, across a restart too, until it is shown on the
//! account's served record ([`crate::build_pool_limit`]).
//!
//! WHAT IT DOES NOT DO. It signals nothing and bounds nothing: a robot
//! that never ends is reported running. A process the CLI moved into
//! another process group is not seen, as `boss dispatch --launch` does
//! not see one (dispatch_launch.rs, NOT DONE HERE). After a pod is
//! replaced, nor is a process that closed the lock it inherited and
//! outlived both the shell and its command. A robot runs as the
//! launcher's own Unix account and could write these files itself.
//!
//! INERT. A launcher is opened only for a [`Runner`], which the runner
//! file's `switch` column alone makes, and every row ships `off`. The
//! ledger's directory is the caller's to choose, on a volume that
//! outlives the pod; nothing names one, and nothing calls this module.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{BufReader, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::build_pool_limit::Recorded;
use crate::build_pool_plan::PoolIdentity;
use crate::build_pool_runner::{Cli, Launch, RobotCommand, RobotExit, Runner};
use crate::operating_rules::{ProviderLimitPattern, SeatLimitWordings};

const LEDGER: &str = "ledger.json";
const LOCK: &str = "ledger.lock";
/// Robots not yet known to have ended, and limits not yet recorded.
const ROBOTS: &str = "robots";
/// Robots that ended, kept as evidence.
const ENDED: &str = "ended";

const START: &str = "start.json";
const PROCESS: &str = "process.json";
const ENDING: &str = "ending.json";
/// Locked for as long as the robot's shell or a command of its runs.
const ALIVE: &str = "robot.lock";
const BRIEF: &str = "brief";
const PULL_EXIT: &str = "pull.exit";
const TURN_OUT: &str = "turn.out";
const TURN_EXIT: &str = "turn.exit";

/// What releases [`WRAPPER`].
const RELEASE: &[u8] = b"go\n";

/// The robot's leader: wait for the release, pull, then run the turn on
/// the brief. `$1` is the start's directory, `$2` how many words the pull
/// is; the pull's and the turn's words follow. Each status is one line
/// written whole, and a status that cannot be written runs nothing more.
/// A pull that answered with no brief runs no turn (an empty station
/// exits 0 and prints nothing), as infra/dev/factory-loop.sh does. It is
/// given the locked [`ALIVE`] as its error output, the one way to hand it
/// on without unsafe code, and moves it where both commands inherit it.
const WRAPPER: &str = r#"exec 9>&2 2>/dev/null
IFS= read -r go && [ "$go" = go ] || exit 0
exec </dev/null
dir=$1 words=$2
shift 2
"${@:1:words}" >"$dir/brief" 2>"$dir/pull.err"
code=$?
printf '%s\n' "$code" >"$dir/pull.exit" || exit 1
[ "$code" -eq 0 ] && [ -s "$dir/brief" ] || exit 0
"${@:words+1}" <"$dir/brief" >"$dir/turn.out" 2>&1
code=$?
printf '%s\n' "$code" >"$dir/turn.exit"
"#;

/// Whose robots the ledger holds.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Owner {
    account: String,
    agent: String,
    pool: String,
}

impl Owner {
    fn of(owner: PoolIdentity<'_>) -> Self {
        Self {
            account: owner.account.into(),
            agent: owner.agent.into(),
            pool: owner.pool.into(),
        }
    }
}

/// One start, written before its process exists.
#[derive(Debug, Deserialize, Serialize)]
struct Start {
    attempt: u64,
    request: Uuid,
    pull: Vec<String>,
    run: Vec<String>,
    /// Names only: a value may be a secret.
    env_names: Vec<String>,
    at: DateTime<Utc>,
}

/// The process that leads a robot, told apart from a later one under the
/// same pid.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Process {
    /// Also the id of the process group it leads.
    pub pid: u32,
    /// `/proc/<pid>/stat`'s start time, in clock ticks since the boot.
    pub start_ticks: u64,
    pub boot_id: String,
    /// The inode of the pid namespace the pid was read in.
    pub pid_namespace: u64,
}

/// How a robot ended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "ending", rename_all = "kebab-case")]
pub enum Ending {
    /// The CLI's turn exited 0.
    Finished,
    /// The pull exited 0 and printed no brief, so no turn was started.
    NoBrief,
    /// The pull exited `code`, so no turn was started.
    PullFailed { code: i32 },
    /// The CLI said the account is at its limit. `resets` are the reset
    /// clauses it printed, as it printed them.
    Limited { code: i32, resets: Vec<String> },
    /// The turn exited `code` with no limit named, or (`None`) the robot
    /// is gone and left no exit status: it was killed.
    Crashed { code: Option<i32> },
    /// The launcher stopped before it released the robot, which then ran
    /// nothing.
    NeverReleased,
}

#[derive(Debug, Deserialize, Serialize)]
struct Ended {
    #[serde(flatten)]
    ending: Ending,
    /// When a launcher first saw it, not when it happened.
    at: DateTime<Utc>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RobotState {
    Running(Process),
    Ended {
        ending: Ending,
        at: DateTime<Utc>,
    },
    /// Its leader cannot be seen running, and something it started can:
    /// its lock is held, or its process group is not empty. It ends when
    /// that does.
    Alive {
        why: String,
    },
    /// It was started under another boot and nothing of it shows here, so
    /// nothing here will ever tell whether it ended.
    Lost {
        why: String,
    },
    /// Whether it still runs cannot be told. Never read as stopped.
    Unknown {
        why: String,
    },
}

/// One start the ledger holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Robot {
    pub attempt: u64,
    /// Which start of the attempt, from 1.
    pub start: u32,
    /// `None` when the start's own record cannot be read.
    pub request: Option<Uuid>,
    pub state: RobotState,
}

impl Robot {
    fn limited(&self) -> Option<DateTime<Utc>> {
        match self.state {
            RobotState::Ended {
                ending: Ending::Limited { .. },
                at,
            } => Some(at),
            _ => None,
        }
    }
}

/// One pool's robots on this host, over a ledger that outlives the
/// runner.
#[derive(Debug)]
pub struct RobotLauncher {
    dir: PathBuf,
    owner: Owner,
    /// Where a robot's two commands run.
    checkout: PathBuf,
    limits: ProviderLimitPattern,
    /// The robots this process started, held to be reaped.
    children: Vec<Child>,
    /// Exits seen and not yet handed to [`Launch::exited`].
    exits: Vec<RobotExit>,
    /// The starts whose ending went into `exits`.
    told: BTreeSet<(u64, u32)>,
}

impl RobotLauncher {
    /// Start `owner`'s ledger in `dir`, which must exist. Refuses when one
    /// is already there: starting it again would forget a live robot.
    pub fn create(dir: &Path, owner: PoolIdentity<'_>) -> Result<(), String> {
        let _lock = Lock::take(dir, true)?;
        let ledger = dir.join(LEDGER);
        // `try_exists`, not `exists`: an unreadable directory is not an
        // absent ledger.
        match ledger.try_exists() {
            Ok(false) => {}
            Ok(true) => return Err(format!("{} already exists", ledger.display())),
            Err(error) => return Err(failed("reading", &ledger, &error)),
        }
        for name in [ROBOTS, ENDED] {
            private_dir(&dir.join(name))?;
        }
        write(dir, LEDGER, &Owner::of(owner))
    }

    /// `runner`'s launcher over the ledger [`RobotLauncher::create`]
    /// started in `dir`. `checkout` is where its robots run, and
    /// `wordings` the limit rule the caller read.
    pub fn open(
        dir: &Path,
        runner: &Runner,
        checkout: &Path,
        wordings: SeatLimitWordings,
    ) -> Result<Self, String> {
        let launcher = Self {
            dir: dir.into(),
            owner: Owner::of(runner.row().identity()),
            checkout: checkout.into(),
            limits: match runner.row().cli {
                Cli::Codex => wordings.codex,
                Cli::Claude => wordings.claude,
            },
            children: Vec::new(),
            exits: Vec::new(),
            told: BTreeSet::new(),
        };
        launcher.confirm()?;
        Ok(launcher)
    }

    /// A missing ledger is an error and never "no robots": a lost volume
    /// would otherwise start a live robot's attempt again.
    fn confirm(&self) -> Result<(), String> {
        let held: Owner = read(&self.dir, LEDGER)?
            .ok_or_else(|| format!("{} holds no robot ledger", self.dir.display()))?;
        if held != self.owner {
            return Err(format!(
                "{} is the ledger of {held:?}, not {:?}",
                self.dir.display(),
                self.owner
            ));
        }
        Ok(())
    }

    /// Every robot not yet known to have ended, those first seen to have
    /// ended in this pass, and each limit not yet recorded.
    pub fn survey(&mut self) -> Result<Vec<Robot>, String> {
        let _lock = Lock::take(&self.dir, false)?;
        self.surveyed()
    }

    /// The limit an attempt ended on is on the account's served record:
    /// this launcher may start robots again.
    pub fn limit_recorded(&mut self, recorded: &Recorded) -> Result<(), String> {
        if recorded.pool() != self.owner.pool {
            return Err(format!(
                "{}'s limit is not one of {}'s",
                recorded.pool(),
                self.owner.pool
            ));
        }
        let _lock = Lock::take(&self.dir, false)?;
        for robot in self.surveyed()? {
            if robot.attempt == recorded.attempt() && robot.limited().is_some() {
                self.retire(robot.attempt, robot.start)?;
            }
        }
        Ok(())
    }

    /// [`RobotLauncher::survey`] for a caller that holds the lock, so no
    /// launcher is between a start's record and its process.
    fn surveyed(&mut self) -> Result<Vec<Robot>, String> {
        self.confirm()?;
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        let mut robots = Vec::new();
        for (attempt, start) in starts(&self.dir.join(ROBOTS))? {
            let dir = self.dir.join(ROBOTS).join(name(attempt, start));
            let request = read::<Start>(&dir, START).ok().flatten();
            let state = match self.judge(&dir) {
                Ok(state) => state,
                Err(why) => RobotState::Unknown { why },
            };
            let robot = Robot {
                attempt,
                start,
                request: request.map(|start| start.request),
                state,
            };
            if let RobotState::Ended { at, .. } = robot.state {
                let limited = robot.limited().is_some();
                if self.told.insert((attempt, start)) {
                    self.exits.push(RobotExit {
                        attempt,
                        limited,
                        at,
                    });
                }
                if !limited {
                    self.retire(attempt, start)?;
                }
            }
            robots.push(robot);
        }
        Ok(robots)
    }

    fn judge(&self, dir: &Path) -> Result<RobotState, String> {
        if let Some(Ended { ending, at }) = read(dir, ENDING)? {
            return Ok(RobotState::Ended { ending, at });
        }
        let ending = match self.written(dir)? {
            Some(ending) => ending,
            None => match read::<Process>(dir, PROCESS)? {
                None => Ending::NeverReleased,
                Some(process) => match look(dir, &process)? {
                    Life::Running => return Ok(RobotState::Running(process)),
                    Life::Alive(why) => return Ok(RobotState::Alive { why }),
                    Life::Lost(why) => return Ok(RobotState::Lost { why }),
                    // It may have written its exit and gone since the
                    // read above.
                    Life::Gone => self.written(dir)?.unwrap_or(Ending::Crashed { code: None }),
                },
            },
        };
        let ended = Ended {
            ending,
            at: boss_clock_client::wall_now(),
        };
        write(dir, ENDING, &ended)?;
        Ok(RobotState::Ended {
            ending: ended.ending,
            at: ended.at,
        })
    }

    /// The ending the robot's own exit statuses say, once they do.
    fn written(&self, dir: &Path) -> Result<Option<Ending>, String> {
        let Some(pull) = exit_code(&dir.join(PULL_EXIT))? else {
            return Ok(None);
        };
        if pull != 0 {
            return Ok(Some(Ending::PullFailed { code: pull }));
        }
        let brief = dir.join(BRIEF);
        let printed = brief
            .metadata()
            .map_err(|error| failed("reading", &brief, &error))?
            .len();
        if printed == 0 {
            return Ok(Some(Ending::NoBrief));
        }
        let Some(code) = exit_code(&dir.join(TURN_EXIT))? else {
            return Ok(None);
        };
        // Unread output is not "no limit": the robot stays unknown, and
        // its attempt held, until the output reads.
        let output = dir.join(TURN_OUT);
        let (limited, resets) = File::open(&output)
            .and_then(|file| self.limits.evidence(BufReader::new(file), code != 0))
            .map_err(|error| failed("reading", &output, &error))?;
        Ok(Some(match (limited, code) {
            (true, code) => Ending::Limited { code, resets },
            (false, 0) => Ending::Finished,
            (false, code) => Ending::Crashed { code: Some(code) },
        }))
    }

    fn retire(&self, attempt: u64, start: u32) -> Result<(), String> {
        let name = name(attempt, start);
        let from = self.dir.join(ROBOTS).join(&name);
        std::fs::rename(&from, self.dir.join(ENDED).join(&name))
            .map_err(|error| failed("retiring", &from, &error))
    }

    /// Read the active and retired starts under one ledger lock. An end in
    /// the retired directory says nothing about a later start that may live.
    fn all_ended(&mut self, attempt: u64, request: Uuid) -> Result<Option<u32>, String> {
        let _lock = Lock::take(&self.dir, false)?;
        let mut last = None;
        for robot in self
            .surveyed()?
            .into_iter()
            .filter(|robot| robot.attempt == attempt)
        {
            match robot.state {
                RobotState::Ended { .. } if robot.request == Some(request) => {
                    last = last.max(Some(robot.start));
                }
                _ => return Ok(None),
            }
        }
        let retired = self.dir.join(ENDED);
        for (saved_attempt, start) in starts(&retired)? {
            if saved_attempt != attempt {
                continue;
            }
            let dir = retired.join(name(attempt, start));
            let recorded: Option<Start> = read(&dir, START)?;
            let ending: Option<Ended> = read(&dir, ENDING)?;
            match (recorded, ending) {
                (Some(recorded), Some(_))
                    if recorded.attempt == attempt && recorded.request == request =>
                {
                    last = last.max(Some(start));
                }
                _ => return Ok(None),
            }
        }
        Ok(last)
    }

    /// Why `robot` may not start, or which start of its attempt it is.
    fn admit(&mut self, robot: &RobotCommand) -> Result<u32, String> {
        if robot.pull.is_empty() || robot.run.is_empty() {
            return Err("a robot is a pull and a turn, and one of them is empty".into());
        }
        let signer = robot.env.iter().find(|(name, _)| name == "BOSS_ACTOR");
        if signer.map(|(_, account)| account) != Some(&self.owner.account) {
            return Err(format!(
                "the robot does not sign as this ledger's account {}",
                self.owner.account
            ));
        }
        let mut last = 0;
        for seen in self.surveyed()? {
            if let Some(at) = seen.limited() {
                return Err(format!(
                    "{} reached its limit in attempt {} (seen {at}), and that is not recorded yet",
                    self.owner.account, seen.attempt
                ));
            }
            if seen.attempt != robot.attempt && seen.request != Some(robot.request) {
                continue;
            }
            match seen.state {
                RobotState::Ended { .. } => {}
                RobotState::Running(process) => {
                    return Err(format!(
                        "attempt {}'s robot still runs as pid {}",
                        seen.attempt, process.pid
                    ));
                }
                // Its pull may go again, under its own request only. The
                // start stays in the ledger, so the next is numbered
                // past it.
                RobotState::Lost { .. }
                    if seen.attempt == robot.attempt && seen.request == Some(robot.request) =>
                {
                    last = last.max(seen.start);
                }
                RobotState::Lost { why } => {
                    return Err(format!(
                        "attempt {}'s robot was lost, and this is not its own pull sent again: \
                         {why}",
                        seen.attempt
                    ));
                }
                RobotState::Alive { why } => {
                    return Err(format!(
                        "attempt {}'s robot is still alive: {why}",
                        seen.attempt
                    ));
                }
                RobotState::Unknown { why } => {
                    return Err(format!(
                        "whether attempt {}'s robot still runs cannot be told: {why}",
                        seen.attempt
                    ));
                }
            }
        }
        for (attempt, start) in starts(&self.dir.join(ENDED))? {
            if attempt != robot.attempt {
                continue;
            }
            let dir = self.dir.join(ENDED).join(name(attempt, start));
            let earlier: Option<Start> = read(&dir, START)?;
            if earlier.is_some_and(|earlier| earlier.request != robot.request) {
                return Err(format!(
                    "attempt {attempt} was started before under another request"
                ));
            }
            last = last.max(start);
        }
        Ok(last + 1)
    }
}

impl Launch for RobotLauncher {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String> {
        let _lock = Lock::take(&self.dir, false)?;
        let start = self.admit(robot)?;
        let robots = self.dir.join(ROBOTS);
        let dir = robots.join(name(robot.attempt, start));
        private_dir(&dir)?;
        sync(&robots)?;
        let environment = robot.environment(|name| std::env::var(name).ok());
        write(
            &dir,
            START,
            &Start {
                attempt: robot.attempt,
                request: robot.request,
                pull: robot.pull.clone(),
                run: robot.run.clone(),
                env_names: environment.iter().map(|(name, _)| name.clone()).collect(),
                at: boss_clock_client::wall_now(),
            },
        )?;
        let alive = hold(&dir)?;
        let mut child = Command::new("/bin/bash")
            .args(["-c", WRAPPER, "boss-pool-robot"])
            .arg(&dir)
            .arg(robot.pull.len().to_string())
            .args(&robot.pull)
            .args(&robot.run)
            .env_clear()
            .envs(environment)
            .current_dir(&self.checkout)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::from(alive))
            // A group of its own: a signal to the runner's does not reach
            // it, and its pid is not reused while anything is left in it.
            .process_group(0)
            .spawn()
            .map_err(|error| format!("the robot's shell did not start: {error}"))?;
        let release = child.stdin.take();
        let recorded = identify(child.id())
            .and_then(|process| write(&dir, PROCESS, &process))
            // The control: this process holds its copy no longer, so where
            // the lock reads free now it would read free of a live robot.
            .and_then(|()| match let_go(&dir)? {
                false => Ok(()),
                true => Err(format!("{} does not hold a lock", dir.display())),
            });
        self.children.push(child);
        // Unrecorded or unlocked, it is not released: dropping `release` ends it.
        recorded?;
        release
            .ok_or_else(|| "the robot's shell has no input to release it by".to_string())?
            .write_all(RELEASE)
            .map_err(|error| format!("the robot's shell ended before its release: {error}"))
    }

    fn exited(&mut self) -> Vec<RobotExit> {
        // A survey that fails leaves every robot where it stood, and
        // `running` then answers that it may still run.
        let _ = self.survey();
        std::mem::take(&mut self.exits)
    }

    fn running(&mut self, attempt: u64) -> bool {
        self.survey().map_or(true, |robots| {
            robots.iter().any(|r| {
                r.attempt == attempt
                    && !matches!(r.state, RobotState::Ended { .. } | RobotState::Lost { .. })
            })
        })
    }

    fn known_ended(&mut self, attempt: u64, request: Uuid) -> Option<u32> {
        self.all_ended(attempt, request).ok().flatten()
    }

    fn seen_running(&mut self, attempt: u64) -> Result<bool, String> {
        Ok(self.survey()?.iter().any(|r| {
            r.attempt == attempt
                && matches!(r.state, RobotState::Running(_) | RobotState::Alive { .. })
        }))
    }
}

enum Life {
    Running,
    /// Not its leader, but something of it: why that is said.
    Alive(String),
    /// Led under another boot, with nothing of it seen here.
    Lost(String),
    Gone,
}

/// The lock a robot started in `dir` will hold.
fn hold(dir: &Path) -> Result<File, String> {
    let path = dir.join(ALIVE);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| failed("creating", &path, &error))?;
    file.try_lock()
        .map_err(|error| failed("locking", &path, &error))?;
    Ok(file)
}

/// Whether every process that held the lock of `dir`'s robot has ended.
/// A lock that is missing or cannot be tried is an error, never free. The
/// caller holds the ledger's lock, so no launcher is taking this one.
fn let_go(dir: &Path) -> Result<bool, String> {
    let path = dir.join(ALIVE);
    let file = File::open(&path).map_err(|error| failed("opening", &path, &error))?;
    match file.try_lock() {
        // Unlocked, not only closed, as Lock's drop says.
        Ok(()) => file
            .unlock()
            .map(|()| true)
            .map_err(|error| failed("unlocking", &path, &error)),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(failed("trying", &path, &error)),
    }
}

/// Whether the process recorded in `dir` runs, or why that cannot be told.
fn look(dir: &Path, recorded: &Process) -> Result<Life, String> {
    let (boot_id, pid_namespace) = here()?;
    if boot_id != recorded.boot_id {
        let why = format!("pid {} was started under another boot", recorded.pid);
        return Ok(match let_go(dir)? {
            true => Life::Lost(why),
            false => Life::Alive(format!("{why}, and its robot's lock is still held")),
        });
    }
    if pid_namespace != recorded.pid_namespace {
        if let_go(dir)? {
            return Ok(Life::Gone);
        }
        return Ok(Life::Alive(format!(
            "pid {} was started in another pid namespace, and its robot's lock is still held",
            recorded.pid
        )));
    }
    // The control: where this process cannot see itself, a pid it cannot
    // see is not an absent one.
    stat(std::process::id())?.ok_or("/proc does not show this process to itself")?;
    if let Some(leader) = stat(recorded.pid)? {
        if leader.start_ticks != recorded.start_ticks {
            return Ok(Life::Gone);
        }
        if leader.alive {
            return Ok(Life::Running);
        }
    }
    // The leader is gone. What it started may not be, and is not proof
    // either: a later group whose own leader is gone has the same number.
    let proc = Path::new("/proc");
    let listed = std::fs::read_dir(proc).map_err(|error| failed("listing", proc, &error))?;
    for entry in listed {
        let entry = entry.map_err(|error| failed("listing", proc, &error))?;
        let Some(pid) = entry.file_name().to_str().and_then(|pid| pid.parse().ok()) else {
            continue;
        };
        if stat(pid)?.is_some_and(|seen| seen.alive && seen.group == i64::from(recorded.pid)) {
            return Ok(Life::Alive(format!(
                "pid {} is gone, and pid {pid} is still in its process group",
                recorded.pid
            )));
        }
    }
    Ok(Life::Gone)
}

/// The process under `pid`, which the caller has not reaped.
fn identify(pid: u32) -> Result<Process, String> {
    let (boot_id, pid_namespace) = here()?;
    let seen = stat(pid)?.ok_or_else(|| format!("/proc shows no pid {pid}"))?;
    Ok(Process {
        pid,
        start_ticks: seen.start_ticks,
        boot_id,
        pid_namespace,
    })
}

/// This boot and this process's pid namespace.
fn here() -> Result<(String, u64), String> {
    let boot = Path::new("/proc/sys/kernel/random/boot_id");
    let id = std::fs::read_to_string(boot).map_err(|error| failed("reading", boot, &error))?;
    let id = Uuid::parse_str(id.trim()).map_err(|error| failed("reading", boot, &error))?;
    let namespace = Path::new("/proc/self/ns/pid");
    let inode = std::fs::metadata(namespace)
        .map_err(|error| failed("reading", namespace, &error))?
        .ino();
    Ok((id.to_string(), inode))
}

struct Stat {
    /// Not a zombie: one that has exited keeps its pid until it is reaped.
    alive: bool,
    group: i64,
    start_ticks: u64,
}

/// `/proc/<pid>/stat` (proc_pid_stat(5)); `None` when no such process.
fn stat(pid: u32) -> Result<Option<Stat>, String> {
    let path = PathBuf::from(format!("/proc/{pid}/stat"));
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if gone(&error) => return Ok(None),
        Err(error) => return Err(failed("reading", &path, &error)),
    };
    let text = String::from_utf8_lossy(&bytes);
    // The name may hold spaces and parentheses; the fields after its last
    // `)` start at field 3.
    let parsed = text.rsplit_once(')').and_then(|(_, rest)| {
        let fields: Vec<&str> = rest.split_whitespace().collect();
        Some(Stat {
            alive: !matches!(*fields.first()?, "Z" | "X" | "x"),
            group: fields.get(2)?.parse().ok()?,
            start_ticks: fields.get(19)?.parse().ok()?,
        })
    });
    parsed
        .map(Some)
        .ok_or_else(|| format!("{} does not read as a process", path.display()))
}

/// No such process: absent, or it exited between the open and the read.
fn gone(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::NotFound
        || error.raw_os_error() == Some(rustix::io::Errno::SRCH.raw_os_error())
}

/// A status the wrapper wrote, once its line is whole.
fn exit_code(path: &Path) -> Result<Option<i32>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed("reading", path, &error)),
    };
    text.strip_suffix('\n')
        .map(|code| {
            code.parse()
                .map_err(|error| failed("reading", path, &error))
        })
        .transpose()
}

fn name(attempt: u64, start: u32) -> String {
    format!("{attempt}-{start}")
}

/// The starts in `dir`. A name that is not one is an error: it may be a
/// robot's.
fn starts(dir: &Path) -> Result<Vec<(u64, u32)>, String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|error| failed("listing", dir, &error))? {
        let entry = entry.map_err(|error| failed("listing", dir, &error))?;
        let file = entry.file_name();
        let start = file
            .to_str()
            .and_then(|file| file.split_once('-'))
            .and_then(|(attempt, start)| Some((attempt.parse().ok()?, start.parse().ok()?)))
            .ok_or_else(|| format!("{} is not a robot's start", entry.path().display()))?;
        found.push(start);
    }
    found.sort_unstable();
    Ok(found)
}

/// The ledger's lock, taken or refused and never waited for. It is held
/// from a start's record to its robot's release, so a start without a
/// process under this lock is one whose launcher died.
struct Lock(File);

impl Lock {
    fn take(dir: &Path, create: bool) -> Result<Self, String> {
        let path = dir.join(LOCK);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(|error| failed("opening", &path, &error))?;
        file.try_lock()
            .map_err(|error| failed("locking", &path, &error))?;
        Ok(Self(file))
    }
}

/// An explicit unlock, not a bare close (backlog cd70d4b0): a child
/// forked at that moment holds a copy of the descriptor until it execs,
/// and only an unlock releases the lock for every copy.
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn private_dir(path: &Path) -> Result<(), String> {
    DirBuilder::new()
        // mode-bits-ok: the ledger's own directories, private to this account
        .mode(0o700)
        .create(path)
        .map_err(|error| failed("creating", path, &error))
}

fn sync(dir: &Path) -> Result<(), String> {
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| failed("syncing", dir, &error))
}

fn read<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Option<T>, String> {
    let path = dir.join(name);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| failed("reading", &path, &error)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed("reading", &path, &error)),
    }
}

/// Put `value` in place whole and synced. The caller holds the lock, so
/// one working name serves and a write that died leaves nothing to
/// collect.
fn write(dir: &Path, name: &str, value: &impl Serialize) -> Result<(), String> {
    let next = dir.join(format!("{name}.next"));
    let written = || -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&next)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.sync_all()?;
        std::fs::rename(&next, dir.join(name))
    };
    written().map_err(|error| failed("writing", &next, &error))?;
    sync(dir)
}

fn failed(doing: &str, path: &Path, error: &dyn std::fmt::Display) -> String {
    format!("{doing} {}: {error}", path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launcher that dies before the release closes the pipe, and the
    /// shell it left runs neither command.
    #[test]
    fn an_unreleased_shell_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let shell = |input: &[u8]| {
            let mut child = Command::new("/bin/bash")
                .args(["-c", WRAPPER, "boss-pool-robot"])
                .arg(dir.path())
                .args(["2", "printf", "brief", "cat"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            assert!(child.wait().unwrap().success());
            std::fs::read_dir(dir.path()).unwrap().count()
        };
        assert_eq!(shell(b""), 0);
        // Part of the release is not it.
        assert_eq!(shell(b"go"), 0);
        assert_eq!(shell(RELEASE), 5);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(TURN_OUT)).unwrap(),
            "brief"
        );
    }

    #[test]
    fn this_process_is_identified_and_running() {
        let me = identify(std::process::id()).unwrap();
        assert!(matches!(look(Path::new("unread"), &me), Ok(Life::Running)));
    }
}
