//! WHICH BACKLOG ITEMS ARE ALARMS — the one rule every read that counts
//! backlog intake or triage load sets them apart by, until alarms are a
//! packet kind of their own (backlog 5fdf554f, design 97cb3a87), which
//! retires this module.
//!
//! WHY (design 47c74967 D3, decided by David 2026-11-28; backlog
//! 40cbb7ec). A dispatcher rule that finds something wrong files a
//! backlog item, so a watch that fires reads as work arriving: measured
//! 2026-11-28, 47 of the 1,386 open backlog items are a rule's alarms
//! (15 UNREPAIRED CHANGES, 12 ESTATE ALARM, 11 scratch-reclaim reds),
//! and the receiving yard, its inbound rate and the station load counted
//! each as backlog.
//!
//! BY THE FILING RULE, NEVER THE TITLE. Two recorded facts decide it:
//!
//! - `opened_by` is the rule family (`automation:rule:<name>`), which
//!   admission stamps from the signer and no later write may change
//!   ([`crate::opened_by`]). A person's or an agent's item is never one,
//!   whatever it is called, and neither is an item whose filer the record
//!   does not name: unknown counts as backlog, the louder answer.
//! - `input_channel` is an ALARM LANE ([`ALARM_LANES`]), the class the
//!   rule's own filing stamps. These are the lanes the rule
//!   `an-alarm-item-is-nominated-to-its-owning-seat` declares (backlog
//!   3eb9526b), so "an alarm item" means one thing to the seat that reads
//!   it and to the reads that count it; the test below holds the two
//!   equal (CLAUDE.md §9a). A rule's item in another lane — a fold item,
//!   lane `roadmap` — is work, and counts as work. The free-text
//!   `defect_class` key cannot decide it: none of the 54 open items a
//!   rule or a machine filed carries one.

use boss_core::job::Job;
use boss_core::role_of_record::is_family_member;
use serde_json::Value;

use crate::channels::{InputChannel, lane_of};

/// The kind an alarm is filed as until it has its own.
pub const ITEM_KIND: &str = "backlog-item";

/// The actor family a dispatcher rule signs as.
const RULE_FAMILY: &str = "automation:rule:";

/// The lanes a machine filer stamps on an alarm: a watch that fired, and
/// a run that went red.
pub const ALARM_LANES: [InputChannel; 2] = [InputChannel::Telemetry, InputChannel::PipelineFailure];

/// PURE: is this packet a backlog item an alarm rule filed?
pub fn is_alarm_item(job: &Job) -> bool {
    let rule_filed = job
        .metadata
        .get(crate::opened_by::OPENED_BY_KEY)
        .and_then(Value::as_str)
        .is_some_and(|filer| is_family_member(RULE_FAMILY, filer));
    let lane = lane_of(&job.metadata).lane;
    job.kind == ITEM_KIND && rule_filed && ALARM_LANES.iter().any(|l| l.label() == lane)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(kind: &str, title: &str, metadata: Value) -> Job {
        let mut j = Job::new(
            kind,
            boss_core::job::Subject::new("custom", "s"),
            title,
            "emp-david",
            boss_core::job::Priority::Standard,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap(),
        );
        j.metadata = metadata;
        j
    }

    /// Every alarm rule with an item open on 2026-11-28, in the shape its
    /// filing has: the family member admission stamped, and its lane.
    #[test]
    fn an_item_an_alarm_rule_filed_is_an_alarm() {
        for (rule, lane) in [
            (
                "a-changes-held-car-is-returned-and-alarmed-until-repaired",
                "telemetry/monitoring",
            ),
            (
                "an-unheld-ready-review-past-its-bound-is-alarmed",
                "telemetry/monitoring",
            ),
            ("estate-alarm-on-comparison", "telemetry/monitoring"),
            (
                "a-silent-factory-holding-claimed-work-is-alarmed",
                "telemetry/monitoring",
            ),
            (
                "an-old-held-review-backlog-is-alarmed",
                "telemetry/monitoring",
            ),
            (
                "file-backlog-items-on-dev-scratch-reclaim-red",
                "pipeline-failure",
            ),
        ] {
            let md = json!({
                "opened_by": format!("automation:rule:{rule}"),
                "input_channel": lane,
            });
            assert!(
                is_alarm_item(&item("backlog-item", "any title", md)),
                "{rule}"
            );
        }
    }

    /// Each near miss is backlog: the title decides nothing, the filer
    /// must be a rule, the lane must be an alarm's, and a record that
    /// does not say is counted as backlog rather than set apart.
    #[test]
    fn a_title_a_lane_or_a_rule_alone_is_not_an_alarm() {
        let rule = "automation:rule:estate-alarm-on-comparison";
        for (why, kind, md) in [
            (
                "an agent's item about an alarm",
                "backlog-item",
                json!({"opened_by": "agent-claude", "input_channel": "telemetry/monitoring"}),
            ),
            (
                "another automaton's item",
                "backlog-item",
                json!({"opened_by": "automation:cluster-deploy-runner",
                       "input_channel": "telemetry/monitoring"}),
            ),
            (
                "a rule's fold item",
                "backlog-item",
                json!({"opened_by": "automation:rule:file-a-fold-item-when-a-design-reaches-its-fold",
                       "input_channel": "roadmap"}),
            ),
            (
                "a rule's item with no lane",
                "backlog-item",
                json!({"opened_by": rule}),
            ),
            (
                "an item whose filer is not recorded",
                "backlog-item",
                json!({"input_channel": "telemetry/monitoring"}),
            ),
            (
                "the family prefix names no rule",
                "backlog-item",
                json!({"opened_by": "automation:rule:", "input_channel": "telemetry/monitoring"}),
            ),
            (
                "a filer that is not text",
                "backlog-item",
                json!({"opened_by": [rule], "input_channel": "telemetry/monitoring"}),
            ),
            (
                "another kind",
                "user-feedback",
                json!({"opened_by": rule, "input_channel": "telemetry/monitoring"}),
            ),
        ] {
            assert!(
                !is_alarm_item(&item(kind, "ESTATE ALARM: disk_tight:cp-1", md)),
                "{why}"
            );
        }
    }

    /// The lanes live twice: here, and in the args of the rule that
    /// nominates an alarm's item to its seat. One fact, held equal.
    #[test]
    fn the_alarm_lanes_are_the_ones_the_nomination_rule_declares() {
        let rule = std::fs::read_to_string(
            boss_testing::repo_root()
                .join("infra/dispatcher/rules/an-alarm-item-is-nominated-to-its-owning-seat.toml"),
        )
        .expect("the nomination rule is in the tree");
        let declared = ALARM_LANES.map(InputChannel::label).join(",");
        assert!(
            rule.contains(&format!(r#"lanes = "\"{declared}\"""#)),
            "the rule's `lanes` and alarm_items::ALARM_LANES drifted; here: {declared}"
        );
    }
}
