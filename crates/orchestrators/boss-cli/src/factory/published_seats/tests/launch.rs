//! What each seat consumer launches from the first revision's table, against
//! what it launches from the fixture: `factory-loop.sh` runs its turns,
//! `dev-session.sh` starts the seats at a boot, and option 6 is the start
//! `boss factory restart` asks for. The scripts are the tree's own, on stub
//! CLIs, a stub `tmux` and a stub `boss-api`, and read either table through
//! the list path they already take.

use super::*;
use boss_testing::{create_dir, repo_root, scratch_dir, write_exec};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CLI: &str = r#"#!/usr/bin/env bash
case "$1 $2" in 'login status' | 'auth status') exit 0 ;; esac
IFS= read -r first
cat >/dev/null
echo "cli ${0##*/} $* seat=${BOSS_SEAT:-} prompt=$first" >>"$STUB_LOG"
"#;

const TMUX: &str = r#"#!/usr/bin/env bash
case "$1" in
  has-session) case " ${STUB_SESSIONS:-} " in *" ${3#=} "*) exit 0 ;; esac; exit 1 ;;
  new-session) echo "tmux $*" >>"$STUB_LOG" ;;
esac
"#;

/// The agents registry answers a boot. The loop runs on a dark API, which
/// never stops a turn.
const API: &str = r#"#!/usr/bin/env bash
[ -n "${STUB_AGENTS:-}" ] && [ "$1 $2" = 'GET /api/agents' ] || exit 7
printf '%s\n' "$STUB_AGENTS"
"#;

struct Pod {
    root: PathBuf,
    source: String,
    /// Fixture first, then the table printed from the first revision.
    lists: [PathBuf; 2],
}

impl Pod {
    fn new(name: &str) -> Self {
        Self::with_source(name, source_table())
    }

    fn with_source(name: &str, source: String) -> Self {
        let root = scratch_dir(&format!("published-seats-{name}"));
        create_dir(&root.join("bin"));
        create_dir(&root.join("boss"));
        create_dir(&root.join("home/.local/bin"));
        for (stub, body) in [
            ("bin/codex", CLI),
            ("bin/claude", CLI),
            // dev-session.sh puts the pod's own bin first on PATH.
            ("home/.local/bin/codex", CLI),
            ("home/.local/bin/claude", CLI),
            ("bin/tmux", TMUX),
            ("bin/boss-api", API),
            ("bin/boss", "#!/usr/bin/env bash\nexit 1\n"),
            (
                "bin/pause",
                "#!/usr/bin/env bash\necho \"pause $*\" >>\"$STUB_LOG\"\n",
            ),
        ] {
            write_exec(&root.join(stub), body);
        }
        let document = first_revision(&source).to_string();
        let revision = FactorySeatRevision::read(&document, &roster(&source)).unwrap();
        let lists = [root.join("source.tsv"), root.join("published.tsv")];
        std::fs::write(&lists[0], &source).unwrap();
        std::fs::write(&lists[1], table(&revision, "d").unwrap()).unwrap();
        Self {
            root,
            source,
            lists,
        }
    }

    /// What `script args` did with each list, fixture first.
    fn launches(&self, script: &str, args: &[&str], sessions: &str) -> [Vec<String>; 2] {
        self.lists.each_ref().map(|list| {
            let log = self.root.join("stub.log");
            std::fs::write(&log, "").unwrap();
            let _ = std::fs::remove_dir_all(self.root.join("home/.local/state"));
            let bin = self.root.join("bin");
            let out = Command::new(repo_root().join(script))
                .args(args)
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("HOME", self.root.join("home"))
                .env("BOSS_DOOR_FRESHNESS", "off")
                .env("STUB_LOG", &log)
                .env("FACTORY_SEATS", list)
                .env("FACTORY_SLEEP", bin.join("pause"))
                .env("FACTORY_MAX_TURNS", "2")
                .env("BOSS_DEV_ROOT", &self.root)
                .env("BOSS_DEV_SEATS", list)
                .env("STUB_SESSIONS", sessions)
                .envs(
                    script
                        .ends_with("dev-session.sh")
                        .then(|| ("STUB_AGENTS", agents_answer(&self.source).1)),
                )
                .stdin(Stdio::null())
                .current_dir(repo_root())
                .output()
                .expect("run the seat script");
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(
                out.status.success(),
                "{script} {args:?}: {said}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .chain(said.lines().filter(|line| line.starts_with("seat ")))
                .map(without_session_id)
                .collect()
        })
    }
}

/// A claude seat names its conversation with a random id.
fn without_session_id(line: &str) -> String {
    line.split(' ')
        .map(|word| match uuid::Uuid::parse_str(word) {
            Ok(_) => "<id>",
            Err(_) => word,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What the loop asks a claude CLI before each turn: how much of its
/// account's week is used (backlog fb2592ae). It is no turn: it gets no
/// prompt, opens no conversation and runs no hook. Codex is asked nothing,
/// since its week is read from the conversation file.
const USAGE: &str = r#"-p /usage --output-format json --no-session-persistence --settings {"disableAllHooks":true}"#;

/// The loop runs the same CLI, conversation flags, prompt and pause for every
/// seat, and for a start that names none.
#[test]
fn the_loop_launches_the_same_turns_from_the_first_revision() {
    let pod = Pod::new("loop");
    let seats = rows(&pod.source);
    let starts = seats.iter().map(|row| vec![row[0]]).chain([vec![]]);
    for args in starts {
        let [source, published] = pod.launches("infra/dev/factory-loop.sh", &args, "");
        assert_eq!(published, source, "{args:?}");
        let row = seats
            .iter()
            .find(|row| args.is_empty() || row[0] == args[0])
            .unwrap();
        // Every call the CLI got, in order. One that is not exactly the usage
        // read counts as a turn, so a call nobody expects fails here.
        let usage = format!("cli {} {USAGE} seat={} prompt=", row[1], row[0]);
        let calls: Vec<&String> = source.iter().filter(|l| l.starts_with("cli ")).collect();
        let turns: Vec<bool> = calls.iter().map(|call| **call != usage).collect();
        let expected: &[bool] = match row[1] {
            "claude" => &[false, true, false, true],
            _ => &[true, true],
        };
        assert_eq!(turns, expected, "{args:?}: {source:?}");
        let own = format!("cli {} ", row[1]);
        assert!(calls.iter().all(|c| c.starts_with(&own)), "{source:?}");
        assert!(source.contains(&format!("pause {}", row[4])), "{source:?}");
    }
}

/// A boot starts the same seats with the same commands and login homes, and
/// refuses a seat beside its interactive twin.
///
#[test]
fn a_boot_starts_the_same_seats_from_the_published_revision() {
    let pod = Pod::new("boot");
    let seats = rows(&pod.source);
    let twins: Vec<&str> = seats.iter().map(|r| r[5]).filter(|t| *t != "-").collect();
    let all = seats.len();
    for (label, args, sessions, started) in [
        ("all", vec!["--boot"], String::new(), all),
        ("option 6", vec!["--detached", "6"], String::new(), 1),
        (
            "twins up",
            vec!["--boot"],
            twins.join(" "),
            all - twins.len(),
        ),
    ] {
        let [source, published] = pod.launches("infra/dev/dev-session.sh", &args, &sessions);
        let starts = source.iter().filter(|line| line.starts_with("tmux "));
        assert_eq!(starts.count(), started, "{label}: {source:?}");
        assert_eq!(published, source, "{label}");
    }
}

fn rename_seat(table: &str, from: &str, to: &str) -> String {
    table
        .lines()
        .map(|line| {
            match line
                .strip_prefix(from)
                .filter(|rest| rest.starts_with(char::is_whitespace))
            {
                Some(rest) => format!("{to}{rest}\n"),
                None => format!("{line}\n"),
            }
        })
        .collect()
}

/// The boot knows the seat being renamed (821193b9) by its agent, spelled
/// in the fixture or in a published revision. Known by the first alone,
/// a revision's seat lost three guards: a boot that left the drain in tmux
/// `dev`, a loop running under the other name, and an off switch under it.
/// It would then start a second CLI on one agent, or a seat stopped on
/// purpose. Either spelling can be the one in the source table.
#[test]
fn a_revision_keeps_the_renamed_seats_guards() {
    let source = source_table();
    let seats = rows(&source);
    let seat = seats
        .iter()
        .find(|row| agent_id(row[2]) == "agent-claude")
        .expect("the seat being renamed")[0];
    let other = match seat {
        "conductor" => "claude-factory",
        "claude-factory" => "conductor",
        _ => panic!("unexpected name for the seat being renamed: {seat}"),
    };
    for (source_name, alternate) in [(seat, other), (other, seat)] {
        let pod = Pod::with_source(source_name, rename_seat(&source, seat, source_name));
        assert_renamed_seats_guards(&pod, source_name, alternate);
    }
}

fn assert_renamed_seats_guards(pod: &Pod, seat: &str, alternate: &str) {
    let off = pod.root.join("home/.config/boss/seat-off");
    create_dir(&off);
    for (name, other) in [(seat, alternate), (alternate, seat)] {
        for list in &pod.lists {
            let table = std::fs::read_to_string(list).unwrap();
            std::fs::write(list, rename_seat(&table, other, name)).unwrap();
        }
        let started = |args: &[&str], sessions: &str| {
            let start = format!(" -s {name} ");
            pod.launches("infra/dev/dev-session.sh", args, sessions)
                .map(|did| {
                    did.iter()
                        .any(|line| line.starts_with("tmux ") && line.contains(&start))
                })
        };
        // The control: with nothing in its way, each list starts the seat.
        assert_eq!(started(&["--boot"], ""), [true, true], "{name}: free");
        for (label, args, sessions) in [
            ("excepted", vec!["--boot", "--except", other], "dev"),
            ("running", vec!["--boot"], other),
            ("off", vec!["--boot"], ""),
        ] {
            let file = off.join(other);
            if label == "off" {
                std::fs::write(&file, "").unwrap();
            }
            let answer = started(&args, sessions);
            if label == "off" {
                std::fs::remove_file(&file).unwrap();
            }
            assert_eq!(
                answer,
                [false, false],
                "{name}, {label}: fixture and published revision"
            );
        }
    }
}

/// `boss factory restart` starts the default seat, and acts for one actor.
#[test]
fn the_default_seat_is_the_one_recovery_acts_for() {
    let source = source_table();
    let document = first_revision(&source).to_string();
    let revision = FactorySeatRevision::read(&document, &roster(&source)).unwrap();
    assert_eq!(revision.default_seat().agent, crate::factory::FACTORY_ACTOR);
}
