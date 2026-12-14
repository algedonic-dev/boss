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
//! judge refuses it. The checks are `crate::passkey_approval::judge`,
//! shared with the observer grant's approval since 2026-12-09 (backlog
//! 7bfa8db1) so the stamp rules live once: approve completed with
//! decision `approved`, presence required, the newest stamp per required
//! role presence-assured with its nonce, by an approver, over the step's
//! CURRENT shape and not voided, and no live stamp by anyone else. What
//! is this door's own is the kind and the three plan words.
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

use serde_json::Value;

use super::automations::RecordedTier;
pub use crate::passkey_approval::{APPROVE_STEP, Approval as TierApproval, ApproveStep};

/// The kind of the packet that carries a record's approval
/// (`infra/platform/workflows/record-an-automation-tier.toml`).
pub const TIER_APPROVAL_KIND: &str = "record-an-automation-tier";

/// How a plan spells "no tier": the template renders the word, never a
/// JSON null, so the signed text says it.
pub const NO_TIER: &str = "none";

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
    // The plan: the three words the passkey signed, against the request
    // and the row as it stands under the lock.
    let (old_word, new_word) = (plan_word(old), new.as_str());
    let plan = |signed: &Value| {
        let word = |key: &str| signed.get(key).and_then(Value::as_str);
        if word("automation_id") == Some(id)
            && word("old_tier") == Some(old_word)
            && word("new_tier") == Some(new_word)
        {
            return Ok(());
        }
        Err(format!(
            "its {APPROVE_STEP} step approves {} from {} to {}, and this record is {id} from \
             {old_word} to {new_word}",
            word("automation_id").unwrap_or("no row"),
            word("old_tier").unwrap_or("no tier"),
            word("new_tier").unwrap_or("no tier"),
        ))
    };
    crate::passkey_approval::judge(approval, TIER_APPROVAL_KIND, plan, approvers)
        .map(|by| by.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::step_shape_hash;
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
