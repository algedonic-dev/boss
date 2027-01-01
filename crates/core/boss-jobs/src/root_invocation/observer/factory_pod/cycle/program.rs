//! The observer's program: one watch for each unfinished launch (design
//! 3c174524 D1 to D3; backlog 7bfa8db1).
//!
//! WHY. The loop over one seat ([`super::watch`]) is told which launch to
//! watch and when to end. This decides both, from the record alone.
//!
//! WHAT IT WATCHES (D1). Every period it asks the jobs API for its adapter's
//! unfinished launches ([`UnfinishedFactoryLaunches`]) and starts a watch
//! for each one not watched yet. It never lists pods: one that was never
//! created, or is gone already, would be missing from such a list and look
//! like nothing to watch.
//!
//! WHEN A WATCH ENDS (D2). When its launch is missing from a WHOLE list: a
//! stop is kept and no actor owns through the invocation. Nothing else ends
//! one while the program runs. A list that failed, was refused or broke off
//! between its pages starts and ends nothing. A stop this observer filed, or
//! was told is already kept, ends nothing either: the owner's release needs
//! a fresh reading of it, so the cycle goes on filing until the record has
//! both. A pod that vanished before anyone saw it stop therefore stays
//! watched and unproved, until the authorized reconciliation (step 9 of the
//! item) settles it.
//!
//! HOW IT RUNS (D3). One root's slow pod delays no other root and not the
//! list, and the list delays no root. Lists never overlap, and a watch told
//! to end is gone before its launch can be watched again, so no launch has
//! two watches here. Told to stop, the program ends every watch between its
//! cycles and waits for a filing under way to be answered.
//!
//! WHAT IT REMEMBERS. Nothing a restart must recover: the list is read at
//! once, and each watch starts from its pod.
//!
//! WHO RUNS IT. The observer pod's process, `boss-factory-observer`, through
//! [`super::pod::serve`]. The credential is read once, when the program is
//! built, so `serve` builds it again whenever the credential changes. As of
//! 2026-12-16 no observer credential is minted and no grant is recorded
//! (next_action step 5 of the item), so the pod waits and builds nothing.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::future::Future;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use tokio::sync::{oneshot, watch};
use tokio::time::MissedTickBehavior;

use super::super::api_server::{ApiServerPods, ReaderUnbuilt};
use super::super::filing::{DoorUnbuilt, HttpAttestationDoor};
use super::super::launch_record::http::HttpLaunchRecords;
use super::*;
use crate::root_invocation::observer::{
    OBSERVER_PERIOD_SECONDS, OBSERVER_REQUEST_DEADLINE_SECONDS, lifecycle_max_age,
};

/// The launches of the observer's adapter that still need watching.
#[async_trait]
pub trait UnfinishedFactoryLaunches: Send + Sync {
    /// Every one of them, or an error. Never a part: a launch missing from
    /// this list ends its watch. `paged` is told each time a page is read
    /// and more are to follow, and of nothing else.
    async fn unfinished(&self, paged: &(dyn Fn() + Sync)) -> Result<Vec<Uuid>, LaunchRefusal>;
}

/// What the program tells its caller. The unchanged rounds are told too: a
/// program that only spoke on change could not be told from one that died.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Report<'a> {
    /// A page of a list still being read arrived. A long list is many
    /// requests, each with its own deadline, so without this its reader
    /// could not be told from a stuck one (review of car ef74fcf6).
    Paged,
    /// A whole list was read, holding this many launches.
    Listed(usize),
    /// No whole list was read, so no watch was started or ended.
    Unlisted(&'a LaunchRefusal),
    Started(Uuid),
    /// What one round of one root's watch came to.
    Round(Uuid, &'a CycleOutcome),
    Ended(Uuid),
}

/// Why the program was not built. Never carries a credential.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProgramUnbuilt {
    #[error("the jobs API's side: {0}")]
    JobsApi(#[from] DoorUnbuilt),
    #[error("the cluster's side: {0}")]
    Cluster(#[from] ReaderUnbuilt),
    #[error("the declared period cannot keep evidence usable for its declared age")]
    Period,
}

pub struct FactoryObserver<L, P, D> {
    launches: L,
    observer: FactoryPodObserver<P, D>,
    every: std::time::Duration,
}

impl FactoryObserver<HttpLaunchRecords, ApiServerPods, HttpAttestationDoor> {
    /// The program as its own pod runs it: launches and filings through the
    /// jobs API at `jobs_api` under the observer's `credential`, pods of
    /// `namespace` from the cluster API at `api_server` under the pod's own
    /// ServiceAccount.
    pub fn in_pod(
        jobs_api: &str,
        credential: &str,
        api_server: &str,
        namespace: &str,
    ) -> Result<Self, ProgramUnbuilt> {
        let deadline = std::time::Duration::from_secs(OBSERVER_REQUEST_DEADLINE_SECONDS);
        Self::new(
            HttpLaunchRecords::new(jobs_api, credential, deadline)?,
            ApiServerPods::in_pod(api_server, namespace, deadline)?,
            HttpAttestationDoor::new(jobs_api, credential, deadline)?,
        )
    }
}

impl<L, P, D> FactoryObserver<L, P, D>
where
    L: RecordedFactoryLaunches + UnfinishedFactoryLaunches,
    P: FactoryPods,
    D: AttestationDoor,
{
    /// On the one declared age and period ([`lifecycle_max_age`],
    /// [`OBSERVER_PERIOD_SECONDS`]).
    pub fn new(launches: L, pods: P, door: D) -> Result<Self, ProgramUnbuilt> {
        let max_age = lifecycle_max_age();
        let every = std::time::Duration::from_secs(OBSERVER_PERIOD_SECONDS);
        // The watch refuses the same periods, but only once there is a
        // launch to watch.
        let usable = Duration::from_std(every)
            .is_ok_and(|every| every > Duration::zero() && every < heartbeat(max_age));
        if !usable {
            return Err(ProgramUnbuilt::Period);
        }
        Ok(Self {
            launches,
            observer: FactoryPodObserver::new(pods, door, max_age)
                .map_err(|_| ProgramUnbuilt::Period)?,
            every,
        })
    }

    /// Watch every unfinished launch until `until` resolves. `clock` is
    /// [`FactoryPodObserver::watch`]'s.
    pub async fn run(
        &self,
        clock: impl Fn() -> DateTime<Utc>,
        report: impl Fn(Report<'_>),
        until: impl Future<Output = ()>,
    ) -> Result<(), OwnershipError> {
        let (clock, report) = (&clock, &report);
        let mut rounds = tokio::time::interval(self.every);
        rounds.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut watches = FuturesUnordered::new();
        // Every launch with a watch in `watches`. Dropping the sender tells
        // its watch to end; the entry stays until the watch has ended.
        let mut watched: HashMap<Uuid, Option<oneshot::Sender<()>>> = HashMap::new();
        tokio::pin!(until);
        let (pages, mut paged) = watch::channel(());
        let ended = 'rounds: loop {
            let round = async {
                rounds.tick().await;
                self.launches.unfinished(&|| pages.send_replace(())).await
            };
            tokio::pin!(round);
            let listed = loop {
                tokio::select! {
                    biased;
                    () = &mut until => break 'rounds Ok(()),
                    Some((invocation, ended)) = watches.next() => {
                        watched.remove(&invocation);
                        report(Report::Ended(invocation));
                        if let Err(why) = ended {
                            break 'rounds Err(why);
                        }
                    }
                    // `pages` outlives the loop, so this is never an error.
                    Ok(()) = paged.changed() => report(Report::Paged),
                    listed = &mut round => break listed,
                }
            };
            let listed = match listed {
                Ok(listed) => listed,
                Err(why) => {
                    report(Report::Unlisted(&why));
                    continue;
                }
            };
            report(Report::Listed(listed.len()));
            let unfinished: HashSet<Uuid> = listed.iter().copied().collect();
            for (invocation, end) in &mut watched {
                if !unfinished.contains(invocation) {
                    end.take();
                }
            }
            for invocation in listed {
                let Entry::Vacant(unwatched) = watched.entry(invocation) else {
                    continue;
                };
                let (end, told) = oneshot::channel();
                unwatched.insert(Some(end));
                report(Report::Started(invocation));
                watches.push(async move {
                    let ended = self
                        .observer
                        .watch(
                            &self.launches,
                            invocation,
                            self.every,
                            clock,
                            |outcome: &CycleOutcome| report(Report::Round(invocation, outcome)),
                            async {
                                // Only ever dropped, never sent.
                                let _ = told.await;
                            },
                        )
                        .await;
                    (invocation, ended)
                });
            }
        };
        watched.clear();
        while let Some((invocation, _)) = watches.next().await {
            report(Report::Ended(invocation));
        }
        ended
    }
}
