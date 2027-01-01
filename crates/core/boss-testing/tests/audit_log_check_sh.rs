//! The two scripts that copy the log say what the integrity check found,
//! and call the chain broken only when it is (backlog 599b6af5). The
//! check exits 3 when the log holds and only the kept row count is off;
//! both scripts read that as tampering.

use boss_testing::repo_root;
use std::process::Command;

const SCRIPTS: [&str; 2] = [
    "infra/cluster/export-log-copy.sh",
    "infra/cluster/restore-log-copy.sh",
];

/// What the shared reading prints and returns for a check that exits `rc`.
fn read(rc: i32) -> (Option<i32>, String) {
    let out = Command::new("bash")
        .args(["-euo", "pipefail", "-c"])
        .arg(format!(
            ". \"$1\"; said=$(audit_log_check_refusal source 'do NOT migrate' \
             bash -c 'echo the report; exit {rc}') || {{ echo \"$said\"; exit 1; }}; echo \"$said\""
        ))
        .arg("audit-log-check")
        .arg(repo_root().join("infra/lib/audit-log-check.sh"))
        .output()
        .expect("bash runs");
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("the report"),
        "the check's own report still reaches the reader"
    );
    (out.status.code(), said)
}

#[test]
fn a_log_that_holds_passes_and_says_nothing() {
    assert_eq!(read(0), (Some(0), String::new()));
}

#[test]
fn only_a_broken_chain_is_called_one() {
    let (rc, said) = read(2);
    assert_eq!(rc, Some(1));
    assert_eq!(said, "source audit_log chain is broken — do NOT migrate");
    for other in [1, 3, 101] {
        let (rc, said) = read(other);
        assert_eq!(rc, Some(1), "exit {other} still stops the copy");
        assert!(!said.contains("broken"), "exit {other}: {said}");
    }
}

#[test]
fn a_wrong_row_count_names_its_repair() {
    let (_, said) = read(3);
    assert!(said.contains("audit_log holds"), "{said}");
    assert!(
        said.contains("boss-rebuild-all --only log-counts"),
        "{said}"
    );
}

#[test]
fn both_scripts_read_the_check_through_the_shared_reading() {
    for script in SCRIPTS {
        let text = std::fs::read_to_string(repo_root().join(script)).unwrap();
        assert!(
            text.contains("$(audit_log_check_refusal ") && text.contains("|| fail \"$refusal\""),
            "{script} stops with the shared reading's refusal"
        );
        assert!(
            !text.contains("chain is broken"),
            "{script} says it in its own words again"
        );
    }
}
