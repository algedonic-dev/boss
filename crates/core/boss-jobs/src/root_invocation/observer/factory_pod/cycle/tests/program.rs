//! The observer's program, on tokio's paused clock (design 3c174524 D1 to
//! D3): what it watches, when a watch ends, and what it outlasts.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::time::Duration as StdDuration;

use tokio::time::{Instant, sleep};

use super::super::program::{FactoryObserver, ProgramUnbuilt, Report, UnfinishedFactoryLaunches};
use super::*;
use crate::root_invocation::observer::{
    LIFECYCLE_MAX_AGE_SECONDS, OBSERVER_PERIOD_SECONDS, OBSERVER_REQUEST_DEADLINE_SECONDS,
};

fn secs(seconds: u64) -> StdDuration {
    StdDuration::from_secs(seconds)
}

fn id(invocation: u128) -> Uuid {
    Uuid::from_u128(invocation)
}

/// `launch_record()` under its own invocation and pod.
fn launch_of(invocation: u128) -> LaunchRecord {
    let mut record = launch_record();
    record.binding.invocation = id(invocation);
    record.pod_name = factory_pod_name(&record.binding);
    record.pod_uid = id(invocation + 1_000);
    record
}

/// The launch records: every launch is recorded, and `list` is what the
/// jobs API answers to which are unfinished, after `slow`.
struct Records {
    list: Mutex<Result<Vec<Uuid>, LaunchRefusal>>,
    slow: Mutex<StdDuration>,
    /// How many pages the list arrives in, each after `slow`.
    pages: usize,
}

impl Records {
    fn listing(invocations: &[u128]) -> Self {
        let records = Self {
            list: Mutex::new(Ok(vec![])),
            slow: Mutex::default(),
            pages: 1,
        };
        records.now_list(invocations);
        records
    }

    fn now_list(&self, invocations: &[u128]) {
        *self.list.lock().unwrap() = Ok(invocations.iter().copied().map(id).collect());
    }
}

#[async_trait]
impl RecordedFactoryLaunches for &Records {
    async fn launch(&self, invocation: Uuid) -> Result<Option<LaunchRecord>, LaunchRefusal> {
        Ok(Some(launch_of(invocation.as_u128())))
    }
}

#[async_trait]
impl UnfinishedFactoryLaunches for &Records {
    async fn unfinished(&self, paged: &(dyn Fn() + Sync)) -> Result<Vec<Uuid>, LaunchRefusal> {
        let slow = *self.slow.lock().unwrap();
        for _ in 1..self.pages {
            sleep(slow).await;
            paged();
        }
        sleep(slow).await;
        self.list.lock().unwrap().clone()
    }
}

/// The cluster's pods by name. A pod's answer is settled when it is asked
/// for and arrives after `slow`, so a slow one can be late news.
#[derive(Default)]
struct Cluster {
    pods: Mutex<HashMap<String, Value>>,
    slow: Mutex<HashMap<String, StdDuration>>,
}

impl Cluster {
    fn shows(&self, invocation: u128, state: Value) {
        let record = launch_of(invocation);
        let pod = pod(&record.expected(), state);
        self.pods.lock().unwrap().insert(record.pod_name, pod);
    }

    fn slow(&self, invocation: u128, by: StdDuration) {
        let name = launch_of(invocation).pod_name;
        self.slow.lock().unwrap().insert(name, by);
    }
}

#[async_trait]
impl FactoryPods for &Cluster {
    async fn read(&self, name: &str) -> Result<Option<Value>, String> {
        let answer = self.pods.lock().unwrap().get(name).cloned();
        let slow = self.slow.lock().unwrap().get(name).copied();
        sleep(slow.unwrap_or_default()).await;
        Ok(answer)
    }
}

/// The intake, judging each filing when it arrives and answering it after
/// `slow`, and the most filings it was ever asked at once.
struct Door<'a> {
    intake: &'a Intake,
    began: Instant,
    slow: StdDuration,
    open: AtomicUsize,
    most: AtomicUsize,
}

impl<'a> Door<'a> {
    fn to(intake: &'a Intake, slow: StdDuration) -> Self {
        Self {
            intake,
            began: Instant::now(),
            slow,
            open: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
        }
    }

    fn now(&self) -> DateTime<Utc> {
        at(0) + Duration::from_std(self.began.elapsed()).unwrap()
    }
}

#[async_trait]
impl AttestationDoor for &Door<'_> {
    async fn file(&self, attested: &Attestation) -> Filing {
        let open = self.open.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(open, Ordering::SeqCst);
        sleep(self.slow).await;
        self.intake.clock(self.now());
        let answer = self.intake.file(attested).await;
        self.open.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Told {
    Paged,
    Listed(usize),
    Unlisted(LaunchRefusal),
    Started(Uuid),
    Round(Uuid, Box<CycleOutcome>),
    Ended(Uuid),
}

/// Run the program for `lasting`: everything it told, and the second it
/// told it at.
async fn ran(
    records: &Records,
    cluster: &Cluster,
    door: &Door<'_>,
    lasting: StdDuration,
) -> Vec<(i64, Told)> {
    let told = RefCell::new(Vec::new());
    FactoryObserver::new(records, cluster, door)
        .unwrap()
        .run(
            || door.now(),
            |report: Report<'_>| {
                let owned = match report {
                    Report::Paged => Told::Paged,
                    Report::Listed(launches) => Told::Listed(launches),
                    Report::Unlisted(why) => Told::Unlisted(why.clone()),
                    Report::Started(invocation) => Told::Started(invocation),
                    Report::Round(invocation, outcome) => {
                        Told::Round(invocation, Box::new(outcome.clone()))
                    }
                    Report::Ended(invocation) => Told::Ended(invocation),
                };
                let second = (door.now() - at(0)).num_seconds();
                told.borrow_mut().push((second, owned));
            },
            sleep(lasting),
        )
        .await
        .unwrap();
    told.into_inner()
}

/// When `what` was told.
fn when(told: &[(i64, Told)], what: &Told) -> Vec<i64> {
    let of_it = told.iter().filter(|(_, said)| said == what);
    of_it.map(|(second, _)| *second).collect()
}

/// When a round of `invocation`'s watch was told.
fn rounds(told: &[(i64, Told)], invocation: u128) -> Vec<i64> {
    let of_it = told
        .iter()
        .filter(|(_, said)| matches!(said, Told::Round(of, _) if *of == id(invocation)));
    of_it.map(|(second, _)| *second).collect()
}

/// What the intake keeps of `invocation`: the second observed, and the state.
fn kept(intake: &Intake, invocation: u128) -> Vec<(i64, Lifecycle)> {
    let facts = intake.facts();
    facts
        .iter()
        .map(|fact| &fact.observation)
        .filter(|seen| seen.binding.invocation == id(invocation))
        .map(|seen| ((seen.observed_at - at(0)).num_seconds(), seen.state))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn every_unfinished_launch_gets_one_watch_and_a_new_one_when_it_is_listed() {
    let records = Records::listing(&[2, 3]);
    let cluster = Cluster::default();
    for launch in [2, 3, 4] {
        cluster.shows(launch, running());
    }
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let (told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(35)), async {
        sleep(secs(12)).await;
        records.now_list(&[2, 3, 4]);
    });
    assert_eq!(when(&told, &Told::Listed(2)), [0, 10]);
    assert_eq!(when(&told, &Told::Listed(3)), [20, 30]);
    for (launch, from) in [(2, 0), (3, 0), (4, 20)] {
        assert_eq!(when(&told, &Told::Started(id(launch))), [from], "{launch}");
        assert_eq!(kept(&intake, launch), [(from, Lifecycle::Running)]);
        // Each is ended by the program's own stop, and by nothing before it.
        assert_eq!(when(&told, &Told::Ended(id(launch))), [35], "{launch}");
    }
}

/// D1 and D2: a list that failed, was refused or broke off says nothing of
/// any launch. The watch goes on and sees the stop; only a whole list that
/// no longer names the launch ends it.
#[tokio::test(start_paused = true)]
async fn only_a_whole_list_without_the_launch_ends_its_watch() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let broke_off = LaunchRefusal::Unread("the second page did not arrive".into());
    let (told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(75)), async {
        sleep(secs(5)).await;
        *records.list.lock().unwrap() = Err(broke_off.clone());
        sleep(secs(7)).await;
        cluster.shows(2, exited());
        sleep(secs(33)).await;
        records.now_list(&[]);
    });
    assert_eq!(when(&told, &Told::Unlisted(broke_off)), [10, 20, 30, 40]);
    assert_eq!(
        kept(&intake, 2),
        [(0, Lifecycle::Running), (20, Lifecycle::Stopped)]
    );
    assert_eq!(when(&told, &Told::Started(id(2))), [0]);
    assert_eq!(when(&told, &Told::Ended(id(2))), [50]);
    let last = rounds(&told, 2).pop();
    assert!(
        last.is_some_and(|last| (40..=50).contains(&last)),
        "{last:?}"
    );
}

/// D2: a kept stop ages out, and the owner's release needs a fresh one, so
/// filing the stop does not end the watch while the launch is listed.
#[tokio::test(start_paused = true)]
async fn a_stopped_root_is_watched_and_filed_afresh_while_it_is_listed() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, exited());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let told = ran(&records, &cluster, &door, secs(305)).await;
    let stopped = Lifecycle::Stopped;
    assert_eq!(kept(&intake, 2), [(0, stopped), (300, stopped)]);
    assert_eq!(rounds(&told, 2).len(), 31);
}

#[tokio::test(start_paused = true)]
async fn a_program_restarted_between_the_stop_and_its_next_round_files_the_stop() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    ran(&records, &cluster, &door, secs(15)).await;
    cluster.shows(2, exited());
    sleep(secs(15)).await;
    ran(&records, &cluster, &door, secs(5)).await;
    assert_eq!(
        kept(&intake, 2),
        [(0, Lifecycle::Running), (30, Lifecycle::Stopped)]
    );
}

/// D4, two observers during a rollout: the second read the pod running, and
/// its answer was slow. The first saw the stop and filed it meanwhile.
#[tokio::test(start_paused = true)]
async fn a_late_running_from_a_second_observer_never_undoes_the_stop() {
    let records = Records::listing(&[2]);
    let (cluster, slow) = (Cluster::default(), Cluster::default());
    cluster.shows(2, running());
    slow.shows(2, running());
    slow.slow(2, secs(25));
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let second = async {
        sleep(secs(100)).await;
        ran(&records, &slow, &door, secs(60)).await
    };
    let stop = async {
        sleep(secs(101)).await;
        cluster.shows(2, exited());
        slow.shows(2, exited());
    };
    let (_, told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(200)), second, stop);
    let first = told.iter().find_map(|(second, said)| match said {
        Told::Round(_, outcome) => Some((*second, &**outcome)),
        _ => None,
    });
    assert!(
        matches!(first, Some((125, CycleOutcome::AlreadyStopped { .. }))),
        "{first:?}"
    );
    assert_eq!(
        kept(&intake, 2),
        [
            (0, Lifecycle::Running),
            (110, Lifecycle::Stopped),
            (125, Lifecycle::Stopped)
        ]
    );
}

/// A pod that was never created, and one that is gone, are never a stop:
/// the launch stays watched until the record is settled some other way.
#[tokio::test(start_paused = true)]
async fn a_launch_whose_pod_was_never_created_stays_watched_and_unproved() {
    let records = Records::listing(&[2]);
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let told = ran(&records, &Cluster::default(), &door, secs(605)).await;
    let absent = CycleOutcome::NoEvidence(NoEvidence::Absent);
    let absent = Told::Round(id(2), Box::new(absent));
    assert_eq!(when(&told, &absent).len(), 61);
    assert_eq!(when(&told, &Told::Ended(id(2))), [605]);
    assert!(intake.facts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn neither_a_slow_pod_nor_a_slow_list_delays_another_root() {
    let records = Records::listing(&[2, 3]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    cluster.shows(3, running());
    cluster.slow(3, secs(90));
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let (told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(65)), async {
        sleep(secs(5)).await;
        *records.slow.lock().unwrap() = secs(1_000);
        sleep(secs(17)).await;
        cluster.shows(2, exited());
    });
    assert_eq!(when(&told, &Told::Listed(2)), [0]);
    assert_eq!(rounds(&told, 2), [0, 10, 20, 30, 40, 50, 60]);
    assert_eq!(
        kept(&intake, 2),
        [(0, Lifecycle::Running), (30, Lifecycle::Stopped)]
    );
}

/// A launch that left the list and came back while its watch was still
/// hearing an answer is watched again only once that watch is gone.
#[tokio::test(start_paused = true)]
async fn a_launch_is_never_watched_twice_at_once() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(25));
    let (told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(35)), async {
        sleep(secs(5)).await;
        records.now_list(&[]);
        sleep(secs(7)).await;
        records.now_list(&[2]);
    });
    assert_eq!(when(&told, &Told::Started(id(2))), [0, 30]);
    assert_eq!(when(&told, &Told::Ended(id(2))), [25, 55]);
    assert_eq!(door.most.load(Ordering::SeqCst), 1);
}

/// Told to stop, it hears the answer to a filing already made, and starts
/// nothing more.
#[tokio::test(start_paused = true)]
async fn a_stopped_program_hears_the_filing_under_way() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(25));
    let told = ran(&records, &cluster, &door, secs(2)).await;
    assert_eq!(rounds(&told, 2), [25]);
    assert_eq!(when(&told, &Told::Ended(id(2))), [25]);
    assert_eq!(kept(&intake, 2), [(0, Lifecycle::Running)]);
}

/// D3: the period stays under half the declared age, which is what lets an
/// unchanged state be filed again before it lapses.
#[test]
fn the_declared_period_is_under_half_the_declared_age() {
    let half = u64::from(LIFECYCLE_MAX_AGE_SECONDS) / 2;
    assert!((1..half).contains(&OBSERVER_PERIOD_SECONDS));
    assert!((1..half).contains(&OBSERVER_REQUEST_DEADLINE_SECONDS));
}

#[test]
fn the_program_is_not_built_without_a_credential_or_over_plain_http() {
    let built = |credential: &str| {
        FactoryObserver::in_pod(
            "http://127.0.0.1:1",
            credential,
            "http://127.0.0.1:2",
            "boss-dev",
        )
        .map(|_| ())
        .unwrap_err()
    };
    assert!(matches!(built(""), ProgramUnbuilt::JobsApi(_)));
    let plain = built("fixture-credential-value");
    assert!(matches!(plain, ProgramUnbuilt::Cluster(_)), "{plain}");
    assert!(!plain.to_string().contains("fixture-credential"), "{plain}");
}

/// The review of car ef74fcf6, F1: sixty pages, each just inside its own
/// deadline, take four times the two minutes the pod's liveness probe
/// allows. Every page is told as it arrives, so the pod is not restarted
/// into the same list, and the list is still read whole once.
#[tokio::test(start_paused = true)]
async fn a_list_longer_than_the_probes_patience_is_told_page_by_page() {
    let page = i64::try_from(OBSERVER_REQUEST_DEADLINE_SECONDS).unwrap() - 1;
    let mut records = Records::listing(&[2]);
    records.pages = 60;
    *records.slow.lock().unwrap() = secs(page.unsigned_abs());
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let whole = 60 * page;
    assert!(whole > 120, "{whole}");
    let told = ran(&records, &cluster, &door, secs(whole.unsigned_abs() + 5)).await;
    let pages: Vec<i64> = (1..60).map(|nth| nth * page).collect();
    assert_eq!(when(&told, &Told::Paged)[..59], pages);
    assert_eq!(when(&told, &Told::Listed(1)), [whole]);
    assert_eq!(when(&told, &Told::Started(id(2))), [whole]);
}

/// The other half of it: a page that never arrives tells nothing at all, so
/// the beat grows old and the probe sees a stuck process. What was already
/// watched goes on being watched meanwhile, and no launch is let go.
#[tokio::test(start_paused = true)]
async fn a_list_that_stops_arriving_tells_nothing() {
    let records = Records::listing(&[2]);
    let cluster = Cluster::default();
    cluster.shows(2, running());
    let intake = Intake::default();
    let door = Door::to(&intake, secs(0));
    let (told, ()) = tokio::join!(ran(&records, &cluster, &door, secs(300)), async {
        sleep(secs(5)).await;
        *records.slow.lock().unwrap() = secs(100_000);
    });
    let of_a_list = told
        .iter()
        .filter(|(_, said)| matches!(said, Told::Paged | Told::Listed(_) | Told::Unlisted(_)));
    assert_eq!(of_a_list.map(|(at, _)| *at).collect::<Vec<_>>(), [0]);
    assert!(rounds(&told, 2).iter().any(|at| *at > 250));
    assert_eq!(when(&told, &Told::Ended(id(2))), [300]);
}
