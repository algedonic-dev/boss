//! The branch and head a gate of the full change occupies. A filing
//! from the gate command asks for the fence with its submission marker.
//! The fence and the CLI's attach decision read the same open records,
//! including packets filed before the marker existed.
use boss_core::job::{Job, JobStatus};
use serde_json::Value;

pub const KIND: &str = "gate-run";
/// A dock lint delta names its car, head, main and changed lints.
/// A delta does not occupy the branch's ordinary gate identity.
pub const DOCK_DELTA: &str = "dock_delta";
pub const CONFLICT_CODE: &str = "gate-run-already-open";
pub const FILING_PENDING: &str = "gate_filing_pending";
pub const VERDICT_SLUG: &str = "record-verdict";
pub const VERDICT_TITLE: &str = "Record the receipt";
pub const UNJUDGED_VERDICTS: [&str; 3] = ["lost", "refused", "withdrawn"];

pub(crate) fn request(job: &Job) -> Option<(&str, &str)> {
    if job.kind != KIND
        || job.status != JobStatus::Open
        || job.metadata[FILING_PENDING].as_bool() != Some(true)
        || job.metadata.get(DOCK_DELTA).is_some()
    {
        return None;
    }
    Some((
        nonempty(job.metadata.get("branch")?)?,
        nonempty(job.metadata.get("sha")?)?,
    ))
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

pub fn receipt_head(step_metadata: &Value) -> Option<String> {
    let receipt: Value = serde_json::from_str(step_metadata.get("receipt")?.as_str()?).ok()?;
    nonempty(receipt.get("head")?).map(str::to_owned)
}

pub fn unjudged_verdict(step_metadata: &Value, done: bool) -> Option<&str> {
    if !done {
        return None;
    }
    step_metadata
        .get("verdict")?
        .as_str()
        .filter(|v| UNJUDGED_VERDICTS.contains(v))
}

/// A receipt supplies the head the runner actually judged. An open
/// packet can have a recorded verdict before its terminal step lands.
/// A verdict that judged no tree releases the identity immediately.
pub fn occupies(
    metadata: &Value,
    verdict: Option<(&Value, bool)>,
    branch: &str,
    head: &str,
) -> bool {
    metadata.get(DOCK_DELTA).is_none()
        && metadata.get("branch").and_then(Value::as_str) == Some(branch)
        && verdict.is_none_or(|(md, done)| unjudged_verdict(md, done).is_none())
        && match verdict.and_then(|(md, _)| receipt_head(md)) {
            Some(gated) => gated == head,
            None => metadata.get("sha").and_then(Value::as_str) == Some(head),
        }
}
