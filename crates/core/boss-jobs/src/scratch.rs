//! A JOB'S SCRATCH AREA — in-process working state that its close
//! purges (backlog 4f8783fb; David's direction of 2026-11-24 17:10Z,
//! which extends design 6ab85352).
//!
//! Measured that day: 13 open Jobs past 96 KB, the agent-codex
//! work-session at 417 KB across 302 keys, and 6cd6c935 at about 960 KB,
//! mostly dated checkpoints and handoffs from 2026-10-05. Most of what
//! grows job metadata is temporary working cache, and because every
//! write stages the whole row (`packet_budget`), each byte of it is paid
//! again on every later event and on the row for the life of the record.
//!
//! So a Job gets a designated area: every top-level metadata key spelled
//! [`PREFIX`]`<name>`. It is written through the ordinary merge door like
//! any key — `{"scratch.checkpoint": …}`, a `null` removes one — and
//! judged by the same budget. The close drops it from the row:
//!
//! - every close purges it — the step-driven close
//!   (`JobsRepository::close_job_at`, under the row lock) and the job
//!   PUT's hand close and cancel — and the close's state event carries
//!   the purged row, so the replay reproduces it;
//! - over the bound, the bounded close names the keys it purged
//!   (`BoundedClose::purged`) and its digest is of the purged row, so
//!   the rebuild removes them before it checks that digest;
//! - nothing is lost: every value ever written to the area rides the
//!   earlier `jobs.job.updated` that wrote it, byte for byte, in
//!   `audit_log` — the purge shrinks the ROW, not the record;
//! - a finished packet holds no scratch: a write of one to it is
//!   refused, at the merge door under the row lock and at the PUT, so
//!   nothing can survive a close by landing after it.
//!
//! What must outlast the work belongs in a structured key, which the
//! close keeps. Only the dotted prefix is scratch: a key that merely
//! BEGINS `scratch_` is ordinary metadata — 2 of the 1,591 open Jobs
//! read on 2026-11-24 hold one (this item's own `scratch_direction_…`
//! among them) and none held a `scratch.` key, so no existing key is
//! purged by this (the direction's "no automatic purge of existing
//! metadata journals"). Moving an existing journal into the area, or out
//! to the file store, is the repair door's work (`boss job externalise`,
//! design 6ab85352 car 4), never this one's.
//!
//! Everything here is pure; the adapters and the PUT do the I/O.

use serde_json::{Map, Value};

/// The spelling of a scratch key: `scratch.<name>`, top-level.
pub const PREFIX: &str = "scratch.";

/// The refusal a scratch write to a finished packet answers.
pub const FINISHED_REFUSAL: &str = "a finished packet holds no scratch: keys spelled \
     `scratch.<name>` are in-process working state, purged when the packet closes, and one \
     written after the close would never be purged. Nothing was written. Record what must \
     outlast the work under a structured key instead";

/// Whether `key` is a scratch key.
pub fn is_scratch(key: &str) -> bool {
    key.starts_with(PREFIX)
}

/// `metadata` without its scratch keys, and the keys it dropped, sorted
/// — the bounded close records them, so their order is part of the
/// record and must not depend on a map's iteration order.
pub fn purged(metadata: Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let (dropped, kept): (Map<String, Value>, Map<String, Value>) =
        metadata.into_iter().partition(|(k, _)| is_scratch(k));
    let mut dropped: Vec<String> = dropped.into_iter().map(|(k, _)| k).collect();
    dropped.sort();
    (kept, dropped)
}

/// Whether a patch WRITES a scratch key (a `null` only removes one,
/// which a finished packet may take).
pub fn writes_scratch(patch: &Map<String, Value>) -> bool {
    patch.iter().any(|(k, v)| is_scratch(k) && !v.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_dotted_prefix_is_scratch() {
        assert!(is_scratch("scratch.checkpoint"));
        assert!(!is_scratch("scratch_direction_20261124T171058Z"));
        assert!(!is_scratch("scratch"));
        assert!(!is_scratch("notes.scratch.x"));
    }

    #[test]
    fn a_purge_drops_every_scratch_key_and_nothing_else() {
        let md = json!({"a": 1, "scratch.b": 2, "scratch.a": {"x": 1}, "scratch_c": 3});
        let (kept, dropped) = purged(md.as_object().cloned().unwrap());
        assert_eq!(Value::Object(kept), json!({"a": 1, "scratch_c": 3}));
        assert_eq!(dropped, ["scratch.a", "scratch.b"], "sorted");
    }

    #[test]
    fn only_a_non_null_scratch_value_is_a_write() {
        let p = |v: Value| v.as_object().cloned().unwrap();
        assert!(writes_scratch(&p(json!({"scratch.x": "y"}))));
        assert!(!writes_scratch(&p(json!({"scratch.x": null}))));
        assert!(!writes_scratch(&p(json!({"scratch_x": "y"}))));
    }
}
