//! A dispatcher firing names the machine of the station its rule runs
//! for — car 2 of design 3d91184f (backlog 096a4354, piece 2 of
//! 6ecb5480), first part.
//!
//! D2: a rule's firing is attributed to the `automation:dispatcher*` row
//! standing at the rule's station, else at its nearest ancestor that has
//! one, the root row last. D3: AUTHORITY DOES NOT MOVE — every write a
//! rule fires still signs `rule:<name>`, answered through the root row's
//! `automation:rule:` family, because one process holds one credential
//! and letting it choose per write which of three ids to sign as is the
//! self-assertion design abf9eeae removed. So the three rows are held to
//! one role here: a row narrowed without the successor design that gives
//! it a credential of its own would change nothing the policy reads, and
//! this pin makes that fail the build instead of passing in silence.

use boss_dispatcher::rules::attribution::{executed_by, is_dispatcher_row};
use boss_dispatcher::rules::registry::{Registry, parse_raw_path};
use boss_jobs::agents::automations::{
    AutomationActor, load_automations_dir, platform_automations_path,
};
use boss_jobs::seed_loader::load_stations;
use boss_jobs::station_seed::platform_stations_path;
use boss_jobs::stations::StationSpec;
use boss_testing::dispatcher_rules_dir;
use std::path::Path;

fn stations() -> Vec<StationSpec> {
    load_stations(platform_stations_path()).expect("the station bundle parses")
}

fn automations() -> Vec<AutomationActor> {
    load_automations_dir(Path::new(platform_automations_path()))
        .expect("the automation bundle parses")
}

fn authored() -> Registry {
    let dir = dispatcher_rules_dir();
    let raw = parse_raw_path(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    Registry::from_raw(raw).expect("the authored rules compile")
}

/// Every authored rule resolves to a dispatcher row, each to the one its
/// file's station names (3d91184f §4): a CHANGES verdict's return to
/// Engineering's row, a capacity refusal's alarm to Operations', a
/// step-ready notice to the root's. A red gate's return also stands at
/// the root, because car 1's D4 backfill found no one job kind in its
/// trigger to take an owner from — §4's "or the row its derived station
/// resolves to".
#[test]
fn every_authored_rule_is_attributed_to_its_stations_dispatcher_row() {
    let (registry, refused) = authored().attributed(&stations(), &automations());
    assert!(refused.is_empty(), "{}", refused.join("\n"));
    assert!(
        registry.rules().len() > 100,
        "the authored directory compiled {} rules; a near-empty read is not a pass",
        registry.rules().len()
    );
    for rule in registry.rules() {
        let who = registry.executed_by(&rule.name);
        assert!(
            who.is_some_and(is_dispatcher_row),
            "{}: attributed to {who:?}",
            rule.name
        );
    }
    for (rule, row) in [
        (
            "a-changes-verdict-returns-the-build-to-its-station",
            "automation:dispatcher-engineering",
        ),
        (
            "a-capacity-refusal-on-the-build-node-is-alarmed",
            "automation:dispatcher-operations",
        ),
        ("notify-assignee-on-step-ready", "automation:dispatcher"),
        (
            "a-red-gate-returns-the-build-to-its-station",
            "automation:dispatcher",
        ),
    ] {
        assert_eq!(registry.executed_by(rule), Some(row), "{rule}");
    }
}

/// FAIL CLOSED. An unread tree or an unread automation list attributes
/// NOTHING — every rule is named as refused and none is stamped — rather
/// than every firing landing on the root row, which would be a confident
/// record of a station nobody resolved.
#[test]
fn an_unread_tree_or_row_list_attributes_nothing() {
    let rules = authored().rules().len();
    for (s, a) in [(Vec::new(), automations()), (stations(), Vec::new())] {
        let (registry, refused) = authored().attributed(&s, &a);
        assert_eq!(refused.len(), rules, "every rule is named as refused");
        assert!(
            registry
                .rules()
                .iter()
                .all(|r| registry.executed_by(&r.name).is_none()),
            "an unresolved rule must carry no attribution"
        );
    }
    // Only the dispatcher family is a dispatcher row: another automation
    // standing at a rule's station is never its machine.
    let engineering = "4c5ddf6c-b8ed-4776-98d9-2f99553317c5";
    assert_eq!(
        executed_by(Some(engineering), &stations(), &automations()),
        Ok("automation:dispatcher-engineering".to_string())
    );
    assert!(!is_dispatcher_row("automation:dispatcherx"));
    assert!(!is_dispatcher_row(
        "automation:rule:notify-assignee-on-step-ready"
    ));
}

/// D3's pin: the three dispatcher rows hold ONE role, the root's.
#[test]
fn the_dispatcher_rows_hold_one_role() {
    let rows: Vec<AutomationActor> = automations()
        .into_iter()
        .filter(|a| is_dispatcher_row(&a.id))
        .collect();
    assert!(
        rows.len() >= 3,
        "read {} dispatcher rows; the tree declares three",
        rows.len()
    );
    let failures = one_role(&rows);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The pin can fail: a row narrowed away from the root's role is named.
#[test]
fn a_dispatcher_row_narrowed_alone_is_named() {
    let mut rows: Vec<AutomationActor> = automations()
        .into_iter()
        .filter(|a| is_dispatcher_row(&a.id))
        .collect();
    let narrowed = rows
        .iter_mut()
        .find(|a| a.id == "automation:dispatcher-operations")
        .expect("the tree declares the operations row");
    narrowed.role = "auditor".into();
    assert_eq!(
        one_role(&rows),
        vec![
            "automation:dispatcher-operations holds auditor, the root automation:dispatcher holds platform-admin"
                .to_string()
        ]
    );
}

fn one_role(rows: &[AutomationActor]) -> Vec<String> {
    let Some(root) = rows.iter().find(|a| a.id == "automation:dispatcher") else {
        return vec!["no root automation:dispatcher row".to_string()];
    };
    rows.iter()
        .filter(|a| a.role != root.role)
        .map(|a| {
            format!(
                "{} holds {}, the root {} holds {}",
                a.id, a.role, root.id, root.role
            )
        })
        .collect()
}
