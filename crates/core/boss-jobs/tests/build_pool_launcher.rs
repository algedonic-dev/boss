//! The pool launcher (item 79a3f319, part of 2ae53ee2) over real
//! processes: every robot here is a short shell script this file writes.
//! No case names an agent CLI or the `boss` CLI, and the only processes
//! stopped are ones the case itself started.

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use boss_jobs::build_pool_launcher::{
    Deadline, Ending, MAX_DEADLINE_SECONDS, Process, Robot, RobotLauncher, RobotState,
};
use boss_jobs::build_pool_limit::{Recorded, Step, record};
use boss_jobs::build_pool_plan::PoolIdentity;
use boss_jobs::build_pool_runner::{AccountLimit, Launch, RUNNERS_FILE, RobotCommand, Runner};
use boss_jobs::operating_rules::{
    MAX_TURN_BYTES, compiled_seat_limit_wordings, resolve_seat_limit_wordings,
};
use boss_jobs::rule_lineage::RuntimeRuleReadError;
use uuid::Uuid;

const OWNER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-a@example.invalid",
    agent: "fixture-agent-a",
    pool: "fixture-pool-a",
};
const REQUEST: Uuid = Uuid::from_u128(7);

/// A one-second deadline's ending, with the turn's output read.
const TIMED_OUT: Ending = Ending::TimedOut {
    seconds: 1,
    limit_unread: None,
};

/// A turn that says it started, then runs until the case lets it end, or
/// until the case is over and its directory is gone.
const HELD: &str =
    "echo started >>starts; until [ -e release ] || [ ! -e ledger ]; do sleep 0.02; done";

/// A checkout with a switched-on runner file, and a started ledger.
struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let rows = root.path().join(RUNNERS_FILE);
        std::fs::create_dir_all(rows.parent().unwrap()).unwrap();
        let PoolIdentity {
            account,
            agent,
            pool,
        } = OWNER;
        std::fs::write(
            rows,
            format!("{pool} {account} {agent} claude /fixture/home on\n"),
        )
        .unwrap();
        std::fs::create_dir(root.path().join("ledger")).unwrap();
        let fixture = Self { root };
        RobotLauncher::create(&fixture.ledger(), OWNER).unwrap();
        fixture
    }

    fn ledger(&self) -> PathBuf {
        self.root.path().join("ledger")
    }

    fn runner(&self) -> Runner {
        Runner::from_checkout(self.root.path(), OWNER.pool).unwrap()
    }

    /// A launcher as a runner that has just started opens it.
    fn open(&self) -> Result<RobotLauncher, String> {
        self.open_with(deadline(60, 60))
    }

    fn open_with(&self, deadline: Deadline) -> Result<RobotLauncher, String> {
        let rule = compiled_seat_limit_wordings();
        let wordings =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &rule)
                .unwrap()
                .value;
        RobotLauncher::open(
            &self.ledger(),
            &self.runner(),
            self.root.path(),
            wordings,
            deadline,
        )
    }

    /// The runner's robot for `attempt`, its two commands replaced.
    fn robot(&self, attempt: u64, pull: &str, turn: &str) -> RobotCommand {
        self.robot_for(attempt, REQUEST, pull, turn)
    }

    fn robot_for(&self, attempt: u64, request: Uuid, pull: &str, turn: &str) -> RobotCommand {
        let script = |text: &str| vec!["sh".to_string(), "-c".into(), text.into()];
        RobotCommand {
            pull: script(pull),
            run: script(turn),
            ..self.runner().robot(attempt, request)
        }
    }

    fn starts(&self) -> usize {
        std::fs::read_to_string(self.root.path().join("starts"))
            .map_or(0, |starts| starts.lines().count())
    }

    fn release(&self) {
        std::fs::write(self.root.path().join("release"), "").unwrap();
    }

    fn process_record(&self) -> PathBuf {
        self.ledger().join("robots/1-1/process.json")
    }

    /// Rewrite one field of the only robot's process record.
    fn rewrite(&self, field: &str, value: serde_json::Value) {
        let path = self.process_record();
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record[field] = value;
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    }
}

fn deadline(seconds: u64, grace: u64) -> Deadline {
    Deadline {
        seconds: NonZeroU64::new(seconds).unwrap(),
        grace,
    }
}

/// A JSON file the launcher wrote, as written.
fn json(path: PathBuf) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn wait_for(what: &str, mut seen: impl FnMut() -> bool) {
    let began = Instant::now();
    while !seen() {
        assert!(began.elapsed() < Duration::from_secs(60), "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Survey until `attempt`'s robot has ended.
fn ending(launcher: &mut RobotLauncher, attempt: u64) -> Ending {
    let mut ended = None;
    wait_for("the robot ended", || {
        ended = launcher
            .survey()
            .unwrap()
            .into_iter()
            .find(|robot| robot.attempt == attempt)
            .and_then(|robot| match robot.state {
                RobotState::Ended { ending, .. } => Some(ending),
                _ => None,
            });
        ended.is_some()
    });
    ended.unwrap()
}

/// The ending of attempt 1's start `start`, once it has one.
fn ending_of_start(launcher: &mut RobotLauncher, start: u32) -> Ending {
    let ended = ending(launcher, 1);
    assert_eq!(launcher.known_ended(1, REQUEST), Some(start));
    ended
}

fn only(launcher: &mut RobotLauncher) -> Robot {
    let robots = launcher.survey().unwrap();
    let [robot] = &robots[..] else {
        panic!("one robot, not {robots:?}");
    };
    robot.clone()
}

fn running(launcher: &mut RobotLauncher) -> Process {
    match only(launcher).state {
        RobotState::Running(process) => process,
        other => panic!("running, not {other:?}"),
    }
}

/// Put the limit `attempt` ended on where the record serves it, as the
/// caller must: make the write it owes, then read it back.
fn put_on_record(fixture: &Fixture, launcher: &mut RobotLauncher, attempt: u64) -> Recorded {
    let robots = launcher.survey().unwrap();
    let robot = robots.iter().find(|r| r.attempt == attempt).unwrap();
    let runner = fixture.runner();
    let mut sessions = [serde_json::json!({"id": "fixture-session",
        "metadata": {"actor": OWNER.agent, "factory_turn": {"phase": "start"}}})];
    let Step::Write { command, .. } = record(runner.row(), robot, &sessions).unwrap() else {
        panic!("recorded before anything was written");
    };
    for (key, value) in command.patch {
        sessions[0]["metadata"][key] = value;
    }
    match record(runner.row(), robot, &sessions).unwrap() {
        Step::Recorded(recorded) => recorded,
        Step::Write { .. } => panic!("the write is not read back"),
    }
}

fn unknown(launcher: &mut RobotLauncher) -> String {
    match only(launcher).state {
        RobotState::Unknown { why } => why,
        other => panic!("unknown, not {other:?}"),
    }
}

fn alive(launcher: &mut RobotLauncher) -> String {
    match only(launcher).state {
        RobotState::Alive { why } => why,
        other => panic!("alive, not {other:?}"),
    }
}

/// Whether the leader of a case's robot has exited, reaped or not.
fn leader_gone(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| stat.contains(") Z "))
}

/// KILL the process (or, negated, the group) a case's own robot leads.
fn kill(target: String) {
    let killed = Command::new("bash")
        .args(["-c", "kill -KILL -- \"$1\"", "kill", &target])
        .status()
        .unwrap();
    assert!(killed.success());
}

#[test]
fn a_start_records_the_process_that_holds_the_reservation() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    let turn = format!("cat >brief-seen; env >environment; {HELD}");
    launcher
        .launch(&fixture.robot(1, "printf 'the brief'", &turn))
        .unwrap();

    let robot = only(&mut launcher);
    assert_eq!(
        (robot.attempt, robot.start, robot.request),
        (1, 1, Some(REQUEST))
    );
    let process = running(&mut launcher);
    let recorded: Process =
        serde_json::from_slice(&std::fs::read(fixture.process_record()).unwrap()).unwrap();
    assert_eq!(recorded, process);
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", process.pid)).unwrap();
    let (_, rest) = stat.rsplit_once(')').unwrap();
    let start_ticks = rest.split_whitespace().nth(19).unwrap();
    assert_eq!(start_ticks, process.start_ticks.to_string());
    assert!(launcher.running(1));
    assert_eq!(launcher.known_ended(1, REQUEST), None);
    assert!(!launcher.running(2), "no robot was started for attempt 2");
    assert!(launcher.exited().is_empty());

    wait_for("the turn started", || fixture.starts() == 1);
    let text = |name: &str| std::fs::read_to_string(fixture.root.path().join(name)).unwrap();
    assert_eq!(text("brief-seen"), "the brief");
    // The test runner's own environment holds CARGO_MANIFEST_DIR.
    assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
    let environment = text("environment");
    assert!(environment.contains("BOSS_ACTOR=fixture-a@example.invalid\n"));
    assert!(!environment.contains("CARGO_MANIFEST_DIR"));
    // The ledger names the robot's variables and never their values.
    let start = text("ledger/robots/1-1/start.json");
    assert!(start.contains("BOSS_ACTOR"));
    assert!(!start.contains(OWNER.account));

    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    assert_eq!(launcher.known_ended(1, REQUEST), Some(1));
    assert_eq!(launcher.known_ended(1, Uuid::from_u128(8)), None);
    assert_eq!(launcher.known_ended(2, REQUEST), None);
    assert_eq!(launcher.exited().len(), 1);
    assert_eq!(fixture.open().unwrap().known_ended(1, REQUEST), Some(1));
}

#[test]
fn an_ended_start_keeps_no_end_evidence_while_a_later_start_runs() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    launcher
        .launch(&fixture.robot(1, "printf brief", "true"))
        .unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    assert_eq!(launcher.known_ended(1, REQUEST), Some(1));

    launcher
        .launch(&fixture.robot(1, "printf brief", HELD))
        .unwrap();
    assert_eq!(only(&mut launcher).start, 2);
    assert_eq!(launcher.known_ended(1, REQUEST), None);
    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    assert_eq!(launcher.known_ended(1, REQUEST), Some(2));
}

#[test]
fn a_normal_exit_a_crash_and_an_account_limit_are_told_apart() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    let weekly = "echo \"You've hit your weekly limit · resets Dec 7, 6am (UTC)\"; exit 1";
    let cases = [
        // A clean turn may talk about limits: that is not one.
        (
            "printf brief",
            "echo the usage limit reached item is built",
            Ending::Finished,
        ),
        ("printf brief", "exit 3", Ending::Crashed { code: Some(3) }),
        (
            "printf brief",
            weekly,
            Ending::Limited {
                code: Some(1),
                resets: vec!["resets Dec 7, 6am (UTC)".into()],
            },
        ),
        // The CLI's own error line is a limit even at exit 0.
        (
            "printf brief",
            "echo 'API Error: usage limit reached'",
            Ending::Limited {
                code: Some(0),
                resets: vec![],
            },
        ),
        ("true", "echo started >>starts", Ending::NoBrief),
        (
            "printf brief; exit 75",
            "echo started >>starts",
            Ending::PullFailed { code: 75 },
        ),
    ];
    for (index, (pull, turn, want)) in cases.into_iter().enumerate() {
        let attempt = index as u64 + 1;
        let request = Uuid::from_u128(100 + u128::from(attempt));
        launcher
            .launch(&fixture.robot_for(attempt, request, pull, turn))
            .unwrap();
        assert_eq!(ending(&mut launcher, attempt), want, "{pull} then {turn}");
        let exits = launcher.exited();
        let [exit] = exits[..] else {
            panic!("one exit, not {exits:?}");
        };
        let limited = matches!(want, Ending::Limited { .. });
        let limit = [AccountLimit::NotNamed, AccountLimit::Reached][usize::from(limited)];
        assert_eq!((exit.attempt, exit.limit), (attempt, limit));
        assert!(launcher.exited().is_empty(), "an exit is handed over once");
        assert!(!launcher.running(attempt));
        assert_eq!(launcher.known_ended(attempt, request), Some(1));
        if limited {
            let recorded = put_on_record(&fixture, &mut launcher, attempt);
            launcher.limit_recorded(&recorded).unwrap();
        }
        assert_eq!(launcher.survey().unwrap(), [], "the ended robot is retired");
        assert_eq!(launcher.known_ended(attempt, request), Some(1));
    }
    assert_eq!(fixture.starts(), 0, "no brief, no turn");
}

/// A turn that exited has ended, however much it printed, so its attempt
/// may start again. An output one byte past the classifier's bound is
/// unread, whatever the turn's status, and both the ending and the runner
/// are told so (item 79a3f319); one exactly at it is read (review 1a5eb039
/// F6).
#[test]
fn an_oversized_turn_that_exited_ends_with_its_limit_unread() {
    for (size, code) in [(MAX_TURN_BYTES + 1, 3), (MAX_TURN_BYTES + 1, 0)] {
        let fixture = Fixture::new();
        let mut launcher = fixture.open().unwrap();
        let turn = format!("truncate -s {size} ledger/robots/1-1/turn.out; exit {code}");
        launcher
            .launch(&fixture.robot(1, "printf brief", &turn))
            .unwrap();
        let began = Instant::now();
        wait_for("the robot ended", || {
            let robot = only(&mut launcher);
            assert!(began.elapsed() < Duration::from_secs(20), "{robot:?}");
            matches!(robot.state, RobotState::Ended { .. })
        });
        let ending = json(fixture.ledger().join("ended/1-1/ending.json"));
        assert_eq!(
            (&ending["ending"], &ending["code"]),
            (&"limit-unread".into(), &code.into())
        );
        let why = ending["why"].as_str().unwrap();
        assert!(why.contains("could not be read"), "{why}");
        let exits = launcher.exited();
        assert_eq!((exits.len(), exits[0].limit), (1, AccountLimit::Unread));
        assert!(!launcher.running(1));
        assert_eq!(launcher.known_ended(1, REQUEST), Some(1));
        launcher
            .launch(&fixture.robot(1, "printf brief", "true"))
            .unwrap();
        assert_eq!(ending_of_start(&mut launcher, 2), Ending::Finished);
    }

    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    let turn = format!("truncate -s {MAX_TURN_BYTES} ledger/robots/1-1/turn.out");
    launcher
        .launch(&fixture.robot(1, "printf brief", &turn))
        .unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
}

#[test]
fn the_configured_robot_bound_survives_reopening_the_launcher() {
    for (pull, turn, kill_leader) in [
        (
            "echo started >>starts; trap '' TERM; while [ -e ledger ]; do sleep 0.02; done",
            "exit 99",
            false,
        ),
        ("printf brief", HELD, false),
        ("printf brief", HELD, true),
    ] {
        let fixture = Fixture::new();
        let mut launcher = fixture.open_with(deadline(2, 1)).unwrap();
        launcher.launch(&fixture.robot(1, pull, turn)).unwrap();
        wait_for("the robot started", || fixture.starts() == 1);
        if kill_leader {
            kill(running(&mut launcher).pid.to_string());
        }
        drop(launcher);

        let mut reopened = fixture.open().unwrap();
        let began = Instant::now();
        let mut exits = Vec::new();
        wait_for("the robot stopped within its configured bound", || {
            assert!(
                began.elapsed() < Duration::from_secs(6),
                "{pull} then {turn}, killed leader: {kill_leader}"
            );
            exits = reopened.exited();
            !exits.is_empty()
        });
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].limit, AccountLimit::NotNamed);
        assert!(!reopened.running(1));
        assert!(reopened.exited().is_empty());
        // A timeout reads apart from any other kill, and the start names
        // the bound it ran under (review 1a5eb039 F4).
        let ended = fixture.ledger().join("ended/1-1");
        let ending = json(ended.join("ending.json"));
        assert_eq!(
            (&ending["ending"], &ending["seconds"]),
            (&"timed-out".into(), &2.into()),
            "{pull} then {turn}, killed leader: {kill_leader}"
        );
        let start = json(ended.join("start.json"));
        assert_eq!(
            start["deadline"],
            serde_json::json!({"seconds": 2, "grace": 1})
        );
    }
}

/// At the deadline the robot is told first, as the factory loop's
/// `timeout --kill-after` tells its CLI, so the CLI may stop the commands
/// it started in sessions of their own (review 1a5eb039 F1).
#[test]
fn a_robot_past_its_deadline_is_told_before_it_is_killed() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(1, 30)).unwrap();
    let turn = format!("trap 'echo term >>signals; exit 7' TERM; {HELD}");
    launcher
        .launch(&fixture.robot(1, "printf brief", &turn))
        .unwrap();
    let began = Instant::now();
    assert_eq!(ending(&mut launcher, 1), TIMED_OUT);
    // Stopped when told, not when the grace ran out.
    assert!(began.elapsed() < Duration::from_secs(20));
    let signals = std::fs::read_to_string(fixture.root.path().join("signals"));
    assert_eq!(signals.ok().as_deref(), Some("term\n"));
}

/// A command that leaves the robot's process group is out of the
/// deadline's reach. Where it kept the robot's lock, its start is not read
/// as ended, so its attempt is not started again beside it (review
/// 1a5eb039 F1).
#[test]
fn a_command_that_left_the_group_holding_the_lock_holds_its_attempt() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(1, 1)).unwrap();
    let robot = fixture.robot(1, "printf brief", &format!("exec setsid sh -c '{HELD}'"));
    launcher.launch(&robot).unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    let timed_out = fixture.ledger().join("robots/1-1/timed-out");
    wait_for("the deadline passed", || timed_out.exists());

    wait_for(
        "only the lock is left of it",
        || matches!(only(&mut launcher).state, RobotState::Alive { why } if why.contains("lock")),
    );
    assert!(launcher.running(1));
    assert_eq!(launcher.seen_running(1), Ok(true));
    assert_eq!(launcher.known_ended(1, REQUEST), None);
    assert!(launcher.exited().is_empty());
    let refused = launcher.launch(&robot).unwrap_err();
    assert!(refused.contains("still alive"), "{refused}");

    fixture.release();
    assert_eq!(ending(&mut launcher, 1), TIMED_OUT);
    assert_eq!(fixture.starts(), 1);
}

/// A turn's exit status does not end its start while a command it left
/// behind holds the robot's lock: the attempt would start again beside
/// that command. What the status says is kept for when the lock is let go
/// (review 4c21d97f A1).
#[test]
fn an_exited_turn_is_alive_while_a_command_it_left_holds_the_lock() {
    for (last, want) in [
        ("exit 0", Ending::Finished),
        ("exit 3", Ending::Crashed { code: Some(3) }),
        (
            "echo 'Claude AI usage limit reached'; exit 1",
            Ending::Limited {
                code: Some(1),
                resets: vec![],
            },
        ),
    ] {
        let fixture = Fixture::new();
        let mut launcher = fixture.open().unwrap();
        let turn =
            format!("setsid sh -c '{HELD}' & until [ -e starts ]; do sleep 0.02; done; {last}");
        let robot = fixture.robot(1, "printf brief", &turn);
        launcher.launch(&robot).unwrap();
        let leader = running(&mut launcher).pid;
        let exit = fixture.ledger().join("robots/1-1/turn.exit");
        wait_for("the turn exited", || {
            std::fs::read_to_string(&exit).is_ok_and(|code| code.ends_with('\n'))
        });
        wait_for("its leader is gone", || leader_gone(leader));

        let why = alive(&mut launcher);
        assert!(why.contains("lock is still held"), "{last}: {why}");
        assert!(launcher.running(1));
        assert_eq!(launcher.seen_running(1), Ok(true));
        assert_eq!(launcher.known_ended(1, REQUEST), None);
        assert!(launcher.exited().is_empty());
        let refused = launcher.launch(&robot).unwrap_err();
        let limited = matches!(want, Ending::Limited { .. });
        let says = ["still alive", "reached its limit"][usize::from(limited)];
        assert!(refused.contains(says), "{last}: {refused}");
        // The limit is the account's already, so it stops every attempt.
        let next = fixture.robot_for(2, Uuid::from_u128(8), "printf brief", "true");
        assert_eq!(launcher.launch(&next).is_err(), limited, "{last}");

        fixture.release();
        assert_eq!(ending(&mut launcher, 1), want);
        assert_eq!(fixture.starts(), 1);
    }
}

/// A turn its deadline stopped has ended, however much it printed, so its
/// attempt may start again. Output past the classifier's bound is unread,
/// and the ending says so: it is not "no limit" (review 4c21d97f A2).
#[test]
fn an_oversized_turn_its_deadline_killed_reads_timed_out() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(2, 1)).unwrap();
    let size = MAX_TURN_BYTES + 1;
    let turn = format!("truncate -s {size} ledger/robots/1-1/turn.out; {HELD}");
    let robot = fixture.robot(1, "printf brief", &turn);
    launcher.launch(&robot).unwrap();
    let began = Instant::now();
    wait_for("the deadline ended the robot", || {
        assert!(began.elapsed() < Duration::from_secs(20));
        !launcher.running(1)
    });
    let ending = json(fixture.ledger().join("ended/1-1/ending.json"));
    assert_eq!(
        (&ending["ending"], &ending["seconds"]),
        (&"timed-out".into(), &2.into())
    );
    let unread = ending["limit_unread"].as_str().unwrap();
    assert!(unread.contains("input bound of 67108864 bytes"), "{unread}");
    assert!(unread.contains("could not be read"), "{unread}");
    assert_eq!(launcher.exited()[0].limit, AccountLimit::Unread);
    assert_eq!(launcher.known_ended(1, REQUEST), Some(1));

    fixture.release();
    launcher
        .launch(&fixture.robot(1, "printf brief", "true"))
        .unwrap();
    wait_for("its attempt ran again", || !launcher.running(1));
    assert_eq!(launcher.known_ended(1, REQUEST), Some(2));
}

/// Killed by anything else after printing as much, it stays unknown: no
/// mark says what ended it.
#[test]
fn an_oversized_turn_killed_before_its_deadline_stays_unknown() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    let size = MAX_TURN_BYTES + 1;
    let turn = format!("truncate -s {size} ledger/robots/1-1/turn.out; {HELD}");
    launcher
        .launch(&fixture.robot(1, "printf brief", &turn))
        .unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    kill(format!("-{}", running(&mut launcher).pid));
    wait_for("nothing of it is left", || {
        !matches!(
            only(&mut launcher).state,
            RobotState::Running(_) | RobotState::Alive { .. }
        )
    });
    let why = unknown(&mut launcher);
    assert!(why.contains("input bound"), "{why}");
    assert!(launcher.running(1));
}

/// No signal to the robot's group that can be ignored ends its watcher:
/// each one here would end or stop a process that does not ignore it
/// (review 4c21d97f A3). KILL, STOP, 32 and 33 cannot be, and are not
/// here (review 4c392ab6 F1).
#[test]
fn a_signal_to_the_group_does_not_disarm_the_deadline() {
    for signal in ["HUP", "INT", "QUIT", "USR1", "PIPE", "ALRM", "TSTP", "64"] {
        let fixture = Fixture::new();
        let mut launcher = fixture.open_with(deadline(2, 1)).unwrap();
        // Sent once the watcher has had time to set its traps. The ledger
        // going ends the turn, should nothing else.
        let turn = format!("trap '' {signal}; sleep 0.5; kill -{signal} 0; {HELD}");
        launcher
            .launch(&fixture.robot(1, "printf brief", &turn))
            .unwrap();
        let began = Instant::now();
        wait_for("the deadline stopped the robot", || {
            assert!(began.elapsed() < Duration::from_secs(10), "{signal}");
            !launcher.running(1)
        });
        // Nor does one bring the deadline forward.
        assert!(began.elapsed() > Duration::from_secs(1), "{signal}");
        let ending = json(fixture.ledger().join("ended/1-1/ending.json"));
        assert_eq!(ending["ending"], "timed-out", "{signal}");
        assert_eq!(fixture.starts(), 1, "{signal}");
    }
}

/// The mark is written before the robot is told: a watcher killed between
/// the two must not leave a deadline reading as a crash (review 4c21d97f
/// A5). The mark's name is a pipe here, so its write waits for a reader.
#[test]
fn the_timed_out_mark_is_written_before_the_signal() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(2, 30)).unwrap();
    let turn = format!(
        "mkfifo ledger/robots/1-1/timed-out; trap 'echo term >>signals; exit' TERM; {HELD}"
    );
    launcher
        .launch(&fixture.robot(1, "printf brief", &turn))
        .unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    let signals = fixture.root.path().join("signals");
    std::thread::sleep(Duration::from_secs(4));
    let early = signals.exists();
    // Opened both ways it never waits, and lets the writer go on.
    let mark = fixture.ledger().join("robots/1-1/timed-out");
    let pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&mark)
        .unwrap();
    wait_for("the robot was told", || signals.exists());
    assert!(!early, "told before the mark was written");
    // A pipe keeps nothing, so put what it was given where it is read.
    drop(pipe);
    std::fs::remove_file(&mark).unwrap();
    std::fs::write(&mark, "2\n").unwrap();
    assert!(matches!(
        ending(&mut launcher, 1),
        Ending::TimedOut { seconds: 2, .. }
    ));
}

/// A limit the turn printed before it was killed is still the account's
/// limit (review 1a5eb039 F2): the factory loop classifies a turn its
/// timeout killed, too.
#[test]
fn a_limit_printed_before_the_deadline_stops_the_pool() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(1, 1)).unwrap();
    let turn = format!("echo 'Claude AI usage limit reached'; trap '' TERM; {HELD}");
    launcher
        .launch(&fixture.robot(1, "printf brief", &turn))
        .unwrap();
    let ended = ending(&mut launcher, 1);
    assert!(
        matches!(ended, Ending::Limited { code: None, .. }),
        "{ended:?}"
    );
    assert_eq!(launcher.exited()[0].limit, AccountLimit::Reached);
    let next = fixture.robot_for(2, Uuid::from_u128(8), "printf brief", "true");
    let refused = launcher.launch(&next).unwrap_err();
    assert!(refused.contains("reached its limit"), "{refused}");
}

/// A turn killed at its account's limit writes no exit status, and while
/// a command it left behind holds its lock it is not ended either. What it
/// printed still stops every attempt of the account, and so does output
/// that cannot be read for a limit; output that names none does not
/// (review 4c392ab6 F3).
#[test]
fn a_killed_turn_held_by_its_lock_stops_the_pool_at_its_limit() {
    let limit = "echo 'Claude AI usage limit reached'";
    let long = format!(
        "truncate -s {} ledger/robots/1-1/turn.out",
        MAX_TURN_BYTES + 1
    );
    let reached = Some("fixture-a@example.invalid reached its limit in attempt 1");
    let unread = Some("is at its limit cannot be told from attempt 1");
    for (said, by_deadline, refusal) in [
        (limit, true, reached),
        (limit, false, reached),
        (&long, true, unread),
        (&long, false, unread),
        ("echo nothing of it", true, None),
    ] {
        let case = format!("{said}, killed by its deadline: {by_deadline}");
        let fixture = Fixture::new();
        let seconds = if by_deadline { 1 } else { 60 };
        let mut launcher = fixture.open_with(deadline(seconds, 1)).unwrap();
        let turn = format!("{said}; exec setsid sh -c '{HELD}'");
        let robot = fixture.robot(1, "printf brief", &turn);
        launcher.launch(&robot).unwrap();
        wait_for("the turn started", || fixture.starts() == 1);
        if !by_deadline {
            kill(format!("-{}", running(&mut launcher).pid));
        }
        wait_for("only the lock is left of it", || {
            matches!(only(&mut launcher).state,
                RobotState::Alive { why } if why.contains("lock is still held"))
        });
        let start = fixture.ledger().join("robots/1-1");
        assert!(!start.join("turn.exit").exists(), "{case}");
        assert_eq!(start.join("timed-out").exists(), by_deadline, "{case}");

        let next = fixture.robot_for(2, Uuid::from_u128(8), "printf brief", "true");
        match (launcher.launch(&next), refusal) {
            (Err(why), Some(says)) => {
                assert!(why.contains(says), "{case}: {why}");
                assert!(why.contains("lock is still held"), "{case}: {why}");
            }
            (Ok(()), None) => assert_eq!(ending(&mut launcher, 2), Ending::Finished, "{case}"),
            (answer, _) => panic!("{case}: {answer:?}"),
        }
        assert!(launcher.launch(&robot).is_err(), "{case}");
        assert!(launcher.running(1), "{case}");

        fixture.release();
        if by_deadline {
            let limited = matches!(ending(&mut launcher, 1), Ending::Limited { code: None, .. });
            assert_eq!(limited, refusal == reached, "{case}");
        }
        assert_eq!(fixture.starts(), 1, "{case}");
    }
}

/// Writing to the watcher's pipe does not disarm it: only every writer
/// closing it ends the watch (review 1a5eb039 F3).
#[test]
fn a_line_to_the_watcher_does_not_disarm_the_deadline() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open_with(deadline(1, 1)).unwrap();
    let turn = "until [ -e release ] || [ ! -e ledger ]; do echo note >&8; sleep 0.05; done";
    launcher
        .launch(&fixture.robot(1, "printf brief", turn))
        .unwrap();
    let began = Instant::now();
    wait_for("the deadline stopped the robot", || {
        assert!(began.elapsed() < Duration::from_secs(10));
        !launcher.running(1)
    });
    let ending = json(fixture.ledger().join("ended/1-1/ending.json"));
    assert_eq!(ending["ending"], "timed-out");
}

/// A bound the watcher's shell cannot hold is no bound (review 1a5eb039
/// F5): bash refuses it and the watcher ends at once, so it is refused
/// here. The largest one it is trusted with still arms it.
#[test]
fn a_bound_the_watcher_cannot_keep_is_refused() {
    let fixture = Fixture::new();
    for (seconds, grace) in [
        (u64::MAX, 1),
        (MAX_DEADLINE_SECONDS + 1, 1),
        (60, MAX_DEADLINE_SECONDS + 1),
    ] {
        let refused = fixture.open_with(deadline(seconds, grace)).unwrap_err();
        assert!(
            refused.contains("no bound"),
            "{seconds}, {grace}: {refused}"
        );
    }

    let mut launcher = fixture
        .open_with(deadline(MAX_DEADLINE_SECONDS, MAX_DEADLINE_SECONDS))
        .unwrap();
    // A watcher that ended at once leaves its pipe with no reader, and the
    // write fails.
    let turn = "sleep 0.5; echo note >&8 && echo armed >armed";
    launcher
        .launch(&fixture.robot(1, "printf brief", turn))
        .unwrap();
    ending(&mut launcher, 1);
    assert!(fixture.root.path().join("armed").exists());
}

#[test]
fn a_quick_success_releases_the_watchers_robot_lock() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    launcher
        .launch(&fixture.robot(1, "printf brief", "true"))
        .unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);

    let lock = std::fs::File::open(fixture.ledger().join("ended/1-1/robot.lock")).unwrap();
    let began = Instant::now();
    wait_for("the watcher released the finished robot's lock", || {
        assert!(began.elapsed() < Duration::from_secs(6));
        lock.try_lock().is_ok()
    });
}

#[test]
fn a_killed_robot_is_a_crash_with_no_exit_status() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    launcher
        .launch(&fixture.robot(1, "printf brief", HELD))
        .unwrap();
    let process = running(&mut launcher);
    kill(format!("-{}", process.pid));
    assert_eq!(ending(&mut launcher, 1), Ending::Crashed { code: None });
    assert_eq!(launcher.exited()[0].limit, AccountLimit::NotNamed);
}

#[test]
fn a_limit_stops_the_pool_until_it_is_recorded_across_a_restart() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    let limit = "echo 'Claude AI usage limit reached'; exit 1";
    launcher
        .launch(&fixture.robot(1, "printf brief", limit))
        .unwrap();
    assert!(matches!(ending(&mut launcher, 1), Ending::Limited { .. }));
    let first = launcher.exited();
    assert_eq!(first[0].limit, AccountLimit::Reached);
    drop(launcher);

    // The runner restarts before it recorded the stop.
    let mut launcher = fixture.open().unwrap();
    let next = fixture.robot_for(2, Uuid::from_u128(8), "printf brief", "true");
    let refused = launcher.launch(&next).unwrap_err();
    assert!(refused.contains("reached its limit"), "{refused}");
    assert_eq!(launcher.exited(), first, "the same limit, at the same time");

    let recorded = put_on_record(&fixture, &mut launcher, 1);
    launcher.limit_recorded(&recorded).unwrap();
    launcher.launch(&next).unwrap();
    assert_eq!(ending(&mut launcher, 2), Ending::Finished);
}

#[test]
fn a_live_robot_is_recognised_after_a_restart_and_never_started_twice() {
    let fixture = Fixture::new();
    let robot = fixture.robot(1, "printf brief", HELD);
    let mut launcher = fixture.open().unwrap();
    launcher.launch(&robot).unwrap();
    let process = running(&mut launcher);
    let refused = launcher.launch(&robot).unwrap_err();
    assert!(refused.contains("still runs"), "{refused}");
    drop(launcher);

    let mut launcher = fixture.open().unwrap();
    assert_eq!(running(&mut launcher), process);
    assert!(launcher.running(1));
    let refused = launcher.launch(&robot).unwrap_err();
    assert!(refused.contains("still runs"), "{refused}");
    // Nor under another attempt: one request is one robot's.
    let again = fixture.robot(2, "printf brief", HELD);
    assert!(launcher.launch(&again).is_err());

    wait_for("the turn started", || fixture.starts() == 1);
    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    assert_eq!(fixture.starts(), 1);

    // An attempt is one request's, after its robot ended too.
    let other = fixture.robot_for(1, Uuid::from_u128(8), "printf brief", HELD);
    let refused = launcher.launch(&other).unwrap_err();
    assert!(refused.contains("another request"), "{refused}");
}

#[test]
fn a_reused_pid_is_not_the_robot() {
    let fixture = Fixture::new();
    let robot = fixture.robot(1, "printf brief", HELD);
    let mut launcher = fixture.open().unwrap();
    launcher.launch(&robot).unwrap();
    let process = running(&mut launcher);
    wait_for("the turn started", || fixture.starts() == 1);
    // The same pid, alive, with another start time: a later process. But
    // the robot's lock is still held, so something of it is alive.
    fixture.rewrite("start_ticks", (process.start_ticks + 1).into());
    let why = alive(&mut launcher);
    assert!(why.contains("lock"), "{why}");
    assert!(launcher.launch(&robot).is_err());

    // Once nothing holds its lock, a later process under its pid says it
    // ended.
    kill(format!("-{}", process.pid));
    let held = std::fs::File::open(fixture.ledger().join("robots/1-1/robot.lock")).unwrap();
    wait_for("the robot let go of its lock", || held.try_lock().is_ok());
    held.unlock().unwrap();
    fixture.rewrite("pid", std::process::id().into());
    assert!(!launcher.running(1));
    assert_eq!(launcher.exited()[0].limit, AccountLimit::NotNamed);

    // So the attempt may start again, beside the first start's evidence.
    launcher.launch(&robot).unwrap();
    assert_eq!(only(&mut launcher).start, 2);
    assert!(fixture.ledger().join("ended/1-1/start.json").exists());
    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
}

#[test]
fn a_process_that_cannot_be_identified_is_never_read_as_stopped() {
    // Where its lock is seen held, something of it is alive.
    let cases: [(&str, serde_json::Value, &str, bool); 3] = [
        (
            "boot_id",
            "00000000-0000-4000-8000-000000000000".into(),
            "another boot",
            true,
        ),
        ("pid_namespace", 1.into(), "another pid namespace", true),
        ("start_ticks", "unreadable".into(), "process.json", false),
    ];
    for (field, value, want, seen) in cases {
        let fixture = Fixture::new();
        let robot = fixture.robot(1, "printf brief", HELD);
        let mut launcher = fixture.open().unwrap();
        launcher.launch(&robot).unwrap();
        fixture.rewrite(field, value);
        let mut launcher = fixture.open().unwrap();
        let why = if seen {
            alive(&mut launcher)
        } else {
            unknown(&mut launcher)
        };
        assert!(why.contains(want), "{why}");
        assert!(launcher.running(1), "{field}: it may still run");
        assert_eq!(launcher.known_ended(1, REQUEST), None, "{field}");
        assert_eq!(launcher.seen_running(1), Ok(seen), "{field}");
        assert!(launcher.exited().is_empty(), "{field}: nothing exited");
        let refused = launcher.launch(&robot).unwrap_err();
        let says = ["cannot be told", "still alive"][usize::from(seen)];
        assert!(refused.contains(says), "{refused}");

        // Its own exit status still settles it, on any boot.
        fixture.release();
        assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    }
}

#[test]
fn what_a_killed_leader_left_running_holds_the_attempt() {
    let fixture = Fixture::new();
    let robot = fixture.robot(1, "printf brief", HELD);
    let mut launcher = fixture.open().unwrap();
    launcher.launch(&robot).unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    kill(running(&mut launcher).pid.to_string());

    wait_for("the leader is gone", || {
        !matches!(only(&mut launcher).state, RobotState::Running(_))
    });
    let why = alive(&mut launcher);
    assert!(why.contains("process group"), "{why}");
    assert!(launcher.running(1));
    assert_eq!(launcher.seen_running(1), Ok(true));
    assert!(launcher.launch(&robot).is_err());

    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Crashed { code: None });
}

/// Start a held robot, end its process group as a deleted pod ends it, and
/// leave the record as the pod that follows on `field`'s other side reads
/// it.
fn taken_with_its_pod(fixture: &Fixture, field: &str, value: serde_json::Value) {
    let mut launcher = fixture.open().unwrap();
    launcher
        .launch(&fixture.robot(1, "printf brief", HELD))
        .unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    kill(format!("-{}", running(&mut launcher).pid));
    fixture.rewrite(field, value);
}

#[test]
fn a_robot_its_old_pod_took_with_it_has_ended() {
    let fixture = Fixture::new();
    taken_with_its_pod(&fixture, "pid_namespace", 1.into());

    let mut launcher = fixture.open().unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::Crashed { code: None });
    let exits = launcher.exited();
    assert_eq!((exits.len(), exits[0].limit), (1, AccountLimit::NotNamed));
    assert!(!launcher.running(1));

    // So its attempt may start again, beside the first start's evidence.
    launcher
        .launch(&fixture.robot(1, "printf brief", HELD))
        .unwrap();
    assert_eq!(only(&mut launcher).start, 2);
    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
}

#[test]
fn a_cli_its_old_pod_left_running_holds_the_attempt() {
    let fixture = Fixture::new();
    let robot = fixture.robot(1, "printf brief", HELD);
    let mut launcher = fixture.open().unwrap();
    launcher.launch(&robot).unwrap();
    wait_for("the turn started", || fixture.starts() == 1);
    let leader = running(&mut launcher);
    kill(leader.pid.to_string());
    wait_for("the leader is gone", || {
        !matches!(only(&mut launcher).state, RobotState::Running(_))
    });
    fixture.rewrite("pid_namespace", 1.into());

    let mut launcher = fixture.open().unwrap();
    let why = alive(&mut launcher);
    assert!(why.contains("another pid namespace"), "{why}");
    assert!(launcher.running(1));
    assert_eq!(launcher.seen_running(1), Ok(true));
    assert!(launcher.launch(&robot).is_err());

    fixture.release();
    assert_eq!(ending(&mut launcher, 1), Ending::Crashed { code: None });
}

/// Nothing here will ever say such a robot ended, so it does not hold its
/// attempt: the same pull may be started again, under its own request and
/// no other, and is numbered past the start it replaces.
#[test]
fn a_robot_of_another_boot_is_lost_once_nothing_holds_its_lock() {
    let fixture = Fixture::new();
    let boot = "00000000-0000-4000-8000-000000000000";
    taken_with_its_pod(&fixture, "boot_id", boot.into());
    let held = std::fs::File::open(fixture.ledger().join("robots/1-1/robot.lock")).unwrap();
    wait_for("the robot let go of its lock", || held.try_lock().is_ok());
    held.unlock().unwrap();

    // Another host's locks do not show here.
    let mut launcher = fixture.open().unwrap();
    let lost = only(&mut launcher);
    let RobotState::Lost { why } = &lost.state else {
        panic!("lost, not {lost:?}");
    };
    assert!(why.contains("another boot"), "{why}");
    assert!(launcher.exited().is_empty(), "nothing says it exited");
    assert_eq!(launcher.known_ended(1, REQUEST), None);
    assert!(!launcher.running(1));
    assert_eq!(launcher.seen_running(1), Ok(false));

    for (attempt, request) in [(1, Uuid::from_u128(8)), (2, REQUEST)] {
        let other = fixture.robot_for(attempt, request, "printf brief", HELD);
        let refused = launcher.launch(&other).unwrap_err();
        assert!(refused.contains("not its own pull"), "{refused}");
    }
    let again = fixture.robot(1, "printf brief", HELD);
    launcher.launch(&again).unwrap();
    let robots = launcher.survey().unwrap();
    let starts: Vec<u32> = robots.iter().map(|robot| robot.start).collect();
    assert_eq!(starts, [1, 2]);
    assert_eq!(robots[0], lost, "the lost start is kept as it was");
    assert!(launcher.running(1), "its second robot runs");
    assert!(launcher.launch(&again).is_err(), "and is not doubled");
    fixture.release();
    wait_for("the second robot ended", || !launcher.running(1));
    assert_eq!(
        launcher.known_ended(1, REQUEST),
        None,
        "the first start is still lost"
    );
}

/// A lost robot's lock that cannot be read says nothing, so its attempt
/// is held.
#[test]
fn a_robot_of_another_boot_with_no_lock_to_read_is_unknown() {
    let fixture = Fixture::new();
    let boot = "00000000-0000-4000-8000-000000000000";
    taken_with_its_pod(&fixture, "boot_id", boot.into());
    std::fs::remove_file(fixture.ledger().join("robots/1-1/robot.lock")).unwrap();
    let mut launcher = fixture.open().unwrap();
    assert!(unknown(&mut launcher).contains("robot.lock"));
    assert!(launcher.running(1));
}

#[test]
fn a_robots_lock_that_cannot_be_read_is_not_a_free_one() {
    let fixture = Fixture::new();
    taken_with_its_pod(&fixture, "pid_namespace", 1.into());
    std::fs::remove_file(fixture.ledger().join("robots/1-1/robot.lock")).unwrap();

    let mut launcher = fixture.open().unwrap();
    let why = unknown(&mut launcher);
    assert!(why.contains("robot.lock"), "{why}");
    assert!(launcher.running(1));
    assert!(launcher.exited().is_empty());
}

#[test]
fn a_start_its_launcher_never_released_ran_nothing() {
    let fixture = Fixture::new();
    let mut launcher = fixture.open().unwrap();
    // What a launcher killed before it recorded the process leaves.
    std::fs::create_dir(fixture.ledger().join("robots/1-1")).unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::NeverReleased);
    assert_eq!(launcher.known_ended(1, REQUEST), None);
    launcher
        .launch(&fixture.robot(1, "printf brief", "true"))
        .unwrap();
    assert_eq!(ending(&mut launcher, 1), Ending::Finished);
    assert_eq!(
        launcher.known_ended(1, REQUEST),
        None,
        "the first start has no request record"
    );
}

#[test]
fn an_unreadable_ledger_never_reads_as_no_robot() {
    let fixture = Fixture::new();
    let robot = fixture.robot(1, "printf brief", "echo started >>starts");
    let mut launcher = fixture.open().unwrap();
    launcher.launch(&fixture.robot(2, "true", "true")).unwrap();
    assert_eq!(ending(&mut launcher, 2), Ending::NoBrief);
    assert_eq!(launcher.known_ended(2, REQUEST), Some(1));

    // Another launcher holds the lock: it may be between a start's
    // record and its process.
    let lock = std::fs::File::open(fixture.ledger().join("ledger.lock")).unwrap();
    lock.try_lock().unwrap();
    assert!(launcher.running(1));
    assert!(launcher.seen_running(1).is_err());
    assert!(launcher.survey().is_err());
    assert_eq!(launcher.known_ended(2, REQUEST), None);
    assert!(launcher.launch(&robot).is_err());
    lock.unlock().unwrap();
    assert!(!launcher.running(1));

    // A name that is not a start may be a robot's.
    let stray = fixture.ledger().join("robots/stray");
    std::fs::create_dir(&stray).unwrap();
    assert!(launcher.running(1));
    assert_eq!(launcher.known_ended(2, REQUEST), None);
    assert!(launcher.launch(&robot).is_err());
    std::fs::remove_dir(&stray).unwrap();

    // The ledger is lost, as with its volume.
    std::fs::rename(fixture.ledger(), fixture.root.path().join("lost")).unwrap();
    assert!(launcher.running(1));
    assert!(launcher.launch(&robot).is_err());
    assert!(fixture.open().is_err());
    assert_eq!(fixture.starts(), 0);
}

#[test]
fn a_ledger_is_started_once_and_is_one_accounts() {
    let fixture = Fixture::new();
    assert!(RobotLauncher::create(&fixture.ledger(), OWNER).is_err());

    let mut launcher = fixture.open().unwrap();
    let mut foreign = fixture.robot(1, "printf brief", "echo started >>starts");
    for (name, value) in &mut foreign.env {
        if name == "BOSS_ACTOR" {
            *value = "fixture-b@example.invalid".into();
        }
    }
    let refused = launcher.launch(&foreign).unwrap_err();
    assert!(refused.contains("does not sign"), "{refused}");
    let mut empty = fixture.robot(1, "printf brief", "true");
    empty.run.clear();
    assert!(launcher.launch(&empty).is_err());

    // Another pool's ledger, put where this one was.
    let other = fixture.root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let owner = PoolIdentity {
        pool: "fixture-pool-b",
        ..OWNER
    };
    RobotLauncher::create(&other, owner).unwrap();
    std::fs::copy(
        other.join("ledger.json"),
        fixture.ledger().join("ledger.json"),
    )
    .unwrap();
    assert!(fixture.open().is_err());
    assert!(launcher.running(1));
    assert_eq!(fixture.starts(), 0);
}
