//! `infra/gate.sh --lint` STOPS AFTER ITS CHEAP CHECKS WHEN ONE IS RED.
//! RUN, not read — against a synthetic tree whose `cargo` and `bun`
//! record every call, so the property is one the pre-flight has.
//!
//! THE CLASS (2026-12-11, backlog 51555fc4, measured on car 4's repair,
//! run 4d5fc254). Pre-flight 1 logged `GATE FAIL: factory-vocabulary`
//! 1m51s in — fmt and the lint roster had answered — and then ran
//! clippy (4m03s), the 101 tree-wide pins (9m20s), the crate pins, 28
//! reader tests (15m02s) and the web unit suite, 31m54s in all, before
//! it exited 1. The only other red was the tree-wide pin
//! `factory_vocabulary::the_tree_is_clean`, on the SAME retired word.
//! The builder fixed one word and paid a second whole run (22m58s): ~55
//! of the run's ~70 minutes were pre-flight.
//!
//! The roster is every build-free lint, the wording and vocabulary
//! checks among them, and it answers in two or three minutes. A red
//! there is the builder's to fix whatever the compiled checks say, and
//! the fix is a new commit the next run must judge whole anyway — so
//! running them on a tree already known red bought nothing but time.
//! `--lint` now stops there, names what it did not run, and exits 1. A
//! tree the roster passes runs exactly the set it ran before; the gate
//! is unchanged and still runs everything.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The one lint the roster refuses to run without.
const FIRST: &str = "infra/lint/workspace-declares-what-it-runs.sh";
/// The planted lint: a wording check, the shape car 4 missed.
const LINT: &str = "a-stub-wording-lint";

/// A synthetic repository with this tree's `infra/gate.sh`, the libs it
/// sources, the first lint, the planted one, an `apps/web/package.json`
/// (so `--lint` owes its web unit suite), a `cargo` and a `bun` that
/// pass and append each call to `calls.log`, and a `df` reporting
/// plenty.
struct Tree {
    dir: PathBuf,
    tree: PathBuf,
}

impl Tree {
    fn new(tag: &str, lint_exit: u8) -> Tree {
        let dir = boss_testing::scratch_dir(&format!("preflight-stops-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        boss_testing::copy_lint_libs(&tree);
        boss_testing::copy_gate_sh(&tree);
        boss_testing::write_file(&tree.join(FIRST), "#!/usr/bin/env bash\nexit 0\n");
        boss_testing::write_exec(
            &tree.join(format!("infra/lint/{LINT}.sh")),
            &format!(
                "#!/usr/bin/env bash\n\
                 echo '{LINT}: an added file uses a retired word' >&2\n\
                 exit {lint_exit}\n"
            ),
        );
        boss_testing::create_dir(&tree.join("apps/web"));
        boss_testing::write_file(&tree.join("apps/web/package.json"), "{}\n");
        let t = Tree { dir, tree };
        t.git(&["init", "-q", "-b", "main"]);
        t.git(&["add", "."]);
        t.git(&[
            "-c",
            "user.email=preflight-stops@test",
            "-c",
            "user.name=preflight-stops",
            "commit",
            "-q",
            "-m",
            "the gate under test",
        ]);
        let bin = t.dir.join("bin");
        boss_testing::create_dir(&bin);
        for tool in ["cargo", "bun"] {
            boss_testing::write_exec(
                &bin.join(tool),
                &format!(
                    "#!/usr/bin/env bash\necho \"{tool} $*\" >> '{}'\nexit 0\n",
                    t.calls_path().display()
                ),
            );
        }
        boss_testing::write_exec(
            &t.dir.join("df"),
            "#!/usr/bin/env bash\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo '/dev/fake 1 1 943718400 1% /'; done\n",
        );
        t
    }

    fn git(&self, args: &[&str]) {
        run_git(&self.tree, args);
    }

    fn calls_path(&self) -> PathBuf {
        self.dir.join("calls.log")
    }

    /// Every `cargo` and `bun` call the run made, one per line.
    fn calls(&self) -> String {
        std::fs::read_to_string(self.calls_path()).unwrap_or_default()
    }

    fn run(&self) -> Output {
        let path = std::env::var("PATH").unwrap_or_default();
        Command::new("bash")
            .arg(self.tree.join("infra/gate.sh"))
            .arg("--lint")
            .current_dir(&self.tree)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", "12")
            .env("BOSS_GATE_RECEIPT", self.dir.join("receipt.json"))
            .env("BOSS_GATE_TRUNK", "main")
            .env("BOSS_TRUNK_REF", "main")
            .env("GIT_CEILING_DIRECTORIES", "")
            .output()
            .unwrap_or_else(|e| panic!("run gate.sh --lint in {}: {e}", self.tree.display()))
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?} in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// THE DEFECT. A red roster lint ends `--lint` at the roster: exit 1,
/// the lint named, a line saying which later checks did not run, and
/// no call into the web unit suite, which a clean tree reaches (below).
#[test]
fn a_red_lint_stops_the_preflight_before_its_compiled_checks() {
    let tree = Tree::new("red", 1);
    let out = tree.run();
    let t = text(&out);
    let calls = tree.calls();
    assert_eq!(
        out.status.code(),
        Some(1),
        "a red lint is a red pre-flight:\n{t}"
    );
    assert!(
        t.contains("check(s) failed") && t.contains(LINT),
        "the red names the lint that failed:\n{t}"
    );
    assert!(
        t.contains("pre-flight: stopped after fmt and the lint roster"),
        "the pre-flight says it stopped, and where, so a builder does not read a short \
         run as a complete one:\n{t}"
    );
    assert!(
        t.contains("the pre-flight pins") && t.contains("the web unit suite"),
        "the stop line names the checks it did not run, which are still owed:\n{t}"
    );
    assert!(
        !calls.contains("test:unit") && !calls.contains("bun install"),
        "a pre-flight already red at its roster must not go on to the web unit suite \
         (car 4's attempt 1 ran 30 more minutes after its red lint). Calls:\n{calls}\n{t}"
    );
    assert!(
        !t.contains("pre-flight: no crate implied by the tree"),
        "nothing after the roster runs, the clippy decision included:\n{t}"
    );
}

/// THE CONTROL. With the planted lint passing, the same tree runs on
/// past the roster to the web unit suite and is clean — so the missing
/// call above is the stop, not a fixture that never reached it.
#[test]
fn a_clean_roster_runs_every_check_it_ran_before() {
    let tree = Tree::new("clean", 0);
    let out = tree.run();
    let t = text(&out);
    let calls = tree.calls();
    assert_eq!(out.status.code(), Some(0), "a clean tree is clean:\n{t}");
    assert!(
        t.contains("pre-flight: clean"),
        "a clean tree reaches the verdict:\n{t}"
    );
    assert!(
        !t.contains("pre-flight: stopped"),
        "a clean roster does not stop the pre-flight:\n{t}"
    );
    assert!(
        calls.contains("bun install") && calls.contains("bun run test:unit"),
        "a clean roster goes on to the web unit suite, as before. Calls:\n{calls}\n{t}"
    );
}
