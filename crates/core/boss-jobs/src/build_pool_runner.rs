//! The pool runner: the dev pod's stopgap for design 59d3cd97 Q2, one
//! supervised process per account pool that keeps up to the build
//! station's reservation of robots running (item 1f4cccc9; David chose
//! option (b) on 2026-12-09 16:46Z,
//! decision_20261209T1646Z_david_runner_option_b).
//! A robot is one process: a pull at the build station as the pool's own
//! account, then ONE non-interactive CLI run (`codex exec` / `claude -p`)
//! in that account's own login home, a fresh conversation fed the brief
//! the pull printed. It builds, gates, reports and exits.
//!
//! This module decides; it starts nothing itself. Each tick calls the
//! landed pull policy ([`crate::build_pool_plan::decide`], through
//! [`PullJournal::reserve_for_request`]) and the pull journal
//! ([`crate::build_pool_supervisor`]), and acts only through the four
//! seams its caller supplies: what the record says now ([`Observe`]),
//! where the journal is kept ([`JournalStore`]), the station's receipt
//! for an outstanding pull ([`Settle`]) and the process launcher
//! ([`Launch`]). Tests drive it against fakes of all four.
//!
//! INERT UNTIL DAVID SIGNS (decision_20261209T1646Z: activation is a
//! separate act). The rows live in [`RUNNERS_FILE`]; its `switch` column
//! is the one switch. A [`Runner`] is made only by
//! [`Runner::from_checkout`], which reads that file and refuses every row
//! whose switch is not `on`, here and on the forge's main alike, so neither a
//! [`RunnerRow`] set `on` in memory (review 650f860c F2) nor an edit that
//! has not landed (review c284f71d A2) makes one. Every row ships
//! `off`, and the boss-testing pin `the_pool_runners_ship_switched_off`
//! holds them there and holds the boot wiring clear of the file, so
//! turning a pool on is a reviewed car that changes that row and that pin.
//!
//! The number of robots is the build station's reservation in the row's
//! pool, read off the record each tick ([`Observe::reserved_robots`],
//! [`crate::build_pool_reservation`]; item b261d5c1, 59d3cd97 Q1: "easy to
//! change"), passed to `decide` as `max_workers`; the pool's served
//! capacity still bounds it. The runner file names no number.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use crate::build_pool_plan::{Hold, Pool, PoolIdentity, PreviousPull, open_account};
use crate::build_pool_supervisor::{Admission, Block, PullJournal, PullOutcome, PullReceipt};
use crate::role_standby::Availability;
use crate::station_feed::FeedReading;

/// Where the runner rows live, relative to the checkout.
pub const RUNNERS_FILE: &str = "infra/dev/build-runners.tsv";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cli {
    Codex,
    Claude,
}

/// A row's activation. Only `on` makes a runner; the file ships `off`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Switch {
    Off,
    On,
}

/// One account pool's runner, as [`RUNNERS_FILE`] declares it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunnerRow {
    /// The robots pool of its agent's model class, e.g. `robots:sol`: the
    /// name this runner and its journal go by. Its robots are counted in
    /// the pool the agent draws, which an account row can move
    /// ([`crate::build_pool_draw`]).
    pub pool: String,
    /// The account every robot signs as (`BOSS_ACTOR`).
    pub account: String,
    /// The canonical agent the registry gives that pool.
    pub agent: String,
    pub cli: Cli,
    /// The account's own CLI login home: `CODEX_HOME` or `CLAUDE_CONFIG_DIR`.
    pub home: String,
    /// What the file's `switch` column says. Setting it switches nothing
    /// on: a runner reads its switch out of the file itself
    /// ([`Runner::from_checkout`]).
    pub switch: Switch,
}

/// The names a robot takes from the runner's own environment, when set
/// (review 650f860c F3). Everything else the runner carries is dropped:
/// its run id (`BOSS_AGENT_RUN`, which boss verbs attach to), a signer
/// file, another account's login home, a token's name. Only what a CLI
/// needs to find its programs, its user and its locale passes; the
/// robot's account, login home and git identity are set from the row
/// ([`RobotCommand::env`]). The probe door keeps the same kind of list
/// (prove.rs `UNATTENDED_INHERITS`).
///
/// `RUSTUP_HOME` says where the cargo `PATH` finds keeps its toolchain:
/// without it a robot's first cargo downloaded a second one, 1.4 GB, into
/// `$HOME/.rustup` (landed review 3b45cf62 F3, item eb0a3925).
pub const ROBOT_INHERITS: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
    "RUSTUP_HOME",
];

/// Who git records as a commit's author and committer. A robot's are its
/// row's account, as `boss dispatch --launch` sets its harness's own
/// actor (harness.rs `environment`): unset, a commit takes the identity in
/// the `$HOME/.gitconfig` every account on the pod shares, and inherited,
/// the seat's that started the runner (landed review 3b45cf62 F3).
const GIT_IDENTITY: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

impl RunnerRow {
    pub fn identity(&self) -> PoolIdentity<'_> {
        PoolIdentity {
            account: &self.account,
            agent: &self.agent,
            pool: &self.pool,
        }
    }

    /// The robot for one committed reservation, on this row's own account
    /// and login home and nothing else's. A command only: it starts
    /// nothing, and only a [`Runner`] hands one to its launcher.
    pub fn robot(&self, attempt: u64, request: Uuid) -> RobotCommand {
        let (run, home): (&[&str], &str) = match self.cli {
            // A fresh conversation each robot; neither CLI has anyone to
            // answer an approval (factory-loop.sh measured both).
            Cli::Codex => (
                &["codex", "exec", "-c", "approval_policy=\"never\"", "-"],
                "CODEX_HOME",
            ),
            Cli::Claude => (
                &["claude", "-p", "--permission-mode", "auto"],
                "CLAUDE_CONFIG_DIR",
            ),
        };
        RobotCommand {
            attempt,
            request,
            // The build station by name (review 0dd9b538 F1, backlog
            // 06d3a8f2): a request id names ONE station pull, so the CLI
            // refuses `--request` without `--station`, and the supervisor
            // settles only a receipt whose station is `build`
            // (build_pool_supervisor::from_native). An unnamed pull walks
            // the account's own seats instead.
            pull: [
                "boss",
                "dispatch",
                "--next",
                "--station",
                "build",
                "--request",
            ]
            .into_iter()
            .map(String::from)
            .chain([request.to_string()])
            .collect(),
            run: run.iter().map(|word| word.to_string()).collect(),
            env: [("BOSS_ACTOR", &self.account), (home, &self.home)]
                .into_iter()
                .chain(GIT_IDENTITY.map(|name| (name, &self.account)))
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
            inherit: ROBOT_INHERITS.iter().map(|name| name.to_string()).collect(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RowError {
    Columns {
        line: usize,
    },
    Cli {
        line: usize,
    },
    Home {
        line: usize,
    },
    Switch {
        line: usize,
    },
    /// A second row names a pool, account, agent or login home an earlier
    /// row already names: a robot never runs on another row's account.
    Shared {
        line: usize,
        column: &'static str,
    },
}

/// Read the runner rows: whitespace-separated `pool account agent cli home
/// switch`, `#` starting a comment. `line` counts from 1. A row carries no
/// robot count: that is the build station's reservation (b261d5c1), and a
/// row still carrying one is refused as the wrong number of columns.
pub fn parse_rows(text: &str) -> Result<Vec<RunnerRow>, RowError> {
    let mut rows: Vec<RunnerRow> = Vec::new();
    let mut seen: [(&'static str, BTreeSet<String>); 4] = [
        ("pool", BTreeSet::new()),
        ("account", BTreeSet::new()),
        ("agent", BTreeSet::new()),
        ("home", BTreeSet::new()),
    ];
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let body = raw.split('#').next().unwrap_or_default();
        let fields: Vec<&str> = body.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        let [pool, account, agent, cli, home, switch] = fields[..] else {
            return Err(RowError::Columns { line });
        };
        let cli = match cli {
            "codex" => Cli::Codex,
            "claude" => Cli::Claude,
            _ => return Err(RowError::Cli { line }),
        };
        if !home.starts_with('/') {
            return Err(RowError::Home { line });
        }
        let switch = match switch {
            "off" => Switch::Off,
            "on" => Switch::On,
            _ => return Err(RowError::Switch { line }),
        };
        for ((column, names), value) in seen.iter_mut().zip([pool, account, agent, home]) {
            if !names.insert(value.to_string()) {
                return Err(RowError::Shared { line, column });
            }
        }
        rows.push(RunnerRow {
            pool: pool.into(),
            account: account.into(),
            agent: agent.into(),
            cli,
            home: home.into(),
            switch,
        });
    }
    Ok(rows)
}

/// The pool's row as the record served it, and when it was read.
#[derive(Clone, Debug)]
pub struct ObservedPool {
    pub account: String,
    pub agent: String,
    /// The row's own name for its pool, for the owner check.
    pub pool: String,
    /// Of the pool the agent draws, as `occupied` is
    /// ([`crate::build_pool_observe::observe_pool`]).
    pub capacity: usize,
    /// Slots taken by observed workers or outstanding reservations.
    pub occupied: usize,
    pub availability: Availability,
    pub read_at: DateTime<Utc>,
}

impl ObservedPool {
    fn pool(&self) -> Pool<'_> {
        Pool {
            owner: PoolIdentity {
                account: &self.account,
                agent: &self.agent,
                pool: &self.pool,
            },
            capacity: self.capacity,
            occupied: self.occupied,
            availability: self.availability,
        }
    }
}

/// What the record says now. `None` is an unread answer, never an empty one.
pub trait Observe {
    fn pool(&mut self) -> Option<ObservedPool>;
    /// Read when asked, never kept from before: the tick asks after it has
    /// loaded the journal record, so a pull that record shows settled is
    /// in this count, and one still pending is in the record's.
    fn feed(&mut self) -> Option<FeedReading>;
    /// How many robots the build station's live row reserves in the pool
    /// this row's agent draws ([`crate::build_pool_observe::reserved`]):
    /// the most this runner keeps running (b261d5c1).
    fn reserved_robots(&mut self) -> Option<usize>;
    /// The build station's live `empty_recheck_minutes`, also used to
    /// space sends of one outstanding request.
    fn resend_interval(&mut self) -> Result<TimeDelta, String>;
    fn now(&mut self) -> DateTime<Utc>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreError(pub String);

/// Where the pool's [`PullJournal`] is kept.
pub trait JournalStore {
    /// `Ok(None)` only when the store confirms no journal exists.
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError>;
    /// Reservations across every pool on the same feed not yet in its
    /// count, out of the very record the last load read. `None` with no
    /// load to read them from.
    fn uncounted_reservations(&mut self) -> Option<usize>;
    /// Commit `next` only if the stored journal still equals `expected`
    /// and no pool on the same feed has reserved since the last load, or
    /// two could both take its last place; `Ok(false)` when another
    /// writer moved either.
    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError>;
}

/// What the station's receipt door answered for the outstanding pull.
#[derive(Clone, Debug)]
pub enum Answer<'a> {
    /// The station's definitive receipt.
    Receipt(PullReceipt<'a>),
    /// The station answered that it holds no selection under the request:
    /// read, not inferred, on a connection a control read confirmed.
    NoSelection,
    /// The station's original claimed a step, the step still names that
    /// request and the whole run list has no run citing it (928cb553 D3).
    ClaimStillHeld,
    /// The claim was returned, but the pass does not follow a known end.
    AwaitingEnd,
    /// Not read, or not yet definitive. Never taken as absence.
    Unread(String),
}

/// The station's answer for the outstanding pull, read through its own
/// receipt door.
pub trait Settle {
    /// A returned claim can settle only on a packet and run list read
    /// after the launcher recorded the end before `end_observed_at`.
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
        end_observed_at: Option<Instant>,
    ) -> Answer<'a>;
}

/// One robot, as the launcher must start it: `pull`, then `run` fed the
/// brief `pull` printed, both in [`RobotCommand::environment`] and nothing
/// else but the launcher's own mark of the start: the launcher clears its
/// own environment first (`env_clear`), so no name the runner carries
/// reaches a robot unless it is allowlisted (review 650f860c F3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RobotCommand {
    pub attempt: u64,
    /// The request the reservation was committed under; the pull sends it.
    pub request: Uuid,
    pub pull: Vec<String>,
    pub run: Vec<String>,
    /// Set from the row: the account, its own login home, and the account
    /// again as the identity git records.
    pub env: Vec<(String, String)>,
    /// Copied from the runner's environment when set ([`ROBOT_INHERITS`]).
    pub inherit: Vec<String>,
}

impl RobotCommand {
    /// The robot's whole environment: each `inherit` name `parent` holds,
    /// then `env` over it. `parent` reads the runner's own environment
    /// (`|name| std::env::var(name).ok()` in the launcher).
    pub fn environment(&self, parent: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
        let mut environment: Vec<(String, String)> = self
            .inherit
            .iter()
            .filter(|name| !self.env.iter().any(|(set, _)| set == *name))
            .filter_map(|name| parent(name).map(|value| (name.clone(), value)))
            .collect();
        environment.extend(self.env.iter().cloned());
        environment
    }
}

/// What an ended robot's output says of its account's rate or usage limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccountLimit {
    /// The output was read and names no limit, or no turn ran.
    NotNamed,
    /// The CLI said the account is at its limit.
    Reached,
    /// The output could not be read for one, which is not "no limit"
    /// (item 79a3f319).
    Unread,
}

/// A robot the launcher saw exit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RobotExit {
    pub attempt: u64,
    pub limit: AccountLimit,
    pub at: DateTime<Utc>,
}

pub trait Launch {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String>;
    /// Robots that exited since the last call.
    fn exited(&mut self) -> Vec<RobotExit>;
    /// Whether a robot for `attempt` may still be running, including one
    /// a previous runner process started, so its pull is not sent again
    /// yet. A launcher that cannot tell answers `true`. The exception is a
    /// robot started under another boot with nothing of it seen here:
    /// nothing would ever say that one ended, so it answers `false`
    /// though it may live on elsewhere ([`Tick::Resent`] says what keeps
    /// the two to one claim).
    fn running(&mut self, attempt: u64) -> bool;
    /// The latest recorded start of this exact attempt and request, if
    /// the launcher knows every start ended. A missing, unread or lost
    /// robot is no evidence that a returned claim can settle.
    fn known_ended(&mut self, _attempt: u64, _request: Uuid) -> Option<u32> {
        None
    }
    /// Evidence for the same end, or why it cannot be confirmed.
    fn end_evidence(&mut self, attempt: u64, request: Uuid) -> Result<u32, String> {
        self.known_ended(attempt, request)
            .ok_or_else(|| "the end of every start is not recorded".into())
    }
    /// Whether a robot for `attempt` is seen running, its leader or
    /// anything it started. One that cannot be told is not seen, so this
    /// never says an attempt ended: it is asked only of a pull whose
    /// receipt already shows it claimed nothing. An error is robots that
    /// could not be looked for at all.
    fn seen_running(&mut self, attempt: u64) -> Result<bool, String>;
    /// Whether a start of any attempt is on record. Asked when the pool
    /// has no journal: a new one counts attempts from the first again,
    /// over the numbers those starts used (review 6f4c8d3b N3). No default
    /// answer, because either one would be a guess.
    fn holds_starts(&mut self) -> Result<bool, String>;
}

/// What one tick did. At most one robot starts per tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Tick {
    /// The reservation was committed, then this robot was started.
    Started {
        attempt: u64,
        request: Uuid,
    },
    /// The pull policy holds; nothing was reserved. A pull already
    /// outstanding keeps its reservation and is not re-sent meanwhile.
    Held(Hold),
    /// The build station's reservation in this pool could not be read, so
    /// the runner has no target; nothing was reserved (b261d5c1).
    ReservationUnread,
    /// The outstanding pull settled on its receipt; the next tick may pull.
    Settled {
        attempt: u64,
    },
    /// Why the pull reserved `age` ago is still outstanding. It keeps
    /// its reservation until its own receipt settles it (cccd9440 D2c).
    Unsettled {
        attempt: u64,
        request: Uuid,
        age: TimeDelta,
        reason: String,
        /// Whether a read failed, rather than answered that it is not
        /// settled yet.
        unread: bool,
    },
    /// The last pull claimed nothing and could be asked again `overdue`
    /// ago, but its robot is seen running. No claim counts that robot's
    /// slot, so nothing is reserved until its process ends. A robot that
    /// cannot be told running holds nothing here: the host it ran on may
    /// be gone, and then nothing would ever say it ended (review 55494083
    /// F1). It can claim nothing more, because the station answers its one
    /// request only with the receipt that settled it, and a pull with no
    /// claim prints no brief, so no turn follows.
    StillRunning {
        attempt: u64,
        overdue: TimeDelta,
    },
    /// Whether the last pull's robot still runs could not be looked up.
    /// Nothing is reserved until the launcher's record reads.
    RobotsUnread(String),
    /// The station held no selection, or the stamped claim still held
    /// with no run citing it, and no robot of its attempt is known to run,
    /// so a robot was started again under the SAVED request. Its
    /// pull was never sent, or was refused before anything committed, or
    /// its host restarted (item 6175feff).
    ///
    /// THIS CONCLUDES NOTHING FROM THE ABSENCE. An earlier send may still
    /// commit after that read, so the reservation stands, and no receipt
    /// is made up for it. What the two sends share is the request: the
    /// station stores one original under it, in the claim's own
    /// transaction, and answers every later send with that. Of two robots
    /// handed one original, the write that ties a run to the step lets
    /// one start (design 928cb553 D2). The original then settles the pull.
    Resent {
        attempt: u64,
        request: Uuid,
    },
    /// A robot exited on the account's limit. The caller records it on the
    /// account; the pool rests until a reading newer than `at`.
    Limited {
        at: DateTime<Utc>,
    },
    /// A robot exited and whether it reached the account's limit could not
    /// be read. There is no limit to record, so the pool rests only until
    /// a reading newer than `at`: at worst the next robot meets the limit,
    /// and that one is recorded.
    LimitUnread {
        at: DateTime<Utc>,
    },
    /// A limit was seen, or an exit's was unread, and no pool reading since
    /// it has been read.
    Resting {
        since: DateTime<Utc>,
    },
    Blocked(Block),
    StoreUnread(StoreError),
    /// The pool has no journal, yet the launcher's record holds starts, so
    /// the journal was lost. Nothing is reserved until a person restores
    /// the journal that belongs to those starts.
    JournalLost,
    /// Another writer moved the journal; nothing was started.
    Raced,
    /// The reservation stands committed but the robot did not start. It
    /// stays held until the station's receipt for `request` settles it, or
    /// the station answers it holds none and the pull is re-sent
    /// ([`Tick::Resent`]): a robot that may have sent its pull is never
    /// guessed not to have.
    LaunchFailed {
        attempt: u64,
        request: Uuid,
        error: String,
    },
}

impl Tick {
    /// Whether this pass stopped on a read that failed, which is what
    /// lengthens the wait before the next
    /// ([`crate::build_pool_pause::Pause`]). Every tick is named, so a new
    /// one has to say.
    pub fn read_failed(&self) -> bool {
        match self {
            Self::StoreUnread(_)
            | Self::RobotsUnread(_)
            | Self::ReservationUnread
            | Self::Held(Hold::AccountUnread | Hold::FeedUnread) => true,
            Self::Unsettled { unread, .. } => *unread,
            Self::Held(
                Hold::WrongAccount
                | Hold::AccountResting { .. }
                | Hold::AccountOff
                | Hold::AccountFull
                | Hold::FeedFull
                | Hold::Empty { .. }
                | Hold::PriorPullUnread { .. }
                | Hold::PriorPullRefused { .. },
            )
            | Self::Started { .. }
            | Self::Settled { .. }
            | Self::StillRunning { .. }
            | Self::Resent { .. }
            | Self::Limited { .. }
            | Self::LimitUnread { .. }
            | Self::Resting { .. }
            | Self::Blocked(_)
            | Self::JournalLost
            | Self::Raced
            | Self::LaunchFailed { .. } => false,
        }
    }
}

/// Why no runner was made for a pool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotOn {
    /// The runner file could not be read.
    Unread { error: String },
    /// The runner file does not parse.
    Rows(RowError),
    /// No row of the file names the pool.
    NoRow { pool: String },
    /// The pool's row is switched off.
    SwitchedOff { pool: String },
    /// The checkout's row is `on`, and the forge's main holds another.
    NotLanded { pool: String },
}

/// The estate file that spells the forge, as this binary was built with it:
/// no edit of the checkout or of its remotes says who is asked for main.
const ESTATE: &str = include_str!("../../../../infra/estate/estate.toml");
const MAIN: &str = "refs/heads/main";
/// How long one git command may take, in seconds, for `timeout`.
const GIT_SECONDS: &str = "30";

/// The company's own repository on the forge.
fn company_forge() -> Result<String, String> {
    let estate: toml::Table =
        toml::from_str(ESTATE).map_err(|error| format!("estate.toml does not parse: {error}"))?;
    let named = |key: &str| {
        estate
            .get(key)
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("estate.toml names no {key}"))
    };
    Ok(format!(
        "{}/{}",
        named("forge_url")?,
        named("forge_repository")?
    ))
}

/// What git, run in `at`, printed. It never asks a person, never outlives
/// [`GIT_SECONDS`], and reads no repository or object store that the
/// caller's shell names instead.
fn git(at: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("timeout");
    command
        .args(["--kill-after=5", GIT_SECONDS, "git", "-C"])
        .arg(at)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    let out = command
        .output()
        .map_err(|error| format!("git did not run: {error}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed ({}): {}",
            args.first().unwrap_or(&""),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout).map_err(|error| error.to_string())
}

/// The rows main holds at `forge` NOW, read without the checkout (reviews
/// 4788418d and b21febf3 F1). Main's commit and the file come out of one
/// fetch into an empty store made for this read. Git computes the id of
/// each object it fetches from the object's own bytes, and trusts one it
/// already holds: a checkout can hold other bytes under a true id, an empty
/// store cannot. An address the caller's git settings send elsewhere is
/// refused. Only this file's bytes are fetched, not the whole tree's.
fn landed(forge: &str) -> Result<Vec<RunnerRow>, String> {
    let store = tempfile::tempdir().map_err(|error| format!("no store to read into: {error}"))?;
    let git = |args: &[&str]| git(store.path(), args);
    let asked = git(&["ls-remote", "--get-url", forge])?;
    if asked.trim_end() != forge {
        return Err("git's settings send the forge's address elsewhere".into());
    }
    git(&["init", "--quiet", "--bare", "--template="])?;
    git(&[
        "fetch",
        "--quiet",
        "--depth=1",
        "--filter=blob:none",
        "--no-tags",
        "--no-auto-gc",
        forge,
        MAIN,
    ])?;
    let text = git(&["cat-file", "blob", &format!("FETCH_HEAD:{RUNNERS_FILE}")])?;
    parse_rows(&text).map_err(|error| format!("does not parse: {error:?}"))
}

#[derive(Clone, Copy)]
struct ObservedEnd {
    attempt: u64,
    request: Uuid,
    last_start: u32,
    at: Instant,
}

pub struct Runner {
    row: RunnerRow,
    /// Where main was read, and is read again before each pass.
    forge: String,
    /// The latest exit on a limit, or with its limit unread, that no pool
    /// reading has followed yet. Only a newer availability reading clears
    /// it.
    limited_at: Option<DateTime<Utc>>,
    observed_end: Option<ObservedEnd>,
}

impl Runner {
    /// The runner for `pool`, read out of `root`'s [`RUNNERS_FILE`] — the
    /// only way to make one, so the file's `switch` column is the one
    /// switch and no row set `on` in memory can start a robot (review
    /// 650f860c F2). Every row not `on` is refused, and so is one that is
    /// not the row the forge's main holds at this moment: switching a pool
    /// on is a landed change, never an edit (review c284f71d A2) and never
    /// what this checkout last fetched (review 4788418d F1). A forge that
    /// does not answer makes no runner. The checkout's own `off` is read
    /// first and needs nothing else, so an edit still stops one.
    pub fn from_checkout(root: &Path, pool: &str) -> Result<Self, NotOn> {
        Self::read(root, pool, company_forge)
    }

    /// [`Runner::from_checkout`] with main read at `forge`, a fixture's
    /// repository. Test-support only: nothing built for production may name
    /// another forge.
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_checkout_of(root: &Path, forge: &Path, pool: &str) -> Result<Self, NotOn> {
        Self::read(root, pool, || Ok(forge.display().to_string()))
    }

    /// This runner's row, read again as it was read when it was made.
    pub(crate) fn reread(&self, root: &Path) -> Result<RunnerRow, NotOn> {
        Self::read(root, &self.row.pool, || Ok(self.forge.clone())).map(|now| now.row)
    }

    fn read(
        root: &Path,
        pool: &str,
        forge: impl FnOnce() -> Result<String, String>,
    ) -> Result<Self, NotOn> {
        let text =
            std::fs::read_to_string(root.join(RUNNERS_FILE)).map_err(|error| NotOn::Unread {
                error: error.to_string(),
            })?;
        let named = |rows: Vec<RunnerRow>| rows.into_iter().find(|row| row.pool == pool);
        let row = named(parse_rows(&text).map_err(NotOn::Rows)?)
            .ok_or_else(|| NotOn::NoRow { pool: pool.into() })?;
        if row.switch != Switch::On {
            return Err(NotOn::SwitchedOff { pool: row.pool });
        }
        let unread = |why| NotOn::Unread {
            error: format!("{RUNNERS_FILE} on the forge's main: {why}"),
        };
        let forge = forge().map_err(unread)?;
        let main = landed(&forge).map_err(unread)?;
        if named(main).as_ref() != Some(&row) {
            return Err(NotOn::NotLanded { pool: row.pool });
        }
        Ok(Self {
            row,
            forge,
            limited_at: None,
            observed_end: None,
        })
    }

    pub fn row(&self) -> &RunnerRow {
        &self.row
    }

    /// One pass: take exits, settle an outstanding pull, or reserve and
    /// start one robot. A reservation is committed before its robot is
    /// started, and a robot is started only by the writer whose commit
    /// took.
    pub fn tick(
        &mut self,
        observe: &mut impl Observe,
        store: &mut impl JournalStore,
        settle: &mut impl Settle,
        launch: &mut impl Launch,
    ) -> Tick {
        let exits = launch.exited();
        let latest = |limit| {
            exits
                .iter()
                .filter(|exit| exit.limit == limit)
                .map(|exit| exit.at)
                .max()
        };
        let reached = latest(AccountLimit::Reached);
        let unread = latest(AccountLimit::Unread);
        self.limited_at = self.limited_at.max(reached).max(unread);
        if let Some(at) = reached {
            return Tick::Limited { at };
        }
        if let Some(at) = unread {
            return Tick::LimitUnread { at };
        }

        let identity = self.row.identity();
        let saved = match store.load() {
            Ok(saved) => saved,
            Err(error) => return Tick::StoreUnread(error),
        };
        // A journal is committed before its first robot starts, so starts
        // with no journal are a journal that was lost.
        if saved.is_none() {
            match launch.holds_starts() {
                Ok(false) => {}
                Ok(true) => return Tick::JournalLost,
                Err(why) => return Tick::RobotsUnread(why),
            }
        }
        let journal = saved.clone().unwrap_or_else(|| PullJournal::new(identity));

        if let (Some(request), Some(reserved_at)) =
            (journal.pending_request_id(), journal.reserved_at())
        {
            let attempt = journal.attempt();
            let age = observe.now() - reserved_at;
            let stands = |reason, unread| Tick::Unsettled {
                attempt,
                request,
                age,
                reason,
                unread,
            };
            let unsettled = |reason| stands(reason, false);
            // A served pass begins before the tick. Keep the first observation
            // so a later pass can clear the reservation (review 2c95c371 F1).
            // A later start or an inconclusive read invalidates that floor.
            let end = launch.end_evidence(attempt, request);
            self.observed_end = end.as_ref().ok().map(|&last_start| {
                self.observed_end
                    .filter(|end| {
                        (end.attempt, end.request, end.last_start) == (attempt, request, last_start)
                    })
                    .unwrap_or_else(|| ObservedEnd {
                        attempt,
                        request,
                        last_start,
                        at: Instant::now(),
                    })
            });
            let awaiting_end = || {
                let why = end.as_ref().err().map_or(
                    "the served reads need to follow the recorded end",
                    String::as_str,
                );
                unsettled(format!("the claim was returned: {why}"))
            };
            let end_observed_at = self.observed_end.map(|end| end.at);
            let answer = settle.receipt(identity, attempt, request, end_observed_at);
            let receipt = match answer {
                Answer::Receipt(ref receipt)
                    if matches!(receipt.outcome(), PullOutcome::ClaimGivenBack)
                        && end_observed_at.is_none() =>
                {
                    return awaiting_end();
                }
                Answer::Receipt(receipt) => receipt,
                Answer::AwaitingEnd => return awaiting_end(),
                Answer::Unread(why) => return stands(why, true),
                Answer::NoSelection | Answer::ClaimStillHeld => {
                    if launch.running(attempt) {
                        return unsettled("the pull's robot may still be running".into());
                    }
                    let claimed = matches!(answer, Answer::ClaimStillHeld);
                    if let Err(tick) = resend_admission(
                        &self.row,
                        &mut self.limited_at,
                        observe,
                        claimed.then_some(&mut *store),
                    ) {
                        return tick;
                    }
                    let interval = match observe.resend_interval() {
                        Ok(interval) if interval > TimeDelta::zero() => interval,
                        Ok(_) => {
                            return unsettled(
                                "the station's resend interval must be positive".into(),
                            );
                        }
                        Err(why) => return stands(why, true),
                    };
                    let now = observe.now();
                    let Some(retry_at) = journal
                        .last_send_at()
                        .and_then(|at| at.checked_add_signed(interval))
                    else {
                        return unsettled(
                            "the pull's next resend time cannot be determined".into(),
                        );
                    };
                    if now < retry_at {
                        return unsettled(format!("the pull may be sent again at {retry_at}"));
                    }
                    let next = match journal.record_resend(identity, now) {
                        Ok(next) => next,
                        Err(block) => return Tick::Blocked(block),
                    };
                    match store.compare_and_set(saved.as_ref(), &next) {
                        Ok(true) => {}
                        Ok(false) => return Tick::Raced,
                        Err(error) => return Tick::StoreUnread(error),
                    }
                    self.observed_end = None;
                    return match launch.launch(&self.robot(attempt, request)) {
                        Ok(()) => Tick::Resent { attempt, request },
                        Err(error) => Tick::LaunchFailed {
                            attempt,
                            request,
                            error,
                        },
                    };
                }
            };
            let next = match journal.reconcile(identity, receipt) {
                Ok(next) => next,
                // The receipt is for another request, owner or attempt:
                // the reservation stands until its own receipt reads.
                Err(block @ (Block::WrongRequest | Block::WrongAttempt | Block::WrongOwner)) => {
                    return unsettled(format!("the receipt does not match this pull: {block:?}"));
                }
                Err(block) => return Tick::Blocked(block),
            };
            return match store.compare_and_set(saved.as_ref(), &next) {
                Ok(true) => Tick::Settled { attempt },
                Ok(false) => Tick::Raced,
                Err(error) => Tick::StoreUnread(error),
            };
        }

        self.observed_end = None;
        let observed = observe.pool();
        if let Some(since) = rest(&mut self.limited_at, observed.as_ref()) {
            return Tick::Resting { since };
        }
        // Before the pool's room is judged, so a full or unread pool does
        // not hide the robot that holds this one (review dda1532e A1).
        if let Some(overdue) = journal
            .recheck_at()
            .map(|check_at| observe.now() - check_at)
            .filter(|overdue| *overdue >= TimeDelta::zero())
        {
            let attempt = journal.attempt();
            match launch.seen_running(attempt) {
                Ok(false) => {}
                Ok(true) => return Tick::StillRunning { attempt, overdue },
                Err(why) => return Tick::RobotsUnread(why),
            }
        }
        let pool = observed.as_ref().map(ObservedPool::pool);
        let feed = observe.feed();
        // The target is the station's reservation, read now, never a
        // number of the runner's own: an unread one starts nothing.
        let Some(max_workers) = observe.reserved_robots() else {
            return Tick::ReservationUnread;
        };
        let admission = Admission {
            max_workers,
            pool: pool.as_ref(),
            feed: feed.as_ref(),
            uncounted_reservations: store.uncounted_reservations(),
            now: observe.now(),
        };
        let request = Uuid::new_v4();
        let next = match journal.reserve_for_request(identity, admission, request) {
            Ok(next) => next,
            Err(Block::Plan(hold)) => return Tick::Held(hold),
            Err(block) => return Tick::Blocked(block),
        };
        match store.compare_and_set(saved.as_ref(), &next) {
            Ok(true) => {}
            Ok(false) => return Tick::Raced,
            // Whether it committed is unknown: start nothing, and let the
            // next tick read the store again.
            Err(error) => return Tick::StoreUnread(error),
        }
        let attempt = next.attempt();
        match launch.launch(&self.robot(attempt, request)) {
            Ok(()) => Tick::Started { attempt, request },
            Err(error) => Tick::LaunchFailed {
                attempt,
                request,
                error,
            },
        }
    }

    /// The robot for one committed reservation ([`RunnerRow::robot`]).
    pub fn robot(&self, attempt: u64, request: Uuid) -> RobotCommand {
        self.row.robot(attempt, request)
    }
}

/// Re-send a pull the station answered it holds nothing for (review
/// 650f860c F1: a launch that failed, a runner killed between its commit
/// and its launch, a robot killed before its pull, a commit that errored
/// after it took; item 6175feff: a host that restarted). Only under the
/// SAVED request, only once [`Launch::running`] answers no, and never while
/// the pool rests or its account is unread, resting, off or another's
/// ([`open_account`], the check a fresh pull passes; landed review
/// 3b45cf62 F1, item eb0a3925). When a committed claim is still held
/// (928cb553 D3), use first-start admission too, counting the saved
/// reservation as this robot's slot on the feed.
fn resend_admission(
    row: &RunnerRow,
    limited_at: &mut Option<DateTime<Utc>>,
    observe: &mut impl Observe,
    claimed: Option<&mut impl JournalStore>,
) -> Result<(), Tick> {
    let observed = observe.pool();
    if let Some(since) = rest(limited_at, observed.as_ref()) {
        return Err(Tick::Resting { since });
    }
    let pool = observed.as_ref().map(ObservedPool::pool);
    if let Some(store) = claimed {
        let feed = observe.feed();
        let Some(max_workers) = observe.reserved_robots() else {
            return Err(Tick::ReservationUnread);
        };
        let admission = Admission {
            max_workers,
            pool: pool.as_ref(),
            feed: feed.as_ref(),
            uncounted_reservations: store
                .uncounted_reservations()
                .and_then(|count| count.checked_sub(1)),
            now: observe.now(),
        };
        admission
            .check(row.identity(), PreviousPull::Reconciled)
            .map_err(|block| match block {
                Block::Plan(hold) => Tick::Held(hold),
                block => Tick::Blocked(block),
            })
    } else {
        open_account(row.identity(), pool.as_ref())
            .map(|_| ())
            .map_err(Tick::Held)
    }
}

/// The limit the pool still rests on: only a pool reading newer than it
/// clears it.
fn rest(
    limited_at: &mut Option<DateTime<Utc>>,
    observed: Option<&ObservedPool>,
) -> Option<DateTime<Utc>> {
    let since = (*limited_at)?;
    match observed {
        Some(pool) if pool.read_at > since => {
            *limited_at = None;
            None
        }
        _ => Some(since),
    }
}

#[cfg(test)]
mod tests {
    /// Every shipped row is off, so nothing else asks for this address
    /// before a pool is switched on.
    #[test]
    fn the_company_forge_is_the_estates_repository() {
        let forge = super::company_forge().unwrap();
        assert!(forge.starts_with("http"), "{forge}");
        assert!(forge.ends_with("/boss.git"), "{forge}");
    }
}
