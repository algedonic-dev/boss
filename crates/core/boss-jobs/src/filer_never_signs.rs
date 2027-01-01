//! The `signer_is_not_filer` declaration on a sign-off step: whoever
//! filed the packet may not be the one who signs it (design 71f1113a Q1
//! and D8, David 2026-11-30: a privilege change is signed "by someone who
//! is not its filer"; backlog dfe749f9).
//!
//! WHY A DECLARATION. Until this, no door compared a stamp's authority
//! with the packet's filer. An agent was kept off a passkey step by the
//! passkey itself, but a person holding the role could file a packet and
//! sign it in the same minute. A protocol that needs two hands says so
//! here, as data; a protocol that does not is judged as before.
//!
//! IT RIDES THE CHANNEL `human_only` AND `written_by` RIDE: a Workflow
//! step authors `metadata_defaults.signer_is_not_filer = true`,
//! materialisation carries it onto the packet's step, and
//! [`crate::step_metadata_write::PROTOCOL_KEYS`] freezes it there, so no
//! write can take it off before the signature.
//!
//! WHO FILED IT is `metadata.opened_by`, which admission stamps from the
//! actor that signed the create and no later write may set
//! ([`crate::opened_by`]). A packet that names no filer refuses the
//! signature: an unknown filer is not a different one. So does a filer
//! left as an address. The door turns every registered login into its id
//! before admission, so an address still there is one nobody resolved, and
//! it could be the signer's own.
//!
//! ASKED TWICE. The sign-off door asks it before a stamp is written; the
//! completion asks it of every live stamp, so a stamp that reached the
//! step any other way (a protocol re-pinned after it was signed) carries
//! no completion either.
//!
//! WHAT IT DOES NOT PROVE. The filer's id is the one the create was
//! signed with, and the machine door believes the id a caller asserts. A
//! person who files under another id is not caught here. The signer's id
//! is stronger: on a presence step it is the one the passkey ticket names.

use boss_core::actor::ActorId;
use boss_core::job::{Job, Step};
use serde_json::{Value, json};

/// The metadata key a Workflow step authors to require a second hand.
pub const KEY: &str = "signer_is_not_filer";

/// The sentence a refusal carries as its `rule`.
pub const RULE: &str = "metadata.signer_is_not_filer = true: the packet's filer \
                        (metadata.opened_by) never signs this step; someone else holding the \
                        role does";

/// Whether this step metadata declares the rule. The bool and the string
/// `"true"` both declare it, as [`crate::human_only::declared`] reads its
/// key: a protocol author writes either.
pub fn declared(metadata: &Value) -> bool {
    match metadata.get(KEY) {
        Some(Value::Bool(on)) => *on,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// PURE: why `signer` may not sign `step` of `job`, or `None` when it may.
/// `job` is `None` when the packet did not read back.
pub fn refusal(step: &Step, job: Option<&Job>, signer: &str) -> Option<Value> {
    if !declared(&step.metadata) {
        return None;
    }
    let filer = job
        .and_then(|j| j.metadata.get(crate::opened_by::OPENED_BY_KEY))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|f| !f.is_empty());
    let why = match filer {
        None => "the packet does not say who filed it, so nothing shows the signer is someone else"
            .to_string(),
        Some(filer) if same_actor(filer, signer) => {
            format!("{signer} filed this packet")
        }
        Some(filer) if filer.contains('@') => format!(
            "it was filed as {filer}, an address no registry resolved to an id, so nothing shows \
             the signer is someone else"
        ),
        Some(_) => return None,
    };
    Some(json!({
        "error": "the packet's filer may not sign this step",
        "step_id": step.id.to_string(),
        "step_title": step.title,
        "signer": signer,
        "filed_by": filer,
        "why": why,
        "rule": RULE,
        "hint": "another holder of the role signs it; or cancel this packet and have someone \
                 else file the same change (an agent may file one), then sign that",
    }))
}

/// PURE: the refusal for the first live stamp the filer made, or `None`.
pub fn stamp_refusal(step: &Step, job: Option<&Job>) -> Option<Value> {
    step.live_stamps()
        .find_map(|stamp| refusal(step, job, &stamp.authority_id))
}

/// One actor under either spelling the log may hold it in
/// (`rule:<name>` is recorded `automation:rule:<name>`).
fn same_actor(a: &str, b: &str) -> bool {
    let canonical = |id: &str| -> String {
        boss_policy_client::types::automation_slug(id).map_or_else(
            || id.to_string(),
            |slug| ActorId::Automation(slug.to_string()).to_string(),
        )
    };
    a == b || canonical(a) == canonical(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{JobId, Priority, Subject};

    fn step(metadata: Value) -> Step {
        Step {
            metadata,
            ..Step::new(JobId::new(), "sign-off", "Sign it", 1)
        }
    }

    fn filed_by(who: Value) -> Job {
        Job {
            metadata: json!({ "opened_by": who }),
            ..Job::new(
                "change-a-privilege",
                Subject::new("custom", "x"),
                "t",
                "emp-david",
                Priority::Standard,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
            )
        }
    }

    #[test]
    fn the_filer_is_refused_and_another_signer_is_not() {
        let step = step(json!({ KEY: true }));
        let job = filed_by(json!("emp-david"));
        let body = refusal(&step, Some(&job), "emp-david").expect("the filer is refused");
        assert_eq!(body["filed_by"], "emp-david");
        assert!(body["why"].as_str().unwrap().contains("filed this packet"));
        assert!(refusal(&step, Some(&job), "emp-second").is_none());
        let rule = filed_by(json!("automation:rule:x"));
        assert!(refusal(&step, Some(&rule), "rule:x").is_some());
    }

    #[test]
    fn a_packet_that_names_no_filer_refuses_every_signer() {
        let step = step(json!({ KEY: "true" }));
        for job in [
            None,
            Some(filed_by(json!(null))),
            Some(filed_by(json!(" "))),
        ] {
            let body = refusal(&step, job.as_ref(), "emp-david").expect("fails closed");
            assert!(body["why"].as_str().unwrap().contains("does not say who"));
        }
    }

    /// Filed as an address and signed as the id behind it: two spellings
    /// of one person would otherwise read as two people.
    #[test]
    fn a_filer_left_as_an_address_is_not_shown_to_be_someone_else() {
        let step = step(json!({ KEY: true }));
        let job = filed_by(json!("someone@a.test"));
        let body = refusal(&step, Some(&job), "emp-someone").expect("fails closed");
        assert!(
            body["why"]
                .as_str()
                .unwrap()
                .contains("no registry resolved")
        );
    }

    #[test]
    fn a_step_that_does_not_declare_it_is_not_judged() {
        let job = filed_by(json!("emp-david"));
        for md in [json!({}), json!({ KEY: false }), json!({ KEY: "false" })] {
            assert!(refusal(&step(md), Some(&job), "emp-david").is_none());
        }
    }
}
