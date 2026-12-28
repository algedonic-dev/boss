//! One read-and-file cycle of the factory-loop lifecycle observer (designs
//! 89530c55 and a9365399; backlog 7bfa8db1 step 1).
//!
//! WHY. The launcher's binding (`launch`), the pod reader
//! ([`super::interpret_factory_pod_json`]) and the attestation intake
//! (`super::super::intake`) had landed and nothing joined them: no code read
//! a pod and filed what it proved. This is that join, for one root, once.
//!
//! WHAT IT DOES. [`FactoryPodObserver::observe_launch`] looks up the launch
//! for one invocation before reading its pod (design b1a57de0). It judges
//! the answer against the binding and UID recorded by the launcher, and
//! either files one [`Attestation`] or files nothing and names why. A read
//! that failed, a pod that is absent, another pod or another binding under
//! the expected name, and a state the kubelet did not report are each
//! [`NoEvidence`]: none of them is ever filed as a stop.
//!
//! WHEN IT FILES. Every filing is one permanent fact, and a pod read every
//! ten seconds would write 8,640 a day for each root. So a state is filed
//! when it CHANGES, at once, and otherwise on [`heartbeat`]: half the age at
//! which an attestation stops being usable. The heartbeat cannot be dropped,
//! for a stop either: the kernel refuses an observation older than its
//! window (`root_invocation::apply`), so evidence filed once could release
//! its root only for that long. Half leaves the other half to retry a filing
//! that was refused or went unanswered. It is derived from `max_age`, not a
//! second setting, so the slice that declares `max_age` cannot leave the two
//! disagreeing; at ten minutes it is 288 facts a day.
//!
//! WHEN AN ANSWER IS LOST the filing may have been kept, so the very same
//! attestation is filed again, under its own evidence id, until it is
//! answered: the intake answers `already-attested` if it had landed (its own
//! instruction, `super::super::intake`). Filing a fresh reading instead kept
//! one fact for every cycle, 60 in 600 seconds (backlog c6e8809b). A change
//! of state is still filed at once, and at the heartbeat the old reading
//! gives way to a fresh one, so a repeat never outlives half of `max_age`
//! and lost answers cost no more facts than answered ones: one for each
//! change, one for each heartbeat, one for each restart.
//!
//! WHEN THE INTAKE ANSWERS ALREADY-STOPPED (design 3c174524 D4) the root's
//! stop is kept, filed by an observer before this one or beside it. This one
//! holds the root stopped from then on ([`LastFiling::StopKept`]): a reading
//! of Running is filed no more, and the stop, once read here, at once.
//!
//! WHAT IT DOES NOT DO. Its loop ([`watch`]) is run by the observer's
//! program ([`program`], 2026-12-16), which the observer pod's process runs
//! through [`pod`]; as of 2026-12-16 there is no credential and no grant,
//! so that pod builds nothing.
//! [`FactoryPods`]'s API-server adapter is `super::api_server::ApiServerPods`
//! and [`AttestationDoor`]'s HTTP adapter is
//! `super::filing::HttpAttestationDoor` (both 2026-12-14), and only the
//! program builds either. It needs an invocation supplied by its caller and
//! a trusted read of the launch record. The jobs API answers that read to the
//! observer's credential (`GET /api/jobs/root-launches`,
//! `super::launch_record::route`), and [`RecordedFactoryLaunches`]'s HTTP
//! adapter over it is `super::launch_record::http::HttpLaunchRecords` (both
//! 2026-12-15).

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::super::{Attestation, Lifecycle, LifecycleObservation, OwnershipError, RootBinding};
use super::launch::{FACTORY_EXECUTOR_CONTAINER, factory_pod_name};
use super::launch_record::{LaunchRecord, LaunchRefusal, judge_launch};
use super::{carries_binding, interpret_factory_pod_json};

/// The pod one root was launched as, known WITHOUT reading that pod.
///
/// Both halves belong to whoever launched it: the binding it was asked to
/// bind, and the UID the API server answered its create call with. Filling
/// either from the pod under judgement would make the comparison agree with
/// itself, and any pod could then speak for the root it names.
///
/// Where the observer reads this from was decided on 2026-12-13 (design
/// b1a57de0, Q1 option A): the launch its launcher recorded,
/// `super::launch_record::LaunchRecord::expected`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedFactoryPod {
    pub binding: RootBinding,
    pub pod_uid: Uuid,
}

/// The trusted, read-only launch lookup for the observer's current invocation.
#[async_trait]
pub trait RecordedFactoryLaunches: Send + Sync {
    /// `None` means there is no committed record under this exact invocation.
    /// An unavailable or unreadable record must be an error.
    async fn launch(&self, invocation: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal>;
}

/// The API server's answer for one pod name, in the seats' own namespace.
#[async_trait]
pub trait FactoryPods: Send + Sync {
    /// `None` only when the API server itself answered that no such pod
    /// exists. Anything else that is not a pod (a refusal, a timeout, an
    /// unreadable body) is an error naming the cause. The read is the API
    /// server's current one, never a watch cache: the cycle dates it from
    /// the moment it was asked for.
    async fn read(&self, name: &str) -> Result<Option<Value>, String>;
}

/// What the attestation intake answered one filing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filing {
    /// Retained, by this filing or by an identical earlier one.
    Retained,
    /// Judged and not retained, in the intake's own words.
    Refused(String),
    /// Not retained, because this root's stop already is: the one refusal
    /// that says something about the root.
    AlreadyStopped(String),
    /// Whether it was retained is unknown.
    Unknown(String),
}

/// Where an attestation is filed, under the observer's own credential.
#[async_trait]
pub trait AttestationDoor: Send + Sync {
    async fn file(&self, attested: &Attestation) -> Filing;
}

/// Why a reading proved nothing about the root, so nothing was filed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoEvidence {
    #[error("no launch was recorded for invocation {0}")]
    LaunchMissing(Uuid),
    #[error("the launch record could not establish an expected pod: {0}")]
    LaunchUnreadable(LaunchRefusal),
    #[error("the launch record answers for another invocation; expected {0}")]
    OtherLaunch(Uuid),
    #[error("the pod could not be read: {0}")]
    Unreadable(String),
    #[error("the API server has no such pod; a pod that is gone is a stop nobody saw")]
    Absent,
    #[error("the pod under this name is not the one launched: its UID or its binding differs")]
    AnotherPod,
    #[error(
        "the pod read as running after its stop was attested; a pod that never restarts cannot"
    )]
    RanAfterStop,
    #[error("the pod does not establish that its executor runs or stopped: {0}")]
    Unproved(#[from] OwnershipError),
}

impl NoEvidence {
    /// Whether this observer failed to read what it needed, rather than read
    /// it and find nothing proved. The first is a fault here and says nothing
    /// about the root (review 33812434 A2).
    pub fn is_unread(&self) -> bool {
        match self {
            Self::LaunchMissing(_)
            | Self::LaunchUnreadable(_)
            | Self::OtherLaunch(_)
            | Self::Unreadable(_) => true,
            Self::Absent | Self::AnotherPod | Self::RanAfterStop | Self::Unproved(_) => false,
        }
    }
}

/// What one cycle came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CycleOutcome {
    /// Retained, by this filing or by the unanswered one it repeated.
    Filed(Attestation),
    /// The last filing already says this and is not due again.
    NotDue,
    NoEvidence(NoEvidence),
    /// Nothing was retained, and the intake's words for it.
    Refused(String),
    /// The Running filed was refused over a stop this observer did not file.
    AlreadyStopped {
        attested: Attestation,
        why: String,
    },
    /// The filing went unanswered, and may have been retained.
    Unknown {
        attested: Attestation,
        why: String,
    },
}

/// What this observer remembers of one root between its cycles: the newest
/// attestation it filed, and whether the intake answered for it. Memory
/// only, so a restart starts at [`LastFiling::Unmade`] and costs one fact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LastFiling {
    #[default]
    Unmade,
    Retained(Attestation),
    /// Filed, and whether it was retained is unknown.
    Unanswered(Attestation),
    /// The Running the intake refused because the root's stop is kept.
    StopKept(Attestation),
}

impl LastFiling {
    /// What to remember after `outcome`. A refusal promises only that THAT
    /// request wrote nothing: it settles no earlier filing, so an unanswered
    /// one is still unanswered after it.
    pub fn after(self, outcome: &CycleOutcome) -> Self {
        match outcome {
            CycleOutcome::Filed(attested) => Self::Retained(attested.clone()),
            CycleOutcome::Unknown { attested, .. } => Self::Unanswered(attested.clone()),
            CycleOutcome::AlreadyStopped { attested, .. } => Self::StopKept(attested.clone()),
            CycleOutcome::Refused(_) | CycleOutcome::NotDue | CycleOutcome::NoEvidence(_) => self,
        }
    }

    fn attested(&self) -> Option<&Attestation> {
        match self {
            Self::Unmade => None,
            Self::Retained(attested) | Self::Unanswered(attested) | Self::StopKept(attested) => {
                Some(attested)
            }
        }
    }
}

/// How long a filed state stands before it is filed again unchanged: see the
/// module's WHEN IT FILES.
pub fn heartbeat(max_age: Duration) -> Duration {
    max_age / 2
}

pub struct FactoryPodObserver<P, D> {
    pods: P,
    door: D,
    max_age: Duration,
}

impl<P: FactoryPods, D: AttestationDoor> FactoryPodObserver<P, D> {
    /// `max_age` is how old an attestation may be and still be used, from
    /// the published contract the intake and the ownership window read. One
    /// that is not positive leaves no attestation usable, so it is refused.
    pub fn new(pods: P, door: D, max_age: Duration) -> Result<Self, OwnershipError> {
        if max_age <= Duration::zero() {
            return Err(OwnershipError::Invalid);
        }
        Ok(Self {
            pods,
            door,
            max_age,
        })
    }

    /// Read the invocation's immutable launch before judging its pod.
    /// A missing, unreadable, or mismatched record ends the observation
    /// before any pod read or filing. `at` comes from the caller's clock
    /// before the lookup and pod read.
    pub async fn observe_launch(
        &self,
        launches: &impl RecordedFactoryLaunches,
        invocation: Uuid,
        last: &LastFiling,
        at: DateTime<Utc>,
        evidence: Uuid,
    ) -> CycleOutcome {
        let record = match launches.launch(invocation).await {
            Ok(Some(record)) => record,
            Ok(None) => return CycleOutcome::NoEvidence(NoEvidence::LaunchMissing(invocation)),
            Err(why) => return CycleOutcome::NoEvidence(NoEvidence::LaunchUnreadable(why)),
        };
        if record.binding.invocation != invocation {
            return CycleOutcome::NoEvidence(NoEvidence::OtherLaunch(invocation));
        }
        if let Err(why) = judge_launch(&record.launcher, &record, &[]) {
            return CycleOutcome::NoEvidence(NoEvidence::LaunchUnreadable(why));
        }
        self.cycle(&record.expected(), last, at, evidence).await
    }

    /// Read `root`'s pod once and file what it proves, if a filing is due.
    ///
    /// `last` is what [`LastFiling::after`] kept of this root's earlier
    /// cycles. `at` dates the observation. It is the caller's clock BEFORE
    /// the read, so a slow read makes the observation older, never fresher
    /// than it was. `evidence` is a new id for this reading.
    pub(super) async fn cycle(
        &self,
        root: &ExpectedFactoryPod,
        last: &LastFiling,
        at: DateTime<Utc>,
        evidence: Uuid,
    ) -> CycleOutcome {
        let pod = match self.pods.read(&factory_pod_name(&root.binding)).await {
            Ok(pod) => pod,
            Err(cause) => return CycleOutcome::NoEvidence(NoEvidence::Unreadable(cause)),
        };
        let observation = match prove(root, pod.as_ref(), at, evidence) {
            Ok(observation) => observation,
            Err(why) => return CycleOutcome::NoEvidence(why),
        };
        // A filing made for another root, or another pod, says nothing here.
        let earlier = last.attested().filter(|earlier| {
            earlier.observation.binding == root.binding
                && earlier.harness_incarnation == root.pod_uid
        });
        if let Some(earlier) = earlier {
            let seen = &earlier.observation;
            let stopped =
                seen.state == Lifecycle::Stopped || matches!(last, LastFiling::StopKept(_));
            if stopped && observation.state == Lifecycle::Running {
                return CycleOutcome::NoEvidence(NoEvidence::RanAfterStop);
            }
            // A filing dated ahead of this clock is due: the intake refuses
            // it by name, where waiting for the clock would say nothing.
            let standing = (Duration::zero()..heartbeat(self.max_age))
                .contains(&(observation.observed_at - seen.observed_at));
            if seen.state == observation.state && standing {
                return match last {
                    // It may have landed, so it is asked about again, never
                    // replaced: see the module's WHEN AN ANSWER IS LOST.
                    LastFiling::Unanswered(_) => self.file(earlier.clone()).await,
                    LastFiling::Unmade | LastFiling::Retained(_) | LastFiling::StopKept(_) => {
                        CycleOutcome::NotDue
                    }
                };
            }
        }
        self.file(Attestation {
            observer: crate::observer_credential::actor_of(&root.binding.adapter),
            harness_incarnation: root.pod_uid,
            observation,
        })
        .await
    }

    async fn file(&self, attested: Attestation) -> CycleOutcome {
        match self.door.file(&attested).await {
            Filing::Retained => CycleOutcome::Filed(attested),
            Filing::Refused(why) => CycleOutcome::Refused(why),
            Filing::AlreadyStopped(why) => CycleOutcome::AlreadyStopped { attested, why },
            Filing::Unknown(why) => CycleOutcome::Unknown { attested, why },
        }
    }
}

/// What the pod read proves about `root`. The interpreter refuses another pod
/// too; it is named here first because it means a different repair.
fn prove(
    root: &ExpectedFactoryPod,
    pod: Option<&Value>,
    at: DateTime<Utc>,
    evidence: Uuid,
) -> Result<LifecycleObservation, NoEvidence> {
    let pod = pod.ok_or(NoEvidence::Absent)?;
    let uid = pod["metadata"]["uid"]
        .as_str()
        .and_then(|uid| uid.parse::<Uuid>().ok());
    if uid != Some(root.pod_uid) || !carries_binding(pod, &root.binding) {
        return Err(NoEvidence::AnotherPod);
    }
    Ok(interpret_factory_pod_json(
        &root.binding,
        root.pod_uid,
        FACTORY_EXECUTOR_CONTAINER,
        Some(pod),
        at,
        evidence,
    )?)
}

pub mod pod;
pub mod program;
pub mod watch;

#[cfg(test)]
mod tests;
