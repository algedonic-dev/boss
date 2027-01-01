use boss_dispatcher::rules::registry::parse_raw_dir;
use boss_jobs::{audience::Audience, registry::seedable_platform_workflows};
use boss_testing::dispatcher_rules_dir;

#[test]
fn the_authored_registry_does_not_push_ordinary_triage_to_an_agent() {
    let registry = parse_raw_dir(&dispatcher_rules_dir()).expect("parse the authored rules");
    let nominators: Vec<_> = registry
        .rules
        .iter()
        .filter(|rule| {
            rule.name == "untriaged-backlog-is-nominated-to-its-seat-hourly"
                || rule
                    .do_steps
                    .iter()
                    .any(|step| step.handler == "jobs.nominate_untriaged_batch")
        })
        .map(|rule| rule.name.as_str())
        .collect();
    assert!(
        nominators.is_empty(),
        "ordinary triage must wait for a station pull: {nominators:?}"
    );

    let alarm = registry
        .rules
        .iter()
        .find(|rule| rule.name == "an-alarm-item-is-nominated-to-its-owning-seat")
        .expect("the separately decided alarm reader");
    assert!(
        alarm
            .do_steps
            .iter()
            .any(|step| step.handler == "jobs.nominate_station_seat")
    );
}

#[test]
fn ordinary_triage_has_a_role_audience_and_an_analyst_block() {
    let triage = seedable_platform_workflows()
        .into_iter()
        .find(|workflow| workflow.kind == "backlog-item")
        .and_then(|workflow| {
            workflow
                .steps
                .into_iter()
                .find(|step| step.title == "triage")
        })
        .expect("the backlog-item triage step");
    assert_eq!(
        triage.audience,
        Some(Audience::Role("platform-admin".to_owned()))
    );
    assert_eq!(
        triage.agent.as_ref().map(|agent| agent.profile.as_str()),
        Some("analyst")
    );
}
