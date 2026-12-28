//! URGENT FIRST, JUDGED WHERE THE PULL OFFERS WORK (design 9115467d,
//! backlog 68d70af5).
//!
//! `boss dispatch` refuses a STANDARD step while its caller holds ready
//! urgent work it could start instead (backlog 90bff1f3, the CLI's
//! `urgent_first` door). A station pull judged that door only AFTER its
//! native claim, so every refusal wrote a claim and a release, and the
//! next pull was offered the same standard head again: measured all
//! night on 2026-12-10/11 on 68d70af5, 6e6ab9ac and 096a4354, one alarm
//! triage per pull. The door could not move ahead of the claim from what
//! the pull holds (run 830048f0), and David chose option 4 on 9115467d
//! Q1: the station selector judges by the same urgent-first predicate,
//! so a seat holding startable urgent work is never offered standard
//! work. The native pull also counts eligible unnamed work at its served
//! stations (backlog efe5454e).
//!
//! This module is that predicate's first shared half, PURE: the rank a
//! dispatch is judged at ([`rank`]), whether a rank guards first dispatch
//! ([`guarded`]), which urgent steps only the door can judge
//! ([`defers_to_the_door`]), and which urgent builds a builder feed stops
//! ([`stopped_by_the_feed`], backlog 2aa092a6: read by the named dispatch
//! door). The native selector uses [`crate::station_feed::confirmed_pull_stop`]
//! for a confirmed stop. The CLI's door reads its rank and guard through
//! the first two, so the door that refuses and the pull that
//! offers cannot rank one packet two ways (CLAUDE.md 9a). The selector's
//! use of them is `station_claim::urgent_work_held`; the door stays as
//! the backstop for every fact the selector cannot read (the exits' row,
//! a decided review, the held-pile bound, a landed car).
//!
//! And it is the WIRE ANSWER of a pull left nothing by that judgement
//! ([`WithheldPull`]): `claim-next` writes it and `boss dispatch --next`
//! reads it through the one definition here.

use boss_core::job::{JobId, Priority, StepId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::station_feed::FeedReading;

/// Read-only named-dispatch guard. The response is whole or refuses the
/// read, so truncation cannot conceal a startable urgent step. The router
/// spells this path as a literal, for the pin that reads its source.
pub const STATION_CANDIDATES_PATH: &str = "/api/stations/urgent-work";
pub const STATION_CANDIDATES_LIMIT: usize = 64;

/// PURE: the rank a dispatch of a packet is judged at (review e22dd1c6
/// F1). A packet's own priority — except a car, which is the better of
/// its own and its item's: every car is filed `standard`, so the review
/// a trust-boundary hold on an URGENT item waits for would read as
/// standard work. `item` is `None` for a packet that is not a car, or a
/// car whose item the reader does not hold; the caller decides what an
/// unread item means.
pub fn rank(own: Priority, item: Option<Priority>) -> Priority {
    match item {
        Some(item) if item.number() > own.number() => item,
        _ => own,
    }
}

/// Whether `priority` sits in a band that guards first dispatch — the
/// bands urgent-first drains before any other. An unreadable band is an
/// error, never a guess: a reader that treated it as unguarded would
/// select standard work on a rank it could not read.
pub fn guarded(priority: Priority) -> Result<bool, String> {
    boss_core::priority::band_of(priority)
        .map(|band| band.first_dispatch_guard)
        .map_err(|error| format!("priority {priority}: {error}"))
}

/// PURE: whether a ready urgent step carries a mark only the door can
/// judge, so the selector neither counts it nor passes it over. The
/// door's exits (backlog 3eb1d84d) yield past a `human_only` step, a step
/// waiting on a person, and a build a red gate returned — but only when
/// the live dispatcher rule row opens that exit, and the selector reads
/// no rule row. Counted here, such a step would hold every standard step
/// back from a seat the door would admit, and pull after pull the seat
/// would take nothing at all; so the selector leaves it to the door,
/// which judges it after the claim exactly as it did before this module.
pub fn defers_to_the_door(metadata: &Value) -> bool {
    let marked = |key: &str| {
        metadata
            .get(key)
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(""))
    };
    crate::human_only::declared(metadata)
        || marked(crate::block::WAITING_ON)
        || marked(crate::station_queue::RETURNED_FOR_RED)
}

/// What the claim door would answer an urgent build at the builder feeds,
/// as [`stopped_by_the_feed`] reads it off the served feeds (backlog
/// 2aa092a6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtTheFeed {
    /// The claim would be admitted, on room or the free urgent pass, or
    /// the run feeds nothing: the step counts.
    Starts,
    /// The claim would be refused, said: urgent-first does not count it.
    Stopped(String),
    /// What the claim would answer turns on a part the server did not
    /// serve, said (review 0895a394 F3): the step counts as it did before
    /// 2aa092a6, and the refusal names the part, since an unread
    /// condition never yields.
    Unjudged(String),
}

/// PURE (backlog 2aa092a6): whether the ready urgent build or repair can
/// start at the builder feeds. [`AtTheFeed::Stopped`]
/// says why it cannot, so urgent-first does not count it; every run that
/// feeds nothing [`AtTheFeed::Starts`].
///
/// The door counts urgent work the caller could START instead. A builder's
/// run enters a feed-limited station's line, and the claim door judges
/// its building claim against each feed ([`crate::station_feed`]): it
/// refuses on an unread feed, and on a full one unless it is a new
/// urgent build and the one urgent pass is free (09bf454d Q3). A
/// missing count in a served reading still cannot rule out urgency:
/// the claim may get a complete reading after this walk (review 334cca65 F5).
/// Measured
/// 2026-12-14 22:23Z: the reviewer seat was refused two standard reviews
/// over urgent build a053a052 on its actor, which no seat could start
/// while the gates were full — and a review feeds no gate. So this asks
/// [`crate::station_feed::judge_feed_claim`] of each feed as
/// `GET /api/stations/load` serves it: a build the claim
/// would admit is never passed over, and below the limit nothing changes.
///
/// Only a feed some station feeds is judged: a limit nothing feeds is
/// shown, not enforced (backlog 98a38ff6). Every such feed is judged, not
/// only the ones the run's claim station feeds, because the served feed
/// does not say where a run not yet filed will stand; as of 2026-12-15 the
/// gates' is the one fed limit. One feed that stops the claim stops it,
/// as the claim door refuses at the first; otherwise one unjudged feed
/// leaves it unjudged.
pub fn stopped_by_the_feed<'a>(
    profile: &str,
    repair: bool,
    feeds: impl IntoIterator<Item = (&'a str, &'a FeedReading)>,
) -> AtTheFeed {
    if profile != crate::station_feed::FEEDING_PROFILE {
        return AtTheFeed::Starts;
    }
    let mut unjudged = None;
    for (name, feed) in feeds
        .into_iter()
        .filter(|(_, feed)| !feed.fed_by.is_empty())
    {
        match at_one_feed(name, feed, repair) {
            AtTheFeed::Starts => {}
            AtTheFeed::Stopped(why) => return AtTheFeed::Stopped(why),
            AtTheFeed::Unjudged(why) => {
                unjudged.get_or_insert(why);
            }
        }
    }
    unjudged.map_or(AtTheFeed::Starts, AtTheFeed::Unjudged)
}

/// PURE: [`stopped_by_the_feed`] at one fed feed.
fn at_one_feed(name: &str, feed: &FeedReading, repair: bool) -> AtTheFeed {
    use crate::station_feed::{ClaimFeedVerdict, FeedingClaim, judge_feed_claim};
    // The claim door counts the builder runs and the depth
    // ([`crate::station_feed::admit_claim`]), and never reads the held
    // cars, which are named beside the count. So the count judged is the
    // two parts served, not the served `count`, which a failed held-cars
    // read also leaves unread (review 0895a394 F2): only an unread run or
    // depth is a feed the claim cannot judge.
    let count = match (&feed.runs, feed.depth) {
        (Some(runs), Some(depth)) => Some(runs.len() + depth),
        _ => None,
    };
    let pass = feed
        .urgent_pass
        .as_ref()
        .map(|pass| pass.held_by.as_deref());
    let claim = if repair {
        FeedingClaim::Repair
    } else {
        FeedingClaim::UrgentBuild {
            pass_outstanding: pass.map(|held| held.is_some()),
        }
    };
    let Some(count) = count else {
        return AtTheFeed::Unjudged(format!(
            "the builder feed `{name}` is unread ({}), so whether the claim door would start \
             this work is not known",
            match feed.unread.is_empty() {
                true => "the server served no count".to_string(),
                false => feed.unread.join("; "),
            }
        ));
    };
    if matches!(
        judge_feed_claim(Some(count), feed.limit, claim),
        ClaimFeedVerdict::Room | ClaimFeedVerdict::UrgentPass
    ) {
        return AtTheFeed::Starts;
    }
    let full = format!(
        "the builder feed `{name}` is full, {count} of {}",
        feed.limit
    );
    if repair {
        return AtTheFeed::Stopped(format!(
            "{full}, and a repair cannot spend the urgent new-build pass"
        ));
    }
    match pass {
        Some(Some(run)) => AtTheFeed::Stopped(format!(
            "{full}, and run {} holds its one urgent pass — the claim door starts no build on it",
            run.get(..8).unwrap_or(run)
        )),
        // A server older than `urgent_pass` (review 0895a394 F3): its own
        // claim door reads its runs and admits the build while the pass is
        // free, so this is not known to stop it.
        None if feed.limit > 0 => AtTheFeed::Unjudged(format!(
            "{full}, and whether its one urgent pass is free was not served, so whether the \
             claim door would pass this build is not known"
        )),
        // A free pass reaches here only under a limit of zero or below,
        // which passes nothing (838bb6ee); an unserved pass cannot change
        // that answer.
        _ => AtTheFeed::Stopped(format!(
            "{full}, and a limit of {} passes no urgent build — the claim door starts no build \
             on it",
            feed.limit
        )),
    }
}

/// What urgent-first took out of one selection: how many candidates below
/// the urgent band, and the ready urgent step the puller holds that did
/// it — the first the population read reaches, never a list, so neither
/// the answer nor the receipt that carries it grows with the queue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Withheld {
    pub withheld: usize,
    pub job_id: JobId,
    pub step_id: StepId,
    /// What `boss dispatch --step` takes: the step's slug, or its id.
    pub step: String,
}

/// The `refused` value a [`WithheldPull`] answer carries on the wire.
pub const REFUSED: &str = "urgent-first";

/// A station whose every candidate was withheld for urgent work. NOT AN
/// EMPTY STATION (review 4467fdcf F1, backlog 68d70af5): answered 204, a
/// pull naming one station read an empty queue, and nothing on any record
/// named the urgent step that held its work back. An unnamed pull takes
/// this as ask-the-next-station; a named one reports it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WithheldPull {
    pub station: String,
    #[serde(flatten)]
    pub work: Withheld,
}

impl std::fmt::Display for WithheldPull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Withheld {
            withheld,
            job_id,
            step,
            ..
        } = &self.work;
        write!(
            f,
            "URGENT FIRST — {} is not an empty station: {withheld} step(s) below the urgent band \
             are waiting behind the ready urgent step `{step}` on {job_id} (design 9115467d). \
             Nothing was claimed and no run was filed. Use boss dispatch --next to pull from \
             your stations. If the urgent step has no station that can offer it, ask for it directly:\n    \
             boss dispatch {job_id} --step {step}",
            self.station
        )
    }
}

impl std::error::Error for WithheldPull {}

impl WithheldPull {
    /// The answer to `request_id`. `detail` is the prose, so a reader that
    /// predates this shape and prints the body still names the work.
    pub fn answer(&self, request_id: uuid::Uuid) -> Value {
        serde_json::json!({
            "refused": REFUSED,
            "request_id": request_id,
            "station": self.station,
            "withheld": self.work.withheld,
            "job_id": self.work.job_id,
            "step_id": self.work.step_id,
            "step": self.work.step,
            "detail": self.to_string(),
        })
    }

    /// PURE: the answer `body` gives to this `request_id` at this
    /// `station`, or `None` when it is any other refusal.
    pub fn read(body: &str, request_id: uuid::Uuid, station: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(body).ok()?;
        (value["refused"] == REFUSED
            && value["request_id"] == request_id.to_string()
            && value["station"] == station)
            .then(|| serde_json::from_value(value).ok())
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One definition writes the answer and reads it, and only for the
    /// request and station it answers.
    #[test]
    fn a_withheld_answer_reads_back_for_its_own_request_and_station_only() {
        let request = uuid::Uuid::new_v4();
        let pull = WithheldPull {
            station: "build".into(),
            work: Withheld {
                withheld: 3,
                job_id: JobId::new(),
                step_id: StepId::new(),
                step: "triage".into(),
            },
        };
        let body = pull.answer(request).to_string();
        assert_eq!(
            WithheldPull::read(&body, request, "build"),
            Some(pull.clone())
        );
        assert_eq!(WithheldPull::read(&body, request, "gates"), None);
        assert_eq!(
            WithheldPull::read(&body, uuid::Uuid::new_v4(), "build"),
            None
        );
        for other in [
            "station selection refused: urgent-first",
            "{}",
            "",
            &json!({"refused": REFUSED, "request_id": request, "station": "build"}).to_string(),
        ] {
            assert_eq!(WithheldPull::read(other, request, "build"), None, "{other}");
        }
        let detail = pull.answer(request)["detail"].to_string();
        assert!(detail.contains("boss dispatch --next"));
        assert!(detail.contains(&format!("boss dispatch {} --step triage", pull.work.job_id)));
    }

    #[test]
    fn a_car_ranks_at_the_better_of_its_own_and_its_items_priority() {
        assert_eq!(
            rank(Priority::Standard, Some(Priority::Urgent)),
            Priority::Urgent
        );
        assert_eq!(
            rank(Priority::Urgent, Some(Priority::Standard)),
            Priority::Urgent
        );
        assert_eq!(rank(Priority::Standard, None), Priority::Standard);
    }

    #[test]
    fn urgent_guards_first_dispatch_and_standard_does_not() {
        assert_eq!(guarded(Priority::Urgent), Ok(true));
        assert_eq!(guarded(Priority::Standard), Ok(false));
    }

    /// The run that holds the one urgent pass, in the fixtures below.
    const HOLDER: &str = "5d25ccd7-0000-4000-8000-0000000000aa";

    /// A gates feed as `GET /api/stations/load` serves it, fed by the build
    /// station: `count` None is unread, `pass` None is a server older than
    /// the pass field, `Some(None)` a free pass.
    fn feed(count: Option<usize>, limit: i32, pass: Option<Option<&str>>) -> FeedReading {
        FeedReading {
            limit,
            count,
            room: count.map(|n| usize::try_from(limit).unwrap_or(0).saturating_sub(n)),
            may_start: count.map(|n| crate::station_feed::may_start(n, limit)),
            fed_by: vec!["build".into()],
            runs: count.map(|_| vec![]),
            depth: count,
            depth_read: "GET /api/stations/gates/queue".into(),
            owed_repairs: Some(vec![]),
            trains_and_main: Some(0),
            urgent_pass: pass.map(|held| crate::station_feed::UrgentPass {
                held_by: held.map(str::to_owned),
            }),
            unread: match count {
                Some(_) => vec![],
                None => vec!["the depth could not be read: 502 the proxy".into()],
            },
            read_at: chrono::DateTime::from_timestamp(1_796_000_000, 0).expect("an instant"),
        }
    }

    /// Why `feed` stops an urgent build, or a panic naming what it said.
    fn stops(feed: &FeedReading) -> String {
        match stopped_by_the_feed("builder", false, [("gates", feed)]) {
            AtTheFeed::Stopped(why) => why,
            other => panic!("expected stopped, got {other:?}"),
        }
    }

    #[test]
    fn unread_feed_parts_hold_the_urgent_build() {
        let incomplete = feed(None, 6, None);
        assert!(matches!(
            stopped_by_the_feed("builder", false, [("gates", &incomplete)]),
            AtTheFeed::Unjudged(why) if why.contains("502 the proxy")
        ));
    }

    /// Backlog 2aa092a6. Measured 2026-12-14 22:23Z: the reviewer seat was
    /// refused two standard reviews over an urgent build on its actor, and
    /// when the gates' feed is known full the claim door starts no new
    /// build (david_order_20261201T045000Z) — so that build was not work
    /// the seat could start, the door's own test for counting it.
    #[test]
    fn an_urgent_build_the_feed_cannot_start_is_not_counted() {
        let full = feed(Some(6), 6, Some(Some(HOLDER)));
        let why = stops(&full);
        assert!(why.contains("`gates` is full, 6 of 6"), "{why}");
        assert!(
            why.contains("run 5d25ccd7 holds its one urgent pass"),
            "{why}"
        );

        // A limit of zero passes nothing, a free pass included (838bb6ee),
        // and an unserved pass cannot change that.
        let zero = feed(Some(0), 0, Some(None));
        assert!(stops(&zero).contains("a limit of 0 passes no urgent build"));
        let zero_unserved = feed(Some(0), 0, None);
        assert!(stops(&zero_unserved).contains("a limit of 0 passes no urgent build"));
    }

    /// REVIEW 0895a394 F3. An older server serves no pass, and at a full
    /// feed the claim door's answer turns on it: its own claim door reads
    /// its runs and admits the build while the pass is free. Unknown is not
    /// a stop, so the build is unjudged, and says which part was missing.
    /// A feed that does stop the claim still stops it beside an unjudged
    /// one, as the claim door refuses at the first.
    #[test]
    fn an_unserved_urgent_pass_is_unjudged_not_a_stop() {
        let unknown = feed(Some(6), 6, None);
        match stopped_by_the_feed("builder", false, [("gates", &unknown)]) {
            AtTheFeed::Unjudged(why) => {
                assert!(why.contains("`gates` is full, 6 of 6"), "{why}");
                assert!(why.contains("not served"), "{why}");
            }
            other => panic!("expected unjudged, got {other:?}"),
        }
        let held = feed(Some(6), 6, Some(Some(HOLDER)));
        assert!(matches!(
            stopped_by_the_feed("builder", false, [("old", &unknown), ("gates", &held)]),
            AtTheFeed::Stopped(_)
        ));
    }

    /// Below the limit nothing changes, and a full feed whose one urgent
    /// pass is free admits the urgent build (09bf454d Q3), so it counts.
    #[test]
    fn an_urgent_build_the_feed_admits_still_counts() {
        let starts = |name: &str, feed: &FeedReading| {
            assert_eq!(
                stopped_by_the_feed("builder", false, [(name, feed)]),
                AtTheFeed::Starts
            );
        };
        starts("gates", &feed(Some(5), 6, Some(Some(HOLDER))));
        starts("gates", &feed(Some(6), 6, Some(None)));
        assert_eq!(
            stopped_by_the_feed("builder", false, std::iter::empty()),
            AtTheFeed::Starts
        );
        // A limit no station feeds is shown, not enforced (backlog
        // 98a38ff6: the review station's WIP target).
        let mut review = feed(Some(9), 3, Some(Some(HOLDER)));
        review.fed_by.clear();
        starts("review", &review);
    }

    /// A review feeds no gate, so an urgent review still counts at a full
    /// or unread feed: it is the work to do at that moment.
    #[test]
    fn an_urgent_review_counts_at_a_full_or_unread_feed() {
        for stopped in [
            feed(Some(6), 6, Some(Some(HOLDER))),
            feed(None, 6, None),
            feed(Some(6), 6, None),
        ] {
            for profile in ["reviewer", "analyst", "tenant-builder", ""] {
                assert_eq!(
                    stopped_by_the_feed(profile, false, [("gates", &stopped)]),
                    AtTheFeed::Starts,
                    "{profile}"
                );
            }
        }
    }

    /// REVIEW 0895a394 F2. The claim door counts the runs and the depth
    /// and never reads the held cars, which are named beside the count. A
    /// feed served unread only because that list failed is judged on the
    /// runs and the depth it did serve: room starts the build, and a full
    /// feed with the pass held still stops it.
    #[test]
    fn a_feed_unread_only_for_its_held_cars_is_judged_on_its_runs_and_depth() {
        let held_cars_unread = |depth: usize| FeedReading {
            count: None,
            room: None,
            may_start: None,
            owed_repairs: None,
            unread: vec![
                "the held cars could not be read: reviewer run 5eed5eed could not be read".into(),
            ],
            ..feed(Some(depth), 6, Some(Some(HOLDER)))
        };
        let room = held_cars_unread(5);
        assert_eq!(
            stopped_by_the_feed("builder", false, [("gates", &room)]),
            AtTheFeed::Starts
        );
        let why = stops(&held_cars_unread(6));
        assert!(why.contains("`gates` is full, 6 of 6"), "{why}");
        // An unread run or depth is still a feed the claim cannot judge.
        let runs_unread = FeedReading {
            runs: None,
            ..held_cars_unread(5)
        };
        assert!(matches!(
            stopped_by_the_feed("builder", false, [("gates", &runs_unread)]),
            AtTheFeed::Unjudged(why) if why.contains("`gates` is unread")
        ));
    }

    #[test]
    fn the_exit_marks_defer_to_the_door_and_their_absence_does_not() {
        assert!(defers_to_the_door(&json!({"human_only": true})));
        assert!(defers_to_the_door(&json!({"waiting_on": {"on": "person"}})));
        assert!(defers_to_the_door(
            &json!({"returned_for_red": {"gate": "x"}})
        ));
        for unmarked in [
            json!({}),
            json!({"human_only": false}),
            json!({"waiting_on": ""}),
            json!({"waiting_on": null, "returned_for_red": null}),
        ] {
            assert!(!defers_to_the_door(&unmarked), "{unmarked}");
        }
    }
}
