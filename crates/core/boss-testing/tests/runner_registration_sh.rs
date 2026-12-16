//! `runner-registration` (`infra/forge/runner-registration.sh`) — the
//! read verb that says at which level the forge's build runner is
//! registered with Forgejo: instance, owner or repository, with the owner
//! or repository named, and the labels it was registered with.
//!
//! WHY (backlog 300aa256, part 2). Design dev-cluster Q3 recommended
//! re-registering the forge runner at repository scope, and the tree has
//! never recorded whether that was done: the level lives in Forgejo's
//! `action_runner` row, not in any file the estate reads, and no door
//! could read it. recovery-kit.sh copies the runner's `.runner` state
//! file, which holds the runner's uuid, name, labels and TOKEN but not
//! its level. This verb joins the two — the uuid from `.runner`, the
//! level from the database — and prints neither the token nor the row's
//! token hash or salt.
//!
//! The script is RUN here against a Forgejo-shaped SQLite fixture and a
//! stub `systemctl`, so every line asserted is one the script printed,
//! and nothing here touches a forge.

use boss_testing::repo_root;
use boss_testing::scratch::{create_dir, scratch_dir, write_exec, write_file};
use std::path::{Path, PathBuf};
use std::process::Command;

const SCRIPT: &str = "infra/forge/runner-registration.sh";
const VERB: &str = "infra/ops/verbs/runner-registration.json";
const LIB: &str = "infra/forge/lib/runner-state-file.sh";

/// The credential-shaped values the fixture stores. Any of them in the
/// output is the leak this verb exists not to make.
const TOKEN: &str = "fake-runner-token-0c9e41d2b7";
const HASH: &str = "d3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33fd3adb33f";
const SALT: &str = "s4ltysaltysalty0c9e";

const LOCAL_UUID: &str = "6a1f0c3e-2b7d-4c55-9e1a-0f2d3c4b5a69";
const OTHER_UUID: &str = "0b9e8d7c-6a5f-4e3d-2c1b-a09f8e7d6c5b";

/// One `action_runner` row: who it belongs to, and whether Forgejo has
/// soft-deleted it (a non-zero `deleted` timestamp).
#[derive(Clone, Copy)]
struct Row {
    uuid: &'static str,
    name: &'static str,
    owner_id: i64,
    repo_id: i64,
    labels: &'static str,
    deleted: i64,
}

const LOCAL_REPO: Row = Row {
    uuid: LOCAL_UUID,
    name: "forge-runner",
    owner_id: 0,
    repo_id: 7,
    labels: r#"["docker","ubuntu-latest"]"#,
    deleted: 0,
};

struct Fixture {
    dir: PathBuf,
    db: PathBuf,
    runner_home: PathBuf,
}

impl Fixture {
    /// A Forgejo-shaped database holding `rows`, a user `david` (id 3)
    /// owning repository `david/boss` (id 7), and a runner home whose
    /// `.runner` names `LOCAL_UUID` — unless `runner_file` is false.
    fn new(case: &str, rows: &[Row], runner_file: bool) -> Self {
        let dir = scratch_dir(&format!("runner-registration-{case}"));
        let db = dir.join("gitea.db");
        let mut py = String::from(
            "import sqlite3,sys\n\
             con=sqlite3.connect(sys.argv[1])\n\
             con.execute('CREATE TABLE user (id INTEGER PRIMARY KEY, lower_name TEXT, name TEXT, type INTEGER)')\n\
             con.execute('CREATE TABLE repository (id INTEGER PRIMARY KEY, owner_id INTEGER, owner_name TEXT, lower_name TEXT, name TEXT)')\n\
             con.execute('CREATE TABLE action_runner (id INTEGER PRIMARY KEY, uuid TEXT, name TEXT, version TEXT, \
                 owner_id INTEGER, repo_id INTEGER, description TEXT, base INTEGER, repo_range TEXT, \
                 token_hash TEXT, token_salt TEXT, last_online INTEGER, last_active INTEGER, \
                 agent_labels TEXT, created INTEGER, updated INTEGER, deleted INTEGER)')\n\
             con.execute(\"INSERT INTO user VALUES (3,'david','david',0)\")\n\
             con.execute(\"INSERT INTO repository VALUES (7,3,'david','boss','boss')\")\n",
        );
        for (i, r) in rows.iter().enumerate() {
            py.push_str(&format!(
                "con.execute('INSERT INTO action_runner VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)',\
                 ({id},'{uuid}','{name}','v6.3.1',{owner},{repo},'',1,'','{HASH}','{SALT}',\
                 1764979200,1764979200,'{labels}',1700000000,1764979200,{deleted}))\n",
                id = i + 1,
                uuid = r.uuid,
                name = r.name,
                owner = r.owner_id,
                repo = r.repo_id,
                labels = r.labels,
                deleted = r.deleted,
            ));
        }
        py.push_str("con.commit()\n");
        let out = Command::new("python3")
            .arg("-c")
            .arg(&py)
            .arg(&db)
            .output()
            .expect("python3 builds the fixture database");
        assert!(
            out.status.success(),
            "fixture db failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let runner_home = dir.join("runner-home");
        create_dir(&runner_home);
        if runner_file {
            write_file(
                &runner_home.join(".runner"),
                &format!(
                    "{{\n  \"WARNING\": \"This file is automatically generated by act-runner.\",\n  \
                     \"id\": 1,\n  \"uuid\": \"{LOCAL_UUID}\",\n  \"name\": \"forge-runner\",\n  \
                     \"token\": \"{TOKEN}\",\n  \"address\": \"http://192.0.2.15:3000\",\n  \
                     \"labels\": [\"docker:docker://node:20-bookworm\", \"ubuntu-latest:docker://node:20-bookworm\"]\n}}\n"
                ),
            );
        }
        Fixture {
            dir,
            db,
            runner_home,
        }
    }

    /// Run the script with a stub `systemctl` that names the runner home
    /// as the unit's WorkingDirectory — the derivation recovery-kit.sh
    /// uses, now one function both call. Returns (exit, all output).
    fn run(&self, args: &[&str]) -> (i32, String) {
        let bin = self.dir.join("bin");
        create_dir(&bin);
        write_exec(
            &bin.join("systemctl"),
            &format!(
                "#!/usr/bin/env bash\ncase \"$*\" in\n*WorkingDirectory*forgejo-runner.service*) echo {h} ;;\n*) echo ;;\nesac\n",
                h = self.runner_home.display()
            ),
        );
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let out = Command::new("bash")
            .arg(repo_root().join(SCRIPT))
            .args(args)
            .env_clear()
            .env("PATH", path)
            .env("BOSS_RUNNER_REGISTRATION_DB", &self.db)
            .output()
            .expect("runner-registration.sh runs");
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The property that lets this verb exist: whatever the case,
        // no credential material reaches what the runner records.
        for secret in [TOKEN, HASH, SALT] {
            assert!(
                !all.contains(secret),
                "credential material {secret} reached the output:\n{all}"
            );
        }
        (out.status.code().unwrap_or(-1), all)
    }
}

/// A repository-level runner: the level, the repository it is bound to,
/// its labels, and the verdict line naming the local runner, exit 0.
#[test]
fn a_repository_runner_is_named_with_its_repository_and_labels() {
    let f = Fixture::new("repo", &[LOCAL_REPO], true);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 0, "an answered read exits 0:\n{all}");
    assert!(
        all.contains(&format!(
            "runner: name=forge-runner uuid={LOCAL_UUID} level=repository repository=david/boss labels=docker,ubuntu-latest"
        )),
        "the runner's row line:\n{all}"
    );
    assert!(
        all.contains(&format!(
            "verdict: level=repository repository=david/boss runner=forge-runner uuid={LOCAL_UUID}"
        )),
        "the verdict names the level and the repository:\n{all}"
    );
    assert!(
        all.contains(
            "labels=docker:docker://node:20-bookworm,ubuntu-latest:docker://node:20-bookworm"
        ),
        "the state file's own labels are printed beside the row's:\n{all}"
    );
}

/// An owner-level runner names its owner.
#[test]
fn an_owner_runner_is_named_with_its_owner() {
    let row = Row {
        owner_id: 3,
        repo_id: 0,
        ..LOCAL_REPO
    };
    let f = Fixture::new("owner", &[row], true);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 0, "{all}");
    assert!(
        all.contains(&format!(
            "verdict: level=owner owner=david runner=forge-runner uuid={LOCAL_UUID}"
        )),
        "{all}"
    );
}

/// No owner and no repository: an instance-level runner, which every
/// repository on the forge can dispatch to.
#[test]
fn an_instance_runner_reads_as_instance() {
    let row = Row {
        owner_id: 0,
        repo_id: 0,
        ..LOCAL_REPO
    };
    let f = Fixture::new("instance", &[row], true);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 0, "{all}");
    assert!(
        all.contains(&format!(
            "verdict: level=instance runner=forge-runner uuid={LOCAL_UUID}"
        )),
        "{all}"
    );
}

/// Every live runner is listed, the local one marked, a soft-deleted one
/// left out — and the verdict is about the local runner only.
#[test]
fn every_live_runner_is_listed_and_the_local_one_marked() {
    let other = Row {
        uuid: OTHER_UUID,
        name: "spare-runner",
        owner_id: 0,
        repo_id: 0,
        labels: r#"["self-hosted"]"#,
        deleted: 0,
    };
    let gone = Row {
        uuid: "11111111-2222-4333-8444-555555555555",
        name: "retired-runner",
        deleted: 1760000000,
        ..other
    };
    let f = Fixture::new("several", &[LOCAL_REPO, other, gone], true);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 0, "{all}");
    let local = all
        .lines()
        .find(|l| l.starts_with("runner: name=forge-runner "))
        .unwrap_or_default();
    assert!(local.ends_with(" local"), "the local row is marked:\n{all}");
    let spare = all
        .lines()
        .find(|l| l.starts_with("runner: name=spare-runner "))
        .unwrap_or_default();
    assert!(
        spare.contains("level=instance labels=self-hosted") && !spare.ends_with(" local"),
        "another live runner is listed, unmarked:\n{all}"
    );
    assert!(
        !all.contains("retired-runner"),
        "a soft-deleted row is not a registration:\n{all}"
    );
    assert!(
        all.contains("verdict: level=repository repository=david/boss runner=forge-runner"),
        "{all}"
    );
}

/// No `.runner` file: the rows are still printed, but which one is this
/// host's runner is not known, so the read is unanswered — exit 1.
#[test]
fn a_missing_state_file_is_unanswered_and_still_lists_the_rows() {
    let f = Fixture::new("no-state-file", &[LOCAL_REPO], false);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 1, "no evidence is not a pass:\n{all}");
    assert!(
        all.contains("runner: name=forge-runner"),
        "the rows still print:\n{all}"
    );
    assert!(all.contains("verdict: unanswered ("), "{all}");
    assert!(
        all.contains(&f.runner_home.join(".runner").display().to_string()),
        "the unanswered line names the state file it looked for:\n{all}"
    );
}

/// The state file names a uuid with no live row: the runner was
/// deleted on the server, or registered against another forge. Exit 1.
#[test]
fn a_local_uuid_with_no_live_row_is_unanswered() {
    let gone = Row {
        deleted: 1760000000,
        ..LOCAL_REPO
    };
    let f = Fixture::new("no-row", &[gone], true);
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 1, "{all}");
    assert!(
        all.contains(&format!(
            "verdict: unanswered (no live action_runner row has uuid {LOCAL_UUID}"
        )),
        "{all}"
    );
}

/// A database that is not there is named, never read as "no runners" —
/// and the read-only open is what this test pins. The absent file sits
/// in a directory that EXISTS, so a read-write `sqlite3.connect` would
/// create it (empty) and the last assertion would fail; review 1dccc3b4
/// measured the earlier fixture, a missing directory, passing with a
/// read-write connect, because nothing can create a file there.
#[test]
fn an_unreadable_database_is_named_and_unanswered() {
    let mut f = Fixture::new("no-db", &[LOCAL_REPO], true);
    f.db = f.dir.join("gitea-absent.db");
    assert!(f.dir.is_dir(), "the absent database's directory exists");
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 1, "{all}");
    assert!(all.contains("verdict: unanswered ("), "{all}");
    assert!(all.contains(&f.db.display().to_string()), "{all}");
    assert!(
        !f.db.exists(),
        "a read-only open must not create the database:\n{all}"
    );
}

/// READ-ONLY by construction: the database's bytes are the same after
/// the run as before it.
#[test]
fn the_database_is_not_written() {
    let f = Fixture::new("read-only", &[LOCAL_REPO], true);
    let before = std::fs::read(&f.db).expect("fixture db");
    let (rc, all) = f.run(&[]);
    assert_eq!(rc, 0, "{all}");
    let after = std::fs::read(&f.db).expect("fixture db after");
    assert!(before == after, "the database changed under a read verb");
}

/// The verb takes nothing from a packet.
#[test]
fn an_argument_is_refused() {
    let f = Fixture::new("args", &[LOCAL_REPO], true);
    let (rc, all) = f.run(&["--for-real"]);
    assert_eq!(rc, 78, "{all}");
    assert!(!all.contains("verdict:"), "nothing was read:\n{all}");
}

/// The verb file is read-only, serves the forge, and runs this script.
#[test]
fn the_verb_is_a_read_only_forge_verb_running_this_script() {
    let text = std::fs::read_to_string(repo_root().join(VERB)).expect("verb file");
    let v: serde_json::Value = serde_json::from_str(&text).expect("verb json");
    assert_eq!(v["argv"], serde_json::json!([SCRIPT]), "{text}");
    assert_eq!(v["hosts"], serde_json::json!(["forge"]), "{text}");
    assert_eq!(v["params"], serde_json::json!([]), "{text}");
    let about = v["about"].as_str().unwrap_or_default();
    assert!(about.starts_with("READ-ONLY"), "{about}");
    assert!(!about.contains("MUTATING"), "{about}");
}

/// Where the runner keeps `.runner` is derived ONCE (CLAUDE.md §9a):
/// recovery-kit.sh copies the file and this verb reads it, and both take
/// the path from the one function in the lib. A second derivation under
/// infra/forge is the drift this collapse exists to prevent.
#[test]
fn the_state_file_path_is_derived_once() {
    let forge = repo_root().join("infra/forge");
    let mut holders = Vec::new();
    collect_derivations(&forge, &mut holders);
    let lib = repo_root().join(LIB);
    assert_eq!(
        holders,
        vec![lib.clone()],
        "only {LIB} derives the runner's WorkingDirectory"
    );
    for user in ["infra/forge/recovery-kit.sh", SCRIPT] {
        let text = std::fs::read_to_string(repo_root().join(user)).expect(user);
        assert!(
            text.contains("runner_state_file \""),
            "{user} takes the path from runner_state_file"
        );
    }
}

/// A system unit with no WorkingDirectory starts in `/` whatever its
/// User: systemd.exec defaults it to the root directory for the system
/// manager, and a User's home only with `WorkingDirectory=~`. The copy
/// moved from recovery-kit.sh looked up the User's home instead (review
/// 1dccc3b4, N1). The stub names User `root`, whose home is in every
/// passwd, so the old lookup answers `/root/.runner` and fails here.
#[test]
fn an_unset_working_directory_is_the_root_even_with_a_user() {
    let dir = scratch_dir("runner-registration-unset-wd");
    let bin = dir.join("bin");
    create_dir(&bin);
    write_exec(
        &bin.join("systemctl"),
        "#!/usr/bin/env bash\ncase \"$*\" in\n*User*) echo root ;;\n*) echo ;;\nesac\n",
    );
    let out = Command::new("bash")
        .arg("-c")
        .arg("source \"$1\" && runner_state_file forgejo-runner.service")
        .arg("bash")
        .arg(repo_root().join(LIB))
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .output()
        .expect("bash sources the lib");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(stdout, "/.runner\n", "an unset WorkingDirectory is /");
}

fn collect_derivations(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("read infra/forge")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_derivations(&p, out);
        } else if p.extension().is_some_and(|e| e == "sh")
            && std::fs::read_to_string(&p)
                .unwrap_or_default()
                .contains("-p WorkingDirectory --value")
        {
            out.push(p);
        }
    }
}
