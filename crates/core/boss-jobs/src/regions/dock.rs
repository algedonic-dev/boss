//! THE DOCK: cars gated green and parked, waiting for the boarding
//! depth — and the ordering edges that can hold one back, judged by the
//! conductor's own function (backlog 4142d821, design cf820810 Q7).

use super::*;

/// Each parked car that declares an ordering edge, with the conductor's
/// OWN judgement of it — `car::boards_after_outcome`, the function the
/// conductor boards by — so the dock and the conductor cannot disagree
/// about whether a car can board (backlog 4142d821, design cf820810 Q7).
/// A car that declares no edge is not listed; a declared predecessor with
/// no reading in [`RegionInputs::predecessors`] is judged unreadable,
/// which HOLDS, as the conductor holds it (backlog c303aa90).
pub(crate) fn dock_edges<'a>(
    inputs: &RegionInputs<'a>,
) -> Vec<(&'a crate::yard::DockCar, crate::car::EdgeOutcome)> {
    use crate::car::{Predecessor, boards_after_of, boards_after_outcome};
    let status: &'a YardStatus = inputs.status;
    status
        .dock
        .iter()
        .filter_map(|d| {
            let (job, _) = inputs.cars.iter().find(|(j, _)| j.id.to_string() == d.id)?;
            let declared = boards_after_of(&job.metadata)?;
            let pred = inputs
                .predecessors
                .iter()
                .find(|(id, _)| *id == declared)
                .map(|(_, p)| p.clone())
                .unwrap_or_else(|| {
                    Predecessor::Unreadable("the predecessor was not read on this pass".into())
                });
            Some((d, boards_after_outcome(&declared, &pred)))
        })
        .collect()
}

/// The predecessors the held cars wait behind, of one hold kind, each
/// named once however many cars wait behind it.
fn behind_of(holds: &[&crate::car::EdgeHold], kind: &str) -> Vec<String> {
    holds
        .iter()
        .filter(|h| h.kind == kind)
        .fold(Vec::new(), |mut names: Vec<String>, h| {
            if !names.contains(&h.behind) {
                names.push(h.behind.clone());
            }
            names
        })
}

/// The held cars counted by the brake that holds each, in a fixed order:
/// "2 on an operator's hold, 1 on a red re-gate". Empty when none is
/// held. A brake whose cars carry what each is owed says that too
/// ([`held_by_owed`]): "21 on an operator's hold: 15 owed a re-review, 3
/// owed a repair, 3 not judged".
fn held_by_kind(held: &[crate::yard::HeldCar]) -> String {
    use crate::yard::CarHoldKind;
    [CarHoldKind::Operator, CarHoldKind::RegateRed]
        .into_iter()
        .filter_map(|kind| {
            let cars: Vec<&crate::yard::HeldCar> = held.iter().filter(|h| h.kind == kind).collect();
            let n = cars.len();
            (n > 0).then(|| match held_by_owed(&cars) {
                owed if owed.is_empty() => format!("{n} {}", kind.label()),
                owed => format!("{n} {}: {owed}", kind.label()),
            })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Held cars counted by what each is OWED ([`crate::yard::held_car_owed`],
/// backlog 8493ca22), in [`crate::yard::HeldCarOwed::ALL`]'s order, and
/// the cars no judgement reached counted as "not judged" — never folded
/// into a class, since an unread run is not a car owed nothing. Empty
/// when no car carries a judgement: the pure read-model, a red re-gate,
/// or a caller who read none of them, which keeps the count it had.
fn held_by_owed(cars: &[&crate::yard::HeldCar]) -> String {
    let named: Vec<String> = crate::yard::HeldCarOwed::ALL
        .into_iter()
        .filter_map(|owed| {
            let n = cars.iter().filter(|h| h.owed == Some(owed)).count();
            (n > 0).then(|| format!("{n} {}", owed.label()))
        })
        .collect();
    if named.is_empty() {
        return String::new();
    }
    let unjudged = cars.iter().filter(|h| h.owed.is_none()).count();
    named
        .into_iter()
        .chain((unjudged > 0).then(|| format!("{unjudged} not judged")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// THE DOCK: cars parked, and whether they can board. Busy when the
/// boarding depth is met — a train is due — and troubled when the dock
/// row could not be read (an unread dock is not an empty one, 52fed017).
/// The trend is the DOCK WAIT: how long the cars that boarded in the
/// window stood on the dock first, from the car's `gate` stamp to its
/// train's `collect` stamp.
///
/// A CAR THE CONDUCTOR WILL REFUSE IS NOT A TRAIN DUE (backlog 4142d821,
/// design cf820810 Q7). Three cars once sat unable to board for nine and
/// a half hours while this region said "the boarding depth is met, a
/// train is due" — the sentence it says two minutes after a healthy
/// departure — because only the conductor ever asked whether a car
/// could board. So the parked cars' declared ordering edges are judged
/// here by the conductor's own function ([`dock_edges`]), and while any
/// car is held on one the region says "N parked, M cannot board (waiting
/// behind X)" and asks for attention (past its hold) rather than promising a train. An edge that
/// can NEVER clear — an abandoned or missing predecessor — troubles the
/// region: the conductor refuses it identically every window until a
/// person acts, and a troubled thing must look troubled. So does an edge
/// whose predecessor could not be read: the conductor holds that car
/// too (backlog c303aa90), and the region says so as a read failure.
pub(super) fn dock(inputs: &RegionInputs<'_>, w: &Windows) -> Region {
    let status = inputs.status;
    let boarded_at: std::collections::HashMap<String, Instant> = inputs
        .open_trains
        .iter()
        .chain(inputs.closed_trains.iter())
        .filter_map(|(j, s)| {
            let collect = step_done_at(find_step(s, "collect", "Collect what is ready to board"))?;
            Some((j.id.to_string(), collect))
        })
        .collect();
    let waits = inputs.cars.iter().filter_map(|(car, steps)| {
        let train = car.metadata.get("train").and_then(Value::as_str)?;
        let boarded = *boarded_at.get(train)?;
        let parked = step_done_at(find_step(steps, crate::car::GATE_SLUG, crate::car::GATE))?;
        let wait = (boarded - parked).num_seconds();
        (wait >= 0).then_some((boarded, wait))
    });
    let (cur, prev) = split(w, waits);
    let trend = duration_trend("dock wait", "hours", cur, prev);
    // The dock's bound is the BOARDING DEPTH — a threshold at which a
    // train is due, not room for that many cars (decision 5).
    let bound = status
        .boarding
        .dock_threshold
        .and_then(|t| usize::try_from(t).ok())
        .map(|b| (b, BoundKind::Threshold));
    const UNIT: &str = "cars parked";
    match inputs.dock_reading {
        // No handler withholds the dock (it is read within the caller's
        // scope, d0058c92); the arm is the type's, and draws no count.
        Reading::Unread | Reading::Withheld => region(
            "dock",
            None,
            bound,
            UNIT,
            unread_settled("the loading-dock station row could not be read", inputs.now),
            trend,
            vec![measure("cars that cannot board", None, "cars")],
        ),
        Reading::Read => {
            use crate::car::{
                EDGE_HOLD_NEEDS_HUMAN, EDGE_HOLD_UNREAD, EDGE_HOLD_WAITING, EdgeOutcome,
            };
            let depth = status.dock.len();
            let parked = plural(depth, "car parked", "cars parked");
            let edges = dock_edges(inputs);
            let held: Vec<(&crate::yard::DockCar, &crate::car::EdgeHold)> = edges
                .iter()
                .filter_map(|(car, o)| match o {
                    EdgeOutcome::Hold(h) => Some((*car, h)),
                    _ => None,
                })
                .collect();
            let holds: Vec<&crate::car::EdgeHold> = held.iter().map(|(_, h)| *h).collect();
            let waiting = behind_of(&holds, EDGE_HOLD_WAITING);
            let stuck = behind_of(&holds, EDGE_HOLD_NEEDS_HUMAN);
            let unread = behind_of(&holds, EDGE_HOLD_UNREAD);
            let unread_cars = holds.iter().filter(|h| h.kind == EDGE_HOLD_UNREAD).count();
            // A held car has been unable to board at least since it
            // parked — the car's own `gate` completion, else the dock
            // row's stamp.
            let parked_at = |car: &crate::yard::DockCar| {
                inputs
                    .cars
                    .iter()
                    .find(|(j, _)| j.id.to_string() == car.id)
                    .and_then(|(_, s)| {
                        step_done_at(find_step(s, crate::car::GATE_SLUG, crate::car::GATE))
                    })
                    .or_else(|| stamp_instant(&car.parked_since))
            };
            let onset = |kind: &str| {
                held.iter()
                    .filter(|(_, h)| h.kind == kind)
                    .filter_map(|(car, _)| parked_at(car))
                    .min()
            };
            let mut findings = Vec::new();
            if !stuck.is_empty() {
                findings.push(Finding::new(
                    bands::DOCK_EDGE_NEVER_CLEARS,
                    onset(EDGE_HOLD_NEEDS_HUMAN),
                    String::new(),
                    format!(
                        "{parked}, {} cannot board — stuck behind {}, an edge that can never be \
                         satisfied; a human must clear it",
                        holds.len(),
                        stuck.join(", ")
                    ),
                ));
            }
            // AN EDGE NOBODY COULD READ (backlog c303aa90, design 87c7a624
            // D2): held, as the conductor holds it, and said on a line of
            // its own, worded as the read failure it is — never "waiting",
            // which would make an outage read as ordinary queueing.
            if unread_cars > 0 {
                findings.push(Finding::new(
                    bands::DOCK_EDGE_UNREAD,
                    onset(EDGE_HOLD_UNREAD),
                    String::new(),
                    format!(
                        "{parked}, {} held: {} could not be read this pass ({})",
                        plural(unread_cars, "car", "cars"),
                        if unread_cars == 1 {
                            "its predecessor"
                        } else {
                            "their predecessors"
                        },
                        unread.join(", ")
                    ),
                ));
            }
            if !waiting.is_empty() {
                findings.push(Finding::new(
                    bands::DOCK_CANNOT_BOARD,
                    onset(EDGE_HOLD_WAITING),
                    String::new(),
                    format!(
                        "{parked}, {} cannot board (waiting behind {})",
                        holds.len(),
                        waiting.join(", ")
                    ),
                ));
            }
            // A TRAIN BEING MADE UP stands here (design e765b3fc §2a, car
            // R1): collected, assembled, its PR opening — and its own
            // trouble is read where it stands.
            let made_up = trains_in(inputs, "dock");
            findings.extend(train_findings(inputs, &made_up));
            // THE BOARD WAITS ON THE TRACK while a train with its PR open
            // has not merged — the conductor's single-track check
            // (`yard::holds_the_track`), the first hold it reads. On
            // 2026-10-01 this said "a train is due" with PR train 02:41 at
            // its CI verdict, when no board could happen until it cleared
            // (backlog 3eddffc4). Such a train stands under test at the
            // gates (car R1) — a train still being made up is named below.
            let holding: Vec<String> = trains_in(inputs, "gates")
                .into_iter()
                .filter(|(_, s)| crate::yard::holds_the_track(s))
                .filter_map(|(j, _)| {
                    let id = j.id.to_string();
                    let t = status.trains.iter().find(|t| t.id == id)?;
                    Some(format!("{} {}", j.title, t.phase.label()))
                })
                .collect();
            // A TRAIN DUE IS CLEAR (decision 1): the boarding depth met is
            // the designed state two minutes after any departure, and it
            // painted the dock amber on every read.
            let clear_why = if !holds.is_empty() {
                format!("{parked}, {} waiting behind an edge", holds.len())
            } else if status.boarding.threshold_met == Some(true) && !holding.is_empty() {
                format!(
                    "{parked} — the boarding depth is met, the board waits on the track: {}",
                    holding.join(", ")
                )
            } else if status.boarding.threshold_met == Some(true) {
                format!("{parked} — the boarding depth is met, a train is due")
            } else {
                parked
            };
            // HELD CARS CANNOT BOARD (backlog 3eddffc4): the yard's held
            // lane, each named by the brake that holds it. They are
            // counted in the garage, so they are not in this region's
            // count — but they stand on the dock and the kpi below asks
            // which cars cannot board, so they are in its answer. They
            // are said as AWAITING RELEASE (backlog ed8e5c85): on
            // 2026-10-09 David looked for held cars in the Garage, whose
            // held GREENS are another thing. The dock's own panel lists
            // them, each with its Release control.
            let held_kinds = held_by_kind(&status.held_cars);
            let clear_why = if held_kinds.is_empty() {
                clear_why
            } else {
                format!(
                    "{clear_why} · {} held — awaiting release ({held_kinds})",
                    status.held_cars.len()
                )
            };
            let clear_why = if made_up.is_empty() {
                clear_why
            } else {
                let titles: Vec<&str> = made_up.iter().map(|(j, _)| j.title.as_str()).collect();
                format!("{clear_why} — {} being made up", titles.join(", "))
            };
            let settled = settle(findings, clear_why, inputs.now);
            // What the partition places here: the parked cars and any
            // train being made up.
            region(
                "dock",
                Some(count_in(inputs, "dock").unwrap_or(depth)),
                bound,
                UNIT,
                settled,
                trend,
                vec![{
                    let cannot = holds.len() + status.held_cars.len();
                    let named = [
                        (!holds.is_empty()).then(|| format!("{} behind an edge", holds.len())),
                        (!held_kinds.is_empty()).then(|| held_kinds.clone()),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>();
                    let text = format!("{} cannot board", plural(cannot, "car", "cars"));
                    measure_said(
                        "cars that cannot board",
                        count_value(cannot),
                        "cars",
                        if named.is_empty() || status.held_cars.is_empty() {
                            text
                        } else {
                            format!("{text} ({})", named.join(", "))
                        },
                    )
                }],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regions::fixtures::*;

    /// The dock wait: the car's gate stamp to its train's collect
    /// stamp, medianed over the cars that boarded in each window.
    #[test]
    fn the_dock_trend_is_the_wait_from_gate_green_to_boarding() {
        let train = job(
            "pr-train",
            "train",
            JobStatus::Closed,
            json!({ "outcome": "arrived" }),
        );
        let train_id = train.id.to_string();
        let trains = vec![(
            train.clone(),
            vec![step(
                &train,
                "collect",
                StepStatus::Completed,
                Some("2026-09-19T10:00:00Z"),
            )],
        )];
        let car = |gate_at: &str| {
            let j = job(
                "ship-a-change",
                "car",
                JobStatus::Closed,
                json!({ "branch": "fix/x", "train": train_id, "outcome": "merged" }),
            );
            let s = vec![step(&j, "gate", StepStatus::Completed, Some(gate_at))];
            (j, s)
        };
        let cars = vec![car("2026-09-19T08:00:00Z"), car("2026-09-19T09:30:00Z")];
        let status = empty_status();
        let out = regions(&inputs(
            &status,
            &[],
            &trains,
            &cars,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        let dock = by_name(&out, "dock");
        assert_eq!(dock.trend.metric, "dock wait");
        assert_eq!(dock.trend.unit, "hours");
        assert_eq!(dock.trend.current, Some(2.0));
        assert_eq!(dock.trend.previous, None);
        assert_eq!(dock.trend.samples, 2);
    }

    /// THE INCIDENT'S SURFACE (backlog 4142d821, design cf820810 Q7).
    /// Three cars sat unable to board for nine and a half hours while
    /// this region said "the boarding depth is met, a train is due" —
    /// the sentence it says two minutes after a healthy departure —
    /// because only the conductor ever asked whether a car could board.
    /// A car held on its declared ordering edge is counted, named by
    /// what it waits behind, and — once it has stood past the band's
    /// hold — the region asks for ATTENTION without promising a train.
    #[test]
    fn a_car_waiting_behind_its_edge_asks_for_attention_and_promises_no_train() {
        let first = parked("fix/first-half", json!({}));
        let pred_id = first.0.id.to_string();
        let second = parked("fix/second-half", json!({ "boards_after": pred_id }));
        let cars = vec![first.clone(), second];
        let mut status = dock_at_depth(&cars);
        status.boarding.dock_threshold = Some(2);
        let preds = vec![(
            pred_id.clone(),
            crate::car::Predecessor::Found(packet_value(&first.0, &first.1)),
        )];
        let mut i = inputs(&status, &[], &[], &cars, &[], Some(&[]), Some(&[]));
        i.predecessors = &preds;
        let out = regions(&i);
        let dock = by_name(&out, "dock");
        // Parked since the dock row's date (no `gate` stamp on this car),
        // so twelve hours past the 60m hold.
        assert_eq!(dock.state, RegionState::Attention, "{}", dock.why);
        assert_eq!(dock.count, Some(2), "parked is still parked");
        let behind = format!("fix/first-half (car {})", &pred_id[..8]);
        assert_eq!(
            dock.why,
            format!("2 cars parked, 1 cannot board (waiting behind {behind})")
        );
        let band = dock.band.as_ref().expect("the band that decided it");
        assert_eq!(band.id, "dock-cannot-board");
        assert_eq!(band.held_minutes, Some(12 * 60));
        // The boarding depth is a THRESHOLD, not room for two cars.
        assert_eq!(dock.bound, Some(2));
        assert_eq!(dock.bound_kind, Some(BoundKind::Threshold));
        assert_eq!(dock.kpi[0].text, "1 car cannot board");
        assert!(
            !dock.why.contains("a train is due"),
            "a dock with a car the conductor will refuse must not promise a train: {}",
            dock.why
        );
        assert_eq!(
            declared_edges(&status, &cars),
            vec![pred_id],
            "the handler reads exactly the predecessors this region judges"
        );
    }

    /// An edge that can NEVER clear is not a wait: the conductor refuses
    /// the car identically every window until a person acts, so the
    /// region says so and looks troubled (CLAUDE.md §Diagnosis: a
    /// troubled packet must look troubled).
    #[test]
    fn a_car_behind_an_edge_that_can_never_clear_troubles_the_dock() {
        let gone = "cccccccc-1111-2222-3333-444444444444".to_string();
        let held = parked("fix/orphan", json!({ "boards_after": gone }));
        let cars = vec![held];
        let status = dock_at_depth(&cars);
        let preds = vec![(gone, crate::car::Predecessor::Absent)];
        let mut i = inputs(&status, &[], &[], &cars, &[], Some(&[]), Some(&[]));
        i.predecessors = &preds;
        let out = regions(&i);
        let dock = by_name(&out, "dock");
        assert_eq!(dock.state, RegionState::Troubled, "{}", dock.why);
        assert!(
            dock.why.starts_with("1 car parked, 1 cannot board"),
            "{}",
            dock.why
        );
        assert!(
            dock.why.contains("car cccccccc") && dock.why.contains("a human must clear"),
            "name what it is stuck behind, and whose move it is: {}",
            dock.why
        );
    }

    /// HELD, AS THE CONDUCTOR HOLDS IT (backlog c303aa90, design 87c7a624
    /// D1-D2). An edge whose predecessor could not be read holds its car,
    /// so the dock counts it as unable to board — on a line of its own,
    /// worded as the read failure it is: never "waiting" (nothing says
    /// the predecessor is in flight), and never "a train is due" on its
    /// account. A troubled packet must look troubled. The car beside it
    /// with no edge is still parked and still counted as boardable. A
    /// predecessor the handler did not read on this pass is the same
    /// unknown. And a dock with no edges at all reads exactly as it did.
    #[test]
    fn an_unread_edge_holds_its_car_on_a_line_of_its_own() {
        let pred_id = "dddddddd-1111-2222-3333-444444444444".to_string();
        let car = parked("fix/after-a-blip", json!({ "boards_after": pred_id }));
        let cars = vec![car, parked("fix/unrelated", json!({}))];
        let status = dock_at_depth(&cars);
        let preds = vec![(
            pred_id,
            crate::car::Predecessor::Unreadable("HTTP 503".into()),
        )];
        let mut i = inputs(&status, &[], &[], &cars, &[], Some(&[]), Some(&[]));
        i.predecessors = &preds;
        let out = regions(&i);
        let dock = by_name(&out, "dock");
        assert_eq!(dock.state, RegionState::Troubled, "{}", dock.why);
        assert_eq!(
            dock.why,
            "2 cars parked, 1 car held: its predecessor could not be read this pass \
             (car dddddddd)"
        );
        let band = dock.band.as_ref().expect("the band that decided it");
        assert_eq!(band.id, "dock-edge-unread");
        assert_eq!(dock.kpi[0].text, "1 car cannot board");
        for never in ["a train is due", "waiting", "boards", "anyway"] {
            assert!(!dock.why.contains(never), "{never} in: {}", dock.why);
        }

        // Not read on this pass at all: the same unknown, the same hold.
        let mut i = inputs(&status, &[], &[], &cars, &[], Some(&[]), Some(&[]));
        i.predecessors = &[];
        let out = regions(&i);
        let dock = by_name(&out, "dock");
        assert_eq!(dock.state, RegionState::Troubled, "{}", dock.why);
        assert_eq!(dock.kpi[0].text, "1 car cannot board");

        let plain = vec![parked("fix/no-edge", json!({}))];
        let status = dock_at_depth(&plain);
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &plain,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        assert_eq!(
            by_name(&out, "dock").why,
            "1 car parked — the boarding depth is met, a train is due",
            "a car with no edge — every car but one today — reads as it always did"
        );
    }

    /// THE MEASURED SCENE (backlog 3eddffc4, 2026-10-01 03:26Z): three
    /// cars stood HELD on the dock — two on an operator's hold, one on a
    /// red re-gate — while the kpi read "0 cars cannot board", and with
    /// the depth met and PR train 2026-10-01 02:41 at its CI verdict the
    /// why promised "a train is due" though the conductor will not board
    /// while a pre-merge train holds the single track. A held car cannot
    /// board, named by its hold kind; a board the track holds back waits
    /// on the track, and says so.
    #[test]
    fn held_cars_cannot_board_and_a_board_behind_a_train_waits_on_the_track() {
        let train = job(
            "pr-train",
            "PR train 2026-10-01 02:41",
            JobStatus::Open,
            json!({}),
        );
        let train_steps = vec![
            step(
                &train,
                "collect",
                StepStatus::Completed,
                Some("2026-09-19T11:00:00Z"),
            ),
            step(
                &train,
                "pr",
                StepStatus::Completed,
                Some("2026-09-19T11:01:00Z"),
            ),
            step(&train, "ci", StepStatus::Ready, None),
            step(&train, "merged", StepStatus::Ready, None),
        ];
        let open = vec![(train, train_steps)];
        let operator_hold = |branch: &str| {
            let (j, mut s) = parked(branch, json!({}));
            s[0].metadata = json!({ "hold": "waits on David" });
            (j, s)
        };
        let red = parked(
            "fix/kit-readme",
            json!({ "base_regate": { "red": {
                "gate_run": "eeeeeeee-1111-2222-3333-444444444444",
                "verdict": "red", "head": "abcdef0", "main": "1234567"
            } } }),
        );
        let ready = parked("fix/ready", json!({}));
        let dock_cars = vec![
            operator_hold("fix/g1"),
            operator_hold("fix/deny"),
            red,
            ready,
        ];
        let mut status = build_status_for(
            YardInputs {
                open_trains: &open,
                dock_cars: &dock_cars,
                now: Some(t(NOW)),
                ..Default::default()
            },
            Reading::Read,
            BoardingReadings::default(),
        );
        assert_eq!(status.held_cars.len(), 3, "the yard's own held lane");
        status.boarding.threshold_met = Some(true);
        let out = regions(&inputs(
            &status,
            &open,
            &[],
            &dock_cars,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        let dock = by_name(&out, "dock");
        assert_eq!(dock.kpi[0].value, Some(3.0), "{}", dock.kpi[0].text);
        assert_eq!(
            dock.kpi[0].text,
            "3 cars cannot board (2 on an operator's hold, 1 on a red re-gate)"
        );
        assert!(
            !dock.why.contains("a train is due"),
            "the track is held; no train is due: {}",
            dock.why
        );
        assert!(
            dock.why.contains(
                "the boarding depth is met, the board waits on the track: \
                 PR train 2026-10-01 02:41 awaiting CI"
            ),
            "{}",
            dock.why
        );
        assert!(
            dock.why.contains(
                "3 held — awaiting release (2 on an operator's hold, 1 on a red re-gate)"
            ),
            "{}",
            dock.why
        );
    }

    /// THE DOCK COUNTS ITS HELD CARS BY WHAT EACH IS OWED (backlog
    /// 8493ca22). On 2026-11-27 the kpi read "21 cars cannot board (21 on
    /// an operator's hold)" while 15 of them were owed a re-review and 3 a
    /// repair, and every seat read the hold as "awaiting repair". Once the
    /// map's read fills what each car is owed, the count says it, and a
    /// car no judgement reached is counted as not judged, never as owed
    /// nothing.
    #[test]
    fn the_dock_counts_its_held_cars_by_what_each_is_owed() {
        use crate::yard::HeldCarOwed;
        let operator_hold = |branch: &str| {
            let (j, mut s) = parked(branch, json!({}));
            s[0].metadata = json!({ "hold": "review required" });
            (j, s)
        };
        let dock_cars: Vec<_> = ["fix/a", "fix/b", "fix/c", "fix/d", "fix/e"]
            .into_iter()
            .map(operator_hold)
            .collect();
        let mut status = build_status_for(
            YardInputs {
                dock_cars: &dock_cars,
                now: Some(t(NOW)),
                ..Default::default()
            },
            Reading::Read,
            BoardingReadings::default(),
        );
        assert_eq!(status.held_cars.len(), 5, "the yard's own held lane");
        for (held, owed) in status.held_cars.iter_mut().zip([
            Some(HeldCarOwed::ReReview),
            Some(HeldCarOwed::ReReview),
            Some(HeldCarOwed::Repair),
            Some(HeldCarOwed::FirstReview),
            None,
        ]) {
            held.owed = owed;
        }
        let out = regions(&inputs(
            &status,
            &[],
            &[],
            &dock_cars,
            &[],
            Some(&[]),
            Some(&[]),
        ));
        let dock = by_name(&out, "dock");
        assert_eq!(
            dock.kpi[0].text,
            "5 cars cannot board (5 on an operator's hold: 1 owed a repair, 2 owed a \
             re-review, 1 owed a first review, 1 not judged)"
        );
        assert!(
            dock.why.contains(
                "5 held — awaiting release (5 on an operator's hold: 1 owed a repair, 2 owed \
                 a re-review, 1 owed a first review, 1 not judged)"
            ),
            "{}",
            dock.why
        );
    }

    /// HYSTERESIS, READ FROM THE RECORD (design 62de32ae, decision 2). A
    /// car that parked twenty minutes ago behind a predecessor still in
    /// flight has not yet held the dock band's hour: the region stays
    /// clear and SAYS the condition is settling, with how long of how
    /// long — never hidden, never flipped early.
    #[test]
    fn a_car_held_inside_the_bands_hold_is_settling_and_the_dock_stays_clear() {
        let first = parked("fix/first-half", json!({}));
        let pred_id = first.0.id.to_string();
        let (j, mut s) = parked("fix/second-half", json!({ "boards_after": pred_id }));
        s.push(step(
            &j,
            crate::car::GATE_SLUG,
            StepStatus::Completed,
            Some("2026-09-19T11:40:00Z"),
        ));
        let cars = vec![first.clone(), (j, s)];
        let status = dock_at_depth(&cars);
        let preds = vec![(
            pred_id,
            crate::car::Predecessor::Found(packet_value(&first.0, &first.1)),
        )];
        let mut i = inputs(&status, &[], &[], &cars, &[], Some(&[]), Some(&[]));
        i.predecessors = &preds;
        let out = regions(&i);
        let dock = by_name(&out, "dock");
        assert_eq!(dock.state, RegionState::Clear, "{}", dock.why);
        assert!(dock.band.is_none());
        assert!(
            dock.why.contains("settling: 2 cars parked, 1 cannot board")
                && dock.why.contains("held 20m of the 60m it must hold"),
            "{}",
            dock.why
        );
    }
}
