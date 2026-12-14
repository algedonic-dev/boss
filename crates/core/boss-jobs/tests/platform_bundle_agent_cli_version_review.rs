//! The weekly agent CLI version review is protocol data, and it reads the
//! ONE pin the managed-agent image is built from (backlog be33c405).
//!
//! On 2026-11-10 the dev pod's Codex stopped mid-session: the API refused
//! "The 'gpt-6.1-sol' model requires a newer version of Codex" against an
//! installed codex-cli nobody had compared with a release in weeks. The
//! review this file pins turns that into a filed item a week ahead. Its
//! procedure names the registry row, never a version: a version typed
//! into the procedure would be the second copy CLAUDE.md §9a refuses.
use boss_core::job::{JobId, Step, StepId, StepStatus, Subject};
use boss_jobs::registry::{WorkflowSpec, materialize_steps, platform_bundle_path, reevaluate};
use boss_jobs::seed_loader::load_workflows;
use serde_json::{Value, json};

const KIND: &str = "agent-cli-version-review";
const PIN_ROW: &str = "infra/platform/agent-controllers/codex-exec.toml";
/// Gemini runs only on the dev pod, so its pin is a row of the pod's own
/// CLI home rather than an image's controller row (backlog be33c405).
const GEMINI_PIN_ROW: &str = "infra/dev/cli/gemini-cli.toml";

fn spec() -> WorkflowSpec {
    load_workflows(platform_bundle_path())
        .unwrap()
        .into_iter()
        .find(|w| w.kind == KIND)
        .expect("agent-cli-version-review ships as registry data")
}

fn index(w: &WorkflowSpec, slug: &str) -> usize {
    w.steps
        .iter()
        .position(|s| s.title == slug)
        .unwrap_or_else(|| panic!("missing {slug}"))
}

fn stage(done: &[&str], metadata: &[(&str, Value)]) -> (WorkflowSpec, Vec<Step>) {
    let w = spec();
    let subject = Subject::new("custom", "agent-cli-versions");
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

fn terminal(w: &WorkflowSpec, slug: &str) -> String {
    w.steps[index(w, slug)]
        .terminal
        .as_ref()
        .unwrap_or_else(|| panic!("{slug} is a terminal"))
        .outcome
        .clone()
}

#[test]
fn a_current_pin_ends_current_and_a_pin_behind_its_release_ends_behind() {
    for (route, open, shut) in [
        ("current", "current", "behind"),
        ("behind", "behind", "current"),
    ] {
        let (w, steps) = stage(
            &["opened", "compare"],
            &[("compare", json!({ "route": route }))],
        );
        assert_eq!(steps[index(&w, open)].status, StepStatus::Ready, "{route}");
        assert_ne!(steps[index(&w, shut)].status, StepStatus::Ready, "{route}");
        assert_eq!(terminal(&w, open), open);
    }
    let (w, steps) = stage(&["opened"], &[]);
    assert_eq!(steps[index(&w, "compare")].status, StepStatus::Ready);
    for slug in ["current", "behind"] {
        assert_ne!(steps[index(&w, slug)].status, StepStatus::Ready, "{slug}");
    }
}

#[test]
fn the_comparison_reads_the_image_pin_and_types_no_version_of_its_own() {
    let w = spec();
    let compare = &w.steps[index(&w, "compare")];
    let procedure = compare.metadata_defaults["procedure"]
        .as_str()
        .expect("compare carries its procedure");
    for named in [
        PIN_ROW,
        "required_binary_version",
        "npm view @openai/codex version",
        "app-server daemon version",
        "boss job file",
    ] {
        assert!(procedure.contains(named), "the procedure names {named}");
    }
    // The row the procedure names is the row the image build reads
    // (infra/agent/image-witness.py), so the two cannot disagree.
    let witness =
        std::fs::read_to_string(boss_testing::repo_root().join("infra/agent/image-witness.py"))
            .expect("read the image witness");
    assert!(witness.contains("agent-controllers/codex-exec.toml"));
    assert!(boss_testing::repo_root().join(PIN_ROW).is_file());
    let typed = procedure
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find(|word| word.split('.').filter(|p| !p.is_empty()).count() >= 3);
    assert_eq!(
        typed, None,
        "a version typed into the procedure is a second copy of the pin"
    );
    assert!(
        compare.agent.is_some(),
        "an agent works the weekly comparison"
    );
    assert_eq!(compare.metadata_defaults["human_only"], json!(false));
}

/// Gemini's pin is ONE exact version, spelled as `gemini --version`
/// prints it, so a comparison is string equality and nothing strips a
/// prefix (the codex row spells `codex-cli X.Y.Z` for the same reason).
/// A missing row, a missing key or a range like `latest` or `^0.62`
/// fails here, at the gate: an unpinned Gemini is refused, never read as
/// "install whatever npm answers". The review that compares it names the
/// row and still types no version (the test above).
#[test]
fn the_gemini_pin_is_one_exact_version_the_weekly_review_reads() {
    let path = boss_testing::repo_root().join(GEMINI_PIN_ROW);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{GEMINI_PIN_ROW} is the Gemini pin and is readable: {e}"));
    let row: toml::Table =
        toml::from_str(&text).unwrap_or_else(|e| panic!("{GEMINI_PIN_ROW} parses: {e}"));
    let pinned = row
        .get("required_binary_version")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| panic!("{GEMINI_PIN_ROW} names required_binary_version as a string"));
    let exact = regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").expect("pattern");
    assert!(
        exact.is_match(pinned),
        "the Gemini pin {pinned:?} is one exact version, as `gemini --version` prints it"
    );

    let w = spec();
    let procedure = w.steps[index(&w, "compare")].metadata_defaults["procedure"]
        .as_str()
        .expect("compare carries its procedure");
    for named in [
        GEMINI_PIN_ROW,
        "npm view @google/gemini-cli version",
        "gemini --version",
    ] {
        assert!(procedure.contains(named), "the procedure names {named}");
    }
    assert!(
        !procedure.contains("no pin row"),
        "the procedure no longer says Gemini is unpinned"
    );
}
