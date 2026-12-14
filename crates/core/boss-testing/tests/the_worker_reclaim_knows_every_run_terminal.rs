//! The dev pod's reclaim sidecar retires a closed run's worker only when
//! the run's `metadata.outcome` is a terminal it knows
//! (`infra/cluster/dev-scratch-reclaim.sh`, `RUN_TERMINALS`). Any other
//! outcome keeps the worker and files `worker-terminal-invalid`: the
//! correct refusal for a record it cannot judge, and a leak for a
//! terminal the protocol simply added.
//!
//! The terminals are authored in `infra/platform/workflows/agent-run.toml`
//! and spelled again in that jq list, so the two are one fact in two
//! files (CLAUDE.md 9a): every terminal the protocol declares must be in
//! the list, and the list holds nothing else. Backlog dd49f300, design
//! a0951d90: an evidence-only
//! run gets its own `evidence-recorded` terminal in an agent-run version
//! published after compatible readers land, so `landed` keeps meaning a
//! car or a gate exists.
//!
//! tree-wide pin — it reads infra/platform/workflows/agent-run.toml and
//! infra/cluster/dev-scratch-reclaim.sh, so a car editing either one
//! must run it whatever its scope (`tree_wide_pins` in infra/gate.sh).

use boss_testing::repo_root;
use std::collections::BTreeSet;

fn declared_terminals() -> BTreeSet<String> {
    let path = repo_root().join("infra/platform/workflows/agent-run.toml");
    let text = std::fs::read_to_string(&path).expect("agent-run.toml reads");
    let doc: toml::Table = toml::from_str(&text).expect("agent-run.toml parses");
    let workflow = doc["workflow"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["kind"].as_str() == Some("agent-run")))
        .expect("agent-run.toml declares the agent-run workflow");
    workflow["step"]
        .as_array()
        .expect("agent-run declares steps")
        .iter()
        .filter_map(|s| s.get("terminal")?.get("outcome")?.as_str())
        .map(str::to_string)
        .collect()
}

fn reclaim_terminals() -> BTreeSet<String> {
    let path = repo_root().join("infra/cluster/dev-scratch-reclaim.sh");
    let text = std::fs::read_to_string(&path).expect("dev-scratch-reclaim.sh reads");
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("RUN_TERMINALS='"))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "dev-scratch-reclaim.sh assigns RUN_TERMINALS='[...]' exactly once"
    );
    let json = lines[0]
        .strip_suffix('\'')
        .expect("RUN_TERMINALS closes its single quote on its line");
    serde_json::from_str::<Vec<String>>(json)
        .expect("RUN_TERMINALS is a JSON array of strings")
        .into_iter()
        .collect()
}

#[test]
fn the_worker_reclaim_retires_on_every_terminal_the_agent_run_protocol_declares() {
    let declared = declared_terminals();
    assert!(
        declared.len() >= 4,
        "agent-run declares its terminals: {declared:?}"
    );
    let known = reclaim_terminals();
    let missing: Vec<&String> = declared.difference(&known).collect();
    assert!(
        missing.is_empty(),
        "agent-run declares {missing:?} and the reclaim would keep every such run's worker"
    );
    let extra: Vec<&String> = known.difference(&declared).collect();
    assert!(
        extra.is_empty(),
        "the reclaim accepts {extra:?}, which agent-run does not declare"
    );
}

/// The list is the one the jq filter reads: a variable nothing passes
/// to jq would leave the literal in force and this pin judging a copy.
#[test]
fn the_reclaim_judges_a_closed_run_against_that_list() {
    let path = repo_root().join("infra/cluster/dev-scratch-reclaim.sh");
    let text = std::fs::read_to_string(&path).expect("dev-scratch-reclaim.sh reads");
    let judge: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("worker-terminal-invalid") || l.contains("(.outcome as $o"))
        .collect();
    assert!(
        judge
            .iter()
            .any(|l| l.contains("--argjson terminals \"$RUN_TERMINALS\"")
                && l.contains("$terminals | index($o)")),
        "the closed-run judgement reads RUN_TERMINALS: {judge:#?}"
    );
    assert!(
        !text.contains("[\"landed\",\"unreported\",\"died\",\"refused\"]"),
        "the inline terminal literal is gone"
    );
}
