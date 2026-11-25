//! Capacity review is protocol data: use existing capacity first and never buy without a person.
use boss_core::job::{JobId, Step, StepId, StepStatus, Subject};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, platform_bundle_path, reevaluate};
use boss_jobs::seed_loader::load_workflows;
use boss_jobs::step_registry::StepRegistry;
use serde_json::{Value, json};

fn spec() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .unwrap()
        .into_iter()
        .find(|w| w.kind == "capacity-review")
        .expect("capacity-review ships as registry data")
}

fn index(w: &WorkflowSpec, slug: &str) -> usize {
    w.steps
        .iter()
        .position(|s| s.title == slug)
        .unwrap_or_else(|| panic!("missing {slug}"))
}

fn stage(done: &[&str], metadata: &[(&str, Value)]) -> (WorkflowSpec, Vec<Step>) {
    let w = spec();
    let subject = Subject::new("custom", "estate-capacity");
    let mut steps = materialize_steps(&w, &subject, JobId::new(), &json!({}), StepId::new);
    for slug in done {
        steps[index(&w, slug)].status = StepStatus::Completed;
    }
    for (slug, value) in metadata {
        steps[index(&w, slug)].metadata = value.clone();
    }
    reevaluate(&w, &mut steps, &subject, &json!({}));
    (w, steps)
}

#[test]
fn a_software_fix_ends_the_review_without_scanning_or_proposing() {
    let (w, steps) = stage(
        &["opened", "measure", "use-first"],
        &[("use-first", json!({"route":"use-first"}))],
    );
    assert_eq!(
        steps[index(&w, "use-first-closed")].status,
        StepStatus::Ready
    );
    assert_eq!(
        w.steps[index(&w, "use-first-closed")]
            .terminal
            .as_ref()
            .unwrap()
            .outcome,
        "use-first"
    );
    for slug in [
        "scan",
        "propose",
        "decide",
        "purchase",
        "place-and-bring-up",
        "prove",
    ] {
        assert!(!matches!(
            steps[index(&w, slug)].status,
            StepStatus::Ready | StepStatus::Active
        ));
    }
}

#[test]
fn needing_hardware_reaches_scan_and_none_ends_without_purchase() {
    let (w, steps) = stage(
        &["opened", "measure", "use-first"],
        &[("use-first", json!({"route":"scan"}))],
    );
    assert_eq!(steps[index(&w, "scan")].status, StepStatus::Ready);
    let (w, steps) = stage(
        &["opened", "measure", "use-first", "scan", "propose"],
        &[
            ("use-first", json!({"route":"scan"})),
            ("propose", json!({"recommendation":"none"})),
        ],
    );
    assert_eq!(steps[index(&w, "not-proposed")].status, StepStatus::Ready);
    assert_ne!(steps[index(&w, "decide")].status, StepStatus::Ready);
    assert_ne!(steps[index(&w, "purchase")].status, StepStatus::Ready);
}

#[test]
fn only_an_approved_candidate_reaches_purchase_and_other_decisions_end() {
    for (decision, terminal) in [
        (Some("approved"), None),
        (Some("declined"), Some("not-approved")),
        (Some("deferred"), Some("deferred")),
        (None, Some("not-approved")),
    ] {
        let (w, steps) = stage(
            &[
                "opened",
                "measure",
                "use-first",
                "scan",
                "propose",
                "decide",
            ],
            &[
                ("use-first", json!({"route":"scan"})),
                ("propose", json!({"recommendation":"candidate"})),
                (
                    "decide",
                    decision.map_or_else(|| json!({}), |d| json!({"decision":d})),
                ),
            ],
        );
        assert_eq!(
            steps[index(&w, "purchase")].status == StepStatus::Ready,
            decision == Some("approved")
        );
        if let Some(terminal) = terminal {
            assert_eq!(steps[index(&w, terminal)].status, StepStatus::Ready);
        }
    }
}

#[test]
fn decide_and_purchase_require_a_person_and_carry_no_agent_execution_block() {
    let w = spec();
    for slug in ["decide", "purchase"] {
        let step = &w.steps[index(&w, slug)];
        assert!(boss_jobs::human_only::declared(&step.metadata_defaults));
        assert!(step.agent.is_none());
        assert_eq!(
            step.selectors().authority_role.as_deref(),
            Some("platform-admin")
        );
        assert!(step.metadata_defaults["human_presentation"].is_object());
    }
}

#[test]
fn purchase_does_not_close_the_review_before_bring_up_and_remeasurement() {
    let metadata = [
        ("use-first", json!({"route":"scan"})),
        ("propose", json!({"recommendation":"candidate"})),
        ("decide", json!({"decision":"approved"})),
    ];
    let mut done = vec![
        "opened",
        "measure",
        "use-first",
        "scan",
        "propose",
        "decide",
        "purchase",
    ];
    let (w, steps) = stage(&done, &metadata);
    assert_eq!(
        steps[index(&w, "place-and-bring-up")].status,
        StepStatus::Ready
    );
    assert_ne!(steps[index(&w, "prove")].status, StepStatus::Ready);
    assert_ne!(steps[index(&w, "proved")].status, StepStatus::Ready);
    done.push("place-and-bring-up");
    let (w, steps) = stage(&done, &metadata);
    assert_eq!(steps[index(&w, "prove")].status, StepStatus::Ready);
    assert_ne!(steps[index(&w, "proved")].status, StepStatus::Ready);
    done.push("prove");
    let (w, steps) = stage(&done, &metadata);
    assert_eq!(steps[index(&w, "proved")].status, StepStatus::Ready);
}

#[test]
fn a_fresh_review_has_no_ready_terminal() {
    let (w, steps) = stage(&[], &[]);
    for (spec, step) in w.steps.iter().zip(&steps) {
        if spec.terminal.is_some() {
            assert!(
                !matches!(step.status, StepStatus::Ready | StepStatus::Completed),
                "{}",
                spec.title
            );
        }
    }
}

#[test]
fn candidates_are_structured_and_an_incomplete_candidate_cannot_finish() {
    let w = spec();
    let fields = &w.steps[index(&w, "propose")].fields;
    let candidate = json!({"rank":"1","specs":"measured hardware specs","price":"200.00",
        "total_cost":"250.00","currency":"USD","included_parts":"drives, NIC, power",
        "source_url":"https://example.invalid/fixture","read_at":"2026-11-16",
        "role":"build-node","expected_change":"one more placeable worker","placement":"estate fixture"});
    let complete = json!({"recommendation":"candidate","candidates":[candidate.clone()],
                          "balance_read":"ledger fixture receipt","rationale":"moves the measured constraint"});
    StepRegistry::validate_authored_fields(fields, &complete)
        .expect("a complete candidate is admissible");
    let mut incomplete = complete;
    incomplete["candidates"][0]
        .as_object_mut()
        .unwrap()
        .remove("source_url");
    let errors = StepRegistry::validate_authored_fields(fields, &incomplete).unwrap_err();
    assert!(
        errors.iter().any(|e| e.field == "candidates[0].source_url"),
        "{errors:?}"
    );
}

#[test]
fn the_protocol_is_viable_and_names_live_measurement_sources_without_a_literal_budget() {
    let w = spec();
    boss_jobs::workflow_lint::gate_active(&w).expect("a viable published protocol");
    let operations: toml::Value = toml::from_str(
        &std::fs::read_to_string(
            boss_testing::repo_root().join("infra/platform/stations/operations.toml"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        w.metadata["owner"].as_str(),
        operations["station"][0]["id"].as_str()
    );
    // The v1 key stays beside the owner while the department join
    // (boss_jobs::department::declared) still reads it: without it the
    // department pin failed this car's first gate (34a9e5f7).
    assert_eq!(w.metadata["department"].as_str(), Some("it"));
    let measure = w.steps[index(&w, "measure")].metadata_defaults["procedure"]
        .as_str()
        .unwrap();
    for source in ["/api/estate/", "REGIONS", "THIRDS", "gate", "dev-build"] {
        assert!(measure.contains(source), "missing source {source}");
    }
    let text = std::fs::read_to_string(
        boss_testing::repo_root().join("infra/platform/workflows/capacity-review.toml"),
    )
    .unwrap();
    assert!(
        !text.contains("1,000") && !text.contains("1000"),
        "balance must be read"
    );
}
