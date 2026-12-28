//! The `publish-factory-seats` verb files exactly the request
//! `factory_seats::approval::judge` reads (design 1bd241ef Q1, backlog
//! 37e71bb1). The runner writes a request's args onto the approve step in
//! the order the verb's params name them, less `plan_sha256`, so the verb
//! file and the judge are two spellings of one request, and this is the pin
//! between them (CLAUDE.md §9a). The ops-request row's own half is pinned by
//! `an_observer_grant_rides_the_ops_request_its_owner_approves`.

use boss_core::job::step_shape_hash;
use boss_jobs::factory_seats::approval::{APPROVAL_KIND, PUBLISH_VERB, judge};
use boss_jobs::passkey_approval::{APPROVE_STEP, Approval, ApproveStep};
use serde_json::{Value, json};

fn verb_file(name: &str) -> Value {
    let path = boss_testing::repo_root().join(format!("infra/ops/verbs/{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} is the verb the approval names: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

fn param_names(spec: &Value) -> Vec<&str> {
    spec["params"]
        .as_array()
        .unwrap()
        .iter()
        .map(|param| param["name"].as_str().unwrap())
        .collect()
}

fn admits(spec: &Value, i: usize, arg: &str) -> bool {
    regex::Regex::new(spec["params"][i]["pattern"].as_str().unwrap())
        .unwrap()
        .is_match(arg)
}

fn signed(args: Value) -> Approval {
    let metadata = json!({"verb": PUBLISH_VERB, "args": args, "host": "forge", "plan": "p\n",
        "rendered_plan_sha256": "0".repeat(64), "decision": "approved"});
    Approval {
        id: uuid::Uuid::nil(),
        kind: APPROVAL_KIND.into(),
        status: "open".into(),
        approve: Some(ApproveStep {
            title: APPROVE_STEP.into(),
            status: "completed".into(),
            assurance_required: Some("presence".into()),
            sign_offs_required: vec!["platform-admin".into()],
            sign_offs: json!([{
                "authority_id": "emp-david",
                "role": "platform-admin",
                "stamped_at": "2026-12-25T12:00:00Z",
                "shape_hash": step_shape_hash(APPROVE_STEP, &metadata),
                "assurance": "presence",
                "presence_nonce": "n-1",
            }]),
            metadata,
        }),
    }
}

#[test]
fn the_publish_verb_files_exactly_the_request_the_judge_reads() {
    let verb = verb_file(PUBLISH_VERB);
    let approvers = boss_jobs::publish_passkey::approvers();
    assert_eq!(verb["requires_approval"], true);
    assert_eq!(verb["approvers"], json!(approvers));
    assert_eq!(
        param_names(&verb),
        ["revision", "draft_sha256", "plan_sha256"]
    );
    let plan = verb_file(verb["plan_verb"].as_str().expect("a plan verb"));
    assert!(plan.get("requires_approval").is_none());
    assert_eq!(param_names(&plan), ["revision", "draft_sha256"]);
    assert_eq!(plan["hosts"], verb["hosts"]);

    let digest = "a1".repeat(32);
    for revision in [1_u64, 12, 999_999_999_999_999] {
        let args = [revision.to_string(), digest.clone()];
        for (i, arg) in args.iter().enumerate() {
            assert!(admits(&verb, i, arg) && admits(&plan, i, arg), "{arg}");
        }
        let by = judge(&signed(json!(args)), revision, &digest, &approvers);
        assert_eq!(by, Ok(vec!["emp-david".to_string()]));
    }
    // Swapped words, and spellings the judge would not compare equal, are
    // refused before a passkey is asked.
    assert!(!admits(&verb, 0, &digest) && !admits(&verb, 1, "1"));
    for bad in ["", "0", "01", "+1", "1.0", "1\n", " 1"] {
        assert!(
            !admits(&verb, 0, bad),
            "the revision pattern admits {bad:?}"
        );
    }
    assert!(!admits(&verb, 1, &digest.to_uppercase()));
}
