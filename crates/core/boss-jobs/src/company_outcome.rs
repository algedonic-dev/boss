use serde_json::Value;

/// Job metadata key for the company outcome of a backlog item.
pub const KEY: &str = "company_outcome";
/// Classification for work that serves no ranked company outcome.
pub const UPKEEP: &str = "upkeep";

pub(crate) fn is_slug(tag: &str) -> bool {
    tag.len() <= 64
        && tag.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Backlog items with no nonempty string tag are upkeep. Keep the
/// recorded tag as-is and leave other kinds outside this classification.
pub fn effective<'a>(kind: &str, stored: Option<&'a Value>) -> Option<&'a str> {
    (kind == "backlog-item").then(|| {
        stored
            .and_then(Value::as_str)
            .filter(|tag| !tag.is_empty())
            .unwrap_or(UPKEEP)
    })
}

/// Assignment rows carry only bounded slugs. An invalid stored string
/// stays on the packet for diagnosis without expanding the queue reply.
pub(crate) fn assignment_tag(kind: &str, stored: Option<&Value>) -> Option<String> {
    effective(kind, stored)
        .filter(|tag| is_slug(tag))
        .map(str::to_owned)
}
