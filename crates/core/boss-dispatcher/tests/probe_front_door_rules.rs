//! The two rules that keep the front door watched from outside (backlog
//! 183d241d, row A1 of design 8b43be21): `probe-front-door-daily` files
//! the read-only `probe-front-door` for boss-gcp every day, and
//! `watch-probe-front-door` judges its verdict with `ops.judge` in watch
//! mode — one urgent alarm for any run that is not clean.
//!
//! The script's own verdict line, and the watch's pattern over it, are run
//! over the script's REAL output in
//! `crates/core/boss-testing/tests/probe_front_door_sh.rs`; this file pins
//! the rules' shape and the predicate.

use boss_dispatcher::rules::expr::{NoHelpers, Value};
use boss_dispatcher::rules::registry::parse_raw_path;
use boss_dispatcher::rules::schedule_runner::ScheduleRunner;
use chrono::NaiveDate;
use std::collections::HashMap;

mod common;

const RULE: &str = "probe-front-door-daily";
const WATCH: &str = "watch-probe-front-door";
const VERB: &str = "probe-front-door";

fn text<'a>(args: &'a [(String, Value)], k: &str) -> Option<&'a str> {
    args.iter()
        .find(|(n, _)| n == k)
        .and_then(|(_, v)| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        })
}

#[test]
fn the_day_files_one_probe_for_boss_gcp() {
    let reg = common::authored_rule(RULE);
    let day = NaiveDate::from_ymd_opt(2026, 12, 3).expect("a day");
    let (matched, _) = ScheduleRunner::matched_for_day(&reg, &HashMap::new(), day, &NoHelpers);
    assert_eq!(matched.len(), 1, "the rule fires once a day: {matched:?}");
    let inv = &matched[0].invocations;
    assert_eq!(inv.len(), 1, "one spawn: {inv:?}");
    assert_eq!(inv[0].handler, "jobs.spawn");
    let args = &inv[0].args;
    assert_eq!(text(args, "kind"), Some("ops-request"));
    // An identity this rule alone files, so the silence sweep derives
    // `ops-request/front-door`.
    assert_eq!(text(args, "subject"), Some("front-door"));
    let vals: Vec<&Value> = args.iter().map(|(_, v)| v).collect();
    for want in [VERB, "boss-gcp"] {
        assert!(
            vals.contains(&&Value::String(want.into())),
            "{want} rides the spawn: {args:?}"
        );
    }
    // Nothing else does: the closed list in the tree is the question.
    assert!(
        !args.iter().any(|(k, _)| k == "metadata.args"),
        "no argument rides the spawn: {args:?}"
    );
}

/// No `when`: the read is idempotent, and a `NOT open_*` guard would let
/// one unfinished request retire the cadence.
#[test]
fn the_daily_probe_carries_no_dedup_guard() {
    let raw = parse_raw_path(boss_testing::dispatcher_rules_dir())
        .expect("parse the shipped rule directory");
    let rule = raw
        .rules
        .iter()
        .find(|r| r.name == RULE)
        .unwrap_or_else(|| panic!("{RULE} is not in the shipped directory"));
    assert_eq!(rule.when, None, "`{RULE}` acquired a `when`");
}

fn watch_invocations(outcome: &str) -> Vec<Vec<(String, Value)>> {
    let reg = common::authored_rule(WATCH);
    let closed = serde_json::json!({
        "id": "11111111-1111-1111-1111-111111111111",
        "closed_on": "2026-12-02",
        "kind": "ops-request",
        "outcome": outcome,
        "title": "read what the public names answer from outside",
        "subject_id": "front-door",
        "parent_step_id": null,
    });
    boss_dispatcher::rules::registry::match_event(&reg, "jobs.job.closed", &closed, &NoHelpers)
        .matched
        .iter()
        .flat_map(|h| h.invocations.iter())
        .filter(|i| i.handler == "ops.judge")
        .map(|i| i.args.clone())
        .collect()
}

#[test]
fn the_watch_hears_every_close_and_files_no_follow_on() {
    for outcome in ["answered", "failed", "indeterminate", "refused"] {
        let inv = watch_invocations(outcome);
        assert_eq!(inv.len(), 1, "{outcome}: one ops.judge do: {inv:?}");
        assert_eq!(text(&inv[0], "verb"), Some(VERB));
        for k in ["then_verb", "then_host", "then_args"] {
            assert!(text(&inv[0], k).is_none(), "a watch names no {k}");
        }
    }
    assert!(watch_invocations("cancelled").is_empty());
}

/// `when` holds for a clean run and for nothing else: not for no rows, not
/// for one wrong or one missing answer, not for a control nobody reported.
#[test]
fn the_watch_holds_for_a_clean_run_alone() {
    let a = watch_invocations("answered").remove(0);
    let pattern = text(&a, "verdict_pattern").expect("verdict_pattern");
    assert!(!pattern.contains('\\'), "no backslash survives boss-expr");
    assert!(
        pattern.starts_with("^probe-front-door: READ ") && pattern.ends_with('$'),
        "anchored, in the probe's voice: {pattern}"
    );
    let when_src = text(&a, "when").expect("when");
    let when = boss_dispatcher::rules::expr::parse(when_src)
        .unwrap_or_else(|e| panic!("when {when_src:?}: {e}"));
    let holds = |rows: i64, wrong: i64, unanswered: i64, control: i64| {
        boss_dispatcher::rules::expr::eval(
            &when,
            &boss_dispatcher::rules::expr::Context {
                payload: &serde_json::json!({
                    "rows": rows, "wrong": wrong, "unanswered": unanswered,
                    "control_reported": control
                }),
                helpers: &NoHelpers,
            },
        )
        .unwrap_or_else(|e| panic!("{when_src:?}: {e}"))
    };
    assert_eq!(holds(18, 0, 0, 1), Value::Bool(true), "a clean run");
    for (rows, wrong, unanswered, control) in
        [(0, 0, 0, 1), (18, 1, 0, 1), (18, 0, 1, 1), (18, 0, 0, 0)]
    {
        assert_eq!(
            holds(rows, wrong, unanswered, control),
            Value::Bool(false),
            "rows {rows}, wrong {wrong}, unanswered {unanswered}, control {control}"
        );
    }
}
