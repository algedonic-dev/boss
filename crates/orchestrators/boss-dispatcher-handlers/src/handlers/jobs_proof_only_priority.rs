//! `jobs.proof_only_priority` — an urgent item whose work has landed and
//! owes only its proof in production is lowered, and raised again when
//! work comes back (backlog 0e13e3b4, first part).
//!
//! DAVID, 2026-12-29: "Urgent jobs that are only waiting for their proof
//! in production shouldn't be urgent anymore since the work is believed
//! to be done." The case was 740b25b2, urgent with nothing left to build,
//! its one car waiting for a build longer than four hours to exist.
//!
//! THE RULE ROW DECLARES which priorities are read and where they go
//! (`priorities`, `to`); this module holds only how the record is read:
//!
//! - PROOF ONLY: the item stands at `prove-delivery`; or it stands at
//!   `build`, a car that CLOSES it is open, every open car naming it has
//!   landed and stands at `proven` with a probe that has not failed or an
//!   event to wait for, and no build run is open.
//! - WORK: anything else that can be read. A car still to review, board
//!   or merge, a failing probe, a car with neither probe nor event, a
//!   partial car alone (the rest is still to build), a recorded wait on
//!   another packet, or any other open step, `observe` among them: a
//!   required reading keeps its item's priority (design 236e5c94).
//! - UNREAD: an attempt with no readable outcome, or an item with no open
//!   step. Neither is an answer, so nothing moves.
//!
//! ONE MOVE EACH WAY. An item this rule lowered goes back to the priority
//! it had when work returns, and is not lowered a second time: a probe
//! that alternates would otherwise write a record an hour for good. A
//! priority anyone else has moved since is theirs, and is left alone.
//!
//! Each move goes through the priority door carrying what it judged
//! (`expected`), so a move made in between refuses it, and the retried
//! firing reads again.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use boss_core::priority::on_wire;
use boss_dispatcher::rules::expr::Value;
use boss_dispatcher::rules::handler::{Handler, HandlerError, InvocationContext, arg};
use boss_jobs::car::{ALSO_ANSWERS, BACKLOG_ITEM, PARTIAL_ITEM, is_landed};
use boss_jobs::priority::PRIORITY_CHANGES_KEY;
use boss_jobs::regions::{ShedPlace, shed_place};
use serde_json::{Value as Json, json};

use super::common::{api_client, declared_band, in_declared_bands, jobs_where_slim, write_json};

/// The handler's registered name.
pub const HANDLER: &str = "jobs.proof_only_priority";

/// What the record says an item still owes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owes {
    ProofOnly,
    Work(&'static str),
    Unread(&'static str),
}

/// The rule's declaration, each part required and readable by name.
pub fn declared(args: &[(String, Value)]) -> Result<(BTreeSet<String>, i64), String> {
    let Some(Value::String(list)) = arg(args, "priorities") else {
        return Err("`priorities` must be a comma-separated string of priority bands".into());
    };
    let priorities: BTreeSet<String> = list
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    if priorities.is_empty() {
        return Err("`priorities` names no priority — nothing would be read".into());
    }
    if let Some(bad) = priorities.iter().find(|p| declared_band(p).is_none()) {
        return Err(format!(
            "`priorities` names `{bad}`, which is no priority band"
        ));
    }
    match arg(args, "to") {
        Some(Value::Int(to)) if (0..=1000).contains(to) => {
            if in_declared_bands(&json!(to), &priorities) {
                return Err(format!("`to` ({to}) lies in a band `priorities` names"));
            }
            Ok((priorities, *to))
        }
        _ => Err("`to` must be a whole priority number, 0 to 1000".into()),
    }
}

fn text<'a>(v: &'a Json, k: &str) -> &'a str {
    v.get(k).and_then(Json::as_str).unwrap_or("")
}

/// The slugs of a packet's steps that stand open to work.
fn standing(packet: &Json) -> Vec<&str> {
    packet["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| matches!(text(s, "status"), "ready" | "active"))
        .map(|s| text(s, "spec_slug"))
        .collect()
}

/// Does `car` close `item` when it is proven, and does it name it at all?
fn names(car: &Json, item: &str) -> (bool, bool) {
    let md = &car["metadata"];
    let closes = text(md, BACKLOG_ITEM) == item
        || md[ALSO_ANSWERS]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(item)));
    (closes, closes || text(md, PARTIAL_ITEM) == item)
}

/// PURE: what `item` owes, from its own steps, the open cars and whether
/// a build run is open for it.
pub fn owes(item: &Json, open_cars: &[Json], building: bool) -> Owes {
    if !text(&item["metadata"], "waiting_on").is_empty() {
        return Owes::Work("it waits on another packet");
    }
    let steps = standing(item);
    match steps.as_slice() {
        [] => return Owes::Unread("no step of it stands open"),
        ["prove-delivery"] => return Owes::ProofOnly,
        ["build"] => {}
        _ => return Owes::Work("a step before its proof stands open"),
    }
    if building {
        return Owes::Work("a build run is open");
    }
    let id = text(item, "id");
    let mut closing = false;
    let mut unread = false;
    for car in open_cars {
        let (closes, named) = names(car, id);
        if !named {
            continue;
        }
        closing |= closes;
        if !is_landed(car) || !standing(car).contains(&"proven") {
            return Owes::Work("a car of it has not reached its proof");
        }
        match shed_place(&car["metadata"]) {
            ShedPlace::ProbePending { last: Some(_) } => {
                return Owes::Work("the proof of a car of it is failing");
            }
            ShedPlace::Unproven => {
                return Owes::Work("a car of it names neither a probe nor an event");
            }
            ShedPlace::ProbeUnread => unread = true,
            ShedPlace::ProbePending { last: None }
            | ShedPlace::ProbeNotYet { .. }
            | ShedPlace::WaitingOn(_) => {}
        }
    }
    if !closing {
        Owes::Work("no open car closes it, so there is more to build")
    } else if unread {
        Owes::Unread("the outcome of a car's proof is unread")
    } else {
        Owes::ProofOnly
    }
}

/// Where this rule stands on an item's record of priority moves.
#[derive(Debug, Clone, PartialEq)]
pub enum Moved {
    /// It never moved it.
    Never,
    /// Its lowering is the last move: `from` is the priority to give back.
    Lowered { from: Json },
    /// It moved it, and it or someone else has moved it since.
    Done,
}

/// PURE: read the reserved list. The record's `by` is the actor the door
/// stamped, which carries the rule's name whatever stands before it.
pub fn moved(item: &Json, rule: &str) -> Moved {
    let own = format!("rule:{rule}");
    let list = item["metadata"][PRIORITY_CHANGES_KEY]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let ours = |e: &Json| text(e, "by") == own || text(e, "by").ends_with(&format!(":{own}"));
    let number = |v: &Json| on_wire(v).map(|p| p.number());
    match list.last() {
        Some(e) if ours(e) && number(&e["to"]) < number(&e["from"]) => Moved::Lowered {
            from: e["from"].clone(),
        },
        _ if list.iter().any(ours) => Moved::Done,
        _ => Moved::Never,
    }
}

pub struct JobsProofOnlyPriority {
    client: boss_core::machine_token::Client,
    jobs_base: String,
}

impl JobsProofOnlyPriority {
    pub fn new(jobs_base: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            client: api_client(),
            jobs_base: jobs_base.into().trim_end_matches('/').to_string(),
        })
    }

    async fn put(&self, item: &Json, to: &Json, why: &str, rule: &str) -> Result<(), HandlerError> {
        let list = item["metadata"].get(PRIORITY_CHANGES_KEY);
        let url = format!("{}/api/jobs/{}/priority", self.jobs_base, text(item, "id"));
        let body = json!({
            "priority": to,
            "why": why,
            "expected": {
                "priority": item["priority"],
                "metadata": {PRIORITY_CHANGES_KEY: list.cloned().unwrap_or(Json::Null)},
            },
        });
        write_json(&self.client, reqwest::Method::PUT, &url, &body, rule).await
    }
}

#[async_trait]
impl Handler for JobsProofOnlyPriority {
    fn name(&self) -> &'static str {
        HANDLER
    }

    async fn invoke(
        &self,
        args: &[(String, Value)],
        ctx: &InvocationContext,
    ) -> Result<(), HandlerError> {
        let rule = ctx.rule_name.as_str();
        let (priorities, to) = declared(args).map_err(HandlerError::Permanent)?;
        let read =
            |filter: &'static str| jobs_where_slim(&self.client, &self.jobs_base, filter, rule);
        let items = read("kind=backlog-item&status=open").await?;
        let cars = read("kind=ship-a-change&status=open").await?;
        let runs = read("kind=agent-run&status=open").await?;
        let building: BTreeSet<&str> = runs
            .iter()
            .filter(|r| text(&r["metadata"], "step") == "build")
            .map(|r| text(&r["metadata"], "packet"))
            .collect();
        let (mut lowered, mut raised) = (0usize, 0usize);
        for item in &items {
            let owed = || owes(item, &cars, building.contains(text(item, "id")));
            match moved(item, rule) {
                Moved::Never if in_declared_bands(&item["priority"], &priorities) => {
                    if owed() == Owes::ProofOnly {
                        let why = "its work has landed and only its proof in production is owed \
                                   (David, 2026-12-29; backlog 0e13e3b4). It goes back if the \
                                   proof fails or work returns";
                        self.put(item, &json!(to), why, rule).await?;
                        lowered += 1;
                    }
                }
                Moved::Lowered { from } => {
                    if let Owes::Work(what) = owed() {
                        let why = format!("back to the priority it had: {what}");
                        self.put(item, &from, &why, rule).await?;
                        raised += 1;
                    }
                }
                _ => {}
            }
        }
        tracing::info!(rule, read = items.len(), lowered, raised, "{HANDLER}");
        Ok(())
    }
}

#[cfg(test)]
#[path = "jobs_proof_only_priority/tests.rs"]
mod tests;
