//! The pool runner (design 59d3cd97 D1-D3, item 1f4cccc9, David's
//! decision_20261209T1646Z_david_runner_option_b), driven against fakes:
//! a fake launcher that records the robot it was asked to start and
//! starts nothing, a fake journal store, a fake observation and a fake
//! receipt door. No case starts an agent CLI.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Instant;

type Log = Rc<RefCell<Vec<String>>>;

use boss_jobs::build_pool_launcher::{Deadline, RobotLauncher};
use boss_jobs::build_pool_plan::{Hold, PoolIdentity};
use boss_jobs::build_pool_runner::{
    AccountLimit, Answer, Cli, JournalStore, Launch, NotOn, Observe, ObservedPool, ROBOT_INHERITS,
    RUNNERS_FILE, RobotCommand, RobotExit, RowError, Runner, RunnerRow, Settle, StoreError, Switch,
    Tick, parse_rows,
};
use boss_jobs::build_pool_settle::{Served, ServedSettle};
use boss_jobs::build_pool_store::FileJournalStore;
use boss_jobs::build_pool_supervisor::{AccountedClaim, PullJournal, PullReceipt};
use boss_jobs::operating_rules::{compiled_seat_limit_wordings, resolve_seat_limit_wordings};
use boss_jobs::role_standby::Availability;
use boss_jobs::rule_lineage::RuntimeRuleReadError;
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
    boss_testing::git::land_on_main(root.path());
    root
}

/// A runner made the only way there is: read out of a checkout's runner
/// file (review 650f860c F2). The row's own `switch` is what that file says.
fn runner(row: &RunnerRow) -> Runner {
    let root = checkout(&line(row));
    Runner::from_checkout_of(root.path(), root.path(), &row.pool).unwrap()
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
        urgent_pass: None,
        unread: vec![],
        read_at: now(),
    }
}

struct Seen {
    pool: Option<ObservedPool>,
    feed: Option<FeedReading>,
    /// The build station's reservation in the pool, as its row was read.
    reserved: Option<usize>,
    resend_interval: Result<TimeDelta, String>,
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
            reserved: Some(2),
            resend_interval: Ok(TimeDelta::minutes(5)),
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
    fn reserved_robots(&mut self) -> Option<usize> {
        self.reserved
    }
    fn resend_interval(&mut self) -> Result<TimeDelta, String> {
        self.resend_interval.clone()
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
    /// No count of the reservations the feed does not show yet.
    uncounted_unread: bool,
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
    fn uncounted_reservations(&mut self) -> Option<usize> {
        (!self.uncounted_unread).then_some(usize::from(
            self.saved.as_ref().is_some_and(PullJournal::is_pending),
        ))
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
    ended: BTreeSet<(u64, Uuid)>,
    /// Why the robots cannot be looked for.
    unread: Option<String>,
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
        self.unread.is_some() || self.running.contains(&attempt)
    }
    fn known_ended(&mut self, attempt: u64, request: Uuid) -> Option<u32> {
        (!self.running(attempt) && self.ended.contains(&(attempt, request))).then_some(1)
    }
    fn seen_running(&mut self, attempt: u64) -> Result<bool, String> {
        match &self.unread {
            Some(why) => Err(why.clone()),
            None => Ok(self.running.contains(&attempt)),
        }
    }
    fn holds_starts(&mut self) -> Result<bool, String> {
        match &self.unread {
            Some(why) => Err(why.clone()),
            None => Ok(!self.started.is_empty()),
        }
    }
}

/// The receipt door: unread until a test hands it the station's answer,
/// or tells it the station holds no selection under the request.
#[derive(Default)]
struct Door {
    answer: Option<(SelectionReceipt, Option<AccountedClaim>)>,
    none_selected: bool,
    asked: Vec<Uuid>,
}

impl Settle for Door {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
        _: Option<Instant>,
    ) -> Answer<'a> {
        self.asked.push(request);
        match &self.answer {
            Some((selection, claim)) => {
                match PullReceipt::from_native(owner, attempt, selection, *claim) {
                    Ok(receipt) => Answer::Receipt(receipt),
                    Err(block) => {
                        Answer::Unread(format!("the fixture receipt is invalid: {block:?}"))
                    }
                }
            }
            None if self.none_selected => Answer::NoSelection,
            None => Answer::Unread("the fixture receipt door was not read".into()),
        }
    }
}

fn claimed(request: Uuid, agent: &str) -> (SelectionReceipt, Option<AccountedClaim>) {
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
    (selection, Some(claim))
}

/// The station's other two originals, which claim nothing: empty, and
/// refused for want of a resource. Both ask again five minutes after `at`.
fn unclaimed(request: Uuid, agent: &str, at: DateTime<Utc>) -> [SelectionReceipt; 2] {
    let (selection, _) = claimed(request, agent);
    let mut empty = selection.value().clone();
    let mut refused = empty.clone();
    let keys = empty.as_object_mut().unwrap();
    keys.remove("selected");
    keys.remove("claimed_step");
    empty["outcome"] = serde_json::json!("empty");
    empty["check_at"] = serde_json::json!(at + TimeDelta::minutes(5));

    let mut step = refused["claimed_step"].take();
    step["status"] = serde_json::json!("ready");
    refused.as_object_mut().unwrap().remove("claimed_step");
    refused["refused_step"] = step;
    refused["outcome"] = serde_json::json!("resource-refused");
    refused["refusal"] = serde_json::json!({"pool": "host:w-1", "reason": "capacity-exhausted"});
    refused["station"]["empty_recheck_minutes"] = serde_json::json!(5);
    refused["selected_at"] = serde_json::json!(at);
    [empty, refused].map(|receipt| SelectionReceipt::from_value(receipt).unwrap())
}

#[track_caller]
fn assert_unsettled(tick: Tick, attempt: u64, request: Uuid, age: TimeDelta) {
    assert!(
        matches!(&tick, Tick::Unsettled { attempt: actual_attempt, request: actual_request, age: actual_age, reason, .. }
        if (*actual_attempt, *actual_request, *actual_age) == (attempt, request, age) && !reason.is_empty()),
        "{tick:?}"
    );
}

#[test]
fn failed_sends_keep_the_request_and_wait_between_attempts_even_after_restart() {
    const INSTANCE: &str = "http://jobs.example.invalid";
    let row = row(Cli::Codex, Switch::On);
    let mut seen = Seen::free(&row, 0, 6);
    seen.resend_interval = Ok(TimeDelta::minutes(3));
    let dir = tempfile::tempdir().unwrap();
    FileJournalStore::create(dir.path(), INSTANCE).unwrap();
    let reopen = || FileJournalStore::new(dir.path(), INSTANCE, row.identity());
    let mut store = reopen();
    let mut door = Door::default();
    let mut launcher = Launcher {
        refuse: true,
        ..Launcher::default()
    };
    let Tick::LaunchFailed {
        attempt, request, ..
    } = runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("the journal was committed before the first launch failed");
    };
    door.none_selected = true;
    for minute in [1, 3, 4, 6] {
        seen.at = now() + TimeDelta::minutes(minute);
        store = reopen();
        let tick = runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher);
        match minute {
            1 | 4 => assert!(
                matches!(&tick, Tick::Unsettled { reason, .. }
                if reason.contains("may be sent again at")),
                "{tick:?}"
            ),
            _ => assert!(matches!(tick, Tick::LaunchFailed { .. }), "{tick:?}"),
        }
        let saved = store.load().unwrap().unwrap();
        assert_eq!(saved.attempt(), attempt);
        assert_eq!(saved.pending_request_id(), Some(request));
        assert_eq!(saved.reserved_at(), Some(now()));
    }

    door.answer = Some(claimed(request, &row.agent));
    assert_eq!(
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Settled { attempt },
    );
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
        Runner::from_checkout_of(root.path(), root.path(), &off.pool).err(),
        Some(NotOn::SwitchedOff {
            pool: off.pool.clone()
        })
    );

    let on = row(Cli::Codex, Switch::On);
    let root = checkout(&line(&on));
    let made = Runner::from_checkout_of(root.path(), root.path(), &on.pool).unwrap();
    assert_eq!(made.row(), &on);

    // Another pool's row, a file that does not parse, no file at all.
    assert_eq!(
        Runner::from_checkout_of(root.path(), root.path(), "fixture-pool-z").err(),
        Some(NotOn::NoRow {
            pool: "fixture-pool-z".into()
        })
    );
    let bad = checkout("fixture-pool-a a@x agent-a codex /home/a maybe\n");
    assert_eq!(
        Runner::from_checkout_of(bad.path(), bad.path(), "fixture-pool-a").err(),
        Some(NotOn::Rows(RowError::Switch { line: 1 }))
    );
    let empty = tempfile::tempdir().unwrap();
    assert!(matches!(
        Runner::from_checkout_of(empty.path(), empty.path(), "fixture-pool-a"),
        Err(NotOn::Unread { .. })
    ));
}

/// Review c284f71d A2: the switch is what landed. An edit in the checkout
/// turns a runner off, and never on.
#[test]
fn an_edit_that_has_not_landed_switches_a_row_off_and_never_on() {
    let on = row(Cli::Codex, Switch::On);
    let off = row(Cli::Codex, Switch::Off);
    let edit = |root: &tempfile::TempDir, text: &str| {
        std::fs::write(root.path().join(RUNNERS_FILE), text).unwrap();
    };
    let pool = || on.pool.clone();

    let root = checkout(&line(&off));
    edit(&root, &line(&on));
    let made = || Runner::from_checkout_of(root.path(), root.path(), &on.pool);
    assert_eq!(made().err(), Some(NotOn::NotLanded { pool: pool() }));
    // Landed is what the forge's main holds; here the root is its own.
    boss_testing::git::land_on_main(root.path());
    assert_eq!(made().unwrap().row(), &on);
    edit(&root, &line(&off));
    assert_eq!(made().err(), Some(NotOn::SwitchedOff { pool: pool() }));

    // Switched on in both, but another login home here.
    let mut moved = on.clone();
    moved.home = "/another/home".into();
    edit(&root, &line(&moved));
    assert_eq!(made().err(), Some(NotOn::NotLanded { pool: pool() }));

    // A pool main does not name, and a main that cannot be read.
    let root = checkout("");
    edit(&root, &line(&on));
    assert_eq!(
        Runner::from_checkout_of(root.path(), root.path(), &on.pool).err(),
        Some(NotOn::NotLanded { pool: pool() })
    );
    let bare = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(bare.path().join(RUNNERS_FILE).parent().unwrap()).unwrap();
    edit(&bare, &line(&on));
    let Err(NotOn::Unread { error }) = Runner::from_checkout_of(bare.path(), bare.path(), &on.pool)
    else {
        panic!("a forge with no main made a runner");
    };
    assert!(error.contains("the forge's main"), "{error}");
}

/// Review 4788418d F1: main is what the forge answers now. Neither a
/// checkout that last fetched before the row was switched off, nor one
/// whose own refs were moved, makes a runner; a new `on` is fetched.
#[test]
fn a_checkouts_own_copy_of_main_never_switches_a_row_on() {
    let on = row(Cli::Codex, Switch::On);
    let off = row(Cli::Codex, Switch::Off);
    let edit = |root: &tempfile::TempDir, text: &str| {
        std::fs::write(root.path().join(RUNNERS_FILE), text).unwrap();
    };
    let forge = checkout(&line(&on));
    let here = checkout(&line(&on));
    let made = || Runner::from_checkout_of(here.path(), forge.path(), &on.pool);
    let not_landed = || {
        Some(NotOn::NotLanded {
            pool: on.pool.clone(),
        })
    };
    assert_eq!(made().unwrap().row(), &on);

    edit(&forge, &line(&off));
    boss_testing::git::land_on_main(forge.path());
    assert_eq!(made().err(), not_landed(), "a stale origin/main");
    boss_testing::git::land_on_main(here.path());
    assert_eq!(made().err(), not_landed(), "a main moved here");

    edit(&forge, &line(&on));
    boss_testing::git::land_on_main(forge.path());
    assert_eq!(made().unwrap().row(), &on);

    // A forge that does not answer switches nothing on, and an edit here
    // still switches off without it.
    std::fs::remove_dir_all(forge.path().join(".git")).unwrap();
    assert!(matches!(made().err(), Some(NotOn::Unread { .. })));
    edit(&here, &line(&off));
    assert!(matches!(made().err(), Some(NotOn::SwitchedOff { .. })));
}

/// Review b21febf3 F1: git serves an object it holds by the name it is
/// filed under, so a checkout can answer for main's true commit with bytes
/// of its own. Those bytes make no runner.
#[test]
fn a_checkout_that_forges_mains_file_never_switches_a_row_on() {
    let on = row(Cli::Codex, Switch::On);
    let off = row(Cli::Codex, Switch::Off);
    let git = |root: &std::path::Path, args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.arg("-C").arg(root).args(args);
        let out = boss_testing::git::git_config_isolated(&mut command)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let name = format!("HEAD:{RUNNERS_FILE}");
    let forge = checkout(&line(&on));
    let held_on = git(forge.path(), &["rev-parse", &name]);
    std::fs::write(forge.path().join(RUNNERS_FILE), line(&off)).unwrap();
    boss_testing::git::land_on_main(forge.path());
    let held_off = git(forge.path(), &["rev-parse", &name]);

    let parent = tempfile::tempdir().unwrap();
    let here = parent.path().join("here");
    let from = forge.path().to_str().unwrap();
    git(
        parent.path(),
        &["clone", "-q", "--no-hardlinks", from, "here"],
    );
    let object = |id: &str| here.join(".git/objects").join(&id[..2]).join(&id[2..]);
    std::fs::remove_file(object(&held_off)).unwrap();
    std::fs::copy(object(&held_on), object(&held_off)).unwrap();
    std::fs::write(here.join(RUNNERS_FILE), line(&on)).unwrap();
    // The checkout names main's own commit, and shows the row as `on`.
    let commit = |root| git(root, &["rev-parse", "HEAD"]);
    assert_eq!(commit(&here), commit(forge.path()));
    assert_eq!(
        git(&here, &["cat-file", "blob", &name]),
        line(&on).trim(),
        "the fixture forges nothing"
    );

    assert_eq!(
        Runner::from_checkout_of(&here, forge.path(), &on.pool).err(),
        Some(NotOn::NotLanded {
            pool: on.pool.clone()
        })
    );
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
            "RUSTUP_HOME" => Some("/fixture/rustup".into()),
            // The seat that started the runner, never the robot.
            "GIT_AUTHOR_NAME" | "GIT_COMMITTER_NAME" => Some("Someone Else".into()),
            "GIT_AUTHOR_EMAIL" | "GIT_COMMITTER_EMAIL" => {
                Some("someone-else@example.invalid".into())
            }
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
            ("GIT_AUTHOR_EMAIL".to_string(), row.account.clone()),
            ("GIT_AUTHOR_NAME".to_string(), row.account.clone()),
            ("GIT_COMMITTER_EMAIL".to_string(), row.account.clone()),
            ("GIT_COMMITTER_NAME".to_string(), row.account.clone()),
            ("HOME".to_string(), "/fixture/home".to_string()),
            ("PATH".to_string(), "/fixture/bin".to_string()),
            ("RUSTUP_HOME".to_string(), "/fixture/rustup".to_string()),
        ]
    );
    for name in ROBOT_INHERITS {
        assert!(!name.starts_with("BOSS_"), "{name}");
        assert!(!name.starts_with("GIT_"), "{name}");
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

    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        1,
        request,
        TimeDelta::zero(),
    );
    assert_eq!(launcher.started.len(), 1);
    assert_eq!(door.asked, vec![request]);

    // A receipt for another request settles nothing.
    door.answer = Some(claimed(Uuid::from_u128(599), &row.agent));
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        1,
        request,
        TimeDelta::zero(),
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
    for (mut seen, uncounted_unread, expected) in [
        (unread_pool, false, Tick::Held(Hold::AccountUnread)),
        (unread_feed, false, Tick::Held(Hold::FeedUnread)),
        (Seen::free(&row, 0, 6), true, Tick::Held(Hold::FeedUnread)),
    ] {
        let mut launcher = Launcher::default();
        let tick = runner(&row).tick(
            &mut seen,
            &mut Store {
                uncounted_unread,
                ..Default::default()
            },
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
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        1,
        request,
        TimeDelta::zero(),
    );
    assert!(launcher.started.is_empty());

    door.none_selected = true;
    seen.at = now() + TimeDelta::minutes(5);
    seen.resend_interval = Err("fixture station interval is unread".into());
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(
        matches!(&tick, Tick::Unsettled { reason, .. }
        if reason == "fixture station interval is unread"),
        "{tick:?}"
    );
    seen.resend_interval = Ok(TimeDelta::minutes(5));
    store.lose_the_race = true;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Raced
    );
    assert!(launcher.started.is_empty());
    assert_eq!(store.saved, saved);
    store.lose_the_race = false;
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
    // The re-send records its time on the same reservation.
    let saved = store.saved.as_ref().unwrap();
    assert_eq!(saved.pending_request_id(), Some(request));
    assert_eq!(saved.reserved_at(), Some(now()));

    // Its robot is running, so the next tick waits on it, not re-sends.
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        1,
        request,
        TimeDelta::minutes(5),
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
    assert_unsettled(
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut launcher),
        1,
        request,
        TimeDelta::zero(),
    );
    assert!(launcher.started.is_empty());

    launcher.running.clear();
    seen.at = now() + TimeDelta::minutes(5);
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
        limit: AccountLimit::Reached,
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
    seen.at = limited_at + TimeDelta::minutes(1);
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(matches!(tick, Tick::Resent { attempt: 1, .. }), "{tick:?}");
}

/// Landed review 3b45cf62 F1 (item eb0a3925): a resend starts a robot as
/// surely as a fresh pull does, so it reads the account as one does. The
/// runner here holds no limit in memory, as a restarted one does not.
#[test]
fn a_pull_is_not_resent_on_an_account_that_cannot_take_it() {
    let until = now() + TimeDelta::hours(1);
    let unread = |seen: &mut Seen| seen.pool = None;
    let resting = |seen: &mut Seen| {
        seen.pool.as_mut().unwrap().availability = Availability::Resting { until };
    };
    let off = |seen: &mut Seen| seen.pool.as_mut().unwrap().availability = Availability::Off;
    let another = |seen: &mut Seen| {
        seen.pool.as_mut().unwrap().account = "fixture-b@example.invalid".into();
    };
    let cases: [(&dyn Fn(&mut Seen), Hold); 4] = [
        (&unread, Hold::AccountUnread),
        (&resting, Hold::AccountResting { until }),
        (&off, Hold::AccountOff),
        (&another, Hold::WrongAccount),
    ];
    for (cannot, hold) in cases {
        let row = row(Cli::Codex, Switch::On);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut launcher = Launcher {
            refuse: true,
            ..Default::default()
        };
        let Tick::LaunchFailed { request, .. } = runner(&row).tick(
            &mut Seen::free(&row, 0, 6),
            &mut store,
            &mut door,
            &mut launcher,
        ) else {
            panic!("the fixture launcher refuses the first start");
        };
        launcher.refuse = false;
        door.none_selected = true;

        // The reservation stands under its own request, and no robot runs.
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        cannot(&mut seen);
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
        assert_eq!(tick, Tick::Held(hold));
        assert!(launcher.started.is_empty(), "{hold:?}");
        let saved = store.saved.as_ref().unwrap();
        assert_eq!(saved.pending_request_id(), Some(request));

        // Its own reservation may already fill the pool, so a resend asks
        // nothing of the count: the account alone is what opened.
        let mut seen = Seen::free(&row, 6, 6);
        seen.at = now() + TimeDelta::minutes(5);
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::Resent {
                attempt: 1,
                request
            }
        );
    }
}

/// The same finding for a runner that does hold the limit: a newer
/// reading ends that rest, and then says itself whether the account is
/// back.
#[test]
fn a_newer_reading_that_still_rests_the_account_resends_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let limited_at = now() + TimeDelta::minutes(5);
    let mut launcher = Launcher::default();
    let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
    assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
    launcher.running.clear();
    launcher.exits.push(RobotExit {
        attempt: 1,
        limit: AccountLimit::Reached,
        at: limited_at,
    });
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Limited { at: limited_at }
    );

    door.none_selected = true;
    let until = limited_at + TimeDelta::hours(1);
    let pool = seen.pool.as_mut().unwrap();
    pool.read_at = limited_at + TimeDelta::minutes(1);
    pool.availability = Availability::Resting { until };
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Held(Hold::AccountResting { until })
    );
    assert_eq!(launcher.started.len(), 1);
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
            limit: AccountLimit::Reached,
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

/// An exit whose output could not be read for the account's limit is not
/// one without a limit (item 79a3f319): the pool starts nothing until a
/// newer reading. A limit read in the same pass is still the one told, and
/// the rest runs from the later of the two.
#[test]
fn a_robot_whose_limit_is_unread_rests_the_pool_until_a_newer_reading() {
    let unread_at = now() + TimeDelta::minutes(5);
    let reached_at = now() + TimeDelta::minutes(4);
    let exit = |attempt, limit, at| RobotExit { attempt, limit, at };
    let unread = exit(7, AccountLimit::Unread, unread_at);
    for (exits, told) in [
        (vec![unread], Tick::LimitUnread { at: unread_at }),
        (
            vec![exit(6, AccountLimit::Reached, reached_at), unread],
            Tick::Limited { at: reached_at },
        ),
    ] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 1, 6);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut launcher = Launcher {
            exits,
            ..Default::default()
        };
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            told
        );
        seen.pool.as_mut().unwrap().read_at = reached_at + TimeDelta::seconds(30);
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::Resting { since: unread_at }
        );
        assert!(launcher.started.is_empty());

        seen.pool.as_mut().unwrap().read_at = unread_at + TimeDelta::minutes(1);
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
        assert!(matches!(tick, Tick::Started { .. }), "{tick:?}");
    }
}

/// ecc45bb1 Q1 through the seam production reads (item 2ae53ee2): an empty
/// station ends the pull on its own Empty original, so the next tick waits
/// for the time the station wrote instead of starting a second robot.
#[test]
fn an_empty_pull_settles_through_the_served_doors_and_is_not_resent() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut launcher = Launcher::default();
    let mut unread = ServedSettle::default();
    let Tick::Started { attempt, request } =
        runner.tick(&mut seen, &mut store, &mut unread, &mut launcher)
    else {
        panic!("a free slot starts a robot");
    };
    launcher.running.clear();
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut unread, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );

    let check_at = now() + TimeDelta::minutes(5);
    let mut served = ServedSettle::default();
    served.record(
        format!("/api/stations/claims/{request}"),
        Ok(Served {
            status: 200,
            body: serde_json::json!({
                "version": 2,
                "event_id": Uuid::from_u128(500),
                "request_id": request,
                "actor": row.agent,
                "station": {"name": "build"},
                "outcome": "empty",
                "check_at": check_at,
            })
            .to_string(),
        }),
    );
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut served, &mut launcher),
        Tick::Settled { attempt }
    );
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut served, &mut launcher),
        Tick::Held(Hold::Empty { check_at })
    );
    assert_eq!(launcher.started.len(), 1);
}

/// Synthetic served bodies, read through the same judge the runner uses.
/// A case can supply a pass begun before the tick.
#[derive(Default)]
struct ClaimDoor {
    held: bool,
    step_status: Option<&'static str>,
    unread_tail: bool,
    pass: Option<ServedSettle>,
}

impl Settle for ClaimDoor {
    fn receipt<'a>(
        &mut self,
        owner: PoolIdentity<'a>,
        attempt: u64,
        request: Uuid,
        end_observed_at: Option<Instant>,
    ) -> Answer<'a> {
        use serde_json::json;

        let (job, step) = (Uuid::from_u128(503), Uuid::from_u128(504));
        let mut pass = self.pass.take().unwrap_or_default();
        for (path, body) in [
            (
                format!("/api/stations/claims/{request}"),
                json!({
                    "version": 2,
                    "event_id": Uuid::from_u128(500),
                    "request_id": request,
                    "actor": owner.agent,
                    "station": {"name": "build"},
                    "selected": {"job_id": job, "step_id": step},
                    "claimed_step": {"id": step, "job_id": job, "status": "active",
                        "assignee_id": owner.agent, "metadata": {"claim_request": request}}
                }),
            ),
            (
                format!("/api/jobs/{job}"),
                json!({
                    "id": job, "steps": [{"id": step, "status": self.step_status.unwrap_or("active"), "metadata":
                        if self.held { json!({"claim_request": request}) } else { json!({}) } }]
                }),
            ),
            (
                format!("/api/jobs?kind=agent-run&metadata=%7B%22packet%22%3A%22{job}%22%7D"),
                json!({"total": usize::from(self.unread_tail), "data": []}),
            ),
        ] {
            pass.record(
                path,
                Ok(Served {
                    status: 200,
                    body: body.to_string(),
                }),
            );
        }
        pass.receipt(owner, attempt, request, end_observed_at)
    }
}

#[test]
fn terminal_stamped_steps_report_why_the_reservation_stands() {
    for status in ["completed", "skipped"] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut launcher = Launcher::default();
        let mut door = ClaimDoor {
            held: true,
            step_status: Some(status),
            ..ClaimDoor::default()
        };
        assert!(matches!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::Started { .. }
        ));
        let prior = store.saved.clone();
        launcher.running.clear();
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
        assert!(
            matches!(&tick, Tick::Unsettled { reason, .. } if reason.contains(status)),
            "{tick:?}"
        );
        assert_eq!(store.saved, prior);
        assert_eq!(launcher.started.len(), 1);
    }
}

#[test]
fn a_claim_without_a_run_resends_its_saved_request_only_when_it_can_start() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = ClaimDoor {
        held: true,
        ..ClaimDoor::default()
    };
    let mut launcher = Launcher::default();
    let Tick::Started { attempt, request } =
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("a free slot starts a robot");
    };
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );

    launcher.running.clear();
    seen.pool.as_mut().unwrap().availability = Availability::Off;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Held(Hold::AccountOff)
    );
    seen = Seen::free(&row, 2, 6);
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Held(Hold::AccountFull)
    );
    seen = Seen::free(&row, 0, 6);
    seen.feed = None;
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Held(Hold::FeedUnread)
    );
    assert_eq!(launcher.started.len(), 1);

    let mut last_place = feed();
    (last_place.count, last_place.depth, last_place.room) = (Some(5), Some(5), Some(1));
    seen.feed = Some(last_place);
    seen.at = now() + TimeDelta::minutes(5);
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Resent { attempt, request }
    );
    let saved = store.saved.as_ref().unwrap();
    assert_eq!(saved.pending_request_id(), Some(request));
    assert_eq!(saved.reserved_at(), Some(now()));
    assert_eq!(launcher.started[0], launcher.started[1]);
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::minutes(5),
    );
    assert_eq!(launcher.started.len(), 2);
}

#[test]
fn a_given_back_claim_frees_its_slot_only_from_whole_reads_after_a_known_end() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = ClaimDoor::default();
    let mut launcher = Launcher::default();
    let Tick::Started { attempt, request } =
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("a free slot starts a robot");
    };
    let prior = store.saved.clone();
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );
    launcher.running.clear();
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );

    door.pass = Some(ServedSettle::default());
    launcher.ended.insert((attempt, request));
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );
    launcher.unread = Some("fixture ledger unavailable".into());
    door.pass = Some(ServedSettle::default());
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );
    launcher.unread = None;
    door.pass = Some(ServedSettle::default());
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );
    door.unread_tail = true;
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        attempt,
        request,
        TimeDelta::zero(),
    );
    assert_eq!(store.saved, prior);
    assert_eq!(launcher.started.len(), 1);

    door.unread_tail = false;
    door.pass = Some(ServedSettle::default());
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Settled { attempt }
    );
    assert_eq!(store.saved.as_ref().unwrap().pending_request_id(), None);
    assert_eq!(launcher.started.len(), 1);
    assert!(
        matches!(runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
        Tick::Started { attempt: next, request: next_request }
            if next == attempt + 1 && next_request != request)
    );
}

/// Two pools, one feed with one place left, on the store the runners
/// share. The second runner's tick begins before the first commits and
/// ends after it: it starts nothing, and its next tick counts the pull
/// the feed does not show yet.
#[test]
fn two_pools_never_both_take_the_feeds_last_place() {
    /// `row`'s observation, the other pool's whole tick run inside the
    /// feed read when there is one.
    struct During<F: FnMut()> {
        seen: Seen,
        feed_read: F,
    }
    impl<F: FnMut()> Observe for During<F> {
        fn pool(&mut self) -> Option<ObservedPool> {
            self.seen.pool()
        }
        fn feed(&mut self) -> Option<FeedReading> {
            (self.feed_read)();
            self.seen.feed()
        }
        fn reserved_robots(&mut self) -> Option<usize> {
            self.seen.reserved_robots()
        }
        fn resend_interval(&mut self) -> Result<TimeDelta, String> {
            self.seen.resend_interval()
        }
        fn now(&mut self) -> DateTime<Utc> {
            self.seen.now()
        }
    }
    const INSTANCE: &str = "http://jobs.example.invalid";
    let a = row(Cli::Codex, Switch::On);
    let b = RunnerRow {
        pool: "fixture-pool-b".into(),
        account: "fixture-b@example.invalid".into(),
        agent: "fixture-agent-b".into(),
        cli: Cli::Claude,
        home: "/fixture/home/b".into(),
        switch: Switch::On,
    };
    let last_place = |row: &RunnerRow| {
        let mut seen = Seen::free(row, 0, 6);
        let feed = seen.feed.as_mut().unwrap();
        // Five of the six places feed() serves.
        (feed.count, feed.depth, feed.room) = (Some(5), Some(5), Some(1));
        seen
    };
    let dir = tempfile::tempdir().unwrap();
    FileJournalStore::create(dir.path(), INSTANCE).unwrap();
    let (mut first, mut second) = (runner(&a), runner(&b));
    let mut stores =
        [&a, &b].map(|row| FileJournalStore::new(dir.path(), INSTANCE, row.identity()));
    let [a_store, b_store] = &mut stores;
    let (mut a_launch, mut b_launch) = (Launcher::default(), Launcher::default());

    let mut inner = None;
    let tick = second.tick(
        &mut During {
            seen: last_place(&b),
            feed_read: || {
                inner = Some(first.tick(
                    &mut last_place(&a),
                    a_store,
                    &mut Door::default(),
                    &mut a_launch,
                ));
            },
        },
        b_store,
        &mut Door::default(),
        &mut b_launch,
    );
    assert!(matches!(inner, Some(Tick::Started { .. })), "{inner:?}");
    assert_eq!(tick, Tick::Raced);
    assert_eq!(
        second.tick(
            &mut last_place(&b),
            b_store,
            &mut Door::default(),
            &mut b_launch
        ),
        Tick::Held(Hold::FeedFull)
    );
    assert_eq!((a_launch.started.len(), b_launch.started.len()), (1, 0));
}

/// D2c of design cccd9440: a pull with no answer says which request it
/// waits on and for how long, on every tick, and no age ends it.
#[test]
fn an_unsettled_pull_says_its_request_and_age_and_never_ends_on_them() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut launcher = Launcher::default();
    let Tick::Started { attempt, request } =
        runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
    else {
        panic!("a free slot starts a robot");
    };
    let saved = store.saved.clone();
    for age in [TimeDelta::minutes(3), TimeDelta::days(365)] {
        seen.at = now() + age;
        // Unread, a receipt for another request, and no selection while
        // the robot may still send the pull: one hold, three reasons.
        door.answer = Some(claimed(Uuid::from_u128(599), &row.agent));
        for none_selected in [false, true] {
            door.none_selected = none_selected;
            assert_unsettled(
                runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
                attempt,
                request,
                age,
            );
            door.answer = None;
        }
    }
    assert_eq!(store.saved, saved);
    assert_eq!(launcher.started.len(), 1);
}

/// A pull that claimed nothing gives its slot back at the station's
/// recheck, but never to a second robot beside one seen running: the
/// pull's process may outlive its receipt, and no claim counts it.
#[test]
fn an_unclaimed_pulls_slot_waits_for_its_robot_to_end() {
    for which in [0, 1] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut launcher = Launcher::default();
        let Tick::Started { request, .. } =
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher)
        else {
            panic!("a free slot starts a robot");
        };
        door.answer = Some((unclaimed(request, &row.agent, now())[which].clone(), None));
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::Settled { attempt: 1 }
        );
        let held = runner.tick(&mut seen, &mut store, &mut door, &mut launcher);
        let check_at = now() + TimeDelta::minutes(5);
        let hold = [
            Hold::Empty { check_at },
            Hold::PriorPullRefused { check_at },
        ][which];
        assert_eq!(held, Tick::Held(hold));

        seen.at = check_at + TimeDelta::days(1);
        let saved = store.saved.clone();
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::StillRunning {
                attempt: 1,
                overdue: TimeDelta::days(1)
            }
        );
        // That is the reason said whatever the pool's room reads as
        // (review dda1532e A1).
        let full = Seen::free(&row, 6, 6);
        let mut unread = Seen::free(&row, 0, 6);
        unread.reserved = None;
        for mut hidden in [full, unread] {
            hidden.at = seen.at;
            let tick = runner.tick(&mut hidden, &mut store, &mut door, &mut launcher);
            assert!(matches!(tick, Tick::StillRunning { .. }), "{tick:?}");
        }
        launcher.running.clear();
        launcher.unread = Some("fixture ledger unread".into());
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::RobotsUnread("fixture ledger unread".into())
        );
        assert_eq!(store.saved, saved, "nothing is reserved meanwhile");
        launcher.unread = None;
        assert!(matches!(
            runner.tick(&mut seen, &mut store, &mut door, &mut launcher),
            Tick::Started { attempt: 2, .. }
        ));
    }
}

/// The real launcher over its own ledger. Each robot is a real process
/// whose pull only waits: no case may run the `boss` the row names.
struct Host {
    root: tempfile::TempDir,
    row: RunnerRow,
    launcher: RobotLauncher,
}

impl Host {
    fn new(row: &RunnerRow) -> Self {
        let root = checkout(&line(row));
        let ledger = root.path().join("ledger");
        std::fs::create_dir(&ledger).unwrap();
        RobotLauncher::create(&ledger, row.identity()).unwrap();
        Self {
            launcher: Self::open(&root, row),
            row: row.clone(),
            root,
        }
    }

    fn open(root: &tempfile::TempDir, row: &RunnerRow) -> RobotLauncher {
        let rule = compiled_seat_limit_wordings();
        let wordings =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &rule)
                .unwrap()
                .value;
        RobotLauncher::open(
            &root.path().join("ledger"),
            &runner(row),
            root.path(),
            wordings,
            Deadline {
                seconds: std::num::NonZeroU64::new(60).unwrap(),
                grace: 60,
            },
        )
        .unwrap()
    }

    fn finish_pull(&mut self, attempt: u64, request: Uuid) {
        std::fs::write(self.root.path().join("finish-pull"), "").unwrap();
        let began = Instant::now();
        while self.launcher.known_ended(attempt, request).is_none() {
            assert!(
                began.elapsed().as_secs() < 60,
                "the fixture pull never ended"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// What a runner finds that comes back after the host restarted:
    /// `attempt`'s robot is gone with no exit status, and its process is
    /// recorded under another boot.
    fn restart(&mut self, attempt: u64) {
        let start = format!("ledger/robots/{attempt}-1");
        let start = self.root.path().join(start);
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(start.join("process.json")).unwrap()).unwrap();
        let killed = std::process::Command::new("bash")
            .args(["-c", "kill -KILL -- \"-$1\"", "kill"])
            .arg(record["pid"].to_string())
            .status()
            .unwrap();
        assert!(killed.success());
        let lock = std::fs::File::open(start.join("robot.lock")).unwrap();
        let began = std::time::Instant::now();
        while lock.try_lock().is_err() {
            assert!(began.elapsed().as_secs() < 60, "the robot never ended");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        lock.unlock().unwrap();
        self.elsewhere(attempt);
    }

    /// `attempt`'s process is recorded under another boot, and whatever of
    /// it runs is left running.
    fn elsewhere(&mut self, attempt: u64) {
        let path = self
            .root
            .path()
            .join(format!("ledger/robots/{attempt}-1/process.json"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["boot_id"] = serde_json::json!(Uuid::from_u128(1));
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        self.launcher = Self::open(&self.root, &self.row);
    }
}

impl Launch for Host {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String> {
        // Until the case is over and its ledger is gone.
        let wait = "while [ -e ledger ] && [ ! -e finish-pull ]; do sleep 0.02; done";
        self.launcher.launch(&RobotCommand {
            pull: ["sh", "-c", wait].map(String::from).to_vec(),
            run: vec!["false".into()],
            ..robot.clone()
        })
    }
    fn exited(&mut self) -> Vec<RobotExit> {
        self.launcher.exited()
    }
    fn running(&mut self, attempt: u64) -> bool {
        self.launcher.running(attempt)
    }
    fn known_ended(&mut self, attempt: u64, request: Uuid) -> Option<u32> {
        self.launcher.known_ended(attempt, request)
    }
    fn end_evidence(&mut self, attempt: u64, request: Uuid) -> Result<u32, String> {
        self.launcher.end_evidence(attempt, request)
    }
    fn seen_running(&mut self, attempt: u64) -> Result<bool, String> {
        self.launcher.seen_running(attempt)
    }
    fn holds_starts(&mut self) -> Result<bool, String> {
        self.launcher.holds_starts()
    }
}

/// Review 6f4c8d3b N3: a journal begun again beside a ledger that already
/// holds starts would hand out their attempt numbers a second time.
#[test]
fn a_lost_journal_starts_nothing_beside_a_ledger_that_holds_starts() {
    for ended in [false, true] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut host = Host::new(&row);
        let Tick::Started { attempt, request } =
            runner.tick(&mut seen, &mut store, &mut door, &mut host)
        else {
            panic!("a pool with no journal and no start pulls");
        };
        if ended {
            host.finish_pull(attempt, request);
        }
        store.saved = None;
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut host),
            Tick::JournalLost
        );
        assert_eq!(store.saved, None, "no journal is begun");
    }
}

#[test]
fn a_lost_journal_beside_a_ledger_that_does_not_read_starts_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let mut store = Store::default();
    let mut launcher = Launcher {
        unread: Some("fixture ledger unread".into()),
        ..Launcher::default()
    };
    assert_eq!(
        runner(&row).tick(
            &mut Seen::free(&row, 0, 6),
            &mut store,
            &mut Door::default(),
            &mut launcher,
        ),
        Tick::RobotsUnread("fixture ledger unread".into())
    );
    assert_eq!(store.saved, None);
    assert!(launcher.started.is_empty());
}

/// Review 2db7555c F1: an empty record says "no start" only of this
/// pool's own ledger. Anything else would commit a reservation for a robot
/// the launcher then refuses.
#[test]
fn an_empty_ledger_that_is_not_this_pools_reserves_nothing() {
    let row = row(Cli::Codex, Switch::On);
    let another = r#"{"account":"another","agent":"another","pool":"another"}"#;
    for owner in [Some("not a record"), Some(another), None] {
        let mut host = Host::new(&row);
        let ledger = host.root.path().join("ledger");
        let record = ledger.join("ledger.json");
        match owner {
            Some(owner) => std::fs::write(&record, owner).unwrap(),
            None => std::fs::remove_file(&record).unwrap(),
        }
        let mut store = Store::default();
        let tick = runner(&row).tick(
            &mut Seen::free(&row, 0, 6),
            &mut store,
            &mut Door::default(),
            &mut host,
        );
        assert!(matches!(tick, Tick::RobotsUnread(_)), "{owner:?}: {tick:?}");
        assert_eq!(store.saved, None, "{owner:?}: nothing is reserved");
        assert_eq!(
            std::fs::read_dir(ledger.join("robots")).unwrap().count(),
            0,
            "{owner:?}: nothing starts"
        );
    }
}

/// Only a read that failed lengthens the runner's wait (item 5f7fd06c): a
/// robot still at work is an answer.
#[test]
fn an_unsettled_pull_says_whether_a_read_failed() {
    let row = row(Cli::Codex, Switch::On);
    let mut runner = runner(&row);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut launcher = Launcher::default();
    let mut tick = |seen: &mut Seen, door: &mut Door, launcher: &mut Launcher| {
        runner.tick(seen, &mut store, door, launcher)
    };
    assert!(matches!(
        tick(&mut seen, &mut door, &mut launcher),
        Tick::Started { .. }
    ));
    let unread = tick(&mut seen, &mut door, &mut launcher);
    assert!(unread.read_failed(), "{unread:?}");

    door.none_selected = true;
    let working = tick(&mut seen, &mut door, &mut launcher);
    assert!(matches!(working, Tick::Unsettled { .. }), "{working:?}");
    assert!(!working.read_failed(), "{working:?}");

    launcher.running.clear();
    seen.resend_interval = Err("fixture station unread".into());
    let interval = tick(&mut seen, &mut door, &mut launcher);
    assert!(interval.read_failed(), "{interval:?}");
}

#[test]
fn a_returned_claim_reports_a_lost_robot_or_missing_start_record() {
    for missing_start in [false, true] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut door = ClaimDoor::default();
        let mut host = Host::new(&row);
        let Tick::Started { attempt, request } =
            runner.tick(&mut seen, &mut store, &mut door, &mut host)
        else {
            panic!("a free slot starts a fixture pull");
        };
        let expected = if missing_start {
            host.finish_pull(attempt, request);
            std::fs::remove_file(host.root.path().join("ledger/ended/1-1/start.json")).unwrap();
            "start.json"
        } else {
            host.restart(attempt);
            "another boot"
        };
        let prior = store.saved.clone();
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        assert!(
            matches!(&tick, Tick::Unsettled { reason, .. } if reason.contains(expected)),
            "{tick:?}"
        );
        assert_eq!(store.saved, prior);
    }
}

#[test]
fn a_pass_started_before_each_tick_can_settle_an_ended_returned_claim() {
    for later_start in [false, true] {
        let row = row(Cli::Codex, Switch::On);
        let mut runner = runner(&row);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut host = Host::new(&row);
        let mut tick = |host: &mut Host, pass| {
            let mut door = ClaimDoor {
                pass: Some(pass),
                ..ClaimDoor::default()
            };
            runner.tick(&mut seen, &mut store, &mut door, host)
        };

        let Tick::Started { attempt, request } = tick(&mut host, ServedSettle::default()) else {
            panic!("a free slot starts a fixture pull");
        };
        assert_unsettled(
            tick(&mut host, ServedSettle::default()),
            attempt,
            request,
            TimeDelta::zero(),
        );
        host.finish_pull(attempt, request);
        // This tick's pass began before the runner first knew of the end.
        assert_unsettled(
            tick(&mut host, ServedSettle::default()),
            attempt,
            request,
            TimeDelta::zero(),
        );
        if later_start {
            let pass = ServedSettle::default();
            // A later start and end can both happen between observations.
            host.launch(&row.robot(attempt, request)).unwrap();
            host.finish_pull(attempt, request);
            assert_unsettled(tick(&mut host, pass), attempt, request, TimeDelta::zero());
        }
        assert_eq!(
            tick(&mut host, ServedSettle::default()),
            Tick::Settled { attempt }
        );
        assert_eq!(store.saved.unwrap().pending_request_id(), None);
    }
}

/// Review 55494083 F1: a host that restarts before a robot writes its
/// exit leaves one whose end nobody can ever tell. Once the station's
/// receipt says the pull claimed nothing, that robot has nothing left to
/// do, so the next pull goes at the recheck. A receipt that says it
/// claimed holds the pool until the claim is accounted.
#[test]
fn a_restarted_host_holds_no_pull_that_claimed_nothing() {
    for which in [0, 1] {
        let row = row(Cli::Codex, Switch::On);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut host = Host::new(&row);
        let Tick::Started { request, .. } =
            runner(&row).tick(&mut seen, &mut store, &mut door, &mut host)
        else {
            panic!("a free slot starts a robot");
        };
        host.restart(1);
        let mut runner = runner(&row);

        // A claim no run accounts for: the robot may be working on it.
        let (claim, _) = claimed(request, &row.agent);
        door.answer = Some((claim, None));
        assert_unsettled(
            runner.tick(&mut seen, &mut store, &mut door, &mut host),
            1,
            request,
            TimeDelta::zero(),
        );

        door.answer = Some((unclaimed(request, &row.agent, now())[which].clone(), None));
        assert_eq!(
            runner.tick(&mut seen, &mut store, &mut door, &mut host),
            Tick::Settled { attempt: 1 }
        );
        seen.at = now() + TimeDelta::minutes(5);
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        assert!(
            matches!(tick, Tick::Started { attempt: 2, .. }),
            "{which}: {tick:?}"
        );
    }
}

/// A pull never sent because its host restarted (item 6175feff): the
/// station holds nothing under its request, and nothing will ever say its
/// robot ended. It is sent again under the SAME request and settles on
/// the receipt that gets. The absence settles nothing by itself: until a
/// receipt reads, the journal stands exactly as it was reserved, because
/// the first send may still commit.
#[test]
fn a_pull_whose_host_restarted_is_sent_again_and_ends_only_on_a_receipt() {
    for which in ["claimed", "empty", "refused"] {
        let row = row(Cli::Codex, Switch::On);
        let mut seen = Seen::free(&row, 0, 6);
        let mut store = Store::default();
        let mut door = Door::default();
        let mut host = Host::new(&row);
        let Tick::Started { request, .. } =
            runner(&row).tick(&mut seen, &mut store, &mut door, &mut host)
        else {
            panic!("a free slot starts a robot");
        };
        host.restart(1);
        let mut runner = runner(&row);
        // However long ago, an unread door is no absence.
        seen.at = now() + TimeDelta::days(30);
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        assert_unsettled(tick, 1, request, TimeDelta::days(30));

        door.none_selected = true;
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        let resent = Tick::Resent {
            attempt: 1,
            request,
        };
        assert_eq!(tick, resent, "{which}");
        let saved = store.saved.clone();
        assert_eq!(saved.as_ref().unwrap().pending_request_id(), Some(request));
        assert_eq!(saved.as_ref().unwrap().reserved_at(), Some(now()));
        // Its second robot runs, so it is not sent a third time.
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        assert_unsettled(tick, 1, request, TimeDelta::days(30));
        assert_eq!(store.saved, saved, "{which}: the reservation stands");

        let [empty, refused] = unclaimed(request, &row.agent, now());
        door.answer = Some(match which {
            "claimed" => claimed(request, &row.agent),
            "empty" => (empty, None),
            _ => (refused, None),
        });
        let tick = runner.tick(&mut seen, &mut store, &mut door, &mut host);
        assert_eq!(tick, Tick::Settled { attempt: 1 }, "{which}");
    }
}

/// A robot recorded under another boot whose lock is still held has
/// something alive. Its pull is not sent again beside it, and once its
/// receipt says it claimed nothing, the next pull still waits for it
/// (review 439bfb58 A2).
#[test]
fn a_robot_something_still_holds_the_lock_of_is_waited_for() {
    let row = row(Cli::Codex, Switch::On);
    let mut seen = Seen::free(&row, 0, 6);
    let mut store = Store::default();
    let mut door = Door::default();
    let mut host = Host::new(&row);
    let Tick::Started { request, .. } =
        runner(&row).tick(&mut seen, &mut store, &mut door, &mut host)
    else {
        panic!("a free slot starts a robot");
    };
    host.elsewhere(1);
    let mut runner = runner(&row);
    door.none_selected = true;
    assert_unsettled(
        runner.tick(&mut seen, &mut store, &mut door, &mut host),
        1,
        request,
        TimeDelta::zero(),
    );

    let [empty, _] = unclaimed(request, &row.agent, now());
    door.answer = Some((empty, None));
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut host),
        Tick::Settled { attempt: 1 }
    );
    seen.at = now() + TimeDelta::minutes(5);
    assert_eq!(
        runner.tick(&mut seen, &mut store, &mut door, &mut host),
        Tick::StillRunning {
            attempt: 1,
            overdue: TimeDelta::zero()
        }
    );
}

/// Where a runner dies: at its `nth` journal write, having written or not.
#[derive(Clone, Copy, Debug)]
struct Crash {
    write: usize,
    written: bool,
}

/// The real store, whose process dies at one write. Either way the runner
/// learns nothing of the write, as a killed one would not.
struct Dying {
    store: FileJournalStore,
    crash: Option<Crash>,
    writes: usize,
}

impl JournalStore for Dying {
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError> {
        self.store.load()
    }
    fn uncounted_reservations(&mut self) -> Option<usize> {
        self.store.uncounted_reservations()
    }
    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError> {
        self.writes += 1;
        match self.crash {
            Some(crash) if crash.write == self.writes => {
                if crash.written {
                    assert_eq!(self.store.compare_and_set(expected, next), Ok(true));
                }
                Err(StoreError("fixture: the runner died here".into()))
            }
            _ => self.store.compare_and_set(expected, next),
        }
    }
}

/// EVERY STATE'S EXIT, WITH THE RUNNER KILLED BEFORE AND AFTER EACH WRITE
/// (item 6175feff). One cycle writes the journal three times: the
/// reservation, its settlement, the next reservation. At each of the six
/// points a fresh runner takes over the same record, and on every tick:
/// the pull's reservation stands in the record the other pool counts until
/// the station's own receipt settles it; a pull that claimed nothing
/// starts no second robot while its first may still run; and one that
/// claimed starts none until the claim is accounted.
#[test]
fn no_exit_frees_a_slot_whose_robot_may_run_wherever_the_runner_dies() {
    const INSTANCE: &str = "http://jobs.example.invalid";
    let row = row(Cli::Codex, Switch::On);
    let other = RunnerRow {
        pool: "fixture-pool-b".into(),
        account: "fixture-b@example.invalid".into(),
        agent: "fixture-agent-b".into(),
        home: "/fixture/home/b".into(),
        ..row.clone()
    };
    let crashes = (1..=3)
        .flat_map(|write| [false, true].map(|written| Some(Crash { write, written })))
        .chain([None]);
    for crash in crashes {
        for ending in ["claimed", "empty", "refused"] {
            let case = format!("{ending}, {crash:?}");
            let dir = tempfile::tempdir().unwrap();
            FileJournalStore::create(dir.path(), INSTANCE).unwrap();
            let opened =
                |row: &RunnerRow| FileJournalStore::new(dir.path(), INSTANCE, row.identity());
            let journal = || opened(&row).load().unwrap();
            let mut store = Dying {
                store: opened(&row),
                crash,
                writes: 0,
            };
            let mut seen = Seen::free(&row, 0, 6);
            let mut live = runner(&row);
            let mut door = Door::default();
            let mut launcher = Launcher::default();
            let mut settled = false;
            let mut died = false;
            let mut second = None;

            for minute in 0..40 {
                seen.at = now() + TimeDelta::minutes(minute);
                let before = journal();
                let request = before.as_ref().and_then(|j| j.pending_request_id());
                // The station has a pull only if a robot was started to
                // send it, and its receipt reads from minute 10.
                let sent = request
                    .filter(|request| launcher.started.iter().any(|r| r.request == *request));
                door.none_selected = sent.is_none();
                door.answer = sent.filter(|_| minute >= 10).map(|request| {
                    let [empty, refused] = unclaimed(request, &row.agent, now());
                    match ending {
                        "claimed" => claimed(request, &row.agent),
                        "empty" => (empty, None),
                        _ => (refused, None),
                    }
                });
                // The first robot ends only at minute 30, well after its
                // receipt and the station's recheck.
                if minute == 30 {
                    launcher.running.clear();
                }
                let tick = live.tick(&mut seen, &mut store, &mut door, &mut launcher);
                if matches!(tick, Tick::StoreUnread(_)) {
                    died = true;
                    store = Dying {
                        store: opened(&row),
                        crash: None,
                        writes: 0,
                    };
                    live = runner(&row);
                }

                let after = journal();
                let attempts: BTreeSet<u64> = launcher.started.iter().map(|r| r.attempt).collect();
                if let (Some(was), Some(is)) = (&before, &after)
                    && was.is_pending()
                    && !is.is_pending()
                {
                    assert!(minute >= 10, "{case}: settled with no receipt");
                    settled = true;
                }
                if after.as_ref().is_some_and(|j| j.attempt() == 1) && !settled {
                    let mut neighbour = opened(&other);
                    neighbour.load().unwrap();
                    assert_eq!(
                        neighbour.uncounted_reservations(),
                        Some(1),
                        "{case}: the reservation left the record at minute {minute}"
                    );
                }
                if attempts.contains(&2) {
                    assert!(settled, "{case}: a second robot before the receipt");
                    assert!(
                        ending == "claimed" || minute >= 30,
                        "{case}: a second robot beside the first at minute {minute}"
                    );
                    second = Some(minute);
                    break;
                }
            }
            assert!(second.is_some(), "{case}: the pool never pulled again");
            assert_eq!(died, crash.is_some(), "{case}: the crash did not happen");
            let first: Vec<_> = launcher.started.iter().filter(|r| r.attempt == 1).collect();
            assert_eq!(first.len(), 1, "{case}: one robot for one request");
        }
    }
}
