//! A STATION'S FLOW IS COUNTED OVER THE STEP RECORD, NOT REPLAYED
//! (design 7b8ed079, "Station membership is read, not replayed", car 1).
//!
//! Every station membership projection went stale on 2026-10-30 (urgent
//! b3572a26) and five cars into the replay found five different bounds.
//! The design's answer: a station's history comes from timestamps the
//! record already holds. A step carries two — `became_ready_at` (the
//! ready flip, schema 202609021000) and `completed_at` (the completion,
//! schema 202609081700) — and those two are the whole of a step's stay
//! at a station. So:
//!
//! - an ARRIVAL is a step that became ready at the station in the window;
//! - a DEPARTURE is a step that completed there in the window, which is
//!   also what the station served;
//! - BOTH COUNT ONLY A STAY THE RECORD HOLDS (backlog 1d5a01be): a step
//!   the station admits at its ready flip AND at its completion, or at
//!   its flip while it still stands there. So what arrived less what
//!   departed is the change in the steps standing at the station. A step
//!   whose stay the record holds one end of is neither, and is counted
//!   apart as UNRECORDED: one completed with no ready flip (every trigger
//!   a packet is created with, which stood in no queue; a step that went
//!   from pending straight to completed; one older than the stamp), one
//!   that became ready and was skipped or left open by its packet's close
//!   (the skip has no stamp), and one that was already working when a
//!   finished-work station took its packet in. The skip having no stamp
//!   is the one change in depth the two counts cannot say: a step that
//!   stood when the window opened and was skipped inside it left at no
//!   instant the record holds. Until then only the
//!   arrival asked for the flip, and on 2026-12-01 the gates read 191
//!   arrived and 287 departed in a day: two ready flips a run, and three
//!   completions;
//! - WAITING is the current queue, and AGE the oldest standing step's
//!   ready flip — both read off the open packets by the caller, not here.
//!
//! "At the station" is the station's own predicate (the registry stays the
//! definition, CLAUDE.md §9), asked of the packet AS ITS STEPS STOOD at
//! the instant, which the two stamps decide exactly: a step is completed
//! from `completed_at`, ready or active from `became_ready_at` until then,
//! and pending before. Three readings follow from the predicate's shape:
//!
//! - a STEP CLAUSE naming live work (no status, or ready/active among its
//!   statuses) puts the step it matches there, so that step's own ready
//!   flip and completion are the arrival and the departure;
//! - a step clause naming ONLY finished work (`design-decided`: a review
//!   step that is `completed`) holds the packet from that completion on,
//!   so every step of the packet that becomes ready or completes while it
//!   is held there moves through it;
//! - NO step clause (`gates`: an open gate-run) holds the whole packet,
//!   so every step of it does.
//!
//! WHAT IS READ AS IT STANDS NOW, stated rather than implied: the Job's
//! own fields — kind, tags, metadata. A station whose Job-level metadata
//! clause flips after a step completes counts that step against what the
//! packet says now. The Job STATUS clause is read as satisfied: the step
//! that closes a packet completed while it was open, and that departure
//! must count. ONE KIND OF STATION NEEDS MORE, AND ITS ROW SAYS SO
//! (backlog 11fb5155, design 5704c7dc): where the crossing is written on
//! the Job, or on another packet, and not on a step the predicate can
//! still see. The loading dock holds a car until boarding writes its
//! `train`, so a boarded car fails the predicate it arrived by; the step
//! that recorded the boarding is the train's. Such a row declares its
//! crossing steps ([`StationFlowMarks`]) and [`marked_flow`] counts those
//! completions. The design's rule for a step's station-at-the-time stays
//! a column the step records at completion, never a replay.

use std::borrow::Borrow;

use boss_core::job::{Job, JobId, JobStatus, Step, StepId, StepStatus};
use chrono::{DateTime, Utc};

use crate::station_queue::{StationPredicate, StepMatch};
use crate::stations::{FlowMark, StationFlowMarks};

/// One step as the window reads it: the row and its recorded ready flip,
/// `None` where the record holds none (a step that predates the stamp, or
/// one that never became ready).
#[derive(Debug, Clone, PartialEq)]
pub struct StampedStep {
    pub step: Step,
    pub ready_at: Option<DateTime<Utc>>,
}

/// A packet the window touched — one of its steps became ready or
/// completed inside it — with EVERY one of its steps, because whether a
/// packet stood at a station is a question about all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPacket {
    pub job: Job,
    pub steps: Vec<StampedStep>,
}

/// One station's counts in one window, in steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowFlow {
    /// Steps that became ready at the station in the window.
    pub arrived: u64,
    /// Steps that completed at the station in the window — what it served.
    pub departed: u64,
    /// Steps that became ready or completed there in the window and whose
    /// stay the record holds one end of, so they are in neither count
    /// above. Each is here once.
    pub unrecorded: u64,
}

/// What crossed a station whose row declares its marks
/// ([`StationFlowMarks`]), in what the marks count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MarkedFlow {
    pub arrived: u64,
    pub departed: u64,
}

/// The packets as the adapters read them: each Job with its steps, each
/// step stamped with `ready_at`'s answer for it. A step whose Job was not
/// read is dropped with it — the scope that admitted the step's packet is
/// the scope that reads the packet. Steps keep their order.
pub fn packets_of(
    jobs: Vec<Job>,
    steps: Vec<Step>,
    ready_at: impl Fn(&StepId) -> Option<DateTime<Utc>>,
) -> Vec<WindowPacket> {
    let mut by_job: std::collections::HashMap<JobId, Vec<StampedStep>> =
        std::collections::HashMap::new();
    for step in steps {
        let ready_at = ready_at(&step.id);
        by_job
            .entry(step.job_id)
            .or_default()
            .push(StampedStep { step, ready_at });
    }
    jobs.into_iter()
        .map(|job| WindowPacket {
            steps: by_job.remove(&job.id).unwrap_or_default(),
            job,
        })
        .collect()
}

/// The counts of ONE station (its predicate already bound to the caller,
/// [`StationPredicate::bind_self`]) over the packets the window touched,
/// for the instants `in_window` accepts.
pub fn station_window_flow(
    predicate: &StationPredicate,
    packets: &[impl Borrow<WindowPacket>],
    in_window: impl Fn(DateTime<Utc>) -> bool,
) -> WindowFlow {
    counted(packets, in_window, |packet, moving, t, edge| {
        there(predicate, packet, moving, t, edge)
    })
}

/// The counts of a GROUP over its subtree (backlog 42fed52a): the
/// DISTINCT steps that any node's predicate (each already bound) admits,
/// or that `addressed` places inside the subtree — the two halves of the
/// queue read's "at this station" (`http::stations::at_station`). Each
/// step is asked once and moves at most once, so a step two children's
/// predicates both admit crosses the group once: a sum of the children's
/// rows would count it twice, a figure the record does not state.
pub fn subtree_window_flow(
    predicates: &[StationPredicate],
    addressed: impl Fn(&WindowPacket, &Step) -> bool,
    packets: &[impl Borrow<WindowPacket>],
    in_window: impl Fn(DateTime<Utc>) -> bool,
) -> WindowFlow {
    counted(packets, in_window, |packet, moving, t, edge| {
        addressed(packet, &moving.step)
            || predicates
                .iter()
                .any(|predicate| there(predicate, packet, moving, t, edge))
    })
}

/// Every step the window touched, asked at its ready flip and at its
/// completion whether `admits` holds it there then, whichever of the two
/// the window holds: a move is counted where the record holds the whole
/// stay it belongs to (module header).
fn counted(
    packets: &[impl Borrow<WindowPacket>],
    in_window: impl Fn(DateTime<Utc>) -> bool,
    admits: impl Fn(&WindowPacket, &StampedStep, DateTime<Utc>, Edge) -> bool,
) -> WindowFlow {
    packets
        .iter()
        .map(Borrow::borrow)
        .flat_map(|packet: &WindowPacket| packet.steps.iter().map(move |moving| (packet, moving)))
        .fold(WindowFlow::default(), |flow, (packet, moving)| {
            let flipped = moving.ready_at.is_some_and(&in_window);
            let completed = moving.step.completed_at.is_some_and(&in_window);
            if !flipped && !completed {
                return flow;
            }
            let came = moving
                .ready_at
                .is_some_and(|t| admits(packet, moving, t, Edge::After));
            let left = moving
                .step
                .completed_at
                .is_some_and(|t| admits(packet, moving, t, Edge::Before));
            let whole = came && (left || stands(packet, moving));
            WindowFlow {
                arrived: flow.arrived + u64::from(whole && flipped),
                departed: flow.departed + u64::from(whole && completed),
                unrecorded: flow.unrecorded
                    + u64::from(!whole && ((came && flipped) || (left && completed))),
            }
        })
}

/// Whether the step still stands: working, on a packet that is open. A
/// packet that closed with a step still open left nobody to complete it.
fn stands(packet: &WindowPacket, moving: &StampedStep) -> bool {
    packet.job.status == JobStatus::Open
        && matches!(moving.step.status, StepStatus::Ready | StepStatus::Active)
}

/// The counts of a station whose row declares the steps that record its
/// crossings (backlog 11fb5155, design 5704c7dc): each mark's packets
/// whose step completed in the window, once each or once per entry of the
/// Job metadata list the mark names. `Err` is why the count cannot be
/// made, naming the packet: never a figure.
pub fn marked_flow(
    marks: &StationFlowMarks,
    packets: &[impl Borrow<WindowPacket>],
    in_window: impl Fn(DateTime<Utc>) -> bool,
) -> Result<MarkedFlow, String> {
    Ok(MarkedFlow {
        arrived: marked(&marks.arrived, packets, &in_window)?,
        departed: marked(&marks.departed, packets, &in_window)?,
    })
}

fn marked(
    mark: &FlowMark,
    packets: &[impl Borrow<WindowPacket>],
    in_window: impl Fn(DateTime<Utc>) -> bool,
) -> Result<u64, String> {
    packets
        .iter()
        .map(Borrow::borrow)
        .filter(|packet: &&WindowPacket| mark.counts(&packet.job))
        .filter(|packet| {
            packet.steps.iter().any(|s| {
                s.step.spec_slug.as_deref() == Some(mark.step.as_str())
                    && s.step.completed_at.is_some_and(&in_window)
            })
        })
        .map(|packet| mark.crossings(&packet.job))
        .sum()
}

/// Which side of an instant a packet is read on: just AFTER a step became
/// ready (it is then ready, and a step that completed at that same
/// instant — the predecessor that released it — is completed), or just
/// BEFORE a step completed (it is then still working, and so is any step
/// completing at that same instant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    After,
    Before,
}

/// Whether `moving` was at the station at `t`, read from `edge` of it.
fn there(
    predicate: &StationPredicate,
    packet: &WindowPacket,
    moving: &StampedStep,
    t: DateTime<Utc>,
    edge: Edge,
) -> bool {
    let job = &packet.job;
    // The status clause is read as satisfied (module header): the step
    // that closes a packet completed while it was open.
    let status = predicate.status.unwrap_or(job.status);
    if !predicate.job_fields_match(&job.kind, &status, &job.tags, &job.metadata) {
        return false;
    }
    match &predicate.step {
        None => true,
        Some(clause) if holds_finished_work(clause) => packet.steps.iter().any(|s| {
            as_of(s, t, edge)
                .iter()
                .any(|status| clause.matches_as(&s.step, *status))
        }),
        // The moving step itself is working at both edges; which of
        // ready or active it was the record does not say, so either one
        // the clause names is enough.
        Some(clause) => WORKING
            .iter()
            .any(|status| clause.matches_as(&moving.step, *status)),
    }
}

/// A clause that names statuses, none of them live work: it holds a
/// packet from a step's completion on (`design-decided`).
fn holds_finished_work(clause: &StepMatch) -> bool {
    !clause.status_in.is_empty()
        && !clause
            .status_in
            .iter()
            .any(|s| matches!(s, StepStatus::Ready | StepStatus::Active))
}

/// A working step is one of these; the record does not say which.
const WORKING: &[StepStatus] = &[StepStatus::Ready, StepStatus::Active];

/// Every status the step could have had at `t`, read from `edge`: the stamps
/// leave ready or active open while it was working. A step with neither stamp
/// keeps the status it holds now: the record has nothing earlier to say.
fn as_of(stamped: &StampedStep, t: DateTime<Utc>, edge: Edge) -> &[StepStatus] {
    let reached = |at: DateTime<Utc>| match edge {
        Edge::After => at <= t,
        Edge::Before => at < t,
    };
    let step = &stamped.step;
    match (stamped.ready_at, step.completed_at) {
        (_, Some(done)) if reached(done) => &[StepStatus::Completed],
        (Some(ready), _) if reached(ready) => WORKING,
        (Some(_), _) | (None, Some(_)) => &[StepStatus::Pending],
        (None, None) => std::slice::from_ref(&step.status),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boss_core::job::{JobId, JobStatus, Priority, Subject};
    use std::collections::BTreeMap;

    fn at(hour: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap() + chrono::Duration::hours(hour)
    }

    fn packet(kind: &str, status: JobStatus, steps: Vec<StampedStep>) -> WindowPacket {
        let mut job = Job::new(
            kind,
            Subject::new("custom", "x"),
            "t",
            "emp-1",
            Priority::Standard,
            at(0).date_naive(),
        );
        job.status = status;
        let steps = steps
            .into_iter()
            .map(|mut s| {
                s.step.job_id = job.id;
                s
            })
            .collect();
        WindowPacket { job, steps }
    }

    /// A step of `kind` with `slug`, ready at `ready` and completed at
    /// `done`, its status what those two say it is now.
    fn stamped(slug: &str, kind: &str, ready: Option<i64>, done: Option<i64>) -> StampedStep {
        let mut step = Step::new(JobId::new(), kind, slug, 0);
        step.spec_slug = Some(slug.to_string());
        step.metadata = serde_json::json!({"authority_role": "platform-admin"});
        step.status = match (ready, done) {
            (_, Some(_)) => StepStatus::Completed,
            (Some(_), None) => StepStatus::Ready,
            (None, None) => StepStatus::Pending,
        };
        step.completed_at = done.map(at);
        StampedStep {
            step,
            ready_at: ready.map(at),
        }
    }

    fn live_clause(kind: &str) -> StationPredicate {
        StationPredicate {
            status: Some(JobStatus::Open),
            step: Some(StepMatch {
                kind: Some(kind.into()),
                status_in: vec![StepStatus::Ready, StepStatus::Active],
                metadata_equals: BTreeMap::from([(
                    "authority_role".into(),
                    "platform-admin".into(),
                )]),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn window(from: i64, to: i64) -> impl Fn(DateTime<Utc>) -> bool {
        move |t| t >= at(from) && t <= at(to)
    }

    /// The live-work station counts its own steps: the one that became
    /// ready in the window arrived, the one that completed departed, and
    /// a step of another kind on the same packet is neither — even the
    /// one whose completion CLOSED the packet, which the open-status
    /// clause must not hide.
    #[test]
    fn a_live_work_station_counts_the_steps_its_clause_names() {
        let open = packet(
            "backlog-item",
            JobStatus::Open,
            vec![
                stamped("triage", "task", Some(1), Some(3)),
                stamped("build", "task", Some(3), None),
                stamped("filed", "trigger", Some(0), Some(1)),
            ],
        );
        let closed = packet(
            "backlog-item",
            JobStatus::Closed,
            vec![stamped("verify", "task", Some(2), Some(4))],
        );
        let flow = station_window_flow(&live_clause("task"), &[open, closed], window(2, 5));
        assert_eq!(
            flow,
            WindowFlow {
                arrived: 2,
                departed: 2,
                unrecorded: 0,
            }
        );
    }

    /// The record leaves ready or active open while a step works, so a
    /// station that names either one alone holds it then.
    #[test]
    fn a_working_step_is_held_by_a_station_that_names_either_working_status() {
        let working = packet(
            "backlog-item",
            JobStatus::Open,
            vec![stamped("build", "task", Some(3), None)],
        );
        for named in [StepStatus::Ready, StepStatus::Active] {
            let mut clause = live_clause("task");
            clause.step.as_mut().unwrap().status_in = vec![named];
            let flow = station_window_flow(&clause, std::slice::from_ref(&working), window(2, 5));
            assert_eq!(flow.arrived, 1, "{named:?}");
        }
    }

    /// The status a step had at an instant, from its two stamps: pending
    /// before the first of them, and what it holds now when it has none.
    #[test]
    fn a_steps_status_at_an_instant_is_read_off_its_stamps() {
        use StepStatus::{Completed, Pending, Skipped};
        let ready = stamped("build", "task", Some(3), None);
        let done = stamped("build", "task", Some(3), Some(5));
        let unstamped = stamped("build", "task", None, Some(5));
        for (case, step, hour, edge, want) in [
            (
                "before it was ready",
                &ready,
                2,
                Edge::After,
                &[Pending][..],
            ),
            (
                "as it became ready",
                &ready,
                3,
                Edge::Before,
                &[Pending][..],
            ),
            ("once it was ready", &ready, 3, Edge::After, WORKING),
            ("as it completed", &done, 5, Edge::Before, WORKING),
            ("once completed", &done, 5, Edge::After, &[Completed][..]),
            (
                "completed, never stamped ready",
                &unstamped,
                4,
                Edge::After,
                &[Pending][..],
            ),
        ] {
            assert_eq!(as_of(step, at(hour), edge), want, "{case}");
        }
        let mut neither = stamped("build", "task", None, None);
        neither.step.status = Skipped;
        assert_eq!(as_of(&neither, at(4), Edge::After), &[Skipped]);
    }

    /// A station that holds FINISHED work (`design-decided`: the review
    /// step completed) holds the packet from that completion on, so the
    /// steps that become ready and complete after it move through it —
    /// and the review step's own completion is the packet ARRIVING, not
    /// leaving.
    #[test]
    fn a_station_holding_finished_work_counts_what_moves_while_it_holds_the_packet() {
        let decided = StationPredicate {
            kind: Some("design-doc".into()),
            step: Some(StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Completed],
                ..Default::default()
            }),
            ..Default::default()
        };
        let doc = packet(
            "design-doc",
            JobStatus::Open,
            vec![
                stamped("review", "review-design", Some(1), Some(3)),
                stamped("fold", "task", Some(3), Some(4)),
                stamped("published", "outcome", Some(4), None),
            ],
        );
        let in_review = packet(
            "design-doc",
            JobStatus::Open,
            vec![
                stamped("review", "review-design", Some(3), None),
                stamped("fold", "task", None, None),
            ],
        );
        let flow = station_window_flow(&decided, &[doc, in_review], window(2, 5));
        assert_eq!(
            flow,
            WindowFlow {
                arrived: 2,
                departed: 1,
                unrecorded: 0,
            }
        );
    }

    /// No step clause holds the whole packet: every step of a member
    /// moves through it, and a packet of another kind is not there.
    #[test]
    fn a_station_with_no_step_clause_counts_every_step_of_its_packets() {
        let gates = StationPredicate {
            kind: Some("gate-run".into()),
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        let run = packet(
            "gate-run",
            JobStatus::Closed,
            vec![
                stamped("launched", "trigger", Some(1), Some(2)),
                stamped("record-verdict", "task", Some(2), Some(3)),
            ],
        );
        let other = packet(
            "pr-train",
            JobStatus::Open,
            vec![stamped("ci", "task", Some(2), Some(3))],
        );
        let flow = station_window_flow(&gates, &[run, other], window(2, 5));
        assert_eq!(
            flow,
            WindowFlow {
                arrived: 1,
                departed: 2,
                unrecorded: 0,
            }
        );
    }

    /// The window is the caller's: the previous window counts what this
    /// one does not, and an instant outside both counts in neither.
    #[test]
    fn the_window_decides_which_instants_count() {
        let p = packet(
            "backlog-item",
            JobStatus::Open,
            vec![
                stamped("a", "task", Some(1), Some(2)),
                stamped("b", "task", Some(6), Some(7)),
            ],
        );
        let station = live_clause("task");
        let packets = [p];
        assert_eq!(
            station_window_flow(&station, &packets, window(0, 3)),
            WindowFlow {
                arrived: 1,
                departed: 1,
                unrecorded: 0,
            }
        );
        assert_eq!(
            station_window_flow(&station, &packets, window(5, 8)),
            WindowFlow {
                arrived: 1,
                departed: 1,
                unrecorded: 0,
            }
        );
        assert_eq!(
            station_window_flow(&station, &packets, window(3, 5)),
            WindowFlow::default()
        );
    }

    /// A Job-level clause still decides: a packet whose metadata the
    /// station refuses moves through nothing there.
    #[test]
    fn a_job_level_clause_still_refuses_a_packet() {
        let mut station = live_clause("task");
        station.metadata_absent = vec!["proof_probe".into()];
        let mut p = packet(
            "ship-a-change",
            JobStatus::Open,
            vec![stamped("a", "task", Some(1), Some(2))],
        );
        p.job.metadata = serde_json::json!({"proof_probe": "true"});
        assert_eq!(
            station_window_flow(&station, &[p], window(0, 3)),
            WindowFlow::default()
        );
    }

    /// A subtree of one predicate and no address IS that station: the
    /// group count is the leaf count on every fixture above, so widening
    /// a group to its subtree cannot move a leaf (backlog 42fed52a).
    #[test]
    fn a_subtree_of_one_predicate_counts_what_that_station_counts() {
        let decided = StationPredicate {
            kind: Some("design-doc".into()),
            step: Some(StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Completed],
                ..Default::default()
            }),
            ..Default::default()
        };
        let packets = [
            packet(
                "backlog-item",
                JobStatus::Open,
                vec![
                    stamped("triage", "task", Some(1), Some(3)),
                    stamped("build", "task", Some(3), None),
                ],
            ),
            packet(
                "design-doc",
                JobStatus::Open,
                vec![
                    stamped("review", "review-design", Some(1), Some(3)),
                    stamped("fold", "task", Some(3), Some(4)),
                ],
            ),
        ];
        for station in [live_clause("task"), decided] {
            assert_eq!(
                subtree_window_flow(
                    std::slice::from_ref(&station),
                    |_, _| false,
                    &packets,
                    window(2, 5)
                ),
                station_window_flow(&station, &packets, window(2, 5)),
            );
        }
    }

    /// The group counts DISTINCT steps: one two predicates both admit,
    /// or one a predicate admits and the address also places, moved once.
    #[test]
    fn a_subtree_counts_each_step_once() {
        let gates = StationPredicate {
            kind: Some("gate-run".into()),
            ..Default::default()
        };
        let run = packet(
            "gate-run",
            JobStatus::Open,
            vec![
                stamped("launched", "trigger", Some(1), Some(2)),
                stamped("record-verdict", "task", Some(2), Some(3)),
            ],
        );
        let item = packet(
            "backlog-item",
            JobStatus::Open,
            vec![stamped("build", "task", Some(2), Some(4))],
        );
        let both = [gates, live_clause("task")];
        let addressed = |packet: &WindowPacket, _: &Step| packet.job.kind == "gate-run";
        assert_eq!(
            subtree_window_flow(&both, addressed, &[run, item], window(0, 5)),
            WindowFlow {
                arrived: 3,
                departed: 3,
                unrecorded: 0,
            }
        );
    }

    /// One life of a step, as the record holds it: its stamps and the
    /// status it ended in.
    fn life(ready: Option<i64>, done: Option<i64>, status: StepStatus) -> StampedStep {
        let mut s = stamped("work", "task", ready, done);
        s.step.status = status;
        s
    }

    /// THE COUNT RULE (backlog 1d5a01be): over every window, what arrived
    /// less what departed is the change in the steps standing there — for
    /// a step clause and for a whole packet, through every life a step
    /// has. The depth is worked out from the lives themselves, never from
    /// the counts.
    #[test]
    fn arrivals_less_departures_are_the_change_in_depth() {
        use StepStatus::{Active, Completed, Pending, Ready, Skipped};
        let gates = StationPredicate {
            kind: Some("backlog-item".into()),
            status: Some(JobStatus::Open),
            ..Default::default()
        };
        let open = packet(
            "backlog-item",
            JobStatus::Open,
            vec![
                // Served: ready, then completed; one of them at one instant.
                life(Some(1), Some(4), Completed),
                life(Some(3), Some(6), Completed),
                life(Some(5), Some(5), Completed),
                // Standing: ready, and claimed.
                life(Some(2), None, Ready),
                life(Some(7), None, Active),
                // Waiting, and never opened.
                life(None, None, Pending),
                life(None, None, Skipped),
                // Created completed, and completed from pending.
                life(None, Some(3), Completed),
                life(None, Some(6), Completed),
                // Opened and skipped: the record dates one end.
                life(Some(4), None, Skipped),
                // Opened and put back: likewise.
                life(Some(4), None, Pending),
            ],
        );
        // Closed on its one served step, with another left open.
        let closed = packet(
            "backlog-item",
            JobStatus::Closed,
            vec![
                life(Some(2), Some(5), Completed),
                life(Some(3), None, Ready),
            ],
        );
        // (ready, completed) of every stay the record holds whole.
        let stays: [(i64, Option<i64>); 6] = [
            (1, Some(4)),
            (3, Some(6)),
            (5, Some(5)),
            (2, None),
            (7, None),
            (2, Some(5)),
        ];
        let depth = |hour: i64| {
            stays
                .iter()
                .filter(|(ready, done)| *ready <= hour && done.is_none_or(|d| d > hour))
                .count() as i64
        };
        let packets = [open, closed];
        for (station, name) in [(live_clause("task"), "a step clause"), (gates, "no clause")] {
            for from in 0..8 {
                for to in from..9 {
                    let flow =
                        station_window_flow(&station, &packets, |t| t > at(from) && t <= at(to));
                    assert_eq!(
                        flow.arrived as i64 - flow.departed as i64,
                        depth(to) - depth(from),
                        "{name}, {from} to {to}: {flow:?}"
                    );
                }
            }
            assert_eq!(
                station_window_flow(&station, &packets, window(0, 9)),
                WindowFlow {
                    arrived: 6,
                    departed: 4,
                    // Two completions with no flip; three flips with no end.
                    unrecorded: 5,
                },
                "{name}"
            );
        }
    }

    /// The same at a station that holds FINISHED work: a step that was
    /// already working when the packet got there did not arrive, so it
    /// does not depart either, and the row says it saw one end of it.
    #[test]
    fn a_step_working_before_the_packet_arrived_departs_from_nowhere() {
        let decided = StationPredicate {
            kind: Some("design-doc".into()),
            step: Some(StepMatch {
                slug: Some("review".into()),
                status_in: vec![StepStatus::Completed],
                ..Default::default()
            }),
            ..Default::default()
        };
        let doc = packet(
            "design-doc",
            JobStatus::Open,
            vec![
                stamped("review", "review-design", Some(1), Some(3)),
                stamped("beside", "task", Some(2), Some(5)),
                stamped("fold", "task", Some(3), Some(4)),
            ],
        );
        let seen = |to| station_window_flow(&decided, std::slice::from_ref(&doc), window(0, to));
        let whole = WindowFlow {
            arrived: 1,
            departed: 1,
            unrecorded: 0,
        };
        assert_eq!(
            seen(6),
            WindowFlow {
                unrecorded: 1,
                ..whole
            }
        );
        // Its flip is in the window and was not here; its completion, which
        // was, is not.
        assert_eq!(seen(4), whole);
    }

    /// A step the window does not touch is in no figure, recorded or not.
    #[test]
    fn a_step_outside_the_window_is_in_no_figure() {
        let item = packet(
            "backlog-item",
            JobStatus::Open,
            vec![
                life(None, Some(1), StepStatus::Completed),
                life(Some(1), None, StepStatus::Skipped),
                // Skipped here, and it became ready before the window: the
                // record has no instant in it to count.
                life(Some(2), None, StepStatus::Skipped),
            ],
        );
        assert_eq!(
            station_window_flow(&live_clause("task"), &[item], window(3, 6)),
            WindowFlow::default()
        );
    }

    // -- marks (backlog 11fb5155) ------------------------------------------

    fn marks() -> StationFlowMarks {
        serde_json::from_value(serde_json::json!({
            "arrived": {"kind": "car", "step": "gate"},
            "departed": {"kind": "train", "step": "collect", "each": "aboard",
                         "closed_outcome_in": ["arrived"]},
        }))
        .expect("marks read")
    }

    /// A packet whose one step `slug` completed at hour `done`.
    fn done(kind: &str, slug: &str, status: JobStatus, aboard: serde_json::Value) -> WindowPacket {
        let mut p = packet(kind, status, vec![stamped(slug, "task", Some(0), Some(2))]);
        p.job.metadata = aboard;
        p
    }

    /// A mark's packet counts while it is open, and closed only on an
    /// outcome the mark names; with none named, on any. A draft and a
    /// cancelled JOB are neither open nor closed on an outcome.
    #[test]
    fn a_mark_counts_an_open_packet_and_a_closed_one_by_its_outcome() {
        use serde_json::json;
        let two = |outcome: &str| json!({"aboard": ["a", "b"], "outcome": outcome});
        for (status, metadata, departed) in [
            (JobStatus::Open, json!({"aboard": ["a", "b"]}), 2),
            (JobStatus::Open, two("cancelled"), 2),
            (JobStatus::Closed, two("arrived"), 2),
            (JobStatus::Closed, two("cancelled"), 0),
            (JobStatus::Closed, two("merge-lost"), 0),
            (JobStatus::Closed, json!({"aboard": ["a", "b"]}), 0),
            (JobStatus::Cancelled, two("arrived"), 0),
            (JobStatus::Draft, two("arrived"), 0),
            (JobStatus::Open, json!({}), 0),
            (JobStatus::Open, json!({"aboard": []}), 0),
        ] {
            let train = done("train", "collect", status, metadata.clone());
            let car = done("car", "gate", status, json!({}));
            assert_eq!(
                marked_flow(&marks(), &[train, car], window(0, 5)),
                Ok(MarkedFlow {
                    arrived: 1,
                    departed
                }),
                "{status:?} {metadata}"
            );
        }
    }

    /// The step, the kind and the window each decide; a packet crosses
    /// once however its other steps stand.
    #[test]
    fn a_mark_counts_its_own_step_of_its_own_kind_in_the_window() {
        use serde_json::json;
        let open = JobStatus::Open;
        let mut both = done("car", "gate", open, json!({}));
        both.steps.push(stamped("gate", "task", Some(1), Some(3)));
        let waiting = packet("car", open, vec![stamped("gate", "task", Some(1), None)]);
        let packets = [
            both,
            waiting,
            done("car", "review", open, json!({})),
            done("item", "gate", open, json!({})),
            done("train", "gate", open, json!({"aboard": ["a"]})),
            done("car", "collect", open, json!({"aboard": ["a"]})),
        ];
        let flow = |from, to| marked_flow(&marks(), &packets, window(from, to));
        assert_eq!(
            flow(0, 5),
            Ok(MarkedFlow {
                arrived: 1,
                departed: 0
            })
        );
        assert_eq!(flow(4, 9), Ok(MarkedFlow::default()));
    }

    /// A list the mark names that is not a list is no figure: the reason
    /// names the key and the packet, and a packet the mark does not count
    /// is not asked for one.
    #[test]
    fn a_list_that_is_not_one_is_refused_naming_the_packet() {
        use serde_json::json;
        for value in [json!("a"), json!(2), json!({}), json!(null), json!(true)] {
            let train = done(
                "train",
                "collect",
                JobStatus::Open,
                json!({"aboard": value}),
            );
            let id = train.job.id.to_string();
            let why = marked_flow(&marks(), std::slice::from_ref(&train), window(0, 5))
                .expect_err("no figure");
            assert!(why.contains(&id) && why.contains("`aboard`"), "{why}");
            assert_eq!(
                marked_flow(&marks(), &[train], window(4, 9)),
                Ok(MarkedFlow::default()),
                "a train the window does not hold is not asked"
            );
        }
        let lost = done(
            "train",
            "collect",
            JobStatus::Closed,
            json!({"aboard": "a"}),
        );
        assert_eq!(
            marked_flow(&marks(), &[lost], window(0, 5)),
            Ok(MarkedFlow::default())
        );
    }
}
