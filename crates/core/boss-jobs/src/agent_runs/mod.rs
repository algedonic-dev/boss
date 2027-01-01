//! Agent-run record — what an actor's run cost, held by the system.
//!
//! The actors run it (CLAUDE.md §Reading frame): humans and registered
//! agents are the CPUs, and *"actors are not users of the system; they
//! are the part of it that executes"*. Until this module existed, an
//! agent CPU had no instrumentation at all. On 2026-09-10 four coding
//! agents spent ~761,000 tokens and ~58 minutes producing four cars
//! that will land on main; the cars are on the record and their cost
//! existed only in a terminal transcript that dies with the session.
//! Backlog 83344e16.
//!
//! Hexagonal, the same shape as `crate::cadence`: domain types + port
//! trait + Pg adapter + in-memory adapter + HTTP door, plus a
//! projection rebuilder because here the log — not the row — is the
//! system of record.
//!
//! **The rate card is read-only over HTTP, and that is a decision.**
//! A price is a row, as the packet asked, but it is a row that arrives
//! by migration, not by API write. The evidence is two days old: the
//! dispatcher rule registry accepts live authoring, and on 2026-09-10
//! the running system enforced 64 rules while the tree held 60 files —
//! four rows that exist in no file and carry no stated reason (backlog
//! 8d471ec5). A rate card that can be edited live would fail the same
//! way, and a wrong price is harder to notice than a missing rule. An
//! authoring surface can follow if editing without a deploy turns out
//! to be worth that risk; the part that mattered — pricing is DATA and
//! not a `match` in Rust — is already true.
//!
//! **The budget is consulted here, at the record (backlog 7dd9f28c).**
//! `boss_core::agent::BudgetDecision::decide` is the ONE rule — this
//! recorder calls it (the claim door's concurrency half that also did
//! is retired, backlog 3e927996); the cybernetics ledger that once called it
//! too went with boss-cybernetics in train #582 (backlog 05a003da) —
//! and the caps it judges against are the `agents` row's
//! (design 6fda05ae gave the actor one id and this module's `model`
//! column priced the run against what it actually ran, which is what
//! made the join possible). The recorder measures the actor's priced
//! spend in the hour before the run STARTED (`types::measure_load`),
//! judges it (`port::admit`),
//! and writes the judgement down: `Allow` or `Deny`, it rides the row
//! and the event as `budget`. A `Deny` is a READING, not a refusal
//! (backlog e6b2066f): until then it was its own event
//! (`agents.run.denied`) and NO row, and once a run was priced from
//! what it consumed — about five times the old figure — that would
//! have dropped real runs from the record of what they cost. David's
//! direction (2026-09-23) is that budgets give protocols a cost
//! signal and do not limit building, so the record keeps every run and
//! says which ones were over. It was never a gate anyway: this record
//! is written at FINISH, so the judgement is of a run that already
//! happened.
//!
//! **Not in scope, deliberately.** One sibling packet borders this one
//! and this module is additive to it:
//!   - `be025b44` — a car's packet is filed only at gate-green, so the
//!     build is invisible while it happens. When a builder opens its
//!     car at build START, that packet's id is what
//!     [`types::NewAgentRun::job_id`] should carry, and
//!     [`types::NewAgentRun::branch`] is the bridge until then: a
//!     branch is what a builder knows before any packet exists for it.

/// The metadata key naming the agent run that is EXECUTING a step, or
/// that a gate-run / car rides under — the `link` every landing rule
/// follows (`jobs.complete_linked_step`). One spelling, here, because
/// four readers depend on it agreeing: `boss gate` stamps it on a
/// gate-run, `boss dispatch` writes it onto the step it claims
/// (backlog dd6d44b7), the dispatcher rules read it back off the
/// `step.done.<kind>` marker, and the step PUT refuses a metadata body
/// that omits it (e39a9d2a; it carried it forward by hand from
/// b91a2103) so a wholesale metadata write cannot erase it.
pub const EDGE_KEY: &str = "agent_run";

/// The source packet and step recorded at dispatch (design f6d003f0 D3).
/// These keys bind an agent run to its source. Other job kinds can use
/// the same names for ordinary metadata.
pub(crate) fn source_keys(kind: &str) -> &'static [&'static str] {
    if kind == crate::agent_budget::RUN_KIND {
        &["packet", "step"]
    } else {
        &[]
    }
}

/// The metadata key on an `agent-run` recording HOW its packet was
/// chosen (backlog c9dd306a): `{ "next": { station, position, of, pass,
/// skipped } }` when `boss dispatch --next` took it off a station, or
/// `{ "named": <packet id> }` when the caller named the packet.
/// Measured 2026-10-19: six runs opened on standard items while five
/// URGENT steps nominated to the same actor sat ready at the head of its
/// station, and no run said whether the queue's walk chose its packet or
/// a session picked it by hand — so a defect in the walk could not be
/// told from an operator's choice. `boss dispatch` writes it; the board
/// reads it back through [`selection`]. One spelling, here.
pub const SELECTED_BY_KEY: &str = "selected_by";

/// The word a run's [`SELECTED_BY_KEY`] says — `next` or `named` — and
/// `None` for a run that records neither (every run filed before
/// c9dd306a), which a reader prints as nothing rather than guessing.
pub fn selection(metadata: &serde_json::Value) -> Option<&'static str> {
    let selected = metadata.get(SELECTED_BY_KEY)?;
    if selected
        .get("next")
        .is_some_and(serde_json::Value::is_object)
    {
        Some("next")
    } else if selected
        .get("named")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|p| !p.is_empty())
    {
        Some("named")
    } else {
        None
    }
}

/// Whether a claim hands a step to a DIFFERENT holder — the one case in
/// which the claim clears [`EDGE_KEY`] (backlog 9562f6df).
///
/// Freshness of the edge belongs at the claim: a step that came free
/// with the previous run still named, and was then claimed outside
/// `boss dispatch` (a person in the UI), kept naming that run, and the
/// delivery rule would land it off a completion it did not do. Both
/// release doors — `boss step release` and
/// `jobs.reclaim_abandoned_step` — already null the edge as they free
/// the step; this is the same decision for every door that frees a step
/// WITHOUT nulling it, taken where the executor actually changes.
///
/// NOT on every claim: a re-claim by the holder is idempotent by design,
/// and the holder spelled by one of its aliases (design 6fda05ae) is the
/// holder — the CAS respelling it is not a change of executor.
/// `boss dispatch` claims first and writes the new run's edge after, so
/// clearing here never races the edge a dispatch is about to write.
pub fn claim_changes_holder(old_holder: Option<&str>, claimant: &str, aliases: &[String]) -> bool {
    match old_holder {
        None => true,
        Some(h) => h != claimant && !aliases.iter().any(|a| a == h),
    }
}

/// Does this claim announce a `step.assigned.<kind>` marker? Only when
/// [`claim_changes_holder`] says the executor changed — the same answer
/// the run edge takes — and the step has a kind to name the topic by
/// (backlog 735ddc03: an alias respelled to the registered id kept its
/// edge but still announced an assignment).
pub fn assignment_marker_due(
    old_holder: Option<&str>,
    claimant: &str,
    aliases: &[String],
    kind: &str,
) -> bool {
    !kind.is_empty() && claim_changes_holder(old_holder, claimant, aliases)
}

/// `metadata` without the run edge, or the station request that lives
/// and dies with it ([`claim_request`]) — every other key untouched.
pub fn without_edge(metadata: &serde_json::Value) -> serde_json::Value {
    match metadata.as_object() {
        Some(obj) => serde_json::Value::Object(
            obj.iter()
                .filter(|(k, _)| {
                    ![EDGE_KEY, claim_request::CLAIM_REQUEST_KEY].contains(&k.as_str())
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        None => metadata.clone(),
    }
}

pub mod by_protocol;
pub mod claim_request;
pub mod closure;
pub mod events;
pub mod evidence_only;
pub mod http;
pub mod in_memory;
pub mod port;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod profile;
pub mod progress;
#[cfg(feature = "postgres")]
pub mod rebuild;
pub mod types;

pub use by_protocol::{ProtocolReading, ProtocolSpend, summarize_by_protocol};
pub use events::AGENT_RUN_RECORDED;
pub use in_memory::InMemoryAgentRuns;
pub use port::{AgentRunError, AgentRunLog, RecordedRun, RegisteredAgent, admit};
#[cfg(feature = "postgres")]
pub use postgres::PgAgentRuns;
pub use profile::{
    ByClass, ClassShare, ClassTotal, FileReads, ProfileRollup, RunProfile, TOP_FILES, WorkProfile,
    rank_files, rollup,
};
#[cfg(feature = "postgres")]
pub use rebuild::rebuild_agent_runs;
pub use types::{
    ADMISSION_WINDOW, AgentRun, AgentRunView, CacheWriteOneHourRate, EFFORT_APPLIED_FROM_SHA,
    EFFORT_RECORDED_FROM_SHA, EffortEra, GroupSpend, NewAgentRun, PricingBasis, RateCardRow,
    RunFilter, RunOutcome, RunSummary, TokenUsage, effort_applied_from, measure_load, price_run,
    pricing_basis, summarize,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// HOW A RUN'S PACKET WAS CHOSEN, AS ONE WORD (backlog c9dd306a):
    /// the queue's walk, the caller's name, or — for a run filed before
    /// the key existed, or one whose record is not either shape —
    /// nothing, never a guess.
    #[test]
    fn a_run_says_whether_the_queue_or_its_caller_chose_the_packet() {
        let next = serde_json::json!({ (SELECTED_BY_KEY): { "next": {
            "station": "a.platform-admin.opus-5-5", "position": 3, "skipped": [] } } });
        let named = serde_json::json!({ (SELECTED_BY_KEY): { "named": "c9dd306a" } });
        assert_eq!(selection(&next), Some("next"));
        assert_eq!(selection(&named), Some("named"));
        assert_eq!(
            selection(&serde_json::json!({ "packet": "c9dd306a" })),
            None
        );
        assert_eq!(
            selection(&serde_json::json!({ (SELECTED_BY_KEY): { "named": "" } })),
            None
        );
        assert_eq!(
            selection(&serde_json::json!({ (SELECTED_BY_KEY): "next" })),
            None
        );
    }

    /// The three holders a claim can meet (9562f6df): nobody, the
    /// claimant under either spelling, and someone else.
    #[test]
    fn only_a_different_holder_is_a_change() {
        let aliases = vec!["claude@algedonic.dev".to_string()];
        assert!(claim_changes_holder(None, "agent-claude", &aliases));
        assert!(!claim_changes_holder(
            Some("agent-claude"),
            "agent-claude",
            &aliases
        ));
        assert!(!claim_changes_holder(
            Some("claude@algedonic.dev"),
            "agent-claude",
            &aliases
        ));
        assert!(claim_changes_holder(
            Some("emp-someone"),
            "agent-claude",
            &aliases
        ));
    }

    /// ONE PREDICATE FOR BOTH ANSWERS (backlog 735ddc03). The claim
    /// route decided "did the holder change" twice: alias-aware for the
    /// run edge, exact-string for the `step.assigned.<kind>` marker. So
    /// a claim that only RESPELLED the holder — an alias rewritten to
    /// the registered id — kept its run edge (no change) and still
    /// announced an assignment (a change). The marker now asks the same
    /// question, and a kindless step still emits none.
    #[test]
    fn an_assignment_is_announced_only_when_the_holder_changes() {
        let aliases = vec!["claude@algedonic.dev".to_string()];
        assert!(assignment_marker_due(
            None,
            "agent-claude",
            &aliases,
            "task"
        ));
        assert!(assignment_marker_due(
            Some("emp-someone"),
            "agent-claude",
            &aliases,
            "task"
        ));
        assert!(
            !assignment_marker_due(
                Some("claude@algedonic.dev"),
                "agent-claude",
                &aliases,
                "task"
            ),
            "a respelled holder is not an assignment"
        );
        assert!(!assignment_marker_due(
            Some("agent-claude"),
            "agent-claude",
            &aliases,
            "task"
        ));
        assert!(!assignment_marker_due(None, "agent-claude", &aliases, ""));
    }

    #[test]
    fn without_edge_drops_the_edge_and_nothing_else() {
        let md = serde_json::json!({ EDGE_KEY: "run-1", "claim_request": "r-1", "notes": "kept" });
        assert_eq!(without_edge(&md), serde_json::json!({ "notes": "kept" }));
        assert_eq!(
            without_edge(&serde_json::Value::Null),
            serde_json::Value::Null
        );
    }
}
