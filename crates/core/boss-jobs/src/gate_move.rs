//! An unlaunched gate request moved once to another host (design
//! ba7d80d1, backlog 7fe00359).
//!
//! A request's bytes name its host and never change, so it is not
//! rebound: the original is withdrawn and a successor is submitted with
//! bytes for the new host. [`HostMove`] is the edge between the two, the
//! SAME value on both packets, each time in a field that is written once:
//!
//! - the original carries it as `moved_to` in its guarded negative
//!   claim's receipt. That claim and a launch's sending claim each expect
//!   the other absent, so one of them wins: a request that may have been
//!   sent is never moved, and a moved one is never sent;
//! - the successor carries it as `gate_host_move` in the source of its
//!   own submission, which only the resident supervisor may sign.
//!
//! WHAT IS LIVE. The line ([`line_key`]) honours an inherited place. The
//! writer is the resident supervisor's (boss-cli,
//! `gate/reservation/host_move.rs`), and it moves a request once it has
//! waited the gates row's `gate_move_after_minutes`; a row that declares
//! none moves nothing.
use crate::conditional_metadata::Receipt;
use crate::gate_reservation::{Submission, acceptance, submission};
use boss_core::job::{Job, Step};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The successor's edge, in its immutable submission's source.
pub const KEY: &str = "gate_host_move";
/// The original's edge, in its guarded negative claim's receipt.
pub const MOVED_TO: &str = "moved_to";
/// Why a move ended with no successor submitted, in the original's own
/// verdict receipt: written once the successor can never be submitted.
pub const NOT_SUBMITTED: &str = "successor_not_submitted";
/// The one actor whose submission may inherit a place: the server holds
/// `submitted_by` to the actor it authenticated, so a builder's request
/// cannot name an older acceptance and pass the line.
pub const SUPERVISOR: &str = "automation:train-conductor";
const CLAIM: &str = "gate_orphan_claim";
/// The namespace a successor's packet id is derived in.
const SUCCESSOR: Uuid = Uuid::from_u128(0x7fe0_0359_97e9_415c_8bbb_ba7d_80d1_4399);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMove {
    pub contract_version: u32,
    pub from: Uuid,
    pub from_node: String,
    pub to: Uuid,
    pub to_node: String,
    /// The original's acceptance: the successor's place in line.
    pub accepted_at: DateTime<Utc>,
}

/// The one packet that may succeed `original`. Derived, so a pass
/// that died after withdrawing it files the same successor on the next
/// one, never a second.
pub fn successor_of(original: Uuid) -> Uuid {
    Uuid::new_v5(&SUCCESSOR, original.as_bytes())
}

impl HostMove {
    /// The move of `original` to `to_node`, its place read from its own
    /// retained acceptance `receipt`. A move already recorded on the
    /// original is the decision of record and is returned as it stands,
    /// whatever host is asked for now. A request that arrived by a move is
    /// refused: a request moves once.
    pub fn of(
        original: &Job,
        receipt: &Receipt,
        from_node: &str,
        to_node: &str,
    ) -> Result<Self, String> {
        let accepted = acceptance(original, receipt)?;
        if let Some(earlier) = arrived(&accepted)? {
            return Err(format!(
                "gate-run {} already moved once, from {} as {}; a request moves once",
                original.id, earlier.from_node, earlier.from
            ));
        }
        if let Some(recorded) = departed(original)? {
            return Ok(recorded);
        }
        let from = *original.id.inner().as_uuid();
        let decided = Self {
            contract_version: 1,
            from,
            from_node: from_node.into(),
            to: successor_of(from),
            to_node: to_node.into(),
            accepted_at: receipt.applied_at,
        };
        decided.check()?;
        Ok(decided)
    }

    fn check(&self) -> Result<(), String> {
        if self.contract_version != 1
            || self.from.is_nil()
            || self.to != successor_of(self.from)
            || self.from_node.is_empty()
            || self.to_node.is_empty()
            || self.from_node == self.to_node
        {
            return Err("gate host move contract/identity is invalid".into());
        }
        Ok(())
    }

    fn parse(value: &Value) -> Result<Self, String> {
        let read: Self = serde_json::from_value(value.clone())
            .map_err(|error| format!("gate host move is unreadable: {error}"))?;
        read.check()?;
        Ok(read)
    }
}

/// The move that made this request, `None` for one submitted in its own
/// right. A record that is malformed, names another packet, or was signed
/// by anyone but the supervisor is an error, never "not moved".
pub fn arrived(accepted: &Submission) -> Result<Option<HostMove>, String> {
    let Some(value) = accepted.source.get(KEY) else {
        return Ok(None);
    };
    if accepted.submitted_by != SUPERVISOR {
        return Err(format!(
            "{KEY} was submitted by {}, and only {SUPERVISOR} moves a request",
            accepted.submitted_by
        ));
    }
    let read = HostMove::parse(value)?;
    if read.to.to_string() != accepted.intent.packet {
        return Err(format!("{KEY} names another successor, {}", read.to));
    }
    Ok(Some(read))
}

/// The move that withdrew this request, read from its bound negative
/// claim: from then on it can never launch.
pub fn departed(original: &Job) -> Result<Option<HostMove>, String> {
    departed_as(*original.id.inner().as_uuid(), &original.metadata)
}

/// [`departed`] for a reader holding a gate-run's id and metadata but not
/// a whole [`Job`].
pub fn departed_as(original: Uuid, metadata: &Value) -> Result<Option<HostMove>, String> {
    let Some(claim) = metadata.get(CLAIM) else {
        return Ok(None);
    };
    let Some(value) = claim.pointer(&format!("/verdict_receipt/{MOVED_TO}")) else {
        return Ok(None);
    };
    if crate::metadata_immutability::bindings(metadata)?.get(CLAIM) != Some(claim) {
        return Err(format!("{CLAIM} lacks its immutable binding"));
    }
    let read = HostMove::parse(value)?;
    if read.from != original {
        return Err(format!("{MOVED_TO} names another original, {}", read.from));
    }
    Ok(Some(read))
}

/// Whether the closed `original` records that `moved` ended with no
/// successor submitted, so no other gate answers its run. Read from its
/// completed verdict step, whose receipt must be of this same move. A
/// verdict that is missing or does not read says nothing: false.
pub fn ended_unsent(moved: &HostMove, original: &Value) -> bool {
    withdrawn_for(moved, original).is_some_and(|receipt| {
        receipt[NOT_SUBMITTED]
            .as_str()
            .is_some_and(|why| !why.is_empty())
    })
}

/// Whether `original`, a gate-run with its steps, records that `moved` is
/// WHOLE: its own completed verdict withdrew it for this move and for a
/// successor that was submitted. The writer makes that verdict last, after
/// the car's gate step has gone to the successor or been found not to go,
/// so nothing about the successor may be decided before it: launched or
/// settled earlier, its verdict would find no car of its own to hand back.
pub fn handed_over(moved: &HostMove, original: &Value) -> bool {
    withdrawn_for(moved, original).is_some_and(|receipt| receipt.get(NOT_SUBMITTED).is_none())
}

/// The receipt of the completed verdict that withdrew `original` for
/// `moved`, `None` while that verdict is owed or is another.
fn withdrawn_for(moved: &HostMove, original: &Value) -> Option<Value> {
    let steps = original.get("steps").and_then(Value::as_array)?;
    let step = steps
        .iter()
        .find(|step| step["spec_slug"] == "record-verdict" && step["status"] == "completed")?;
    let receipt: Value = serde_json::from_str(step.pointer("/metadata/receipt")?.as_str()?).ok()?;
    let ours = receipt["verdict"] == "withdrawn"
        && HostMove::parse(&receipt[MOVED_TO]).as_ref() == Ok(moved);
    ours.then_some(receipt)
}

/// Whether both ends of `arrived` agree. A successor may launch only
/// then: before its original's claim, both could run one branch.
pub fn confirmed(arrived: &HostMove, original: &Job) -> Result<(), String> {
    if departed(original)?.as_ref() != Some(arrived) {
        return Err(format!(
            "gate-run {} does not record its withdrawal in favour of {}",
            original.id, arrived.to
        ));
    }
    Ok(())
}

/// A place in the line. Its order IS the line's: the instant of the
/// acceptance, then the packet that was accepted. Both halves are the
/// original's for a moved request, so a move changes no order, not even
/// against a request accepted at the same instant (review 2504a449 F1).
/// It says where a request stands, never which packet to launch or
/// report: that is the successor's own id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineKey {
    pub accepted_at: DateTime<Utc>,
    pub accepted_as: Uuid,
}

/// Where an accepted request stands in the line: its own acceptance, or
/// the one it inherited. The supervisor orders the line by it and the
/// yard draws the line by it.
pub fn line_key(current: &Job, receipt: &Receipt) -> Result<LineKey, String> {
    match arrived(&acceptance(current, receipt)?)? {
        None => Ok(LineKey {
            accepted_at: receipt.applied_at,
            accepted_as: *current.id.inner().as_uuid(),
        }),
        Some(moved) if moved.accepted_at <= receipt.applied_at => Ok(LineKey {
            accepted_at: moved.accepted_at,
            accepted_as: moved.from,
        }),
        Some(moved) => Err(format!(
            "{KEY} inherits {}, later than its own acceptance {}",
            moved.accepted_at, receipt.applied_at
        )),
    }
}

/// The move a gate-run's own metadata says it arrived by, `None` when it
/// shows none that reads.
fn arrival(metadata: &Value) -> Option<HostMove> {
    arrived(&submission(metadata).ok()??).ok()?
}

/// [`LineKey::accepted_as`] of the gate-run `packet`, for a reader that
/// has its age and metadata but not its acceptance receipt.
pub fn tie_breaker(packet: &str, metadata: &Value) -> String {
    arrival(metadata).map_or_else(|| packet.to_owned(), |moved| moved.from.to_string())
}

/// Whether `run` was moved and its successor stands in `runs`, so one
/// request is never drawn in two places. A successor already closed
/// counts: the request has had its gate, and only the original's own
/// close is owed. A moved run whose successor is not there yet keeps its
/// place: the request is still owed a gate.
pub fn succeeded(run: &Job, runs: &[(Job, Vec<Step>)]) -> bool {
    let Ok(Some(moved)) = departed(run) else {
        return false;
    };
    runs.iter().any(|(next, _)| {
        *next.id.inner().as_uuid() == moved.to && arrival(&next.metadata).as_ref() == Some(&moved)
    })
}

/// A request waiting for capacity, as the decision reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub packet: Uuid,
    /// The host its bytes name; `None` for a request bound to none.
    pub node: Option<String>,
    /// When it was accepted ([`LineKey::accepted_at`]).
    pub since: DateTime<Utc>,
    /// It arrived by a move.
    pub moved: bool,
}

/// One proven gate host: its free capacity, and the unlaunched requests
/// already bound to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Room {
    pub node: String,
    pub free: usize,
    pub bound: usize,
}

/// The one request to move now, and the host it goes to.
///
/// `line` is every waiting request in the line's order. AT MOST ONE is
/// answered, the first that may go, so two requests never race for one
/// free place; the next pass reads the moved one as bound to its host. A
/// request goes only when it has waited `bound`, has not moved before,
/// its own host has none free, and the other host has one with nothing
/// bound there. `bound` is the gates station's; with none, nothing moves.
pub fn next_move(
    line: &[Waiting],
    hosts: &[Room],
    now: DateTime<Utc>,
    bound: Option<Duration>,
) -> Option<(Uuid, String)> {
    let bound = bound.filter(|bound| *bound > Duration::zero())?;
    line.iter()
        .filter(|request| !request.moved && now - request.since >= bound)
        .find_map(|request| {
            let own = hosts
                .iter()
                .find(|host| Some(&host.node) == request.node.as_ref())?;
            if own.free > 0 {
                return None;
            }
            let to = hosts
                .iter()
                .find(|host| host.node != own.node && host.free > 0 && host.bound == 0)?;
            Some((request.packet, to.node.clone()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yard::resident_queue_tests::accepted_as;
    use boss_core::job::{JobId, JobStatus};
    use serde_json::json;

    const FIRST: &str = "2026-12-14T19:17:00Z";
    const LATER: &str = "2026-12-14T19:45:00Z";

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    /// An original accepted at [`FIRST`] on w-1.
    fn original() -> (Job, Receipt) {
        accepted_as(JobId::new(), "fix/a", FIRST, "agent-test", json!({}))
    }

    /// `original` after the guarded claim that moves it.
    fn withdrawn(original: &Job, moved: &HostMove) -> Job {
        let mut row = original.clone();
        let claim = json!({"verdict_receipt": {"verdict": "withdrawn", MOVED_TO: moved}});
        row.metadata[CLAIM] = claim.clone();
        row.metadata["_immutable_metadata"][CLAIM] = claim;
        row
    }

    /// The successor `moved` names, accepted at [`LATER`].
    fn successor(moved: &HostMove, submitter: &str) -> (Job, Receipt) {
        accepted_as(
            JobId::from_uuid(moved.to),
            "fix/a",
            LATER,
            submitter,
            json!({KEY: moved}),
        )
    }

    /// Every part of the record is needed: the completed verdict step, the
    /// withdrawn receipt, this very move, and the reason.
    #[test]
    fn only_the_originals_whole_verdict_says_no_successor_was_submitted() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        let mut other = moved.clone();
        other.to_node = "w-5".into();
        let row = |slug: &str, status: &str, receipt: Value| {
            json!({"steps": [{"spec_slug": slug, "status": status,
                "metadata": {"receipt": receipt.to_string()}}]})
        };
        let said = |verdict: &str, moved: &HostMove, why: Value| json!({"verdict": verdict, MOVED_TO: moved, NOT_SUBMITTED: why});
        let whole = said("withdrawn", &moved, json!("the parent closed"));
        assert!(ended_unsent(
            &moved,
            &row("record-verdict", "completed", whole.clone())
        ));
        for (why, short) in [
            ("no steps", json!({})),
            ("another step", row("launched", "completed", whole.clone())),
            ("not completed", row("record-verdict", "ready", whole)),
            (
                "another verdict",
                row(
                    "record-verdict",
                    "completed",
                    said("lost", &moved, json!("w")),
                ),
            ),
            (
                "another move",
                row(
                    "record-verdict",
                    "completed",
                    said("withdrawn", &other, json!("w")),
                ),
            ),
            (
                "no reason",
                row(
                    "record-verdict",
                    "completed",
                    said("withdrawn", &moved, Value::Null),
                ),
            ),
            (
                "an empty reason",
                row(
                    "record-verdict",
                    "completed",
                    said("withdrawn", &moved, json!("")),
                ),
            ),
            (
                "no receipt",
                row("record-verdict", "completed", Value::Null),
            ),
        ] {
            assert!(!ended_unsent(&moved, &short), "{why}");
            // The same record without its reason is a whole move, and
            // every other part of it is needed for that too.
            let whole = why == "no reason";
            assert!(!handed_over(&moved, &short) || whole, "{why}");
        }
        let gone = said("withdrawn", &moved, json!("the parent closed"));
        let mut sent = gone.clone();
        sent.as_object_mut().unwrap().remove(NOT_SUBMITTED);
        let completed = |receipt| row("record-verdict", "completed", receipt);
        assert!(handed_over(&moved, &completed(sent.clone())));
        assert!(!handed_over(&moved, &completed(gone)));
        for owed in ["ready", "active"] {
            assert!(!handed_over(
                &moved,
                &row("record-verdict", owed, sent.clone())
            ));
        }
        assert!(!handed_over(&other, &completed(sent)));
    }

    #[test]
    fn a_successor_keeps_the_originals_place_and_both_ends_agree() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        assert_eq!(moved.accepted_at, at(FIRST));
        let (next, accepted) = successor(&moved, SUPERVISOR);
        let place = Ok(LineKey {
            accepted_at: at(FIRST),
            accepted_as: moved.from,
        });
        assert_eq!(line_key(&first, &receipt), place);
        assert_eq!(line_key(&next, &accepted), place, "not {LATER} as itself");
        assert_eq!(
            tie_breaker(&next.id.to_string(), &next.metadata),
            first.id.to_string()
        );
        assert!(
            confirmed(&moved, &first).is_err(),
            "an original not yet withdrawn could still launch"
        );
        assert_eq!(confirmed(&moved, &withdrawn(&first, &moved)), Ok(()));
        let mut elsewhere = moved.clone();
        elsewhere.to_node = "w-9".into();
        assert!(confirmed(&moved, &withdrawn(&first, &elsewhere)).is_err());
    }

    #[test]
    fn a_request_moves_once_and_a_resumed_move_is_the_recorded_one() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        // The pass died after the withdrawal: the same packet, the same
        // host, whatever is free now.
        assert_eq!(
            HostMove::of(&withdrawn(&first, &moved), &receipt, "w-1", "w-9"),
            Ok(moved.clone())
        );
        let (next, accepted) = successor(&moved, SUPERVISOR);
        let again = HostMove::of(&next, &accepted, "w-4", "w-1").unwrap_err();
        assert!(again.contains("a request moves once"), "{again}");
        assert!(HostMove::of(&first, &receipt, "w-1", "w-1").is_err());
    }

    #[test]
    fn a_place_nobody_gave_is_not_inherited() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        // A builder that writes the record on its own request.
        let (next, accepted) = successor(&moved, "agent-test");
        assert!(line_key(&next, &accepted).is_err());
        // Another packet carrying a real move's record.
        let (other, accepted) = accepted_as(
            JobId::new(),
            "fix/b",
            LATER,
            SUPERVISOR,
            json!({KEY: moved}),
        );
        assert!(line_key(&other, &accepted).is_err());
        // A place later than its own acceptance.
        let mut late = moved.clone();
        late.accepted_at = at("2026-12-14T20:00:00Z");
        let (next, accepted) = successor(&late, SUPERVISOR);
        assert!(line_key(&next, &accepted).is_err());
        // A claim with no immutable binding is not a withdrawal.
        let mut unbound = withdrawn(&first, &moved);
        unbound.metadata["_immutable_metadata"]
            .as_object_mut()
            .unwrap()
            .remove(CLAIM);
        assert!(departed(&unbound).is_err());
        assert!(confirmed(&moved, &unbound).is_err());
    }

    #[test]
    fn a_moved_request_is_drawn_in_one_place_whatever_was_left() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        let gone = withdrawn(&first, &moved);
        let (next, accepted) = successor(&moved, SUPERVISOR);
        let (mid, middle) = accepted_as(
            JobId::new(),
            "fix/mid",
            "2026-12-14T19:30:00Z",
            "agent-test",
            json!({}),
        );
        let receipts = [receipt, accepted, middle];
        let drawn = |rows: &[&Job]| {
            let rows: Vec<_> = rows.iter().map(|row| ((*row).clone(), vec![])).collect();
            let now = Some(at("2026-12-14T19:47:00Z"));
            crate::yard::gates_with_acceptances(&rows, 4, now, &receipts)
                .queued
                .iter()
                .map(|q| (q.packet_id.clone(), q.position, q.waiting_seconds))
                .collect::<Vec<_>>()
        };
        let place = |row: &Job, position, waited| (row.id.to_string(), position, Some(waited));
        let behind = place(&mid, 2, 1020);
        // Before, after the first write, after the second, after the last.
        assert_eq!(
            drawn(&[&mid, &first]),
            [place(&first, 1, 1800), behind.clone()]
        );
        assert_eq!(
            drawn(&[&mid, &gone]),
            [place(&gone, 1, 1800), behind.clone()]
        );
        assert_eq!(
            drawn(&[&mid, &gone, &next]),
            [place(&next, 1, 1800), behind.clone()]
        );
        assert_eq!(
            drawn(&[&mid, &next]),
            [place(&next, 1, 1800), behind.clone()]
        );
        // The successor ran and closed before the original's owed close:
        // the request has had its gate, so nothing waits for it.
        let mut done = next.clone();
        done.status = JobStatus::Closed;
        assert_eq!(drawn(&[&gone, &done]), []);
    }

    /// Two requests accepted at the SAME instant (review 2504a449 F1): the
    /// one that moves stays on its side of the other, whichever side that
    /// is and wherever its successor's id sorts, and is drawn as itself.
    #[test]
    fn a_tie_is_broken_by_the_original_not_by_its_successor() {
        for (own, other, ahead) in [(1, 2, true), (u128::MAX - 1, u128::MAX - 2, false)] {
            let tied = |id, branch: &str| {
                let id = JobId::from_uuid(Uuid::from_u128(id));
                accepted_as(id, branch, FIRST, "agent-test", json!({}))
            };
            let (first, receipt) = tied(own, "fix/a");
            let (peer, peers) = tied(other, "fix/b");
            let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
            let gone = withdrawn(&first, &moved);
            let (next, accepted) = successor(&moved, SUPERVISOR);
            assert_eq!(
                next.id.to_string() > peer.id.to_string(),
                ahead,
                "the successor's own id sorts on the other side of the tie"
            );
            let receipts = [receipt, peers, accepted];
            let drawn = |rows: &[&Job]| {
                let rows: Vec<_> = rows.iter().map(|row| ((*row).clone(), vec![])).collect();
                crate::yard::gates_with_acceptances(&rows, 4, Some(at(LATER)), &receipts)
                    .queued
                    .into_iter()
                    .map(|q| q.packet_id)
                    .collect::<Vec<_>>()
            };
            let line = |request: &Job| {
                let mut line = vec![request.id.to_string(), peer.id.to_string()];
                if !ahead {
                    line.reverse();
                }
                line
            };
            assert_eq!(drawn(&[&peer, &first]), line(&first), "before the move");
            assert_eq!(drawn(&[&peer, &gone]), line(&gone), "withdrawn");
            assert_eq!(drawn(&[&peer, &gone, &next]), line(&next), "submitted");
            assert_eq!(drawn(&[&next, &peer]), line(&next), "the original closed");
        }
    }

    /// Requests that never moved stand as they did before a move existed:
    /// by acceptance, then by their own id as it is written.
    #[test]
    fn requests_that_never_moved_keep_their_order() {
        let mut line: Vec<_> = (0..64)
            .map(|n| {
                let time = if n % 4 == 0 { LATER } else { FIRST };
                accepted_as(JobId::new(), "fix/a", time, "agent-test", json!({}))
            })
            .collect();
        line.sort_by_key(|(row, receipt)| (receipt.applied_at, row.id.to_string()));
        let keys: Vec<_> = line
            .iter()
            .map(|(row, receipt)| line_key(row, receipt).unwrap())
            .collect();
        assert!(keys.is_sorted(), "{keys:?}");
        for (row, _) in &line {
            let id = row.id.to_string();
            assert_eq!(tie_breaker(&id, &row.metadata), id);
        }
    }

    /// The closed original: no red, no unjudged branch, no stranded green.
    #[test]
    fn a_withdrawn_original_is_in_no_lane_that_asks_for_work() {
        let (first, receipt) = original();
        let moved = HostMove::of(&first, &receipt, "w-1", "w-4").unwrap();
        let mut gone = withdrawn(&first, &moved);
        gone.status = JobStatus::Closed;
        let mut verdict = Step::new(gone.id, "gate-verdict", "Record the receipt", 1);
        verdict.status = boss_core::job::StepStatus::Completed;
        verdict.metadata = json!({"verdict": "withdrawn",
            "receipt": gone.metadata[CLAIM]["verdict_receipt"].to_string()});
        let runs = [(gone, vec![verdict])];
        assert!(crate::yard::garage(&runs, &[]).is_empty());
        assert!(crate::yard::limbo(&runs, &[]).is_empty());
        assert!(crate::yard::stranded_greens(&runs, &[]).is_empty());
        assert!(crate::yard::held_greens(&runs, &[]).is_empty());
    }

    fn waiting(node: &str, minutes: i64) -> Waiting {
        Waiting {
            packet: Uuid::new_v4(),
            node: Some(node.into()),
            since: at(LATER) - Duration::minutes(minutes),
            moved: false,
        }
    }

    fn room(node: &str, free: usize, bound: usize) -> Room {
        Room {
            node: node.into(),
            free,
            bound,
        }
    }

    #[test]
    fn one_request_past_the_bound_goes_to_the_idle_host() {
        let bound = Some(Duration::minutes(10));
        let line = [waiting("w-1", 5), waiting("w-1", 31), waiting("w-1", 62)];
        let hosts = [room("w-1", 0, 3), room("w-4", 1, 0)];
        let next = |line: &[Waiting], hosts: &[Room]| next_move(line, hosts, at(LATER), bound);
        // The 2026-12-14 line: the first past the bound, and only it.
        assert_eq!(
            next(&line, &hosts),
            Some((line[1].packet, "w-4".to_string()))
        );
        // The pass after: it is bound to w-4, so the next one stays.
        let mut arrived = line[1].clone();
        arrived.moved = true;
        arrived.node = Some("w-4".into());
        assert_eq!(
            next(
                &[line[0].clone(), arrived.clone(), line[2].clone()],
                &[room("w-1", 0, 2), room("w-4", 1, 1)]
            ),
            None
        );
        // w-4's capacity is taken first and w-1 empties: it does not go back.
        assert_eq!(
            next(&[arrived], &[room("w-1", 3, 0), room("w-4", 0, 1)]),
            None
        );
        // The other direction (a13e75ef): bound to w-4, w-1 idle.
        let stuck = [waiting("w-4", 37)];
        assert_eq!(
            next(&stuck, &[room("w-1", 3, 0), room("w-4", 0, 1)]),
            Some((stuck[0].packet, "w-1".to_string()))
        );
    }

    #[test]
    fn a_request_stays_without_a_reason_to_go() {
        let line = [waiting("w-1", 31)];
        let idle = [room("w-1", 0, 1), room("w-4", 1, 0)];
        let bound = Some(Duration::minutes(10));
        assert!(next_move(&line, &idle, at(LATER), bound).is_some());
        for (hosts, bound, why) in [
            (idle.clone(), None, "the station states no bound"),
            (
                idle.clone(),
                Some(Duration::zero()),
                "a zero bound is no bound",
            ),
            (
                [room("w-1", 1, 1), room("w-4", 1, 0)],
                bound,
                "its own host has room",
            ),
            (
                [room("w-1", 0, 1), room("w-4", 1, 1)],
                bound,
                "a request is bound there",
            ),
            (
                [room("w-1", 0, 1), room("w-4", 0, 0)],
                bound,
                "no host has room",
            ),
            (
                [room("w-2", 0, 1), room("w-4", 1, 0)],
                bound,
                "its own host was not read",
            ),
        ] {
            assert_eq!(next_move(&line, &hosts, at(LATER), bound), None, "{why}");
        }
        let mut unbound = line[0].clone();
        unbound.node = None;
        assert_eq!(next_move(&[unbound], &idle, at(LATER), bound), None);
    }
}
