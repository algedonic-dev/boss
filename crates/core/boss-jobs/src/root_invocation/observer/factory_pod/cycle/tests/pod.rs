//! What the observer's pod runs around its program (backlog 7bfa8db1,
//! next_action step 3; review b415f319 F1), on tokio's paused clock: it
//! builds only on a credential, builds again when the credential changes,
//! stops when told, and dates the last whole list.

use std::cell::RefCell;
use std::time::Duration as StdDuration;

use tokio::sync::watch;
use tokio::time::sleep;

use super::super::pod::{
    CredentialSlot, ListNote, Listing, MountedSlot, PRESENTED_SLOT, Pulse, Served, Unserved, beat,
    keep_beat, presented_file, serve,
};
use super::super::program::{ProgramUnbuilt, Report};
use super::*;
use crate::root_invocation::observer::factory_pod::launch::FACTORY_LOOP_ADAPTER;

const EVERY: StdDuration = StdDuration::from_secs(10);

/// A slot whose answer the test sets.
struct Slot(Mutex<Result<Option<String>, String>>);

impl Slot {
    fn holding(value: Option<&str>) -> Self {
        Self(Mutex::new(Ok(value.map(str::to_string))))
    }

    fn set(&self, answer: Result<Option<&str>, &str>) {
        *self.0.lock().unwrap() = answer
            .map(|v| v.map(str::to_string))
            .map_err(str::to_string);
    }
}

#[async_trait]
impl CredentialSlot for Slot {
    async fn read(&self) -> Result<Option<String>, String> {
        self.0.lock().unwrap().clone()
    }
}

/// What one run of [`serve`] did: what it said, the value of each program
/// it built, and what it returned.
struct Run {
    said: Vec<Served>,
    built: Vec<String>,
    ended: Result<(), Unserved>,
}

/// Serve `slot` with a program that records its value and runs until told
/// to stop, while `drive` acts on the slot and the stop.
async fn run_with(slot: &Slot, drive: impl AsyncFnOnce(&Slot, &watch::Sender<bool>)) -> Run {
    let (tell, stop) = watch::channel(false);
    let said = RefCell::new(Vec::new());
    let built = RefCell::new(Vec::new());
    let served = serve(
        slot,
        EVERY,
        stop,
        |presented, until| {
            built.borrow_mut().push(presented);
            async move {
                until.await;
                Ok(())
            }
        },
        |s| said.borrow_mut().push(s),
    );
    let (ended, ()) = tokio::join!(served, drive(slot, &tell));
    Run {
        said: said.into_inner(),
        built: built.into_inner(),
        ended,
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_is_built_until_the_slot_holds_a_value() {
    let slot = Slot::holding(None);
    let run = run_with(&slot, async |slot, tell| {
        sleep(EVERY * 5).await;
        slot.set(Ok(Some("minted")));
        sleep(EVERY * 2).await;
        tell.send(true).unwrap();
    })
    .await;
    assert_eq!(run.ended, Ok(()));
    assert_eq!(run.built, ["minted"]);
    // Waiting is said every period, so a stuck process is one that stops
    // saying it (review 33812434 A2).
    let (started, waited) = run.said.split_last().unwrap();
    assert_eq!(*started, Served::Started);
    assert!(waited.len() >= 5, "{waited:?}");
    assert!(waited.iter().all(|s| *s == Served::Waiting), "{waited:?}");
}

#[tokio::test(start_paused = true)]
async fn a_changed_credential_stops_the_program_and_builds_it_again() {
    let slot = Slot::holding(Some("one"));
    let run = run_with(&slot, async |slot, tell| {
        sleep(EVERY * 3).await;
        slot.set(Ok(Some("two")));
        sleep(EVERY * 3).await;
        tell.send(true).unwrap();
    })
    .await;
    assert_eq!(run.ended, Ok(()));
    assert_eq!(run.built, ["one", "two"]);
    assert_eq!(
        run.said,
        [Served::Started, Served::Rotated, Served::Started]
    );
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_credential_never_rebuilds_the_program() {
    let slot = Slot::holding(Some("one"));
    let run = run_with(&slot, async |slot, tell| {
        sleep(EVERY * 30).await;
        // The same value written again is no change.
        slot.set(Ok(Some("one")));
        sleep(EVERY * 3).await;
        tell.send(true).unwrap();
    })
    .await;
    assert_eq!(run.ended, Ok(()));
    assert_eq!(run.built, ["one"]);
    assert_eq!(run.said, [Served::Started]);
}

#[tokio::test(start_paused = true)]
async fn an_emptied_slot_stops_the_program_and_waits() {
    let slot = Slot::holding(Some("one"));
    let run = run_with(&slot, async |slot, tell| {
        sleep(EVERY * 2).await;
        slot.set(Ok(None));
        sleep(EVERY * 4).await;
        tell.send(true).unwrap();
    })
    .await;
    assert_eq!(run.ended, Ok(()));
    assert_eq!(run.built, ["one"]);
    assert_eq!(
        run.said[..3],
        [Served::Started, Served::Rotated, Served::Waiting]
    );
    assert!(run.said[3..].iter().all(|s| *s == Served::Waiting));
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_slot_is_not_an_empty_one() {
    // Before anything is built: nothing is, and serve ends.
    let slot = Slot::holding(None);
    slot.set(Err(
        "/etc/boss/observer-credential/factory-loop.current: denied",
    ));
    let run = run_with(&slot, async |_, _| {}).await;
    assert_eq!(
        run.ended,
        Err(Unserved::Unreadable(
            "/etc/boss/observer-credential/factory-loop.current: denied".into()
        ))
    );
    assert!(run.built.is_empty());
    assert!(run.said.is_empty());

    // While a program runs: it is stopped, and serve ends.
    let slot = Slot::holding(Some("one"));
    let run = run_with(&slot, async |slot, _| {
        sleep(EVERY * 2).await;
        slot.set(Err("unreadable"));
    })
    .await;
    assert_eq!(run.ended, Err(Unserved::Unreadable("unreadable".into())));
    assert_eq!(run.built, ["one"]);
    assert_eq!(run.said, [Served::Started]);
}

#[tokio::test(start_paused = true)]
async fn told_to_stop_while_waiting_it_returns() {
    let slot = Slot::holding(None);
    let run = run_with(&slot, async |_, tell| {
        sleep(EVERY / 2).await;
        tell.send(true).unwrap();
    })
    .await;
    assert_eq!(run.ended, Ok(()));
    assert!(run.built.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_program_that_fails_ends_serve_with_its_error() {
    let slot = Slot::holding(Some("one"));
    let (_tell, stop) = watch::channel(false);
    let mut calls = 0;
    let ended = serve(
        &slot,
        EVERY,
        stop,
        |_, _| {
            calls += 1;
            async { Err(Unserved::Unbuilt(ProgramUnbuilt::Period)) }
        },
        |_| {},
    )
    .await;
    assert_eq!(ended, Err(Unserved::Unbuilt(ProgramUnbuilt::Period)));
    assert_eq!(calls, 1, "a failed program is not built again in a loop");
}

#[tokio::test(start_paused = true)]
async fn a_program_that_ends_untold_is_an_error_not_a_rebuild() {
    let slot = Slot::holding(Some("one"));
    let (_tell, stop) = watch::channel(false);
    let mut calls = 0;
    let ended = serve(
        &slot,
        EVERY,
        stop,
        |_, _| {
            calls += 1;
            async { Ok(()) }
        },
        |_| {},
    )
    .await;
    assert_eq!(ended, Err(Unserved::Untold));
    assert_eq!(calls, 1);
}

#[tokio::test]
async fn the_mounted_slot_reads_its_adapters_current_value() {
    assert_eq!(PRESENTED_SLOT, "current");
    assert_eq!(presented_file(FACTORY_LOOP_ADAPTER), "factory-loop.current");
    let dir = boss_testing::scratch_dir("factory-observer-pod-slot");
    let slot = MountedSlot::new(&dir, FACTORY_LOOP_ADAPTER);
    // No file: no value, and not an error.
    assert_eq!(slot.read().await, Ok(None));
    boss_testing::write_file(&dir.join("factory-loop.current"), "  minted-value\n");
    // Another adapter's and another slot's values are not this one's.
    boss_testing::write_file(&dir.join("factory-loop.next"), "next-value");
    boss_testing::write_file(&dir.join("app-conversation.current"), "theirs");
    assert_eq!(slot.read().await, Ok(Some("minted-value".into())));
    boss_testing::write_file(&dir.join("factory-loop.current"), " \n");
    assert_eq!(slot.read().await, Ok(None), "blank is none");
    // A directory where the file should be cannot be read, and the error
    // names the path.
    std::fs::remove_file(dir.join("factory-loop.current")).unwrap();
    std::fs::create_dir(dir.join("factory-loop.current")).unwrap();
    let refused = slot.read().await.unwrap_err();
    assert!(refused.contains("factory-loop.current"), "{refused}");
}

fn refusal() -> LaunchRefusal {
    LaunchRefusal::Unread("GET unfinished launches: the jobs API did not answer".into())
}

#[test]
fn a_like_report_is_said_once_for_each_heartbeat() {
    let gap = heartbeat(max_age()).num_seconds();
    let mut pulse = Pulse::new(max_age());
    assert!(pulse.due(at(0)), "the first is said");
    assert!(!pulse.due(at(10)));
    assert!(!pulse.due(at(gap - 1)));
    assert!(pulse.due(at(gap)), "and again after a heartbeat");
    assert!(!pulse.due(at(gap + 10)));
    pulse.restart();
    assert!(pulse.due(at(gap + 20)), "news again after something else");
}

#[tokio::test]
async fn every_beat_dates_the_file_and_a_failed_one_is_told() {
    let dir = boss_testing::scratch_dir("factory-observer-keeps-beat");
    let file = dir.join("beat");
    beat(&file).await.unwrap();
    let old = std::time::SystemTime::now() - StdDuration::from_secs(400);
    let age_it = || {
        std::fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|f| f.set_modified(old))
            .unwrap()
    };
    let dated = || std::fs::metadata(&file).and_then(|m| m.modified()).unwrap();
    age_it();
    assert!(dated() < old + StdDuration::from_secs(1));

    let (beats, heard) = watch::channel(());
    let failures = RefCell::new(0);
    tokio::join!(
        keep_beat(&file, heard, |_| *failures.borrow_mut() += 1),
        async {
            beats.send_replace(());
            for _ in 0..200 {
                if dated() > old + StdDuration::from_secs(300) {
                    break;
                }
                sleep(StdDuration::from_millis(10)).await;
            }
            assert!(dated() > old + StdDuration::from_secs(300), "no new date");
            drop(beats);
        }
    );
    assert_eq!(*failures.borrow(), 0);

    let (beats, heard) = watch::channel(());
    beats.send_replace(());
    drop(beats);
    let failures = RefCell::new(0);
    let nowhere = dir.join("not-there/beat");
    keep_beat(&nowhere, heard, |_| *failures.borrow_mut() += 1).await;
    assert_eq!(*failures.borrow(), 1, "a beat that could not be written");
}

#[test]
fn a_failed_read_is_told_from_a_reading_that_proves_nothing() {
    use crate::root_invocation::observer::factory_pod::cycle::NoEvidence;
    let invocation = Uuid::from_u128(7);
    for unread in [
        NoEvidence::LaunchMissing(invocation),
        NoEvidence::LaunchUnreadable(refusal()),
        NoEvidence::OtherLaunch(invocation),
        NoEvidence::Unreadable("403".into()),
    ] {
        assert!(unread.is_unread(), "{unread}");
    }
    for read in [
        NoEvidence::Absent,
        NoEvidence::AnotherPod,
        NoEvidence::RanAfterStop,
    ] {
        assert!(!read.is_unread(), "{read}");
    }
}

#[test]
fn a_whole_list_resets_the_count_and_the_date() {
    let mut listing = Listing::new(max_age(), at(0));
    let why = refusal();
    assert_eq!(
        listing.note(&Report::Unlisted(&why), at(10)),
        Some(ListNote::Missing {
            failed: 1,
            since: at(0),
            overdue: false
        })
    );
    assert_eq!(
        listing.note(&Report::Unlisted(&why), at(20)),
        Some(ListNote::Missing {
            failed: 2,
            since: at(0),
            overdue: false
        })
    );
    assert_eq!(
        listing.note(&Report::Listed(3), at(30)),
        Some(ListNote::Whole { after_failed: 2 })
    );
    assert_eq!(
        listing.note(&Report::Unlisted(&why), at(40)),
        Some(ListNote::Missing {
            failed: 1,
            since: at(30),
            overdue: false
        })
    );
    assert_eq!(
        listing.note(&Report::Listed(0), at(50)),
        Some(ListNote::Whole { after_failed: 1 })
    );
    assert_eq!(
        listing.note(&Report::Listed(0), at(60)),
        Some(ListNote::Whole { after_failed: 0 })
    );
}

#[test]
fn a_gap_of_a_heartbeat_without_a_whole_list_is_overdue() {
    // review b415f319 F1: heartbeat(max_age), measured from the last whole
    // list, or from the start when there has been none.
    let gap = heartbeat(max_age()).num_seconds();
    let why = refusal();
    let mut listing = Listing::new(max_age(), at(0));
    let missing =
        |listing: &mut Listing, seconds| match listing.note(&Report::Unlisted(&why), at(seconds)) {
            Some(ListNote::Missing { overdue, .. }) => overdue,
            other => panic!("{other:?}"),
        };
    assert!(!missing(&mut listing, gap - 1));
    assert!(missing(&mut listing, gap));
    assert!(missing(&mut listing, gap + 600), "and stays overdue");
    listing.note(&Report::Listed(1), at(gap + 610));
    assert!(!missing(&mut listing, gap + 620), "a whole list ends it");
    assert!(missing(&mut listing, 2 * gap + 610));
}

#[test]
fn reports_about_roots_are_not_about_the_list() {
    let mut listing = Listing::new(max_age(), at(0));
    let invocation = Uuid::from_u128(7);
    assert_eq!(listing.note(&Report::Started(invocation), at(1)), None);
    assert_eq!(listing.note(&Report::Ended(invocation), at(2)), None);
    assert_eq!(
        listing.note(&Report::Round(invocation, &CycleOutcome::NotDue), at(3)),
        None
    );
}

/// A list still arriving is neither whole nor failed: it moves no date and
/// no count, and is overdue once the gap is.
#[test]
fn a_page_is_progress_and_not_a_whole_list() {
    let gap = heartbeat(max_age()).num_seconds();
    let why = refusal();
    let mut listing = Listing::new(max_age(), at(0));
    listing.note(&Report::Unlisted(&why), at(10));
    for (seconds, overdue) in [(20, false), (gap - 1, false), (gap, true)] {
        assert_eq!(
            listing.note(&Report::Paged, at(seconds)),
            Some(ListNote::Underway {
                since: at(0),
                overdue
            }),
            "{seconds}"
        );
    }
    assert_eq!(
        listing.note(&Report::Listed(1), at(gap + 1)),
        Some(ListNote::Whole { after_failed: 1 })
    );
}
