//! A STEP WRITE THAT LANDS ONLY WHILE ANOTHER STEP IS OPEN (backlog
//! 130ecb26, the review of car 3cf75d5b).
//!
//! The briefed clock ends a run stuck at `briefed` READY by completing
//! the run's `died` terminal — an aborted outcome, which the step PUT
//! completes from any open state (fd0f92ae). The packet it judges is
//! one where `briefed` is open; the step it writes is a DIFFERENT one.
//! So a per-row compare on `died` protects nothing the clock judged:
//! an executor that completes `briefed` and starts `building` between
//! the clock's read and its flip leaves `died` exactly as it was read,
//! and the flip aborts a run that is working (reviewer run 64f7d624,
//! counterexample `reviewer_a_briefed_run_that_started_before_the_death_flip_is_not_aborted`).
//!
//! The writer names the step it judged open in [`HEADER`], by id; the
//! adapter judges it under the SAME lock as the write
//! ([`crate::port::JobsRepository::update_step_while_open_at`]): the Pg
//! adapter holds the watched row `FOR SHARE` in the write's
//! transaction, so a completion of it either committed before the
//! judgement (and the write is refused) or waits until the write has
//! committed (and the death is first on the record). A watched step that
//! is no longer open refuses the write with 409 [`CODE`], and nothing —
//! row or event — is written.
//!
//! WHY A HEADER, as [`crate::step_metadata_write::EXPECT_HEADER`] is: the
//! PUT body is the step overlay, so a reserved key there would be a
//! step field. A jobs API that predates this header ignores it and the
//! write lands unjudged, exactly as before — a dispatcher rolled out
//! ahead of its jobs API is no worse than the reviewed head.

use boss_core::job::{StepId, StepStatus};
use serde_json::{Value, json};

/// PURE: the judgement both adapters make under the write's lock, on the
/// watched row as it stands there — `None` when it is not a step of the
/// written step's packet. Open is the set the terminal close acts on:
/// pending, ready or active.
pub fn judge(watched: StepId, status: Option<StepStatus>) -> Result<(), crate::port::JobsError> {
    let word = match status {
        Some(StepStatus::Pending | StepStatus::Ready | StepStatus::Active) => return Ok(()),
        Some(StepStatus::Completed) => "completed",
        Some(StepStatus::Skipped) => "skipped",
        None => "absent",
    };
    Err(crate::port::JobsError::WatchedStepClosed {
        watched,
        status: word.into(),
    })
}

/// The request header naming, by step id, the step of the SAME packet
/// that must still be open (pending, ready or active) when the write
/// lands.
pub const HEADER: &str = "x-boss-while-open";

/// The machine's name for the refusal: the watched step was no longer
/// open at the write, so nothing was written. A caller recognises the
/// refusal by this, never by the words (backlog 2aa2b19e).
pub const CODE: &str = "watched_step_closed";

/// The refusal's words, for a person.
pub const ERROR: &str = "the step this write was judged on is no longer open — nothing was \
     written; the packet moved on since it was read";

/// PURE: the refusal's body — ONE builder, read by the handler and by the
/// dispatcher's mock of it (CLAUDE.md §9a).
pub fn refusal_body(step_id: &str, watched: &str, watched_status: &str) -> Value {
    json!({
        "error": ERROR,
        "code": CODE,
        "step_id": step_id,
        "watched_step_id": watched,
        "watched_status": watched_status,
    })
}

/// PURE: is this 409 body the refusal [`refusal_body`] builds?
pub fn is_refusal(body: &Value) -> bool {
    body.get("code").and_then(Value::as_str) == Some(CODE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_is_recognised_by_its_code_alone() {
        let body = refusal_body("s", "w", "completed");
        assert!(is_refusal(&body));
        assert_eq!(body["watched_status"], "completed");
        assert!(!is_refusal(&json!({ "error": ERROR })));
        assert!(!is_refusal(&json!({ "code": "step_changed" })));
    }
}
