//! The one door a signed privilege change is written through (design
//! 71f1113a D3 and D4, David 2026-11-30; backlog 844aa03d).
//!
//! A `change-a-privilege` packet says who asked for a change, why, and
//! which platform-admin allowed it with a passkey. This module judges
//! that packet; `crate::http` writes what it allows.
//!
//! A PACKET NEVER LAUNDERS AUTHORITY. The write is judged on what the
//! SIGNER holds, exactly as if they had sent it themselves, and the audit
//! row names the signer. The rule that asks for it lends nothing: its own
//! grants are never read.
//!
//! THE TICKET CLAIMS AND PROVES NOTHING. [`Ticket`] names the packet, the
//! step, the signer and the hash of the content they signed, as the caller
//! read them. This service then reads the packet itself, and refuses a
//! ticket that names anything else, so a change that moved between the two
//! reads is not written. It carries no signature on purpose: nothing in it
//! is believed. The passkey-promotion ticket is signed because it vouches
//! for assertions only the gateway saw; here every fact is on the packet.
//!
//! IT IS SPENT BY THE WRITE. The write's `policy_rule_audit` row carries
//! the packet's id, unique in that table, in the write's own transaction.
//! A second ask for the same packet is answered with that row and writes
//! nothing, whatever the rule holds by then.

use axum::http::StatusCode;
use boss_core::job::{Step, StepStatus};
use boss_core::roles::PLATFORM_ADMIN_ROLE;
use boss_policy_client::privilege_change::{APPLY_STEP, Change, KIND, SIGNED_STEP, from_signed};
use serde::Deserialize;
use serde_json::Value;

/// A refusal: its status and the sentence naming what failed.
pub type Refused = (StatusCode, String);

/// What the caller says it is asking for. Unknown keys are refused, so
/// nothing a caller adds is ignored in silence.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    pub packet_id: uuid::Uuid,
    /// The `authorise` step the passkey signed.
    pub step_id: String,
    /// Who signed it.
    pub approver: String,
    /// The hash of the content they signed.
    pub shape_hash: String,
}

/// JUDGE THE PACKET for one ticket: the change it allows, or the first
/// thing that fails, by name. Pure. 403 when nobody allowed this, 409
/// when the packet is not, or is no longer, in the state the ticket says.
pub fn approved(job: &Value, ticket: &Ticket) -> Result<Change, Refused> {
    let packet = ticket.packet_id;
    let conflict = |m: String| (StatusCode::CONFLICT, m);
    let forbidden = |m: String| (StatusCode::FORBIDDEN, m);
    if job["id"].as_str() != Some(packet.to_string().as_str()) {
        return Err(conflict(format!(
            "the jobs API answered another packet than {packet}"
        )));
    }
    let kind = job["kind"].as_str().unwrap_or_default();
    if kind != KIND {
        return Err(conflict(format!(
            "packet {packet} is a `{kind}`, and only a `{KIND}` allows a policy write"
        )));
    }
    let status = job["status"].as_str().unwrap_or("unknown");
    if status != "open" {
        return Err(conflict(format!(
            "packet {packet} is {status}, and only an open packet allows a policy write"
        )));
    }
    let signed = step(job, SIGNED_STEP).map_err(conflict)?;
    if signed.id.to_string() != ticket.step_id {
        return Err(conflict(format!(
            "the ticket names step {}, and packet {packet}'s `{SIGNED_STEP}` is {}",
            ticket.step_id, signed.id
        )));
    }
    if signed.status != StepStatus::Completed {
        return Err(conflict(format!(
            "packet {packet}'s `{SIGNED_STEP}` step is not completed, so nobody has decided yet"
        )));
    }
    let decision = signed.metadata["decision"].as_str().unwrap_or("none");
    if decision != "approved" {
        return Err(conflict(format!(
            "packet {packet}'s decision is `{decision}`, and only `approved` allows a policy write"
        )));
    }
    // A stamp is live only over the content as it stands, so an edit
    // after the signature leaves none. Its age is judged when the step
    // completed, by the clock that dated both: an approval does not lapse
    // while it waits for its write, because the row and the words it was
    // given over are judged again at the write.
    let decided_at = signed.completed_at.ok_or_else(|| {
        conflict(format!(
            "packet {packet}'s `{SIGNED_STEP}` step does not say when it was completed, so its \
             signature cannot be aged"
        ))
    })?;
    let stamp = signed
        .presence_stamp_of(PLATFORM_ADMIN_ROLE, decided_at)
        .map_err(|owed| {
            forbidden(format!(
                "packet {packet} carries no signature that allows a write: {}",
                owed.sentence()
            ))
        })?;
    if stamp.authority_id != ticket.approver || stamp.shape_hash != ticket.shape_hash {
        return Err(conflict(format!(
            "the ticket names a signature by {} that is not the one packet {packet} carries; read \
             the packet again",
            ticket.approver
        )));
    }
    // The sign-off door keeps the filer out where the protocol row says
    // so (`boss_jobs::filer_never_signs`). It is asked again here of every
    // packet, because the row is data and two hands are what this door
    // rests on.
    let filer = job["metadata"]["opened_by"].as_str().unwrap_or("").trim();
    if filer.is_empty() || filer.contains('@') || filer == stamp.authority_id {
        return Err(forbidden(format!(
            "packet {packet} was filed by `{filer}` and signed by {}: nothing shows the signer \
             is someone other than its filer, and nobody allows their own request",
            stamp.authority_id
        )));
    }
    let apply = step(job, APPLY_STEP).map_err(conflict)?;
    if matches!(apply.status, StepStatus::Completed | StepStatus::Skipped) {
        return Err(conflict(format!(
            "packet {packet}'s `{APPLY_STEP}` step is already finished; an approval is spent once"
        )));
    }
    let (change, _) = from_signed(&signed.metadata).map_err(|why| {
        conflict(format!(
            "packet {packet}'s signed step is not one change its own words describe: {why}"
        ))
    })?;
    Ok(change)
}

/// The packet's one step under `slug`. Two are refused: which of them was
/// signed would be a guess.
fn step(job: &Value, slug: &str) -> Result<Step, String> {
    let mut named = job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["spec_slug"] == slug);
    match (named.next(), named.next()) {
        (Some(raw), None) => serde_json::from_value(raw.clone())
            .map_err(|_| format!("the packet's `{slug}` step cannot be read")),
        (None, _) => Err(format!("the packet has no `{slug}` step")),
        (Some(_), Some(_)) => Err(format!("the packet has two `{slug}` steps")),
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use boss_core::job::step_shape_hash;
    use boss_policy_client::privilege_change::{After, Before, Change, Op};
    use boss_policy_client::types::{Action, PolicyRule, Resource, Scope};
    use serde_json::{Value, json};

    pub(crate) const PACKET: &str = "7a1d2c3b-0000-4000-8000-00000000c0de";
    pub(crate) const STEP: &str = "7a1d2c3b-0000-4000-8000-0000000000a1";
    pub(crate) const SIGNER: &str = "emp-founder";

    /// The rule the packet asks for: a role nobody ships gains a read.
    pub(crate) fn rule() -> PolicyRule {
        PolicyRule::new("month-closer", Resource::ledger(), Action::Read, Scope::All)
    }

    pub(crate) fn create(rule: PolicyRule) -> Change {
        Change {
            op: Op::RuleCreate,
            reason: "the month closer closes the month".into(),
            before: Before::Rule {
                rule: None,
                role_holders: vec![],
                role_holder_count: 0,
                every_kind: None,
            },
            after: After::Rule { rule },
        }
    }

    /// `change`, filed, signed by [`SIGNER`] with a passkey and approved,
    /// with its `apply` step waiting: the one state that allows a write.
    pub(crate) fn packet(change: &Change) -> Value {
        let mut metadata = change.metadata().expect("one change");
        metadata["decision"] = json!("approved");
        let mut job = json!({
            "id": PACKET, "kind": "change-a-privilege", "status": "open",
            "metadata": {"opened_by": "agent-filer"},
            "steps": [
                {"id": STEP, "job_id": PACKET, "spec_slug": "authorise", "kind": "sign-off",
                 "title": "Allow this change?", "status": "completed", "metadata": metadata,
                 "completed_at": "2026-12-28T10:00:02Z",
                 "sign_offs": []},
                {"id": "7a1d2c3b-0000-4000-8000-0000000000a2", "job_id": PACKET,
                 "spec_slug": "apply", "kind": "task", "title": "To be written",
                 "status": "ready", "metadata": {}},
            ],
        });
        stamp(&mut job, SIGNER, "platform-admin", "presence");
        job
    }

    /// Replace the signature with one over the step's CURRENT content.
    pub(crate) fn stamp(job: &mut Value, who: &str, role: &str, assurance: &str) {
        let step = &mut job["steps"][0];
        let hash = step_shape_hash(step["title"].as_str().expect("title"), &step["metadata"]);
        step["sign_offs"] = json!([{
            "authority_id": who, "role": role, "stamped_at": "2026-12-28T10:00:01Z",
            "shape_hash": hash, "assurance": assurance, "presence_nonce": "n0nce",
        }]);
    }

    /// The ticket a caller that read `job` presents.
    pub(crate) fn ticket(job: &Value) -> Value {
        let signed = &job["steps"][0]["sign_offs"][0];
        json!({"packet_id": PACKET, "step_id": STEP, "approver": signed["authority_id"],
               "shape_hash": signed["shape_hash"]})
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use serde_json::json;

    fn judge(job: &Value, asked: Value) -> Result<Change, Refused> {
        approved(job, &serde_json::from_value(asked).expect("a ticket"))
    }

    #[test]
    fn a_signed_and_approved_packet_allows_its_one_change() {
        let change = create(rule());
        let job = packet(&change);
        assert_eq!(judge(&job, ticket(&job)), Ok(change));
    }

    /// Each case changes ONE thing on a packet that otherwise allows the
    /// write.
    #[test]
    fn a_packet_that_does_not_allow_the_write_is_refused_by_name() {
        type Edit = fn(&mut Value);
        let cases: [(&str, u16, &str, Edit); 18] = [
            ("another kind", 409, "is a `ops-request`", |j| {
                j["kind"] = json!("ops-request")
            }),
            ("closed", 409, "only an open packet", |j| {
                j["status"] = json!("closed")
            }),
            ("undecided", 409, "is not completed", |j| {
                j["steps"][0]["status"] = json!("active")
            }),
            ("rejected", 409, "decision is `rejected`", |j| {
                j["steps"][0]["metadata"]["decision"] = json!("rejected");
                stamp(j, SIGNER, "platform-admin", "presence");
            }),
            (
                "signed in a session",
                403,
                "on a session, not a passkey",
                |j| stamp(j, SIGNER, "platform-admin", "session"),
            ),
            (
                "signed for another role",
                403,
                "no live presence stamp",
                |j| stamp(j, SIGNER, "month-closer", "presence"),
            ),
            ("never signed", 403, "no live presence stamp", |j| {
                j["steps"][0]["sign_offs"] = json!([])
            }),
            ("signature withdrawn", 403, "no live presence stamp", |j| {
                j["steps"][0]["sign_offs"][0]["voided_at"] = json!("2026-12-28T10:00:02Z")
            }),
            ("signature expired", 403, "more than 72 hours ago", |j| {
                j["steps"][0]["completed_at"] = json!("2026-12-31T10:00:02Z")
            }),
            ("signature undatable", 409, "cannot be aged", |j| {
                j["steps"][0]["completed_at"] = json!(null)
            }),
            ("signed by its filer", 403, "nobody allows their own", |j| {
                j["metadata"]["opened_by"] = json!(SIGNER)
            }),
            (
                "filed by nobody it names",
                403,
                "nobody allows their own",
                |j| j["metadata"] = json!({}),
            ),
            ("filed as an address", 403, "nobody allows their own", |j| {
                j["metadata"]["opened_by"] = json!("founder@company.test")
            }),
            ("another packet", 409, "answered another packet", |j| {
                j["id"] = json!("7a1d2c3b-0000-4000-8000-00000000ffff")
            }),
            ("no step to apply", 409, "has no `apply` step", |j| {
                j["steps"].as_array_mut().expect("steps").pop();
            }),
            ("already applied", 409, "spent once", |j| {
                j["steps"][1]["status"] = json!("completed")
            }),
            ("two signed steps", 409, "two `authorise` steps", |j| {
                let again = j["steps"][0].clone();
                j["steps"].as_array_mut().expect("steps").push(again);
            }),
            (
                "words its rows do not make",
                409,
                "own words describe",
                |j| {
                    j["steps"][0]["metadata"]["headline"] = json!("Nobody gains anything");
                    stamp(j, SIGNER, "platform-admin", "presence");
                },
            ),
        ];
        for (name, status, says, edit) in cases {
            let mut job = packet(&create(rule()));
            let mut asked = ticket(&job);
            edit(&mut job);
            // The caller read the packet as it is, not as it was.
            if !job["steps"][0]["sign_offs"][0].is_null() {
                asked = ticket(&job);
            }
            let (code, why) = judge(&job, asked).expect_err(name);
            assert_eq!(code.as_u16(), status, "{name}: {why}");
            assert!(why.contains(says), "{name}: {why}");
        }
    }

    /// The rows are what would be written, so an edit to one after the
    /// signature leaves no live signature at all.
    #[test]
    fn a_step_edited_after_its_signature_allows_nothing() {
        let mut job = packet(&create(rule()));
        let asked = ticket(&job);
        job["steps"][0]["metadata"]["after"]["rule"]["scope"] = json!("team");
        let (code, why) = judge(&job, asked).expect_err("edited");
        assert_eq!(code, StatusCode::FORBIDDEN);
        assert!(why.contains("no live presence stamp"), "{why}");
    }

    /// The ticket is what the caller read. If the packet was signed again
    /// since, or the ticket names another step or person, it is refused.
    #[test]
    fn a_ticket_for_another_step_signer_or_content_is_refused() {
        let job = packet(&create(rule()));
        for (key, value) in [
            ("step_id", json!("7a1d2c3b-0000-4000-8000-0000000000ff")),
            ("approver", json!("emp-someone-else")),
            ("shape_hash", json!("0000")),
        ] {
            let mut asked = ticket(&job);
            asked[key] = value;
            let (code, why) = judge(&job, asked).expect_err(key);
            assert_eq!(code, StatusCode::CONFLICT, "{key}: {why}");
        }
        let mut extra = ticket(&job);
        extra["scope"] = json!("all");
        assert!(serde_json::from_value::<Ticket>(extra).is_err());
    }
}
