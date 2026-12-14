//! One read-and-file cycle of the factory-loop lifecycle observer (designs
//! 89530c55 and a9365399; backlog 7bfa8db1 step 1).
//!
//! WHY. The launcher's binding (`launch`), the pod reader
//! ([`super::interpret_factory_pod_json`]) and the attestation intake
//! (`super::super::intake`) had landed and nothing joined them: no code read
//! a pod and filed what it proved. This is that join, for one root, once.
//!
//! WHAT IT DOES. [`FactoryPodObserver::cycle`] reads the pod of one
//! [`ExpectedFactoryPod`], judges the answer against that expectation, and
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
//! WHAT IT DOES NOT DO. Nothing calls it as of 2026-12-14: there is no loop,
//! no observer pod, no credential and no grant. [`FactoryPods`]'s API-server
//! adapter is `super::api_server::ApiServerPods` and [`AttestationDoor`]'s
//! HTTP adapter is `super::filing::HttpAttestationDoor` (both 2026-12-14),
//! and nothing builds either yet. It decides neither which roots to watch nor when to stop watching
//! one, and it confers no authority to start, stop or release anything.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::super::{Attestation, Lifecycle, LifecycleObservation, OwnershipError, RootBinding};
use super::launch::{FACTORY_EXECUTOR_CONTAINER, factory_pod_name};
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
/// `super::launch_record::LaunchRecord::expected`. No loop reads one yet,
/// so it stays an argument here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedFactoryPod {
    pub binding: RootBinding,
    pub pod_uid: Uuid,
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

/// What one cycle came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CycleOutcome {
    /// Retained. The caller passes this one back as `last`.
    Filed(Attestation),
    /// The last filing already says this and is not due again.
    NotDue,
    NoEvidence(NoEvidence),
    /// Nothing was retained, and the intake's words for it.
    Refused(String),
    /// The filing went unanswered. `last` stays as it was, so the next cycle
    /// files a fresh reading under its own evidence id: at worst one fact
    /// more, where refiling this one would grow stale as it was retried.
    Unknown(String),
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

    /// Read `root`'s pod once and file what it proves, if a filing is due.
    ///
    /// `last` is the newest attestation of this root this observer saw
    /// [`CycleOutcome::Filed`]; `None` after a restart, which costs one
    /// filing. `at` dates the observation. It is the caller's clock BEFORE
    /// the read, so a slow read makes the observation older, never fresher
    /// than it was. `evidence` is a new id for this reading.
    pub async fn cycle(
        &self,
        root: &ExpectedFactoryPod,
        last: Option<&Attestation>,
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
        let last = last
            .filter(|last| {
                last.observation.binding == root.binding && last.harness_incarnation == root.pod_uid
            })
            .map(|last| &last.observation);
        if let Some(last) = last {
            if last.state == Lifecycle::Stopped && observation.state == Lifecycle::Running {
                return CycleOutcome::NoEvidence(NoEvidence::RanAfterStop);
            }
            // A filing dated ahead of this clock is due: the intake refuses
            // it by name, where waiting for the clock would say nothing.
            let standing = (Duration::zero()..heartbeat(self.max_age))
                .contains(&(observation.observed_at - last.observed_at));
            if last.state == observation.state && standing {
                return CycleOutcome::NotDue;
            }
        }
        let attested = Attestation {
            observer: crate::observer_credential::actor_of(&root.binding.adapter),
            harness_incarnation: root.pod_uid,
            observation,
        };
        match self.door.file(&attested).await {
            Filing::Retained => CycleOutcome::Filed(attested),
            Filing::Refused(why) => CycleOutcome::Refused(why),
            Filing::Unknown(why) => CycleOutcome::Unknown(why),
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

#[cfg(test)]
mod tests;
