//! Compatible domain prerequisite for design14b6efdf / backlog7bfa8db1.
//!
//! A native invocation is provenance, never an actor or authorization. Nothing
//! calls these ports in production yet. Live admission and handoff enforcement
//! still need the app/CLI lifecycle adapters and the owning work-session guard.
//! An owned actor is released only by its owner's observed stop (`apply`),
//! which a lifecycle adapter must supply; no adapter does yet. The released
//! invocation never returns to that actor, judged from its retained stop
//! (`admit`), not from the actor row that later owners overwrite.

use async_trait::async_trait;
use boss_core::{
    actor::ActorId,
    job::{Job, JobId, JobStatus},
    publisher::EventStamp,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::agents::{AgentRow, types::is_agent_id};
use crate::port::JobsRepository;
use crate::station_claim::AuthenticatedSelectionIngress;

/// A root ownership key resolved by the server from an authenticated actor.
/// The binding in a request and an asserted actor-shaped string cannot supply it
/// (design 14b6efdf, review 575d67cf N6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalRootActor(ActorId);

impl CanonicalRootActor {
    /// The eventual owning door supplies rows from its authoritative registry
    /// and must retain their validity through the write boundary. This resolver
    /// performs identity matching only. It grants no authority or ownership.
    pub fn from_ingress(
        ingress: &AuthenticatedSelectionIngress,
        agents: &[AgentRow],
    ) -> Result<Self, OwnershipError> {
        Self::from_registry(agents, ingress.actor_id())
    }

    fn from_registry(
        agents: &[AgentRow],
        authenticated_actor: &str,
    ) -> Result<Self, OwnershipError> {
        let matches = agents.iter().filter(|row| {
            row.id == authenticated_actor
                || row.aliases.iter().any(|alias| alias == authenticated_actor)
        });
        Self::from_matching_ids(matches.map(|row| row.id.as_str()))
    }

    fn from_matching_ids<'a>(
        mut matches: impl Iterator<Item = &'a str>,
    ) -> Result<Self, OwnershipError> {
        let id = matches.next().ok_or(OwnershipError::UnregisteredActor)?;
        if matches.next().is_some() {
            return Err(OwnershipError::AmbiguousActor);
        }
        if id.len() > 256 || !is_agent_id(id) {
            return Err(OwnershipError::Invalid);
        }
        Ok(Self(ActorId::RegisteredAgent(id.to_owned())))
    }

    pub fn actor_id(&self) -> &ActorId {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootBinding {
    pub actor: ActorId,
    pub work_session: JobId,
    pub invocation: Uuid,
    /// Adapter registry identity; never a model, daemon PID or tmux pane.
    pub adapter: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Running,
    Stopped,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleObservation {
    pub binding: RootBinding,
    pub state: Lifecycle,
    pub observed_at: DateTime<Utc>,
    /// Original native evidence, authenticated by the lifecycle port adapter.
    pub evidence: Uuid,
}

/// Limits are captured with a transition, so replay never consults changed
/// registry policy or the current wall clock. A caller must resolve these from
/// its published contract; request JSON does not choose the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationWindow {
    pub max_age_seconds: u32,
    pub max_lease_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnershipRequest {
    pub id: Uuid,
    pub expected_generation: u64,
    pub binding: RootBinding,
    pub renew_before: DateTime<Utc>,
}

/// Bounded input for the owning transaction/outbox; not itself an emitted event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnershipChange {
    pub request: OwnershipRequest,
    pub observation: LifecycleObservation,
    pub recorded_at: DateTime<Utc>,
    pub window: ObservationWindow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnershipState {
    pub generation: u64,
    pub latest: OwnershipChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnershipReceipt {
    pub change: OwnershipChange,
    pub state: OwnershipState,
}

/// Whether THIS call recorded a new change or recovered a retained original.
/// Neither variant is a present ownership grant: a side-effect writer must
/// still check the current owning row/generation in its transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordOutcome {
    Recorded(OwnershipReceipt),
    /// Historical, including a duplicate request that another call committed.
    Reconciled(OwnershipReceipt),
}

impl RecordOutcome {
    pub fn receipt(&self) -> &OwnershipReceipt {
        match self {
            Self::Recorded(receipt) | Self::Reconciled(receipt) => receipt,
        }
    }

    /// Explicitly discard the outcome distinction to inspect its historical data.
    pub fn into_receipt(self) -> OwnershipReceipt {
        match self {
            Self::Recorded(receipt) | Self::Reconciled(receipt) => receipt,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OwnershipError {
    #[error("native root lifecycle or ownership reader unavailable")]
    Unavailable,
    #[error("ownership write outcome for request {0} is unknown; reconcile its original receipt")]
    CommitUnknown(Uuid),
    #[error("adapter reported an unknown commit for unrelated request {reported_request_id}")]
    CommitIdentityMismatch { reported_request_id: Uuid },
    #[error("invalid or unbounded root ownership record")]
    Invalid,
    #[error("authenticated canonical actor differs from the root binding")]
    ActorMismatch,
    #[error("authenticated actor has no registered agent row")]
    UnregisteredActor,
    #[error("authenticated actor matches more than one registered agent row")]
    AmbiguousActor,
    #[error("no root ownership record exists for the authenticated actor")]
    OwnershipMissing,
    #[error("root ownership generation changed")]
    GenerationChanged,
    #[error(
        "native root {invocation} owns work-session {work_session} at generation {generation}; reconciliation is required"
    )]
    Occupied {
        work_session: JobId,
        invocation: Uuid,
        generation: u64,
    },
    #[error("native lifecycle is unknown, stopped, stale or does not match this invocation")]
    LifecycleUnproved,
    #[error("the bound work-session packet is missing")]
    WorkSessionMissing,
    #[error("the bound packet is not a real open work-session for the authenticated actor")]
    WorkSessionMismatch,
    #[error("root observation moved backwards")]
    ObservationRegressed,
    #[error("request identity was already recorded with different input")]
    RequestChanged,
    #[error("a new recording receipt differs from the exact change the kernel judged")]
    UnjudgedChange,
    #[error("a duplicate recording has no retained original receipt")]
    OriginalReceiptMissing,
    #[error("a duplicate recording differs from its retained original receipt")]
    OriginalReceiptChanged,
    #[error("root ownership renewal expired; expiry does not prove the old root stopped")]
    Expired,
    #[error("the filer is not a lifecycle observer granted this adapter")]
    ObserverUnauthorized,
    #[error("a lifecycle observer must be isolated from every root executor it could attest")]
    ObserverNotIsolated,
    #[error("this lifecycle evidence was already attested; a replay is not a new observation")]
    ObservationReplayed,
    #[error(
        "this root's stop is already attested, and an executor that never restarts cannot run after it"
    )]
    StopAttested,
    #[error(
        "an executor of this adapter, or a lifecycle observer, may not grant the adapter's observer"
    )]
    GrantorNotIsolated,
}

/// A refusal before recording, or an unconfirmed write boundary. The complete
/// domain cause is bounded data, not a recursive error chain or a prose tail.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecordError {
    #[error(transparent)]
    Rejected(#[from] OwnershipError),
    #[error(
        "ownership write outcome for request {request_id} is unconfirmed: {cause}; reconcile that original request receipt"
    )]
    Reconcile {
        request_id: Uuid,
        cause: OwnershipError,
    },
}

/// Observe the actual conversation/loop under its installed adapter. An
/// implementation authenticates the native evidence; a caller-supplied PID,
/// lifecycle label, JSON observation or supervisor heartbeat is not evidence.
#[async_trait]
pub trait NativeRootLifecycle: Send + Sync {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError>;
}

/// No permissive default or in-process production fallback. The adapter
/// must atomically compare actor generation AND retain the complete change,
/// original idempotency receipt and audit/outbox fact. A mismatch writes nothing.
/// A lost write acknowledgment is CommitUnknown(request_id), never an assertion
/// that no write happened. Retry reconciles that same original request identity.
/// Every other error guarantees the transaction wrote nothing. Cancellation
/// during or after commit leaves the caller's outcome unknown, not rolled back.
/// Recorded returns the EXACT supplied change, receipt and atomic state/fact;
/// Reconciled returns a previously retained receipt for the same request input,
/// even when this caller observed a different lifecycle or minted another stamp.
/// The service verifies that duplicate against receipt(id), not its label alone.
/// The transition is judged with `admit`, reading the change invocation's
/// retained stop for that actor under the same lock as the row.
/// Canonical actor resolution/authentication and session existence are owning
/// boundary prerequisites, not facts inferred by this domain from an actor id.
#[async_trait]
pub trait RootOwnershipRepository: Send + Sync {
    async fn read(&self, actor: &ActorId) -> Result<Option<OwnershipState>, OwnershipError>;
    async fn receipt(&self, id: Uuid) -> Result<Option<OwnershipReceipt>, OwnershipError>;
    async fn compare_and_record(
        &self,
        change: &OwnershipChange,
        stamp: &EventStamp,
    ) -> Result<RecordOutcome, OwnershipError>;
}

fn validate_binding(binding: &RootBinding) -> Result<(), OwnershipError> {
    let actor = binding.actor.to_string();
    if actor.len() > 256
        || !matches!(binding.actor, ActorId::RegisteredAgent(_))
        || actor.parse::<ActorId>().ok().as_ref() != Some(&binding.actor)
        || binding.work_session.inner().as_uuid().is_nil()
        || binding.invocation.is_nil()
        || binding.adapter.is_empty()
        || binding.adapter.len() > 256
        || binding.adapter.trim() != binding.adapter
    {
        return Err(OwnershipError::Invalid);
    }
    Ok(())
}

fn validate_change(change: &OwnershipChange) -> Result<(), OwnershipError> {
    validate_binding(&change.request.binding)?;
    validate_binding(&change.observation.binding)?;
    let age = Duration::seconds(i64::from(change.window.max_age_seconds));
    let lease = Duration::seconds(i64::from(change.window.max_lease_seconds));
    if change.request.id.is_nil()
        || change.observation.evidence.is_nil()
        || change.window.max_age_seconds == 0
        || change.window.max_lease_seconds == 0
        || change.request.renew_before <= change.recorded_at
        || change.request.renew_before - change.recorded_at > lease
    {
        return Err(OwnershipError::Invalid);
    }
    // Unknown is never recorded. Stopped is recorded only as the release
    // `apply` judges against the current owner.
    if change.observation.binding != change.request.binding
        || change.observation.state == Lifecycle::Unknown
        || change.observation.observed_at > change.recorded_at
        || change.recorded_at - change.observation.observed_at > age
    {
        return Err(OwnershipError::LifecycleUnproved);
    }
    Ok(())
}

fn validate_state(state: &OwnershipState) -> Result<(), OwnershipError> {
    validate_change(&state.latest)?;
    if state.latest.request.expected_generation.checked_add(1) != Some(state.generation) {
        return Err(OwnershipError::Invalid);
    }
    Ok(())
}

fn occupied(state: &OwnershipState) -> OwnershipError {
    OwnershipError::Occupied {
        work_session: state.latest.request.binding.work_session,
        invocation: state.latest.request.binding.invocation,
        generation: state.generation,
    }
}

/// A state whose latest change is its owner's observed stop owns nothing.
fn released(state: &OwnershipState) -> bool {
    state.latest.observation.state == Lifecycle::Stopped
}

/// Deterministic transition/replay. There is deliberately no takeover operation:
/// neither an expired lease nor a stop observed for another root authorizes
/// transfer. The one way out of an owned actor is the owner's OWN observed
/// stop (review 575d67cf N5): the lifecycle adapter's native evidence that the
/// exact bound root stopped, recorded at the current generation like every
/// other change. Expiry does not refuse it, because the stop, not the lapse,
/// is the evidence. A released actor then admits any other live root.
///
/// This judges the actor row, which keeps only its latest change, so it can
/// refuse the return of the invocation it last released and of no earlier
/// one. An adapter's owning transaction judges with `admit`, which adds the
/// retained stop the row cannot hold (review 798ff595); `apply` alone is the
/// replay of changes already judged.
pub fn apply(
    current: Option<&OwnershipState>,
    change: &OwnershipChange,
) -> Result<OwnershipState, OwnershipError> {
    validate_change(change)?;
    if let Some(current) = current {
        validate_state(current)?;
        if current.latest.request.id == change.request.id {
            return if current.latest == *change {
                Ok(current.clone())
            } else {
                Err(OwnershipError::RequestChanged)
            };
        }
    }
    let generation = current.map_or(0, |state| state.generation);
    if change.request.expected_generation != generation {
        return Err(OwnershipError::GenerationChanged);
    }
    let stop = change.observation.state == Lifecycle::Stopped;
    match current {
        // Nothing is owned, so nothing is released.
        None if stop => return Err(OwnershipError::LifecycleUnproved),
        None => {}
        Some(current) if released(current) => {
            if stop
                || current.latest.request.binding.invocation == change.request.binding.invocation
            {
                return Err(OwnershipError::LifecycleUnproved);
            }
            // The successor's lease is its own; only time may not run back.
            if change.recorded_at < current.latest.recorded_at
                || change.observation.observed_at < current.latest.observation.observed_at
            {
                return Err(OwnershipError::ObservationRegressed);
            }
        }
        Some(current) => {
            if current.latest.request.binding != change.request.binding {
                return Err(occupied(current));
            }
            if !stop && current.latest.request.renew_before <= change.recorded_at {
                return Err(OwnershipError::Expired);
            }
            // A stop ends the lease, so a shorter renew_before is no regression.
            if change.recorded_at < current.latest.recorded_at
                || change.observation.observed_at < current.latest.observation.observed_at
                || (!stop && change.request.renew_before < current.latest.request.renew_before)
            {
                return Err(OwnershipError::ObservationRegressed);
            }
        }
    }
    Ok(OwnershipState {
        generation: generation.checked_add(1).ok_or(OwnershipError::Invalid)?,
        latest: change.clone(),
    })
}

/// The judgement an adapter makes inside its owning write transaction: the
/// invocation's retained stop, then `apply` on the actor row. The released
/// invocation never returns to that actor, however many owners came and
/// stopped in between, since a new root brings a new invocation (design
/// 14b6efdf). Until review 798ff595 of car c4ceb7a8 this was judged from
/// the row alone, which forgets a release as soon as a later owner records.
///
/// `released` is the retained receipt of the observed stop that released
/// THIS change's invocation from THIS actor, read under the same actor lock
/// as the row; `None` states the adapter retains no such stop, which the
/// conformance suite's "no return" case holds every adapter to. Evidence of
/// another invocation, another actor or a non-stop is an adapter fault.
pub fn admit(
    current: Option<&OwnershipState>,
    released: Option<&OwnershipReceipt>,
    change: &OwnershipChange,
) -> Result<OwnershipState, OwnershipError> {
    if let Some(released) = released {
        validate_receipt(released, &released.change.request)?;
        let stop = &released.change;
        if stop.observation.state != Lifecycle::Stopped
            || stop.request.binding.actor != change.request.binding.actor
            || stop.request.binding.invocation != change.request.binding.invocation
        {
            return Err(OwnershipError::Invalid);
        }
        // The stop's own replay is apply's idempotence; anything else this
        // invocation asks of this actor after its stop is refused.
        if stop.request.id != change.request.id {
            return Err(OwnershipError::LifecycleUnproved);
        }
    }
    apply(current, change)
}

/// A child validates its parent binding; it does not acquire another root lease.
/// This judges the supplied snapshot, not its freshness. A future side-effect
/// writer must check its current owning row/generation in the same transaction;
/// a replayed receipt's state is not a current ownership observation.
pub fn check_current(
    state: &OwnershipState,
    binding: &RootBinding,
    generation: u64,
    now: DateTime<Utc>,
) -> Result<(), OwnershipError> {
    validate_state(state)?;
    if state.generation != generation {
        return Err(OwnershipError::GenerationChanged);
    }
    // A released actor has no current owner: not its old root, and not an
    // Occupied answer naming one.
    if released(state) {
        return Err(OwnershipError::LifecycleUnproved);
    }
    if state.latest.request.binding != *binding {
        return Err(occupied(state));
    }
    if state.latest.request.renew_before <= now {
        return Err(OwnershipError::Expired);
    }
    if now < state.latest.recorded_at
        || now - state.latest.observation.observed_at
            > Duration::seconds(i64::from(state.latest.window.max_age_seconds))
    {
        return Err(OwnershipError::LifecycleUnproved);
    }
    Ok(())
}

/// Read only the work-session named by the current root binding. The owning
/// boundary supplies the authenticated canonical actor, its authoritative
/// registry view and the read's time. A session recorded under a unique alias
/// still belongs to that canonical actor. There is no actor-wide lookup.
///
/// This is a read, with separately read ownership and job snapshots. A writer
/// or queue-driving operation must revalidate the binding, generation and
/// target under its own transaction and existing policy.
pub async fn read_bound_work_session(
    ownership: &dyn RootOwnershipRepository,
    jobs: &dyn JobsRepository,
    agents: &[AgentRow],
    caller: &CanonicalRootActor,
    binding: &RootBinding,
    generation: u64,
    now: DateTime<Utc>,
) -> Result<Job, OwnershipError> {
    if caller.actor_id() != &binding.actor {
        return Err(OwnershipError::ActorMismatch);
    }
    validate_binding(binding)?;
    let state = ownership
        .read(caller.actor_id())
        .await?
        .ok_or(OwnershipError::OwnershipMissing)?;
    if state.latest.request.binding.actor != binding.actor {
        return Err(OwnershipError::Invalid);
    }
    check_current(&state, binding, generation, now)?;

    let session = jobs
        .get_job(&binding.work_session)
        .await
        .map_err(|_| OwnershipError::Unavailable)?
        .ok_or(OwnershipError::WorkSessionMissing)?;
    let same_actor = session.metadata["actor"].as_str().is_some_and(|actor| {
        matches!(CanonicalRootActor::from_registry(agents, actor), Ok(actor) if &actor == caller)
    });
    if session.id != binding.work_session
        || session.kind != "work-session"
        || session.status != JobStatus::Open
        || !session.partition.is_real()
        || !same_actor
    {
        return Err(OwnershipError::WorkSessionMismatch);
    }
    Ok(session)
}

/// Shared service algorithm for the eventual authenticated boundary and its
/// persistence adapter. This function grants no policy or queue authority.
/// The trusted factory mints the existing wall-clock EventStamp AFTER native
/// observation, rather than freezing ingress time before that asynchronous read.
/// Original-request reconciliation reads the persistence adapter's receipt,
/// but invokes neither this factory nor the lifecycle adapter. After a write
/// boundary, an invalid acknowledgment cannot establish that nothing committed:
/// Reconcile retains the request and cause; retry only that original request.
/// The PostgreSQL adapter qualifies through the test-support conformance suite;
/// neither this service algorithm nor that storage activates an ownership guard.
pub async fn record<F: FnOnce() -> EventStamp + Send>(
    repository: &dyn RootOwnershipRepository,
    lifecycle: &dyn NativeRootLifecycle,
    caller: &CanonicalRootActor,
    request: &OwnershipRequest,
    window: ObservationWindow,
    stamp_factory: F,
) -> Result<RecordOutcome, RecordError> {
    if caller.actor_id() != &request.binding.actor {
        return Err(OwnershipError::ActorMismatch.into());
    }
    validate_binding(&request.binding)?;
    if request.id.is_nil() {
        return Err(OwnershipError::Invalid.into());
    }
    // A retained original is the answer to a lost response even after later
    // renewals. It is NOT a fresh current-binding check or lifecycle witness.
    if let Some(original) = repository.receipt(request.id).await? {
        validate_receipt(&original, request)?;
        return Ok(RecordOutcome::Reconciled(original));
    }
    let current = repository.read(&request.binding.actor).await?;
    if let Some(current) = &current {
        validate_state(current)?;
        // A competing call can commit this exact request after the first
        // receipt read but before the actor read (review 0d8d1289 N-a).
        // Re-read the retained receipt; the row itself is not an acknowledgment
        // or permission to manufacture one from a new observation.
        if current.latest.request == *request {
            let original = repository
                .receipt(request.id)
                .await?
                .ok_or(OwnershipError::OriginalReceiptMissing)?;
            validate_receipt(&original, request)?;
            return Ok(RecordOutcome::Reconciled(original));
        }
    }
    let observation = lifecycle.observe(&request.binding).await?;
    let stamp = stamp_factory();
    if stamp.actor() != caller.actor_id() {
        return Err(OwnershipError::ActorMismatch.into());
    }
    let change = OwnershipChange {
        request: request.clone(),
        observation,
        recorded_at: stamp.timestamp,
        window,
    };
    apply(current.as_ref(), &change)?;
    // The precheck cannot reserve ownership. The adapter MUST judge the same
    // transition again on the actor row inside its owning write transaction,
    // with `admit`: only it holds the retained stop this row-only precheck
    // cannot see, so a returning invocation is refused there (review 798ff595).
    let outcome = repository
        .compare_and_record(&change, &stamp)
        .await
        .map_err(|cause| {
            let cause = match cause {
                OwnershipError::CommitUnknown(reported_request_id)
                    if reported_request_id != request.id =>
                {
                    OwnershipError::CommitIdentityMismatch {
                        reported_request_id,
                    }
                }
                cause => cause,
            };
            if matches!(
                &cause,
                OwnershipError::CommitUnknown(_) | OwnershipError::CommitIdentityMismatch { .. }
            ) {
                RecordError::Reconcile {
                    request_id: request.id,
                    cause,
                }
            } else {
                RecordError::Rejected(cause)
            }
        })?;
    let unconfirmed = |cause| RecordError::Reconcile {
        request_id: request.id,
        cause,
    };
    validate_receipt(outcome.receipt(), request).map_err(unconfirmed)?;
    match outcome {
        RecordOutcome::Recorded(receipt) => {
            if receipt.change != change {
                return Err(unconfirmed(OwnershipError::UnjudgedChange));
            }
            Ok(RecordOutcome::Recorded(receipt))
        }
        RecordOutcome::Reconciled(receipt) => {
            let original = repository
                .receipt(request.id)
                .await
                .map_err(unconfirmed)?
                .ok_or_else(|| unconfirmed(OwnershipError::OriginalReceiptMissing))?;
            validate_receipt(&original, request).map_err(unconfirmed)?;
            if receipt != original {
                return Err(unconfirmed(OwnershipError::OriginalReceiptChanged));
            }
            Ok(RecordOutcome::Reconciled(original))
        }
    }
}

fn validate_receipt(
    receipt: &OwnershipReceipt,
    request: &OwnershipRequest,
) -> Result<(), OwnershipError> {
    validate_state(&receipt.state)?;
    if receipt.change.request != *request || receipt.state.latest != receipt.change {
        return Err(OwnershipError::RequestChanged);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

pub mod observer;

#[cfg(any(test, feature = "test-support"))]
pub mod conformance;

#[cfg(feature = "postgres")]
pub mod postgres;
