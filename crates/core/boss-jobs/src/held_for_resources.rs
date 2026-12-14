//! A ready step that cannot get its resources says so on ITSELF: `held
//! for resources`, naming the pool, the amount and the station asked,
//! and since when (design 44e1e770 car C3, item d5df7700; David
//! 2026-12-01: "The job is then on hold until the station receives and
//! reserves the resources to process the job").
//!
//! WHY. A refused resource claim writes `waiting_on` on the step it was
//! made for, and the only step that bills a pool today is an agent-run's
//! `building` — a run `boss dispatch` then ends. So the record of the
//! wait died with the run milliseconds later, and the job whose work had
//! been refused still read plainly ready: 688 refusals in the week to
//! 2026-12-01, every pool's line empty.
//!
//! IT IS A STATE, NOT A TICKET (design 3425caf6). It reserves nothing,
//! names no executor and gives no position: rank decides who goes next,
//! and any eligible actor may be granted the work. So nothing that
//! chooses or claims work reads it — unlike
//! [`crate::flow_resources::holds_its_place`], which passes a step over
//! in every pull.
//!
//! ONE WRITER, ONE CLEAR. `boss dispatch` writes it inside the release it
//! already sends when the claim door refuses its run, so a refusal adds
//! no write and no event, and a retry refused by the same pool writes the
//! same value ([`record`] keeps `since`). The claim door drops it in the
//! claim's own write ([`without`]) — every start is a claim (backlog
//! 6ef4a36b). Withdrawn work is not ready, and only a READY step reads
//! as held ([`reading`]); clearing the key through the step merge door
//! withdraws it by hand.

use boss_core::job::StepStatus;
use serde_json::{Map, Value, json};

/// The step metadata key, and the key the claim door's refusal carries
/// the need under.
pub const KEY: &str = "held_for_resources";
const POOL: &str = "pool";
const NEEDS: &str = "needs";
const ASKED_OF: &str = "asked_of";
const SINCE: &str = "since";

/// The longest value the record keeps. A pool or station name and an
/// amount are far under it; anything longer is not one, and is dropped.
const MAX_CHARS: usize = 200;

/// PURE: what a refused claim asked for and of whom, as the claim door
/// answers it. Only exhaustion holds: an unknown capacity or duration is
/// a declaration to repair, and no release will ever cure it. A claim
/// refused the slot its bill keeps for other profiles holds too (backlog
/// e88ca65c; review e779cdb9 F2): a release on its line is what cures it.
/// It needs what it asked AND the slot beside it, on that host or another
/// of its line, so both are said: what it asked alone read as a need the
/// host already met, 2.5 with 3.5 free (review 8f590dfb F3).
pub fn need(refusal: &crate::flow_resources::Refusal) -> Option<Value> {
    if !crate::flow_resources::is_no_room(&refusal.reason) {
        return None;
    }
    let mut need = Map::from_iter([(POOL.to_string(), json!(refusal.pool))]);
    if let Some(kept) = &refusal.kept {
        let asks = &kept.asks;
        need.insert(
            NEEDS.into(),
            json!(format!("{asks} beside one kept slot of {asks}")),
        );
    }
    if let Some(demand) = refusal.observed.iter().find(|d| d.pool == refusal.pool) {
        need.insert(NEEDS.into(), json!(demand.amount));
    }
    if let Some(station) = refusal.refusing_station() {
        need.insert(ASKED_OF.into(), json!(station));
    }
    Some(Value::Object(need))
}

fn text<'a>(of: &'a Value, key: &str) -> Option<&'a str> {
    of.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.chars().count() <= MAX_CHARS)
}

/// PURE: the record for a step whose claim door answered `need`. A step
/// already held for the SAME pool keeps the instant its wait began, so a
/// retry refused again writes exactly what is there. Only the known
/// fields are kept, each bounded. `None` when no pool is named.
pub fn record(need: &Value, before: Option<&Value>, now: &str) -> Option<Value> {
    let pool = text(need, POOL)?;
    let since = before
        .filter(|before| text(before, POOL) == Some(pool))
        .and_then(|before| text(before, SINCE))
        .unwrap_or(now);
    let mut record = Map::from_iter([
        (POOL.to_string(), json!(pool)),
        (SINCE.to_string(), json!(since)),
    ]);
    for key in [NEEDS, ASKED_OF] {
        if let Some(value) = text(need, key) {
            record.insert(key.into(), json!(value));
        }
    }
    Some(Value::Object(record))
}

/// PURE: the record on a step, when the step is READY and it names a
/// pool. The one predicate every reader asks (§9a): a step that is
/// claimed, finished or skipped is not held, whatever its metadata says.
pub fn held(status: StepStatus, metadata: &Value) -> Option<&Value> {
    metadata
        .get(KEY)
        .filter(|record| status == StepStatus::Ready && text(record, POOL).is_some())
}

/// PURE: [`held`], as one sentence, over a step as the API serves it.
pub fn reading(step: &Value) -> Option<String> {
    let status: StepStatus = serde_json::from_value(step.get("status")?.clone()).ok()?;
    let record = held(status, step.get("metadata")?)?;
    let part = |before: &str, key: &str| {
        text(record, key)
            .map(|value| format!("{before}{value}"))
            .unwrap_or_default()
    };
    Some(format!(
        "held for resources: {}{}{}{}",
        text(record, POOL)?,
        part(", needs ", NEEDS),
        part(", asked of ", ASKED_OF),
        part(", since ", SINCE),
    ))
}

/// PURE: `metadata` as a claim leaves it — no longer held.
pub fn without(metadata: &Value) -> Value {
    let mut metadata = metadata.clone();
    if let Some(object) = metadata.as_object_mut() {
        object.remove(KEY);
    }
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_resources::{Amount, Capacity, Demand, Level, Refusal};

    fn amount(value: &str) -> Amount {
        Amount::parse(value).unwrap()
    }

    /// A builder's 2.5 of w-1, asked at `build`: it holds none of its
    /// own, and engineering, which may borrow nothing, is full.
    fn refusal(reason: &str) -> Refusal {
        let level = |station: &str, holds: &str, drawn: &str, limit: Option<&str>| Level {
            station: station.into(),
            holds: amount(holds),
            reserved: Default::default(),
            drawn: amount(drawn),
            borrow_limit: limit.map(amount),
        };
        Refusal {
            pool: "host:w-1".into(),
            reason: reason.into(),
            observed: vec![Demand {
                pool: "host:w-1".into(),
                version: 1,
                amount: amount("2.5"),
                capacity: Capacity::Known(amount("32")),
                held: amount("10"),
                stock: false,
                share: None,
                levels: vec![
                    level("build", "0", "10", None),
                    level("engineering", "10", "10", Some("0")),
                    level("algedonic", "32", "0", None),
                ],
            }],
            kept: None,
        }
    }

    #[test]
    fn a_refused_claim_names_its_pool_its_amount_and_the_station_that_had_no_room() {
        assert_eq!(
            need(&refusal("capacity-exhausted")),
            Some(json!({"pool": "host:w-1", "needs": "2.5", "asked_of": "engineering"}))
        );
        assert_eq!(
            need(&refusal("capacity-unknown")),
            None,
            "a declaration to repair is not a wait: no release cures it"
        );
    }

    #[test]
    fn a_retry_refused_by_the_same_pool_records_the_same_value() {
        let need = json!({"pool": "host:w-1", "needs": "2.5", "asked_of": "engineering"});
        let first = record(&need, None, "2026-12-01T01:00:00Z").unwrap();
        assert_eq!(first["since"], "2026-12-01T01:00:00Z");
        assert_eq!(
            record(&need, Some(&first), "2026-12-01T01:01:04Z").unwrap(),
            first
        );
        let other = record(
            &json!({"pool": "robots:opus", "needs": "1"}),
            Some(&first),
            "2026-12-01T01:02:00Z",
        )
        .unwrap();
        assert_eq!(
            other,
            json!({"pool": "robots:opus", "needs": "1", "since": "2026-12-01T01:02:00Z"}),
            "another pool is another wait"
        );
    }

    #[test]
    fn a_record_is_bounded_and_names_a_pool_or_is_not_one() {
        assert_eq!(record(&json!({}), None, "now"), None);
        assert_eq!(record(&json!({"pool": " "}), None, "now"), None);
        assert_eq!(record(&json!({"pool": "p".repeat(201)}), None, "now"), None);
        assert_eq!(
            record(
                &json!({"pool": "p", "needs": "9".repeat(201), "position": 1, "run": "r"}),
                None,
                "now"
            ),
            Some(json!({"pool": "p", "since": "now"})),
            "no place, no run, no executor"
        );
    }

    #[test]
    fn only_a_ready_step_reads_as_held_and_it_holds_no_place_in_a_line() {
        let metadata = json!({KEY: {"pool": "host:w-1", "needs": "2.5",
            "asked_of": "engineering", "since": "2026-12-01T01:00:00Z"}});
        let step = |status: &str| json!({"status": status, "metadata": metadata});
        assert_eq!(
            reading(&step("ready")).as_deref(),
            Some(
                "held for resources: host:w-1, needs 2.5, asked of engineering, since \
                 2026-12-01T01:00:00Z"
            )
        );
        for status in ["pending", "active", "completed", "skipped"] {
            assert_eq!(reading(&step(status)), None, "{status}");
        }
        assert_eq!(reading(&json!({"status": "ready", "metadata": {}})), None);
        assert!(
            !crate::flow_resources::holds_its_place(&metadata),
            "a held step is hidden from no pull"
        );
        assert_eq!(without(&metadata), json!({}));
        assert_eq!(without(&Value::Null), Value::Null);
    }
}
