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
//! whose switch is not `on`, so a caller holding a [`RunnerRow`] it set
//! `on` in memory cannot make one (review 650f860c F2). Every row ships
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

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::build_pool_plan::{Hold, Pool, PoolIdentity};
use crate::build_pool_supervisor::{Admission, Block, PullJournal, PullReceipt};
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
    /// The resource pool its robots are counted against, e.g. `robots:sol`.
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
/// robot's account and login home are set from the row
/// ([`RobotCommand::env`]). The probe door keeps the same kind of list
/// (prove.rs `UNATTENDED_INHERITS`).
pub const ROBOT_INHERITS: [&str; 9] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "TZ", "TMPDIR",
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
            env: vec![
                ("BOSS_ACTOR".into(), self.account.clone()),
                (home.into(), self.home.clone()),
            ],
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
    pub pool: String,
    pub capacity: usize,
    /// Slots taken by observed workers or outstanding reservations.
    pub occupied: usize,
    pub availability: Availability,
    pub read_at: DateTime<Utc>,
}

/// What the record says now. `None` is an unread answer, never an empty one.
pub trait Observe {
    fn pool(&mut self) -> Option<ObservedPool>;
    fn feed(&mut self) -> Option<FeedReading>;
    /// Reservations across every pool on the same feed not yet in its count.
    fn uncounted_reservations(&mut self) -> Option<usize>;
    /// How many robots the build station's live row reserves in this
    /// row's pool ([`crate::build_pool_reservation::reserved_robots`]):
    /// the most this runner keeps running (b261d5c1).
    fn reserved_robots(&mut self) -> Option<usize>;
    fn now(&mut self) -> DateTime<Utc>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoreError(pub String);

/// Where the pool's [`PullJournal`] is kept.
pub trait JournalStore {
    /// `Ok(None)` only when the store confirms no journal exists.
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError>;
    /// Commit `next` only if the stored journal still equals `expected`;
    /// `Ok(false)` when another writer moved it.
    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError>;
}

/// What the station's receipt door answered for the outstanding pull.
#[derive(Clone, Copy, Debug)]
pub enum Answer<'a> {
    /// The station's definitive receipt.
    Receipt(PullReceipt<'a>),
    /// The station answered that it holds no selection under the request:
    /// read, not inferred, on a connection a control read confirmed. Only
    /// this answer lets a pull be re-sent (review 650f860c F1).
    NoSelection,
    /// Not read, or not yet definitive. Never taken as absence.
    Unread,
}

/// The station's answer for the outstanding pull, read through its own
/// receipt door.
pub trait Settle {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Option<Uuid>,
    ) -> Answer<'a>;
}

/// One robot, as the launcher must start it: `pull`, then `run` fed the
/// brief `pull` printed, both in [`RobotCommand::environment`] and nothing
/// else: the launcher clears its own environment first (`env_clear`), so
/// no name the runner carries reaches a robot unless it is allowlisted
/// (review 650f860c F3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RobotCommand {
    pub attempt: u64,
    /// The request the reservation was committed under; the pull sends it.
    pub request: Uuid,
    pub pull: Vec<String>,
    pub run: Vec<String>,
    /// Set from the row: the account and its own login home.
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

/// A robot the launcher saw exit. `limited` is its CLI saying the
/// account reached a rate or usage limit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RobotExit {
    pub attempt: u64,
    pub limited: bool,
    pub at: DateTime<Utc>,
}

pub trait Launch {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String>;
    /// Robots that exited since the last call.
    fn exited(&mut self) -> Vec<RobotExit>;
    /// Whether a robot for `attempt` may still be running, including one
    /// a previous runner process started. A launcher that cannot tell
    /// answers `true`: a pull is re-sent only when no robot of its attempt
    /// can still send it, so two robots never share one request.
    fn running(&mut self, attempt: u64) -> bool;
}

/// What one tick did. At most one robot starts per tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Tick {
    /// The reservation was committed, then this robot was started.
    Started {
        attempt: u64,
        request: Uuid,
    },
    /// The pull policy holds; nothing was reserved.
    Held(Hold),
    /// The build station's reservation in this pool could not be read, so
    /// the runner has no target; nothing was reserved (b261d5c1).
    ReservationUnread,
    /// The outstanding pull settled on its receipt; the next tick may pull.
    Settled {
        attempt: u64,
    },
    /// The outstanding pull has no definitive receipt yet; nothing starts.
    Unsettled {
        attempt: u64,
    },
    /// The station holds no selection under the outstanding pull's request
    /// and no robot of its attempt is running, so its pull was never sent:
    /// a robot was started again under the SAVED request (review 650f860c
    /// F1). The station replays the original selection for a request it
    /// has seen and selects fresh otherwise, so the re-send settles either
    /// way; nothing new is reserved.
    Resent {
        attempt: u64,
        request: Uuid,
    },
    /// A robot exited on the account's limit. The caller records it on the
    /// account; the pool rests until a reading newer than `at`.
    Limited {
        at: DateTime<Utc>,
    },
    /// A limit was seen and no pool reading since it has been read.
    Resting {
        since: DateTime<Utc>,
    },
    Blocked(Block),
    StoreUnread(StoreError),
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
}

pub struct Runner {
    row: RunnerRow,
    /// The latest limit a robot exited on and no pool reading has
    /// followed yet. Only a newer availability reading clears it.
    limited_at: Option<DateTime<Utc>>,
}

impl Runner {
    /// The runner for `pool`, read out of `root`'s [`RUNNERS_FILE`] — the
    /// only way to make one, so the file's `switch` column is the one
    /// switch and no row set `on` in memory can start a robot (review
    /// 650f860c F2). Every row not `on` is refused.
    pub fn from_checkout(root: &Path, pool: &str) -> Result<Self, NotOn> {
        let text =
            std::fs::read_to_string(root.join(RUNNERS_FILE)).map_err(|error| NotOn::Unread {
                error: error.to_string(),
            })?;
        let row = parse_rows(&text)
            .map_err(NotOn::Rows)?
            .into_iter()
            .find(|row| row.pool == pool)
            .ok_or_else(|| NotOn::NoRow { pool: pool.into() })?;
        if row.switch != Switch::On {
            return Err(NotOn::SwitchedOff { pool: row.pool });
        }
        Ok(Self {
            row,
            limited_at: None,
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
        if let Some(at) = launch
            .exited()
            .into_iter()
            .filter(|exit| exit.limited)
            .map(|exit| exit.at)
            .max()
        {
            self.limited_at = Some(self.limited_at.map_or(at, |seen| seen.max(at)));
            return Tick::Limited { at };
        }

        let identity = self.row.identity();
        let saved = match store.load() {
            Ok(saved) => saved,
            Err(error) => return Tick::StoreUnread(error),
        };
        let journal = saved.clone().unwrap_or_else(|| PullJournal::new(identity));

        if journal.is_pending() {
            let attempt = journal.attempt();
            let saved_request = journal.pending_request_id();
            let receipt = match settle.receipt(identity, attempt, saved_request) {
                Answer::Receipt(receipt) => receipt,
                Answer::Unread => return Tick::Unsettled { attempt },
                Answer::NoSelection => {
                    return resend(
                        &self.row,
                        &mut self.limited_at,
                        observe,
                        launch,
                        attempt,
                        saved_request,
                    );
                }
            };
            let next = match journal.reconcile(identity, receipt) {
                Ok(next) => next,
                // The receipt is for another request, owner or attempt:
                // the reservation stands until its own receipt reads.
                Err(Block::WrongRequest | Block::WrongAttempt | Block::WrongOwner) => {
                    return Tick::Unsettled { attempt };
                }
                Err(block) => return Tick::Blocked(block),
            };
            return match store.compare_and_set(saved.as_ref(), &next) {
                Ok(true) => Tick::Settled { attempt },
                Ok(false) => Tick::Raced,
                Err(error) => Tick::StoreUnread(error),
            };
        }

        let observed = observe.pool();
        if let Some(since) = rest(&mut self.limited_at, observed.as_ref()) {
            return Tick::Resting { since };
        }
        let pool = observed.as_ref().map(|seen| Pool {
            owner: PoolIdentity {
                account: &seen.account,
                agent: &seen.agent,
                pool: &seen.pool,
            },
            capacity: seen.capacity,
            occupied: seen.occupied,
            availability: seen.availability,
        });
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
            uncounted_reservations: observe.uncounted_reservations(),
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

/// Re-send a pull the station answered it never received (review
/// 650f860c F1: a launch that failed, a runner killed between its commit
/// and its launch, a robot killed before its pull, a commit that errored
/// after it took). Only under the SAVED request, never a legacy
/// reservation that has none, never while a robot of the attempt may
/// still send it, and never while the pool rests.
fn resend(
    row: &RunnerRow,
    limited_at: &mut Option<DateTime<Utc>>,
    observe: &mut impl Observe,
    launch: &mut impl Launch,
    attempt: u64,
    saved_request: Option<Uuid>,
) -> Tick {
    let Some(request) = saved_request else {
        return Tick::Unsettled { attempt };
    };
    if launch.running(attempt) {
        return Tick::Unsettled { attempt };
    }
    if limited_at.is_some()
        && let Some(since) = rest(limited_at, observe.pool().as_ref())
    {
        return Tick::Resting { since };
    }
    match launch.launch(&row.robot(attempt, request)) {
        Ok(()) => Tick::Resent { attempt, request },
        Err(error) => Tick::LaunchFailed {
            attempt,
            request,
            error,
        },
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
