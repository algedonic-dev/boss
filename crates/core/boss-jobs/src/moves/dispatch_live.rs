//! Immutable dispatch context: what the registered packet and step
//! actually said when the mover observed the handoff (a4de1e72).

use boss_core::job::{Job, JobStatus, Step, StepStatus};
use serde::{Deserialize, Serialize};

/// Missing context is historical/unread, not a registration assertion.
/// A refused context conserves the concrete disagreement that was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DispatchContext {
    Registered {
        run: String,
        parent: String,
        step_id: String,
        source_kind: String,
        source_version: i32,
        source_step: String,
    },
    Refused {
        why: String,
    },
}

impl DispatchContext {
    pub fn belongs_to(&self, run: &str, parent: Option<&str>) -> bool {
        match self {
            Self::Registered {
                run: recorded,
                parent: original,
                ..
            } => recorded == run && parent == Some(original.as_str()),
            Self::Refused { .. } => true,
        }
    }
}

/// A RUN READ BETWEEN TWO WRITES OF ONE DISPATCH, whose move is not to be
/// judged yet (backlog 05228b0a; 5 of the 11 moves the map could not vouch
/// for in the day to 2026-12-31T17:19Z). `rows` are the reading's own rows
/// of this run. Either it is closing: its ending is recorded and the packet
/// is still open, or the open and the closed list both hold it. Or it is
/// being filed: nobody has started it and its step does not name it yet. A
/// run that HAS been started is never held here, so one whose step never
/// named it is still judged, and refused.
pub fn half_written(rows: &[&(Job, Vec<Step>)], named_by_its_step: Option<bool>) -> bool {
    let done = |steps: &[Step], of: &dyn Fn(&Step) -> bool| {
        steps
            .iter()
            .any(|s| of(s) && s.status == StepStatus::Completed)
    };
    let Some((_, steps)) = rows.iter().find(|(j, _)| j.status == JobStatus::Open) else {
        return false;
    };
    let closing = rows.iter().any(|(j, _)| j.status != JobStatus::Open)
        || done(steps, &|s| s.metadata.get("outcome_kind").is_some());
    let started = steps.iter().any(|s| {
        s.spec_slug.as_deref() == Some("building")
            && matches!(s.status, StepStatus::Active | StepStatus::Completed)
    });
    closing || (named_by_its_step == Some(false) && !started)
}

/// Whether the step `run` was filed on names it; `None` when the run names
/// no step of `parent`, which is not a write that is still to come.
pub fn named_by_its_step(run: &Job, parent_steps: &[Step]) -> Option<bool> {
    let slug = run.metadata.get("step")?.as_str()?;
    let step = parent_steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some(slug))?;
    let named = step.metadata.get("agent_run").and_then(|v| v.as_str());
    Some(named == Some(run.id.to_string().as_str()))
}

/// Judge complete original rows, using the existing agent-resolution
/// contract. This records a claim already made; it grants no authority.
pub fn dispatch_context(
    run: &Job,
    run_steps: &[Step],
    parent: &Job,
    parent_steps: &[Step],
    active: Option<&crate::registry::WorkflowSpec>,
) -> Option<DispatchContext> {
    let refused = |why: &str| Some(DispatchContext::Refused { why: why.into() });
    if run.kind != crate::agent_budget::RUN_KIND || run.status != JobStatus::Open {
        return refused("the successor is not an open agent run");
    }
    if run
        .metadata
        .get("packet")
        .and_then(serde_json::Value::as_str)
        != Some(parent.id.to_string().as_str())
    {
        return refused("the run does not name this predecessor");
    }
    let Some(slug) = run.metadata.get("step").and_then(serde_json::Value::as_str) else {
        return refused("the run names no source step");
    };
    let Some(step) = parent_steps
        .iter()
        .find(|s| s.spec_slug.as_deref() == Some(slug))
    else {
        return refused("the predecessor has no such step");
    };
    if step
        .metadata
        .get("agent_run")
        .and_then(serde_json::Value::as_str)
        != Some(run.id.to_string().as_str())
    {
        return refused("the original step does not name this registered run");
    }
    if !matches!(step.status, StepStatus::Active | StepStatus::Completed) {
        return refused("the original step was not claimed");
    }
    if active.is_some_and(|a| a.kind != parent.kind) {
        return refused("the routing registry row is for another kind");
    }
    let resolved = crate::agent_spec::resolved(step, active);
    let Some(agent) = crate::agent_spec::projected(&resolved.metadata) else {
        active?;
        return refused("the source step declares no resolvable agent contract");
    };
    if !crate::agent_spec::agent_takes(&resolved.metadata)
        || crate::agent_spec::refusal(&agent).is_some()
    {
        return refused("the source agent contract is human-only or refused");
    }
    // A builder step on a packet whose deliverable is in a tenant's
    // repository runs as the tenant builder: the dispatch door's own rule.
    let tenant = agent.profile == "builder"
        && crate::agent_spec::declared_tenant_repo(&parent.metadata).is_some();
    let contract = if tenant {
        crate::agent_spec::TENANT_BUILDER_PROFILE
    } else {
        agent.profile.as_str()
    };
    if run
        .metadata
        .get("profile")
        .and_then(serde_json::Value::as_str)
        != Some(contract)
    {
        return refused("the run profile does not match the original step contract");
    }
    if !run_steps.iter().any(|s| {
        s.spec_slug.as_deref() == Some("claimed")
            && s.status == StepStatus::Completed
            && s.metadata
                .get("trigger_name")
                .and_then(serde_json::Value::as_str)
                == Some("boss-dispatch")
    }) {
        return refused("the run has no completed supported dispatch trigger");
    }
    if run_steps
        .iter()
        .any(|s| s.spec_slug.as_deref() == Some("refused") && s.status == StepStatus::Completed)
    {
        return refused("the run has a completed refusal");
    }
    Some(DispatchContext::Registered {
        run: run.id.to_string(),
        parent: parent.id.to_string(),
        step_id: step.id.to_string(),
        source_kind: parent.kind.clone(),
        source_version: parent.workflow_version,
        source_step: slug.to_string(),
    })
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
