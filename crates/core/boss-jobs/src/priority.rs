//! A PACKET'S PRIORITY MOVES THROUGH ITS OWN DOOR (backlog eb26059d).
//!
//! MEASURED 2026-10-18: the conductor raised 99b7ae76 from standard to
//! urgent, and no verb and no narrow route set the field. The only path
//! was the job PUT, which REPLACES the row: GET the whole job, edit one
//! field, PUT the whole body back, then diff the read-back by hand. A
//! metadata write landing between that GET and that PUT was erased, and
//! the record held no reason for the move — only an actor on a
//! `jobs.job.updated` event whose payload differed in one field.
//!
//! So `PUT /api/jobs/{id}/priority` (`boss job priority`) takes ONE field
//! and a reason. The adapter sets the column and appends a record to the
//! packet's reserved `priority_changes` list in one write, under the
//! row's lock, against the row as it stands at write time — so `from` is
//! the stored value the move replaced, never a copy a caller read
//! earlier — and records the `jobs.job.updated` state event built from
//! the post-write row. A finished packet is refused (its priority orders
//! nothing any more, and a closed record does not move); asking for the
//! priority a packet already has writes nothing and says so, unless its
//! band lapses, where it is a reaffirmation ([`reaffirms`]).
//!
//! The list is append-only and has this one writer: the metadata merge
//! door refuses the key, and the job PUT carries the stored list
//! forward over whatever its body holds, as it does `repins`.

use boss_core::job::Priority;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The packet's reserved, append-only record of every priority move.
pub const PRIORITY_CHANGES_KEY: &str = "priority_changes";

/// What the metadata merge door answers a patch naming the list.
pub const PATCH_REFUSAL: &str = "`priority_changes` is a reserved, append-only list: it is \
     written only by the priority door, PUT /api/jobs/{id}/priority (`boss job priority`), in \
     the same write that moves the packet's priority. A metadata patch could rewrite or erase \
     the record of a move";

/// The body `PUT /api/jobs/{id}/priority` takes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorityAsk {
    pub priority: Priority,
    pub why: String,
    #[serde(default, deserialize_with = "expectation_when_present")]
    pub expected: Option<PriorityExpectation>,
}

/// An observation a priority move must still agree with under its row lock
/// (595e32f6). Include `priority_changes` to protect restoration against a
/// newer move back to the same priority, and the recovery keys judged by
/// the caller. Metadata uses the existing merge-door semantics: null
/// matches absent or null, and omitted keys are not guarded.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorityExpectation {
    pub priority: Priority,
    pub metadata: Map<String, Value>,
}

impl PriorityExpectation {
    pub fn matches(&self, job: &boss_core::job::Job) -> bool {
        self.priority == job.priority
            && job.metadata.is_object()
            && crate::step_metadata_write::metadata_still_reads(&job.metadata, &self.metadata)
    }
}

// Missing is the legacy command. A present but unread guard must not
// silently become an unconditional priority move.
fn expectation_when_present<'de, D>(
    deserializer: D,
) -> Result<Option<PriorityExpectation>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    PriorityExpectation::deserialize(deserializer).map(Some)
}

/// What a priority write did: the row as it now stands, the priority it
/// held before, and whether anything was written (`false` when the
/// packet already had the priority asked for and its band does not lapse;
/// a reaffirmation is written, with `from` the priority it keeps).
/// `parent` is the bundle parent the same write raised with it, when it
/// raised one.
#[derive(Debug, Clone)]
pub struct PriorityMove {
    pub job: boss_core::job::Job,
    pub from: Priority,
    pub changed: bool,
    pub parent: Option<ParentRaise>,
}

/// A bundle parent raised in its member's priority write (backlog
/// 227e8b8a): the parent's row as it now stands and the priority it held.
#[derive(Debug, Clone)]
pub struct ParentRaise {
    pub job: boss_core::job::Job,
    pub from: Priority,
}

// A RAISED MEMBER RAISES ITS WAITING PARENT (backlog 227e8b8a).
//
// MEASURED 2026-12-06 by review 36572ee6 of car 51bd8574: an approved
// bundle parent ranks as its most pressing member, but this door moved
// ONE row. A member raised after approval left its parent — the packet
// the member waits on, and the one the queue serves — at the old rank,
// and nothing re-judged it. So the member's write raises the parent it
// waits on, under both rows' locks, never lowering it, with a record of
// its own on the parent's list. The parent's write is authorised as a
// write to the PARENT: the caller names the parent it was cleared to
// raise (`Update` matched against the parent's row at the door), and an
// adapter refuses the whole move when the parent must rise and was not
// named. The member's own authority never covers a second packet.

/// Is setting a packet to the priority it already has worth a record?
/// In a band whose priorities lapse it is: the entry, with `from` equal
/// to `to`, says who holds the packet still belongs there, and its lapse
/// is counted from it (design fe4a08fc D5). Elsewhere no clock runs and
/// the write is none.
pub fn reaffirms(p: Priority) -> Result<bool, String> {
    boss_core::priority::band_of(p)
        .map(|band| band.expires_after_hours.is_some())
        .map_err(|error| format!("priority {p}: {error}"))
}

// A BAND MAY BE FULL (design fe4a08fc D2 and D3, backlog 0e13e3b4).
//
// Critical means the factory is stopped or degraded now, and 41 items said
// so at once on 2026-12-02: whoever filed set it and nothing bounded how
// many did. So a band row may carry `max_open`, the open backlog items it
// holds, and each door that can put one more there asks [`enters`] first:
// the filing, the priority door and the whole-job PUT, which writes the
// column too. The doors count and answer in `http::priority_limit`.

/// The kind a band's limit counts: the one urgent-first ranks.
const LIMITED_KIND: &str = "backlog-item";

/// A band with a limit, and the numbers it runs over.
#[derive(Debug, Clone, Copy)]
pub struct Limited {
    pub band: &'static boss_core::priority::Band,
    pub range: (u16, u16),
    pub max_open: u16,
}

/// By how much a band was over when a machine's packet was let into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct OverBound {
    pub count: u64,
    pub max_open: u16,
}

/// The limited band `job` counts in, as it stands: an open backlog item
/// whose priority falls in one.
pub fn counted_in(job: &boss_core::job::Job) -> Result<Option<Limited>, String> {
    if job.kind != LIMITED_KIND || job.status != boss_core::job::JobStatus::Open {
        return Ok(None);
    }
    let bands = boss_core::priority::bands().map_err(|e| e.to_string())?;
    let band = bands
        .band_of(job.priority.number())
        .map_err(|e| e.to_string())?;
    Ok(band.max_open.map(|max_open| Limited {
        band,
        range: (band.floor, bands.ceiling(band)),
        max_open,
    }))
}

/// The limited band a write brings `after` into, `None` when `before`
/// already counted there: a reaffirmation or a move inside the band adds
/// nothing. `before` is absent for a filing.
pub fn enters(
    before: Option<&boss_core::job::Job>,
    after: &boss_core::job::Job,
) -> Result<Option<Limited>, String> {
    let was = before.map(counted_in).transpose()?.flatten();
    Ok(counted_in(after)?.filter(|now| was.is_none_or(|was| was.band.name != now.band.name)))
}

/// `entry` carrying the excess it was let in with, when there was one.
fn record_over(mut entry: Value, over: Option<&OverBound>) -> Value {
    if let Some(over) = over {
        entry["over_bound"] = json!(over);
    }
    entry
}

/// The list a packet filed into a full band is born with: one entry from
/// its priority to itself, carrying the excess. Refused, as [`appended`]
/// refuses, over a value that is not the door's list.
pub fn filed_over(
    metadata: &Value,
    p: Priority,
    by: &str,
    at: chrono::DateTime<chrono::Utc>,
    over: &OverBound,
) -> Result<Map<String, Value>, String> {
    let why = "filed by a machine into a full band: an alarm is never refused";
    appended(metadata, record_over(record(p, p, by, why, at), Some(over)))
}

/// Is the packet's whole list the entry it was filed with
/// ([`filed_over`])? Then nobody has moved or reaffirmed its priority
/// since, and a reader asking whether anyone acted on it must not read the
/// list as an act.
pub fn only_filed_over(metadata: &Value) -> bool {
    match metadata[PRIORITY_CHANGES_KEY].as_array().map(Vec::as_slice) {
        Some([entry]) => {
            entry["over_bound"].is_object()
                && entry["from"] == entry["to"]
                && entry["by"] == metadata[crate::opened_by::OPENED_BY_KEY]
                && entry["by"].is_string()
        }
        _ => false,
    }
}

/// When a packet's priority was last set or reaffirmed: the newest entry
/// of its list, or `opened` when it has none. `None` when that entry
/// carries no readable instant.
pub fn last_set(
    metadata: &Value,
    opened: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    match metadata[PRIORITY_CHANGES_KEY]
        .as_array()
        .and_then(|list| list.last())
    {
        Some(entry) => entry["at"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&chrono::Utc)),
        None => opened,
    }
}

/// Is `a` more pressing than `b`? Compare the priority number in the
/// same direction as the station's discipline (design 67f17da0 D1).
pub fn more_pressing(a: Priority, b: Priority) -> bool {
    a.number() > b.number()
}

/// Must a move of `member` to `to` raise `parent`? Judged on both rows
/// as they stand under the write's locks: only a RAISE of the member
/// (a lower or a no-op moves nothing else); only the parent the member
/// waits on as a bundle member ([`crate::item_bundle::waiting_parent`]),
/// whose own `bundle` record lists it; only an open parent; and only
/// when the parent is less pressing than `to`, so a parent is never
/// lowered.
pub fn parent_must_rise(
    member: &boss_core::job::Job,
    to: Priority,
    parent: &boss_core::job::Job,
) -> bool {
    more_pressing(to, member.priority)
        && parent.id != member.id
        && crate::item_bundle::waiting_parent(&member.metadata) == Some(parent.id)
        && parent.status == boss_core::job::JobStatus::Open
        && crate::item_bundle::lists_member(&parent.metadata, &member.id)
        && more_pressing(to, parent.priority)
}

/// The why a raised parent's record carries: which member moved it and
/// to what. Bounded — no caller prose rides here; the member's own
/// record holds the caller's why.
pub fn parent_why(member: &boss_core::job::JobId, to: Priority) -> String {
    format!(
        "raised with its bundle member {member}, moved to {}: an approved bundle ranks as its \
         most pressing member (backlog 227e8b8a)",
        word(to)
    )
}

/// The metadata patch one move writes on `current`: its record appended
/// to the reserved list, checked against the row's immutable keys. One
/// definition for both adapters and both rows a move may write.
pub fn move_patch(
    current: &boss_core::job::Job,
    to: Priority,
    by: &str,
    why: &str,
    at: chrono::DateTime<chrono::Utc>,
    over: Option<&OverBound>,
) -> Result<Map<String, Value>, String> {
    let entry = record_over(record(current.priority, to, by, why, at), over);
    let patch = appended(&current.metadata, entry)?;
    crate::metadata_immutability::patch(&current.metadata, &patch)?;
    Ok(patch)
}

/// The word the legacy `jobs.priority` column stores beside the number:
/// `p`'s own word when it is one of the four, else the legacy word with
/// the highest number at or below `p` (`scheduled` below 100). The Pg
/// adapter writes `jobs.priority_number` itself, and that is the column
/// every job read selects (car 2b-2b-2c); the word stays only because its
/// column is NOT NULL behind a CHECK of the four, until the car that
/// drops it (design 67f17da0 D6).
///
/// WHY THE WORD AT OR BELOW. No job read selects the word since 0dab1d3d
/// — every image a deploy can roll back to selects the number — so the
/// word is never a priority a guard or a queue acts on, and the last
/// reader of the column, a saved view, reads the number too (backlog
/// 9ca42fe5). At or below means a stray reader can only under-read a packet (a High 500 as `standard`, a Critical
/// 750 as `standard`), never escalate one; and the word is a function of
/// the number, so a write that keeps the number keeps the word, and the
/// migration's trigger (which renumbers only a word that changed while
/// its number did not) never fires on this image's writes.
///
/// HISTORY (backlog 9ca42fe5, the writers car, 2026-12-11). This
/// returned a refusal for any number between the words, which every door
/// answered 422 (review 958f7987 F1), held after the number was stored
/// because readers still ordered by the four-step rank (review 9af22dac
/// F2). Those readers order by the number since cars b1a0a277, fbf58ac3
/// and 1616f91b (note_rank_readers_left), so the doors admit it.
pub fn stored_word(p: Priority) -> &'static str {
    // The four legacy consts, most pressing first; the first at or below
    // `p` is its word.
    [
        Priority::Emergency,
        Priority::Urgent,
        Priority::Standard,
        Priority::Scheduled,
    ]
    .into_iter()
    .find(|w| w.number() <= p.number())
    .and_then(boss_core::priority::word)
    .unwrap_or("scheduled")
}

/// A priority spelt for prose: a legacy const as its stored word
/// (`urgent`), any other value as its number (`650`). It took the
/// serialised value's string, which a number between the consts does
/// not have, so it would have answered "" (car 2b-2b-2b).
pub fn word(p: Priority) -> String {
    p.to_string()
}

/// One move, as the list records it: from, to, who, why, when. `by` is
/// the actor the write's event records, so a reader of the list and a
/// reader of the log agree on who moved it.
pub fn record(
    from: Priority,
    to: Priority,
    by: &str,
    why: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Value {
    // The values as the wire serialises them: the number (design
    // 67f17da0 D5). A record made before 2026-12-13 holds the word, and
    // its readers read either.
    json!({
        "from": from,
        "to": to,
        "by": by,
        "why": why,
        "at": at.to_rfc3339(),
    })
}

/// The metadata patch that appends `entry` to the stored list. A stored
/// value that is not a list is not a record this door wrote, and it is
/// refused rather than overwritten.
pub fn appended(stored_metadata: &Value, entry: Value) -> Result<Map<String, Value>, String> {
    let mut list = match stored_metadata.get(PRIORITY_CHANGES_KEY) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list.clone(),
        Some(other) => {
            return Err(format!(
                "metadata.{PRIORITY_CHANGES_KEY} holds {other}, not a list — it was not written \
                 by the priority door, and a move is not recorded over it"
            ));
        }
    };
    list.push(entry);
    let mut patch = Map::new();
    patch.insert(PRIORITY_CHANGES_KEY.into(), Value::Array(list));
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-10-18T15:40:00Z")
            .unwrap()
            .into()
    }

    #[test]
    fn a_move_records_from_to_who_why_and_when() {
        let r = record(
            Priority::Standard,
            Priority::Urgent,
            "agent-claude",
            "the SoR is dark",
            at(),
        );
        assert_eq!(
            r,
            json!({"from": 200, "to": 800, "by": "agent-claude",
                   "why": "the SoR is dark", "at": "2026-10-18T15:40:00+00:00"})
        );
    }

    /// Car 2b-2b-2b (design 67f17da0 D1): a priority between the four
    /// legacy consts is recorded as its NUMBER — the value the wire
    /// serialises — and spelt as it in prose. `word` used to take the
    /// serialised value's string, so such a priority would have recorded
    /// and printed as "" without an error.
    #[test]
    fn a_number_between_the_consts_is_recorded_and_spelt_as_its_number() {
        let high = Priority::try_from(650).expect("in range");
        let r = record(Priority::Standard, high, "agent-claude-b", "w", at());
        assert_eq!((&r["from"], &r["to"]), (&json!(200), &json!(650)));
        assert_eq!(word(high), "650");
        let member = boss_core::job::JobId::new();
        assert!(parent_why(&member, high).contains("moved to 650:"));
    }

    #[test]
    fn the_list_grows_by_one_and_keeps_what_it_held() {
        let first = appended(&json!({"other": 1}), json!({"n": 1})).unwrap();
        assert_eq!(first[PRIORITY_CHANGES_KEY], json!([{"n": 1}]));
        let stored = json!({PRIORITY_CHANGES_KEY: [{"n": 1}]});
        let second = appended(&stored, json!({"n": 2})).unwrap();
        assert_eq!(second[PRIORITY_CHANGES_KEY], json!([{"n": 1}, {"n": 2}]));
        assert_eq!(second.len(), 1, "the patch names only the list");
    }

    #[test]
    fn a_list_the_door_did_not_write_is_refused_not_overwritten() {
        let err = appended(&json!({PRIORITY_CHANGES_KEY: "hand-typed"}), json!({})).unwrap_err();
        assert!(err.contains("not a list"), "{err}");
    }

    #[test]
    fn the_ask_reads_the_wire_spelling_and_refuses_an_unknown_word() {
        let ask: PriorityAsk =
            serde_json::from_value(json!({"priority": "emergency", "why": "w"})).unwrap();
        assert_eq!(ask.priority, Priority::Emergency);
        assert!(
            serde_json::from_value::<PriorityAsk>(json!({"priority": "loud", "why": "w"})).is_err()
        );
        // A band's name reads as its default (design 67f17da0 D4).
        let ask: PriorityAsk =
            serde_json::from_value(json!({"priority": "high", "why": "w"})).unwrap();
        assert_eq!(ask.priority.number(), 500);
        assert!(serde_json::from_value::<PriorityAsk>(json!({"priority": "urgent"})).is_err());
        assert_eq!(word(Priority::Urgent), "urgent");
    }

    #[test]
    fn a_present_priority_guard_is_typed_and_never_falls_back_to_unconditional() {
        let body = |expected| json!({"priority":"scheduled","why":"hold","expected":expected});
        for expected in [
            Value::Null,
            json!({}),
            json!({"priority":"standard"}),
            json!({"priority":"standard","metadata":null}),
            json!({"priority":"standard","metadata":{},"typo":true}),
        ] {
            assert!(serde_json::from_value::<PriorityAsk>(body(expected)).is_err());
        }
        let ask: PriorityAsk =
            serde_json::from_value(body(json!({"priority":"standard","metadata":{}}))).unwrap();
        assert!(ask.expected.is_some());
        let legacy: PriorityAsk =
            serde_json::from_value(json!({"priority":"scheduled","why":"hold"})).unwrap();
        assert!(legacy.expected.is_none());
    }

    #[test]
    fn a_parent_rises_only_with_a_raised_member_it_lists_and_never_lowers() {
        use boss_core::job::{Job, JobStatus, Subject};
        let packet = |priority| {
            let mut job = Job::new(
                "backlog-item",
                Subject::new("custom", "fixture"),
                "bundle",
                "agent-test",
                priority,
                at().date_naive(),
            );
            job.status = JobStatus::Open;
            job
        };
        let mut parent = packet(Priority::Standard);
        let mut member = packet(Priority::Standard);
        parent.metadata = json!({"bundle": {"members": [member.id.to_string()]}});
        member.metadata = json!({"bundled_into": parent.id.to_string(),
                                 "waiting_on": parent.id.to_string()});
        assert!(parent_must_rise(&member, Priority::Urgent, &parent));
        let high = Priority::try_from(650).unwrap();
        assert!(parent_must_rise(&member, high, &parent));
        assert!(
            !parent_must_rise(&member, Priority::Scheduled, &parent),
            "a lower"
        );
        assert!(
            !parent_must_rise(&member, Priority::Standard, &parent),
            "a no-op"
        );
        let mut ahead = parent.clone();
        ahead.priority = Priority::Emergency;
        assert!(
            !parent_must_rise(&member, Priority::Urgent, &ahead),
            "never lowered"
        );
        let mut closed = parent.clone();
        closed.status = JobStatus::Closed;
        assert!(!parent_must_rise(&member, Priority::Urgent, &closed));
        let mut unlisted = parent.clone();
        unlisted.metadata = json!({"bundle": {"members": []}});
        assert!(!parent_must_rise(&member, Priority::Urgent, &unlisted));
        // A packet stamped as its own parent is not a second row.
        let mut own = packet(Priority::Standard);
        own.metadata = json!({"bundle": {"members": [own.id.to_string()]},
                              "bundled_into": own.id.to_string(),
                              "waiting_on": own.id.to_string()});
        assert!(!parent_must_rise(&own, Priority::Urgent, &own));
        assert!(parent_why(&member.id, Priority::Urgent).contains(&member.id.to_string()));
    }

    #[test]
    fn a_guard_does_not_interpret_non_object_stored_metadata_as_missing_keys() {
        use boss_core::job::{Job, Subject};
        let guard: PriorityExpectation = serde_json::from_value(json!({
            "priority":"standard", "metadata":{"held_days":null}
        }))
        .unwrap();
        let mut job = Job::new(
            "user-feedback",
            Subject::new("custom", "fixture"),
            "priority",
            "agent-test",
            Priority::Standard,
            at().date_naive(),
        );
        for metadata in [Value::Null, json!([]), json!("unread"), json!(7)] {
            job.metadata = metadata;
            assert!(
                !guard.matches(&job),
                "unread metadata grants no guarded write: {}",
                job.metadata
            );
        }
        for metadata in [json!({}), json!({"held_days":null})] {
            job.metadata = metadata;
            assert!(
                guard.matches(&job),
                "the merge door's null/absent semantics remain valid"
            );
        }
    }

    /// The migration that stores `jobs.priority_number` spells each
    /// legacy word's number as a literal, because the `priority_bands`
    /// table it could have read is filled after migrations run. A fact
    /// that lives twice gets an equality test (CLAUDE.md §9a): each
    /// `WHEN '<word>' THEN <n>` is the number the tree's registry
    /// migrates that word to (design 67f17da0 D6), and every word the
    /// registry migrates has its line.
    #[test]
    fn the_migration_backfills_each_word_with_its_registry_number() {
        let migration = include_str!(
            "../../../../infra/postgres/schema/20261209061435-a-packets-priority-is-stored-as-its-number.sql"
        );
        let bands = boss_core::priority::bands().expect("the tree registry");
        let migrated: Vec<(&str, u16)> = bands
            .all()
            .iter()
            .flat_map(|b| b.migrates_from.iter().map(|(w, &n)| (w.as_str(), n)))
            .collect();
        assert_eq!(migrated.len(), 4, "{migrated:?}");
        for (word, number) in migrated {
            let line = format!("WHEN '{word}' THEN {number}");
            assert!(
                migration.lines().any(|l| l.trim() == line),
                "the migration numbers `{word}` as {number}: no line `{line}`"
            );
        }
        let whens = migration
            .lines()
            .filter(|l| l.trim_start().starts_with("WHEN '"))
            .count();
        assert_eq!(whens, 4, "one WHEN per legacy word, and no other");
    }
}
