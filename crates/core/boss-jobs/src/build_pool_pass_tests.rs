//! Passes over a fixture record that answers as the doors do: a robot the
//! runner starts takes a claim there, and the next pass reads it back.

use std::cell::Cell;

use serde_json::json;

use super::*;
use crate::build_pool_draw::tests::{ledger, served};
use crate::build_pool_plan::Hold;
use crate::build_pool_runner::{RUNNERS_FILE, RobotCommand, RobotExit, StoreError};
use crate::build_pool_supervisor::PullJournal;

const ROW: &str = "robots:sol codex@algedonic.dev agent-codex codex /fixture/.codex";
const NOW: &str = "2026-12-11T15:00:00Z";

fn id(n: usize) -> Uuid {
    Uuid::from_u128(n as u128)
}
/// The packet, step, run and building step of the robot started `n`th.
fn packet(n: usize) -> Uuid {
    id(1000 + n)
}
fn step(n: usize) -> Uuid {
    id(2000 + n)
}
fn run(n: usize) -> Uuid {
    id(3000 + n)
}
fn building(n: usize) -> Uuid {
    id(4000 + n)
}

/// The record: what the station reserves, the feed's limit, and one claim
/// for each request a robot was started under.
struct Record {
    reserved: usize,
    limit: i32,
    requests: RefCell<Vec<Uuid>>,
    /// A path that cannot be asked.
    dark: RefCell<Option<&'static str>>,
    sessions: Value,
    asked: RefCell<Vec<String>>,
}

impl Record {
    fn new(reserved: usize, limit: i32) -> Self {
        Self {
            reserved,
            limit,
            requests: RefCell::default(),
            dark: RefCell::default(),
            sessions: json!({"total": 1, "data": [{"id": id(7), "metadata": {
                "actor": "agent-codex",
                "factory_turn": {"phase": "end", "outcome": "clean"}}}]}),
            asked: RefCell::default(),
        }
    }

    fn original(&self, n: usize) -> Value {
        json!({"version": 2, "event_id": id(9), "request_id": self.requests.borrow()[n],
            "actor": "agent-codex", "station": {"name": "build"},
            "selected": {"job_id": packet(n), "step_id": step(n)},
            "claimed_step": {"id": step(n), "job_id": packet(n), "status": "active",
                "assignee_id": "agent-codex"},
            "selected_at": NOW})
    }

    fn run(&self, n: usize) -> Value {
        let original = self.original(n);
        json!({"id": run(n), "kind": "agent-run", "status": "open", "opened_at": NOW,
            "metadata": {"packet": packet(n), "agent": "codex@algedonic.dev",
                "claim_receipt": original["claimed_step"],
                "selected_by": {"next": {"receipt_json": original.to_string()}}},
            "steps": [{"id": building(n), "spec_slug": "building", "status": "active"}]})
    }

    fn body(&self, path: &str) -> Option<Value> {
        let started = self.requests.borrow().len();
        if let Some(request) = path.strip_prefix("/api/stations/claims/") {
            let n = (0..started).find(|n| self.requests.borrow()[*n].to_string() == request)?;
            return Some(self.original(n));
        }
        for n in 0..started {
            if path == format!("/api/jobs/{}", packet(n)) {
                return Some(json!({"id": packet(n), "steps": [
                    {"id": step(n), "status": "active", "metadata": {"agent_run": run(n)}}]}));
            }
            if path == format!("/api/jobs/{}", run(n)) {
                return Some(self.run(n));
            }
        }
        match path {
            "/api/agents" => Some(json!({"total": 1, "data": [{"id": "agent-codex",
                "aliases": ["codex@algedonic.dev"], "model_class": "sol"}]})),
            "/api/claims/capacity" => {
                let mut read = ledger(&[served("robots:sol", "8", &started.to_string(), &[])]);
                read["total_claims"] = json!(started);
                read["claims"] = (0..started)
                    .map(|n| {
                        json!({"run": run(n), "claim": {"job_id": run(n), "step_id": building(n),
                            "allocations": [{"pool": "robots:sol", "amount": "1"}]}})
                    })
                    .collect();
                Some(read)
            }
            "/api/stations" => Some(json!({"total": 1, "data": [{"name": "build",
                "status": "active", "empty_recheck_minutes": 5,
                "allocation": {"robots:sol": self.reserved.to_string()}}]})),
            "/api/stations/load" => {
                let runs: Vec<Value> = (0..started)
                    .map(|n| json!({"run": run(n), "station": "build"}))
                    .collect();
                Some(json!({"data": [{"station": "gates", "feed": {
                    "limit": self.limit, "count": started,
                    "room": usize::try_from(self.limit).unwrap().saturating_sub(started),
                    "may_start": crate::station_feed::may_start(started, self.limit),
                    "fed_by": ["build"], "runs": runs, "depth": 0,
                    "depth_read": "fixture", "unread": [], "read_at": NOW}}]}))
            }
            path if path.starts_with("/api/jobs?kind=work-session&") => Some(self.sessions.clone()),
            _ => None,
        }
    }
}

impl Doors for Record {
    fn get(&self, path: &str) -> Result<Served, String> {
        self.asked.borrow_mut().push(path.into());
        if *self.dark.borrow() == Some(path) {
            return Err("fixture door is dark".into());
        }
        let body = self.body(path).ok_or(format!("no fixture for {path}"))?;
        Ok(Served {
            status: 200,
            body: body.to_string(),
        })
    }
    fn now(&self) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(NOW).unwrap().to_utc()
    }
}

#[derive(Default)]
struct Store(Option<PullJournal>);

impl JournalStore for Store {
    fn load(&mut self) -> Result<Option<PullJournal>, StoreError> {
        Ok(self.0.clone())
    }
    fn uncounted_reservations(&mut self) -> Option<usize> {
        Some(usize::from(
            self.0.as_ref().is_some_and(PullJournal::is_pending),
        ))
    }
    fn compare_and_set(
        &mut self,
        expected: Option<&PullJournal>,
        next: &PullJournal,
    ) -> Result<bool, StoreError> {
        if expected != self.0.as_ref() {
            return Ok(false);
        }
        self.0 = Some(next.clone());
        Ok(true)
    }
}

/// Starts nothing: the request goes on the record, as the robot's pull
/// would have put it there.
struct Robots<'r>(&'r Record);

impl Launch for Robots<'_> {
    fn launch(&mut self, robot: &RobotCommand) -> Result<(), String> {
        self.0.requests.borrow_mut().push(robot.request);
        Ok(())
    }
    fn exited(&mut self) -> Vec<RobotExit> {
        Vec::new()
    }
    fn running(&mut self, _: u64) -> bool {
        true
    }
    fn seen_running(&mut self, _: u64) -> Result<bool, String> {
        Ok(true)
    }
    fn holds_starts(&mut self) -> Result<bool, String> {
        Ok(!self.0.requests.borrow().is_empty())
    }
}

fn checkout(row: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join(RUNNERS_FILE).parent().unwrap()).unwrap();
    write(root.path(), row);
    boss_testing::git::land_on_main(root.path());
    root
}

fn write(root: &Path, row: &str) {
    std::fs::write(root.join(RUNNERS_FILE), row).unwrap();
}

fn pause() -> Pause {
    Pause::new(Duration::from_secs(60), Duration::from_secs(300)).unwrap()
}

/// The first `passes` passes over `record`, each with the wait after it.
/// `between` runs after each pass and before the next.
fn driven(
    root: &Path,
    record: &Record,
    passes: usize,
    between: impl Fn(usize),
) -> (Vec<(Pass, u64)>, Stopped) {
    let mut runner = Runner::from_checkout_of(root, root, "robots:sol").unwrap();
    let mut seen = Vec::new();
    let stopped = drive(
        root,
        &mut runner,
        record,
        &mut Store::default(),
        &mut Robots(record),
        pause(),
        |pass, wait| {
            seen.push((pass.clone(), wait.as_secs()));
            between(seen.len());
            if seen.len() == passes {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    );
    (seen, stopped)
}

#[test]
fn a_pool_fills_to_its_reserved_share_and_no_further() {
    let root = checkout(&format!("{ROW} on\n"));
    let record = Record::new(2, 6);
    let (seen, stopped) = driven(root.path(), &record, 6, |_| {});
    assert_eq!(stopped, Stopped::Asked);
    let ticks: Vec<&Tick> = seen.iter().map(|(pass, _)| &pass.tick).collect();
    assert!(
        matches!(
            ticks[..],
            [
                Tick::Started { attempt: 1, .. },
                Tick::Settled { attempt: 1 },
                Tick::Started { attempt: 2, .. },
                Tick::Settled { attempt: 2 },
                Tick::Held(Hold::AccountFull),
                Tick::Held(Hold::AccountFull),
            ]
        ),
        "{seen:?}"
    );
    assert_eq!(record.requests.borrow().len(), 2);
    assert!(
        seen.iter()
            .all(|(pass, wait)| pass.unread.is_empty() && *wait == 60)
    );
}

#[test]
fn a_pool_fills_to_the_feeds_room_and_no_further() {
    let root = checkout(&format!("{ROW} on\n"));
    let record = Record::new(5, 1);
    let (seen, _) = driven(root.path(), &record, 3, |_| {});
    assert_eq!(seen[2].0.tick, Tick::Held(Hold::FeedFull), "{seen:?}");
    assert_eq!(record.requests.borrow().len(), 1);
}

/// A ledger read before the run it accounts for says nothing of that
/// run's end, and no answer of one pass serves another.
#[test]
fn a_settling_pass_reads_the_ledger_after_the_run_and_reads_it_anew() {
    let root = checkout(&format!("{ROW} on\n"));
    let record = Record::new(2, 6);
    let began = Cell::new(0);
    let (seen, _) = driven(root.path(), &record, 2, |passes| {
        if passes == 1 {
            began.set(record.asked.borrow().len());
        }
    });
    assert_eq!(seen[1].0.tick, Tick::Settled { attempt: 1 }, "{seen:?}");
    let asked = record.asked.borrow();
    let second = &asked[began.get()..];
    let at = |path: &str| {
        second
            .iter()
            .position(|asked| asked == path)
            .unwrap_or_else(|| panic!("{path} was not asked: {second:?}"))
    };
    let run = at(&format!("/api/jobs/{}", run(0)));
    assert!(run < at("/api/claims/capacity"), "{second:?}");
    assert!(run < at("/api/stations/load"), "{second:?}");
}

#[test]
fn a_read_that_fails_starts_nothing_names_itself_and_lengthens_the_wait() {
    let root = checkout(&format!("{ROW} on\n"));
    for path in [
        "/api/claims/capacity",
        "/api/agents",
        "/api/stations",
        "/api/stations/load",
        "/api/jobs?kind=work-session&status=open&limit=100&offset=0",
    ] {
        let record = Record::new(2, 6);
        *record.dark.borrow_mut() = Some(path);
        let (seen, _) = driven(root.path(), &record, 5, |passes| {
            if passes == 4 {
                *record.dark.borrow_mut() = None;
            }
        });
        let waits: Vec<u64> = seen.iter().map(|(_, wait)| *wait).collect();
        assert_eq!(waits, [120, 240, 300, 300, 60], "{path}: {seen:?}");
        assert!(
            seen[0].0.unread.iter().any(|why| why.contains(path)),
            "{path}: {seen:?}"
        );
        // The fifth pass reads again, and only it starts a robot.
        assert_eq!(record.requests.borrow().len(), 1, "{path}");
    }
}

#[test]
fn a_row_switched_off_or_changed_stops_a_runner_that_is_going() {
    let off = Stopped::NotOn(NotOn::SwitchedOff {
        pool: "robots:sol".into(),
    });
    for (row, why) in [
        (format!("{ROW} off\n"), off),
        (format!("{ROW}-other on\n"), Stopped::RowChanged),
    ] {
        let root = checkout(&format!("{ROW} on\n"));
        let record = Record::new(5, 6);
        let (seen, stopped) = driven(root.path(), &record, 4, |_| {
            write(root.path(), &row);
            boss_testing::git::land_on_main(root.path());
        });
        assert_eq!(stopped, why);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(record.requests.borrow().len(), 1);
    }
}

/// The session left out may be the one that rests the account.
#[test]
fn a_session_list_that_is_not_all_of_them_is_an_unread_pool() {
    let root = checkout(&format!("{ROW} on\n"));
    let mut record = Record::new(2, 6);
    record.sessions["total"] = json!(2);
    let (seen, _) = driven(root.path(), &record, 1, |_| {});
    assert_eq!(seen[0].0.tick, Tick::Held(Hold::AccountUnread), "{seen:?}");
    assert!(record.requests.borrow().is_empty());
}

/// The account's git settings can send an address elsewhere. The test runs
/// itself again under such a setting, since it is read from the environment,
/// so it is here and not in a test program that other files share.
#[test]
fn a_forge_address_sent_elsewhere_is_refused() {
    const FORGE: &str = "FIXTURE_REWRITTEN_FORGE";
    if let Some(forge) = std::env::var_os(FORGE) {
        let forge = std::path::PathBuf::from(forge);
        let made = Runner::from_checkout_of(&forge, &forge, "robots:sol");
        let Err(crate::build_pool_runner::NotOn::Unread { error }) = made else {
            panic!("a rewritten address made a runner");
        };
        assert!(error.contains("elsewhere"), "{error}");
        return;
    }
    let forge = checkout(&format!("{ROW} on\n"));
    let other = checkout(&format!("{ROW} on\n"));
    let test = std::thread::current().name().unwrap().to_string();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test])
        .env(FORGE, forge.path())
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", other.path().display()),
        )
        .env("GIT_CONFIG_VALUE_0", forge.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
}
