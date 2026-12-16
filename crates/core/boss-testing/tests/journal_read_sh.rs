//! `infra/forge/journal-read.sh` — a failed entries read is not "nothing
//! to report" (backlog f280dd01 item 1).
//!
//! WHY. The script exists because a stale journal door answered zero
//! rows with HTTP 200 and a healthy loop was nearly reported as not
//! running (packet 8bea0c9c). Its freshness read refuses that — and then
//! the entries read one call later swallowed its own curl into an empty
//! body, which printed "this IS a real 'nothing to report'": the same
//! false answer, reached after the check that exists to prevent it.
//!
//! THE FIXTURE is a stub `curl` on PATH answering the three reads the
//! script makes — `/machine`, the one-entry tail, and the filtered
//! entries — with the entries read planted to fail, to answer 500, to
//! answer an empty 200, or to answer one row. Nothing touches a host.

use boss_testing::{repo_root, scratch_dir, write_exec};
use std::process::Command;

const NOW: u64 = 1_790_000_000;

/// Run the script with the entries read answering `mode`; (exit, stdout,
/// stderr).
fn run(mode: &str) -> (i32, String, String) {
    let root = scratch_dir(&format!("journal-read-{mode}"));
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // The freshness reads are FRESH (the door's newest entry is "now"),
    // so every verdict below is the entries read's alone.
    write_exec(
        &bin.join("curl"),
        r#"#!/usr/bin/env bash
all="$*"
case "$all" in
  */machine)
    printf '{"cutoff_from_realtime":"%s000000","cutoff_to_realtime":"%s000000"}\n200' "$((STUB_NOW - 3600))" "$STUB_NOW"; exit 0 ;;
  *"entries=:-1:1"*)
    printf '{"__REALTIME_TIMESTAMP":"%s000000"}\n' "$STUB_NOW"; exit 0 ;;
esac
case "$STUB_MODE" in
  fail) exit 7 ;;
  500) printf 'internal error\n500'; exit 0 ;;
  empty) printf '\n200'; exit 0 ;;
  row) printf '{"__REALTIME_TIMESTAMP":"%s000000","MESSAGE":"ran"}\n200' "$STUB_NOW"; exit 0 ;;
esac
exit 99
"#,
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new("bash")
        .arg(repo_root().join("infra/forge/journal-read.sh"))
        .args([
            "--host",
            "127.0.0.1:9",
            "--now",
            &NOW.to_string(),
            "_SYSTEMD_UNIT=disk-floor-sweep.service",
        ])
        .env("PATH", path)
        .env("STUB_NOW", NOW.to_string())
        .env("STUB_MODE", mode)
        .output()
        .expect("journal-read.sh runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_failed_entries_read_skips_rather_than_reporting_nothing() {
    let (code, out, err) = run("fail");
    assert_eq!(code, 3, "a failed read must SKIP (3):\n{out}\n{err}");
    assert!(
        !out.contains("nothing to report"),
        "a failed read was reported as a clean answer:\n{out}"
    );
    assert!(
        err.contains("SKIPPED") && err.contains("curl exit 7"),
        "the skip names the failed read:\n{err}"
    );
}

#[test]
fn an_entries_read_answering_other_than_200_skips() {
    let (code, out, err) = run("500");
    assert_eq!(code, 3, "{out}\n{err}");
    assert!(!out.contains("nothing to report"), "{out}");
    assert!(err.contains("ANSWERED HTTP 500"), "{err}");
}

/// The controls: an empty 200 is still the real "nothing to report",
/// and a row is printed — so the skip above is the failure's, not the
/// fixture's.
#[test]
fn an_answered_read_still_reports_its_rows_or_a_real_nothing() {
    let (code, out, err) = run("empty");
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("this IS a real 'nothing to report'"), "{out}");

    let (code, out, err) = run("row");
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(out.contains("1 entries for _SYSTEMD_UNIT="), "{out}");
}
