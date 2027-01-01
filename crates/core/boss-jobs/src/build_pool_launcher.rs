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
//! WHAT IT LEFT RUNNING. A process that leaves the group is outside the
//! deadline's reach, and nothing here stops one. While it lives its start
//! reads alive, whether the turn was killed or wrote its exit status (A1),
//! and the state names it by pid and command. Two things find it.
//! One is the robot's lock, where it kept it. Node v20 and Bun 1.3, which
//! the two CLIs run on, were measured on 2026-12-17 closing an inherited
//! descriptor in every command they spawn, so no CLI's tool command keeps
//! it. The other is a variable of its start's own, [`MARKER`]: before any
//! end is recorded, the environment of each process here that started
//! since the leader is read for it. Measured that day on the dev pod, the
//! tool commands of a live Claude and a live Codex carried every variable
//! their CLI had; and the scan saw a child, one in a session of its own, one
//! forked twice, one that unset the variable after its start, and one run
//! by a process that had made itself unreadable.
//!
//! One whose environment cannot be read (it changed account, or made
//! itself unreadable) or reads empty (it was cleared) may be the robot's:
//! its start is UNKNOWN until that process ends. NOT SEEN, where the lock
//! was dropped too: a command given other variables in place of the
//! marker, one that wrote other bytes over its own environment (it renamed
//! itself; review 1b0d5780 F4), one that a daemon older than the robot started for it (a tmux
//! server), a process in a pid namespace this one is not above (the old
//! pod's, another host's), one hidden from `/proc`, and one forked while
//! `/proc` is listed under a pid already passed, by a parent that ended
//! before the listing reached it.
//!
//! Pod replacement also relies on live processes retaining the inherited
//! lock. A robot runs as the launcher's own Unix account and could write
//! these files itself.
//!
//! A LIMIT THAT CANNOT BE READ. A killed turn's output is still read for
//! the account's limit (review 1a5eb039 F2). Past [`MAX_TURN_BYTES`] it is
//! not, and that is never "no limit": a turn its deadline stopped ends
//! timed out with the limit unread (review 4c21d97f A2), one that exited
//! by itself or was killed with no deadline's mark ends
//! [`Ending::LimitUnread`], and the runner is told [`AccountLimit::Unread`]
//! of each. Where the mark was begun and not finished, what ended the turn
//! is not on disk: it stays unknown and holds its attempt. A robot not
//! known to have ended, one still running or lost included, is asked the
//! same before another starts: what it has printed is the account's limit
//! whatever became of it (review 4c392ab6 F3). It is read as a killed turn,
//! so the limit's words among its last lines count while they stand there,
//! even where they are not its CLI's own.
//!
//! HOW LONG ITS ACCOUNT IS STOPPED. One rule for every robot not known to
//! have ended that names the limit or cannot be read for it: from the
//! first start it refuses, as long again as that robot was given, and once
//! ([`Stop`]). What it was given is in its start: its watcher keeps that
//! bound, and no launcher opened later changes it. The next robot then
//! finds out for itself. That a robot ended does not say what its account's
//! limit is, so one that ended with it unread stops the account by the same
//! rule, from when its end was seen or for what is left of a stop it had
//! begun. Its attempt is free meanwhile, and its start is among the ended
//! ones, where every later launcher reads the stop (review 3d30a075 F1).
//! Only the bound ends that one: nothing here reads such output later. The
//! passing of any of these says nothing of another robot's limit, nor of a
//! model service's or a policy's own stop, which this ledger does not hold.
//! A stop whose record cannot be parsed is held to
//! the same bound, from the time its file was written. Every such stop
//! is begun in one pass, so those of several robots run together and the
//! account waits for the latest (review 0841a8d9 A1). A wrong clock may
//! end a stop early; once it is right, none lasts longer than the bound
//! from then. A robot that ended on the limit stops the account until
//! that limit is recorded instead, however long that takes.
//!
//! THE END OF A HOLD. A robot's own attempt is held until what is named in
//! its state ends, however long that is: a second robot beside it is what
//! the hold is for. A start written before markers names no process once
//! its turn is over, and only another boot ends its hold.
//!
//! WHAT IS KEPT. A start is evidence for [`KEPT_ATTEMPTS`] attempts after
//! its own. The next robot started then clears it, if it ended or is LOST:
//! the runner reserves an attempt only once the one before is settled, so
//! nothing asks after one that old. One that runs, or cannot be told, is
//! kept however old it is.
//!
//! INERT. A launcher is opened only for a [`Runner`], which the runner
//! file's `switch` column alone makes, and every row ships `off`. The
//! ledger's directory is the caller's to choose, on a volume that
//! outlives the pod ([`crate::build_pool_records`]).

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
/// Starts on their way out. Whatever stands here is no part of the ledger.
const CLEARED: &str = "cleared";
/// How many attempts back an ended or lost start is kept. An empty pull
/// counts, so 200 attempts at the build station's five-minute idle recheck
/// span 16 h 40 min. This is an attempt count, since the runner only needs
/// the current attempt's evidence and settles it before reserving the next.
/// The retained history is not a time-based audit record.
const KEPT_ATTEMPTS: u64 = 200;

const START: &str = "start.json";
const PROCESS: &str = "process.json";
const ENDING: &str = "ending.json";
const STOP: &str = "stop.json";
/// What stood in [`STOP`] and could not be parsed, kept as evidence: the
/// first under this name, each later one under a number after it.
const STOP_UNPARSED: &str = "stop.json.unparsed";
/// Locked for as long as the robot's shell or a command of its runs.
const ALIVE: &str = "robot.lock";
const BRIEF: &str = "brief";
const PULL_EXIT: &str = "pull.exit";
const TURN_OUT: &str = "turn.out";
const TURN_EXIT: &str = "turn.exit";
/// The bound the watcher stopped the robot at, written before it did.
const TIMED_OUT: &str = "timed-out";
/// The variable every command of a robot inherits, its value that start's
/// own ([`Start::marker`]). It is no secret and is not named like one, so
/// a CLI that keeps secrets from its tool commands has no cause to drop it.
const MARKER: &str = "BOSS_POOL_ROBOT";

/// Why an [`AccountLimit::Unread`] is unread.
const TOO_LONG: &str = "its output is too long to read";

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

impl Deadline {
    /// Whether a watcher can keep it: bash refuses a `read -t` past its own
    /// range, and the watcher would end at once and stop nothing (review
    /// 1a5eb039 F5).
    fn kept(&self) -> bool {
        self.seconds.get() <= MAX_DEADLINE_SECONDS && self.grace <= MAX_DEADLINE_SECONDS
    }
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

fn whose(dir: &Path, held: &Owner, owner: &Owner) -> Result<(), String> {
    if held != owner {
        return Err(format!(
            "{} is the ledger of {held:?}, not {owner:?}",
            dir.display()
        ));
    }
    Ok(())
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
    /// The value of its [`MARKER`]. Starts written before markers had none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marker: Option<Uuid>,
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
    /// The turn exited `code`, or (`None`) was killed with no deadline's
    /// mark, after printing more than is read for the account's limit:
    /// `why` says so. It has ended, and whether the account reached its
    /// limit is not known.
    LimitUnread { code: Option<i32>, why: String },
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

/// The account's stop by one robot not known to have ended, whose output
/// names the limit or cannot be read for it, or by one that ended with its
/// limit unread. Written when it first refuses a start.
#[derive(Debug, Deserialize, Serialize)]
struct Stop {
    at: DateTime<Utc>,
    /// As long again as the robot was given. An end of the robot before
    /// then is judged in its place.
    until: DateTime<Utc>,
    why: String,
    /// When a launcher first let another attempt be judged without it.
    passed: Option<DateTime<Utc>>,
    /// Why the record this one stands in for could not be parsed, and which
    /// file it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unparsed: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RobotState {
    Running(Process),
    Ended {
        ending: Ending,
        at: DateTime<Utc>,
    },
    /// Its leader wrote its exit status or cannot be seen running, and
    /// something it started can: its lock is held, its process group is
    /// not empty, or a process carries its [`MARKER`]. It ends when that
    /// does, and `why` names the process, where one can be named.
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

#[derive(Debug, Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum StopRecordIssue {
    Malformed,
    Unreadable,
}

impl StopRecordIssue {
    fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Unreadable => "unreadable",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct StopRecordWarning {
    path: PathBuf,
    issue: StopRecordIssue,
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
    /// Only the current stop-record warning is kept. Each launcher can
    /// name the problem on first sight without repeating it every tick.
    stop_record_warning: Option<StopRecordWarning>,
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

    /// The attempts `owner`'s ledger in `dir` holds a start of; `None`
    /// where there is no ledger. For a reader that starts nothing: unlike
    /// [`RobotLauncher::survey`] it writes no ending and takes no lock.
    pub fn attempts(dir: &Path, owner: PoolIdentity<'_>) -> Result<Option<BTreeSet<u64>>, String> {
        let Some(held) = read::<Owner>(dir, LEDGER)? else {
            return Ok(None);
        };
        whose(dir, &held, &Owner::of(owner))?;
        // A start is moved from the first to the second, so in this order
        // one that moves meanwhile is read in at least one.
        let mut attempts = BTreeSet::new();
        for name in [ROBOTS, ENDED] {
            attempts.extend(
                starts(&dir.join(name))?
                    .into_iter()
                    .map(|(attempt, _)| attempt),
            );
        }
        Ok(Some(attempts))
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
        if !deadline.kept() {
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
            stop_record_warning: None,
        };
        launcher.confirm()?;
        Ok(launcher)
    }

    /// A missing ledger is an error and never "no robots": a lost volume
    /// would otherwise start a live robot's attempt again.
    fn confirm(&self) -> Result<(), String> {
        let held: Owner = read(&self.dir, LEDGER)?
            .ok_or_else(|| format!("{} holds no robot ledger", self.dir.display()))?;
        whose(&self.dir, &held, &self.owner)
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
                    why: format!("it wrote its exit status, and {}", lock_held(dir)),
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
        // One never released ran nothing that could be left.
        if ending != Ending::NeverReleased
            && let Some(left) = left_behind(Path::new("/proc"), dir)?
        {
            return Ok(RobotState::Alive {
                why: format!("its turn is over, and what it left still runs: {left}"),
            });
        }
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
            TurnLimit::Oversized(why) => Ending::LimitUnread {
                code: Some(code),
                why,
            },
            TurnLimit::NotNamed if code == 0 => Ending::Finished,
            TurnLimit::NotNamed => Ending::Crashed { code: Some(code) },
        }))
    }

    /// The ending of a robot gone without the exit status of the command
    /// it was on: killed, by its deadline or otherwise. A limit its turn
    /// printed is the account's whether or not the turn lived to exit
    /// (review 1a5eb039 F2), as the factory loop reads a turn its timeout
    /// killed. Output too long to read never reads shorter, so it does not
    /// hold a start known to have ended: the ending says the limit is
    /// unread (review 4c21d97f A2). The watcher writes its mark before it
    /// signals, so where there is none something else is taken to have
    /// killed it, as for [`Ending::Crashed`]. A mark begun and not finished
    /// (a full disk, a kill inside the write) says neither.
    fn killed(&self, dir: &Path) -> Result<Ending, String> {
        let said = self.turn_limit(dir, true)?;
        let timed_out = number(&dir.join(TIMED_OUT))?;
        Ok(match (said, timed_out) {
            (Some(TurnLimit::Reached(resets)), _) => Ending::Limited { code: None, resets },
            (Some(TurnLimit::Oversized(why)), None) => {
                let mark = dir.join(TIMED_OUT);
                match mark.try_exists() {
                    Ok(false) => Ending::LimitUnread { code: None, why },
                    Ok(true) => {
                        return Err(format!(
                            "{} was begun and not finished, so whether its deadline ended it \
                             cannot be told, and {why}",
                            mark.display()
                        ));
                    }
                    Err(error) => return Err(failed("reading", &mark, &error)),
                }
            }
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

    /// What a robot not known to have ended already says of the account's
    /// limit: what it would end on, were nothing of it left. A CLI still
    /// running is read as a killed one, so its last lines may name a limit
    /// it does not have; its [`Stop`] bounds what that costs.
    fn limit_so_far(&self, dir: &Path) -> Result<AccountLimit, String> {
        let ending = match self.written(dir)? {
            Some(ending) => ending,
            None => self.killed(dir)?,
        };
        Ok(ending.limit())
    }

    /// Why the account may start nothing now. Every robot is asked, those
    /// retired too, and every stop so begun, before the one that ends last
    /// is named.
    fn account_stopped(&mut self, robots: &[Robot]) -> Result<Option<String>, String> {
        let retired = starts(&self.dir.join(ENDED))?;
        let mut warning = None;
        let active = robots
            .iter()
            .filter_map(|robot| self.stop_by(robot, &mut warning))
            .max();
        let retired = retired
            .into_iter()
            .filter_map(|(attempt, start)| self.stop_left_by(attempt, start, &mut warning))
            .max();
        if let Some(warning) = &warning
            && self.stop_record_warning.as_ref() != Some(warning)
        {
            tracing::warn!(
                pool = %self.owner.pool,
                account = %self.owner.account,
                stop_record = %warning.path.display(),
                issue = warning.issue.as_str(),
                "pool launcher account stop record needs attention"
            );
        }
        self.stop_record_warning = warning;
        Ok(active.max(retired).map(|(_, why)| why))
    }

    /// The account's stop by a retired start, as [`Self::stop_by`] gives
    /// it. Its process has ended and its attempt is free; whether its
    /// account is at the limit is another fact, and its ending is where
    /// that one is kept as unread (review 3d30a075 F1). An ending that
    /// cannot be read does not say which it is.
    fn stop_left_by(
        &self,
        attempt: u64,
        start: u32,
        warning: &mut Option<StopRecordWarning>,
    ) -> Option<(DateTime<Utc>, String)> {
        let dir = self.dir.join(ENDED).join(name(attempt, start));
        let (error, ended) = match read::<Ended>(&dir, ENDING) {
            Ok(Some(Ended { ending, at })) => match ending.limit() {
                // One it reached was recorded before it was retired.
                AccountLimit::NotNamed | AccountLimit::Reached => return None,
                AccountLimit::Unread => (TOO_LONG.to_string(), Some(at)),
            },
            Ok(None) => ("it has no recorded end".into(), None),
            Err(error) => (error, None),
        };
        self.stop_in(
            &dir,
            &self.unread(attempt, &error),
            "that robot has ended",
            ended,
            warning,
        )
    }

    fn unread(&self, attempt: u64, error: &str) -> String {
        let account = &self.owner.account;
        format!(
            "whether {account} is at its limit cannot be told from attempt {attempt}'s robot \
             ({error})"
        )
    }

    /// The account's stop by `robot`: when it ends, and why it stands. One
    /// with no end that can be told sorts after every other.
    fn stop_by(
        &self,
        robot: &Robot,
        warning: &mut Option<StopRecordWarning>,
    ) -> Option<(DateTime<Utc>, String)> {
        let (account, attempt) = (&self.owner.account, robot.attempt);
        let stands = match &robot.state {
            RobotState::Ended { .. } => {
                return robot.limited().map(|at| {
                    let why = format!(
                        "{account} reached its limit in attempt {attempt} (seen {at}), and that \
                         is not recorded yet"
                    );
                    (DateTime::<Utc>::MAX_UTC, why)
                });
            }
            RobotState::Running(process) => {
                format!("that robot still runs as pid {}", process.pid)
            }
            RobotState::Alive { why } => format!("that robot is still alive: {why}"),
            RobotState::Lost { why } => format!("that robot was lost: {why}"),
            RobotState::Unknown { why } => {
                format!("whether that robot still runs cannot be told: {why}")
            }
        };
        let dir = self.dir.join(ROBOTS).join(name(attempt, robot.start));
        let says = match self.limit_so_far(&dir) {
            Ok(AccountLimit::NotNamed) => return None,
            Ok(AccountLimit::Reached) => {
                format!("{account} reached its limit in attempt {attempt}")
            }
            Ok(AccountLimit::Unread) => self.unread(attempt, TOO_LONG),
            Err(error) => self.unread(attempt, &error),
        };
        self.stop_in(&dir, &says, &stands, None, warning)
    }

    /// The stop kept in a start's `dir`, for what its robot `says` of the
    /// account and how it `stands`. `ended` is when it was seen to end.
    fn stop_in(
        &self,
        dir: &Path,
        says: &str,
        stands: &str,
        ended: Option<DateTime<Utc>>,
        warning: &mut Option<StopRecordWarning>,
    ) -> Option<(DateTime<Utc>, String)> {
        let mut issue = None;
        let stopped = self.stopped_until(dir, says, ended, &mut issue);
        // An unreadable record can keep the account stopped indefinitely,
        // so it takes precedence over a bounded malformed record.
        if let Some(issue) = issue
            && warning.as_ref().is_none_or(|found| issue > found.issue)
        {
            *warning = Some(StopRecordWarning {
                path: dir.join(STOP),
                issue,
            });
        }
        match stopped {
            Ok(None) => None,
            Ok(Some(stop)) => {
                let until = stop.until;
                let unparsed = stop
                    .unparsed
                    .map_or(String::new(), |why| format!(" ({why})"));
                let why = format!("{says}, which stops it until {until}{unparsed}, and {stands}");
                Some((until, why))
            }
            Err(error) => {
                let why = format!("{says}, and until when cannot be told ({error}); {stands}");
                Some((DateTime::<Utc>::MAX_UTC, why))
            }
        }
    }

    /// The account's stop by the robot of `dir`, or `None` once it is over.
    /// Its record says so first, whichever it is. One with no record began
    /// when the robot was seen to end, at `ended`, or begins now.
    fn stopped_until(
        &self,
        dir: &Path,
        why: &str,
        ended: Option<DateTime<Utc>>,
        issue: &mut Option<StopRecordIssue>,
    ) -> Result<Option<Stop>, String> {
        let now = boss_clock_client::wall_now();
        let start = read::<Start>(dir, START).ok().flatten();
        let given = self.given(start.as_ref())?;
        let begin = |at: DateTime<Utc>, unparsed| {
            Ok::<_, String>(Stop {
                at,
                until: at
                    .checked_add_signed(given)
                    .ok_or("the end of its stop cannot be written as a time")?,
                why: why.into(),
                passed: None,
                unparsed,
            })
        };
        let path = dir.join(STOP);
        let recorded = contents(&path)
            .inspect_err(|_| *issue = Some(StopRecordIssue::Unreadable))?
            .map(|bytes| serde_json::from_slice::<Stop>(&bytes));
        // The replacement keeps the original parse finding for as long
        // as its stop still stands, giving each read the same warning.
        if let Some(Ok(stop)) = &recorded
            && stop.passed.is_none()
            && (stop.at > now || stop.until > now)
            && stop.unparsed.is_some()
        {
            *issue = Some(StopRecordIssue::Malformed);
        }
        let (stop, begun) = match recorded {
            // Over for good, wherever the clock has gone since.
            Some(Ok(stop)) if stop.passed.is_some() => return Ok(None),
            Some(Ok(stop)) if stop.at <= now => (stop, false),
            // It begins now: the clock ran ahead when it was written
            // (review 0841a8d9 A2).
            Some(Ok(stop)) => (begin(now, stop.unparsed)?, true),
            None => {
                let at = ended.filter(|at| *at <= now).unwrap_or(now);
                (begin(at, None)?, true)
            }
            // Still a stop, and one bound of it (review 631f9af2 A2). A time
            // before the robot's start or ahead of the clock is not when
            // its file was written, so then it begins now. So it does where
            // this launcher dies before the new record is in place.
            Some(Err(error)) => {
                *issue = Some(StopRecordIssue::Malformed);
                let written: DateTime<Utc> = path
                    .metadata()
                    .and_then(|file| file.modified())
                    .map_err(|error| failed("reading", &path, &error))?
                    .into();
                let kept = unparsed_name(dir)?;
                let could_be = written <= now && start.is_none_or(|start| start.at <= written);
                let stop = begin(
                    if could_be { written } else { now },
                    Some(format!(
                        "what stood in {} could not be parsed, and is kept as {kept}: \
                         {error}",
                        path.display()
                    )),
                )?;
                std::fs::rename(&path, dir.join(&kept))
                    .map_err(|error| failed("keeping", &path, &error))?;
                (stop, true)
            }
        };
        let over = stop.until <= now;
        let stop = Stop {
            passed: over.then_some(now),
            ..stop
        };
        if begun || over {
            write(dir, STOP, &stop)?;
        }
        Ok((!over).then_some(stop))
    }

    /// How long a robot is given, by the bound its own watcher keeps: that
    /// was fixed at its start, and the launcher open now may have another
    /// (review 631f9af2 A1). This launcher's stands in where the start
    /// records none, or one that no watcher could keep.
    fn given(&self, start: Option<&Start>) -> Result<chrono::TimeDelta, String> {
        let deadline = start
            .and_then(|start| start.deadline)
            .filter(Deadline::kept)
            .unwrap_or(self.deadline);
        i64::try_from(deadline.seconds.get() + deadline.grace)
            .ok()
            .and_then(chrono::TimeDelta::try_seconds)
            .ok_or_else(|| "how long a robot is given is no length of time".into())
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

    /// Finish a cleanup before forgetting what was moved out of the ledger.
    /// A previous launcher may have died between moving a start and making
    /// the rename durable. Sync both source directories before any unlink.
    fn empty_cleared(&self, out: &Path) -> Result<(), String> {
        match out.symlink_metadata() {
            Ok(metadata) => {
                if metadata.is_dir() {
                    sync(out)?;
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(failed("reading", out, &error)),
        }
        for source in [ROBOTS, ENDED] {
            sync(&self.dir.join(source))?;
        }
        std::fs::remove_dir_all(out).map_err(|error| failed("clearing", out, &error))
    }

    /// Clear the starts of attempts more than [`KEPT_ATTEMPTS`] before
    /// `attempt` that ended or were lost. The caller holds the ledger's
    /// lock and was let start a robot, so no account stop still stands on
    /// one of them.
    fn clear_before(&mut self, attempt: u64) -> Result<(), String> {
        let out = self.dir.join(CLEARED);
        // What a launcher that died while it cleared left.
        self.empty_cleared(&out)?;
        let oldest = attempt.saturating_sub(KEPT_ATTEMPTS);
        let lost = self
            .surveyed()?
            .into_iter()
            .filter(|robot| matches!(robot.state, RobotState::Lost { .. }))
            .map(|robot| (ROBOTS, robot.attempt, robot.start));
        let ended = starts(&self.dir.join(ENDED))?
            .into_iter()
            .map(|(attempt, start)| (ENDED, attempt, start));
        let old: Vec<_> = lost
            .chain(ended)
            .filter(|(_, attempt, _)| *attempt < oldest)
            .collect();
        if old.is_empty() {
            return Ok(());
        }
        // Moved first and synced, so a start is in the ledger whole or not
        // at all wherever this ends.
        private_dir(&out)?;
        for (held, attempt, start) in old {
            let name = name(attempt, start);
            let from = self.dir.join(held).join(&name);
            std::fs::rename(&from, out.join(&name))
                .map_err(|error| failed("clearing", &from, &error))?;
        }
        self.empty_cleared(&out)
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
        let robots = self.surveyed()?;
        if let Some(why) = self.account_stopped(&robots)? {
            return Err(why);
        }
        let mut last = 0;
        for seen in robots {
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
        // Room on the volume is not worth a robot: the next start tries again.
        if let Err(why) = self.clear_before(robot.attempt) {
            tracing::warn!(pool = %self.owner.pool, %why, "old robot starts were not cleared");
        }
        let robots = self.dir.join(ROBOTS);
        let dir = robots.join(name(robot.attempt, start));
        private_dir(&dir)?;
        sync(&robots)?;
        let marker = Uuid::new_v4();
        let mut environment = robot.environment(|name| std::env::var(name).ok());
        environment.push((MARKER.into(), marker.to_string()));
        write(
            &dir,
            START,
            &Start {
                attempt: robot.attempt,
                request: robot.request,
                pull: robot.pull.clone(),
                run: robot.run.clone(),
                env_names: environment.iter().map(|(name, _)| name.clone()).collect(),
                marker: Some(marker),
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

    fn holds_starts(&mut self) -> Result<bool, String> {
        // The newest start is never cleared, so an empty record is one
        // that started nothing. Under the lock no start is between the two.
        let _lock = Lock::take(&self.dir, false)?;
        // Empty is an answer only of this pool's own ledger (review
        // 2db7555c F1): a robot would be refused here, after its
        // reservation was committed.
        self.confirm()?;
        Ok(!starts(&self.dir.join(ROBOTS))?.is_empty()
            || !starts(&self.dir.join(ENDED))?.is_empty())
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
            false => Life::Alive(format!("{why}, and {}", lock_held(dir))),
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
        false => Life::Alive(format!("{gone}, and {}", lock_held(dir))),
    })
}

/// That the lock of `dir`'s robot is held, and by which processes. Only an
/// account of a hold already seen, so what cannot be read is said in it.
fn lock_held(dir: &Path) -> String {
    let path = dir.join(ALIVE);
    let holders = || -> Result<Scan, String> {
        let lock = path
            .metadata()
            .map_err(|error| failed("reading", &path, &error))?;
        scan(Path::new("/proc"), since(dir)?.unwrap_or(0), |process| {
            holds(process, (lock.dev(), lock.ino()))
        })
    };
    let by = match holders() {
        Err(error) => format!("by what cannot be told: {error}"),
        Ok(Scan { found, unread }) => match (found.is_empty(), unread.is_empty()) {
            (false, _) => format!("by {}", found.join(", ")),
            (true, false) => format!("maybe by one of {}", unread.join(", ")),
            (true, true) => "by no process seen here".into(),
        },
    };
    format!("its robot's lock is still held {by}")
}

/// Whether the process at `process` (`/proc/<pid>`) has the lock of the
/// file `lock` names, by device and inode. `fdinfo` shows a lock only on a
/// descriptor that shares it, so a process that merely opened the file is
/// not named; `/proc/locks` names who took the lock, not who holds it.
fn holds(process: &Path, lock: (u64, u64)) -> std::io::Result<Option<bool>> {
    for entry in std::fs::read_dir(process.join("fd"))? {
        let descriptor = entry?;
        let file = match std::fs::metadata(descriptor.path()) {
            Ok(file) => file,
            // Closed since it was listed.
            Err(error) if gone(&error) => continue,
            Err(error) => return Err(error),
        };
        if (file.dev(), file.ino()) != lock {
            continue;
        }
        let info = process.join("fdinfo").join(descriptor.file_name());
        match std::fs::read_to_string(info) {
            Ok(info) if info.lines().any(|line| line.starts_with("lock:")) => {
                return Ok(Some(true));
            }
            Ok(_) => {}
            Err(error) if gone(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Some(false))
}

/// What `dir`'s robot left running, by its [`MARKER`]; `None` when every
/// process here that could be its was read and none carries it. One that
/// could not be read is an error, never nothing left.
fn left_behind(proc: &Path, dir: &Path) -> Result<Option<String>, String> {
    // A process of another boot is in no /proc of this one.
    let Some(since) = since(dir)? else {
        return Ok(None);
    };
    let marker = read::<Start>(dir, START)?
        .ok_or("its start.json is missing")?
        .marker
        .ok_or("its start predates robot markers, so what it left running cannot be told")?;
    let Scan { found, unread } = scan(proc, since, |process| carries(process, marker))?;
    if !found.is_empty() {
        return Ok(Some(found.join(", ")));
    }
    if !unread.is_empty() {
        return Err(format!(
            "whether its turn left something running cannot be told: the environment of {} \
             cannot be read",
            unread.join(", ")
        ));
    }
    Ok(None)
}

/// Whether the process at `process` was started with `marker`'s
/// [`MARKER`]; `None` when its environment is empty, which is how one
/// looks that was cleared, or that is inside its exec.
fn carries(process: &Path, marker: Uuid) -> std::io::Result<Option<bool>> {
    let environment = std::fs::read(process.join("environ"))?;
    let marked = format!("{MARKER}={marker}");
    Ok((!environment.is_empty()).then(|| {
        environment
            .split(|byte| *byte == 0)
            .any(|set| set == marked.as_bytes())
    }))
}

/// When the leader of `dir`'s robot started, in ticks of this boot: what it
/// started is no older. `None` under another boot, and 0, which rules
/// nothing out, where its record cannot be read.
fn since(dir: &Path) -> Result<Option<u64>, String> {
    let (boot_id, _) = here()?;
    Ok(match read::<Process>(dir, PROCESS) {
        Ok(Some(leader)) if leader.boot_id != boot_id => None,
        Ok(Some(leader)) => Some(leader.start_ticks),
        _ => Some(0),
    })
}

/// The live processes a question was asked of, each in words: those it is
/// true of, and those it could not be read from.
#[derive(Debug, Default, Eq, PartialEq)]
struct Scan {
    found: Vec<String>,
    unread: Vec<String>,
}

/// Ask `asks` of every live process in `proc` started at `since` or later.
/// One that does not answer is asked once more: it may have been inside its
/// exec, or ending.
fn scan(
    proc: &Path,
    since: u64,
    asks: impl Fn(&Path) -> std::io::Result<Option<bool>>,
) -> Result<Scan, String> {
    let mut scanned = Scan::default();
    let mut seen = 0;
    for entry in std::fs::read_dir(proc).map_err(|error| failed("listing", proc, &error))? {
        let entry = entry.map_err(|error| failed("listing", proc, &error))?;
        let Some(pid) = entry.file_name().to_str().and_then(|pid| pid.parse().ok()) else {
            continue;
        };
        seen += 1;
        for again in [true, false] {
            let Some(stat) = stat_in(proc, pid)?.filter(|s| s.alive && s.start_ticks >= since)
            else {
                break;
            };
            let named = format!("pid {pid} ({})", stat.command);
            match asks(&entry.path()) {
                Ok(Some(true)) => scanned.found.push(named),
                Ok(Some(false)) => {}
                Ok(None) | Err(_) if again => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
                Ok(None) | Err(_) => scanned.unread.push(named),
            }
            break;
        }
    }
    // The control: this process is one, so a listing of none is no answer.
    if seen == 0 {
        return Err(format!("{} lists no process", proc.display()));
    }
    Ok(scanned)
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
    /// Its name, as the kernel keeps it: never its arguments, which may
    /// hold a secret.
    command: String,
    /// Not a zombie: one that has exited keeps its pid until it is reaped.
    alive: bool,
    group: i64,
    start_ticks: u64,
}

/// `/proc/<pid>/stat` (proc_pid_stat(5)); `None` when no such process.
fn stat(pid: u32) -> Result<Option<Stat>, String> {
    stat_in(Path::new("/proc"), pid)
}

fn stat_in(proc: &Path, pid: u32) -> Result<Option<Stat>, String> {
    let path = proc.join(pid.to_string()).join("stat");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if gone(&error) => return Ok(None),
        Err(error) => return Err(failed("reading", &path, &error)),
    };
    let text = String::from_utf8_lossy(&bytes);
    // The name may hold spaces and parentheses; the fields after its last
    // `)` start at field 3.
    let parsed = text.rsplit_once(')').and_then(|(named, rest)| {
        let fields: Vec<&str> = rest.split_whitespace().collect();
        Some(Stat {
            command: named.split_once('(')?.1.escape_debug().to_string(),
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

/// The name the next unparsed [`STOP`] of `dir` is kept under, which no
/// earlier one has (review 3d30a075 F2). The caller holds the ledger's
/// lock, so none is taken in between.
fn unparsed_name(dir: &Path) -> Result<String, String> {
    let mut kept = STOP_UNPARSED.to_string();
    let mut nth = 1_u64;
    loop {
        let path = dir.join(&kept);
        match path.try_exists() {
            Ok(false) => return Ok(kept),
            Ok(true) => {
                nth += 1;
                kept = format!("{STOP_UNPARSED}.{nth}");
            }
            Err(error) => return Err(failed("reading", &path, &error)),
        }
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
    contents(&path)?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()
        .map_err(|error| failed("reading", &path, &error))
}

/// The bytes of the file at `path`, or `None` where there is none.
fn contents(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed("reading", path, &error)),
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

    fn fixture_launcher(dir: &Path, owner: PoolIdentity<'_>) -> RobotLauncher {
        use crate::operating_rules::{compiled_seat_limit_wordings, resolve_seat_limit_wordings};
        use crate::rule_lineage::RuntimeRuleReadError;

        RobotLauncher::create(dir, owner).unwrap();
        let rule = compiled_seat_limit_wordings();
        let limits =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &rule)
                .unwrap()
                .value
                .claude;
        RobotLauncher {
            dir: dir.into(),
            owner: Owner::of(owner),
            checkout: dir.into(),
            limits,
            deadline: Deadline {
                seconds: NonZeroU64::new(60).unwrap(),
                grace: 60,
            },
            children: Vec::new(),
            exits: Vec::new(),
            told: BTreeSet::new(),
            stop_record_warning: None,
        }
    }

    const OWNER: PoolIdentity<'static> = PoolIdentity {
        account: "fixture@example.invalid",
        agent: "fixture-agent",
        pool: "fixture-pool",
    };

    #[test]
    fn resumed_cleanup_keeps_staged_starts_if_a_source_cannot_be_synced() {
        for source in [ROBOTS, ENDED] {
            let fixture = tempfile::tempdir().unwrap();
            let dir = fixture.path();
            let mut launcher = fixture_launcher(dir, OWNER);
            let _lock = Lock::take(dir, false).unwrap();
            let staged = dir.join(CLEARED).join(name(1, 1));
            std::fs::create_dir_all(&staged).unwrap();
            std::fs::write(staged.join(START), "fixture evidence").unwrap();
            std::fs::rename(dir.join(source), dir.join("unavailable")).unwrap();

            let error = launcher.clear_before(202).unwrap_err();
            assert_eq!(
                std::fs::read_to_string(staged.join(START)).unwrap(),
                "fixture evidence"
            );
            assert!(error.contains("syncing"), "{error}");
            assert!(error.contains(source), "{error}");
        }
    }

    #[test]
    fn a_lost_robot_still_supplies_account_limit_evidence() {
        let fixture = tempfile::tempdir().unwrap();
        let owner = OWNER;
        let mut launcher = fixture_launcher(fixture.path(), owner);
        let _lock = Lock::take(fixture.path(), false).unwrap();
        let prior = fixture.path().join(ROBOTS).join(name(1, 1));
        private_dir(&prior).unwrap();
        std::fs::File::create(prior.join(ALIVE)).unwrap();
        let request = Uuid::from_u128(7);
        let recorded = Start {
            attempt: 1,
            request,
            pull: vec![],
            run: vec![],
            env_names: vec![],
            marker: None,
            at: boss_clock_client::wall_now(),
            deadline: None,
        };
        write(&prior, START, &recorded).unwrap();
        let process = Process {
            boot_id: format!("previous-{}", here().unwrap().0),
            pid: 42,
            start_ticks: 1,
            pid_namespace: 0,
        };
        write(&prior, PROCESS, &process).unwrap();

        let retry = RobotCommand {
            attempt: 1,
            request,
            pull: vec!["fixture-pull".into()],
            run: vec!["fixture-turn".into()],
            env: vec![("BOSS_ACTOR".into(), owner.account.into())],
            inherit: vec![],
        };
        std::fs::write(prior.join(TURN_OUT), "no limit mentioned\n").unwrap();
        assert_eq!(launcher.admit(&retry), Ok(2));

        std::fs::write(prior.join(TURN_OUT), "Claude AI usage limit reached\n").unwrap();
        let refusal = launcher.admit(&retry).unwrap_err();
        assert!(refusal.contains("reached its limit"), "{refusal}");
        assert!(refusal.contains("another boot"), "{refusal}");
        let original_stop = std::fs::read(prior.join(STOP)).unwrap();
        let mut stop: Stop = read(&prior, STOP).unwrap().unwrap();
        assert_eq!((stop.until - stop.at).num_seconds(), 120);
        assert_eq!(launcher.admit(&retry), Err(refusal));
        assert_eq!(std::fs::read(prior.join(STOP)).unwrap(), original_stop);

        // Expiry only lets the same request pass the account stop. It
        // does not change what the launcher knows about the original.
        stop.until = stop.at;
        write(&prior, STOP, &stop).unwrap();
        assert_eq!(launcher.admit(&retry), Ok(2));
        let passed: Stop = read(&prior, STOP).unwrap().unwrap();
        assert!(passed.passed.is_some());
        let different_request = RobotCommand {
            request: Uuid::from_u128(8),
            ..retry
        };
        assert!(
            launcher
                .admit(&different_request)
                .unwrap_err()
                .contains("not its own pull")
        );
        assert!(matches!(
            launcher.surveyed().unwrap()[0].state,
            RobotState::Lost { .. }
        ));
        assert!(launcher.exits.is_empty());
        assert!(!prior.join(ENDING).exists());
    }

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

    /// What cannot be read is never nothing left (item 79a3f319). A stand-in
    /// for `/proc`, because a real process no one can read would hold the
    /// robots of every other case: `environ` is a directory where a read of
    /// it must fail, for any account.
    #[test]
    fn a_process_that_cannot_be_read_is_not_taken_for_none() {
        let (robot, proc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (dir, marker) = (robot.path(), Uuid::from_u128(1));
        let leader = Process {
            start_ticks: 50,
            ..identify(std::process::id()).unwrap()
        };
        write(dir, PROCESS, &leader).unwrap();
        let start = Start {
            attempt: 1,
            request: marker,
            pull: vec![],
            run: vec![],
            env_names: vec![],
            marker: Some(marker),
            at: boss_clock_client::wall_now(),
            deadline: None,
        };
        write(dir, START, &start).unwrap();
        // No process listed is no answer.
        let none = left_behind(proc.path(), dir).unwrap_err();
        assert!(none.contains("lists no process"), "{none}");

        let shows = |pid: u32, state: &str, ticks: u64, environ: Option<String>| {
            let process = proc.path().join(pid.to_string());
            let _ = std::fs::remove_dir_all(&process);
            std::fs::create_dir(&process).unwrap();
            let fields = "0 ".repeat(18);
            let stat = format!("{pid} (a (b) c) {state} {fields}{ticks} 0");
            std::fs::write(process.join("stat"), stat).unwrap();
            match environ {
                Some(text) => std::fs::write(process.join("environ"), text).unwrap(),
                None => std::fs::create_dir(process.join("environ")).unwrap(),
            }
        };
        let mark = |marker: Uuid| Some(format!("A=1\0{MARKER}={marker}\0B=2\0"));
        let left = || left_behind(proc.path(), dir);
        // Another start's marker, one gone already, one older than the
        // robot: none of them is its.
        shows(1, "S", 60, mark(Uuid::from_u128(2)));
        shows(2, "Z", 60, None);
        shows(3, "S", 49, None);
        assert_eq!(left(), Ok(None));
        // One as old as its leader may be, and so may one whose environment
        // reads empty.
        for unread in [None, Some(String::new())] {
            shows(4, "S", 50, unread);
            let why = left().unwrap_err();
            assert!(
                why.contains("cannot be told") && why.contains("pid 4"),
                "{why}"
            );
        }
        // One seen is an answer, whatever else cannot be read.
        shows(5, "S", 60, mark(marker));
        assert_eq!(left(), Ok(Some("pid 5 (a (b) c)".into())));

        // Without the leader's record no age rules one out.
        std::fs::remove_dir_all(proc.path().join("4")).unwrap();
        std::fs::remove_dir_all(proc.path().join("5")).unwrap();
        std::fs::remove_file(dir.join(PROCESS)).unwrap();
        assert!(left().unwrap_err().contains("pid 3"));
        // A start whose marker cannot be read is not searched for.
        std::fs::remove_file(dir.join(START)).unwrap();
        assert!(left().unwrap_err().contains("start.json"));
    }

    #[test]
    fn this_process_is_identified_and_running() {
        let me = identify(std::process::id()).unwrap();
        assert!(matches!(look(Path::new("unread"), &me), Ok(Life::Running)));
    }
}
