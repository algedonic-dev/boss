//! A change to the builder rules runs the bounded START's size check in
//! the pre-flight, not first at the gate's test step.
//!
//! MEASURED 2026-11-16 (backlog f99ef3bb): gate-run 2c48eda4 went red on
//! three boss-cli `dispatch::wire_tests::bounded_start` tests because the
//! native-shaped builder START measured 131,184 bytes against its
//! 131,072-byte bound, and the car's only addition to it was a 571-byte
//! rule in infra/platform/documents/builder-rules.md. Its author learned
//! that after a full build, at the test step. `infra/gate.sh --lint`
//! already runs every src/ test that reads a changed file by literal
//! (`reader_tests`, backlog 136d6b5b), but the renderer reads the rules
//! through a const in documents.rs, so the reader map tied no START test
//! to the document: measured on origin/main 78454f176 (2026-12-04), its
//! two boss-cli readers of builder-rules.md were a freshness test and
//! none rendered a START.
//!
//! boss-cli's `a_builder_rules_change_reads_its_bounded_start_headroom_before_the_gate`
//! reads the document by name, which is what puts it in that map. This
//! pin holds it there through the gate's OWN scanner, extracted the way
//! infra/tests/gate-input-scope-test.py extracts it: a rename or a moved
//! literal would drop the check from the pre-flight in silence, and
//! silence is the one failure this exists to refuse.
//!
//! tree-wide pin — a rename in boss-cli changes no file this crate
//! reads, so only a pin every scoped gate runs can see the map lose it
//! (`tree_wide_pins` in infra/gate.sh).

use boss_testing::repo_root;
use std::process::Command;

const RULES: &str = "infra/platform/documents/builder-rules.md";
const READER_FILE: &str = "crates/orchestrators/boss-cli/src/dispatch.rs";
const READER: &str = "a_builder_rules_change_reads_its_bounded_start_headroom_before_the_gate";

/// The gate's file-input scanner, as the gate defines it: the global
/// marker line and the `file_input_scan` function, cut out of gate.sh.
fn scanner() -> String {
    let gate = std::fs::read_to_string(repo_root().join("infra/gate.sh"))
        .unwrap_or_else(|e| panic!("infra/gate.sh: {e}"));
    let marker = gate
        .lines()
        .find(|l| l.starts_with("TREE_WIDE_FILE_PATTERN="))
        .expect("gate.sh declares TREE_WIDE_FILE_PATTERN");
    let body = gate
        .split_once("\nfile_input_scan() {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("gate.sh defines file_input_scan");
    format!("{marker}\nfile_input_scan() {{{body}\n}}\nfile_input_scan 1\n")
}

#[test]
fn the_preflight_reader_map_ties_the_builder_rules_to_the_bounded_start_check() {
    let out = Command::new("bash")
        .arg("-c")
        .arg(scanner())
        .current_dir(repo_root())
        .env("LC_ALL", "C")
        .output()
        .expect("bash runs");
    assert!(
        out.status.success(),
        "the gate's scanner failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = String::from_utf8_lossy(&out.stdout);
    let readers: Vec<&str> = rows
        .lines()
        .filter(|l| l.starts_with(&format!("{RULES} ")))
        .collect();
    assert!(
        !readers.is_empty(),
        "the scanner tied no test to {RULES}, so this pin cannot judge the map:\n{rows:.2000}"
    );
    let want = [RULES, "boss-cli", READER_FILE, READER];
    assert!(
        readers.iter().any(|l| l.split(' ').take(4).eq(want)),
        "`infra/gate.sh --lint` runs the tests that read a changed file, and no row ties \
         {RULES} to boss-cli's {READER} in {READER_FILE}, so a rule that pushes the bounded \
         START over its bound is found first at the gate's test step (backlog f99ef3bb). \
         Keep that test reading the document by a `.join(` literal. Its readers now:\n{}",
        readers.join("\n")
    );
}
