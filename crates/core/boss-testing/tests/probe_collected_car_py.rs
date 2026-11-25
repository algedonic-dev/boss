//! The collected-car proof probe's own controls
//! (infra/forge/probe-collected-car_test.py): its component list covers
//! the conductor's merge guard, an unread or unpublished delivery rule
//! cannot pass, and a client that writes before refusing cannot pass —
//! all against a loopback fixture with a private token, never the SoR.
//! Nothing ran them until 2026-11-21 (backlog 528ecf21).
//!
//! tree-wide pin — the suite loads infra/forge/probe-collected-car.py
//! through Python, which no changed-file map can attribute to this file.
use boss_testing::repo_root;
use std::process::Command;

#[test]
fn the_collected_car_probe_controls_all_run_and_pass() {
    let output = Command::new("python3")
        .arg("-I")
        .arg(repo_root().join("infra/forge/probe-collected-car_test.py"))
        .arg("-v")
        .output()
        .expect("python3 is required for the collected-car probe controls");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "collected-car probe controls failed:\n{}\n{stderr}",
        String::from_utf8_lossy(&output.stdout),
    );
    for name in [
        "test_installed_identity_covers_the_conductor_merge_guard",
        "test_an_unread_or_unpublished_delivery_guard_cannot_pass",
        "test_a_client_that_mutates_before_refusing_cannot_pass",
    ] {
        let line = stderr
            .lines()
            .find(|line| line.starts_with(&format!("{name} (")))
            .unwrap_or_else(|| panic!("control {name} did not run:\n{stderr}"));
        assert!(line.ends_with(" ... ok"), "control {name}: {line}");
    }
    assert!(stderr.contains("Ran 3 tests"), "{stderr}");
}
