//! An outstanding finish-line request lives on its backlog item.

use std::borrow::Cow;

use serde_json::{Map, Value};

pub const REQUEST: &str = "rescope_requested";
pub const FINISH_LINE: &str = "finish_line";

pub fn finish_line_stated(value: Option<&Value>) -> bool {
    value.is_some_and(|value| match value {
        Value::Null => false,
        Value::String(line) => !line.trim().is_empty(),
        _ => true,
    })
}

/// A finish-line answer and removal of the outstanding request are one
/// metadata write. Resolve against the same row the repository merges,
/// so either ordering of a scheduled request and an answer is safe.
pub(crate) fn effective_patch<'a>(
    kind: &str,
    metadata: &Value,
    patch: &'a Map<String, Value>,
) -> Cow<'a, Map<String, Value>> {
    let has_request = patch
        .get(REQUEST)
        .or_else(|| metadata.get(REQUEST))
        .is_some_and(|request| !request.is_null());
    let touches_request = patch.contains_key(FINISH_LINE) || patch.contains_key(REQUEST);
    let finish_line = patch.get(FINISH_LINE).or_else(|| metadata.get(FINISH_LINE));
    if kind == "backlog-item" && has_request && touches_request && finish_line_stated(finish_line) {
        let mut effective = patch.clone();
        effective.insert(REQUEST.into(), Value::Null);
        Cow::Owned(effective)
    } else {
        Cow::Borrowed(patch)
    }
}
