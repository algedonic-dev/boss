use boss_jobs::agents::AgentRow;
use boss_jobs::factory_seats::{DocumentFault, FactorySeatRevision, SeatRevisionError};
use serde_json::error::Category;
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
            {"id": FIRST, "name": "fixture-a", "agent": "agent-fixture-a", "cli": "codex", "pause_seconds": 60, "pull": "manual", "interactive_twin": "fixture-a-tui"},
            {"id": SECOND, "name": "fixture-b", "agent": "agent-fixture-b", "cli": "claude", "pause_seconds": 0, "pull": "next", "interactive_twin": null}
        ]
    })
}

fn read(value: &Value) -> Result<FactorySeatRevision, SeatRevisionError> {
    FactorySeatRevision::read(&value.to_string(), &agents())
}

fn fault(document: &str) -> DocumentFault {
    match FactorySeatRevision::read(document, &agents()) {
        Err(SeatRevisionError::InvalidDocument(fault)) => fault,
        other => panic!("the document must be refused at its boundary: {other:?}"),
    }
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
    assert!(matches!(
        read(&document),
        Err(SeatRevisionError::InvalidDocument(_))
    ));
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
        assert!(matches!(
            read(&document),
            Err(SeatRevisionError::InvalidDocument(_))
        ));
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

// 6384ea44: seats.tsv column 6 names the interactive session that signs as
// the seat's agent and is never started beside it (dev-session.sh twin_of,
// join_twin). A revision that cannot carry it loses the exclusion at cutover,
// so every seat states its twin, or null for none, and never by omission.
#[test]
fn a_revision_states_each_seats_interactive_twin_or_none() {
    let read_back = read(&revision()).unwrap();
    assert_eq!(
        read_back.seat_named("fixture-a").unwrap().interactive_twin,
        Some("fixture-a-tui".to_string())
    );
    assert_eq!(read_back.default_seat().interactive_twin, None);

    let mut document = revision();
    document["seats"][1]
        .as_object_mut()
        .unwrap()
        .remove("interactive_twin");
    assert!(matches!(
        read(&document),
        Err(SeatRevisionError::InvalidDocument(_))
    ));
}

#[test]
fn a_twin_is_a_session_name_no_other_seat_or_twin_holds() {
    for name in ["fixture\u{200b}", "fixture/a", "fixture:a", "-fixture", ""] {
        let mut document = revision();
        document["seats"][0]["interactive_twin"] = json!(name);
        let error = read(&document).expect_err("twin must be refused");
        assert_eq!(
            error,
            SeatRevisionError::InvalidTwin {
                seat: seat_id(FIRST)
            }
        );
        assert!(error.to_string().contains("interactive_twin"));
    }

    // Seat and twin names are tmux sessions on one pod: a twin that is
    // another seat's name, its own seat's name, or another seat's twin
    // would make the exclusion compare a session with itself.
    for (seat, twin) in [(0, "fixture-b"), (0, "fixture-a"), (1, "fixture-a-tui")] {
        let mut document = revision();
        document["seats"][seat]["interactive_twin"] = json!(twin);
        let id = document["seats"][seat]["id"].as_str().unwrap().to_owned();
        let error = read(&document).expect_err("colliding twin must be refused");
        assert_eq!(
            error,
            SeatRevisionError::DuplicateTwin { seat: seat_id(&id) }
        );
        assert!(!error.to_string().contains(twin));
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
    assert!(matches!(
        read(&positional),
        Err(SeatRevisionError::InvalidDocument(_))
    ));
}

#[test]
fn a_revision_requires_a_json_object_for_each_seat() {
    const PROBE: &str = "fixture-positional-row";
    let mut document = revision();
    document["seats"][1] = json!([SECOND, PROBE, "agent-fixture-b", "claude", 0, "next", null]);

    let found = fault(&serde_json::to_string_pretty(&document).unwrap());
    assert_eq!(found.category, Category::Data);
    assert_eq!(found.field.as_deref(), Some("seats[1]"));
    assert!(found.line > 1);
    assert!(found.column > 0);

    let error = SeatRevisionError::InvalidDocument(found);
    assert!(!error.to_string().contains(PROBE));
    assert!(!format!("{error:?}").contains(PROBE));
}

// 8329351c: mutation showed the reader's nil, zero and top-level unknown
// refusals could each be removed with every test still passing.
#[test]
fn a_revision_refuses_a_nil_seat_id_and_names_its_place() {
    let mut document = revision();
    document["seats"][1]["id"] = json!(Uuid::nil());
    assert_eq!(
        read(&document).unwrap_err(),
        SeatRevisionError::NilId { index: 1 }
    );
}

#[test]
fn a_revision_refuses_number_zero() {
    let mut document = revision();
    document["revision"] = json!(0);
    let fault = fault(&document.to_string());
    assert_eq!(fault.category, Category::Data);
    assert_eq!(fault.field.as_deref(), Some("revision"));
}

#[test]
fn a_revision_refuses_an_unknown_top_level_field() {
    let mut document = revision();
    document["published"] = json!(true);
    let fault = fault(&document.to_string());
    assert_eq!(fault.category, Category::Data);
    assert_eq!(fault.field, None);
}

// 70bf4ac9: every parse failure printed one bare line, so the reader of a
// refused start had to re-derive the cause. Serde's own text stays out
// because it quotes the document; a position and a schema name cannot.
#[test]
fn a_refused_document_names_its_position_and_field_but_never_a_value() {
    const PROBE: &str = "value-probe";
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut document = revision();
        change(&mut document);
        serde_json::to_string_pretty(&document).unwrap()
    };
    let whole = changed(&|_| {});
    let cases = [
        (
            whole.replacen("\"cli\"", "\"pull\": \"manual\", \"cli\"", 1),
            Category::Data,
            Some("seats[0].pull"),
        ),
        (
            changed(&|d| d["seats"][1]["pause_seconds"] = json!(PROBE)),
            Category::Data,
            Some("seats[1].pause_seconds"),
        ),
        (
            changed(&|d| d["seats"][0]["cli"] = json!(PROBE)),
            Category::Data,
            Some("seats[0].cli"),
        ),
        (
            changed(&|d| d["seats"][0]["id"] = json!(PROBE)),
            Category::Data,
            Some("seats[0].id"),
        ),
        // An undeclared key is the document's own text, so only its place shows.
        (
            changed(&|d| d["seats"][1][PROBE] = json!(PROBE)),
            Category::Data,
            Some("seats[1]"),
        ),
        (changed(&|d| d[PROBE] = json!(PROBE)), Category::Data, None),
        (format!("[\"{PROBE}\"]"), Category::Data, None),
        (format!("{whole} {PROBE}"), Category::Syntax, None),
        (
            whole.replacen("fixture-a", PROBE, 1)[..whole.len() - 4].to_owned(),
            Category::Eof,
            None,
        ),
    ];
    for (document, category, field) in cases {
        let found = fault(&document);
        assert_eq!(
            (found.category, found.field.as_deref()),
            (category, field),
            "{document}"
        );
        assert!((1..=document.lines().count()).contains(&found.line));
        let error = SeatRevisionError::InvalidDocument(found.clone());
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains(PROBE), "{text}");
        }
        let place = format!("line {} column {}", found.line, found.column);
        assert!(error.to_string().contains(&place));
        assert!(field.is_none_or(|field| error.to_string().contains(field)));
    }

    // Every required field is named when it is absent, so a field added to
    // the schema cannot be left out of the names a refusal may repeat.
    let document = revision();
    for (parent, prefix) in [("", ""), ("/seats/1", "seats[1].")] {
        for name in document
            .pointer(parent)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
        {
            let mut without = document.clone();
            let holder = without.pointer_mut(parent).unwrap();
            holder.as_object_mut().unwrap().remove(name);
            let found = fault(&without.to_string());
            assert_eq!(found.field, Some(format!("{prefix}{name}")));
        }
    }

    let positioned = fault("{\n  \"revision\": true}");
    assert_eq!((positioned.line, positioned.column), (2, 18));
}
