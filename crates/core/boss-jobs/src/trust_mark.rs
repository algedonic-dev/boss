//! ONE READING OF AN ITEM'S TRUST MARK (backlog a3ecca05, design
//! 543c7ee1). `metadata.trust_boundary` says that the change an item asks
//! for crosses a trust boundary, and which one. Two doors read it: the
//! gate (`boss-cli`'s `trust_boundary::declared`, which holds a marked
//! item's car and keeps a bundle inside one area) and marshalling
//! ([`crate::item_bundle::plan_marshalling`], which checks a proposed car
//! before any door is asked to write). Until this module each parsed the
//! key on its own, with no pin between the two (CLAUDE.md §9a): the
//! landed review of car 9a651c8e (run 15cfaf19) found them, and found
//! their decisions differed on a one-item car. This is the one reading;
//! each door keeps its own DECISION about what a reading admits, because
//! the design keeps classification and admission distinct.
//!
//! THE STORED SHAPES. The mark is stored three ways (501 objects, 12
//! booleans, 3 strings, measured 2026-12-03 ~16:20Z during the 187ab077
//! fold). Only an object with a non-blank string `area` names an area.
//! `true`, a bare string, or an object without such an `area` is a mark
//! that names none — still a mark, because a hold nobody needed costs one
//! release while a hold missed costs the review. A bare string is kept as
//! the mark's reason, so the original words stay readable. Absent, `null`
//! and `false` are no mark.
//!
//! Marshalling and the gate require a named area for a marked item,
//! including a one-item car (design 543c7ee1 Q1). The gate also requires
//! an independent review hold. This module reads the stored mark for
//! both admission decisions and for historical records.

use serde_json::Value;

/// The item metadata key the mark lives under.
pub const KEY: &str = "trust_boundary";

/// What an item's mark says. Either half is `None` when the stored mark
/// does not carry it; the mark is still a mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustMark<'a> {
    /// The named area, trimmed — only an object's non-blank string `area`.
    pub area: Option<&'a str>,
    /// Why the change crosses it: an object's `reason`, or a bare
    /// string's own words.
    pub reason: Option<&'a str>,
}

/// The mark `metadata` carries, if any: [`KEY`] present and neither
/// `null` nor `false`. The one reading every door classifies a mark by.
pub fn read(metadata: &Value) -> Option<TrustMark<'_>> {
    fn text(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
    match metadata.get(KEY)? {
        Value::Null | Value::Bool(false) => None,
        Value::Object(o) => Some(TrustMark {
            area: text(o.get("area")),
            reason: text(o.get("reason")),
        }),
        bare @ Value::String(_) => Some(TrustMark {
            area: None,
            reason: text(Some(bare)),
        }),
        _ => Some(TrustMark {
            area: None,
            reason: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Every stored shape reads one way, whoever reads it.
    #[test]
    fn every_stored_shape_of_the_mark_reads_one_way() {
        // No mark.
        assert_eq!(read(&json!({})), None);
        assert_eq!(read(&json!({ KEY: null })), None);
        assert_eq!(read(&json!({ KEY: false })), None);
        // The shape `boss triage` and `boss mark` write.
        assert_eq!(
            read(&json!({ KEY: { "area": " policy ", "reason": "grants" } })),
            Some(TrustMark {
                area: Some("policy"),
                reason: Some("grants"),
            })
        );
        // Marks that name no area: still marks.
        let arealess = TrustMark {
            area: None,
            reason: None,
        };
        assert_eq!(read(&json!({ KEY: true })), Some(arealess));
        assert_eq!(read(&json!({ KEY: { "area": "  " } })), Some(arealess));
        assert_eq!(read(&json!({ KEY: { "area": 7 } })), Some(arealess));
        assert_eq!(read(&json!({ KEY: ["policy"] })), Some(arealess));
        assert_eq!(read(&json!({ KEY: 1 })), Some(arealess));
        assert_eq!(
            read(&json!({ KEY: { "reason": "touches the broker" } })),
            Some(TrustMark {
                area: None,
                reason: Some("touches the broker"),
            })
        );
        // A bare string keeps its words as the reason, never as an area.
        assert_eq!(
            read(&json!({ KEY: "policy" })),
            Some(TrustMark {
                area: None,
                reason: Some("policy"),
            })
        );
        assert_eq!(read(&json!({ KEY: " " })), Some(arealess));
    }
}
