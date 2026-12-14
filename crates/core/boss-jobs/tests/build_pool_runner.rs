//! The pool runner (design 59d3cd97 D1-D3, item 1f4cccc9, David's
//! decision_20261209T1646Z_david_runner_option_b), driven against fakes:
//! a fake launcher that records the robot it was asked to start and
//! starts nothing, a fake journal store, a fake observation and a fake
//! receipt door. No case starts an agent CLI.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

type Log = Rc<RefCell<Vec<String>>>;

use boss_jobs::build_pool_plan::{Hold, PoolIdentity};
use boss_jobs::build_pool_runner::{
    Answer, Cli, JournalStore, Launch, NotOn, Observe, ObservedPool, ROBOT_INHERITS, RUNNERS_FILE,
    RobotCommand, RobotExit, RowError, Runner, RunnerRow, Settle, StoreError, Switch, Tick,
    parse_rows,
};
use boss_jobs::build_pool_supervisor::{AccountedClaim, PullJournal, PullReceipt};
use boss_jobs::role_standby::Availability;
use boss_jobs::station_claim::SelectionReceipt;
use boss_jobs::station_feed::FeedReading;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000, 0).unwrap()
}

fn row(cli: Cli, switch: Switch) -> RunnerRow {
    RunnerRow {
        pool: "fixture-pool-a".into(),
        account: "fixture-a@example.invalid".into(),
        agent: "fixture-agent-a".into(),
        cli,
        home: "/fixture/home/a".into(),
        switch,
    }
}

/// The row as one line of the runner file, its switch column included.
fn line(row: &RunnerRow) -> String {
    let cli = match row.cli {
        Cli::Codex => "codex",
        Cli::Claude => "claude",
    };
    let switch = match row.switch {
        Switch::Off => "off",
        Switch::On => "on",
    };
    format!(
        "{} {} {} {cli} {} {switch}\n",
        row.pool, row.account, row.agent, row.home
    )
}

/// A checkout whose runner file holds exactly `text`.
fn checkout(text: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join(RUNNERS_FILE);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
    root
}

/// A runner made the only way there is: read out of a checkout's runner
/// file (review 650f860c F2). The row's own `switch` is what that file says.
fn runner(row: &RunnerRow) -> Runner {
    let root = checkout(&line(row));
    Runner::from_checkout(root.path(), &row.pool).unwrap()
}

fn feed() -> FeedReading {
    FeedReading {
        limit: 6,
        count: Some(1),
        room: Some(5),
        may_start: Some(true),
        fed_by: vec!["build".into()],
        runs: Some(vec![]),
        depth: Some(1),
        depth_read: "fixture".into(),
        owed_repairs: Some(vec![]),
        trains_and_main: Some(0),
        unread: vec![],
        read_at: now(),
    }
}

struct Seen {
    pool: Option<ObservedPool>,
    feed: Option<FeedReading>,
    reservations: Option<usize>,
    /// The build station's reservation in the pool, as its row was read.
    reserved: Option<usize>,
    at: DateTime<Utc>,
}

impl Seen {
    /// A free pool whose station row reserves 2 robots in it.
    fn free(row: &RunnerRow, occupied: usize, capacity: usize) -> Self {
        Self {
            pool: Some(ObservedPool {
                account: row.account.clone(),
                agent: row.agent.clone(),
                pool: row.pool.clone(),
                capacity,
                occupied,
                availability: Availability::Available,
                read_at: now(),
            }),
            feed: Some(feed()),
            reservations: Some(0),
            reserved: Some(2),
            at: now(),
        }
    }
}

impl Observe for Seen {
    fn pool(&mut self) -> Option<ObservedPool> {
        self.pool.clone()
    }
    fn feed(&mut self) -> Option<FeedReading> {
        self.feed.clone()
    }
    fn uncounted_reservations(&mut self) -> Option<usize> {
        self.reservations
    }
    fn reserved_robots(&mut self) -> Option<usize> {
        self.reserved
    }
    fn now(&mut self) -> DateTime<Utc> {
        self.at
    }
}

/// Every write the store took, in order, so a test can say the
/// reservation was committed before the robot started.
#[derive(Default)]
struct Store {
    saved: Option<PullJournal>,
    unreadable: bool,
    lose_the_race: bool,
    log: Log,
}

impl JournalStore for Store {
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError> {
        if self.unreadable {
            return Err(StoreError("fixture store unreadable".into()));
        }
        Ok(self.saved.clone())
    }
    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError> {
        if self.lose_the_race || expected != self.saved.as_ref() {
            return Ok(false);
        }
        self.saved = Some(next.clone());
        self.log
            .borrow_mut()
            .push(format!("commit attempt {}", next.attempt()));
        Ok(true)
    }
}

#[derive(Default)]
struct Launcher {
    started: Vec<RobotCommand>,
    exits: Vec<RobotExit>,
    /// The attempts whose robot is still running.
    running: BTreeSet<u64>,
    refuse: bool,
    log: Log,
}

impl Launch for Launcher {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String> {
        {
            let log = &self.log;
            log.borrow_mut()
                .push(format!("launch attempt {}", robot.attempt));
        }
        if self.refuse {
            return Err("fixture launcher refused".into());
        }
        self.started.push(robot.clone());
        self.running.insert(robot.attempt);
        Ok(())
    }
    fn exited(&mut self) -> Vec<RobotExit> {
        std::mem::take(&mut self.exits)
    }
    fn running(&mut self, attempt: u64) -> bool {
        self.running.contains(&attempt)
    }
}

/// The receipt door: unread until a test hands it the station's answer,
/// or tells it the station holds no selection under the request.
#[derive(Default)]
struct Door {
    answer: Option<(SelectionReceipt, AccountedClaim)>,
    none_selected: bool,
    asked: Vec<Option<Uuid>>,
}

impl Settle for Door {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Option<Uuid>,
    ) -> Answer<'a> {
        self.asked.push(request);
        match &self.answer {
            Some((selection, claim)) => {
                match PullReceipt::from_native(owner, attempt, selection, Some(*claim)) {
                    Ok(receipt) => Answer::Receipt(receipt),
                    Err(_) => Answer::Unread,
                }
            }
            None if self.none_selected => Answer::NoSelection,
            None => Answer::Unread,
        }
    }
}

fn claimed(request: Uuid, agent: &str) -> (SelectionReceipt, AccountedClaim) {
    let (job, step) = (Uuid::from_u128(503), Uuid::from_u128(504));
    let selection = SelectionReceipt::from_value(serde_json::json!({
        "version": 2,
        "event_id": Uuid::from_u128(500),
        "request_id": request,
        "actor": agent,
        "station": {"name": "build"},
        "selected": {"job_id": job, "step_id": step},
        "claimed_step": {
            "id": step, "job_id": job, "status": "active", "assignee_id": agent,
        },
    }))
    .unwrap();
    let claim = AccountedClaim {
        run: Uuid::from_u128(502),
        job,
        step,
    };
    (selection, claim)
}

fn env<'c>(robot: &'c RobotCommand, name: &str) -> Option<&'c str> {
    robot
        .env
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Review 650f860c F2: the file's column is the one switch. A runner is
/// made only by reading a checkout's runner file, so a caller holding a
/// row it set `on` in memory has no way to make one from it.
#[test]
fn only_the_runner_files_switch_column_makes_a_runner() {
    let off = row(Cli::Codex, Switch::Off);
    let root = checkout(&line(&off));
    assert_eq!(
        Runner::from_checkout(root.path(), &off.pool).err(),
        Some(NotOn::SwitchedOff {
            pool: off.pool.clone()
        })
    );

    let on = row(Cli::Codex, Switch::On);
    let root = checkout(&line(&on));
    let made = Runner::from_checkout(root.path(), &on.pool).unwrap();
    assert_eq!(made.row(), &on);

    // Another pool's row, a file that does not parse, no file at all.
    assert_eq!(
        Runner::from_checkout(root.path(), "fixture-pool-z").err(),
        Some(NotOn::NoRow {
            pool: "fixture-pool-z".into()
        })
    );
    let bad = checkout("fixture-pool-a a@x agent-a codex /home/a maybe\n");
    assert_eq!(
        Runner::from_checkout(bad.path(), "fixture-pool-a").err(),
        Some(NotOn::Rows(RowError::Switch { line: 1 }))
    );
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        Runner::from_checkout(empty.path(), "fixture-pool-a"),
        Err(NotOn::Unread { .. })
    ));
}

/// Review 650f860c F3: a robot's environment is an allowlist. Of the
/// runner's own it keeps only [`ROBOT_INHERITS`]; everything else it
/// carries (a run id, a signer file, the other CLI's home, a token's
/// name) is never handed on.
#[test]
fn a_robot_inherits_only_the_allowlisted_names() {
    let row = row(Cli::Codex, Switch::On);
    let robot = row.robot(1, Uuid::from_u128(7));
    let parent = |name: &str| -> Option<String> {
        match name {
            "PATH" => Some("/fixture/bin".into()),
            "HOME" => Some("/fixture/home".into()),
            "BOSS_ACTOR" => Some("someone-else@example.invalid".into()),
            "CODEX_HOME" => Some("/fixture/home/other".into()),
            "BOSS_AGENT_RUN" | "BOSS_ACTOR_FILE" | "CLAUDE_CONFIG_DIR" | "BOSS_MACHINE_TOKEN" => {
                Some("leaked".into())
            }
            _ => None,
        }
    };
    let mut env = robot.environment(parent);
    env.sort();
    assert_eq!(
        env,
        [
            ("BOSS_ACTOR".to_string(), row.account.clone()),
            ("CODEX_HOME".to_string(), row.home.clone()),
            ("HOME".to_string(), "/fixture/home".to_string()),
            ("PATH".to_string(), "/fixture/bin".to_string()),
        ]
    );
    for name in ROBOT_INHERITS {
        assert!(!name.starts_with("BOSS_"), "{name}");
        assert!(
            !["CODEX_HOME", "CLAUDE_CONFIG_DIR"].contains(&name),
            "{name}"
        );
    }
}

#[test]
fn rows_parse_and_refuse_a_shared_account_home_or_pool() {
    let text = "# pool account agent cli home switch\n\
                pool-a  a@example.invalid  agent-a  codex   /home/a  off\n\
                pool-b  b@example.invalid  agent-b  claude  /home/b  on\n";
    let rows = parse_rows(text).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].cli, Cli::Codex);
    assert_eq!(rows[0].switch, Switch::Off);
    assert_eq!(rows[1].cli, Cli::Claude);
    assert_eq!(rows[1].switch, Switch::On);

    for (shared, column) in [
        (
            "pool-a  b@example.invalid  agent-b  claude  /home/b  off",
            "pool",
        ),
        (
            "pool-b  a@example.invalid  agent-b  claude  /home/b  off",
            "account",
        ),
        (
            "pool-b  b@example.invalid  agent-a  claude  /home/b  off",
            "agent",
        ),
        (
            "pool-b  b@example.invalid  agent-b  claude  /home/a  off",
            "home",
        ),
    ] {
        let text = format!("pool-a  a@example.invalid  agent-a  codex  /home/a  off\n{shared}\n");
        assert_eq!(
            parse_rows(&text),
            Err(RowError::Shared { line: 2, column }),
            "{column}"
        );
    }
    for (bad, expected) in [
        (
            "pool-a a@x agent-a codex /home/a",
            RowError::Columns { line: 1 },
        ),
        // A row still carrying a robot count (the column before
        // b261d5c1): the count is the build station's reservation now.
        (
            "pool-a a@x agent-a codex /home/a 2 off",
            RowError::Columns { line: 1 },
        ),
        (
            "pool-a a@x agent-a bard /home/a off",
            RowError::Cli { line: 1 },
        ),
        (
            "pool-a a@x agent-a codex home/a off",
            RowError::Home { line: 1 },
        ),
        (
            "pool-a a@x agent-a codex /home/a maybe",
            RowError::Switch { line: 1 },
        ),
    ] {
        assert_eq!(parse_rows(bad), Err(expected), "{bad}");
    }
}

#[test]
fn a_free_slot_commits_its_reservation_then_starts_one_robot_on_its_own_account() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    // The store and the launcher write one log, so its order is the
    // order the runner acted in.
    let log = Log::default();
    let mut store = Store {
        log: log.clone(),
        ..Default::default()
    };
    let mut door = Door::default();
    let mut launcher = Launcher {
        log: log.clone(),
        ..Default::default()
    };
    let Tick::Started { attempt, request } =
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("a free slot starts a robot");
    };
    assert_eq!(
        *log.borrow(),
        vec![
            "commit attempt 1".to_string(),
            "launch attempt 1".to_string()
        ]
    );
    assert_eq!(attempt, 1);
    let saved = store.saved.as_ref().unwrap();
    assert!(saved.is_pending());
    assert_eq!(saved.pending_request_id(), Some(request));

    let [robot] = launcher.started.as_slice() else {
        panic!("one robot per tick");
    };
    assert_eq!(robot.request, request);
    assert_eq!(
        robot.pull,
        [
            "boss",
            "dispatch",
            "--next",
            "--station",
            "build",
            "--request",
            &request.to_string()
        ]
    );
    assert_eq!(robot.run[0], "codex");
    assert_eq!(robot.run[1], "exec");
    assert_eq!(env(robot, "BOSS_ACTOR"), Some(row.account.as_str()));
    assert_eq!(env(robot, "CODEX_HOME"), Some(row.home.as_str()));
    assert_eq!(env(robot, "CLAUDE_CONFIG_DIR"), None);
    assert!(!robot.inherit.iter().any(|name| name == "CLAUDE_CONFIG_DIR"));
}

#[test]
fn a_claude_pool_runs_claude_p_in_its_own_config_home() {
    let row = row(Cli::Claude, Switch::On);
    let mut runner = runner(&row);
    let mut launcher = Launcher::default();
    let tick = runner.tick(
        &mut Seen::free(&row, 0, 6),
        &mut Store::default(),
        &mut Door::default(),
        &mut launcher,
    );
    assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
    let robot = &launcher.started[0];
    assert_eq!(&robot.run[..2], ["claude", "-p"]);
    assert_eq!(env(robot, "CLAUDE_CONFIG_DIR"), Some(row.home.as_str()));
    assert_eq!(env(robot, "CODEX_HOME"), None);
    assert!(!robot.inherit.iter().any(|name| name == "CODEX_HOME"));
}

#[test]
fn an_unsettled_pull_starts_nothing_until_its_receipt_settles_it() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut launcher = Launcher::default();
    let Tick::Started { request, .. } =
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("first tick starts");
    };

    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Unsettled { attempt: 1 }
    );
    assert_eq!(launcher.started.len(), 1);
    assert_eq!(door.asked, vec![Some(request)]);

    // A receipt for another request settles nothing.
    door.answer = Some(claimed(Uuid::from_u128(599), &row.agent));
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Unsettled { attempt: 1 }
    );

    door.answer = Some(claimed(request, &row.agent));
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Settled { attempt: 1 }
    );
    assert!(!store.saved.as_ref().unwrap().is_pending());

    seen.pool.as_mut().unwrap().occupied = 1;
    let Tick::Started {
        attempt,
        request: next,
    } = runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("a settled pull frees the next start");
    };
    assert_eq!(attempt, 2);
    assert_ne!(next, request);
    assert_eq!(launcher.started.len(), 2);
}

#[test]
fn the_number_of_robots_is_the_stations_reservation_and_the_pool_still_bounds_it() {
    // (reserved, capacity, occupied, started). A row reserving 0, as
    // build v8 does in both robot pools, keeps no robot.
    for (reserved, capacity, occupied, started) in [
        (2, 6, 2, false),
        (3, 6, 2, true),
        (4, 2, 2, false),
        (0, 6, 0, false),
    ] {
        let row = row(Cli::Codex, Switch::On);
        let mut seen = Seen::free(&row, occupied, capacity);
        seen.reserved = Some(reserved);
        let mut launcher = Launcher::default();
        let tick = runner(&row).tick(
            &mut seen,
            &mut Store::default(),
            &mut Door::default(),
            &mut launcher,
        );
        if started {
            assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
        } else {
            assert_eq!(tick, Tick::Held(Hold::AccountFull));
            assert!(launcher.started.is_empty());
        }
    }
}

/// b261d5c1's finish line: the station row published with 3 and the same
/// runner, with no restart and no deploy, keeps a third robot on its next
/// tick. Nothing in the runner or its file names the count.
#[test]
fn a_reservation_published_with_three_moves_the_running_runners_target() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 2, 6);
    let mut launcher = Launcher::default();
    assert_eq!(
        runner.tick(
            &mut seen,
            &mut Store::default(),
            &mut Door::default(),
            &mut launcher
        ),
        Tick::Held(Hold::AccountFull)
    );
    seen.reserved = Some(3);
    let tick = runner.tick(
        &mut seen,
        &mut Store::default(),
        &mut Door::default(),
        &mut launcher,
    );
    assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
}

#[test]
fn an_unread_reservation_starts_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut seen = Seen::free(&row, 0, 6);
    seen.reserved = None;
    let mut store = Store::default();
    let mut launcher = Launcher::default();
    let tick = runner(&row).tick(&mut seen, &mut store, &mut Door::default(), &mut launcher);
    assert_eq!(tick, Tick::ReservationUnread);
    assert!(launcher.started.is_empty());
    assert!(store.saved.is_none());
}

#[test]
fn a_pool_the_registry_gives_another_account_starts_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut seen = Seen::free(&row, 0, 6);
    seen.pool.as_mut().unwrap().account = "fixture-b@example.invalid".into();
    let mut launcher = Launcher::default();
    let tick = runner(&row).tick(
        &mut seen,
        &mut Store::default(),
        &mut Door::default(),
        &mut launcher,
    );
    assert_eq!(tick, Tick::Held(Hold::WrongAccount));
    assert!(launcher.started.is_empty());
}

#[test]
fn an_unread_pool_feed_or_store_starts_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut unread_pool = Seen::free(&row, 0, 6);
    unread_pool.pool = None;
    let mut unread_feed = Seen::free(&row, 0, 6);
    unread_feed.feed = None;
    let mut unread_reservations = Seen::free(&row, 0, 6);
    unread_reservations.reservations = None;
    for (mut seen, expected) in [
        (unread_pool, Tick::Held(Hold::AccountUnread)),
        (unread_feed, Tick::Held(Hold::FeedUnread)),
        (unread_reservations, Tick::Held(Hold::FeedUnread)),
    ] {
        let mut launcher = Launcher::default();
        let tick = runner(&row).tick(
            &mut seen,
            &mut Store::default(),
            &mut Door::default(),
            &mut launcher,
        );
        assert_eq!(tick, expected);
        assert!(launcher.started.is_empty());
    }

    let mut launcher = Launcher::default();
    let tick = runner(&row).tick(
        &mut Seen::free(&row, 0, 6),
        &mut Store {
            unreadable: true,
            ..Default::default()
        },
        &mut Door::default(),
        &mut launcher,
    );
    assert!(matches!(tick, Tick::StoreUnread(_)), "{tick:?}");
    assert!(launcher.started.is_empty());
}

#[test]
fn a_reservation_another_writer_moved_launches_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut store = Store {
        lose_the_race: true,
        ..Default::default()
    };
    let mut launcher = Launcher::default();
    let tick = runner(&row).tick(
        &mut Seen::free(&row, 0, 6),
        &mut store,
        &mut Door::default(),
        &mut launcher,
    );
    assert_eq!(tick, Tick::Raced);
    assert!(launcher.started.is_empty());
    assert!(store.saved.is_none());
}

/// Review 650f860c F1: a reservation whose pull was never sent used to be
/// held forever, as no receipt for its request could ever exist. Once the
/// station answers it holds no selection under that request and no robot
/// of the attempt is running, the runner re-sends a robot under the SAVED
/// request; the station replays the original for a request it has seen
/// and selects fresh otherwise, so the re-send settles either way.
#[test]
fn a_pull_never_sent_is_resent_under_its_saved_request() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut launcher = Launcher {
        refuse: true,
        ..Default::default()
    };
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    let Tick::LaunchFailed {
        attempt: 1,
        request,
        ..
    } = tick
    else {
        panic!("{tick:?}");
    };
    let saved = store.saved.clone();
    assert_eq!(saved.as_ref().unwrap().pending_request_id(), Some(request));

    // An unread receipt door is no absence: nothing is re-sent.
    launcher.refuse = false;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Unsettled { attempt: 1 }
    );
    assert!(launcher.started.is_empty());

    door.none_selected = true;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Resent {
            attempt: 1,
            request
        }
    );
    let [robot] = launcher.started.as_slice() else {
        panic!("one robot re-sent");
    };
    assert_eq!(robot.attempt, 1);
    assert_eq!(robot.request, request);
    assert_eq!(robot.pull.last(), Some(&request.to_string()));
    // The re-send reserves nothing new: the journal is the one committed.
    assert_eq!(store.saved, saved);

    // Its robot is running, so the next tick waits on it, not re-sends.
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Unsettled { attempt: 1 }
    );
    assert_eq!(launcher.started.len(), 1);

    door.answer = Some(claimed(request, &row.agent));
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Settled { attempt: 1 }
    );
}

/// The kill walk of F1: a runner killed between its commit and its launch
/// leaves a pending journal no robot ever pulled for. A fresh runner over
/// the same store re-sends it once the station answers none selected.
#[test]
fn a_restarted_runner_resends_the_pull_its_predecessor_never_sent() {
    let row = row(Cli::Claude, Switch::On);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut lost = Launcher::default();
    let Tick::Started { request, .. } =
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut lost)
    else {
        panic!("first tick starts");
    };

    // A robot that may still be running is never doubled.
    door.none_selected = true;
    let mut launcher = Launcher::default();
    launcher.running.insert(1);
    assert_eq!(
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Unsettled { attempt: 1 }
    );
    assert!(launcher.started.is_empty());

    launcher.running.clear();
    assert_eq!(
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Resent {
            attempt: 1,
            request
        }
    );
    assert_eq!(launcher.started[0].request, request);
}

/// A pool resting on its account's limit re-sends nothing until a newer
/// pool reading, as it starts nothing.
#[test]
fn a_resting_pool_resends_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut launcher = Launcher {
        refuse: true,
        ..Default::default()
    };
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(matches!(tick, Tick::LaunchFailed { .. }), "{tick:?}");

    let limited_at = now() + TimeDelta::minutes(5);
    launcher.refuse = false;
    launcher.exits.push(RobotExit {
        attempt: 0,
        limited: true,
        at: limited_at,
    });
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Limited { at: limited_at }
    );
    door.none_selected = true;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Resting { since: limited_at }
    );
    assert!(launcher.started.is_empty());

    seen.pool.as_mut().unwrap().read_at = limited_at + TimeDelta::minutes(1);
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(matches!(tick, Tick::Resent { attempt: 1, .. }), "{tick:?}");
}

#[test]
fn a_robot_on_its_accounts_limit_rests_the_pool_until_a_newer_reading() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 1, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let limited_at = now() + TimeDelta::minutes(5);
    let mut launcher = Launcher {
        exits: vec![RobotExit {
            attempt: 7,
            limited: true,
            at: limited_at,
        }],
        ..Default::default()
    };
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Limited { at: limited_at }
    );
    // A reading older than the limit cannot reopen the pool.
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Resting { since: limited_at }
    );
    assert!(launcher.started.is_empty());

    let pool = seen.pool.as_mut().unwrap();
    pool.read_at = limited_at + TimeDelta::minutes(1);
    pool.availability = Availability::Resting {
        until: limited_at + TimeDelta::hours(1),
    };
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Held(Hold::AccountResting {
            until: limited_at + TimeDelta::hours(1)
        })
    );
    seen.pool.as_mut().unwrap().availability = Availability::Available;
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
}
