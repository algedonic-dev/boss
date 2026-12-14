//! A REVIEW SURVIVES THE GATE'S OWN CLEAN REBASE (backlog aedf1a8d).
//!
//! WHY. A review is bound to the exact head it read, so `boss gate
//! --rebase` threw it away: car acfe5331 was reviewed RELEASE at 71a42f4e
//! by agent-claude-b, gate-rebased onto a newer main to cf581ca2, and the
//! release door refused "run … reviewed 71a42f4e, and the car's head is
//! cf581ca2 — a review of another head is no review of this one", so it
//! waited for a second review of the same commits (2026-12-09 23:27Z).
//! Main moves with every train (about 18 a day), so almost every gate
//! rebases, and a review could not usefully start before the gate was
//! green: 40-70 minutes of gate time and a seat's turn, paid serially.
//!
//! THE FACT, AND WHO RECORDS IT. A reviewer judges the car's commits'
//! diffs. A conflict-free replay keeps every commit's `git patch-id`; a
//! replay that resolved a conflict, or added, dropped or reordered a
//! commit, changes the ordered list. The jobs API has no git, so the
//! list is computed where the replay happens — `boss gate --rebase`,
//! which holds both heads in its own clone — and recorded on the car
//! under [`REPLAYED`], beside the head it left and the head it made.
//! The release door then JUDGES that recorded fact: [`carried`] answers
//! only when the list the car recorded at the head the review read
//! equals, entry for entry and in order, the list it recorded at the
//! head the car stands on now.
//!
//! A cross-head release record is tentative until the conductor checks
//! it in its own clone. Before boarding on every pass, the conductor
//! verifies the ordered changes and compares the tree independently
//! produced by replaying the reviewed change against the candidate tree
//! (`mutating_verb::dock` in boss-cli, review aedf1a8d F1).
//!
//! Merges are excluded from the list (`--no-merges`), and a range that
//! carries a merge records nothing: a merge's conflict resolution has no
//! patch-id, so such a car is reviewed again as before.

use serde_json::{Value, json};

/// The car-metadata key the replay records live under: a list, oldest
/// first, of `{from, to, patch_ids_from, patch_ids_to, by, at}`.
pub const REPLAYED: &str = "replayed_heads";

/// The most replay records a car keeps (rule 21.1, bounded records): the
/// newest win. A car rebased more often than this re-reviews a head whose
/// record has aged out, which is the refusal it had before.
pub const REPLAYED_LIMIT: usize = 8;

/// The most commits a recorded list may name. A longer range records
/// nothing, and its car is reviewed again as before.
pub const PATCH_IDS_LIMIT: usize = 64;

/// What [`carried`] found: the head the review read, the head the car
/// stands on, and the one ordered patch-id list both carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carry {
    pub from: String,
    pub to: String,
    pub patch_ids: Vec<String>,
}

impl Carry {
    /// What the release record keeps of it, beside its `sha` (the head
    /// released) and `reviewed_sha` (the head read).
    pub fn record(&self) -> Value {
        json!({
            "from": self.from,
            "to": self.to,
            "patch_ids": self.patch_ids,
            "why": "backlog aedf1a8d: the car's commits carry the same ordered git patch-ids at \
                    both heads, as recorded by its replay",
        })
    }
}

fn is_sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A well-formed list: one to [`PATCH_IDS_LIMIT`] full lower-case shas.
fn well_formed(ids: &[String]) -> bool {
    !ids.is_empty() && ids.len() <= PATCH_IDS_LIMIT && ids.iter().all(|i| is_sha(i))
}

fn list(v: Option<&Value>) -> Option<Vec<String>> {
    let ids: Vec<String> = v?
        .as_array()?
        .iter()
        .map(|i| i.as_str().map(str::to_string))
        .collect::<Option<_>>()?;
    well_formed(&ids).then_some(ids)
}

fn records(car: &Value) -> &[Value] {
    car.pointer(&format!("/metadata/{REPLAYED}"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// PURE: the ordered patch-id list the car's replay records name at
/// `head`. `Ok(None)` when none names it; `Err` when two records name it
/// with different lists, which is no fact at all.
fn patch_ids_at(car: &Value, head: &str) -> Result<Option<Vec<String>>, ()> {
    let mut found: Option<Vec<String>> = None;
    for r in records(car) {
        for (side, ids) in [("from", "patch_ids_from"), ("to", "patch_ids_to")] {
            if r.get(side).and_then(Value::as_str) != Some(head) {
                continue;
            }
            let Some(ids) = list(r.get(ids)) else {
                return Err(());
            };
            match &found {
                Some(seen) if *seen != ids => return Err(()),
                _ => found = Some(ids),
            }
        }
    }
    Ok(found)
}

/// PURE: does a review that read `reviewed` carry to `head`? `Some` only
/// when the two heads differ, both are full shas, and the car's replay
/// records name one well-formed ordered patch-id list at each that is
/// the same list. Anything else — no record, a record at one head only,
/// a differing, missing, extra or reordered id, two records disagreeing
/// about one head — is `None`, and the door refuses as it always did.
pub fn carried(car: &Value, reviewed: &str, head: &str) -> Option<Carry> {
    let (reviewed, head) = (reviewed.trim(), head.trim());
    if reviewed == head || !is_sha(reviewed) || !is_sha(head) {
        return None;
    }
    let read = patch_ids_at(car, reviewed).ok()??;
    let now = patch_ids_at(car, head).ok()??;
    (read == now).then(|| Carry {
        from: reviewed.to_string(),
        to: head.to_string(),
        patch_ids: now,
    })
}

/// PURE: the car-metadata merge body that records one replay of `car`
/// from `from` to `to`, with the ordered patch-id list of the car's
/// commits at each, keeping the newest [`REPLAYED_LIMIT`] records. A
/// record of the same two heads is replaced, not repeated. `Err` names
/// what is not a fact worth recording; the caller records nothing then.
pub fn replay_patch(
    car: &Value,
    from: &str,
    to: &str,
    patch_ids_from: &[String],
    patch_ids_to: &[String],
    by: &str,
    at: &str,
) -> Result<Value, String> {
    if !is_sha(from) || !is_sha(to) || from == to {
        return Err(format!(
            "the replay's heads are not two full shas ({from:?} → {to:?})"
        ));
    }
    for (head, ids) in [(from, patch_ids_from), (to, patch_ids_to)] {
        if !well_formed(ids) {
            return Err(format!(
                "the patch-id list at {} is not 1 to {PATCH_IDS_LIMIT} full shas ({} entries)",
                &head[..12],
                ids.len()
            ));
        }
    }
    let mut kept: Vec<Value> = records(car)
        .iter()
        .filter(|r| {
            r.get("from").and_then(Value::as_str) != Some(from)
                || r.get("to").and_then(Value::as_str) != Some(to)
        })
        .cloned()
        .collect();
    kept.push(json!({
        "from": from,
        "to": to,
        "patch_ids_from": patch_ids_from,
        "patch_ids_to": patch_ids_to,
        "by": by,
        "at": at,
    }));
    let skip = kept.len().saturating_sub(REPLAYED_LIMIT);
    Ok(json!({ REPLAYED: kept.split_off(skip) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn pid(n: u8) -> String {
        format!("{n:040x}")
    }

    fn car_with(records: Value) -> Value {
        json!({"id": "car", "metadata": {"branch": "feat/x", REPLAYED: records}})
    }

    fn replayed(from: &str, to: &str, a: &[String], b: &[String]) -> Value {
        replay_patch(&json!({}), from, to, a, b, "boss gate --rebase", "t").unwrap()[REPLAYED]
            .clone()
    }

    #[test]
    fn a_clean_rebase_carries_the_review() {
        let ids = vec![pid(1), pid(2)];
        let car = car_with(replayed(A, B, &ids, &ids));
        let carry = carried(&car, A, B).expect("one list at both heads");
        assert_eq!((carry.from.as_str(), carry.to.as_str()), (A, B));
        assert_eq!(carry.patch_ids, ids);
        assert_eq!(carry.record()["from"], json!(A));
        assert_eq!(carry.record()["to"], json!(B));
    }

    #[test]
    fn two_clean_rebases_carry_it_twice() {
        let ids = vec![pid(1)];
        let first = car_with(replayed(A, B, &ids, &ids));
        let both = replay_patch(&first, B, C, &ids, &ids, "boss gate --rebase", "t").unwrap();
        let car = car_with(both[REPLAYED].clone());
        assert!(carried(&car, A, C).is_some(), "A and C hold one list");
    }

    #[test]
    fn any_change_in_the_list_refuses() {
        let read = vec![pid(1), pid(2)];
        for (case, now) in [
            ("a conflict-resolved replay", vec![pid(1), pid(9)]),
            ("an added commit", vec![pid(1), pid(2), pid(3)]),
            ("a dropped commit", vec![pid(1)]),
            ("a reordered pair", vec![pid(2), pid(1)]),
        ] {
            let car = car_with(replayed(A, B, &read, &now));
            assert_eq!(carried(&car, A, B), None, "{case}");
        }
    }

    #[test]
    fn no_record_one_head_or_a_disagreement_refuses() {
        let ids = vec![pid(1)];
        assert_eq!(carried(&json!({"metadata": {}}), A, B), None, "no record");
        let car = car_with(replayed(A, C, &ids, &ids));
        assert_eq!(carried(&car, A, B), None, "no record names B");
        let mut torn = replayed(A, B, &ids, &ids);
        torn.as_array_mut().unwrap().push(json!({
            "from": B, "to": C, "patch_ids_from": [pid(7)], "patch_ids_to": [pid(7)]}));
        assert_eq!(carried(&car_with(torn), A, B), None, "two lists at B");
        assert_eq!(carried(&car_with(replayed(A, B, &ids, &ids)), A, A), None);
        assert_eq!(carried(&car_with(replayed(A, B, &ids, &ids)), "a", B), None);
    }

    #[test]
    fn the_writer_refuses_what_is_no_fact_and_keeps_the_newest() {
        let ids = vec![pid(1)];
        assert!(replay_patch(&json!({}), A, A, &ids, &ids, "b", "t").is_err());
        assert!(replay_patch(&json!({}), A, B, &[], &ids, "b", "t").is_err());
        let long: Vec<String> = (0..=PATCH_IDS_LIMIT as u8).map(pid).collect();
        assert!(replay_patch(&json!({}), A, B, &long, &long, "b", "t").is_err());
        let mut car = json!({"metadata": {}});
        for n in 0..(REPLAYED_LIMIT + 3) {
            let to = format!("{:040x}", n + 1000);
            let patch = replay_patch(&car, A, &to, &ids, &ids, "b", "t").unwrap();
            car["metadata"][REPLAYED] = patch[REPLAYED].clone();
        }
        let kept = car["metadata"][REPLAYED].as_array().unwrap();
        assert_eq!(kept.len(), REPLAYED_LIMIT);
        assert_eq!(
            kept.last().unwrap()["to"],
            json!(format!("{:040x}", REPLAYED_LIMIT + 1002))
        );
        // The same two heads again replace their record.
        let again = replay_patch(
            &car_with(replayed(A, B, &ids, &ids)),
            A,
            B,
            &ids,
            &ids,
            "b",
            "t",
        )
        .unwrap();
        assert_eq!(again[REPLAYED].as_array().unwrap().len(), 1);
    }
}
