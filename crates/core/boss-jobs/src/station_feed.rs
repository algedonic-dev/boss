//! A CONSTRAINT'S FEED, COUNTED (backlog f8ae2894, design 09bf454d R2 as
//! David amended it on 2026-12-01). A station whose row declares a
//! [`StationSpec::feed_limit`] bounds the work in front of it: the builder
//! runs in progress at every station that declares it feeds it, plus its
//! own depth. Until this the limit was data nothing counted, and each seat
//! counted it by hand before every dispatch.
//!
//! WHAT IS COUNTED, AND OFF WHAT. A run in progress is an open `agent-run`
//! packet whose `profile` is `builder` and whose `building` step is ACTIVE,
//! standing where that step's own claim says it was drawn. Never the title
//! and never the step's declared `at`: on 2026-12-01 every reviewer,
//! qualification and analyst run also claimed `building` at `build`, so the
//! station alone does not say builder. The depth is the number the load row
//! serves, running and waiting, trains and main included (David's number).
//!
//! A PART THAT CANNOT BE READ MAKES THE ANSWER UNREAD, never a smaller
//! count: a count that is short says there is room, and the next claim is
//! started on it. Each unread part is named, and the count, the room and
//! the verdict are then absent.
//!
//! It refuses nothing. [`may_start`] is the one predicate, so the car that
//! judges it at the claim door (22d20e93) judges the number served here.

use std::collections::BTreeSet;

use boss_core::job::{Job, Step, StepStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::car_release::BUILDING_SLUG;
use crate::flow_resources::{Claim, TOKEN_KEY};
use crate::resources::RUN_PROFILE_KEY;
use crate::stations::StationSpec;

/// The `profile` of a run whose work enters a constraint's line. A
/// reviewer's, a qualification's and an analyst's run ship no car.
pub const FEEDING_PROFILE: &str = "builder";

/// Whether a builder's claim may start while `count` stands in the feed:
/// FEWER than the limit, so a feed at its limit starts none.
pub fn may_start(count: usize, limit: i32) -> bool {
    usize::try_from(limit).is_ok_and(|limit| count < limit)
}

/// How many builds the gates' queue floor asks to start now (backlog
/// 9dbac3e7; fb016721, David 2026-12-03: "we like to have at least a few
/// cars always waiting" at the gates, a floor of 3 to start). The one
/// judgement the dispatcher's refill reaction is to call; as of
/// 2026-12-03 nothing calls it to start anything.
///
/// ONE COUNTING DEFINITION. A car stands in front of the gates from its
/// build's start to its gate's launch: first as a builder run whose
/// `building` is active (`building`, this module's count, [`read`]'s
/// `runs`), then as a car gate-run waiting for a bay (`waiting`,
/// [`crate::yard::GateFloor::waiting`]: queued, not launched, neither a
/// train's gate nor main's). A gate running in a bay is no longer in
/// front of them. Counting only the cars waiting, the same shortfall read
/// on every clock tick would start builds every tick until the slots were
/// full, since a build takes about an hour (57 min median, 2026-12-01);
/// counting each build as the car it will be, a second delivery of the
/// same tick asks for none more.
///
/// NEVER PAST A FREE SLOT OR THE FEED. `free_slots` are the builder slots
/// the claim door would admit now (8b841a11 stays that guard), and `room`
/// is how many more fit under the gates' `feed_limit` ([`FeedReading`]):
/// the floor pulls work in, the limit caps it, and the start is the least
/// of the three. A floor that is not a count (0 or below) asks for none.
pub fn builds_to_start(
    floor: i32,
    waiting: usize,
    building: usize,
    room: usize,
    free_slots: usize,
) -> usize {
    usize::try_from(floor)
        .unwrap_or(0)
        .saturating_sub(waiting.saturating_add(building))
        .min(room)
        .min(free_slots)
}

/// One builder run in progress at a station that feeds the constraint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedRun {
    /// The `agent-run` packet's id.
    pub run: String,
    /// The station its `building` claim was drawn at.
    pub station: String,
}

/// One constraint's feed, as [`read`] counted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedReading {
    /// The constraint's own `feed_limit`.
    pub limit: i32,
    /// `runs` plus `depth`. None when any part was unread.
    pub count: Option<usize>,
    /// How many more builder claims fit under the limit; 0 at or past it.
    pub room: Option<usize>,
    /// [`may_start`] of the count. Served, and as of 2026-12-01 no claim
    /// is refused by it (22d20e93).
    pub may_start: Option<bool>,
    /// The stations whose rows declare they feed this one.
    pub fed_by: Vec<String>,
    /// The builder runs counted, each by id. None when the runs were unread.
    pub runs: Option<Vec<FeedRun>>,
    /// The constraint's own depth, the load row's. None when unread.
    pub depth: Option<usize>,
    /// Where `depth` is read, member by member.
    pub depth_read: String,
    /// Every part that could not be read, each said. Empty when counted.
    pub unread: Vec<String>,
    /// Wall time, after the packets were read; the runs were read first.
    pub read_at: DateTime<Utc>,
}

/// The station `step`'s claim was drawn at, or why the record does not say.
/// Every draw of one claim stands on one line, so two that disagree are a
/// record this read does not understand.
fn stands_at(job: &Job, step: &Step) -> Result<String, String> {
    let held = step
        .metadata
        .get(TOKEN_KEY)
        .filter(|claim| !claim.is_null())
        .ok_or("its building step is active and holds no claim")?;
    let claim: Claim = serde_json::from_value(held.clone())
        .map_err(|e| format!("its building claim cannot be read: {e}"))?;
    if claim.job_id != job.id || claim.step_id != step.id {
        return Err("its building step holds another step's claim".into());
    }
    let at: BTreeSet<Option<&str>> = claim
        .observed
        .iter()
        .map(|demand| claim.drawn_at(&demand.pool))
        .collect();
    match at.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(station)] => Ok((*station).to_string()),
        _ => Err("its building claim records no one station it stands at".into()),
    }
}

/// The builder runs of `runs` whose building is active, each with the
/// station it stands at, or every reason that could not be read.
fn builder_runs(
    runs: &[(Job, Vec<Step>)],
    stations: &[StationSpec],
) -> Result<Vec<FeedRun>, Vec<String>> {
    let mut out = Vec::new();
    let mut unread = Vec::new();
    for (job, steps) in runs {
        let run = job.id.to_string();
        let profile = job
            .metadata
            .get(RUN_PROFILE_KEY)
            .and_then(serde_json::Value::as_str);
        if profile.is_some_and(|p| p != FEEDING_PROFILE) {
            continue;
        }
        let Some(building) = steps
            .iter()
            .find(|s| s.spec_slug.as_deref() == Some(BUILDING_SLUG))
        else {
            unread.push(format!("run {run} has no `{BUILDING_SLUG}` step"));
            continue;
        };
        if building.status != StepStatus::Active {
            continue;
        }
        if profile.is_none() {
            unread.push(format!("run {run} is building and records no profile"));
            continue;
        }
        match stands_at(job, building) {
            Ok(station) if !stations.iter().any(|s| s.name == station) => unread.push(format!(
                "run {run} stands at `{station}`, which is no active station"
            )),
            Ok(station) => out.push(FeedRun { run, station }),
            Err(why) => unread.push(format!("run {run}: {why}")),
        }
    }
    if unread.is_empty() {
        Ok(out)
    } else {
        Err(unread)
    }
}

/// `constraint`'s feed, or None when its row declares no limit. `stations`
/// are the active rows, `runs` every open `agent-run` packet with its steps
/// and `depth` the load row's own, each an error when it was not read.
pub fn read(
    constraint: &StationSpec,
    stations: &[StationSpec],
    runs: &Result<Vec<(Job, Vec<Step>)>, String>,
    depth: Result<usize, String>,
    read_at: DateTime<Utc>,
) -> Option<FeedReading> {
    let limit = constraint.feed_limit?;
    let fed_by: Vec<String> = stations
        .iter()
        .filter(|s| s.feeds.contains(&constraint.name))
        .map(|s| s.name.clone())
        .collect();
    let mut unread = Vec::new();
    let runs = match runs {
        Ok(runs) => builder_runs(runs, stations).map(|runs| {
            runs.into_iter()
                .filter(|r| fed_by.contains(&r.station))
                .collect::<Vec<_>>()
        }),
        Err(why) => Err(vec![format!("the runs could not be read: {why}")]),
    }
    .map_err(|why| unread.extend(why))
    .ok();
    let depth = depth
        .map_err(|why| unread.push(format!("the depth could not be read: {why}")))
        .ok();
    let count = runs.as_ref().zip(depth).map(|(runs, d)| runs.len() + d);
    Some(FeedReading {
        limit,
        count,
        room: count.map(|n| usize::try_from(limit).unwrap_or(0).saturating_sub(n)),
        may_start: count.map(|n| may_start(n, limit)),
        fed_by,
        runs,
        depth,
        depth_read: format!("GET /api/stations/{}/queue", constraint.name),
        unread,
        read_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::station_queue::StationPredicate;
    use crate::stations::StationKind;
    use boss_core::job::{JobId, Priority, Subject};
    use serde_json::{Value, json};

    fn at() -> DateTime<Utc> {
        DateTime::from_timestamp(1_796_000_000, 0).expect("an instant")
    }

    fn station(name: &str, feed_limit: Option<i32>, feeds: &[&str]) -> StationSpec {
        StationSpec {
            feed_limit,
            feeds: feeds.iter().map(|f| f.to_string()).collect(),
            ..StationSpec::draft(
                name,
                name,
                StationKind::Group,
                StationPredicate::default(),
                at(),
            )
        }
    }

    fn rows() -> Vec<StationSpec> {
        vec![
            station("gates", Some(6), &[]),
            station("build", None, &["gates"]),
            station("repair", None, &["gates"]),
            station("review", None, &[]),
        ]
    }

    /// An open run whose `building` step stands at `station`, its claim in
    /// the shape the claim door writes (read off run 5d25ccd7, 2026-12-01).
    fn run(profile: Value, status: StepStatus, station: &str) -> (Job, Vec<Step>) {
        let mut job = Job::new(
            crate::agent_budget::RUN_KIND,
            Subject::new("custom", "bosspipeline"),
            // Never read: every run below is titled a reviewer's.
            "reviewer run: a title decides nothing",
            "emp-david",
            Priority::Standard,
            at().date_naive(),
        );
        job.metadata = json!({ "profile": profile });
        let mut building = Step::new(job.id, "task", "Building", 2);
        building.spec_slug = Some("building".into());
        building.status = status;
        building.metadata = json!({
            "at": "0409a62b-1022-4b1a-8507-a1522171d71b",
            "resource_claim": claim(&job.id, &building, station),
        });
        (job, vec![building])
    }

    fn claim(job: &JobId, step: &Step, station: &str) -> Value {
        let level = json!([{ "drawn": "0", "holds": "6", "station": station }]);
        let demand = |pool: &str| {
            json!({ "amount": "1", "capacity": { "amount": "6", "state": "configured" },
                "held": "0", "levels": level, "pool": pool, "stock": false, "version": 2 })
        };
        json!({
            "allocations": [], "bill": { "model": "opus" },
            "claimed_at": at(), "generation": 1, "holder": "agent-claude-b",
            "id": uuid::Uuid::from_u128(7), "job_id": job,
            "lease_until": at(), "resolved_duration_ms": 7_200_000,
            "observed": [demand("host:w-1"), demand("robots:opus")],
            "step_id": step.id, "version": 3,
            "workflow_kind": "agent-run", "workflow_version": 16,
        })
    }

    fn building(station: &str) -> (Job, Vec<Step>) {
        run(json!("builder"), StepStatus::Active, station)
    }

    fn gates(runs: Vec<(Job, Vec<Step>)>, depth: usize) -> FeedReading {
        let rows = rows();
        read(&rows[0], &rows, &Ok(runs), Ok(depth), at()).expect("gates declares a limit")
    }

    #[test]
    fn the_count_is_the_runs_at_every_feeder_and_the_depth() {
        let (a, b) = (building("build"), building("repair"));
        let ids = [a.0.id.to_string(), b.0.id.to_string()];
        let r = gates(vec![a, b, building("review")], 3);
        assert_eq!((r.limit, r.count, r.room), (6, Some(5), Some(1)));
        assert_eq!((r.may_start, r.depth), (Some(true), Some(3)));
        assert_eq!(r.fed_by, ["build", "repair"]);
        assert_eq!(
            r.runs.expect("read"),
            [
                FeedRun {
                    run: ids[0].clone(),
                    station: "build".into()
                },
                FeedRun {
                    run: ids[1].clone(),
                    station: "repair".into()
                },
            ]
        );
        assert_eq!(r.depth_read, "GET /api/stations/gates/queue");
        assert!(r.unread.is_empty(), "{:?}", r.unread);
    }

    #[test]
    fn a_feed_at_its_limit_starts_none_and_one_under_it_starts_one() {
        for (count, starts, room) in [(5, true, 1), (6, false, 0), (9, false, 0), (0, true, 6)] {
            let r = gates(vec![], count);
            assert_eq!(r.count, Some(count));
            assert_eq!((r.may_start, r.room), (Some(starts), Some(room)), "{count}");
            assert_eq!(may_start(count, 6), starts);
        }
        assert!(!may_start(0, 0) && !may_start(0, -1));
    }

    /// On 2026-12-01 reviewer, qualification and analyst runs all claimed
    /// `building` at `build`, and a run handed to its gate is in the depth.
    #[test]
    fn only_a_builder_whose_building_is_active_counts() {
        let r = gates(
            vec![
                run(json!("reviewer"), StepStatus::Active, "build"),
                run(json!("analyst"), StepStatus::Active, "build"),
                run(json!("builder"), StepStatus::Pending, "build"),
                run(json!("builder"), StepStatus::Ready, "build"),
                run(json!("builder"), StepStatus::Completed, "build"),
                run(json!("builder"), StepStatus::Skipped, "build"),
                run(Value::Null, StepStatus::Completed, "build"),
                building("build"),
            ],
            0,
        );
        assert_eq!((r.count, r.unread.len()), (Some(1), 0), "{r:?}");
    }

    /// Backlog 9dbac3e7 (fb016721, David 2026-12-03: "at least a few cars
    /// always waiting", a floor of 3). The floor asks for the cars it is
    /// short, and a build in progress is a car on its way.
    #[test]
    fn the_floor_asks_for_the_cars_it_is_short_counting_each_build_as_one() {
        // (floor, waiting, building, room, free slots) -> builds to start
        for (case, want) in [
            ((3, 0, 0, 6, 4), 3),
            ((3, 2, 0, 6, 4), 1),
            ((3, 1, 1, 6, 4), 1),
            ((3, 3, 0, 6, 4), 0),
            ((3, 0, 3, 6, 4), 0),
            ((3, 5, 2, 6, 4), 0),
        ] {
            let (floor, waiting, building, room, free) = case;
            assert_eq!(
                builds_to_start(floor, waiting, building, room, free),
                want,
                "{case:?}"
            );
        }
    }

    /// The same shortfall read on the next tick, after the builds it asked
    /// for started, asks for none: a clock delivered twice starts nothing
    /// twice. Counting only the cars waiting, it asked again every tick
    /// until the slots were full.
    #[test]
    fn a_tick_after_the_builds_started_asks_for_none_more() {
        let first = builds_to_start(3, 1, 0, 6, 4);
        assert_eq!(first, 2);
        assert_eq!(builds_to_start(3, 1, first, 6, 4), 0);
    }

    /// Never past the free builder slots (8b841a11 stays the admission
    /// guard) and never past the room under the feed's limit.
    #[test]
    fn the_floor_never_starts_past_a_free_slot_or_the_feed_limit() {
        assert_eq!(builds_to_start(3, 0, 0, 6, 1), 1, "one free slot");
        assert_eq!(builds_to_start(3, 0, 0, 6, 0), 0, "no free slot");
        assert_eq!(builds_to_start(3, 0, 0, 2, 4), 2, "room for two");
        assert_eq!(builds_to_start(3, 0, 0, 0, 4), 0, "the feed at its limit");
        assert_eq!(builds_to_start(0, 0, 0, 6, 4), 0, "no floor");
        assert_eq!(builds_to_start(-1, 0, 0, 6, 4), 0, "a nonsense floor");
        assert_eq!(builds_to_start(3, usize::MAX, 1, 6, 4), 0, "no overflow");
    }

    #[test]
    fn a_station_with_no_limit_has_no_feed() {
        let rows = rows();
        assert_eq!(read(&rows[1], &rows, &Ok(vec![]), Ok(9), at()), None);
    }

    /// Beside a run that reads, a run that does not: the answer is unread,
    /// never the one it could count.
    #[test]
    fn a_part_that_cannot_be_read_is_never_a_smaller_count() {
        let edit = |f: &dyn Fn(&mut Job, &mut Vec<Step>)| {
            let (mut job, mut steps) = building("build");
            f(&mut job, &mut steps);
            (job, steps)
        };
        let token = |steps: &mut Vec<Step>, key: &str, value: Value| {
            steps[0].metadata["resource_claim"][key] = value;
        };
        let other = json!(uuid::Uuid::from_u128(9));
        let cases = [
            (
                run(Value::Null, StepStatus::Active, "build"),
                "records no profile",
            ),
            (
                run(json!(["builder"]), StepStatus::Active, "build"),
                "records no profile",
            ),
            (edit(&|_, s| s.clear()), "no `building` step"),
            (edit(&|_, s| s[0].metadata = json!({})), "holds no claim"),
            (
                edit(&|_, s| s[0].metadata["resource_claim"] = Value::Null),
                "holds no claim",
            ),
            (
                edit(&|_, s| s[0].metadata["resource_claim"] = json!("x")),
                "cannot be read",
            ),
            (
                edit(&|_, s| token(s, "job_id", other.clone())),
                "another step's claim",
            ),
            (
                edit(&|_, s| token(s, "step_id", other.clone())),
                "another step's claim",
            ),
            (
                edit(&|_, s| token(s, "observed", json!([]))),
                "no one station",
            ),
            (
                edit(&|_, s| s[0].metadata["resource_claim"]["observed"][1]["levels"] = json!([])),
                "no one station",
            ),
            (
                edit(&|_, s| {
                    s[0].metadata["resource_claim"]["observed"][1]["levels"][0]["station"] =
                        json!("review")
                }),
                "no one station",
            ),
            (building("renamed"), "`renamed`, which is no active station"),
        ];
        for (broken, says) in cases {
            let id = broken.0.id.to_string();
            let r = gates(vec![building("build"), broken], 3);
            assert_eq!(
                (r.count, r.room, r.may_start, &r.runs),
                (None, None, None, &None),
                "{says}: {r:?}"
            );
            assert_eq!(r.depth, Some(3), "the part that was read is still said");
            assert_eq!(r.unread.len(), 1, "{says}: {:?}", r.unread);
            assert!(
                r.unread[0].contains(says) && r.unread[0].contains(&id),
                "{says}: {:?}",
                r.unread
            );
        }
    }

    #[test]
    fn unread_runs_or_an_unread_depth_make_the_answer_unread() {
        let rows = rows();
        let runs = Err("storage: dark".to_string());
        let r = read(&rows[0], &rows, &runs, Ok(2), at()).expect("a limit");
        assert_eq!((r.count, r.room, r.may_start), (None, None, None));
        assert_eq!(r.unread, ["the runs could not be read: storage: dark"]);
        let r = read(
            &rows[0],
            &rows,
            &Ok(vec![building("build")]),
            Err("scoped".into()),
            at(),
        )
        .expect("a limit");
        assert_eq!((r.count, r.depth), (None, None));
        assert_eq!(r.unread, ["the depth could not be read: scoped"]);
    }
}
