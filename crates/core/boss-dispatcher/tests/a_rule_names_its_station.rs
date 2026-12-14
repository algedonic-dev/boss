//! Every dispatcher rule the tree authors names the standing station it
//! runs for — car 1 of design 3d91184f (backlog 096a4354, piece 2 of
//! 6ecb5480; parent design 4b27a65a, station-tree.md section 6: "the
//! dispatcher becomes three rows of one binary, each in a different
//! station").
//!
//! WHY A KEY ON THE RULE (D1). David decided on 2026-12-08 that a rule's
//! station is data on the rule, not derived per firing: a clock rule has
//! no packet to derive from, and a rule attributed to a different station
//! firing by firing leaves "which station runs rule X" with no answer
//! (D5). So the file carries `station = "<id>"`, the seed writes it to
//! `dispatcher_rules.station`, and this pin holds every file to an ACTIVE
//! STANDING row of the tree — the same check the automation rows pass
//! (`every_automation_names_a_standing_station_of_the_tree`, boss-jobs),
//! through the same function, so the two cannot disagree about what a
//! host is.
//!
//! The backfill (D4) gave a rule naming one job kind in its trigger or
//! `when` that workflow's `metadata.owner`, and every other rule the
//! root. The derivation was not kept: the files are the record now, and
//! re-parenting a rule is one line in its file and a version bump.

use boss_dispatcher::rules::registry::parse_raw_path;
use boss_jobs::seed_loader::load_stations;
use boss_jobs::station_seed::platform_stations_path;
use boss_jobs::station_tree::validate_hosts;
use boss_testing::dispatcher_rules_dir;

fn rule_hosts() -> Vec<(String, Option<String>)> {
    let dir = dispatcher_rules_dir();
    parse_raw_path(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .rules
        .into_iter()
        .map(|r| (r.name, r.station))
        .collect()
}

#[test]
fn every_dispatcher_rule_names_a_standing_station() {
    let stations = load_stations(platform_stations_path()).expect("the station bundle parses");
    let hosts = rule_hosts();
    assert!(
        hosts.len() > 100,
        "the authored directory read {} rules; a near-empty read is not a pass",
        hosts.len()
    );
    let failures = validate_hosts(
        hosts.iter().map(|(n, s)| (n.as_str(), s.as_deref())),
        &stations,
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The pin can fail: a rule naming no station, one naming an id no row
/// carries, and one naming a RETIRED row (a retired row is no host) are
/// each named, with what they named — the automation pin's own control.
#[test]
fn a_rule_that_stands_nowhere_is_named() {
    let stations = load_stations(platform_stations_path()).expect("the station bundle parses");
    let gates = stations
        .iter()
        .find(|s| s.name == "gates")
        .and_then(|s| s.id.clone())
        .expect("the bundle declares gates");
    let retired: Vec<_> = stations
        .into_iter()
        .map(|mut s| {
            if s.name == "gates" {
                s.status = boss_jobs::registry::WorkflowStatus::Retired;
            }
            s
        })
        .collect();
    let hosts = [
        ("no-station", None),
        ("unknown", Some("00000000-0000-4000-8000-000000000000")),
        ("at-a-retired-row", Some(gates.as_str())),
    ];
    assert_eq!(
        validate_hosts(hosts, &retired),
        vec![
            "no-station: names no host station (station)".to_string(),
            "unknown: station 00000000-0000-4000-8000-000000000000 is no active station of the tree"
                .to_string(),
            format!("at-a-retired-row: station {gates} is no active station of the tree"),
        ],
    );
}
