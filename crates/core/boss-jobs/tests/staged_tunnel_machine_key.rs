use boss_core::job::{Assurance, FilledBy, JobId, StepId, Subject, step_shape_hash};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, missing_filer_fields};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::step_registry::StepRegistry;
use boss_jobs::workflow_lint::validate_workflow;
use serde_json::{Value, json};
use std::path::Path;

const KIND: &str = "admit-a-tunnel-machine-key";

fn staged() -> WorkflowSpec {
    let bundle = Path::new(boss_jobs::registry::platform_bundle_path());
    let mut rows = load_workflows(bundle.join("staged").join(format!("{KIND}.toml")))
        .expect("the native workflow loader must read the staged tunnel-machine row");
    assert_eq!(rows.len(), 1);
    let row = rows.pop().unwrap();
    assert_eq!(row.kind, KIND);
    row
}

#[test]
fn the_staged_row_is_readable_without_entering_the_platform_bundle() {
    let errors = validate_workflow(&staged(), &StepRegistry::v1());
    assert!(errors.is_empty(), "{errors:?}");
    let workflows = load_workflows(boss_jobs::registry::platform_bundle_path()).unwrap();
    assert!(workflows.iter().all(|row| row.kind != KIND));
}

#[test]
fn only_the_public_proposal_is_owed_at_filing() {
    let row = staged();
    let proposal = row
        .steps
        .iter()
        .find(|step| step.title == "propose")
        .unwrap();
    assert_eq!(proposal.fields.len(), 3);
    for name in ["machine_name", "overlay_address", "public_key"] {
        let field = proposal
            .fields
            .iter()
            .find(|field| field.name == name)
            .unwrap();
        assert_eq!(field.field_type, "non-empty-string");
        assert!(field.required);
        assert_eq!(field.filled_by, FilledBy::Filer);
    }
    let steps = materialize_steps(
        &row,
        &Subject::new("custom", "test-machine"),
        JobId::new(),
        &json!({}),
        StepId::new,
    );
    assert_eq!(
        missing_filer_fields(&steps),
        [
            ("propose".into(), "machine_name".into()),
            ("propose".into(), "overlay_address".into()),
            ("propose".into(), "public_key".into()),
        ],
    );
}

#[test]
fn enrollment_carries_the_exact_proposal_to_a_human_presence_sign_off() {
    let row = staged();
    let enroll = row
        .steps
        .iter()
        .find(|step| step.title == "enroll")
        .unwrap();
    let render = row
        .steps
        .iter()
        .find(|step| step.title == "render")
        .unwrap();
    assert_eq!(enroll.kind, "sign-off");
    assert_eq!(enroll.authority_role.as_deref(), Some("platform-admin"));
    assert_eq!(enroll.assurance_required, Some(Assurance::Presence));
    assert_eq!(enroll.sign_offs_required, ["platform-admin"]);
    let defaults = &enroll.metadata_defaults;
    assert_eq!(defaults["human_only"], true);
    assert_eq!(defaults["human_presentation"]["evidence"], "current-step");
    let procedure = defaults["procedure"].as_str().unwrap();
    assert!(procedure.contains("ssh-keygen -lf"));
    assert!(procedure.contains("on the machine"));
    assert!(enroll.fields.iter().all(|field| field.name != "public_key"));

    let proposal = json!({
        "reach_receipt": "synthetic successful reach receipt",
        "hub_authorized_keys_line": "synthetic hub line",
        "forge_authorized_keys_line": "synthetic forge line",
        "fingerprint": "synthetic fingerprint"
    });
    assert!(StepRegistry::validate_authored_fields(&render.fields, &proposal).is_ok());
    for name in [
        "hub_authorized_keys_line",
        "forge_authorized_keys_line",
        "fingerprint",
    ] {
        let field = enroll
            .fields
            .iter()
            .find(|field| field.name == name)
            .unwrap();
        assert_eq!(field.field_type, "non-empty-string");
        assert_eq!(field.filled_by, FilledBy::Filer);
        assert!(!field.required, "{name} is supplied after filing");
        assert!(procedure.contains(name));
        let mut different = proposal.clone();
        different[name] = json!("changed");
        assert_ne!(
            step_shape_hash("Enroll", &proposal),
            step_shape_hash("Enroll", &different),
            "{name} is part of the signed shape"
        );
        for value in [None, Some(json!(" \t")), Some(json!(null))] {
            let mut incomplete = proposal.clone();
            if let Some(value) = value {
                incomplete[name] = value;
            } else {
                incomplete.as_object_mut().unwrap().remove(name);
            }
            assert!(StepRegistry::validate_authored_fields(&render.fields, &incomplete).is_err());
        }
    }
    assert_eq!(
        defaults["written_by"],
        render.metadata_defaults["written_by"]
    );
    assert!(
        defaults["written_by"]
            .as_str()
            .is_some_and(|writer| writer.starts_with("rule:"))
    );
    for name in ["context_md", "sign_off_context"] {
        assert!(enroll.fields.iter().any(|field| field.name == name
            && field.field_type == "string"
            && field.filled_by == FilledBy::Filer
            && !field.required));
    }
    let decision = enroll.fields.iter().find(|field| field.name == "decision");
    assert!(
        decision.is_some_and(|field| field.field_type == "approved|rejected"
            && field.filled_by == FilledBy::Executor
            && field.required)
    );
    for value in ["approved", "rejected"] {
        let signed = json!({"decision": value, "enrollment_record": "synthetic record"});
        assert!(StepRegistry::validate_authored_fields(&enroll.fields, &signed).is_ok());
    }
    for metadata in [
        json!({"enrollment_record": "synthetic record"}),
        json!({"decision": "pending", "enrollment_record": "synthetic record"}),
        json!({"decision": "approved"}),
    ] {
        assert!(StepRegistry::validate_authored_fields(&enroll.fields, &metadata).is_err());
    }
}

fn permits(predicate: &str, context: &Value) -> bool {
    let expression = boss_expr::parse(predicate).unwrap();
    boss_expr::eval(
        &expression,
        &boss_expr::Context {
            payload: context,
            helpers: &boss_expr::NoHelpers,
        },
    )
    .unwrap()
    .as_bool()
    .unwrap()
}

#[test]
fn verification_requires_approval_and_matching_signed_context() {
    let row = staged();
    let step = |slug| row.steps.iter().find(|step| step.title == slug).unwrap();
    let empty = json!({});
    let rendered = json!({
        "reach_receipt": "synthetic reach receipt",
        "hub_authorized_keys_line": "synthetic hub line",
        "forge_authorized_keys_line": "synthetic forge line",
        "fingerprint": "synthetic fingerprint",
    });
    let mut signed = rendered.clone();
    signed.as_object_mut().unwrap().remove("reach_receipt");
    signed["decision"] = json!("approved");
    let pending = json!({"steps": {
        "render": {"done": true, "metadata": rendered},
        "enroll": {"done": false, "metadata": signed},
        "verify": {"done": false},
        "retire": {"done": false},
    }});
    let approved = json!({"steps": {
        "render": {"done": true, "metadata": rendered},
        "enroll": {"done": true, "metadata": signed},
        "verify": {"done": false},
        "retire": {"done": false},
    }});
    assert!(!permits(
        &step("enroll").ready_when,
        &json!({"steps":{"render":{"done":false}}})
    ));
    assert!(StepRegistry::validate_authored_fields(&step("render").fields, &empty).is_err());
    assert!(!permits(&step("verify").ready_when, &pending));
    assert!(permits(&step("verify").ready_when, &approved));
    let mut withdrawn = approved.clone();
    withdrawn["steps"]["retire"]["done"] = json!(true);
    assert!(!permits(&step("verify").ready_when, &withdrawn));
    for decision in [Value::Null, json!("rejected"), json!("pending")] {
        let mut unapproved = approved.clone();
        unapproved["steps"]["enroll"]["metadata"]["decision"] = decision.clone();
        assert!(
            !permits(&step("verify").ready_when, &unapproved),
            "verification must remain blocked for {decision}"
        );
    }
    let mut unsigned = approved.clone();
    unsigned["steps"]["enroll"]["metadata"]
        .as_object_mut()
        .unwrap()
        .remove("decision");
    assert!(!permits(&step("verify").ready_when, &unsigned));
    let mut unreachable = approved.clone();
    unreachable["steps"]["render"]["metadata"]["reach_receipt"] = Value::Null;
    assert!(!permits(&step("verify").ready_when, &unreachable));
    for name in [
        "hub_authorized_keys_line",
        "forge_authorized_keys_line",
        "fingerprint",
    ] {
        for value in [Value::Null, json!("different")] {
            let mut unsigned = approved.clone();
            unsigned["steps"]["enroll"]["metadata"][name] = value;
            assert!(!permits(&step("verify").ready_when, &unsigned), "{name}");
        }
    }
}

#[test]
fn audit_receipts_are_recorded_by_people() {
    let row = staged();
    let step = |slug| row.steps.iter().find(|step| step.title == slug).unwrap();
    for (slug, receipt) in [
        ("verify", "placement_audit_receipt"),
        ("retire", "retirement_audit_receipt"),
    ] {
        let step = step(slug);
        assert_eq!(step.metadata_defaults["human_only"], true, "{slug}");
        assert!(StepRegistry::validate_authored_fields(&step.fields, &json!({})).is_err());
        assert!(
            StepRegistry::validate_authored_fields(&step.fields, &json!({receipt:" "})).is_err()
        );
        assert!(
            StepRegistry::validate_authored_fields(
                &step.fields,
                &json!({receipt:"synthetic audit receipt"})
            )
            .is_ok()
        );
    }
}

#[test]
fn an_unverified_or_rejected_enrollment_can_close_on_a_human_absence_audit() {
    let row = staged();
    let step = |slug| row.steps.iter().find(|step| step.title == slug).unwrap();
    let mut context = json!({"steps": {
        "enroll": {"done": false, "metadata": {"decision": "approved"}},
        "verify": {"done": false},
        "retire": {"done": false},
    }});
    let retirement = step("retire");
    let retired = step("retired");
    let withdrawn = step("withdrawn");
    assert!(retired.terminal.is_some());
    assert!(withdrawn.terminal.is_some());
    assert!(!permits(&retirement.ready_when, &context));
    context["steps"]["enroll"]["done"] = json!(true);
    for decision in ["approved", "rejected"] {
        context["steps"]["enroll"]["metadata"]["decision"] = json!(decision);
        context["steps"]["retire"]["done"] = json!(false);
        assert!(permits(&retirement.ready_when, &context));
        assert!(!permits(&withdrawn.ready_when, &context));
        context["steps"]["retire"]["done"] = json!(true);
        assert!(permits(&withdrawn.ready_when, &context));
        assert!(!permits(&retired.ready_when, &context));
    }
    context["steps"]["enroll"]["metadata"]["decision"] = json!("approved");
    context["steps"]["verify"]["done"] = json!(true);
    context["steps"]["retire"]["done"] = json!(false);
    assert!(permits(&retirement.ready_when, &context));
    assert!(!permits(&retired.ready_when, &context));
    context["steps"]["retire"]["done"] = json!(true);
    assert!(permits(&retired.ready_when, &context));
    assert!(!permits(&withdrawn.ready_when, &context));
}
