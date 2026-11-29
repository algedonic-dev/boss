//! A test that captures `tracing` output owns its process.
//!
//! `tracing::subscriber::set_default` installs a subscriber for one
//! THREAD, while `tracing` keeps callsite interest and the dynamic
//! max level in PROCESS-global state. `cargo test` runs a binary's
//! tests on many threads at once, so a sibling test that reaches the
//! same `error!` callsite with no subscriber on its thread can leave
//! that callsite resolved against no subscriber for everyone — and
//! the capturing test reads a log that is missing lines, or empty.
//!
//! MEASURED, not reasoned: `boss-jobs::station_boot_quarantine` held
//! that shape beside four siblings and failed 1 run in 25 (0 in 60
//! alone); it reddened train #281 on 2026-09-09 with six green-gated
//! cars aboard. The same shape stood in `boss-core/src/publisher.rs`
//! — three capturing tests in the crate's lib binary, beside every
//! other `#[cfg(test)]` in the crate — until backlog 2c257761
//! (2026-09-18). The fix that holds is the one `boss-jobs` took: the
//! capturing test is the ONLY test in its `tests/*.rs` binary (Rust
//! gives one process per file there), and the subscriber goes in with
//! `set_global_default`, which is safe precisely because nothing runs
//! beside it.
//!
//! Two rules, pinned across every crate:
//!
//!   1. A thread-scoped install — `set_default` or `with_default`,
//!      through `subscriber::` or `dispatcher::` — appears in ONE file,
//!      `boss_testing::log_capture`, which pins a second dispatcher
//!      before it installs, so a callsite a sibling thread registers
//!      first is cached as "ask every time" and not as "never" (its
//!      module doc carries the mechanism and the test that fails without
//!      it). Anywhere else a thread-scoped subscriber is a coin.
//!      `with_default` is `set_default` with a guard, and four captures
//!      used it while this rule named only `set_default` (backlog
//!      8a2b216a gap 3; a934e9a0 is the flake one of them made).
//!   2. `set_global_default` appears only in a file under `tests/`
//!      that declares exactly one test.
//!      For boss-testing, integration_packaging also pins that file to
//!      its own Cargo target so grouping cannot give it process siblings.
//!
//! tree-wide pin — it scans a tree no changed-file map can attribute
//! to this crate, so every scoped gate runs it whatever its scope
//! (`tree_wide_pins` in infra/gate.sh; backlog c87ad472).

use boss_testing::repo_root;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name()
                .is_some_and(|n| n == "target" || n == "node_modules")
            {
                continue;
            }
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Code, not prose: a line that is a comment is the explanation of the
/// rule, not an instance of the shape.
fn code_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//"))
        .map(|(i, l)| (i + 1, l))
}

fn test_count(text: &str) -> usize {
    code_lines(text)
        .filter(|(_, l)| {
            let t = l.trim();
            t == "#[test]" || t.starts_with("#[tokio::test")
        })
        .count()
}

/// Built in halves so this file's own text is not an instance. Every
/// spelling of a thread-scoped install: `tracing::subscriber` and
/// `tracing::dispatcher` each carry both.
const THREAD_SCOPED: [&str; 4] = [
    concat!("subscriber::", "set_default"),
    concat!("subscriber::", "with_default"),
    concat!("dispatcher::", "set_default"),
    concat!("dispatcher::", "with_default"),
];
const PROCESS_SCOPED: &str = concat!("set_global", "_default");
/// The one file a thread-scoped install may sit in: it pins a second
/// dispatcher before it installs (rule 1).
const ONE_CAPTURE: &str = "crates/core/boss-testing/src/log_capture.rs";

/// What `text`, at `rel` below the repo root, breaks of the two rules.
fn offenders_in(rel: &str, text: &str) -> Vec<String> {
    let mut offenders = Vec::new();
    for (n, line) in code_lines(text) {
        if let Some(call) = THREAD_SCOPED.iter().find(|c| line.contains(*c))
            && rel != ONE_CAPTURE
        {
            offenders.push(format!(
                "{rel}:{n}: `{call}` scopes the subscriber to one thread while the \
                 callsite cache is per-process; a sibling test empties the capture 1 run \
                 in 25 — capture through `boss_testing::log_capture::capture`"
            ));
        }
    }
    if code_lines(text).any(|(_, l)| l.contains(PROCESS_SCOPED)) {
        let in_tests = rel.contains("/tests/");
        let tests = test_count(text);
        if !in_tests || tests != 1 {
            offenders.push(format!(
                "{rel}: `{PROCESS_SCOPED}` in a file that is {} — a \
                 captured log is deterministic only when the capturing test \
                 is the sole test in its own `tests/*.rs` binary",
                if in_tests {
                    format!("under tests/ but declares {tests} tests")
                } else {
                    "not a tests/*.rs binary".to_string()
                }
            ));
        }
    }
    offenders
}

/// Backlog 8a2b216a gap 3: `with_default` is `set_default` with a
/// guard, and it passed a rule that named only `set_default`.
#[test]
fn every_thread_scoped_install_is_refused_outside_the_one_capture() {
    for call in THREAD_SCOPED {
        let text = format!("fn warnings_of() {{\n    tracing::{call}(sub, f);\n}}\n");
        let refused = offenders_in("crates/core/boss-core/src/machine_token.rs", &text);
        assert_eq!(refused.len(), 1, "{call}: {refused:?}");
        assert!(refused[0].contains(":2:"), "{refused:?}");
        assert!(
            offenders_in(ONE_CAPTURE, &text).is_empty(),
            "{call}: the one capture is the definition"
        );
        let prose = format!("//! a doc naming tracing::{call}\nfn f() {{}}\n");
        assert!(offenders_in("crates/x/src/lib.rs", &prose).is_empty());
    }
}

/// The one capture still pins the second dispatcher it is exempt for;
/// a copy without it would be the coin this rule refuses.
#[test]
fn the_one_capture_pins_a_second_dispatcher() {
    let text = std::fs::read_to_string(repo_root().join(ONE_CAPTURE))
        .unwrap_or_else(|e| panic!("{ONE_CAPTURE}: {e}"));
    for needed in ["Dispatch::new(", "NoSubscriber"] {
        assert!(
            code_lines(&text).any(|(_, l)| l.contains(needed)),
            "{ONE_CAPTURE} no longer spells `{needed}`: it must pin a second dispatcher \
             before it installs a thread-scoped one"
        );
    }
}

#[test]
fn the_count_reads_attributes_and_not_prose() {
    let two = "#[test]\nfn a() {}\n#[tokio::test(flavor = \"current_thread\")]\nasync fn b() {}\n";
    assert_eq!(test_count(two), 2);
    let prose = "//! #[test] quoted in a doc\n// #[tokio::test] in a comment\nfn none() {}\n";
    assert_eq!(test_count(prose), 0);
    let mention = format!("//! prose naming {PROCESS_SCOPED}\nfn f() {{}}\n");
    assert!(
        !code_lines(&mention).any(|(_, l)| l.contains(PROCESS_SCOPED)),
        "a comment naming the call is the explanation, not an instance"
    );
}

#[test]
fn a_tracing_capture_is_global_and_alone_in_its_binary() {
    let root = repo_root();
    let mut files = Vec::new();
    rust_files(&root.join("crates"), &mut files);
    files.sort();
    let mut offenders = Vec::new();
    for f in &files {
        let rel = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(f).unwrap_or_default();
        offenders.extend(offenders_in(&rel, &text));
    }
    assert!(
        offenders.is_empty(),
        "{} log-capturing test(s) do not own their process (train #281, backlog \
         2c257761; the shape that holds is boss-jobs/tests/station_boot_log.rs):\n  {}",
        offenders.len(),
        offenders.join("\n  ")
    );
}
