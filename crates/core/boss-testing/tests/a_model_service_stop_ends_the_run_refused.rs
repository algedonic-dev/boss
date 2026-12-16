//! A model-service stop ends the run `refused`, and every document a
//! run or a drain reads says the two acts that take (design 5c50b254
//! D1/D3, item dd8d04d3).
//!
//! `boss dispatch <run> --report` does NOT end a run: on a run whose
//! `building` has no `result` it writes the report and prints
//! `no_terminal_line` (crates/orchestrators/boss-cli/src/dispatch.rs),
//! which asks for the step completion with `result=refused`. The rule
//! `a-refused-run-returns-its-step-to-its-station` fires only on that
//! refused ending, so a drain that runs the report alone leaves the step
//! claimed by an open run until the death clock — the stranding
//! dd49f300 measured. Review cf4fcc29 of car 9e2114c5 found both drain
//! documents saying the report alone ended the run (F1), and the tenant
//! builder told to write `--report` itself, against its own rules 9 and
//! 11, which leave that write to whoever records its handback (F2).

use boss_testing::repo_root;

const DOCUMENTS: &str = "infra/platform/documents";
const DRAINS: [&str; 2] = ["infra/dev/drain.md", "infra/dev/factory-drain.md"];
const TENANT_BUILDER: &str = "infra/platform/documents/tenant-builder-rules.md";

fn read(path: &str) -> String {
    std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The blank-line-separated paragraph of `text` that carries design
/// 5c50b254's model-service-stop rule.
fn stop_paragraph(path: &str, text: &str) -> String {
    text.split("\n\n")
        .find(|p| p.contains("model-service stop") && p.contains("5c50b254"))
        .unwrap_or_else(|| panic!("{path} carries no model-service-stop paragraph (5c50b254)"))
        .to_string()
}

#[test]
fn every_executor_profile_says_what_a_model_service_stop_does() {
    // Derived from the directory, so a new profile cannot miss the rule:
    // every `*-rules.md` but the coordinator's, which no workflow row
    // names as a step's executor profile.
    let profiles: Vec<String> = std::fs::read_dir(repo_root().join(DOCUMENTS))
        .unwrap_or_else(|e| panic!("{DOCUMENTS}: {e}"))
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with("-rules.md") && n != "coordinator-rules.md")
        .collect();
    assert!(
        profiles.len() >= 5,
        "{DOCUMENTS} holds the five executor profiles, read {profiles:?}"
    );
    for name in profiles {
        let path = format!("{DOCUMENTS}/{name}");
        let text = read(&path);
        assert!(
            text.contains("model-service stop") && text.contains("refused"),
            "{path} must say a model-service stop ends the run refused (5c50b254 D1)"
        );
    }
}

#[test]
fn a_drain_reports_the_stop_and_then_ends_the_building_refused() {
    for path in DRAINS {
        let para = stop_paragraph(path, &read(path));
        let report = para
            .find("--report")
            .unwrap_or_else(|| panic!("{path}: the stop is reported through --report: {para}"));
        let refused = para.find("result=refused").unwrap_or_else(|| {
            panic!(
                "{path}: --report alone leaves building open; the paragraph must name \
                 the building's result=refused (review cf4fcc29 F1): {para}"
            )
        });
        assert!(
            report < refused,
            "{path}: report first, so the returned step carries the report: {para}"
        );
    }
}

#[test]
fn a_tenant_builder_hands_the_stop_back_and_its_recorder_reports_it() {
    let text = read(TENANT_BUILDER);
    let para = stop_paragraph(TENANT_BUILDER, &text);
    assert!(
        !para.contains("boss dispatch"),
        "{TENANT_BUILDER}: rule 11 allows a tenant builder only step completions, so \
         the --report write is its recorder's (rule 9; review cf4fcc29 F2): {para}"
    );
    assert!(
        para.contains("handback") && para.contains("result=refused"),
        "{TENANT_BUILDER}: the refusal text rides the handback and building ends \
         result=refused: {para}"
    );
    // Rule 10's content starts at column 4, so its continuation does too,
    // or CommonMark ends the list item there (review cf4fcc29 N1).
    assert!(
        para.starts_with("    **"),
        "{TENANT_BUILDER}: the paragraph sits inside rule 10, indented four spaces: {para}"
    );
}
