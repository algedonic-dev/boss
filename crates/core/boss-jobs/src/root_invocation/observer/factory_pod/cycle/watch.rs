//! The observer's loop over one factory seat (designs 89530c55 and
//! b1a57de0; backlog 7bfa8db1 step 1).
//!
//! WHY. One cycle ([`FactoryPodObserver::observe_launch`]) judges one pod
//! once. An attestation is usable only for `max_age`, and a stop is worth
//! filing only while it is news, so the cycle has to be repeated, and each
//! one has to know what the last one filed. This is that repetition, and the
//! memory between cycles ([`LastFiling`]).
//!
//! ONE ROOT A LOOP. The process that runs it starts one for each launch it
//! observes, so a pod that is slow to read delays no other root, and the
//! memory of one root cannot be handed to another.
//!
//! WHAT IT IS GIVEN. The age an attestation may reach comes in through
//! [`FactoryPodObserver::new`] and the period through `every`; this module
//! declares no number. A period is refused unless it is shorter than the
//! heartbeat. An unchanged state is filed again by the first cycle at or
//! after its heartbeat, so at most one period late while cycles are quicker
//! than their period, and any shorter one keeps the newest filing inside
//! `max_age`.
//!
//! WHAT A FAILURE DOES. Nothing a cycle comes to ends the loop, and none of
//! them is turned into a stop: an outage, a missing or malformed launch, an
//! absent pod and a refused filing each end their own cycle, by name, and
//! the next one reads again. Every outcome goes to `report`, the unchanged
//! ones too, because a loop that only spoke on change could not be told from
//! one that had died. What is written down, and how often, is the caller's.
//!
//! WHAT IT DOES NOT DO. It starts no process, does not choose which launches
//! to watch, and never decides that a root is finished: evidence of a stop
//! ages out like any other, so a stopped root is watched until its caller
//! ends the loop. That caller is the program (`super::program`, 2026-12-16).
//! Its memory is the process's, so a restarted loop can try to file Running
//! over a stop an earlier one attested. The intake refuses that filing by
//! its own name (design 3c174524 D4, `super::super::super::may_follow`), and
//! this loop then holds the root stopped, and watches on for a fresh reading
//! of the stop.

use std::future::Future;

use tokio::time::MissedTickBehavior;

use super::*;

impl<P: FactoryPods, D: AttestationDoor> FactoryPodObserver<P, D> {
    /// Observe `invocation` at once and then each `every`, until `until`
    /// resolves. `until` is heard between cycles only: a filing under way
    /// gets its answer first, within the door's own deadline.
    ///
    /// `clock` is read before each cycle's first read, and must be the wall
    /// clock the intake judges freshness by.
    pub async fn watch(
        &self,
        launches: &impl RecordedFactoryLaunches,
        invocation: Uuid,
        every: std::time::Duration,
        clock: impl Fn() -> DateTime<Utc>,
        mut report: impl FnMut(&CycleOutcome),
        until: impl Future<Output = ()>,
    ) -> Result<(), OwnershipError> {
        let period = Duration::from_std(every).map_err(|_| OwnershipError::Invalid)?;
        if period <= Duration::zero() || period >= heartbeat(self.max_age) {
            return Err(OwnershipError::Invalid);
        }
        let mut cycles = tokio::time::interval(every);
        // A slow cycle delays the ones after it. Those it ran over are not
        // made up in a burst: each would read the pod for nothing.
        cycles.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut last = LastFiling::Unmade;
        tokio::pin!(until);
        loop {
            tokio::select! {
                biased;
                () = &mut until => return Ok(()),
                _ = cycles.tick() => {}
            }
            let outcome = self
                .observe_launch(launches, invocation, &last, clock(), Uuid::new_v4())
                .await;
            report(&outcome);
            last = last.after(&outcome);
        }
    }
}
