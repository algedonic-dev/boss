//! The `file-backlog-items-on-database-damage` rule
//! (`infra/dispatcher/rules/`): a maintenance-database-integrity packet
//! closing `failed` hands its run step to the chore judge, which files one
//! critical backlog-item per damaged object while none is open for it
//! (backlog 8eb77136, design 61132475).

use boss_dispatcher::rules::expr::{NoHelpers, Value};
use boss_dispatcher::rules::registry::match_event;

mod common;

const RULE: &str = "file-backlog-items-on-database-damage";
const KIND: &str = "maintenance-database-integrity";

fn closed(kind: &str, outcome: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": "c1", "closed_on": "2026-12-26", "title": "Database damage check",
        "kind": kind, "outcome": outcome, "subject_id": KIND, "parent_step_id": null
    })
}

#[test]
fn a_failed_check_reaches_the_judge_once_and_asks_for_critical_items() {
    let payload = closed(KIND, serde_json::json!("failed"));
    let hits = match_event(
        &common::authored_rule(RULE),
        "jobs.job.closed",
        &payload,
        &NoHelpers,
    )
    .matched;
    assert_eq!(hits.len(), 1);
    let inv = &hits[0].invocations[0];
    assert_eq!(inv.handler, "maintenance.chore.file_reds");
    for (name, value) in [
        ("step", "run"),
        ("design", "61132475"),
        ("area", "postgres"),
        ("priority", "critical"),
        ("no_red_failure_route", "check:died"),
    ] {
        let got = inv.args.iter().find(|(n, _)| n == name).map(|(_, v)| v);
        assert_eq!(got, Some(&Value::String(value.into())), "{name}");
    }
}

#[test]
fn a_clean_check_and_every_other_close_reach_nothing() {
    for (kind, outcome) in [
        (KIND, serde_json::json!("completed")),
        (KIND, serde_json::Value::Null),
        (
            "maintenance-break-glass-deposit",
            serde_json::json!("failed"),
        ),
    ] {
        let hits = match_event(
            &common::authored_rule(RULE),
            "jobs.job.closed",
            &closed(kind, outcome.clone()),
            &NoHelpers,
        )
        .matched;
        assert!(hits.is_empty(), "{kind} {outcome}");
    }
}
