//! The production side of `NativeRootLifecycle` (design 89530c55, backlog
//! 7bfa8db1): a lifecycle is attested by a BOSS-managed observer whose
//! identity is isolated from the root executor, never by the executor or its
//! caller.
//!
//! An observer files an `Attestation` for one exact binding: canonical actor,
//! work-session, invocation and adapter, plus the harness incarnation it read
//! and the observation time. `accept_attestation` is the judgement its intake
//! door makes before retaining one; `AttestedLifecycle` answers the kernel's
//! `observe` from what was retained, judged again against the CURRENT grants.
//!
//! The jobs API mounts the attestation `intake` (2026-12-15) and nothing
//! files there yet: no observer runs, no credential is minted and no grant
//! is recorded. Attestations are retained in PostgreSQL
//! (`postgres::PgAttestationStore`, step 1b) and grants are read from its
//! registry (`postgres::PgObserverGrants`, empty until a grant is approved).
//! The jobs API resolves an observer credential
//! (`crate::observer_credential`, 2026-12-09) and mounts the grant door
//! (`http`, 2026-12-10), which judges a grant through `judge_grant` and
//! writes it through `postgres::PgObserverGrantWriter`. The
//! `grant-lifecycle-observer` ops verb calls that door, each run approved by
//! David's passkey (38d4db5b Q2): the approval is the grantor, and the
//! caller's asserted name grants nothing. No harness adapter is installed: a
//! new observer principal or credential is approved under the existing
//! credential boundary before it is installed (89530c55), and this confers
//! no authority to launch, stop, transfer or release a live executor.

use async_trait::async_trait;
use boss_core::actor::ActorId;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Lifecycle, LifecycleObservation, NativeRootLifecycle, OwnershipError, RootBinding};

/// How old a lifecycle observation may be and still be used, in seconds: the
/// one declaration of `max_age` (backlog 7bfa8db1, next_action step 2).
///
/// WHO READS IT. The attestation intake (`intake`), which refuses an older
/// observation when it is filed; and the observer's program
/// (`factory_pod::cycle::program`), whose cycle files an unchanged state
/// again at half of it (`factory_pod::cycle::heartbeat`). One reader is
/// still to be wired, and may take no second value: the admission door puts
/// it in `ObservationWindow::max_age_seconds`. An observer that believed a
/// longer one would let its evidence lapse between filings.
///
/// WHY TEN MINUTES. While its observer reads a root, a longer age hides no
/// stop: a changed state is filed by the first cycle that reads it. With the
/// observer away, the last state it filed stands until it ages out; after
/// that it proves nothing and releases nothing. So a longer age writes fewer
/// facts and rides out a longer absence, and leaves an old state standing
/// for longer. Ten minutes is one filing every five, 288 facts a day for
/// each root, and leaves five minutes for a refused filing to be retried or
/// the observer's pod to be replaced.
///
/// WHY A CONSTANT. The observer is another process and its credential opens
/// two operations of the jobs API, neither of which serves settings, so a
/// registry row would need a third one open to it. Compiled in, both sides
/// of one build agree. A window already recorded carries the value it was
/// judged by (`ObservationWindow`), so a later change rewrites no history.
pub const LIFECYCLE_MAX_AGE_SECONDS: u32 = 600;

/// How often the observer reads each root it watches, and its list of them,
/// in seconds (design 3c174524 D3). It is thirty times under
/// [`LIFECYCLE_MAX_AGE_SECONDS`], so several failed rounds cost nothing, and
/// a stopped seat waits seconds rather than minutes.
///
/// WHY A CONSTANT, here and for the deadline below (33fbff95). For the age's
/// reason: the observer's credential opens no read of any setting. And the
/// period must stay under half the age, which is compiled in too; a test
/// holds it there, and [`factory_pod::cycle::program`] refuses to be built
/// on one that is not.
pub const OBSERVER_PERIOD_SECONDS: u64 = 10;

/// How long one request of the observer's may take, its answer's body
/// included, in seconds (design 3c174524 D3). Each round of one root makes
/// at most three, one after the other, so a round can outlast the period;
/// it then delays the next, and two never overlap.
pub const OBSERVER_REQUEST_DEADLINE_SECONDS: u64 = 5;

/// [`LIFECYCLE_MAX_AGE_SECONDS`] as the duration its readers compare with.
pub fn lifecycle_max_age() -> Duration {
    Duration::seconds(i64::from(LIFECYCLE_MAX_AGE_SECONDS))
}

/// One observer principal and the registered harness adapters it may observe.
/// The owning door supplies these rows from its authoritative registry; a
/// request never chooses them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObserverGrant {
    pub observer: ActorId,
    pub adapters: Vec<String>,
}

/// What an observer read from the harness itself for one exact binding.
/// `observer` is the principal that filed it, as the intake authenticated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attestation {
    pub observer: ActorId,
    /// The harness process/conversation incarnation the observer read. A
    /// restarted harness is a new incarnation and cannot speak for the old one.
    pub harness_incarnation: Uuid,
    pub observation: LifecycleObservation,
}

/// Retained attestations, read by binding. `postgres::PgAttestationStore`
/// is the production store.
#[async_trait]
pub trait AttestationSource: Send + Sync {
    /// The newest accepted attestation for this exact binding, if any.
    async fn latest(&self, binding: &RootBinding) -> Result<Option<Attestation>, OwnershipError>;
    /// The incarnation pinned by the binding's first accepted attestation.
    async fn pinned_incarnation(
        &self,
        binding: &RootBinding,
    ) -> Result<Option<Uuid>, OwnershipError>;
}

/// The checks that hold both when an attestation is filed and whenever it is
/// later used: who attested, for which adapter, about exactly which root.
fn judge(
    grants: &[ObserverGrant],
    expected: &RootBinding,
    pinned_incarnation: Option<Uuid>,
    attested: &Attestation,
) -> Result<(), OwnershipError> {
    super::validate_binding(expected)?;
    if attested.harness_incarnation.is_nil() || attested.observation.evidence.is_nil() {
        return Err(OwnershipError::Invalid);
    }
    // Isolation: the observed actor is never an observer, here or anywhere in
    // the registry, so a root can never file through an observer's door.
    if attested.observer == expected.actor
        || grants.iter().any(|grant| grant.observer == expected.actor)
    {
        return Err(OwnershipError::ObserverNotIsolated);
    }
    let mut rows = grants
        .iter()
        .filter(|grant| grant.observer == attested.observer);
    let grant = rows.next().ok_or(OwnershipError::ObserverUnauthorized)?;
    if rows.next().is_some() {
        return Err(OwnershipError::Invalid);
    }
    if !grant
        .adapters
        .iter()
        .any(|adapter| adapter == &expected.adapter)
    {
        return Err(OwnershipError::ObserverUnauthorized);
    }
    // Unknown never supplies Running or Stopped; a binding that differs in
    // any part, or a later harness incarnation, leaves ownership unresolved.
    if attested.observation.binding != *expected
        || attested.observation.state == Lifecycle::Unknown
        || pinned_incarnation.is_some_and(|pinned| pinned != attested.harness_incarnation)
    {
        return Err(OwnershipError::LifecycleUnproved);
    }
    Ok(())
}

/// The intake's judgement before it retains an attestation. `filed_by` is the
/// principal the door authenticated; `retained` is any attestation already
/// kept under the same evidence id. Freshness is judged at `now` against the
/// published `max_age`; a replay is refused even when it is identical.
#[allow(clippy::too_many_arguments)]
pub fn accept_attestation(
    grants: &[ObserverGrant],
    filed_by: &ActorId,
    expected: &RootBinding,
    pinned_incarnation: Option<Uuid>,
    attested: &Attestation,
    retained: Option<&Attestation>,
    now: DateTime<Utc>,
    max_age: Duration,
) -> Result<(), OwnershipError> {
    if *filed_by != attested.observer {
        return Err(OwnershipError::ObserverUnauthorized);
    }
    judge(grants, expected, pinned_incarnation, attested)?;
    if retained.is_some() {
        return Err(OwnershipError::ObservationReplayed);
    }
    let observed_at = attested.observation.observed_at;
    if observed_at > now || now - observed_at > max_age {
        return Err(OwnershipError::LifecycleUnproved);
    }
    Ok(())
}

/// Whether an accepted attestation may follow `newest`, the one kept for the
/// same binding. The store asks under the binding's lock, so two observers
/// are judged one after the other and the second is judged against the first.
///
/// A STOP IS FINAL (design 3c174524 D4, 2026-12-15): no Running follows a
/// kept Stopped, whoever files it and however it is dated. The observer
/// remembers a stop only while it runs, so a restarted one, or a second one
/// during a rollout, could otherwise file Running over it. A later Stopped
/// still follows, because a kept stop ages out like any other evidence and
/// the owner's release needs a fresh one. The pod needs no comparing here:
/// [`accept_attestation`] has refused every incarnation but the binding's
/// pinned one, so another pod under this binding never gets this far. A real
/// restart is a new invocation, with its own binding and its own pin.
///
/// Otherwise retention order is observation order: older news filed after a
/// newer observation never becomes the newest, and an equal instant is no
/// later, so it cannot reorder the two either.
pub fn may_follow(newest: &Attestation, attested: &Attestation) -> Result<(), OwnershipError> {
    let (kept, filed) = (&newest.observation, &attested.observation);
    if kept.state == Lifecycle::Stopped && filed.state == Lifecycle::Running {
        return Err(OwnershipError::StopAttested);
    }
    if filed.observed_at <= kept.observed_at {
        return Err(OwnershipError::ObservationRegressed);
    }
    Ok(())
}

/// The one grant a grant writer may record for `adapter`, or why not
/// (design 38d4db5b Q2, answered as proposed by David 2026-12-08 14:47Z:
/// a grant is written by a platform-admin seat, each write a jobs event,
/// refused for an actor that is itself a registered executor of the adapter
/// it grants).
///
/// The grant is SCOPED TO ONE ADAPTER (38d4db5b Q1): it names the actor the
/// observer credential door gives that adapter's slot,
/// `automation:observer:<adapter>`, and that adapter alone, so a request
/// never chooses which observer is granted or for what. An adapter whose
/// name the door could never authenticate (the slot file rule of
/// [`crate::runner_credential::slot_of`]) is refused: its grant would name
/// an observer no credential can ever present.
///
/// `executors` are the registered executors of `adapter`, read by the
/// owning door from its authoritative registry, never from the request. An
/// EMPTY list is refused: it is as likely an unread registry as an adapter
/// nobody runs, and an adapter nobody runs needs no observer.
///
/// That the grantor holds platform-admin is the calling door's policy check,
/// not this judgement's.
pub fn judge_grant(
    grantor: &ActorId,
    adapter: &str,
    executors: &[ActorId],
) -> Result<ObserverGrant, OwnershipError> {
    let slot = format!("{adapter}.current");
    if crate::runner_credential::slot_of(&slot).map(|(name, _)| name) != Some(adapter) {
        return Err(OwnershipError::Invalid);
    }
    if executors.is_empty() {
        return Err(OwnershipError::Invalid);
    }
    let observer = crate::observer_credential::actor_of(adapter);
    // The observer must stay isolated from every root it could attest.
    if executors.contains(&observer) {
        return Err(OwnershipError::ObserverNotIsolated);
    }
    // An executor of this adapter would choose who attests its own
    // lifecycle; an observer would extend observation by its own hand.
    if executors.contains(grantor) || is_observer(grantor) {
        return Err(OwnershipError::GrantorNotIsolated);
    }
    Ok(ObserverGrant {
        observer,
        adapters: vec![adapter.to_owned()],
    })
}

/// Whether `actor` is the actor of some adapter's observer credential.
fn is_observer(actor: &ActorId) -> bool {
    matches!(
        actor,
        ActorId::Automation(name) if name.starts_with(crate::observer_credential::PRINCIPAL_PREFIX)
    )
}

/// Where the grant door reads an adapter's registered executors, the list
/// [`judge_grant`] refuses a grantor from (design 38d4db5b Q2). Read afresh
/// on every grant and never from the request. A failed read returns its
/// error, never an empty list: an unread registry is not "nobody runs it".
#[async_trait]
pub trait AdapterExecutors: Send + Sync {
    async fn of(&self, adapter: &str) -> Result<Vec<ActorId>, OwnershipError>;
}

/// The executors of EVERY adapter are every registered agent, by id and by
/// each alias that signs as it — the production [`AdapterExecutors`].
///
/// WHY EVERY AGENT (builder run 49830a28, 2026-12-09). No registry maps an
/// actor to a lifecycle adapter: the agents table has no adapter column, and
/// the harness rows (`infra/platform/harnesses`) name host tools, are read
/// by the CLI alone, and have no row for the interactive app-server session
/// whose collision 7bfa8db1 measured. Any registered agent can run a root
/// under any adapter — a factory loop or an app conversation is whichever
/// agent's harness started it — so the list that cannot miss an executor
/// is all of them. The consequence is the one 38d4db5b Q2 asks for: no
/// agent can grant any observer, so a grant comes from a platform-admin
/// seat that is no agent — the ops runner on a request David approved with
/// his passkey, or a person. A registry that names each adapter's
/// executors replaces this behind the same port, and only narrows it.
pub struct EveryRegisteredAgent {
    agents: std::sync::Arc<dyn crate::agents::AgentsRegistry>,
}

impl EveryRegisteredAgent {
    pub fn new(agents: std::sync::Arc<dyn crate::agents::AgentsRegistry>) -> Self {
        Self { agents }
    }
}

#[async_trait]
impl AdapterExecutors for EveryRegisteredAgent {
    async fn of(&self, _adapter: &str) -> Result<Vec<ActorId>, OwnershipError> {
        let rows = self.agents.list().await.map_err(|error| {
            tracing::warn!(%error, "the agents registry could not be read; no observer grant is judged");
            OwnershipError::Unavailable
        })?;
        // An alias is listed beside its id: the login door rewrites one to
        // the other, and a door that did not would still meet the alias.
        Ok(rows
            .iter()
            .flat_map(|row| std::iter::once(&row.id).chain(&row.aliases))
            .map(|id| id.parse::<ActorId>().unwrap_or_else(|never| match never {}))
            .collect())
    }
}

/// The observer registry's grants as they stand NOW, read by the owning door
/// from its authoritative registry. The contract (review 7f14ee1e): every
/// `AttestedLifecycle::observe` calls `current` afresh, so a revoked grant
/// stops the very next answer; nothing caches a grant between observations.
/// A failed read returns its error, never an empty list: an unreadable
/// registry is not the same fact as "no observer is granted".
#[async_trait]
pub trait ObserverGrants: Send + Sync {
    async fn current(&self) -> Result<Vec<ObserverGrant>, OwnershipError>;
}

/// The first production `NativeRootLifecycle`: answers from the retained
/// attestation, judged at each observation against the grants read from
/// `ObserverGrants` at that moment, and only with complete binding evidence:
/// a retained attestation always has the incarnation its first acceptance
/// pinned, so a missing pin is unproved rather than unchecked. Freshness stays
/// the kernel's, judged against the recording time in `record`/`apply`.
pub struct AttestedLifecycle<S, G> {
    source: S,
    grants: G,
}

impl<S, G> AttestedLifecycle<S, G> {
    pub fn new(source: S, grants: G) -> Self {
        Self { source, grants }
    }
}

#[async_trait]
impl<S: AttestationSource, G: ObserverGrants> NativeRootLifecycle for AttestedLifecycle<S, G> {
    async fn observe(&self, binding: &RootBinding) -> Result<LifecycleObservation, OwnershipError> {
        let attested = self
            .source
            .latest(binding)
            .await?
            .ok_or(OwnershipError::LifecycleUnproved)?;
        let pinned = self
            .source
            .pinned_incarnation(binding)
            .await?
            .ok_or(OwnershipError::LifecycleUnproved)?;
        let grants = self.grants.current().await?;
        judge(&grants, binding, Some(pinned), &attested)?;
        Ok(attested.observation)
    }
}

#[cfg(test)]
mod tests;

pub mod factory_pod;

pub mod grant_approval;

#[cfg(feature = "postgres")]
pub mod postgres;

#[cfg(feature = "postgres")]
pub mod http;

#[cfg(feature = "postgres")]
pub mod intake;
