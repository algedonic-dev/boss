use boss_testing::repo_root;

#[test]
fn the_oldest_held_review_has_a_reporting_rule() {
    let root = repo_root();
    let rule = root.join("infra/dispatcher/rules/an-old-held-review-backlog-is-alarmed.toml");
    let source = std::fs::read_to_string(rule).expect("the held-review backlog has a rule");
    assert!(source.contains("handler = \"jobs.held_review_age_watch\""));
    assert!(source.contains("cadence = \"hourly\""));
}
