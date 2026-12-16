//! The pool launcher (item 79a3f319, part of 2ae53ee2) over real
//! processes: every robot here is a short shell script this file writes.
//! No case names an agent CLI or the `boss` CLI, and the only processes
//! stopped are ones the case itself started.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use boss_jobs::build_pool_launcher::{Ending, Process, Robot, RobotLauncher, RobotState};
use boss_jobs::build_pool_limit::{Recorded, Step, record};
use boss_jobs::build_pool_plan::PoolIdentity;
use boss_jobs::build_pool_runner::{Launch, RUNNERS_FILE, RobotCommand, Runner};
use boss_jobs::operating_rules::{compiled_seat_limit_wordings, resolve_seat_limit_wordings};
use boss_jobs::rule_lineage::RuntimeRuleReadError;
use uuid::Uuid;

const OWNER: PoolIdentity<'static> = PoolIdentity {
    account: "fixture-a@example.invalid",
    agent: "fixture-agent-a",
    pool: "fixture-pool-a",
};
const REQUEST: Uuid = Uuid::from_u128(7);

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
        let rule = compiled_seat_limit_wordings();
        let wordings =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &rule)
                .unwrap()
                .value;
        RobotLauncher::open(&self.ledger(), &self.runner(), self.root.path(), wordings)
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
                code: 1,
                resets: vec!["resets Dec 7, 6am (UTC)".into()],
            },
        ),
        // The CLI's own error line is a limit even at exit 0.
        (
            "printf brief",
            "echo 'API Error: usage limit reached'",
            Ending::Limited {
                code: 0,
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
        assert_eq!((exit.attempt, exit.limited), (attempt, limited));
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
    assert!(!launcher.exited()[0].limited);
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
    assert!(first[0].limited);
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
    // The same pid, alive, with another start time: a later process.
    fixture.rewrite("start_ticks", (process.start_ticks + 1).into());
    assert!(!launcher.running(1));
    assert!(!launcher.exited()[0].limited);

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
    assert_eq!((exits.len(), exits[0].limited), (1, false));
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
