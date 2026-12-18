//! The `a-closed-run-releases-its-unfinished-claims` rule fires on every
//! way an agent-run can end except `landed` (backlog ea0b576b; design
//! a0951d90).
//!
//! `landed` alone waits for the sweep: its green also files the car, in no
//! fixed order. A run ended on accepted evidence has no car and, once its
//! receipt stands, can have none, yet it waited with the landings: run
//! f104e9ee closed `evidence-recorded` at 22:30:17Z on 2026-12-16 and its
//! step stood active, with nobody on it, until the 23:00Z sweep.
//!
//! The endings are read off the protocol's own file, so a terminal added
//! there is decided here rather than left to the sweep by omission.
//!
//! tree-wide pin — it reads infra/platform/workflows/agent-run.toml, so a
//! car editing only that file must run it.

use boss_dispatcher::rules::expr::NoHelpers;
use boss_dispatcher::rules::registry::{Registry, match_event};

const RULE: &str = "a-closed-run-releases-its-unfinished-claims";

fn endings() -> Vec<String> {
    let path = boss_testing::repo_root().join("infra/platform/workflows/agent-run.toml");
    let text = std::fs::read_to_string(&path).expect("agent-run.toml reads");
    let doc: toml::Table = toml::from_str(&text).expect("agent-run.toml parses");
    doc["workflow"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["kind"].as_str() == Some("agent-run"))
        })
        .expect("agent-run.toml declares the agent-run workflow")["step"]
        .as_array()
        .expect("agent-run declares steps")
        .iter()
        .filter_map(|step| step.get("terminal")?.get("outcome")?.as_str())
        .map(str::to_string)
        .collect()
}

#[test]
fn every_run_ending_but_a_landing_returns_its_step_on_the_close() {
    // Read here, not through `tests/common`: that module opens a test
    // database, and `gate.sh --lint` runs a tree-wide pin without one.
    let path = boss_testing::dispatcher_rules_dir().join(format!("{RULE}.toml"));
    let text = std::fs::read_to_string(&path).expect("the rule file reads");
    let rule = Registry::from_toml(&text).expect("the rule file parses");
    let fires = |kind: &str, outcome: &str| {
        let close = serde_json::json!({ "id": "r", "kind": kind, "outcome": outcome });
        !match_event(&rule, "jobs.job.closed", &close, &NoHelpers)
            .matched
            .is_empty()
    };
    let endings = endings();
    assert!(
        ["landed", "refused", "evidence-recorded"]
            .iter()
            .all(|known| endings.iter().any(|ending| ending == known)),
        "the protocol's terminals were not read: {endings:?}"
    );
    for ending in &endings {
        assert_eq!(
            fires("agent-run", ending),
            ending != "landed",
            "a run closed `{ending}`"
        );
        assert!(!fires("gate-run", ending), "a gate-run closed `{ending}`");
    }
}
