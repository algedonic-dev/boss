//! The record a hand-release leaves on a step, and the one question the
//! dispatcher asks of it: who was the step taken FROM?
//!
//! WHY (backlog ff0f0ff5, found by review 7adb1d44 of car b2a077eb). The
//! capability pick chooses among the agents serving a step's
//! `(role, model)` by the configured strategy over the step id; live is
//! `Spread`, `stable_hash(step_id) % n`. `boss step release` leaves the
//! step `ready` and unassigned, the dispatcher re-nominates any such
//! step, and the hash names the same agent every time — so a step its
//! holder handed back to the pool went straight back to that holder,
//! and handing it to the other agent needed `boss step nominate`, which
//! loses the race to the re-nomination when it runs after the release.
//!
//! THE RULE RIDES THE STEP, NOT AN AGENT'S MEMORY. The release already
//! writes one evidence object under [`KEY`] (`why`, `by`, `at`,
//! `from_run`); it now also writes [`FROM`], the holder the step was
//! taken from, and the dispatcher reads it through [`released_from`] to
//! leave that agent out of the pick while another agent serves the same
//! pair. One spelling here; two writers — `boss step release` and a
//! page's Release (`apps/web/src/steps/holder.ts`, pinned equal to
//! [`KEY`] and [`FROM`] by holder.test.ts) — and one reader (§9a).
//!
//! `from`, NOT `by`. `by` is whoever ran the verb, and a coordinator
//! releasing another agent's step is the ordinary case of that: the
//! agent the step must not bounce back to is the one that HELD it.

use serde_json::Value;

/// Where a hand-release's evidence lands on the freed step —
/// deliberately not the clock rule's `reclaimed`, so a reader can tell
/// which one freed the step.
pub const KEY: &str = "released";

/// The field of the [`KEY`] object naming the actor the step was held
/// by when it was released.
pub const FROM: &str = "from";

/// The field of the [`KEY`] object naming the agent run the step was
/// taken from — what a restarted run reads to know which run it follows
/// (`crate::gate_handoff::restarted_from`, backlog a99dd722).
pub const FROM_RUN: &str = "from_run";

/// The jobs API's conditional matchmaking refusal, shared with the
/// dispatcher so a settled nomination cannot become a retry loop.
pub const AUTOMATIC_ASSIGNMENT_SUPERSEDED: &str = "automatic_assignment_superseded";

/// The actor a released step was taken from, read off the step's
/// metadata: `released.from`, trimmed, or `None` when the step was
/// never hand-released or the release predates the field.
pub fn released_from(metadata: &Value) -> Option<&str> {
    metadata
        .get(KEY)?
        .get(FROM)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// The actor a step's nomination — the record `boss step nominate`
/// leaves beside the assignee it PUTs, under `nomination_key` — still
/// names, or `None` when there is none, it names nobody, or a hand
/// release ([`KEY`]) came after it.
///
/// THE KEY IS THE CALLER'S SPELLING, NOT A CONSTANT HERE (review
/// b729d875 of car a1707620, B2). In boss-jobs the key is spelled once,
/// as the jobs API's `NOMINATION_REQUESTED` (`http/steps.rs`), and open
/// car ea9d24f4 (2026-12-04) re-points that one line at a public home of
/// its own, `human_only::NOMINATION_KEY`. A second public constant
/// declared here collided with that car on that line and, once both
/// landed, would have been the fact living twice (§9a). Handed the
/// API's own constant, this reading follows whichever home it has.
///
/// ONE READING, TWO READERS (CLAUDE.md §9a; item 740b25b2). The jobs
/// API refuses an automatic assignment to anyone but this actor
/// (`http/steps.rs`, [`AUTOMATIC_ASSIGNMENT_SUPERSEDED`]), and the
/// dispatcher's run-close release hands a step back to it; if the two
/// read "still stands" differently, a released step is either handed to
/// an intent the API has retired or left to nobody while the API keeps
/// everyone else off it — the second is what happened to 00fa31bf and
/// dbcc0fed on 2026-12-03. An undated nomination or release cannot be
/// ordered, so the nomination stands: dropping an intent is the act
/// that needs a record. The actor is returned as recorded, untrimmed,
/// because the API compares it to the assignee exactly.
pub fn standing_nomination<'a>(metadata: &'a Value, nomination_key: &str) -> Option<&'a str> {
    let requested = metadata.get(nomination_key)?;
    let actor = requested
        .get("assignee_id")?
        .as_str()
        .filter(|id| !id.trim().is_empty())?;
    let date = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    };
    match (
        date(requested.get("at")),
        date(metadata.get(KEY).and_then(|r| r.get("at"))),
    ) {
        (Some(requested), Some(released)) if requested < released => None,
        _ => Some(actor),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The jobs API's spelling of the nomination record, as a caller
    /// hands it in.
    const NOMINATION: &str = "nomination_requested";

    #[test]
    fn the_holder_a_step_was_released_from_is_read_off_its_metadata() {
        let md = json!({
            "authority_role": "platform-admin",
            KEY: { "why": "handing it to the other agent", "by": "agent-claude",
                   "at": "2026-10-20T09:40:00Z", "from_run": null,
                   FROM: "agent-claude-b" },
        });
        assert_eq!(released_from(&md), Some("agent-claude-b"));
        // `by` is the verb's caller, never the holder: a release that
        // predates `from` names nobody to leave out.
        let legacy = json!({ KEY: { "why": "w", "by": "agent-claude" } });
        assert_eq!(released_from(&legacy), None);
        assert_eq!(released_from(&json!({})), None);
        assert_eq!(released_from(&json!({ KEY: { FROM: "  " } })), None);
        assert_eq!(released_from(&json!({ KEY: { FROM: null } })), None);
    }

    /// A nomination stands until a LATER hand release retires it; one
    /// naming nobody is no intent, and one that cannot be ordered
    /// against its release stands.
    #[test]
    fn a_nomination_stands_until_a_later_release_retires_it() {
        let nominated = |at: Value, released: Option<&str>| {
            let mut md = json!({ NOMINATION: { "assignee_id": "agent-codex", "at": at } });
            if let Some(r) = released {
                md[KEY] = json!({ "at": r, FROM: "agent-codex" });
            }
            md
        };
        let at = json!("2026-12-03T04:32:00Z");
        assert_eq!(
            standing_nomination(&nominated(at.clone(), None), NOMINATION),
            Some("agent-codex")
        );
        // The release came first: the nomination is the newer word.
        assert_eq!(
            standing_nomination(
                &nominated(at.clone(), Some("2026-12-02T19:54:33Z")),
                NOMINATION
            ),
            Some("agent-codex")
        );
        assert_eq!(
            standing_nomination(
                &nominated(at.clone(), Some("2026-12-03T04:32:00Z")),
                NOMINATION
            ),
            Some("agent-codex"),
            "a release at the same instant does not retire it"
        );
        assert_eq!(
            standing_nomination(&nominated(at, Some("2026-12-03T05:00:00Z")), NOMINATION),
            None,
            "a later release retires it"
        );
        assert_eq!(
            standing_nomination(
                &nominated(Value::Null, Some("2026-12-03T05:00:00Z")),
                NOMINATION
            ),
            Some("agent-codex"),
            "an undated nomination cannot be ordered, so it stands"
        );
        assert_eq!(
            standing_nomination(&json!({ NOMINATION: { "assignee_id": " " } }), NOMINATION),
            None
        );
        assert_eq!(
            standing_nomination(&json!({ NOMINATION: null }), NOMINATION),
            None
        );
        assert_eq!(standing_nomination(&json!({}), NOMINATION), None);
        // The record is read under the key the caller names, and only
        // there: the same record under another key is no nomination.
        assert_eq!(
            standing_nomination(&nominated(json!("2026-12-03T04:32:00Z"), None), "other"),
            None
        );
    }
}
