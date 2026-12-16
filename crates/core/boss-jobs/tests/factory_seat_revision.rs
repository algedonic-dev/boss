use boss_jobs::agents::AgentRow;
use boss_jobs::factory_seats::{FactorySeatRevision, SeatRevisionError};
use serde_json::{Value, json};
use uuid::Uuid;

const FIRST: &str = "00000000-0000-0000-0000-000000000001";
const SECOND: &str = "00000000-0000-0000-0000-000000000002";

fn seat_id(raw: &str) -> Uuid {
    Uuid::parse_str(raw).unwrap()
}

fn agents() -> Vec<AgentRow> {
    [
        ("agent-fixture-a", "legacy-a"),
        ("agent-fixture-b", "legacy-b"),
    ]
    .into_iter()
    .map(|(id, alias)| AgentRow {
        factory_rotation: false,
        id: id.into(),
        display_name: id.into(),
        default_model: "fixture-model".into(),
        model_class: None,
        role: None,
        department: None,
        hourly_budget_usd_micros: None,
        max_concurrent_runs: None,
        aliases: vec![alias.into()],
        stations: vec![],
    })
    .collect()
}

fn revision() -> Value {
    json!({
        "revision": 3,
        "default_seat": SECOND,
        "seats": [
            {"id": FIRST, "name": "fixture-a", "agent": "agent-fixture-a", "cli": "codex", "pause_seconds": 60, "pull": "manual"},
            {"id": SECOND, "name": "fixture-b", "agent": "agent-fixture-b", "cli": "claude", "pause_seconds": 0, "pull": "next"}
        ]
    })
}

fn read(value: &Value) -> Result<FactorySeatRevision, SeatRevisionError> {
    FactorySeatRevision::read(&value.to_string(), &agents())
}

#[test]
fn a_revision_selects_its_explicit_default_and_keeps_identity_across_a_rename() {
    let mut document = revision();
    let original = read(&document).unwrap();
    assert_eq!(original.revision(), 3);
    assert_eq!(original.default_seat().id, seat_id(SECOND));
    assert_eq!(original.default_seat().pause_seconds, 0);
    assert_eq!(
        original.seat_named("fixture-a").unwrap().agent,
        "agent-fixture-a"
    );

    document["revision"] = json!(4);
    document["seats"][1]["name"] = json!("renamed-fixture");
    let renamed = read(&document).unwrap();
    assert_eq!(renamed.revision(), 4);
    assert_eq!(renamed.default_seat().id, original.default_seat().id);
    assert_eq!(renamed.default_seat().agent, original.default_seat().agent);
    assert!(renamed.seat_named("fixture-b").is_none());
    assert_eq!(
        renamed.seat_named("renamed-fixture"),
        Some(renamed.default_seat())
    );
}

#[test]
fn missing_or_unresolved_default_never_falls_back_to_the_first_row() {
    let mut document = revision();
    document["default_seat"] = json!("00000000-0000-0000-0000-000000000003");
    assert_eq!(
        read(&document).unwrap_err(),
        SeatRevisionError::UnknownDefault
    );
    document.as_object_mut().unwrap().remove("default_seat");
    assert_eq!(
        read(&document).unwrap_err(),
        SeatRevisionError::InvalidDocument
    );
}

#[test]
fn a_revision_refuses_duplicate_seats_names_and_executor_bindings() {
    for (field, duplicate, expected) in [
        (
            "id",
            FIRST,
            SeatRevisionError::DuplicateId {
                seat: seat_id(FIRST),
            },
        ),
        (
            "name",
            "fixture-a",
            SeatRevisionError::DuplicateName {
                seat: seat_id(SECOND),
            },
        ),
        (
            "agent",
            "agent-fixture-a",
            SeatRevisionError::DuplicateAgent {
                seat: seat_id(SECOND),
            },
        ),
    ] {
        let mut document = revision();
        document["seats"][1][field] = json!(duplicate);
        assert_eq!(read(&document).unwrap_err(), expected);
    }
}

#[test]
fn only_an_unambiguous_canonical_registered_executor_can_bind_a_seat() {
    let mut document = revision();
    for agent in ["missing-agent", "legacy-a"] {
        document["seats"][1]["agent"] = json!(agent);
        assert_eq!(
            read(&document).unwrap_err(),
            SeatRevisionError::InvalidAgent {
                seat: seat_id(SECOND)
            }
        );
    }
    let mut registered = agents();
    registered[0].aliases.push("agent-fixture-b".into());
    let error = FactorySeatRevision::read(&revision().to_string(), &registered).unwrap_err();
    assert_eq!(
        error,
        SeatRevisionError::InvalidAgent {
            seat: seat_id(SECOND)
        }
    );
    assert!(!error.to_string().contains("agent-fixture-b"));
}

#[test]
fn a_seat_refuses_behavior_fields_and_unsupported_cli_and_pull_values() {
    for (field, value) in [
        ("prompt", "irrelevant"),
        ("drain_document", "irrelevant"),
        ("cli", "shell"),
        ("pull", "other"),
    ] {
        let mut document = revision();
        document["seats"][0][field] = json!(value);
        assert_eq!(
            read(&document).unwrap_err(),
            SeatRevisionError::InvalidDocument
        );
    }
}

#[test]
fn a_revision_refuses_names_outside_the_factory_seat_slug() {
    let mut document = revision();
    document["seats"][1]["name"] = json!("2-fixture");
    assert!(read(&document).is_ok());

    for name in [
        "fixture\u{200b}",
        "fixture/a",
        "fixture:a",
        "-fixture",
        "Fixture",
    ] {
        document["seats"][1]["name"] = json!(name);
        let error = read(&document).expect_err("name must be refused");
        assert_eq!(
            error,
            SeatRevisionError::InvalidName {
                seat: seat_id(SECOND)
            }
        );
        assert!(error.to_string().contains("name"));
        assert!(!error.to_string().contains(name));
    }
}

#[test]
fn a_revision_bounds_pause_before_it_can_select_a_seat() {
    let mut document = revision();
    for pause in [0, 60, 600, 3_600] {
        document["seats"][0]["pause_seconds"] = json!(pause);
        assert!(read(&document).is_ok());
    }
    for pause in [3_601, u64::MAX] {
        document["seats"][0]["pause_seconds"] = json!(pause);
        let error = read(&document).expect_err("pause must be refused");
        let message = error.to_string();
        assert!(message.contains(FIRST));
        assert!(message.contains("pause_seconds"));
        assert!(!message.contains(&pause.to_string()));
    }
}

#[test]
fn a_revision_requires_a_json_object_at_the_document_boundary() {
    let document = revision();
    let positional = json!([
        document["revision"],
        document["default_seat"],
        document["seats"]
    ]);
    assert_eq!(
        read(&positional).unwrap_err(),
        SeatRevisionError::InvalidDocument
    );
}
