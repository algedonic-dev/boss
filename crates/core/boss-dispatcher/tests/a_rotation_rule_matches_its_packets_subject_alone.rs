//! A broker rule fires on its packet's SUBJECT and on nothing a step can
//! be edited to say (backlog fb38a691).
//!
//! Four of the rules that fire on a rotation's scope step matched
//! `subject_id = X OR metadata.credential = X`, so any writer the step's
//! merge door admits could point a rotation opened on one credential at
//! another by editing a field. The handlers refuse that pair themselves
//! (`credential_subject.rs`); this holds the other half, which is data:
//! every rule that acts on a rotation packet, present and future, has a
//! `when` that is one Subject comparison, and it is the credential the
//! rule's own args declare.

use boss_dispatcher::rules::registry::{RawRule, parse_raw_path};
use boss_testing::dispatcher_rules_dir;

/// The step kinds a rotation packet hands to the machine on.
const FIRES_ON: [&str; 2] = [
    "step.done.credential-rotation",
    "step.done.credential-delivery",
];

fn rotation_rules() -> Vec<RawRule> {
    let rules: Vec<RawRule> = parse_raw_path(dispatcher_rules_dir())
        .expect("parse the rule directory")
        .rules
        .into_iter()
        .filter(|r| r.on_event.as_deref().is_some_and(|e| FIRES_ON.contains(&e)))
        .collect();
    // The control: the reader finds the rules the item named, so an empty
    // list can never read as "none matches a step field".
    for named in [
        "broker-rotates-the-cloudflare-tunnel",
        "broker-rotates-the-machine-token",
        "broker-rotates-the-probe-reader",
        "broker-rotates-the-github-dr-push-token",
    ] {
        assert!(
            rules.iter().any(|r| r.name == named),
            "{named} is in the authored directory"
        );
    }
    rules
}

/// The one Subject a `when` compares, when that is all it does.
fn only_subject(when: &str) -> Option<&str> {
    let id = when.strip_prefix(r#"subject_id = ""#)?.strip_suffix('"')?;
    (!id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
    .then_some(id)
}

#[test]
fn every_rule_a_rotation_packet_fires_matches_one_subject_and_nothing_else() {
    for r in rotation_rules() {
        let when = r.when.as_deref().unwrap_or_default();
        let subject = only_subject(when).unwrap_or_else(|| {
            panic!(
                "{}: `when` must be one comparison, subject_id = \"<credential id>\": a step's \
                 field is editable until the step completes, so a rule that matches one can be \
                 steered at another credential. It is: {when}",
                r.name
            )
        });
        for step in &r.do_steps {
            if let Some(declared) = step.args.get("credential_id") {
                assert_eq!(
                    declared,
                    &format!("\"{subject}\""),
                    "{}: the credential its args declare is the Subject it fires for",
                    r.name
                );
            }
        }
    }
}

/// The pin reads a `when` as a whole, so every widening is caught.
#[test]
fn a_when_that_says_anything_more_than_a_subject_is_not_one() {
    assert_eq!(only_subject(r#"subject_id = "a-b-1""#), Some("a-b-1"));
    for wider in [
        r#"subject_id = "a" OR metadata.credential = "a""#,
        r#"metadata.credential = "a""#,
        r#"subject_id = "a" OR subject_id = "b""#,
        r#"subject_id != "a""#,
        r#"NOT subject_id = "a""#,
        r#"subject_id = """#,
        "",
    ] {
        assert_eq!(only_subject(wider), None, "{wider}");
    }
}
