//! NEXT UP — the top board's third row (backlog 74569e94, design
//! ea906603 Q3, decided 2026-09-27; car 3).
//!
//! David, 2026-09-26: show "upcoming events for the IT department that
//! are relevant, like the next train departure". Every one of them was
//! already derivable and none was served: the next board from the
//! cadence rows, the dock and the last departure; a train's arrival from
//! the measured transits; a credential's rotation from the registry. So
//! it is a field on `GET /api/yard/regions`, computed here once, and
//! `boss orient` prints the same rows.
//!
//! THREE EVENTS (design b31eb68e, feedback d0d46f02, David 2026-09-30:
//! "I don't really care about gate results and frequent rules"). The gate
//! line and the dispatcher's scheduled rules are not on the board, and the
//! cut to [`CAP`] is made here, so every surface prints the same three.
//!
//! ONE DEFINITION EACH. The board and the trains are read off
//! the yard status this same pass built ([`YardStatus`]) — its boarding
//! block is the conductor's decision re-derived and pinned there, its
//! ETA is the arrivals' own measurement — so this module converts those
//! answers into instants and never re-decides one. A credential's
//! rotation comes from the registry row, which declares a policy but no
//! period: a `scheduled` row is listed without a time and says so, because a date the
//! registry does not hold would be a belief typed into the board (Q4's
//! rule for the host windows, applied to rotations).
//!
//! NOTHING SILENTLY ABSENT. A source that could not be read is a row
//! with `unread` set and its reason, never a missing row: an empty list
//! reads as "nothing is coming", which is a claim. A source that WAS
//! read and has nothing coming contributes nothing. An event that is
//! coming but has no time (an ETA the history cannot support, a board
//! waiting on the track) is a row with `at: null` and its `basis`
//! saying why.
//!
//! Pure: the handler reads, this computes.

use chrono::{DateTime, Duration, NaiveTime, Utc};
use serde::{Deserialize, Serialize};

use crate::credentials::CredentialRow;
use crate::yard::{BoardingPredicate, Reading, TrainEta, TrainPhase, TrainStatus, YardStatus};

/// How many events the board carries: the next three, the timed ones
/// soonest first and then the ones with no time (design b31eb68e). An
/// unread source rides after them uncounted, because one left off would
/// read as nothing coming.
pub const CAP: usize = 3;

/// Where a row came from, in words a reader can follow to the source.
pub const SOURCE_CADENCE: &str = "cadence registry + loading dock";
pub const SOURCE_TRAINS: &str = "open trains + measured arrivals";
pub const SOURCE_CREDENTIALS: &str = "credentials registry";

/// What kind of event a row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NextKind {
    /// The next board on dock depth (the queue-depth cadence rule).
    TrainBoard,
    /// The next clock window a train boards at (the clock cadence rule).
    TrainWindow,
    /// A train on the track and when it is expected to arrive.
    InTransit,
    /// A credential whose rotation is scheduled.
    RotationDue,
}

/// One upcoming event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextEvent {
    pub kind: NextKind,
    pub title: String,
    /// When, UTC — a surface converts it to the viewer's zone. `None`
    /// when no time can be given; `basis` then says why, and `unread`
    /// says whether that is because the source could not be read.
    pub at: Option<DateTime<Utc>>,
    /// `true` when `at` is an estimate (a median, a cooldown landing on
    /// a tick) rather than a time a registry schedules — drawn "~".
    pub estimate: bool,
    /// What the countdown counts to and what `at` rests on — or, with no
    /// `at`, why there is none.
    pub basis: String,
    /// The read the row came from (`SOURCE_*`).
    pub source: String,
    /// The source could not be read, and why. `at` is then null.
    pub unread: Option<String>,
    /// `true` when `unread` is a REFUSAL by policy scope rather than a
    /// read that failed ([`NextUpInputs::withheld`]). A flag, so a
    /// surface never tells the two apart by the words of `unread`
    /// (backlog 1805bac0, CLAUDE.md 9a). Absent from the wire when
    /// false, so a full scope's rows are unchanged.
    #[serde(default, skip_serializing_if = "crate::borders::is_false")]
    pub withheld: bool,
}

/// Everything the row is computed from.
pub struct NextUpInputs<'a> {
    /// This pass's yard status: the boarding block and the trains.
    pub yard: &'a YardStatus,
    /// The credentials registry, or why it could not be read.
    pub credentials: &'a Result<Vec<CredentialRow>, String>,
    /// WITHHELD FROM THIS CALLER, and why (backlog 0964ba80): the
    /// registry is not scoped by packet, so a caller whose scope does not
    /// read every packet is not handed it. It is then one row saying it
    /// was withheld — never a missing row, which reads as "nothing is
    /// coming", and never "could not be read", a failure's words for a
    /// refusal. `credentials` is not consulted.
    pub withheld: Option<&'a str>,
    pub now: DateTime<Utc>,
}

/// The board's row: the next [`CAP`] events, timed ones soonest first and
/// then those with no time; then every source that could not be read.
pub fn next_up(inputs: &NextUpInputs<'_>) -> Vec<NextEvent> {
    let now = inputs.now;
    let y = inputs.yard;
    let mut rows = board_rows(&y.boarding, &y.trains, now);
    rows.extend(transit_rows(&y.trains, now));
    match inputs.withheld {
        Some(why) => rows.push(withheld_row(why)),
        None => rows.extend(rotation_rows(inputs.credentials)),
    }

    let (unread, read): (Vec<NextEvent>, Vec<NextEvent>) =
        rows.into_iter().partition(|r| r.unread.is_some());
    let (mut timed, untimed): (Vec<NextEvent>, Vec<NextEvent>) =
        read.into_iter().partition(|r| r.at.is_some());
    // Soonest first; a tie by kind then title, so two reads of one yard
    // answer in one order.
    timed.sort_by(|a, b| (a.at, a.kind, &a.title).cmp(&(b.at, b.kind, &b.title)));
    let coming = timed.into_iter().chain(untimed).take(CAP);
    coming.chain(unread).collect()
}

fn row(kind: NextKind, title: String, source: &str) -> NextEvent {
    NextEvent {
        kind,
        title,
        at: None,
        estimate: false,
        basis: String::new(),
        source: source.to_string(),
        unread: None,
        withheld: false,
    }
}

fn unread_row(kind: NextKind, title: &str, source: &str, why: String) -> NextEvent {
    NextEvent {
        basis: format!("{source} could not be read"),
        unread: Some(why),
        ..row(kind, title.to_string(), source)
    }
}

/// The source not scoped by packet, as one row saying it was withheld
/// from this caller (backlog 0964ba80). `unread` carries the reason, so a
/// surface draws it with the unread sources — no time, the reason beside
/// it — and `basis` says WITHHELD, not a failed read.
fn withheld_row(why: &str) -> NextEvent {
    NextEvent {
        basis: format!("the {SOURCE_CREDENTIALS} is withheld from this caller"),
        unread: Some(format!("withheld: {why}")),
        withheld: true,
        ..row(
            NextKind::RotationDue,
            "credential rotations".to_string(),
            SOURCE_CREDENTIALS,
        )
    }
}

fn cars(n: usize) -> String {
    format!("{n} car{} waiting", if n == 1 { "" } else { "s" })
}

/// A train before its merge holds the track for every departing rule —
/// the conductor's single-track check (`yard::holds_the_track`), read
/// here off the phase the status already judged.
fn holds_the_track(t: &TrainStatus) -> bool {
    matches!(
        t.phase,
        TrainPhase::Boarding | TrainPhase::AwaitingCi | TrainPhase::AwaitingMerge
    )
}

/// The depth board and the clock window, from the boarding block — the
/// conductor's decision as the yard status re-derives it. A time is
/// given only where the block answers one: the cooldown's minutes, or
/// nothing holding (the next tick). Every other hold — the track, the
/// threshold — has no clock, and the block's own `next_board` sentence
/// says what clears it.
fn board_rows(b: &BoardingPredicate, trains: &[TrainStatus], now: DateTime<Utc>) -> Vec<NextEvent> {
    const TITLE: &str = "next train board";
    if b.cadence_reading == Reading::Unread {
        return vec![unread_row(
            NextKind::TrainBoard,
            TITLE,
            SOURCE_CADENCE,
            crate::yard::CADENCE_UNREAD.to_string(),
        )];
    }
    let on_track = trains.iter().filter(|t| holds_the_track(t)).count();
    let mut out = Vec::new();
    if let Some(threshold) = b.dock_threshold {
        out.push(match b.dock_depth {
            None => unread_row(
                NextKind::TrainBoard,
                TITLE,
                SOURCE_CADENCE,
                crate::yard::DEPTH_UNREAD.to_string(),
            ),
            Some(d) => {
                let base = row(
                    NextKind::TrainBoard,
                    format!("{TITLE}, {}", cars(d)),
                    SOURCE_CADENCE,
                );
                let met = i64::try_from(d).unwrap_or(i64::MAX) >= i64::from(threshold);
                // A board in progress (5b392fd4) has no next time either:
                // the next board follows this one's outcome, and the
                // cooldown it started would promise one too early.
                if !met || on_track > 0 || b.hold.board_in_progress {
                    NextEvent {
                        basis: b.hold.next_board.clone(),
                        ..base
                    }
                } else if b.hold.last_board_reading == Reading::Unread {
                    unread_row(
                        NextKind::TrainBoard,
                        &base.title,
                        SOURCE_CADENCE,
                        crate::yard::FIRING_UNREAD.to_string(),
                    )
                } else if b.hold.cooldown_remaining_minutes.is_none()
                    && b.hold.held_because.is_some()
                {
                    // The board's own last tick refused (backlog 96f02540):
                    // the block states that decision, and there is no time
                    // to give until the board decides otherwise.
                    NextEvent {
                        basis: b.hold.next_board.clone(),
                        ..base
                    }
                } else {
                    let (at, basis) = match b.hold.cooldown_remaining_minutes {
                        Some(m) => (
                            now + Duration::minutes(i64::from(m)),
                            format!(
                                "the depth rule's {}-minute cooldown clears{}; the board lands \
                                 on the conductor's next tick after it",
                                b.cooldown_minutes.unwrap_or_default(),
                                b.hold
                                    .last_board_at
                                    .map(|l| format!(" (last board {})", l.format("%H:%MZ")))
                                    .unwrap_or_default()
                            ),
                        ),
                        None => (
                            now,
                            "nothing holds it: it boards on the conductor's next tick".to_string(),
                        ),
                    };
                    NextEvent {
                        at: Some(at),
                        estimate: true,
                        basis,
                        ..base
                    }
                }
            }
        });
    }
    if !b.at_times.is_empty() {
        let title = match b.dock_depth {
            Some(0) => "clock window — the dock is empty, nothing to board".to_string(),
            Some(d) => format!("clock window — boards the {}", cars(d)),
            None => "clock window".to_string(),
        };
        let track = if on_track > 0 {
            "; held while a train holds the track"
        } else {
            ""
        };
        let base = row(NextKind::TrainWindow, title, SOURCE_CADENCE);
        out.push(match next_window(&b.at_times, now) {
            Some(at) => NextEvent {
                at: Some(at),
                basis: format!(
                    "the clock rule's windows ({} UTC); the board lands on the conductor's \
                     next tick after it{track}",
                    b.at_times.join(", ")
                ),
                ..base
            },
            None => NextEvent {
                basis: format!(
                    "the clock rule's at_times ({}) do not read as HH:MM, so no window can be \
                     placed",
                    b.at_times.join(", ")
                ),
                ..base
            },
        });
    }
    out
}

/// The first of `at_times` (HH:MM, UTC) strictly after `now` — today's
/// if one is still ahead, else tomorrow's first. `None` when none parse.
fn next_window(at_times: &[String], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let today = now.date_naive();
    at_times
        .iter()
        .filter_map(|s| NaiveTime::parse_from_str(s, "%H:%M").ok())
        .flat_map(|t| {
            [today, today + Duration::days(1)]
                .map(|d| DateTime::from_naive_utc_and_offset(d.and_time(t), Utc))
        })
        .filter(|at| *at > now)
        .min()
}

/// Each train not yet arrived, at its measured ETA — or with the reason
/// the history cannot give one.
fn transit_rows(trains: &[TrainStatus], now: DateTime<Utc>) -> Vec<NextEvent> {
    trains
        .iter()
        .filter(|t| t.phase != TrainPhase::Arrived)
        .map(|t| {
            let base = row(
                NextKind::InTransit,
                format!("{} — {}, expected", t.title, t.phase.label()),
                SOURCE_TRAINS,
            );
            match &t.eta {
                TrainEta::Estimate {
                    leg,
                    remaining_seconds,
                    basis,
                    overdue,
                    ..
                } => NextEvent {
                    at: Some(now + Duration::seconds(*remaining_seconds)),
                    estimate: true,
                    basis: format!(
                        "{leg}: {basis}{}",
                        if *overdue {
                            " — OVERDUE: past the 90th percentile of every measured arrival"
                        } else {
                            ""
                        }
                    ),
                    ..base
                },
                TrainEta::Unknown { reason } => NextEvent {
                    basis: reason.clone(),
                    ..base
                },
            }
        })
        .collect()
}

/// The credentials whose rotation is scheduled. The registry declares
/// the policy and never a period, so a scheduled row has no time and
/// says so; an on-demand row has nothing coming.
fn rotation_rows(credentials: &Result<Vec<CredentialRow>, String>) -> Vec<NextEvent> {
    match credentials {
        Err(why) => vec![unread_row(
            NextKind::RotationDue,
            "credential rotations",
            SOURCE_CREDENTIALS,
            why.clone(),
        )],
        Ok(rows) => rows
            .iter()
            .filter(|c| c.rotation_policy == "scheduled")
            .map(|c| NextEvent {
                basis: format!(
                    "rotation_policy is scheduled, but the registry declares no rotation \
                     period, so when it falls due cannot be said (last rotated {})",
                    c.rotated_at
                        .map_or_else(|| "— none recorded".to_string(), |t| t.to_rfc3339())
                ),
                ..row(
                    NextKind::RotationDue,
                    format!("rotation: {}", c.id),
                    SOURCE_CREDENTIALS,
                )
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yard::{ActiveGate, BoardHold, Gates};

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const NOW: &str = "2026-09-27T17:08:00Z";

    /// A read boarding block: depth rule 1 car / 30 min cooldown, clock
    /// windows 06:05 and 18:05, `depth` cars waiting.
    fn boarding(depth: Option<usize>, cooldown_left: Option<u32>) -> BoardingPredicate {
        BoardingPredicate {
            dock_threshold: Some(1),
            cooldown_minutes: Some(30),
            at_times: vec!["06:05".into(), "18:05".into()],
            dock_depth: depth,
            threshold_met: depth.map(|d| d >= 1),
            cadence_reading: Reading::Read,
            summary: String::new(),
            hold: BoardHold {
                held_because: cooldown_left.map(|m| format!("cooldown — {m} min left")),
                board_in_progress: false,
                cooldown_remaining_minutes: cooldown_left,
                cooldown_rule: Some("train-board-on-dock-depth".into()),
                last_board_at: Some(t("2026-09-27T16:46:00Z")),
                last_board_reading: Reading::Read,
                next_board: "boards on the next tick once the cooldown clears".into(),
            },
        }
    }

    fn yard(boarding: BoardingPredicate) -> YardStatus {
        let mut y = crate::yard::build_status(crate::yard::YardInputs::default());
        y.boarding = boarding;
        y.gates = Gates {
            capacity: 2,
            active: vec![],
            queued: vec![],
            typical_seconds: None,
            floor: None,
        };
        y
    }

    fn train(title: &str, phase: TrainPhase, eta: TrainEta) -> TrainStatus {
        TrainStatus {
            id: "2f0c1d7e-0000-0000-0000-000000000000".into(),
            title: title.into(),
            phase,
            at_step: None,
            block: None,
            ci_result: None,
            pr_url: None,
            car_count: 3,
            channel: None,
            boarded_at: None,
            eta,
        }
    }

    fn cred(id: &str, policy: &str) -> CredentialRow {
        CredentialRow {
            id: id.into(),
            kind: "forgejo-access-token".into(),
            issuer: "forge".into(),
            principal: "claude".into(),
            scopes: serde_json::json!([]),
            storage_location: "boss/forge-token/token".into(),
            consumers: serde_json::json!([]),
            rotation_policy: policy.into(),
            rotated_at: None,
            notes: String::new(),
            retired_at: None,
        }
    }

    fn run(y: &YardStatus, creds: Result<Vec<CredentialRow>, String>) -> Vec<NextEvent> {
        next_up(&NextUpInputs {
            yard: y,
            credentials: &creds,
            withheld: None,
            now: t(NOW),
        })
    }

    fn of(rows: &[NextEvent], kind: NextKind) -> Vec<&NextEvent> {
        rows.iter().filter(|r| r.kind == kind).collect()
    }

    /// The design's own example: three cars waiting under a cooldown
    /// with 22 minutes left board at 17:30, the 18:05 window after it.
    #[test]
    fn the_next_board_is_when_the_cooldown_clears_and_the_window_is_scheduled() {
        let rows = run(&yard(boarding(Some(3), Some(22))), Ok(vec![]));
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board.len(), 1, "{rows:#?}");
        assert_eq!(board[0].at, Some(t("2026-09-27T17:30:00Z")));
        assert!(board[0].estimate);
        assert!(
            board[0].title.contains("3 cars waiting"),
            "{}",
            board[0].title
        );
        assert!(board[0].basis.contains("cooldown"), "{}", board[0].basis);
        assert_eq!(board[0].source, SOURCE_CADENCE);

        let window = of(&rows, NextKind::TrainWindow);
        assert_eq!(window.len(), 1, "{rows:#?}");
        assert_eq!(window[0].at, Some(t("2026-09-27T18:05:00Z")));
        assert!(!window[0].estimate, "a window is scheduled, not estimated");
        // Soonest first.
        assert_eq!(rows[0].kind, NextKind::TrainBoard);
        assert_eq!(rows[1].kind, NextKind::TrainWindow);
    }

    /// Backlog 96f02540, the measured case end to end: the board refused
    /// on its last tick (every car held), recorded that on its firing, and
    /// the boarding block built from the cadence rows and that firing says
    /// so — so NEXT UP, and `boss orient` which prints it, never says
    /// "nothing holds it" while the board is refusing. Built through
    /// `yard::boarding_predicate`, the path the regions handler takes, not
    /// a hand-made block.
    #[test]
    fn a_board_that_refused_on_its_last_tick_is_never_nothing_holds_it() {
        use crate::board_decision::{BoardDecision, NoDeparture};
        use crate::cadence::{CadenceRuleRow, LastFiring};
        use crate::yard::{BoardFirings, BoardingReadings};
        let rule = CadenceRuleRow {
            name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: "queue-depth".into(),
            every_minutes: None,
            at_times: None,
            min_dock_depth: Some(1),
            cooldown_minutes: Some(30),
            cadence: None,
            anchor_date: None,
            business_calendar: None,
        };
        let refusal = NoDeparture::HeldOnEdges {
            cars: "5a1b2c3d, 6e7f8a9b".into(),
            needs_human: String::new(),
        };
        let decision = BoardDecision::from(&refusal);
        let last = LastFiring {
            firing_id: "cadence:train-board-on-dock-depth:2026-09-27T17:07Z".into(),
            fired_at: t("2026-09-27T17:07:00Z"),
            rc: Some(-2),
            observations: None,
            board_decision: Some(decision.clone()),
        };
        let b = crate::yard::boarding_predicate(
            &[rule],
            Some(7),
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            0,
            Some(t(NOW)),
            BoardingReadings::default(),
        );
        let rows = run(&yard(b), Ok(vec![]));
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board.len(), 1, "{rows:#?}");
        assert_eq!(board[0].at, None, "a refusing board has no time to promise");
        assert!(
            !board[0].basis.contains("nothing holds it"),
            "{}",
            board[0].basis
        );
        assert!(
            board[0].basis.contains(&decision.line()),
            "the board's own words: {}",
            board[0].basis
        );
    }

    /// Backlog 5b392fd4: a board that fired a minute ago and has recorded
    /// no outcome is assembling its train. NEXT UP (and `boss orient`,
    /// which prints it) used to promise the next board when its cooldown
    /// clears — a time for a board that has not finished the current one.
    /// Built through `yard::boarding_predicate`, the handler's path.
    #[test]
    fn a_board_in_progress_promises_no_next_board_time() {
        use crate::cadence::{CadenceRuleRow, LastFiring};
        use crate::yard::{BoardFirings, BoardingReadings};
        let rule = CadenceRuleRow {
            name: "train-board-on-dock-depth".into(),
            verb: "board".into(),
            basis: "queue-depth".into(),
            every_minutes: None,
            at_times: None,
            min_dock_depth: Some(1),
            cooldown_minutes: Some(30),
            cadence: None,
            anchor_date: None,
            business_calendar: None,
        };
        let last = LastFiring {
            firing_id: "cadence:train-board-on-dock-depth:2026-09-27T17:07Z".into(),
            fired_at: t("2026-09-27T17:07:00Z"),
            rc: None,
            observations: None,
            board_decision: None,
        };
        let b = crate::yard::boarding_predicate(
            &[rule],
            Some(3),
            BoardFirings {
                depth: Some(&last),
                clock: None,
            },
            0,
            Some(t(NOW)),
            BoardingReadings::default(),
        );
        assert!(b.hold.board_in_progress, "{b:?}");
        let rows = run(&yard(b), Ok(vec![]));
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board.len(), 1, "{rows:#?}");
        assert_eq!(board[0].at, None, "{rows:#?}");
        assert_eq!(
            board[0].basis, "when the board in progress records its outcome",
            "{rows:#?}"
        );
    }

    /// Past the last window of the day, the next is tomorrow's first.
    #[test]
    fn the_window_after_the_last_of_the_day_is_tomorrows_first() {
        let mut y = yard(boarding(Some(0), None));
        y.boarding.hold.next_board = "boards on the next tick once the dock reaches 1".into();
        let rows = next_up(&NextUpInputs {
            yard: &y,
            credentials: &Ok(vec![]),
            withheld: None,
            now: t("2026-09-27T19:00:00Z"),
        });
        let window = of(&rows, NextKind::TrainWindow);
        assert_eq!(window[0].at, Some(t("2026-09-28T06:05:00Z")));
        assert!(window[0].title.contains("empty"), "{}", window[0].title);
        // Below the threshold the depth board has no time, and says why.
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board[0].at, None);
        assert_eq!(board[0].unread, None);
        assert!(
            board[0].basis.contains("dock reaches 1"),
            "{}",
            board[0].basis
        );
    }

    /// A train holding the track: the board waits for it and gives no
    /// time of its own, and the train's arrival is the median estimate.
    #[test]
    fn a_train_in_transit_is_its_estimate_and_the_board_waits_on_the_track() {
        let mut y = yard(boarding(Some(2), None));
        y.boarding.hold.held_because = Some("track occupied (1 open train)".into());
        y.boarding.hold.next_board = "boards on the next tick once the track clears".into();
        y.trains = vec![train(
            "PR train 2026-09-27 16:46",
            TrainPhase::AwaitingCi,
            TrainEta::Estimate {
                leg: "boarding → arrival".into(),
                remaining_seconds: 13 * 60,
                remaining_low_seconds: 300,
                remaining_high_seconds: 3000,
                sample_size: 10,
                basis: "median of recent arrivals".into(),
                overdue: false,
            },
        )];
        let rows = run(&y, Ok(vec![]));
        let transit = of(&rows, NextKind::InTransit);
        assert_eq!(transit[0].at, Some(t("2026-09-27T17:21:00Z")));
        assert!(transit[0].estimate);
        assert!(transit[0].title.contains("PR train 2026-09-27 16:46"));
        assert!(transit[0].basis.contains("median"), "{}", transit[0].basis);
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board[0].at, None);
        assert!(board[0].basis.contains("track"), "{}", board[0].basis);
        // The clock window waits on the track too, and says so.
        let window = of(&rows, NextKind::TrainWindow);
        assert!(window[0].basis.contains("track"), "{}", window[0].basis);
    }

    /// An ETA the history cannot support is listed with its reason.
    #[test]
    fn an_unknown_eta_is_a_row_without_a_time_saying_why() {
        let mut y = yard(boarding(Some(0), None));
        y.trains = vec![train(
            "PR train",
            TrainPhase::Deploying,
            TrainEta::Unknown {
                reason: "too little history to measure".into(),
            },
        )];
        let rows = run(&y, Ok(vec![]));
        let transit = of(&rows, NextKind::InTransit);
        assert_eq!(transit[0].at, None);
        assert_eq!(transit[0].unread, None);
        assert!(transit[0].basis.contains("too little history"));
    }

    /// Design b31eb68e: a gate's verdict is not an event David reads for,
    /// so a busy gate floor adds no row.
    #[test]
    fn a_busy_gate_floor_adds_no_row() {
        let mut y = yard(boarding(Some(0), None));
        let idle = run(&y, Ok(vec![]));
        y.gates.typical_seconds = Some(15 * 60);
        y.gates.active = vec![ActiveGate {
            branch: "feat/a".into(),
            packet_id: "p1".into(),
            since: "2026-09-27T17:00:00Z".into(),
            stale: false,
            train: None,
            ..Default::default()
        }];
        assert_eq!(run(&y, Ok(vec![])), idle);
    }

    /// UNREAD IS A ROW. The registry unread shows as a row with the
    /// reason, after every read row.
    #[test]
    fn a_source_that_cannot_be_read_is_an_unread_row_with_its_reason() {
        let rows = run(
            &yard(boarding(Some(0), None)),
            Err("credentials registry: connection reset".into()),
        );
        let rot = of(&rows, NextKind::RotationDue);
        assert_eq!(rot.len(), 1);
        assert!(
            rot[0]
                .unread
                .as_deref()
                .unwrap()
                .contains("connection reset")
        );
        // Unread rows ride last.
        assert!(rows.last().unwrap().unread.is_some());
        assert!(rows.first().unwrap().unread.is_none());

        // The cadence rows unread: the board is unread, not "nothing boards".
        let mut b = boarding(None, None);
        b.cadence_reading = Reading::Unread;
        let rows = run(&yard(b), Ok(vec![]));
        let board = of(&rows, NextKind::TrainBoard);
        assert_eq!(board.len(), 1);
        assert!(board[0].unread.is_some(), "{board:#?}");
        assert!(of(&rows, NextKind::TrainWindow).is_empty());

        // The dock unread: the depth board is unread.
        let rows = run(&yard(boarding(None, None)), Ok(vec![]));
        let board = of(&rows, NextKind::TrainBoard);
        assert!(
            board[0]
                .unread
                .as_deref()
                .unwrap()
                .contains(crate::yard::DEPTH_UNREAD),
            "{board:#?}"
        );
    }

    /// The registry declares a rotation POLICY and no period: on-demand
    /// rows have nothing coming, a scheduled row is listed without a
    /// time, saying so.
    #[test]
    fn a_scheduled_rotation_without_a_period_is_listed_without_a_time() {
        let rows = run(
            &yard(boarding(Some(0), None)),
            Ok(vec![
                cred("boss-dev-forge-token", "on-demand"),
                cred("cloudflare-tunnel-credentials", "scheduled"),
            ]),
        );
        let rot = of(&rows, NextKind::RotationDue);
        assert_eq!(rot.len(), 1, "{rot:#?}");
        assert!(rot[0].title.contains("cloudflare-tunnel-credentials"));
        assert_eq!(rot[0].at, None);
        assert_eq!(rot[0].unread, None);
        assert!(
            rot[0].basis.contains("no rotation period"),
            "{}",
            rot[0].basis
        );
    }

    /// THREE EVENTS, across the timed and the untimed (design b31eb68e
    /// Q3): soonest first, then those with no time, and an unread source
    /// beside them, never counted out.
    #[test]
    fn the_board_holds_three_events_and_every_unread_source() {
        let eta = |minutes: i64| TrainEta::Estimate {
            leg: "boarding → arrival".into(),
            remaining_seconds: minutes * 60,
            remaining_low_seconds: 0,
            remaining_high_seconds: 0,
            sample_size: 10,
            basis: "median of recent arrivals".into(),
            overdue: false,
        };
        let mut y = yard(boarding(Some(0), None));
        // One timed (the window) and four with no time: the cut falls
        // among the untimed.
        let creds = || {
            Ok(vec![
                cred("a", "scheduled"),
                cred("b", "scheduled"),
                cred("c", "scheduled"),
            ])
        };
        let rows = run(&y, creds());
        assert_eq!(rows.len(), CAP, "{rows:#?}");
        assert_eq!(rows[0].kind, NextKind::TrainWindow);
        assert!(rows[1..].iter().all(|r| r.at.is_none()), "{rows:#?}");

        // Four timed: the soonest three, and the latest is cut.
        y.trains = vec![
            train("third", TrainPhase::Deploying, eta(30)),
            train("first", TrainPhase::Deploying, eta(10)),
            train("second", TrainPhase::Deploying, eta(20)),
        ];
        let rows = run(&y, Err("connection reset".into()));
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(rows.len(), CAP + 1, "{titles:?}");
        for (title, name) in titles.iter().zip(["first", "second", "third"]) {
            assert!(title.starts_with(name), "{titles:?}");
        }
        assert_eq!(rows[CAP].unread.as_deref(), Some("connection reset"));
    }
}
