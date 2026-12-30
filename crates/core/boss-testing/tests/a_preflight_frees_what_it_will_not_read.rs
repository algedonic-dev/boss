//! A pre-flight in a dev worker frees cargo's incremental output before it
//! measures the disk floor (backlog f821f2b9). The run's own tests write it,
//! `gate.sh` never reads it, and on 2026-12-29 it was 15 GB of the reason a
//! finished change could not finish its pre-flight.

use boss_testing::{repo_root, scratch_dir};
use std::path::Path;
use std::process::Command;

/// Run the shipped helper over `target`, in a worker or in any other
/// checkout. A worker is told by its literal `/workspace` paths, which a test
/// must not touch, so the answer to that one question is given here;
/// dev-build_test.py holds the question itself to the controller's settings.
fn drop_unread(target: &Path, in_a_worker: bool) -> String {
    let out = Command::new("bash")
        .args([
            "-c",
            r#"set -euo pipefail
. "$1"
eval "wt_uses_native_cargo_settings() { return $2; }"
wt_drop_unread_incremental /anywhere"#,
            "bash",
        ])
        .arg(repo_root().join("infra/dev/wt-target-dir.sh"))
        .arg(if in_a_worker { "0" } else { "1" })
        .env("CARGO_TARGET_DIR", target)
        .output()
        .expect("run the helper");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{said}");
    said
}

#[test]
fn a_worker_loses_its_incremental_output_and_nothing_else() {
    let target = scratch_dir("preflight-frees");
    for dir in ["debug/incremental/boss_jobs-1", "debug/deps"] {
        std::fs::create_dir_all(target.join(dir)).unwrap();
        std::fs::write(target.join(dir).join("kept"), "x").unwrap();
    }

    assert_eq!(
        drop_unread(&target, false),
        "",
        "another checkout is left alone"
    );
    assert!(target.join("debug/incremental/boss_jobs-1/kept").is_file());

    let said = drop_unread(&target, true);
    assert!(
        said.contains("freed") && said.contains("debug/incremental"),
        "{said}"
    );
    assert!(!target.join("debug/incremental").exists());
    assert!(
        target.join("debug/deps/kept").is_file(),
        "the reused output stays"
    );

    assert_eq!(drop_unread(&target, true), "", "nothing left to free");
}

/// Freed after the floor is measured, it would free nothing for this run.
#[test]
fn the_preflight_frees_before_it_measures() {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh")).unwrap();
    let at = |line: &str| {
        let mut found = gate.lines().enumerate().filter(|(_, l)| *l == line);
        let (n, _) = found.next().unwrap_or_else(|| panic!("no line `{line}`"));
        assert!(found.next().is_none(), "two lines `{line}`");
        n
    };
    let frees = at(r#"[ "$LINT" -eq 0 ] || wt_drop_unread_incremental "$(pwd -P)""#);
    assert!(frees < at(r#"require_headroom "to start""#));
    assert!(
        at("export CARGO_INCREMENTAL=0") < frees,
        "the reason it is unread"
    );
}
