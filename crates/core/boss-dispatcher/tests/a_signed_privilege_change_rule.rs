//! The `apply-a-signed-privilege-change` rule (`infra/dispatcher/rules/`):
//! a person's approval of a `change-a-privilege` packet asks the policy
//! service for that one write (design 71f1113a D3, backlog 844aa03d).
//! Pinned over the shipped rule file and the marker boss-jobs emits when a
//! sign-off step completes.

use boss_dispatcher::rules::expr::NoHelpers;
use boss_dispatcher::rules::registry::match_event;
use boss_policy_client::privilege_change::{KIND, SIGNED_STEP, WRITER};
use serde_json::json;

mod common;

const RULE: &str = "apply-a-signed-privilege-change";

fn fires(topic: &str, kind: &str, slug: &str, decision: &str) -> Vec<String> {
    let done = json!({
        "job_id": "c-1", "step_id": "s-1", "kind": "sign-off",
        "subject_kind": "custom", "subject_id": "a-rule",
        "workflow_kind": kind, "spec_slug": slug,
        "completed_on": "2026-12-29", "notify_on_done": false,
        "metadata": {"decision": decision, "op": "rule-create"},
    });
    match_event(&common::authored_rule(RULE), topic, &done, &NoHelpers)
        .matched
        .iter()
        .flat_map(|hit| hit.invocations.iter().map(|call| call.handler.clone()))
        .collect()
}

#[test]
fn only_an_approval_of_the_signed_step_asks_for_the_write() {
    let done = "step.done.sign-off";
    assert_eq!(
        fires(done, KIND, SIGNED_STEP, "approved"),
        ["policy.apply_signed_change"]
    );
    assert!(fires(done, KIND, SIGNED_STEP, "rejected").is_empty());
    assert!(fires(done, KIND, "another-step", "approved").is_empty());
    assert!(fires(done, "ops-request", SIGNED_STEP, "approved").is_empty());
    assert!(fires("step.done.task", KIND, SIGNED_STEP, "approved").is_empty());
}

/// The door takes one caller, the step believes one writer, and this rule
/// is it. A rename of any of them alone would refuse every signed change.
#[test]
fn the_rules_name_is_the_one_writer() {
    assert_eq!(WRITER, format!("rule:{RULE}"));
}
