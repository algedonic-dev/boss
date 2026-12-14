//! AN OWED REVIEW OUTRANKS A NEW BUILD, AT THE URGENT-FIRST DOOR (backlog
//! 544984e5; design 3f6b579f D1, as David amended it 2026-11-25/26).
//!
//! THE CASE. Measured 2026-11-25: from 18:56Z to 00:00Z no train arrived
//! and the held pile rose from 25 cars to 30, while builder slots ran 3-4
//! of 4 on urgent builds. Five CHANGES repairs by agent-claude-b (cars
//! 97fac683, c33ac171, f82e386f, 4739d541, 05d28e1e) waited first for
//! their repair dispatch and then, re-gated by 21:44Z, for their
//! re-review: each dispatch was refused URGENT FIRST
//! (`crate::urgent_first`) because the cars' items are STANDARD and urgent
//! builds stood ready for the same seat. The documented way past,
//! `--force-standard --why`, is refused by the agent harness, so an order
//! at 23:35Z to put re-reviews first could not be carried out, and the
//! interim was five `boss job priority` raises by hand.
//!
//! ONE LIFT, capped at urgent, applied to the rank the door judges the
//! dispatched step at, before it asks what else waits: A REVIEW OWED ON A
//! CAR — a held car's `review`, first or after CHANGES, or a landed car's
//! `landed-review` — ranks urgent while the yard's held pile is at or over
//! `held_review_bound`, the delivery policy's (D1 rule 2). One read, `GET
//! /api/yard/status`, which serves the pile (`held_cars`) and the policy
//! that bounds it (`policy.held_review_bound`) side by side, so the count
//! and the bound cannot come from two moments.
//!
//! A REPAIR AFTER CHANGES IS NOT LIFTED (backlog 8756ed61; design 374a5dac
//! Q1, answered A by David 2026-12-12). D1 rule 3 ranked it as its car's
//! item plus one level, so a standard repair outranked every fresh urgent
//! build; measured 2026-12-12, 37 standard repairs stood ahead of 14 fresh
//! urgent builds on the live build queue, undrained in 80 days. It keeps its
//! item's rank here and in the queue, and drains first only within it.
//!
//! THE PILE is the held cars a REVIEWER can move: `held_cars` of kind
//! `operator`, a hold on the review step. A car held because its dock
//! re-gate went red (`regate-red`) waits on a repair, not a reviewer.
//!
//! NOTHING UNREAD LIFTS ANYTHING. A dock the yard could not read, a dock
//! read as the caller's scoped slice (`read_scope` not `all`: the yard
//! serves each caller the packets its READ_JOB scope admits, so a slice
//! of a pile at the bound can read as under it — review ab677408), a
//! policy that serves no bound (an older server, or no active row), or a
//! failed read leaves the step at its item's rank, and the line says so —
//! an unread pile is neither "over" nor "under" (builder rule 21.2). The
//! door then judges exactly as before.
//!
//! THE QUEUE, NOT HERE: D1 rule 1 (an owed review ahead of a new build of
//! the SAME rank) is an ordering of a queue, where this is the door's
//! admission of one target — `boss_jobs::station_queue::Owed`, the order
//! the station pull `dispatch --next` takes. Rule 4 (the door and the
//! pull reading one ranking) holds with no function to share: a CHANGES
//! repair ranks at its item's own priority in named dispatch, in the
//! station pull and in the queue alike.

use boss_core::job::Priority;
use serde_json::Value;

/// Is `slug` on a packet of `kind` a review owed on a car — the held
/// car's `review` (its first, or its re-review after CHANGES) or the
/// landed car's `landed-review`?
pub(crate) fn owed_review(kind: &str, slug: &str) -> bool {
    kind == boss_jobs::regions::CAR_KIND
        && (slug == boss_jobs::car::REVIEW_SLUG || slug == boss_jobs::car::LANDED_REVIEW_SLUG)
}

fn id8(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// The yard's held pile and the bound it is judged against, as one
/// `/api/yard/status` answer serves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pile {
    Read { held: usize, bound: u64 },
    Unread(String),
}

/// PURE: read the pile and its bound off a `/api/yard/status` body.
pub(crate) fn pile(yard: &Value) -> Pile {
    // The yard says where its dock came from; only a dock read from the
    // station row is a reading (`dock_source`, backlog 2cb91534).
    match yard.get("dock_source").and_then(Value::as_str) {
        Some("station") => {}
        other => {
            return Pile::Unread(format!(
                "the yard did not read its dock (dock_source {})",
                other.unwrap_or("absent")
            ));
        }
    }
    // A dock read from the row is still only the caller's READ_JOB slice
    // of it, and a slice is not the pile: nine of ten held cars read as
    // under a bound of ten (review ab677408 of car 7b37efdf). Only a read
    // of every packet is a count of the yard; a scoped one, or a payload
    // that does not say which it served (an older server), is unread.
    match yard
        .get(boss_jobs::yard::READ_SCOPE_KEY)
        .and_then(Value::as_str)
    {
        Some(boss_jobs::yard::READ_SCOPE_ALL) => {}
        other => {
            return Pile::Unread(format!(
                "the yard served this caller a scoped slice of the dock, not every held car \
                 ({} {})",
                boss_jobs::yard::READ_SCOPE_KEY,
                other.unwrap_or("absent")
            ));
        }
    }
    let Some(bound) = yard
        .pointer("/policy/held_review_bound")
        .and_then(Value::as_u64)
        .filter(|b| *b > 0)
    else {
        return Pile::Unread(
            "the yard serves no policy.held_review_bound — an older server, or no active \
             delivery policy"
                .into(),
        );
    };
    let Some(cars) = yard.get("held_cars").and_then(Value::as_array) else {
        return Pile::Unread("the yard serves no held_cars lane".into());
    };
    // `kind` is absent on a payload older than the two brakes, and the
    // only brake then was the operator's hold (`CarHoldKind::default`).
    let held = cars
        .iter()
        .filter(|c| c.get("kind").and_then(Value::as_str).unwrap_or("operator") == "operator")
        .count();
    Pile::Read { held, bound }
}

/// The rank the urgent-first door judges this dispatch at, and the line
/// that says why when a lift applied or could not be judged. `rank` is
/// the step's own ([`crate::urgent_first::effective_priority`]); a CHANGES
/// repair keeps it (backlog 8756ed61).
pub(crate) async fn door_priority<F, Fut>(
    get: &F,
    priority: Priority,
    kind: &str,
    slug: &str,
    packet: &str,
) -> (Priority, Option<String>)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<Value>>>,
{
    if priority.number() >= Priority::Urgent.number() {
        return (priority, None);
    }
    if !owed_review(kind, slug) {
        return (priority, None);
    }
    const YARD: &str = "/api/yard/status";
    let read = match get(YARD.to_string()).await {
        Ok(Some(body)) => pile(&body),
        Ok(None) => Pile::Unread(format!("{YARD} answered nothing")),
        Err(e) => Pile::Unread(format!("{YARD}: {e:#}")),
    };
    match read {
        Pile::Read { held, bound } if held as u64 >= bound => (
            Priority::Urgent,
            Some(format!(
                "boss dispatch: `{slug}` on {} is a review owed on a car, and the yard holds \
                 {held} held car(s), at or over the delivery policy's held_review_bound of \
                 {bound} — it ranks as urgent work (design 3f6b579f D1, backlog 544984e5)",
                id8(packet)
            )),
        ),
        Pile::Read { .. } => (priority, None),
        Pile::Unread(why) => (
            priority,
            Some(format!(
                "boss dispatch: the held pile could not be read ({why}) — this review owed on \
                 a car keeps its item's rank"
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const CAR: &str = "97fac683-0000-4000-8000-000000000001";

    /// The yard as `/api/yard/status` serves it: `operator` held cars,
    /// `red` cars held on a red dock re-gate, the policy's bound.
    fn yard(operator: usize, red: usize, bound: Value) -> Value {
        let held: Vec<Value> = (0..operator)
            .map(|i| json!({ "id": format!("op-{i}"), "kind": "operator", "reason": "review" }))
            .chain((0..red).map(|i| json!({ "id": format!("red-{i}"), "kind": "regate-red" })))
            .collect();
        json!({ "dock_source": "station", "read_scope": "all", "held_cars": held,
                "policy": { "stall_hours": 6, "max_red_trains": 2, "held_review_bound": bound } })
    }

    /// The same yard as a caller whose policy scope reads only its own
    /// slice is served it: the dock is read from the station row
    /// (`dock_source` still `station`), but only the cars that slice
    /// admits are on it.
    fn scoped(mut body: Value) -> Value {
        body["read_scope"] = json!("scoped");
        body
    }

    /// A reader serving `answer` at `/api/yard/status`, counting its calls.
    fn reader(
        answer: Option<Value>,
    ) -> (
        impl Fn(String) -> std::future::Ready<anyhow::Result<Option<Value>>>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let get = move |path: String| {
            log.lock().unwrap().push(path.clone());
            std::future::ready(match (&answer, path.as_str()) {
                (Some(a), "/api/yard/status") => Ok(Some(a.clone())),
                _ => Err(anyhow::anyhow!("connection refused")),
            })
        };
        (get, seen)
    }

    const CAR_KIND: &str = boss_jobs::regions::CAR_KIND;

    #[test]
    fn a_held_review_and_a_landed_review_are_owed_and_a_build_is_not() {
        assert!(owed_review(CAR_KIND, boss_jobs::car::REVIEW_SLUG));
        assert!(owed_review(CAR_KIND, boss_jobs::car::LANDED_REVIEW_SLUG));
        assert!(!owed_review(CAR_KIND, "build"));
        assert!(!owed_review("backlog-item", "build"));
        assert!(!owed_review("backlog-item", boss_jobs::car::REVIEW_SLUG));
    }

    /// The pile counts the holds a reviewer can move: an operator's hold
    /// on the review step, never a red dock re-gate.
    #[test]
    fn the_pile_counts_review_holds_against_the_policys_bound() {
        assert_eq!(
            pile(&yard(30, 3, json!(10))),
            Pile::Read {
                held: 30,
                bound: 10
            }
        );
    }

    /// What is unread is said, never read as a count: a dock the yard
    /// could not read, a policy serving no bound (an older server), a
    /// bound of zero, and a body without the lane.
    #[test]
    fn an_unread_dock_or_an_unstated_bound_is_unread_never_a_count() {
        let mut dark = yard(30, 0, json!(10));
        dark["dock_source"] = json!("unavailable");
        let mut older = yard(30, 0, json!(10));
        older["policy"] = json!({ "stall_hours": 6, "max_red_trains": 2 });
        let mut laneless = yard(30, 0, json!(10));
        laneless.as_object_mut().unwrap().remove("held_cars");
        for (case, body) in [
            ("dark dock", dark),
            ("older server", older),
            ("zero bound", yard(30, 0, json!(0))),
            ("no lane", laneless),
        ] {
            assert!(
                matches!(pile(&body), Pile::Unread(_)),
                "{case}: {:?}",
                pile(&body)
            );
        }
    }

    /// A SCOPED READ OF THE DOCK IS NOT THE PILE (review ab677408 of car
    /// 7b37efdf). The yard serves each caller its READ_JOB slice and marks
    /// a scoped dock `dock_source: station` exactly as it marks a full
    /// one. Ten operator-held cars on the dock, nine visible to a scoped
    /// reviewer: read as a count, nine is under the bound of ten and the
    /// review stays standard with nothing said, so the door can refuse it
    /// URGENT FIRST against a pile that is in fact at the bound. Only a
    /// read of every packet is the pile; a slice is unread, and so is a
    /// payload that does not say which it served (an older server).
    #[test]
    fn a_scoped_read_of_the_same_dock_is_unread_never_a_count() {
        assert_eq!(
            pile(&yard(10, 0, json!(10))),
            Pile::Read {
                held: 10,
                bound: 10
            },
            "the full read of the dock is the pile"
        );
        let slice = scoped(yard(9, 0, json!(10)));
        match pile(&slice) {
            Pile::Unread(why) => assert!(why.contains("scoped"), "{why}"),
            read => panic!("a scoped slice read as {read:?}"),
        }
        let mut unstated = yard(10, 0, json!(10));
        unstated.as_object_mut().unwrap().remove("read_scope");
        assert!(
            matches!(pile(&unstated), Pile::Unread(_)),
            "{:?}",
            pile(&unstated)
        );
    }

    /// The door over the same two reads: the full one lifts the review to
    /// urgent; the scoped one keeps its item's rank and SAYS the pile was
    /// not read, rather than the silent "under the bound".
    #[tokio::test]
    async fn the_door_lifts_on_the_full_dock_and_says_unread_on_a_scoped_one() {
        let (full, _) = reader(Some(yard(10, 0, json!(10))));
        let (rank, _) = door_priority(
            &full,
            Priority::Standard,
            CAR_KIND,
            boss_jobs::car::REVIEW_SLUG,
            CAR,
        )
        .await;
        assert_eq!(rank, Priority::Urgent, "ten held at a bound of ten");
        let (slice, _) = reader(Some(scoped(yard(9, 0, json!(10)))));
        let (rank, said) = door_priority(
            &slice,
            Priority::Standard,
            CAR_KIND,
            boss_jobs::car::REVIEW_SLUG,
            CAR,
        )
        .await;
        assert_eq!(rank, Priority::Standard, "a slice lifts nothing");
        let said = said.expect("a scoped pile is said, not silent");
        assert!(said.contains("could not be read"), "{said}");
        assert!(said.contains("scoped"), "{said}");
    }

    /// RULE 2, THE 2026-11-25 COHORT: thirty held cars against a bound of
    /// ten, and a re-review of one of them (car 97fac683, item standard)
    /// is urgent work — the door no longer refuses it for a ready urgent
    /// build, and says why.
    #[tokio::test]
    async fn an_owed_review_at_or_over_the_held_bound_ranks_urgent() {
        for (slug, held) in [
            (boss_jobs::car::REVIEW_SLUG, 30),
            (boss_jobs::car::LANDED_REVIEW_SLUG, 10),
        ] {
            let (get, _) = reader(Some(yard(held, 0, json!(10))));
            let (rank, said) = door_priority(&get, Priority::Standard, CAR_KIND, slug, CAR).await;
            assert_eq!(rank, Priority::Urgent, "{slug} with {held} held");
            let said = said.expect("the lift is said");
            assert!(said.contains(&format!("{held} held")), "{said}");
            assert!(said.contains("held_review_bound of 10"), "{said}");
            assert!(said.contains(&CAR[..8]), "{said}");
        }
    }

    /// Under the bound an owed review keeps its item's rank, silently.
    #[tokio::test]
    async fn under_the_bound_an_owed_review_keeps_its_rank() {
        let (get, seen) = reader(Some(yard(9, 5, json!(10))));
        let got = door_priority(
            &get,
            Priority::Standard,
            CAR_KIND,
            boss_jobs::car::REVIEW_SLUG,
            CAR,
        )
        .await;
        assert_eq!(got, (Priority::Standard, None));
        assert_eq!(*seen.lock().unwrap(), vec!["/api/yard/status".to_string()]);
    }

    /// An unread yard lifts nothing, and the line names the read.
    #[tokio::test]
    async fn an_unread_yard_lifts_nothing_and_says_so() {
        let (get, _) = reader(None);
        let (rank, said) = door_priority(
            &get,
            Priority::Standard,
            CAR_KIND,
            boss_jobs::car::REVIEW_SLUG,
            CAR,
        )
        .await;
        assert_eq!(rank, Priority::Standard);
        let said = said.expect("an unread pile is said");
        assert!(said.contains("/api/yard/status"), "{said}");
        assert!(said.contains("keeps its item's rank"), "{said}");
    }

    /// A CHANGES REPAIR KEEPS ITS ITEM'S RANK (backlog 8756ed61; design
    /// 374a5dac, David 2026-12-12, retiring D1 rule 3's lift a level up).
    /// The build a CHANGES review returned is judged at its item's own
    /// rank, as the queue ranks it, so a scheduled item's repair stays
    /// scheduled and a standard one's stays standard — the door refuses it
    /// URGENT FIRST while its caller holds urgent work — and it costs no
    /// read.
    #[tokio::test]
    async fn a_changes_repair_keeps_its_items_rank_without_a_read() {
        let (get, seen) = reader(None);
        for (priority, expected) in [
            ("scheduled", Priority::Scheduled),
            ("standard", Priority::Standard),
        ] {
            let item = json!({"kind": "backlog-item", "priority": priority});
            let rank = crate::urgent_first::effective_priority(&get, &item)
                .await
                .unwrap();
            let got = door_priority(&get, rank, "backlog-item", "build", "6e6ab9ac").await;
            assert_eq!(got, (expected, None), "CHANGES repair of a {priority} item");
        }
        assert!(seen.lock().unwrap().is_empty(), "a repair needs no read");
    }

    /// Work already urgent or an emergency is never touched, and costs no
    /// read; a plain build is never lifted.
    #[tokio::test]
    async fn urgent_work_and_a_plain_build_are_left_as_they_are() {
        let (get, seen) = reader(Some(yard(30, 0, json!(10))));
        for rank in [Priority::Emergency, Priority::Urgent] {
            let got = door_priority(&get, rank, CAR_KIND, boss_jobs::car::REVIEW_SLUG, CAR).await;
            assert_eq!(got, (rank, None));
        }
        let got = door_priority(
            &get,
            Priority::Standard,
            "backlog-item",
            "build",
            "6e6ab9ac",
        )
        .await;
        assert_eq!(got, (Priority::Standard, None));
        assert!(
            seen.lock().unwrap().is_empty(),
            "{:?}",
            seen.lock().unwrap()
        );
    }
}
