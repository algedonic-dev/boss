//! The loop, on tokio's paused clock: a day here takes no time.

use std::time::Duration as StdDuration;

use tokio::time::{Instant, sleep};

use super::*;

const EVERY: StdDuration = StdDuration::from_secs(10);

/// A launch store whose answer can change under the loop.
struct Store(Mutex<Result<Option<LaunchRecord>, LaunchRefusal>>);

impl Store {
    fn holding(answer: Result<Option<LaunchRecord>, LaunchRefusal>) -> Self {
        Self(Mutex::new(answer))
    }
}

#[async_trait]
impl RecordedFactoryLaunches for Store {
    async fn launch(&self, _: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal> {
        self.0.lock().unwrap().clone()
    }
}

/// Watch the one launched root for `lasting`, the intake judging by the same
/// clock, with `meanwhile` running beside it. Every outcome reported.
async fn watched(
    store: &Store,
    api: &ApiServer,
    intake: &Intake,
    lasting: StdDuration,
    meanwhile: impl Future<Output = ()>,
) -> Vec<CycleOutcome> {
    let began = Instant::now();
    let clock = || {
        let now = at(0) + Duration::from_std(began.elapsed()).unwrap();
        intake.clock(now);
        now
    };
    let mut outcomes = Vec::new();
    let observer = observer(api, intake);
    let watching = observer.watch(
        store,
        launched().binding.invocation,
        EVERY,
        clock,
        |outcome: &CycleOutcome| outcomes.push(outcome.clone()),
        sleep(lasting),
    );
    let (ended, ()) = tokio::join!(watching, meanwhile);
    assert_eq!(ended, Ok(()));
    outcomes
}

fn observed(intake: &Intake) -> Vec<(i64, Lifecycle)> {
    intake
        .facts()
        .iter()
        .map(|fact| {
            let seen = &fact.observation;
            ((seen.observed_at - at(0)).num_seconds(), seen.state)
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn the_loop_remembers_what_it_filed_and_sees_a_stop_on_its_next_cycle() {
    let store = Store::holding(Ok(Some(launch_record())));
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    let outcomes = watched(&store, &api, &intake, StdDuration::from_secs(365), async {
        sleep(StdDuration::from_secs(325)).await;
        api.now_answers(pod(&launched(), exited()));
    })
    .await;
    assert_eq!(
        observed(&intake),
        [
            (0, Lifecycle::Running),
            (300, Lifecycle::Running),
            (330, Lifecycle::Stopped)
        ]
    );
    // The first cycle does not wait a period, and each one is reported.
    assert_eq!(outcomes.len(), 37);
    let not_due = outcomes
        .iter()
        .filter(|outcome| **outcome == CycleOutcome::NotDue)
        .count();
    assert_eq!(not_due, 34);
}

#[tokio::test(start_paused = true)]
async fn the_loop_files_again_what_went_unanswered() {
    let store = Store::holding(Ok(Some(launch_record())));
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    intake.silent(true);
    let outcomes = watched(&store, &api, &intake, StdDuration::from_secs(605), async {}).await;
    assert_eq!(outcomes.len(), 61);
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, CycleOutcome::Unknown { .. }))
    );
    let running = Lifecycle::Running;
    assert_eq!(
        observed(&intake),
        [(0, running), (300, running), (600, running)]
    );
}

/// An outage passes and a malformed record does not, so the report tells
/// them apart on every cycle, and neither is filed as anything.
#[tokio::test(start_paused = true)]
async fn the_loop_names_a_malformed_launch_apart_from_an_outage_and_outlasts_both() {
    let store = Store::holding(Err(LaunchRefusal::Unavailable));
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    let outcomes = watched(&store, &api, &intake, StdDuration::from_secs(45), async {
        sleep(StdDuration::from_secs(15)).await;
        *store.0.lock().unwrap() = Err(LaunchRefusal::Malformed);
        sleep(StdDuration::from_secs(20)).await;
        *store.0.lock().unwrap() = Ok(Some(launch_record()));
    })
    .await;
    let unread = |why| CycleOutcome::NoEvidence(NoEvidence::LaunchUnreadable(why));
    assert_eq!(
        outcomes[..4],
        [
            unread(LaunchRefusal::Unavailable),
            unread(LaunchRefusal::Unavailable),
            unread(LaunchRefusal::Malformed),
            unread(LaunchRefusal::Malformed),
        ]
    );
    assert_eq!(observed(&intake), [(40, Lifecycle::Running)]);
}

/// Told to end, the loop starts no further cycle, and one already filing
/// hears its answer first.
#[tokio::test(start_paused = true)]
async fn the_loop_ends_between_cycles_and_never_inside_a_filing() {
    struct Slow<'a>(&'a Intake);
    #[async_trait]
    impl AttestationDoor for Slow<'_> {
        async fn file(&self, attested: &Attestation) -> Filing {
            sleep(StdDuration::from_secs(5)).await;
            self.0.file(attested).await
        }
    }
    let store = Store::holding(Ok(Some(launch_record())));
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    let observer = FactoryPodObserver::new(&api, Slow(&intake), max_age()).unwrap();
    let mut outcomes = Vec::new();
    observer
        .watch(
            &store,
            launched().binding.invocation,
            EVERY,
            || at(0),
            |outcome: &CycleOutcome| outcomes.push(outcome.clone()),
            sleep(StdDuration::from_secs(2)),
        )
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0], CycleOutcome::Filed(_)));
    assert_eq!(api.asked.lock().unwrap().len(), 1);
}

/// A loop slower than the heartbeat would let its own evidence lapse, and
/// one with no period would never rest. Neither reads anything.
#[tokio::test(start_paused = true)]
async fn a_period_that_cannot_keep_evidence_usable_is_refused() {
    let store = Store::holding(Ok(Some(launch_record())));
    let api = ApiServer::answering(Ok(Some(pod(&launched(), running()))));
    let intake = Intake::default();
    let half = heartbeat(max_age()).to_std().unwrap();
    for every in [StdDuration::ZERO, half, StdDuration::MAX] {
        let ended = observer(&api, &intake)
            .watch(
                &store,
                launched().binding.invocation,
                every,
                || at(0),
                |_: &CycleOutcome| {},
                sleep(StdDuration::from_secs(1)),
            )
            .await;
        assert_eq!(ended, Err(OwnershipError::Invalid), "{every:?}");
    }
    assert!(api.asked.lock().unwrap().is_empty());
}
