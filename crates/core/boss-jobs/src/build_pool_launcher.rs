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
//! DEADLINE ([`Deadline`]). The runner supplies its configured bound and
//! grace in seconds (the factory loop's `FACTORY_TURN_TIMEOUT` and its
//! `timeout --kill-after=60`), and the start records both. On release the
//! shell starts a deadline watcher in its process group, covering the pull
//! and the turn together. The watcher travels with the robot across a
//! launcher restart. It stays while the shell or its commands keep its
//! pipe open: a line written to the pipe does not end the watch, only the
//! last writer closing it (review 1a5eb039 F3). Of the signals sent to
//! the group, KILL, 32 and 33 end the watcher and the deadline with it,
//! and STOP suspends it; it ignores every other one that would (review
//! 4c21d97f A3). 32 and 33 are glibc's own, and its shell cannot ignore
//! them for itself (review 4c392ab6 F1). At the deadline it marks the
//! start [`TIMED_OUT`], tells its group to stop (TERM), and stops it
//! (KILL) once the grace is out or every writer has closed the pipe.
//!
//! A process that leaves the group is outside the deadline's reach. If it
//! kept the robot's lock its start reads alive until it ends, whether the
//! turn was killed or wrote its exit status (A1); if it did not, its start
//! reads ended while it runs (F1). Node v20 and Bun 1.3, which the two
//! CLIs run on, were measured on 2026-12-17 closing an inherited
//! descriptor in every command they spawn, so a CLI's tool command in a
//! session of its own is the second kind: the grace is the CLI's chance to
//! stop it, and nothing here sees it if the CLI does not.
//! Pod replacement also relies on live processes retaining the inherited
//! lock. A robot runs as the launcher's own Unix account and could write
//! these files itself.
//!
//! A LIMIT THAT CANNOT BE READ. A killed turn's output is still read for
//! the account's limit (review 1a5eb039 F2). Past [`MAX_TURN_BYTES`] it is
//! not, and that is never "no limit": a turn its deadline stopped ends
//! timed out with the limit unread (review 4c21d97f A2), one that exited
//! by itself ends [`Ending::LimitUnread`], and the runner is told
//! [`AccountLimit::Unread`] of both. One killed any other way stays
//! unknown and holds its attempt. A robot still alive is asked the same
//! before another starts: what it has printed is the account's limit
//! whatever still holds its lock (review 4c392ab6 F3).
//!
//! INERT. A launcher is opened only for a [`Runner`], which the runner
//! file's `switch` column alone makes, and every row ships `off`. The
//! ledger's directory is the caller's to choose, on a volume that
//! outlives the pod; nothing names one, and nothing calls this module.

use std::collections::BTreeSet;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{BufReader, ErrorKind, Read, Write};
use std::num::NonZeroU64;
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
use crate::build_pool_runner::{AccountLimit, Cli, Launch, RobotCommand, RobotExit, Runner};
use crate::operating_rules::{MAX_TURN_BYTES, ProviderLimitPattern, SeatLimitWordings};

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
/// The bound the watcher stopped the robot at, written before it did.
const TIMED_OUT: &str = "timed-out";

/// What releases [`WRAPPER`].
const RELEASE: &[u8] = b"go\n";

/// The robot's leader waits for release, starts the deadline watcher,
/// pulls, then runs the turn. It is given the locked [`ALIVE`] as its
/// error output, the one way to hand it on without unsafe code, and
/// moves it where the commands inherit it. The watcher's pipe writer
/// is inherited too, so losing the leader alone does not disarm it.
/// `$1` names the start's directory, `$2` is the pull's word count, `$3`
/// the bound and `$4` the grace, in seconds. The pull's and the turn's
/// words follow. `closed` answers whether every writer closed its pipe
/// within `$1` seconds, reading past any line written to it. The watcher
/// ignores every signal that would end or stop it and can be ignored, the
/// real-time ones (34 to 64) included. KILL and STOP cannot be, and bash
/// cannot ignore 32 and 33: `trap` takes them and glibc keeps them.
const WRAPPER: &str = r#"exec 9>&2 2>/dev/null
IFS= read -r go && [ "$go" = go ] || exit 0
exec </dev/null
dir=$1 words=$2 seconds=$3 grace=$4
shift 4
exec 8> >(
    trap '' HUP INT QUIT ILL TRAP ABRT BUS FPE USR1 SEGV USR2 PIPE ALRM TERM \
        STKFLT TSTP TTIN TTOU XCPU XFSZ VTALRM PROF IO PWR SYS {34..64}
    closed() {
        local end=$((SECONDS + $1)) left=$1 line
        while [ "$left" -gt 0 ]; do
            IFS= read -r -t "$left" line
            case $? in
            0) left=$((end - SECONDS)) ;;
            1) return 0 ;;
            *) return 1 ;;
            esac
        done
        return 1
    }
    closed "$seconds" && exit 0
    printf '%s\n' "$seconds" >"$dir/timed-out"
    kill -TERM -- 0
    closed "$grace"
    kill -KILL -- 0
) || exit 1
"${@:1:words}" >"$dir/brief" 2>"$dir/pull.err"
code=$?
printf '%s\n' "$code" >"$dir/pull.exit" || exit 1
[ "$code" -eq 0 ] && [ -s "$dir/brief" ] || exit 0
"${@:words+1}" <"$dir/brief" >"$dir/turn.out" 2>&1
code=$?
printf '%s\n' "$code" >"$dir/turn.exit"
"#;

/// How long a robot may run, and how long it is given to stop once told.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Deadline {
    /// The pull and the turn together, in seconds (the factory loop's
    /// `FACTORY_TURN_TIMEOUT`).
    pub seconds: NonZeroU64,
    /// From TERM to KILL, in seconds (the factory loop's `timeout
    /// --kill-after=60`): the CLI's chance to stop its own commands.
    pub grace: u64,
}

/// The longest [`Deadline`] part the watcher's shell is trusted to keep.
pub const MAX_DEADLINE_SECONDS: u64 = u32::MAX as u64;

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
    /// The bound its watcher was given (review 1a5eb039 F4). `None` on a
    /// start recorded before the launcher wrote one.
    #[serde(default)]
    deadline: Option<Deadline>,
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
    /// clauses it printed, as it printed them. `code` is `None` when the
    /// turn was killed and wrote no exit status.
    Limited {
        code: Option<i32>,
        resets: Vec<String>,
    },
    /// The deadline of `seconds` stopped it, and its output named no
    /// limit, or was too long to read for one: `limit_unread` says so.
    TimedOut {
        seconds: u64,
        /// Why it is not known whether the account reached its limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_unread: Option<String>,
    },
    /// The turn exited `code` after printing more than is read for the
    /// account's limit: `why` says so. It has ended, and whether the
    /// account reached its limit is not known.
    LimitUnread { code: i32, why: String },
    /// The turn exited `code` with no limit named, or (`None`) its
    /// recorded process is gone without an exit status, a limit or its
    /// deadline's mark. The launcher may have stopped between recording
    /// that process and releasing it.
    Crashed { code: Option<i32> },
    /// No process was recorded, so the launcher never released the robot.
    NeverReleased,
}

impl Ending {
    /// What it says of the account's limit, for the runner. No arm is a
    /// default: an ending added later must say.
    fn limit(&self) -> AccountLimit {
        match self {
            Self::Limited { .. } => AccountLimit::Reached,
            Self::LimitUnread { .. }
            | Self::TimedOut {
                limit_unread: Some(_),
                ..
            } => AccountLimit::Unread,
            Self::Finished
            | Self::NoBrief
            | Self::PullFailed { .. }
            | Self::TimedOut {
                limit_unread: None, ..
            }
            | Self::Crashed { .. }
            | Self::NeverReleased => AccountLimit::NotNamed,
        }
    }
}

/// What a turn's output says of the account's limit.
enum TurnLimit {
    /// It names the limit, with the reset clauses it printed.
    Reached(Vec<String>),
    NotNamed,
    /// It is past [`MAX_TURN_BYTES`], so it was not read: why, in words.
    Oversized(String),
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
    /// Its leader wrote its exit status or cannot be seen running, and
    /// something it started can: its lock is held, or its process group is
    /// not empty. It ends when that does.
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
    deadline: Deadline,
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
    /// `wordings` the limit rule the caller read. `deadline` is the
    /// caller's configured bound for a new robot.
    pub fn open(
        dir: &Path,
        runner: &Runner,
        checkout: &Path,
        wordings: SeatLimitWordings,
        deadline: Deadline,
    ) -> Result<Self, String> {
        // bash refuses a `read -t` past its own range, and the watcher
        // would end at once and stop nothing (review 1a5eb039 F5).
        if deadline.seconds.get() > MAX_DEADLINE_SECONDS || deadline.grace > MAX_DEADLINE_SECONDS {
            return Err(format!(
                "a deadline of {} s with {} s of grace is no bound: a robot's watcher keeps at \
                 most {MAX_DEADLINE_SECONDS} s of each",
                deadline.seconds, deadline.grace
            ));
        }
        let launcher = Self {
            dir: dir.into(),
            owner: Owner::of(runner.row().identity()),
            checkout: checkout.into(),
            limits: match runner.row().cli {
                Cli::Codex => wordings.codex,
                Cli::Claude => wordings.claude,
            },
            deadline,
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
            if let RobotState::Ended { ending, at } = &robot.state {
                if self.told.insert((attempt, start)) {
                    self.exits.push(RobotExit {
                        attempt,
                        limit: ending.limit(),
                        at: *at,
                    });
                }
                if robot.limited().is_none() {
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
            // A command the turn left behind may hold the lock still, and
            // its attempt must not start again beside it. The exit status
            // keeps until the lock is let go (review 4c21d97f A1).
            Some(_) if !let_go(dir)? => {
                return Ok(RobotState::Alive {
                    why: "it wrote its exit status, and its robot's lock is still held".into(),
                });
            }
            Some(ending) => ending,
            None => match read::<Process>(dir, PROCESS)? {
                None => Ending::NeverReleased,
                Some(process) => match look(dir, &process)? {
                    Life::Running => return Ok(RobotState::Running(process)),
                    Life::Alive(why) => return Ok(RobotState::Alive { why }),
                    Life::Lost(why) => return Ok(RobotState::Lost { why }),
                    // It may have written its exit and gone since the
                    // read above.
                    Life::Gone => match self.written(dir)? {
                        Some(ending) => ending,
                        None => self.killed(dir)?,
                    },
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
        let Some(pull) = number(&dir.join(PULL_EXIT))? else {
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
        let Some(code) = number(&dir.join(TURN_EXIT))? else {
            return Ok(None);
        };
        let output = dir.join(TURN_OUT);
        let said = self
            .turn_limit(dir, code != 0)?
            .ok_or_else(|| format!("{} is missing beside its exit status", output.display()))?;
        Ok(Some(match said {
            TurnLimit::Reached(resets) => Ending::Limited {
                code: Some(code),
                resets,
            },
            // Unread output is not "no limit", so the ending says which.
            // The turn is over all the same, and its attempt may go on.
            TurnLimit::Oversized(why) => Ending::LimitUnread { code, why },
            TurnLimit::NotNamed if code == 0 => Ending::Finished,
            TurnLimit::NotNamed => Ending::Crashed { code: Some(code) },
        }))
    }

    /// The ending of a robot gone without the exit status of the command
    /// it was on: killed, by its deadline or otherwise. A limit its turn
    /// printed is the account's whether or not the turn lived to exit
    /// (review 1a5eb039 F2), as the factory loop reads a turn its timeout
    /// killed. Output too long to read never reads shorter, so it does not
    /// hold a start the deadline is known to have stopped: that ending says
    /// the limit is unread (review 4c21d97f A2).
    fn killed(&self, dir: &Path) -> Result<Ending, String> {
        let said = self.turn_limit(dir, true)?;
        let timed_out = number(&dir.join(TIMED_OUT))?;
        Ok(match (said, timed_out) {
            (Some(TurnLimit::Reached(resets)), _) => Ending::Limited { code: None, resets },
            (Some(TurnLimit::Oversized(why)), None) => return Err(why),
            (Some(TurnLimit::Oversized(why)), Some(seconds)) => Ending::TimedOut {
                seconds,
                limit_unread: Some(why),
            },
            (_, Some(seconds)) => Ending::TimedOut {
                seconds,
                limit_unread: None,
            },
            (_, None) => Ending::Crashed { code: None },
        })
    }

    /// What a robot still alive already says of the account's limit: what
    /// it would end on, were nothing of it left. A CLI that outlived its
    /// leader is read as a killed one, so its last lines may name a limit
    /// it does not have; that lasts until it ends, which its deadline
    /// bounds while it stays in the group.
    fn limit_so_far(&self, dir: &Path) -> Result<AccountLimit, String> {
        let ending = match self.written(dir)? {
            Some(ending) => ending,
            None => self.killed(dir)?,
        };
        Ok(ending.limit())
    }

    /// What the turn's output says of the account's limit; `None` when the
    /// turn never started, so wrote none. Output that cannot be read is an
    /// error, never "no limit".
    fn turn_limit(&self, dir: &Path, turn_failed: bool) -> Result<Option<TurnLimit>, String> {
        let output = dir.join(TURN_OUT);
        let file = match File::open(&output) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed("opening", &output, &error)),
        };
        let oversized = || {
            TurnLimit::Oversized(format!(
                "{TURN_OUT} exceeds the limit classifier's input bound of {MAX_TURN_BYTES} \
                 bytes, so whether it names the account's limit could not be read"
            ))
        };
        if file
            .metadata()
            .map_err(|error| failed("reading", &output, &error))?
            .len()
            > MAX_TURN_BYTES
        {
            return Ok(Some(oversized()));
        }
        // Bound the read even if the file grows after the size check.
        // The extra byte lets an output exactly at the bound pass.
        let mut input = file.take(MAX_TURN_BYTES + 1);
        let (limited, resets) = self
            .limits
            .evidence(BufReader::new(&mut input), turn_failed)
            .map_err(|error| failed("reading", &output, &error))?;
        Ok(Some(if input.limit() == 0 {
            oversized()
        } else if limited {
            TurnLimit::Reached(resets)
        } else {
            TurnLimit::NotNamed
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
    fn all_ended(&mut self, attempt: u64, request: Uuid) -> Result<u32, String> {
        let _lock = Lock::take(&self.dir, false)?;
        let mut last = None;
        for robot in self
            .surveyed()?
            .into_iter()
            .filter(|robot| robot.attempt == attempt)
        {
            if robot.request != Some(request) {
                let why = if robot.request.is_some() {
                    "names another request"
                } else {
                    "has no readable start.json"
                };
                return Err(format!("robot start {} {why}", robot.start));
            }
            match robot.state {
                RobotState::Ended { .. } => last = last.max(Some(robot.start)),
                RobotState::Running(_) => {
                    return Err(format!("robot start {} is running", robot.start));
                }
                RobotState::Alive { why }
                | RobotState::Lost { why }
                | RobotState::Unknown { why } => {
                    return Err(format!(
                        "robot start {} has no recorded end: {why}",
                        robot.start
                    ));
                }
            }
        }
        let retired = self.dir.join(ENDED);
        for (saved_attempt, start) in starts(&retired)? {
            if saved_attempt != attempt {
                continue;
            }
            let dir = retired.join(name(attempt, start));
            let recorded: Start = read(&dir, START)?
                .ok_or_else(|| format!("retired robot start {start} has no start.json"))?;
            if recorded.attempt != attempt || recorded.request != request {
                return Err(format!(
                    "retired robot start {start} names another attempt or request"
                ));
            }
            if read::<Ended>(&dir, ENDING)?.is_none() {
                return Err(format!("retired robot start {start} has no recorded end"));
            }
            last = last.max(Some(start));
        }
        last.ok_or_else(|| "the launcher has no recorded start for this attempt".into())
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
            // A robot whose turn met the limit and that something it left
            // keeps alive is not ended yet, so it cannot be recorded; the
            // account is at its limit all the same, whether the turn
            // exited or was killed (review 4c392ab6 F3). One that cannot
            // be read for a limit does not say there is none.
            if let RobotState::Alive { why } = &seen.state {
                let dir = self.dir.join(ROBOTS).join(name(seen.attempt, seen.start));
                let unread = match self.limit_so_far(&dir) {
                    Ok(AccountLimit::NotNamed) => None,
                    Ok(AccountLimit::Reached) => {
                        return Err(format!(
                            "{} reached its limit in attempt {}, and that robot is still alive: \
                             {why}",
                            self.owner.account, seen.attempt
                        ));
                    }
                    Ok(AccountLimit::Unread) => Some("its output is too long to read".into()),
                    Err(error) => Some(error),
                };
                if let Some(unread) = unread {
                    return Err(format!(
                        "whether {} is at its limit cannot be told from attempt {}'s robot \
                         ({unread}), and that robot is still alive: {why}",
                        self.owner.account, seen.attempt
                    ));
                }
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
                deadline: Some(self.deadline),
            },
        )?;
        let alive = hold(&dir)?;
        let mut child = Command::new("/bin/bash")
            .args(["-c", WRAPPER, "boss-pool-robot"])
            .arg(&dir)
            .arg(robot.pull.len().to_string())
            .arg(self.deadline.seconds.get().to_string())
            .arg(self.deadline.grace.to_string())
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
        self.end_evidence(attempt, request).ok()
    }

    fn end_evidence(&mut self, attempt: u64, request: Uuid) -> Result<u32, String> {
        self.all_ended(attempt, request)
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
        return held(
            dir,
            format!("pid {} was started in another pid namespace", recorded.pid),
        );
    }
    // The control: where this process cannot see itself, a pid it cannot
    // see is not an absent one.
    stat(std::process::id())?.ok_or("/proc does not show this process to itself")?;
    if let Some(leader) = stat(recorded.pid)? {
        if leader.start_ticks != recorded.start_ticks {
            return held(dir, format!("pid {} is another process now", recorded.pid));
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
    held(
        dir,
        format!("pid {} and its process group are gone", recorded.pid),
    )
}

/// Gone, unless something that left the robot's process group still holds
/// its lock: a command in a session of its own, which no deadline reaches
/// and whose attempt must not start again beside it (review 1a5eb039 F1).
fn held(dir: &Path, gone: String) -> Result<Life, String> {
    Ok(match let_go(dir)? {
        true => Life::Gone,
        false => Life::Alive(format!("{gone}, and its robot's lock is still held")),
    })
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

/// A number the wrapper wrote, once its line is whole.
fn number<T>(path: &Path) -> Result<Option<T>, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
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
                .args(["2", "60", "60", "printf", "brief", "cat"])
                .stdin(Stdio::piped())
                .process_group(0)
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
