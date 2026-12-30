//! A block: one packet waits on another packet, or on ONE STEP of it
//! (backlog e6416efa, David 2026-11-25).
//!
//! WHY. The `('*', 'waiting_on')` job edge (migration 110) already made
//! a packet wait: urgent-first passes over it, `?waiting_on=` lists it,
//! and the dispatcher clears it when the blocker closes. But nothing
//! wrote it except a hand `boss job patch`, it could only wait for a
//! whole packet to CLOSE, and it carried no why, who or when. On
//! 2026-11-25 urgent 5c58d393 was barred in a coordinator's ORDER until
//! 35f828cf's pull-seat activation landed; urgent-first refused every
//! other step to Codex for about 90 minutes, and the block was only
//! cleared by hand-patching `waiting_on` with the reason in a free key.
//! A sequencing wait is recorded as a block on the item itself, never
//! only in an order (design 3f6b579f, rule 3).
//!
//! THE SHAPE. The edge stays `waiting_on` — a job id, ref-checked by the
//! edge guard and read by every existing reader — and four FIXED
//! companion keys say the rest: the blocker's step slug (empty for a
//! whole-packet wait), why, by whom and when. One definition here, read
//! by both writers (`boss block` / `boss unblock` and the dispatcher's
//! `jobs.clear_waiting` wake), so the key names cannot drift between
//! them (CLAUDE.md §9a).
//!
//! A CLEARED block is not deleted from the record: `waiting_on` goes to
//! `""` (the edge guard resolves it trivially and every board reads it
//! as no wait — the convention `jobs.clear_waiting` set), the companion
//! keys are removed, and `waiting_on_cleared` holds what the block was
//! and why it ended, so the packet itself says why it is ready again.
//!
//! EVERY WRITE IS GUARDED (review 9a79128e of car b377a625): both
//! writers send their merge through [`guarded`], which lands it only on
//! the block they judged, so neither can replace or wipe a block another
//! writer recorded after their read.

use std::collections::BTreeMap;

use boss_core::job::{Job, JobStatus};
use serde_json::{Value, json};

use crate::conditional_metadata::{Command, Expected};

/// The job edge: the blocker's id (full, or an 8+ character prefix a
/// hand-writer used).
pub const WAITING_ON: &str = "waiting_on";
/// The blocker's step slug; absent or empty waits for the whole packet
/// to close.
pub const WAITING_ON_STEP: &str = "waiting_on_step";
/// Why the packet waits — the reason an order used to carry.
pub const WAITING_ON_WHY: &str = "waiting_on_why";
/// The actor who recorded the block.
pub const WAITING_ON_BY: &str = "waiting_on_by";
/// When the block was recorded (RFC 3339).
pub const WAITING_ON_AT: &str = "waiting_on_at";
/// The last block that ended: `{job, step, blocked_why, why, by, at}`.
pub const WAITING_ON_CLEARED: &str = "waiting_on_cleared";
/// The recorded deferral decision (design d77b448d).
pub const WAITING_UNTIL: &str = "waiting_until";
/// The last deferral that ended: `{was, why, said_in, by, at}`.
pub const WAITING_UNTIL_CLEARED: &str = "waiting_until_cleared";

/// The longest why a block records. A why is a sentence or a short
/// paragraph; anything longer belongs on the item's own description,
/// and a bound keeps the packet's metadata from growing with prose
/// (builder rule 21.1).
pub const WHY_MAX_CHARS: usize = 2000;

fn non_empty<'a>(metadata: &'a Value, key: &str) -> Option<&'a str> {
    metadata
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The packet this one waits on, when it waits.
pub fn waits_on(metadata: &Value) -> Option<&str> {
    non_empty(metadata, WAITING_ON)
}

/// The blocker's step this one waits on, when the wait is step-level.
/// `None` for a whole-packet wait, and for no wait at all.
pub fn waits_on_step(metadata: &Value) -> Option<&str> {
    waits_on(metadata)?;
    non_empty(metadata, WAITING_ON_STEP)
}

/// The block in the words every surface prints: `<job8>:<step>` or
/// `<job8>`. `None` when the packet does not wait.
pub fn describe(metadata: &Value) -> Option<String> {
    let job = waits_on(metadata)?;
    let job8: String = job.chars().take(8).collect();
    Some(match waits_on_step(metadata) {
        Some(step) => format!("{job8}:{step}"),
        None => job8,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Withheld {
    Open,
    Waits(String),
    Deferred(String),
}

/// Judge backlog deferrals and sequencing waits together for pulls.
/// Readers of a sequencing edge alone still use `describe` or `waits_on`.
pub fn withheld(job: &Job) -> Withheld {
    if let Some(line) = deferral(job) {
        Withheld::Deferred(line)
    } else {
        describe(&job.metadata).map_or(Withheld::Open, Withheld::Waits)
    }
}

fn deferral(job: &Job) -> Option<String> {
    if job.kind != "backlog-item" || job.status != JobStatus::Open {
        return None;
    }
    let ends = format!("`boss unblock {} --until --why '<reason>'` ends it", job.id);
    Some(
        match standing(job.metadata.get(WAITING_UNTIL)?, hurries(job))? {
            Standing::NotADeferral => "the waiting_until record is not an ordinary deferral".into(),
            Standing::Unreadable => format!("the waiting_until deferral is unreadable; {ends}"),
            Standing::Until(Deferral {
                until,
                why,
                decided_by,
            }) => format!("{decided_by} deferred this item until {until}: {why}; {ends}"),
        },
    )
}

/// Who deferred the item and why, or what makes its record unreadable.
pub(crate) fn deferral_wait(job: &Job) -> Option<Result<(String, String), String>> {
    let line = deferral(job)?;
    let record = &job.metadata[WAITING_UNTIL];
    Some(match standing(record, hurries(job))? {
        Standing::Until(d) => Ok((d.decided_by.to_string(), d.why.to_string())),
        Standing::NotADeferral | Standing::Unreadable => Err(line),
    })
}

/// What a `waiting_until` record says of the item it stands on.
enum Standing<'a> {
    NotADeferral,
    Unreadable,
    Until(Deferral<'a>),
}

/// The one reading of a deferral record; `None` when it holds nothing
/// back. Only an ordinary deferral qualifies for Q2's urgency exception:
/// a reserved record a reader cannot establish must never make work ready.
fn standing(record: &Value, hurried: bool) -> Option<Standing<'_>> {
    if is_stop(record) {
        return Some(Standing::NotADeferral);
    }
    match read_deferral(record) {
        None => Some(Standing::Unreadable),
        Some(_) if hurried => None,
        Some(deferral) => Some(Standing::Until(deferral)),
    }
}

/// The longest piece of a deferral's condition a queue row prints: the
/// condition is prose and may run to [`WHY_MAX_CHARS`].
const UNTIL_SHOWN: usize = 80;

/// The deferral of an OPEN packet in the few words a queue row prints,
/// from the fields a listed row carries (backlog f1e06d91). `None` when
/// nothing defers it; a listed row spells an absent key `null`.
pub fn deferred(kind: &str, hurried: bool, metadata: &Value) -> Option<String> {
    let record = metadata.get(WAITING_UNTIL).filter(|r| !r.is_null())?;
    if kind != "backlog-item" {
        return None;
    }
    Some(match standing(record, hurried)? {
        Standing::NotADeferral => "held by its waiting_until record".into(),
        Standing::Unreadable => "deferred, and its record is unreadable".into(),
        Standing::Until(Deferral { until, .. }) => {
            let shown: String = until.chars().take(UNTIL_SHOWN).collect();
            let cut = if shown.len() < until.len() { "…" } else { "" };
            format!("deferred until {shown}{cut}")
        }
    })
}

/// A record that asks for more than a deferral does. Nothing here ends it.
fn is_stop(record: &Value) -> bool {
    record
        .get("stop")
        .is_some_and(|stop| stop != &Value::Bool(false))
}

/// The three fields of a deferral its readers print.
struct Deferral<'a> {
    until: &'a str,
    why: &'a str,
    decided_by: &'a str,
}

/// A deferral record as the door writes one, or `None` for anything else.
fn read_deferral(record: &Value) -> Option<Deferral<'_>> {
    let short = |key| non_empty(record, key).filter(|text| text.chars().count() <= WHY_MAX_CHARS);
    let until = short("until")?;
    let why = short("why")?;
    let decided_by = non_empty(record, "decided_by")?;
    let by = non_empty(record, "by")?;
    chrono::DateTime::parse_from_rfc3339(non_empty(record, "at")?).ok()?;
    if decided_by != by {
        non_empty(record, "said_in")?;
    }
    Some(Deferral {
        until,
        why,
        decided_by,
    })
}

/// Urgent or emergency work, which no deferral holds back (d77b448d Q2).
pub fn hurries(job: &Job) -> bool {
    hurried(job.priority)
}

/// [`hurries`], for a reader that holds a listed row and no packet.
pub fn hurried(priority: boss_core::job::Priority) -> bool {
    boss_core::priority::is_urgent(priority) || boss_core::priority::is_emergency(priority)
}

/// The direct claim door adds only the deferral refusal. Its sequencing,
/// recovery and authorization rules keep their existing judgments.
pub(crate) fn admit_claim(job: &Job) -> Result<(), crate::port::JobsError> {
    match deferral(job) {
        Some(line) => Err(crate::port::JobsError::Deferral(line)),
        None => Ok(()),
    }
}

/// Ordinary writes have no authority to install, replace or remove a
/// recorded decision. The conditional door asks [`judge_deferral_write`].
pub(crate) fn preserve_deferral(before: &Value, after: &Value) -> Result<(), String> {
    if before.get(WAITING_UNTIL) != after.get(WAITING_UNTIL) {
        return Err(format!(
            "{WAITING_UNTIL} is reserved for recorded deferrals"
        ));
    }
    Ok(())
}

/// THE ONE WAY a deferral is written or ended (design d77b448d D2): the
/// conditional door, asked under the row's lock with `after` the metadata
/// `command` would leave. It admits a whole new record on an open backlog
/// item that is not urgent, and an end that keeps the record it ended. A
/// record is never replaced: the first decision is ended on the record.
/// Whose decision may be ended by whom is the verb's rule (Q1); that the
/// record names its real signer is [`signed_by`].
pub(crate) fn judge_deferral_write(
    job: &Job,
    after: &Value,
    command: &Command,
) -> Result<(), String> {
    let (before, next) = (job.metadata.get(WAITING_UNTIL), after.get(WAITING_UNTIL));
    if before == next {
        return Ok(());
    }
    if !command.expected.contains_key(WAITING_UNTIL) {
        return Err(format!(
            "a write of {WAITING_UNTIL} expects the record it read"
        ));
    }
    match (before, next) {
        (None, Some(record)) => {
            if job.kind != "backlog-item" {
                return Err("only a backlog item is deferred".into());
            }
            if hurries(job) {
                return Err("an urgent item is not deferred: lower it first".into());
            }
            let known = ["until", "why", "decided_by", "said_in", "by", "at"];
            let only_known = record
                .as_object()
                .is_some_and(|record| record.keys().all(|key| known.contains(&key.as_str())));
            if !only_known || read_deferral(record).is_none() {
                return Err(format!("{WAITING_UNTIL} is not a whole deferral record"));
            }
            Ok(())
        }
        (Some(was), None) if is_stop(was) => {
            Err(format!("this {WAITING_UNTIL} record is not a deferral"))
        }
        (Some(was), None) => {
            let ended = after.get(WAITING_UNTIL_CLEARED).unwrap_or(&Value::Null);
            let whole = ended.get("was") == Some(was)
                && non_empty(ended, "why").is_some_and(|why| why.chars().count() <= WHY_MAX_CHARS)
                && non_empty(ended, "by").is_some()
                && non_empty(ended, "at")
                    .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok());
            if !whole {
                return Err(format!(
                    "ending a deferral records it whole in {WAITING_UNTIL_CLEARED}"
                ));
            }
            Ok(())
        }
        _ => Err("this item is already deferred: end that deferral first".into()),
    }
}

/// A deferral written or ended names the actor who signed the write, so
/// the record cannot credit one actor with another's act.
pub(crate) fn signed_by(command: &Command, actor: &str) -> Result<(), String> {
    let record = match command.patch.get(WAITING_UNTIL) {
        None => return Ok(()),
        Some(Value::Null) => command.patch.get(WAITING_UNTIL_CLEARED),
        written => written,
    };
    if record.and_then(|record| non_empty(record, "by")) == Some(actor) {
        return Ok(());
    }
    Err(format!(
        "a deferral's `by` is the actor who writes it, {actor}"
    ))
}

/// The merge that records a deferral.
pub fn defer_patch(
    until: &str,
    why: &str,
    decided_by: &str,
    said_in: Option<&str>,
    by: &str,
    at: &str,
) -> Value {
    json!({ WAITING_UNTIL: {
        "until": until, "why": why, "decided_by": decided_by,
        "said_in": said_in, "by": by, "at": at,
    }})
}

/// The merge that ends the deferral `metadata` holds, keeping it whole.
pub fn end_deferral_patch(
    metadata: &Value,
    why: &str,
    said_in: Option<&str>,
    by: &str,
    at: &str,
) -> Value {
    json!({
        WAITING_UNTIL: null,
        WAITING_UNTIL_CLEARED: {
            "was": metadata.get(WAITING_UNTIL),
            "why": why, "said_in": said_in, "by": by, "at": at,
        },
    })
}

/// Does a completed step `slug` of the blocker end this waiter's block?
/// Only a step-level wait on that very slug: a whole-packet wait ends
/// at the close, not at any one step.
pub fn woken_by_step(metadata: &Value, slug: &str) -> bool {
    waits_on_step(metadata) == Some(slug)
}

/// When the packet's last block ended, as its clear recorded it: the
/// `at` of [`WAITING_ON_CLEARED`], in UTC. `None` while no block has
/// ended, and for a clear written with no instant or an unreadable one —
/// the record names no time, so none is supplied (backlog d7c6223c: the
/// overdue watch dates an agent's wait from here, and a guessed instant
/// would date it from a guess).
pub fn cleared_at(metadata: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    ended_at(metadata, WAITING_ON_CLEARED)
}

/// When the item last became ready work again: the later end of its last
/// block and its last deferral.
pub(crate) fn resumed_at(metadata: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    cleared_at(metadata).max(ended_at(metadata, WAITING_UNTIL_CLEARED))
}

fn ended_at(metadata: &Value, key: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    metadata
        .get(key)
        .and_then(|cleared| cleared.get("at"))
        .and_then(Value::as_str)
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at.trim()).ok())
        .map(|at| at.with_timezone(&chrono::Utc))
}

/// The merge that records a block. `job` is the blocker's FULL id;
/// `step` the blocker's step slug, `None` to wait for its close.
pub fn block_patch(job: &str, step: Option<&str>, why: &str, by: &str, at: &str) -> Value {
    json!({
        WAITING_ON: job,
        WAITING_ON_STEP: step.unwrap_or(""),
        WAITING_ON_WHY: why,
        WAITING_ON_BY: by,
        WAITING_ON_AT: at,
    })
}

/// The merge that ends a block, read off the waiter's metadata as it
/// stands: the edge to `""`, the companions removed (an explicit null
/// deletes through the merge door), and `waiting_on_cleared` naming what
/// it was, who ended it, why and when.
pub fn clear_patch(metadata: &Value, why: &str, by: &str, at: Option<&str>) -> Value {
    json!({
        WAITING_ON: "",
        WAITING_ON_STEP: null,
        WAITING_ON_WHY: null,
        WAITING_ON_BY: null,
        WAITING_ON_AT: null,
        WAITING_ON_CLEARED: {
            "job": waits_on(metadata),
            "step": waits_on_step(metadata),
            "blocked_why": non_empty(metadata, WAITING_ON_WHY),
            "why": why,
            "by": by,
            "at": at,
        },
    })
}

/// Every key a block is made of: the edge and its four companions.
pub const BLOCK_KEYS: [&str; 5] = [
    WAITING_ON,
    WAITING_ON_STEP,
    WAITING_ON_WHY,
    WAITING_ON_BY,
    WAITING_ON_AT,
];

/// The block exactly as `metadata` holds it, as the conditional door's
/// expectation: each of [`BLOCK_KEYS`] present at its value, or absent.
/// All five, so a block re-recorded on the same edge with another why
/// is another block.
pub fn as_read(metadata: &Value) -> BTreeMap<String, Expected> {
    keys_as_read(metadata, &BLOCK_KEYS)
}

fn keys_as_read(metadata: &Value, keys: &[&str]) -> BTreeMap<String, Expected> {
    keys.iter()
        .map(|key| {
            let expected = match metadata.get(*key) {
                Some(value) => Expected {
                    present: true,
                    value: value.clone(),
                },
                None => Expected {
                    present: false,
                    value: Value::Null,
                },
            };
            (key.to_string(), expected)
        })
        .collect()
}

/// `patch` (a [`block_patch`] or a [`clear_patch`]) as a command for the
/// jobs API's conditional door, `POST /api/jobs/{id}/metadata/conditional`
/// (design 2bd4a54e): it lands only while the packet is open and its
/// block still reads as `metadata_as_read` held it, judged under the
/// row's lock, and otherwise writes nothing (409).
///
/// WHY (review 9a79128e of car b377a625). Both writers of a block judged
/// it on a read and then merged unconditionally: `boss block` could
/// overwrite a block another writer recorded after its read, and the
/// dispatcher's wake, clearing from its listing, could wipe a block that
/// had replaced the one it listed. `idempotency_key` is the caller's,
/// fresh per write: the door replays a key's original receipt.
pub fn guarded(metadata_as_read: &Value, patch: Value, idempotency_key: uuid::Uuid) -> Command {
    expecting(as_read(metadata_as_read), patch, idempotency_key)
}

/// [`guarded`] for a deferral: it lands only on the deferral it read.
pub fn guarded_deferral(
    metadata_as_read: &Value,
    patch: Value,
    idempotency_key: uuid::Uuid,
) -> Command {
    expecting(
        keys_as_read(metadata_as_read, &[WAITING_UNTIL]),
        patch,
        idempotency_key,
    )
}

fn expecting(
    expected: BTreeMap<String, Expected>,
    patch: Value,
    idempotency_key: uuid::Uuid,
) -> Command {
    Command {
        contract_version: 1,
        idempotency_key,
        expected,
        patch: match patch {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        },
        immutable_keys: Vec::new(),
        expected_step: None,
        guarded_keys: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKER: &str = "b13b8de9-0000-4000-8000-000000000001";

    #[test]
    fn a_step_level_block_reads_back_as_job_and_step() {
        let md = block_patch(BLOCKER, Some("merged"), "after the pull seat", "a", "t");
        assert_eq!(waits_on(&md), Some(BLOCKER));
        assert_eq!(waits_on_step(&md), Some("merged"));
        assert_eq!(describe(&md).as_deref(), Some("b13b8de9:merged"));
        assert!(woken_by_step(&md, "merged"));
        assert!(!woken_by_step(&md, "proven"));
    }

    /// The hand-written shape of 2026-11-25 — `waiting_on` alone, no
    /// companion keys — is a whole-packet wait: no step wakes it.
    #[test]
    fn a_whole_packet_block_is_woken_by_no_step() {
        let md = json!({ "waiting_on": BLOCKER, "waiting_on_why": "pull seat" });
        assert_eq!(waits_on_step(&md), None);
        assert_eq!(describe(&md).as_deref(), Some("b13b8de9"));
        assert!(!woken_by_step(&md, "merged"));
        let md = block_patch(BLOCKER, None, "w", "a", "t");
        assert_eq!(waits_on_step(&md), None, "an empty step is no step");
    }

    /// A cleared edge is `""`, and a step key left behind by an older
    /// writer does not make a cleared packet wait.
    #[test]
    fn a_cleared_edge_waits_on_nothing() {
        let md = json!({ "waiting_on": "", "waiting_on_step": "merged" });
        assert_eq!(waits_on(&md), None);
        assert_eq!(waits_on_step(&md), None);
        assert_eq!(describe(&md), None);
        assert!(!woken_by_step(&md, "merged"));
    }

    /// THE WRITE LANDS ONLY ON THE BLOCK IT JUDGED (review 9a79128e of
    /// car b377a625). Both writers — `boss block` judging the item's own
    /// edge, the dispatcher's wake judging a listed waiter — used to
    /// merge unconditionally, so a block replaced between their read and
    /// their write was overwritten (the verb) or wiped (the wake). The
    /// guarded command lands only while every block key still reads as
    /// judged, absent keys included, on an open row.
    #[test]
    fn a_guarded_write_lands_only_on_the_block_it_was_judged_on() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};
        let as_read = block_patch(BLOCKER, Some("merged"), "after the pull seat", "a", "t0");
        let command = guarded(
            &as_read,
            clear_patch(&as_read, "b13b8de9:merged completed", "rule:x", None),
            uuid::Uuid::new_v4(),
        );
        assert!(command.validate().is_ok(), "{:?}", command.validate());
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "/it/backlog"),
            "a waiter",
            "emp-1",
            Priority::Urgent,
            chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(),
        );
        job.status = JobStatus::Open;
        job.metadata = as_read.clone();
        assert!(command.matches(&job), "the block as judged");

        // Unblocked and blocked again on something else between the read
        // and the write: the replacement must stay intact.
        let mut replaced = job.clone();
        replaced.metadata =
            block_patch("35f828cf-0000-4000-8000-000000000003", None, "w", "b", "t1");
        assert!(!command.matches(&replaced), "a replacement dependency");
        // The same edge, re-recorded with another why, is another block.
        let mut rewhy = job.clone();
        rewhy.metadata = block_patch(BLOCKER, Some("merged"), "another why", "a", "t0");
        assert!(!command.matches(&rewhy));
        // A closed waiter is no longer a waiter to write.
        let mut closed = job.clone();
        closed.status = JobStatus::Closed;
        assert!(!command.matches(&closed));

        // Judged on NO block: lands on an item that still waits on
        // nothing, and on no item that gained one in between.
        let block = guarded(
            &json!({ "waiting_on": "" }),
            block_patch(BLOCKER, None, "w", "a", "t"),
            uuid::Uuid::new_v4(),
        );
        assert!(block.validate().is_ok());
        let mut free = job.clone();
        free.metadata = json!({ "waiting_on": "", "note": "kept" });
        assert!(block.matches(&free));
        assert!(!block.matches(&job), "a block landed in between");
    }

    /// THE INSTANT A BLOCK ENDED, as its clear recorded it (backlog
    /// d7c6223c): the overdue watch dates a wait from it, so it is read
    /// here, beside the writer, and nowhere else. A clear written with no
    /// instant, or with one that is not RFC 3339, dates nothing.
    #[test]
    fn a_cleared_block_says_when_it_ended() {
        let md = block_patch(BLOCKER, None, "after the deposit", "a", "t0");
        assert_eq!(cleared_at(&md), None, "a live block has not ended");
        let cleared = clear_patch(&md, "closed", "rule:x", Some("2026-12-02T09:30:00Z"));
        assert_eq!(
            cleared_at(&cleared).map(|t| t.to_rfc3339()).as_deref(),
            Some("2026-12-02T09:30:00+00:00")
        );
        let offset = json!({ WAITING_ON_CLEARED: { "at": "2026-12-02T10:30:00+01:00" } });
        assert_eq!(cleared_at(&offset), cleared_at(&cleared), "read as UTC");
        assert_eq!(
            cleared_at(&clear_patch(&md, "closed", "rule:x", None)),
            None
        );
        let garbled = json!({ WAITING_ON_CLEARED: { "at": "t1" } });
        assert_eq!(cleared_at(&garbled), None);
        assert_eq!(cleared_at(&json!({})), None);
    }

    #[test]
    fn the_clear_keeps_what_the_block_was_and_says_why_it_ended() {
        let md = block_patch(
            BLOCKER,
            Some("merged"),
            "after the pull seat",
            "agent-a",
            "t0",
        );
        let patch = clear_patch(&md, "b13b8de9:merged completed", "rule:x", Some("t1"));
        assert_eq!(patch[WAITING_ON], "");
        for key in [
            WAITING_ON_STEP,
            WAITING_ON_WHY,
            WAITING_ON_BY,
            WAITING_ON_AT,
        ] {
            assert!(patch[key].is_null(), "{key} is deleted by the merge");
        }
        assert_eq!(
            patch[WAITING_ON_CLEARED],
            json!({ "job": BLOCKER, "step": "merged", "blocked_why": "after the pull seat",
                    "why": "b13b8de9:merged completed", "by": "rule:x", "at": "t1" })
        );
    }

    #[test]
    fn a_deferral_and_a_sequencing_wait_keep_distinct_judgments() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};

        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "/engineering"),
            "Deferred work",
            "emp-owner",
            Priority::Standard,
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH.date_naive(),
        );
        job.status = JobStatus::Open;
        job.metadata = json!({
            "waiting_on": BLOCKER,
            "waiting_until": {
                "until": "2026-01-01T00:00:00Z",
                "why": "after the owner reviews the result",
                "decided_by": "emp-owner",
                "by": "agent-a",
                "said_in": BLOCKER,
                "at": "2026-01-02T00:00:00Z"
            }
        });
        assert!(matches!(
            withheld(&job),
            Withheld::Deferred(line) if line.contains("emp-owner") && line.contains("2026-01-01")
        ));
        assert_eq!(describe(&job.metadata).as_deref(), Some("b13b8de9"));
        assert!(
            clear_patch(&job.metadata, "the blocker closed", "agent-a", None)
                .get("waiting_until")
                .is_none()
        );
        job.priority = Priority::Urgent;
        assert!(matches!(withheld(&job), Withheld::Waits(_)));
        job.metadata["waiting_on"] = json!("");
        assert!(matches!(withheld(&job), Withheld::Open));

        job.metadata["waiting_until"]["said_in"] = Value::Null;
        assert!(matches!(
            withheld(&job),
            Withheld::Deferred(line) if line.contains("unreadable")
        ));
    }

    /// A queue row says a deferral in a few words, by the same reading the
    /// pulls make of it; its end dates the item's wait.
    #[test]
    fn a_listed_deferral_is_said_briefly_and_by_the_pulls_own_reading() {
        let at = "2026-01-02T00:00:00Z";
        let long = "x".repeat(200);
        let of = |until: &str| defer_patch(until, "why", "emp-owner", Some(BLOCKER), "a", at);
        let item = |hurried, metadata: &Value| deferred("backlog-item", hurried, metadata);
        assert_eq!(
            item(false, &of("2026-01-31")).as_deref(),
            Some("deferred until 2026-01-31")
        );
        assert_eq!(
            item(true, &of("2026-01-31")),
            None,
            "urgent work is not deferred"
        );
        let shown = item(false, &of(&long)).unwrap();
        assert!(
            shown.ends_with('…') && shown.chars().count() < 100,
            "{shown}"
        );
        assert_eq!(item(false, &json!({ WAITING_UNTIL: null })), None);
        assert_eq!(item(false, &json!({})), None);
        assert_eq!(deferred("car", false, &of("2026-01-31")), None);
        for unread in [json!({"until": "soon"}), json!({"stop": true})] {
            assert!(item(true, &json!({ WAITING_UNTIL: unread })).is_some());
        }

        let ended = end_deferral_patch(&of("later"), "read", None, "a", "2026-02-01T00:00:00Z");
        assert_eq!(cleared_at(&ended), None);
        assert!(resumed_at(&ended).is_some());
    }

    /// THE ONE WRITE A DEFERRAL HAS (backlog f1e06d91): recorded whole on
    /// an ordinary open item, never over another, ended only with the
    /// record it ended kept, and signed by its writer.
    #[test]
    fn a_deferral_is_recorded_whole_and_ended_on_the_record() {
        use boss_core::job::{Job, JobStatus, Priority, Subject};

        const T: &str = "2026-12-29T13:00:00Z";
        let key = uuid::Uuid::from_u128(1);
        let mut job = Job::new(
            "backlog-item",
            Subject::new("custom", "/engineering"),
            "Dated work",
            "emp-owner",
            Priority::Standard,
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH.date_naive(),
        );
        job.status = JobStatus::Open;
        let record = |job: &Job, patch: Value| guarded_deferral(&job.metadata, patch, key);
        let whole = || {
            defer_patch(
                "2027-01-05",
                "a week of readings",
                "agent-a",
                None,
                "agent-a",
                T,
            )
        };

        let command = record(&job, whole());
        command.validate().unwrap();
        let deferred = command.apply(&job).expect("recorded");
        assert!(matches!(
            withheld(&deferred),
            Withheld::Deferred(line) if line.contains("2027-01-05")
                && line.contains(&format!("boss unblock {} --until --why", job.id))
        ));
        assert!(signed_by(&command, "agent-a").is_ok());
        assert!(signed_by(&command, "agent-b").is_err());

        // What the door refuses to record.
        for (what, field, value) in [
            ("no reason", "why", json!(" ")),
            ("no time", "at", json!("soon")),
            ("a stop", "stop", json!(true)),
            (
                "someone else's words with no source",
                "decided_by",
                json!("emp-owner"),
            ),
        ] {
            let mut patch = whole();
            patch[WAITING_UNTIL][field] = value;
            assert!(record(&job, patch).apply(&job).is_err(), "{what}");
        }
        let mut urgent = job.clone();
        urgent.priority = Priority::Urgent;
        assert!(record(&urgent, whole()).apply(&urgent).is_err(), "urgent");
        let mut car = job.clone();
        car.kind = "ship-a-change".into();
        assert!(record(&car, whole()).apply(&car).is_err(), "not an item");
        let mut unread = record(&job, whole());
        unread.expected = as_read(&job.metadata);
        assert!(unread.apply(&job).is_err(), "it never read the key");
        assert!(record(&deferred, whole()).matches(&deferred));
        let mut other = whole();
        other[WAITING_UNTIL]["until"] = json!("2028");
        assert!(
            record(&deferred, other).apply(&deferred).is_err(),
            "replaced"
        );

        // Ending it keeps it, and an end that does not is refused.
        let bare = record(&deferred, json!({ WAITING_UNTIL: null }));
        assert!(bare.apply(&deferred).is_err(), "an end with no record");
        let mut end =
            end_deferral_patch(&deferred.metadata, "the week is read", None, "agent-b", T);
        let kept = end[WAITING_UNTIL_CLEARED]["was"]["until"].take();
        let altered = record(&deferred, end.clone());
        assert!(altered.apply(&deferred).is_err(), "an end that rewrites it");
        end[WAITING_UNTIL_CLEARED]["was"]["until"] = kept;
        let end = record(&deferred, end);
        assert!(signed_by(&end, "agent-b").is_ok());
        assert!(signed_by(&end, "agent-a").is_err());
        let ended = end.apply(&deferred).expect("ended");
        assert_eq!(withheld(&ended), Withheld::Open);
        assert_eq!(
            ended.metadata[WAITING_UNTIL_CLEARED]["was"],
            deferred.metadata[WAITING_UNTIL]
        );
        let mut stopped = deferred.clone();
        stopped.metadata[WAITING_UNTIL]["stop"] = json!(true);
        let end = end_deferral_patch(&stopped.metadata, "no", None, "agent-b", T);
        assert!(record(&stopped, end).apply(&stopped).is_err(), "a stop");
    }
}
