//! Accepted a21 R1 adds a fixed fixture purpose, never a manifest runner.
//!
//! tree-wide pin — the fixtures load infra/forge and infra/dev helpers
//! and infra/dev/fixtures/ through Python, which no changed-file map can
//! attribute to this file.
use boss_testing::{repo_root, scratch_dir};
use serde_json::Value;
use std::process::Command;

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

/// Run one infra/dev fixture verbosely and return (stdout, stderr). Its
/// temporary directories go under this test's scratch dir: the Rust
/// fixture's artifact directory is never removed by the fixture itself.
fn run_dev_fixture(file: &str) -> (String, String) {
    let scratch = scratch_dir("dev-isolation-fixture");
    let output = Command::new("python3")
        .arg("-I")
        .arg(repo_root().join(file))
        .arg("-v")
        .env("TMPDIR", &scratch)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    println!("{stdout}");
    eprintln!("{stderr}");
    assert!(
        output.status.success(),
        "{file} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    (stdout, stderr)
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

#[test]
fn the_dev_bun_fixture_runs_every_control_this_host_can_run() {
    let (_, stderr) = run_dev_fixture("infra/dev/isolation-fixture_test.py");
    assert_controls(
        &stderr,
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

#[test]
fn the_dev_rust_fixture_runs_every_control_this_host_can_run() {
    let (stdout, stderr) = run_dev_fixture("infra/dev/isolation-rust-fixture_test.py");
    let privileged = can_chroot();
    assert_controls(
        &stderr,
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
