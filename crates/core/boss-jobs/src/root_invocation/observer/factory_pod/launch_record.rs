//! A factory seat's launch is recorded once, by its launcher (design
//! b1a57de0, Q1 answered by David 2026-12-13 14:54Z: option A; backlog
//! 7bfa8db1, step 1 of its next_action).
//!
//! WHY. The observer's cycle (`super::cycle`) judges a pod against an
//! [`ExpectedFactoryPod`], and that expectation must not come from the pod
//! being judged: a pod that vouched for itself could speak for any root it
//! named. Every agent door holds the machine token, the seat's own door
//! included, so a record filed with it could be written by the seat it
//! describes. Option A gives the launcher its own identity,
//! `automation:launcher:<adapter>` ([`launcher_of`]), kept apart from the
//! observer's (`automation:observer:<adapter>`): one program starts seats,
//! another reports their end.
//!
//! WHAT IT DOES. [`judge_launch`] is the rule a launch record is held to
//! before it is kept, and the store (`postgres::PgLaunchRecords`) keeps it
//! in one transaction with one fact. A record holds the binding, the pod's
//! name and the UID the API server answered the create call with. One
//! record per invocation and per pod UID, never changed: the same record
//! filed again is [`LaunchFiling::AlreadyRecorded`] and writes nothing, and
//! one that differs is refused. [`LaunchRecord::expected`] is the cycle's
//! argument.
//!
//! WHO FILES. `route` (`POST /api/jobs/root-launches`) files a record as the
//! launcher the launcher credential door (`crate::launcher_credential`)
//! authenticated, and as nobody else. `GET` on the same path answers one
//! record to the adapter's observer, and to nobody else (2026-12-15);
//! `http` is the observer's side of that read.
//!
//! WHAT IT DOES NOT DO, as of 2026-12-13. No launcher credential is minted
//! and no launcher runs, so no record can be written in production: the
//! door resolves nothing until the broker's Secret exists. The loop that
//! reads expected pods from these records is `super::cycle::watch`, run by
//! `super::cycle::program` (2026-12-16), which the observer pod runs once
//! its own credential is minted (2026-12-16). The broker's handler for the
//! launcher's credential, its mount, and the launcher with its Role are
//! the design's later cars, each a
//! trust-boundary car; the first mint and any grant are separate acts on
//! David's passkey. It resolves no alias: a
//! credential actor has none. It starts, stops and adopts nothing: a launcher that
//! lost a create answer deletes that pod and starts a new invocation
//! (b1a57de0 decision 2), and that is the launcher's car.

use boss_core::actor::ActorId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::RootBinding;
use super::cycle::ExpectedFactoryPod;
use super::launch::{FACTORY_LOOP_ADAPTER, factory_pod_name};

/// The principal prefix of a launcher, beside the observer's `observer:`
/// (`crate::observer_credential::PRINCIPAL_PREFIX`).
pub const LAUNCHER_PRINCIPAL_PREFIX: &str = "launcher:";

/// The launch route's path (`route`), defined here rather than beside the
/// route because the route is built only with PostgreSQL while the
/// launcher's and the observer's machine-gate doors, which open this path
/// for a filing and a read, are built always (review f8d0b4f7 F1). Under
/// `/api/jobs/` so every door that routes the jobs API by path already
/// reaches it.
pub const LAUNCHES_PATH: &str = "/api/jobs/root-launches";

/// The actor `adapter`'s launcher files as.
pub fn launcher_of(adapter: &str) -> ActorId {
    ActorId::automation(format!("{LAUNCHER_PRINCIPAL_PREFIX}{adapter}"))
}

/// One seat's launch, as its launcher saw the API server answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRecord {
    /// The launcher that created the pod and files this record.
    pub launcher: ActorId,
    pub binding: RootBinding,
    /// [`factory_pod_name`] of the binding: the name the pod was created
    /// under and the observer asks for.
    pub pod_name: String,
    /// The UID in the API server's answer to the create call, never one
    /// read from the pod afterwards.
    pub pod_uid: Uuid,
}

impl LaunchRecord {
    /// The pod the observer's cycle judges a reading against.
    pub fn expected(&self) -> ExpectedFactoryPod {
        ExpectedFactoryPod {
            binding: self.binding.clone(),
            pod_uid: self.pod_uid,
        }
    }
}

/// What a filing comes to. From [`judge_launch`], `New` means "keep it";
/// from the store, that it was kept by this filing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchFiling {
    New,
    /// The identical record already stands; nothing more is written.
    AlreadyRecorded,
}

/// Why a launch was not recorded. Every refusal but `CommitUnknown` means
/// nothing was written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchRefusal {
    #[error("the root binding is invalid: a registered agent and non-nil ids are required")]
    InvalidBinding,
    #[error("a launch is recorded for the factory-loop adapter alone")]
    UnsupportedAdapter,
    #[error(
        "a launch is filed by its adapter's launcher, naming itself; this filer or record \
         names another"
    )]
    NotTheLauncher,
    #[error("the pod name is not the one this invocation is launched as")]
    WrongPodName,
    #[error("the pod UID is nil; it must be the API server's answer to the create call")]
    NilPodUid,
    #[error(
        "another launch is recorded for this invocation or this pod; a launch record never \
         changes"
    )]
    Conflicts,
    #[error("the launch record store is unavailable")]
    Unavailable,
    /// What IS stored under the keys asked for is not a launch record, or is
    /// more of them than those keys allow. Never [`Self::Unavailable`]: an
    /// outage passes, and a launch record never changes, so asking again
    /// answers the same (reviews 80e647cb A2 and c5b3b0b2 F2).
    #[error(
        "what is stored here cannot be read as a launch record; asking again will not change \
         it"
    )]
    Malformed,
    /// A read over HTTP ([`http`]), of one launch or of the unfinished ones,
    /// came to no answer: it was refused, unanswered, or answered by
    /// something else. What is recorded is unknown, and the text says what
    /// was asked and what happened.
    #[error("the launch records could not be read, so what they hold is unknown: {0}")]
    Unread(String),
    #[error("whether the launch of invocation {0} was recorded is unknown; read it back")]
    CommitUnknown(Uuid),
}

/// Whether `filed_by` may keep `record`, given every record already kept
/// under its invocation or its pod UID (`retained`).
///
/// The record is judged whole before anything kept is compared, so a
/// refiling that would be refused fresh is refused again rather than
/// answered `AlreadyRecorded`.
pub fn judge_launch(
    filed_by: &ActorId,
    record: &LaunchRecord,
    retained: &[LaunchRecord],
) -> Result<LaunchFiling, LaunchRefusal> {
    crate::root_invocation::validate_binding(&record.binding)
        .map_err(|_| LaunchRefusal::InvalidBinding)?;
    if record.binding.adapter != FACTORY_LOOP_ADAPTER {
        return Err(LaunchRefusal::UnsupportedAdapter);
    }
    let launcher = launcher_of(&record.binding.adapter);
    if *filed_by != launcher || record.launcher != launcher {
        return Err(LaunchRefusal::NotTheLauncher);
    }
    if record.pod_name != factory_pod_name(&record.binding) {
        return Err(LaunchRefusal::WrongPodName);
    }
    if record.pod_uid.is_nil() {
        return Err(LaunchRefusal::NilPodUid);
    }
    if retained.iter().any(|kept| kept != record) {
        return Err(LaunchRefusal::Conflicts);
    }
    Ok(if retained.is_empty() {
        LaunchFiling::New
    } else {
        LaunchFiling::AlreadyRecorded
    })
}

#[cfg(test)]
mod tests;

pub mod http;

#[cfg(feature = "postgres")]
pub mod postgres;

#[cfg(feature = "postgres")]
pub mod route;
