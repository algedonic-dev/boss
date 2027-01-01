//! Is this packet the platform owner's approval of publishing exactly this
//! factory seat draft? (design 1bd241ef Q1, backlog 37e71bb1.)
//!
//! The first revision and any change of executor binding take effect only
//! with the owner's separate recorded approval. The jobs API verifies one
//! identity at a write: a presence stamp on a packet. `x-boss-user` is
//! asserted by any machine-token holder, so the publisher cannot supply it.
//!
//! The approval is an `ops-request`, as a held route's and an observer
//! grant's are (`crate::station_route_release`; review 79a46f97 F1 refused a
//! dedicated kind). Its `approve` step requests [`PUBLISH_VERB`] with two
//! arguments, in order: the revision number as decimal text and the SHA-256
//! of the draft. A draft never changes, and revision N publishes only over
//! N-1, so those two words fix both the document and what it replaces.
//!
//! It needs no spend record: a revision number is published once, and the
//! arguments name no other revision.

use serde_json::{Value, json};

use crate::passkey_approval::{APPROVE_STEP, Approval};

pub const APPROVAL_KIND: &str = "ops-request";

/// The ops verb the owner's approval requests on its `approve` step.
pub const PUBLISH_VERB: &str = "publish-factory-seats";

/// `Ok` names each approver whose stamp counted. `Err` says in one sentence
/// why the packet is not this publication's approval.
pub fn judge(
    approval: &Approval,
    revision: u64,
    digest: &str,
    approvers: &[String],
) -> Result<Vec<String>, String> {
    let want = json!([revision.to_string(), digest]);
    let plan = |signed: &Value| {
        let verb = signed["verb"].as_str().unwrap_or("none");
        if verb != PUBLISH_VERB {
            return Err(format!(
                "its {APPROVE_STEP} step requests verb {verb}, not {PUBLISH_VERB}"
            ));
        }
        if signed["args"] != want {
            return Err(format!(
                "its {APPROVE_STEP} step does not name this publication's args {want}"
            ));
        }
        Ok(())
    };
    crate::passkey_approval::judge(approval, APPROVAL_KIND, plan, approvers)
}
