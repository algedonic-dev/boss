//! THE ORDER OF THE GATE LINE (backlog 64d960e7).
//!
//! Until 2026-11-19 the resident line was first come, first served: the
//! supervisor walked its accepted requests by original acceptance alone.
//! Measured that day over the 60 newest closed gate-runs, the gates
//! station was used for about 33 of its 54 capacity-hours, yet cars
//! waited up to 82 min in bursts (six builders handed off between 16:03
//! and 16:46), and the urgent standby car's re-gate (70d16d8a, car
//! 5a1cbc09, item 47601829) accepted at 14:37:31 waited behind two
//! standard first gates accepted at 13:30:16 and 14:24:02, launching at
//! 15:07:54 rather than into the gate that freed at 14:52:13.
//!
//! The supervisor counts waiting trains and an overdue full main gate
//! ahead of this line (design 11a51786). Dock claims also go ahead
//! unless a request has waited past the delivery policy's
//! `car_gate_age_bound_mins` ([`dock_ahead_of`]) (backlog 7c2ad89b). The
//! dock's own re-gate is a request in this line since backlog 09530543,
//! so one order holds it and a builder's gate, and main's overdue gate
//! goes before both; a claim is residue of an older conductor. This
//! module orders the requests BEHIND the claims:
//!
//!  1. work whose priority band outranks standard (Critical: urgent,
//!     emergency, or any number from its floor) — the item the gate
//!     answers, the car it carries, or the gate-run itself, each at its own
//!     rank or the one urgent work lends it (95c4b516) — a lost gate's one machine
//!     relaunch (fc994023), and anything that has waited
//!     past that same bound ([`past_the_bound`]), so a first gate can
//!     never starve. ONE bound, not two: an aged request that passes the
//!     dock must also lead the line, or a fresher request sorted before
//!     it holds the bay the dock yielded to it;
//!  2. a car already released at the dock, whose next stop is a train
//!     (`train::parked_ready`: parked, review open, no hold);
//!  3. everything else — first gates and cars still under review — by
//!     age.
//!
//! Within a tier the order is the one it always was: original acceptance,
//! then the packet accepted (`gate_move::LineKey`, a moved request's too).
use boss_core::job::Priority;
use boss_jobs::lent_rank::LentRanks;
use serde_json::Value;

/// A CAR'S PLACE HAS AN AGE BOUND, AND PAST IT THE DOCK YIELDS (backlog
/// 7c2ad89b). The dock's re-gates stood ahead of every builder place
/// (`DOCK_WAITING`), and nothing aged that order: with three bays and a
/// train an hour, each landing refilled the front with fresh claims, so
/// on 2026-11-18 car gate 476673fa (UI step 1, urgent) waited 17:07Z to
/// about 19:20Z while dock re-gates 7f975f95, fab4448d, 449fd504,
/// 34e3087a and e32bdd1e took bays ahead of it, and its re-gate 8df30bcc
/// (queued 20:16Z) was passed again by eca08a28 (20:22Z) and e6180ce3
/// (20:34Z). The bound is the delivery policy's
/// `car_gate_age_bound_mins` — data, a version bump to change. It is
/// also the age at which a request joins the front tier ([`standing`]):
/// until this car that was a separate two-hour `AGE_CAP_SECS` (64d960e7),
/// and two ages for one "starving" let a request past the bound skip the
/// dock while still sorting behind fresher urgent work. A place taken at
/// `taken` that has waited at least the bound is past it; a waiting train
/// still goes first, because `admits` counts trains for every requester.
pub(crate) fn past_the_bound(
    taken: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    bound_mins: i64,
) -> bool {
    wait_reaches_bound(now - taken, bound_mins)
}

fn wait_reaches_bound(wait: chrono::Duration, bound_mins: i64) -> bool {
    wait >= chrono::Duration::minutes(bound_mins)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GateQueueAge<'a> {
    Empty,
    Unread,
    Measured {
        packet: &'a str,
        seconds: i64,
        bound_mins: i64,
        at_or_past_bound: bool,
    },
}

/// The oldest live wait by the yard's measured age (d2535fc2). A priority
/// position can move ahead of an older request. An unread queue or age
/// cannot establish which wait is oldest, even among measured rows. Each
/// row comes with the id a tie is broken by (`gate_move::tie_breaker`).
pub(crate) fn gate_queue_age<'a>(
    queue: Option<&[(&'a boss_jobs::yard::QueuedGate, String)]>,
    bound_mins: Option<i64>,
) -> GateQueueAge<'a> {
    let Some(queue) = queue else {
        return GateQueueAge::Unread;
    };
    let mut oldest: Option<(&str, &str, i64)> = None;
    for (gate, tie) in queue {
        let Some(seconds) = gate.waiting_seconds.filter(|seconds| *seconds >= 0) else {
            return GateQueueAge::Unread;
        };
        if oldest
            .is_none_or(|(_, first, age)| seconds > age || (seconds == age && tie.as_str() < first))
        {
            oldest = Some((&gate.packet_id, tie, seconds));
        }
    }
    let Some((packet, _, seconds)) = oldest else {
        return GateQueueAge::Empty;
    };
    let Some(bound_mins) = bound_mins.filter(|bound| *bound > 0) else {
        return GateQueueAge::Unread;
    };
    let Some(wait) = chrono::Duration::try_seconds(seconds) else {
        return GateQueueAge::Unread;
    };
    GateQueueAge::Measured {
        packet,
        seconds,
        bound_mins,
        at_or_past_bound: wait_reaches_bound(wait, bound_mins),
    }
}

/// PURE: the dock claims standing ahead of a request accepted at
/// `taken` — every one of them until it has waited past the bound, none
/// after ([`past_the_bound`]).
pub(crate) fn dock_ahead_of(
    dock: usize,
    taken: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    bound_mins: i64,
) -> usize {
    if past_the_bound(taken, now, bound_mins) {
        0
    } else {
        dock
    }
}

/// The tier a request stands in. Ordered: the derive compares in
/// declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tier {
    /// A train's assembled tree takes the next free bay.
    Train,
    /// Urgent or emergency work, a lost gate's relaunch, or a request past
    /// the age bound.
    Front,
    /// A car released at the dock: its next stop is a train.
    Released,
    /// A first gate, or a car not yet released, by age.
    Arrival,
}

pub(super) const TRAIN_FULL_BAY: &str = "train-full-bay";

/// The train named by a guarded conductor submission after a full bay.
pub(crate) fn queued_train(gate: &Value) -> Option<&str> {
    let metadata = gate.get("metadata")?;
    let submission = boss_jobs::gate_reservation::submission(metadata).ok()??;
    if submission.submitted_by != crate::identity::CONDUCTOR
        || gate["id"].as_str() != Some(submission.intent.packet.as_str())
    {
        return None;
    }
    let source = boss_jobs::gate_reservation::source_metadata(metadata).ok()?;
    if source["gate_queue_selection"].as_str() != Some(TRAIN_FULL_BAY)
        || source["train_gate"].as_bool() != Some(true)
        || metadata["train_gate"] != source["train_gate"]
        || metadata["train"] != source["train"]
        || source["sha"].as_str() != Some(submission.intent.head.as_str())
        || source["hold"].as_str().is_none_or(str::is_empty)
    {
        return None;
    }
    source["train"].as_str().filter(|train| !train.is_empty())
}

/// A released capacity slot authorizes only the original, still-owed
/// train gate. Both the resident and direct admission use this test.
pub(crate) fn queued_train_matches(gate: &Value, train: &Value) -> bool {
    let Some(train_id) = queued_train(gate) else {
        return false;
    };
    let Some(packet) = gate["id"].as_str() else {
        return false;
    };
    let binding = &train["metadata"][crate::train_gate::KEY_RUN];
    let retired = &train["metadata"][crate::train_gate::KEY_REFUSALS];
    train["id"].as_str() == Some(train_id)
        && train["kind"].as_str() == Some("pr-train")
        && train["status"].as_str() == Some("open")
        && crate::train::find_step(train, "ci", "CI verdict")
            .is_some_and(|step| matches!(step["status"].as_str(), Some("ready" | "active")))
        && crate::train::train_ref_of(train)
            .and_then(|r| r.split_once('@'))
            .is_some_and(|(branch, sha)| {
                gate["metadata"]["branch"].as_str() == Some(branch)
                    && sha.len() >= 7
                    && gate["metadata"]["sha"]
                        .as_str()
                        .is_some_and(|head| head.starts_with(sha))
            })
        && (binding.is_null() || binding.as_str() == Some(packet))
        && (retired.is_null()
            || retired.as_array().is_some_and(|entries| {
                entries.iter().all(|entry| {
                    entry["gate_run"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && id != packet)
                })
            }))
}

/// PURE: why this queued train gate's own train can never owe it again,
/// or `None` while a later pass might find it owed. Two facts are final:
/// a closed packet does not reopen, and a completed or skipped step is
/// frozen. Every other mismatch is retained until one of them holds, so
/// no request outlives its train (review 3e407a24 F1 of car 6dd75044).
/// A read that is not this train, or shows no CI step, proves nothing.
pub(super) fn queued_train_ended(gate: &Value, train: &Value) -> Option<String> {
    let train_id = queued_train(gate)?;
    if train["id"].as_str() != Some(train_id) || train["kind"].as_str() != Some("pr-train") {
        return None;
    }
    if let Some(status @ ("closed" | "cancelled")) = train["status"].as_str() {
        return Some(format!("train {train_id} is {status}"));
    }
    match crate::train::find_step(train, "ci", "CI verdict")?["status"].as_str() {
        Some(status @ ("completed" | "skipped")) => {
            Some(format!("train {train_id}'s CI step is {status}"))
        }
        _ => None,
    }
}

/// Where a request stands and why, in words its packet can carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Standing {
    pub tier: Tier,
    pub why: String,
}

/// PURE: the item a gate answers — its own park answer first, which the
/// builder gave with the finished diff, else the item its open car
/// carries (`train::priority_item`). `None` for a gate that names none.
pub(crate) fn answered_item<'a>(gate: &'a Value, car: Option<&'a Value>) -> Option<&'a str> {
    let md = gate.get("metadata");
    [
        boss_jobs::car::PARK_BACKLOG_ITEM,
        boss_jobs::car::PARK_PARTIAL_ITEM,
    ]
    .into_iter()
    .find_map(|key| {
        md.and_then(|m| m.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
    .or_else(|| car.and_then(crate::train::priority_item))
}

/// The open car a gate's branch carries, as `boss gate`'s own guard
/// finds it (`car::open_car_for`).
pub(crate) fn car_of<'a>(gate: &Value, cars: &'a [Value]) -> Option<&'a Value> {
    gate.pointer("/metadata/branch")
        .and_then(Value::as_str)
        .filter(|b| !b.is_empty())
        .and_then(|branch| boss_jobs::car::open_car_for(cars, branch))
}

/// How a pressing priority is said: its stored word (`emergency`,
/// `urgent`), else `priority <number>` for a number between them.
fn pressing_word(p: Priority) -> String {
    boss_core::priority::word(p).map_or_else(|| format!("priority {p}"), str::to_owned)
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// PURE: where one request stands. `ranks` maps an item id to its
/// rank (`urgent_first::answered_rank`); an item missing from it ranks
/// standard, because ordering decides who goes first, never who goes.
/// `lent` holds what urgent work lends the car and the gate-run it waits
/// on (backlog 95c4b516), as the pulls rank them; empty when unread.
/// The front tier is the band's: a priority whose band outranks standard
/// (`top_board::outranks_standard`, the Critical band's flag), read off
/// the NUMBER since backlog 9ca42fe5's readers-first car — the old
/// four-step rank left a 750 at the back by age (review 7014e0c5,
/// note_rank_readers_left). `bound_mins` is the policy's car gate age
/// bound ([`past_the_bound`]).
pub(crate) fn standing(
    gate: &Value,
    cars: &[Value],
    ranks: &std::collections::HashMap<String, Priority>,
    lent: &LentRanks,
    accepted_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    bound_mins: i64,
) -> Standing {
    if let Some(train) = queued_train(gate) {
        return Standing {
            tier: Tier::Train,
            why: format!("train {} takes the next free bay", short(train)),
        };
    }
    let car = car_of(gate, cars);
    let pressing = |p: Priority| crate::top_board::outranks_standard(p).then_some(p);
    let loan = |id: &str, at: Priority| {
        lent.of(id)
            .filter(|loan| loan.priority == at)
            .map(|loan| loan.said())
    };
    let own_or_lent = |row: &Value| {
        let id = row["id"].as_str().unwrap_or_default();
        let r = pressing(lent.above(id, crate::top_board::priority_of(row)))?;
        Some((r, loan(id, r).unwrap_or_else(|| pressing_word(r))))
    };
    let item = answered_item(gate, car);
    let car_id = car
        .and_then(|c| c.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    // The item first, because it is what the work is for; then the rows
    // themselves. The first of equal ranks is the one said.
    let said = [
        item.and_then(|i| {
            let r = ranks.get(i).copied().and_then(pressing)?;
            let said = match loan(i, r) {
                Some(needed) => format!("answers item {}, {needed}", short(i)),
                None => format!("answers {} item {}", pressing_word(r), short(i)),
            };
            Some((r, said))
        }),
        own_or_lent(gate).map(|(r, is)| (r, format!("the gate-run itself is {is}"))),
        car.and_then(own_or_lent)
            .map(|(r, is)| (r, format!("its car {} is {is}", short(car_id)))),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|(p, _)| crate::top_board::drain_rank(*p));
    if let Some((p, said)) = said {
        return Standing {
            tier: Tier::Front,
            why: format!("{}: {said}", pressing_word(p)),
        };
    }
    // A LOST GATE'S RELAUNCH (backlog fc994023, design e8abd8b3 D3): the
    // lost run already waited its turn and held a bay, and infrastructure
    // took the bay back, so the back of the line would charge the car
    // twice. Bounded: `lost_gate` relaunches a (branch, sha) once.
    if let Some(lost) = gate
        .get("metadata")
        .and_then(boss_jobs::lost_gate::relaunched)
    {
        return Standing {
            tier: Tier::Front,
            why: format!(
                "relaunch of lost gate {}: a loss is never a verdict on the branch",
                short(lost)
            ),
        };
    }
    if past_the_bound(accepted_at, now, bound_mins) {
        let waited = (now - accepted_at).num_seconds();
        return Standing {
            tier: Tier::Front,
            why: format!(
                "waiting {} h {:02} min, past the {bound_mins}-minute age bound: \
                 promoted so no gate starves, and the dock's re-gates wait behind it",
                waited / 3600,
                (waited % 3600) / 60,
            ),
        };
    }
    match car {
        Some(c) if crate::train::parked_ready(c) => Standing {
            tier: Tier::Released,
            why: format!(
                "car {} is released at the dock: its next stop is a train",
                short(car_id)
            ),
        },
        Some(c) if boss_jobs::car::is_parked(c) => Standing {
            tier: Tier::Arrival,
            why: format!("car {} is held at the dock, so by age", short(car_id)),
        },
        _ => Standing {
            tier: Tier::Arrival,
            why: "a first gate, by age".into(),
        },
    }
}

/// PURE: the sentence a waiting request carries on its packet.
pub(crate) fn place_text(
    position: usize,
    trains: usize,
    dock: usize,
    earlier: usize,
    why: &str,
) -> String {
    let count = |n: usize, one: &str, many: &str| {
        (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
    };
    let parts: Vec<String> = [
        count(trains, "train gate", "train gates"),
        count(dock, "dock re-gate", "dock re-gates"),
        count(earlier, "gate ahead in line", "gates ahead in line"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let ahead = match parts.split_last() {
        None => "next for a free gate".to_string(),
        Some((last, [])) => format!("behind {last}"),
        Some((last, rest)) => format!("behind {} and {last}", rest.join(", ")),
    };
    format!("position {position}: {ahead}; {why}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn at(s: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    /// A resident gate-run as the supervisor reads it: the branch and the
    /// park answer the builder gave, nothing else that ordering reads.
    fn gate(id: &str, branch: &str, answer: (&str, &str)) -> Value {
        json!({"id": id, "priority": "standard",
            "metadata": {"branch": branch, answer.0: answer.1}})
    }

    /// A car as `kind=ship-a-change&status=open&full=true` returns it,
    /// with the review step the dock reads.
    fn car(branch: &str, item: &str, review: &str, review_md: Value) -> Value {
        json!({"id": format!("car-{branch}"), "priority": "standard", "status": "open",
            "metadata": {"branch": branch, "partial_item": item},
            "steps": [
                {"spec_slug": "gate", "title": "Gate", "status": "completed", "metadata": {}},
                {"spec_slug": "review", "title": "Open for review", "status": review,
                 "metadata": review_md}]})
    }

    fn ordered(
        accepted: &[(&str, &str)],
        gates: &[Value],
        cars: &[Value],
        ranks: &HashMap<String, Priority>,
        now: &str,
    ) -> Vec<String> {
        let now = at(now);
        let mut keyed: Vec<(Tier, chrono::DateTime<chrono::Utc>, String)> = accepted
            .iter()
            .map(|(id, when)| {
                let row = gates.iter().find(|g| g["id"] == *id).unwrap();
                let s = standing(
                    row,
                    cars,
                    ranks,
                    &LentRanks::default(),
                    at(when),
                    now,
                    BOUND,
                );
                (s.tier, at(when), id.to_string())
            })
            .collect();
        keyed.sort();
        keyed.into_iter().map(|(_, _, id)| id).collect()
    }

    #[test]
    fn a_durably_queued_train_keeps_priority_over_older_car_gates() {
        let mut car = gate("car", "fix/car", ("park_backlog_item", "urgent"));
        car["priority"] = json!("urgent");
        let submission = json!({
            "contract_version":1,
            "command":"aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa",
            "submitted_by":crate::identity::CONDUCTOR,
            "supervisor":crate::identity::CONDUCTOR,
            "intent":{
                "contract_version":1, "packet":"train-gate", "namespace":"gates",
                "name":"gate-train", "head":"fixture", "mode":"auto",
                "file_id":"fixture-file", "sha256":"fixture-digest", "size_bytes":1,
            },
            "source":{"train":"train-1","train_gate":true,"branch":"train/example",
                       "sha":"fixture", "hold":"test train's gate",
                       "gate_queue_selection":TRAIN_FULL_BAY}
        });
        let mut train = json!({"id":"train-gate","metadata":{
            "train":"train-1","train_gate":true,"branch":"train/example","sha":"fixture",
            "gate_submission":submission,
            "_immutable_metadata":{"gate_submission":submission}
        }});
        assert_eq!(
            ordered(
                &[
                    ("car", "2026-12-12T05:10:00Z"),
                    ("train-gate", "2026-12-12T05:14:40Z")
                ],
                &[car.clone(), train.clone()],
                &[],
                &HashMap::new(),
                "2026-12-12T05:15:00Z",
            ),
            ["train-gate", "car"],
        );
        train["metadata"]["gate_submission"]["submitted_by"] = json!("other");
        assert_eq!(
            ordered(
                &[
                    ("car", "2026-12-12T05:10:00Z"),
                    ("train-gate", "2026-12-12T05:14:40Z")
                ],
                &[car, train],
                &[],
                &HashMap::new(),
                "2026-12-12T05:15:00Z",
            ),
            ["car", "train-gate"],
        );
    }

    /// TODAY'S CASE, from the record of 2026-11-19. Two standard first
    /// gates accepted at 13:30:16 and 14:24:02, then the urgent standby
    /// car's re-gate at 14:37:31 (answering urgent item 47601829 as a
    /// partial). At 14:52:13 a gate freed and FIFO gave it to 904bc3fd;
    /// the urgent re-gate goes first.
    #[test]
    fn the_urgent_standby_re_gate_goes_before_older_first_gates() {
        let gates = vec![
            gate(
                "904bc3fd",
                "fix/policy-decision-cache-sweeps-expired-and-caps-its-size",
                ("park_backlog_item", "5f83e4ed"),
            ),
            gate(
                "02a682c9",
                "fix/account-type-and-tier-checks-read-their-own-class-axis",
                ("park_partial_item", "3ff7205c"),
            ),
            gate(
                "70d16d8a",
                "feat/a-standby-shell-stands-off-the-dev-pods-node",
                ("park_partial_item", "47601829"),
            ),
        ];
        // The car was held for its re-review at the time: not released.
        let cars = vec![car(
            "feat/a-standby-shell-stands-off-the-dev-pods-node",
            "47601829",
            "active",
            json!({"hold": "waits for review run 051927d9"}),
        )];
        let ranks = HashMap::from([
            ("5f83e4ed".to_string(), Priority::Standard),
            ("3ff7205c".to_string(), Priority::Standard),
            ("47601829".to_string(), Priority::Urgent),
        ]);
        let accepted = [
            ("904bc3fd", "2026-11-19T13:30:16Z"),
            ("02a682c9", "2026-11-19T14:24:02Z"),
            ("70d16d8a", "2026-11-19T14:37:31Z"),
        ];
        assert_eq!(
            ordered(&accepted, &gates, &cars, &ranks, "2026-11-19T14:52:13Z"),
            vec!["70d16d8a", "904bc3fd", "02a682c9"]
        );
        let urgent = standing(
            &gates[2],
            &cars,
            &ranks,
            &LentRanks::default(),
            at("2026-11-19T14:37:31Z"),
            at("2026-11-19T14:52:13Z"),
            BOUND,
        );
        assert_eq!(urgent.tier, Tier::Front);
        assert!(urgent.why.contains("urgent"), "{}", urgent.why);
        assert!(urgent.why.contains("47601829"), "{}", urgent.why);
    }

    /// The item a gate answers is its own park answer, else its car's.
    #[test]
    fn a_gate_answers_its_park_item_else_its_cars() {
        let parked = gate("g", "fix/x", ("park_backlog_item", "item-a"));
        let bare = json!({"id": "h", "metadata": {"branch": "fix/x"}});
        let c = car("fix/x", "item-b", "ready", json!({}));
        assert_eq!(answered_item(&parked, Some(&c)), Some("item-a"));
        assert_eq!(answered_item(&bare, Some(&c)), Some("item-b"));
        assert_eq!(answered_item(&bare, None), None);
    }

    /// A released car's re-gate — parked, review open, no hold — goes
    /// before an older first gate: its next stop is a train. A HELD car
    /// at the dock is not released and keeps its arrival place.
    #[test]
    fn a_released_cars_re_gate_goes_before_older_first_gates_and_a_held_one_does_not() {
        let gates = vec![
            gate("first", "fix/new-work", ("park_backlog_item", "i1")),
            gate("released", "fix/released", ("park_backlog_item", "i2")),
            gate("held", "fix/held", ("park_backlog_item", "i3")),
        ];
        let cars = vec![
            car("fix/released", "i2", "ready", json!({})),
            car(
                "fix/held",
                "i3",
                "ready",
                json!({"hold": "a person's hold"}),
            ),
        ];
        let ranks = HashMap::new();
        let accepted = [
            ("first", "2026-11-19T16:03:00Z"),
            ("held", "2026-11-19T16:04:00Z"),
            ("released", "2026-11-19T16:05:00Z"),
        ];
        assert_eq!(
            ordered(&accepted, &gates, &cars, &ranks, "2026-11-19T16:10:00Z"),
            vec!["released", "first", "held"]
        );
        let s = standing(
            &gates[1],
            &cars,
            &ranks,
            &LentRanks::default(),
            at("2026-11-19T16:05:00Z"),
            at("2026-11-19T16:10:00Z"),
            BOUND,
        );
        assert_eq!(s.tier, Tier::Released);
        assert!(s.why.contains("next stop is a train"), "{}", s.why);
    }

    /// WHAT URGENT WORK WAITS ON TAKES THE NEXT BAY (backlog 95c4b516).
    /// On 2026-12-30 car 619f9e9e, standard with a standard item, was lent
    /// urgent through 5f7fd06c by 2ae53ee2; its gate stood by age. An item
    /// with no car yet is lent the same way, and with the loan ended the
    /// gate goes back to the tier its own car gives it.
    #[test]
    fn a_gate_lent_urgent_rank_goes_first_and_names_who_needs_it() {
        let gates = [
            gate("older", "fix/older", ("park_backlog_item", "plain")),
            gate("carried", "fix/carried", ("park_partial_item", "plain")),
        ];
        let cars = [car("fix/carried", "plain", "active", json!({}))];
        let ranks = HashMap::from([("plain".to_string(), Priority::Standard)]);
        let then = at("2026-12-30T14:23:00Z");
        let stands = |gate: &Value, ranks: &HashMap<String, Priority>, lent: &LentRanks| {
            standing(gate, &cars, ranks, lent, then, then, BOUND)
        };
        for borrower in ["car-fix/carried", "carried"] {
            let lent: LentRanks = serde_json::from_value(json!({
                borrower: {"priority": "urgent", "lent_by": "2ae53ee2-88b8"}
            }))
            .unwrap();
            let s = stands(&gates[1], &ranks, &lent);
            assert_eq!(s.tier, Tier::Front, "{borrower}: {}", s.why);
            assert!(
                s.why.contains("urgent because 2ae53ee2 needs it"),
                "{}",
                s.why
            );
            assert_eq!(stands(&gates[0], &ranks, &lent).tier, Tier::Arrival);
        }
        let raised = HashMap::from([("plain".to_string(), Priority::Urgent)]);
        let lent: LentRanks =
            serde_json::from_value(json!({"plain": {"priority": "urgent", "lent_by": "2ae53ee2"}}))
                .unwrap();
        let s = stands(&gates[0], &raised, &lent);
        assert_eq!(s.tier, Tier::Front);
        assert!(
            s.why
                .contains("answers item plain, urgent because 2ae53ee2 needs it"),
            "{}",
            s.why
        );
        assert_eq!(
            stands(&gates[1], &ranks, &LentRanks::default()).tier,
            Tier::Released
        );
    }

    /// FAIR: a first gate past the age bound joins the front tier and,
    /// being older, goes before a fresher urgent one; one minute short of
    /// the bound it does not. (The two hours were `AGE_CAP_SECS` until the
    /// cap became the policy's one bound, backlog 7c2ad89b.)
    #[test]
    fn a_first_gate_past_the_bound_is_promoted_ahead_of_fresher_urgent_work() {
        let gates = vec![
            gate("old", "fix/old", ("park_backlog_item", "plain")),
            gate("urgent", "fix/urgent", ("park_backlog_item", "hot")),
        ];
        let ranks = HashMap::from([
            ("plain".to_string(), Priority::Standard),
            ("hot".to_string(), Priority::Urgent),
        ]);
        let accepted = [
            ("old", "2026-11-19T10:00:00Z"),
            ("urgent", "2026-11-19T11:30:00Z"),
        ];
        assert_eq!(
            ordered(&accepted, &gates, &[], &ranks, "2026-11-19T12:00:01Z"),
            vec!["old", "urgent"]
        );
        assert_eq!(
            ordered(&accepted, &gates, &[], &ranks, "2026-11-19T11:59:00Z"),
            vec!["urgent", "old"]
        );
        let aged = standing(
            &gates[0],
            &[],
            &ranks,
            &LentRanks::default(),
            at("2026-11-19T10:00:00Z"),
            at("2026-11-19T12:00:01Z"),
            BOUND,
        );
        assert_eq!(aged.tier, Tier::Front);
        assert!(aged.why.contains("2 h 00 min"), "{}", aged.why);
        assert!(aged.why.contains("120-minute age bound"), "{}", aged.why);
    }

    /// An unread item is standard, never urgent; a gate-run or car marked
    /// urgent on its own row is urgent without an item.
    #[test]
    fn urgency_is_read_off_the_item_the_car_or_the_gate_and_an_unread_item_is_standard() {
        let now = at("2026-11-19T12:00:00Z");
        let then = at("2026-11-19T11:50:00Z");
        let unread = gate("u", "fix/u", ("park_backlog_item", "never-read"));
        assert_eq!(
            standing(
                &unread,
                &[],
                &HashMap::new(),
                &LentRanks::default(),
                then,
                now,
                BOUND
            )
            .tier,
            Tier::Arrival
        );
        let mut own = gate("o", "fix/o", ("park_backlog_item", "never-read"));
        own["priority"] = json!("urgent");
        assert_eq!(
            standing(
                &own,
                &[],
                &HashMap::new(),
                &LentRanks::default(),
                then,
                now,
                BOUND
            )
            .tier,
            Tier::Front
        );
        let mut hot_car = car("fix/c", "never-read", "active", json!({"hold": "review"}));
        hot_car["priority"] = json!("emergency");
        let bare = json!({"id": "c", "priority": "standard", "metadata": {"branch": "fix/c"}});
        let s = standing(
            &bare,
            &[hot_car],
            &HashMap::new(),
            &LentRanks::default(),
            then,
            now,
            BOUND,
        );
        assert_eq!(s.tier, Tier::Front);
        assert!(s.why.contains("emergency"), "{}", s.why);
    }

    /// Readers before writers (backlog 9ca42fe5, note_rank_readers_left):
    /// the front tier is the Critical band's, read off the NUMBER through
    /// the band's `outranks_standard` flag. On the old four-step rank a
    /// 750 — Critical, floor 700 — ranked level with standard and waited
    /// its turn by age; a 650 (High) stays in its tier.
    #[test]
    fn a_critical_number_between_the_legacy_ones_goes_to_the_front() {
        let now = at("2026-11-19T12:00:00Z");
        let then = at("2026-11-19T11:50:00Z");
        let mut critical = gate("c", "fix/c", ("park_backlog_item", "never-read"));
        critical["priority"] = json!(750);
        let s = standing(
            &critical,
            &[],
            &HashMap::new(),
            &LentRanks::default(),
            then,
            now,
            BOUND,
        );
        assert_eq!(s.tier, Tier::Front, "{}", s.why);
        assert!(s.why.contains("750"), "{}", s.why);
        let mut high = gate("h", "fix/h", ("park_backlog_item", "never-read"));
        high["priority"] = json!(650);
        assert_eq!(
            standing(
                &high,
                &[],
                &HashMap::new(),
                &LentRanks::default(),
                then,
                now,
                BOUND
            )
            .tier,
            Tier::Arrival
        );
    }

    /// BACKLOG fc994023, design e8abd8b3 D3. Lost run 0e7a03d7's relaunch
    /// was refused at the bound 177 times, 01:54Z to 07:53Z on 2026-10-17,
    /// while every gate that freed a bay gave it to another. In the line it
    /// stands in the front tier: ahead of older first gates and a released
    /// car, behind an urgent gate accepted before it, and a waiting train
    /// still goes before all of them. A blank key is no relaunch.
    #[test]
    fn a_lost_gates_relaunch_stands_in_the_front_tier() {
        let mut relaunch = gate("relaunch", "fix/lost", ("park_backlog_item", "i1"));
        relaunch["metadata"][boss_jobs::lost_gate::RELAUNCH_OF] =
            json!("0e7a03d7-0000-4000-8000-000000000001");
        let gates = vec![
            gate("first", "fix/first", ("park_backlog_item", "i2")),
            gate("released", "fix/released", ("park_backlog_item", "i3")),
            gate("urgent", "fix/urgent", ("park_backlog_item", "hot")),
            relaunch,
        ];
        let cars = vec![car("fix/released", "i3", "ready", json!({}))];
        let ranks = HashMap::from([("hot".to_string(), Priority::Urgent)]);
        let accepted = [
            ("first", "2026-10-17T01:00:00Z"),
            ("released", "2026-10-17T01:10:00Z"),
            ("urgent", "2026-10-17T01:50:00Z"),
            ("relaunch", "2026-10-17T01:54:00Z"),
        ];
        assert_eq!(
            ordered(&accepted, &gates, &cars, &ranks, "2026-10-17T02:00:00Z"),
            vec!["urgent", "relaunch", "released", "first"]
        );
        let stands = |gate: &Value| {
            let at = at("2026-10-17T01:54:00Z");
            standing(gate, &cars, &ranks, &LentRanks::default(), at, at, BOUND)
        };
        let s = stands(&gates[3]);
        assert_eq!(s.tier, Tier::Front);
        assert_eq!(
            s.why,
            "relaunch of lost gate 0e7a03d7: a loss is never a verdict on the branch"
        );
        use crate::gate::{Requester, admits};
        assert!(!admits(2, 1, 3, Requester::Car), "a train goes before it");
        let mut blank = gates[3].clone();
        blank["metadata"][boss_jobs::lost_gate::RELAUNCH_OF] = json!("  ");
        assert_eq!(stands(&blank).tier, Tier::Arrival);
    }

    /// The packet says where it stands and what stands before it.
    #[test]
    fn a_waiting_request_states_its_position_and_what_is_ahead() {
        assert_eq!(
            place_text(3, 1, 1, 0, "urgent: answers urgent item 47601829"),
            "position 3: behind 1 train gate and 1 dock re-gate; urgent: answers urgent item 47601829"
        );
        assert_eq!(
            place_text(1, 0, 0, 0, "a first gate, by age"),
            "position 1: next for a free gate; a first gate, by age"
        );
        assert_eq!(
            place_text(4, 0, 0, 3, "a first gate, by age"),
            "position 4: behind 3 gates ahead in line; a first gate, by age"
        );
        assert_eq!(
            place_text(5, 2, 0, 2, "x"),
            "position 5: behind 2 train gates and 2 gates ahead in line; x"
        );
    }

    /// The delivery policy's `car_gate_age_bound_mins` as it ships (v13,
    /// and the compiled fallback): two hours.
    const BOUND: i64 = boss_jobs::delivery::DEFAULT_CAR_GATE_AGE_BOUND_MINS as i64;

    /// BACKLOG 7c2ad89b, MEASURED 2026-11-18: car gate 476673fa queued at
    /// 17:07Z and was still unlaunched near 19:20Z while dock re-gates took
    /// every bay that freed, and its re-gate 8df30bcc (20:16Z) was passed
    /// again by dock re-gates at 20:22Z and 20:34Z. Three bays, two busy,
    /// one dock claim, the two-hour bound: the car that has waited past it
    /// takes the free bay; a car inside the bound still yields to the dock;
    /// a waiting train still goes before both.
    #[test]
    fn a_car_gate_past_its_bound_goes_before_the_dock_and_behind_a_train() {
        use crate::gate::{Requester, admits};
        let dock = 1;
        let starved = at("2026-11-18T17:07:00Z");
        let fresh = at("2026-11-18T19:00:00Z");
        let now = at("2026-11-18T19:20:00Z");
        let ahead = |taken, trains: usize| trains + dock_ahead_of(dock, taken, now, BOUND);
        assert!(
            admits(2, ahead(starved, 0), 3, Requester::Car),
            "2h13m in line: the free bay is the car's, not the dock's"
        );
        assert!(
            !admits(2, ahead(fresh, 0), 3, Requester::Car),
            "20 minutes in line: the dock still goes first"
        );
        assert!(
            !admits(2, ahead(starved, 1), 3, Requester::Car),
            "a waiting train goes before even a starved car"
        );
        assert!(
            past_the_bound(at("2026-11-18T17:20:00Z"), now, BOUND),
            "the bound is inclusive: exactly two hours have waited past it"
        );
    }

    /// BACKLOG 09530543, MEASURED 2026-11-29: seven released cars had each
    /// missed three or four trains, three of three bays running and eight
    /// gate-runs queued, because the dock filed a re-gate only into a bay
    /// no queued gate was owed. In the line it stands as any request does:
    /// ahead of a fresher or older first gate inside the bound, behind
    /// urgent work and behind a gate past the bound (7c2ad89b, the inverse
    /// starvation), and past the bound itself it leads in its turn — so
    /// neither can starve the other.
    #[test]
    fn a_dock_re_gate_stands_in_the_line_and_ages_to_its_front() {
        let dock = json!({"id": "regate", "priority": "standard",
            "metadata": {"branch": "feat/stale", "park_summary": "the car",
                "dock_regate": {"car": "car-feat/stale", "main": "m"}}});
        let gates = vec![
            gate("starved", "fix/starved", ("park_backlog_item", "i1")),
            gate("first", "fix/first", ("park_backlog_item", "i2")),
            gate("urgent", "fix/urgent", ("park_backlog_item", "hot")),
            dock,
        ];
        let cars = vec![car("feat/stale", "i3", "ready", json!({}))];
        let ranks = HashMap::from([("hot".to_string(), Priority::Urgent)]);
        let accepted = [
            ("starved", "2026-11-28T23:15:00Z"),
            ("first", "2026-11-29T01:00:00Z"),
            ("regate", "2026-11-29T01:05:00Z"),
            ("urgent", "2026-11-29T01:10:00Z"),
        ];
        assert_eq!(
            ordered(&accepted, &gates, &cars, &ranks, "2026-11-29T01:52:00Z"),
            vec!["starved", "urgent", "regate", "first"]
        );
        // The same line, two hours after the re-gate took its place: the
        // places past the bound go in the order they were taken, and a
        // fresher urgent gate goes behind them.
        let later = [
            accepted[0],
            accepted[1],
            accepted[2],
            ("urgent", "2026-11-29T03:00:00Z"),
        ];
        assert_eq!(
            ordered(&later, &gates, &cars, &ranks, "2026-11-29T03:06:00Z"),
            vec!["starved", "first", "regate", "urgent"]
        );
        let s = standing(
            &gates[3],
            &cars,
            &HashMap::new(),
            &LentRanks::default(),
            at("2026-11-29T01:05:00Z"),
            at("2026-11-29T01:52:00Z"),
            BOUND,
        );
        assert_eq!(s.tier, Tier::Released, "{}", s.why);
        // A waiting train still goes before it.
        use crate::gate::{Requester, admits};
        assert!(!admits(2, 1, 3, Requester::Car));
    }

    /// BACKLOG 7c2ad89b IN THE TIERED LINE (64d960e7). Car gate 476673fa
    /// queued at 17:07Z on 2026-11-18 and was still waiting past 19:10Z
    /// while dock re-gates took every bay that freed. Past the bound it
    /// counts no dock claim; so it must also stand at the FRONT of the
    /// line, or a fresher urgent request sorted before it would hold the
    /// bay the dock yielded to the starved one. Three bays, two busy, one
    /// dock claim: the starved gate leads and takes the free bay, the
    /// urgent one still yields to the dock, and a waiting train goes
    /// before all of them.
    #[test]
    fn a_request_past_the_bound_leads_the_line_and_alone_passes_the_dock() {
        use crate::gate::{Requester, admits};
        let gates = vec![
            gate("476673fa", "fix/starved", ("park_backlog_item", "plain")),
            gate("urgent", "fix/urgent", ("park_backlog_item", "hot")),
        ];
        let ranks = HashMap::from([
            ("plain".to_string(), Priority::Standard),
            ("hot".to_string(), Priority::Urgent),
        ]);
        let accepted = [
            ("476673fa", "2026-11-18T17:07:00Z"),
            ("urgent", "2026-11-18T18:12:00Z"),
        ];
        let now = "2026-11-18T19:10:00Z";
        assert_eq!(
            ordered(&accepted, &gates, &[], &ranks, now),
            vec!["476673fa", "urgent"],
            "2h03m in line, past the bound: it leads even fresher urgent work"
        );
        let dock = 1;
        let ahead =
            |when: &str, trains: usize| trains + dock_ahead_of(dock, at(when), at(now), BOUND);
        assert!(
            admits(2, ahead(accepted[0].1, 0), 3, Requester::Car),
            "past the bound: the free bay is the starved gate's, not the dock's"
        );
        assert!(
            !admits(2, ahead(accepted[1].1, 0), 3, Requester::Car),
            "inside the bound, urgent or not: the dock still goes first"
        );
        assert!(
            !admits(2, ahead(accepted[0].1, 1), 3, Requester::Car),
            "a waiting train goes before even a starved gate"
        );
    }
}
