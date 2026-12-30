//! WHO MAY BE NOMINATED TO REVIEW A CAR, judged by the review door's
//! own predicates (backlog 95f660c1, slice 2 of design 3f6b579f,
//! decided by David 2026-11-25).
//!
//! THE CASE. Held cars went 14 to 17 on the evening of 2026-11-24 and
//! 17 to 24 overnight to 2026-11-25, and reviews moved only when an
//! order listed cars by hand: the coordinator ran `boss step nominate
//! … --assignee agent-codex` car by car, and on 2026-11-25 five cars
//! (b13b8de9, 0966b9e0, f2331744, d9487292, 909a8593) stood with review
//! READY and nobody's for hours. The review door already refused
//! self-review; nothing named who SHOULD review, and nothing said when
//! no actor could.
//!
//! THIS MODULE IS THE JUDGEMENT ONLY. [`nominate`] is pure: one car,
//! one review step, the car's builder run as read, one agents-registry
//! snapshot and the step's pinned executor demand in; an eligible
//! nominee, or the third-principal case stated once, out. Writing the
//! nomination and raising the alarm are the dispatcher's
//! `jobs.nominate_car_reviewer` (rules
//! `a-car-review-is-nominated-by-rule-when-it-opens` and
//! `a-held-car-review-is-nominated-when-its-hold-is-placed`), which
//! squares both with the station pull (`the_dispatcher_nominates_nobody`,
//! backlog e1eaf72b) and with the two-hour return of an unclaimed
//! nomination (`a-stranded-review-nomination-returns-to-its-station`):
//! it does not nominate a step it nominated once, unless that step came
//! back for `builder` — its nominee has since edited the car, a new
//! round (L10, be65f8ef).
//!
//! WHICH PREDICATES, AND WHY NO NEW ONE. A nominee is a registry row
//! that every door its review passes through would admit:
//!
//! - in factory rotation (`AgentRow::factory_rotation`, whose absence
//!   "never grants factory eligibility", 694c4ba8);
//! - not the car's latest editor in any spelling the registry ties to it
//!   ([`BuilderActor::ties`], the spellings [`BuilderActor::independent`]
//!   refuses at `boss review` and the release door, and
//!   [`crate::eligibility::review_refusal`] at the claim);
//! - admitted by the step's authority role and pinned executor demand
//!   ([`PullExecutor::refusal`], the station pull's own filter);
//! - for the held `review`, able to meet the pinned executor-provenance
//!   requirement the release door asks ([`executor_review_eligibility`]).
//!
//! MIXED AUTHORSHIP excludes the LATEST editor only (backlog 72756166,
//! decision 197882a9: "a change's reviewer may not be its most recent
//! editor; earlier editors may"). A car can name two editors: its
//! `built_by`, and the agent of the run its `agent_run` names when a
//! later green (a repair) re-stamped it. Until this car the nominator
//! excluded BOTH, so a car built by one seat and repaired by the other
//! had no nominee while two seats existed, and waited on a person; the
//! claim, verdict and release doors now all admit the earlier editor
//! ([`crate::eligibility::latest_editor_of`]), and so does this.
//!
//! FAILS CLOSED (builder rule 21.2). An empty registry or one with
//! invalid or repeated IDs, a builder run the caller did not read or
//! that records no agent, a car that records no builder at all, a step
//! that is not a ready, unassigned reviewer step, a pre-board `review`
//! on a car that carries no hold (its review is not owed until
//! `landed-review`): each is `Err`, so
//! neither a nomination nor a "nobody is eligible" alarm is ever drawn
//! from a read that did not answer.
//!
//! [`BuilderActor::ties`]: crate::car_release::BuilderActor::ties
//! [`BuilderActor::independent`]: crate::car_release::BuilderActor::independent
//! [`PullExecutor::refusal`]: crate::station_claim::PullExecutor::refusal
//! [`executor_review_eligibility`]: crate::car_release::executor_review_eligibility

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::step_executor::ExecutorDemand;

/// The most refused rows a [`Nomination::NoneEligible`] carries: the
/// alarm it feeds is written onto a packet, and a record that grows
/// with the registry is bounded before the write (builder rule 21.1).
/// The count of every refused row rides beside it in `requirement`.
pub const REFUSED_BOUND: usize = 16;

/// One registry row the nominator passed over, and the door's reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refused {
    pub agent: String,
    pub why: String,
}

/// What [`nominate`] concluded for one review step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Nomination {
    /// `agent` is the nominee: the first of `eligible`, every row the
    /// doors admit, in registry-id order.
    Nominate {
        agent: String,
        eligible: Vec<String>,
    },
    /// The third-principal case: no row in the snapshot may review this
    /// car. `builders` names who built it, `requirement` what a row
    /// would need to satisfy the doors, `refused` why each row read was
    /// passed over (bounded by [`REFUSED_BOUND`]).
    NoneEligible {
        builders: Vec<String>,
        requirement: String,
        refused: Vec<Refused>,
    },
}

/// PURE: who may be nominated to `slug` (`review` or `landed-review`)
/// of `car`. `builder_run` is the packet of the run the car's
/// `agent_run` names, as the caller read it; `agents` one complete
/// registry snapshot ([`crate::car_release::agents_snapshot`]);
/// `demand` the step's executor demand in the protocol version the car
/// is pinned to ([`crate::step_executor::demanded_by`]). `Err` names
/// why the step was not judged at all.
pub fn nominate(
    car: &Value,
    slug: &str,
    builder_run: Option<&Value>,
    agents: &[Value],
    demand: &Result<Option<ExecutorDemand>, String>,
) -> Result<Nomination, String> {
    use crate::car::{LANDED_REVIEW, LANDED_REVIEW_SLUG, REVIEW, REVIEW_SLUG};
    let car_id = short(text(car, "/id"));
    let title = match slug {
        REVIEW_SLUG => REVIEW,
        LANDED_REVIEW_SLUG => LANDED_REVIEW,
        other => {
            return Err(format!(
                "`{other}` is not a review step; only `{REVIEW_SLUG}` and \
                 `{LANDED_REVIEW_SLUG}` are nominated"
            ));
        }
    };
    let step = crate::car::find_step(car, slug, title)
        .ok_or_else(|| format!("car {car_id} has no `{slug}` step"))?;
    let status = text(step, "/status");
    if status != "ready" {
        return Err(format!(
            "car {car_id}'s `{slug}` is {status:?}, and only a ready review is nominated"
        ));
    }
    let holder = text(step, "/assignee_id").trim();
    if !holder.is_empty() {
        return Err(format!(
            "car {car_id}'s `{slug}` is already held by {holder}; a nomination never \
             replaces a holder"
        ));
    }
    let metadata = &step["metadata"];
    // The pre-board `review` is owed only on a HELD car. ship-a-change
    // projects the same reviewer block onto every car's `review` after
    // its gate, and an unheld car boards on its green, so judging there
    // would nominate onto a step the conductor completes at boarding, or
    // raise an alarm for a review nobody owes. The hold is read the way
    // the dispatch door reads it (`unheld_review_refusal`): through
    // `stranded::marked`, so a RELEASED hold (`hold: false`) is no hold
    // (review run 371490c9, finding 1).
    if slug == REVIEW_SLUG && crate::stranded::marked(metadata, "hold").is_none() {
        return Err(format!(
            "car {car_id}'s `{slug}` carries no hold, so no review is owed before it boards; \
             an unheld car's review is owed at `{LANDED_REVIEW_SLUG}` once it lands"
        ));
    }
    if text(metadata, &format!("/{}", crate::agent_spec::PROFILE_KEY)) != "reviewer" {
        return Err(format!(
            "car {car_id}'s `{slug}` declares no `reviewer` profile, so it asks for no \
             independent review"
        ));
    }
    let settings = crate::agent_spec::projected(metadata).ok_or_else(|| {
        format!("car {car_id}'s `{slug}` carries no complete agent block to launch a reviewer")
    })?;
    if agents.is_empty() {
        return Err(
            "the agents registry snapshot holds no rows; an empty read is not \"nobody is \
             eligible\""
                .into(),
        );
    }
    // Equal row count and total do not establish a coherent roster:
    // a repeated row can hide a different one. Reject unreadable IDs
    // before concluding either independence or no eligible reviewer.
    let mut rows = BTreeMap::new();
    for row in agents {
        let id = text(row, "/id");
        if !crate::agents::types::is_agent_id(id) {
            return Err("the agents registry snapshot contains an invalid or missing ID".into());
        }
        if rows.insert(id, row).is_some() {
            return Err(format!("the agents registry snapshot repeats ID {id}"));
        }
    }
    let builders = builders(car, builder_run)?;
    let tied: Vec<crate::car_release::BuilderActor> = builders
        .iter()
        .map(|b| crate::car_release::BuilderActor::of(b, agents))
        .collect();
    // The release door's own provenance check, asked only of the held
    // `review`: it reads that step's declaration, and a landed review
    // releases nothing.
    let provenance = (slug == REVIEW_SLUG)
        .then(|| crate::car_release::executor_review_eligibility(car).err())
        .flatten();

    let mut eligible = Vec::new();
    let mut refused = Vec::new();
    for (id, row) in rows {
        let spellings: Vec<&str> = std::iter::once(id).chain(aliases(row)).collect();
        let why = if row["factory_rotation"].as_bool() != Some(true) {
            Some("is not in factory rotation (factory_rotation is not true)".to_string())
        } else if let Some(builder) = builders
            .iter()
            .zip(&tied)
            .find(|(_, t)| spellings.iter().any(|s| t.ties(s)))
            .map(|(b, _)| b)
        {
            Some(format!(
                "is {builder} in the agents registry, and {builder} last edited this car \
                 (decision 197882a9)"
            ))
        } else if let Some(why) = &provenance {
            Some(why.clone())
        } else {
            executor(row).refusal(metadata, None, &settings.model, demand)
        };
        match why {
            None => eligible.push(id.to_string()),
            Some(why) => refused.push(Refused {
                agent: id.to_string(),
                why,
            }),
        }
    }
    if let Some(agent) = eligible.first().cloned() {
        return Ok(Nomination::Nominate { agent, eligible });
    }
    let total = refused.len();
    refused.truncate(REFUSED_BOUND);
    let role = text(
        metadata,
        &format!("/{}", crate::audience::AUTHORITY_ROLE_KEY),
    );
    let role = if role.is_empty() {
        String::new()
    } else {
        format!(", holding role {role}")
    };
    let branch = text(car, "/metadata/branch");
    let requirement = format!(
        "car {car_id} ({branch}) has no eligible reviewer for `{slug}`: it needs an agents \
         registry row in factory rotation, not tied by id or alias to its latest editor ({}), \
         that the step admits ({}{role}){}. Of {total} rows read, none qualifies; registering \
         or rotating in such an agent, or a person's review, satisfies it.",
        builders.join(", "),
        render(demand, &settings.model),
        provenance
            .as_deref()
            .map(|why| format!(", and the release door's provenance check ({why})"))
            .unwrap_or_default(),
    );
    Ok(Nomination::NoneEligible {
        builders,
        requirement,
        refused,
    })
}

/// The actor `car` may not be reviewed by: its LATEST editor, the
/// agent of the run its `agent_run` names, else its `built_by`
/// ([`crate::eligibility::latest_editor_of`], MIXED AUTHORSHIP in the
/// module head). One name, in a list so the third-principal alarm keeps
/// its shape. Fails closed when the run is named but was not read, when
/// the named run records no agent (whatever `built_by` says: stricter
/// than the doors, which then read `built_by`, so it can only nominate
/// less), and when the car records no editor at all.
fn builders(car: &Value, builder_run: Option<&Value>) -> Result<Vec<String>, String> {
    use crate::eligibility::{RunFact, latest_editor_of};
    let car_id = short(text(car, "/id"));
    let mut run = RunFact::NotRead;
    if let Some(id) = crate::car_release::builder_run(car) {
        let packet = builder_run
            .filter(|p| text(p, "/id").eq_ignore_ascii_case(id))
            .ok_or_else(|| {
                format!(
                    "car {car_id} names builder run {id}, which was not read, so its latest \
                     editor is unknown"
                )
            })?;
        // A run named but naming no agent leaves its author unresolved,
        // so the car's independence is undetermined even when
        // `built_by` names one builder: judged on that one identity, the
        // run's author could be the nominee (review run 371490c9,
        // finding 2).
        let agent = text(packet, "/metadata/agent").trim();
        if agent.is_empty() {
            return Err(format!(
                "car {car_id} names builder run {id}, which records no agent, so its latest \
                 editor is unknown"
            ));
        }
        run = RunFact::Read(Some(agent));
    }
    match latest_editor_of(car.get("metadata").unwrap_or(&Value::Null), run) {
        Some(editor) => Ok(vec![editor.actor.to_string()]),
        None => Err(format!(
            "car {car_id} records no builder (no built_by, and no builder run naming an \
             agent), so a nominee cannot be told from it"
        )),
    }
}

/// The station pull's executor for one registry row, built as
/// [`crate::station_claim::PullExecutor::from_user`] builds it for an
/// agent: the row's id first, then its aliases; its role; its model.
fn executor(row: &Value) -> crate::station_claim::PullExecutor {
    let id = text(row, "/id").trim().to_string();
    let mut ids: Vec<String> = aliases(row).map(str::to_string).collect();
    ids.sort();
    ids.dedup();
    ids.retain(|a| a != &id);
    ids.insert(0, id);
    let some = |p: &str| Some(text(row, p).to_string()).filter(|s| !s.is_empty());
    crate::station_claim::PullExecutor {
        ids,
        roles: some("/role").into_iter().collect(),
        model: some("/default_model"),
        model_class: some("/model_class"),
        run_agents: None,
        repair_reviewers: Default::default(),
    }
}

/// What the step's executor demand admits, in words for the alarm.
fn render(demand: &Result<Option<ExecutorDemand>, String>, model: &str) -> String {
    match demand {
        Err(why) => format!("its executor declaration admits nobody: {why}"),
        Ok(None) => format!("an agent running {model}"),
        Ok(Some(ExecutorDemand::Role(role))) => format!("a person holding role {role}"),
        Ok(Some(ExecutorDemand::Model(classes))) => {
            format!("a robot of model class {}", classes.join(" or "))
        }
        Ok(Some(ExecutorDemand::Equipment(station))) => format!("the automaton of {station}"),
    }
}

fn aliases(row: &Value) -> impl Iterator<Item = &str> {
    row["aliases"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn text<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CAR: &str = "c0ffee00-0000-4000-8000-000000000000";
    const BUILD_RUN: &str = "b0b0b0b0-0000-4000-8000-000000000000";

    /// The registry as it reads live on 2026-11-25 (GET /api/agents),
    /// with every row in rotation so each test names the row it turns
    /// off.
    fn registry() -> Vec<Value> {
        vec![
            json!({"id": "agent-codex", "aliases": ["codex@algedonic.dev"],
                   "role": "platform-admin", "model_class": "sol",
                   "default_model": "gpt-6.1-sol", "factory_rotation": true}),
            json!({"id": "agent-claude", "aliases": ["claude@algedonic.dev"],
                   "role": "platform-admin", "model_class": "opus",
                   "default_model": "opus-5-5", "factory_rotation": true}),
            json!({"id": "agent-claude-b", "aliases": ["claude-b@algedonic.dev"],
                   "role": "platform-admin", "model_class": "opus",
                   "default_model": "opus-5-5", "factory_rotation": true}),
        ]
    }

    fn without_rotation(rows: Vec<Value>, id: &str) -> Vec<Value> {
        rows.into_iter()
            .map(|mut row| {
                if row["id"] == id {
                    row["factory_rotation"] = json!(false);
                }
                row
            })
            .collect()
    }

    /// `executor = "model:opus|sol"`, as ship-a-change declares both
    /// review steps.
    fn either_family() -> Result<Option<ExecutorDemand>, String> {
        ExecutorDemand::parse("model:opus|sol")
    }

    fn review_step(slug: &str, extra: Value) -> Value {
        let title = if slug == crate::car::LANDED_REVIEW_SLUG {
            crate::car::LANDED_REVIEW
        } else {
            crate::car::REVIEW
        };
        let mut metadata = json!({
            "authority_role": "platform-admin",
            "agent_profile": "reviewer", "agent_model": "opus-5-5",
            "agent_budget_usd": 3.0, "agent_effort": "high"
        });
        if let (Some(m), Some(e)) = (metadata.as_object_mut(), extra.as_object()) {
            m.extend(e.clone());
        }
        json!({"id": "00000000-0000-4000-8000-000000000003", "spec_slug": slug,
               "title": title, "status": "ready", "assignee_id": null,
               "metadata": metadata})
    }

    fn car(built_by: Option<&str>, step: Value) -> Value {
        let mut metadata = json!({"branch": "feat/x", "agent_run": BUILD_RUN});
        if let Some(b) = built_by {
            metadata["built_by"] = json!(b);
        }
        json!({"id": CAR, "kind": "ship-a-change", "metadata": metadata, "steps": [step]})
    }

    fn run(agent: &str) -> Value {
        json!({"id": BUILD_RUN, "kind": "agent-run", "metadata": {"agent": agent}})
    }

    /// A SINGLE-AUTHOR car: its builder, in either spelling, is never
    /// the nominee; every other row the doors admit is eligible.
    #[test]
    fn a_single_author_car_nominates_a_row_that_did_not_build_it() {
        for spelling in ["agent-claude-b", "claude-b@algedonic.dev"] {
            let car = car(Some(spelling), review_step("landed-review", json!({})));
            let got = nominate(
                &car,
                "landed-review",
                Some(&run("agent-claude-b")),
                &registry(),
                &either_family(),
            );
            assert_eq!(
                got,
                Ok(Nomination::Nominate {
                    agent: "agent-claude".into(),
                    eligible: vec!["agent-claude".into(), "agent-codex".into()],
                }),
                "built_by {spelling}"
            );
        }
    }

    /// A REPAIRED car — built_by one actor, its run re-stamped by a
    /// repair of another — excludes only its LATEST editor, the run's
    /// agent (backlog 72756166, decision 197882a9): its earlier editor
    /// is nominated as the claim, verdict and release doors admit it.
    /// When every other row is out of rotation, the third-principal case
    /// names the latest editor alone.
    #[test]
    fn a_repaired_car_excludes_only_its_latest_editor() {
        let car = car(
            Some("agent-claude"),
            review_step("landed-review", json!({})),
        );
        let got = nominate(
            &car,
            "landed-review",
            Some(&run("codex@algedonic.dev")),
            &registry(),
            &either_family(),
        );
        assert_eq!(
            got,
            Ok(Nomination::Nominate {
                agent: "agent-claude".into(),
                eligible: vec!["agent-claude".into(), "agent-claude-b".into()],
            })
        );
        let rows = without_rotation(
            without_rotation(registry(), "agent-claude-b"),
            "agent-claude",
        );
        let Ok(Nomination::NoneEligible {
            builders,
            requirement,
            refused,
        }) = nominate(
            &car,
            "landed-review",
            Some(&run("codex@algedonic.dev")),
            &rows,
            &either_family(),
        )
        else {
            panic!("no row in rotation but the latest editor");
        };
        assert_eq!(builders, vec!["codex@algedonic.dev"]);
        for needle in ["c0ffee00", "codex@algedonic.dev", "factory rotation"] {
            assert!(requirement.contains(needle), "{needle} in {requirement}");
        }
        assert_eq!(refused.len(), 3);
        assert!(
            refused
                .iter()
                .any(|r| r.agent == "agent-claude" && r.why.contains("factory rotation"))
        );
        assert!(
            refused
                .iter()
                .any(|r| r.agent == "agent-codex" && r.why.contains("last edited"))
        );
    }

    /// A TRUST-BOUNDARY car stands HELD at `review`: the same doors pick
    /// its nominee, and a pinned FORMAL provenance requirement the
    /// release door cannot meet makes every row ineligible, said once.
    #[test]
    fn a_trust_boundary_held_car_is_judged_by_the_release_door() {
        let held = review_step(
            "review",
            json!({"hold": "trust-boundary car (area policy)"}),
        );
        let mut car = car(Some("agent-codex"), held.clone());
        car["metadata"]["trust_boundary"] = json!({"area": "policy", "reason": "r"});
        let got = nominate(
            &car,
            "review",
            Some(&run("agent-codex")),
            &registry(),
            &either_family(),
        );
        assert_eq!(
            got,
            Ok(Nomination::Nominate {
                agent: "agent-claude".into(),
                eligible: vec!["agent-claude".into(), "agent-claude-b".into()],
            })
        );
        car["steps"][0]["metadata"]["agent_executor_provenance"] = json!("verified");
        let Ok(Nomination::NoneEligible {
            requirement,
            refused,
            ..
        }) = nominate(
            &car,
            "review",
            Some(&run("agent-codex")),
            &registry(),
            &either_family(),
        )
        else {
            panic!("a verified provenance requirement admits no reviewer today");
        };
        assert!(requirement.contains("agent-codex"), "{requirement}");
        assert!(
            refused
                .iter()
                .filter(|r| r.agent != "agent-codex")
                .all(|r| r.why.contains("FORMAL executor requirement")),
            "{refused:#?}"
        );
    }

    /// An UNHELD car's pre-board `review` is not owed: ship-a-change
    /// projects the same reviewer block onto every car's `review` after
    /// its gate, and an unheld car boards on its green, so nominating
    /// there would put a reviewer on a step the conductor completes at
    /// boarding — and with no eligible row, raise an alarm for a review
    /// nobody owes. The pre-board judgement asks the hold the dispatch
    /// door asks (`unheld_review_refusal`, via `stranded::marked`), so
    /// an absent hold and a RELEASED one (`hold: false`) are refused
    /// alike, while the held `review` and the unheld `landed-review`
    /// stay judged (review run 371490c9, finding 1).
    #[test]
    fn an_unheld_pre_board_review_is_not_owed_and_is_not_judged() {
        for hold in [json!({}), json!({"hold": false}), json!({"hold": ""})] {
            let unheld = car(Some("agent-codex"), review_step("review", hold.clone()));
            for rows in [registry(), without_rotation(registry(), "agent-claude")] {
                let rows = without_rotation(rows, "agent-claude-b");
                let got = nominate(
                    &unheld,
                    "review",
                    Some(&run("agent-codex")),
                    &rows,
                    &either_family(),
                );
                let why = got.expect_err(&format!("an unheld review ({hold}) is not owed"));
                assert!(why.contains("hold"), "{why}");
            }
        }
        // Controls: the same car HELD is judged at `review`, and its
        // `landed-review` needs no hold at all.
        let held = car(
            Some("agent-codex"),
            review_step("review", json!({"hold": "trust-boundary car"})),
        );
        assert!(matches!(
            nominate(
                &held,
                "review",
                Some(&run("agent-codex")),
                &registry(),
                &either_family()
            ),
            Ok(Nomination::Nominate { .. })
        ));
        let landed = car(Some("agent-codex"), review_step("landed-review", json!({})));
        assert!(matches!(
            nominate(
                &landed,
                "landed-review",
                Some(&run("agent-codex")),
                &registry(),
                &either_family()
            ),
            Ok(Nomination::Nominate { .. })
        ));
    }

    /// A NAMED builder run whose agent is missing or blank leaves the
    /// car's second author unresolved, so independence is undetermined
    /// and nothing is judged — even when `built_by` names one builder:
    /// nominating on that one identity could hand the review to the
    /// run's own co-author (review run 371490c9, finding 2). Beside the
    /// absent-run and mismatched-run controls of the test above.
    #[test]
    fn a_named_builder_run_with_no_agent_is_unjudged() {
        let built = car(
            Some("agent-claude"),
            review_step("landed-review", json!({})),
        );
        let mut blank = run("");
        let mut missing = run("agent-claude");
        missing["metadata"] = json!({});
        let mut null = run("agent-claude");
        null["metadata"]["agent"] = Value::Null;
        blank["metadata"]["agent"] = json!("   ");
        for packet in [blank, missing, null] {
            let why = nominate(
                &built,
                "landed-review",
                Some(&packet),
                &registry(),
                &either_family(),
            )
            .expect_err(&format!("run {packet} names no agent"));
            assert!(why.contains(BUILD_RUN), "{why}");
            assert!(why.contains("agent"), "{why}");
        }
        // Control: the same run naming its agent is judged.
        assert!(
            nominate(
                &built,
                "landed-review",
                Some(&run("agent-claude")),
                &registry(),
                &either_family(),
            )
            .is_ok()
        );
    }

    /// The step's executor demand and authority role are the station
    /// pull's own filter: a row of the wrong class or role is refused
    /// by the reason the pull gives.
    #[test]
    fn the_executor_demand_and_role_refuse_by_the_pulls_own_reason() {
        let car = car(
            Some("agent-claude"),
            review_step("landed-review", json!({})),
        );
        let mut rows = registry();
        rows[2]["role"] = json!("analyst");
        let got = nominate(
            &car,
            "landed-review",
            Some(&run("agent-claude")),
            &rows,
            &ExecutorDemand::parse("model:sol"),
        );
        assert_eq!(
            got,
            Ok(Nomination::Nominate {
                agent: "agent-codex".into(),
                eligible: vec!["agent-codex".into()],
            })
        );
        let Ok(Nomination::NoneEligible { refused, .. }) = nominate(
            &car,
            "landed-review",
            Some(&run("agent-claude")),
            &without_rotation(rows, "agent-codex"),
            &ExecutorDemand::parse("model:sol"),
        ) else {
            panic!("only codex runs sol");
        };
        let why = |id: &str| {
            refused
                .iter()
                .find(|r| r.agent == id)
                .map(|r| r.why.clone())
        };
        assert!(
            why("agent-claude-b")
                .unwrap()
                .contains("needs role platform-admin")
        );
    }

    /// Nothing is concluded from a read that did not answer, and a step
    /// that is not an open reviewer step is not judged.
    #[test]
    fn it_fails_closed_rather_than_conclude_from_an_absent_read() {
        let step = review_step("landed-review", json!({}));
        let built = car(Some("agent-claude"), step.clone());
        let ok = |c: &Value, r: Option<&Value>, rows: &[Value]| {
            nominate(c, "landed-review", r, rows, &either_family())
        };
        assert!(
            ok(&built, Some(&run("agent-claude")), &[])
                .unwrap_err()
                .contains("registry")
        );
        assert!(
            ok(&built, None, &registry())
                .unwrap_err()
                .contains(BUILD_RUN)
        );
        let mut other_run = run("agent-claude");
        other_run["id"] = json!("5eed5eed-0000-4000-8000-000000000000");
        assert!(ok(&built, Some(&other_run), &registry()).is_err());
        let mut unrecorded = built.clone();
        unrecorded["metadata"] = json!({"branch": "feat/x"});
        assert!(
            ok(&unrecorded, None, &registry())
                .unwrap_err()
                .contains("builder")
        );
        let mut held = built.clone();
        held["steps"][0]["assignee_id"] = json!("agent-codex");
        assert!(
            ok(&held, Some(&run("agent-claude")), &registry())
                .unwrap_err()
                .contains("agent-codex")
        );
        let mut active = built.clone();
        active["steps"][0]["status"] = json!("active");
        assert!(ok(&active, Some(&run("agent-claude")), &registry()).is_err());
        let mut builder_step = built.clone();
        builder_step["steps"][0]["metadata"]["agent_profile"] = json!("builder");
        assert!(
            ok(&builder_step, Some(&run("agent-claude")), &registry())
                .unwrap_err()
                .contains("reviewer")
        );
        assert!(
            nominate(
                &built,
                "build",
                Some(&run("agent-claude")),
                &registry(),
                &either_family()
            )
            .is_err()
        );
    }

    #[test]
    fn an_ambiguous_agents_roster_leaves_reviewer_eligibility_unjudged() {
        let built = car(
            Some("agent-claude-b"),
            review_step("landed-review", json!({})),
        );
        let builder = run("agent-claude-b");
        let judge = |rows: &[Value]| {
            nominate(
                &built,
                "landed-review",
                Some(&builder),
                rows,
                &either_family(),
            )
        };

        let mut duplicate = registry();
        duplicate[2] = duplicate[1].clone();
        let error = judge(&duplicate).expect_err("duplicate rows do not establish independence");
        assert!(error.contains("agent-claude"), "{error}");

        for row in [json!({}), json!({"id": "claude@algedonic.dev"})] {
            let error = judge(&[row]).expect_err("invalid rows do not justify a no-reviewer alarm");
            assert!(error.contains("registry"), "{error}");
        }

        assert!(matches!(
            judge(&registry()),
            Ok(Nomination::Nominate { .. })
        ));
    }

    /// The refused list rides an alarm onto a packet, so it is bounded
    /// however large the registry grows; the count is never lost.
    #[test]
    fn the_refused_rows_are_bounded_and_counted() {
        let car = car(
            Some("agent-claude"),
            review_step("landed-review", json!({})),
        );
        let rows: Vec<Value> = (0..40)
            .map(|i| {
                json!({"id": format!("agent-r{i:02}"), "aliases": [], "role": "platform-admin",
                            "model_class": "haiku", "default_model": "h", "factory_rotation": true})
            })
            .collect();
        let Ok(Nomination::NoneEligible {
            refused,
            requirement,
            ..
        }) = nominate(
            &car,
            "landed-review",
            Some(&run("agent-claude")),
            &rows,
            &either_family(),
        )
        else {
            panic!("no row runs opus or sol");
        };
        assert_eq!(refused.len(), REFUSED_BOUND);
        assert!(requirement.contains("40 rows"), "{requirement}");
    }
}
