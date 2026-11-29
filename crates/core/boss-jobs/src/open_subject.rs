//! ONE OPEN PACKET PER SUBJECT, admitted under one fence (backlog
//! 66304b06).
//!
//! The daily publish rule guards with `NOT open_publish_exists(...)`, a
//! READ of the open list that runs apart from the write that admits the
//! packet; an early filing that also reads first could pass that read
//! beside the clock and admit a second packet for the one mirror. Car
//! 24730ee3 gave the repository an operation that asks and admits under
//! one fence, [`crate::JobsRepository::create_job_if_no_open_subject_at`];
//! this module is how the jobs API's one admission route is told to use
//! it, and how a caller learns that it did.
//!
//! Two ways in, OR-ed, both judged by the route:
//!
//! - The CALLER asks: `POST /api/jobs?if_no_open_subject=true`. The
//!   dispatcher's `jobs.spawn` sends it for a rule that passes
//!   [`SPAWN_ARG`], and `boss job early` sends it for every guarded rule
//!   it files. Each verifies [`ADMITTED`] on the answer, because an older
//!   server ignores an unknown query parameter and would admit unfenced.
//! - The PROTOCOL declares it: a Workflow row whose metadata carries
//!   `open_per_subject = "one"` ([`WORKFLOW_KEY`], [`ONE`]) has every open
//!   admission of its kind fenced, whoever files it — a hand `boss job
//!   file` included — and a draft of it does not promote to open (a draft
//!   does not occupy, matching the live guard, so its promotion would be
//!   an unfenced admission).
//!
//! A refusal is 409 carrying [`OCCUPIED`] and the open packet(s) it found.

/// The query parameter that asks the create route for fenced admission.
pub const QUERY_PARAM: &str = "if_no_open_subject";

/// The `jobs.spawn` rule arg (a DSL `true`) that sends [`QUERY_PARAM`].
pub const SPAWN_ARG: &str = "if_no_open_subject";

/// The Workflow metadata key a protocol declares its occupancy under.
pub const WORKFLOW_KEY: &str = "open_per_subject";

/// The one value of [`WORKFLOW_KEY`] that fences admission.
pub const ONE: &str = "one";

/// The `admission` value a fenced 201 answers with. A caller that asked
/// for the fence and reads anything else was admitted unfenced.
pub const ADMITTED: &str = "if-no-open-subject";

/// The `code` of the 409 a fenced admission answers when a packet of the
/// same kind already names the subject open.
pub const OCCUPIED: &str = "open-subject-occupied";

/// Does this Workflow row's metadata declare one open packet per subject?
/// Any other value — absent, another string, a non-string — declares
/// nothing: the fence is opt-in data, never inferred.
pub fn declared(workflow_metadata: &serde_json::Value) -> bool {
    workflow_metadata
        .get(WORKFLOW_KEY)
        .and_then(serde_json::Value::as_str)
        == Some(ONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_declared_value_fences() {
        assert!(declared(&json!({"open_per_subject": "one"})));
        assert!(!declared(&json!({})));
        assert!(!declared(&json!({"open_per_subject": "many"})));
        assert!(!declared(&json!({"open_per_subject": true})));
        assert!(!declared(&serde_json::Value::Null));
    }
}
