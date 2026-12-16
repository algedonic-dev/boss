use super::*;
use crate::root_invocation::{
    CanonicalRootActor, Lifecycle, ObservationWindow, OwnershipChange, OwnershipReceipt,
    OwnershipRequest, OwnershipState, RecordOutcome, RootOwnershipRepository, admit,
};
use boss_core::{job::JobId, publisher::EventStamp};
use std::sync::Mutex;

const ADAPTER: &str = "fixture-factory-loop";

fn time() -> DateTime<Utc> {
    "2026-12-07T00:00:00Z".parse().unwrap()
}

fn root() -> ActorId {
    ActorId::RegisteredAgent("agent-fixture".into())
}

fn observer() -> ActorId {
    ActorId::RegisteredAgent("agent-lifecycle-observer".into())
}

fn binding() -> RootBinding {
    RootBinding {
        actor: root(),
        work_session: JobId::from_uuid(Uuid::from_u128(10)),
        invocation: Uuid::from_u128(20),
        adapter: ADAPTER.into(),
    }
}

fn grants() -> Vec<ObserverGrant> {
    vec![ObserverGrant {
        observer: observer(),
        adapters: vec![ADAPTER.into()],
    }]
}

fn attestation(state: Lifecycle, evidence: u128, observed_at: DateTime<Utc>) -> Attestation {
    Attestation {
        observer: observer(),
        harness_incarnation: Uuid::from_u128(30),
        observation: LifecycleObservation {
            binding: binding(),
            state,
            observed_at,
            evidence: Uuid::from_u128(evidence),
        },
    }
}

fn running() -> Attestation {
    attestation(Lifecycle::Running, 40, time())
}

fn intake(
    grants: &[ObserverGrant],
    filed_by: &ActorId,
    attested: &Attestation,
    pinned: Option<Uuid>,
    retained: Option<&Attestation>,
) -> Result<(), OwnershipError> {
    accept_attestation(
        grants,
        filed_by,
        &binding(),
        pinned,
        attested,
        retained,
        time() + Duration::seconds(5),
        Duration::seconds(30),
    )
}

#[test]
fn an_authorized_isolated_observer_attests_a_fresh_running_root() {
    assert_eq!(
        intake(&grants(), &observer(), &running(), None, None),
        Ok(())
    );
    assert_eq!(
        intake(
            &grants(),
            &observer(),
            &running(),
            Some(Uuid::from_u128(30)),
            None
        ),
        Ok(())
    );
}

#[test]
fn the_filer_cannot_name_a_different_observer() {
    let other = ActorId::RegisteredAgent("agent-someone-else".into());
    assert_eq!(
        intake(&grants(), &other, &running(), None, None),
        Err(OwnershipError::ObserverUnauthorized)
    );
}

#[test]
fn an_observer_without_a_grant_for_this_adapter_is_refused() {
    let elsewhere = vec![ObserverGrant {
        observer: observer(),
        adapters: vec!["fixture-app-conversation".into()],
    }];
    assert_eq!(
        intake(&elsewhere, &observer(), &running(), None, None),
        Err(OwnershipError::ObserverUnauthorized)
    );
    assert_eq!(
        intake(&[], &observer(), &running(), None, None),
        Err(OwnershipError::ObserverUnauthorized)
    );
}

#[test]
fn a_root_executor_cannot_attest_its_own_lifecycle() {
    let mut own = running();
    own.observer = root();
    let self_granted = vec![ObserverGrant {
        observer: root(),
        adapters: vec![ADAPTER.into()],
    }];
    assert_eq!(
        intake(&self_granted, &root(), &own, None, None),
        Err(OwnershipError::ObserverNotIsolated)
    );
}

#[test]
fn an_observer_also_registered_as_a_root_is_not_isolated() {
    // A grant row that names the observed actor anywhere taints the registry
    // for that actor: the root could file through the observer's door.
    let mixed = vec![
        ObserverGrant {
            observer: observer(),
            adapters: vec![ADAPTER.into()],
        },
        ObserverGrant {
            observer: root(),
            adapters: vec!["fixture-app-conversation".into()],
        },
    ];
    assert_eq!(
        intake(&mixed, &observer(), &running(), None, None),
        Err(OwnershipError::ObserverNotIsolated)
    );
}

#[test]
fn duplicate_grant_rows_for_one_observer_are_invalid() {
    let twice = vec![grants().remove(0), grants().remove(0)];
    assert_eq!(
        intake(&twice, &observer(), &running(), None, None),
        Err(OwnershipError::Invalid)
    );
}

#[test]
fn a_mismatched_binding_is_refused() {
    let mut other_session = running();
    other_session.observation.binding.work_session = JobId::from_uuid(Uuid::from_u128(11));
    let mut other_invocation = running();
    other_invocation.observation.binding.invocation = Uuid::from_u128(21);
    let mut other_actor = running();
    other_actor.observation.binding.actor = ActorId::RegisteredAgent("agent-other".into());
    for attested in [other_session, other_invocation, other_actor] {
        assert_eq!(
            intake(&grants(), &observer(), &attested, None, None),
            Err(OwnershipError::LifecycleUnproved)
        );
    }
}

#[test]
fn unknown_never_supplies_running_or_stopped() {
    assert_eq!(
        intake(
            &grants(),
            &observer(),
            &attestation(Lifecycle::Unknown, 41, time()),
            None,
            None
        ),
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[test]
fn a_new_harness_incarnation_cannot_attest_for_the_pinned_one() {
    assert_eq!(
        intake(
            &grants(),
            &observer(),
            &running(),
            Some(Uuid::from_u128(31)),
            None
        ),
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[test]
fn stale_or_future_evidence_is_refused() {
    let stale = attestation(Lifecycle::Running, 42, time() - Duration::seconds(60));
    let future = attestation(Lifecycle::Running, 43, time() + Duration::seconds(60));
    for attested in [stale, future] {
        assert_eq!(
            intake(&grants(), &observer(), &attested, None, None),
            Err(OwnershipError::LifecycleUnproved)
        );
    }
}

#[test]
fn a_replayed_observation_is_refused() {
    let first = running();
    assert_eq!(
        intake(&grants(), &observer(), &first, None, Some(&first)),
        Err(OwnershipError::ObservationReplayed)
    );
}

#[test]
fn nil_evidence_or_incarnation_is_invalid() {
    let mut nil_evidence = running();
    nil_evidence.observation.evidence = Uuid::nil();
    let mut nil_incarnation = running();
    nil_incarnation.harness_incarnation = Uuid::nil();
    for attested in [nil_evidence, nil_incarnation] {
        assert_eq!(
            intake(&grants(), &observer(), &attested, None, None),
            Err(OwnershipError::Invalid)
        );
    }
}

struct Retained {
    latest: Mutex<Option<Attestation>>,
    pinned: Option<Uuid>,
}

#[async_trait]
impl AttestationSource for Retained {
    async fn latest(&self, _: &RootBinding) -> Result<Option<Attestation>, OwnershipError> {
        Ok(self.latest.lock().unwrap().clone())
    }
    async fn pinned_incarnation(&self, _: &RootBinding) -> Result<Option<Uuid>, OwnershipError> {
        Ok(self.pinned)
    }
}

/// The observer registry as the owning door reads it; a test may revoke a
/// grant or make the registry unreadable after the adapter was built.
#[derive(Clone)]
struct Registry(std::sync::Arc<Mutex<Result<Vec<ObserverGrant>, OwnershipError>>>);

impl Registry {
    fn granting(rows: Vec<ObserverGrant>) -> Self {
        Self(std::sync::Arc::new(Mutex::new(Ok(rows))))
    }
    fn set(&self, now: Result<Vec<ObserverGrant>, OwnershipError>) {
        *self.0.lock().unwrap() = now;
    }
}

#[async_trait]
impl ObserverGrants for Registry {
    async fn current(&self) -> Result<Vec<ObserverGrant>, OwnershipError> {
        self.0.lock().unwrap().clone()
    }
}

fn lifecycle(
    latest: Option<Attestation>,
    pinned: Option<Uuid>,
) -> AttestedLifecycle<Retained, Registry> {
    AttestedLifecycle::new(
        Retained {
            latest: Mutex::new(latest),
            pinned,
        },
        Registry::granting(grants()),
    )
}

#[tokio::test]
async fn the_port_answers_with_the_retained_attested_observation() {
    let native = lifecycle(Some(running()), Some(Uuid::from_u128(30)));
    assert_eq!(native.observe(&binding()).await, Ok(running().observation));
}

#[tokio::test]
async fn no_attestation_leaves_the_lifecycle_unproved() {
    let native = lifecycle(None, None);
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[tokio::test]
async fn a_grant_revoked_after_intake_no_longer_answers() {
    let native = AttestedLifecycle::new(
        Retained {
            latest: Mutex::new(Some(running())),
            pinned: Some(Uuid::from_u128(30)),
        },
        Registry::granting(Vec::new()),
    );
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::ObserverUnauthorized)
    );
}

// Review 7f14ee1e: the adapter must read the CURRENT grants at each
// observation. The same adapter that answered stops answering once the grant
// is revoked, without being rebuilt.
#[tokio::test]
async fn a_grant_revoked_after_the_adapter_answered_stops_it_answering() {
    let registry = Registry::granting(grants());
    let native = AttestedLifecycle::new(
        Retained {
            latest: Mutex::new(Some(running())),
            pinned: Some(Uuid::from_u128(30)),
        },
        registry.clone(),
    );
    assert_eq!(native.observe(&binding()).await, Ok(running().observation));
    registry.set(Ok(Vec::new()));
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::ObserverUnauthorized)
    );
}

// An unreadable registry is not "no grants" and never a cached answer: the
// read failure itself is returned, so the caller fails closed and says why.
#[tokio::test]
async fn an_unreadable_grant_registry_fails_closed_with_its_own_error() {
    let registry = Registry::granting(grants());
    registry.set(Err(OwnershipError::Unavailable));
    let native = AttestedLifecycle::new(
        Retained {
            latest: Mutex::new(Some(running())),
            pinned: Some(Uuid::from_u128(30)),
        },
        registry,
    );
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::Unavailable)
    );
}

// Review 7f14ee1e: a retained attestation is answered only with complete
// binding evidence. Retention pins the first accepted incarnation, so a
// retained attestation with no pinned incarnation is incomplete, not a pass.
#[tokio::test]
async fn a_retained_attestation_without_a_pinned_incarnation_is_unproved() {
    let native = lifecycle(Some(running()), None);
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[tokio::test]
async fn the_port_refuses_a_retained_attestation_from_another_incarnation() {
    let native = lifecycle(Some(running()), Some(Uuid::from_u128(31)));
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::LifecycleUnproved)
    );
}

#[tokio::test]
async fn the_port_refuses_a_retained_attestation_for_another_binding() {
    let mut other = running();
    other.observation.binding.invocation = Uuid::from_u128(21);
    let native = lifecycle(Some(other), Some(Uuid::from_u128(30)));
    assert_eq!(
        native.observe(&binding()).await,
        Err(OwnershipError::LifecycleUnproved)
    );
}

/// An empty actor row that records whatever `admit` accepts, once.
#[derive(Default)]
struct FirstOwner(Mutex<Option<OwnershipReceipt>>);

#[async_trait]
impl RootOwnershipRepository for FirstOwner {
    async fn read(&self, _: &ActorId) -> Result<Option<OwnershipState>, OwnershipError> {
        Ok(self.0.lock().unwrap().as_ref().map(|r| r.state.clone()))
    }
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .clone()
            .filter(|r| r.change.request.id == id))
    }
    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        _: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError> {
        let mut row = self.0.lock().unwrap();
        let state = admit(row.as_ref().map(|r| &r.state), None, change)?;
        let receipt = OwnershipReceipt {
            change: change.clone(),
            state,
        };
        *row = Some(receipt.clone());
        Ok(RecordOutcome::Recorded(receipt))
    }
}

#[tokio::test]
async fn the_attested_port_drives_record_to_one_owner() {
    // End to end through the kernel's record(): the observation that admits
    // the root came from the isolated observer, not from the root.
    let store = FirstOwner::default();
    let native = lifecycle(Some(running()), Some(Uuid::from_u128(30)));
    let request = OwnershipRequest {
        id: Uuid::from_u128(50),
        expected_generation: 0,
        binding: binding(),
        renew_before: time() + Duration::seconds(60),
    };
    let outcome = crate::root_invocation::record(
        &store,
        &native,
        &CanonicalRootActor(root()),
        &request,
        ObservationWindow {
            max_age_seconds: 30,
            max_lease_seconds: 120,
        },
        || {
            EventStamp::new("fixture-root-owner", root())
                .with_timestamp(time() + Duration::seconds(1))
        },
    )
    .await
    .expect("an attested running root is admitted");
    assert_eq!(outcome.receipt().state.generation, 1);
    assert_eq!(outcome.receipt().change.observation, running().observation);
}

// The grant writer's judgement (design 38d4db5b Q2). The writer is a
// platform-admin seat; the policy check that it IS one belongs to the door
// that calls this, not to the judgement.

fn grantor() -> ActorId {
    ActorId::Human("emp-fixture-admin".into())
}

/// The registered executors of `ADAPTER`, as the owning door would read them.
fn executors() -> Vec<ActorId> {
    vec![
        root(),
        ActorId::RegisteredAgent("agent-fixture-twin".into()),
    ]
}

#[test]
fn a_grant_names_the_adapters_own_observer_and_that_adapter_alone() {
    assert_eq!(
        judge_grant(&grantor(), ADAPTER, &executors()),
        Ok(ObserverGrant {
            observer: ActorId::automation("observer:fixture-factory-loop"),
            adapters: vec![ADAPTER.into()],
        })
    );
}

#[test]
fn a_registered_executor_of_the_adapter_cannot_grant_its_observer() {
    for executor in executors() {
        assert_eq!(
            judge_grant(&executor, ADAPTER, &executors()),
            Err(OwnershipError::GrantorNotIsolated),
            "{executor}"
        );
    }
}

#[test]
fn an_executor_of_another_adapter_is_not_refused_by_this_rule() {
    // The decision refuses an executor of THE adapter it grants; a seat that
    // runs elsewhere is judged by the door's policy, not here.
    let elsewhere = ActorId::RegisteredAgent("agent-runs-elsewhere".into());
    assert!(judge_grant(&elsewhere, ADAPTER, &executors()).is_ok());
}

#[test]
fn a_lifecycle_observer_cannot_grant_an_observer() {
    for observer in [
        crate::observer_credential::actor_of(ADAPTER),
        crate::observer_credential::actor_of("fixture-app-conversation"),
    ] {
        assert_eq!(
            judge_grant(&observer, ADAPTER, &executors()),
            Err(OwnershipError::GrantorNotIsolated),
            "{observer}"
        );
    }
}

#[test]
fn an_observer_listed_among_the_adapters_executors_is_not_isolated() {
    let mut executors = executors();
    executors.push(crate::observer_credential::actor_of(ADAPTER));
    assert_eq!(
        judge_grant(&grantor(), ADAPTER, &executors),
        Err(OwnershipError::ObserverNotIsolated)
    );
}

#[test]
fn an_empty_executor_list_does_not_prove_nobody_runs_the_adapter() {
    assert_eq!(
        judge_grant(&grantor(), ADAPTER, &[]),
        Err(OwnershipError::Invalid)
    );
}

#[test]
fn an_adapter_the_credential_door_could_never_authenticate_is_never_granted() {
    let long = "a".repeat(64);
    for adapter in [
        "",
        "Fixture-loop",
        "-fixture",
        "fixture-",
        "fixture.loop",
        "fixture loop",
        " fixture",
        "fixture/loop",
        long.as_str(),
    ] {
        assert_eq!(
            judge_grant(&grantor(), adapter, &executors()),
            Err(OwnershipError::Invalid),
            "{adapter:?}"
        );
    }
    // The bound is the slot name's own: 63 characters still names one.
    assert!(judge_grant(&grantor(), &"a".repeat(63), &executors()).is_ok());
}
