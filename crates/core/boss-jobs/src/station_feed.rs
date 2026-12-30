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
//! station alone does not say builder. A run counts until its `building`
//! ends, even one whose report names no car and whose worker is retired
//! (6e5570d0): `--report` writes that pair in one act, and the branch is
//! null until the gate hand-off writes it, so the pair is also a builder
//! that reported before handing its car on. Review dc74673a measured two
//! such runs gating green 7 and 1 minutes later (2026-12-08); uncounted,
//! each was counted nowhere in between. A run that ships no car ends
//! with `delivered` or `refused`, and one that stops renewing its hold
//! lapses through 740b25b2's leases. The depth is the CAR gates in the
//! constraint's line, running and waiting: a train's gate and main's full
//! gate are named beside the count ([`FeedReading::trains_and_main`]),
//! never in it (David on design dbe69786, 2026-12-08, reversing his
//! earlier number that counted them: no builder's car rides them, and the
//! bays already limit them; 6e5570d0).
//!
//! CARS OWED A REPAIR ARE NAMED, NOT COUNTED (backlog 6e5570d0, David's
//! decision_20261207T1805Z, which keeps the intent of f70c4726 and
//! replaces its mechanism). A held car whose yard row reads CHANGES at the
//! head it is held at ([`crate::yard::HeldCarOwed::Repair`]) once held a
//! place in the count, so seats would not start new cars over it. Counted,
//! it held that place whether or not anyone was repairing it: on
//! 2026-12-07 17:57Z the feed read 7 of 6 — two owed cars, one whose
//! repair was another car's review and one nobody held — while Codex held
//! no build and a bay stood empty. Repairs-before-new-cars is now the
//! queue's: a CHANGES repair drains before fresh work of its rank
//! (`station_queue::order_owed_first`). So the owed cars not
//! already in hand are still read and served by name ([`OWED_PART`]),
//! first in line, and a car whose repair IS in hand is counted once,
//! where it stands: its item building at a feeding station, or its branch
//! in the constraint's own depth. The counted parts, in order, are
//! [`FEED_PARTS`], which the gates' row names (pinned).
//!
//! A PART THAT CANNOT BE READ MAKES THE ANSWER UNREAD, never a smaller
//! count: a count that is short says there is room, and the next claim is
//! started on it. Each unread part is named, and the count, the room and
//! the verdict are then absent.
//!
//! The admission transaction uses the same builder and depth rules as the
//! served feed (22d20e93).

use std::collections::{BTreeMap, BTreeSet};

use boss_core::job::{Job, JobId, Step, StepId, StepStatus};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::car_release::BUILDING_SLUG;
use crate::flow_resources::{Claim, TOKEN_KEY};
use crate::port::{JobScope, JobsError};
use crate::registry::WorkflowSpec;
use crate::resources::RUN_PROFILE_KEY;
use crate::stations::StationSpec;

/// The `profile` of a run whose work enters a constraint's line. A
/// reviewer's, a qualification's and an analyst's run ship no car.
pub const FEEDING_PROFILE: &str = "builder";

/// What a feed counts, in the order it is said: the builder runs in
/// progress and the constraint's own depth. The gates' row names them on
/// one line, `FEED_PARTS.join(" + ")`, held to this by a pin. The held
/// cars owed a repair are named beside the count, never in it
/// ([`OWED_PART`], backlog 6e5570d0).
pub const FEED_PARTS: [&str; 2] = ["building", "at the gates"];

/// What the held cars owed a repair are called where they are named:
/// first in line for the next build, holding no place in the feed.
pub const OWED_PART: &str = "owed a repair";

/// The run metadata key naming the packet a run was dispatched on: for a
/// builder, the item whose `build` it works.
pub(crate) const RUN_PACKET: &str = "packet";

/// The run metadata key `boss dispatch` writes on a REPAIR run (the car,
/// its branch and the review it answers). A repair is judged as a build
/// at the feed, never as an urgent pass (09bf454d Q2; fold note: whether
/// an urgent repair passes is not settled).
pub(crate) const RUN_REPAIR: &str = "repair";

/// The building step's record of an urgent pass through a full feed
/// (09bf454d Q3, David 2026-12-01: one urgent build at a time passes,
/// recorded, because "without one, the fix for a broken gate would wait
/// behind the line that the broken gate cannot drain"). Written by the
/// claim that takes the pass, in its own transaction, as `{at, packet,
/// feeds: [{feed, count, limit}]}`; review a60f68f4 F1.
pub const FEED_PASS_KEY: &str = "feed_pass";

/// The run step that carries a car handed to its gate to the verdict
/// (agent-run.toml, backlog 87d1ae40). A pass stays in hand through it.
pub(crate) const VERDICT_SLUG: &str = "verdict";

/// The fields that identify an open run and place its building claim.
/// Keeping just these fields excludes START text and unrelated steps
/// from the snapshot that may later be read under the claim's lock.
#[derive(Debug)]
pub struct OpenFeedRun {
    pub(crate) id: JobId,
    pub(crate) profile: Option<String>,
    pub(crate) packet: Option<String>,
    pub(crate) building: Vec<FeedBuilding>,
    /// The status of the run's `verdict` step, when it has one.
    pub(crate) verdict: Option<StepStatus>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct FeedBuilding {
    id: StepId,
    status: StepStatus,
    claim: Option<serde_json::Value>,
    /// The urgent pass this building claim took ([`FEED_PASS_KEY`]).
    #[serde(default)]
    pass: Option<serde_json::Value>,
}

impl OpenFeedRun {
    pub(crate) fn from_rows<'a>(job: &Job, steps: impl IntoIterator<Item = &'a Step>) -> Self {
        let steps: Vec<&Step> = steps.into_iter().collect();
        Self {
            id: job.id,
            profile: job
                .metadata
                .get(RUN_PROFILE_KEY)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            packet: meta(job, RUN_PACKET).map(str::to_owned),
            verdict: steps
                .iter()
                .find(|step| step.spec_slug.as_deref() == Some(VERDICT_SLUG))
                .map(|step| step.status),
            // Two matches already prove an ambiguous building step.
            building: steps
                .iter()
                .filter(|step| step.spec_slug.as_deref() == Some(BUILDING_SLUG))
                .take(2)
                .map(|step| FeedBuilding {
                    id: step.id,
                    status: step.status,
                    claim: (step.status == StepStatus::Active)
                        .then(|| step.metadata.get(TOKEN_KEY).cloned())
                        .flatten(),
                    pass: step
                        .metadata
                        .get(FEED_PASS_KEY)
                        .filter(|pass| !pass.is_null())
                        .cloned(),
                })
                .collect(),
        }
    }
}

/// Whether a builder's claim may start while `count` stands in the feed:
/// FEWER than the limit, so a feed at its limit starts none.
pub fn may_start(count: usize, limit: i32) -> bool {
    usize::try_from(limit).is_ok_and(|limit| count < limit)
}

/// Work already identified as feeding this constraint. Downstream work
/// never enters this judgment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedingClaim {
    Build,
    Repair,
    UrgentBuild {
        /// Observe the existing excess pass through building and gating.
        /// None means its occupancy could not be established.
        pass_outstanding: Option<bool>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimFeedVerdict {
    Unread,
    Room,
    Full,
    UrgentPass,
}

/// Judge the existing feed count before admitting one feeding claim
/// (09bf454d Q2/Q3). Unread is distinct from a full feed. A repair
/// can use ordinary room, and only an urgent new build can pass without
/// room when a complete read establishes that no other pass is in hand.
/// Pure: it reserves nothing. The claim door enforces it, through
/// [`admit_claim`] inside the claim transaction, which refuses a new
/// builder claim on `Full` (22d20e93; review 181512c5 F3) and records
/// an `UrgentPass` on the claimed step ([`FEED_PASS_KEY`]). The run is
/// the pass's reservation through gate handoff: it holds it while its
/// building is active or its verdict is open (review a60f68f4 F1).
pub fn judge_feed_claim(count: Option<usize>, limit: i32, claim: FeedingClaim) -> ClaimFeedVerdict {
    let Some(count) = count else {
        return ClaimFeedVerdict::Unread;
    };
    if may_start(count, limit) {
        return ClaimFeedVerdict::Room;
    }
    if limit > 0
        && matches!(
            claim,
            FeedingClaim::UrgentBuild {
                pass_outstanding: Some(false)
            }
        )
    {
        ClaimFeedVerdict::UrgentPass
    } else {
        ClaimFeedVerdict::Full
    }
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

/// One held car the yard reads owed a repair: CHANGES at the head it is
/// held at ([`crate::yard::HeldCarOwed::Repair`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedRepair {
    /// The `ship-a-change` packet's id.
    pub car: String,
    /// The packet its repair is built on ([`crate::car::build_packet`]).
    pub item: Option<String>,
    /// The car's branch, which its repair's re-gate gates.
    pub branch: Option<String>,
}

/// One constraint's feed, as [`read`] counted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedReading {
    /// The constraint's own `feed_limit`.
    pub limit: i32,
    /// `runs` plus `depth` ([`FEED_PARTS`]). `owed_repairs` are named,
    /// never counted (6e5570d0). None when any part was unread.
    pub count: Option<usize>,
    /// How many more builder claims fit under the limit; 0 at or past it.
    pub room: Option<usize>,
    /// Ordinary build verdict of this observation. The claim re-reads
    /// the feed under its own transaction lock (22d20e93).
    pub may_start: Option<bool>,
    /// The stations whose rows declare they feed this one.
    pub fed_by: Vec<String>,
    /// The builder runs counted, each by id. None when the runs were unread.
    pub runs: Option<Vec<FeedRun>>,
    /// The car gates in the constraint's line, running and waiting: the
    /// load row's members less [`Self::trains_and_main`]. None when unread.
    pub depth: Option<usize>,
    /// Where `depth` is read, member by member.
    pub depth_read: String,
    /// The held cars owed a repair whose repair is not in hand (not a
    /// counted run, not in the depth), each by id: first in line for the
    /// next build, and NOT part of `count` (6e5570d0). None when they were
    /// unread, and on a payload from a server older than f70c4726, which
    /// named none.
    #[serde(default)]
    pub owed_repairs: Option<Vec<OwedRepair>>,
    /// The train and main gate-runs in the constraint's line, named beside
    /// the count and NOT part of `depth` (David on design dbe69786,
    /// 2026-12-08): they carry no builder's car, and the bay count already
    /// limits them. None when the depth was unread, and on a payload from
    /// a server older than this field, which counted them in `depth`.
    #[serde(default)]
    pub trains_and_main: Option<usize>,
    /// Who holds this feed's one urgent pass (09bf454d Q3), as the claim
    /// door judges it ([`pass_held_by`]); backlog 2aa092a6. `may_start` is
    /// an ORDINARY build's verdict, and an urgent build passes a full feed
    /// while the pass is free, so a reader judging whether urgent work can
    /// start needs this too. None when the runs were unread, and on a
    /// payload from a server older than this field, whose own claim door
    /// still reads its runs: so None is unknown, never held, and
    /// urgent-first holds the build and names it rather than passing it
    /// over (`crate::urgent_first::AtTheFeed::Unjudged`, review 0895a394 F3).
    #[serde(default)]
    pub urgent_pass: Option<UrgentPass>,
    /// Every part that could not be read, each said. Empty when counted.
    pub unread: Vec<String>,
    /// Wall time, after the packets were read; the runs were read first.
    pub read_at: DateTime<Utc>,
}

/// A feed's one urgent pass, as [`read`] serves it: the run whose building
/// claim took it and has not left the line, or `None` when it is free.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrgentPass {
    pub held_by: Option<String>,
}

/// The station `step`'s claim was drawn at, or why the record does not say.
/// Every draw of one claim stands on one line, so two that disagree are a
/// record this read does not understand.
fn stands_at(run: JobId, step: &FeedBuilding) -> Result<String, String> {
    let held = step
        .claim
        .as_ref()
        .filter(|claim| !claim.is_null())
        .ok_or("its building step is active and holds no claim")?;
    let claim: Claim = serde_json::from_value(held.clone())
        .map_err(|e| format!("its building claim cannot be read: {e}"))?;
    if claim.job_id != run || claim.step_id != step.id {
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
    runs: &[OpenFeedRun],
    stations: &[StationSpec],
) -> Result<Vec<FeedRun>, Vec<String>> {
    let mut out = Vec::new();
    let mut unread = Vec::new();
    for evidence in runs {
        let run = evidence.id.to_string();
        let profile = evidence.profile.as_deref();
        if profile.is_some_and(|p| p != FEEDING_PROFILE) {
            continue;
        }
        let building = match evidence.building.as_slice() {
            [building] => building,
            [] => {
                unread.push(format!("run {run} has no `{BUILDING_SLUG}` step"));
                continue;
            }
            _ => {
                unread.push(format!("run {run} has multiple `{BUILDING_SLUG}` steps"));
                continue;
            }
        };
        if building.status != StepStatus::Active {
            continue;
        }
        if profile.is_none() {
            unread.push(format!("run {run} is building and records no profile"));
            continue;
        }
        match stands_at(evidence.id, building) {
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

/// The metadata string `key` of `job`, when it holds a non-empty one.
fn meta<'a>(job: &'a Job, key: &str) -> Option<&'a str> {
    job.metadata
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

#[derive(Default)]
struct FeedDepth {
    counted: usize,
    trains_and_main: usize,
}

/// Measure the queue members from the caller's observation. A feed-limited
/// station can admit work by protocol address as well as by predicate.
/// Train and main markers describe a gate-run. Other members and gate-runs
/// with unread provenance occupy the queue and therefore count.
fn measure_depth<'a>(jobs: impl IntoIterator<Item = &'a Job>) -> FeedDepth {
    let mut depth = FeedDepth::default();
    for job in jobs {
        if job.kind == crate::regions::GATE_RUN_KIND
            && (crate::stranded::is_train_gate(&job.metadata)
                || crate::full_gate_on_main::is_main_gate(&job.metadata))
        {
            depth.trains_and_main += 1;
        } else {
            depth.counted += 1;
        }
    }
    depth
}

pub(crate) fn is_new_builder_claim(job: &Job, step: &Step) -> bool {
    job.kind == crate::agent_budget::RUN_KIND
        && step.spec_slug.as_deref() == Some(BUILDING_SLUG)
        && step.status == StepStatus::Ready
        && meta(job, RUN_PROFILE_KEY) == Some(FEEDING_PROFILE)
}

pub(crate) fn claim_constraints<'a>(
    stations: &'a [StationSpec],
    claim_station: Option<&str>,
) -> impl Iterator<Item = &'a StationSpec> {
    let source =
        claim_station.and_then(|id| stations.iter().find(|row| row.id.as_deref() == Some(id)));
    stations.iter().filter(move |row| {
        row.feed_limit.is_some() && source.is_some_and(|source| source.feeds.contains(&row.name))
    })
}

/// A known stop for even a fresh urgent builder. The predicate members
/// give a minimum depth. Address membership can only add to it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfirmedPullStop {
    feed: String,
    minimum_count: usize,
    limit: i32,
    urgent_pass_held_by: JobId,
}

/// A new dispatch pins the active run protocol. The narrow native read
/// follows its building step's explicit address and requires a whole
/// population. Unaddressed runs and feeds requiring step metadata keep
/// the strict urgent-first judgment (backlog 2aa092a6).
pub(crate) fn native_pull_constraints<'a>(
    scope: &JobScope,
    stations: &'a [StationSpec],
    active: &BTreeMap<String, WorkflowSpec>,
) -> impl Iterator<Item = &'a StationSpec> {
    let address = (|| {
        if *scope != JobScope::All {
            return None;
        }
        let building = active
            .get(crate::agent_budget::RUN_KIND)?
            .steps
            .iter()
            .find(|step| step.title == BUILDING_SLUG)?;
        let address = building
            .metadata_defaults
            .get(crate::station_tree::AT_KEY)?
            .as_str()?;
        stations
            .iter()
            .find(|row| row.id.as_deref() == Some(address))
            .filter(|row| !crate::station_projection::in_derived_namespace(&row.name))
            .map(|_| address)
    })();
    claim_constraints(stations, address)
        .filter(|row| row.predicate.step.is_none() && !row.predicate.binds_self())
}

/// Reuse the native pull's open jobs. It leaves most non-ready step
/// metadata in PostgreSQL, so those steps cannot establish address
/// membership here. A job-only predicate match already establishes
/// membership in both the served queue and the builder's admission read.
/// Require the tree and pins the complete depth would need, and apply the
/// same main/train exclusion and urgent-pass judge as the claim door.
pub(crate) fn confirmed_pull_stop<'a>(
    constraints: impl IntoIterator<Item = &'a StationSpec>,
    stations: &[StationSpec],
    protocols: &[WorkflowSpec],
    packets: &[impl std::borrow::Borrow<crate::selection_population::Packet>],
    runs: &[OpenFeedRun],
) -> Option<ConfirmedPullStop> {
    let builders = builder_runs(runs, stations).ok()?;
    let pins: BTreeSet<_> = protocols
        .iter()
        .map(|row| (row.kind.as_str(), row.version))
        .collect();
    for row in constraints {
        let Some(limit) = row.feed_limit else {
            continue;
        };
        let Some(holder) = pass_held_by(runs, &row.name) else {
            continue;
        };
        let jobs = packets.iter().map(|packet| &packet.borrow().0);
        let members = jobs.clone().filter(|job| row.predicate.matches(job, &[]));
        let building = builders
            .iter()
            .filter(|run| {
                stations
                    .iter()
                    .any(|source| source.name == run.station && source.feeds.contains(&row.name))
            })
            .count();
        let minimum_count = building + measure_depth(members).counted;
        if judge_feed_claim(
            Some(minimum_count),
            limit,
            FeedingClaim::UrgentBuild {
                pass_outstanding: Some(true),
            },
        ) != ClaimFeedVerdict::Full
        {
            continue;
        }
        if row.id.is_some()
            && (crate::station_tree::subtree(stations, &[], &row.name).is_err()
                || jobs
                    .filter(|job| !row.predicate.matches(job, &[]))
                    .any(|job| !pins.contains(&(job.kind.as_str(), job.workflow_version))))
        {
            continue;
        }
        return Some(ConfirmedPullStop {
            feed: row.name.clone(),
            minimum_count,
            limit,
            urgent_pass_held_by: holder.id,
        });
    }
    None
}

#[derive(Default)]
pub(crate) struct FeedWorkflows {
    pub active: BTreeMap<String, WorkflowSpec>,
    pub pinned: BTreeMap<(String, i32), WorkflowSpec>,
}

/// A builder claim the feed refused, full or unread (22d20e93). The claim
/// doors answer it as a JSON 409 beside the pool's refusal ([`Self::body`]),
/// so a caller reads the feed's numbers off fields: a plain-text 409 was
/// not read as a refusal by `boss dispatch`, which printed the prompt and
/// stranded the run (review 181512c5 F1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedRefusal {
    /// The receiving station whose feed refused.
    pub feed: String,
    /// `full` or `unread`.
    pub reason: &'static str,
    /// The served count and limit, when the feed was read.
    pub count: Option<usize>,
    pub limit: Option<i32>,
    /// The one sentence, as the plain body said it.
    pub why: String,
}

impl FeedRefusal {
    pub const FULL: &'static str = "full";
    pub const UNREAD: &'static str = "unread";

    /// The 409 body: `error` and `why` as the pool refusal carries them,
    /// and the feed's own reading under `feed`. No `waiting_on`: a feed
    /// is not a pool, and no release of a resource admits this claim.
    pub fn body(&self) -> serde_json::Value {
        serde_json::json!({
            "error": "builder feed refused",
            "feed": {
                "name": self.feed,
                "reason": self.reason,
                "count": self.count,
                "limit": self.limit,
            },
            "why": self.why,
        })
    }
}

impl std::fmt::Display for FeedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

pub(crate) fn unread_claim(constraint: &StationSpec, why: impl std::fmt::Display) -> JobsError {
    JobsError::FeedRefused(FeedRefusal {
        feed: constraint.name.clone(),
        reason: FeedRefusal::UNREAD,
        count: None,
        limit: constraint.feed_limit,
        why: format!("builder feed `{}` is unread: {why}", constraint.name),
    })
}

/// The run among `runs` that holds an urgent pass through `feed`: its
/// building claim recorded one ([`FEED_PASS_KEY`]) and the run has not
/// left the line, i.e. its building is active, or it handed its car to
/// the gate and its verdict is still open (review a60f68f4 F1). A
/// released building is ready again and holds nothing; a green or red
/// verdict ends the pass.
pub(crate) fn pass_held_by<'a>(
    runs: impl IntoIterator<Item = &'a OpenFeedRun>,
    feed: &str,
) -> Option<&'a OpenFeedRun> {
    runs.into_iter().find(|run| {
        let [building] = run.building.as_slice() else {
            return false;
        };
        let names_feed = building
            .pass
            .as_ref()
            .and_then(|pass| pass.get("feeds"))
            .and_then(serde_json::Value::as_array)
            .is_some_and(|feeds| {
                feeds.iter().any(|entry| {
                    entry.get("feed").and_then(serde_json::Value::as_str) == Some(feed)
                })
            });
        let in_line = match building.status {
            StepStatus::Active => true,
            StepStatus::Completed => {
                matches!(run.verdict, Some(StepStatus::Ready | StepStatus::Active))
            }
            _ => false,
        };
        names_feed && in_line
    })
}

/// How a new builder claim feeds `feed` (09bf454d Q2/Q3): a run that
/// records a `repair` is a repair; a run whose source packet (its
/// `packet`, read from the open population; the run itself is filed
/// standard) is urgent or above is an urgent build, with the pass in
/// hand read from `runs`; anything else, including a source packet not
/// in the open population, is an ordinary build.
pub(crate) fn feeding_claim(
    claiming: &Job,
    packets: &[(Job, Vec<Step>)],
    runs: &[OpenFeedRun],
    feed: &str,
) -> FeedingClaim {
    if claiming
        .metadata
        .get(RUN_REPAIR)
        .is_some_and(|repair| !repair.is_null())
    {
        return FeedingClaim::Repair;
    }
    let urgent = meta(claiming, RUN_PACKET)
        .and_then(|id| packets.iter().find(|(job, _)| job.id.to_string() == id))
        .is_some_and(|(job, _)| {
            boss_core::priority::is_urgent(job.priority)
                || boss_core::priority::is_emergency(job.priority)
        });
    if !urgent {
        return FeedingClaim::Build;
    }
    FeedingClaim::UrgentBuild {
        pass_outstanding: Some(
            pass_held_by(runs.iter().filter(|run| run.id != claiming.id), feed).is_some(),
        ),
    }
}

/// Write what a new builder claim's feed judgment decided onto the
/// claimed step: the pass it took, or none, so a building released and
/// claimed again on room carries no pass from an earlier claim. Whether
/// the metadata changed, so an adapter writes only then.
pub(crate) fn record_pass(step: &mut Step, pass: Option<serde_json::Value>) -> bool {
    if step.metadata.is_null() && pass.is_some() {
        step.metadata = serde_json::json!({});
    }
    let Some(metadata) = step.metadata.as_object_mut() else {
        return false;
    };
    match pass {
        Some(pass) => {
            metadata.insert(FEED_PASS_KEY.into(), pass);
            true
        }
        None => metadata.remove(FEED_PASS_KEY).is_some(),
    }
}

/// Judge a new builder claim against the complete queue at each
/// receiving station. Owed repairs are reported alongside the feed and
/// occupy a place only after they are claimed. `Ok(None)` admits on
/// room; `Ok(Some(pass))` admits an urgent build past a full feed, and
/// the caller writes `pass` on the claimed step under [`FEED_PASS_KEY`]
/// in the same transaction, which is what makes a second one refuse.
pub(crate) fn admit_claim(
    claiming: &Job,
    constraints: &[&StationSpec],
    stations: &[StationSpec],
    runs: &[OpenFeedRun],
    packets: &[(Job, Vec<Step>)],
    workflows: &FeedWorkflows,
    at: DateTime<Utc>,
) -> Result<Option<serde_json::Value>, JobsError> {
    let mut passed = Vec::new();
    let counted = builder_runs(runs, stations);
    let places = crate::station_tree::ClaimPlaces::of(stations);
    for constraint in constraints {
        let counted = counted
            .as_ref()
            .map_err(|why| unread_claim(constraint, why.join("; ")))?;
        let limit = constraint
            .feed_limit
            .ok_or_else(|| unread_claim(constraint, "no limit"))?;
        let inside = if constraint.id.is_some() {
            crate::station_tree::subtree(stations, &[], &constraint.name)
                .map_err(|why| unread_claim(constraint, why))?
                .into_iter()
                .flat_map(|node| node.station.id.into_iter().chain([node.station.name]))
                .collect::<BTreeSet<_>>()
        } else {
            BTreeSet::new()
        };
        let mut members = Vec::new();
        for (job, steps) in packets {
            let steps = crate::agent_spec::resolved_steps(steps, workflows.active.get(&job.kind));
            if constraint.predicate.matches(job, &steps) {
                members.push(job);
            } else if !inside.is_empty() {
                let protocol = workflows
                    .pinned
                    .get(&(job.kind.clone(), job.workflow_version))
                    .ok_or_else(|| {
                        unread_claim(
                            constraint,
                            format!("packet {} has no readable pinned workflow", job.id),
                        )
                    })?;
                let claimed = || places.claimed(stations, protocol, job, &steps).into();
                if crate::station_queue::matches_addresses(&inside, protocol, &steps, claimed) {
                    members.push(job);
                }
            }
        }
        let builders = counted
            .iter()
            .filter(|run| {
                stations
                    .iter()
                    .any(|row| row.name == run.station && row.feeds.contains(&constraint.name))
            })
            .count();
        let count = builders + measure_depth(members).counted;
        let claim = feeding_claim(claiming, packets, runs, &constraint.name);
        match judge_feed_claim(Some(count), limit, claim) {
            ClaimFeedVerdict::Room => {}
            ClaimFeedVerdict::UrgentPass => passed.push(serde_json::json!({
                "feed": constraint.name,
                "count": count,
                "limit": limit,
            })),
            ClaimFeedVerdict::Full | ClaimFeedVerdict::Unread => {
                // Name what the urgent build waits on: the pass in hand.
                let held = match claim {
                    FeedingClaim::UrgentBuild {
                        pass_outstanding: Some(true),
                    } => pass_held_by(
                        runs.iter().filter(|run| run.id != claiming.id),
                        &constraint.name,
                    )
                    .map(|run| format!("; run {} holds its one urgent pass", run.id))
                    .unwrap_or_default(),
                    _ => String::new(),
                };
                return Err(JobsError::FeedRefused(FeedRefusal {
                    feed: constraint.name.clone(),
                    reason: FeedRefusal::FULL,
                    count: Some(count),
                    limit: Some(limit),
                    why: format!(
                        "builder feed `{}` is full: {count} of {limit}{held}",
                        constraint.name
                    ),
                }));
            }
        }
    }
    Ok((!passed.is_empty()).then(|| {
        serde_json::json!({
            "at": at,
            "packet": meta(claiming, RUN_PACKET),
            "feeds": passed,
        })
    }))
}

/// `constraint`'s feed, or None when its row declares no limit. `stations`
/// are the active rows, `runs` every open `agent-run` packet with its steps,
/// `depth` the load row's own members and `owed` every held car the yard
/// reads owed a repair, each an error when it was not read.
pub fn read(
    constraint: &StationSpec,
    stations: &[StationSpec],
    runs: &Result<Vec<OpenFeedRun>, String>,
    depth: Result<&[&(Job, Vec<Step>)], String>,
    owed: &Result<Vec<OwedRepair>, String>,
    read_at: DateTime<Utc>,
) -> Option<FeedReading> {
    let limit = constraint.feed_limit?;
    let fed_by: Vec<String> = stations
        .iter()
        .filter(|s| s.feeds.contains(&constraint.name))
        .map(|s| s.name.clone())
        .collect();
    let mut unread = Vec::new();
    let counted = match runs {
        Ok(runs) => builder_runs(runs, stations).map(|runs| {
            runs.into_iter()
                .filter(|r| fed_by.contains(&r.station))
                .collect::<Vec<_>>()
        }),
        Err(why) => Err(vec![format!("the runs could not be read: {why}")]),
    }
    .map_err(|why| unread.extend(why))
    .ok();
    let members = depth
        .map_err(|why| unread.push(format!("the depth could not be read: {why}")))
        .ok();
    // A repair in hand is counted where it stands, once: the items the
    // counted runs build, and the branches the depth gates.
    let building: BTreeSet<&str> = match (runs, &counted) {
        (Ok(all), Some(counted)) => all
            .iter()
            .filter(|run| counted.iter().any(|r| r.run == run.id.to_string()))
            .filter_map(|run| run.packet.as_deref())
            .collect(),
        _ => BTreeSet::new(),
    };
    let gating: BTreeSet<&str> = members
        .iter()
        .flat_map(|m| m.iter())
        .filter_map(|(job, _)| meta(job, "branch"))
        .collect();
    let owed_repairs = owed
        .as_ref()
        .map(|cars| {
            cars.iter()
                .filter(|c| !c.item.as_deref().is_some_and(|i| building.contains(i)))
                .filter(|c| !c.branch.as_deref().is_some_and(|b| gating.contains(b)))
                .cloned()
                .collect::<Vec<_>>()
        })
        .map_err(|why| unread.push(format!("the held cars could not be read: {why}")))
        .ok();
    let measured = members.map(|members| measure_depth(members.iter().map(|(job, _)| job)));
    let trains_and_main = measured.as_ref().map(|depth| depth.trains_and_main);
    let depth = measured.map(|depth| depth.counted);
    // The owed cars are named, never counted (6e5570d0). Their read still
    // gates the answer: a held-car read that failed is said, not guessed.
    let count = match (&counted, depth, &owed_repairs) {
        (Some(runs), Some(d), Some(_)) => Some(runs.len() + d),
        _ => None,
    };
    Some(FeedReading {
        limit,
        count,
        room: count.map(|n| usize::try_from(limit).unwrap_or(0).saturating_sub(n)),
        may_start: match judge_feed_claim(count, limit, FeedingClaim::Build) {
            ClaimFeedVerdict::Unread => None,
            ClaimFeedVerdict::Room | ClaimFeedVerdict::UrgentPass => Some(true),
            ClaimFeedVerdict::Full => Some(false),
        },
        fed_by,
        runs: counted,
        depth,
        depth_read: format!("GET /api/stations/{}/queue", constraint.name),
        owed_repairs,
        trains_and_main,
        // The claim door's own reading of the pass (backlog 2aa092a6),
        // over the same runs it would read.
        urgent_pass: runs.as_ref().ok().map(|runs| UrgentPass {
            held_by: pass_held_by(runs, &constraint.name).map(|run| run.id.to_string()),
        }),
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

    fn read(
        constraint: &StationSpec,
        stations: &[StationSpec],
        runs: &Result<Vec<(Job, Vec<Step>)>, String>,
        depth: Result<&[&(Job, Vec<Step>)], String>,
        owed: &Result<Vec<OwedRepair>, String>,
        read_at: DateTime<Utc>,
    ) -> Option<FeedReading> {
        let runs = runs
            .as_ref()
            .map(|rows| {
                rows.iter()
                    .map(|(job, steps)| OpenFeedRun::from_rows(job, steps))
                    .collect()
            })
            .map_err(Clone::clone);
        super::read(constraint, stations, &runs, depth, owed, read_at)
    }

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

    /// A builder run building `item` at `station`, as `boss dispatch`
    /// writes the run's `packet` (read off run 463168fb, 2026-12-05).
    fn building_item(station: &str, item: &str) -> (Job, Vec<Step>) {
        let (mut job, steps) = building(station);
        job.metadata["packet"] = json!(item);
        (job, steps)
    }

    /// An open gate-run on `branch`: one member of the gates' depth.
    fn gate_run(branch: &str) -> (Job, Vec<Step>) {
        let mut job = Job::new(
            "gate-run",
            Subject::new("custom", "bosspipeline"),
            "gate run",
            "emp-david",
            Priority::Standard,
            at().date_naive(),
        );
        job.metadata = json!({ "branch": branch });
        (job, vec![])
    }

    fn gate_runs(n: usize) -> Vec<(Job, Vec<Step>)> {
        (0..n)
            .map(|i| gate_run(&format!("fix/gated-{i}")))
            .collect()
    }

    /// A held car the yard reads owed a repair.
    fn owed(car: &str, item: &str, branch: &str) -> OwedRepair {
        OwedRepair {
            car: car.into(),
            item: Some(item.into()),
            branch: Some(branch.into()),
        }
    }

    fn gates_with(
        runs: Vec<(Job, Vec<Step>)>,
        depth: &[(Job, Vec<Step>)],
        held: Result<Vec<OwedRepair>, String>,
    ) -> FeedReading {
        let rows = rows();
        let members: Vec<&(Job, Vec<Step>)> = depth.iter().collect();
        read(&rows[0], &rows, &Ok(runs), Ok(&members), &held, at()).expect("gates declares a limit")
    }

    fn gates(runs: Vec<(Job, Vec<Step>)>, depth: usize) -> FeedReading {
        gates_with(runs, &gate_runs(depth), Ok(vec![]))
    }

    #[test]
    fn conflicting_building_steps_never_read_as_room() {
        let (job, mut steps) = run(json!("builder"), StepStatus::Ready, "build");
        let mut active = Step::new(job.id, "task", "Other building step", 3);
        active.spec_slug = Some(BUILDING_SLUG.into());
        active.status = StepStatus::Active;
        active.metadata = json!({ (TOKEN_KEY): claim(&job.id, &active, "build") });
        steps.push(active);

        for steps in [steps.clone(), steps.into_iter().rev().collect()] {
            let reading = gates(vec![(job.clone(), steps)], 5);
            assert_eq!(
                (reading.count, reading.room, reading.may_start),
                (None, None, None)
            );
            assert!(
                reading
                    .unread
                    .iter()
                    .any(|reason| reason.contains("multiple `building` steps")),
                "{reading:?}"
            );
        }
    }

    /// Backlog 6e5570d0, David's decision_20261207T1805Z: an owed repair
    /// holds NO place; it is offered first in the build queue
    /// (`station_queue::order_owed_first`). Measured 2026-12-07 17:57Z:
    /// the feed read 7 of 6 (3 building, 2 at the gates, 2 owed a repair:
    /// 82cea0a5, whose repair was another car's review, and 6be613ad,
    /// which nobody held) while Codex held no build and a bay stood
    /// empty. The owed cars are named, never counted.
    #[test]
    fn the_cars_owed_a_repair_are_named_and_hold_no_place() {
        let runs = vec![
            building_item("build", "item-a"),
            building_item("build", "item-b"),
            building_item("build", "item-c"),
        ];
        let held = vec![
            owed("car-82cea0a5", "item-1", "fix/one"),
            owed("car-6be613ad", "item-2", "fix/two"),
        ];
        let r = gates_with(runs, &gate_runs(2), Ok(held.clone()));
        assert_eq!(
            (r.count, r.room, r.may_start),
            (Some(5), Some(1), Some(true))
        );
        assert_eq!(r.owed_repairs, Some(held));
        assert_eq!(
            (r.runs.map(|r| r.len()), r.depth, r.unread.len()),
            (Some(3), Some(2), 0)
        );
        assert_eq!(
            FEED_PARTS.as_slice(),
            ["building", "at the gates"].as_slice()
        );
        assert_eq!(OWED_PART, "owed a repair");
    }

    /// A repair in hand is ONE car, counted where it stands: its item
    /// building at a feeding station, or its branch re-gated in the depth.
    /// So the repair takes the room its car already held. Measured
    /// 2026-12-05 10:40Z: held car be1c3c3d read owed a repair while its
    /// branch stood in a bay (gate-run 678c2ef0).
    #[test]
    fn a_repair_in_hand_is_counted_once_where_it_stands() {
        let depth = vec![gate_run("fix/regated"), gate_run("fix/other")];
        let runs = vec![
            building_item("build", "item-building"),
            // Not a counted run: a reviewer's run on the same item, and a
            // builder not yet building. Neither holds the repair.
            {
                let (mut job, steps) = run(json!("reviewer"), StepStatus::Active, "build");
                job.metadata["packet"] = json!("item-waiting");
                (job, steps)
            },
            {
                let (mut job, steps) = run(json!("builder"), StepStatus::Ready, "build");
                job.metadata["packet"] = json!("item-waiting");
                (job, steps)
            },
        ];
        let held = vec![
            owed("car-building", "item-building", "fix/building"),
            owed("car-regated", "item-regated", "fix/regated"),
            owed("car-waiting", "item-waiting", "fix/waiting"),
        ];
        let r = gates_with(runs, &depth, Ok(held));
        assert_eq!(
            r.owed_repairs,
            Some(vec![owed("car-waiting", "item-waiting", "fix/waiting")])
        );
        // Named, not counted: one run and two at the gates.
        assert_eq!(r.count, Some(1 + 2), "{r:?}");
    }

    /// A train's own gate-run (`metadata.train_gate`, design 128b5496).
    fn train_gate(train: &str) -> (Job, Vec<Step>) {
        let (mut job, steps) = gate_run(&format!("train/{train}"));
        job.metadata["train_gate"] = json!(true);
        job.metadata["train"] = json!(train);
        (job, steps)
    }

    /// Main's full gate-run (`metadata.main_gate`, backlog 77596188).
    fn main_gate() -> (Job, Vec<Step>) {
        let (mut job, steps) = gate_run("main");
        job.metadata[crate::full_gate_on_main::MARK] = json!(true);
        (job, steps)
    }

    /// Backlog 6e5570d0, the title's other half. David answered design
    /// dbe69786 q1-train-main-in-feed on 2026-12-08 14:49Z: "No: count only
    /// car gates (running and waiting) plus builds in progress against the
    /// limit; trains and main still occupy bays, which the bay count
    /// already limits". Measured 2026-12-08 ~23:10Z: the feed read 6 of 6,
    /// room 0, may_start false, with one builder run in it. A train's gate
    /// and main's full gate carry no builder's car, so no builder can make
    /// them leave sooner; they are named beside the count, never in it.
    #[test]
    fn train_and_main_gates_are_named_beside_the_count_and_hold_no_place() {
        let depth = vec![
            gate_run("fix/a-car"),
            gate_run("fix/another-car"),
            train_gate("20261208-2209"),
            main_gate(),
        ];
        let r = gates_with(vec![building("build")], &depth, Ok(vec![]));
        assert_eq!(
            (r.count, r.room, r.may_start, r.depth),
            (Some(1 + 2), Some(3), Some(true), Some(2)),
            "{r:?}"
        );
        assert_eq!(r.trains_and_main, Some(2), "{r:?}");

        // Only trains and main: nothing counted at the gates.
        let r = gates_with(vec![], &[train_gate("t"), main_gate()], Ok(vec![]));
        assert_eq!(
            (r.count, r.depth, r.trains_and_main),
            (Some(0), Some(0), Some(2))
        );

        // The depth unread: the parts beside it are unread too.
        let rows = rows();
        let r = read(
            &rows[0],
            &rows,
            &Ok(vec![]),
            Err("scoped".into()),
            &Ok(vec![]),
            at(),
        )
        .expect("a limit");
        assert_eq!((r.count, r.depth, r.trains_and_main), (None, None, None));
    }

    /// A payload from a server older than this car names no trains and
    /// main beside the count: it reads as unread, never as none.
    #[test]
    fn an_older_payload_reads_its_trains_and_main_as_unread() {
        let mut wire = serde_json::to_value(gates(vec![], 2)).expect("serializes");
        assert_eq!(wire["trains_and_main"], json!(0));
        wire.as_object_mut()
            .expect("an object")
            .remove("trains_and_main");
        let old: FeedReading = serde_json::from_value(wire).expect("an older payload reads");
        assert_eq!(old.trains_and_main, None);
    }

    #[test]
    fn only_gate_runs_can_hold_a_train_or_main_exclusion() {
        let (mut queued, steps) = train_gate("t");
        queued.kind = "ship-a-change".into();
        queued.metadata[crate::full_gate_on_main::MARK] = json!(true);
        let mut depth = gate_runs(5);
        depth.extend([(queued, steps), train_gate("t"), main_gate()]);

        let r = gates_with(vec![], &depth, Ok(vec![]));
        assert_eq!(
            (r.count, r.depth, r.trains_and_main, r.may_start),
            (Some(6), Some(6), Some(2), Some(false)),
            "{r:?}"
        );
    }

    /// A builder run whose report names no car and whose worker was
    /// retired, its `building` still active: the finish record and the
    /// retirement in the shapes `boss dispatch --report` writes (read off
    /// run 42374b50, 2026-12-08, with the null branch run e30d795b carried).
    fn reported_without_a_car(station: &str) -> (Job, Vec<Step>) {
        let (mut job, steps) = building_item(station, "item-3869107c");
        job.metadata["finish_record"] = json!({
            "actor_id": "agent-claude", "branch": null,
            "finished_at": "2026-12-07T15:04:30.000Z", "run_id": job.id,
        });
        job.metadata["worker_retirement"] = json!({
            "retirement": { "state": "local execution retired" },
        });
        (job, steps)
    }

    /// Backlog 6e5570d0. Review dc74673a (2026-12-08) refused the
    /// inference car 8f09853e first built, that a run whose report names no
    /// car and whose worker is retired has finished. `--report` writes
    /// both keys in one act, and the record's branch stays null until the
    /// gate hand-off writes it, so the pair is also a builder that
    /// reported before handing its car on. Measured on the 2000 newest
    /// closed runs: 78 carried the pair, and two then handed off and
    /// gated green, dc18e5ce 7m12s later and 770bb2d9 1m23s later.
    /// Uncounted, each was counted nowhere in that window (not a run, its
    /// gate-run not filed yet), so the feed read room at a full gate. The
    /// run holds its place until its `building` ends: the hand-off
    /// (`handed`; the gate's depth carries it from there), or `delivered`
    /// / `refused` for a run that ships no car. One whose work stops
    /// renewing it lapses through 740b25b2's leases, not through a guess
    /// here.
    #[test]
    fn a_reported_run_with_no_car_holds_its_place_until_building_ends() {
        // Reported, worker retired, not yet handed off: still building.
        let reported = reported_without_a_car("build");
        let id = reported.0.id.to_string();
        let r = gates(vec![building("build"), reported], 1);
        assert_eq!(
            (r.count, r.room, r.may_start),
            (Some(3), Some(3), Some(true)),
            "{r:?}"
        );
        assert!(
            r.runs.expect("read").iter().any(|run| run.run == id),
            "the reported run is counted where it stands"
        );

        // `building` ended: the run is no longer counted, and the gate
        // the hand-off filed is the one place it holds.
        let (job, mut steps) = reported_without_a_car("build");
        steps[0].status = StepStatus::Completed;
        let r = gates(vec![(job, steps)], 2);
        assert_eq!(r.count, Some(2), "{r:?}");

        // Its shape decides nothing ahead of the unread paths: a run in
        // it that records no profile makes the answer unread.
        let (mut job, steps) = reported_without_a_car("build");
        job.metadata["profile"] = Value::Null;
        let r = gates(vec![(job, steps)], 1);
        assert_eq!((r.count, r.may_start), (None, None), "{r:?}");
        assert_eq!(r.unread.len(), 1, "{:?}", r.unread);
    }

    /// The held cars unread: the answer is unread, never the count of the
    /// parts that were read.
    #[test]
    fn unread_held_cars_make_the_answer_unread() {
        let r = gates_with(
            vec![building("build")],
            &gate_runs(1),
            Err("reviewer run 5eed5eed could not be read".into()),
        );
        assert_eq!((r.count, r.room, r.may_start), (None, None, None));
        assert_eq!((r.owed_repairs, r.depth), (None, Some(1)));
        assert_eq!(
            r.unread,
            ["the held cars could not be read: reviewer run 5eed5eed could not be read"]
        );
    }

    /// A payload from a server older than f70c4726 names no held cars: the
    /// list reads as unread, never as none owed. Its count is still read,
    /// since an owed car holds no place in it (6e5570d0).
    #[test]
    fn an_older_payload_reads_its_held_cars_as_unread() {
        let mut wire = serde_json::to_value(gates(vec![], 2)).expect("serializes");
        assert_eq!(wire["owed_repairs"], json!([]));
        wire.as_object_mut()
            .expect("an object")
            .remove("owed_repairs");
        let old: FeedReading = serde_json::from_value(wire).expect("an older payload reads");
        assert_eq!(old.owed_repairs, None);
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

    #[test]
    fn only_an_urgent_new_build_can_pass_a_full_feed_once() {
        let full = Some(6);
        for claim in [
            FeedingClaim::Build,
            FeedingClaim::Repair,
            FeedingClaim::UrgentBuild {
                pass_outstanding: Some(true),
            },
            FeedingClaim::UrgentBuild {
                pass_outstanding: None,
            },
        ] {
            assert_eq!(judge_feed_claim(full, 6, claim), ClaimFeedVerdict::Full);
        }
        assert_eq!(
            judge_feed_claim(
                full,
                6,
                FeedingClaim::UrgentBuild {
                    pass_outstanding: Some(false),
                },
            ),
            ClaimFeedVerdict::UrgentPass
        );
    }

    #[test]
    fn room_and_an_unread_feed_do_not_spend_an_urgent_pass() {
        let urgent = FeedingClaim::UrgentBuild {
            pass_outstanding: Some(false),
        };
        assert_eq!(judge_feed_claim(Some(5), 6, urgent), ClaimFeedVerdict::Room);
        assert_eq!(judge_feed_claim(None, 6, urgent), ClaimFeedVerdict::Unread);
        assert_eq!(
            judge_feed_claim(None, 6, FeedingClaim::Repair),
            ClaimFeedVerdict::Unread
        );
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
        let nine = gate_runs(9);
        let members: Vec<&(Job, Vec<Step>)> = nine.iter().collect();
        assert_eq!(
            read(
                &rows[1],
                &rows,
                &Ok(vec![]),
                Ok(&members),
                &Ok(vec![]),
                at()
            ),
            None
        );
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
        let two = gate_runs(2);
        let members: Vec<&(Job, Vec<Step>)> = two.iter().collect();
        let r = read(&rows[0], &rows, &runs, Ok(&members), &Ok(vec![]), at()).expect("a limit");
        assert_eq!((r.count, r.room, r.may_start), (None, None, None));
        assert_eq!(r.unread, ["the runs could not be read: storage: dark"]);
        let r = read(
            &rows[0],
            &rows,
            &Ok(vec![building("build")]),
            Err("scoped".into()),
            &Ok(vec![]),
            at(),
        )
        .expect("a limit");
        assert_eq!((r.count, r.depth), (None, None));
        assert_eq!(r.unread, ["the depth could not be read: scoped"]);
    }

    /// An open item at `priority`, the source packet of a builder run.
    fn item(priority: Priority) -> Job {
        Job::new(
            "backlog-item",
            Subject::new("custom", "bosspipeline"),
            "an item",
            "emp-david",
            priority,
            at().date_naive(),
        )
    }

    /// A builder run about to claim its building for `item`.
    fn claiming(item: &Job) -> Job {
        let (mut job, _) = run(json!("builder"), StepStatus::Ready, "build");
        job.metadata["packet"] = json!(item.id.to_string());
        job
    }

    /// A run whose building claim took the urgent pass through `gates`.
    fn passing(building: StepStatus, verdict: Option<StepStatus>) -> OpenFeedRun {
        let (job, mut steps) = run(json!("builder"), building, "build");
        steps[0].metadata[FEED_PASS_KEY] =
            json!({"feeds": [{"feed": "gates", "count": 6, "limit": 6}]});
        if let Some(status) = verdict {
            let mut step = Step::new(job.id, "task", "verdict", 3);
            step.spec_slug = Some(VERDICT_SLUG.into());
            step.status = status;
            steps.push(step);
        }
        OpenFeedRun::from_rows(&job, &steps)
    }

    // 09bf454d Q3 at the claim door (review a60f68f4 F1): the pass is in
    // hand from its building claim through its gate's verdict.
    #[test]
    fn an_urgent_pass_is_held_from_its_building_claim_through_its_verdict() {
        use StepStatus::*;
        for (building, verdict, held) in [
            (Active, Some(Pending), true),
            (Completed, Some(Ready), true),
            (Completed, Some(Active), true),
            (Completed, Some(Completed), false),
            (Completed, None, false),
            (Ready, Some(Pending), false),
        ] {
            let run = passing(building, verdict);
            assert_eq!(
                pass_held_by([&run], "gates").is_some(),
                held,
                "{building:?} {verdict:?}"
            );
        }
        assert!(pass_held_by([&passing(Active, None)], "review").is_none());
    }

    /// Backlog 2aa092a6: the served feed says who holds its one urgent
    /// pass, by the claim door's own `pass_held_by`, so urgent-first can
    /// judge an urgent build the way the claim will. Free is `held_by:
    /// null`; unread runs, or a server older than the field, serve none.
    #[test]
    fn the_feed_serves_who_holds_its_one_urgent_pass() {
        let free = gates(vec![building("build")], 5);
        assert_eq!(free.urgent_pass, Some(UrgentPass { held_by: None }));

        let (job, mut steps) = building("build");
        steps[0].metadata[FEED_PASS_KEY] =
            json!({"feeds": [{"feed": "gates", "count": 6, "limit": 6}]});
        let holder = job.id.to_string();
        let held = gates(vec![(job, steps)], 5);
        assert_eq!(
            held.urgent_pass,
            Some(UrgentPass {
                held_by: Some(holder)
            })
        );

        let rows = rows();
        let members: Vec<&(Job, Vec<Step>)> = Vec::new();
        let dark = read(
            &rows[0],
            &rows,
            &Err("502 the proxy".into()),
            Ok(&members),
            &Ok(vec![]),
            at(),
        )
        .expect("gates declares a limit");
        assert_eq!(dark.urgent_pass, None);

        let mut older = serde_json::to_value(&held).expect("a reading serializes");
        older
            .as_object_mut()
            .expect("an object")
            .remove("urgent_pass");
        let older: FeedReading = serde_json::from_value(older).expect("an older payload reads");
        assert_eq!(older.urgent_pass, None);
    }

    /// REVIEW 0895a394 F2, through `read` and the claim door: the runs and
    /// the depth read, the held cars not, room standing. `admit_claim`
    /// reads no held cars and admits the urgent build, so urgent-first
    /// does not pass it over.
    #[test]
    fn a_held_cars_read_that_failed_stops_no_urgent_build() {
        let r = gates_with(
            vec![building("build")],
            &gate_runs(1),
            Err("reviewer run 5eed5eed could not be read".into()),
        );
        assert_eq!(r.count, None, "the served count is unread");
        let urgent = item(Priority::Urgent);
        let packets = vec![(urgent.clone(), vec![])];
        let rows = rows();
        let (job, steps) = building("build");
        let runs = [OpenFeedRun::from_rows(&job, &steps)];
        let admitted = admit_claim(
            &claiming(&urgent),
            &[&rows[0]],
            &rows,
            &runs,
            &packets,
            &FeedWorkflows::default(),
            at(),
        );
        assert!(matches!(admitted, Ok(None)), "{admitted:?}");
        assert_eq!(
            crate::urgent_first::stopped_by_the_feed(FEEDING_PROFILE, false, [("gates", &r)]),
            crate::urgent_first::AtTheFeed::Starts
        );
    }

    #[test]
    fn only_an_urgent_source_packet_makes_an_urgent_build_and_a_repair_never_does() {
        let urgent = item(Priority::Urgent);
        let emergency = item(Priority::Emergency);
        let standard = item(Priority::Standard);
        let packets: Vec<(Job, Vec<Step>)> = [&urgent, &emergency, &standard]
            .into_iter()
            .map(|job| (job.clone(), vec![]))
            .collect();
        let free = FeedingClaim::UrgentBuild {
            pass_outstanding: Some(false),
        };
        let judge = |run: &Job, runs: &[OpenFeedRun]| feeding_claim(run, &packets, runs, "gates");
        assert_eq!(judge(&claiming(&urgent), &[]), free);
        assert_eq!(judge(&claiming(&emergency), &[]), free);
        assert_eq!(judge(&claiming(&standard), &[]), FeedingClaim::Build);
        // The run itself is filed standard; a packet not open is no urgency.
        assert_eq!(
            judge(&claiming(&item(Priority::Urgent)), &[]),
            FeedingClaim::Build
        );
        let mut repair = claiming(&urgent);
        repair.metadata["repair"] = json!({"car": "c1"});
        assert_eq!(judge(&repair, &[]), FeedingClaim::Repair);
        assert_eq!(
            judge(&claiming(&urgent), &[passing(StepStatus::Active, None)]),
            FeedingClaim::UrgentBuild {
                pass_outstanding: Some(true),
            }
        );
    }

    #[test]
    fn a_full_feed_passes_one_urgent_build_and_a_limit_of_zero_passes_none() {
        let urgent = item(Priority::Urgent);
        let packets = vec![(urgent.clone(), vec![])];
        let workflows = FeedWorkflows::default();
        let refused = |result: Result<Option<Value>, JobsError>| match result {
            Err(JobsError::FeedRefused(refusal)) => refusal,
            other => panic!("not refused: {other:?}"),
        };
        // The default predicate makes the item itself the one member.
        let mut rows = rows();
        rows[0].feed_limit = Some(1);
        let constraints = vec![&rows[0]];
        let admit = |run: &Job, runs: &[OpenFeedRun]| {
            admit_claim(run, &constraints, &rows, runs, &packets, &workflows, at())
        };
        let pass = admit(&claiming(&urgent), &[])
            .expect("an urgent build passes")
            .expect("and records its pass");
        assert_eq!(
            pass["feeds"],
            json!([{"feed": "gates", "count": 1, "limit": 1}])
        );
        assert_eq!(pass["packet"], json!(urgent.id.to_string()));
        let second = refused(admit(
            &claiming(&urgent),
            &[passing(StepStatus::Active, None)],
        ));
        assert_eq!(second.reason, FeedRefusal::FULL);
        assert!(
            second.why.contains("holds its one urgent pass"),
            "{}",
            second.why
        );
        let standard = item(Priority::Standard);
        refused(admit(&claiming(&standard), &[]));

        let mut zero = self::rows();
        zero[0].feed_limit = Some(0);
        let constraints = vec![&zero[0]];
        let none = admit_claim(
            &claiming(&urgent),
            &constraints,
            &zero,
            &[],
            &packets,
            &workflows,
            at(),
        );
        assert_eq!(refused(none).limit, Some(0), "838bb6ee: zero stops all");
    }
}
