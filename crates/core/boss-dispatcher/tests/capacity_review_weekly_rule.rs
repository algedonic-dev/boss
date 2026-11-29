//! Weekly capacity review keeps firing after an open review suppresses a week.
use boss_core::calendar::Cadence;
use boss_dispatcher::rules::expr::{EvalError, HelperResolver, Value};
use boss_dispatcher::rules::registry::{Registry, parse_raw_path};
use boss_dispatcher::rules::schedule_runner::ScheduleRunner;
use chrono::{Datelike, Days, NaiveDate, Weekday};
use std::collections::HashMap;
mod common;

const RULE: &str = "open-capacity-review-weekly";
const SUBJECT: &str = "estate-capacity";
struct Open(bool);
impl HelperResolver for Open {
    fn call(&self, name: &str, args: &[Value]) -> Result<Value, EvalError> {
        assert_eq!(name, "open_job_exists");
        assert_eq!(
            args,
            [
                Value::String("capacity-review".into()),
                Value::String(SUBJECT.into())
            ]
        );
        Ok(Value::Bool(self.0))
    }
}
fn monday() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 16).unwrap()
}
fn fire(
    reg: &Registry,
    day: NaiveDate,
    open: bool,
) -> Vec<boss_dispatcher::rules::registry::MatchedRule> {
    let (hits, payload) = ScheduleRunner::matched_for_day(reg, &HashMap::new(), day, &Open(open));
    assert_eq!(
        payload["_day"],
        serde_json::json!(day.format("%Y-%m-%d").to_string())
    );
    hits
}

#[test]
fn an_open_review_suppresses_a_twin_but_does_not_retire_next_weeks_firing() {
    let registry = common::authored_rule(RULE);
    assert!(fire(&registry, monday(), true).is_empty());
    assert!(fire(&registry, monday() + Days::new(7), true).is_empty());
    let hits = fire(&registry, monday() + Days::new(14), false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].invocations.len(), 1);
    let call = &hits[0].invocations[0];
    assert_eq!(call.handler, "jobs.spawn");
    let arg = |key: &str| &call.args.iter().find(|(k, _)| k == key).unwrap().1;
    assert_eq!(arg("kind"), &Value::String("capacity-review".into()));
    assert_eq!(arg("subject"), &Value::String(SUBJECT.into()));
    assert_eq!(arg("subject_kind"), &Value::String("custom".into()));
}

#[test]
fn the_rule_is_weekly_on_monday_and_no_other_day_fires() {
    let registry = common::authored_rule(RULE);
    assert_eq!(monday().weekday(), Weekday::Mon);
    assert_eq!(fire(&registry, monday(), false).len(), 1);
    for offset in 1..7 {
        assert!(fire(&registry, monday() + Days::new(offset), false).is_empty());
    }
    let raw = parse_raw_path(boss_testing::dispatcher_rules_dir()).unwrap();
    let row = raw.rules.iter().find(|r| r.name == RULE).unwrap();
    let schedule = row.schedule.as_ref().unwrap();
    assert_eq!(schedule.cadence, Cadence::Weekly);
    assert_eq!(schedule.anchor_date.weekday(), Weekday::Mon);
    assert_eq!(
        row.when.as_deref(),
        Some("NOT open_job_exists(\"capacity-review\", \"estate-capacity\")")
    );
}
