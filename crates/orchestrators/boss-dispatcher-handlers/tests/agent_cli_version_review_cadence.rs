//! The agent CLI version review opens every Monday, one at a time, and the
//! existing silence sweep watches it (backlog be33c405).
use boss_core::calendar::Cadence;
use boss_dispatcher::rules::registry::parse_raw_path;
use boss_dispatcher_handlers::handlers::cadence_roster::{Guard, clock_cadences};
use chrono::{Datelike, Weekday};

const RULE: &str = "open-agent-cli-version-review-weekly";

#[test]
fn the_weekly_version_review_is_watched_with_its_exact_open_packet_guard() {
    let raw = parse_raw_path(boss_testing::dispatcher_rules_dir()).unwrap();
    let (cadences, _) = clock_cadences(&raw.rules);
    let review = cadences
        .iter()
        .find(|c| c.rule == RULE)
        .expect("the rule must not be invisible to the silence sweep");
    assert_eq!(review.kind, "agent-cli-version-review");
    assert_eq!(review.subject, "agent-cli-versions");
    assert_eq!(review.interval_min, 7 * 24 * 60);
    match review.guard.as_ref().unwrap() {
        Guard::OpenPacket { kind, subject, .. } => {
            assert_eq!(kind, &review.kind);
            assert_eq!(subject, &review.subject);
        }
        other => panic!("suppression must name its holding packet: {other:?}"),
    }
    let row = raw.rules.iter().find(|r| r.name == RULE).unwrap();
    let schedule = row.schedule.as_ref().unwrap();
    assert_eq!(schedule.cadence, Cadence::Weekly);
    assert_eq!(schedule.anchor_date.weekday(), Weekday::Mon);
}
