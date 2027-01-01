//! A runner over a real ledger whose first robot, a shell script, ended
//! on its account's limit.

use std::cell::{Cell, RefCell};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::build_pool_launcher::Deadline;
use crate::build_pool_limit::KEY;
use crate::build_pool_records::{ledger, start};
use crate::build_pool_runner::{Launch, NotOn, RUNNERS_FILE, RobotCommand};
use crate::build_pool_store::FileJournalStore;
use crate::operating_rules::{compiled_seat_limit_wordings, resolve_seat_limit_wordings};
use crate::rule_lineage::RuntimeRuleReadError;

const INSTANCE: &str = "http://jobs.example.invalid";
const ROW: &str = "robots:a fixture-a@example.invalid fixture-agent-a claude /fixture/a";

/// The account's one session, and a door that takes the write after it
/// has refused `refuses` of them.
struct Session {
    metadata: RefCell<Value>,
    refuses: Cell<usize>,
    posts: Cell<usize>,
}

impl Doors for Session {
    fn get(&self, path: &str) -> Result<Served, String> {
        if !path.starts_with("/api/jobs?kind=work-session&") {
            return Err("fixture door is dark".into());
        }
        let session = json!({"id": Uuid::from_u128(7), "metadata": *self.metadata.borrow()});
        Ok(Served {
            status: 200,
            body: json!({"total": 1, "data": [session]}).to_string(),
        })
    }
    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }
}

impl Writes for Session {
    fn post(&self, path: &str, command: &Command) -> Result<Served, String> {
        self.posts.set(self.posts.get() + 1);
        let id = Uuid::from_u128(7);
        assert_eq!(path, format!("/api/jobs/{id}/metadata/conditional"));
        if self.refuses.get() > 0 {
            self.refuses.set(self.refuses.get() - 1);
            return Ok(Served {
                status: 503,
                body: "fixture is rolling".into(),
            });
        }
        self.metadata.borrow_mut()[KEY] = command.patch[KEY].clone();
        Ok(Served {
            status: 200,
            body: "{}".into(),
        })
    }
}

struct Fixture {
    root: tempfile::TempDir,
    session: Session,
}

impl Fixture {
    /// One robot of the row has ended on the limit.
    fn new(refuses: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(RUNNERS_FILE).parent().unwrap()).unwrap();
        let fixture = Self {
            root,
            session: Session {
                metadata: RefCell::new(json!({"actor": "fixture-agent-a",
                    "factory_turn": {"phase": "end", "outcome": "clean"}})),
                refuses: Cell::new(refuses),
                posts: Cell::default(),
            },
        };
        fixture.switch("on");
        boss_testing::git::land_on_main(fixture.root.path());
        let runner = fixture.runner();
        start(&fixture.records(), INSTANCE, &[runner.row().clone()]).unwrap();
        let script = |text: &str| vec!["sh".to_string(), "-c".into(), text.into()];
        let robot = RobotCommand {
            pull: script("echo brief"),
            run: script("echo \"You've hit your weekly limit · resets 6am (UTC)\"; exit 1"),
            ..runner.robot(1, Uuid::from_u128(1))
        };
        let mut launcher = fixture.launcher(&runner);
        launcher.launch(&robot).unwrap();
        let began = Instant::now();
        while launcher.known_ended(1, Uuid::from_u128(1)).is_none() {
            assert!(began.elapsed() < Duration::from_secs(60), "never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        fixture
    }

    fn switch(&self, switch: &str) {
        std::fs::write(
            self.root.path().join(RUNNERS_FILE),
            format!("{ROW} {switch}\n"),
        )
        .unwrap();
    }

    fn records(&self) -> PathBuf {
        self.root.path().join("records")
    }

    fn runner(&self) -> Runner {
        Runner::from_checkout_of(self.root.path(), self.root.path(), "robots:a").unwrap()
    }

    fn launcher(&self, runner: &Runner) -> RobotLauncher {
        let rule = compiled_seat_limit_wordings();
        let wordings =
            resolve_seat_limit_wordings(Err(RuntimeRuleReadError::Unavailable), None, &rule)
                .unwrap()
                .value;
        let deadline = Deadline {
            seconds: NonZeroU64::new(60).unwrap(),
            grace: 1,
        };
        let dir = ledger(&self.records(), &runner.row().pool);
        RobotLauncher::open(&dir, runner, self.root.path(), wordings, deadline).unwrap()
    }

    /// What a runner that has just started says, `most` things at the
    /// most, each with the wait after it. `between` runs after each.
    fn says(&self, most: usize, between: impl Fn(usize)) -> (Vec<(String, u64)>, Stopped) {
        let mut runner = self.runner();
        let mut launcher = self.launcher(&runner);
        let mut store = FileJournalStore::new(&self.records(), INSTANCE, runner.row().identity());
        let pause = Pause::new(Duration::from_secs(60), Duration::from_secs(300)).unwrap();
        let mut said = Vec::new();
        let stopped = run(
            self.root.path(),
            &mut runner,
            &self.session,
            &mut store,
            &mut launcher,
            pause,
            |what, wait| {
                let words = match what {
                    Said::Pass(pass) => format!("{:?}", pass.tick),
                    Said::Limit(recorded) => format!("{recorded:?}"),
                };
                said.push((words, wait.as_secs()));
                between(said.len());
                if said.len() == most {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        (said, stopped)
    }
}

#[test]
fn a_limit_is_on_the_record_before_the_next_pass() {
    let fixture = Fixture::new(2);
    let (said, stopped) = fixture.says(5, |_| {});
    assert_eq!(stopped, Stopped::Asked);
    let waits: Vec<u64> = said.iter().map(|(_, wait)| *wait).collect();
    assert_eq!(waits, [0, 120, 240, 0, 60], "{said:?}");
    assert!(said[0].0.starts_with("Limited"), "{said:?}");
    for (refused, _) in &said[1..3] {
        assert!(refused.contains("fixture is rolling"), "{said:?}");
    }
    assert_eq!(said[3].0, "Ok([1])", "{said:?}");
    // A pass, and one that does not say the limit again.
    assert!(!said[4].0.contains("Limited"), "{said:?}");
    assert_eq!(fixture.session.posts.get(), 3);
    assert_eq!(fixture.session.metadata.borrow()[KEY]["attempt"], 1);
}

/// The ledger holds a limit until it is recorded, and forgets it after.
#[test]
fn a_runner_that_starts_again_records_the_limit_it_left_and_only_once() {
    let fixture = Fixture::new(1);
    let (first, _) = fixture.says(2, |_| {});
    assert!(first[1].0.contains("fixture is rolling"), "{first:?}");
    let (second, _) = fixture.says(2, |_| {});
    assert!(second[0].0.starts_with("Limited"), "{second:?}");
    assert_eq!(second[1].0, "Ok([1])", "{second:?}");
    let (third, _) = fixture.says(1, |_| {});
    assert!(!third[0].0.starts_with("Limited"), "{third:?}");
    assert_eq!(fixture.session.posts.get(), 2);
}

#[test]
fn a_row_switched_off_stops_a_runner_that_is_still_recording_a_limit() {
    let fixture = Fixture::new(usize::MAX);
    let (said, stopped) = fixture.says(9, |said| {
        if said == 2 {
            fixture.switch("off");
        }
    });
    assert_eq!(
        stopped,
        Stopped::NotOn(NotOn::SwitchedOff {
            pool: "robots:a".into()
        })
    );
    assert_eq!(said.len(), 2, "{said:?}");
}

#[test]
fn a_caller_that_stops_at_the_limit_is_not_kept_for_it() {
    let fixture = Fixture::new(0);
    let (said, stopped) = fixture.says(1, |_| {});
    assert_eq!((said.len(), stopped), (1, Stopped::Asked));
    assert_eq!(fixture.session.posts.get(), 0);
}
