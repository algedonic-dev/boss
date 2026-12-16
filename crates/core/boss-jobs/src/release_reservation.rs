//! WHO A CAR'S RELEASE MAY BE RESERVED FOR, and the one way an old bad
//! reservation is put right (backlog c3e83668, design 2b3a267e, Q1
//! approved by the founder 2026-11-22 on packet 9885f815).
//!
//! THE DEFECT. `boss hold --releaser codex@algedonic.dev` was stored as
//! sent. The release rule matches a reservation to a NATIVE id and never
//! follows an alias from the reservation to its owner, on purpose: an
//! agent that lists a person's id as its alias would otherwise take that
//! person's reservation (7c5487ae F2). So car 909a8593 is reserved for a
//! login, and `agent-codex`, whose login it is, can neither release it nor
//! reserve it again. The release rule is right and does not change. What
//! changes is here:
//!
//! - [`judge_new`]: a NEW reservation names a native actor, or is refused
//!   before anything is written. An alias is refused with its agent's id
//!   offered, never replaced by it.
//! - [`judge_case`]: one LEGACY alias reservation is corrected, once, on
//!   the founder's passkey approval of exactly that correction.
//!
//! THE CORRECTION IS NO RELEASE. It replaces [`RELEASER`] and adds its own
//! immutable record ([`RELEASER_CORRECTION`]); the hold, its head, the
//! stop and the review evidence stay as they were, and the release door
//! judges the new owner as it judges anyone. That includes the standing
//! rule that releases an AGENT's reserved car on its dispatched reviewer's
//! RELEASE (backlog 3fa58e94): an alias names no agent to that rule, and
//! the corrected id does, so the approval says so to its signer.
//!
//! WHAT THE APPROVAL NAMES ([`Plan`]): the car, its review step, the old
//! reservation's bytes, the hold's bytes and head, the step's version, the
//! agent, and an instant it expires at. All of it is judged again under
//! the write's own locks, so an approval of a step that has moved by so
//! much as one write is stale. Who may approve is
//! [`crate::publish_passkey::approvers`], and how a passkey is proved is
//! [`crate::passkey_approval::judge`]: neither has a second copy here.
//!
//! SPENT ONCE. The record IS the spending: a first record on the one step
//! the approval names, written in the transaction that moves the
//! reservation, and immutable from then on. A step takes one correction.
//!
//! ONLY AN ALIAS, AND ONLY TO ITS OWN AGENT ([`IdentityEvidence`]). The
//! old value must be listed by exactly one agent, be no native id, no
//! automation, and no person's id or address, whatever that person's
//! status. A read that fails or cannot show it was whole refuses.

use boss_core::job::{Job, JobStatus, Step, StepStatus};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use crate::agents::{AgentRow, AgentsRegistry, automations};
use crate::car::{HOLD_SHA, RELEASER, RELEASER_CORRECTION};
use crate::owner_resolution::{RosterLookup, is_automation_shaped};
use crate::passkey_approval::Approval;

/// The kind of the packet that carries a correction's approval
/// (`infra/platform/workflows/correct-a-release-reservation.toml`).
pub const CORRECTION_KIND: &str = "correct-a-release-reservation";

/// Why a reservation, or a correction of one, is not written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The value is not a name at all.
    Malformed(String),
    /// What was read says no.
    No(String),
    /// It could not be read, so nothing is known (builder rule 21.2).
    Unread(String),
}

impl Refusal {
    pub fn why(&self) -> &str {
        match self {
            Self::Malformed(why) | Self::No(why) | Self::Unread(why) => why,
        }
    }
}

/// The agents registry, whole, or a refusal.
async fn agent_rows(agents: Option<&dyn AgentsRegistry>) -> Result<Vec<AgentRow>, Refusal> {
    agents
        .ok_or_else(|| Refusal::Unread("the agents registry is not configured".into()))?
        .list()
        .await
        .map_err(|e| Refusal::Unread(format!("the agents registry could not be read: {e}")))
}

async fn is_native_person(roster: Option<&dyn RosterLookup>, id: &str) -> Result<bool, Refusal> {
    roster
        .ok_or_else(|| Refusal::Unread("the people registry is not configured".into()))?
        .native_person_exists(id)
        .await
        .map_err(|e| {
            Refusal::Unread(format!(
                "the people registry could not say whether {id:?} is a person: {e}"
            ))
        })
}

/// May a NEW reservation name `value`? Only a native actor: a person of
/// any status, a registered agent's own id, or a held automation. The
/// person is asked first, so a person whose id some agent lists as an
/// alias keeps their reservation, and an unanswered people read refuses
/// even an agent's id, because it leaves that priority unknown.
pub async fn judge_new(
    agents: Option<&dyn AgentsRegistry>,
    roster: Option<&dyn RosterLookup>,
    value: &Value,
) -> Result<(), Refusal> {
    let Some(actor) = value.as_str().filter(|s| !s.is_empty() && s.trim() == *s) else {
        return Err(Refusal::Malformed(format!(
            "a release is reserved for one actor's exact id, and {value} is not one"
        )));
    };
    if is_native_person(roster, actor).await? {
        return Ok(());
    }
    let rows = agent_rows(agents).await?;
    if rows.iter().any(|row| row.id == actor) {
        return Ok(());
    }
    if actor.starts_with(automations::AUTOMATION_PREFIX)
        && let Some(registry) = agents
    {
        let held = registry.list_automations().await.map_err(|e| {
            Refusal::Unread(format!("the automations registry could not be read: {e}"))
        })?;
        if automations::row_of_record(&held, actor).is_some() {
            return Ok(());
        }
    }
    let owners: Vec<&str> = rows
        .iter()
        .filter(|row| row.aliases.iter().any(|alias| alias == actor))
        .map(|row| row.id.as_str())
        .collect();
    Err(Refusal::No(match owners.as_slice() {
        [] => format!("{actor:?} is no person, registered agent or automation"),
        [owner] => format!(
            "{actor:?} is an alias, and a release is reserved for a native id only: the \
             release rule does not follow an alias to its owner, so that owner could not use \
             the reservation. The agent that lists it is {owner}; name that id if it is the \
             one you mean"
        ),
        _ => format!(
            "{actor:?} is an alias that {} agents list ({}); name the one you mean by its own id",
            owners.len(),
            owners.join(", ")
        ),
    }))
}

/// The words the founder's passkey signed, read off the approve step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub car_id: String,
    pub review_step_id: String,
    pub old_releaser: String,
    pub hold_reason: String,
    pub hold_sha: String,
    pub step_version: String,
    pub new_releaser: String,
    pub expires_at: DateTime<Utc>,
}

impl Plan {
    pub fn read(signed: &Value) -> Result<Self, String> {
        let word = |key: &str| {
            signed
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .ok_or_else(|| format!("its approve step names no {key}"))
        };
        let expires = word("expires_at")?;
        Ok(Self {
            car_id: word("car_id")?,
            review_step_id: word("review_step_id")?,
            old_releaser: word("old_releaser")?,
            hold_reason: word("hold_reason")?,
            hold_sha: word("hold_sha")?,
            step_version: word("step_version")?,
            new_releaser: word("new_releaser")?,
            expires_at: DateTime::parse_from_rfc3339(&expires)
                .map_err(|e| format!("its expires_at {expires:?} is not an instant: {e}"))?
                .into(),
        })
    }
}

/// What the registries said about the two names, read for one correction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityEvidence {
    /// The old reservation, and the one agent that lists it as an alias.
    pub alias: String,
    pub agent: String,
    /// How many agent rows that was read from.
    pub agents_read: usize,
    /// Neither name is a person's id, nor the alias a person's address,
    /// on a people listing that carries this person.
    pub no_person_beside: String,
    pub read_at: DateTime<Utc>,
    /// sha256 over the agent rows' ids and aliases as read.
    pub agents_digest: String,
}

/// Read who `old` and `new` are. `Ok` only when `old` is the alias of
/// exactly one agent, that agent is `new`, and neither is anything else.
/// `known` is a person who must be on the people listing: one that leaves
/// them out was not read whole, so its silence about `old` says nothing.
pub async fn read_identity(
    agents: Option<&dyn AgentsRegistry>,
    roster: Option<&dyn RosterLookup>,
    known: &str,
    old: &str,
    new: &str,
    read_at: DateTime<Utc>,
) -> Result<IdentityEvidence, Refusal> {
    let no = |why: String| Err(Refusal::No(why));
    if is_automation_shaped(old) {
        return no(format!(
            "the reservation names {old}, which is a machine's own id and no alias; this \
             corrects only an alias"
        ));
    }
    let people =
        roster.ok_or_else(|| Refusal::Unread("the people registry is not configured".into()))?;
    for id in [old, new] {
        if is_native_person(roster, id).await? {
            return no(format!(
                "{id} is a person's own id, and a person's reservation is not corrected here"
            ));
        }
    }
    if people.person_holds_address(old, known).await.map_err(|e| {
        Refusal::Unread(format!(
            "the people registry could not say whether {old:?} is a person's address: {e}"
        ))
    })? {
        return no(format!(
            "{old} is a person's address, so a reservation for it may be that person's, \
             whichever agent lists it as an alias (7c5487ae F2)"
        ));
    }
    let rows = agent_rows(agents).await?;
    if rows.iter().any(|row| row.id.eq_ignore_ascii_case(old)) {
        return no(format!("{old} is an agent's own id, not an alias"));
    }
    // Any spelling that could be this alias counts, so a near-twin on
    // another row makes the owner uncertain rather than invisible.
    let owners: Vec<&AgentRow> = rows
        .iter()
        .filter(|row| row.aliases.iter().any(|a| a.eq_ignore_ascii_case(old)))
        .collect();
    let [owner] = owners.as_slice() else {
        return no(format!(
            "{} agents list {old:?} as an alias, and it is corrected only when exactly one does",
            owners.len()
        ));
    };
    if !owner.aliases.iter().any(|a| a == old) {
        return no(format!("no agent lists {old:?} in exactly that spelling"));
    }
    if owner.id != new || rows.iter().filter(|row| row.id == new).count() != 1 {
        return no(format!(
            "{old} is an alias of {}, and the approval assigns the release to {new}",
            owner.id
        ));
    }
    let names: Vec<Value> = rows
        .iter()
        .map(|row| json!({"id": row.id, "aliases": row.aliases}))
        .collect();
    Ok(IdentityEvidence {
        alias: old.to_string(),
        agent: new.to_string(),
        agents_read: rows.len(),
        no_person_beside: known.to_string(),
        read_at,
        agents_digest: sha256(&boss_core::job::canonical_json_bytes(&Value::Array(names))),
    })
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// One asked correction, as the door hands it to the store. Every
/// authority in it is judged by the store, under the write's locks.
#[derive(Debug, Clone)]
pub struct Ask {
    pub car: boss_core::job::JobId,
    /// The car's review step, the one row the write moves.
    pub step: boss_core::job::StepId,
    pub approval: uuid::Uuid,
    pub approvers: Vec<String>,
    /// What [`read_identity`] read, or why there is none. A correction
    /// already recorded is answered without it.
    pub identity: Result<IdentityEvidence, String>,
    pub now: DateTime<Utc>,
    /// Who asked: the executor, whose word authorises nothing.
    pub by: String,
}

/// The rows a correction is judged on, as the write holds them.
pub struct Held<'a> {
    pub car: &'a Job,
    pub step: &'a Step,
    /// The step's version token, as `GET …/steps/{id}/version` serves it.
    pub version: &'a str,
    /// The correction the step already carries.
    pub corrected: Option<&'a crate::first_record::FirstRecord>,
}

/// What the store did.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Corrected(crate::first_record::FirstRecord),
    /// This approval was already spent on this step and its correction
    /// still stands. Nothing was written.
    Replayed(crate::first_record::FirstRecord),
    /// Nothing was written, and why.
    Refused(String),
}

/// What to do about `ask`, given the rows under their locks.
pub enum Decision {
    Write(Value),
    Answer(Box<Outcome>),
}

/// PURE: judge `ask` on `approval` against the rows held. Both stores call
/// it inside the write, so there is one judge.
pub fn decide(ask: &Ask, approval: &Approval, held: &Held) -> Decision {
    let refuse = |why: String| Decision::Answer(Box::new(Outcome::Refused(why)));
    if let Some(record) = held.corrected {
        return Decision::Answer(Box::new(already(ask, record, held.step)));
    }
    if held.step.metadata.get(RELEASER_CORRECTION).is_some() {
        return refuse(format!(
            "the step carries {RELEASER_CORRECTION} with no record of who wrote it"
        ));
    }
    let mut plan = None;
    let signed = crate::passkey_approval::judge(
        approval,
        CORRECTION_KIND,
        |words| {
            let read = Plan::read(words)?;
            judge_case(&read, held, ask.now)?;
            plan = Some(read);
            Ok(())
        },
        &ask.approvers,
    );
    let (approved_by, plan) = match (signed, plan) {
        (Ok(by), Some(plan)) => (by, plan),
        (Err(why), _) => return refuse(why),
        (Ok(_), None) => return refuse("the approval was not read".into()),
    };
    let identity = match &ask.identity {
        Ok(identity) => identity,
        Err(why) => return refuse(why.clone()),
    };
    if identity.alias != plan.old_releaser || identity.agent != plan.new_releaser {
        return refuse("the identities read are not the ones this approval names".into());
    }
    let shape = approval
        .approve
        .as_ref()
        .map(|a| boss_core::job::step_shape_hash(&a.title, &a.metadata));
    Decision::Write(json!({
        "approval": ask.approval,
        "approved_by": approved_by,
        "approved_shape": shape,
        "expires_at": plan.expires_at,
        "corrected_by": ask.by,
        "at": ask.now,
        "from": plan.old_releaser,
        "to": plan.new_releaser,
        // The hold itself stands beside this record, and the approval
        // carries its bytes; a digest keeps the record bounded.
        "hold_digest": sha256(plan.hold_reason.as_bytes()),
        "hold_sha": plan.hold_sha,
        "step_version": plan.step_version,
        "identity": identity,
    }))
}

/// A step that already carries a correction takes no other, and answers
/// the same approval again only while that correction still stands.
fn already(ask: &Ask, record: &crate::first_record::FirstRecord, step: &Step) -> Outcome {
    let spent = record.value["approval"].as_str().unwrap_or_default();
    if spent != ask.approval.to_string() {
        return Outcome::Refused(format!(
            "the step's reservation was already corrected once, on approval {spent}, and a \
             step takes one correction"
        ));
    }
    if step.metadata.get(RELEASER) == Some(&record.value["to"]) {
        return Outcome::Replayed(record.clone());
    }
    Outcome::Refused(format!(
        "approval {spent} was spent at {}, and the reservation has changed since",
        record.recorded_at
    ))
}

/// PURE: the step as a correction leaves it. Two keys move and no other.
pub(crate) fn written(step: &Step, record: &Value) -> Step {
    let mut next = step.clone();
    let mut metadata = next.metadata.as_object().cloned().unwrap_or_default();
    metadata.insert(RELEASER.into(), record["to"].clone());
    metadata.insert(RELEASER_CORRECTION.into(), record.clone());
    next.metadata = Value::Object(metadata);
    next
}

/// The events a correction states, in the order they are recorded: the
/// immutable record, the step as it now stands, and the stamps the moved
/// shape voided, if it carried any.
pub(crate) fn stated(
    before: &Step,
    after: &mut Step,
    record: &crate::first_record::FirstRecord,
    stamp: &boss_core::publisher::EventStamp,
) -> Result<Vec<boss_core::event::Event>, crate::port::JobsError> {
    let voided = crate::events::void_stamps_if_moved(stamp, &before.shape_hash(), after);
    let state = stamp.event(
        crate::events::STEP_UPDATED,
        crate::events::step_state_payload(after),
    );
    crate::packet_budget::admit_against(&state, &before.metadata)
        .map_err(crate::port::JobsError::OverBudget)?;
    Ok([record.event(after, stamp), state]
        .into_iter()
        .chain(voided)
        .collect())
}

/// PURE: is the step as held exactly the one `plan` names, still open and
/// held, at an instant before the approval expires?
fn judge_case(plan: &Plan, held: &Held, now: DateTime<Utc>) -> Result<(), String> {
    let (car, step) = (held.car, held.step);
    if now >= plan.expires_at {
        return Err(format!("the approval expired at {}", plan.expires_at));
    }
    if car.kind != "ship-a-change" || car.status != JobStatus::Open {
        return Err(format!("{} is not an open ship-a-change", car.id));
    }
    let review = step.spec_slug.as_deref() == Some(crate::car::REVIEW_SLUG)
        || (step.spec_slug.is_none() && step.title == crate::car::REVIEW);
    if step.job_id != car.id || !review {
        return Err("the step it names is not this car's review step".into());
    }
    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        return Err("the car's review step is finished, so its record is frozen".into());
    }
    let text = |key: &str| step.metadata.get(key).and_then(Value::as_str);
    let (car_id, step_id) = (car.id.to_string(), step.id.to_string());
    // The words first, so a refusal says what moved; the version last,
    // which refuses any write at all since the approval was filed.
    for (what, approved, now) in [
        ("car", &plan.car_id, Some(car_id.as_str())),
        ("review step", &plan.review_step_id, Some(step_id.as_str())),
        ("reservation", &plan.old_releaser, text(RELEASER)),
        ("hold", &plan.hold_reason, text("hold")),
        ("held head", &plan.hold_sha, text(HOLD_SHA)),
        ("step version", &plan.step_version, Some(held.version)),
    ] {
        if now != Some(approved.as_str()) {
            return Err(format!(
                "the approval names the {what} {approved:?}, and it is now {}; a changed case \
                 needs its own approval",
                now.map_or("absent".into(), |now| format!("{now:?}"))
            ));
        }
    }
    Ok(())
}
