//! The passkey half of the observer grant door: is this packet the
//! platform owner's approval of granting exactly this adapter's observer?
//! (design 38d4db5b Q2, answered as proposed by David 2026-12-08 14:47Z;
//! backlog 7bfa8db1.)
//!
//! WHY. The grant door (`super::http`) was unmounted because the grantor it
//! judged was `x-boss-user`, a name any holder of the shared machine token
//! asserts (review 29f9265c F1, 2026-12-09). Q2 bound the first grants to a
//! request David approves with his passkey. A passkey stamp is the one
//! identity the record VERIFIES at a jobs-API write — taken in a WebAuthn
//! ceremony over the step's shape, stored on the step, judged afterwards
//! from the row — so the approval is the verified grantor: the approvers
//! this judgement names are who the writer passes to `judge_grant` as the
//! grantor, and the caller's own claim chooses nothing (the tier door's
//! rule, `crate::agents::tier_approval`: "the authority is the passkey on
//! the packet, never the caller").
//!
//! THE APPROVAL IS AN OPS-REQUEST, as Q2 decided: "an ops-request David
//! approves with his passkey". The first build of this judge (car f4709e23
//! at 8e748477) bound it to a dedicated `grant-a-lifecycle-observer` kind,
//! reasoning that the host runner judges an ops-request's approval in shell
//! and the jobs API never reads it. Review 79a46f97 F1 refused that: no
//! decision authorizes another protocol. And the premise was a reading of
//! where the runner looks, not of where the approval lives: the STAMP is on
//! the ops-request's `approve` step in the record, beside the request it
//! signs, so the jobs API judges it from the row exactly as the runner
//! does. That step (`infra/platform/workflows/ops-request.toml`) is a
//! `sign-off` with `assurance_required = "presence"` and a required
//! `platform-admin` sign-off; the request on it (`verb`, `host`, `args`,
//! the rendered `plan`) is written only by the host runner's credential
//! (`runner:ops`) and the `decision` only by the signer's session, and all
//! of it is inside the shape the passkey signs. The pin between that row
//! and this judge is boss-jobs'
//! `tests/an_observer_grant_rides_the_ops_request_its_owner_approves.rs`.
//!
//! THE REQUEST is the verb [`GRANT_VERB`] and two arguments, in order: the
//! registered harness adapter, and the actor the grant names, which must be
//! that adapter's own credential actor (`automation:observer:<adapter>`,
//! [`crate::observer_credential::actor_of`]) — so the owner reads the actor
//! he is granting rather than deriving it, and a request naming any other
//! actor, or more or fewer arguments, approves nothing. `host` and the
//! rendered `plan` ride in the signed shape and are not compared: the plan
//! is what the owner reads, and the arguments are what it was rendered
//! from.
//!
//! THE VERB IS IN THE ALLOWLIST (`infra/ops/verbs/grant-lifecycle-observer.json`,
//! since 2026-12-10, with the door's mount). Its plan verb renders what the
//! owner signs, and the command the runner runs once he has is the grant
//! door's own call, handed `OPS_REQUEST_ID`, the approval this judge reads.
//! Its params are the two arguments above plus the `plan_sha256` the
//! runner appends, and its approvers the list the door passes here: both
//! pinned to [`GRANT_VERB`] and this judge by boss-jobs'
//! `tests/an_observer_grant_rides_the_ops_request_its_owner_approves.rs`.
//!
//! WHAT IS NOT HERE, and is the writer's (`super::postgres::
//! PgObserverGrantWriter::grant`, since 2026-12-10): spending the approval
//! once (`root_lifecycle_observer_grant_approvals`, keyed by the packet's
//! id, in the grant's own transaction, the `automation_tier_approvals`
//! shape), reading the packet under lock in that transaction, and refusing
//! an approver who is a registered executor of the adapter (`judge_grant`,
//! with the approvers as grantor). Every grant needs an approval, not only
//! the first: no other platform-admin identity is verified at the jobs API
//! yet, and refusing is the side to fail on until one is.

use boss_core::actor::ActorId;
use serde_json::Value;

use crate::passkey_approval::{APPROVE_STEP, Approval};

/// The protocol Q2 decided a grant's approval rides: an `ops-request` the
/// owner approves with his passkey (`infra/platform/workflows/ops-request.toml`).
pub const APPROVAL_KIND: &str = "ops-request";

/// The ops verb a grant's request names on its `approve` step.
pub const GRANT_VERB: &str = "grant-lifecycle-observer";

/// Judge `approval` as the owner's passkey approval of granting
/// `adapter`'s observer. `Ok` names the verified grantors — each approver
/// whose stamp counted — for the writer to judge with `judge_grant`; `Err`
/// says, in one sentence, why it is not that approval.
pub fn judge(
    approval: &Approval,
    adapter: &str,
    approvers: &[String],
) -> Result<Vec<ActorId>, String> {
    let observer = crate::observer_credential::actor_of(adapter).to_string();
    let want = Value::from(vec![adapter, observer.as_str()]);
    let plan = |signed: &Value| {
        let verb = signed.get("verb").and_then(Value::as_str);
        if verb != Some(GRANT_VERB) {
            return Err(format!(
                "its {APPROVE_STEP} step requests verb {}, not {GRANT_VERB}",
                verb.unwrap_or("none")
            ));
        }
        match signed.get("args") {
            Some(args @ Value::Array(_)) if *args == want => Ok(()),
            Some(args @ Value::Array(_)) => Err(format!(
                "its {APPROVE_STEP} step grants args {args}, and this grant is {want}: \
                 {observer} to observe {adapter}"
            )),
            _ => Err(format!(
                "its {APPROVE_STEP} step carries no args list, and this grant is {want}"
            )),
        }
    };
    let by = crate::passkey_approval::judge(approval, APPROVAL_KIND, plan, approvers)?;
    Ok(by
        .iter()
        .map(|who| {
            who.parse::<ActorId>()
                .unwrap_or_else(|never| match never {})
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passkey_approval::ApproveStep;
    use boss_core::job::step_shape_hash;
    use serde_json::json;

    const ADAPTER: &str = "factory-loop";
    const OBSERVER: &str = "automation:observer:factory-loop";

    fn approvers() -> Vec<String> {
        vec!["emp-david".to_string()]
    }

    /// The approve step of a grant's ops-request as the runner's one
    /// render patch and the signer's decision leave it: the request (verb,
    /// host, args) and the plan bytes, all inside the shape the passkey
    /// signs.
    fn metadata() -> Value {
        json!({
            "plan": "grant automation:observer:factory-loop to observe factory-loop\n",
            "verb": GRANT_VERB,
            "host": "forge",
            "args": [ADAPTER, OBSERVER],
            "rendered_plan_sha256": "0".repeat(64),
            "decision": "approved",
        })
    }

    fn stamp(by: &str, shape: &str) -> Value {
        json!({
            "authority_id": by,
            "role": "platform-admin",
            "stamped_at": "2026-12-09T12:00:00Z",
            "shape_hash": shape,
            "assurance": "presence",
            "presence_nonce": "n-1",
        })
    }

    /// An approval exactly as the owner's ceremony leaves it, over `m`.
    fn signed_over(m: Value) -> Approval {
        let title = "Approve the plan: grant-lifecycle-observer on forge";
        let shape = step_shape_hash(title, &m);
        Approval {
            id: uuid::Uuid::nil(),
            kind: "ops-request".into(),
            status: "closed".into(),
            approve: Some(ApproveStep {
                title: title.into(),
                status: "completed".into(),
                assurance_required: Some("presence".into()),
                sign_offs_required: vec!["platform-admin".into()],
                sign_offs: json!([stamp("emp-david", &shape)]),
                metadata: m,
            }),
        }
    }

    fn signed() -> Approval {
        signed_over(metadata())
    }

    #[test]
    fn the_owners_presence_stamp_on_the_grant_request_names_the_grantor() {
        let by = judge(&signed(), ADAPTER, &approvers()).unwrap();
        assert_eq!(by, vec!["emp-david".parse::<ActorId>().unwrap()]);
    }

    /// The plan is the request: another adapter is not this grant, and a
    /// request whose observer is not the adapter's own credential actor,
    /// or that names more or less than the two, approves nothing, even
    /// signed.
    #[test]
    fn an_approval_of_another_plan_is_refused() {
        let other = judge(&signed(), "app-conversation", &approvers()).unwrap_err();
        assert!(other.contains("app-conversation"), "{other}");
        assert!(other.contains("factory-loop"), "{other}");
        let args = |args: Value| {
            let mut m = metadata();
            m["args"] = args;
            judge(&signed_over(m), ADAPTER, &approvers()).unwrap_err()
        };
        let foreign = args(json!([ADAPTER, "agent-claude-b"]));
        assert!(foreign.contains("agent-claude-b"), "{foreign}");
        assert!(foreign.contains(OBSERVER), "{foreign}");
        let unnamed = args(json!([ADAPTER]));
        assert!(unnamed.contains(OBSERVER), "{unnamed}");
        let more = args(json!([ADAPTER, OBSERVER, "app-conversation"]));
        assert!(more.contains("app-conversation"), "{more}");
        let not_a_list = args(json!(format!("{ADAPTER} {OBSERVER}")));
        assert!(not_a_list.contains("args"), "{not_a_list}");
    }

    /// An ops-request David approved for any other verb approves no
    /// grant, whatever its arguments.
    #[test]
    fn a_request_for_another_verb_is_refused() {
        let mut m = metadata();
        m["verb"] = json!("github-create-repository");
        let why = judge(&signed_over(m), ADAPTER, &approvers()).unwrap_err();
        assert!(why.contains("github-create-repository"), "{why}");
        assert!(why.contains(GRANT_VERB), "{why}");
    }

    /// F1 of review 79a46f97: Q2 decided the protocol, an ops-request,
    /// and no decision authorizes another. A packet of a dedicated grant
    /// kind, or the tier door's, signed by the same owner over the same
    /// words, is not the approval.
    #[test]
    fn only_the_decided_ops_request_carries_the_approval() {
        for kind in [
            "grant-a-lifecycle-observer",
            crate::agents::tier_approval::TIER_APPROVAL_KIND,
        ] {
            let mut a = signed();
            a.kind = kind.into();
            let why = judge(&a, ADAPTER, &approvers()).unwrap_err();
            assert!(
                why.contains(kind) && why.contains("ops-request"),
                "{kind}: {why}"
            );
        }
        assert_eq!(APPROVAL_KIND, "ops-request");
    }

    /// The stamp rules are the shared judgement's (its whole matrix runs
    /// in the tier door's tests); these are the ones a grant leans on.
    #[test]
    fn an_unsigned_or_altered_approval_is_refused() {
        type Edit = fn(&mut Approval);
        let cases: Vec<(&str, Edit)> = vec![
            ("not what was signed", |a| {
                a.approve.as_mut().unwrap().metadata["plan"] = json!("edited after signing")
            }),
            ("not among the approvers", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["authority_id"] = json!("agent-claude-b");
            }),
            ("so no passkey signed it", |a| {
                let s = &mut a.approve.as_mut().unwrap().sign_offs[0];
                s["assurance"] = json!("session");
            }),
            ("not completed", |a| {
                a.approve.as_mut().unwrap().status = "ready".into()
            }),
            ("is cancelled", |a| a.status = "cancelled".into()),
        ];
        for (want, edit) in cases {
            let mut a = signed();
            edit(&mut a);
            let why = judge(&a, ADAPTER, &approvers()).expect_err(want);
            assert!(why.contains(want), "{want}: {why}");
        }
    }
}
