//! The weekly review's suppression is measured by the existing silence sweep.
use boss_dispatcher::rules::registry::parse_raw_path;
use boss_dispatcher_handlers::handlers::cadence_roster::{Guard, clock_cadences};

#[test]
fn the_weekly_capacity_review_is_watched_with_its_exact_open_packet_guard() {
    let raw = parse_raw_path(boss_testing::dispatcher_rules_dir()).unwrap();
    let (cadences, _) = clock_cadences(&raw.rules);
    let review = cadences
        .iter()
        .find(|c| c.rule == "open-capacity-review-weekly")
        .expect("the rule must not be invisible to the silence sweep");
    assert_eq!(review.kind, "capacity-review");
    assert_eq!(review.subject, "estate-capacity");
    assert_eq!(review.interval_min, 7 * 24 * 60);
    match review.guard.as_ref().unwrap() {
        Guard::OpenPacket { kind, subject, .. } => {
            assert_eq!(kind, &review.kind);
            assert_eq!(subject, &review.subject);
        }
        other => panic!("suppression must name its holding packet: {other:?}"),
    }
}
