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
    let record = job.metadata.get(WAITING_UNTIL)?;
    let read = || {
        let until = non_empty(record, "until")?;
        let why = non_empty(record, "why").filter(|why| why.chars().count() <= WHY_MAX_CHARS)?;
        let decided_by = non_empty(record, "decided_by")?;
        let by = non_empty(record, "by")?;
        chrono::DateTime::parse_from_rfc3339(non_empty(record, "at")?).ok()?;
        if decided_by != by {
            non_empty(record, "said_in")?;
        }
        Some((until, why, decided_by))
    };
    // Only an ordinary deferral qualifies for Q2's urgency exception.
    // A reserved record a reader cannot establish must never make work ready.
    if record
        .get("stop")
        .is_some_and(|stop| stop != &Value::Bool(false))
    {
        return Some("the waiting_until record is not an ordinary deferral".into());
    }
    let Some((until, why, decided_by)) = read() else {
        return Some("the waiting_until deferral is unreadable".into());
    };
    let priority = job.priority;
    if boss_core::priority::is_urgent(priority) || boss_core::priority::is_emergency(priority) {
        return None;
    }
    Some(format!(
        "{decided_by} deferred this item until {until}: {why}"
    ))
}

/// The direct claim door adds only the deferral refusal. Its sequencing,
/// recovery and authorization rules keep their existing judgments.
pub(crate) fn admit_claim(job: &Job) -> Result<(), crate::port::JobsError> {
    match deferral(job) {
        Some(line) => Err(crate::port::JobsError::Deferral(line)),
        None => Ok(()),
    }
}

/// Reserve the key while the readers roll out. Ordinary writes have no
/// authority to install, replace or remove a recorded decision.
pub(crate) fn preserve_deferral(before: &Value, after: &Value) -> Result<(), String> {
    if before.get(WAITING_UNTIL) != after.get(WAITING_UNTIL) {
        return Err(format!(
            "{WAITING_UNTIL} is reserved for recorded deferrals"
        ));
    }
    Ok(())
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
    metadata
        .get(WAITING_ON_CLEARED)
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
    BLOCK_KEYS
        .iter()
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
    Command {
        contract_version: 1,
        idempotency_key,
        expected: as_read(metadata_as_read),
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
}
