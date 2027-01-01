use super::*;
use chrono::TimeZone;
use serde_json::json;

fn fact_time() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap()
}

#[test]
fn legacy_declarations_keep_their_separate_eligibility_and_assurance_meanings() {
    for value in [json!(true), json!(" True ")] {
        let requirement = Requirement::read(&json!({"human_only": value})).unwrap();
        assert!(requirement.legacy_requires_presence());
        assert_eq!(requirement, Requirement::LegacyHuman);
    }
    for value in [json!(false), json!("false")] {
        let requirement = Requirement::read(&json!({"human_only": value})).unwrap();
        assert_eq!(requirement, Requirement::ExplicitlyUnrestricted);
    }
    assert_eq!(Requirement::read(&json!({})).unwrap(), Requirement::Absent);
    let requirement = Requirement::read(&json!({
        "actor_requirements": {"schema": 1, "predicate": "actor.human == true"}
    }))
    .unwrap();
    assert!(!requirement.legacy_requires_presence());
}

#[test]
fn declaration_rejects_unavailable_symbols_helpers_versions_and_conflicts() {
    for predicate in [
        "actor.certified == true",
        "some_helper()",
        "actor.human == 1",
        "true",
    ] {
        assert!(
            Requirement::read(&json!({
                "actor_requirements": {"schema": 1, "predicate": predicate}
            }))
            .is_err(),
            "{predicate}"
        );
    }
    for metadata in [
        json!({"actor_requirements": {"schema": 2, "predicate": "actor.human"}}),
        json!({"actor_requirements": {"schema": 1, "predicate": "actor.human"}, "human_only": false}),
        json!({"actor_requirements": {"schema": 1, "predicate": "actor.human", "extra": true}}),
    ] {
        assert!(Requirement::read(&metadata).is_err(), "{metadata}");
    }
}

#[test]
fn incomplete_or_expired_authoritative_evidence_cannot_grant_a_predicate() {
    let now = fact_time();
    let requirement = Requirement::read(&json!({
        "actor_requirements": {"schema": 1, "predicate": "NOT actor.human OR actor.human"}
    }))
    .unwrap();
    assert_eq!(
        requirement.decide(&HumanEvidence::Unavailable(FactGap::AmbiguousIdentity), now),
        Eligibility::Unknown(FactGap::AmbiguousIdentity)
    );

    let snapshot = FactSnapshot {
        canonical_actor: "emp-alice".into(),
        basis: "people and agents registry at read time".into(),
        observed_at: now,
        valid_until: Some(now),
        human: true,
    };
    assert_eq!(
        requirement.decide(&HumanEvidence::Resolved(snapshot), now),
        Eligibility::Unknown(FactGap::StaleSnapshot)
    );
}

#[test]
fn complete_authoritative_snapshots_judge_the_same_typed_predicate() {
    let now = fact_time();
    let requirement = Requirement::read(&json!({
        "actor_requirements": {"schema": 1, "predicate": "actor.human AND NOT false"}
    }))
    .unwrap();
    for (actor, human, expected) in [
        ("emp-alice", true, Eligibility::Eligible),
        ("agent-codex", false, Eligibility::Ineligible),
    ] {
        let evidence = HumanEvidence::Resolved(FactSnapshot {
            canonical_actor: actor.into(),
            basis: "people and agents registry at read time".into(),
            observed_at: now,
            valid_until: None,
            human,
        });
        assert_eq!(requirement.decide(&evidence, now), expected);
        assert_eq!(requirement.decide(&evidence, now), expected);
    }
}
