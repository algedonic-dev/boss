//! Compatible domain prerequisite for design14b6efdf / backlog7bfa8db1.
//!
//! A native invocation is provenance, never an actor or authorization. Nothing
//! calls these ports in production yet: the PostgreSQL adapter is unwired;
//! authenticated canonical actor resolution and the app/CLI lifecycle adapters
//! must precede any admission or handoff enforcement. In particular, this does
//! not protect a running factory, transfer ownership or prove commands stopped.

use async_trait::async_trait;
use boss_core::{actor::ActorId, job::JobId, publisher::EventStamp};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
    if change.observation.binding != change.request.binding
        || change.observation.state != Lifecycle::Running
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

/// Deterministic transition/replay. There is deliberately no takeover operation:
/// neither an expired lease nor a stopped observation authorizes transfer.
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
    if let Some(current) = current {
        if current.latest.request.binding != change.request.binding {
            return Err(occupied(current));
        }
        if current.latest.request.renew_before <= change.recorded_at {
            return Err(OwnershipError::Expired);
        }
        if change.recorded_at < current.latest.recorded_at
            || change.observation.observed_at < current.latest.observation.observed_at
            || change.request.renew_before < current.latest.request.renew_before
        {
            return Err(OwnershipError::ObservationRegressed);
        }
    }
    Ok(OwnershipState {
        generation: generation.checked_add(1).ok_or(OwnershipError::Invalid)?,
        latest: change.clone(),
    })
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
    caller: &ActorId,
    request: &OwnershipRequest,
    window: ObservationWindow,
    stamp_factory: F,
) -> Result<RecordOutcome, RecordError> {
    if caller != &request.binding.actor {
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
    if stamp.actor() != caller {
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
    // transition again on the actor row inside its owning write transaction.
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

#[cfg(any(test, feature = "test-support"))]
pub mod conformance;

#[cfg(feature = "postgres")]
pub mod postgres;
