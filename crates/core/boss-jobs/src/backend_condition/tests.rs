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
            (b, o)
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
        observations: BTreeMap::from([(b.clone(), last)]),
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
