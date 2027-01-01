//! A step put to whoever a packet field names is admitted only when the
//! field names someone who can take it (backlog 65396fb4).
//!
//! An `individual` audience written as `{metadata.<field>}`
//! ([`crate::audience::Audience::bound_field`]) moves the choice of who
//! is asked from the protocol row to the filing. The approval protocol's
//! `decide` step is the first: until it was bound, an approval was born
//! ready and assigned to no one, in a role queue no person's desk reads,
//! and approval 06c7bef9 waited 48 minutes that way on 2026-12-14.
//!
//! So admission holds the filing to its own choice, before anything is
//! written: the field must name an actor (a blank, a list or an absent
//! key names no one), that actor must be one the registries hold (a
//! person on the active roster or a registered agent — a machine is no
//! one to ask, and an unregistered agent session cannot be reached), and
//! it must not be the filer: a question answered by who asked it decides
//! nothing, which `boss car retire` already refuses of the decision it
//! reads. A registry that cannot be read refuses (503) rather than admit
//! a name nobody checked; a registry this deployment does not wire at all
//! (the in-memory test stacks) is not consulted, the posture owner
//! resolution takes with the same roster.

use axum::http::StatusCode;
use boss_core::actor::ActorId;

use crate::agents::AgentsRegistry;
use crate::owner_resolution::RosterLookup;
use crate::registry::WorkflowSpec;

/// Why a filing is refused: the status and the sentence, naming the
/// step and the field so the filer knows what to supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub message: String,
}

/// Every bound step of `spec`, as `(step slug, field)`.
pub fn bound_steps(spec: &WorkflowSpec) -> Vec<(&str, &str)> {
    spec.steps
        .iter()
        .filter_map(|s| {
            let field = s.audience.as_ref()?.bound_field()?;
            Some((s.title.as_str(), field))
        })
        .collect()
}

/// Judge one filing. `filers` are the spellings of who is filing it (the
/// signed actor, the caller's id, a recorded requester); `roster` and
/// `agents` are the registries this deployment wires.
pub async fn judge(
    spec: &WorkflowSpec,
    job_metadata: &serde_json::Value,
    filers: &[String],
    roster: Option<&dyn RosterLookup>,
    agents: Option<&dyn AgentsRegistry>,
) -> Result<(), Refusal> {
    for (step, field) in bound_steps(spec) {
        let refuse = |status: StatusCode, why: String| Refusal {
            status,
            message: format!(
                "cannot admit this `{}` job: step '{step}' is put to the actor its \
                 `{field}` field names, and {why}",
                spec.kind
            ),
        };
        let Some(who) = crate::audience::bound_actor(job_metadata, field) else {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "this filing names no one — set metadata.{field} to a registered person \
                     or agent other than yourself"
                ),
            ));
        };
        if filers.iter().any(|f| f == &who) {
            return Err(refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "`{who}` is the filer — a question answered by who asked it decides \
                     nothing; name someone else"
                ),
            ));
        }
        let unregistered = |what: &str| {
            refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("`{who}` is not {what} — name a registered person or agent"),
            )
        };
        let unread = |what: &str, e: String| {
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the {what} could not be read to check `{who}` ({e}) — retry"),
            )
        };
        match who.parse::<ActorId>() {
            Ok(ActorId::Automation(_)) => {
                return Err(unregistered("a person or an agent but a machine"));
            }
            Ok(ActorId::Agent { .. }) => {
                return Err(unregistered(
                    "a registered agent (an agent session or a rule)",
                ));
            }
            Ok(ActorId::RegisteredAgent(_)) => {
                if let Some(agents) = agents {
                    let rows = agents
                        .list()
                        .await
                        .map_err(|e| unread("agents registry", e.to_string()))?;
                    if !rows.iter().any(|r| r.id == who) {
                        return Err(unregistered("a registered agent"));
                    }
                }
            }
            Ok(ActorId::Human(_)) => {
                if let Some(roster) = roster {
                    match roster.is_active_employee(&who).await {
                        Ok(true) => {}
                        Ok(false) => return Err(unregistered("an active employee")),
                        Err(e) => return Err(unread("roster", e)),
                    }
                }
            }
            Err(never) => match never {},
        }
    }
    Ok(())
}
