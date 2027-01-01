//! `infra/gate.sh --lint` runs the declared tree-wide pins (backlog
//! 2f0c722a, 2026-10-16).
//!
//! WHAT WAS MEASURED. Protocol-retro adc3812b read every failed W41 car
//! gate one by one: 19 of 61 (31%) failed on a STANDING source-scan pin
//! in boss-testing or boss-policy-client that the builder's change broke
//! — `an_executable_is_written_by_write_exec` 5, the machine-token
//! sender pins 6, `every_door_is_a_declared_control` 4,
//! `a_jq_guard_asks_whether_there_is_a_document` 4, and others. Each
//! answers in seconds and needs no database, and each cost a full car
//! gate (median 27.7-57.3 min by concurrency) plus a re-gate, because
//! `--lint` ran fmt, the build-free lints and clippy and nothing else.
//!
//! ONLY THE PINS THAT CATCH BUILDERS (backlog 46e496d6, 2026-12-29). By
//! then 111 pins were declared, and building and running them all took a
//! median 885 s of a 25 min pre-flight, before a gate that runs every one
//! again. So `--lint` runs the ones that say `//! pre-flight pin` beside
//! their `//! tree-wide pin` line and leaves the rest to the gate, saying
//! how many. Both lines are read out of the pins' own headers, so no list
//! of pins lives in gate.sh (CLAUDE.md §9a). A synthetic tree drives the real script here with a `cargo`
//! that records what it was asked.
//!
//! DATABASE-FREE, AND HELD SO. `--lint` runs where there is no test
//! database — on the dev pod 127.0.0.1 may be a port-forward to
//! production — so a declared pin that opens a test database would turn
//! the pre-flight into a database client. The last test here refuses
//! one, naming it: a tests/ pin with every module its binary compiles
//! in, and every test a src/ pin's filter runs, found by the markers
//! read out of infra/gate.sh (backlog 1c03eeb0).
//!
//! AND THE IMPLIED CRATES' CRATE PINS (backlog e2d091f7). A test that
//! reads only its own crate's source — a count of filing sites, a roster
//! — declares itself with a `// crate pin` line above it, and `--lint`
//! runs the declared crate pins of the crates the tree implies, through
//! the same runner, under the same database-free guard.
//!
//! tree-wide pin — the last test reads every crate's tests/ and src/,
//! which no changed-file map attributes to this crate, so every scoped
//! gate runs it whatever its scope (`tree_wide_pins` in infra/gate.sh).

use boss_testing::{
    CRATE_PIN_FILE_PATTERN, CRATE_PIN_TEST_PATTERN, PREFLIGHT_PIN_FILE_PATTERN,
    TREE_WIDE_FILE_PATTERN, TREE_WIDE_TEST_PATTERN, repo_root, tree_wide_pattern,
};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::str::FromStr;

/// The one lint the roster refuses to run without.
const LINT: &str = "infra/lint/workspace-declares-what-it-runs.sh";

/// The declared pin the synthetic tree carries, and one undeclared test
/// beside it that `--lint` must leave alone.
const PIN: &str = "crates/core/boss-testing/tests/a_declared_pin.rs";
const PLAIN: &str = "crates/core/boss-testing/tests/a_plain_test.rs";

/// A pin both the gate and `--lint` run, and one only the gate runs.
fn preflight_body() -> &'static str {
    "//! tree-wide pin — it scans a tree\n//!\n//! pre-flight pin — it catches builders\n#[test]\nfn t() {}\n"
}
fn gate_only_body() -> &'static str {
    "//! tree-wide pin — it scans a tree\n#[test]\nfn t() {}\n"
}

/// A `cargo` body that answers a `--no-run` build the way cargo's JSON
/// does: one test executable for every package and every target
/// selector it was asked for — cargo applies `--lib`, `--bin` and
/// `--test` across every `-p` it names — each a link to `pin-exe`
/// (see `Tree::pin_exe`). Any other call it only records, so a pin run
/// through cargo rather than from the build shows in `cargo.log` alone.
const LISTING: &str = "case \" $* \" in *' --no-run '*) ;; *) exit 0 ;; esac\n\
     exes=\"${0%/bin/cargo}/exe\"; mkdir -p \"$exes\"\n\
     pkgs=() sels=()\n\
     while [ $# -gt 0 ]; do case \"$1\" in\n\
       -p) pkgs+=(\"$2\"); shift ;;\n\
       --lib) sels+=(lib:lib) ;;\n\
       --bin|--test) sels+=(\"${1#--}:$2\"); shift ;;\n\
     esac; shift; done\n\
     for p in \"${pkgs[@]}\"; do for s in \"${sels[@]}\"; do\n\
       exe=\"$exes/$p--${s%%:*}--${s#*:}\"\n\
       ln -sf \"${0%/bin/cargo}/pin-exe\" \"$exe\"\n\
       printf '{\"reason\":\"compiler-artifact\",\"package_id\":\"path+file://%s#%s@0.1.0\",\
     \"manifest_path\":\"%s/Cargo.toml\",\"target\":{\"kind\":[\"%s\"],\"name\":\"%s\",\
     \"src_path\":\"%s/src.rs\"},\"profile\":{\"test\":true},\"executable\":\"%s\"}\\n' \
     \"$PWD\" \"$p\" \"$PWD\" \"${s%%:*}\" \"${s#*:}\" \"$PWD\" \"$exe\"\n\
     done; done\n";

/// A synthetic repository with this tree's gate.sh, one lint, one
/// declared tree-wide pin, and a `cargo` that appends each invocation to
/// `cargo.log` — exiting 1 for `cargo test` when `fail_tests` is set.
struct Tree {
    dir: PathBuf,
    tree: PathBuf,
}

impl Tree {
    fn new(tag: &str, fail_tests: bool) -> Tree {
        let body = if fail_tests {
            "[ \"$1\" = test ] && exit 1\n"
        } else {
            LISTING
        };
        Tree::with(tag, &[PIN], body)
    }

    /// The tree with `pins` declared, and a `cargo` that records its
    /// argv and then runs `cargo_body`. Every test executable a
    /// `LISTING` build names is `pin-exe`, which passes (see `pin_exe`).
    fn with(tag: &str, pins: &[&str], cargo_body: &str) -> Tree {
        let dir = boss_testing::scratch_dir(&format!("preflight-tree-wide-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        boss_testing::copy_lint_libs(&tree);
        boss_testing::copy_gate_sh(&tree);
        // The tree-wide pins run their binaries the way the gate's wide
        // test runner does (backlog e06ae1eb), so the runner and the
        // helper it sources ride with the gate.
        for rel in ["infra/cargo-test-wide.sh", "infra/lib/jq.sh"] {
            boss_testing::write_exec(
                &tree.join(rel),
                &std::fs::read_to_string(repo_root().join(rel))
                    .unwrap_or_else(|e| panic!("read {rel}: {e}")),
            );
        }
        boss_testing::write_file(&tree.join(LINT), "#!/usr/bin/env bash\nexit 0\n");
        boss_testing::create_dir(&tree.join("crates/core/boss-testing/tests"));
        for pin in pins {
            boss_testing::write_file(&tree.join(pin), preflight_body());
        }
        boss_testing::write_file(&tree.join(PLAIN), "#[test]\nfn t() {}\n");
        boss_testing::write_file(&tree.join(".gitignore"), "scratch/\n");
        run_git(&tree, &["init", "-q", "-b", "main"]);
        run_git(&tree, &["add", "."]);
        run_git(
            &tree,
            &[
                "-c",
                "user.email=preflight-pins@test",
                "-c",
                "user.name=preflight-pins",
                "commit",
                "-q",
                "-m",
                "the gate under test",
            ],
        );
        let bin = dir.join("bin");
        boss_testing::create_dir(&bin);
        boss_testing::write_exec(
            &bin.join("cargo"),
            &format!(
                "#!/usr/bin/env bash\necho \"$*\" >> '{}'\n{cargo_body}exit 0\n",
                dir.join("cargo.log").display()
            ),
        );
        boss_testing::write_exec(
            &dir.join("df"),
            "#!/usr/bin/env bash\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo '/dev/fake 1 1 943718400 1% /'; done\n",
        );
        let tree = Tree { dir, tree };
        tree.pin_exe("");
        tree
    }

    /// The one test executable every `LISTING` build names, linked once
    /// per package and target as `exe/<package>--<kind>--<target>`. It
    /// records each run in `runs.log`, runs `run_body` with the target's
    /// name in `$pin`, then passes every libtest filter it was handed and
    /// one test of its own.
    fn pin_exe(&self, run_body: &str) {
        boss_testing::write_exec(
            &self.dir.join("pin-exe"),
            &format!(
                "#!/usr/bin/env bash\nself=${{0##*/}}; pin=${{self##*--}}\n\
                 echo \"$self $*\" >> '{}'\n{run_body}\
                 for a in \"$@\"; do echo \"test $a ... ok\"; done\necho 'test t ... ok'\n",
                self.dir.join("runs.log").display()
            ),
        );
    }

    fn runs_log(&self) -> String {
        std::fs::read_to_string(self.dir.join("runs.log")).unwrap_or_default()
    }

    fn run(&self, mode: &str) -> Output {
        self.run_with(mode, &[])
    }

    fn run_with(&self, mode: &str, env: &[(&str, &str)]) -> Output {
        let path = std::env::var("PATH").unwrap_or_default();
        Command::new("bash")
            .arg(self.tree.join("infra/gate.sh"))
            .arg(mode)
            .current_dir(&self.tree)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", "12")
            .env("BOSS_GATE_RECEIPT", self.dir.join("receipt.json"))
            .env("BOSS_GATE_TRUNK", "main")
            .env("BOSS_TRUNK_REF", "main")
            // The width the pins run at is cargo's (backlog 19347752),
            // fixed here rather than inherited from whoever runs this.
            .env("CARGO_BUILD_JOBS", "2")
            .env("GIT_CEILING_DIRECTORIES", "")
            .envs(env.iter().copied())
            .output()
            .unwrap_or_else(|e| panic!("run gate.sh {mode} in {}: {e}", self.tree.display()))
    }

    fn cargo_log(&self) -> String {
        std::fs::read_to_string(self.dir.join("cargo.log")).unwrap_or_default()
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

/// Exercise the real libtest CLI: module filters are substrings, whereas
/// `--exact` accepts full test names. No cargo stub invents those semantics.
fn native_group_run(members: &[&str], grouping: &str, fault: &str) -> Output {
    let fault_tag: String = fault.chars().filter(char::is_ascii_alphanumeric).collect();
    let tree = Tree::with(
        &format!("native-module-{grouping}-{}-{fault_tag}", members.join("-")),
        &[],
        "",
    );
    let source = tree.dir.join("native.rs");
    boss_testing::write_file(
        &source,
        "mod root_tree_sh { #[test] fn first() {} #[test] fn second() {} }\n\
         mod gcp_root_tree_sh { #[test] fn guarded() {} }\n",
    );
    let binary = tree.dir.join("native");
    let built = Command::new("rustc")
        .args(["--test", "--edition=2024"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("compile bounded native libtest fixture");
    assert!(built.status.success(), "{}", text(&built));
    let (list_fault, run) = if fault == "drop-result" {
        (
            ":",
            format!(
                "set -o pipefail\n'{}' \"$@\" | sed '/^test root_tree_sh::first \\.\\.\\. ok$/d'\n",
                binary.display()
            ),
        )
    } else {
        (fault, format!("exec '{}' \"$@\"\n", binary.display()))
    };
    // The build lists this wrapper as cargo's JSON would, and both the
    // inventory and the run start it from that listing, never through
    // cargo (e06ae1eb, 0ce148fc). `list_fault` breaks the inventory alone.
    let listed = tree.dir.join("listed");
    boss_testing::write_exec(
        &listed,
        &format!(
            "#!/usr/bin/env bash\n\
             case \" $* \" in *' --list '*) {list_fault}\nexec '{bin}' \"$@\" ;; esac\n{run}",
            bin = binary.display(),
        ),
    );
    boss_testing::write_exec(
        &tree.dir.join("bin/cargo"),
        &format!(
            "#!/usr/bin/env bash\n\
             case \" $* \" in *' --no-run '*) printf '%s\\n' \
             '{{\"reason\":\"compiler-artifact\",\"package_id\":\"path+file:///f#fixture@0.1.0\",\
             \"manifest_path\":\"{dir}/Cargo.toml\",\"target\":{{\"kind\":[\"test\"],\
             \"name\":\"group\",\"src_path\":\"{dir}/group.rs\"}},\"profile\":{{\"test\":true}},\
             \"executable\":\"{listed}\"}}'; exit 0 ;; esac\n\
             echo \"cargo was asked to run a test: $*\" >&2\nexit 97\n",
            dir = tree.dir.display(),
            listed = listed.display(),
        ),
    );
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh")).expect("read gate");
    let runner = gate
        .split("tree_wide_unreported() {")
        .nth(1)
        .expect("coverage function")
        .split("# The refusal above,")
        .next()
        .expect("runner end");
    let records = members
        .iter()
        .map(|member| format!("'fixture test:group {member}'"))
        .collect::<Vec<_>>()
        .join(" ");
    let script = tree.dir.join("run.sh");
    boss_testing::write_file(
        &script,
        &format!(
            "#!/usr/bin/env bash\nset -uo pipefail\n\
             tree_wide_unreported() {{{runner}\nrun_declared_pins 'reader test' {grouping} {records}\n"
        ),
    );
    Command::new("bash")
        .arg(script)
        // The gate runs from its repo root, where a `whole` run finds
        // infra/cargo-test-wide.sh; the tree carries it (`Tree::with`).
        .current_dir(&tree.tree)
        .env(
            "PATH",
            format!(
                "{}:{}",
                tree.dir.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .env("CARGO_BUILD_JOBS", "1")
        .output()
        .expect("run the declared-pin runner with native libtest")
}

#[test]
fn grouped_readers_select_exact_modules_with_native_libtest() {
    let out = native_group_run(&["root_tree_sh"], "module", ":");
    let rendered = text(&out);
    assert!(out.status.success(), "{rendered}");
    assert!(
        rendered.contains("test root_tree_sh::first ... ok"),
        "{rendered}"
    );
    assert!(
        rendered.contains("test root_tree_sh::second ... ok"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("test gcp_root_tree_sh::guarded ... ok"),
        "an unrelated suffix module ran: {rendered}"
    );

    for (members, grouping) in [
        (vec!["gcp_root_tree_sh"], "module"),
        (vec!["root_tree_sh", "gcp_root_tree_sh"], "module"),
        (vec!["group"], "module"),
        (vec!["root_tree_sh"], "whole"),
    ] {
        let out = native_group_run(&members, grouping, ":");
        assert!(out.status.success(), "{}", text(&out));
        assert!(
            text(&out).contains("test gcp_root_tree_sh::guarded ... ok"),
            "explicit selection and whole binaries retain the guarded test: {}",
            text(&out)
        );
    }
}

#[test]
fn grouped_readers_refuse_failed_empty_or_missing_native_inventory() {
    for fault in [
        "exit 23",
        "exit 0",
        "echo 'unread native inventory'; exit 0",
    ] {
        let out = native_group_run(&["root_tree_sh"], "module", fault);
        assert!(
            !out.status.success(),
            "inventory refusal must fail: {}",
            text(&out)
        );
        assert!(
            !text(&out).contains("test root_tree_sh::first ... ok"),
            "an unread inventory must run no selected test: {}",
            text(&out)
        );
    }
    let out = native_group_run(&["absent_module"], "module", ":");
    assert!(
        !out.status.success(),
        "a selected module with no tests tested nothing: {}",
        text(&out)
    );
    let out = native_group_run(&["root_tree_sh"], "module", "drop-result");
    assert!(
        !out.status.success(),
        "one passing sibling cannot cover a missing test result: {}",
        text(&out)
    );
    assert!(
        text(&out).contains("not seen passing: root_tree_sh::first"),
        "name the individual missing result: {}",
        text(&out)
    );
}

/// A PIN THAT DOES NOT SAY `pre-flight pin` IS THE GATE'S (backlog
/// 46e496d6): `--lint` neither builds nor runs it, in tests/ or in src/,
/// and says how many it left. Alone, it costs no build at all.
#[test]
fn a_tree_wide_pin_left_to_the_gate_is_counted_and_not_built() {
    const LEFT: &str = "crates/core/boss-testing/tests/a_gate_only_pin.rs";
    for (tag, pins, ran, left) in [
        (
            "beside",
            &[PIN][..],
            "boss-testing--test--a_declared_pin \n",
            "1 pre-flight pin(s); the other 2",
        ),
        ("alone", &[][..], "", "0 pre-flight pin(s); the other 2"),
    ] {
        let tree = Tree::with(&format!("left-{tag}"), pins, LISTING);
        boss_testing::write_file(&tree.tree.join(LEFT), gate_only_body());
        let other = tree.tree.join("crates/core/other");
        boss_testing::create_dir(&other.join("src"));
        boss_testing::write_file(&other.join("Cargo.toml"), "[package]\nname = \"other\"\n");
        boss_testing::write_file(
            &other.join("src/lib.rs"),
            "#[cfg(test)]\nmod tests {\n    // tree-wide pin — it reads a tree\n    #[test]\n    \
             fn reads_a_tree() {}\n}\n",
        );
        commit_all(&tree.tree, "two pins the gate keeps");
        let out = tree.run("--lint");
        let (t, log) = (text(&out), tree.cargo_log());
        assert_eq!(out.status.code(), Some(0), "{tag}:\n{t}");
        assert_eq!(
            tree.runs_log(),
            ran,
            "{tag}: only the marked pin runs:\n{t}"
        );
        assert!(
            !log.contains("a_gate_only_pin") && !log.contains("-p other"),
            "{tag}: a pin left to the gate is not built; cargo was asked:\n{log}"
        );
        assert_eq!(log.contains("--no-run"), !pins.is_empty(), "{tag}:\n{log}");
        assert!(
            t.contains(left) && t.contains("did NOT run and are the gate's"),
            "{tag}: the pre-flight says what it left to the gate:\n{t}"
        );
    }
}

/// THE MARKER NEEDS THE OTHER ONE. A pre-flight pin the gate does not run
/// would be a check with no gate behind it, and `--lint` skips it, so the
/// real tree may hold none. The scan must also find some.
#[test]
fn every_preflight_pin_is_a_tree_wide_pin() {
    let (wide, pre) = (
        gate_marker(TREE_WIDE_FILE_PATTERN),
        gate_marker(PREFLIGHT_PIN_FILE_PATTERN),
    );
    let mut found = 0;
    for tier in read_dirs(&repo_root().join("crates")) {
        for krate in read_dirs(&tier) {
            for f in rs_files(&krate.join("tests"), false) {
                let body = read(&f);
                if body.lines().any(|l| pre.is_match(l)) {
                    found += 1;
                    assert!(
                        body.lines().any(|l| wide.is_match(l)),
                        "{} says `pre-flight pin` and not `tree-wide pin`, so neither the gate \
                         nor `--lint` runs it as a pin",
                        f.display()
                    );
                }
            }
        }
    }
    assert!(
        found > 0,
        "no pre-flight pin was found, so nothing was checked"
    );
}

/// THE DEFECT. `--lint` runs the declared pre-flight pin and no test that
/// declares nothing.
#[test]
fn lint_runs_every_declared_preflight_pin() {
    let tree = Tree::new("runs", false);
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "a passing pin is clean:\n{t}");
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("test -p boss-testing"))
            .collect::<Vec<_>>(),
        [ONE_BUILD.replace("{sels}", "--test a_declared_pin")],
        "the pin builds in the one Cargo build, with every feature its crate declares:\n{log}\n{t}"
    );
    assert_eq!(
        tree.runs_log(),
        "boss-testing--test--a_declared_pin \n",
        "and its binary runs once, out of that build:\n{t}"
    );
    assert!(
        !log.contains("a_plain_test"),
        "--lint runs the DECLARED set, not every test in the crate; cargo was asked:\n{log}"
    );
}

/// A MODEL-ONLY GATE BUILDS THE PINS IT RUNS (review ab9314ca F1). `--auto`
/// on a change of nothing but the agent CLIs' models skips the crates and
/// builds its reader tests once, then runs every tree-wide pin out of that
/// build. So the build holds every pin: the ones `--lint` leaves to the
/// gate, and the ones in a crate no reader lives in.
#[test]
fn a_model_only_gate_builds_every_pin_it_runs() {
    let tree = Tree::with("model-only-gate", &[PIN], LISTING);
    let put = |rel: &str, body: &str| {
        let path = tree.tree.join(rel);
        boss_testing::create_dir(path.parent().expect("a file has a parent"));
        boss_testing::write_file(&path, body);
    };
    // The scope self-test judges the real workspace's crates and has its
    // own test; this tree has none, so its one call is left out here.
    let gate = read(&tree.tree.join("infra/gate.sh"));
    let call = "\n    scope_self_test\n    cli_changes=";
    assert_eq!(gate.matches(call).count(), 1, "--auto's self-test call");
    put("infra/gate.sh", &gate.replace(call, "\n    cli_changes="));
    let selector = "infra/gate-runner/agent-cli-model-change.py";
    put(selector, &read(&repo_root().join(selector)));
    put(
        "crates/core/other/tests/a_gate_only_pin.rs",
        gate_only_body(),
    );
    let config = |name: &str| format!("infra/dev/cli/{name}");
    let names = ["codex-config.toml", "gemini-settings.json", "agents.json"].map(config);
    for (reader, path) in [
        "the_cli_agents_are_registrable_and_priced",
        "dev_session_sh",
        "the_cli_sessions_reach_their_doors",
    ]
    .iter()
    .zip(&names)
    {
        put(
            &format!("crates/core/boss-testing/tests/{reader}.rs"),
            &format!("#[test]\nfn t() {{\n    let _ = \"{path}\";\n}}\n"),
        );
    }
    let models = |model: &str| {
        put(&names[0], &format!("model = \"{model}\"\n"));
        put(&names[1], "{\"model\": {\"name\": \"g\"}}\n");
        put(
            &names[2],
            &format!(
                "[{{\"id\": \"agent-codex\", \"default_model\": \"{model}\"}}, \
                 {{\"id\": \"agent-gemini\", \"default_model\": \"g\"}}]\n"
            ),
        );
    };
    models("before");
    commit_all(&tree.tree, "main holds the agent CLI models");
    run_git(&tree.tree, &["checkout", "-q", "-b", "car"]);
    models("after");
    commit_all(&tree.tree, "the car moves one model");

    let out = tree.run("--auto");
    let (t, log, ran) = (text(&out), tree.cargo_log(), tree.runs_log());
    let receipt = std::fs::read_to_string(tree.dir.join("receipt.json"))
        .unwrap_or_else(|e| panic!("the gate wrote no receipt ({e}):\n{t}"));
    let receipt: serde_json::Value = serde_json::from_str(&receipt).expect("a JSON receipt");
    assert_eq!(receipt["agent_cli_models_only"], true, "{t}");
    for pin in [
        "boss-testing--test--a_declared_pin",
        "other--test--a_gate_only_pin",
        "boss-testing--test--dev_session_sh",
    ] {
        assert_eq!(
            ran.lines().filter(|run| run.starts_with(pin)).count(),
            1,
            "{pin} runs once; ran:\n{ran}\ncargo was asked:\n{log}\n{t}"
        );
    }
    let builds = log.lines().filter(|line| line.contains("--no-run"));
    assert_eq!(builds.count(), 1, "out of one build; asked:\n{log}\n{t}");
    // The fixture has no web tree, so the gate ends red on that alone.
    let failed = receipt["fails"].to_string();
    for check in ["pin build", "reader tests", "tree-wide pins"] {
        assert!(!failed.contains(check), "{check} is green: {failed}\n{t}");
    }
}

/// The one Cargo build of the tree-wide pins, as `cargo.log` records
/// it: `{sels}` is where the package and target selectors go.
const ONE_BUILD: &str = "test -p boss-testing {sels} --all-features --no-fail-fast --no-run \
     --message-format json-render-diagnostics";

/// THE ONE BUILD FITS ITS CONTAINER (backlog 99711220). Its test binaries
/// take up to 6.4 GiB of compiler each, so at the worker's 4 jobs three of
/// them together ended a 16 GiB worker, four times by 2026-12-26. The
/// build is told a width its memory holds, and what runs after it keeps
/// the width it had.
#[test]
fn the_pin_build_is_no_wider_than_its_memory_holds() {
    let body = format!(
        "echo \"jobs=${{CARGO_BUILD_JOBS:-unset}} $1\" >> \"${{0%/bin/cargo}}/jobs.log\"\n{LISTING}"
    );
    for (limit, width) in [("17179869184", "2"), ("max", "4")] {
        let tree = Tree::with(&format!("memory-{width}"), &[PIN], &body);
        tree.pin_exe("echo \"ran at ${CARGO_BUILD_JOBS:-unset}\" >> \"${0%/exe/*}/jobs.log\"\n");
        let file = tree.dir.join("memory.max");
        boss_testing::write_file(&file, &format!("{limit}\n"));
        let out = tree.run_with(
            "--lint",
            &[
                ("CARGO_BUILD_JOBS", "4"),
                ("WT_MEMORY_LIMIT_FILE", &file.display().to_string()),
            ],
        );
        let t = text(&out);
        assert_eq!(out.status.code(), Some(0), "{t}");
        let jobs = std::fs::read_to_string(tree.dir.join("jobs.log")).unwrap_or_default();
        let jobs: Vec<_> = jobs
            .lines()
            .filter(|l| l.ends_with(" test") || l.starts_with("ran at"))
            .collect();
        assert_eq!(
            jobs,
            [format!("jobs={width} test").as_str(), "ran at 4"],
            "limit {limit}:\n{t}"
        );
        assert_eq!(
            t.contains("the pin build runs 2 jobs wide, not 4"),
            width == "2",
            "a narrowed build says so, and only that:\n{t}"
        );
    }
}

/// A FAILED SHARED BUILD DOES NOT WIDEN THE NEXT ONE (review b13669b8, F1).
/// Its listing is handed to nobody, so each set below compiles its own —
/// the same test binaries in the same container, at the same width. Three
/// sets of one package each here, so four compiles in all.
#[test]
fn every_build_after_a_failed_shared_one_keeps_its_width() {
    let tree = all_three_sets("fallback-width");
    boss_testing::write_exec(
        &tree.dir.join("bin/cargo.listing"),
        &format!(
            "#!/usr/bin/env bash\n{}",
            LISTING.replace("${0%/bin/cargo}", "${0%/bin/cargo.listing}")
        ),
    );
    // Only the first `--no-run`, the shared one, fails.
    boss_testing::write_exec(
        &tree.dir.join("bin/cargo"),
        "#!/usr/bin/env bash\n\
         case \" $* \" in *' --no-run '*) ;; *) exit 0 ;; esac\n\
         log=\"${0%/bin/cargo}/jobs.log\"; first=; [ -e \"$log\" ] || first=1\n\
         echo \"built at ${CARGO_BUILD_JOBS:-unset}\" >> \"$log\"\n\
         [ -z \"$first\" ] || exit 101\n\
         bash \"$0.listing\" \"$@\"\n",
    );
    tree.pin_exe("echo \"ran at ${CARGO_BUILD_JOBS:-unset}\" >> \"${0%/exe/*}/jobs.log\"\n");
    let file = tree.dir.join("memory.max");
    boss_testing::write_file(&file, "17179869184\n");
    let out = tree.run_with(
        "--lint",
        &[
            ("CARGO_BUILD_JOBS", "4"),
            ("WT_MEMORY_LIMIT_FILE", &file.display().to_string()),
        ],
    );
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "the shared build's failure still reds the run:\n{t}"
    );
    let log = std::fs::read_to_string(tree.dir.join("jobs.log")).unwrap_or_default();
    let lines = |prefix: &str| -> Vec<String> {
        log.lines()
            .filter_map(|l| l.strip_prefix(prefix).map(str::to_string))
            .collect()
    };
    assert_eq!(
        lines("built at "),
        ["2", "2", "2", "2"],
        "the shared build, then each set's own:\n{log}\n{t}"
    );
    assert_eq!(
        lines("ran at "),
        ["4", "4", "4", "4"],
        "the runs keep the width they had:\n{log}\n{t}"
    );
}

/// ONE BUILD, IN ONE FEATURE RESOLUTION (backlog e06ae1eb). Measured
/// 2026-11-27 over 11 retained gate logs: a scoped car gate's tree-wide
/// pins took 5-10 min against about 1 on a train, because each pin
/// package was its own `cargo test -p <crate> --all-features`, and Cargo
/// unifies features over the packages ONE command names — so every
/// package's command resolved the shared core crates differently and
/// rebuilt them (boss-core 4 times in 13 commands on gate e60e7563).
/// Now one `--no-run` names every pin package and target, and each
/// pin's binary runs out of that build: no second `cargo test`, which
/// would resolve for its one package and build again.
#[test]
fn the_tree_wide_pins_build_once_in_one_feature_resolution() {
    let tree = Tree::with("one-resolution", &[PIN], LISTING);
    let other = tree.tree.join("crates/core/other");
    boss_testing::create_dir(&other.join("tests"));
    boss_testing::write_file(&other.join("Cargo.toml"), "[package]\nname = \"other\"\n");
    boss_testing::write_file(&other.join("tests/other_pin.rs"), preflight_body());
    commit_all(&tree.tree, "a second package with a pin");
    let out = tree.run("--lint");
    let t = text(&out);
    let log = tree.cargo_log();
    assert_eq!(out.status.code(), Some(0), "{t}\n{log}");
    let tests: Vec<_> = log.lines().filter(|l| l.starts_with("test ")).collect();
    assert_eq!(
        tests,
        [ONE_BUILD.replace("{sels}", "-p other --test a_declared_pin --test other_pin")],
        "every pin package and target in ONE build, and no cargo test after it:\n{log}\n{t}"
    );
    let mut runs: Vec<_> = tree.runs_log().lines().map(str::to_string).collect();
    runs.sort();
    assert_eq!(
        runs,
        [
            "boss-testing--test--a_declared_pin ",
            "other--test--other_pin ",
        ],
        "each pin runs from that build — and a target the \
         build made only because Cargo applies a selector to every package runs nothing:\n{t}"
    );
    assert!(
        t.contains("one feature resolution"),
        "the log says the pins were built once, together:\n{t}"
    );
}

#[test]
fn grouped_pins_build_and_run_once_without_selecting_a_neighbour() {
    let second = "crates/core/boss-testing/tests/another_pin.rs";
    let tree = Tree::with("grouped", &[PIN, second], LISTING);
    // The group also holds a pin left to the gate: same binary, not run.
    boss_testing::write_file(
        &tree
            .tree
            .join("crates/core/boss-testing/tests/a_gate_only_pin.rs"),
        gate_only_body(),
    );
    native_target(
        &tree,
        "group",
        "mod a_declared_pin { #[test] fn t() {} }\nmod another_pin { #[test] fn t() {} }\n\
         mod a_gate_only_pin { #[test] fn t() {} }\n",
    );
    tree.pin_exe(NATIVE_TARGETS);
    let crate_dir = tree.tree.join("crates/core/boss-testing");
    boss_testing::create_dir(&crate_dir.join("tests/groups"));
    boss_testing::write_file(
        &crate_dir.join("Cargo.toml"),
        "[package]\nname=\"boss-testing\"\nautotests=false\n[[test]]\nname=\"group\"\npath=\"tests/groups/group.rs\"\n[[test]]\nname=\"a_plain_test\"\n",
    );
    boss_testing::write_file(
        &crate_dir.join("tests/groups/group.rs"),
        "#[path = \"../a_declared_pin.rs\"]\nmod a_declared_pin;\n#[path = \"../a_gate_only_pin.rs\"]\nmod a_gate_only_pin;\n#[path = \"../another_pin.rs\"]\nmod another_pin;\n",
    );
    run_git(&tree.tree, &["add", "."]);
    run_git(
        &tree.tree,
        &[
            "-c",
            "user.email=preflight-pins@test",
            "-c",
            "user.name=preflight-pins",
            "commit",
            "-q",
            "-m",
            "group the two fixture pins",
        ],
    );
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    assert!(out.status.success(), "{}", text(&out));
    let invocations: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("test -p boss-testing"))
        .collect();
    assert_eq!(
        invocations,
        [ONE_BUILD.replace("{sels}", "--test group")],
        "the two pins share one Cargo selector, so it builds once: {log}"
    );
    assert_eq!(
        tree.runs_log(),
        "boss-testing--test--group --list\n\
         boss-testing--test--group --exact a_declared_pin::t another_pin::t\n",
        "and its binary runs once, the marked pins only: {log}"
    );
    assert!(!log.contains("a_plain_test"), "{log}");
    let rendered = text(&out);
    assert!(
        rendered
            .lines()
            .any(|line| line.contains("pre-flight pin run")
                && line.contains("test:group")
                && line.contains("a_declared_pin")
                && line.contains("another_pin")),
        "one grouped run labels its target AND every pin member: {rendered}"
    );
}

#[test]
fn unread_group_membership_refuses_before_any_pin_is_built() {
    let tree = Tree::new("unread-group", false);
    let crate_dir = tree.tree.join("crates/core/boss-testing");
    boss_testing::write_file(
        &crate_dir.join("Cargo.toml"),
        "[package]\nname=\"boss-testing\"\nautotests=false\n[[test]]\nname=\"a_declared_pin\"\n",
    );
    // a_plain_test.rs still exists but has no owner. Empty discovery
    // must be a refusal, not a green that quietly omitted the pins.
    run_git(&tree.tree, &["add", "."]);
    run_git(
        &tree.tree,
        &[
            "-c",
            "user.email=preflight-pins@test",
            "-c",
            "user.name=preflight-pins",
            "commit",
            "-q",
            "-m",
            "omit a fixture source",
        ],
    );
    let out = tree.run("--lint");
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("unread integration packaging"),
        "{}",
        text(&out)
    );
    assert!(
        !tree
            .cargo_log()
            .lines()
            .any(|line| line.starts_with("test ")),
        "{}",
        tree.cargo_log()
    );
}

/// THE CONTROL, AND THE VERDICT. A failing pin fails `--lint`, named.
#[test]
fn a_failing_tree_wide_pin_fails_the_preflight() {
    let tree = Tree::new("fails", true);
    let out = tree.run("--lint");
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a red pin must red the pre-flight, or a gate learns it instead:\n{t}"
    );
    assert!(
        t.contains("GATE FAIL: pre-flight pins"),
        "the failed check must be named:\n{t}"
    );
}

/// `--quick` stays build-free: it compiles nothing, so it runs no pin.
#[test]
fn quick_runs_no_pin() {
    let tree = Tree::new("quick", false);
    let out = tree.run("--quick");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        !tree.cargo_log().contains("a_declared_pin"),
        "--quick compiles nothing; cargo was asked:\n{}",
        tree.cargo_log()
    );
}

// ---------------------------------------------------------------------
// CRATE PINS: the implied crates' declared in-crate pins (backlog e2d091f7)
// ---------------------------------------------------------------------
//
// Measured on gate 1a44704a (2026-10-18): a car added a 22nd machine
// filing site in boss-dispatcher-handlers, `--lint` passed, and the gate
// went red on `lane_pin::every_backlog_item_this_crate_files_stamps_an_input_lane`
// — a unit test that counts its own crate's sites, so no tree-wide pin,
// and `--lint` ran none of the crate's tests. The repair cost a second
// gate. A test that reads only its own crate's source now declares
// itself with a `// crate pin` line above it, and `--lint` runs the
// declared crate pins of exactly the crates the tree implies.

/// The marked crate and the unmarked one beside it; `fixture` is the one
/// the car changes.
const FIXTURE_LIB: &str = "crates/core/fixture/src/lib.rs";
const OTHER_LIB: &str = "crates/core/other/src/lib.rs";

/// The tree with two crates, each declaring one crate pin beside an
/// undeclared test, committed on `main`; then a `car` branch whose one
/// commit changes `fixture` alone.
fn crate_pin_tree(tag: &str, cargo_body: &str) -> Tree {
    let tree = Tree::with(tag, &[], cargo_body);
    let lib = |pin: &str| {
        format!(
            "#[cfg(test)]\nmod lane_pin {{\n    /// It counts this crate's sites.\n    \
             // crate pin — it reads this crate's own source\n    #[test]\n    fn {pin}() {{}}\n\n    \
             #[test]\n    fn an_unmarked_test() {{}}\n}}\n"
        )
    };
    for (krate, pin) in [
        ("fixture", "every_site_is_counted"),
        ("other", "other_crate_pin"),
    ] {
        boss_testing::create_dir(&tree.tree.join(format!("crates/core/{krate}/src")));
        boss_testing::write_file(
            &tree.tree.join(format!("crates/core/{krate}/Cargo.toml")),
            &format!("[package]\nname = \"{krate}\"\n"),
        );
        let path = if krate == "fixture" {
            FIXTURE_LIB
        } else {
            OTHER_LIB
        };
        boss_testing::write_file(&tree.tree.join(path), &lib(pin));
    }
    commit_all(&tree.tree, "two crates, one crate pin each");
    run_git(&tree.tree, &["checkout", "-q", "-b", "car"]);
    let changed = format!("// the car's change\n{}", lib("every_site_is_counted"));
    boss_testing::write_file(&tree.tree.join(FIXTURE_LIB), &changed);
    commit_all(&tree.tree, "the car changes fixture");
    tree
}

fn commit_all(dir: &Path, message: &str) {
    run_git(dir, &["add", "."]);
    run_git(
        dir,
        &[
            "-c",
            "user.email=preflight-pins@test",
            "-c",
            "user.name=preflight-pins",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

/// THE DEFECT. The car changes `fixture`, so `--lint` runs fixture's
/// declared crate pin, as a filter on the binary that owns it — and not
/// the undeclared test beside it, nor the pin of a crate it did not touch.
#[test]
fn lint_runs_the_declared_crate_pins_of_the_implied_crates() {
    let tree = crate_pin_tree("crate-pins", LISTING);
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a passing crate pin is clean:\n{log}\n{t}"
    );
    assert_eq!(
        tree.runs_log(),
        "fixture--lib--lib every_site_is_counted\n",
        "--lint runs the DECLARED pins of the IMPLIED crates only, each a filter on the \
         binary that owns it:\n{log}\n{t}"
    );
    assert!(
        !log.contains("-p other"),
        "a crate the car did not touch is not built; cargo was asked:\n{log}"
    );
    assert!(
        t.lines()
            .any(|l| l.starts_with("pre-flight: 1 crate pin(s) in fixture")
                && l.contains("every_site_is_counted")),
        "the pre-flight names the crate pins it runs, so a builder knows what the gate adds:\n{t}"
    );
}

/// THE CONTROL, AND THE VERDICT. A failing crate pin reds `--lint`, by name.
#[test]
fn a_failing_crate_pin_fails_the_preflight_by_name() {
    let tree = crate_pin_tree("crate-pin-fails", LISTING);
    tree.pin_exe("echo 'test lane_pin::every_site_is_counted ... FAILED'; exit 101\n");
    let out = tree.run("--lint");
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a red crate pin must red the pre-flight, or a gate learns it instead:\n{t}"
    );
    assert!(
        t.contains("GATE FAIL: crate pins"),
        "the failed check is named:\n{t}"
    );
    assert!(
        t.lines().any(|l| l.starts_with("gate: crate pin")
            && l.contains("failed")
            && l.contains("every_site_is_counted")),
        "the runner names the crate pin that failed:\n{t}"
    );
}

// ---------------------------------------------------------------------
// READER TESTS, A tests/ CRATE PIN, AND THE WEB UNIT SUITE (backlog 136d6b5b)
// ---------------------------------------------------------------------
//
// Three reds on 2026-11-20 after a clean `--lint`: estate.test.ts read a
// workflow row's terminals (gate b9239f53) and `--lint` ran no web test;
// a boss-dispatcher-handlers lib test read infra/dev/factory-loop.sh
// (6cca2a8f) and `--lint` compiled it and never ran it; and
// a_test_that_signals_a_child_starts_it_with_default_signals walked
// boss-testing's tests/ (c879eef5), which the crate-pin scan never read.
// So `--lint` now runs the tests that read a changed file, a tests/ file
// declared `//! crate pin`, and apps/web's unit suite on every tree.

/// What a test reads `<path>` with: the `.join(` idiom the index counts.
fn reads(path: &str) -> String {
    format!("std::fs::read_to_string(boss_testing::repo_root().join(\"{path}\"))")
}

/// Crate `fixture` with `lib` as src/lib.rs and `tests` under tests/,
/// committed on `main` beside infra/x.sh and infra/y.sh; then a `car`
/// branch whose one commit changes `changed`.
fn reader_tree(tag: &str, lib: &str, tests: &[(&str, String)], changed: &str) -> Tree {
    let tree = Tree::with(tag, &[], LISTING);
    let krate = tree.tree.join("crates/core/fixture");
    boss_testing::create_dir(&krate.join("src"));
    boss_testing::create_dir(&krate.join("tests"));
    boss_testing::write_file(&krate.join("Cargo.toml"), "[package]\nname = \"fixture\"\n");
    boss_testing::write_file(&krate.join("src/lib.rs"), lib);
    for (name, body) in tests {
        let file = krate.join(format!("tests/{name}.rs"));
        if let Some(parent) = file.parent() {
            boss_testing::create_dir(parent);
        }
        boss_testing::write_file(&file, body);
    }
    for script in ["infra/x.sh", "infra/y.sh"] {
        boss_testing::write_file(&tree.tree.join(script), "#!/usr/bin/env bash\nexit 0\n");
    }
    commit_all(&tree.tree, "a crate whose tests read infra/x.sh");
    run_git(&tree.tree, &["checkout", "-q", "-b", "car"]);
    let path = tree.tree.join(changed);
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    boss_testing::write_file(&path, &format!("{before}// the car's change\n"));
    commit_all(&tree.tree, "the car changes one file");
    tree
}

/// THE DEFECT (gate 6cca2a8f). A src/ test that reads a changed file is
/// run by `--lint`, as a filter on the binary that owns it — and the
/// test beside it is not. THE CONTROL: the same tree with another file
/// changed runs neither.
#[test]
fn lint_runs_a_src_test_that_reads_a_changed_file_and_only_then() {
    let lib = format!(
        "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn reads_the_script() {{\n        let _ = {};\n    }}\n\n    \
         #[test]\n    fn reads_nothing() {{}}\n}}\n",
        reads("infra/x.sh")
    );
    let tree = reader_tree("reader-runs", &lib, &[], "infra/x.sh");
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    assert_eq!(
        tree.runs_log(),
        "fixture--lib--lib reads_the_script\n",
        "--lint runs the test that reads infra/x.sh, by name, on the binary that owns it, \
         and only that test:\n{log}\n{t}"
    );
    assert!(
        t.lines()
            .any(|l| l == "pre-flight: 1 reader test(s) of the changed files: reads_the_script"),
        "the pre-flight names the readers it runs:\n{t}"
    );
    assert!(t.contains("reader test run 1/1"), "{t}");

    let control = reader_tree("reader-control", &lib, &[], "infra/y.sh");
    let out = control.run("--lint");
    let log = control.cargo_log();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        control.runs_log().is_empty() && !log.contains("--no-run"),
        "no test reads infra/y.sh, so no reader is built or run; cargo was asked:\n{log}"
    );
}

/// THE DATABASE GUARD carries over to the derived set. A reader that
/// names a test database is NAMED and not run — in src/ by its own body,
/// or by a database test its name is a substring of (a `cargo test`
/// filter would run that one too), and in tests/ by its file — because
/// on the dev pod 127.0.0.1 may be production. The clean readers run.
#[test]
fn a_reader_that_names_a_test_database_is_named_and_not_run() {
    let lib = format!(
        "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn script_reader() {{\n        let _ = {r};\n    }}\n\n    \
         #[tokio::test]\n    async fn database_reader() {{\n        let _db = {DB}::new();\n        let _ = {r};\n    }}\n\n    \
         #[test]\n    fn sibling() {{\n        let _ = {r};\n    }}\n\n    \
         #[test]\n    fn sibling_on_a_database() {{\n        let _db = {DB}::new();\n    }}\n}}\n",
        r = reads("infra/x.sh")
    );
    let tests = [
        (
            "clean_reader",
            "#[test]\nfn t() {\n    let _ = std::fs::read_to_string(\"infra/x.sh\");\n}\n"
                .to_string(),
        ),
        (
            "db_reader",
            format!(
                "#[test]\nfn t() {{\n    let _db = {DB}::new();\n    let _ = std::fs::read_to_string(\"infra/x.sh\");\n}}\n"
            ),
        ),
    ];
    let tree = reader_tree("reader-db", &lib, &tests, "infra/x.sh");
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    let runs = tree.runs_log();
    assert!(
        runs.lines().any(|l| l == "fixture--lib--lib script_reader"),
        "the clean src/ reader runs:\n{runs}"
    );
    assert!(
        runs.lines().any(|l| l == "fixture--test--clean_reader "),
        "the clean tests/ reader runs as its whole target:\n{runs}"
    );
    for held in ["database_reader", "sibling", "db_reader"] {
        assert!(
            !runs.contains(held) && !log.contains(held),
            "{held} names a test database (or shares a filter with one), so --lint must not \
             run it; cargo was asked:\n{log}\nand these ran:\n{runs}"
        );
    }
    let named = t
        .lines()
        .find(|l| l.starts_with("pre-flight: reader test(s) of the changed files NOT run here"))
        .unwrap_or_else(|| panic!("the held readers are named, never dropped in silence:\n{t}"));
    for held in ["database_reader", "sibling", "db_reader"] {
        assert!(
            named.contains(held),
            "{held} is named as still the gate's: {named}"
        );
    }
}

/// THE HOLD READS THE MODULE TREE THE BINARY COMPILES (review 21afdc6d
/// of car 96257580). The first form read a tests/ reader's `mod x;` as
/// tests/x.rs or tests/x/** only, so a reader whose
/// `#[path = "support/db.rs"] mod helper;` opened a test database ran as
/// clean. A database opened through a `#[path]` module, through a
/// `#[path]` two modules down, or through one inside an inline
/// `mod x { … }` block is held as one opened in the file itself; a
/// module whose file this map cannot find is held too, by name, because
/// a module it did not read is one it cannot call clean. THE CONTROL: a
/// `#[path]` module that opens nothing still runs.
#[test]
fn a_reader_whose_path_module_opens_a_test_database_is_named_and_not_run() {
    let read = "    let _ = std::fs::read_to_string(\"infra/x.sh\");\n";
    let opens = format!("pub fn open() {{\n    let _db = {DB}::new();\n}}\n");
    let tests = [
        (
            "path_reader",
            format!(
                "#[path = \"support/db.rs\"]\nmod helper;\n\n#[test]\nfn t() {{\n    helper::open();\n{read}}}\n"
            ),
        ),
        ("support/db", opens.clone()),
        (
            "nested_reader",
            format!("mod deep;\n\n#[test]\nfn t() {{\n    deep::db::open();\n{read}}}\n"),
        ),
        (
            "deep/mod",
            "#[path = \"../support/db.rs\"]\npub mod db;\n".to_string(),
        ),
        (
            "inline_reader",
            format!(
                "mod inline {{\n    #[path = \"db.rs\"]\n    pub mod db;\n}}\n\n#[test]\nfn t() {{\n    inline::db::open();\n{read}}}\n"
            ),
        ),
        ("inline/db", opens),
        (
            "unread_reader",
            format!(
                "#[path = \"support/missing.rs\"]\nmod gone;\n\n#[test]\nfn t() {{\n{read}}}\n"
            ),
        ),
        (
            "path_clean",
            format!(
                "#[path = \"support/clean.rs\"]\nmod helper;\n\n#[test]\nfn t() {{\n    helper::f();\n{read}}}\n"
            ),
        ),
        ("support/clean", "pub fn f() {}\n".to_string()),
    ];
    let tree = reader_tree(
        "reader-path-module",
        "pub fn f() {}\n",
        &tests,
        "infra/x.sh",
    );
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    assert_eq!(
        tree.runs_log(),
        "fixture--test--path_clean \n",
        "a #[path] module that opens nothing does not hold its reader, and no other \
         reader runs:\n{log}\n{t}"
    );
    for held in [
        "path_reader",
        "nested_reader",
        "inline_reader",
        "unread_reader",
    ] {
        assert!(
            !log.contains(held),
            "{held} compiles in a module that opens a test database, or one this map cannot \
             read, so --lint must not run it; cargo was asked:\n{log}\n{t}"
        );
    }
    let named = t
        .lines()
        .find(|l| l.starts_with("pre-flight: reader test(s) of the changed files NOT run here"))
        .unwrap_or_else(|| panic!("the held readers are named, never dropped in silence:\n{t}"));
    for held in ["path_reader", "nested_reader", "inline_reader"] {
        assert!(
            named.contains(held),
            "{held} is named as still the gate's: {named}"
        );
    }
    let unread = t
        .lines()
        .find(|l| {
            l.starts_with("pre-flight: reader test(s) whose module tree this map cannot read")
        })
        .unwrap_or_else(|| panic!("a module this map cannot read holds its reader, by name:\n{t}"));
    assert!(
        unread.contains("unread_reader") && unread.contains("tests/support/missing.rs"),
        "the unread reader and the module it declares are named: {unread}"
    );
}

/// THE HOLD IS READ AS CODE, NOT AS TEXT (gate a5e9a782). The first
/// form held any reader whose text held the word, and so held gate_sh.rs
/// — the main reader of infra/gate.sh — because its doc comments and
/// its assert messages talk about the database; `--lint` passed and the
/// gate went red on it. A reader that only MENTIONS the database — in a
/// comment, a string, a string continued over a line, a raw string, a
/// block comment, after a `'"'` char literal that must not open a
/// string — runs, in tests/ and in src/. THE CONTROL: the reader beside
/// it that opens one in code is still held.
#[test]
fn a_reader_that_only_mentions_a_test_database_runs() {
    let lib = format!(
        "#[cfg(test)]\nmod tests {{\n    #[test]\n    fn mentions_in_a_string() {{\n        \
         let _ = \"{DB}::new() is not called here\";\n        let _ = {r};\n    }}\n}}\n",
        r = reads("infra/x.sh")
    );
    let mentions = format!(
        r##"//! It names {DB} in prose, the way gate_sh.rs does.

/// `{DB}::new` is how a database test opens one; this one does not.
#[test]
fn t() {{
    let quote = '"'; let said = "{DB}::new()";
    let message = "constructs no {DB} — the \
                   {DB}::new() continuation";
    let raw = r#"let _db = {DB}::new(); "quoted" boss_testing::test_db::x"#;
    /* {DB}::new() in a block comment */
    let _ = (quote, said, message, raw);
    let _ = std::fs::read_to_string("infra/x.sh");
}}
"##
    );
    let opens = format!(
        "/// The control: this one opens a database in code.\n#[test]\nfn t() {{\n    \
         let _db = {DB}::new();\n    let _ = std::fs::read_to_string(\"infra/x.sh\");\n}}\n"
    );
    let tests = [("mentions", mentions), ("opens", opens)];
    let tree = reader_tree("reader-mentions", &lib, &tests, "infra/x.sh");
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    let runs = tree.runs_log();
    assert!(
        runs.lines().any(|l| l == "fixture--test--mentions "),
        "a tests/ reader that only names the database in prose and strings runs, as \
         gate_sh.rs must; these ran:\n{runs}\n{t}"
    );
    assert!(
        runs.lines()
            .any(|l| l == "fixture--lib--lib mentions_in_a_string"),
        "a src/ reader that names the database in a string runs:\n{runs}\n{t}"
    );
    assert!(
        !log.contains("--test opens") && !runs.contains("opens"),
        "the control opens a database in code, so it is neither built nor run:\n{log}\n{runs}"
    );
    let named = t
        .lines()
        .find(|l| l.starts_with("pre-flight: reader test(s) of the changed files NOT run here"))
        .unwrap_or_else(|| panic!("the control is named as still the gate's:\n{t}"));
    assert!(named.contains("opens"), "{named}");
    assert!(
        !named.contains("mentions"),
        "a mention is not a database: {named}"
    );
}

/// CASE 3 (gate c879eef5). A tests/ file declared `//! crate pin` runs
/// whole when the tree implies its crate, and not otherwise; the plain
/// tests/ file beside it does not.
#[test]
fn a_tests_file_crate_pin_runs_when_its_crate_is_implied() {
    let tests = [
        (
            "walks_its_tests",
            "//! crate pin — it walks this crate's tests/\n#[test]\nfn t() {}\n".to_string(),
        ),
        ("plain", "#[test]\nfn t() {}\n".to_string()),
    ];
    let lib = "pub fn f() {}\n";
    let tree = reader_tree(
        "crate-pin-file",
        lib,
        &tests,
        "crates/core/fixture/src/lib.rs",
    );
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    assert_eq!(
        tree.runs_log(),
        "fixture--test--walks_its_tests \n",
        "the declared tests/ crate pin runs as its whole target:\n{log}\n{t}"
    );
    assert!(!log.contains("--test plain"), "{log}");
    assert!(
        t.lines()
            .any(|l| l.starts_with("pre-flight: 1 crate pin(s) in fixture: walks_its_tests")),
        "{t}"
    );

    let control = reader_tree("crate-pin-file-control", lib, &tests, "infra/y.sh");
    let out = control.run("--lint");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out));
    assert!(
        !control.cargo_log().contains("walks_its_tests"),
        "fixture is not implied, so its crate pin does not run:\n{}",
        control.cargo_log()
    );
}

/// A car that owes all three sets at once: boss-testing's tree-wide pin,
/// `fixture`'s crate pin, and two readers of the infra/x.sh it changes.
fn all_three_sets(tag: &str) -> Tree {
    let lib = format!(
        "#[cfg(test)]\nmod tests {{\n    // crate pin — it reads this crate's own source\n    \
         #[test]\n    fn counts_its_sites() {{}}\n\n    #[test]\n    fn reads_the_script() {{\n        \
         let _ = {};\n    }}\n}}\n",
        reads("infra/x.sh")
    );
    let tests = [(
        "a_reader",
        "#[test]\nfn t() {\n    let _ = std::fs::read_to_string(\"infra/x.sh\");\n}\n".to_string(),
    )];
    let tree = reader_tree(tag, &lib, &tests, "infra/x.sh");
    boss_testing::write_file(&tree.tree.join(PIN), preflight_body());
    boss_testing::write_file(
        &tree.tree.join(FIXTURE_LIB),
        &format!("// the car's change\n{lib}"),
    );
    commit_all(&tree.tree, "the car changes the crate and adds a pin too");
    tree
}

/// ONE BUILD FOR THE WHOLE PRE-FLIGHT (backlog 0ce148fc). The tree-wide
/// pins already built once (e06ae1eb); the crate pins and the reader
/// tests still built per package after them, and each `cargo test -p
/// <crate>` resolved the shared crates' features for that one package and
/// compiled them again — 164 of the 174 units those builds compiled on
/// 2026-12-12 were ones the pins' build had already made under other
/// features. So one `--no-run` names all three sets, and every one of
/// them still runs, out of that build.
#[test]
fn the_crate_pins_and_readers_run_out_of_the_tree_wide_pins_build() {
    let tree = all_three_sets("one-build");
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}\n{t}");
    let tests: Vec<_> = log.lines().filter(|l| l.starts_with("test ")).collect();
    assert_eq!(
        tests,
        [ONE_BUILD.replace(
            "{sels}",
            "-p fixture --lib --test a_declared_pin --test a_reader"
        )],
        "one cargo test for all three sets, and none after it:\n{log}\n{t}"
    );
    let mut runs: Vec<_> = tree.runs_log().lines().map(str::to_string).collect();
    runs.sort();
    assert_eq!(
        runs,
        [
            "boss-testing--test--a_declared_pin ",
            "fixture--lib--lib counts_its_sites",
            "fixture--lib--lib reads_the_script",
            "fixture--test--a_reader ",
        ],
        "every test the three sets select runs once, and nothing else:\n{t}"
    );
    for check in ["pin build", "pre-flight pins", "crate pins", "reader tests"] {
        assert!(
            t.contains(&format!("::group::gate: {check}\n")),
            "{check} is its own check, timed and named apart:\n{t}"
        );
    }
}

/// A PIN IS READ OFF LIBTEST'S OWN STREAM (backlog 7ccaf680). A test that
/// writes to stderr itself is not captured, and while the two streams
/// shared a file its text could land inside another test's result line:
/// a pin that passed read as not seen, and the pre-flight went red. Its
/// text is still in the log.
#[test]
fn a_pin_is_seen_passing_beside_a_test_that_writes_to_stderr() {
    let tree = all_three_sets("stderr-beside");
    tree.pin_exe(
        "for a in \"$@\"; do printf 'test %s ... ' \"$a\"; echo 'said beside it' >&2; echo ok; \
         done; exit 0\n",
    );
    let out = tree.run("--lint");
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("test counts_its_sites ... ok"), "{log}");
    assert!(log.contains("said beside it"), "{log}");
}

/// THE REFUSALS, KEPT OVER THE SHARED BUILD. A selected test that left no
/// evidence of passing reds its OWN check by name: its target did not
/// build, the build said it was clean and listed no binary for it, or the
/// binary ran, exited 0 and never said `ok`. The sets beside it still run
/// — after a failed build too: real cargo stops at the first target that
/// does not compile and lists nothing after it, so a red shared build is
/// handed to nobody and each set builds its own.
#[test]
fn a_test_the_shared_build_did_not_run_is_refused_by_its_own_check() {
    for (tag, build, exe, red, named) in [
        (
            "unbuilt",
            "case \" $* \" in *' --test a_reader '*) exit 101 ;; esac\nbash \"$0.listing\" \"$@\"\n",
            "",
            &["pin build", "reader tests"][..],
            "a_reader (fixture test:a_reader) failed",
        ),
        (
            "unlisted",
            "bash \"$0.listing\" \"$@\" | grep -v -- '--a_reader\"'\nexit 0\n",
            "",
            &["reader tests"][..],
            "a_reader (fixture test:a_reader) failed",
        ),
        (
            "unreported",
            "bash \"$0.listing\" \"$@\"\n",
            "case \"$*\" in counts_its_sites) echo 'running 0 tests'; exit 0 ;; esac\n",
            &["crate pins"][..],
            "counts_its_sites (fixture lib) not seen passing: counts_its_sites",
        ),
    ] {
        let tree = all_three_sets(&format!("refused-{tag}"));
        // `LISTING` finds its tree from `$0`, so it keeps cargo's place.
        boss_testing::write_exec(
            &tree.dir.join("bin/cargo.listing"),
            &format!(
                "#!/usr/bin/env bash\n{}",
                LISTING.replace("${0%/bin/cargo}", "${0%/bin/cargo.listing}")
            ),
        );
        boss_testing::write_exec(
            &tree.dir.join("bin/cargo"),
            &format!(
                "#!/usr/bin/env bash\necho \"$*\" >> '{}'\n\
                 case \" $* \" in *' --no-run '*) ;; *) exit 0 ;; esac\n{build}",
                tree.dir.join("cargo.log").display()
            ),
        );
        tree.pin_exe(exe);
        let out = tree.run("--lint");
        let t = text(&out);
        assert_eq!(out.status.code(), Some(1), "{tag}:\n{t}");
        for check in ["pin build", "pre-flight pins", "crate pins", "reader tests"] {
            assert_eq!(
                t.contains(&format!("GATE FAIL: {check} ")),
                red.contains(&check),
                "{tag}: {check} — a check is red exactly when one of its own tests went \
                 unproven:\n{t}"
            );
        }
        assert!(t.contains(named), "{tag}: names {named}:\n{t}");
        let runs = tree.runs_log();
        for beside in [
            "boss-testing--test--a_declared_pin ",
            "fixture--lib--lib counts_its_sites",
        ] {
            assert!(
                runs.lines().any(|l| l == beside),
                "{tag}: {beside} still runs; these ran:\n{runs}\n{t}"
            );
        }
    }
}

/// A `pin-exe` body (`Tree::pin_exe`) that runs a REAL libtest binary
/// compiled beside it, `native-<the test target>`, with the arguments it
/// was handed. So `--list` answers the binary's own inventory and
/// `--exact` its own selection, the protocol run_declared_pins speaks
/// since backlog 6d6f438b: a stub that imitated substring filters
/// answered neither (review 8b15dbd5).
const NATIVE_TARGETS: &str = "exec \"${0%/exe/*}/native-$pin\" \"$@\"\n";

/// Compile `source` as the libtest binary NATIVE_TARGETS runs for the
/// Cargo test target `target`.
fn native_target(tree: &Tree, target: &str, source: &str) {
    let file = tree.dir.join(format!("native-{target}.rs"));
    boss_testing::write_file(&file, source);
    let built = Command::new("rustc")
        .args(["--test", "--edition=2024"])
        .arg(&file)
        .arg("-o")
        .arg(tree.dir.join(format!("native-{target}")))
        .output()
        .expect("compile a native libtest target");
    assert!(built.status.success(), "{}", text(&built));
}

/// A HYPHENATED PIN FILE IS SELECTED BY ITS MODULE NAME (backlog
/// 27167d0f, review 818be8e1). A tests/ file grouped into a boss-testing
/// binary runs as the tests of that binary under its module, and Rust
/// names the module of `no-session-paths-proof.rs` `no_session_paths_proof`
/// (tests/groups/protocols_2.rs). The prefix was built from the file stem
/// as written, `no-session-paths-proof::`, which no test name carries: the
/// pin was refused on every tree that implied boss-testing, and its tests
/// never ran. Two controls ride with it: the plain test grouped beside the
/// pin stays out, and a hyphenated pin that IS its own target still runs
/// whole, because a Cargo target name keeps its hyphens.
#[test]
fn a_hyphenated_crate_pin_runs_under_its_rust_module_name() {
    let tree = Tree::with("crate-pin-hyphen", &[], LISTING);
    tree.pin_exe(NATIVE_TARGETS);
    native_target(
        &tree,
        "group",
        "mod a_hyphenated_pin { #[test] fn t() {} }\nmod a_plain_test { #[test] fn t() {} }\n",
    );
    native_target(&tree, "a-whole-pin", "#[test]\nfn t() {}\n");
    let krate = tree.tree.join("crates/core/boss-testing");
    boss_testing::create_dir(&krate.join("src"));
    boss_testing::create_dir(&krate.join("tests/groups"));
    boss_testing::write_file(
        &krate.join("Cargo.toml"),
        "[package]\nname=\"boss-testing\"\nautotests=false\n\
         [[test]]\nname=\"group\"\npath=\"tests/groups/group.rs\"\n\
         [[test]]\nname=\"a-whole-pin\"\n",
    );
    boss_testing::write_file(&krate.join("src/lib.rs"), "pub fn f() {}\n");
    for pin in ["a-hyphenated-pin", "a-whole-pin"] {
        boss_testing::write_file(
            &krate.join(format!("tests/{pin}.rs")),
            "//! crate pin — it walks this crate's tests/\n#[test]\nfn t() {}\n",
        );
    }
    boss_testing::write_file(
        &krate.join("tests/groups/group.rs"),
        "#[path = \"../a-hyphenated-pin.rs\"]\nmod a_hyphenated_pin;\n\
         #[path = \"../a_plain_test.rs\"]\nmod a_plain_test;\n",
    );
    commit_all(
        &tree.tree,
        "a hyphenated crate pin grouped beside a plain test, and one of its own",
    );
    run_git(&tree.tree, &["checkout", "-q", "-b", "car"]);
    boss_testing::write_file(
        &krate.join("src/lib.rs"),
        "// the car's change\npub fn f() {}\n",
    );
    commit_all(&tree.tree, "the car changes boss-testing");
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert!(
        t.contains("test a_hyphenated_pin::t ... ok"),
        "the pin's test is found under its RUST module name, `-` read as `_`, and runs:\n{log}\n{t}"
    );
    assert!(
        !t.contains("test a_plain_test::t ... ok"),
        "the selection keeps the undeclared test beside the pin out:\n{log}\n{t}"
    );
    let runs = tree.runs_log();
    assert!(
        runs.lines()
            .any(|l| l == "boss-testing--test--a-whole-pin ")
            && t.contains("test t ... ok"),
        "a hyphenated pin that IS its target runs as the whole binary:\n{runs}\n{t}"
    );
    assert!(
        runs.lines()
            .any(|l| l == "boss-testing--test--group --exact a_hyphenated_pin::t"),
        "the binary was asked for the native name, exactly; these ran:\n{runs}\n{t}"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "both pins pass, so the pre-flight is clean:\n{log}\n{t}"
    );
}

/// A tree with apps/web/package.json and NO node_modules, and a `bun`
/// that logs `<dir> <argv>` to `bun.log` and exits 1 for an install
/// when `install_fails`.
fn web_tree(tag: &str, install_fails: bool) -> (Tree, PathBuf) {
    let tree = Tree::with(tag, &[], "");
    boss_testing::create_dir(&tree.tree.join("apps/web"));
    boss_testing::write_file(&tree.tree.join("apps/web/package.json"), "{}\n");
    boss_testing::write_file(
        &tree.tree.join(".gitignore"),
        "scratch/\napps/web/node_modules/\n",
    );
    commit_all(&tree.tree, "a web app");
    let bun_log = tree.dir.join("bun.log");
    let fail = if install_fails {
        "[ \"$1\" = install ] && exit 1\n"
    } else {
        ""
    };
    boss_testing::write_exec(
        &tree.dir.join("bin/bun"),
        &format!(
            "#!/usr/bin/env bash\necho \"${{PWD##*/tree/}} $*\" >> '{}'\n{fail}exit 0\n",
            bun_log.display()
        ),
    );
    (tree, bun_log)
}

/// THE WEB HALF (gate b9239f53), ON A COLD WORKER (backlog cc02d175).
/// `--lint` runs apps/web's unit suite on every tree, after the gate's
/// own frozen install — so a fresh build worker, which has no
/// node_modules, passes its FIRST pre-flight instead of failing it at the
/// end and paying for a second (~36 min a builder, run 7a5fd426). An
/// install that fails is still a failed check, and no test runs after it.
#[test]
fn lint_installs_then_runs_the_web_unit_suite() {
    let (tree, bun_log) = web_tree("web-unit", false);
    let out = tree.run("--lint");
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a tree with no node_modules installs them and passes:\n{t}"
    );
    let ran = std::fs::read_to_string(&bun_log).unwrap_or_default();
    let lines: Vec<&str> = ran.lines().collect();
    let install = lines
        .iter()
        .position(|l| *l == "apps/web install --frozen-lockfile");
    let unit = lines.iter().position(|l| *l == "apps/web run test:unit");
    assert!(
        matches!((install, unit), (Some(i), Some(u)) if i < u),
        "--lint runs the gate's frozen install, then its `web unit` command, in apps/web; \
         bun was asked:\n{ran}\n{t}"
    );

    let (failing, bun_log) = web_tree("web-unit-install-fails", true);
    let out = failing.run("--lint");
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a failed install is a failed check, never a skip:\n{t}"
    );
    assert!(t.contains("GATE FAIL: web unit"), "{t}");
    let ran = std::fs::read_to_string(&bun_log).unwrap_or_default();
    assert!(
        !ran.contains("test:unit"),
        "no unit test runs over a failed install; bun was asked:\n{ran}"
    );
}

/// Two more declared pins, for the width tests below.
const PASSING: &str = "crates/core/boss-testing/tests/passing_pin.rs";
const FAILING: &str = "crates/core/boss-testing/tests/failing_pin.rs";

/// A pin binary (`Tree::pin_exe`) that waits up to 10 s for a second
/// pin's run to start, and fails as `ran alone` if none does — so a
/// runner that runs the pins one after another reds here instead of
/// passing slowly. The build (`LISTING`) answers at once. `then` runs
/// after the wait, with the pin's name in `$pin`.
fn concurrent_run(then: &str) -> String {
    format!(
        "started=\"${{0%/exe/*}}/started\"\n\
         mkdir -p \"$started\" && : > \"$started/$pin\"\n\
         for _ in $(seq 100); do set -- \"$started\"/*; [ $# -ge 2 ] && break; sleep 0.1; done\n\
         set -- \"$started\"/*\n\
         [ $# -ge 2 ] || {{ echo \"$pin ran alone: no other pin's run started within 10 s\"; exit 1; }}\n\
         {then}"
    )
}

/// THE SPEED (backlog 19347752). The pins are built once, then RUN
/// several at a time, as wide as cargo builds: measured 2026-10-18 the
/// serial run took 276 s warm on the dev pod, all but ~2 s of it the
/// binaries one after another.
#[test]
fn the_tree_wide_pins_run_at_the_same_time() {
    let tree = Tree::with("parallel", &[PIN, PASSING], LISTING);
    tree.pin_exe(&concurrent_run(""));
    let out = tree.run("--lint");
    let log = tree.cargo_log();
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(0),
        "at CARGO_BUILD_JOBS=2 the two pins must run at once — each one's run waits for \
         the other to start; cargo was asked:\n{log}\n{t}"
    );
    let builds: Vec<_> = log.lines().filter(|l| l.contains("--no-run")).collect();
    assert!(
        builds.len() == 1
            && builds[0].contains("--test a_declared_pin")
            && builds[0].contains("--test passing_pin"),
        "the crate's pins are BUILT once, together, before any runs; cargo was asked:\n{log}"
    );
}

/// THE VERDICT, KEPT. A pin that fails while another runs beside it
/// still fails the check, and the runner names it — not only cargo's
/// output somewhere above.
#[test]
fn a_failing_pin_run_in_parallel_still_fails_the_check_by_name() {
    let tree = Tree::with("parallel-fails", &[PASSING, FAILING], LISTING);
    tree.pin_exe(&concurrent_run(
        "[ \"$pin\" = failing_pin ] && { echo 'test t ... FAILED'; exit 101; }\n",
    ));
    let out = tree.run("--lint");
    let t = text(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a red pin must red the pre-flight when the pins run in parallel:\n{t}"
    );
    let named: Vec<_> = t
        .lines()
        .filter(|l| l.starts_with("gate: pre-flight pin") && l.contains("failed"))
        .collect();
    assert!(
        named.iter().any(|l| l.contains("failing_pin")),
        "the runner must name the pin that failed:\n{t}"
    );
    assert!(
        !named.iter().any(|l| l.contains("passing_pin")),
        "the pin that passed beside it is not named as failed:\n{t}"
    );
    assert!(
        t.contains("GATE FAIL: pre-flight pins"),
        "the failed check must be named:\n{t}"
    );
}

// ---------------------------------------------------------------------
// DATABASE-FREE: every pin `--lint` runs, as the gate finds and runs it
// ---------------------------------------------------------------------
//
// Review 306f1831 of car 10c9c7ab measured three ways the first form of
// this guard read less than `--lint` runs (backlog 1c03eeb0):
//
//   - it read only the top-level file carrying the header. A declared
//     tests/ pin is a whole test BINARY, and `mod x;` compiles x.rs or
//     x/mod.rs into it, so the reviewer's database opener in
//     tests/server_gate_scan/mod.rs — compiled into
//     every_service_mounts_the_machine_gate — left it green;
//   - it never read the src/ form of the marker, so the four unit
//     tests `tree_wide_pins` runs out of crate binaries were unguarded;
//   - it spelled the marker a second time, so a gate that changed its
//     pattern would have left this guard reading another set.
//
// So it now reads both markers out of infra/gate.sh, follows every
// module declaration from a tests/ pin, and reads every test a src/
// pin's filter runs. It reads TOKENS, not lines: a comment or a string
// that mentions the database type opens nothing, and a fixture can
// plant one without the guard reading the fixture's own source.
//
// WHAT IT DOES NOT FOLLOW: a call. A pin that calls a helper in a crate
// library which opens the database is not seen; the opener has to be
// named in the pin's own code. That is the boundary this guard holds.

/// The type a test opens its database through, spelled in two halves so
/// this file plants it in fixtures without naming it in its own code —
/// the workspace lint counts database-backed test files by the name.
const DB: &str = concat!("Test", "Db");

/// What one scan read and what it refused.
#[derive(Default)]
struct Scan {
    /// Declared tests/ pins: whole test binaries.
    file_pins: usize,
    /// Declared src/ pins: single tests run as a filter.
    src_pins: usize,
    /// Of those, the ones declared `// crate pin` (backlog e2d091f7):
    /// `--lint` runs them too, for the crates the tree implies.
    crate_pins: usize,
    /// Declared `//! crate pin` tests/ files (backlog 136d6b5b), counted
    /// in `file_pins` too: the same whole binary, run the same way.
    crate_pin_files: usize,
    offenders: Vec<String>,
}

/// A marker as infra/gate.sh spells it — the value of `<name>='<ERE>'`
/// — compiled for the one-line-at-a-time match grep gives it.
fn gate_marker(name: &str) -> regex::Regex {
    let value = tree_wide_pattern(name);
    regex::Regex::new(&value)
        .unwrap_or_else(|e| panic!("{name} in infra/gate.sh is not a regex: {value}: {e}"))
}

/// Every declared pin under `<root>/crates`, found as `tree_wide_pins`
/// finds it, and every one that names the database type in code it runs.
fn scan(root: &Path) -> Scan {
    let file_marker = gate_marker(TREE_WIDE_FILE_PATTERN);
    let test_marker = gate_marker(TREE_WIDE_TEST_PATTERN);
    let crate_marker = gate_marker(CRATE_PIN_TEST_PATTERN);
    let crate_file_marker = gate_marker(CRATE_PIN_FILE_PATTERN);
    let rel = |p: &Path| p.strip_prefix(root).unwrap_or(p).display().to_string();
    let mut scan = Scan::default();
    for tier in read_dirs(&root.join("crates")) {
        for krate in read_dirs(&tier) {
            // `crates/*/*/tests/*.rs`: the top level only, as the gate
            // globs — a tree-wide pin, or a whole-file crate pin
            // (backlog 136d6b5b), which `--lint` runs the same way.
            let mut pins = Vec::new();
            for f in rs_files(&krate.join("tests"), false) {
                let body = read(&f);
                let crate_pin = body.lines().any(|l| crate_file_marker.is_match(l));
                scan.crate_pin_files += usize::from(crate_pin);
                if crate_pin || body.lines().any(|l| file_marker.is_match(l)) {
                    pins.push(f);
                }
            }
            for pin in pins {
                scan.file_pins += 1;
                match module_tree(&pin) {
                    Ok(files) => scan.offenders.extend(
                        files
                            .iter()
                            .filter(|m| names_the_database(&tokens(m)))
                            .map(|m| {
                                if m == &pin {
                                    rel(&pin)
                                } else {
                                    format!("{}, through {}", rel(&pin), rel(m))
                                }
                            }),
                    ),
                    Err(why) => scan.offenders.push(format!("{}: {why}", rel(&pin))),
                }
            }
            // `crates/*/*/src/**.rs`: one test under each marker. The
            // gate runs it as `cargo test … -- <name>`, a SUBSTRING
            // filter, so every function in the crate whose name holds
            // the pin's runs too when it is a test — read them all.
            let src = rs_files(&krate.join("src"), true);
            let crate_pins: Vec<String> = src
                .iter()
                .flat_map(|f| pinned_tests(&read(f), &crate_marker))
                .collect();
            scan.crate_pins += crate_pins.len();
            let names: Vec<String> = src
                .iter()
                .flat_map(|f| pinned_tests(&read(f), &test_marker))
                .chain(crate_pins)
                .collect();
            scan.src_pins += names.len();
            if names.is_empty() {
                continue;
            }
            for f in &src {
                for (func, body) in functions(tokens(f)) {
                    if names.iter().any(|n| func.contains(n.as_str())) && names_the_database(&body)
                    {
                        scan.offenders.push(format!("{}: fn {func}", rel(f)));
                    }
                }
            }
        }
    }
    scan
}

/// The test under each src/ marker, picked as `tree_wide_pins`' awk
/// picks it: the first `fn <name>` on a non-comment line below it.
fn pinned_tests(body: &str, marker: &regex::Regex) -> Vec<String> {
    let mut want = false;
    let mut out = Vec::new();
    for line in body.lines() {
        if marker.is_match(line) {
            want = true;
        } else if want
            && !line.trim_start().starts_with("//")
            && let Some(name) = line
                .split("fn ")
                .nth(1)
                .map(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
                .and_then(|mut words| words.next())
                .filter(|n| !n.is_empty())
        {
            out.push(name.to_string());
            want = false;
        }
    }
    out
}

/// `pin` and every file a `mod x;` in it, or in a file it reaches,
/// compiles into its test binary — x.rs or x/mod.rs beside the module
/// that declares it, or the `#[path]` it names.
fn module_tree(pin: &Path) -> Result<Vec<PathBuf>, String> {
    let mut seen: Vec<PathBuf> = Vec::new();
    // A crate root, a mod.rs and a `#[path]` file own their directory;
    // any other x.rs declares its children under x/.
    let mut todo = vec![(pin.to_path_buf(), true)];
    while let Some((file, owns_dir)) = todo.pop() {
        if seen.contains(&file) {
            continue;
        }
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let children = if owns_dir {
            dir.clone()
        } else {
            dir.join(file.file_stem().unwrap_or_default())
        };
        declared_modules(tokens(&file), &children, &dir, &mut todo)
            .map_err(|why| format!("{why} (declared in {})", file.display()))?;
        seen.push(file);
    }
    Ok(seen)
}

/// Push each out-of-line `mod` in `stream` onto `todo`, descending into
/// inline `mod x { … }` blocks with their directory.
fn declared_modules(
    stream: TokenStream,
    children: &Path,
    attr_base: &Path,
    todo: &mut Vec<(PathBuf, bool)>,
) -> Result<(), String> {
    let tree: Vec<TokenTree> = stream.into_iter().collect();
    let mut path_attr: Option<String> = None;
    for (i, tok) in tree.iter().enumerate() {
        match tok {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                if let Some(p) = tree.get(i + 1).and_then(path_attribute) {
                    path_attr = Some(p);
                }
            }
            TokenTree::Ident(id) if id == "mod" => {
                let Some(TokenTree::Ident(name)) = tree.get(i + 1) else {
                    continue;
                };
                let name = name.to_string();
                let name = name.trim_start_matches("r#");
                match tree.get(i + 2) {
                    Some(TokenTree::Punct(p)) if p.as_char() == ';' => {
                        let candidates = match path_attr.take() {
                            Some(p) => vec![(attr_base.join(p), true)],
                            None => vec![
                                (children.join(format!("{name}.rs")), false),
                                (children.join(name).join("mod.rs"), true),
                            ],
                        };
                        let found = candidates.iter().find(|(p, _)| p.is_file()).ok_or_else(
                            || {
                                format!(
                                    "`mod {name};` resolves to none of {:?} — a module this guard \
                                 cannot read is a module it did not check",
                                    candidates.iter().map(|(p, _)| p).collect::<Vec<_>>()
                                )
                            },
                        )?;
                        todo.push(found.clone());
                    }
                    Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                        path_attr = None;
                        let nested = children.join(name);
                        declared_modules(g.stream(), &nested, &nested, todo)?;
                    }
                    _ => {}
                }
            }
            TokenTree::Punct(p) if p.as_char() == ';' => path_attr = None,
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => path_attr = None,
            _ => {}
        }
    }
    Ok(())
}

/// The literal of a `[path = "…"]` attribute body, if `tok` is one.
fn path_attribute(tok: &TokenTree) -> Option<String> {
    let TokenTree::Group(g) = tok else {
        return None;
    };
    let inner: Vec<TokenTree> = g.stream().into_iter().collect();
    match inner.as_slice() {
        [
            TokenTree::Ident(k),
            TokenTree::Punct(eq),
            TokenTree::Literal(lit),
        ] if g.delimiter() == Delimiter::Bracket && k == "path" && eq.as_char() == '=' => {
            Some(lit.to_string().trim_matches('"').to_string())
        }
        _ => None,
    }
}

/// Every `fn <name> … { body }` in `stream`, at any depth.
fn functions(stream: TokenStream) -> Vec<(String, TokenStream)> {
    let tree: Vec<TokenTree> = stream.into_iter().collect();
    let mut out = Vec::new();
    for (i, tok) in tree.iter().enumerate() {
        match tok {
            TokenTree::Ident(id) if id == "fn" => {
                let Some(TokenTree::Ident(name)) = tree.get(i + 1) else {
                    continue;
                };
                let body = tree[i + 2..]
                    .iter()
                    .take_while(|t| !matches!(t, TokenTree::Punct(p) if p.as_char() == ';'))
                    .find_map(|t| match t {
                        TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => {
                            Some(g.stream())
                        }
                        _ => None,
                    });
                if let Some(body) = body {
                    out.push((name.to_string(), body));
                }
            }
            TokenTree::Group(g) => out.extend(functions(g.stream())),
            _ => {}
        }
    }
    out
}

/// Whether the database type is named anywhere in `stream`'s code. A
/// comment is not a token and a string is a literal, so neither counts.
fn names_the_database(stream: &TokenStream) -> bool {
    stream.clone().into_iter().any(|t| match t {
        TokenTree::Ident(id) => id == DB,
        TokenTree::Group(g) => names_the_database(&g.stream()),
        _ => false,
    })
}

/// `file` lexed as Rust. A file the lexer refuses would not compile, so
/// that is a panic naming it rather than a file read as clean.
fn tokens(file: &Path) -> TokenStream {
    TokenStream::from_str(&read(file))
        .unwrap_or_else(|e| panic!("lex {} as Rust: {e}", file.display()))
}

fn read(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()))
}

/// The `.rs` files in `dir` (none when it is absent), in name order —
/// with every subdirectory's too when `deep`.
fn rs_files(dir: &Path, deep: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.map(|e| e.expect("dir entry").path()).collect();
    paths.sort();
    paths
        .into_iter()
        .flat_map(|p| {
            if p.is_dir() {
                if deep { rs_files(&p, true) } else { Vec::new() }
            } else if p.extension().is_some_and(|x| x == "rs") {
                vec![p]
            } else {
                Vec::new()
            }
        })
        .collect()
}

fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.is_dir())
        .collect()
}

/// A synthetic tree under a scratch dir, `(path, body)` per file.
fn fixture(tag: &str, files: &[(&str, String)]) -> PathBuf {
    let root = boss_testing::scratch_dir(&format!("no-test-db-{tag}"));
    for (rel, body) in files {
        let path = root.join(rel);
        boss_testing::create_dir(path.parent().expect("a fixture file has a parent"));
        boss_testing::write_file(&path, body);
    }
    root
}

/// THE REVIEWER'S CASE. The opener sits two modules below the pin, in
/// the x/mod.rs shape every_service_mounts_the_machine_gate uses, and a
/// plain test beside the pin opens one too and is left alone.
#[test]
fn a_database_opened_in_a_pin_module_is_named() {
    let root = fixture(
        "module",
        &[
            (
                "crates/core/fixture/tests/a_pin.rs",
                "//! tree-wide pin — it scans a tree\nmod scan;\n#[test]\nfn t() { scan::walk(); }\n"
                    .to_string(),
            ),
            (
                "crates/core/fixture/tests/scan/mod.rs",
                "mod helper;\npub fn walk() { helper::open(); }\n".to_string(),
            ),
            (
                "crates/core/fixture/tests/scan/helper.rs",
                format!("pub fn open() {{\n    let _db = {DB}::new();\n}}\n"),
            ),
            (
                "crates/core/fixture/tests/a_plain_test.rs",
                format!("#[test]\nfn t() {{\n    let _db = {DB}::new();\n}}\n"),
            ),
        ],
    );
    let scan = scan(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(scan.file_pins, 1, "one declared tests/ pin");
    assert!(
        scan.offenders.len() == 1
            && scan.offenders[0].contains("tests/a_pin.rs")
            && scan.offenders[0].contains("tests/scan/helper.rs"),
        "a module the pin's binary compiles in is the pin's own code: {:?}",
        scan.offenders
    );
}

/// A src/ pin that opens the database is named; an unpinned test in the
/// same module that opens one is not, because the filter never runs it.
#[test]
fn a_database_opened_by_a_src_pin_is_named() {
    let root = fixture(
        "src",
        &[(
            "crates/core/fixture/src/lib.rs",
            format!(
                "#[cfg(test)]\nmod tests {{\n    // tree-wide pin — it reads a tree\n    #[test]\n    fn clean_pin() {{}}\n\n    #[test]\n    fn unpinned_db_test() {{\n        let _db = {DB}::new();\n    }}\n\n    // tree-wide pin — it reads a tree\n    #[test]\n    fn db_pin() {{\n        let _db = {DB}::new();\n    }}\n}}\n"
            ),
        )],
    );
    let scan = scan(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(scan.src_pins, 2, "two declared src/ pins");
    assert!(
        scan.offenders.len() == 1 && scan.offenders[0].ends_with("fn db_pin"),
        "the pinned test that opens the database is named, the unpinned one is not: {:?}",
        scan.offenders
    );
}

/// A declared crate pin that opens the database is named too: `--lint`
/// runs it whenever the tree implies its crate (backlog e2d091f7).
#[test]
fn a_database_opened_by_a_crate_pin_is_named() {
    let root = fixture(
        "crate-pin",
        &[(
            "crates/core/fixture/src/lib.rs",
            format!(
                "#[cfg(test)]\nmod lane_pin {{\n    // crate pin — it reads this crate\n    #[test]\n    fn db_crate_pin() {{\n        let _db = {DB}::new();\n    }}\n}}\n"
            ),
        )],
    );
    let scan = scan(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(scan.crate_pins, 1, "one declared crate pin");
    assert!(
        scan.offenders.len() == 1 && scan.offenders[0].ends_with("fn db_crate_pin"),
        "a crate pin that opens the database is named: {:?}",
        scan.offenders
    );
}

/// No declared pin opens a test database, so `--lint` stays a source
/// scan wherever it runs.
#[test]
fn no_tree_wide_pin_opens_a_test_database() {
    let scan = scan(&repo_root());
    assert!(
        scan.file_pins > 0 && scan.src_pins > 0 && scan.crate_pins > 0 && scan.crate_pin_files > 0,
        "read {} tests/ pins ({} of them crate pins) and {} src/ pins ({} of them crate pins) \
         — a scan that found none of a kind scanned nothing there, and that is not a pass",
        scan.file_pins,
        scan.crate_pin_files,
        scan.src_pins,
        scan.crate_pins
    );
    assert!(
        scan.offenders.is_empty(),
        "a declared tree-wide pin opens a test database, and `infra/gate.sh --lint` runs every \
         declared pin where there is no test database (backlog 2f0c722a). Move the \
         database half to a file of its own: {:?}",
        scan.offenders
    );
}
