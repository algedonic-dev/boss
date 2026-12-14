//! A first observer grant rides the protocol design 38d4db5b Q2 decided:
//! an `ops-request` David approves with his passkey (answered as proposed
//! by David 2026-12-08 14:47Z; backlog 7bfa8db1). Review 79a46f97 F1
//! refused car f4709e23's dedicated `grant-a-lifecycle-observer` kind,
//! which no decision authorizes, so the judge reads the published
//! ops-request row's `approve` step and nothing else.
//!
//! The step slug, its presence sign-off and the keys the judge compares
//! (`verb`, `args`, `decision`) live in the row and in the judge, so this
//! test is the pin between them (CLAUDE.md §9a): a request filed from THIS
//! row, rendered by the runner and signed over the approve step's own
//! shape, is exactly what `grant_approval::judge` accepts.

use boss_core::actor::ActorId;
use boss_core::job::{Assurance, JobId, StepId, Subject, step_shape_hash};
use boss_jobs::passkey_approval::{APPROVE_STEP, Approval, ApproveStep};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, seedable_platform_workflows};
use boss_jobs::root_invocation::observer::grant_approval::{APPROVAL_KIND, GRANT_VERB, judge};
use serde_json::{Value, json};

const ADAPTER: &str = "factory-loop";
const OBSERVER: &str = "automation:observer:factory-loop";

fn ops_request() -> WorkflowSpec {
    seedable_platform_workflows()
        .into_iter()
        .find(|row| row.kind == APPROVAL_KIND)
        .expect("the ops-request protocol is in the platform bundle")
}

/// The decided protocol is the only one: no dedicated grant row is
/// seeded or staged beside it.
#[test]
fn no_dedicated_grant_protocol_stands_beside_the_decided_one() {
    let dedicated = "grant-a-lifecycle-observer";
    assert!(
        seedable_platform_workflows()
            .iter()
            .all(|row| row.kind != dedicated)
    );
    let staged = std::path::Path::new(boss_jobs::registry::platform_bundle_path())
        .join("staged")
        .join(format!("{dedicated}.toml"));
    assert!(!staged.exists(), "{} is staged", staged.display());
}

/// The approve step the judge reads is a human's presence sign-off by
/// platform-admin; the request it signs is the runner's to write and the
/// decision the signer's, so no machine-door caller supplies either.
#[test]
fn the_approve_step_is_the_owners_presence_over_the_runners_request() {
    let row = ops_request();
    let approve = row
        .steps
        .iter()
        .find(|step| step.title == APPROVE_STEP)
        .expect("ops-request has the step the judge reads");
    assert_eq!(approve.kind, "sign-off");
    assert_eq!(approve.authority_role.as_deref(), Some("platform-admin"));
    assert_eq!(approve.assurance_required, Some(Assurance::Presence));
    assert_eq!(approve.sign_offs_required, ["platform-admin"]);
    assert_eq!(approve.metadata_defaults["human_only"], true);
    let writer = |key: &str| {
        approve
            .fields
            .iter()
            .find(|field| field.name == key)
            .and_then(|field| field.writer.clone())
            .unwrap_or_else(|| panic!("approve declares no writer for {key}"))
    };
    for key in ["verb", "args", "plan"] {
        assert_eq!(
            writer(key),
            boss_jobs::runner_credential::PRINCIPAL,
            "approve.{key}"
        );
    }
    assert_eq!(writer("decision"), boss_jobs::field_writer::SIGNER_WRITER);
}

/// A request for `verb` with `args`, filed from the row, rendered by the
/// runner and signed by the owner over the approve step's own shape.
fn approval(verb: &str, args: Value) -> Approval {
    let row = ops_request();
    let filed = json!({
        "host": "forge",
        "verb": verb,
        "args": args,
        "requires_approval": true,
    });
    let steps = materialize_steps(
        &row,
        &Subject::new("custom", "forge"),
        JobId::new(),
        &filed,
        StepId::new,
    );
    let step = steps
        .into_iter()
        .find(|step| step.spec_slug.as_deref() == Some(APPROVE_STEP))
        .expect("the approve step materializes");
    let mut metadata = step.metadata.clone();
    // The runner's one render patch, then the signer's decision.
    metadata["plan"] = json!(format!("grant {OBSERVER} to observe {ADAPTER}\n"));
    metadata["verb"] = json!(verb);
    metadata["host"] = json!("forge");
    metadata["args"] = args;
    metadata["rendered_plan_sha256"] = json!("0".repeat(64));
    metadata["decision"] = json!("approved");
    let shape = step_shape_hash(&step.title, &metadata);
    Approval {
        id: uuid::Uuid::nil(),
        kind: row.kind.clone(),
        status: "open".into(),
        approve: Some(ApproveStep {
            title: step.title.clone(),
            status: "completed".into(),
            assurance_required: Some("presence".into()),
            sign_offs_required: step.sign_offs_required.clone(),
            sign_offs: json!([{
                "authority_id": "emp-david",
                "role": "platform-admin",
                "stamped_at": "2026-12-09T12:00:00Z",
                "shape_hash": shape,
                "assurance": "presence",
                "presence_nonce": "n-1",
            }]),
            metadata,
        }),
    }
}

/// A grant request filed from the row, rendered by the runner and signed
/// over the approve step's own shape names its grantor; the same request
/// for another adapter, or another verb, does not.
#[test]
fn a_grant_request_filed_from_the_row_and_signed_is_what_the_judge_accepts() {
    let approvers = vec!["emp-david".to_string()];
    let granted = approval(GRANT_VERB, json!([ADAPTER, OBSERVER]));
    let by = judge(&granted, ADAPTER, &approvers).expect("the signed request approves");
    assert_eq!(by, vec!["emp-david".parse::<ActorId>().unwrap()]);

    let other = approval(GRANT_VERB, json!(["app-conversation", OBSERVER]));
    assert!(judge(&other, ADAPTER, &approvers).is_err());
    let verb = approval("github-create-repository", json!([ADAPTER, OBSERVER]));
    assert!(judge(&verb, ADAPTER, &approvers).is_err());
}

/// One verb file, by name, as the runner's allowlist reads it.
fn verb_file(name: &str) -> Value {
    let path = boss_testing::repo_root()
        .join("infra/ops/verbs")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} is the verb a grant request names: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn param_names(spec: &Value) -> Vec<String> {
    spec["params"]
        .as_array()
        .map(|ps| {
            ps.iter()
                .filter_map(|p| p["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Does `arg` pass the pattern of `spec`'s param `i`, whole, as the
/// runner validates it before it builds an argv?
fn admits(spec: &Value, i: usize, arg: &str) -> bool {
    let pattern = spec["params"][i]["pattern"]
        .as_str()
        .unwrap_or_else(|| panic!("param {i} of {spec} declares no pattern"));
    regex::Regex::new(pattern)
        .unwrap_or_else(|e| panic!("{pattern}: {e}"))
        .is_match(arg)
}

/// The verb file is the request's other half (CLAUDE.md §9a): the runner
/// files a request's `args` in the order the verb's params name them,
/// less `plan_sha256`, which it appends from the signed plan, and writes
/// them onto the approve step the judge reads. So the file's params are
/// pinned here to the judge's shape — the adapter, then that adapter's
/// own observer actor — its approvers to the one list the grant door
/// passes the judge, and its plan verb to the same params, so a request
/// any filer can type for an adapter is exactly one the judge accepts,
/// and a request in any other shape is refused before a passkey is asked.
#[test]
fn the_grant_verb_files_exactly_the_request_the_judge_reads() {
    let spec = verb_file(GRANT_VERB);
    assert_eq!(spec["requires_approval"], true, "a grant runs only signed");
    assert_eq!(param_names(&spec), ["adapter", "observer", "plan_sha256"]);
    assert_eq!(
        spec["approvers"],
        json!(boss_jobs::publish_passkey::approvers()),
        "the verb's approvers are the list the grant door judges the stamp against"
    );
    let plan_verb = spec["plan_verb"].as_str().expect("a plan verb");
    let plan = verb_file(plan_verb);
    assert!(
        plan.get("requires_approval").is_none(),
        "{plan_verb} renders before anything is signed"
    );
    assert_eq!(param_names(&plan), ["adapter", "observer"]);
    assert_eq!(plan["hosts"], spec["hosts"]);

    let approvers = boss_jobs::publish_passkey::approvers();
    for adapter in [ADAPTER, "app-conversation", "a", "loop-2"] {
        let observer = boss_jobs::observer_credential::actor_of(adapter).to_string();
        let args = [adapter, observer.as_str()];
        for (i, arg) in args.iter().enumerate() {
            assert!(
                admits(&spec, i, arg),
                "{GRANT_VERB} param {i} refuses {arg}"
            );
            assert!(admits(&plan, i, arg), "{plan_verb} param {i} refuses {arg}");
        }
        let by = judge(&approval(GRANT_VERB, json!(args)), adapter, &approvers)
            .unwrap_or_else(|why| panic!("{adapter}: {why}"));
        assert_eq!(by, vec!["emp-david".parse::<ActorId>().unwrap()]);
    }
    // The order is the judge's: swapped, neither pattern admits its word.
    assert!(!admits(&spec, 0, OBSERVER));
    assert!(!admits(&spec, 1, ADAPTER));
    // An adapter no observer credential could present is refused by the
    // file before a request is filed, as the grant's rule refuses it.
    for bad in ["", "Factory-loop", "-loop", "loop-", "a.b", "a b", "a\nb"] {
        assert!(!admits(&spec, 0, bad), "the adapter pattern admits {bad:?}");
        let observer = format!("automation:observer:{bad}");
        assert!(
            !admits(&spec, 1, &observer),
            "the observer pattern admits {observer:?}"
        );
    }
    // Another adapter's observer passes the pattern, and the judge refuses
    // the pair: the plan's script refuses it before a passkey is asked.
    let crossed = json!([ADAPTER, "automation:observer:app-conversation"]);
    assert!(admits(&spec, 1, "automation:observer:app-conversation"));
    assert!(judge(&approval(GRANT_VERB, crossed), ADAPTER, &approvers).is_err());
}
