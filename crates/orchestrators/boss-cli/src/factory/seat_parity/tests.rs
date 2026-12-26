use super::*;
use serde_json::json;

const LEGACY: &str = "\
# the first row is the default
  alpha\tcodex sample-login prompt.md 120 alpha-terminal next
  beta claude executor-b prompt.md 30 -
";

fn executors() -> Vec<AgentRow> {
    [
        ("executor-a", vec!["sample-login".into()]),
        ("executor-b", vec![]),
    ]
    .into_iter()
    .map(|(id, aliases)| AgentRow {
        id: id.into(),
        aliases,
        display_name: id.into(),
        default_model: "example".into(),
        model_class: None,
        factory_rotation: false,
        role: None,
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        stations: vec![],
    })
    .collect()
}

fn revision_document() -> Value {
    json!({
        "revision": 1,
        "default_seat": "00000000-0000-0000-0000-000000000001",
        "seats": [
            {
                "id": "00000000-0000-0000-0000-000000000002",
                "name": "beta",
                "agent": "executor-b",
                "cli": "claude",
                "pause_seconds": 30,
                "pull": "manual",
                "interactive_twin": null
            },
            {
                "id": "00000000-0000-0000-0000-000000000001",
                "name": "alpha",
                "agent": "executor-a",
                "cli": "codex",
                "pause_seconds": 120,
                "pull": "next",
                "interactive_twin": "alpha-terminal"
            }
        ]
    })
}

fn compare(legacy: &str, document: Value) -> Result<usize> {
    let agents = executors();
    let revision = FactorySeatRevision::read(&document.to_string(), &agents)?;
    compare_tsv(legacy, &revision, &agents)
}

#[test]
fn factory_seat_parity_refuses_a_different_draft_receipt_or_incomplete_roster() {
    let revision = NonZeroU64::new(1).unwrap();
    let digest = "a".repeat(64);
    let mut receipt = json!({
        "revision": revision,
        "digest": digest,
        "document": revision_document()
    });
    assert!(draft_document(&receipt, revision, &digest).is_ok());
    assert!(draft_document(&receipt, revision, &"b".repeat(64)).is_err());
    receipt["document"]["revision"] = json!(2);
    assert!(draft_document(&receipt, revision, &digest).is_err());
    assert!(complete_roster(json!({"data": executors(), "total": 3})).is_err());
    assert!(complete_roster(json!({"data": [], "total": 0})).is_err());
    assert!(complete_roster(json!(false)).is_err());
}

#[test]
fn factory_seat_parity_matches_aliases_by_identity_and_uses_the_explicit_default() {
    assert_eq!(compare(LEGACY, revision_document()).unwrap(), 2);
    let legacy = LEGACY.replace("30 -", "30 - - login # legacy comment");
    assert_eq!(compare(&legacy, revision_document()).unwrap(), 2);
}

#[test]
fn factory_seat_parity_checks_every_shared_field_without_disclosing_values() {
    for (legacy_value, other_value, field) in [
        ("codex", "claude", "cli"),
        ("sample-login", "executor-b", "agent"),
        ("120", "121", "pause_seconds"),
        ("next", "-", "pull"),
        ("alpha-terminal", "-", "interactive_twin"),
    ] {
        let legacy = LEGACY.replace(legacy_value, other_value);
        let error = compare(&legacy, revision_document())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("TSV line 2 differs in {field}")),
            "{error}"
        );
        for private in [legacy_value, other_value, "sample-login", "alpha-terminal"] {
            if private == "-" {
                continue;
            }
            assert!(!error.contains(private), "{error}");
        }
    }
}

#[test]
fn factory_seat_parity_checks_membership_uniqueness_and_default() {
    let renamed = LEGACY.replace("beta claude", "replacement claude");
    let error = compare(&renamed, revision_document())
        .unwrap_err()
        .to_string();
    assert!(error.contains("TSV line 3 is missing from the revision"));
    assert!(error.contains("revision seat 1 is missing from the TSV"));

    let duplicate = LEGACY.replace("beta claude", "alpha claude");
    assert!(
        compare(&duplicate, revision_document())
            .unwrap_err()
            .to_string()
            .contains("TSV line 3 repeats a seat name")
    );

    let mut document = revision_document();
    document["default_seat"] = document["seats"][0]["id"].clone();
    let error = compare(LEGACY, document).unwrap_err().to_string();
    assert!(error.contains("TSV first seat differs in default_seat"));
}

#[test]
fn factory_seat_parity_refuses_unreadable_or_unrepresentable_input() {
    for legacy in [
        "# empty\n",
        "broken",
        "alpha codex sample-login prompt.md NaN alpha-terminal next",
    ] {
        assert!(compare(legacy, revision_document()).is_err());
    }
    let legacy = LEGACY.replace("30 -", "30 - - credits");
    let error = compare(&legacy, revision_document())
        .unwrap_err()
        .to_string();
    assert!(error.contains("TSV line 3 has a billing setting outside the revision"));

    let mut agents = executors();
    agents[1].aliases.push("sample-login".into());
    let revision = FactorySeatRevision::read(&revision_document().to_string(), &agents).unwrap();
    let error = compare_tsv(LEGACY, &revision, &agents)
        .unwrap_err()
        .to_string();
    assert!(error.contains("TSV line 2 has an unknown or ambiguous agent"));
    assert!(!error.contains("sample-login"));
}
