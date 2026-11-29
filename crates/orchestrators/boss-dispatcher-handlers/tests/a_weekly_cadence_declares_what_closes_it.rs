//! A clock rule that opens work weekly or slower declares what closes it
//! (design 47c74967 Q4, David 2026-11-28, backlog 21679131).
//!
//! `department-retros-weekly` had neither of the two things that bound a
//! cadence: a guard that files nothing while one packet is open, or an
//! exit when the next one opens. On 2026-11-28 47 department retros and 6
//! protocol retros stood open behind it. This pin derives each such
//! rule's kinds from the shipped rules and asks the rule or the kind's
//! own row for one of the two. A kind its own rules close within the hour
//! is named below with its reason.

use std::collections::BTreeSet;

use boss_core::calendar::Cadence;
use boss_dispatcher::rules::registry::{RawRule, parse_raw_path};
use boss_dispatcher_handlers::handlers::cadence_roster::{
    Guard, RETRO_OPEN, cadence_interval_minutes, clock_cadences, string_literal,
};
use boss_dispatcher_handlers::handlers::jobs_supersede_by_next::{
    HANDLER, SUPERSEDED, SUPERSEDED_BY,
};
use boss_jobs::registry::{WorkflowSpec, platform_bundle_path};
use boss_jobs::seed_loader::load_workflows;
use boss_testing::dispatcher_rules_dir;

/// Kinds whose own rules close the packet with no successor needed.
const CLOSED_BY_THEIR_OWN_RULES: &[(&str, &str)] = &[(
    "ops-request",
    "the ops runner answers it and ops.judge closes it, whether the verb succeeded or not",
)];

fn rules() -> Vec<RawRule> {
    parse_raw_path(dispatcher_rules_dir())
        .expect("parse the shipped rule directory")
        .rules
}

fn weekly_or_slower(cadence: Cadence) -> bool {
    cadence_interval_minutes(cadence).is_some_and(|m| m >= 7 * 24 * 60)
}

/// The kinds the shipped rules run the supersession over.
fn superseded_kinds(rules: &[RawRule]) -> BTreeSet<String> {
    rules
        .iter()
        .flat_map(|r| &r.do_steps)
        .filter(|d| d.handler == HANDLER)
        .map(|d| {
            string_literal(d.args.get("kind").map(String::as_str).unwrap_or_default())
                .expect("the supersession names its kind as a literal")
        })
        .collect()
}

/// `(rule, kind, guarded)` for every packet a weekly-or-slower rule opens.
/// The roster derivation answers for every literal `(kind, subject)`; a
/// retro firing's per-department half has no literal subject, so its kind
/// is read off the same args.
fn opened(rules: &[RawRule]) -> Vec<(String, String, bool)> {
    let (cadences, _) = clock_cadences(rules);
    let literal = cadences
        .into_iter()
        .filter(|c| c.interval_min >= 7 * 24 * 60)
        .map(|c| {
            let guarded = matches!(
                &c.guard,
                Some(Guard::OpenPacket { kind, subject, .. })
                    if *kind == c.kind && *subject == c.subject
            );
            (c.rule, c.kind, guarded)
        });
    let departments = rules
        .iter()
        .filter(|r| {
            r.schedule
                .as_ref()
                .is_some_and(|s| weekly_or_slower(s.cadence))
        })
        .flat_map(|r| r.do_steps.iter().map(move |d| (r, d)))
        .filter(|(_, d)| d.handler == RETRO_OPEN)
        .map(|(r, d)| {
            let kind = string_literal(
                d.args
                    .get("department_kind")
                    .map(String::as_str)
                    .unwrap_or_default(),
            )
            .expect("retro.open names its department kind as a literal");
            (r.name.clone(), kind, false)
        });
    literal.chain(departments).collect()
}

/// Whether the kind's row declares a withdrawn `superseded` terminal its
/// `superseded_by` marker opens.
fn declares_the_exit(workflows: &[WorkflowSpec], kind: &str) -> bool {
    workflows
        .iter()
        .find(|w| w.kind == kind)
        .and_then(|w| w.steps.iter().find(|s| s.title == SUPERSEDED))
        .is_some_and(|s| {
            s.terminal.is_some()
                && s.metadata_defaults["outcome_kind"] == "withdrawn"
                && s.ready_when
                    .contains(&format!("job.metadata.{SUPERSEDED_BY}"))
        })
}

#[test]
fn every_weekly_cadence_is_bounded_by_a_guard_a_successor_or_its_own_rules() {
    let rules = rules();
    let workflows = load_workflows(platform_bundle_path()).expect("the platform bundle parses");
    let superseded = superseded_kinds(&rules);
    let opened = opened(&rules);
    let kinds: BTreeSet<&str> = opened.iter().map(|(_, k, _)| k.as_str()).collect();
    for known in ["department-retro", "protocol-retro", "capacity-review"] {
        assert!(
            kinds.contains(known),
            "the derivation sees {known}: {opened:?}"
        );
    }
    let unbounded: Vec<String> = opened
        .iter()
        .filter(|(_, kind, guarded)| {
            !guarded
                && CLOSED_BY_THEIR_OWN_RULES.iter().all(|(k, _)| k != kind)
                && !(superseded.contains(kind) && declares_the_exit(&workflows, kind))
        })
        .map(|(rule, kind, _)| format!("{rule} opens {kind}"))
        .collect();
    assert!(
        unbounded.is_empty(),
        "a rule that opens work weekly or slower declares what closes it: guard it with \
         NOT open_job_exists(kind, subject), or give the kind a withdrawn `{SUPERSEDED}` \
         terminal on `job.metadata.{SUPERSEDED_BY}` and name it in a `{HANDLER}` step. \
         Unbounded: {unbounded:?}"
    );
}

/// The other direction: a supersession that names a kind whose row has no
/// exit would mark packets nothing closes, and one that names a kind no
/// weekly rule opens is closing work nobody declared recurring.
#[test]
fn the_supersession_names_only_recurring_kinds_that_declare_the_exit() {
    let rules = rules();
    let workflows = load_workflows(platform_bundle_path()).expect("the platform bundle parses");
    let opened: BTreeSet<String> = opened(&rules).into_iter().map(|(_, k, _)| k).collect();
    for kind in superseded_kinds(&rules) {
        assert!(
            declares_the_exit(&workflows, &kind),
            "{kind} declares no withdrawn `{SUPERSEDED}` terminal on `{SUPERSEDED_BY}`"
        );
        assert!(
            opened.contains(&kind),
            "no weekly or slower rule opens {kind}"
        );
    }
}
