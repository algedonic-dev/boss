//! The passkey half of releasing a held parent routing publication: is
//! this packet the platform owner's approval of making exactly this
//! draft live? (design ac03ddee D9(d), item aae79d4d, 2026-12-13.)
//!
//! WHY. A route set naming a trust-boundary destination (a station row
//! marked credentials, policy or money) is published HELD
//! (`PgStations::hold_routing_publication`), and the ordinary door
//! refuses to make it live: "a change that routes work across a trust
//! boundary is held for David" (D9(d)). Until this module nothing could
//! release one, so a held route could never go live (evidence
//! 20261207T021852Z on aae79d4d: "the held receipt exists; there is no
//! release verb").
//!
//! THE AUTHORITY IS THE PASSKEY ON THE PACKET, NEVER THE CALLER. The
//! caller of the release door is whoever holds a jobs-API credential;
//! the identity in `x-boss-user` is asserted by any machine-token holder,
//! so it cannot be David's release. A presence stamp on an approval
//! packet is the one identity the record verifies at a jobs-API write
//! (see `crate::passkey_approval`), so the release rides that judgement
//! with the approvers of `crate::publish_passkey::approvers()`, the one
//! list of employees whose passkey changes platform authority today.
//!
//! THE APPROVAL IS AN OPS-REQUEST, the protocol by which David approves a
//! platform act with his passkey, as the observer grant's is (design
//! 38d4db5b Q2; review 79a46f97 F1: no decision authorizes a dedicated
//! approval kind). Its `approve` step requests verb [`RELEASE_VERB`] with
//! exactly three arguments, in order: the parent station id, the draft
//! version as decimal text, and the draft's immutable event id. The draft
//! event pins the declaration byte for byte (its id derives from parent
//! and version, and a version is staged once), so the owner signs the
//! rules he read and no other set can ride his approval.
//!
//! THE SCOPE IS THE HOLD'S. The draft has one held receipt (its id
//! derives from the draft event) and it records the protected
//! destinations, with their marks, the set was held for. The release
//! credits exactly that map: a destination re-marked or unmarked since
//! the hold is another scope, refused as stale, and a changed scope is a
//! new draft version, held and approved afresh (review fd47f1be F1).
//!
//! NOT SPENT, BY CONSTRUCTION. A release writes the one publication
//! receipt its draft event derives (`routing_publication_id`), so a
//! second release naming the same approval, or another approval of the
//! same draft, writes nothing and reads the first receipt. An approval
//! can release no other draft, because its arguments name this one.

use serde_json::Value;

use crate::passkey_approval::{APPROVE_STEP, Approval};

/// The protocol a release's approval rides: an `ops-request` the owner
/// approves with his passkey (`infra/platform/workflows/ops-request.toml`).
pub const APPROVAL_KIND: &str = "ops-request";

/// The ops verb a release's request names on its `approve` step.
pub const RELEASE_VERB: &str = "release-held-parent-routing";

/// What a release came to: live, or refused because the named packet is
/// not the owner's approval of this release (nothing written).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingRelease {
    /// The publication receipt, and who approved the release that wrote it.
    Live {
        event_id: uuid::Uuid,
        released_by: Vec<String>,
    },
    /// One sentence naming why the approval is not this release's.
    NotApproved(String),
}

/// The arguments a release's request must carry, in order.
pub fn release_args(parent: &str, version: i32, draft_event: uuid::Uuid) -> Value {
    Value::from(vec![
        parent.to_string(),
        version.to_string(),
        draft_event.to_string(),
    ])
}

/// Judge `approval` as the owner's passkey approval of releasing the held
/// publication of `parent`'s draft `version` (event `draft_event`). `Ok`
/// names who approved, each approver whose stamp counted; `Err` says, in
/// one sentence, why it is not that approval.
pub fn judge(
    approval: &Approval,
    parent: &str,
    version: i32,
    draft_event: uuid::Uuid,
    approvers: &[String],
) -> Result<Vec<String>, String> {
    let want = release_args(parent, version, draft_event);
    let plan = |signed: &Value| {
        let verb = signed.get("verb").and_then(Value::as_str);
        if verb != Some(RELEASE_VERB) {
            return Err(format!(
                "its {APPROVE_STEP} step requests verb {}, not {RELEASE_VERB}",
                verb.unwrap_or("none")
            ));
        }
        match signed.get("args") {
            Some(args @ Value::Array(_)) if *args == want => Ok(()),
            Some(args @ Value::Array(_)) => Err(format!(
                "its {APPROVE_STEP} step releases args {args}, and this release is {want}: \
                 `{parent}` routing v{version}"
            )),
            _ => Err(format!(
                "its {APPROVE_STEP} step carries no args list, and this release is {want}"
            )),
        }
    };
    crate::passkey_approval::judge(approval, APPROVAL_KIND, plan, approvers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passkey_approval::ApproveStep;
    use boss_core::job::step_shape_hash;
    use serde_json::json;

    const PARENT: &str = "engineering";

    fn draft() -> uuid::Uuid {
        uuid::Uuid::from_u128(7)
    }

    fn approvers() -> Vec<String> {
        vec!["emp-david".to_string()]
    }

    fn metadata() -> Value {
        json!({
            "plan": "release engineering routing v2\n",
            "verb": RELEASE_VERB,
            "host": "forge",
            "args": release_args(PARENT, 2, draft()),
            "rendered_plan_sha256": "0".repeat(64),
            "decision": "approved",
        })
    }

    fn signed_over(m: Value) -> Approval {
        let title = "Approve the plan: release-held-parent-routing on forge";
        let shape = step_shape_hash(title, &m);
        Approval {
            id: uuid::Uuid::nil(),
            kind: APPROVAL_KIND.into(),
            status: "closed".into(),
            approve: Some(ApproveStep {
                title: title.into(),
                status: "completed".into(),
                assurance_required: Some("presence".into()),
                sign_offs_required: vec!["platform-admin".into()],
                sign_offs: json!([{
                    "authority_id": "emp-david",
                    "role": "platform-admin",
                    "stamped_at": "2026-12-13T12:00:00Z",
                    "shape_hash": shape,
                    "assurance": "presence",
                    "presence_nonce": "n-1",
                }]),
                metadata: m,
            }),
        }
    }

    #[test]
    fn the_owners_presence_stamp_on_this_release_names_him() {
        let by = judge(&signed_over(metadata()), PARENT, 2, draft(), &approvers()).unwrap();
        assert_eq!(by, vec!["emp-david".to_string()]);
    }

    /// The arguments are the release: another parent, version or draft is
    /// not this one, and a request for another verb releases nothing.
    #[test]
    fn an_approval_of_another_release_or_verb_is_refused() {
        let signed = signed_over(metadata());
        for (parent, version, event) in [
            ("finance", 2, draft()),
            (PARENT, 3, draft()),
            (PARENT, 2, uuid::Uuid::from_u128(8)),
        ] {
            let why = judge(&signed, parent, version, event, &approvers()).unwrap_err();
            assert!(why.contains("releases args"), "{why}");
        }
        let mut m = metadata();
        m["verb"] = json!("grant-lifecycle-observer");
        let why = judge(&signed_over(m), PARENT, 2, draft(), &approvers()).unwrap_err();
        assert!(why.contains(RELEASE_VERB), "{why}");
        let mut m = metadata();
        m["args"] = json!(format!("{PARENT} 2 {}", draft()));
        let why = judge(&signed_over(m), PARENT, 2, draft(), &approvers()).unwrap_err();
        assert!(why.contains("no args list"), "{why}");
    }

    /// Only the ops-request carries the approval, and the stamp must be an
    /// approver's passkey over the step as it stands.
    #[test]
    fn another_kind_or_an_unsigned_approval_is_refused() {
        let mut a = signed_over(metadata());
        a.kind = "record-an-automation-tier".into();
        assert!(
            judge(&a, PARENT, 2, draft(), &approvers())
                .unwrap_err()
                .contains("ops-request")
        );
        let mut a = signed_over(metadata());
        a.approve.as_mut().unwrap().sign_offs[0]["authority_id"] = json!("agent-claude");
        assert!(
            judge(&a, PARENT, 2, draft(), &approvers())
                .unwrap_err()
                .contains("not among the approvers")
        );
        let mut a = signed_over(metadata());
        a.approve.as_mut().unwrap().sign_offs[0]["assurance"] = json!("session");
        assert!(
            judge(&a, PARENT, 2, draft(), &approvers())
                .unwrap_err()
                .contains("no passkey")
        );
    }
}
