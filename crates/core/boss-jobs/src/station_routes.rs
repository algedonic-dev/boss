//! Parent-owned route declarations for the station stack (ac03ddee, position 3).

use std::collections::{BTreeMap, BTreeSet};

use boss_events::outbox::MAX_STAGED_EVENT_BYTES;
use serde::{Deserialize, Serialize};

use crate::registry::{WorkflowSpec, WorkflowStatus};
use crate::station_returns::{MAX_NAMES, ReturnContract, valid_name};
use crate::station_tree::tree_rows;
use crate::stations::{StationSpec, StationTrustBoundary};

// Each child can cover its current contract and stage a disjoint replacement
// before that replacement is published (review 63d32cf8).
const MAX_ROUTE_RULES_PER_SOURCE: usize = 2 * MAX_NAMES;

/// Count encoded bytes without buffering an oversized declaration. A future
/// publisher must still check the complete event envelope before staging it.
struct DeclarationBudget(usize);

impl std::io::Write for DeclarationBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| {
            std::io::Error::other(format!(
                "encoded routing declaration exceeds {MAX_STAGED_EVENT_BYTES} bytes"
            ))
        })?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One version of a parent's routing rules, keyed by stable station IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationRouteSet {
    pub parent: String,
    pub version: i32,
    pub rules: Vec<StationRoute>,
}

/// One exact draft checked against the registry at preparation time.
/// Publication needs its own authority check and must revalidate in the
/// transaction that writes it. A protected destination requires David's
/// release before any of its routes can go live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRoutingPublication {
    pub draft_event: uuid::Uuid,
    pub draft: StationRouteSet,
    pub protected_destinations: BTreeMap<String, StationTrustBoundary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationRoute {
    pub from: String,
    pub outcome: String,
    /// Stable ID of another child, or `return` to pop the parent's frame.
    pub to: String,
}

/// The parent station's routing decision for one returned child outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReturnRoute {
    Child { station: String },
    ReturnToEnclosingStation,
    Unrouted,
}

impl StationRouteSet {
    /// Resolve a return against the parent's published declaration. The caller
    /// supplies the parent of the returning frame and obtains the route set
    /// from the live registry. The applying transaction still checks the
    /// target's active version and admission rules.
    pub fn resolve_return(
        &self,
        parent: &str,
        child: &str,
        outcome: &str,
    ) -> Result<ReturnRoute, String> {
        if self.parent != parent {
            return Err(format!(
                "routing declaration for `{}` cannot resolve a return to `{parent}`",
                self.parent
            ));
        }
        let mut matching = self
            .rules
            .iter()
            .filter(|rule| rule.from == child && rule.outcome == outcome);
        let Some(rule) = matching.next() else {
            return Ok(ReturnRoute::Unrouted);
        };
        if matching.next().is_some() {
            return Err(format!(
                "routing source `{child}` repeats outcome `{outcome}`"
            ));
        }
        match rule.to.as_str() {
            "return" => Ok(ReturnRoute::ReturnToEnclosingStation),
            target if target.trim().is_empty() => Err(format!(
                "routing source `{child}` has no destination for outcome `{outcome}`"
            )),
            target => Ok(ReturnRoute::Child {
                station: target.to_owned(),
            }),
        }
    }

    /// Check a declaration against one station and workflow snapshot.
    ///
    /// The caller must obtain the complete snapshot. This validation
    /// neither grants publication authority nor changes an active route.
    pub fn validate(
        &self,
        stations: &[StationSpec],
        workflows: &[WorkflowSpec],
    ) -> Result<(), String> {
        if self.version < 1 {
            return Err("station routing rule set version must be positive".into());
        }
        let mut active = BTreeMap::new();
        for station in tree_rows(stations) {
            if let Some(id) = station.id.as_deref()
                && active.insert(id, station).is_some()
            {
                return Err(format!("station id `{id}` names multiple active rows"));
            }
        }
        let parent = active
            .get(self.parent.as_str())
            .ok_or_else(|| format!("routing parent `{}` is not active", self.parent))?;
        let is_child = |id: &str| {
            active
                .get(id)
                .is_some_and(|row| row.parent.as_deref() == Some(self.parent.as_str()))
        };

        let child_count = active.keys().filter(|id| is_child(id)).count();
        let declaration_limit = child_count.saturating_mul(MAX_ROUTE_RULES_PER_SOURCE);
        if self.rules.len() > declaration_limit {
            return Err(format!(
                "routing parent `{}` allows at most {declaration_limit} rules for its {child_count} active children",
                self.parent
            ));
        }
        serde_json::to_writer(DeclarationBudget(MAX_STAGED_EVENT_BYTES), self)
            .map_err(|error| error.to_string())?;

        let mut outcomes_by_source = BTreeMap::<&str, BTreeSet<&str>>::new();
        for rule in &self.rules {
            if !is_child(&rule.from) {
                return Err(format!(
                    "routing source `{}` is not an active child of `{}`",
                    rule.from, self.parent
                ));
            }
            if !valid_name(&rule.outcome) {
                return Err(format!(
                    "routing source `{}` names an invalid outcome",
                    rule.from
                ));
            }
            let outcomes = outcomes_by_source.entry(&rule.from).or_default();
            if !outcomes.insert(&rule.outcome) {
                return Err(format!(
                    "routing source `{}` repeats outcome `{}`",
                    rule.from, rule.outcome
                ));
            }
            if outcomes.len() > MAX_ROUTE_RULES_PER_SOURCE {
                return Err(format!(
                    "routing source `{}` allows at most {MAX_ROUTE_RULES_PER_SOURCE} rules",
                    rule.from
                ));
            }
            if rule.to == "return" {
                if parent.parent.is_none() {
                    return Err(format!(
                        "routing parent `{}` has no enclosing station to return to",
                        self.parent
                    ));
                }
            } else if !is_child(&rule.to) {
                return Err(format!(
                    "routing destination `{}` is not an active child of `{}`",
                    rule.to, self.parent
                ));
            }
        }

        // Require current coverage while allowing explicit routes for a
        // forthcoming contract. The parent must be able to prepare those
        // routes before the child's changed contract can be published.
        for (&id, row) in active.iter().filter(|(id, _)| is_child(id)) {
            let Some(kind) = row.admits_with.as_deref() else {
                continue;
            };
            let mut versions = workflows
                .iter()
                .filter(|version| version.kind == kind && version.status == WorkflowStatus::Active);
            let Some(workflow) = versions.next().filter(|_| versions.next().is_none()) else {
                return Err(format!(
                    "routing child `{id}` requires one active workflow `{kind}`"
                ));
            };
            if let Some(contract) = ReturnContract::read(workflow)
                .map_err(|why| format!("routing child `{id}`: {why}"))?
            {
                for outcome in &contract.outcomes {
                    let covered = outcomes_by_source
                        .get(id)
                        .is_some_and(|routes| routes.contains(outcome.outcome.as_str()));
                    if !covered {
                        return Err(format!(
                            "routing parent `{}` does not route outcome `{}` from child `{id}`",
                            self.parent, outcome.outcome
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use serde_json::json;

    use super::{ReturnRoute, StationRouteSet};
    use crate::registry::{WorkflowSpec, WorkflowStatus};
    use crate::station_queue::StationPredicate;
    use crate::stations::{StationKind, StationSpec};

    const PARENT: &str = "d9de09e9-0181-4f8c-8770-09467766fba3";
    const SOURCE: &str = "ecf509be-6f48-443a-ba7a-67d1fe1249df";
    const TARGET: &str = "350e6fc3-c5b7-4e63-939d-83a9ed8aaafb";
    const OTHER: &str = "dce004b7-ec6c-4c61-b101-0ff2780de3cc";
    const ROOT: &str = "121a2ea1-1267-4b17-848f-2e12d9dd161c";

    fn station(id: &str, parent: Option<&str>) -> StationSpec {
        let mut spec = StationSpec::draft(
            id,
            id,
            StationKind::Group,
            StationPredicate::default(),
            DateTime::<Utc>::UNIX_EPOCH,
        );
        spec.id = Some(id.into());
        spec.parent = parent.map(str::to_owned);
        spec.status = WorkflowStatus::Active;
        spec
    }

    fn stations() -> Vec<StationSpec> {
        let mut source = station(SOURCE, Some(PARENT));
        source.admits_with = Some("source-protocol".into());
        vec![
            station(ROOT, None),
            station(PARENT, Some(ROOT)),
            source,
            station(TARGET, Some(PARENT)),
            station(OTHER, Some(ROOT)),
        ]
    }

    fn protocol() -> WorkflowSpec {
        let mut spec =
            WorkflowSpec::platform_seed("source-protocol", "Source", "test", vec![], vec![]);
        spec.metadata["returns"] = json!({
            "version": 1,
            "outcomes": [{"outcome": "green"}, {"outcome": "red"}]
        });
        spec
    }

    fn routes() -> StationRouteSet {
        serde_json::from_value(json!({
            "parent": PARENT,
            "version": 1,
            "rules": [
                {"from": SOURCE, "outcome": "green", "to": TARGET},
                {"from": SOURCE, "outcome": "red", "to": "return"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn resolves_the_exact_child_and_outcome_of_a_return() {
        let routes = routes();
        assert_eq!(
            routes.resolve_return(PARENT, SOURCE, "green"),
            Ok(ReturnRoute::Child {
                station: TARGET.into(),
            })
        );
        assert_eq!(
            routes.resolve_return(PARENT, SOURCE, "red"),
            Ok(ReturnRoute::ReturnToEnclosingStation)
        );
        assert_eq!(
            routes.resolve_return(PARENT, TARGET, "green"),
            Ok(ReturnRoute::Unrouted)
        );
        assert_eq!(
            routes.resolve_return(PARENT, SOURCE, "held"),
            Ok(ReturnRoute::Unrouted)
        );
    }

    #[test]
    fn refuses_to_resolve_a_return_with_a_foreign_parent_or_ambiguous_route() {
        let mut routes = routes();
        let wrong_parent = routes.resolve_return(ROOT, SOURCE, "green").unwrap_err();
        assert!(wrong_parent.contains(ROOT) && wrong_parent.contains(PARENT));

        let mut duplicate = routes.rules[0].clone();
        duplicate.to = "return".into();
        routes.rules.push(duplicate);
        let ambiguous = routes.resolve_return(PARENT, SOURCE, "green").unwrap_err();
        assert!(ambiguous.contains(SOURCE) && ambiguous.contains("green"));
    }

    #[test]
    fn refuses_a_matching_route_without_a_destination() {
        let mut routes = routes();
        routes.rules[0].to.clear();
        let invalid = routes.resolve_return(PARENT, SOURCE, "green").unwrap_err();
        assert!(invalid.contains("destination") && invalid.contains(SOURCE));
    }

    #[test]
    fn accepts_the_parent_routes_for_every_current_outcome() {
        let routes = routes();
        assert_eq!(
            serde_json::to_value(&routes).unwrap()["rules"][1]["to"],
            "return"
        );
        assert_eq!(routes.validate(&stations(), &[protocol()]), Ok(()));
    }

    #[test]
    fn names_the_outcome_that_lacks_a_route() {
        let mut routes = routes();
        routes.rules.pop();
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(error.contains(SOURCE) && error.contains("red"), "{error}");
    }

    #[test]
    fn refuses_destinations_outside_the_parent_or_inactive() {
        let mut routes = routes();
        routes.rules[0].to = OTHER.into();
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(error.contains(OTHER) && error.contains(PARENT), "{error}");
        routes.rules[0].to = TARGET.into();
        let mut stations = stations();
        stations
            .iter_mut()
            .find(|s| s.id.as_deref() == Some(TARGET))
            .unwrap()
            .status = WorkflowStatus::Retired;
        let error = routes.validate(&stations, &[protocol()]).unwrap_err();
        assert!(error.contains(TARGET) && error.contains(PARENT), "{error}");
    }

    #[test]
    fn refuses_ambiguous_routes_for_one_child_outcome() {
        let mut routes = routes();
        routes.rules.push(routes.rules[0].clone());
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(
            error.contains("repeats") && error.contains("green"),
            "{error}"
        );
    }

    #[test]
    fn allows_a_parent_to_prepare_routes_before_a_contract_changes() {
        let mut routes = routes();
        let mut next = routes.rules[0].clone();
        next.outcome = "refused".into();
        routes.rules.push(next);
        assert_eq!(routes.validate(&stations(), &[protocol()]), Ok(()));
    }

    #[test]
    fn future_routes_use_the_return_contract_outcome_name_bound() {
        let mut routes = routes();
        let mut future = routes.rules[0].clone();
        future.outcome = "é".repeat(64);
        routes.rules.push(future.clone());
        assert_eq!(routes.validate(&stations(), &[protocol()]), Ok(()));

        future.outcome.push('x');
        let mut proposed = protocol();
        proposed.metadata["returns"]["outcomes"][0]["outcome"] = json!(future.outcome.as_str());
        assert!(super::ReturnContract::read(&proposed).is_err());
        routes.rules.push(future);
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(
            error.contains(SOURCE) && error.contains("invalid outcome"),
            "{error}"
        );
    }

    #[test]
    fn covers_two_children_with_full_return_contracts() {
        let mut stations = stations();
        stations
            .iter_mut()
            .find(|station| station.id.as_deref() == Some(TARGET))
            .unwrap()
            .admits_with = Some("source-protocol".into());
        let mut protocol = protocol();
        let mut routes = routes();
        let outcomes: Vec<_> = (0..super::MAX_NAMES)
            .map(|index| format!("outcome-{index}"))
            .collect();
        protocol.metadata["returns"]["outcomes"] = json!(
            outcomes
                .iter()
                .map(|outcome| json!({ "outcome": outcome }))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            super::ReturnContract::read(&protocol)
                .unwrap()
                .unwrap()
                .outcomes
                .len(),
            outcomes.len()
        );
        routes.rules = [SOURCE, TARGET]
            .into_iter()
            .flat_map(|from| {
                outcomes.iter().map(move |outcome| super::StationRoute {
                    from: from.into(),
                    outcome: outcome.clone(),
                    to: "return".into(),
                })
            })
            .collect();

        assert_eq!(routes.validate(&stations, &[protocol]), Ok(()));
    }

    #[test]
    fn bounds_the_number_of_routes_for_one_source() {
        let mut routes = routes();
        for index in 0..super::MAX_ROUTE_RULES_PER_SOURCE - routes.rules.len() {
            let mut future = routes.rules[0].clone();
            future.outcome = format!("future-{index}");
            routes.rules.push(future);
        }
        assert_eq!(routes.validate(&stations(), &[protocol()]), Ok(()));

        let mut extra = routes.rules[0].clone();
        extra.outcome = "one-over-the-bound".into();
        routes.rules.push(extra);
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(
            error.contains(SOURCE)
                && error.contains(&super::MAX_ROUTE_RULES_PER_SOURCE.to_string()),
            "{error}"
        );
    }

    #[test]
    fn bounds_the_encoded_declaration() {
        let mut routes = routes();
        // The unescaped input fits, but its encoded representation does not.
        routes.rules[0].outcome = "\"".repeat(super::MAX_STAGED_EVENT_BYTES / 2);
        let error = routes.validate(&stations(), &[protocol()]).unwrap_err();
        assert!(error.contains("encoded routing declaration"), "{error}");
    }

    #[test]
    fn refuses_a_missing_current_workflow_and_ignores_retired_versions() {
        let routes = routes();
        let mut old = protocol();
        old.status = WorkflowStatus::Retired;
        old.metadata["returns"]["outcomes"][0]["outcome"] = json!("old");
        let error = routes.validate(&stations(), &[old.clone()]).unwrap_err();
        assert!(
            error.contains(SOURCE) && error.contains("source-protocol"),
            "{error}"
        );
        assert_eq!(routes.validate(&stations(), &[old, protocol()]), Ok(()));
    }
}
