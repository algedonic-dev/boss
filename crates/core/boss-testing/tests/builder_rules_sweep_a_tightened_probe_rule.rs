//! A car that tightens a probe rule sweeps the recorded proofs that
//! rule now refuses, and the builder rules say so (design acadeac5,
//! the design half of backlog a8f353fd).
//!
//! MEASURED 2026-10-18 (item 002f5f31): a car tightened the gate-log
//! predicate, and nothing re-judged the proofs already recorded under
//! the old one. Its builder swept 1,855 cars by hand to find 14, three
//! of them PROVEN on an uncovered live check with no correction. The
//! decision keeps each proof pinned to the rule it was judged under and
//! makes the sweep a verb, `boss prove --sweep`; this pin holds the two
//! places that decision lives to each other.
//!
//! Two facts live twice here (CLAUDE.md §9a), so each is held equal:
//! - the predicate files the builder rule names exist, and the rule
//!   names the verb;
//! - every rule id `boss_jobs::probe` declares is either judged by the
//!   sweep or named below as a warning, so a refusing rule added later
//!   fails HERE, by name, until the sweep judges it.

use boss_testing::repo_root;

/// The files the builder rule names as the predicate files.
const PREDICATE_FILES: [&str; 3] = [
    "crates/core/boss-jobs/src/probe.rs",
    "crates/orchestrators/boss-cli/src/prove.rs",
    "crates/orchestrators/boss-cli/src/prove_sweep.rs",
];

/// Rule ids that only ever WARN (a door admits the probe), so a sweep
/// of what a door now refuses has nothing to judge them for.
const WARNING_ONLY: [&str; 1] = ["SELF_CONTRADICTORY_RULE"];

fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn the_builder_rule_names_the_sweep_and_its_predicate_files() {
    let rules = read("infra/platform/documents/builder-rules.md");
    assert!(
        rules.contains("boss prove --sweep"),
        "builder-rules.md must name `boss prove --sweep` (design acadeac5)"
    );
    for path in PREDICATE_FILES {
        assert!(
            rules.contains(path),
            "builder-rules.md must name the predicate file {path}"
        );
        assert!(
            repo_root().join(path).is_file(),
            "the builder rule names {path}, which does not exist"
        );
    }
}

#[test]
fn every_refusing_probe_rule_is_judged_by_the_sweep() {
    let probe = read("crates/core/boss-jobs/src/probe.rs");
    let sweep = read("crates/orchestrators/boss-cli/src/prove_sweep.rs");
    let body = sweep
        .split("pub(crate) fn refusing_rules(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("prove_sweep.rs defines refusing_rules");
    let declared: Vec<&str> = probe
        .lines()
        .filter_map(|l| l.strip_prefix("pub const "))
        .filter_map(|l| l.split(':').next())
        .filter(|name| name.ends_with("_RULE"))
        .collect();
    assert!(
        declared.contains(&"GATE_LOG_ALONE_RULE"),
        "control: the scan must find the rule ids probe.rs declares: {declared:?}"
    );
    let unswept: Vec<&&str> = declared
        .iter()
        .filter(|name| !WARNING_ONLY.contains(name))
        .filter(|name| !body.contains(&format!("p::{name}")))
        .collect();
    assert!(
        unswept.is_empty(),
        "boss_jobs::probe declares refusing rule(s) {unswept:?} that `boss prove --sweep` \
         does not judge. Add each to refusing_rules in prove_sweep.rs with its predicate, \
         or name it in WARNING_ONLY here if no door refuses on it."
    );
}
