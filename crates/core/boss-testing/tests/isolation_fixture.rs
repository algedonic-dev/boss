//! Accepted a21 R1 adds a fixed fixture purpose, never a manifest runner.
//!
//! tree-wide pin — the fixtures load infra/forge and infra/dev helpers
//! and infra/dev/fixtures/ through Python, which no changed-file map can
//! attribute to this file.
use boss_testing::{create_dir, repo_root, scratch_dir, write_exec};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[test]
fn the_registry_exposes_only_the_fixed_fixture_lifecycle() {
    let output = Command::new("sh")
        .arg(repo_root().join("infra/ops/verbs-allowlist.sh"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        rows["verbs"]["dev-build-fence-status"]["hosts"],
        serde_json::json!(["forge"])
    );
    for (name, phase, count) in [
        ("prepare-isolation-fixture", "prepare", 6),
        ("observe-isolation-fixture", "observe", 1),
        ("retire-isolation-fixture", "retire", 1),
    ] {
        let row = &rows["verbs"][name];
        assert!(
            row.is_object(),
            "accepted fixed fixture purpose missing: {name}"
        );
        assert_eq!(row["hosts"], serde_json::json!(["forge"]));
        assert_eq!(row["argv"][0], "infra/forge/isolation-fixture.sh");
        assert_eq!(row["argv"][1], phase);
        assert_eq!(row["params"].as_array().unwrap().len(), count);
        assert_eq!(row["capture"], "separate-streams");
        assert!(row["about"].as_str().unwrap().contains("a21c491c"));
    }
}

#[test]
fn fixture_effects_refusals_replay_and_teardown_use_the_same_ports() {
    let scratch = scratch_dir("isolation-fixture");
    let output = Command::new("python3")
        .arg("-I")
        .arg(repo_root().join("infra/forge/isolation-fixture_test.py"))
        .arg(repo_root())
        .arg(&scratch)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("fixture source controls: ok"), "{text}");
}

// The two infra/dev fixtures ran nowhere until 2026-11-21 (backlog
// 528ecf21): nothing named either file. Each skips its chroot control
// when the process cannot chroot, and the gate cannot: its container runs
// as uid 65534 with `capabilities: {drop: ["ALL"]}` (gate-runner.yaml),
// and the bound dev worker measured the same, CapEff 0. So exit 0 is not
// the verdict. Each test below names every control it expects, requires
// each one to report `ok`, and allows a skip ONLY for a chroot control,
// ONLY with its declared reason, and ONLY when this process lacks the
// privilege that control's own predicate reads — where the privilege is
// present, that control must run. A control that vanishes, a new skip,
// or a skip on a host that could have run it all fail by name.

/// One field of this process's /proc/self/status, the file the Rust
/// fixture's `can_chroot` reads. None off Linux, which reads as unable.
fn proc_status(field: &str) -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
}

/// The predicate infra/dev/isolation-fixture_test.py skips on:
/// `os.getuid() != 0`, the REAL uid, which is Uid's first field.
fn is_root() -> bool {
    proc_status("Uid:").as_deref() == Some("0")
}

/// The predicate infra/dev/isolation-rust-fixture_test.py skips on:
/// CAP_SYS_CHROOT (bit 18) in CapEff.
fn can_chroot() -> bool {
    proc_status("CapEff:")
        .and_then(|hex| u64::from_str_radix(&hex, 16).ok())
        .is_some_and(|caps| caps & (1 << 18) != 0)
}

/// Where this process's own PATH finds `tool`.
fn on_path(tool: &str) -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{tool} is not on PATH ({path:?})"))
}

/// Run one infra/dev fixture verbosely with `path` as its PATH, whatever
/// it answers. Its temporary directories go under this test's scratch
/// dir: the Rust fixture's artifact directory is never removed by the
/// fixture itself. python3 is found on OUR path, because `Command` would
/// otherwise look for it on the child's.
fn dev_fixture_output(file: &str, path: &Path) -> Output {
    let output = Command::new(on_path("python3"))
        .arg("-I")
        .arg(repo_root().join(file))
        .arg("-v")
        .env("TMPDIR", scratch_dir("dev-isolation-fixture"))
        .env("PATH", path)
        .output()
        .unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    output
}

/// The fixture on `path`, required to pass: its (stdout, stderr).
fn run_dev_fixture(file: &str, path: &Path) -> (String, String) {
    let output = dev_fixture_output(file, path);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "{file} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    (stdout, stderr)
}

/// The PATH the gate runs these tests under.
fn gate_path() -> PathBuf {
    std::env::var_os("PATH").expect("PATH is set").into()
}

/// Each `(name, skip_reason)` control's outcome off unittest's verbose
/// stderr: `ok`, or — only when `privileged` is false and the control
/// declares a reason — `skipped '<that reason>'`. Also the exact count.
fn assert_controls(stderr: &str, controls: &[(&str, Option<&str>)], privileged: bool) {
    for (name, reason) in controls {
        let outcome = stderr
            .lines()
            .find(|line| line.starts_with(&format!("{name} (")))
            .and_then(|line| line.split_once(" ... "))
            .map(|(_, outcome)| outcome)
            .unwrap_or_else(|| panic!("control {name} did not run:\n{stderr}"));
        let expected = match reason {
            Some(reason) if !privileged => format!("skipped '{reason}'"),
            _ => "ok".to_owned(),
        };
        assert_eq!(outcome, expected, "control {name}:\n{stderr}");
        if expected != "ok" {
            eprintln!("NOT RUN here, by its declared predicate: {name}");
        }
    }
    let ran = format!("Ran {} test", controls.len());
    assert!(stderr.contains(&ran), "expected `{ran}`:\n{stderr}");
}

const BUN_FIXTURE: &str = "infra/dev/isolation-fixture_test.py";
const RUST_FIXTURE: &str = "infra/dev/isolation-rust-fixture_test.py";

fn assert_bun_controls(stderr: &str) {
    assert_controls(
        stderr,
        &[
            (
                "test_real_offline_bun_install_runs_postinstall_and_benign_javascript",
                None,
            ),
            (
                "test_actual_shell_can_read_and_use_fake_material_only_in_control",
                Some(
                    "local synthetic chroot control requires existing root/CAP_SYS_CHROOT; \
                     deployed proof remains owed",
                ),
            ),
        ],
        is_root(),
    );
}

fn assert_rust_controls(stdout: &str, stderr: &str) {
    let privileged = can_chroot();
    assert_controls(
        stderr,
        &[
            (
                "test_hidden_file_does_not_stop_vulnerable_stamping_proxy",
                Some("NOT RUN: stamping-proxy jail needs CAP_SYS_CHROOT"),
            ),
            ("test_cargo_build_script_attack", None),
            ("test_native_attack_reads_and_uses_generated_material", None),
        ],
        privileged,
    );
    // The native attack's jailed leg is gated inside a test that reports
    // `ok` either way, so its own line is the only record of which ran.
    let jail_not_run = "NOT RUN: native candidate jail needs CAP_SYS_CHROOT";
    assert_eq!(
        stdout.contains(jail_not_run),
        !privileged,
        "the jailed leg must run exactly when this process can chroot:\n{stdout}"
    );
}

#[test]
fn the_dev_bun_fixture_runs_every_control_this_host_can_run() {
    let (_, stderr) = run_dev_fixture(BUN_FIXTURE, &gate_path());
    assert_bun_controls(&stderr);
}

#[test]
fn the_dev_rust_fixture_runs_every_control_this_host_can_run() {
    let (stdout, stderr) = run_dev_fixture(RUST_FIXTURE, &gate_path());
    assert_rust_controls(&stdout, &stderr);
}

// Both fixtures ran the gate image's literal /usr/local/bin/bun and
// /usr/local/cargo/bin/rustc, and the mirror's runner installs neither
// there, so the first publish that carried these tests failed on them
// (PR 265, backlog 7003580b). The image still has both paths, so a run
// here proves nothing about another host by passing. These tests put the
// tools somewhere else and read each tool's own record of being run.

/// A recording stand-in: appends its own path and argv to `log`, then
/// runs `body`. The log, never the fixture's exit, says which tool ran.
fn recording(tool: &Path, log: &Path, body: &str) {
    write_exec(
        tool,
        &format!("#!/bin/sh\necho \"$0 $*\" >> '{}'\n{body}\n", log.display()),
    );
}

/// How many recorded runs of `tool` carry `argument`.
fn runs_of(log: &Path, tool: &Path, argument: &str) -> usize {
    let prefix = format!("{} ", tool.display());
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix(&prefix))
        .filter(|argv| argv.contains(argument))
        .count()
}

#[test]
fn the_dev_bun_fixture_runs_the_bun_its_path_names() {
    let root = scratch_dir("dev-isolation-bun-elsewhere");
    let (bin, log) = (root.join("bin"), root.join("log"));
    create_dir(&bin);
    let bun = bin.join("bun");
    recording(
        &bun,
        &log,
        &format!("exec '{}' \"$@\"", on_path("bun").display()),
    );
    let (_, stderr) = run_dev_fixture(BUN_FIXTURE, &bin);
    assert_bun_controls(&stderr);
    // Exposed, absent, suppressed-hook and non-fake: every install.
    assert_eq!(runs_of(&log, &bun, "install --offline"), 4, "{stderr}");
}

#[test]
fn the_dev_rust_fixture_runs_the_toolchain_its_path_names() {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(sysroot.status.success(), "{sysroot:?}");
    let sysroot = PathBuf::from(String::from_utf8(sysroot.stdout).unwrap().trim());
    let root = scratch_dir("dev-isolation-rust-elsewhere");
    let (bin, log) = (root.join("bin"), root.join("log"));
    let toolchain = root.join("toolchain");
    create_dir(&bin);
    create_dir(&toolchain.join("bin"));
    // What a rustup proxy is to the fixture: something on PATH that
    // answers which toolchain it stands for, and compiles nothing here.
    recording(
        &bin.join("rustc"),
        &log,
        &format!(
            "[ \"$*\" = '--print sysroot' ] || exit 97\necho '{}'",
            toolchain.display()
        ),
    );
    for tool in ["rustc", "cargo"] {
        recording(
            &toolchain.join("bin").join(tool),
            &log,
            &format!("exec '{}' \"$@\"", sysroot.join("bin").join(tool).display()),
        );
    }
    let (stdout, stderr) = run_dev_fixture(RUST_FIXTURE, &bin);
    assert_rust_controls(&stdout, &stderr);
    let rustc = toolchain.join("bin/rustc");
    for (argument, least) in [
        // The native attack and its `--test` build.
        ("rust-read-use.rs -o", 2),
        ("rust-proc-macro.rs", 1),
        ("rust-proc-macro-consumer.rs", 1),
        // What the cargo below was told to compile with.
        ("build_script_build", 1),
    ] {
        let ran = runs_of(&log, &rustc, argument);
        assert!(ran >= least, "{argument}: {ran} of {least}\n{stderr}");
    }
    let cargo = toolchain.join("bin/cargo");
    assert_eq!(runs_of(&log, &cargo, "build --offline"), 2, "{stderr}");
    assert_eq!(runs_of(&log, &cargo, "clean"), 1, "{stderr}");
}

/// A host without the tool is a FAILURE that names it. A skip would be
/// the cheap way to green the mirror, and it would read as passed.
#[test]
fn a_dev_fixture_without_its_tool_fails_by_name_and_never_skips() {
    let nothing = scratch_dir("dev-isolation-no-tools");
    for (file, tool, controls) in [
        (
            BUN_FIXTURE,
            "bun",
            &["test_real_offline_bun_install_runs_postinstall_and_benign_javascript"][..],
        ),
        (
            RUST_FIXTURE,
            "rustc",
            &[
                "test_cargo_build_script_attack",
                "test_native_attack_reads_and_uses_generated_material",
            ][..],
        ),
    ] {
        let output = dev_fixture_output(file, &nothing);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{file} passed without {tool}");
        for control in controls {
            assert!(
                stderr
                    .lines()
                    .any(|line| line.starts_with(&format!("{control} ("))
                        && line.ends_with(" ... ERROR")),
                "{control} must fail:\n{stderr}"
            );
        }
        assert!(
            stderr.contains(&format!("{tool} is not on PATH")),
            "{file} must name {tool}:\n{stderr}"
        );
    }
}

/// The class, over every infra/dev isolation fixture and what they load:
/// /usr/local is where the gate's image happens to put its tools, and no
/// other host's layout. A new control that runs one by that path fails
/// here, before a publish finds it.
#[test]
fn no_dev_isolation_fixture_names_the_gate_images_tool_paths() {
    let dev = repo_root().join("infra/dev");
    let mut read = Vec::new();
    let mut named = Vec::new();
    let mut pending = vec![dev.join("fixtures")];
    for entry in std::fs::read_dir(&dev).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("isolation-") && name.contains("fixture") {
            pending.push(path);
        }
    }
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            continue;
        }
        let body = std::fs::read_to_string(&path).unwrap();
        for (number, line) in body.lines().enumerate() {
            if line.contains("/usr/local/") {
                named.push(format!("{}:{}: {line}", path.display(), number + 1));
            }
        }
        read.push(path);
    }
    // An empty listing is not a pass.
    for file in [
        "isolation-fixture.py",
        "isolation-fixture_test.py",
        "isolation-rust-fixture_test.py",
        "isolation-door-fixture_test.py",
        "fixtures/rust-read-use.rs",
    ] {
        assert!(read.contains(&dev.join(file)), "{file} was not read");
    }
    assert!(named.is_empty(), "{}", named.join("\n"));
}
