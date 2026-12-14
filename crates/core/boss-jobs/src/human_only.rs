//! The human-only declaration on a step, and the one question it asks
//! at assignment and claim time — is the assignee a person? — and again
//! at completion: is the actor signing the flip a person? (The second
//! was missing until backlog adac8fa4: an unheld human-only step could
//! be completed by an agent through the step PUT.)
//!
//! WHY (c17871fe, David 2026-09-08: "A human decision must be
//! unambiguous on the step: who, when, how"). Measured that day: all
//! 48 workable assigned steps sat on the agent actor and none on a
//! person — among them `Kill the old one` on a credential rotation, a
//! step its protocol marks `human_only` and `destructive`, which the
//! dispatcher's executor pick had handed to the filer. The declaration
//! existed; nothing read it.
//!
//! THE DECLARATION IS PROTOCOL DATA, NOT A NEW FIELD. A Workflow step
//! authors `metadata_defaults.human_only`, and materialisation carries
//! it onto the packet's step metadata like every other default — the
//! same channel `authority_role` and `claimable` ride. The live registry
//! spells it two ways (`"true"` on rotate-a-credential v2, `false` on
//! protocol-retro v7), so [`declared`] reads both. my-day.md Q3 wanted
//! the requirement expressed as a predicate over actor attributes rather
//! than a sibling boolean; until that predicate exists, the key the
//! protocols already carry is the one declaration, and this module is
//! the one reader (§9a — do not add a second spelling).
//!
//! WHO IS A PERSON. The employee registry is the source: an assignee is
//! a person when its id is not machine-shaped (`automation:<slug>`,
//! `<mode>:<model>`, `system*`) AND, where a roster is wired, the roster
//! lists it as an active employee. A session identity that is not on
//! the roster — `claude@algedonic.dev` parses as `ActorId::Human` by
//! shape alone — is refused by the roster, which is the point: the
//! actor model cannot tell a login from a person, and the roster can.
//! Since design 6fda05ae that login is resolved at the jobs API's door
//! to `agent-claude`, which IS machine-shaped (`ActorId::RegisteredAgent`),
//! so the shape test refuses it before the roster is asked; the roster
//! arm remains for an address that reaches here unresolved.
//! A roster that cannot answer REFUSES the id (David, 2026-12-07,
//! bf04cfca N6: fail closed), naming the unanswered roster so the
//! caller retries. Until then it kept the human-shaped id on the grace
//! owner resolution still extends; an unvouched id is what this rule
//! exists to refuse.
//!
//! AND THE CALLER IS THAT PERSON — BY PASSKEY (David, 2026-10-07, item
//! 570c66e9: "human-only step completion should use passkey for
//! enforcement"). Everything above judges an ID, and the machine door
//! believes whatever id a caller asserts: review 3f7b70bc measured
//! `emp-ghost` and `emp-david`, with no presence, writing a human-only
//! step. So the declaration raises the step's required assurance to
//! presence (`http::steps::judge_assurance`) and its completion is
//! judged with the passkey beside the roster
//! (`http::steps::judge_completion`): with sign-off roles, on live
//! passkey stamps each by a person — after which any actor may send the
//! completion ("I stamp the instructions so the step no longer requires
//! human completion"); with none, on the completer's own verifying
//! ticket, the completer being a person. The roster check is added to,
//! not swapped for; [`PASSKEY_RULE`] and [`WAYS_OUT`] are what a caller
//! without a passkey is told.

use serde_json::Value;

use crate::owner_resolution::{RosterLookup, is_automation_shaped};

/// The metadata key a Workflow step authors to require a person.
pub const KEY: &str = "human_only";

/// Whether this step metadata declares the step human-only. Reads the
/// bool `true` and the string `"true"` (case-insensitive); anything
/// else — absent, `false`, `"false"`, `null` — is not a declaration.
pub fn declared(metadata: &Value) -> bool {
    declaration(metadata) == Some(true)
}

/// The declaration this metadata makes about who may execute the step,
/// when it makes one at all: `Some(true)` for human-only, `Some(false)`
/// for "an agent may do this", `None` when the key is absent or holds a
/// value neither spelling reads.
///
/// ABSENT IS NOT `false`. Almost every step in the bundle says nothing
/// here, and saying nothing is not a claim about agents — which is why
/// [`declared`] alone could not answer the question the publish lint
/// needed (backlog bf7cebc2): the lint refuses a step that CLAIMS
/// agent-workability and funds no agent, and a step that never made
/// the claim must be left alone. Both spellings the live registry
/// carries are read here, so the claim is the same fact whichever way
/// a protocol author wrote it.
pub fn declaration(metadata: &Value) -> Option<bool> {
    match metadata.get(KEY) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => {
            let s = s.trim();
            if s.eq_ignore_ascii_case("true") {
                Some(true)
            } else if s.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Why an assignee is not a person. Carried into the refusal so the
/// caller learns which test failed, not just that one did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotAPerson {
    /// The id is shaped like an automation or an agent session.
    MachineShaped,
    /// The roster does not list the id as an active employee.
    NotOnTheRoster,
    /// The roster could not answer, so nothing vouches that the id is a
    /// person's. Carries the roster's error, bounded to
    /// [`ROSTER_ERROR_MAX`] characters.
    RosterUnavailable(String),
}

/// The most characters of a roster error a refusal carries: the error
/// comes from another service, and a refusal body is a record.
pub const ROSTER_ERROR_MAX: usize = 200;

impl std::fmt::Display for NotAPerson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MachineShaped => {
                f.write_str("the id is machine-shaped (an automation or an agent session)")
            }
            Self::NotOnTheRoster => {
                f.write_str("the employee registry does not list an active employee with this id")
            }
            Self::RosterUnavailable(error) => write!(
                f,
                "the people roster could not answer ({error}), so nothing vouches that this \
                 id is a person's; refused until it can — retry once the roster answers"
            ),
        }
    }
}

/// Is `id` a person? `Ok(())` when it is; `Err(why)` when it is not.
/// `roster = None` (in-memory stacks without a people service) falls
/// back to shape alone.
pub async fn person_check(roster: Option<&dyn RosterLookup>, id: &str) -> Result<(), NotAPerson> {
    if is_automation_shaped(id) {
        return Err(NotAPerson::MachineShaped);
    }
    let Some(roster) = roster else {
        return Ok(());
    };
    match roster.is_active_employee(id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(NotAPerson::NotOnTheRoster),
        Err(e) => {
            // Fail closed (David, 2026-12-07T14:50Z, bf04cfca N6): a
            // roster that cannot answer cannot vouch for a person, and
            // an unvouched id is exactly what the human-only rule
            // exists to refuse. It was grace until then, so a people-api
            // blip never held a step hostage; the refusal now says to
            // retry instead.
            tracing::warn!(
                assignee = id,
                error = %e,
                "roster unavailable; refusing the human-shaped id on a human-only door"
            );
            Err(NotAPerson::RosterUnavailable(
                e.chars().take(ROSTER_ERROR_MAX).collect(),
            ))
        }
    }
}

/// The one sentence a refusal carries as its `rule`.
pub const RULE: &str = "metadata.human_only = true: only an active employee may be assigned \
                        or claim this step; automations and agent sessions are refused";

/// The refusal body: names the step, the assignee, and the rule, so the
/// caller can act without re-deriving any of it (§Diagnosis: a verdict
/// must name what failed).
pub fn refusal_body(
    step_id: &str,
    step_title: &str,
    authority_role: Option<&str>,
    assignee_id: &str,
    why: &NotAPerson,
) -> Value {
    serde_json::json!({
        "error": "human-only step refuses a non-human assignee",
        "step_id": step_id,
        "step_title": step_title,
        "assignee_id": assignee_id,
        "why": why.to_string(),
        "rule": RULE,
        "authority_role": authority_role,
        "hint": "leave the step unassigned for a holder of its authority_role to claim, \
                 or assign an employee id from the people registry",
    })
}

/// The sentence a COMPLETION refusal carries as its `rule` (backlog
/// adac8fa4). The assignment rule above guards who may HOLD the step;
/// this one guards the act itself, because an unheld step could be
/// flipped by anyone the policy lets write steps — measured on the
/// in-memory API 2026-09-24: an agent's `{"status":"completed"}` on an
/// unassigned human-only step answered 204 and stamped the agent as
/// `completed_by`.
pub const COMPLETION_RULE: &str = "metadata.human_only = true: only an active employee \
                                   completes this step, on their passkey; automations and \
                                   agent sessions are refused, whoever holds it, and the step \
                                   is not skipped";

/// The completion refusal: names the step, the actor that signed the
/// write, which test it failed, and the rule.
pub fn completion_refusal_body(
    step_id: &str,
    step_title: &str,
    authority_role: Option<&str>,
    actor_id: &str,
    why: &NotAPerson,
) -> Value {
    serde_json::json!({
        "error": "human-only step refuses completion by a non-human actor",
        "step_id": step_id,
        "step_title": step_title,
        "actor_id": actor_id,
        "why": why.to_string(),
        "rule": COMPLETION_RULE,
        "authority_role": authority_role,
        "hint": "a person completes this step: a holder of its authority_role, signed in \
                 as themselves — the declaration is the protocol's, so an agent that \
                 finished the work leaves the flip to them",
    })
}

/// The sentence a refusal for want of a PASSKEY carries as its `rule`
/// (David, 2026-10-07: "human-only step completion should use passkey
/// for enforcement"). The roster says an id is a person's; it cannot say
/// the caller is that person, because the machine door takes the id on
/// the caller's word. A passkey can.
pub const PASSKEY_RULE: &str = "metadata.human_only = true: this step leaves its open states \
                                only on a passkey — the proof that a person, and not a caller \
                                asserting a person's id, acted on its current content. The \
                                roster check stays beside it";

/// The two ways out of that refusal, in the order a reader can act on
/// them: now, and by changing the protocol.
pub const WAYS_OUT: [&str; 2] = [
    "complete it from a surface that runs the passkey ceremony, signed in as yourself: the \
     web step surface asks for one tap and sends the ticket with the completion (POST \
     /api/auth/passkey/assert/begin, then .../finish, through the gateway). `boss step \
     complete` and every machine caller carry no passkey and cannot complete this step",
    "give the step a sign-off role in its Workflow row (sign_offs_required), so a person \
     stamps it by passkey at POST .../sign-offs and any actor that may update the step — a \
     machine included — may then send the completion with no second ceremony",
];

/// The refusal for a human-only step whose STAMP is not a person's: the
/// stamp carries the completion in the completer's place, so the roster
/// question is asked of its authority.
pub fn stamp_refusal_body(
    step_id: &str,
    step_title: &str,
    role: &str,
    authority_id: &str,
    stamped_at: chrono::DateTime<chrono::Utc>,
    why: &NotAPerson,
) -> Value {
    serde_json::json!({
        "error": "human-only step refuses a sign-off stamp that is not a person's",
        "step_id": step_id,
        "step_title": step_title,
        "role": role,
        "authority_id": authority_id,
        "stamped_at": stamped_at,
        "why": why.to_string(),
        "human_only": true,
        "rule": PASSKEY_RULE,
        "hint": "a human_only step with sign-off roles completes on its passkey stamps, \
                 and each must be by an active employee: have a person holding the role \
                 sign it again",
    })
}

/// The keys that are CONTEXT for the person a human-only step is
/// reserved for — written so they can decide, never a decision. The
/// reviewer-context convention (analyst-rules rule 9): a sign-off
/// renders the step the reader is on, so the run that did the work
/// writes `context_md` (and a sign-off's `sign_off_context`) onto the
/// person's step. The empty-decisions sweep reads the same two as "no
/// judgement recorded" (`MATERIALIZATION_KEYS`), which is the same fact
/// from the other side.
pub const CONTEXT_KEYS: &[&str] = &["context_md", "sign_off_context"];

/// The sentence a WRITE refusal carries as its `rule` (backlog 50f012ed).
pub const WRITE_RULE: &str = "metadata.human_only = true: while the step is open, a write \
                              signed by an automation or agent session may change only \
                              context for the person — context_md, sign_off_context, or a \
                              field the step declares filled_by = \"filer\". A declared \
                              credential-bound writer may supply its own context after \
                              credential validation and before the person's decision; \
                              every other key is the person's record";

/// PURE: the keys a write by a NON-PERSON would change on an open
/// human-only step that are not context — added, changed, or deleted
/// (`next` is the row as the write would leave it, a merge-door `null`
/// already applied). Sorted; empty when the write is context only, or
/// an unchanged re-send (a retry writes nothing, so it records nothing).
///
/// WHY DEFAULT-DENY, AND WHY CONTEXT IS THE CARVE-OUT (backlog
/// 50f012ed). Since e39a9d2a a completion writes its fields through the
/// merge door and then PUTs the status, so an agent completing a
/// person's step had its fields LAND and only the flip refused: the
/// record kept a write the step reserves for a person. Two rules were
/// possible. Refusing only the fields the step declares executor-filled
/// leaves everything a protocol never named writable — and the incident
/// review, a human-only step with no declared fields whose surface
/// renders every key on it as the review's answer, would render an
/// agent's key as the person's. So the rule runs the other way: the
/// person's record is everything that is not context, and context is
/// named — [`CONTEXT_KEYS`], plus the fields the protocol itself says
/// the FILER supplies (`filled_by = "filer"`: supplied so the work is
/// doable, by definition not the executor's answer). Context stays
/// writable because it is a real caller: the retro and publish runs
/// write `context_md` onto the review step a person decides from.
pub fn record_keys_changed(
    stored: &Value,
    next: &Value,
    fields: &[boss_core::job::StepField],
) -> Vec<String> {
    let empty = serde_json::Map::new();
    let before = stored.as_object().unwrap_or(&empty);
    let after = next.as_object().unwrap_or(&empty);
    let is_context = |k: &str| {
        CONTEXT_KEYS.contains(&k)
            || fields
                .iter()
                .any(|f| f.name == k && f.filled_by == boss_core::job::FilledBy::Filer)
    };
    let mut changed: Vec<String> = before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k) && !is_context(k))
        .cloned()
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

/// The protocol can also name a credential-bound context writer. Its
/// existing credential/host guard must admit each field; an actor-shaped
/// header is never evidence. A signer-owned record or stamp closes this
/// window, so rendered context cannot move underneath a person's act.
pub fn record_keys_changed_by_writer(
    step: &boss_core::job::Step,
    next: &Value,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    job_host: Option<&str>,
) -> Vec<String> {
    let changed = record_keys_changed(&step.metadata, next, &step.fields);
    let has_record = |value: &Value| match value {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty() && s != "pending",
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    };
    let decided = !step.sign_offs.is_empty()
        || step.metadata.get("decision").is_some_and(has_record)
        || step.fields.iter().any(|field| {
            field.writer.as_deref() == Some(crate::field_writer::SIGNER_WRITER)
                && step.metadata.get(&field.name).is_some_and(has_record)
        });
    if decided {
        return changed;
    }
    changed
        .into_iter()
        .filter(|key| {
            !step.fields.iter().any(|field| {
                field.name == *key && credential_context_field(field, caller, job_host)
            })
        })
        .collect()
}

fn credential_context_field(
    field: &boss_core::job::StepField,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    job_host: Option<&str>,
) -> bool {
    field.writer.as_deref().is_some_and(|writer| {
        crate::field_writer::RESOLVABLE_PRINCIPALS.contains(&writer)
            && crate::field_writer::admits(caller, writer, job_host).is_ok()
    })
}

/// A supplied declared credential-context key needs a whole-row fence
/// even when it equals the read value: an intervening writer can change
/// it before the merge, and an unchecked retry would restore stale bytes.
/// Ordinary context and person writes retain their existing guards.
pub fn credential_context_supplied(
    step: &boss_core::job::Step,
    patch: &serde_json::Map<String, Value>,
    caller: Option<&crate::field_writer::CredentialedCaller>,
    job_host: Option<&str>,
) -> bool {
    if !declared(&step.metadata) {
        return false;
    }
    step.fields.iter().any(|field| {
        patch.contains_key(&field.name) && credential_context_field(field, caller, job_host)
    })
}

/// The write refusal: names the step, the actor that signed the write,
/// the keys refused, the door it came through, and the rule — so the
/// caller learns what IS writable without re-deriving it.
pub fn write_refusal_body(
    step_id: &str,
    step_title: &str,
    door: &str,
    actor_id: &str,
    why: &NotAPerson,
    refused_keys: &[String],
) -> Value {
    serde_json::json!({
        "error": "human-only step refuses a non-human actor writing the person's record",
        "step_id": step_id,
        "step_title": step_title,
        "door": door,
        "actor_id": actor_id,
        "why": why.to_string(),
        "refused_keys": refused_keys,
        "context_keys": CONTEXT_KEYS,
        "rule": WRITE_RULE,
        "hint": "write what the person needs to decide as context_md on this step (or \
                 annotate the packet through PATCH /api/jobs/{id}/metadata); the step's \
                 answer and its completion are the person's, signed in as themselves",
    })
}

/// Whether a write would change the declaration the STORED step makes.
/// `next` is the metadata as it would stand after the write (a merge
/// door `null` already applied). A stored row that says nothing has
/// nothing to protect, and an unchanged re-send is not a change.
///
/// WHY THE DECLARATION IS FROZEN ON THE STEP. The completion check reads
/// the stored row, and the row is the only thing a step write can
/// reach — so if a write could set `human_only` to `false` or delete it
/// through the merge door, the next status PUT would sail past the
/// check. Which acts need a person is the protocol's decision, made in
/// the Workflow row and changed by publishing a new version, never by a
/// write to one in-flight step.
pub fn declaration_changed(stored: &Value, next: &Value) -> bool {
    stored.get(KEY).is_some() && stored.get(KEY) != next.get(KEY)
}

/// The refusal for a write that would change the declaration.
pub fn change_refusal_body(step_id: &str, step_title: &str, stored: &Value) -> Value {
    serde_json::json!({
        "error": "human_only is the protocol's declaration and a step write cannot change it",
        "step_id": step_id,
        "step_title": step_title,
        "stored": stored.get(KEY),
        "rule": COMPLETION_RULE,
        "hint": "send the stored value back unchanged; which steps need a person is \
                 changed by publishing a new workflow version",
    })
}

// ── A STEP ASKED OF A PERSON AT RUNTIME (backlog bf04cfca) ─────────────
//
// `human_only` is the PROTOCOL reserving a step for a person. `boss step
// ask-human` (car 05890e69) is the runtime twin: an agent puts a READY
// step in a person's queue with the ask they read — `human_presentation`
// and the `nomination_requested` record, then the assignee. Its header
// named what it left open: the server did not refuse an agent completing
// a step a person was asked for, so an agent could ask David and then
// answer for him. "An agent may ask but never answer: completion stays
// the person's door."
//
// WHAT A RUNTIME ASK CAN AND CANNOT CARRY. A runtime write cannot raise a
// step to passkey presence (the declaration is frozen on the step,
// adac8fa4), so the asked step is judged by the roster check alone — the
// half of the human-only rule that refuses an agent signing as itself.
// The passkey that refuses an agent asserting a person's id stays the
// protocol's: a step that needs THAT proof declares `human_only` on its
// row.
//
// THE ASK STANDS WHILE THE PERSON HOLDS IT, started or not. The person
// hands it back, their own act, signed as themselves, by one of two
// bodies, because the step has two open states they can hold it in.
// READY (not started): clear the holder, a step PUT of `{"assignee_id":
// null}`, which the step page's Assignee picker (GenericSurface, through
// holder.ts `assigneeChange`) sends when set to unassigned and saved.
// ACTIVE (the person pressed Start, their own claim): that bare clear is
// the active-holder rule's 409 and the page disables the picker, so the
// hand-back is the page's Release, `{"status": "ready", "assignee_id":
// null}` (holder.ts `RELEASE`; review 7a3b22b4, B2). Not `boss step
// unname`: that verb refuses any holder outside the agents registry, so
// it refuses the person (review 55dafbd1, B1). The step is then its
// station's again, the record of the ask kept. So the guard
// reads the holder as well as the record, and the roads that would end
// the ask without the person — moving the holder, deleting the ask —
// are refused to a non-person like the completion itself.

/// The key the person's queue reads an ask from (`human_presentation`
/// on the row, or written at runtime by `boss step ask-human`).
pub const PRESENTATION_KEY: &str = "human_presentation";

/// The record `boss step nominate` and `boss step ask-human` write beside
/// the assignee: who was asked for, why, by whom, when.
pub const NOMINATION_KEY: &str = "nomination_requested";

/// PURE: the person-shaped id `metadata` asks for an act of — an ask
/// (`human_presentation`) beside a nomination record naming them —
/// whoever holds the step now. [`asked_person`] adds the holder; a reader
/// deciding whether the nomination is used asks this alone
/// (`step_release::standing_nomination`).
pub fn asks_a_person(metadata: &Value) -> Option<&str> {
    metadata
        .get(PRESENTATION_KEY)
        .filter(|ask| !ask.is_null())?;
    metadata
        .get(NOMINATION_KEY)
        .and_then(|record| record.get("assignee_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && !is_automation_shaped(id))
}

/// The person an OPEN step stands asked of, when it stands asked of one:
/// it carries an ask (`human_presentation`), its nomination record names
/// a person-shaped id, and that id holds the step. `None` for a terminal
/// step, a step nominated to an agent (an agent's own step is its own to
/// finish), a nomination with no ask (a routing, not a request for the
/// person's act), and a step its person has handed back.
pub fn asked_person(step: &boss_core::job::Step) -> Option<&str> {
    use boss_core::job::StepStatus;
    if matches!(step.status, StepStatus::Completed | StepStatus::Skipped) {
        return None;
    }
    let asked = asks_a_person(&step.metadata)?;
    (step.assignee_id.as_deref().map(str::trim) == Some(asked)).then_some(asked)
}

/// Is this open step's record a PERSON's — declared `human_only` by its
/// protocol, or asked of a person at runtime? The question the record
/// guards on both metadata doors ask before a non-person writes.
pub fn reserved_for_a_person(step: &boss_core::job::Step) -> bool {
    declared(&step.metadata) || asked_person(step).is_some()
}

/// The sentence a refusal on an asked step carries as its `rule`.
pub const ASKED_RULE: &str = "a step asked of a person (human_presentation, and a \
                              nomination_requested naming the person who holds it) is the \
                              person's to answer: while the ask stands only a person may \
                              complete or skip it, move it out of their queue, or write their \
                              record on it. An agent may ask, and may add context — \
                              context_md, sign_off_context, or a field the step declares \
                              filled_by = \"filer\"";

/// The refusal for a non-person's write to a step asked of a person:
/// names the step, the person, the actor, which test it failed, what the
/// write tried, and the rule. `refused` is the keys or step fields the
/// write would have changed.
pub fn asked_refusal_body(
    step: &boss_core::job::Step,
    asked: &str,
    door: &str,
    actor_id: &str,
    why: &NotAPerson,
    refused: &[String],
) -> Value {
    serde_json::json!({
        "error": "a step asked of a person refuses a non-human actor answering for them",
        "step_id": step.id.to_string(),
        "step_title": step.title,
        "asked_person": asked,
        "door": door,
        "actor_id": actor_id,
        "why": why.to_string(),
        "refused": refused,
        "context_keys": CONTEXT_KEYS,
        "rule": ASKED_RULE,
        "hint": format!(
            "{asked} answers this step, signed in as themselves, or hands it back, signed in \
             as themselves. Not yet started (ready): clear its holder, a step PUT of \
             {{\"assignee_id\": null}}, which the step page's Assignee picker sends when set \
             to unassigned and saved. Started (active): release it, a step PUT of \
             {{\"status\": \"ready\", \"assignee_id\": null}}, which the step page's Release \
             sends; a bare clear is refused while it is active. Either way it is then its \
             station's again. Write what they need to decide as context_md on the step"
        ),
    })
}

/// The record guard's refusal, in the words of the reservation the step
/// carries: the protocol's `human_only`, or a runtime ask.
pub fn reserved_write_refusal_body(
    step: &boss_core::job::Step,
    door: &str,
    actor_id: &str,
    why: &NotAPerson,
    refused_keys: &[String],
) -> Value {
    match asked_person(step) {
        Some(asked) if !declared(&step.metadata) => {
            asked_refusal_body(step, asked, door, actor_id, why, refused_keys)
        }
        _ => write_refusal_body(
            &step.id.to_string(),
            &step.title,
            door,
            actor_id,
            why,
            refused_keys,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;

    fn step_asked(assignee: Option<&str>, metadata: Value) -> boss_core::job::Step {
        let mut step = boss_core::job::Step::new(boss_core::job::JobId::new(), "task", "decide", 0);
        step.status = boss_core::job::StepStatus::Ready;
        step.assignee_id = assignee.map(str::to_string);
        step.metadata = metadata;
        step
    }

    /// The facts the ask stands on, each one's absence ending it.
    #[test]
    fn an_ask_stands_on_its_ask_its_record_and_its_holder() {
        let ask = json!({
            "human_presentation": { "ask": "Choose" },
            "nomination_requested": { "assignee_id": "emp-david" },
        });
        assert_eq!(
            asked_person(&step_asked(Some("emp-david"), ask.clone())),
            Some("emp-david")
        );
        // Handed back: nobody holds it.
        assert_eq!(asked_person(&step_asked(None, ask.clone())), None);
        // Held by someone the ask did not name.
        assert_eq!(asked_person(&step_asked(Some("emp-ana"), ask)), None);
        // A nomination with no ask is a routing.
        assert_eq!(
            asked_person(&step_asked(
                Some("emp-david"),
                json!({ "nomination_requested": { "assignee_id": "emp-david" } }),
            )),
            None
        );
        // An agent's own step is its own to finish.
        for agent in ["agent-claude-b", "claude:opus-5", "automation:rule"] {
            assert_eq!(
                asked_person(&step_asked(
                    Some(agent),
                    json!({
                        "human_presentation": { "ask": "Choose" },
                        "nomination_requested": { "assignee_id": agent },
                    }),
                )),
                None,
                "{agent}"
            );
        }
        // A finished step reserves nothing.
        let mut done = step_asked(
            Some("emp-david"),
            json!({
                "human_presentation": { "ask": "Choose" },
                "nomination_requested": { "assignee_id": "emp-david" },
            }),
        );
        done.status = boss_core::job::StepStatus::Completed;
        assert_eq!(asked_person(&done), None);
    }

    #[test]
    fn declared_reads_both_spellings_the_live_registry_carries() {
        // rotate-a-credential v2 authors the string.
        assert!(declared(&json!({ "human_only": "true" })));
        assert!(declared(&json!({ "human_only": "TRUE" })));
        // A bool is the natural authoring.
        assert!(declared(&json!({ "human_only": true })));
        // protocol-retro v7 authors `false`; absence is not a declaration.
        assert!(!declared(&json!({ "human_only": false })));
        assert!(!declared(&json!({ "human_only": "false" })));
        assert!(!declared(&json!({ "human_only": null })));
        assert!(!declared(&json!({ "authority_role": "platform-admin" })));
        assert!(!declared(&json!(null)));
    }

    /// The publish lint asks a question `declared` cannot answer: did
    /// the step CLAIM agent-workability, or say nothing? Absent and
    /// `false` are both "not human-only" and only the second is a
    /// claim (backlog bf7cebc2).
    #[test]
    fn declaration_separates_an_explicit_false_from_an_absent_key() {
        assert_eq!(declaration(&json!({ "human_only": false })), Some(false));
        assert_eq!(declaration(&json!({ "human_only": "false" })), Some(false));
        assert_eq!(declaration(&json!({ "human_only": "FALSE" })), Some(false));
        assert_eq!(
            declaration(&json!({ "human_only": " false " })),
            Some(false)
        );
        assert_eq!(declaration(&json!({ "human_only": true })), Some(true));
        assert_eq!(declaration(&json!({ "human_only": "true" })), Some(true));
        // No key, a null, and a value neither spelling reads are all
        // silence — nothing to hold to an agent block.
        assert_eq!(declaration(&json!({ "authority_role": "x" })), None);
        assert_eq!(declaration(&json!({ "human_only": null })), None);
        assert_eq!(declaration(&json!({ "human_only": "maybe" })), None);
        assert_eq!(declaration(&json!(null)), None);
    }

    struct Roster(Vec<&'static str>);

    #[async_trait]
    impl RosterLookup for Roster {
        async fn active_holders(&self, _role: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        async fn is_active_employee(&self, id: &str) -> Result<bool, String> {
            Ok(self.0.contains(&id))
        }
    }

    struct BrokenRoster;

    #[async_trait]
    impl RosterLookup for BrokenRoster {
        async fn active_holders(&self, _role: &str) -> Result<Vec<String>, String> {
            Err("people-api 503".into())
        }
        async fn is_active_employee(&self, _id: &str) -> Result<bool, String> {
            Err("people-api 503".into())
        }
    }

    #[tokio::test]
    async fn machine_shaped_ids_are_refused_before_the_roster_is_asked() {
        let roster = Roster(vec!["emp-david"]);
        for id in [
            "automation:rule:assign",
            "claude:opus-5",
            "system",
            "system:dispatcher",
            "",
        ] {
            assert_eq!(
                person_check(Some(&roster), id).await,
                Err(NotAPerson::MachineShaped),
                "{id}"
            );
            // Without a roster, shape is the whole test.
            assert_eq!(person_check(None, id).await, Err(NotAPerson::MachineShaped));
        }
    }

    #[tokio::test]
    async fn the_roster_decides_a_human_shaped_id() {
        let roster = Roster(vec!["emp-david"]);
        assert_eq!(person_check(Some(&roster), "emp-david").await, Ok(()));
        // A session identity is human-shaped and NOT a person: the
        // actor model cannot tell, the roster can.
        assert_eq!(
            person_check(Some(&roster), "claude@algedonic.dev").await,
            Err(NotAPerson::NotOnTheRoster)
        );
        // No roster wired: shape alone, so the login passes.
        assert_eq!(person_check(None, "claude@algedonic.dev").await, Ok(()));
        // The login RESOLVED (design 6fda05ae) is machine-shaped by
        // its own id, so the roster is not needed to refuse it.
        assert_eq!(
            person_check(None, "agent-claude").await,
            Err(NotAPerson::MachineShaped)
        );
    }

    /// FAIL CLOSED (David, 2026-12-07T14:50Z, bf04cfca N6): a roster
    /// that cannot answer cannot vouch for a person, so the id is
    /// refused, and the reason names the unanswered roster and its
    /// error rather than "not a person".
    #[tokio::test]
    async fn a_roster_that_cannot_answer_refuses_the_human_shaped_id() {
        let why = person_check(Some(&BrokenRoster), "emp-david")
            .await
            .expect_err("an unanswered roster refuses");
        let said = why.to_string();
        assert!(said.contains("roster could not answer"), "{said}");
        assert!(said.contains("people-api 503"), "{said}");
        // ...and a machine-shaped id is refused for its shape, first.
        assert_eq!(
            person_check(Some(&BrokenRoster), "automation:x").await,
            Err(NotAPerson::MachineShaped)
        );
    }

    #[test]
    fn a_change_is_only_a_change_to_a_declaration_the_row_already_makes() {
        let stored = json!({ "human_only": "true", "authority_role": "platform-admin" });
        // Deleted (merge-door null), flipped, or respelled: all changes.
        assert!(declaration_changed(
            &stored,
            &json!({ "authority_role": "platform-admin" })
        ));
        assert!(declaration_changed(
            &stored,
            &json!({ "human_only": false })
        ));
        assert!(declaration_changed(&stored, &json!({ "human_only": true })));
        // Sent back as stored: not a change.
        assert!(!declaration_changed(
            &stored,
            &json!({ "human_only": "true", "note": "x" })
        ));
        // A row that says nothing has nothing to protect.
        assert!(!declaration_changed(
            &json!({ "note": "x" }),
            &json!({ "human_only": true })
        ));
    }

    fn field(name: &str, filled_by: boss_core::job::FilledBy) -> boss_core::job::StepField {
        boss_core::job::StepField {
            filled_by,
            ..boss_core::job::StepField::new(name, "string")
        }
    }

    /// The rule (50f012ed): everything a write changes is the person's
    /// record except named context — the two reviewer-context keys and
    /// a field the protocol says the filer supplies.
    #[test]
    fn only_context_is_outside_the_persons_record() {
        use boss_core::job::FilledBy;
        let fields = vec![
            field("verdict", FilledBy::Executor),
            field("brief_md", FilledBy::Filer),
        ];
        let stored = json!({ "human_only": true, "verdict": "promote", "procedure": "p" });

        // Context: the reviewer keys and a filer field, added or cleared.
        for next in [
            json!({ "human_only": true, "verdict": "promote", "procedure": "p",
                    "context_md": "c", "sign_off_context": "s", "brief_md": "b" }),
            json!({ "human_only": true, "verdict": "promote", "procedure": "p" }),
        ] {
            assert!(
                record_keys_changed(&stored, &next, &fields).is_empty(),
                "{next}"
            );
        }
        // A declared executor field changed or deleted, and an
        // undeclared key added: each is the person's record, named.
        assert_eq!(
            record_keys_changed(
                &stored,
                &json!({ "human_only": true, "procedure": "p", "note": "n", "context_md": "c" }),
                &fields
            ),
            vec!["note".to_string(), "verdict".to_string()]
        );
        assert_eq!(
            record_keys_changed(
                &stored,
                &json!({ "human_only": true, "verdict": "pull", "procedure": "p" }),
                &fields
            ),
            vec!["verdict".to_string()]
        );
        // A step with no declared fields: only the context keys are
        // context (the incident review's shape).
        assert_eq!(
            record_keys_changed(&json!({}), &json!({ "brief_md": "b" }), &[]),
            vec!["brief_md".to_string()]
        );
    }

    #[test]
    fn the_write_refusal_names_the_step_the_door_the_keys_and_the_rule() {
        let body = write_refusal_body(
            "step-1",
            "Decide",
            "PATCH /api/jobs/j/steps/step-1/metadata",
            "agent-claude",
            &NotAPerson::MachineShaped,
            &["verdict".to_string()],
        );
        assert_eq!(body["step_id"], "step-1");
        assert_eq!(body["actor_id"], "agent-claude");
        assert_eq!(body["refused_keys"], json!(["verdict"]));
        assert!(body["door"].as_str().unwrap().contains("/metadata"));
        assert!(body["rule"].as_str().unwrap().contains("context_md"));
    }

    #[test]
    fn the_completion_refusal_names_the_step_the_actor_and_the_rule() {
        let body = completion_refusal_body(
            "step-1",
            "Human review of the findings",
            Some("platform-admin"),
            "agent-claude",
            &NotAPerson::MachineShaped,
        );
        assert_eq!(body["step_id"], "step-1");
        assert_eq!(body["actor_id"], "agent-claude");
        assert!(body["rule"].as_str().unwrap().contains("human_only"));
        assert!(body["rule"].as_str().unwrap().contains("complete"));
        assert!(body["why"].as_str().unwrap().contains("machine-shaped"));
    }

    #[test]
    fn the_refusal_names_the_step_the_assignee_and_the_rule() {
        let body = refusal_body(
            "step-1",
            "Kill the old one",
            Some("platform-admin"),
            "claude@algedonic.dev",
            &NotAPerson::NotOnTheRoster,
        );
        assert_eq!(body["step_id"], "step-1");
        assert_eq!(body["step_title"], "Kill the old one");
        assert_eq!(body["assignee_id"], "claude@algedonic.dev");
        assert_eq!(body["authority_role"], "platform-admin");
        assert!(body["rule"].as_str().unwrap().contains("human_only"));
        assert!(body["why"].as_str().unwrap().contains("employee registry"));
    }
}
