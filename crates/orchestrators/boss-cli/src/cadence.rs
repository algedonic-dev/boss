//! `boss train cadence` — the conductor's cadence as protocol data.
//!
//! The train's scheduling knowledge used to live in two systemd
//! timers (06:00/18:00 boarding, 10-minute reconcile) — outside the
//! system, invisible to the log, changeable only by an operator with
//! sudo. Per the protocol-cadence decision in docs/architecture-decisions.md (David, 2026-08-12,
//! bacca14e: "We want every protocol internalized so we can measure,
//! experiment, and update"), the schedule is now rows in the
//! `cadence_rules` registry (114-cadence-rules.sql): each rule names
//! the `boss train` verb it fires, its basis — `wall` (interval),
//! `clock` (times-of-day), `queue-depth` (parked ready cars) — and
//! the basis' parameters. This loop is the executor: each tick it
//! reads boss-clock time (never wall-clock — the no-wallclock lint's
//! invariant), evaluates the active rules, claims a deterministic
//! firing row (`cadence:<name>:<window-stamp>`), and runs the verb
//! as a child of this same binary. systemd is demoted to what an OS
//! is for: keeping this process alive — the cluster's conductor
//! Deployment now (infra/cluster/manifests/boss-conductor.yaml); the
//! host unit boss-train.service was deleted in backlog c440ab8d.
//!
//! ALL OF THAT RIDES `/api/cadence/*` — the jobs API is the loop's
//! one door for rules, last-firings, claims and outcomes
//! (protocol-cadence.md, sequencing step 3; backlog a516f1f1). The
//! loop used to open its own sqlx pool, and BOSS_POSTGRES_URL on the
//! conductor's host named a DIFFERENT database than the system of
//! record — so `/api/cadence/rules/{name}/last-firing` answered
//! `null` ("never fired") for every rule while the loop fired on
//! schedule. One door, one database: the firings the loop records are
//! the firings the operator reads.
//!
//! Exactly-once, restated as data: the firing id is a pure function
//! of (rule, window), so a re-evaluated tick, a restarted loop, or a
//! second cadence instance all compute the same id and the
//! `cadence_firings` primary key dedupes the claim. Catch-up after
//! downtime fires at most the single most-recent missed window per
//! rule — a deliberate no-thundering-backfill choice matching the
//! conductor's one-window-at-a-time cadence (protocol-cadence Q3).
//!
//! **A verb runs beside the loop, never inside it.** Job 9c5871fa
//! (2026-08-13 10:00–10:20Z): a reconcile that deployed took 30+
//! minutes — a core-crate change forces a full workspace rebuild —
//! and because the tick awaited it inline, nothing else fired for
//! that whole window: no later reconcile, no queue-depth evaluation,
//! and no heartbeat. The scheduler went deaf exactly when an operator
//! most wanted to know it was alive. So a firing now spawns its verb
//! as a tracked task (`Runs`) and the tick returns; the task waits on
//! the child, journals the completion line, and merges rc + runtime
//! into the row it already claimed.
//!
//! What replaces the old "one verb at a time" serialization is a
//! guard scoped to what actually needs it: **one in-flight run per
//! rule**. A rule whose previous firing is still going skips its next
//! window loudly (`<rule> still running (<n>s) — not re-firing`) and
//! claims nothing. DIFFERENT rules may overlap on purpose — the
//! conductor's flock is the arbiter of whether two verbs can really
//! proceed, and leaving is the correct outcome for a loser that will
//! get another turn. A second lock in this loop would only re-implement
//! it worse.
//!
//! What that reading missed, and cost ten hours on 2026-09-10
//! (4860aff8): a loser only "gets another turn" if it can eventually
//! WIN. The 60-second board holds the flock 12–14s in the consist
//! check; the 10-minute reconcile fires a second later, lost 55 times
//! in a row, and every merge, arrival report, stall check and branch
//! sweep stopped for nine hours. The flock is still the arbiter — it
//! now gives a starvable phase a bounded wait rather than an immediate
//! exit (`train::lock_wait_budget`), and records a pass that waited its
//! whole budget as a NONZERO rc so a starved loop stops reading as a
//! 0-second success in this loop's own firing rows.

#[path = "cadence_observations.rs"]
pub(crate) mod observations;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, bail};
use boss_clock_client::{ClockClient, ReqwestClockClient};
use boss_jobs::board_decision::BoardDecision;
use boss_jobs::cadence::{CadenceRuleRow, ClaimResult, FiringOutcome, LastFiring, NewFiring};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Timelike, Utc};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::train;
use boss_core::calendar::{BusinessCalendar, Cadence, fires_on_with_calendar};

/// The `boss train` verbs a cadence rule may fire — the same set the
/// CLI exposes. Pinned here so a hand-edited registry row cannot make
/// the loop spawn arbitrary arguments. `refresh` is the dock's own pass
/// (design 42279fb2, rule `train-dock-refresh`). ONE list since backlog
/// be459ab9 (2026-09-29): the registry's own check (`boss_jobs::cadence::
/// check_rule`) reads the same const, and the adapters-agree suite holds
/// it equal to the table's verb CHECK both ways;
/// `every_conductor_verb_is_one_the_table_accepts` still reads the
/// migration text.
const VERBS: &[&str] = &boss_jobs::cadence::CONDUCTOR_VERBS;

/// How far a calendar rule looks back for its most recent elapsed
/// firing day. Comfortably covers a month, so monthly rules resolve;
/// beyond that a rule that has not fired is simply waiting, and an
/// unbounded search would walk the calendar on every tick forever for
/// a rule anchored in the future.
const MAX_LOOKBACK_DAYS: u32 = 40;

/// What a rule fires. Two BOUNDED shapes, never arbitrary argv.
///
/// WHY THIS EXISTS. `cadence_rules` is a live, editable table and the
/// loader says so — "the registry is editable data". But until
/// 2026-08-28 every rule could only ever run `boss train <verb>`, so
/// the schedule was data and the thing being scheduled was not. All
/// three rules on record drove the conductor, and no other protocol
/// could be put on a schedule without a deploy.
///
/// That is the leak CLAUDE.md names: "a protocol that cannot be
/// replaced without a deploy has leaked into the substrate, and that
/// leak is the defect to hunt." The clock belongs in the substrate;
/// *what to run* is the operating model and belongs in data.
///
/// THE ALLOWLIST STAYS, in a different shape. The point of pinning
/// `VERBS` was that a hand-edited row must not spawn arbitrary
/// arguments — so `OpenPacket` does not spawn a process at all. It
/// files a packet through the jobs API, which means policy and the
/// audit log see it like any other write, and the worst a bad row can
/// do is name a workflow kind that does not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// `boss train <verb>` — the conductor's verbs, allowlisted.
    Train(String),
    /// Open a packet of this workflow kind. Written `open:<kind>`.
    OpenPacket(String),
}

/// Read a registry row's `verb` column into what it will actually do.
///
/// Refuses rather than guesses, and the refusal names both shapes —
/// a row is edited by a person, and "unknown verb" without the
/// alternatives is the kind of message that sends someone to the source.
// The verbs that put a train on the track — `board` and `run` — are
// ONE definition in boss_jobs::cadence (634a475b): the yard reads it to
// tell a boarding clock window from a clock row that opens a packet,
// and this loop reads it for serialization and idle-firing outcomes.
// Serialization holds exactly these — a reconcile or a packet-open never
// needs a clear track, and holding them would be a second, wrong
// cooldown.
pub(crate) use boss_jobs::cadence::departs_a_train;

/// The outcome code recorded for a departing board that RAN CLEANLY yet
/// boarded nothing — an idle firing. Negative on purpose, like
/// `run_verb`'s `-1` "could not start": the recorded `rc` is the loop's
/// assessment of the firing's effect, not only the child's raw exit
/// code, and no real process exit is negative. `due_window` reads it as
/// "did no work" via the same `rc != 0` release the failed-firing case
/// already takes.
pub(crate) const IDLE_BOARD_RC: i32 = -2;
/// A clean child explicitly refused boarding; it was not idle.
pub(crate) const HELD_BOARD_RC: i32 = -3;

#[cfg(test)]
mod contention_regression {
    use super::*;

    #[test]
    fn a_held_board_is_not_an_idle_firing_even_if_a_child_returns_zero() {
        let held = BoardDecision::Held {
            reason: "conductor lock held by refresh pid 42".into(),
        };
        assert_ne!(recorded_rc("board", 0, false, Some(&held)), IDLE_BOARD_RC);
        let empty = BoardDecision::NoBoardableCar {
            reason: "empty dock".into(),
        };
        assert_eq!(recorded_rc("board", 0, false, Some(&empty)), IDLE_BOARD_RC);
    }
}

/// Queue movement is a fallback for a child without its board decision.
/// A train removes ready cars, but so does a hold; concurrent admissions
/// can hide a departure. The child's recorded decision takes precedence.
pub(crate) fn board_reduced_the_dock(before: u32, after: u32) -> bool {
    after < before
}

/// Where a departing firing's board decision is handed back from the
/// child (`train::BOARD_DECISION_FILE_ENV`): under the temp dir, keyed on
/// the firing and on this loop's uid and pid (`own_temp::own_temp_path`),
/// so two loops, two accounts or two firings never share a file.
fn decision_path(firing_id: &str) -> std::path::PathBuf {
    let safe: String = firing_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    crate::own_temp::own_temp_path(&format!("boss-board-decision-{safe}"))
}

/// Read and remove the decision a child left at `path` — `None` when it
/// left none or one that does not parse.
fn read_decision(path: &std::path::Path) -> Option<BoardDecision> {
    let text = std::fs::read_to_string(path).ok();
    let _ = std::fs::remove_file(path);
    serde_json::from_str(&text?).ok()
}

/// PURE: the decision a firing records (backlog 96f02540). The board's
/// own when it wrote one; for a departing verb that exited non-zero
/// without one, a HELD naming the exit, because a board that died is a
/// board that did not board, and silence there would let the yard say
/// "nothing holds it"; nothing for any other verb, or for a clean exit
/// that decided nothing (a dry run).
pub(crate) fn firing_decision(
    verb: &str,
    process_rc: i32,
    recorded: Option<BoardDecision>,
) -> Option<BoardDecision> {
    if !departs_a_train(verb) {
        return None;
    }
    recorded.or_else(|| {
        (process_rc != 0).then(|| BoardDecision::Held {
            reason: format!(
                "`boss train {verb}` exited {process_rc} before it recorded a decision — the \
                 conductor's journal names why"
            ),
        })
    })
}

/// What the loop RECORDS as a firing's `rc`. The child's exit code
/// verbatim except that a zero-exit explicit HELD is `HELD_BOARD_RC`,
/// and a zero-exit board that had no boardable car is `IDLE_BOARD_RC`. The
/// queue-depth cooldown does not hold it and a car that parks moments
/// later boards at the next tick instead of waiting out the window. A
/// board that DID board keeps `rc = 0` and starts the cooldown — the
/// anti-thrash guard is untouched.
pub(crate) fn recorded_rc(
    verb: &str,
    process_rc: i32,
    boarded_a_car: bool,
    decision: Option<&BoardDecision>,
) -> i32 {
    // A refusal is a decision, never an idle firing (30590b0d).
    if departs_a_train(verb)
        && process_rc == 0
        && matches!(decision, Some(BoardDecision::Held { .. }))
    {
        return HELD_BOARD_RC;
    }
    // 5b392fd4: the 2026-10-14 06:57 firing recorded no boardable car
    // beside rc=0. A queue fall or unreadable fallback can hide that
    // no-departure fact and burn the cooldown; the child's record wins.
    let boarded_a_car = match decision {
        Some(BoardDecision::Boarded { .. }) => true,
        Some(BoardDecision::Held { .. } | BoardDecision::NoBoardableCar { .. }) => false,
        None => boarded_a_car,
    };
    if departs_a_train(verb) && process_rc == 0 && !boarded_a_car {
        IDLE_BOARD_RC
    } else {
        process_rc
    }
}

pub(crate) fn parse_action(verb: &str) -> Result<Action> {
    if let Some(kind) = verb.strip_prefix("open:") {
        let kind = kind.trim();
        if kind.is_empty() {
            bail!(
                "verb \"open:\" names no workflow kind — write open:<kind>, e.g. open:protocol-retro"
            );
        }
        // Kinds are kebab-case by convention everywhere in the
        // registry. Pinning that here keeps the value safe to put in a
        // URL query and a JSON body without escaping games.
        if !kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            bail!(
                "workflow kind {kind:?} is not kebab-case (lowercase, digits, hyphens). \
                 This value goes into a query string and a JSON body; a kind that needs \
                 escaping is a kind that is wrong."
            );
        }
        return Ok(Action::OpenPacket(kind.to_string()));
    }
    if !VERBS.contains(&verb) {
        bail!(
            "unknown verb {verb:?}. A rule fires either a conductor verb ({}) or \
             `open:<kind>` to file a packet.",
            VERBS.join(" | ")
        );
    }
    Ok(Action::Train(verb.to_string()))
}

/// The packet a scheduled rule files.
///
/// Deliberately the SAME SHAPE `infra/boss-maintenance-wrap.sh` has
/// filed since the maintenance family existed — subject `infra/<kind>`,
/// the bootstrap admin as owner, one packet per day. Two mechanisms
/// filing the same kind with different shapes would be a fact living
/// twice (CLAUDE.md §9a), and the wrapper's shape is the one with
/// months of packets behind it.
pub(crate) fn packet_body(kind: &str, rule: &str, now: DateTime<Utc>) -> Value {
    json!({
        "kind": kind,
        "subject": {"subject_kind": "custom", "id": format!("infra/{kind}")},
        "title": format!("{kind} — {}", now.format("%Y-%m-%d")),
        "owner_id": "emp-bootstrap-admin",
        "priority": "standard",
        "status": "open",
        // trigger_kind/trigger_name is the convention the registry
        // already uses for "who opened this", so a scheduled packet is
        // attributable to its rule rather than to a mystery actor.
        "metadata": {"trigger_kind": "cadence", "trigger_name": rule, "chore": kind},
        "tags": ["cadence"],
    })
}

fn log(msg: impl std::fmt::Display) {
    println!("cadence: {msg}");
}

// ---------------------------------------------------------------------------
// Rules — the registry rows, typed.
// ---------------------------------------------------------------------------

/// One active cadence rule: fire `verb` on `basis`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CadenceRule {
    pub name: String,
    /// A `boss train` verb (`VERBS`), or `open:<kind>`.
    pub verb: String,
    pub basis: Basis,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Basis {
    /// Fire once per `every_minutes` bucket, buckets anchored at
    /// midnight UTC of the current boss-clock day.
    Wall { every_minutes: u32 },
    /// Fire once per time-of-day window (UTC), e.g. 06:00 and 18:00.
    Clock { at: Vec<NaiveTime> },
    /// Fire when the dock holds at least `min_depth` parked ready
    /// cars, at most once per `cooldown_minutes`.
    QueueDepth {
        min_depth: u32,
        cooldown_minutes: u32,
    },
    /// Fire on the days a CALENDAR recurrence selects, at `at`.
    ///
    /// The recurrence and its business-day handling are
    /// `boss_core::calendar`'s (design a02b01e0) — this basis owns only
    /// "which day, and at what time", never a second definition of what
    /// "weekly" means. Before it existed a week was inexpressible here:
    /// `Clock` fires every day, and `Wall` re-anchors at midnight so
    /// 10080 minutes floors to zero and fires daily too.
    Calendar {
        cadence: Cadence,
        anchor: NaiveDate,
        at: NaiveTime,
        /// Absent = every day is a business day. Per-schedule and not
        /// global, because deferring maintenance to the next working
        /// day is right and deferring a ten-minute reconcile is not.
        business_calendar: Option<BusinessCalendar>,
    },
}

impl Basis {
    fn as_str(&self) -> &'static str {
        match self {
            Basis::Wall { .. } => "wall",
            Basis::Clock { .. } => "clock",
            Basis::QueueDepth { .. } => "queue-depth",
            Basis::Calendar { .. } => "calendar",
        }
    }
}

// What evaluation compares a candidate window against is
// `boss_jobs::cadence::LastFiring` — the WIRE type, imported rather
// than restated. The loop reads it from the same surface an operator
// does, so a second local definition would be a fact living twice.

// ---------------------------------------------------------------------------
// Evaluation — pure functions of (rule, boss-clock now, last firing,
// dock depth). No I/O; the whole cadence semantic is testable here.
// ---------------------------------------------------------------------------

/// Minute-resolution window stamp — the deterministic half of a
/// firing id. Two evaluations of the same window always agree.
pub(crate) fn window_stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%MZ").to_string()
}

/// `cadence:<rule>:<window-stamp>` — the exactly-once key
/// (protocol-cadence Q3).
pub(crate) fn firing_id(rule: &str, window: DateTime<Utc>) -> String {
    format!("cadence:{rule}:{}", window_stamp(window))
}

/// Evaluate one rule against boss-clock `now`: `Some(window)` means
/// the rule is due for that window and no firing for it is recorded
/// yet. `dock_depth` is the parked-ready-car count when the tick
/// probed it (`None` = not probed or probe failed — queue-depth
/// rules hold rather than fire blind). `last_boarding` is when the newest
/// train on record was opened (`read_last_boarding`), handed in only for
/// a departing queue-depth rule whose last claim recorded no outcome;
/// `None` everywhere else, and when that record could not be read.
pub(crate) fn due_window(
    rule: &CadenceRule,
    now: DateTime<Utc>,
    last: Option<&LastFiring>,
    dock_depth: Option<u32>,
    last_boarding: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    let window = match &rule.basis {
        Basis::Wall { every_minutes } => {
            // The bucket of `now` on the interval grid anchored at
            // midnight UTC of the boss-clock day. Older elapsed
            // buckets never fire — catch-up is one window at most.
            let every = i64::from(*every_minutes);
            if every == 0 {
                return None;
            }
            let midnight = now.date_naive().and_hms_opt(0, 0, 0)?.and_utc();
            let elapsed_min = (now - midnight).num_minutes();
            midnight + Duration::minutes((elapsed_min / every) * every)
        }
        Basis::Clock { at } => {
            // The most recent elapsed time-of-day window: today's
            // where already reached, else yesterday's. Anything
            // older was missed and stays missed — no backfill.
            let today = now.date_naive();
            let yesterday = today.pred_opt()?;
            at.iter()
                .map(|t| {
                    let w = today.and_time(*t).and_utc();
                    if w <= now {
                        w
                    } else {
                        yesterday.and_time(*t).and_utc()
                    }
                })
                .filter(|w| *w <= now)
                .max()?
        }
        Basis::Calendar {
            cadence,
            anchor,
            at,
            business_calendar,
        } => {
            // The most recent elapsed firing day, at `at`. Same shape as
            // Clock — "today's window if reached, else the previous
            // one" — except which days qualify is the calendar's
            // decision, not every day.
            //
            // BOUNDED LOOK-BACK, not "search until found". A rule whose
            // anchor is in the future, or an annual rule ten months
            // from its day, must not walk the calendar forever on every
            // tick. MAX_LOOKBACK_DAYS covers a month comfortably; past
            // that the honest answer is "no elapsed window", and the
            // rule simply waits. Catch-up is at most one window, which
            // matches every other basis here.
            let today = now.date_naive();
            let mut day = today;
            let mut found = None;
            for _ in 0..=MAX_LOOKBACK_DAYS {
                if fires_on_with_calendar(*cadence, *anchor, business_calendar.as_ref(), day) {
                    let w = day.and_time(*at).and_utc();
                    if w <= now {
                        found = Some(w);
                        break;
                    }
                }
                day = day.pred_opt()?;
            }
            found?
        }
        Basis::QueueDepth {
            min_depth,
            cooldown_minutes,
        } => {
            // Hold below the threshold, and hold when depth is
            // unknown — a failed probe must never board a train.
            if dock_depth? < *min_depth {
                return None;
            }
            // The cooldown is the re-fire guard: a dock that stays
            // deep (cars skipped on conflicts) re-fires at most once
            // per cooldown instead of every tick.
            //
            // It guards a firing that DID WORK — a board that boarded a
            // car. A firing that boarded nothing has nothing to re-fire
            // against, so holding the window only postpones useful work.
            // Two ways a firing boards nothing, both released here:
            //
            //   - It FAILED (rc != 0). 2026-09-04: a board fired against
            //     a conductor whose clone was broken, exited rc=1 in 0s,
            //     and left a threshold-met dock parked the full two hours
            //     behind a conductor healthy again within minutes.
            //
            //   - It RAN CLEANLY but was IDLE (rc == IDLE_BOARD_RC). The
            //     dock met the threshold at probe time, but by the time
            //     boarding ran nothing was genuinely boardable — a car
            //     held or branch-missing between the two. 2026-09-06: an
            //     idle board burned the full 45-minute cooldown, and four
            //     green cars that parked minutes later waited it out. The
            //     loop records that boarded-nothing outcome as
            //     IDLE_BOARD_RC (see `recorded_rc`), which is `!= 0` and
            //     so releases here by the same test as a failure.
            //
            // `rc == None` is deliberately held, not released: no outcome
            // recorded means the run is still in flight or was cut off
            // mid-verb, and re-firing under it would double-board. Only a
            // KNOWN boarded-nothing outcome opens the window early.
            //
            // WHAT IT IS HELD FROM (backlog a940e83b). A claim with no
            // outcome says a verb STARTED, not that a train left, and the
            // cooldown is "at most one boarding per cooldown". So where
            // the last boarding on record is in hand, that claim holds
            // from the BOARDING — the one it opened, or the one before it
            // when it opened none — and not from its own claim time. Read
            // from the claim, every landing cost the next car a second
            // cooldown: the board that fires as the track clears is the
            // one the landing's own converge cuts off
            // (`needs_the_boarding_record`). Without the record the claim
            // holds from itself, as it did before.
            // A declared zero cooldown disables only this elapsed-time
            // hold, including after a cut-off claim. Per-minute claim
            // identity, live track refusal and the conductor's process
            // lock still prevent duplicate boarding; `running` below
            // also holds a verb this loop has not reaped.
            //
            // TWIN, NOT YET MOVED: `boss_jobs::yard::boarding_hold` states
            // "cooldown — M min left" from the depth rule's last claim
            // alone. For a cut-off claim it now over-states the wait until
            // this loop's next tick replaces the claim — a minute or two
            // per landing, where it used to be right about a wrong half
            // hour. The yard has no train openings in that function's
            // inputs; handing it one is its own car.
            let last_did_no_work = last.is_some_and(|l| l.rc.is_some_and(|rc| rc != 0));
            let held_from =
                last.filter(|_| !last_did_no_work)
                    .map(|l| match (l.rc, last_boarding) {
                        (None, Some(boarding)) => boarding,
                        _ => l.fired_at,
                    });
            if held_from.is_some_and(|t| now - t < Duration::minutes(i64::from(*cooldown_minutes)))
            {
                return None;
            }
            // The window is the evaluation minute — deterministic,
            // so two instances in the same minute claim one id.
            now.with_second(0)?.with_nanosecond(0)?
        }
    };
    // Fired already? The recorded id for this rule + window says so —
    // across ticks, restarts, and instances alike.
    if last.is_some_and(|l| l.firing_id == firing_id(&rule.name, window)) {
        return None;
    }
    Some(window)
}

/// One run this loop spawned and has not yet reaped: which rule it
/// belongs to, and how long it has been going. Plain data because
/// both readers — the per-rule guard and the heartbeat — are pure
/// functions of it, testable without a child process or a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunSnapshot {
    pub rule: String,
    pub elapsed: std::time::Duration,
}

/// What a tick decided about one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Not due this tick.
    Hold,
    /// Due for this window: claim it, then spawn the verb.
    Fire(DateTime<Utc>),
    /// Due, but this rule's previous firing is still running. One
    /// in-flight run per rule — skip the window, claim nothing, say
    /// so in the journal. The elapsed time is the run's, not the
    /// window's: it is the number an operator wants.
    StillRunning(std::time::Duration),
    /// Due, and this rule would depart a train, but one is already on
    /// the track (that many open pr-train packets are still before
    /// their merge). The window is NOT claimed: the moment the track
    /// clears — the previous train merges, arrives OR cancels — the
    /// next tick fires against the dock as it stands. Single-track
    /// railway (a8c6773b), for the merge only: a merged train waiting
    /// to converge holds nothing (`train::holds_the_track`).
    TrackOccupied(u32),
    /// Due, would depart a train, and the track could not be read. A
    /// failed probe never boards — the same rule the dock probe keeps.
    TrackUnknown,
}

/// The whole per-tick scheduling decision for one rule, as a pure
/// function of (rule, boss-clock now, last firing, dock depth, open
/// trains, what this loop already has in flight).
///
/// `open_trains` is the track: how many open pr-train packets are still
/// before their merge (`probe_open_trains`). It gates only the verbs
/// that depart a train, and it gates them BEFORE the window is claimed,
/// so a held boarding leaves no firing behind and no cooldown starts
/// from the hold. That is the
/// difference between "the next train departs when the previous one
/// lands" and "the next train departs 45 minutes after we noticed the
/// previous one had not landed yet". Two trains on one main is a
/// stale-base merge and a double deploy; before this nothing checked.
pub(crate) fn decide(
    rule: &CadenceRule,
    now: DateTime<Utc>,
    last: Option<&LastFiring>,
    dock_depth: Option<u32>,
    open_trains: Option<u32>,
    running: &[RunSnapshot],
    last_boarding: Option<DateTime<Utc>>,
) -> Decision {
    let Some(window) = due_window(rule, now, last, dock_depth, last_boarding) else {
        return Decision::Hold;
    };
    if departs_a_train(&rule.verb) {
        match open_trains {
            None => return Decision::TrackUnknown,
            Some(n) if n > 0 => return Decision::TrackOccupied(n),
            Some(_) => {}
        }
    }
    // Per rule, deliberately: a long reconcile must not gag the
    // boarding window or the queue-depth board. Overlap between
    // rules is the conductor's flock to arbitrate, not this loop's.
    match running.iter().find(|r| r.rule == rule.name) {
        Some(run) => Decision::StillRunning(run.elapsed),
        None => Decision::Fire(window),
    }
}

/// Whole elapsed seconds — the one conversion the completion line,
/// the still-running line, the heartbeat, and the firing row's
/// `runtime_secs` all read, so none of them can disagree.
pub(crate) fn runtime_secs(elapsed: std::time::Duration) -> u64 {
    elapsed.as_secs()
}

/// `<rule> verb=<verb> rc=<n> in <t>s` — a firing's obituary,
/// journalled by the spawned task with its true elapsed time.
pub(crate) fn completion_line(rule: &str, verb: &str, rc: i32, runtime_secs: u64) -> String {
    format!("{rule} verb={verb} rc={rc} in {runtime_secs}s")
}

/// The held-track line: a due departure that waits for the previous
/// train. Journalled every tick it holds, because a boarding that
/// silently does not happen is indistinguishable from a dead loop.
pub(crate) fn track_occupied_line(rule: &str, open_trains: u32) -> String {
    let s = if open_trains == 1 { "" } else { "s" };
    format!("{rule} held — track occupied ({open_trains} open train{s}) — departs when it clears")
}

/// The blind-track line: the departure holds because the track could
/// not be read, and says which probe failed rather than boarding anyway.
pub(crate) fn track_unknown_line(rule: &str) -> String {
    format!("{rule} held — open-train probe failed, not departing blind")
}

/// The skipped-window line. A window that does not fire must say why;
/// silence here would look exactly like the deafness this fixes.
pub(crate) fn still_running_line(rule: &str, elapsed: std::time::Duration) -> String {
    format!(
        "{rule} still running ({}s) — not re-firing",
        runtime_secs(elapsed)
    )
}

/// `<rule> <n>s, ...` — in-flight work, named and aged.
fn running_list(running: &[RunSnapshot]) -> String {
    running
        .iter()
        .map(|r| format!("{} {}s", r.rule, runtime_secs(r.elapsed)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The heartbeat: one line every N ticks saying the loop is alive,
/// what it is waiting for, and — the point of this fix — what it is
/// currently running. A 30-minute deploy now prints heartbeats
/// throughout instead of 30 minutes of silence.
pub(crate) fn heartbeat_line(
    tick_n: u64,
    rules: usize,
    next_due: Option<DateTime<Utc>>,
    running: &[RunSnapshot],
) -> String {
    let due = next_due.map_or_else(|| "?".to_string(), window_stamp);
    let work = if running.is_empty() {
        String::new()
    } else {
        format!(", running: {}", running_list(running))
    };
    format!("alive (tick {tick_n}, {rules} rules, next due {due}{work})")
}

/// The soonest scheduled window strictly after `now` across the
/// rules — the heartbeat's "next due". Wall rules promise their next
/// grid bucket; clock rules today's next time-of-day or tomorrow's
/// first; queue-depth rules fire on dock state, not on time, and
/// promise nothing. None when no rule carries a schedule.
pub(crate) fn next_due(rules: &[CadenceRule], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    rules
        .iter()
        .filter_map(|rule| match &rule.basis {
            Basis::Wall { every_minutes } => {
                let every = i64::from(*every_minutes);
                if every == 0 {
                    return None;
                }
                let midnight = now.date_naive().and_hms_opt(0, 0, 0)?.and_utc();
                let elapsed_min = (now - midnight).num_minutes();
                Some(midnight + Duration::minutes((elapsed_min / every + 1) * every))
            }
            Basis::Clock { at } => {
                let today = now.date_naive();
                let tomorrow = today.succ_opt()?;
                at.iter()
                    .map(|t| {
                        let w = today.and_time(*t).and_utc();
                        if w > now {
                            w
                        } else {
                            tomorrow.and_time(*t).and_utc()
                        }
                    })
                    .min()
            }
            Basis::Calendar {
                cadence,
                anchor,
                at,
                business_calendar,
            } => {
                // The NEXT firing day at or after today whose window is
                // still ahead. Same bounded walk as `due_window`, in
                // the other direction — the heartbeat's "next due" is a
                // convenience, so a rule with nothing in range reports
                // None rather than guessing.
                let mut day = now.date_naive();
                for _ in 0..=MAX_LOOKBACK_DAYS {
                    if fires_on_with_calendar(*cadence, *anchor, business_calendar.as_ref(), day) {
                        let w = day.and_time(*at).and_utc();
                        if w > now {
                            return Some(w);
                        }
                    }
                    day = day.succ_opt()?;
                }
                None
            }
            // A queue-depth rule has no clock: it fires when the dock
            // fills, which no schedule can predict.
            Basis::QueueDepth { .. } => None,
        })
        .min()
}

/// Parse the registry's `at_times` JSONB (`["06:00","18:00"]`) into
/// times-of-day. Rejects empty lists and non-"HH:MM" entries loudly —
/// a rule that cannot be read must be skipped visibly, not fire never
/// and silently.
pub(crate) fn parse_at_times(v: &Value) -> Result<Vec<NaiveTime>> {
    let arr = v
        .as_array()
        .ok_or_else(|| anyhow!("at_times must be a JSON array"))?;
    if arr.is_empty() {
        bail!("at_times must name at least one time");
    }
    arr.iter()
        .map(|e| {
            let s = e
                .as_str()
                .ok_or_else(|| anyhow!("at_times entries are \"HH:MM\" strings"))?;
            NaiveTime::parse_from_str(s, "%H:%M")
                .with_context(|| format!("parsing at_times entry {s:?}"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Registry + measurement I/O — the four cadence calls, over the jobs
// API's /api/cadence/* door (protocol-cadence.md, sequencing step 3).
//
// The loop used to open its own sqlx pool here, and that pool was a
// recorded defect: BOSS_POSTGRES_URL on the conductor's host is NOT
// the database behind the system of record, so every firing the loop
// recorded was invisible to /api/cadence/rules/{name}/last-firing —
// the surface answered "never fired" for every rule while the loop
// fired on schedule (backlog a516f1f1; 123-cadence-registry-
// reconcile.sql measured the same split for rules: 244 firing rows
// local, 0 on the cluster). One door, one database: what the loop
// obeys is what the operator reads. Timestamps are still bound from
// boss-clock time — the API stores the caller's fired_at, never NOW().
// ---------------------------------------------------------------------------

/// The jobs API base the whole loop talks to — rules, firings and the
/// dock probe alike. **Unset is a refusal, not a default.** A default
/// that is right on one host and silently wrong on another is exactly
/// how the old pool's firings spent weeks invisible to the last-firing
/// surface; a loop that cannot reach the right instance must reach
/// none. The box that really does schedule against its local stack
/// says so explicitly in its unit drop-in.
fn jobs_base() -> Result<String> {
    let raw = std::env::var("BOSS_JOBS_URL").unwrap_or_default();
    let base = raw.trim().trim_end_matches('/');
    if base.is_empty() {
        bail!(
            "BOSS_JOBS_URL is unset, so there is no system of record to schedule against. \
             Refusing rather than defaulting: the loop's rules and firings must live in the \
             database operators read, and a local fallback is how every cadence firing spent \
             weeks answering `null` from /api/cadence/rules/{{name}}/last-firing. Set it in \
             the boss-train unit drop-in (jobs-sor.conf), e.g. \
             BOSS_JOBS_URL=http://10.20.0.34:7900."
        );
    }
    Ok(base.to_string())
}

fn rule_from_row(row: &CadenceRuleRow) -> Result<CadenceRule> {
    // Validate at LOAD, not at fire. A malformed row is skipped loudly
    // every tick (see `load_rules`); discovering it only when the rule
    // is due would hide a typo until the moment it matters.
    parse_action(&row.verb)?;
    let basis = &row.basis;
    let positive = |field: &str, v: Option<i32>| -> Result<u32> {
        v.ok_or_else(|| anyhow!("{field} is required for basis {basis:?}"))?
            .try_into()
            .with_context(|| format!("{field} must be positive"))
    };
    let basis = match row.basis.as_str() {
        "wall" => Basis::Wall {
            every_minutes: positive("every_minutes", row.every_minutes)?,
        },
        "clock" => {
            let at = row
                .at_times
                .as_ref()
                .ok_or_else(|| anyhow!("at_times is required for basis \"clock\""))?;
            Basis::Clock {
                at: parse_at_times(at)?,
            }
        }
        "queue-depth" => Basis::QueueDepth {
            min_depth: positive("min_dock_depth", row.min_dock_depth)?,
            cooldown_minutes: positive("cooldown_minutes", row.cooldown_minutes)?,
        },
        "calendar" => {
            let raw = row
                .cadence
                .as_deref()
                .ok_or_else(|| anyhow!("cadence is required for basis \"calendar\""))?;
            // Parsed by boss_core::calendar, not re-implemented here —
            // the whole point of the move (design a02b01e0) is that
            // "weekly" has one definition in this tree.
            let cadence = Cadence::parse(raw)
                .ok_or_else(|| anyhow!("unknown cadence {raw:?} — see boss_core::calendar"))?;
            let anchor = row
                .anchor_date
                .ok_or_else(|| anyhow!("anchor_date is required for basis \"calendar\""))?;
            let at = row
                .at_times
                .as_ref()
                .ok_or_else(|| anyhow!("at_times is required for basis \"calendar\""))?;
            let times = parse_at_times(at)?;
            // The DB check pins exactly one, but a reader that trusts a
            // constraint it cannot see is how a silent wrong-window bug
            // gets in: a weekly rule with two times is a clock rule
            // that was mislabelled.
            let [at] = times[..] else {
                bail!(
                    "basis \"calendar\" takes exactly one time-of-day, got {} — the cadence \
                     chooses the DAYS and at_times chooses WHEN on them",
                    times.len()
                );
            };
            // BUSINESS CALENDARS ARE NOT RESOLVABLE HERE YET, and this
            // REFUSES rather than pretending.
            //
            // The column exists because design a02b01e0 Q3 decided the
            // calendar is per-schedule, and the firing math already
            // takes an Option<&BusinessCalendar>. What is missing is the
            // resolution from a CODE ("us-banking") to the closed days,
            // which lives in the calendar service — and this loop must
            // not acquire a network dependency to decide whether to
            // fire, or a scheduler stops scheduling when another service
            // is down.
            //
            // Constructing an empty BusinessCalendar from the code would
            // compile and be WORSE than refusing: a rule naming a
            // calendar would fire on every holiday while its row claimed
            // otherwise. A silent half-feature is the failure this same
            // car found in the verb CHECK an hour earlier.
            if let Some(code) = &row.business_calendar {
                bail!(
                    "business_calendar {code:?} cannot be resolved by the cadence loop yet — \
                     the code-to-closed-days lookup lives in the calendar service, and this \
                     loop deliberately holds no dependency on it. Leave the column NULL until \
                     that resolution exists; a rule that names a calendar it cannot read would \
                     fire on holidays while claiming not to."
                );
            }
            Basis::Calendar {
                cadence,
                anchor,
                at,
                business_calendar: None,
            }
        }
        other => bail!("unknown basis {other:?}"),
    };
    Ok(CadenceRule {
        name: row.name.clone(),
        verb: row.verb.clone(),
        basis,
    })
}

async fn load_rules(
    http: &crate::machine_http::MachineClient,
    base: &str,
) -> Result<Vec<CadenceRule>> {
    // EVERY COLUMN rule_from_row READS MUST BE SERVED. The columns
    // live behind the API now (PgCadence::active_rules carries the
    // widening scar: the calendar basis landed without its columns
    // being selected, and the loop skipped protocol-retro-daily on
    // every tick — the rule was in the table the whole time).
    let v = api(http, reqwest::Method::GET, base, "/api/cadence/rules", None)
        .await
        .context("loading cadence rules")?
        .unwrap_or(Value::Null);
    let rows: Vec<CadenceRuleRow> =
        serde_json::from_value(v).context("parsing /api/cadence/rules")?;
    let mut out = Vec::new();
    for row in &rows {
        match rule_from_row(row) {
            Ok(rule) => out.push(rule),
            // A malformed row is skipped LOUDLY every tick, not
            // dropped once at startup: the registry is editable data.
            Err(e) => log(format!("skipping unreadable rule {}: {e:#}", row.name)),
        }
    }
    Ok(out)
}

async fn last_firing(
    http: &crate::machine_http::MachineClient,
    base: &str,
    rule: &str,
) -> Result<Option<LastFiring>> {
    // The endpoint answers `null` for "never fired" — an ANSWER, not
    // an absence: it means every window is a candidate.
    let v = api(
        http,
        reqwest::Method::GET,
        base,
        &format!("/api/cadence/rules/{rule}/last-firing"),
        None,
    )
    .await
    .context("reading the last cadence firing")?;
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            serde_json::from_value(v).context("parsing the last cadence firing")?,
        )),
    }
}

/// Claim a firing id. `false` = the window was already claimed (a
/// concurrent instance, or a re-run after a crash mid-verb) — the
/// caller must not run the verb. Exactly-once still rests on the
/// firing_id primary key; the API reports a losing claim as 200 +
/// `{"claimed": false}` so a race never looks like a failure.
async fn claim_firing(
    http: &crate::machine_http::MachineClient,
    base: &str,
    id: &str,
    rule: &CadenceRule,
    now: DateTime<Utc>,
    dock_depth: Option<u32>,
) -> Result<bool> {
    let detail = match (&rule.basis, dock_depth) {
        (Basis::QueueDepth { .. }, Some(d)) => json!({"dock_depth": d}),
        _ => json!({}),
    };
    let new = NewFiring {
        firing_id: id.to_string(),
        rule_name: rule.name.clone(),
        verb: rule.verb.clone(),
        basis: rule.basis.as_str().to_string(),
        fired_at: now, // boss-clock time, bound — never the DB's wallclock
        detail,
    };
    let v = api(
        http,
        reqwest::Method::POST,
        base,
        "/api/cadence/firings",
        Some(&serde_json::to_value(&new)?),
    )
    .await
    .context("claiming the cadence firing")?
    .ok_or_else(|| anyhow!("POST /api/cadence/firings returned no body"))?;
    let res: ClaimResult = serde_json::from_value(v).context("parsing the claim result")?;
    Ok(res.claimed)
}

/// Merge the verb's outcome into the firing row — the runtime and
/// exit code are what make "what did the cadence cost" a query, and a
/// board's decision is what the yard states (backlog 96f02540).
async fn record_outcome(
    http: &crate::machine_http::MachineClient,
    base: &str,
    id: &str,
    outcome: &FiringOutcome,
) -> Result<()> {
    api(
        http,
        reqwest::Method::POST,
        base,
        &format!("/api/cadence/firings/{id}/outcome"),
        Some(&serde_json::to_value(outcome)?),
    )
    .await
    .context("recording the cadence outcome")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// The jobs-API door itself, and the dock probe — parked ready cars,
// counted with the same predicate boarding itself collects by
// (train::parked_ready).
// ---------------------------------------------------------------------------

/// Every call the loop makes reads the same system of record the
/// conductor does, and the same pod roll hits it: on 2026-08-13 a
/// `Connection refused` here held the queue-depth rules for a tick.
/// Same blip guard, same classifier — journalled in this loop's idiom
/// (`cadence: `). A POST re-sends only on a refused connection
/// (nothing was received); an ambiguous claim is settled by the next
/// tick re-evaluating the window, never by re-sending blind.
async fn api(
    http: &crate::machine_http::MachineClient,
    method: reqwest::Method,
    base: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Option<Value>> {
    train::retrying(
        &train::JOBS_API_RETRY,
        &method,
        path,
        // The cadence loop is not a train and resolves no delivery
        // policy — it decides only WHEN to spawn a verb. Its journal
        // keeps the compiled cause budget, which is the same number the
        // registry seeds; if the loop ever needs to read policy, this is
        // the line that changes.
        crate::delivery_policy::COMPILED_BLIP_CAUSE_BUDGET,
        &|m| log(m),
        || api_once(http, &method, base, path, body),
    )
    .await
}

async fn api_once(
    http: &crate::machine_http::MachineClient,
    method: &reqwest::Method,
    base: &str,
    path: &str,
    body: Option<&Value>,
) -> std::result::Result<Option<Value>, train::ApiFailure> {
    let mut req = http
        .request(method.clone(), format!("{base}{path}"))
        .header("content-type", "application/json")
        .header("x-boss-user", train::boss_user());
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| train::ApiFailure::transport(e, format!("{method} {path}")))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| {
        train::ApiFailure::transport(e, format!("reading {method} {path} response"))
    })?;
    if !status.is_success() {
        return Err(train::ApiFailure {
            kind: train::Failure::Http(status.as_u16()),
            cause: anyhow!("{method} {path}: HTTP {status}: {}", text.trim()),
        });
    }
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| train::ApiFailure {
            kind: train::Failure::Malformed,
            cause: anyhow::Error::new(e).context(format!("parsing {method} {path} response")),
        })
}

pub(crate) async fn probe_dock_depth(
    http: &crate::machine_http::MachineClient,
    base: &str,
) -> Result<u32> {
    // Every open car, not just page one. A limit is not a filter: the
    // dock builds past a page (in-flight + parked + landed-but-unclosed
    // residue), and a page-one read under-counts it, so the depth-driven
    // board never fires exactly when the backlog most needs draining.
    let listed = train::list_all_pages(|offset| async move {
        api(
            http,
            reqwest::Method::GET,
            base,
            &format!("/api/jobs?kind=ship-a-change&status=open&limit=100&offset={offset}"),
            None,
        )
        .await
    })
    .await?;
    let mut depth = 0u32;
    for j in listed {
        let Some(id) = j.get("id").and_then(Value::as_str) else {
            continue;
        };
        let job = api(
            http,
            reqwest::Method::GET,
            base,
            &format!("/api/jobs/{id}"),
            None,
        )
        .await?
        .ok_or_else(|| anyhow!("job {id} came back empty"))?;
        // A car on a red dock re-gate the dock is still RETRYING cannot
        // board, so it fires no train (backlog 2fccbfd6; review of car
        // 5eb1967e, M2). A GARAGED one still counts (the re-review, A):
        // the dock no longer re-gates it, so a board is the only way a
        // window of it reaches the needs-human refusal and the stall alarm.
        // NOT once per cooldown: a board that boards nothing releases the
        // cooldown (`recorded_rc`, an idle firing), so while the garaged
        // car stands the board fires every tick and departs nothing. That
        // costs a dock walk and a journal line, and no packet — the stall
        // alarm deduplicates by staying open (round-2 re-review of car
        // 5eb1967e, N3). Asked HERE, not in `parked_ready`:
        // the conductor's dock walk must still reach such a car, or its
        // retry would never fire.
        let retrying = job
            .get("metadata")
            .and_then(boss_jobs::dock_red::regate_red)
            .is_some_and(|r| !r.garaged);
        if train::parked_ready(&job) && !retrying {
            depth += 1;
        }
    }
    Ok(depth)
}

/// How many trains hold the track: open pr-train packets still BEFORE
/// their merge (`train::holds_the_track`). A merged train waiting to
/// deploy or converge is open but holds nothing — the next consist
/// merges on top of its content and converges it by ancestry; counting
/// it deadlocked delivery twice on 2026-09-07 (f3796323), the fix-forward
/// car held out by the very train it would have converged.
///
/// Read across every page, not off `total`: the predicate needs each
/// row's `steps` (the list enriches them), and the one pre-merge train
/// that matters may sit behind merged ones — a limit is not a filter.
/// The paginator errors on a body without `total`, never reads it as
/// zero — zero is what a wrong deployment answers.
async fn probe_open_trains(http: &crate::machine_http::MachineClient, base: &str) -> Result<u32> {
    let listed = train::list_all_pages(|offset| async move {
        api(
            http,
            reqwest::Method::GET,
            base,
            &format!(
                "/api/jobs?kind=pr-train&status=open&limit={}&offset={offset}",
                train::PAGE_LIMIT
            ),
            None,
        )
        .await
    })
    .await?;
    Ok(track_holders(&listed))
}

/// What the loop learned about the last boarding on record, for one rule
/// on one tick.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BoardingRead {
    /// The rule's cooldown does not need it this tick: not a departing
    /// queue-depth rule, its last claim has an outcome (or it never
    /// fired), or this loop is itself still running that claim.
    NotAsked,
    /// The newest train on record was opened then.
    At(DateTime<Utc>),
    /// It could not be read, or no train is on record. The reason is the
    /// journal's: the claim then holds its cooldown from its own claim
    /// time, which is what every such claim did before a940e83b.
    Unread(String),
}

impl BoardingRead {
    /// What `due_window` is handed: a boarding only when one was READ.
    /// An unread record is `None`, never an old date — an old date would
    /// board on a record nobody read.
    pub(crate) fn in_hand(&self) -> Option<DateTime<Utc>> {
        match self {
            BoardingRead::At(t) => Some(*t),
            BoardingRead::NotAsked | BoardingRead::Unread(_) => None,
        }
    }

    /// The journal line an unread record owes, naming the claim that now
    /// holds from itself; nothing for a read that was made or not needed.
    pub(crate) fn unread_line(&self, rule: &str, last: Option<&LastFiring>) -> Option<String> {
        match (self, last) {
            (BoardingRead::Unread(why), Some(l)) => Some(boarding_unread_line(rule, l, why)),
            _ => None,
        }
    }
}

/// Does this rule's cooldown need the boarding record this tick?
///
/// THE DEFECT (backlog a940e83b, measured 2026-10-07). The cooldown was
/// never kept in memory and never counted from process start: it is read
/// every tick from the rule's last recorded firing, which a restart does
/// not touch. What a restart DOES leave behind is a claim with no
/// outcome. The track clears the minute a train merges, so the board
/// fires within a tick of the merge and spends the next two or three
/// minutes in its consist check; that same merge's converge rolls the
/// conductor pod two to four minutes later, mid-board. The claim stands,
/// its outcome is never written, and `due_window` read "no outcome" as
/// "still in flight — hold a whole cooldown from the claim". Train 19:09
/// merged 20:02:21Z, the pod restarted 20:05:40Z, and the next boarding
/// was 20:36:30Z; train 22:22 merged 23:04:36Z, the claim
/// `cadence:train-board-on-dock-depth:2026-10-07T23:05Z` still reads
/// `rc: null`, the new pod logged "3 car(s) boardable" at 23:07Z, and
/// nothing boarded for the half hour after it.
///
/// So only that case asks: a queue-depth rule whose verb departs a
/// train, whose last claim has no outcome, and which this loop is not
/// itself running (its own in-flight run is the per-rule guard's, and a
/// read per tick for it would buy nothing).
pub(crate) fn needs_the_boarding_record(
    rule: &CadenceRule,
    last: Option<&LastFiring>,
    running: &[RunSnapshot],
) -> bool {
    matches!(rule.basis, Basis::QueueDepth { .. })
        && departs_a_train(&rule.verb)
        && last.is_some_and(|l| l.rc.is_none())
        && !running.iter().any(|r| r.rule == rule.name)
}

/// When a train packet was opened: the `opened_at` column, else the
/// metadata stamp of the same name.
fn train_opened_at(train: &Value) -> Option<DateTime<Utc>> {
    [
        train.get("opened_at"),
        train.get("metadata").and_then(|m| m.get("opened_at")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(|s| DateTime::parse_from_rfc3339(s).ok())
    .map(|t| t.with_timezone(&Utc))
}

/// The pure half of the read: the newest opening among the rows of the
/// list's first page. The list answers newest first (`list_jobs` orders
/// by `opened_on` then `created_at`, pinned on both adapters), so the
/// newest train is on any first page; the maximum is taken rather than
/// row 0 because `created_at` is the database's clock and `opened_at`
/// the boss-clock's, and this must not rest on the two agreeing. A row whose
/// opening cannot be read makes the whole answer unread — a boarding that
/// may be the newest must never be skipped, or the board leaves early.
pub(crate) fn newest_boarding(trains: &[Value]) -> std::result::Result<DateTime<Utc>, String> {
    let mut newest: Option<DateTime<Utc>> = None;
    for t in trains {
        let Some(at) = train_opened_at(t) else {
            let id = t.get("id").and_then(Value::as_str).unwrap_or("?");
            return Err(format!("train {id} carries no readable opened_at"));
        };
        newest = Some(newest.map_or(at, |n| n.max(at)));
    }
    newest.ok_or_else(|| "no train is on record".to_string())
}

/// Read the last boarding on record for a rule that needs it: the newest
/// pr-train packet of ANY status — open, arrived or cancelled, each is a
/// boarding that happened. The record already exists; nothing new is
/// kept (a940e83b). Never an error: an unread record is an answer the
/// caller journals and then holds on.
pub(crate) async fn read_last_boarding(
    http: &crate::machine_http::MachineClient,
    base: &str,
    rule: &CadenceRule,
    last: Option<&LastFiring>,
    running: &[RunSnapshot],
) -> BoardingRead {
    if !needs_the_boarding_record(rule, last, running) {
        return BoardingRead::NotAsked;
    }
    let listed = api(
        http,
        reqwest::Method::GET,
        base,
        "/api/jobs?kind=pr-train&limit=5",
        None,
    )
    .await
    .and_then(train::rows);
    match listed {
        Err(e) => BoardingRead::Unread(format!("{e:#}")),
        Ok(rows) => match newest_boarding(&rows) {
            Ok(at) => BoardingRead::At(at),
            Err(why) => BoardingRead::Unread(why),
        },
    }
}

/// The journal line for a claim that falls back to its own claim time.
pub(crate) fn boarding_unread_line(rule: &str, last: &LastFiring, why: &str) -> String {
    format!(
        "{rule}: claim {} recorded no outcome and the last boarding could not be read ({why}) — \
         holding the cooldown from the claim itself ({}), never boarding on a record not read",
        last.firing_id,
        last.fired_at.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

/// The pure count behind the probe: the open trains that hold the track.
pub(crate) fn track_holders(open_trains: &[Value]) -> u32 {
    let n = open_trains
        .iter()
        .filter(|t| train::holds_the_track(t))
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

// ---------------------------------------------------------------------------
// The executor — evaluate, claim, run the verb, record what happened.
// ---------------------------------------------------------------------------

/// Run one `boss train <verb>` as a child of this same binary and
/// return its exit code. The conductor's own flock makes an overlap
/// with a manually-started run exit clean, and a preflight exit 3
/// lands here as data instead of killing the loop.
///
/// `decision_file` is where a departing verb writes the board's decision
/// (`train::BOARD_DECISION_FILE_ENV`, backlog 96f02540) — handed to the
/// child in its environment, read back by the caller once it exits.
async fn run_verb(
    verb: &str,
    rule: &str,
    now: DateTime<Utc>,
    decision_file: Option<&std::path::Path>,
    observation_file: Option<&std::path::Path>,
) -> Result<i32> {
    match parse_action(verb)? {
        Action::Train(v) => {
            let exe = std::env::current_exe().context("resolving the boss binary path")?;
            let mut cmd = tokio::process::Command::new(exe);
            cmd.args(["train", &v]);
            if let Some(path) = decision_file {
                cmd.env(train::BOARD_DECISION_FILE_ENV, path);
            }
            if let Some(path) = observation_file {
                cmd.env(observations::FILE_ENV, path);
            }
            let status = cmd
                .status()
                .await
                .with_context(|| format!("spawning boss train {v}"))?;
            Ok(status.code().unwrap_or(-1))
        }
        Action::OpenPacket(kind) => open_packet(&kind, rule, now).await,
    }
}

/// File one packet of `kind`, or reuse the open one.
///
/// SINGLE-OPEN, the same contract `boss-maintenance-wrap.sh` keeps: if
/// an open packet of this kind already exists, today's firing does not
/// add a second. A failed run leaves its packet open on purpose — the
/// timer is the executor, the Job is the visibility — and piling up a
/// packet per firing would turn one unfinished chore into a wall of
/// them.
async fn open_packet(kind: &str, rule: &str, now: DateTime<Utc>) -> Result<i32> {
    // WHERE THE PACKET GOES IS NOT A DEFAULT, IT IS A DECISION.
    //
    // `boss-maintenance-wrap.sh` learned this the expensive way: it
    // read `${BOSS_JOBS_URL:-http://127.0.0.1:7900}`, and on a box
    // whose local instance is not the system of record that fallback
    // is a silent redirect. It ran for weeks — the backup,
    // audit-integrity and ledger-replay timers each left 7 packets on
    // boss-gcp's demo instance and ZERO on the cluster, while firing
    // exactly on schedule and passing every check. So: no fallback
    // here either. An unset variable is a refusal.
    let base = std::env::var("BOSS_JOBS_URL").unwrap_or_default();
    if base.trim().is_empty() {
        bail!(
            "BOSS_JOBS_URL is unset, so there is no deployment to file a {kind} packet with. \
             Refusing rather than defaulting: a default here is a silent redirect to whichever \
             instance happens to be local, and that has already cost weeks of packets landing \
             on the wrong one."
        );
    }

    let http = crate::sor_client::machine_client()?;
    // A HARD read: an answer that is not a list refuses rather than
    // reading as "none open", which would file a second packet beside
    // the open one (backlog 7b7e0529).
    let open = crate::train::rows(
        crate::sor_client::api(
            &http,
            reqwest::Method::GET,
            &format!("/api/jobs?kind={kind}&status=open&limit=2"),
            None,
        )
        .await?,
    )?;
    if !open.is_empty() {
        log(format!(
            "{rule}: an open {kind} packet exists — leaving it to be completed rather than \
             filing a second"
        ));
        return Ok(0);
    }

    crate::sor_client::api(
        &http,
        reqwest::Method::POST,
        "/api/jobs",
        Some(packet_body(kind, rule, now)),
    )
    .await?;
    log(format!("{rule}: filed a {kind} packet"));
    Ok(0)
}

/// A spawned verb the loop is still tracking.
struct Run {
    started: Instant,
    handle: JoinHandle<()>,
}

/// The verbs this loop has in flight, at most one per rule. A
/// `BTreeMap` and not a `HashMap` so the heartbeat's "running: ..."
/// reads the same way every time — a journal line that shuffles its
/// own fields is a line operators stop trusting.
#[derive(Default)]
struct Runs {
    inner: BTreeMap<String, Run>,
}

impl Runs {
    /// Adopt a spawned task under `rule`'s guard. `started` comes
    /// from the caller so the heartbeat's elapsed and the firing
    /// row's `runtime_secs` measure from one instant, not two.
    fn track(&mut self, rule: &str, started: Instant, handle: JoinHandle<()>) {
        self.inner.insert(rule.to_string(), Run { started, handle });
    }

    /// Release the guards of runs that have finished. Called at the
    /// top of every tick: a run that ended since the last tick must
    /// not cost its rule an extra window.
    fn reap(&mut self) {
        self.inner.retain(|_, run| !run.handle.is_finished());
    }

    fn snapshot(&self) -> Vec<RunSnapshot> {
        self.inner
            .iter()
            .map(|(rule, run)| RunSnapshot {
                rule: rule.clone(),
                elapsed: run.started.elapsed(),
            })
            .collect()
    }

    /// Wait for the in-flight runs to finish, up to `budget`
    /// (`None` = as long as it takes). Returns whatever is still
    /// running when the budget expires — the loop reports those
    /// rather than pretending they ended.
    async fn drain(&mut self, budget: Option<std::time::Duration>) -> Vec<RunSnapshot> {
        let waiting_since = Instant::now();
        loop {
            self.reap();
            if self.inner.is_empty() {
                return Vec::new();
            }
            if budget.is_some_and(|b| waiting_since.elapsed() >= b) {
                return self.snapshot();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// Spawn a claimed firing's verb beside the loop. The task owns
    /// the whole tail of the firing — waiting on the child, merging
    /// rc + runtime into the claimed row, and journalling the
    /// completion line — so none of it depends on the loop being
    /// free, and the loop is free immediately.
    ///
    /// `dock_depth` is the parked-ready count the firing was claimed
    /// against (queue-depth rules only). It is the "before" the tail
    /// compares a fresh probe against to tell a board that boarded a car
    /// from an idle one — see `recorded_rc`.
    fn spawn_verb(
        &mut self,
        http: &crate::machine_http::MachineClient,
        base: &str,
        rule: &CadenceRule,
        firing_id: String,
        now: DateTime<Utc>,
        dock_depth: Option<u32>,
    ) {
        let http = http.clone();
        let base = base.to_string();
        let name = rule.name.clone();
        let verb = rule.verb.clone();
        let rule_name = rule.name.clone();
        let started = Instant::now();
        // Where a departing verb leaves the board's decision (96f02540):
        // one file per firing, cleared before the run so a stale one from
        // a crashed predecessor is never read as this firing's.
        let decision_file = departs_a_train(&verb).then(|| decision_path(&firing_id));
        if let Some(path) = &decision_file {
            let _ = std::fs::remove_file(path);
        }
        let observation_file = matches!(parse_action(&verb), Ok(Action::Train(_)))
            .then(|| observations::path(&firing_id));
        let handle = tokio::spawn(async move {
            let process_rc = match run_verb(
                &verb,
                &rule_name,
                now,
                decision_file.as_deref(),
                observation_file.as_deref(),
            )
            .await
            {
                Ok(rc) => rc,
                Err(e) => {
                    // The verb never started. Say so, then record it
                    // like any other failure: an unfinished claim with
                    // no rc would look like a loop that lost the run.
                    log(format!("{name} verb={verb} could not start: {e:#}"));
                    -1
                }
            };
            let secs = runtime_secs(started.elapsed());
            let recorded = decision_file.as_deref().and_then(read_decision);
            // Only a child without its decision needs the legacy queue
            // comparison. An unreadable fallback keeps the cooldown.
            let boarded_a_car = if departs_a_train(&verb) && process_rc == 0 && recorded.is_none() {
                match (dock_depth, probe_dock_depth(&http, &base).await) {
                    (Some(before), Ok(after)) => board_reduced_the_dock(before, after),
                    _ => true,
                }
            } else {
                true
            };
            let rc = recorded_rc(&verb, process_rc, boarded_a_car, recorded.as_ref());
            if rc == IDLE_BOARD_RC {
                log(format!(
                    "{name}: board boarded nothing — idle firing, cooldown not held"
                ));
            }
            let captured = observation_file
                .as_deref()
                .map(|path| observations::capture(path, process_rc));
            let outcome = FiringOutcome {
                rc,
                runtime_secs: secs,
                observations: captured
                    .as_ref()
                    .map(|capture| capture.observations.clone()),
                board_decision: firing_decision(&verb, process_rc, recorded),
            };
            if let Some(d) = &outcome.board_decision {
                log(format!("{name}: board decided — {}", d.line()));
            }
            let persisted = match (&observation_file, &captured) {
                (Some(path), Some(capture)) => {
                    observations::persist(&http, &base, &name, &firing_id, &outcome, path, capture)
                        .await
                }
                _ => record_outcome(&http, &base, &firing_id, &outcome).await,
            };
            if let Err(e) = persisted {
                log(format!(
                    "{name}: recording the firing outcome failed; complete observation retained: {e:#}"
                ));
            }
            log(completion_line(&name, &verb, rc, secs));
        });
        self.track(&rule.name, started, handle);
    }
}

/// What a tick saw — fodder for the heartbeat line.
#[derive(Default)]
struct TickSummary {
    rules: usize,
    next_due: Option<DateTime<Utc>>,
}

async fn tick(
    http: &crate::machine_http::MachineClient,
    base: &str,
    clock: &dyn ClockClient,
    dry: bool,
    runs: &mut Runs,
) -> Result<TickSummary> {
    // Boss-clock time is the only "now" in this loop (clock-as-service;
    // the no-wallclock invariant). In the wall-mode production deploy
    // it IS wall time — served by the one authoritative clock.
    let now = clock.now().await.now;
    let rules = load_rules(http, base).await?;
    // Release the guards of runs that finished since the last tick,
    // then read the survivors once — every rule this tick is judged
    // against the same picture of what is in flight.
    runs.reap();
    let running = runs.snapshot();
    // One dock probe per tick, and only when a queue-depth rule is
    // active. A failed probe holds those rules; it never fires blind.
    let mut dock_depth: Option<u32> = None;
    if rules
        .iter()
        .any(|r| matches!(r.basis, Basis::QueueDepth { .. }))
    {
        match probe_dock_depth(http, base).await {
            Ok(d) => dock_depth = Some(d),
            Err(e) => log(format!("dock probe failed — queue-depth rules hold: {e:#}")),
        }
    }
    // The track is read once per tick, and only when a rule could
    // depart a train — a loop with no departing rule never asks.
    let mut open_trains: Option<u32> = None;
    if rules.iter().any(|r| departs_a_train(&r.verb)) {
        match probe_open_trains(http, base).await {
            Ok(n) => open_trains = Some(n),
            Err(e) => log(format!("open-train probe failed — departures hold: {e:#}")),
        }
    }
    for rule in &rules {
        // PER-RULE ISOLATION. Cadence rules are independent; one rule's
        // failed read or claim must not abort the tick and starve every
        // rule behind it in the list — the same "one bad element freezes
        // the batch" shape that froze reconcile for ~8h on 2026-09-06.
        // A failure holds THIS rule for this tick (retried next), exactly
        // like the dock/open-train probes above.
        let last = match last_firing(http, base, &rule.name).await {
            Ok(l) => l,
            Err(e) => {
                log(format!(
                    "cadence: last-firing read failed for {} — rule held this tick: {e:#}",
                    rule.name
                ));
                continue;
            }
        };
        // A claim with no outcome is judged against the boarding ON
        // RECORD, not against its own claim time (backlog a940e83b).
        let boarding = read_last_boarding(http, base, rule, last.as_ref(), &running).await;
        if let Some(line) = boarding.unread_line(&rule.name, last.as_ref()) {
            log(line);
        }
        let window = match decide(
            rule,
            now,
            last.as_ref(),
            dock_depth,
            open_trains,
            &running,
            boarding.in_hand(),
        ) {
            Decision::Hold => continue,
            Decision::StillRunning(elapsed) => {
                log(still_running_line(&rule.name, elapsed));
                continue;
            }
            Decision::TrackOccupied(n) => {
                log(track_occupied_line(&rule.name, n));
                continue;
            }
            Decision::TrackUnknown => {
                log(track_unknown_line(&rule.name));
                continue;
            }
            Decision::Fire(window) => window,
        };
        let id = firing_id(&rule.name, window);
        if dry {
            log(format!(
                "DRY: would fire {} ({id}) verb={}",
                rule.name, rule.verb
            ));
            continue;
        }
        let claimed = match claim_firing(http, base, &id, rule, now, dock_depth).await {
            Ok(c) => c,
            Err(e) => {
                log(format!(
                    "cadence: firing claim failed for {} ({id}) — rule held this tick: {e:#}",
                    rule.name
                ));
                continue;
            }
        };
        if !claimed {
            continue; // someone else holds this window
        }
        let depth_note = match (&rule.basis, dock_depth) {
            (Basis::QueueDepth { .. }, Some(d)) => format!(" dock_depth={d}"),
            _ => String::new(),
        };
        log(format!(
            "fired {} ({id}) verb={} basis={}{depth_note}",
            rule.name,
            rule.verb,
            rule.basis.as_str()
        ));
        // Spawn and move on. The tick that fires a 30-minute deploy
        // ends in milliseconds like any other. `dock_depth` rides along
        // as the "before" the tail probes against to tell an idle board
        // from one that boarded a car.
        runs.spawn_verb(http, base, rule, id, now, dock_depth);
    }
    Ok(TickSummary {
        rules: rules.len(),
        next_due: next_due(&rules, now),
    })
}

/// Stop evaluating and settle up with whatever is in flight. A
/// running verb is a real child process doing real work (a merge, a
/// deploy); the loop owes the journal an honest account of it either
/// way. Wait up to `budget` for it to finish — the common case, since
/// systemd's default `KillMode=control-group` SIGTERMs the child too
/// and it exits promptly — and name whatever outlasts the budget.
async fn shut_down(runs: &mut Runs, signal: &str, budget: std::time::Duration) {
    runs.reap();
    let in_flight = runs.snapshot();
    if in_flight.is_empty() {
        log(format!("{signal} — nothing in flight, leaving"));
        return;
    }
    log(format!(
        "{signal} — waiting up to {}s for {}",
        budget.as_secs(),
        running_list(&in_flight)
    ));
    for left in runs.drain(Some(budget)).await {
        // Its claim stands with no rc: the window is not re-fired,
        // and the missing outcome IS the record that the run was cut
        // short rather than completed.
        log(format!(
            "{signal} — {} still running ({}s), leaving it without an outcome",
            left.rule,
            runtime_secs(left.elapsed)
        ));
    }
}

/// The `boss train cadence` entry: the supervised loop
/// (infra/cluster/manifests/boss-conductor.yaml) or, with `once`, a single
/// evaluated tick for an operator or a test.
pub async fn run(once: bool, dry: bool) -> Result<()> {
    // One address does the loop's whole job — rules, last-firings,
    // claims, outcomes and the dock probe all ride the jobs API
    // (protocol-cadence.md, sequencing step 3). The private sqlx pool
    // that used to live here is gone WITH the split-brain it carried:
    // it wrote firings to whatever database BOSS_POSTGRES_URL named,
    // which on the conductor's host was not the system of record.
    let base = jobs_base()?;
    // Stamps the machine token per request, so a loop that runs for
    // weeks follows a rotation (design 6805c764 car 2, the CLI slice).
    let http = crate::sor_client::machine_client_with(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)),
    )?;
    let clock_url = train::env_or("BOSS_CLOCK_URL", &boss_ports::url("clock"));
    let clock: Arc<dyn ClockClient> = Arc::new(ReqwestClockClient::new(clock_url.clone()));
    let tick_secs: u64 = train::env_or("BOSS_TRAIN_CADENCE_TICK_SECONDS", "60")
        .parse()
        .context("parsing BOSS_TRAIN_CADENCE_TICK_SECONDS")?;
    // The heartbeat cadence: one "alive" line every N ticks (~30 min
    // at the 60s default). Silence must be diagnosable — a hung loop
    // and a quiet loop cannot be allowed to look identical in the
    // journal; this makes "is it hung?" a one-line grep.
    let heartbeat_ticks = train::env_or("BOSS_TRAIN_HEARTBEAT_TICKS", "30")
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(30);
    // How long a SIGTERM waits for an in-flight verb before naming it
    // and leaving. Long enough for a child that got the same SIGTERM
    // to wind down; far short of a full deploy, which no restart
    // should be made to sit through.
    let drain = std::time::Duration::from_secs(
        train::env_or("BOSS_TRAIN_CADENCE_DRAIN_SECONDS", "30")
            .parse::<u64>()
            .unwrap_or(30),
    );
    log(format!(
        "loop starting — rules from {base}/api/cadence/rules, clock at {clock_url}, tick {tick_secs}s{}",
        if dry { ", DRY" } else { "" }
    ));
    let mut runs = Runs::default();
    if once {
        // One evaluated tick — but an operator (or a test) asking for
        // it wants the verb's result, and a detached child would die
        // with this process. Wait it out; only the supervised loop
        // gets to move on while a verb runs.
        let outcome = tick(&http, &base, clock.as_ref(), dry, &mut runs).await;
        runs.drain(None).await;
        return outcome.map(|_| ());
    }
    // THE GATE-END WATCH, beside the loop (backlog 301d6c3b): a gate's
    // verdict is recorded when its gate container ends instead of on the
    // next train-reconcile firing, which cost a median 85 s per gate.
    // Its own task, never a tick's: it runs for the life of this process,
    // and nothing it does can stall a tick or fail the loop. Not in a dry
    // run, which writes nothing, and not for `--once`, which returned
    // above. Reconcile still records every verdict the watch misses.
    let line = Arc::new(train::GateLine::default());
    if !dry {
        tokio::spawn(train::watch_gate_ends(line.clone()));
    }
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;
    let mut int = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .context("installing the SIGINT handler")?;
    let mut tick_n: u64 = 0;
    // The last tick that got as far as reading the registry. A failed
    // tick must not cost the heartbeat its content — "alive" with a
    // stale rule count still beats silence.
    let mut seen = TickSummary::default();
    loop {
        tick_n += 1;
        match tick(&http, &base, clock.as_ref(), dry, &mut runs).await {
            // The loop survives a bad tick — supervision is systemd's
            // job, coordination is this loop's; a transient jobs-api
            // or Postgres outage must not kill the schedule.
            Err(e) => log(format!("tick failed: {e:#}")),
            Ok(summary) => seen = summary,
        }
        if tick_n.is_multiple_of(heartbeat_ticks) {
            // Unconditional: the heartbeat is the aliveness signal,
            // so neither a long verb nor a failing tick may suppress
            // it. That silence is the whole bug being fixed.
            log(heartbeat_line(
                tick_n,
                seen.rules,
                seen.next_due,
                &runs.snapshot(),
            ));
        }
        // The signal handlers are installed once, above, so a signal
        // that arrives mid-tick is still waiting here when the tick
        // ends — it is never dropped for landing at a busy moment.
        tokio::select! {
            () = tokio::time::sleep(std::time::Duration::from_secs(tick_secs)) => {}
            _ = term.recv() => {
                // Held to the exit: a line pass in flight ends, none starts.
                let (_, _line) =
                    tokio::join!(shut_down(&mut runs, "SIGTERM", drain), line.settle(drain));
                return Ok(());
            }
            _ = int.recv() => {
                // Held to the exit: a line pass in flight ends, none starts.
                let (_, _line) =
                    tokio::join!(shut_down(&mut runs, "SIGINT", drain), line.settle(drain));
                return Ok(());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests — the cadence semantics, pinned before the implementation.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// The operator's write verbs — `boss cadence retire <name>` and
// `boss cadence publish <file.toml>` (backlog 13d1fff3, 2026-09-18).
//
// Until this car `cadence_rules` had no write door: a live rule was
// re-versioned only by a migration (refused since the cutover stamp in
// infra/lint/migrations-declare-schema-only.sh) and a retire had no
// path at all — the department-retro car left `protocol-retro-daily`
// redundant and the operator had to retire it "by name" with nothing
// to run. These two verbs front `POST /api/cadence/rules/{name}/retire`
// and `/publish`; they sign as the actor running them (BOSS_ACTOR, or
// the actor file — refused unnamed, never the conductor), and they
// confirm by READING THE LINEAGE BACK, never from the status code
// (`boss job`'s rule: a 2xx is a claim, the row is the fact).
//
// The publish body is the bundle file's own shape, parsed by the seed
// loader (`boss_jobs::seed_loader::load_cadence_rules`) — one
// definition for the seed and the verb, so a file that publishes here
// is a file the seed would land, and vice versa.
// ---------------------------------------------------------------------------

/// The lineage of one rule, for a person: every version with its
/// status, verb, basis and the basis's own columns — what the door's
/// `GET /api/cadence/rules/{name}/versions` holds, rendered oldest
/// first. Pure, so the rendering is pinned without a socket.
pub(crate) fn render_lineage(name: &str, rows: &[Value]) -> String {
    let mut out = format!("{name}\n");
    if rows.is_empty() {
        out.push_str("  (no versions — the registry has never held this name)\n");
        return out;
    }
    let mut sorted: Vec<&Value> = rows.iter().collect();
    sorted.sort_by_key(|r| r.get("version").and_then(Value::as_i64).unwrap_or(0));
    for r in sorted {
        let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
        // The basis's own columns, only those the row carries: TOML
        // has no null and neither does this line.
        let params: Vec<String> = [
            "every_minutes",
            "at_times",
            "min_dock_depth",
            "cooldown_minutes",
            "cadence",
            "anchor_date",
            "business_calendar",
        ]
        .iter()
        .filter_map(|k| {
            r.get(*k)
                .filter(|v| !v.is_null())
                .map(|v| format!("{k}={}", v.to_string().replace('"', "")))
        })
        .collect();
        out.push_str(&format!(
            "  v{:<3} {:<8} {:<24} {:<12} {}\n",
            r.get("version").and_then(Value::as_i64).unwrap_or(0),
            s("status"),
            s("verb"),
            s("basis"),
            params.join(" ")
        ));
    }
    out
}

/// What a retire or a publish must find in the lineage it reads back:
/// `version` at `status`. Pure — the read-back rule, pinned.
pub(crate) fn lineage_holds(rows: &[Value], version: i64, status: &str) -> bool {
    rows.iter().any(|r| {
        r.get("version").and_then(Value::as_i64) == Some(version)
            && r.get("status").and_then(Value::as_str) == Some(status)
    })
}

async fn lineage(wire: &crate::steps::Wire, name: &str) -> Result<Vec<Value>> {
    let body = wire
        .call(
            reqwest::Method::GET,
            &format!("/api/cadence/rules/{name}/versions"),
            None,
        )
        .await?;
    // An unreadable lineage refuses: read as empty, it would say the
    // version a retire or publish just wrote is not there (7b7e0529).
    crate::train::rows(body)
}

/// `boss cadence retire <name>` — retire the active version of a rule
/// and print the lineage read back. A name with nothing active is the
/// door's 404, surfaced as the refusal it is.
pub async fn retire(name: &str) -> Result<()> {
    let wire = crate::steps::Wire::live()?;
    print!("{}", retire_on(&wire, name).await?);
    Ok(())
}

/// The verb against an explicit wire — the seam its test drives.
pub(crate) async fn retire_on(wire: &crate::steps::Wire, name: &str) -> Result<String> {
    let retired = wire
        .call(
            reqwest::Method::POST,
            &format!("/api/cadence/rules/{name}/retire"),
            None,
        )
        .await
        .with_context(|| format!("retiring cadence rule {name}"))?
        .ok_or_else(|| anyhow!("the retire returned no body"))?;
    let version = retired
        .get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("the retired row carries no version: {retired}"))?;
    // The status code said yes; the lineage is the authority.
    let rows = lineage(wire, name).await?;
    if !lineage_holds(&rows, version, "retired") {
        bail!(
            "the API answered 200 but the lineage does not show v{version} retired — \
             a silent no-op:\n{}",
            render_lineage(name, &rows)
        );
    }
    Ok(format!(
        "boss cadence: retired {name} v{version} — confirmed by reading the lineage back\n{}",
        render_lineage(name, &rows)
    ))
}

/// `boss cadence publish <file.toml>` — publish every `[[cadence_rule]]`
/// the file declares (one, in the bundle's one-rule-per-file shape) at
/// its declared version, and print each lineage read back. The file is
/// read by the seed loader, so what publishes here is what the seed
/// would land; a version not above the newest of its lineage is the
/// door's 409, surfaced as the refusal it is.
pub async fn publish(path: &std::path::Path) -> Result<()> {
    let wire = crate::steps::Wire::live()?;
    print!("{}", publish_on(&wire, path).await?);
    Ok(())
}

pub(crate) async fn publish_on(
    wire: &crate::steps::Wire,
    path: &std::path::Path,
) -> Result<String> {
    let specs = boss_jobs::seed_loader::load_cadence_rules(path)
        .with_context(|| format!("reading {}", path.display()))?;
    if specs.is_empty() {
        bail!("{} declares no [[cadence_rule]]", path.display());
    }
    let mut out = String::new();
    for spec in specs {
        let name = spec.name().to_string();
        let written = wire
            .call(
                reqwest::Method::POST,
                &format!("/api/cadence/rules/{name}/publish"),
                Some(serde_json::to_value(&spec)?),
            )
            .await
            .with_context(|| format!("publishing cadence rule {name} v{}", spec.version))?
            .ok_or_else(|| anyhow!("the publish returned no body"))?;
        let version = written
            .get("version")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("the published row carries no version: {written}"))?;
        let rows = lineage(wire, &name).await?;
        if !lineage_holds(&rows, version, "active") {
            bail!(
                "the API answered 200 but the lineage does not show v{version} active — \
                 a silent no-op:\n{}",
                render_lineage(&name, &rows)
            );
        }
        out.push_str(&format!(
            "boss cadence: published {name} v{version} — confirmed by reading the lineage back\n{}",
            render_lineage(&name, &rows)
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod door_tests {
    //! The two write verbs against the REAL `/api/cadence/*` router
    //! over the in-memory adapter — the same wire and handlers
    //! production mounts, on an ephemeral port — driven with a named
    //! caller as a value, never through the process environment.

    use super::*;
    use boss_jobs::cadence::{CadenceRepository, CadenceRuleRow, InMemoryCadence};
    use boss_policy_client::{Action, FakePolicyClient, PolicyClient, Resource, Scope};

    async fn serve(cadence: Arc<InMemoryCadence>) -> String {
        let policy: Arc<dyn PolicyClient> = Arc::new(
            FakePolicyClient::builder()
                .allow(
                    "platform-admin",
                    Action::Publish,
                    Resource::workflow(),
                    Scope::All,
                )
                .allow(
                    "platform-admin",
                    Action::Retire,
                    Resource::workflow(),
                    Scope::All,
                )
                .build(),
        );
        let app = boss_jobs::cadence::http::router(boss_jobs::cadence::http::CadenceApiState {
            repo: cadence.clone(),
            registry: cadence,
            policy,
            clock: Arc::new(boss_clock_client::WallClockClient),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn named() -> Option<crate::identity::Caller> {
        Some(crate::identity::Caller {
            id: "emp-david".into(),
            source: crate::identity::Source::Env,
        })
    }

    fn retro_row() -> CadenceRuleRow {
        CadenceRuleRow {
            name: "protocol-retro-daily".into(),
            verb: "open:protocol-retro".into(),
            basis: "calendar".into(),
            every_minutes: None,
            at_times: Some(json!(["06:10"])),
            min_dock_depth: None,
            cooldown_minutes: None,
            cadence: Some("daily".into()),
            anchor_date: Some(NaiveDate::from_ymd_opt(2026, 8, 28).unwrap()),
            business_calendar: None,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retire_retires_the_named_rule_and_prints_the_lineage_read_back() {
        let cadence = Arc::new(InMemoryCadence::new(vec![retro_row()]));
        let base = serve(cadence.clone()).await;
        let wire = crate::steps::Wire::at(base, named()).unwrap();
        let out = retire_on(&wire, "protocol-retro-daily").await.unwrap();
        assert!(out.contains("retired protocol-retro-daily v1"), "{out}");
        assert!(out.contains("v1   retired"), "the lineage line: {out}");
        assert!(out.contains("cadence=daily"), "{out}");
        assert!(
            cadence.active_rules().await.unwrap().is_empty(),
            "the conductor's read no longer serves it"
        );
        let events = cadence.recorded_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, boss_jobs::events::CADENCE_RETIRED);
        assert_eq!(
            events[0].payload["_actor"], "emp-david",
            "signed as the actor running the verb"
        );
        // Nothing active any more: the door's 404 is the refusal.
        let err = retire_on(&wire, "protocol-retro-daily")
            .await
            .map(|_| ())
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("404") || err.contains("no active"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unnamed_caller_is_refused_before_the_wire() {
        let cadence = Arc::new(InMemoryCadence::new(vec![retro_row()]));
        let base = serve(cadence.clone()).await;
        let unnamed = crate::steps::Wire::at(base, None).unwrap();
        let err = retire_on(&unnamed, "protocol-retro-daily")
            .await
            .map(|_| ())
            .unwrap_err();
        let err = format!("{err:#}");
        assert!(err.contains("BOSS_ACTOR"), "{err}");
        assert_eq!(
            cadence.active_rules().await.unwrap().len(),
            1,
            "nothing written"
        );
        assert!(cadence.recorded_events().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn publish_reads_the_bundle_file_shape_and_the_409_is_a_refusal() {
        let cadence = Arc::new(InMemoryCadence::new(vec![CadenceRuleRow {
            name: "train-reconcile".into(),
            verb: "reconcile".into(),
            basis: "wall".into(),
            every_minutes: Some(10),
            at_times: None,
            min_dock_depth: None,
            cooldown_minutes: None,
            cadence: None,
            anchor_date: None,
            business_calendar: None,
        }]));
        let base = serve(cadence.clone()).await;
        let wire = crate::steps::Wire::at(base, named()).unwrap();
        let dir = boss_testing::scratch_dir("boss-cli-cadence-publish");
        let file = dir.join("train-reconcile.toml");
        let write = |version: i32| {
            std::fs::write(
                &file,
                format!(
                    "[[cadence_rule]]\nname = \"train-reconcile\"\nversion = {version}\n\
                     status = \"active\"\nverb = \"reconcile\"\nbasis = \"wall\"\n\
                     every_minutes = 7\n"
                ),
            )
            .unwrap();
        };
        // The bundle's shape, version NOT bumped: the door's 409.
        write(1);
        let err = format!(
            "{:#}",
            publish_on(&wire, &file).await.map(|_| ()).unwrap_err()
        );
        assert!(err.contains("409"), "{err}");
        assert!(err.contains("not above"), "names the bound: {err}");
        assert!(
            cadence.recorded_events().is_empty(),
            "a refusal writes nothing"
        );

        write(2);
        let out = publish_on(&wire, &file).await.unwrap();
        assert!(out.contains("published train-reconcile v2"), "{out}");
        assert!(out.contains("v1   retired"), "{out}");
        assert!(out.contains("v2   active"), "{out}");
        assert!(out.contains("every_minutes=7"), "{out}");
        let served = cadence.active_rules().await.unwrap();
        assert_eq!(served.len(), 1);
        assert_eq!(served[0].every_minutes, Some(7), "the conductor reads v2");
        let events = cadence.recorded_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, boss_jobs::events::CADENCE_PUBLISHED);
        assert_eq!(events[0].payload["_actor"], "emp-david");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_lineage_renders_every_version_oldest_first_with_its_basis_columns() {
        let rows = vec![
            json!({"name": "train-board-on-dock-depth", "version": 7, "status": "active",
                   "verb": "board", "basis": "queue-depth", "min_dock_depth": 1,
                   "cooldown_minutes": 45, "every_minutes": null}),
            json!({"name": "train-board-on-dock-depth", "version": 6, "status": "retired",
                   "verb": "board", "basis": "queue-depth", "min_dock_depth": 3,
                   "cooldown_minutes": 45}),
        ];
        let out = render_lineage("train-board-on-dock-depth", &rows);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "train-board-on-dock-depth");
        assert!(lines[1].starts_with("  v6   retired"), "{out}");
        assert!(lines[2].starts_with("  v7   active"), "{out}");
        assert!(
            lines[2].contains("min_dock_depth=1 cooldown_minutes=45"),
            "{out}"
        );
        assert!(
            !lines[2].contains("every_minutes"),
            "a null column is absent: {out}"
        );
        assert!(lineage_holds(&rows, 7, "active"));
        assert!(!lineage_holds(&rows, 7, "retired"));
        assert!(render_lineage("never", &[]).contains("never held"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, m: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, 0).unwrap()
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    // -- what a rule may fire ------------------------------------------

    #[test]
    fn a_conductor_verb_still_parses() {
        for v in VERBS {
            assert_eq!(parse_action(v).unwrap(), Action::Train((*v).to_string()));
        }
    }

    /// D1 of design 42279fb2: the dock refreshes on a rule of its own.
    /// `refresh` is a conductor verb, and it departs nothing — so the
    /// loop never holds it for the track (the verb holds itself), and an
    /// exit-0 refresh is never mistaken for an idle BOARD.
    #[test]
    fn a_refresh_is_a_conductor_verb_that_departs_nothing() {
        assert_eq!(
            parse_action("refresh").unwrap(),
            Action::Train("refresh".into())
        );
        assert!(!departs_a_train("refresh"));
        assert_eq!(recorded_rc("refresh", 0, false, None), 0);
    }

    /// A FACT THAT LIVES TWICE (CLAUDE.md §9a): the verbs this loop will
    /// spawn, and the verbs `cadence_rules` accepts. A verb here the
    /// table refuses is a rule the bundle seed cannot land — the boot
    /// that tries fails, naming the rule — so the newest migration that
    /// restates `cadence_rules_verb_check` must name every one.
    #[test]
    fn every_conductor_verb_is_one_the_table_accepts() {
        let dir = boss_testing::repo_root().join("infra/postgres/schema");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .expect("the schema directory lists")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                std::fs::read_to_string(p)
                    .is_ok_and(|t| t.contains("ADD CONSTRAINT cadence_rules_verb_check"))
            })
            .collect();
        // Schema files apply in the order of their leading number.
        files.sort_by_key(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.split(['-', '.']).next())
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0)
        });
        let newest = files.last().expect("a migration restates the verb check");
        let text = std::fs::read_to_string(newest).expect("reads");
        for v in VERBS {
            assert!(
                text.contains(&format!("'{v}'")),
                "{} does not accept the conductor verb {v:?} — the seed could not land a \
                 rule that fires it",
                newest.display()
            );
        }
    }

    #[test]
    fn open_names_a_workflow_kind() {
        assert_eq!(
            parse_action("open:protocol-retro").unwrap(),
            Action::OpenPacket("protocol-retro".into())
        );
    }

    /// THE SAFETY PROPERTY THE ALLOWLIST EXISTED FOR: a hand-edited row
    /// must not be able to spawn arbitrary arguments. `OpenPacket`
    /// keeps it by not spawning a process at all, and the kind is
    /// pinned to kebab-case so it is safe in a query string and a JSON
    /// body without escaping.
    #[test]
    fn a_kind_that_would_need_escaping_is_refused() {
        for bad in [
            "open:foo bar",
            "open:foo/../bar",
            "open:foo;rm -rf /",
            "open:Foo",
            "open:foo?status=open",
            "open:foo&x=1",
            "open:",
            "open:   ",
        ] {
            assert!(parse_action(bad).is_err(), "should refuse {bad:?}");
        }
    }

    #[test]
    fn an_unknown_verb_names_both_shapes_in_its_refusal() {
        let e = parse_action("deploy").unwrap_err().to_string();
        assert!(e.contains("unknown verb"), "{e}");
        assert!(
            e.contains("open:<kind>") && e.contains("reconcile"),
            "the refusal must show a person editing a row what IS allowed: {e}"
        );
    }

    /// The packet a scheduled rule files must match what
    /// `boss-maintenance-wrap.sh` has always filed — two mechanisms
    /// filing one kind with different shapes is a fact living twice.
    #[test]
    fn a_scheduled_packet_matches_the_wrappers_shape() {
        let now = utc(2026, 8, 28, 6, 5, 0);
        let b = packet_body("protocol-retro", "retro-weekly", now);
        assert_eq!(b["kind"], "protocol-retro");
        assert_eq!(b["subject"]["subject_kind"], "custom");
        assert_eq!(b["subject"]["id"], "infra/protocol-retro");
        assert_eq!(b["owner_id"], "emp-bootstrap-admin");
        assert_eq!(b["status"], "open");
        assert!(
            b["title"].as_str().unwrap().contains("2026-08-28"),
            "the title carries the firing day so two packets are distinguishable: {}",
            b["title"]
        );
        // Attributable to its rule, not to a mystery actor.
        assert_eq!(b["metadata"]["trigger_kind"], "cadence");
        assert_eq!(b["metadata"]["trigger_name"], "retro-weekly");
    }

    /// The title must come from the clock that was passed in — the
    /// no-wallclock invariant. A sim deploy advancing its clock must
    /// see the sim date here, not the host's.
    #[test]
    fn the_packet_title_uses_the_clock_it_was_given() {
        let a = packet_body("x-kind", "r", utc(2020, 1, 2, 0, 0, 0));
        let b = packet_body("x-kind", "r", utc(2031, 12, 25, 0, 0, 0));
        assert!(a["title"].as_str().unwrap().contains("2020-01-02"));
        assert!(b["title"].as_str().unwrap().contains("2031-12-25"));
    }

    // -- the calendar basis: the reason this whole thread exists -------

    fn cal_rule(c: Cadence, anchor: (i32, u32, u32), at_h: u32, at_m: u32) -> CadenceRule {
        CadenceRule {
            name: "protocol-retro-daily".into(),
            verb: "open:protocol-retro".into(),
            basis: Basis::Calendar {
                cadence: c,
                anchor: NaiveDate::from_ymd_opt(anchor.0, anchor.1, anchor.2).unwrap(),
                at: at(at_h, at_m),
                business_calendar: None,
            },
        }
    }

    /// WEEKLY IS THE CASE THAT WAS INEXPRESSIBLE. `Clock` fires every
    /// day and `Wall` re-anchors at midnight, so a week could not be
    /// written as a row at all.
    #[test]
    fn a_weekly_rule_fires_on_the_anchors_weekday_and_not_the_others() {
        // 2026-08-28 is a Friday.
        let rule = cal_rule(Cadence::Weekly, (2026, 8, 28), 6, 10);
        // The following Friday, after the window: due.
        let friday = utc(2026, 9, 4, 6, 30, 0);
        assert_eq!(
            due_window(&rule, friday, None, None, None),
            Some(utc(2026, 9, 4, 6, 10, 0)),
            "a weekly rule must fire on its anchor weekday"
        );
        // Thursday: the most recent elapsed window is the PREVIOUS
        // Friday, not today — and if that already fired, nothing is due.
        let thursday = utc(2026, 9, 3, 23, 0, 0);
        assert_eq!(
            due_window(&rule, thursday, None, None, None),
            Some(utc(2026, 8, 28, 6, 10, 0))
        );
    }

    /// Before the window on a firing day, the due window is the PREVIOUS
    /// occurrence — never today's, which has not happened yet.
    #[test]
    fn a_window_not_yet_reached_today_does_not_count_as_elapsed() {
        let rule = cal_rule(Cadence::Weekly, (2026, 8, 28), 6, 10);
        let early = utc(2026, 9, 4, 5, 59, 0); // Friday, before 06:10
        assert_eq!(
            due_window(&rule, early, None, None, None),
            Some(utc(2026, 8, 28, 6, 10, 0))
        );
    }

    /// Once a window has fired, it is not due again — the same
    /// exactly-once guard every other basis gets.
    #[test]
    fn a_calendar_window_fires_once() {
        let rule = cal_rule(Cadence::Weekly, (2026, 8, 28), 6, 10);
        let now = utc(2026, 9, 4, 6, 30, 0);
        let w = due_window(&rule, now, None, None, None).unwrap();
        assert_eq!(
            due_window(&rule, now, Some(&fired(&rule, w)), None, None),
            None
        );
    }

    /// A rule anchored in the FUTURE has no elapsed window, and the
    /// bounded look-back must return None rather than walking the
    /// calendar forever on every tick.
    #[test]
    fn a_future_anchor_is_not_due_and_terminates() {
        let rule = cal_rule(Cadence::Weekly, (2027, 1, 1), 6, 10);
        assert_eq!(
            due_window(&rule, utc(2026, 9, 4, 12, 0, 0), None, None, None),
            None
        );
    }

    /// Monthly resolves within the look-back; the anchor day is clamped
    /// into short months by boss_core::calendar, which is why this
    /// basis borrows that math instead of restating it.
    #[test]
    fn a_monthly_rule_resolves_and_clamps_short_months() {
        let rule = cal_rule(Cadence::Monthly, (2026, 1, 31), 6, 10);
        // April has 30 days: the fire lands on the 30th.
        assert_eq!(
            due_window(&rule, utc(2026, 4, 30, 7, 0, 0), None, None, None),
            Some(utc(2026, 4, 30, 6, 10, 0))
        );
    }

    /// The heartbeat's "next due" must look FORWARD, and a queue-depth
    /// rule still has no predictable next.
    #[test]
    fn next_due_reports_the_coming_calendar_window() {
        let rule = cal_rule(Cadence::Weekly, (2026, 8, 28), 6, 10);
        assert_eq!(
            next_due(&[rule], utc(2026, 9, 4, 6, 30, 0)),
            Some(utc(2026, 9, 11, 6, 10, 0)),
            "after today's window has passed, the next is a week out"
        );
    }

    /// A calendar rule names its basis in the journal like any other.
    #[test]
    fn the_calendar_basis_names_itself() {
        let rule = cal_rule(Cadence::Weekly, (2026, 8, 28), 6, 10);
        assert_eq!(rule.basis.as_str(), "calendar");
    }

    fn wall_rule(every: u32) -> CadenceRule {
        CadenceRule {
            name: "train-reconcile".into(),
            verb: "reconcile".into(),
            basis: Basis::Wall {
                every_minutes: every,
            },
        }
    }

    #[test]
    fn the_declared_reconcile_interval_reaches_the_next_window_once_and_keeps_inflight() {
        let specs = boss_jobs::seed_loader::load_cadence_rules(
            boss_jobs::cadence_seed::platform_cadence_path(),
        )
        .unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name() == "train-reconcile")
            .unwrap();
        let rule = rule_from_row(&spec.row).unwrap();
        let previous = utc(2026, 10, 6, 0, 50, 0);
        let gate_green = utc(2026, 10, 6, 0, 51, 42);
        let next = utc(2026, 10, 6, 0, 52, 0);
        assert_eq!(
            next_due(std::slice::from_ref(&rule), gate_green),
            Some(next)
        );
        let last = fired(&rule, previous);
        assert_eq!(
            decide(&rule, next, Some(&last), None, None, &[], None),
            Decision::Fire(next)
        );
        assert_eq!(
            due_window(&rule, next, Some(&fired(&rule, next)), None, None),
            None
        );
        assert_eq!(
            decide(
                &rule,
                next,
                Some(&last),
                None,
                None,
                &[running("train-reconcile", 67)],
                None
            ),
            Decision::StillRunning(std::time::Duration::from_secs(67))
        );
        assert_eq!(
            firing_id(&rule.name, next),
            "cadence:train-reconcile:2026-10-06T00:52Z"
        );
    }

    fn clock_rule() -> CadenceRule {
        CadenceRule {
            name: "train-window".into(),
            verb: "run".into(),
            basis: Basis::Clock {
                at: vec![at(6, 0), at(18, 0)],
            },
        }
    }

    fn depth_rule(min: u32, cooldown: u32) -> CadenceRule {
        CadenceRule {
            name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: Basis::QueueDepth {
                min_depth: min,
                cooldown_minutes: cooldown,
            },
        }
    }

    fn fired(rule: &CadenceRule, window: DateTime<Utc>) -> LastFiring {
        fired_rc(rule, window, Some(0))
    }

    fn fired_rc(rule: &CadenceRule, window: DateTime<Utc>, rc: Option<i32>) -> LastFiring {
        LastFiring {
            firing_id: firing_id(&rule.name, window),
            fired_at: window,
            rc,
            observations: None,
            board_decision: None,
        }
    }

    // -- wall basis: interval buckets ------------------------------------

    #[test]
    fn wall_first_start_fires_current_bucket() {
        let rule = wall_rule(10);
        // 06:07 sits in the 06:00 bucket of the 10-minute grid.
        let now = utc(2026, 8, 12, 6, 7, 30);
        assert_eq!(
            due_window(&rule, now, None, None, None),
            Some(utc(2026, 8, 12, 6, 0, 0))
        );
    }

    #[test]
    fn wall_holds_within_a_fired_bucket() {
        let rule = wall_rule(10);
        let window = utc(2026, 8, 12, 6, 0, 0);
        let last = fired(&rule, window);
        // Re-evaluated later in the same bucket: idempotent, no re-fire.
        for min in [0u32, 3, 9] {
            let now = utc(2026, 8, 12, 6, min, 59);
            assert_eq!(due_window(&rule, now, Some(&last), None, None), None);
        }
    }

    #[test]
    fn wall_fires_the_next_bucket() {
        let rule = wall_rule(10);
        let last = fired(&rule, utc(2026, 8, 12, 6, 0, 0));
        let now = utc(2026, 8, 12, 6, 10, 0);
        assert_eq!(
            due_window(&rule, now, Some(&last), None, None),
            Some(utc(2026, 8, 12, 6, 10, 0))
        );
    }

    #[test]
    fn wall_downtime_catches_up_one_window_only() {
        let rule = wall_rule(10);
        // Last fired 06:00; the loop was down through 06:10..06:40.
        let last = fired(&rule, utc(2026, 8, 12, 6, 0, 0));
        let now = utc(2026, 8, 12, 6, 47, 12);
        // Only the CURRENT bucket fires — no thundering backfill.
        assert_eq!(
            due_window(&rule, now, Some(&last), None, None),
            Some(utc(2026, 8, 12, 6, 40, 0))
        );
    }

    // -- clock basis: times-of-day ---------------------------------------

    #[test]
    fn clock_fires_the_most_recent_elapsed_window_only() {
        let rule = clock_rule();
        // 19:00 with yesterday's 18:00 recorded: today's 06:00 was
        // missed too, but only today's 18:00 (the most recent) fires.
        let last = fired(&rule, utc(2026, 8, 11, 18, 0, 0));
        let now = utc(2026, 8, 12, 19, 0, 0);
        assert_eq!(
            due_window(&rule, now, Some(&last), None, None),
            Some(utc(2026, 8, 12, 18, 0, 0))
        );
    }

    #[test]
    fn clock_holds_between_windows_once_fired() {
        let rule = clock_rule();
        let last = fired(&rule, utc(2026, 8, 12, 6, 0, 0));
        // 17:59 — the most recent elapsed window is still 06:00.
        let now = utc(2026, 8, 12, 17, 59, 0);
        assert_eq!(due_window(&rule, now, Some(&last), None, None), None);
    }

    #[test]
    fn clock_reaches_back_across_midnight() {
        let rule = clock_rule();
        // 01:00 with nothing recorded: yesterday 18:00 is the most
        // recent elapsed window — fire it (Persistent=true semantics).
        let now = utc(2026, 8, 12, 1, 0, 0);
        assert_eq!(
            due_window(&rule, now, None, None, None),
            Some(utc(2026, 8, 11, 18, 0, 0))
        );
        // ... and once recorded, 01:00 holds.
        let last = fired(&rule, utc(2026, 8, 11, 18, 0, 0));
        assert_eq!(due_window(&rule, now, Some(&last), None, None), None);
    }

    #[test]
    fn clock_fires_exactly_at_the_window_instant() {
        let rule = clock_rule();
        let now = utc(2026, 8, 12, 6, 0, 0);
        assert_eq!(due_window(&rule, now, None, None, None), Some(now));
    }

    #[test]
    fn clock_with_no_times_never_fires() {
        let rule = CadenceRule {
            name: "empty".into(),
            verb: "run".into(),
            basis: Basis::Clock { at: vec![] },
        };
        assert_eq!(
            due_window(&rule, utc(2026, 8, 12, 12, 0, 0), None, None, None),
            None
        );
    }

    // -- queue-depth basis: dock pressure --------------------------------

    /// v11 (David, 2026-10-16) removed the fixed cooldown. v12 deliberately
    /// supersedes that decision (David, 2026-11-02): "Let's move to hourly
    /// departures for the train, and skip if no cars are ready." Read the
    /// declared depth and cooldown; the scheduling mechanism does not own them.
    #[test]
    fn declared_boarding_waits_the_declared_cooldown_after_a_working_firing() {
        let specs = boss_jobs::seed_loader::load_cadence_rules(
            boss_jobs::cadence_seed::platform_cadence_path(),
        )
        .unwrap();
        let spec = specs
            .iter()
            .find(|s| s.name() == "train-board-on-dock-depth")
            .unwrap();
        let rule = rule_from_row(&spec.row).unwrap();
        let Basis::QueueDepth {
            min_depth,
            cooldown_minutes,
        } = &rule.basis
        else {
            panic!("declared boarding must use dock depth");
        };
        let ready = *min_depth;
        let cooldown = Duration::minutes(i64::from(*cooldown_minutes));
        assert!(cooldown > Duration::zero(), "v12 declares a cooldown");
        let previous = utc(2026, 11, 2, 12, 0, 0);
        let next = previous + Duration::minutes(1);
        let boundary = previous + cooldown;
        let within = boundary - Duration::seconds(1);
        let last = fired(&rule, previous);
        assert_eq!(
            decide(&rule, within, Some(&last), Some(ready), Some(0), &[], None),
            Decision::Hold,
            "a working firing holds until the declared cooldown expires"
        );
        assert_eq!(
            decide(
                &rule,
                boundary,
                Some(&last),
                Some(ready),
                Some(0),
                &[],
                None
            ),
            Decision::Fire(boundary)
        );
        for now in [previous, within, boundary, boundary + cooldown] {
            assert_eq!(
                decide(&rule, now, None, Some(0), Some(0), &[], None),
                Decision::Hold,
                "an empty dock creates no firing and starts no cooldown"
            );
        }
        assert_eq!(
            decide(&rule, next, None, Some(ready), Some(0), &[], None),
            Decision::Fire(next),
            "a car arriving after an empty tick has no working firing to hold it"
        );
        let idle = fired_rc(&rule, previous, Some(IDLE_BOARD_RC));
        assert_eq!(
            decide(&rule, next, Some(&idle), Some(ready), Some(0), &[], None),
            Decision::Fire(next),
            "a firing that boarded nothing does not hold the cooldown"
        );
        assert_eq!(
            decide(
                &rule,
                boundary,
                Some(&last),
                Some(ready),
                Some(1),
                &[],
                None
            ),
            Decision::TrackOccupied(1)
        );
        assert_eq!(
            decide(&rule, boundary, Some(&last), Some(ready), None, &[], None),
            Decision::TrackUnknown
        );
        assert_eq!(
            decide(&rule, next, Some(&last), Some(0), Some(0), &[], None),
            Decision::Hold
        );
        assert_eq!(
            decide(&rule, next, Some(&last), None, Some(0), &[], None),
            Decision::Hold,
            "an unread dock cannot trigger a departure"
        );
        assert_eq!(
            decide(
                &rule,
                next,
                Some(&fired(&rule, next)),
                Some(1),
                Some(0),
                &[],
                None
            ),
            Decision::Hold,
            "the same minute stays claimed across restart"
        );
        assert_eq!(
            decide(
                &rule,
                boundary,
                Some(&last),
                Some(ready),
                Some(0),
                &[running(&rule.name, 61)],
                None
            ),
            Decision::StillRunning(std::time::Duration::from_secs(61))
        );
        let cut_off = fired_rc(&rule, previous, None);
        assert_eq!(
            decide(
                &rule,
                within,
                Some(&cut_off),
                Some(ready),
                Some(0),
                &[],
                Some(previous)
            ),
            Decision::Hold,
            "a known boarding still holds inside its declared cooldown after restart"
        );
        assert_eq!(
            decide(
                &rule,
                boundary,
                Some(&cut_off),
                Some(ready),
                Some(1),
                &[],
                Some(previous)
            ),
            Decision::TrackOccupied(1),
            "a restart cannot board over the train left by an unfinished firing"
        );
        assert_eq!(
            decide(
                &rule,
                boundary,
                Some(&cut_off),
                Some(ready),
                Some(0),
                &[],
                Some(previous)
            ),
            Decision::Fire(boundary),
            "a cut-off claim holds from the recorded boarding, not a new cooldown"
        );
    }

    #[test]
    fn queue_depth_threshold_edge() {
        let rule = depth_rule(4, 120);
        let now = utc(2026, 8, 12, 12, 0, 30);
        // Below threshold: hold. At and above: fire (window = the
        // evaluation minute — the id is still deterministic per minute).
        assert_eq!(due_window(&rule, now, None, Some(3), None), None);
        assert_eq!(
            due_window(&rule, now, None, Some(4), None),
            Some(utc(2026, 8, 12, 12, 0, 0))
        );
        assert_eq!(
            due_window(&rule, now, None, Some(9), None),
            Some(utc(2026, 8, 12, 12, 0, 0))
        );
    }

    #[test]
    fn queue_depth_respects_the_cooldown() {
        let rule = depth_rule(4, 120);
        let last = fired(&rule, utc(2026, 8, 12, 11, 0, 0));
        // 30 minutes after a firing, a deep dock still holds...
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 8, 12, 11, 30, 0),
                Some(&last),
                Some(8),
                None
            ),
            None
        );
        // ... and fires again once the cooldown has fully elapsed.
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 8, 12, 13, 0, 0),
                Some(&last),
                Some(8),
                None
            ),
            Some(utc(2026, 8, 12, 13, 0, 0))
        );
    }

    /// 2026-09-04: the 15:28 board fired while the conductor's clone was
    /// broken, boarded nothing, and exited rc=1 in 0s — and still burned
    /// the whole 120-minute window. The dock sat at its threshold for two
    /// hours behind a healthy conductor. The cooldown guards against
    /// re-firing when a board SUCCEEDED but skipped its cars on conflicts;
    /// a board that never ran is not that case.
    #[test]
    fn a_failed_firing_does_not_hold_the_cooldown() {
        let rule = depth_rule(4, 120);
        let failed = fired_rc(&rule, utc(2026, 8, 12, 11, 0, 0), Some(1));
        // 30 minutes after a FAILED firing, a deep dock fires again.
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 8, 12, 11, 30, 0),
                Some(&failed),
                Some(8),
                None
            ),
            Some(utc(2026, 8, 12, 11, 30, 0)),
            "a firing that failed must not hold the window it never used"
        );
    }

    /// The other half, and the reason this is not simply "ignore the
    /// cooldown on any non-success": a firing with NO recorded outcome is
    /// either still running or was cut off mid-verb. Re-firing under it
    /// would double-board. Only a KNOWN failure releases the window.
    ///
    /// Since a940e83b that is the reading only when the boarding record
    /// is not in hand (`None`, as here): with it, the claim is judged
    /// against the boarding it did or did not leave — the tests below.
    #[test]
    fn a_firing_still_in_flight_holds_the_cooldown() {
        let rule = depth_rule(4, 120);
        let in_flight = fired_rc(&rule, utc(2026, 8, 12, 11, 0, 0), None);
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 8, 12, 11, 30, 0),
                Some(&in_flight),
                Some(8),
                None
            ),
            None,
            "no recorded rc means unfinished, not failed — hold"
        );
    }

    // -- a claim with no outcome, and the boarding on record (a940e83b) ----
    //
    // The loop's only memory is `running`, so a RESTARTED loop is one
    // that evaluates with nothing in flight: every test below that says
    // "restart" hands `decide` an empty slice and the records the system
    // of record would hand a fresh process.

    /// The restart of 2026-10-07 20:05:40Z, as the records held it: train
    /// 19:09 was opened 19:12:03Z and merged 20:02:21Z, the board claimed
    /// the minute after, and the converge of that same merge rolled the
    /// pod mid-consist. One car had stood ready since 19:13:04Z. The loop
    /// held it until 20:36:30Z, thirty minutes after a claim that boarded
    /// nothing. Read against the boarding on record, the first tick of
    /// the new pod boards.
    #[test]
    fn a_restart_long_after_the_last_boarding_boards_at_the_first_tick() {
        let rule = depth_rule(1, 30);
        let boarding = utc(2026, 10, 7, 19, 12, 3);
        let cut_off = fired_rc(&rule, utc(2026, 10, 7, 20, 3, 0), None);
        let first_tick = utc(2026, 10, 7, 20, 6, 10);
        assert_eq!(
            decide(
                &rule,
                first_tick,
                Some(&cut_off),
                Some(1),
                Some(0),
                &[],
                Some(boarding)
            ),
            Decision::Fire(utc(2026, 10, 7, 20, 6, 0)),
            "the last boarding is 54 minutes old: a claim that never recorded an outcome must \
             not start a second cooldown from its own claim time"
        );
    }

    /// The other side, and the reason the claim is not simply ignored: a
    /// restart must not SHORTEN the cooldown either. A train opened at
    /// 20:00 and cancelled at 20:15 clears the track; the board claims
    /// 20:20 and the pod is rolled under it. The next boarding is due at
    /// 20:30 — the last boarding plus the cooldown — not at 20:21 (the
    /// cooldown forgotten) and not at 20:50 (counted again from the claim).
    #[test]
    fn a_loop_restarted_mid_cooldown_boards_at_the_last_boarding_plus_the_cooldown() {
        let rule = depth_rule(1, 30);
        let boarding = utc(2026, 10, 7, 20, 0, 0);
        let cut_off = fired_rc(&rule, utc(2026, 10, 7, 20, 20, 0), None);
        let at = |h, m, s| {
            decide(
                &rule,
                utc(2026, 10, 7, h, m, s),
                Some(&cut_off),
                Some(2),
                Some(0),
                &[],
                Some(boarding),
            )
        };
        assert_eq!(at(20, 21, 0), Decision::Hold, "one minute after the claim");
        assert_eq!(at(20, 29, 59), Decision::Hold, "a second short");
        assert_eq!(
            at(20, 30, 0),
            Decision::Fire(utc(2026, 10, 7, 20, 30, 0)),
            "last boarding + cooldown, to the second"
        );
        // A boarding a minute old holds whatever the claim says: the
        // claim that opened it, cut off before its outcome, is the usual
        // way to get here.
        let just_boarded = utc(2026, 10, 7, 20, 20, 40);
        assert_eq!(
            decide(
                &rule,
                utc(2026, 10, 7, 20, 21, 40),
                Some(&cut_off),
                Some(2),
                Some(0),
                &[],
                Some(just_boarded)
            ),
            Decision::Hold
        );
        assert_eq!(
            decide(
                &rule,
                utc(2026, 10, 7, 20, 50, 40),
                Some(&cut_off),
                Some(2),
                Some(0),
                &[],
                Some(just_boarded)
            ),
            Decision::Fire(utc(2026, 10, 7, 20, 50, 0))
        );
    }

    /// The record could not be read: the claim holds from its own claim
    /// time, exactly as before, and never boards on a record nobody read.
    /// The line says which claim, why, and from when.
    #[test]
    fn an_unread_boarding_record_holds_the_cooldown_from_the_claim_and_says_so() {
        let rule = depth_rule(1, 30);
        let cut_off = fired_rc(&rule, utc(2026, 10, 7, 20, 3, 0), None);
        let at = |m| {
            decide(
                &rule,
                utc(2026, 10, 7, 20, m, 10),
                Some(&cut_off),
                Some(1),
                Some(0),
                &[],
                None,
            )
        };
        assert_eq!(at(6), Decision::Hold, "an unread record never boards early");
        assert_eq!(at(32), Decision::Hold);
        assert_eq!(at(33), Decision::Fire(utc(2026, 10, 7, 20, 33, 0)));
        // What the tick hands on from a read that failed: no boarding,
        // and a line. A read that was made, or not needed, owes no line.
        let unread = BoardingRead::Unread("GET /api/jobs: HTTP 503".into());
        assert_eq!(unread.in_hand(), None);
        let seen = utc(2026, 10, 7, 19, 12, 3);
        assert_eq!(BoardingRead::At(seen).in_hand(), Some(seen));
        assert_eq!(BoardingRead::NotAsked.in_hand(), None);
        for quiet in [BoardingRead::At(seen), BoardingRead::NotAsked] {
            assert_eq!(quiet.unread_line(&rule.name, Some(&cut_off)), None);
        }
        let line = unread
            .unread_line(&rule.name, Some(&cut_off))
            .expect("an unread record is journalled");
        for want in [
            "train-board-on-dock-depth",
            "cadence:train-board-on-dock-depth:2026-10-07T20:03Z",
            "recorded no outcome",
            "HTTP 503",
            "holding the cooldown from the claim itself (2026-10-07T20:03:00Z)",
        ] {
            assert!(line.contains(want), "{want:?} missing from {line:?}");
        }
    }

    /// A firing that DID record its outcome is judged as it always was:
    /// the boarding record is not asked for, and handing one in changes
    /// nothing. A productive board holds from its own firing, a failed or
    /// idle one releases.
    #[test]
    fn a_firing_with_an_outcome_never_reads_the_boarding_record() {
        let rule = depth_rule(1, 30);
        let fired_at = utc(2026, 10, 7, 20, 0, 0);
        let now = utc(2026, 10, 7, 20, 10, 0);
        let old = Some(utc(2026, 10, 7, 12, 0, 0));
        let recent = Some(utc(2026, 10, 7, 20, 9, 0));
        let productive = fired_rc(&rule, fired_at, Some(0));
        assert_eq!(
            due_window(&rule, now, Some(&productive), Some(1), old),
            None
        );
        let idle = fired_rc(&rule, fired_at, Some(IDLE_BOARD_RC));
        assert_eq!(
            due_window(&rule, now, Some(&idle), Some(1), recent),
            Some(now)
        );
        assert_eq!(due_window(&rule, now, None, Some(1), recent), Some(now));
        for last in [None, Some(&productive), Some(&idle)] {
            assert!(!needs_the_boarding_record(&rule, last, &[]));
        }
    }

    /// Which rules ask. Not by name: any queue-depth rule whose verb
    /// departs a train, whose last claim has no outcome, and which this
    /// loop is not itself still running.
    #[test]
    fn only_a_departing_queue_depth_rule_with_an_outcome_less_claim_asks() {
        let board = depth_rule(1, 30);
        let cut_off = fired_rc(&board, utc(2026, 10, 7, 20, 3, 0), None);
        assert!(needs_the_boarding_record(&board, Some(&cut_off), &[]));
        assert!(needs_the_boarding_record(
            &board,
            Some(&cut_off),
            &[running("train-reconcile", 9)]
        ));
        assert!(
            !needs_the_boarding_record(
                &board,
                Some(&cut_off),
                &[running("train-board-on-dock-depth", 9)]
            ),
            "this loop's own in-flight board is the per-rule guard's"
        );
        let renamed = CadenceRule {
            name: "some-other-depth-rule".into(),
            verb: "run".into(),
            ..board.clone()
        };
        assert!(needs_the_boarding_record(&renamed, Some(&cut_off), &[]));
        let sweeps = CadenceRule {
            verb: "refresh".into(),
            ..board.clone()
        };
        assert!(
            !needs_the_boarding_record(&sweeps, Some(&cut_off), &[]),
            "a verb that departs no train leaves no boarding to read"
        );
        // ... and so keeps the claim-time hold it always had.
        assert_eq!(
            due_window(
                &sweeps,
                utc(2026, 10, 7, 20, 10, 0),
                Some(&cut_off),
                Some(1),
                None
            ),
            None
        );
        for other in [wall_rule(2), clock_rule()] {
            let l = fired_rc(&other, utc(2026, 10, 7, 20, 0, 0), None);
            assert!(!needs_the_boarding_record(&other, Some(&l), &[]));
        }
    }

    /// The newest opening on the page, whatever the page's order and
    /// whatever the train's status; a row that cannot be read, or no row
    /// at all, is unread rather than "long ago".
    #[test]
    fn the_newest_boarding_is_the_latest_opening_on_the_page() {
        let trains = vec![
            json!({"id": "t-arrived", "status": "closed",
                   "opened_at": "2026-10-07T20:36:30.141264Z"}),
            json!({"id": "t-open", "status": "open",
                   "opened_at": "2026-10-07T22:24:45.096947Z"}),
            json!({"id": "t-old", "status": "cancelled",
                   "metadata": {"opened_at": "2026-10-07T19:12:03.501069646+00:00"}}),
        ];
        assert_eq!(
            newest_boarding(&trains).map(|t| t.timestamp()),
            Ok(utc(2026, 10, 7, 22, 24, 45).timestamp())
        );
        assert_eq!(
            newest_boarding(&trains[2..]).map(|t| t.timestamp()),
            Ok(utc(2026, 10, 7, 19, 12, 3).timestamp()),
            "the metadata stamp, where the column is absent"
        );
        assert_eq!(
            newest_boarding(&[]),
            Err("no train is on record".to_string())
        );
        let mut with_unreadable = trains.clone();
        with_unreadable.push(json!({"id": "t-blank", "opened_at": "yesterday"}));
        let why = newest_boarding(&with_unreadable).unwrap_err();
        assert!(why.contains("t-blank"), "{why}");
    }

    /// The read itself, against a jobs API: asked only when the rule
    /// needs it, the newest train of any status, and a refusal or an
    /// empty answer handed back as UNREAD with its reason.
    #[tokio::test]
    async fn the_last_boarding_is_read_from_the_newest_train_packet() {
        use axum::extract::{Query, State};
        use axum::http::StatusCode;
        use axum::routing::get;
        use axum::{Json, Router};
        use std::sync::Mutex;
        #[derive(Clone, Default)]
        struct Sor {
            asked: Arc<Mutex<Vec<String>>>,
            answer: Arc<Mutex<Option<Value>>>,
        }
        let sor = Sor::default();
        let app = Router::new()
            .route(
                "/api/jobs",
                get(
                    |State(s): State<Sor>, Query(q): Query<BTreeMap<String, String>>| async move {
                        s.asked.lock().unwrap().push(format!("{q:?}"));
                        match s.answer.lock().unwrap().clone() {
                            Some(v) => (StatusCode::OK, Json(v)),
                            None => (StatusCode::FORBIDDEN, Json(json!({"error": "denied"}))),
                        }
                    },
                ),
            )
            .with_state(sor.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = crate::sor_client::machine_client().unwrap();

        let rule = depth_rule(1, 30);
        let cut_off = fired_rc(&rule, utc(2026, 10, 7, 23, 5, 0), None);
        let done = fired_rc(&rule, utc(2026, 10, 7, 23, 5, 0), Some(0));

        // Not needed: no read is made at all.
        for (last, running_now) in [
            (None, vec![]),
            (Some(&done), vec![]),
            (Some(&cut_off), vec![running(&rule.name, 40)]),
        ] {
            assert_eq!(
                read_last_boarding(&http, &base, &rule, last, &running_now).await,
                BoardingRead::NotAsked
            );
        }
        assert!(
            sor.asked.lock().unwrap().is_empty(),
            "no read when not needed"
        );

        // Refused: unread, with the reason.
        match read_last_boarding(&http, &base, &rule, Some(&cut_off), &[]).await {
            BoardingRead::Unread(why) => assert!(why.contains("403"), "{why}"),
            other => panic!("a refused read is unread: {other:?}"),
        }
        let asked = sor.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1, "one read, and a 4xx is not re-asked");
        assert!(
            asked[0].contains(r#""kind": "pr-train""#) && !asked[0].contains("status"),
            "every train is a boarding — open, arrived or cancelled: {asked:?}"
        );

        // No train at all: unread, never "long ago".
        *sor.answer.lock().unwrap() = Some(json!({"data": [], "total": 0}));
        assert_eq!(
            read_last_boarding(&http, &base, &rule, Some(&cut_off), &[]).await,
            BoardingRead::Unread("no train is on record".into())
        );

        // The record: the newest opening, here a train that has arrived.
        *sor.answer.lock().unwrap() = Some(json!({"total": 2, "data": [
            {"id": "t2", "status": "closed", "opened_at": "2026-10-07T22:24:45.096947Z"},
            {"id": "t1", "status": "closed", "opened_at": "2026-10-07T20:36:30.141264Z"},
        ]}));
        match read_last_boarding(&http, &base, &rule, Some(&cut_off), &[]).await {
            BoardingRead::At(t) => {
                assert_eq!(t.timestamp(), utc(2026, 10, 7, 22, 24, 45).timestamp());
                // ... which is the reading under which the 23:07 pod boards.
                assert_eq!(
                    decide(
                        &rule,
                        utc(2026, 10, 7, 23, 7, 30),
                        Some(&cut_off),
                        Some(3),
                        Some(0),
                        &[],
                        Some(t)
                    ),
                    Decision::Fire(utc(2026, 10, 7, 23, 7, 0))
                );
            }
            other => panic!("the newest train's opening: {other:?}"),
        }
    }

    /// Two loops at once (the old pod not yet gone, a hand-run
    /// `boss train cadence --once`) never board twice, and reading the
    /// boarding record takes none of that away. In one minute both compute
    /// one firing id and the claim's primary key keeps one
    /// (`a_window_claims_exactly_once`). A minute apart, loop B sees
    /// loop A's claim with no outcome: once A's train is on record the
    /// track holds B, and when it clears the cooldown runs from A's
    /// boarding. In the seconds before A's train is on record B may fire,
    /// and its board waits a bounded turn on the conductor's lock, which A
    /// holds for the whole of its boarding (`lock_wait_budget` gives a
    /// board a bounded wait; `board()` re-reads the track under that lock).
    #[test]
    fn two_loops_racing_do_not_board_twice() {
        let rule = depth_rule(1, 30);
        let minute = utc(2026, 10, 7, 20, 3, 0);
        let (a_now, b_now) = (utc(2026, 10, 7, 20, 3, 4), utc(2026, 10, 7, 20, 3, 51));
        let a = decide(&rule, a_now, None, Some(2), Some(0), &[], None);
        let b = decide(&rule, b_now, None, Some(2), Some(0), &[], None);
        assert_eq!((&a, &b), (&Decision::Fire(minute), &Decision::Fire(minute)));
        assert_eq!(
            firing_id(&rule.name, minute),
            "cadence:train-board-on-dock-depth:2026-10-07T20:03Z",
            "one id for both, so one claim"
        );
        // A claimed it and is boarding; B, a minute on, reads A's claim.
        let a_claim = fired_rc(&rule, a_now, None);
        let a_train_opened = utc(2026, 10, 7, 20, 5, 30);
        // Held twice over: by the cooldown from A's boarding, and once
        // that has run by A's train on the track.
        let b_sees = |h, m| {
            decide(
                &rule,
                utc(2026, 10, 7, h, m, 0),
                Some(&a_claim),
                Some(1),
                Some(1),
                &[],
                Some(a_train_opened),
            )
        };
        assert_eq!(b_sees(20, 6), Decision::Hold);
        assert_eq!(b_sees(20, 36), Decision::TrackOccupied(1));
        // A's train cancels at 20:15 and A never wrote an outcome: the
        // cooldown still runs from A's boarding.
        assert_eq!(
            decide(
                &rule,
                utc(2026, 10, 7, 20, 16, 0),
                Some(&a_claim),
                Some(1),
                Some(0),
                &[],
                Some(a_train_opened)
            ),
            Decision::Hold
        );
        // And the loop that owns the in-flight claim never reads the
        // record or re-fires under itself.
        let own = [running(&rule.name, 50)];
        assert!(!needs_the_boarding_record(&rule, Some(&a_claim), &own));
        assert_eq!(
            decide(
                &rule,
                utc(2026, 10, 7, 20, 4, 4),
                Some(&a_claim),
                Some(2),
                Some(0),
                &own,
                None
            ),
            Decision::Hold
        );
        // The backstop outside this loop, read from the code that keeps it.
        assert_eq!(
            train::lock_wait_budget(&train::Phase::Board),
            train::REFRESH_LOCK_WAIT
        );
    }

    /// The legacy fallback compares the two ready-queue counts.
    #[test]
    fn board_reduced_the_dock_reads_the_fall() {
        // A fall is only a fallback signal; a hold can also cause one.
        assert!(board_reduced_the_dock(4, 1));
        assert!(board_reduced_the_dock(1, 0));
        // The dock held — an idle window (nothing genuinely boardable) or
        // a consist that skipped every car. New cars arriving mid-board
        // only raise `after`, so a rise still reads as "boarded nothing".
        assert!(!board_reduced_the_dock(4, 4));
        assert!(!board_reduced_the_dock(1, 1));
        assert!(!board_reduced_the_dock(1, 5));
    }

    #[test]
    fn an_idle_decision_releases_cooldown_even_when_a_hold_reduces_the_dock() {
        let decision = firing_decision(
            "board",
            0,
            Some(BoardDecision::NoBoardableCar {
                reason: "no train packet opened; the candidate was held".into(),
            }),
        );
        assert!(matches!(
            decision,
            Some(BoardDecision::NoBoardableCar { .. })
        ));
        // The candidate leaves the ready queue through a hold, not a train.
        let rc = recorded_rc("board", 0, board_reduced_the_dock(1, 0), decision.as_ref());
        assert_eq!(
            rc, IDLE_BOARD_RC,
            "the board's own no-departure record wins"
        );
    }

    #[test]
    fn a_departure_decision_keeps_cooldown_when_arrivals_hide_the_queue_fall() {
        let boarded = BoardDecision::Boarded { cars: 2 };
        let held = BoardDecision::Held {
            reason: "host unavailable".into(),
        };
        for verb in ["board", "run"] {
            assert_eq!(recorded_rc(verb, 0, false, Some(&boarded)), 0);
            assert_eq!(recorded_rc(verb, 0, true, Some(&held)), HELD_BOARD_RC);
            assert_eq!(recorded_rc(verb, 1, true, Some(&held)), 1);
            assert_eq!(recorded_rc(verb, 1, false, Some(&boarded)), 1);
        }
        assert_eq!(recorded_rc("reconcile", 0, true, Some(&held)), 0);
    }

    /// 2026-09-06 ~16:19: `train-board-on-dock-depth` (min 1, cooldown 45)
    /// fired when the only thing at the dock was a car counted at probe
    /// time but held / branch-missing by the time boarding ran. The board
    /// boarded NOTHING, exited rc=0, and still burned the full 45-minute
    /// cooldown — so four green cars that parked ~16:29 waited until ~17:04
    /// to board. An idle board must be a no-op for the cooldown; a board
    /// that DID board a car must still start it.
    /// Backlog 96f02540: every departing firing records a decision. The
    /// board's own when it wrote one; a board that died without one is
    /// HELD, naming its exit — never nothing, which the yard would read as
    /// "nothing holds it"; and a verb that departs no train records none.
    #[test]
    fn every_board_firing_records_a_decision_and_a_dead_board_is_held() {
        let said = BoardDecision::NoBoardableCar {
            reason: "no train departed — every car on the dock is held".into(),
        };
        assert_eq!(
            firing_decision("board", 0, Some(said.clone())),
            Some(said.clone())
        );
        assert_eq!(
            firing_decision("board", 1, Some(said.clone())),
            Some(said),
            "its own words win over the exit"
        );
        match firing_decision("run", 3, None) {
            Some(BoardDecision::Held { reason }) => {
                assert!(reason.contains("exited 3"), "{reason}")
            }
            other => panic!("a dead board is held: {other:?}"),
        }
        assert_eq!(
            firing_decision("board", 0, None),
            None,
            "a dry run decided nothing"
        );
        assert_eq!(firing_decision("reconcile", 1, None), None);
        assert_eq!(firing_decision("refresh", 0, None), None);
    }

    /// The hand-back from the child: what it wrote is read once and the
    /// file removed; nothing written, or garbage, reads as nothing.
    #[test]
    fn the_childs_decision_is_read_once_from_its_file() {
        let dir = boss_testing::scratch_dir("cadence-decision");
        let path = dir.join("d.json");
        let d = BoardDecision::Boarded { cars: 2 };
        std::fs::write(&path, serde_json::to_string(&d).unwrap()).unwrap();
        assert_eq!(read_decision(&path), Some(d));
        assert!(!path.exists(), "read once, then gone");
        assert_eq!(read_decision(&path), None);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_decision(&path), None);
        assert_ne!(
            decision_path("cadence:board:2026-09-28T02:45Z"),
            decision_path("cadence:board:2026-09-28T02:46Z"),
            "one file per firing"
        );
    }

    #[test]
    fn an_idle_board_does_not_hold_the_cooldown() {
        // The recording contract: a departing board that ran cleanly
        // (rc 0) yet boarded nothing is recorded as an idle firing, NOT
        // the success rc that holds the cooldown...
        assert_eq!(recorded_rc("board", 0, false, None), IDLE_BOARD_RC);

        assert_eq!(recorded_rc("run", 0, false, None), IDLE_BOARD_RC);
        // ...while a board that boarded a car keeps rc 0 and holds it.
        assert_eq!(recorded_rc("board", 0, true, None), 0);
        // A real failure is recorded verbatim (the 2026-09-04 case
        // stands), and a non-departing verb is never an "idle board".
        assert_eq!(recorded_rc("board", 1, false, None), 1);
        assert_eq!(recorded_rc("reconcile", 0, false, None), 0);

        // End to end at the cooldown: the idle firing releases the window,
        // so cars that parked minutes later board at the next tick...
        let rule = depth_rule(1, 45);
        let fired_at = utc(2026, 9, 6, 16, 19, 0);
        let idle = fired_rc(&rule, fired_at, Some(recorded_rc("board", 0, false, None)));
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 9, 6, 16, 29, 0),
                Some(&idle),
                Some(4),
                None
            ),
            Some(utc(2026, 9, 6, 16, 29, 0)),
            "cars that park after an idle board must board next tick, not wait out the cooldown"
        );
        // ...whereas a productive board (rc 0) still holds the window.
        let productive = fired_rc(&rule, fired_at, Some(recorded_rc("board", 0, true, None)));
        assert_eq!(
            due_window(
                &rule,
                utc(2026, 9, 6, 16, 29, 0),
                Some(&productive),
                Some(4),
                None
            ),
            None,
            "a board that boarded a car must still start the 45-minute cooldown"
        );
    }

    #[test]
    fn queue_depth_never_fires_blind() {
        // Depth unknown (probe failed / not probed): hold, never fire.
        let rule = depth_rule(1, 1);
        assert_eq!(
            due_window(&rule, utc(2026, 8, 12, 12, 0, 0), None, None, None),
            None
        );
    }

    // -- registry parsing --------------------------------------------------

    #[test]
    fn at_times_parse_and_reject() {
        assert_eq!(
            parse_at_times(&serde_json::json!(["06:00", "18:30"])).unwrap(),
            vec![at(6, 0), at(18, 30)]
        );
        for bad in [
            serde_json::json!([]),
            serde_json::json!(["6am"]),
            serde_json::json!([600]),
            serde_json::json!("06:00"),
        ] {
            assert!(parse_at_times(&bad).is_err(), "accepted {bad}");
        }
    }

    // -- the heartbeat's next-due -----------------------------------------
    //
    // One journal line every N ticks says the loop is alive and what
    // it is waiting for — a hung loop and a quiet loop must not look
    // identical. `next_due` is the schedule half of that line.

    #[test]
    fn next_due_is_the_soonest_scheduled_window() {
        let rules = vec![wall_rule(10), clock_rule()];
        // 06:07: the wall grid's next bucket (06:10) beats 18:00.
        assert_eq!(
            next_due(&rules, utc(2026, 8, 12, 6, 7, 30)),
            Some(utc(2026, 8, 12, 6, 10, 0))
        );
    }

    #[test]
    fn next_due_rolls_a_clock_rule_to_tomorrow() {
        // 19:00 — both of today's windows (06:00, 18:00) are behind;
        // the promise is tomorrow 06:00.
        assert_eq!(
            next_due(&[clock_rule()], utc(2026, 8, 12, 19, 0, 0)),
            Some(utc(2026, 8, 13, 6, 0, 0))
        );
    }

    #[test]
    fn queue_depth_rules_promise_no_window() {
        // Depth rules fire on dock state, not on time — a registry of
        // only depth rules gives the heartbeat nothing to promise.
        assert_eq!(
            next_due(&[depth_rule(3, 120)], utc(2026, 8, 12, 6, 0, 0)),
            None
        );
        assert_eq!(next_due(&[], utc(2026, 8, 12, 6, 0, 0)), None);
    }

    // -- firing ids -------------------------------------------------------

    #[test]
    fn firing_id_is_deterministic_per_window() {
        let w = utc(2026, 8, 12, 6, 0, 0);
        assert_eq!(firing_id("train-window", w), firing_id("train-window", w));
        assert_eq!(
            firing_id("train-window", w),
            "cadence:train-window:2026-08-12T06:00Z"
        );
        // Seconds within the minute collapse to one id.
        assert_eq!(
            firing_id("r", utc(2026, 8, 12, 6, 0, 59)),
            firing_id("r", utc(2026, 8, 12, 6, 0, 1))
        );
    }

    // -- the per-rule in-flight guard --------------------------------------
    //
    // Job 9c5871fa, 2026-08-13 10:00–10:20Z: a reconcile that deployed
    // ran 30+ minutes INSIDE the tick, and for that whole window no
    // rule fired and no heartbeat printed — the scheduler went deaf
    // exactly when an operator wanted to know it was alive. Verbs now
    // spawn; these pin what the loop may decide while one is running.

    fn running(rule: &str, secs: u64) -> RunSnapshot {
        RunSnapshot {
            rule: rule.into(),
            elapsed: std::time::Duration::from_secs(secs),
        }
    }

    #[test]
    fn a_due_rule_with_nothing_in_flight_fires() {
        let rule = wall_rule(10);
        let last = fired(&rule, utc(2026, 8, 13, 10, 0, 0));
        assert_eq!(
            decide(
                &rule,
                utc(2026, 8, 13, 10, 10, 0),
                Some(&last),
                None,
                None,
                &[],
                None
            ),
            Decision::Fire(utc(2026, 8, 13, 10, 10, 0))
        );
    }

    #[test]
    fn the_same_rule_still_running_does_not_re_fire() {
        let rule = wall_rule(10);
        // 10:00 fired and is still deploying at 10:10. The next bucket
        // is due, but this rule already holds a verb — skip the window
        // and claim nothing, so the firing row stays honest.
        let last = fired(&rule, utc(2026, 8, 13, 10, 0, 0));
        assert_eq!(
            decide(
                &rule,
                utc(2026, 8, 13, 10, 10, 0),
                Some(&last),
                None,
                None,
                &[running("train-reconcile", 612)],
                None
            ),
            Decision::StillRunning(std::time::Duration::from_secs(612))
        );
    }

    #[test]
    fn a_different_rules_run_does_not_block_this_one() {
        // The guard is per rule, never global: the conductor's flock
        // arbitrates whether two verbs may actually proceed, and it
        // decides what the loser does — leave, or wait a bounded turn if
        // it is the starvable side (`train::lock_wait_budget`). This
        // loop adds no second lock.
        let rule = clock_rule(); // train-window
        let now = utc(2026, 8, 13, 18, 0, 0);
        assert_eq!(
            decide(
                &rule,
                now,
                None,
                None,
                Some(0),
                &[running("train-reconcile", 1_800)],
                None
            ),
            Decision::Fire(now)
        );
    }

    #[test]
    fn a_rule_that_is_not_due_holds_whatever_else_runs() {
        let rule = wall_rule(10);
        let last = fired(&rule, utc(2026, 8, 13, 10, 0, 0));
        let mid_bucket = utc(2026, 8, 13, 10, 5, 0);
        for r in [
            Vec::new(),
            vec![running("train-reconcile", 300)],
            vec![running("train-window", 300)],
        ] {
            assert_eq!(
                decide(&rule, mid_bucket, Some(&last), None, None, &r, None),
                Decision::Hold
            );
        }
    }

    // -- the track: one train at a time ------------------------------------

    #[test]
    fn a_due_departure_holds_while_a_train_is_on_the_track() {
        // Dock deep, cooldown long past, nothing in flight: due. But a
        // train is open, so the window is NOT claimed — the next tick
        // after it closes departs against the dock as it stands then.
        let rule = depth_rule(1, 45);
        let now = utc(2026, 9, 5, 8, 0, 0);
        assert_eq!(
            decide(&rule, now, None, Some(3), Some(1), &[], None),
            Decision::TrackOccupied(1)
        );
        assert_eq!(
            decide(&rule, now, None, Some(3), Some(0), &[], None),
            Decision::Fire(now),
            "the track clears the moment the previous train merges, or closes — arrived or cancelled alike"
        );
    }

    #[test]
    fn a_departure_never_leaves_blind() {
        // The probe failed: hold, exactly as a failed dock probe holds.
        let rule = depth_rule(1, 45);
        assert_eq!(
            decide(
                &rule,
                utc(2026, 9, 5, 8, 0, 0),
                None,
                Some(3),
                None,
                &[],
                None
            ),
            Decision::TrackUnknown
        );
    }

    #[test]
    fn the_clock_window_waits_for_the_track_too() {
        // 18:05 is a `run` (reconcile then board). A train in flight at
        // the window holds it; the window is not lost — it stays due
        // and fires on the first clear tick — so serialization is a
        // property of departing, not of one cadence basis.
        let rule = clock_rule(); // 06:00 and 18:00
        let window = utc(2026, 9, 5, 18, 0, 0);
        assert_eq!(
            decide(&rule, window, None, None, Some(2), &[], None),
            Decision::TrackOccupied(2)
        );
        assert_eq!(
            decide(
                &rule,
                utc(2026, 9, 5, 18, 40, 0),
                None,
                None,
                Some(0),
                &[],
                None
            ),
            Decision::Fire(window),
            "the same 18:00 window fires once the track is clear"
        );
    }

    #[test]
    fn a_rule_that_departs_nothing_ignores_the_track() {
        // reconcile must run WHILE a train is in flight — it is what
        // lands the train. Holding it on the track would deadlock.
        let rule = wall_rule(10);
        let now = utc(2026, 9, 5, 8, 10, 0);
        assert_eq!(
            decide(&rule, now, None, None, Some(1), &[], None),
            Decision::Fire(now)
        );
        assert_eq!(
            decide(&rule, now, None, None, None, &[], None),
            Decision::Fire(now),
            "an unread track is no reason to skip a reconcile"
        );
        assert!(departs_a_train("board") && departs_a_train("run"));
        assert!(!departs_a_train("reconcile") && !departs_a_train("open:protocol-retro"));
    }

    /// The probe's count is `train::holds_the_track` over every open
    /// train (the predicate itself is pinned in train.rs `track_tests`;
    /// the whole-list read is `list_all_pages`, pinned below). A merged
    /// train waiting to converge is open but holds nothing — counting it
    /// is the deadlock of 2026-09-07 (f3796323).
    #[test]
    fn the_track_count_skips_a_merged_train() {
        let merged = json!({"id": "t1", "steps": [
            {"spec_slug": "merged", "title": "Merged into main", "status": "completed"},
            {"spec_slug": "converged", "title": "Cluster converged", "status": "ready"}
        ]});
        let pre_merge = json!({"id": "t2", "steps": [
            {"spec_slug": "merged", "title": "Merged into main", "status": "ready"}
        ]});
        let unread = json!({"id": "t3"});
        assert_eq!(track_holders(std::slice::from_ref(&merged)), 0);
        assert_eq!(track_holders(&[merged, pre_merge, unread]), 2);
        assert_eq!(track_holders(&[]), 0);
    }

    /// `probe_dock_depth` counts the dock through the shared paginator,
    /// so a dock deeper than one page is counted whole rather than
    /// clipped at 100 — otherwise the depth-driven board never fires
    /// when the backlog most needs draining. This pins the read the
    /// probe depends on (its per-job `parked_ready` fetch is HTTP-bound;
    /// `parked_ready` itself is tested in train.rs).
    #[tokio::test]
    async fn probe_dock_depth_reads_the_whole_dock() {
        let all: Vec<Value> = (0..150)
            .map(|i| json!({"id": format!("car-{i}")}))
            .collect();
        let all_ref = &all;
        let listed = train::list_all_pages(|offset| async move {
            let page: Vec<Value> = all_ref
                .iter()
                .skip(offset)
                .take(train::PAGE_LIMIT)
                .cloned()
                .collect();
            anyhow::Ok(Some(json!({
                "data": page,
                "total": all_ref.len(),
                "offset": offset,
                "limit": train::PAGE_LIMIT,
            })))
        })
        .await
        .unwrap();
        assert_eq!(
            listed.len(),
            150,
            "the dock must be read past page one or the depth board never fires"
        );
    }

    /// A RED THE DOCK STILL RETRIES FIRES NO TRAIN (backlog 2fccbfd6;
    /// MEDIUM 2 of the adversarial review of car 5eb1967e): this probe
    /// counted it through `parked_ready` alone, so a dock of red cars
    /// fired boards that departed nothing. BUT A GARAGED CAR STILL FIRES
    /// ONE (the re-review, A): the dock no longer re-gates it, so the board
    /// is the only path to the needs-human refusal and the stall alarm —
    /// excluding it left a dock of garaged cars silent. Read end to end:
    /// the probe's own two reads, against a jobs API holding a clean car,
    /// a red one and a garaged one.
    #[tokio::test]
    async fn the_dock_depth_does_not_count_a_car_whose_dock_regate_is_red() {
        use axum::extract::Path;
        use axum::routing::get;
        use axum::{Json, Router};
        let car = |id: &str, red: Option<bool>| {
            let mut md = json!({"branch": format!("feat/{id}")});
            if let Some(garaged) = red {
                md[boss_jobs::dock_red::BASE_REGATE] = json!({"main": "m", "head": "h",
                    boss_jobs::dock_red::RED: boss_jobs::dock_red::RegateRed {
                        gate_run: format!("gr-{id}"),
                        verdict: "failed".into(),
                        garaged,
                        ..Default::default()
                    }.to_value()});
            }
            json!({"id": id, "kind": "ship-a-change", "status": "open", "metadata": md,
                   "steps": [{"spec_slug": "review", "title": "Open for review",
                              "status": "ready", "metadata": {}}]})
        };
        let cars = vec![
            car("clean", None),
            car("red", Some(false)),
            car("garaged", Some(true)),
        ];
        let listed = cars.clone();
        let app = Router::new()
            .route(
                "/api/jobs",
                get(move || {
                    let l = listed.clone();
                    async move { Json(json!({"data": l, "total": l.len()})) }
                }),
            )
            .route(
                "/api/jobs/{id}",
                get(move |Path(id): Path<String>| {
                    let c = cars.clone();
                    async move {
                        Json(
                            c.into_iter()
                                .find(|c| c["id"] == id.as_str())
                                .unwrap_or_default(),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let depth = probe_dock_depth(
            &crate::sor_client::machine_client().unwrap(),
            &format!("http://{addr}"),
        )
        .await
        .expect("the stub answers");
        assert_eq!(
            depth, 2,
            "the clean car, and the GARAGED one: a red the dock still retries fires no train, \
             but a garaged car must still fire a board — every tick while it stands, since \
             an idle board releases the cooldown — or nothing reaches the needs-human \
             refusal and the stall alarm (the re-review of car 5eb1967e, A and N3)"
        );
    }

    #[test]
    fn the_held_track_lines_say_why() {
        assert_eq!(
            track_occupied_line("train-board-on-dock-depth", 1),
            "train-board-on-dock-depth held — track occupied (1 open train) — departs when it clears"
        );
        assert_eq!(
            track_occupied_line("train-window", 2),
            "train-window held — track occupied (2 open trains) — departs when it clears"
        );
        assert_eq!(
            track_unknown_line("train-window"),
            "train-window held — open-train probe failed, not departing blind"
        );
    }

    #[test]
    fn the_still_running_line_names_the_rule_and_its_elapsed() {
        assert_eq!(
            still_running_line("train-reconcile", std::time::Duration::from_secs(612)),
            "train-reconcile still running (612s) — not re-firing"
        );
    }

    // -- the heartbeat under load ------------------------------------------

    #[test]
    fn the_heartbeat_reports_in_flight_work() {
        assert_eq!(
            heartbeat_line(
                30,
                3,
                Some(utc(2026, 8, 13, 10, 10, 0)),
                &[running("train-reconcile", 412)],
            ),
            "alive (tick 30, 3 rules, next due 2026-08-13T10:10Z, \
             running: train-reconcile 412s)"
        );
    }

    #[test]
    fn the_heartbeat_with_nothing_running_is_the_line_it_always_was() {
        assert_eq!(
            heartbeat_line(30, 3, Some(utc(2026, 8, 13, 10, 10, 0)), &[]),
            "alive (tick 30, 3 rules, next due 2026-08-13T10:10Z)"
        );
        // No rule carries a schedule (or the last tick failed): the
        // loop still says it is alive, with an honest "?".
        assert_eq!(
            heartbeat_line(60, 1, None, &[]),
            "alive (tick 60, 1 rules, next due ?)"
        );
    }

    #[test]
    fn the_heartbeat_lists_every_in_flight_run_in_a_stable_order() {
        assert_eq!(
            heartbeat_line(
                90,
                3,
                None,
                &[running("train-reconcile", 412), running("train-window", 7)],
            ),
            "alive (tick 90, 3 rules, next due ?, running: train-reconcile 412s, train-window 7s)"
        );
    }

    // -- elapsed-time accounting -------------------------------------------

    #[test]
    fn elapsed_truncates_to_whole_seconds_everywhere() {
        // The journal line and the firing row's runtime_secs are the
        // same number by construction — one conversion, read twice.
        let e = std::time::Duration::from_millis(412_900);
        assert_eq!(runtime_secs(e), 412);
        assert_eq!(
            completion_line("train-reconcile", "reconcile", 0, runtime_secs(e)),
            "train-reconcile verb=reconcile rc=0 in 412s"
        );
        assert_eq!(
            still_running_line("train-reconcile", e),
            "train-reconcile still running (412s) — not re-firing"
        );
    }

    #[test]
    fn a_long_deploy_reports_its_true_elapsed_time() {
        // The 9c5871fa shape: a core-crate change forces a full
        // workspace rebuild. Spawning must not cost the true runtime.
        let e = std::time::Duration::from_secs(31 * 60 + 7);
        assert_eq!(
            completion_line("train-reconcile", "reconcile", 0, runtime_secs(e)),
            "train-reconcile verb=reconcile rc=0 in 1867s"
        );
    }

    // -- the tracked-run registry ------------------------------------------

    #[tokio::test]
    async fn a_finished_run_stops_holding_its_rules_guard() {
        let mut runs = Runs::default();
        let (done, wait) = tokio::sync::oneshot::channel::<()>();
        runs.track(
            "train-reconcile",
            Instant::now(),
            tokio::spawn(async move {
                let _ = wait.await;
            }),
        );
        assert_eq!(runs.snapshot().len(), 1);
        runs.reap();
        assert_eq!(
            runs.snapshot().len(),
            1,
            "an unfinished run keeps its guard"
        );
        done.send(()).unwrap();
        assert!(runs.drain(None).await.is_empty());
        assert!(
            runs.snapshot().is_empty(),
            "a finished run releases its guard"
        );
    }

    #[tokio::test]
    async fn drain_reports_what_is_still_running_when_the_budget_expires() {
        // Shutdown semantics: the loop never claims a verb finished
        // that did not. Budget zero = report immediately, no wait.
        let mut runs = Runs::default();
        let (_hold, wait) = tokio::sync::oneshot::channel::<()>();
        runs.track(
            "train-reconcile",
            Instant::now(),
            tokio::spawn(async move {
                let _ = wait.await;
            }),
        );
        let left = runs.drain(Some(std::time::Duration::ZERO)).await;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].rule, "train-reconcile");
    }
}

// ---------------------------------------------------------------------------
// DB-backed tests — the registry seed and the exactly-once claim,
// pinned against real Postgres (boss_testing::TestDb).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod db_tests {
    use super::*;
    use chrono::TimeZone;

    /// The 114 seed loads through the same reader the loop uses: the
    /// two retired timers as data, plus the queue-depth rule — as
    /// reconciled by 123 to the row the conductor actually evaluates.
    ///
    /// This test is the reason 123 exists, from the other side. The
    /// boarding threshold was raised 4 -> 8 live on the running
    /// instance on 2026-08-13 and never migrated, so the seed said 4
    /// while production ran 8, and reading the system of record gave a
    /// confident wrong answer about why a train had not boarded. The
    /// assertion below is now the same number in both places, and it
    /// fails if they diverge again.
    ///
    /// Loading rides the real `/api/cadence/*` router here, so this
    /// test is also the cross-crate pin that the API serves every
    /// column the parser reads: an unserved calendar column makes
    /// `by_name("protocol-retro-daily")` panic "seed rule missing",
    /// which is the skipping-unreadable-rule scar made loud in CI.
    #[tokio::test(flavor = "multi_thread")]
    async fn seeded_rules_load_and_parse() {
        let db = boss_testing::TestDb::new().await;
        let base = serve_cadence_api(db.pool.clone()).await;
        let http = crate::sor_client::machine_client().unwrap();
        let rules = load_rules(&http, &base).await.unwrap();
        let by_name = |n: &str| {
            rules
                .iter()
                .find(|r| r.name == n)
                .unwrap_or_else(|| panic!("seed rule {n} missing"))
        };
        let reconcile = by_name("train-reconcile");
        assert_eq!(reconcile.verb, "reconcile");
        assert_eq!(reconcile.basis, Basis::Wall { every_minutes: 10 });
        let window = by_name("train-window");
        assert_eq!(window.verb, "run");
        // :05, not :00, since 134-cadence-window-off-grid.sql. The
        // reconcile rule fires every ten minutes on a grid anchored at
        // midnight, so a window at :00 lands in the same tick and loses
        // the conductor's flock — which is why this rule had never once
        // boarded a train. Five past is off that grid.
        assert_eq!(
            window.basis,
            Basis::Clock {
                at: vec![
                    NaiveTime::from_hms_opt(6, 5, 0).unwrap(),
                    NaiveTime::from_hms_opt(18, 5, 0).unwrap(),
                ],
            }
        );
        // THE CALENDAR RULE, AND THE REASON THIS ASSERTION EXISTS.
        //
        // This test passed while the loop could not read a calendar
        // rule at all. Every seeded rule was wall / clock / queue-depth,
        // so `rule_from_row`'s new branch was never exercised against a
        // real row — and `load_rules`' SELECT had not been widened to
        // fetch `cadence`, `anchor_date` or `business_calendar`. In
        // production the loader logged, every tick:
        //
        //     skipping unreadable rule protocol-retro-daily:
        //     no column found for name: cadence
        //
        // The rule was in the table and served over the API the whole
        // time; only the loop could not see it. A DB-backed test that
        // covers three of four bases is a test that covers the three
        // that already worked.
        let retro = by_name("protocol-retro-daily");
        assert_eq!(retro.verb, "open:protocol-retro");
        assert_eq!(
            retro.basis,
            Basis::Calendar {
                cadence: boss_core::calendar::Cadence::Daily,
                anchor: chrono::NaiveDate::from_ymd_opt(2026, 8, 28).unwrap(),
                at: NaiveTime::from_hms_opt(6, 10, 0).unwrap(),
                business_calendar: None,
            }
        );

        let depth = by_name("train-board-on-dock-depth");
        assert_eq!(depth.verb, "board");
        // 3 since 202609032030-cadence-supersede-by-name.sql. The
        // history: 114 started at 4, raised to 8 then 12 when a train
        // was expensive, dropped back to 4 (147) when a dock that never
        // exceeds 3-5 made 12 unreachable, and now 3 — finished work
        // should not wait for eleven friends (David 2026-09-03).
        //
        // WHY THIS ASSERTION MOVED TWICE-REMOVED. board-on-three
        // (202609031515) tried to set 3 and SILENTLY NO-OP'd: its
        // version-keyed retire missed the real active row against a
        // diverged version history (123), so the live value stayed 4
        // and this test kept asserting 4 — documenting the breakage
        // rather than catching it. The supersede-by-name migration
        // retires the active row BY NAME and this pin now asserts the
        // value that actually took: 3.
        //
        // This is why the number lives in exactly two places that must
        // move together — the migration seeds the row, this test pins
        // it (§9a). Until 2026-09-16 `--auto` gated a schema-only
        // change with "fixture + lints only" and SKIPPED the tests, so
        // editing the migration alone left this red until a crate
        // change dragged boss-cli back into scope; since backlog
        // 4711828d a migration scopes every crate that stands up a
        // TestDb, this one included. CAVEAT still live: this is the
        // CLUSTER SoR value; whether the boarding loop reads it depends
        // on resolving the conductor's cadence source (the-cluster-is-
        // the-system Q2) — the conductor move makes it moot.
        assert_eq!(
            depth.basis,
            Basis::QueueDepth {
                // 1 / 45 since 202609042110-a-lone-car-still-ships.sql.
                // The threshold stopped being a batch SIZE and became a
                // latency BOUND: at 3, a car whose neighbours had not
                // arrived waited for one of two daily clock windows, and
                // on 2026-09-04 two green cars sat with the next window
                // nine hours out. Boarding is now "whatever is waiting,
                // at most every 45 minutes" — batching still happens
                // opportunistically, it is simply no longer required.
                //
                // The cooldown is now the real control, and it is safe
                // to lean on: since
                // fix/a-failed-board-does-not-hold-the-window a firing
                // that FAILED no longer consumes its window, so a bad
                // board costs one tick instead of 45 minutes.
                min_depth: 1,
                cooldown_minutes: 45,
            }
        );
    }

    /// One window, one firing: the second claim of the same id loses,
    /// and the recorded firing holds the window on re-evaluation —
    /// the restart / second-instance idempotence contract end to end,
    /// through the same door the deployed loop uses.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_claims_exactly_once() {
        let db = boss_testing::TestDb::new().await;
        let base = serve_cadence_api(db.pool.clone()).await;
        let http = crate::sor_client::machine_client().unwrap();
        let rule = CadenceRule {
            name: "train-window".into(),
            verb: "run".into(),
            basis: Basis::Clock {
                at: vec![NaiveTime::from_hms_opt(6, 0, 0).unwrap()],
            },
        };
        let now = Utc.with_ymd_and_hms(2026, 8, 12, 6, 0, 30).unwrap();
        let window = due_window(&rule, now, None, None, None).expect("window due");
        let id = firing_id(&rule.name, window);

        assert!(
            claim_firing(&http, &base, &id, &rule, now, None)
                .await
                .unwrap()
        );
        // A concurrent instance (or a restart mid-verb) computes the
        // same id and must lose the claim.
        assert!(
            !claim_firing(&http, &base, &id, &rule, now, None)
                .await
                .unwrap()
        );

        // The recorded firing is what evaluation sees next tick.
        let last = last_firing(&http, &base, &rule.name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(last.firing_id, id);
        assert_eq!(last.fired_at, now);
        assert_eq!(due_window(&rule, now, Some(&last), None, None), None);

        // The outcome merges into the claim's detail row.
        // So does a board's decision (backlog 96f02540), and the rule's
        // last firing hands it back — the read the yard's hold takes.
        let decision = BoardDecision::NoBoardableCar {
            reason: "no train departed — every car on the dock is held".into(),
        };
        record_outcome(
            &http,
            &base,
            &id,
            &FiringOutcome {
                rc: 0,
                runtime_secs: 42,
                observations: None,
                board_decision: Some(decision.clone()),
            },
        )
        .await
        .unwrap();
        let detail: Value =
            sqlx::query_scalar("SELECT detail FROM cadence_firings WHERE firing_id = $1")
                .bind(&id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(detail.get("rc"), Some(&json!(0)));
        assert_eq!(detail.get("runtime_secs"), Some(&json!(42)));
        let last = last_firing(&http, &base, &rule.name)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(last.board_decision, Some(decision));
    }

    /// The registry is append-only with one live row per name: a
    /// second 'active' version of a seeded rule must be refused by
    /// the partial unique index (supersede = retire + insert).
    #[tokio::test(flavor = "multi_thread")]
    async fn one_active_row_per_rule_name() {
        let db = boss_testing::TestDb::new().await;
        let dup = sqlx::query(
            "INSERT INTO cadence_rules (name, version, status, verb, basis, every_minutes) \
             VALUES ('train-reconcile', 2, 'active', 'reconcile', 'wall', 5)",
        )
        .execute(&db.pool)
        .await;
        assert!(dup.is_err(), "second active train-reconcile row accepted");
    }

    /// The SAFE supersede idiom (202609032030): retire the active row
    /// BY NAME, insert the next version as MAX(version)+1. This must
    /// land the new depth from a DIVERGENT state — an active row whose
    /// version is NOT the one a version-keyed migration would name.
    /// That divergence (measured in 123) is exactly why board-on-three
    /// silently no-op'd: its `retire WHERE version = 3` missed the real
    /// active row, so depth 3 never took and the API kept serving 4.
    #[tokio::test(flavor = "multi_thread")]
    async fn supersede_by_name_lands_the_new_depth_from_a_divergent_state() {
        let db = boss_testing::TestDb::new().await;
        let name = "test-supersede-divergent";
        // The divergent state: the active row is version 7 — a version
        // NOT the one a version-keyed migration would try to retire.
        // This is the shape that silently no-op'd board-on-three: a
        // `retire WHERE version = 3` would miss version 7, leave it
        // active, and the new insert would be refused or skipped.
        sqlx::query(
            "INSERT INTO cadence_rules \
             (name, version, status, verb, basis, min_dock_depth, cooldown_minutes) \
             VALUES ($1, 7, 'active', 'board', 'queue-depth', 4, 120)",
        )
        .bind(name)
        .execute(&db.pool)
        .await
        .unwrap();

        // The SAFE idiom — retire by name, insert at MAX+1 — the exact
        // shape of migration 202609032030.
        sqlx::query(
            "UPDATE cadence_rules SET status = 'retired' WHERE name = $1 AND status = 'active'",
        )
        .bind(name)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO cadence_rules \
             (name, version, status, verb, basis, every_minutes, at_times, min_dock_depth, cooldown_minutes) \
             SELECT $1, COALESCE(MAX(version),0)+1, 'active', 'board', 'queue-depth', NULL, NULL, 3, 120 \
             FROM cadence_rules WHERE name = $1",
        )
        .bind(name)
        .execute(&db.pool)
        .await
        .expect("safe supersede must not be refused by the partial index");

        // Exactly one active row, version 8, depth 3 — the change took
        // from a state a version-keyed retire would have missed.
        let rows: Vec<(i32, i32)> = sqlx::query_as(
            "SELECT version, min_dock_depth FROM cadence_rules WHERE name = $1 AND status = 'active'",
        )
        .bind(name)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "exactly one active row after supersede");
        assert_eq!(rows[0].0, 8, "new version is MAX(7)+1");
        assert_eq!(rows[0].1, 3, "the live depth is the new 3, not the stale 4");
    }

    /// Serve the REAL `/api/cadence/*` router over a TestDb — the same
    /// wire, handlers and Pg adapter production mounts, on an
    /// ephemeral port. What these tests call "the surface" is not a
    /// lookalike.
    async fn serve_cadence_api(pool: sqlx::PgPool) -> String {
        let cadence = std::sync::Arc::new(boss_jobs::cadence::PgCadence::new(pool));
        // These tests drive the loop's half only; the write door is
        // mounted with nothing granted, as the router requires it.
        let app = boss_jobs::cadence::http::router(boss_jobs::cadence::http::CadenceApiState {
            repo: cadence.clone(),
            registry: cadence,
            policy: std::sync::Arc::new(boss_policy_client::FakePolicyClient::deny_all()),
            clock: std::sync::Arc::new(boss_clock_client::WallClockClient),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    /// THE PACKET'S CLAIM, AS A TEST (backlog a516f1f1): the loop
    /// fires on schedule, and `/api/cadence/rules/{name}/last-firing`
    /// on the system of record must report that firing — not `null`.
    ///
    /// `null` from that surface means "never fired", and the conductor,
    /// an operator, and every "why has the train not boarded" question
    /// read it exactly that way. A firing the surface cannot see is a
    /// firing recorded somewhere the system of record is not.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_observability_surface_reports_what_the_loop_records() {
        // The system of record: the database behind /api/cadence/*.
        let sor = boss_testing::TestDb::new().await;
        let base = serve_cadence_api(sor.pool.clone()).await;
        let http = crate::sor_client::machine_client().unwrap();

        // The loop fires a wall rule on schedule and records the
        // firing THE WAY THE LOOP RECORDS IT.
        let rule = CadenceRule {
            name: "train-reconcile".into(),
            verb: "reconcile".into(),
            basis: Basis::Wall { every_minutes: 10 },
        };
        let now = Utc.with_ymd_and_hms(2026, 8, 31, 6, 7, 0).unwrap();
        let window = due_window(&rule, now, None, None, None).expect("window due");
        let id = firing_id(&rule.name, window);
        // The RED run of this test recorded the firing the way the
        // loop did at origin/main — through its own BOSS_POSTGRES_URL
        // pool, a DIFFERENT database than the one behind the surface
        // (123-cadence-registry-reconcile.sql measured it: 244 firing
        // rows local, 0 on the system of record) — and the surface
        // answered null. The loop now has exactly one way to record a
        // firing: the same door the surface serves.
        assert!(
            claim_firing(&http, &base, &id, &rule, now, None)
                .await
                .unwrap()
        );

        // The operator's read: the public observability surface —
        // signed, because the door refuses a request with no identity
        // header (backlog e84de48e).
        let body: Value = http
            .get(format!(
                "{base}/api/cadence/rules/{}/last-firing",
                rule.name
            ))
            .header("x-boss-user", train::boss_user())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            body.get("firing_id").and_then(Value::as_str),
            Some(id.as_str()),
            "the surface answered {body} for a rule that just fired — null here \
             reads as 'never fired' while the loop fires on schedule"
        );
    }

    /// The other half of honesty: a rule that truly never fired stays
    /// `null`. The fix must make the surface see real firings, never
    /// invent one.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rule_that_never_fired_stays_null() {
        let sor = boss_testing::TestDb::new().await;
        let base = serve_cadence_api(sor.pool.clone()).await;
        let body = crate::sor_client::machine_client()
            .unwrap()
            .get(format!("{base}/api/cadence/rules/train-window/last-firing"))
            .header("x-boss-user", train::boss_user())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "null", "never-fired must stay null");
    }
}
