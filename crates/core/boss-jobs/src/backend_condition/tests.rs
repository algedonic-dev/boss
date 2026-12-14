use super::*;
use chrono::{TimeZone, Utc};

fn at(seconds: i64) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(seconds, 0).unwrap()
}

fn binding(actor: &str, account: &str) -> Binding {
    Binding::new(actor, account, "harness", "generation-1").unwrap()
}

fn scope(bindings: impl IntoIterator<Item = Binding>) -> BindingScope {
    BindingScope::new(bindings).unwrap()
}

fn projection(bindings: impl IntoIterator<Item = Binding>) -> Projection {
    Projection::new(scope(bindings))
}

fn observation(binding: &Binding, revision: u64, condition: Condition) -> Observation {
    Observation::new(fact(binding, revision, condition)).unwrap()
}

fn fact(binding: &Binding, revision: u64, condition: Condition) -> ObservationFact {
    ObservationFact {
        id: uuid::Uuid::from_u128(revision as u128),
        binding: binding.clone(),
        revision,
        condition,
        reason: "provider-observation".into(),
        evidence: Evidence::new(uuid::Uuid::from_u128(100), "a".repeat(64)).unwrap(),
        observer: "automation:backend-observer".into(),
        observer_generation: "observer-generation-1".into(),
        observed_at: at(100),
        valid_until: at(200),
        retry_at: Some(at(150)),
    }
}

#[test]
fn retained_replay_preserves_the_original_and_qualifies_it_at_read_time() {
    let b = binding("agent-codex", "account-a");
    let old = observation(&b, 1, Condition::Exhausted);
    let next = observation(&b, 2, Condition::Usable);
    let old_bytes = serde_json::to_vec(&old).unwrap();
    let next_bytes = serde_json::to_vec(&next).unwrap();
    let retained = Projection::replay_retained(
        scope([b.clone()]),
        [Ok(old_bytes.as_slice()), Ok(next_bytes.as_slice())],
    )
    .unwrap();
    assert_eq!(
        retained,
        Projection::replay(scope([b.clone()]), [old, next.clone()]).unwrap()
    );
    let expired = retained.read(&b, at(200));
    assert_eq!(expired.condition, Condition::Unknown);
    assert_eq!(expired.observation, Some(next));
    assert!(Projection::replay_retained(scope([b]), [Ok(next_bytes.as_slice())]).is_err());
}

#[test]
fn unread_or_malformed_retained_facts_cannot_be_filtered_out_by_scope() {
    let selected = binding("agent-codex", "account-a");
    let excluded = binding("agent-claude", "account-b");
    let source = serde_json::to_value(observation(&excluded, 1, Condition::Usable)).unwrap();
    let excluded_bytes = serde_json::to_vec(&source).unwrap();
    let retained =
        Projection::replay_retained(scope([selected.clone()]), [Ok(excluded_bytes.as_slice())])
            .unwrap();
    assert_eq!(
        retained.read(&selected, at(150)).condition,
        Condition::Unknown
    );

    for (path, replacement) in [
        ("/schema", serde_json::json!(2)),
        ("/binding/actor", serde_json::json!("alias@example.org")),
        ("/evidence/sha256", serde_json::json!("unverified")),
        ("/revision", serde_json::json!(0)),
    ] {
        let mut malformed = source.clone();
        *malformed.pointer_mut(path).unwrap() = replacement;
        let bytes = serde_json::to_vec(&malformed).unwrap();
        assert!(
            Projection::replay_retained(scope([selected.clone()]), [Ok(bytes.as_slice())]).is_err()
        );
    }
    assert!(
        Projection::replay_retained(scope([selected.clone()]), [Err("retained read failed")])
            .is_err()
    );
    let mut oversized = excluded_bytes;
    oversized.extend(std::iter::repeat_n(b' ', 8192));
    assert!(Projection::replay_retained(scope([selected]), [Ok(oversized.as_slice())]).is_err());
}

fn audit_row(audit_id: i64, event_id: Uuid, raw_payload: &[u8]) -> ObservationAuditRow<'_> {
    ObservationAuditRow {
        audit_id,
        event_id,
        source: "jobs",
        kind: BACKEND_CONDITION_OBSERVED,
        raw_payload,
    }
}

#[test]
fn audited_replay_reuses_exact_binding_history_and_accepts_sequence_gaps() {
    let selected = binding("agent-codex", "account-a");
    let excluded = binding("agent-claude", "account-b");
    let stopped = observation(&selected, 1, Condition::Exhausted);
    let recovered = observation(&selected, 2, Condition::Usable);
    let other = observation(&excluded, 1, Condition::Unavailable);
    let stop_payload = serde_json::to_vec(&stopped).unwrap();
    let other_payload = serde_json::to_vec(&other).unwrap();
    let recovered_payload = serde_json::to_vec(&recovered).unwrap();

    let replayed = Projection::replay_audited(
        scope([selected.clone()]),
        [
            Ok(audit_row(3, Uuid::from_u128(30), &stop_payload)),
            Ok(audit_row(6, Uuid::from_u128(60), &other_payload)),
            Ok(audit_row(10, Uuid::from_u128(100), &recovered_payload)),
        ],
    )
    .unwrap();

    assert_eq!(
        replayed,
        Projection::replay(scope([selected.clone()]), [stopped, recovered.clone()]).unwrap()
    );
    let transition = replayed.latest_transition(&selected).unwrap();
    assert_eq!(transition.kind, ConditionTransitionKind::Recovered);
    assert_eq!(transition.observation, recovered);
    assert_eq!(
        replayed.read(&excluded, at(120)).reason,
        "binding-outside-scope"
    );
}

#[test]
fn audited_replay_rejects_unread_or_misbound_rows_before_scope_selection() {
    let selected = binding("agent-codex", "account-a");
    let excluded = binding("agent-claude", "account-b");
    let observation = observation(&excluded, 1, Condition::Usable);
    let payload = serde_json::to_vec(&observation).unwrap();
    let row = audit_row(3, Uuid::from_u128(30), &payload);
    let bad_rows = [
        (
            ObservationAuditRow {
                source: "worker",
                ..row
            },
            "backend observation audit source or kind is invalid",
        ),
        (
            ObservationAuditRow {
                kind: "jobs.other.recorded",
                ..row
            },
            "backend observation audit source or kind is invalid",
        ),
        (
            ObservationAuditRow {
                event_id: Uuid::nil(),
                ..row
            },
            "backend observation audit identity is missing",
        ),
        (
            ObservationAuditRow { audit_id: 0, ..row },
            "backend observation audit sequence did not advance",
        ),
        (
            ObservationAuditRow {
                raw_payload: b"broken",
                ..row
            },
            "retained backend observation has an invalid record shape",
        ),
    ];
    for (bad_row, reason) in bad_rows {
        assert_eq!(
            Projection::replay_audited(scope([selected.clone()]), [Ok(bad_row)]),
            Err(reason),
        );
    }
    assert_eq!(
        Projection::replay_audited(
            scope([selected.clone()]),
            [Ok(row), Err("audit cursor failed")]
        ),
        Err("audit cursor failed"),
    );
    for audit_id in [2, 3] {
        assert_eq!(
            Projection::replay_audited(
                scope([selected.clone()]),
                [Ok(row), Ok(ObservationAuditRow { audit_id, ..row })],
            ),
            Err("backend observation audit sequence did not advance"),
        );
    }
}

#[tokio::test]
async fn audited_reader_answers_only_its_exact_bound_scope() {
    use crate::flow_resources::Amount;
    use crate::port::JobsError;
    use crate::resource_occupancy::PoolRoom;

    let previous = binding("agent-codex", "account-a");
    let current = Binding::new("agent-codex", "account-a", "harness", "generation-2").unwrap();
    let unobserved = binding("agent-claude", "account-b");
    let old_fact = Observation::new(ObservationFact {
        id: Uuid::from_u128(10),
        ..fact(&previous, 1, Condition::Unavailable)
    })
    .unwrap();
    let exact = observation(&current, 1, Condition::Usable);
    let old_payload = serde_json::to_vec(&old_fact).unwrap();
    let exact_payload = serde_json::to_vec(&exact).unwrap();
    let reader = AuditedObservationReader::replay(
        scope([current.clone(), unobserved.clone()]),
        [
            Ok(audit_row(3, Uuid::from_u128(30), &old_payload)),
            Ok(audit_row(6, Uuid::from_u128(60), &exact_payload)),
        ],
    )
    .unwrap();

    assert_eq!(reader.latest(&current).await.unwrap(), Some(exact.clone()));
    let missing = read(&reader, &unobserved, || at(150)).await.unwrap();
    assert_eq!(missing.reason, "binding-unobserved");
    assert_eq!(missing.observation, None);
    assert!(matches!(
        reader.latest(&previous).await,
        Err(JobsError::Storage(reason)) if reason == "binding-outside-scope"
    ));
    let room = PoolRoom {
        pool_key: "robots:opus".into(),
        pool: None,
        held: Amount::zero(),
        unreserved: Some(Amount::parse("2").unwrap()),
        unavailable: None,
        line: Vec::new(),
        line_room: Some(Amount::parse("2").unwrap()),
    };
    let snapshot = pool::read(&reader, &room, &[current.clone(), unobserved], || at(150))
        .await
        .unwrap();
    assert_eq!(snapshot.condition, pool::PoolCondition::Admissible);
    let selected = snapshot
        .executors
        .iter()
        .find(|entry| entry.binding == current)
        .unwrap();
    assert_eq!(selected.reading.observation, Some(exact.clone()));
    let expired = read(&reader, &current, || at(200)).await.unwrap();
    assert_eq!(expired.reason, "observation-expired");
    assert_eq!(expired.observation, Some(exact));
    assert!(
        pool::read(&reader, &room, &[previous], || at(150))
            .await
            .is_err()
    );
}

#[test]
fn an_unread_audit_cannot_supply_an_observation_reader() {
    use crate::port::JobsError;

    let selected = binding("agent-codex", "account-a");
    let fact = observation(&selected, 1, Condition::Usable);
    let payload = serde_json::to_vec(&fact).unwrap();
    let partial = AuditedObservationReader::replay(
        scope([selected]),
        [
            Ok(audit_row(3, Uuid::from_u128(30), &payload)),
            Err("audit cursor failed"),
        ],
    );
    assert!(matches!(
        partial,
        Err(JobsError::Storage(reason))
            if reason == "backend observation projection unread: audit cursor failed"
    ));
}

#[test]
fn exhausted_account_does_not_stop_another_actor_using_the_same_harness() {
    let a = binding("agent-claude", "account-a");
    let b = binding("agent-claude-b", "account-b");
    let p = projection([a.clone(), b.clone()])
        .apply(observation(&a, 1, Condition::Exhausted))
        .unwrap()
        .apply(observation(&b, 1, Condition::Usable))
        .unwrap();
    assert_eq!(p.read(&a, at(160)).condition, Condition::Exhausted);
    assert_eq!(p.read(&b, at(160)).condition, Condition::Usable);
    assert_eq!(
        p.read(&binding("agent-claude", "account-b"), at(160))
            .condition,
        Condition::Unknown
    );
}

#[test]
fn a_retry_time_is_not_a_recovery_observation() {
    let b = binding("agent-codex", "account-a");
    let p = projection([b.clone()])
        .apply(observation(&b, 1, Condition::Exhausted))
        .unwrap();
    assert_eq!(p.read(&b, at(151)).condition, Condition::Exhausted);
    let stale = p.read(&b, at(200));
    assert_eq!(stale.condition, Condition::Unknown);
    assert_eq!(stale.reason, "observation-expired");
    assert_eq!(stale.observation.unwrap().condition(), Condition::Exhausted);
    assert_eq!(p.read(&b, at(99)).condition, Condition::Unknown);
    assert_eq!(p.read(&b, at(100)).condition, Condition::Exhausted);
}

#[test]
fn explicit_new_evidence_restores_only_the_bound_generation() {
    let b = binding("agent-codex", "account-a");
    let old = observation(&b, 1, Condition::Exhausted);
    let new = observation(&b, 2, Condition::Usable);
    let p = projection([b.clone()])
        .apply(old)
        .unwrap()
        .apply(new)
        .unwrap();
    assert_eq!(p.read(&b, at(160)).condition, Condition::Usable);
    let other = Binding::new("agent-codex", "account-a", "harness", "generation-2").unwrap();
    assert_eq!(p.read(&other, at(160)).condition, Condition::Unknown);
}

#[test]
fn material_account_transitions_keep_their_original_fact() {
    let a = binding("agent-claude", "account-a");
    let b = binding("agent-claude-b", "account-b");
    let next_generation = Binding::new("agent-claude", "account-a", "harness", "2").unwrap();
    let requested = scope([a.clone(), b.clone(), next_generation.clone()]);
    let initial = Projection::new(requested.clone());
    let stop = observation(&a, 1, Condition::Exhausted);
    let stopped = initial.apply(stop.clone()).unwrap();
    let edge = stopped.latest_transition(&a).unwrap();
    assert_eq!(edge.kind, ConditionTransitionKind::Stopped);
    assert_eq!(edge.observation, stop);
    assert_eq!(stopped, stopped.apply(stop.clone()).unwrap());
    assert_eq!(stopped.read(&a, at(151)).condition, Condition::Exhausted);
    assert_eq!(stopped.read(&a, at(200)).condition, Condition::Unknown);
    assert_eq!(stopped.latest_transition(&a), Some(edge));

    let still_stopped = observation(&a, 2, Condition::Unavailable);
    let unknown = observation(&a, 3, Condition::Unknown);
    let other_account = observation(&b, 1, Condition::Usable);
    let other_generation = observation(&next_generation, 1, Condition::Usable);
    let waiting = stopped
        .apply(still_stopped.clone())
        .unwrap()
        .apply(unknown.clone())
        .unwrap()
        .apply(other_account.clone())
        .unwrap()
        .apply(other_generation.clone())
        .unwrap();
    assert_eq!(waiting.latest_transition(&a), Some(edge));
    assert_eq!(waiting.read(&a, at(160)).condition, Condition::Unknown);
    assert_eq!(waiting.latest_transition(&b), None);
    assert_eq!(waiting.latest_transition(&next_generation), None);
    assert!(
        waiting
            .apply(observation(&a, 5, Condition::Usable))
            .is_err()
    );

    let mut recovery_fact = fact(&a, 4, Condition::Usable);
    recovery_fact.observed_at = at(220);
    recovery_fact.valid_until = at(300);
    recovery_fact.retry_at = None;
    let recovery = Observation::new(recovery_fact).unwrap();
    let recovered = waiting.apply(recovery.clone()).unwrap();
    let edge = recovered.latest_transition(&a).unwrap();
    assert_eq!(edge.kind, ConditionTransitionKind::Recovered);
    assert_eq!(edge.observation, recovery);
    assert_eq!(recovered.read(&a, at(220)).condition, Condition::Usable);
    assert_eq!(recovered.read(&a, at(300)).condition, Condition::Unknown);
    assert_eq!(
        recovered,
        Projection::replay(
            requested,
            [
                stop,
                still_stopped,
                unknown,
                other_account,
                other_generation,
                recovery
            ],
        )
        .unwrap()
    );
}

#[test]
fn replay_is_deterministic_and_conflicting_or_gapped_revisions_refuse() {
    let b = binding("agent-codex", "account-a");
    let one = observation(&b, 1, Condition::Exhausted);
    let two = observation(&b, 2, Condition::Usable);
    let p = Projection::replay(scope([b.clone()]), [one.clone(), two.clone()]).unwrap();
    assert_eq!(
        p,
        projection([b.clone()])
            .apply(one.clone())
            .unwrap()
            .apply(two.clone())
            .unwrap()
    );
    assert_eq!(p, p.apply(two).unwrap());
    assert!(
        projection([b.clone()])
            .apply(observation(&b, 2, Condition::Usable))
            .is_err()
    );
    assert!(
        projection([b.clone()])
            .apply(one)
            .unwrap()
            .apply(observation(&b, 1, Condition::Usable))
            .is_err()
    );
    assert!(p.apply(observation(&b, 1, Condition::Exhausted)).is_err());
}

#[test]
fn the_contract_refuses_unbounded_or_unproven_shapes() {
    assert!(Binding::new("codex@algedonic.dev", "a", "h", "g").is_err());
    assert!(Binding::new("agent-codex", "", "h", "g").is_err());
    assert!(Binding::new("agent-codex", "a".repeat(257), "h", "g").is_err());
    assert!(Evidence::new(uuid::Uuid::nil(), "a".repeat(64)).is_err());
    assert!(Evidence::new(uuid::Uuid::from_u128(1), "bad-digest").is_err());
    let b = binding("agent-codex", "account-a");
    for (observed, until) in [(at(100), at(100)), (at(200), at(100))] {
        let mut input = fact(&b, 1, Condition::Usable);
        input.observed_at = observed;
        input.valid_until = until;
        assert!(Observation::new(input).is_err());
    }
    let mut input = fact(&b, 1, Condition::Usable);
    input.id = uuid::Uuid::nil();
    assert!(Observation::new(input).is_err());
    assert!(Observation::new(fact(&b, 0, Condition::Usable)).is_err());
    for observer in [String::new(), "a".repeat(257), "not a reference".into()] {
        let mut input = fact(&b, 1, Condition::Usable);
        input.observer = observer;
        assert!(Observation::new(input).is_err());
    }
}

#[test]
fn observation_time_cannot_move_backwards_and_reason_codes_are_bounded_data() {
    let b = binding("agent-codex", "account-a");
    let p = projection([b.clone()])
        .apply(observation(&b, 1, Condition::Unknown))
        .unwrap();
    let mut older = observation(&b, 2, Condition::Usable);
    older.observed_at = at(99);
    assert!(p.apply(older).is_err());
    assert!(code("operator says retry with another account").is_err());
    assert!(code(&"a".repeat(97)).is_err());
    assert!(code("rate-limit").is_ok());
}

struct MemoryPort {
    observation: Option<Observation>,
    unread: bool,
}

#[async_trait::async_trait]
impl ObservationPort for MemoryPort {
    async fn latest(&self, _: &Binding) -> Result<Option<Observation>, crate::port::JobsError> {
        if self.unread {
            Err(crate::port::JobsError::Storage(
                "native observation unavailable".into(),
            ))
        } else {
            Ok(self.observation.clone())
        }
    }
}

#[tokio::test]
async fn an_unread_or_foreign_port_answer_is_never_available() {
    let b = binding("agent-codex", "account-a");
    let mut port = MemoryPort {
        observation: None,
        unread: false,
    };
    assert_eq!(
        read(&port, &b, || at(160)).await.unwrap().condition,
        Condition::Unknown
    );
    port.observation = Some(observation(&b, 1, Condition::Usable));
    assert_eq!(
        read(&port, &b, || at(160)).await.unwrap().condition,
        Condition::Usable
    );
    assert_eq!(
        read(&port, &b, || at(200)).await.unwrap().condition,
        Condition::Unknown
    );
    port.unread = true;
    assert!(read(&port, &b, || at(160)).await.is_err());
    port.unread = false;
    let foreign = binding("agent-codex", "account-b");
    assert!(read(&port, &foreign, || at(160)).await.is_err());
}

#[test]
fn every_recorded_condition_is_preserved_without_implying_a_free_slot() {
    let b = binding("agent-codex", "account-a");
    for condition in [
        Condition::Usable,
        Condition::Exhausted,
        Condition::Unavailable,
        Condition::Unknown,
        Condition::AdministrativelyHeld,
    ] {
        let o = observation(&b, 1, condition);
        let p = projection([b.clone()]).apply(o.clone()).unwrap();
        let r = p.read(&b, at(160));
        assert_eq!(r.condition, condition);
        assert_eq!(r.observation, Some(o));
        let wire = serde_json::to_value(r).unwrap();
        assert_eq!(wire["observation"]["schema"], 1);
        assert!(wire.get("free_slots").is_none());
        assert!(wire.get("admitted").is_none());
    }
}

#[test]
fn oversized_scope_and_wrapped_revision_refuse_without_partial_state() {
    let entries = (0..4096)
        .map(|i| {
            let b = binding("agent-codex", &format!("account-{i}"));
            let o = observation(&b, 1, Condition::Unknown);
            (
                b,
                ProjectedBinding {
                    latest: o,
                    transition: None,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let requested = scope(entries.keys().cloned());
    assert_eq!(requested.bindings().len(), 4096);
    let p = Projection {
        scope: requested.clone(),
        observations: entries,
    };
    let before = p.clone();
    assert!(
        p.apply(observation(
            &binding("agent-codex", "extra"),
            1,
            Condition::Usable
        ))
        .is_err()
    );
    assert_eq!(p, before);
    assert!(
        BindingScope::new(
            requested
                .bindings()
                .iter()
                .cloned()
                .chain([binding("agent-codex", "extra")])
        )
        .is_err()
    );
    let b = binding("agent-codex", "account-a");
    let last = observation(&b, u64::MAX, Condition::Exhausted);
    let p = Projection {
        scope: scope([b.clone()]),
        observations: BTreeMap::from([(
            b.clone(),
            ProjectedBinding {
                latest: last,
                transition: None,
            },
        )]),
    };
    assert!(p.apply(observation(&b, 1, Condition::Usable)).is_err());
}

#[test]
fn an_observation_preserves_the_observer_separately_from_its_generation() {
    let b = binding("agent-codex", "account-a");
    let wire = serde_json::to_value(observation(&b, 1, Condition::Exhausted)).unwrap();
    assert_eq!(wire["observer"], "automation:backend-observer");
    assert_eq!(wire["observer_generation"], "observer-generation-1");
}

#[tokio::test]
async fn freshness_is_judged_after_the_observation_port_answers() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };

    struct AdvancingPort {
        clock: Arc<AtomicI64>,
        observation: Observation,
    }
    #[async_trait::async_trait]
    impl ObservationPort for AdvancingPort {
        async fn latest(&self, _: &Binding) -> Result<Option<Observation>, crate::port::JobsError> {
            // This marks observed port completion, not an assumed host sleep.
            self.clock.store(200, Ordering::SeqCst);
            Ok(Some(self.observation.clone()))
        }
    }
    let b = binding("agent-codex", "account-a");
    let clock = Arc::new(AtomicI64::new(160));
    let port = AdvancingPort {
        clock: clock.clone(),
        observation: observation(&b, 1, Condition::Usable),
    };
    let result = read(&port, &b, || at(clock.load(Ordering::SeqCst)))
        .await
        .unwrap();
    assert_eq!(
        clock.load(Ordering::SeqCst),
        200,
        "the port actually answered"
    );
    assert_eq!(
        result.condition,
        Condition::Unknown,
        "the response expired during its read"
    );
    assert_eq!(result.reason, "observation-expired");
}

#[test]
fn historical_generations_do_not_prevent_requested_binding_replay() {
    // cefea7ed: real rotation history, one actor/account/harness and 4097
    // distinct opaque generations, each with its own revision-1 fact.
    let history = (0..4097)
        .map(|i| {
            let b = Binding::new(
                "agent-codex",
                "account-a",
                "harness",
                format!("generation-{i}"),
            )
            .unwrap();
            let mut input = fact(&b, 1, Condition::Exhausted);
            input.id = Uuid::from_u128(i + 1);
            Observation::new(input).unwrap()
        })
        .collect::<Vec<_>>();
    let requested = history.last().unwrap().binding.clone();
    let original = history.clone();
    let projected = Projection::replay(scope([requested.clone()]), history.clone()).expect(
        "legitimate historical generations must not prevent reconstructing the requested binding",
    );
    assert_eq!(
        projected.read(&requested, at(160)).observation,
        history.last().cloned()
    );
    assert_eq!(history, original, "the full history stays intact");
    let old = history[3].binding.clone();
    let excluded = projected.read(&old, at(160));
    assert_eq!(excluded.condition, Condition::Unknown);
    assert_eq!(excluded.reason, "binding-outside-scope");
    assert_eq!(excluded.observation, None);
    let other_scope = Projection::replay(scope([old.clone()]), history).unwrap();
    assert_eq!(
        other_scope.read(&old, at(160)).observation,
        Some(original[3].clone())
    );
    assert_eq!(
        other_scope.scope().bindings(),
        &std::collections::BTreeSet::from([old])
    );
}

#[test]
fn scope_is_an_exact_set_not_generation_selection_or_retirement() {
    let b = binding("agent-codex", "account-a");
    let requested = scope(std::iter::repeat_n(b.clone(), 4097));
    assert_eq!(requested.bindings().len(), 1);
    let empty = Projection::replay(scope([]), [observation(&b, 1, Condition::Usable)]).unwrap();
    assert_eq!(empty.read(&b, at(160)).reason, "binding-outside-scope");
    let p = Projection::new(requested);
    assert_eq!(p.read(&b, at(160)).reason, "binding-unobserved");
    let foreign = Binding::new("agent-codex", "account-a", "harness", "generation-2").unwrap();
    let before = p.clone();
    assert!(
        p.apply(observation(&foreign, 1, Condition::Usable))
            .is_err()
    );
    assert_eq!(p, before);
    assert_eq!(p.read(&foreign, at(160)).reason, "binding-outside-scope");
}

#[test]
fn scoped_replay_validates_every_selected_chain_without_claiming_excluded_history_integrity() {
    let a = binding("agent-codex", "account-a");
    let b = binding("agent-claude-b", "account-b");
    let one = observation(&a, 1, Condition::Exhausted);
    let two = observation(&a, 2, Condition::Usable);
    let excluded_gap = observation(&b, 2, Condition::Usable);
    let history = [one.clone(), excluded_gap.clone(), two.clone(), two.clone()];
    let replayed = Projection::replay(scope([a.clone()]), history.clone()).unwrap();
    assert_eq!(
        replayed,
        projection([a.clone()])
            .apply(one.clone())
            .unwrap()
            .apply(two.clone())
            .unwrap()
    );
    assert_eq!(replayed.read(&a, at(160)).observation, Some(two));
    assert_eq!(replayed.read(&b, at(160)).reason, "binding-outside-scope");
    // The same typed fact has no predecessor if B is requested. Exclusion
    // never asserts that another scope's history was validated or retired.
    assert!(Projection::replay(scope([a.clone(), b.clone()]), history).is_err());
    assert!(
        Projection::replay(scope([a.clone()]), [observation(&a, 2, Condition::Usable)]).is_err()
    );
    assert!(
        Projection::replay(
            scope([a.clone()]),
            [one.clone(), observation(&a, 1, Condition::Usable)]
        )
        .is_err()
    );
    let mut backwards = observation(&a, 2, Condition::Usable);
    backwards.observed_at = at(99);
    assert!(Projection::replay(scope([a.clone()]), [one.clone(), backwards]).is_err());
    let mut reused_id = observation(&a, 2, Condition::Usable);
    reused_id.id = one.id;
    assert!(Projection::replay(scope([a]), [one, reused_id]).is_err());
}
