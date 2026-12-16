//! Is this packet the platform owner's passkey approval of exactly this
//! plan? One judgement for every jobs-API write whose authority is a
//! passkey on a packet, read from the RECORD in the write's own
//! transaction (backlog 7bfa8db1, 2026-12-09).
//!
//! WHY ONE. The tier door's judge (`crate::agents::tier_approval`, backlog
//! fdc9901d, design 308ccde1 Q1) was the only such judgement, and an
//! observer grant (design 38d4db5b Q2) needs the same one over the
//! ops-request its owner approves and that request's words. Two copies of the stamp checks would be a
//! fact living twice (CLAUDE.md §9a), and the copy a reviewer did not read
//! is the one that drifts. So the checks live here, and each door names
//! only what is its own: the packet kind and the plan words its request
//! must equal.
//!
//! THE CHECKS are the publish signature's
//! (`crate::publish_passkey::judge_signature`), over the same stamp fields:
//! the packet is of the door's kind and not cancelled; its `approve` step is
//! completed with decision `approved`, declares presence and requires a
//! sign-off; the plan on that step is the request; the newest stamp per
//! required role is a presence stamp with its nonce, by an approver, over
//! the step's CURRENT shape (`step_shape_hash(title, metadata)`, so a plan
//! edited after the ceremony is refused) and not voided; and no live stamp
//! is anyone else's.
//!
//! WHO MAY APPROVE is the caller's `approvers`, in practice
//! `crate::publish_passkey::approvers()`, the one list of employees whose
//! passkey changes platform authority today. SPENT ONCE is not judged
//! here: it is a row keyed by the packet's id, inserted in the write's own
//! transaction, so a second write naming the same approval writes nothing.

use boss_core::job::{Assurance, SignOffStamp, step_shape_hash};
use serde_json::Value;

/// The slug of the step the owner's passkey signs, on every approval kind.
pub const APPROVE_STEP: &str = "approve";

/// An approval packet as the record holds it, read in the write's own
/// transaction.
#[derive(Debug, Clone)]
pub struct Approval {
    /// The packet's id, as the request named it.
    pub id: uuid::Uuid,
    /// The packet's kind and status.
    pub kind: String,
    pub status: String,
    /// Its `approve` step; `None` when the packet has none.
    pub approve: Option<ApproveStep>,
}

/// The `approve` step's columns the judge reads.
#[derive(Debug, Clone)]
pub struct ApproveStep {
    pub title: String,
    pub status: String,
    pub assurance_required: Option<String>,
    pub sign_offs_required: Vec<String>,
    /// The stamps as stored. Read as JSON, not as [`SignOffStamp`], so a
    /// stamp that does not parse refuses the approval rather than the
    /// read (fail closed, never skipped).
    pub sign_offs: Value,
    pub metadata: Value,
}

impl Approval {
    /// The approval a packet's rows make, for a store that holds them
    /// itself and for a reader that only needs the words. [`read_in`] is
    /// the reader under a Postgres write's locks.
    pub fn of(packet: &boss_core::job::Job, steps: &[boss_core::job::Step]) -> Self {
        fn word(v: impl serde::Serialize) -> Option<String> {
            serde_json::to_value(v).ok()?.as_str().map(str::to_string)
        }
        let approve = steps
            .iter()
            .filter(|s| s.spec_slug.as_deref() == Some(APPROVE_STEP))
            .min_by_key(|s| s.sort_order)
            .map(|s| ApproveStep {
                title: s.title.clone(),
                status: word(s.status).unwrap_or_default(),
                assurance_required: s.assurance_required.and_then(word),
                sign_offs_required: s.sign_offs_required.clone(),
                sign_offs: serde_json::to_value(&s.sign_offs).unwrap_or_default(),
                metadata: s.metadata.clone(),
            });
        Self {
            id: *packet.id.inner().as_uuid(),
            kind: packet.kind.clone(),
            status: word(packet.status).unwrap_or_default(),
            approve,
        }
    }
}

/// Read approval packet `id` in the write's own transaction: its kind and
/// status with the job row held `FOR SHARE`, then its `approve` step held
/// `FOR UPDATE`, both to the commit, so what is judged is what is written.
/// An edit or void of the step waits on the write, and so does a
/// cancellation of the packet: the job update transaction
/// (`update_job_expecting_at`) locks the job row `FOR UPDATE` before it
/// writes the status, so a cancellation pending at this read is waited
/// for and then SEEN (a locking read in READ COMMITTED returns the newest
/// row version), and one issued after it waits for this commit. Without
/// the job lock the status was read before a pending cancellation
/// committed while the step lock waited on that same cancellation, and
/// the write landed on a withdrawn approval (review 78c70f85 F1). Job row
/// before step row: the order the job update, the step write and
/// `signer_job_in` take, so this waits but never deadlocks against them.
/// `None` when no packet has that id. One reader for every door this
/// module judges for (moved out of the tier record,
/// `PgAgents::record_automation_tier`, when the observer grant writer
/// became its second caller, backlog 7bfa8db1).
#[cfg(feature = "postgres")]
pub async fn read_in(
    conn: &mut sqlx::PgConnection,
    id: uuid::Uuid,
) -> Result<Option<Approval>, sqlx::Error> {
    let job: Option<(String, String)> =
        sqlx::query_as("SELECT kind, status FROM jobs WHERE id = $1 FOR SHARE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((kind, status)) = job else {
        return Ok(None);
    };
    type StepRow = (String, String, Option<String>, Value, Value, Value);
    let step: Option<StepRow> = sqlx::query_as(
        "SELECT title, status, assurance_required, sign_offs_required, sign_offs, metadata \
         FROM steps WHERE job_id = $1 AND spec_slug = $2 ORDER BY sort_order LIMIT 1 \
         FOR UPDATE",
    )
    .bind(id)
    .bind(APPROVE_STEP)
    .fetch_optional(&mut *conn)
    .await?;
    let approve = step.map(
        |(title, status, assurance_required, required, sign_offs, metadata)| ApproveStep {
            title,
            status,
            assurance_required,
            sign_offs_required: required
                .as_array()
                .map(|r| {
                    r.iter()
                        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            sign_offs,
            metadata,
        },
    );
    Ok(Some(Approval {
        id,
        kind,
        status,
        approve,
    }))
}

/// Judge `approval` as the owner's passkey approval, on a `kind` packet,
/// of the plan `plan` accepts: `plan` reads the approve step's metadata
/// (the words the passkey signed) and answers `Err` with one sentence
/// when they are not the request's. `Ok` names who approved: each
/// approver whose stamp counted, in role order, once each. `Err` says, in
/// one sentence, why it is not that approval.
pub fn judge(
    approval: &Approval,
    kind: &str,
    plan: impl FnOnce(&Value) -> Result<(), String>,
    approvers: &[String],
) -> Result<Vec<String>, String> {
    let id8: String = approval.id.to_string().chars().take(8).collect();
    if approval.kind != kind {
        return Err(format!("packet {id8} is a {}, not a {kind}", approval.kind));
    }
    // A cancelled packet withdrew its approval, whatever its steps say
    // (`read_in` holds the job row, so this status is current to the write).
    if approval.status == "cancelled" {
        return Err(format!("packet {id8} is cancelled"));
    }
    let Some(a) = approval.approve.as_ref() else {
        return Err(format!("packet {id8} has no {APPROVE_STEP} step"));
    };
    if a.status != "completed" {
        return Err(format!(
            "its {APPROVE_STEP} step is {}, not completed",
            a.status
        ));
    }
    let decision = a.metadata.get("decision").and_then(Value::as_str);
    if decision != Some("approved") {
        return Err(format!(
            "its {APPROVE_STEP} step records decision {}, not \"approved\"",
            decision.unwrap_or("none")
        ));
    }
    if a.assurance_required.as_deref() != Some("presence") {
        return Err(format!(
            "its {APPROVE_STEP} step declares assurance {}, not presence, so completing it \
             proves no passkey",
            a.assurance_required.as_deref().unwrap_or("none")
        ));
    }
    if a.sign_offs_required.is_empty() {
        return Err(format!(
            "its {APPROVE_STEP} step requires no sign-off, so nothing on it records who approved"
        ));
    }
    // The plan: the words the passkey signed, against the request and
    // whatever the write holds under its lock.
    plan(&a.metadata)?;
    let stamps: Vec<SignOffStamp> = serde_json::from_value(a.sign_offs.clone())
        .map_err(|e| format!("its {APPROVE_STEP} step's sign-offs do not read as stamps: {e}"))?;
    let approver = |who: &str| approvers.iter().any(|x| x == who);
    let strangers: Vec<&str> = stamps
        .iter()
        .filter(|s| s.voided_at.is_none() && !approver(&s.authority_id))
        .map(|s| s.authority_id.as_str())
        .collect();
    if !strangers.is_empty() {
        return Err(format!(
            "its {APPROVE_STEP} step carries a live sign-off by {}, who is not among the \
             approvers ({})",
            strangers.join(", "),
            approvers.join(", ")
        ));
    }
    let shape = step_shape_hash(&a.title, &a.metadata);
    let mut by = Vec::new();
    for role in &a.sign_offs_required {
        let Some(last) = stamps.iter().rfind(|s| &s.role == role) else {
            return Err(format!(
                "no {role} sign-off is stamped on its {APPROVE_STEP} step"
            ));
        };
        let nonce = last
            .presence_nonce
            .as_deref()
            .is_some_and(|n| !n.is_empty());
        if last.assurance != Assurance::Presence || !nonce {
            return Err(format!(
                "the newest {role} sign-off is not a presence stamp with its nonce, so no passkey signed it"
            ));
        }
        if !approver(&last.authority_id) {
            return Err(format!(
                "the newest {role} sign-off is by {}, who is not among the approvers ({})",
                last.authority_id,
                approvers.join(", ")
            ));
        }
        if last.shape_hash != shape {
            return Err(format!(
                "the newest {role} sign-off is bound to shape {}, and the {APPROVE_STEP} step now \
                 hashes to {shape}: what is on the step is not what was signed",
                last.shape_hash
            ));
        }
        if let Some(at) = last.voided_at {
            return Err(format!("the newest {role} sign-off was voided at {at}"));
        }
        if !by.contains(&last.authority_id) {
            by.push(last.authority_id.clone());
        }
    }
    Ok(by)
}
