//! The passkey half of the tier door: is this packet the platform
//! owner's approval of exactly this record? (backlog fdc9901d, design
//! 308ccde1 Q1, David 2026-11-14.)
//!
//! WHY. Recording an automation row's read tier grants read authority
//! (`recorded_reader` turns it into an Auditor caller), so Q1 made it a
//! passkey act: approved on the website with the platform owner's
//! passkey over a plan naming the row, its old tier and its new tier.
//! Until this module `POST /api/automations/{id}/tier` refused every
//! record, because nothing judged that approval. The revoke half
//! (narrowing, which never widens exposure) runs on the door alone and is
//! unchanged.
//!
//! THE APPROVAL IS A PACKET, judged from the RECORD, never from the
//! request: a `record-an-automation-tier` packet whose `approve` step
//! (presence-assured, a `platform-admin` sign-off required) carries the
//! plan as `automation_id`, `old_tier` and `new_tier`. The owner's
//! passkey stamp binds `step_shape_hash(title, metadata)`, so it signs
//! those three words and nothing else; an edit of any of them after the
//! ceremony leaves a stamp over a shape the step no longer has, and the
//! judge refuses it. The checks are the publish signature's
//! (`crate::publish_passkey::judge_signature`), over the same stamp
//! fields: approve completed with decision `approved`, presence
//! required, the newest stamp per required role presence-assured with
//! its nonce, by an approver, over the step's CURRENT shape and not
//! voided, and no live stamp by anyone else.
//!
//! WHO MAY APPROVE is the one list of employees whose passkey changes
//! platform authority today, `crate::publish_passkey::approvers()` (the
//! publish verb's `approvers`, `emp-david`): read once, never a second
//! copy here that could drift from it (CLAUDE.md §9a).
//!
//! SPENT ONCE is NOT judged here: it is a row of
//! `automation_tier_approvals` keyed by the packet's id, inserted in the
//! record's own transaction (`PgAgents::record_automation_tier`), so a
//! second record naming the same approval conflicts on the key and
//! writes nothing — including after a revoke has put the row back where
//! the plan's `old_tier` says it was.

use boss_core::job::{Assurance, SignOffStamp, step_shape_hash};
use serde_json::Value;

use super::automations::RecordedTier;

/// The kind of the packet that carries a record's approval
/// (`infra/platform/workflows/record-an-automation-tier.toml`).
pub const TIER_APPROVAL_KIND: &str = "record-an-automation-tier";

/// The slug of the step the owner's passkey signs.
pub const APPROVE_STEP: &str = "approve";

/// How a plan spells "no tier": the template renders the word, never a
/// JSON null, so the signed text says it.
pub const NO_TIER: &str = "none";

/// An approval packet as the record holds it, read in the record's own
/// transaction.
#[derive(Debug, Clone)]
pub struct TierApproval {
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

/// The plan word for a tier: its name, or [`NO_TIER`].
pub fn plan_word(tier: Option<RecordedTier>) -> &'static str {
    tier.map_or(NO_TIER, RecordedTier::as_str)
}

/// Judge `approval` as the platform owner's passkey approval of
/// recording `new` on row `id`, which holds `old` under the record's row
/// lock. `Ok` names who approved (each approver whose stamp counted, in
/// order); `Err` says, in one sentence, why it is not that approval.
pub fn judge(
    approval: &TierApproval,
    id: &str,
    old: Option<RecordedTier>,
    new: RecordedTier,
    approvers: &[String],
) -> Result<String, String> {
    let id8: String = approval.id.to_string().chars().take(8).collect();
    if approval.kind != TIER_APPROVAL_KIND {
        return Err(format!(
            "packet {id8} is a {}, not a {TIER_APPROVAL_KIND}",
            approval.kind
        ));
    }
    // A cancelled packet withdrew its approval, whatever its steps say.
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
    let word = |key: &str| a.metadata.get(key).and_then(Value::as_str);
    if word("decision") != Some("approved") {
        return Err(format!(
            "its {APPROVE_STEP} step records decision {}, not \"approved\"",
            word("decision").unwrap_or("none")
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
    // The plan: the three words the passkey signed, against the request
    // and the row as it stands under the lock.
    let (old_word, new_word) = (plan_word(old), new.as_str());
    if word("automation_id") != Some(id)
        || word("old_tier") != Some(old_word)
        || word("new_tier") != Some(new_word)
    {
        return Err(format!(
            "its {APPROVE_STEP} step approves {} from {} to {}, and this record is {id} from \
             {old_word} to {new_word}",
            word("automation_id").unwrap_or("no row"),
            word("old_tier").unwrap_or("no tier"),
            word("new_tier").unwrap_or("no tier"),
        ));
    }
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
    Ok(by.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ROW: &str = "automation:movement-observer";

    fn approvers() -> Vec<String> {
        vec!["emp-david".to_string()]
    }

    fn metadata() -> Value {
        json!({
            "automation_id": ROW,
            "old_tier": "none",
            "new_tier": "auditor",
            "why": "qualify the observer",
            "decision": "approved",
        })
    }

    fn stamp(by: &str, assurance: &str, shape: &str) -> Value {
        json!({
            "authority_id": by,
            "role": "platform-admin",
            "stamped_at": "2026-11-28T12:00:00Z",
            "shape_hash": shape,
            "assurance": assurance,
            "presence_nonce": "n-1",
        })
    }

    /// An approval exactly as the owner's ceremony leaves it.
    fn signed() -> TierApproval {
        let title = "Approve recording auditor on automation:movement-observer";
        let shape = step_shape_hash(title, &metadata());
        TierApproval {
            id: uuid::Uuid::nil(),
            kind: TIER_APPROVAL_KIND.into(),
            status: "closed".into(),
            approve: Some(ApproveStep {
                title: title.into(),
                status: "completed".into(),
                assurance_required: Some("presence".into()),
                sign_offs_required: vec!["platform-admin".into()],
                sign_offs: json!([stamp("emp-david", "presence", &shape)]),
                metadata: metadata(),
            }),
        }
    }

    fn judged(a: &TierApproval) -> Result<String, String> {
        judge(a, ROW, None, RecordedTier::Auditor, &approvers())
    }

    #[test]
    fn the_owners_presence_stamp_over_this_plan_is_the_approval() {
        assert_eq!(judged(&signed()), Ok("emp-david".to_string()));
    }

    /// The plan is the request: another row, a row already holding a
    /// tier, or a plan whose old tier is not the row's, are not this
    /// record's approval.
    #[test]
    fn an_approval_of_another_plan_is_refused() {
        let a = signed();
        let other = judge(
            &a,
            "automation:gate-runner",
            None,
            RecordedTier::Auditor,
            &approvers(),
        );
        assert!(other.unwrap_err().contains("automation:gate-runner"));
        let held = judge(
            &a,
            ROW,
            Some(RecordedTier::Auditor),
            RecordedTier::Auditor,
            &approvers(),
        );
        assert!(held.unwrap_err().contains("from auditor to auditor"));
    }

    /// Each way a packet can fail to be the owner's passkey over the
    /// step as it stands is refused, naming the check.
    #[test]
    fn every_unsigned_or_altered_approval_is_refused() {
        type Edit = fn(&mut TierApproval);
        let cases: Vec<(&str, Edit)> = vec![
            ("not a record-an-automation-tier", |a| {
                a.kind = "approval".into()
            }),
            ("is cancelled", |a| a.status = "cancelled".into()),
            ("has no approve step", |a| a.approve = None),
            ("not completed", |a| {
                a.approve.as_mut().unwrap().status = "active".into()
            }),
            ("not \"approved\"", |a| {
                a.approve.as_mut().unwrap().metadata["decision"] = json!("rejected")
            }),
            ("not presence, so", |a| {
                a.approve.as_mut().unwrap().assurance_required = None
            }),
            ("requires no sign-off", |a| {
                a.approve.as_mut().unwrap().sign_offs_required.clear()
            }),
            // The plan edited after the ceremony: the stamp signs the old shape.
            ("not what was signed", |a| {
                a.approve.as_mut().unwrap().metadata["why"] = json!("edited after signing")
            }),
            ("no platform-admin sign-off", |a| {
                a.approve.as_mut().unwrap().sign_offs = json!([])
            }),
            ("so no passkey signed it", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["assurance"] = json!("session");
            }),
            ("so no passkey signed it", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["presence_nonce"] = json!("");
            }),
            ("who is not among the approvers", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["authority_id"] = json!("agent-claude-b");
            }),
            ("was voided at", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["voided_at"] = json!("2026-11-28T12:05:00Z");
            }),
            ("do not read as stamps", |a| {
                a.approve.as_mut().unwrap().sign_offs = json!([{"role": "platform-admin"}])
            }),
        ];
        for (want, edit) in cases {
            let mut a = signed();
            edit(&mut a);
            let why = judged(&a).expect_err(want);
            assert!(why.contains(want), "{want}: {why}");
        }
    }

    /// A second live stamp by someone who is not an approver refuses the
    /// whole approval, even beside the owner's.
    #[test]
    fn a_strangers_live_stamp_beside_the_owners_refuses_it() {
        let mut a = signed();
        let step = a.approve.as_mut().unwrap();
        let shape = step_shape_hash(&step.title, &step.metadata);
        let mut stranger = stamp("agent-claude-b", "presence", &shape);
        stranger["role"] = json!("reviewer");
        step.sign_offs.as_array_mut().unwrap().insert(0, stranger);
        let why = judged(&a).unwrap_err();
        assert!(why.contains("agent-claude-b"), "{why}");
    }
}
