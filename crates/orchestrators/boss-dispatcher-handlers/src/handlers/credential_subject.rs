//! Which credential a rotation is about: the packet's SUBJECT, and
//! nothing else (backlog fb38a691, review 5add99f5 of car 7d22f52e).
//!
//! Until 2026-11-29 the scope step's `credential` was a second answer.
//! Four broker rules matched it OR the Subject, the two clock sweeps did
//! the same in code, and the Forgejo handler read it BEFORE the Subject.
//! It is stamped from the Subject when the packet opens, but as an
//! ordinary step field: any writer the step's merge door admits may edit
//! it until the step completes. So an edit to it pointed a rotation
//! opened on one credential at another, minting and revoking the second.
//!
//! The field is now a RESTATEMENT. Every rotate handler asks here, before
//! it reads a Secret or calls an issuer, of the event that fired it and
//! of the packet as the record holds it now:
//!
//! - the Subject is the credential this rule declares, and
//! - the scope step's `credential` says the same, exactly.
//!
//! Anything else is refused. A field that disagrees is never resolved in
//! favour of either side, because which one the scoper meant is what the
//! record does not say. One that is absent is refused too: the protocol
//! has required it at completion in every version, so a packet without
//! it did not go through that step. A completed step's metadata is
//! frozen, so the pair also holds a packet to the Subject its scoper
//! completed it under: a job PUT that moves the Subject afterwards parts
//! the two, and the rotation stops.

use serde_json::Value as JsonValue;

use super::common::StepEvent;
use boss_dispatcher::rules::handler::HandlerError;

/// The scope step's kind and slug in the rotation protocol, and the field
/// on it that restates the Subject.
const SCOPE_KIND: &str = "credential-rotation";
const SCOPE_SLUG: &str = "scope";
const FIELD: &str = "credential";

fn subject_of(packet: &JsonValue) -> Option<&str> {
    packet
        .pointer("/subject/id")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
}

/// PURE: was this packet opened ON the credential? The filter a sweep
/// lists packets by. It is not leave to act on one: [`judge_packet`] is.
pub(super) fn is_about_credential(packet: &JsonValue, credential_id: &str) -> bool {
    subject_of(packet) == Some(credential_id)
}

/// PURE: the event that fired this handler names the declared credential
/// as its Subject, and, when the scope step is what fired, restates it.
pub(super) fn judge_event(ev: &StepEvent<'_>, credential_id: &str) -> Result<(), HandlerError> {
    if ev.subject_id != credential_id {
        return Err(refused(
            ev.job_id,
            &format!("its Subject is {}", shown(ev.subject_id)),
            credential_id,
        ));
    }
    if ev.kind == SCOPE_KIND {
        judge_restatement(ev.job_id, ev.metadata.get(FIELD), credential_id)?;
    }
    Ok(())
}

/// PURE: the packet, as the jobs API answers it now, is a rotation of the
/// declared credential. A body with no Subject is no answer, so it is
/// retried rather than judged.
pub(super) fn judge_packet(packet: &JsonValue, credential_id: &str) -> Result<(), HandlerError> {
    let id = packet
        .get("id")
        .and_then(JsonValue::as_str)
        .unwrap_or("(no id)");
    let Some(subject) = subject_of(packet) else {
        return Err(HandlerError::Downstream(format!(
            "rotation packet {id} was read with no Subject, so nothing says which credential it \
             rotates; nothing is minted, installed or revoked"
        )));
    };
    if subject != credential_id {
        return Err(refused(
            id,
            &format!("its Subject is {}", shown(subject)),
            credential_id,
        ));
    }
    let stated = packet
        .get("steps")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .find(|s| s.get("spec_slug").and_then(JsonValue::as_str) == Some(SCOPE_SLUG))
        .and_then(|s| s.pointer("/metadata/credential"));
    judge_restatement(id, stated, credential_id)
}

fn judge_restatement(
    id: &str,
    stated: Option<&JsonValue>,
    credential_id: &str,
) -> Result<(), HandlerError> {
    let says = match stated {
        Some(JsonValue::String(s)) if s == credential_id => return Ok(()),
        Some(JsonValue::String(s)) => format!("its scope step's `{FIELD}` says {}", shown(s)),
        Some(_) => format!("its scope step's `{FIELD}` is not a string"),
        None => format!("its scope step carries no `{FIELD}`"),
    };
    Err(refused(id, &says, credential_id))
}

fn refused(id: &str, says: &str, credential_id: &str) -> HandlerError {
    HandlerError::Permanent(format!(
        "rotation packet {id} is refused: this rule rotates {credential_id}, and {says}. The \
         packet's Subject alone decides which credential a rotation mints and revokes, and the \
         scope step must restate it, so this firing mints, installs and revokes nothing. End \
         this packet (the procedure on its abandoned step says which ending to choose) and open \
         a rotation whose Subject is the credential meant"
    ))
}

/// A name out of the record, bounded: an editable field of any length
/// must not set the length of a dead letter.
fn shown(s: &str) -> String {
    const MOST: usize = 80;
    if s.chars().count() <= MOST {
        return format!("{s:?}");
    }
    let head: String = s.chars().take(MOST).collect();
    format!("{head:?}, cut at {MOST} characters")
}

/// What every rotate handler's test stub answers for a packet's identity,
/// so each suite judges the same pair and can steer either half of it.
#[cfg(test)]
pub(super) mod stub {
    use serde_json::{Value as JsonValue, json};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    pub struct About(Arc<Mutex<(String, JsonValue)>>);

    impl About {
        pub fn of(credential: &str) -> Self {
            Self(Arc::new(Mutex::new((
                credential.to_string(),
                json!(credential),
            ))))
        }
        pub fn set(&self, subject: &str, restated: JsonValue) {
            *self.0.lock().unwrap() = (subject.to_string(), restated);
        }
        /// The packet with its Subject, and its scope step's restatement.
        pub fn stamp(&self, mut packet: JsonValue) -> JsonValue {
            let (subject, restated) = self.0.lock().unwrap().clone();
            packet["subject"] = json!({"subject_kind": "custom", "id": subject});
            for s in packet["steps"].as_array_mut().into_iter().flatten() {
                if s["spec_slug"] == "scope" {
                    if s["metadata"].is_null() {
                        s["metadata"] = json!({});
                    }
                    s["metadata"]["credential"] = restated.clone();
                }
            }
            packet
        }
    }

    /// What a person might paste into the scope step's `old_token` in
    /// place of a name: shaped like a token, and synthetic. No
    /// four-character window of it is all hex, so none can be met by
    /// chance in an id or a fingerprint.
    pub const PASTED: &str = "Wq8ZtRk5NvXj2HsLy9MpGu4T";

    /// Backlog f63545d4: no text a handler produced repeats what was
    /// typed as `old_token`, whole or in any run of four characters.
    pub fn assert_unechoed(typed: &str, text: &str) {
        let planted = format!("{text} {}", &typed[..4]);
        assert!(
            !boss_testing::credential_runs(typed, &planted).is_empty(),
            "the control finds a planted fragment"
        );
        let runs = boss_testing::credential_runs(typed, text);
        assert!(
            runs.is_empty(),
            "the typed old_token is repeated ({runs:?}): {text}"
        );
    }

    /// A credential no rule declares, for a packet steered at or from one.
    pub const ELSEWHERE: &str = "synthetic-other-token";

    /// The two steerings of one rotation of `this`: its scope step edited
    /// to name another credential, and another Subject's scope step edited
    /// to name `this`. Each is (Subject, restatement).
    pub fn steerings(this: &str) -> [(String, JsonValue); 2] {
        [
            (this.into(), json!(ELSEWHERE)),
            (ELSEWHERE.into(), json!(this)),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THIS: &str = "synthetic-this-token";
    const OTHER: &str = "synthetic-other-token";

    fn event(subject: JsonValue, kind: &str, metadata: JsonValue) -> JsonValue {
        json!({"job_id": "j", "step_id": "s", "kind": kind, "subject_kind": "custom",
               "subject_id": subject, "metadata": metadata})
    }

    fn judged(payload: &JsonValue) -> Result<(), HandlerError> {
        judge_event(&StepEvent::from_payload(payload).unwrap(), THIS)
    }

    fn packet(subject: JsonValue, scope: JsonValue) -> JsonValue {
        json!({"id": "j", "subject": {"subject_kind": "custom", "id": subject},
               "steps": [{"spec_slug": "requested", "metadata": {"credential": THIS}},
                         {"spec_slug": "scope", "metadata": scope}]})
    }

    /// Every way the scope step can fail to restate the Subject exactly.
    fn not_restated() -> Vec<JsonValue> {
        vec![
            json!({"credential": OTHER}),
            json!({"credential": ""}),
            json!({"credential": format!(" {THIS}")}),
            json!({"credential": format!("{THIS} ")}),
            json!({"credential": THIS.to_uppercase()}),
            json!({"credential": null}),
            json!({"credential": [THIS]}),
            json!({"credential": {"id": THIS}}),
            json!({}),
        ]
    }

    #[test]
    fn the_subject_and_its_restatement_are_the_only_rotation_that_is_judged_good() {
        judged(&event(json!(THIS), SCOPE_KIND, json!({"credential": THIS}))).unwrap();
        judge_packet(&packet(json!(THIS), json!({"credential": THIS})), THIS).unwrap();
        // A host's delivery restates nothing; its Subject still binds it,
        // and the packet's own scope step is judged beside it.
        judged(&event(json!(THIS), "credential-delivery", json!({}))).unwrap();
    }

    #[test]
    fn a_scope_step_that_does_not_restate_the_subject_is_refused_for_good() {
        for scope in not_restated() {
            let on_event = judged(&event(json!(THIS), SCOPE_KIND, scope.clone()));
            assert!(
                on_event.as_ref().is_err_and(HandlerError::is_permanent),
                "event {scope}: {on_event:?}"
            );
            let on_packet = judge_packet(&packet(json!(THIS), scope.clone()), THIS);
            assert!(
                on_packet.as_ref().is_err_and(HandlerError::is_permanent),
                "packet {scope}: {on_packet:?}"
            );
        }
        let no_scope = json!({"id": "j", "subject": {"id": THIS}, "steps": []});
        assert!(judge_packet(&no_scope, THIS).is_err());
    }

    /// The defect itself: a packet opened on one credential whose scope
    /// step names the one this rule rotates.
    #[test]
    fn naming_this_credential_on_the_scope_step_of_another_subject_reaches_nothing() {
        let scope = json!({"credential": THIS});
        assert!(judged(&event(json!(OTHER), SCOPE_KIND, scope.clone())).is_err());
        assert!(judged(&event(json!(OTHER), "credential-delivery", json!({}))).is_err());
        let p = packet(json!(OTHER), scope);
        assert!(!is_about_credential(&p, THIS));
        assert!(is_about_credential(&p, OTHER));
        for credential in [THIS, OTHER] {
            let r = judge_packet(&p, credential);
            assert!(
                r.as_ref().is_err_and(HandlerError::is_permanent),
                "{credential}: {r:?}"
            );
        }
    }

    /// No Subject in the answer is not the fact that there is none.
    #[test]
    fn a_packet_read_with_no_subject_is_retried_and_never_acted_on() {
        for p in [
            json!({"id": "j"}),
            packet(json!(""), json!({"credential": THIS})),
            packet(json!(null), json!({"credential": THIS})),
        ] {
            assert!(!is_about_credential(&p, THIS));
            let r = judge_packet(&p, THIS);
            assert!(
                r.as_ref().is_err_and(|e| !e.is_permanent()),
                "{p} → {r:?}: a retry, never leave and never a verdict"
            );
        }
        assert!(judged(&event(json!(""), SCOPE_KIND, json!({"credential": THIS}))).is_err());
    }

    #[test]
    fn a_refusal_names_the_field_and_bounds_what_it_quotes() {
        let long = "x".repeat(100_000);
        let e = judged(&event(json!(THIS), SCOPE_KIND, json!({"credential": long}))).unwrap_err();
        let text = e.to_string();
        assert!(
            text.contains("scope step's `credential` says") && text.contains(THIS),
            "{text}"
        );
        assert!(text.len() < 1_000, "{} bytes", text.len());
    }
}
